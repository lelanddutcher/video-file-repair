//! The Apple check: AVFoundation, the system library that QuickTime Player, Finder, Photos and
//! Final Cut Pro use, opens the file and decodes its first and last second.
//!
//! It runs in a helper process: a malformed file can crash or hang a system decoder, and a
//! helper can be killed after a time limit. The helper is the program itself, started again
//! with [`SERVE_ARG`]; the CLI and the app call [`serve_if_asked`] first thing in `main`. The
//! helper reads one JSON line per file on standard input and writes one JSON [`Report`] line
//! per file.
//!
//! Two modes, two player families:
//!
//! - **plain** ([`PlayerFamily::Apple`]): AVFoundation as any app gets it.
//! - **pro** ([`PlayerFamily::ApplePro`]): after the calls that add the professional format
//!   readers (MXF) and decoders (DNxHD, camera codecs, VP9, AV1), as Final Cut Pro makes them.
//!
//! Reading a report ([`result`]): an AVFoundation failure is damage only when ffmpeg agrees.
//! When ffmpeg decodes the same part cleanly, the answer is "unknown", not "won't play". Only a
//! track AVFoundation itself calls not decodable is "codec not supported".
//!
//! "May not play smoothly" comes from properties only: the codec, the picture size and frame
//! rate, and whether this Mac has a hardware decoder for the codec ([`too_heavy_for_software`]).
//! How long a decode took is kept in the report for reference, but never decides a result: it
//! depends on how busy the computer is, so identical files could get different answers.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{
    Coverage, FamilyResult, Issue, PlayerFamily, Plays, Probe, Reason, Source, WhyUnknown,
};

/// Bumped when the check changes.
pub const PROBE_VERSION: u32 = 2;

/// The argument that makes the program serve as the helper: `<program> __footagefix_avprobe
/// plain|pro`.
pub const SERVE_ARG: &str = "__footagefix_avprobe";

/// One file takes at most this long; then the helper is killed and the answer is "unknown".
const LIMIT: Duration = Duration::from_secs(30);

/// What AVFoundation said about one file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// AVFoundation opened the file and listed its tracks.
    pub opened: bool,
    /// `AVAsset.isPlayable`. It reads the index only.
    pub playable: bool,
    pub error: Option<String>,
    pub seconds: f64,
    pub tracks: Vec<TrackReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackReport {
    /// `video`, `audio`, or AVFoundation's media type (`tmcd`).
    pub kind: String,
    /// The format's four-letter code (`avc1`, `hev1`, `lpcm`).
    pub codec: String,
    /// `AVAssetTrack.isDecodable`.
    pub decodable: bool,
    pub fps: f64,
    /// The picture size AVFoundation reports (`naturalSize`); 0 when unknown.
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    /// VideoToolbox has a hardware decoder for this codec.
    pub hardware: Option<bool>,
    /// The first second. Not decoded for tracks other than video and sound.
    pub head: Option<Span>,
    /// The last second.
    pub tail: Option<Span>,
}

/// One decode of a time range.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub frames: u64,
    pub error: Option<String>,
    /// How long the decode took. For reference only: it depends on how busy the computer is,
    /// so no result is decided from it.
    pub ms: u64,
    /// How long the range is.
    pub seconds: f64,
}

impl Span {
    fn failed(&self) -> bool {
        self.frames == 0 || self.error.is_some()
    }
}

fn measured(probe: Probe, coverage: Coverage) -> Source {
    Source::Measured {
        probe,
        coverage,
        os: std::env::consts::OS.to_string(),
        probe_version: PROBE_VERSION,
    }
}

/// What ffmpeg (the `vlc_class` check) found, as far as this check needs it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ffmpeg {
    /// Decodes cleanly.
    Clean,
    /// Damage at the start (or nothing decodes).
    DamageAtStart,
    /// The start decodes; the end is damaged or missing.
    DamageAtEnd,
    /// No picture stream.
    NoPicture,
    /// Did not run, cannot check, or not sure.
    Unknown,
}

