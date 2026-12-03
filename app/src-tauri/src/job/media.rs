//! Previews: frames for the strips and the sound's waveform for the detail band and the hero.
//!
//! **What is made.** For one file, [`FRAMES`] small JPEG frames ([`WIDTH`] px wide) spread
//! evenly over the recording, and a waveform of [`PEAKS`] peaks. Both come from the bundled
//! ffmpeg, and only from a **repaired output** or a **healthy original**: a broken file has no
//! index, so ffmpeg cannot seek in it, and the founder chose no previews of broken files
//! before their repair (`SCOPE.md` §7).
//!
//! **When.** The page asks for frames of the rows on screen only ([`Media::request`]) and
//! cancels them when a row scrolls away ([`Media::cancel`]). The newest request goes first. A
//! waveform is made only for the detail band and the hero, one file at a time.
//!
//! **Cost.** Each set of frames is one ffmpeg run: one input per frame, each seeking to the
//! keyframe before its time (`-noaccurate_seek`) and decoding only keyframes
//! (`-skip_frame nokey`), one thread each. ffmpeg runs at background priority
//! ([`lower_child`]); the workers' threads run at utility priority. Two workers make frames;
//! while repairs run, only one does.
//!
//! **Cache.** Results live in the app's cache folder, one file per result
//! (`<key>.thm`, `<key>.wave`). The key is a hash of the file's path, size and modified time,
//! so a changed file gets new previews. The cache is capped ([`DEFAULT_CAP`]); when it grows
//! past the cap, the least recently used files are deleted first. A hit touches the file's
//! modified time, which is the "last used" time.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use footagefix_core::ffmpeg;
use job_protocol::{FileId, ThumbEvent, ThumbSet, Waveform};
use tauri::ipc::Channel;

use super::priority;

/// Frames per file.
pub const FRAMES: usize = 8;
/// Frame width in pixels (the height follows the picture).
pub const WIDTH: u32 = 160;
/// Peaks per waveform.
pub const PEAKS: usize = 1200;
/// The cache's size limit: 500 MB. `FOOTAGEFIX_PREVIEW_CAP_MB` changes it (tests).
pub const DEFAULT_CAP: u64 = 500 << 20;
/// Sample rate the sound is decoded at for a waveform (mono).
const WAVE_RATE: u32 = 4000;
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);
const WAVE_TIMEOUT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------------------------
// The disk cache
// ---------------------------------------------------------------------------------------------

/// FNV-1a, 64 bits: a stable hash (the standard library's may change between Rust versions,
/// which would only empty the cache, but a stable one keeps it).
fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for &b in *p {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The cache key of a file's previews: its path, size and modified time, and the kind.
pub fn key_of(path: &Path, kind: &str) -> Option<String> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let h = fnv(&[
        path.as_os_str().as_encoded_bytes(),
        &m.len().to_le_bytes(),
        &mtime.to_le_bytes(),
        kind.as_bytes(),
        &(FRAMES as u32).to_le_bytes(),
        &WIDTH.to_le_bytes(),
    ]);
    Some(format!("{h:016x}"))
}

struct Entry {
    size: u64,
    used: SystemTime,
}

/// The cache folder's files, by name, with their sizes and last use.
pub struct Cache {
    dir: PathBuf,
    cap: std::sync::atomic::AtomicU64,
    files: Mutex<(HashMap<String, Entry>, u64)>,
}

