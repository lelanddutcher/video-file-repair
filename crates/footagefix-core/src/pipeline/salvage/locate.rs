//! Which samples of a track a decoder finds broken.
//!
//! ffmpeg runs with one thread and `-debug_ts`. It then prints a line for each frame a decoder puts
//! out, in step with the decoder's messages, and `corrupt decoded frame` in front of the frame it
//! had to patch. The frame's time names the sample. Some decoders complain and do not mark a frame; then
//! the first sample in decode order that has not come out yet is taken: the broken one cannot be
//! before it.
//!
//! ffmpeg prints no such line for sound. There ffprobe lists the frames that come out, one packet after the
//! other: a packet without one is broken.
//!
//! A long recording is cut at keyframes into parts of fixed length that are decoded side by side. The
//! parts depend on the recording only, so the answer does not depend on the computer.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::ffmpeg::{self, LineClass};
use crate::mp4::remux::TrackTables;

/// Length of a part, in seconds.
const PART: f64 = 30.0;
/// And at least so many pictures. A time-lapse can show each one for a minute.
const PICTURES: usize = 250;
/// A decoder that says nothing for so long hangs. It speaks with each picture.
const SILENCE: Duration = Duration::from_secs(300);
/// A complaint belongs to a marked frame when that frame comes out within this many frames: a decoder
/// holds back at most 16.
const HELD: usize = 17;

/// Whether a decoder can tell a broken frame of this sound track. Uncompressed sound has no wrong bytes.
pub(super) fn judges(t: &TrackTables) -> bool {
    t.handler.0 == *b"soun"
        && t.grouped.is_none()
        && matches!(
            &t.codec.0,
            b"mp4a" | b"ac-3" | b"ec-3" | b"Opus" | b"alac" | b"fLaC" | b".mp3"
        )
}

/// The part of a track one decoder run judges: samples `from..to`, less the pictures shown before the
/// first one, with those shown before the first one of the next part.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    from: usize,
    to: usize,
    /// Display times: from `start` on, and before `end`.
    start: i64,
    end: i64,
}

impl Part {
    /// Where ffmpeg starts and stops. Times can lie below 0, and ffmpeg takes no such place.
    fn place(&self, timescale: u32) -> Vec<String> {
        let clock = timescale.max(1) as f64;
        let mut out = Vec::new();
        if self.from > 0 {
            // A little behind the keyframe, so the search for it does not end at the one before.
            let at = (self.start as f64 + 0.5) / clock;
            out.extend(["-ss".into(), format!("{:.6}", at.max(0.0))]);
        }
        if self.end < i64::MAX {
            let to = self.end as f64 / clock + 1.0;
            out.extend(["-to".into(), format!("{:.6}", to.max(0.0))]);
        }
        out
    }
}

/// The 0-based numbers of the pictures of `t` (in the file at `path`) that do not decode. `sync`:
/// its keyframes (`None` inside: every picture is one). `known`: samples that are
/// broken for sure; a complaint that they explain names no other one. `only`: samples that must be looked
/// at; parts without one are left out.
pub(super) fn broken(
    path: &Path,
    t: &TrackTables,
    sync: Option<Vec<u32>>,
    known: &BTreeSet<u32>,
    only: Option<&BTreeSet<u32>>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Vec<u32>, Silent> {
    let Some(ff) = ffmpeg::ffmpeg_path() else {
        return Ok(Vec::new());
    };
    let shown = display_times(t);
    if shown.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = parts(t, &shown, sync.as_deref());
    let cut = parts.len() > 1;
    if let Some(only) = only {
        parts.retain(|p| {
            let range = p.from as u32..p.to as u32;
            only.range(range).next().is_some()
        });
    }
    let total: u64 = parts.iter().map(|p| (p.to - p.from) as u64).sum();
    let by_time: HashMap<i64, usize> = shown.iter().enumerate().map(|(i, &s)| (s, i)).collect();
    let next = AtomicUsize::new(0);
    let done = AtomicU64::new(0);
    let running = AtomicUsize::new(0);
    let silent = AtomicBool::new(false);
    let bad: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| (n.get() / 2).clamp(1, 4))
        .min(parts.len());
    running.store(workers, Ordering::SeqCst);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                while let Some(p) = parts.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if cancel.load(Ordering::Relaxed) || silent.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut log = Log::new(p, &shown, &by_time, known);
                    if run(&ff, path, t, p, cut, cancel, &done, &mut log).is_err() {
                        silent.store(true, Ordering::Relaxed);
                    }
                    bad.lock().unwrap().extend(log.finish());
                }
                running.fetch_sub(1, Ordering::SeqCst);
            });
        }
        while running.load(Ordering::SeqCst) > 0 {
            progress(done.load(Ordering::Relaxed).min(total), total);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    });
    if silent.into_inner() {
        return Err(Silent);
    }
    Ok(bad.into_inner().unwrap().into_iter().collect())
}