fn ffmpeg(vlc: Option<&FamilyResult>) -> Ffmpeg {
    match vlc.map(|r| &r.plays) {
        Some(Plays::Yes) => Ffmpeg::Clean,
        Some(Plays::No { reason }) if reason.is_damage() => Ffmpeg::DamageAtStart,
        Some(Plays::WithIssues { issues }) if issues.contains(&Issue::NoPicture) => {
            Ffmpeg::NoPicture
        }
        Some(Plays::WithIssues { issues })
            if issues
                .iter()
                .any(|i| matches!(i, Issue::Glitches { .. } | Issue::StopsEarly { .. })) =>
        {
            Ffmpeg::DamageAtEnd
        }
        _ => Ffmpeg::Unknown,
    }
}

/// The family result of one report. `vlc` is the ffmpeg result of the same file;
/// `rename_to` is set when the file was probed through a link with its real extension
/// (`clip.mp4.part` as `.mp4`).
pub fn result(
    family: PlayerFamily,
    report: &Result<Report, String>,
    vlc: Option<&FamilyResult>,
    rename_to: Option<&str>,
) -> FamilyResult {
    let probe = match family {
        PlayerFamily::ApplePro => Probe::AvFoundationPro,
        PlayerFamily::WindowsMedia => Probe::MediaFoundation,
        _ => Probe::AvFoundation,
    };
    let out = |plays, coverage| FamilyResult {
        family,
        plays,
        source: measured(probe, coverage),
    };
    let unknown = |why| out(Plays::Unknown { why }, Coverage::OpenOnly);
    let r = match report {
        Ok(r) => r,
        Err(e) if e.starts_with("timed out") => return unknown(WhyUnknown::TimedOut),
        Err(e) => return unknown(WhyUnknown::ToolCannotCheck(e.clone())),
    };
    let ff = ffmpeg(vlc);
    let no = |reason| Plays::No { reason };
    let err = r.error.clone().unwrap_or_else(|| "cannot open".into());

    if !r.opened || r.tracks.is_empty() {
        let plays = match ff {
            Ffmpeg::DamageAtStart => no(Reason::Damage(err)),
            Ffmpeg::Unknown => Plays::Unknown {
                why: WhyUnknown::Uncertain,
            },
            _ => no(Reason::ContainerNotSupported(err)),
        };
        return out(plays, Coverage::OpenOnly);
    }
    let Some(v) = r.tracks.iter().find(|t| t.kind == "video") else {
        return out(
            Plays::WithIssues {
                issues: vec![Issue::NoPicture],
            },
            Coverage::FirstAndLast,
        );
    };
    if !v.decodable {
        let plays = match ff {
            Ffmpeg::DamageAtStart => no(Reason::Damage(format!("{} does not decode", v.codec))),
            _ if matches!(v.codec.as_str(), "hev1" | "dvhe") => {
                no(Reason::LabelNotAccepted(v.codec.clone()))
            }
            // Windows decodes these once a free or paid Store extension is installed.
            _ if family == PlayerFamily::WindowsMedia
                && let Some(name) = windows_extension(&v.codec) =>
            {
                Plays::WithIssues {
                    issues: vec![Issue::NeedsExtension { name: name.into() }],
                }
            }
            _ => no(Reason::CodecNotSupported(v.codec.clone())),
        };
        return out(plays, Coverage::OpenOnly);
    }
    let failed = |s: &Option<Span>| s.as_ref().is_none_or(Span::failed);
    let error = |s: &Option<Span>| {
        s.as_ref()
            .and_then(|s| s.error.clone())
            .unwrap_or_else(|| "no picture decodes".into())
    };
    if failed(&v.head) {
        let plays = match ff {
            Ffmpeg::DamageAtStart => no(Reason::Damage(error(&v.head))),
            _ => Plays::Unknown {
                why: WhyUnknown::Uncertain,
            },
        };
        return out(plays, Coverage::FirstAndLast);
    }
    let mut issues = Vec::new();
    if failed(&v.tail) {
        match ff {
            Ffmpeg::DamageAtEnd | Ffmpeg::DamageAtStart => issues.push(Issue::StopsEarly {
                at_seconds: (r.seconds - 1.0).max(0.0),
                missing_seconds: 0.0,
            }),
            _ => {
                return out(
                    Plays::Unknown {
                        why: WhyUnknown::Uncertain,
                    },
                    Coverage::FirstAndLast,
                );
            }
        }
    }
    if r.tracks.iter().any(|t| t.kind == "audio" && !t.decodable) {
        issues.push(Issue::NoSound);
    }
    if too_heavy_for_software(v) {
        issues.push(Issue::NotSmooth { measured_fps: None });
    }
    if let Some(ext) = rename_to {
        issues.push(Issue::NeedsRename {
            to_extension: ext.to_string(),
        });
    }
    let plays = if issues.is_empty() {
        Plays::Yes
    } else {
        Plays::WithIssues { issues }
    };
    out(plays, Coverage::FirstAndLast)
}