impl Cache {
    /// Opens (and creates) the cache folder and reads what it holds.
    pub fn open(dir: PathBuf, cap: u64) -> Cache {
        let _ = std::fs::create_dir_all(&dir);
        let mut files = HashMap::new();
        let mut total = 0;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(m) = e.metadata() else { continue };
                if !m.is_file() {
                    continue;
                }
                // Leftovers of a run that stopped half-way.
                if name.starts_with('.') {
                    let _ = std::fs::remove_file(e.path());
                    continue;
                }
                total += m.len();
                files.insert(
                    name,
                    Entry {
                        size: m.len(),
                        used: m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    },
                );
            }
        }
        let c = Cache {
            dir,
            cap: std::sync::atomic::AtomicU64::new(cap),
            files: Mutex::new((files, total)),
        };
        c.evict();
        c
    }

    fn lock(&self) -> MutexGuard<'_, (HashMap<String, Entry>, u64)> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Bytes in the cache.
    pub fn total(&self) -> u64 {
        self.lock().1
    }

    pub fn count(&self) -> usize {
        self.lock().0.len()
    }

    /// Reads a cached file and marks it used.
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        let bytes = std::fs::read(self.dir.join(name)).ok()?;
        let now = SystemTime::now();
        if let Some(e) = self.lock().0.get_mut(name) {
            e.used = now;
        }
        if let Ok(f) = std::fs::File::options()
            .write(true)
            .open(self.dir.join(name))
        {
            let _ = f.set_modified(now);
        }
        Some(bytes)
    }

    /// Writes a file into the cache (through a hidden temporary name), then trims the cache.
    pub fn put(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        let tmp = self.dir.join(format!(".{name}.part"));
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(bytes)?;
        }
        std::fs::rename(&tmp, self.dir.join(name))?;
        {
            let mut g = self.lock();
            let old = g.0.insert(
                name.to_string(),
                Entry {
                    size: bytes.len() as u64,
                    used: SystemTime::now(),
                },
            );
            g.1 = g.1 + bytes.len() as u64 - old.map_or(0, |e| e.size);
        }
        self.evict();
        Ok(())
    }

    /// The size limit in bytes.
    pub fn cap(&self) -> u64 {
        self.cap.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Sets the size limit (bytes; at least 16 MB) and trims the cache to it.
    pub fn set_cap(&self, cap: u64) {
        self.cap
            .store(cap.max(16 << 20), std::sync::atomic::Ordering::Relaxed);
        self.evict();
    }

    /// Deletes every cached file. Returns the bytes freed.
    pub fn clear(&self) -> u64 {
        let mut g = self.lock();
        for name in g.0.keys() {
            let _ = std::fs::remove_file(self.dir.join(name));
        }
        g.0.clear();
        std::mem::take(&mut g.1)
    }

    /// Deletes the least recently used files until the cache is under 90 % of its cap.
    fn evict(&self) {
        let cap = self.cap();
        let mut g = self.lock();
        if g.1 <= cap {
            return;
        }
        let mut by_age: Vec<(SystemTime, String, u64)> =
            g.0.iter()
                .map(|(n, e)| (e.used, n.clone(), e.size))
                .collect();
        by_age.sort();
        let goal = cap / 10 * 9;
        for (_, name, size) in by_age {
            if g.1 <= goal {
                break;
            }
            let _ = std::fs::remove_file(self.dir.join(&name));
            g.0.remove(&name);
            g.1 = g.1.saturating_sub(size);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The `.thm` file: frames packed into one file
// ---------------------------------------------------------------------------------------------

const THM_MAGIC: &[u8; 4] = b"FFT1";
const WAVE_MAGIC: &[u8; 4] = b"FFW1";

/// `FFT1`, aspect (f32), count (u32), then per frame its time (f32) and length (u32), then the
/// JPEGs one after another.
fn pack_frames(aspect: f32, frames: &[(f32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(THM_MAGIC);
    out.extend_from_slice(&aspect.to_le_bytes());
    out.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    for (t, j) in frames {
        out.extend_from_slice(&t.to_le_bytes());
        out.extend_from_slice(&(j.len() as u32).to_le_bytes());
    }
    for (_, j) in frames {
        out.extend_from_slice(j);
    }
    out
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn lef32(b: &[u8], at: usize) -> Option<f32> {
    Some(f32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The aspect and the frame times of a `.thm` file.
fn frames_header(b: &[u8]) -> Option<(f32, Vec<f32>)> {
    if b.get(..4)? != THM_MAGIC {
        return None;
    }
    let aspect = lef32(b, 4)?;
    let n = le32(b, 8)? as usize;
    if n > 64 {
        return None;
    }
    let times = (0..n)
        .map(|i| lef32(b, 12 + i * 8))
        .collect::<Option<_>>()?;
    Some((aspect, times))
}

/// JPEG `i` of a `.thm` file.
pub fn frame_of(b: &[u8], i: usize) -> Option<&[u8]> {
    if b.get(..4)? != THM_MAGIC {
        return None;
    }
    let n = le32(b, 8)? as usize;
    if i >= n || n > 64 {
        return None;
    }
    let mut at = 12 + n * 8;
    for k in 0..i {
        at += le32(b, 12 + k * 8 + 4)? as usize;
    }
    let len = le32(b, 12 + i * 8 + 4)? as usize;
    b.get(at..at + len)
}

fn pack_wave(w: &Waveform) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + w.peaks.len());
    out.extend_from_slice(WAVE_MAGIC);
    out.extend_from_slice(&w.seconds.to_le_bytes());
    out.extend_from_slice(&(w.peaks.len() as u32).to_le_bytes());
    out.extend_from_slice(&w.peaks);
    out
}

fn unpack_wave(b: &[u8]) -> Option<Waveform> {
    if b.get(..4)? != WAVE_MAGIC {
        return None;
    }
    let seconds = f64::from_le_bytes(b.get(4..12)?.try_into().ok()?);
    let n = le32(b, 12)? as usize;
    Some(Waveform {
        peaks: b.get(16..16 + n)?.to_vec(),
        seconds,
    })
}

// ---------------------------------------------------------------------------------------------
// ffmpeg at low priority
// ---------------------------------------------------------------------------------------------

/// Starts a child program at background priority: on macOS the "background" policy (CPU and
/// disk throttled, as `taskpolicy -b` does), on Windows the idle priority class.
pub fn lower_child(cmd: &mut Command) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: runs in the child between fork and exec. `setpriority` is a plain system
        // call (async-signal-safe); it only changes the child's own scheduling.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(IDLE_PRIORITY_CLASS | CREATE_NO_WINDOW);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = cmd;
}

/// Frames at `times` (seconds) from `path`, one ffmpeg run. `None` when ffmpeg is missing or
/// no frame came out; a frame that failed is left out.
///
/// The fast way first: each input seeks to the keyframe before its time and decodes keyframes
/// only. A repaired file whose keyframes are not marked (a rebuilt index can lack them) gives
/// nothing that way, so it is tried once more decoding every frame.
pub fn extract_frames(
    path: &Path,
    times: &[f64],
    work: &Path,
    cancel: &AtomicBool,
) -> Option<Vec<(f32, Vec<u8>)>> {
    let got = extract_frames_with(path, times, work, cancel, true)?;
    if !got.is_empty() || cancel.load(Ordering::Relaxed) {
        return (!got.is_empty() && !cancel.load(Ordering::Relaxed)).then_some(got);
    }
    let got = extract_frames_with(path, times, work, cancel, false)?;
    (!got.is_empty() && !cancel.load(Ordering::Relaxed)).then_some(got)
}

fn extract_frames_with(
    path: &Path,
    times: &[f64],
    work: &Path,
    cancel: &AtomicBool,
    keyframes: bool,
) -> Option<Vec<(f32, Vec<u8>)>> {
    let ff = ffmpeg::ffmpeg_path()?;
    std::fs::create_dir_all(work).ok()?;
    let mut cmd = Command::new(ff);
    cmd.args(["-v", "error", "-nostdin", "-y"]);
    for t in times {
        if keyframes {
            cmd.args(["-skip_frame", "nokey", "-noaccurate_seek"]);
        }
        cmd.args(["-threads", "1"])
            .args(["-ss", &format!("{t:.3}"), "-an", "-sn", "-dn", "-i"])
            .arg(path);
    }
    let outs: Vec<PathBuf> = (0..times.len())
        .map(|i| work.join(format!("{i}.jpg")))
        .collect();
    for (i, o) in outs.iter().enumerate() {
        cmd.args(["-map", &format!("{i}:v:0"), "-frames:v", "1", "-vf"])
            .arg(format!("scale={WIDTH}:-2:flags=bilinear,format=yuvj420p"))
            .args(["-c:v", "mjpeg", "-q:v", "6", "-f", "image2pipe"])
            .arg(o);
    }
    lower_child(&mut cmd);
    let _ = ffmpeg::run_until(&mut cmd, FRAME_TIMEOUT, Some(cancel));
    let mut got = Vec::new();
    for (t, o) in times.iter().zip(&outs) {
        if let Some(b) = std::fs::read(o)
            .ok()
            .filter(|b| b.len() > 100 && b[..2] == [0xff, 0xd8])
        {
            got.push((*t as f32, b));
        }
        let _ = std::fs::remove_file(o);
    }
    let _ = std::fs::remove_dir(work);
    Some(got)
}

/// Width ÷ height of a JPEG, from its start-of-frame marker.
pub fn jpeg_aspect(j: &[u8]) -> Option<f32> {
    let mut i = 2;
    while i + 9 < j.len() {
        if j[i] != 0xff {
            i += 1;
            continue;
        }
        let m = j[i + 1];
        if (0xc0..=0xc3).contains(&m) {
            let h = u16::from_be_bytes([j[i + 5], j[i + 6]]) as f32;
            let w = u16::from_be_bytes([j[i + 7], j[i + 8]]) as f32;
            return (h > 0.0).then_some(w / h);
        }
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        i += 2 + len;
    }
    None
}

/// The sound of `path` as [`PEAKS`] peaks: the first audio track, mixed to mono at
/// [`WAVE_RATE`] Hz, as 16-bit PCM through the build's only raw output (`image2pipe`).
pub fn extract_wave(path: &Path, cancel: &AtomicBool) -> Option<Waveform> {
    let ff = ffmpeg::ffmpeg_path()?;
    let mut cmd = Command::new(ff);
    cmd.args([
        "-v", "error", "-nostdin", "-vn", "-sn", "-dn", "-threads", "1", "-i",
    ])
    .arg(path)
    .args(["-map", "0:a:0", "-ac", "1", "-ar", &WAVE_RATE.to_string()])
    .args(["-c:a", "pcm_s16le", "-f", "image2pipe", "-"]);
    lower_child(&mut cmd);
    let out = ffmpeg::run_until(&mut cmd, WAVE_TIMEOUT, Some(cancel)).ok()?;
    if cancel.load(Ordering::Relaxed) || out.stdout.len() < 4 {
        return None;
    }
    let samples: Vec<i16> = out
        .stdout
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(peaks(&samples, WAVE_RATE))
}

/// Reduces samples to at most [`PEAKS`] peaks on a square-root scale (quiet sound stays
/// visible).
pub fn peaks(samples: &[i16], rate: u32) -> Waveform {
    let seconds = samples.len() as f64 / rate as f64;
    let n = PEAKS.min(samples.len()).max(1);
    let per = samples.len().div_ceil(n).max(1);
    let peaks = samples
        .chunks(per)
        .map(|c| {
            let m = c.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0) as f64 / 32768.0;
            (m.sqrt() * 255.0).round().clamp(0.0, 255.0) as u8
        })
        .collect();
    Waveform { peaks, seconds }
}

/// Where the frames of a file `seconds` long are taken: the middle of each of [`FRAMES`]
/// equal parts.
pub fn frame_times(seconds: f64) -> Vec<f64> {
    (0..FRAMES)
        .map(|i| seconds * (i as f64 + 0.5) / FRAMES as f64)
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The workers
// ---------------------------------------------------------------------------------------------

/// A file the previews come from.
#[derive(Clone, Debug)]
pub struct Source {
    pub id: FileId,
    pub path: PathBuf,
    pub seconds: f64,
}

struct Req {
    src: Source,
    key: String,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct Queue {
    reqs: VecDeque<Req>,
    /// Cancel flags of requests waiting or in work, by file.
    live: HashMap<FileId, Arc<AtomicBool>>,
    channel: Option<Channel<ThumbEvent>>,
    /// Frame sets made (for the measurements).
    made: u32,
    made_ms: u128,
}

struct Shared {
    cache: Cache,
    q: Mutex<Queue>,
    cv: Condvar,
    /// True while repairs run: only one worker makes frames then.
    busy: Box<dyn Fn() -> bool + Send + Sync>,
    shutdown: AtomicBool,
}

/// The preview service. Cheap to clone.
#[derive(Clone)]
pub struct Media(Arc<Shared>);

/// Frame workers.
const WORKERS: usize = 2;

impl Media {
    pub fn start(dir: PathBuf, busy: Box<dyn Fn() -> bool + Send + Sync>) -> Media {
        let cap = std::env::var("FOOTAGEFIX_PREVIEW_CAP_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(DEFAULT_CAP, |mb| mb << 20);
        let m = Media(Arc::new(Shared {
            cache: Cache::open(dir, cap),
            q: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            busy,
            shutdown: AtomicBool::new(false),
        }));
        for i in 0..WORKERS {
            let m = m.clone();
            std::thread::Builder::new()
                .name(format!("previews-{i}"))
                .spawn(move || m.worker(i))
                .expect("spawn a preview worker");
        }
        m
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.0.q.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cache(&self) -> &Cache {
        &self.0.cache
    }

    pub fn subscribe(&self, ch: Channel<ThumbEvent>) {
        self.lock().channel = Some(ch);
    }

    /// Tells the page a file has no frames to show.
    pub fn none(&self, id: FileId) {
        self.send(ThumbEvent::None { id });
    }

    fn send(&self, ev: ThumbEvent) {
        if let Some(ch) = self.lock().channel.clone() {
            let _ = ch.send(ev);
        }
    }

    /// Asks for the frames of these files. Cached ones are sent at once; the rest are made,
    /// newest request first.
    pub fn request(&self, sources: Vec<Source>) {
        let mut fresh = Vec::new();
        for s in sources {
            let Some(key) = key_of(&s.path, "frames") else {
                self.send(ThumbEvent::None { id: s.id });
                continue;
            };
            let hit = self
                .0
                .cache
                .get(&format!("{key}.thm"))
                .and_then(|b| frames_header(&b));
            if let Some((aspect, times)) = hit {
                self.send(ThumbEvent::Ready {
                    set: ThumbSet {
                        id: s.id,
                        key,
                        times,
                        aspect,
                    },
                });
                continue;
            }
            fresh.push((s, key));
        }
        if fresh.is_empty() {
            return;
        }
        {
            let mut q = self.lock();
            for (s, key) in fresh {
                if q.live.contains_key(&s.id) {
                    continue;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                q.live.insert(s.id, cancel.clone());
                q.reqs.push_front(Req {
                    src: s,
                    key,
                    cancel,
                });
            }
        }
        self.0.cv.notify_all();
    }

    /// Drops the requests of these files (their rows left the screen); stops work in progress.
    pub fn cancel(&self, ids: &[FileId]) {
        let mut q = self.lock();
        for id in ids {
            if let Some(c) = q.live.remove(id) {
                c.store(true, Ordering::Relaxed);
            }
        }
        q.reqs.retain(|r| !r.cancel.load(Ordering::Relaxed));
    }

    /// (sets made, mean milliseconds each, cache bytes, cache files).
    pub fn stats(&self) -> (u32, f64, u64, usize) {
        let q = self.lock();
        let mean = if q.made > 0 {
            q.made_ms as f64 / q.made as f64
        } else {
            0.0
        };
        (q.made, mean, self.0.cache.total(), self.0.cache.count())
    }

    pub fn shutdown(&self) {
        self.0.shutdown.store(true, Ordering::Relaxed);
        let q = self.lock();
        for c in q.live.values() {
            c.store(true, Ordering::Relaxed);
        }
        drop(q);
        self.0.cv.notify_all();
    }

    fn worker(&self, index: usize) {
        priority::lower_this_thread();
        loop {
            let req = {
                let mut q = self.lock();
                loop {
                    if self.0.shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                    let allowed = index == 0 || !(self.0.busy)();
                    if allowed {
                        if let Some(r) = q.reqs.pop_front() {
                            break r;
                        }
                    }
                    // Wake now and then to see whether repairs stopped.
                    q = self
                        .0
                        .cv
                        .wait_timeout(q, Duration::from_secs(2))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            };
            if req.cancel.load(Ordering::Relaxed) {
                continue;
            }
            self.send(ThumbEvent::Working { id: req.src.id });
            let t0 = Instant::now();
            let work = self.0.cache.path(&format!(".{}-{index}.work", req.key));
            let got = extract_frames(
                &req.src.path,
                &frame_times(req.src.seconds),
                &work,
                &req.cancel,
            );
            let cancelled = req.cancel.load(Ordering::Relaxed);
            {
                let mut q = self.lock();
                if q.live
                    .get(&req.src.id)
                    .is_some_and(|c| Arc::ptr_eq(c, &req.cancel))
                {
                    q.live.remove(&req.src.id);
                }
                if got.is_some() {
                    q.made += 1;
                    q.made_ms += t0.elapsed().as_millis();
                }
            }
            if cancelled {
                continue;
            }
            match got {
                Some(frames) => {
                    let aspect = jpeg_aspect(&frames[0].1).unwrap_or(16.0 / 9.0);
                    let packed = pack_frames(aspect, &frames);
                    if self
                        .0
                        .cache
                        .put(&format!("{}.thm", req.key), &packed)
                        .is_ok()
                    {
                        self.send(ThumbEvent::Ready {
                            set: ThumbSet {
                                id: req.src.id,
                                key: req.key,
                                times: frames.iter().map(|f| f.0).collect(),
                                aspect,
                            },
                        });
                    } else {
                        self.send(ThumbEvent::None { id: req.src.id });
                    }
                }
                None => self.send(ThumbEvent::None { id: req.src.id }),
            }
        }
    }

    /// The waveform of a file, from the cache or made now (blocking; call off the main thread).
    pub fn waveform(&self, path: &Path, cancel: &AtomicBool) -> Option<Waveform> {
        let key = key_of(path, "wave")?;
        let name = format!("{key}.wave");
        if let Some(w) = self.0.cache.get(&name).and_then(|b| unpack_wave(&b)) {
            return Some(w);
        }
        let w = extract_wave(path, cancel)?;
        let _ = self.0.cache.put(&name, &pack_wave(&w));
        Some(w)
    }

    /// One frame's JPEG for the `thumb://` scheme: `<key>/<i>`.
    pub fn serve(&self, path: &str) -> Option<Vec<u8>> {
        let path = path.trim_start_matches('/');
        let (key, i) = path.split_once('/')?;
        if key.len() != 16 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let i: usize = i.parse().ok()?;
        // Read through the cache so frames on screen count as used: a long session over a big
        // folder must not drop the sets the person is looking at first.
        let b = self.0.cache.get(&format!("{key}.thm"))?;
        frame_of(&b, i).map(<[u8]>::to_vec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_pack_and_unpack() {
        let frames = vec![(0.5f32, vec![1u8, 2, 3]), (1.5, vec![4, 5])];
        let b = pack_frames(1.5, &frames);
        let (aspect, times) = frames_header(&b).unwrap();
        assert_eq!(aspect, 1.5);
        assert_eq!(times, vec![0.5, 1.5]);
        assert_eq!(frame_of(&b, 0), Some(&[1u8, 2, 3][..]));
        assert_eq!(frame_of(&b, 1), Some(&[4u8, 5][..]));
        assert_eq!(frame_of(&b, 2), None);
        assert!(frames_header(b"nope").is_none());
    }

    #[test]
    fn waves_pack_and_peaks_are_scaled() {
        let mut s = vec![0i16; 8000];
        s[100] = 32767;
        s[5000] = -8192;
        let w = peaks(&s, 4000);
        assert_eq!(w.seconds, 2.0);
        assert!(w.peaks.len() <= PEAKS);
        assert_eq!(w.peaks.iter().copied().max(), Some(255));
        // A quarter of full scale shows at half height (square root).
        assert!(w.peaks.contains(&128), "{:?}", &w.peaks[..10]);
        let back = unpack_wave(&pack_wave(&w)).unwrap();
        assert_eq!(back, w);
    }

    #[test]
    fn the_cache_drops_the_least_recently_used_files_first() {
        let t = tempfile::tempdir().unwrap();
        let c = Cache::open(t.path().to_path_buf(), 1000);
        for i in 0..5 {
            c.put(&format!("{i}.thm"), &[0u8; 300]).unwrap();
            std::thread::sleep(Duration::from_millis(15));
            // Using file 0 keeps it fresh.
            c.get("0.thm").unwrap();
        }
        assert!(c.total() <= 1000, "{}", c.total());
        assert!(c.get("0.thm").is_some(), "the file in use stays");
        assert!(c.get("4.thm").is_some(), "the newest stays");
        assert!(c.get("1.thm").is_none(), "the oldest unused goes");
        // A reopened cache reads its files back.
        let again = Cache::open(t.path().to_path_buf(), 1000);
        assert_eq!(again.total(), c.total());
    }

    #[test]
    fn frames_on_screen_stay_in_the_cache() {
        let t = tempfile::tempdir().unwrap();
        let m = Media::start(t.path().to_path_buf(), Box::new(|| false));
        // Room for about three sets (below the lowest limit a person can set).
        m.0.cache
            .cap
            .store(1000, std::sync::atomic::Ordering::Relaxed);
        let set = pack_frames(1.0, &[(0.5, vec![7u8; 280])]);
        let key = "00000000000000aa";
        m.0.cache.put(&format!("{key}.thm"), &set).unwrap();
        for i in 0..6 {
            std::thread::sleep(Duration::from_millis(15));
            // The page shows the first set's frame again as new sets arrive.
            assert!(m.serve(&format!("/{key}/0")).is_some(), "step {i}");
            m.0.cache.put(&format!("{i}.thm"), &[0u8; 300]).unwrap();
        }
        assert_eq!(m.serve(&format!("{key}/0")), Some(vec![7u8; 280]));
        assert!(m.0.cache.get("0.thm").is_none(), "an unused set goes");
    }

    #[test]
    fn clear_empties_the_cache_and_a_smaller_cap_trims_it() {
        let t = tempfile::tempdir().unwrap();
        let c = Cache::open(t.path().to_path_buf(), 64 << 20);
        for i in 0..4 {
            c.put(&format!("{i}.thm"), &vec![0u8; 6 << 20]).unwrap();
        }
        assert_eq!(c.total(), 24 << 20);
        c.set_cap(16 << 20);
        assert!(c.total() <= 16 << 20, "{}", c.total());
        assert!(c.clear() > 0);
        assert_eq!((c.total(), c.count()), (0, 0));
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0);
    }

    #[test]
    fn keys_follow_the_file() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.mp4");
        std::fs::write(&p, b"one").unwrap();
        let k1 = key_of(&p, "frames").unwrap();
        assert_eq!(k1.len(), 16);
        assert_ne!(k1, key_of(&p, "wave").unwrap());
        std::fs::write(&p, b"other").unwrap();
        assert_ne!(k1, key_of(&p, "frames").unwrap());
    }

    #[test]
    fn frame_times_spread_over_the_file() {
        let t = frame_times(8.0);
        assert_eq!(t.len(), FRAMES);
        assert_eq!(t[0], 0.5);
        assert_eq!(t[FRAMES - 1], 7.5);
    }
}