/// The decoder hung, so nobody knows what is broken.
#[derive(Debug)]
pub(super) struct Silent;

/// Gives `line` what a program prints, line by line, until it ends or is stopped.
///
/// The thread that reads is not waited for: the program can be a launcher, and what it started keeps the pipe open.
fn listen(
    mut child: Child,
    out: impl Read + Send + 'static,
    cancel: &AtomicBool,
    silence: Duration,
    mut line: impl FnMut(&[u8]),
) -> Result<(), Silent> {
    let (send, lines) = mpsc::sync_channel::<Vec<u8>>(256);
    std::thread::spawn(move || {
        let mut out = BufReader::new(out);
        let mut raw = Vec::new();
        while out.read_until(b'\n', &mut raw).is_ok_and(|n| n > 0) {
            if send.send(std::mem::take(&mut raw)).is_err() {
                break;
            }
        }
    });
    let mut heard = Instant::now();
    let mut hung = false;
    loop {
        match lines.recv_timeout(Duration::from_millis(10)) {
            Ok(l) => {
                line(&l);
                heard = Instant::now();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => hung = heard.elapsed() > silence,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if hung || cancel.load(Ordering::Relaxed) {
            stop(&mut child);
            break;
        }
    }
    let _ = child.wait();
    if hung { Err(Silent) } else { Ok(()) }
}

/// Ends a program, on Windows with those it started.
fn stop(child: &mut Child) {
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        let _ = ffmpeg::no_window(&mut c)
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// The 0-based numbers of the packets of the sound track `t` that give no sound.
pub(super) fn broken_sound(
    path: &Path,
    t: &TrackTables,
    cancel: &AtomicBool,
) -> Result<Vec<u32>, Silent> {
    let Some(probe) = ffmpeg::ffprobe_path() else {
        return Ok(Vec::new());
    };
    let mut c = Command::new(probe);
    let child = ffmpeg::no_window(&mut c)
        .args(["-v", "quiet", "-threads", "1", "-ignore_editlist", "1"])
        .args(["-select_streams", &format!("i:{}", t.track_id)])
        .args(["-show_entries", "frame=pts", "-of", "default=nk=1:nw=1"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return Ok(Vec::new());
    };
    let mut frames = BTreeSet::new();
    if let Some(out) = child.stdout.take() {
        listen(child, out, cancel, SILENCE, |l| {
            frames.extend(String::from_utf8_lossy(l).trim().parse::<i64>());
        })?;
    }
    Ok(silent_packets(&display_times(t), &frames))
}

/// The packets without a frame at their time. Empty when most have none: then the decoder gives its
/// frames other times, and nothing can be said.
fn silent_packets(shown: &[i64], frames: &BTreeSet<i64>) -> Vec<u32> {
    let Some(first) = shown.iter().position(|s| frames.contains(s)) else {
        return Vec::new();
    };
    // The first one alone can be swallowed: a decoder starts with it.
    let from = if first == 1 { 1 } else { 0 };
    let lost: Vec<u32> = (from..shown.len())
        .filter(|&i| !frames.contains(&shown[i]))
        .map(|i| i as u32)
        .collect();
    if lost.len() * 2 > shown.len() {
        return Vec::new();
    }
    lost
}

fn display_times(t: &TrackTables) -> Vec<i64> {
    let mut now = 0i64;
    (0..t.len())
        .map(|i| {
            let at = now + t.composition.get(i).copied().unwrap_or(0);
            now += t.durations[i] as i64;
            at
        })
        .collect()
}

fn parts(t: &TrackTables, shown: &[i64], sync: Option<&[u32]>) -> Vec<Part> {
    let n = t.len();
    let mut cuts = vec![0usize];
    let step = (PART * t.timescale as f64) as i64;
    let mut from = shown[0];
    let keys: Box<dyn Iterator<Item = usize>> = match sync {
        Some(s) => Box::new(
            s.iter()
                .map(|&k| k as usize)
                .filter(|&k| k >= 1)
                .map(|k| k - 1),
        ),
        None => Box::new(0..n),
    };
    for k in keys.filter(|&k| k < n) {
        if shown[k] - from >= step && k >= cuts[cuts.len() - 1] + PICTURES {
            cuts.push(k);
            from = shown[k];
        }
    }
    cuts.push(n);
    cuts.windows(2)
        .map(|w| Part {
            from: w[0],
            to: w[1],
            start: if w[0] == 0 { i64::MIN } else { shown[w[0]] },
            end: shown.get(w[1]).copied().unwrap_or(i64::MAX),
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn run(
    ff: &Path,
    path: &Path,
    t: &TrackTables,
    p: &Part,
    cut: bool,
    cancel: &AtomicBool,
    done: &AtomicU64,
    log: &mut Log,
) -> Result<(), Silent> {
    let mut c = Command::new(ff);
    ffmpeg::no_window(&mut c)
        .args(["-nostdin", "-hide_banner", "-nostats", "-v", "level+info"])
        .args(["-debug_ts", "-copyts", "-threads", "1"])
        .args(["-ignore_editlist", "1"]);
    if cut {
        c.args(p.place(t.timescale));
    }
    let child = c
        .arg("-i")
        .arg(path)
        .args(["-map", &format!("0:i:{}", t.track_id)])
        .args(["-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        return Ok(());
    };
    let Some(err) = child.stderr.take() else {
        return Ok(());
    };
    listen(child, err, cancel, SILENCE, |l| {
        if log.line(&String::from_utf8_lossy(l)) {
            done.fetch_add(1, Ordering::Relaxed);
        }
    })
}

/// Reads what one run prints.
struct Log<'a> {
    part: &'a Part,
    shown: &'a [i64],
    by_time: &'a HashMap<i64, usize>,
    out: Vec<bool>,
    /// The first sample that has not come out.
    waiting: usize,
    /// The next frame is marked.
    marked: bool,
    /// Complaints without a marked frame so far: the first sample waiting then, and the frames that
    /// came out since.
    open: Vec<(usize, usize)>,
    bad: BTreeSet<u32>,
    known: &'a BTreeSet<u32>,
    any: bool,
}

impl<'a> Log<'a> {
    fn new(
        part: &'a Part,
        shown: &'a [i64],
        by_time: &'a HashMap<i64, usize>,
        known: &'a BTreeSet<u32>,
    ) -> Self {
        Log {
            part,
            shown,
            by_time,
            out: vec![false; shown.len()],
            waiting: part.from,
            marked: false,
            open: Vec::new(),
            bad: BTreeSet::new(),
            known,
            any: false,
        }
    }

    /// Whether this run is the one that judges sample `i`.
    fn mine(&self, i: usize) -> bool {
        (self.part.start..self.part.end).contains(&self.shown[i]) && i >= self.part.from
    }

    /// Blames sample `i`, unless one that can be behind the same complaint is known to be broken.
    fn blame_near(&mut self, i: usize) {
        let near = i as u32..(i + HELD) as u32;
        let explained = |l: &BTreeSet<u32>| l.range(near.clone()).next().is_some();
        if !explained(self.known) && !explained(&self.bad) {
            self.blame(i);
        }
    }

    fn blame(&mut self, i: usize) {
        if i < self.shown.len() && self.mine(i) {
            self.bad.insert(i as u32);
        }
    }

    /// True for a frame that came out.
    fn line(&mut self, line: &str) -> bool {
        let l = line.trim();
        if l.contains("decoder -> ") {
            let time = l
                .split_whitespace()
                .find_map(|w| w.strip_prefix("pts:"))
                .and_then(|t| t.parse::<i64>().ok());
            let marked = std::mem::take(&mut self.marked);
            let Some(&i) = time.and_then(|t| self.by_time.get(&t)) else {
                return false;
            };
            self.out[i] = true;
            while self.out.get(self.waiting) == Some(&true) {
                self.waiting += 1;
            }
            if marked {
                self.blame(i);
                self.open.clear();
            }
            let mut late = Vec::new();
            self.open.retain_mut(|(first, since)| {
                *since += 1;
                if *since > HELD {
                    late.push(*first);
                }
                *since <= HELD
            });
            late.into_iter().for_each(|i| self.blame_near(i));
            return self.mine(i);
        }
        if l.contains("corrupt decoded frame") {
            self.marked = true;
            self.any = true;
        } else if complaint(l) {
            self.any = true;
            self.open.push((self.waiting, 0));
        }
        false
    }

    fn finish(mut self) -> BTreeSet<u32> {
        for (first, _) in std::mem::take(&mut self.open) {
            self.blame_near(first);
        }
        if self.any {
            // Pictures the decoder gave up. Those before the first keyframe in display order build on
            // ones that are not in the file.
            let key = self.shown[self.part.from];
            for i in self.part.from..self.part.to {
                if !self.out[i] && self.shown[i] >= key {
                    self.blame(i);
                }
            }
        }
        self.bad
    }
}

/// A decoder's message about broken data. ffmpeg's own lines about it only repeat it.
fn complaint(l: &str) -> bool {
    (l.contains("[error]") || l.contains("[fatal]"))
        && l.starts_with('[')
        && !l.contains("Error submitting packet to decoder")
        && !l.starts_with("[error]")
        && matches!(
            ffmpeg::classify_line(l),
            LineClass::Damage | LineClass::Unknown
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(lines: &[&str], shown: &[i64]) -> Vec<u32> {
        log_with(lines, shown, &[])
    }

    fn log_with(lines: &[&str], shown: &[i64], known: &[u32]) -> Vec<u32> {
        let part = Part {
            from: 0,
            to: shown.len(),
            start: i64::MIN,
            end: i64::MAX,
        };
        let by_time = shown.iter().enumerate().map(|(i, &s)| (s, i)).collect();
        let known = known.iter().copied().collect();
        let mut l = Log::new(&part, shown, &by_time, &known);
        for x in lines {
            l.line(x);
        }
        l.finish().into_iter().collect()
    }

    const ERROR: &str = "[h264 @ 0x55] [error] error while decoding MB 3 4, bytestream -5";
    const MARK: &str = "[vist#0:0/h264 @ 0x5b] [dec:h264 @ 0x5c] [warning] corrupt decoded frame";

    fn frame(t: i64) -> String {
        format!("[vist#0:0/h264 @ 0x5b] [info] decoder -> pts:{t} pts_time:0.1 pkt_dts:0")
    }

    #[test]
    fn a_decoder_that_hangs_is_stopped() {
        // It waits for its input, which never ends.
        let Some(ff) = ffmpeg::ffmpeg_path() else {
            return;
        };
        let mut child = Command::new(ff)
            .args([
                "-v", "error", "-f", "h264", "-i", "pipe:0", "-f", "null", "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _open = child.stdin.take();
        let err = child.stderr.take().unwrap();
        let wait = Duration::from_millis(300);
        let out = listen(child, err, &AtomicBool::new(false), wait, |_| {});
        assert!(out.is_err());
    }

    /// The `ffmpeg` of Chocolatey only starts another program, which goes on with the pipe when the first is killed.
    #[cfg(unix)]
    #[test]
    fn a_decoder_behind_a_launcher_is_stopped() {
        for cancelled in [false, true] {
            let mut child = Command::new("/bin/sh")
                .args(["-c", "sleep 20; true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let err = child.stderr.take().unwrap();
            let wait = Duration::from_millis(if cancelled { 60_000 } else { 300 });
            let start = Instant::now();
            let out = listen(child, err, &AtomicBool::new(cancelled), wait, |_| {});
            assert_eq!(out.is_err(), !cancelled);
            assert!(start.elapsed() < Duration::from_secs(15));
        }
    }

    #[test]
    fn a_time_lapse_is_not_cut_at_each_picture() {
        let n = 1000;
        let t = TrackTables {
            moov_index: 0,
            track_id: 1,
            handler: crate::fourcc::FourCC::new(b"vide"),
            codec: crate::fourcc::FourCC::new(b"avc1"),
            timescale: 1,
            durations: vec![60; n],
            sizes: vec![10; n],
            offsets: vec![0; n],
            chunk_of: vec![0; n],
            chunks: vec![(0, 1)],
            composition: Vec::new(),
            offset_box: crate::fourcc::FourCC::new(b"stco"),
            wrapped: false,
            grouped: None,
        };
        let p = parts(&t, &display_times(&t), None);
        assert_eq!(p.len(), 4);
        assert!(p.iter().all(|p| p.to - p.from == 250));
    }

    #[test]
    fn a_part_starts_at_no_time_below_zero() {
        let part = |start, end| Part {
            from: 9,
            to: 20,
            start,
            end,
        };
        let place = |p: Part| p.place(1000).join(" ");
        assert_eq!(place(part(2000, 5000)), "-ss 2.000500 -to 6.000000");
        assert_eq!(place(part(-3000, -2000)), "-ss 0.000000 -to 0.000000");
        assert_eq!(place(part(2000, i64::MAX)), "-ss 2.000500");
    }

    #[test]
    fn a_marked_frame_names_its_sample() {
        // Decode order I P B B; shown 0 3 1 2. The message comes while the P picture waits.
        let shown = [0, 3, 1, 2];
        let f: Vec<String> = [0, 1, 2, 3].map(frame).to_vec();
        assert_eq!(log(&[&f[0], ERROR, &f[1], &f[2], MARK, &f[3]], &shown), [1]);
    }

    #[test]
    fn a_complaint_without_a_mark_goes_to_the_first_one_waiting() {
        let shown: Vec<i64> = (0..40).collect();
        let f: Vec<String> = shown.iter().map(|&t| frame(t)).collect();
        let mut lines: Vec<&str> = f.iter().map(String::as_str).collect();
        lines.insert(7, ERROR);
        assert_eq!(log(&lines, &shown), [7]);
        // Unless the broken one is known already.
        assert!(log_with(&lines, &shown, &[9]).is_empty());
    }

    #[test]
    fn a_sound_packet_without_a_frame_is_broken() {
        let shown: Vec<i64> = (0..8).map(|i| i * 1024).collect();
        let lost = |frames: &[i64]| silent_packets(&shown, &frames.iter().copied().collect());
        assert_eq!(lost(&[0, 1024, 4096, 5120, 6144, 7168]), [2, 3]);
        // Some decoders swallow the first frame.
        assert!(lost(&[1024, 2048, 3072, 4096, 5120, 6144, 7168]).is_empty());
        // Frames at times of their own say nothing about the packets.
        assert!(lost(&[7, 1031, 2055, 3079, 4103, 5127, 6151, 7175]).is_empty());
    }

    #[test]
    fn a_frame_that_never_comes_is_broken() {
        let shown = [0, 1, 2, 3];
        let f: Vec<String> = [0, 1, 3].map(frame).to_vec();
        assert_eq!(log(&[&f[0], &f[1], ERROR, &f[2]], &shown), [2]);
        assert!(log(&[&f[0], &f[1], &f[2]], &shown).is_empty());
    }
}