/// Pixels per second a software decoder of a long-GOP codec is trusted to keep up with:
/// 3840 × 2160 at 30 frames per second.
pub const SOFTWARE_PIXEL_RATE: f64 = 3840.0 * 2160.0 * 30.0;

/// Long-GOP codecs, whose software decoding is expensive (`avc1`, `hvc1`, `av01`, `vp09`).
fn long_gop(codec: &str) -> bool {
    matches!(
        codec,
        "avc1" | "avc3" | "hvc1" | "hev1" | "dvh1" | "dvhe" | "av01" | "vp09"
    )
}

/// "May not play smoothly", from properties only: this Mac has no hardware decoder for the
/// codec (`VTIsHardwareDecodeSupported`), the codec is long-GOP, and the picture size times
/// the frame rate is above [`SOFTWARE_PIXEL_RATE`]. The same file on the same Mac always gets
/// the same answer, however busy the Mac is.
pub fn too_heavy_for_software(v: &TrackReport) -> bool {
    v.hardware == Some(false)
        && long_gop(&v.codec)
        && v.width * v.height * v.fps > SOFTWARE_PIXEL_RATE
}

/// The Windows Store extension that adds a decoder for a Media Foundation subtype.
fn windows_extension(codec: &str) -> Option<&'static str> {
    match codec {
        "HEVC" | "hvc1" | "hev1" => Some("HEVC Video Extensions"),
        "AV01" | "av01" => Some("AV1 Video Extension"),
        "VP90" | "vp09" => Some("VP9 Video Extensions"),
        _ => None,
    }
}

/// The program that serves as the helper. Set by [`serve_if_asked`] (or [`set_helper`]).
static HELPER: OnceLock<PathBuf> = OnceLock::new();

/// Sets the helper program explicitly (tests).
pub fn set_helper(program: PathBuf) {
    let _ = HELPER.set(program);
}

/// Call first thing in `main`. When the arguments ask for the helper, serves until standard
/// input closes and returns `true`: the caller then exits. Otherwise records this program as
/// the helper and returns `false`.
pub fn serve_if_asked() -> bool {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some(SERVE_ARG) {
        let mode = match args.next().as_deref() {
            Some("pro") => Mode::Pro,
            Some("mf") => Mode::MediaFoundation,
            _ => Mode::Plain,
        };
        serve(mode);
        return true;
    }
    if let Ok(exe) = std::env::current_exe() {
        set_helper(exe);
    }
    false
}

#[derive(Serialize, Deserialize)]
struct Ask {
    path: PathBuf,
}

/// The system engine a helper asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// AVFoundation as any app gets it (macOS).
    Plain,
    /// AVFoundation with the professional readers and decoders (macOS).
    Pro,
    /// Media Foundation (Windows; `super::media_foundation`).
    MediaFoundation,
}

impl Mode {
    fn arg(self) -> &'static str {
        match self {
            Mode::Plain => "plain",
            Mode::Pro => "pro",
            Mode::MediaFoundation => "mf",
        }
    }
}

/// The helper's loop: one [`Ask`] line in, one [`Report`] line out.
// Only macOS and Windows have a player to ask; elsewhere the helper answers "unavailable".
#[cfg_attr(not(any(target_os = "macos", windows)), allow(unused_variables))]
fn serve(mode: Mode) {
    use std::io::{BufRead, Write};
    #[cfg(target_os = "macos")]
    engine::register(mode == Mode::Pro);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let report = match serde_json::from_str::<Ask>(&line) {
            #[cfg(target_os = "macos")]
            Ok(a) if mode != Mode::MediaFoundation => engine::probe(&a.path),
            #[cfg(windows)]
            Ok(a) if mode == Mode::MediaFoundation => super::media_foundation::probe(&a.path),
            Ok(_) => Report {
                error: Some("this system has no such engine".into()),
                ..Report::default()
            },
            Err(e) => Report {
                error: Some(format!("bad request: {e}")),
                ..Report::default()
            },
        };
        let text = serde_json::to_string(&report).unwrap_or_else(|_| "{}".into());
        if writeln!(stdout, "{text}")
            .and_then(|_| stdout.flush())
            .is_err()
        {
            break;
        }
    }
}

/// A running helper.
struct Helper {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
}

impl Helper {
    fn start(program: &Path, mode: Mode) -> Result<Helper, String> {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let mut child = Command::new(program)
            .args([SERVE_ARG, mode.arg()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("the Apple check could not start: {e}"))?;
        let stdin = child.stdin.take().ok_or("no helper input")?;
        let stdout = child.stdout.take().ok_or("no helper output")?;
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in std::io::BufReader::new(stdout).lines() {
                let Ok(l) = l else { break };
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
        Ok(Helper {
            child,
            stdin,
            lines,
        })
    }

    fn ask(&mut self, path: &Path) -> Result<Report, String> {
        use std::io::Write;
        let line = serde_json::to_string(&Ask {
            path: path.to_path_buf(),
        })
        .map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}")
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("the Apple check stopped: {e}"))?;
        match self.lines.recv_timeout(LIMIT) {
            Ok(l) => serde_json::from_str(&l).map_err(|e| format!("unreadable answer: {e}")),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err(format!("timed out after {} s", LIMIT.as_secs()))
            }
            Err(_) => Err("the Apple check stopped (it may have crashed on this file)".into()),
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Idle helpers, per mode. A diagnosis takes one, or starts one when none is idle, and gives
/// it back after a good answer. A helper that failed is dropped (killed).
static IDLE: Mutex<[Vec<Helper>; 3]> = Mutex::new([Vec::new(), Vec::new(), Vec::new()]);

/// Whether a helper program is known (set by [`serve_if_asked`] or [`set_helper`]).
pub fn helper_known() -> bool {
    HELPER.get().is_some()
}

/// Asks the helper of one mode about one file. `None` when no helper program is known.
///
/// A helper that timed out or stopped is asked once more, with a fresh helper: on a busy
/// computer (hundreds of files read at once) one slow answer must not change the result.
pub fn ask(path: &Path, mode: Mode) -> Option<Result<Report, String>> {
    let first = ask_once(path, mode)?;
    if first.is_ok() {
        return Some(first);
    }
    ask_once(path, mode)
}

fn ask_once(path: &Path, mode: Mode) -> Option<Result<Report, String>> {
    let program = HELPER.get()?;
    let slot = mode as usize;
    let idle = IDLE.lock().ok().and_then(|mut i| i[slot].pop());
    let mut h = match idle {
        Some(h) => h,
        None => match Helper::start(program, mode) {
            Ok(h) => h,
            Err(e) => return Some(Err(e)),
        },
    };
    let r = h.ask(path);
    if r.is_ok()
        && let Ok(mut i) = IDLE.lock()
    {
        i[slot].push(h);
    }
    Some(r)
}

/// The extension AVFoundation needs to pick its reader, when the name hides it: a download
/// suffix (`clip.mp4.part`). Returns the extension to link the file as.
pub fn link_extension(d: &crate::diagnose::Diagnosis) -> Option<String> {
    d.download_suffix.as_ref()?;
    d.extension.clone()
}

/// Both Apple results for a file. Probes through a temporary link when the name hides the
/// real extension; never renames the file. `None` on systems without AVFoundation, or when
/// no helper program is known.
pub fn check(
    path: &Path,
    rename_to: Option<&str>,
    vlc: Option<&FamilyResult>,
) -> Option<[FamilyResult; 2]> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    HELPER.get()?;
    let link = rename_to.and_then(|ext| Link::new(path, ext).ok());
    let target = link.as_ref().map_or(path, |l| l.path.as_path());
    let renamed = link.as_ref().and(rename_to);
    let plain = ask(target, Mode::Plain)?;
    let pro = ask(target, Mode::Pro)?;
    Some([
        result(PlayerFamily::Apple, &plain, vlc, renamed),
        result(PlayerFamily::ApplePro, &pro, vlc, renamed),
    ])
}

/// A symbolic link in a fresh temporary folder, removed on drop.
struct Link {
    dir: PathBuf,
    path: PathBuf,
}

impl Link {
    fn new(target: &Path, ext: &str) -> std::io::Result<Link> {
        #[cfg(not(unix))]
        {
            let _ = (target, ext);
            Err(std::io::Error::other("links are used only on macOS"))
        }
        #[cfg(unix)]
        {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("footagefix-link-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("probe.{ext}"));
            std::os::unix::fs::symlink(std::fs::canonicalize(target)?, &path)?;
            Ok(Link { dir, path })
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// The AVFoundation calls. Only the helper process runs them.
#[cfg(target_os = "macos")]
mod engine {
    use std::path::Path;
    use std::time::Instant;

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_av_foundation::{
        AVAsset, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVAssetTrack,
        AVMediaTypeAudio, AVMediaTypeVideo, AVURLAsset,
    };
    use objc2_core_media::{CMFormatDescription, CMTime, CMTimeRange};
    use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

    use super::{Report, Span, TrackReport};

    fn fourcc(code: u32) -> String {
        code.to_be_bytes()
            .iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                }
            })
            .collect()
    }

    /// The pro mode: the professional format readers and decoders, and the supplemental VP9
    /// and AV1 decoders. Process-wide and not undoable, hence one helper per mode.
    pub fn register(pro: bool) {
        if !pro {
            return;
        }
        // SAFETY: plain C calls without arguments that point anywhere.
        unsafe {
            objc2_media_toolbox::MTRegisterProfessionalVideoWorkflowFormatReaders();
            objc2_video_toolbox::VTRegisterProfessionalVideoWorkflowVideoDecoders();
            objc2_video_toolbox::VTRegisterSupplementalVideoDecoderIfAvailable(u32::from_be_bytes(
                *b"vp09",
            ));
            objc2_video_toolbox::VTRegisterSupplementalVideoDecoderIfAvailable(u32::from_be_bytes(
                *b"av01",
            ));
        }
    }

    fn settings(video: bool) -> Retained<NSDictionary<NSString, AnyObject>> {
        // Decoded pictures in 32-bit BGRA; decoded sound as linear PCM.
        let (key, value) = if video {
            ("PixelFormatType", u32::from_be_bytes(*b"BGRA"))
        } else {
            ("AVFormatIDKey", u32::from_be_bytes(*b"lpcm"))
        };
        let k = NSString::from_str(key);
        let v: Retained<AnyObject> =
            Retained::into_super(Retained::into_super(NSNumber::new_u32(value))).into();
        NSDictionary::from_retained_objects(&[&*k], &[v])
    }

    fn describe(e: &objc2_foundation::NSError) -> String {
        format!("{} {}: {}", e.domain(), e.code(), e.localizedDescription())
    }

    /// Decodes `range` of `track`.
    fn decode(asset: &AVAsset, track: &AVAssetTrack, range: CMTimeRange, video: bool) -> Span {
        let started = Instant::now();
        // SAFETY: AVFoundation calls on objects this function owns; an Objective-C exception
        // is caught by the caller.
        let (frames, error) = unsafe {
            let seconds = range.duration.seconds();
            let _ = seconds;
            match AVAssetReader::assetReaderWithAsset_error(asset) {
                Err(e) => (0, Some(describe(&e))),
                Ok(reader) => {
                    let out =
                        AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                            track,
                            Some(&settings(video)),
                        );
                    out.setAlwaysCopiesSampleData(false);
                    if !reader.canAddOutput(&out) {
                        (0, Some("cannot add a reader output".into()))
                    } else {
                        reader.addOutput(&out);
                        reader.setTimeRange(range);
                        if !reader.startReading() {
                            (
                                0,
                                Some(
                                    reader
                                        .error()
                                        .map_or("cannot start reading".into(), |e| describe(&e)),
                                ),
                            )
                        } else {
                            let mut n = 0;
                            while out.copyNextSampleBuffer().is_some() {
                                n += 1;
                            }
                            let e = (reader.status() == AVAssetReaderStatus::Failed)
                                .then(|| reader.error().map_or("failed".into(), |e| describe(&e)));
                            (n, e)
                        }
                    }
                }
            }
        };
        Span {
            frames,
            error,
            ms: started.elapsed().as_millis() as u64,
            // SAFETY: a plain C call on a value.
            seconds: unsafe { range.duration.seconds() },
        }
    }

    fn caught(f: impl FnOnce() -> Span) -> Span {
        objc2::exception::catch(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|e| Span {
            error: Some(format!(
                "exception: {}",
                e.map(|e| e.to_string()).unwrap_or_default()
            )),
            ..Span::default()
        })
    }

    pub fn probe(path: &Path) -> Report {
        objc2::rc::autoreleasepool(|_| {
            objc2::exception::catch(std::panic::AssertUnwindSafe(|| probe_inner(path)))
                .unwrap_or_else(|e| Report {
                    error: Some(format!(
                        "exception: {}",
                        e.map(|e| e.to_string()).unwrap_or_default()
                    )),
                    ..Report::default()
                })
        })
    }

    fn probe_inner(path: &Path) -> Report {
        let mut r = Report::default();
        // SAFETY: AVFoundation calls on objects this function owns.
        unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
            r.playable = asset.isPlayable();
            let d = asset.duration().seconds();
            r.seconds = if d.is_finite() { d } else { 0.0 };
            let tracks = asset.tracks();
            r.opened = !tracks.is_empty();
            if !r.opened {
                r.error = Some(if r.playable {
                    "no tracks".into()
                } else {
                    "cannot open".into()
                });
            }
            let video = AVMediaTypeVideo.expect("AVMediaTypeVideo");
            let audio = AVMediaTypeAudio.expect("AVMediaTypeAudio");
            for t in tracks.iter() {
                let mt = t.mediaType();
                let is_v = *mt == *video;
                let is_a = *mt == *audio;
                let code = t.formatDescriptions().firstObject().map(|o| {
                    // A format description is a CoreFoundation object in an NSArray.
                    let d = &*(Retained::as_ptr(&o) as *const CMFormatDescription);
                    d.media_sub_type()
                });
                let mut tr = TrackReport {
                    kind: if is_v {
                        "video".into()
                    } else if is_a {
                        "audio".into()
                    } else {
                        mt.to_string()
                    },
                    codec: code.map(fourcc).unwrap_or_default(),
                    decodable: t.isDecodable(),
                    fps: t.nominalFrameRate() as f64,
                    width: if is_v {
                        t.naturalSize().width.abs()
                    } else {
                        0.0
                    },
                    height: if is_v {
                        t.naturalSize().height.abs()
                    } else {
                        0.0
                    },
                    hardware: (is_v && code.is_some()).then(|| {
                        objc2_video_toolbox::VTIsHardwareDecodeSupported(code.unwrap_or(0))
                    }),
                    head: None,
                    tail: None,
                };
                if (is_v || is_a) && tr.decodable {
                    let range = t.timeRange();
                    let start = range.start.seconds();
                    let total = range.duration.seconds();
                    let one = total.clamp(0.0, 1.0);
                    let at = |s: f64, len: f64| CMTimeRange {
                        start: CMTime::with_seconds(s, 600),
                        duration: CMTime::with_seconds(len, 600),
                    };
                    tr.head = Some(caught(|| decode(&asset, &t, at(start, one), is_v)));
                    tr.tail = Some(caught(|| {
                        decode(&asset, &t, at(start + total - one, one), is_v)
                    }));
                }
                r.tracks.push(tr);
            }
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(frames: u64, error: Option<&str>) -> Option<Span> {
        Some(Span {
            frames,
            error: error.map(str::to_string),
            ms: 100,
            seconds: 1.0,
        })
    }

    fn video(codec: &str, decodable: bool, head: Option<Span>, tail: Option<Span>) -> TrackReport {
        TrackReport {
            kind: "video".into(),
            codec: codec.into(),
            decodable,
            fps: 30.0,
            width: 1920.0,
            height: 1080.0,
            hardware: Some(true),
            head,
            tail,
        }
    }

    fn opened(tracks: Vec<TrackReport>) -> Result<Report, String> {
        Ok(Report {
            opened: true,
            playable: true,
            error: None,
            seconds: 2.0,
            tracks,
        })
    }

    fn vlc(plays: Plays) -> FamilyResult {
        FamilyResult {
            family: PlayerFamily::VlcClass,
            plays,
            source: Source::Measured {
                probe: Probe::Ffmpeg,
                coverage: Coverage::FirstAndLast,
                os: "macos".into(),
                probe_version: 1,
            },
        }
    }

    fn plays(r: &Result<Report, String>, ff: Option<Plays>) -> Plays {
        let v = ff.map(vlc);
        result(PlayerFamily::Apple, r, v.as_ref(), None).plays
    }

    #[test]
    fn a_failure_is_damage_only_when_ffmpeg_agrees() {
        let clean = || Some(Plays::Yes);
        let damaged = || {
            Some(Plays::No {
                reason: Reason::Damage("Invalid NAL unit size".into()),
            })
        };
        let good = opened(vec![video("avc1", true, span(30, None), span(30, None))]);
        assert_eq!(plays(&good, clean()), Plays::Yes);

        let bad_start = opened(vec![video(
            "avc1",
            true,
            span(0, Some("Cannot Decode")),
            span(30, None),
        )]);
        assert!(matches!(
            plays(&bad_start, damaged()),
            Plays::No {
                reason: Reason::Damage(_)
            }
        ));
        // ffmpeg decodes it: not damage, not "won't play".
        assert!(matches!(plays(&bad_start, clean()), Plays::Unknown { .. }));

        // The end fails but ffmpeg is clean: unknown.
        let bad_end = opened(vec![video(
            "av01",
            true,
            span(30, None),
            span(0, Some("Cannot Decode")),
        )]);
        assert!(matches!(plays(&bad_end, clean()), Plays::Unknown { .. }));
        let cut = Some(Plays::WithIssues {
            issues: vec![Issue::Glitches {
                spans: vec![(1.0, 2.0)],
            }],
        });
        assert!(matches!(
            plays(&bad_end, cut),
            Plays::WithIssues { ref issues } if matches!(issues[..], [Issue::StopsEarly { .. }])
        ));
    }

    #[test]
    fn a_missing_codec_or_reader_is_not_damage() {
        let hev1 = opened(vec![video("hev1", false, None, None)]);
        assert_eq!(
            plays(&hev1, Some(Plays::Yes)),
            Plays::No {
                reason: Reason::LabelNotAccepted("hev1".into())
            }
        );
        let vp9 = opened(vec![video("vp09", false, None, None)]);
        assert_eq!(
            plays(&vp9, Some(Plays::Yes)),
            Plays::No {
                reason: Reason::CodecNotSupported("vp09".into())
            }
        );
        let mkv = Ok(Report {
            error: Some("cannot open".into()),
            ..Report::default()
        });
        assert!(matches!(
            plays(&mkv, Some(Plays::Yes)),
            Plays::No {
                reason: Reason::ContainerNotSupported(_)
            }
        ));
        assert!(matches!(plays(&mkv, None), Plays::Unknown { .. }));
        // Opens, but lists only the sound (HEVC in a transport stream).
        let ts = opened(vec![TrackReport {
            kind: "audio".into(),
            codec: "aac ".into(),
            decodable: true,
            ..TrackReport::default()
        }]);
        assert_eq!(
            plays(&ts, Some(Plays::Yes)),
            Plays::WithIssues {
                issues: vec![Issue::NoPicture]
            }
        );
    }

    #[test]
    fn a_crashed_or_slow_helper_is_unknown() {
        let crashed: Result<Report, String> = Err("the Apple check stopped".into());
        assert!(matches!(
            plays(&crashed, Some(Plays::Yes)),
            Plays::Unknown {
                why: WhyUnknown::ToolCannotCheck(_)
            }
        ));
        let slow: Result<Report, String> = Err("timed out after 30 s".into());
        assert_eq!(
            plays(&slow, Some(Plays::Yes)),
            Plays::Unknown {
                why: WhyUnknown::TimedOut
            }
        );
    }

    /// The desk's bug: byte-identical clips, one read while hundreds of others were read at
    /// once, so its first second took longer to decode. The answer must not change.
    #[test]
    fn decode_time_never_changes_the_result() {
        let report = |ms: u64| {
            let mut head = span(60, None);
            head.as_mut().unwrap().ms = ms;
            let mut v = video("hvc1", true, head, span(60, None));
            (v.width, v.height, v.fps) = (3840.0, 2160.0, 59.94);
            opened(vec![v])
        };
        let calm = plays(&report(400), Some(Plays::Yes));
        assert_eq!(calm, Plays::Yes);
        for ms in [0, 1050, 2500, 29_000] {
            assert_eq!(plays(&report(ms), Some(Plays::Yes)), calm, "{ms} ms");
        }
    }

    #[test]
    fn not_smooth_comes_from_codec_size_and_rate() {
        let r = |codec: &str, hw: Option<bool>, w: f64, h: f64, fps: f64| {
            let mut v = video(codec, true, span(30, None), span(30, None));
            (v.hardware, v.width, v.height, v.fps) = (hw, w, h, fps);
            plays(&opened(vec![v]), Some(Plays::Yes))
        };
        let not_smooth = Plays::WithIssues {
            issues: vec![Issue::NotSmooth { measured_fps: None }],
        };
        // No hardware decoder, long-GOP, above 4K30: not smooth.
        assert_eq!(r("av01", Some(false), 3840.0, 2160.0, 60.0), not_smooth);
        assert_eq!(r("hvc1", Some(false), 5120.0, 2700.0, 50.0), not_smooth);
        // A hardware decoder, a small picture, an intra codec, or no answer: plays.
        assert_eq!(r("av01", Some(true), 3840.0, 2160.0, 60.0), Plays::Yes);
        assert_eq!(r("av01", Some(false), 1920.0, 1080.0, 60.0), Plays::Yes);
        assert_eq!(r("av01", Some(false), 3840.0, 2160.0, 30.0), Plays::Yes);
        assert_eq!(r("apcn", Some(false), 3840.0, 2160.0, 60.0), Plays::Yes);
        assert_eq!(r("av01", None, 3840.0, 2160.0, 60.0), Plays::Yes);
    }
}
