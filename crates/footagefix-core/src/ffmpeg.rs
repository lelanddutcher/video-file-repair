//! Optional checks with `ffmpeg`.
//!
//! FootageFix never needs ffmpeg to repair a file. When ffmpeg is found, the diagnosis asks it
//! whether the first frame decodes, and the scorer counts decode errors in each candidate.
//! ffmpeg runs as a separate program; nothing links to it.
//!
//! Where ffmpeg and ffprobe come from, first match wins ([`find_ffmpeg`]):
//!
//! 1. The file named by `FOOTAGEFIX_FFMPEG` (or `FOOTAGEFIX_FFPROBE`).
//! 2. The bundled copy, in the folder set with [`set_bundled_dir`]. The desktop app ships its
//!    own LGPL build there (`docs/dev/ffmpeg-bundling.md`). The CLI never sets it.
//! 3. The first match on `PATH`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

/// Environment variable that names the `ffmpeg` program to use.
pub const FFMPEG_ENV: &str = "FOOTAGEFIX_FFMPEG";
/// Environment variable that names the `ffprobe` program to use.
pub const FFPROBE_ENV: &str = "FOOTAGEFIX_FFPROBE";

/// Where a tool was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSource {
    /// `FOOTAGEFIX_FFMPEG` or `FOOTAGEFIX_FFPROBE`.
    Env,
    /// The copy that ships with the app.
    Bundled,
    /// The system `PATH`.
    Path,
}

/// A located `ffmpeg` or `ffprobe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tool {
    pub path: PathBuf,
    pub source: ToolSource,
}

static BUNDLED_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Sets the folder that holds the bundled `ffmpeg` and `ffprobe` (the app's executable folder).
/// Call once at start-up; later calls are ignored and return `false`.
pub fn set_bundled_dir(dir: PathBuf) -> bool {
    BUNDLED_DIR.set(dir).is_ok()
}

/// The folder set with [`set_bundled_dir`], if any.
pub fn bundled_dir() -> Option<&'static Path> {
    BUNDLED_DIR.get().map(PathBuf::as_path)
}

static DISABLED: AtomicBool = AtomicBool::new(false);

/// Turns ffmpeg and ffprobe off for the rest of the process: every lookup returns `None`, so
/// nothing runs them. Private diagnosis (`footagefix diagnose --private`) calls it first.
/// It cannot be undone.
pub fn disable() {
    DISABLED.store(true, Ordering::Relaxed);
}

/// True after [`disable`].
pub fn disabled() -> bool {
    DISABLED.load(Ordering::Relaxed)
}

/// `ffmpeg`, by the lookup order in the module docs. `None` after [`disable`].
pub fn find_ffmpeg() -> Option<Tool> {
    if disabled() {
        return None;
    }
    locate(
        "ffmpeg",
        std::env::var_os(FFMPEG_ENV),
        bundled_dir(),
        std::env::var_os("PATH"),
    )
}

/// `ffprobe`, by the lookup order in the module docs. `None` after [`disable`].
pub fn find_ffprobe() -> Option<Tool> {
    if disabled() {
        return None;
    }
    locate(
        "ffprobe",
        std::env::var_os(FFPROBE_ENV),
        bundled_dir(),
        std::env::var_os("PATH"),
    )
}

/// The `ffmpeg` program to run, or `None` when there is none.
pub fn ffmpeg_path() -> Option<PathBuf> {
    find_ffmpeg().map(|t| t.path)
}

/// The `ffprobe` program to run, or `None` when there is none.
pub fn ffprobe_path() -> Option<PathBuf> {
    find_ffprobe().map(|t| t.path)
}

/// The lookup order, with its inputs passed in so tests need no global state. `name` has no
/// `.exe`; it is added on Windows. An override that is empty or names no file is skipped.
fn locate(
    name: &str,
    env_override: Option<OsString>,
    bundled: Option<&Path>,
    path_var: Option<OsString>,
) -> Option<Tool> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let found = |path: PathBuf, source| path.is_file().then_some(Tool { path, source });
    env_override
        .filter(|v| !v.is_empty())
        .and_then(|v| found(PathBuf::from(v), ToolSource::Env))
        .or_else(|| bundled.and_then(|d| found(d.join(&file), ToolSource::Bundled)))
        .or_else(|| {
            path_var.and_then(|paths| {
                std::env::split_paths(&paths).find_map(|d| found(d.join(&file), ToolSource::Path))
            })
        })
}

/// The error text of a check stopped through its `cancel` flag.
pub const CANCELLED: &str = "cancelled";

/// Files at or below this size are decoded completely; larger files are sampled.
pub const FULL_DECODE_LIMIT: u64 = 2_000_000_000;

/// Runs `cmd` and waits at most `timeout`. Kills it on timeout.
pub fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output, String> {
    run_until(cmd, timeout, None)
}

/// Like [`run_with_timeout`], and also kills the program as soon as `cancel` is set.
pub fn run_until(
    cmd: &mut Command,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<Output, String> {
    run_with_input(cmd, None, timeout, cancel)
}

/// Keeps Windows from opening a console window for a program that the app starts. The app has no
/// console of its own that the program could use.
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(cmd, CREATE_NO_WINDOW);
    }
    cmd
}

/// [`run_until`] with bytes for the program's standard input.
fn run_with_input(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<Output, String> {
    let mut child = no_window(cmd)
        .stdin(match input {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {:?}: {e}", cmd.get_program()))?;
    // A program that stops early closes the pipe: the write error says nothing new.
    if let (Some(bytes), Some(mut pipe)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut pipe, &bytes);
        });
    }
    // Read stderr on a thread so a chatty decoder cannot fill the pipe and stall.
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr.as_mut() {
            let _ = std::io::Read::read_to_end(s, &mut buf);
        }
        buf
    });
    let mut stdout = child.stdout.take();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stdout.as_mut() {
            let _ = std::io::Read::read_to_end(s, &mut buf);
        }
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {} s", timeout.as_secs()));
            }
            Ok(None) if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CANCELLED.into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("cannot wait for ffmpeg: {e}")),
        }
    };
    Ok(Output {
        status,
        stdout: out_reader.join().unwrap_or_default(),
        stderr: reader.join().unwrap_or_default(),
    })
}

/// How much of a file a decode check covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecodeCoverage {
    /// Every frame of every stream.
    Full,
    /// Short pieces at 10 %, 50 % and 90 % of the duration, and the last 2 seconds.
    Sampled,
    /// The first video frame only.
    FirstFrame,
}

/// What one line of ffmpeg's error output means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineClass {
    /// This ffmpeg cannot check the file: no decoder for its codec, no reader for its
    /// container. Says nothing about the file.
    CannotCheck,
    /// The data is broken: a decoder met bytes that are not a valid frame, or the file ends
    /// early.
    Damage,
    /// Noise that does not change what plays: time stamps, unknown side data.
    Harmless,
    /// Not in any list. The diagnosis treats it as "not known"; the scorer as damage.
    Unknown,
}

/// Sorts one line of ffmpeg's `-v error` output. The lists grow as new messages are seen.
pub fn classify_line(line: &str) -> LineClass {
    let l = line.to_ascii_lowercase();
    const CANNOT: [&str; 9] = [
        "no decoder found",
        "decoder not found",
        "unknown decoder",
        "codec not currently supported",
        "unsupported codec",
        "could not find codec parameters",
        "function not implemented",
        "error opening input: invalid data found when processing input",
        "no such filter",
    ];
    const DAMAGE: [&str; 25] = [
        "invalid nal unit size",
        "error while decoding",
        "partial file",
        "moov atom not found",
        "file ended prematurely",
        "corrupt",
        "concealing",
        "missing picture in access unit",
        "error splitting the input into nal units",
        "no frame!",
        "decode_slice_header error",
        "non-existing pps",
        "non-existing sps",
        "invalid data found when processing input",
        "stream ends prematurely",
        "invalid sample size",
        "packet too small",
        "error submitting packet to decoder",
        "invalid frame size",
        "truncated",
        "damaged",
        "mvs not available",
        // Matroska: a hole where an element should start, or one that runs past its parent.
        "invalid as first byte of an ebml number",
        "exceeds containing master element",
        // Windows Media and other MPEG-4 family decoders: "Error at MB: 313".
        "error at mb",
    ];
    const HARMLESS: [&str; 7] = [
        "non-monotonic dts",
        "non monotonically increasing dts",
        "timestamps are unset",
        "unknown side data",
        "pts has no value",
        "invalid timestamps",
        // The stream tells the decoder to forget a picture that is not there any more. After a
        // gap this is normal, and the pictures are right.
        "mmco: unref short failure",
    ];
    // Lines that follow a "cannot check" line and only report its consequence.
    const ECHO: [&str; 4] = [
        "error opening output file",
        "error opening output files",
        "error opening input file",
        "error opening input files",
    ];
    if CANNOT.iter().any(|p| l.contains(p)) {
        LineClass::CannotCheck
    } else if ECHO.iter().any(|p| l.contains(p)) || HARMLESS.iter().any(|p| l.contains(p)) {
        LineClass::Harmless
    } else if DAMAGE.iter().any(|p| l.contains(p)) {
        LineClass::Damage
    } else {
        LineClass::Unknown
    }
}

/// Messages a decoder prints when it starts at a seek point that is not a keyframe: it lacks
/// the frames the first pictures refer to. They are expected at the start of a decode that
/// seeks (the last-seconds check) in a stream without a keyframe index, and say nothing about
/// the file there.
pub fn is_seek_noise(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    [
        "co located pocs unavailable",
        "mmco: unref short failure",
        "reference picture missing",
        "missing reference picture",
        "could not find ref with poc",
        "error constructing the frame rps",
        // H.264 before the next parameter sets arrive.
        "non-existing pps",
        "sps_id",
        "no frame!",
        "decode_slice_header error",
        // Sound: a seek can land inside an Opus packet.
        "error parsing opus packet header",
    ]
    .iter()
    .any(|p| l.contains(p))
}

/// What a set of ffmpeg error lines says about the file, most telling first: any "cannot
/// check" line wins (the rest echo it), then damage, then unknown, else nothing wrong.
pub fn classify_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<LineClass> {
    let mut worst: Option<LineClass> = None;
    for l in lines {
        let c = classify_line(l);
        if rank(Some(c)) > rank(worst) {
            worst = Some(c);
        }
    }
    worst.filter(|c| *c != LineClass::Harmless)
}

/// Result of decoding a file with ffmpeg.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DecodeCheck {
    pub coverage: DecodeCoverage,
    /// Lines ffmpeg printed at level `error`.
    pub errors: u32,
    /// The first error line, for the report.
    pub first_error: Option<String>,
    /// ffmpeg could not open the file at all.
    pub open_failed: bool,
    /// Video frames ffmpeg output (full decode only).
    pub frames: Option<u64>,
    /// What the error lines mean ([`classify_lines`]); `None` when there were none or all
    /// were harmless.
    pub class: Option<LineClass>,
    /// The first line of the deciding class, for the report.
    pub deciding_line: Option<String>,
    /// Lines that mean damage, or that nobody has sorted yet ([`classify_line`]). Harmless
    /// lines and "cannot check" lines are not counted. The scorer counts these.
    pub damage: u32,
    /// Where those lines came from, in seconds of the file, merged: about half a second either
    /// side of the decoder's position when it printed them.
    pub spans: Vec<(f64, f64)>,
}

/// Keys ffmpeg's `-progress` output writes, one `key=value` per line. ffmpeg pads some values
/// on the left (`speed= 9.3x` below ten times real time, `bitrate= 812.4kbits/s`).
fn is_progress_line(l: &str) -> bool {
    l.split_once('=').is_some_and(|(k, v)| {
        !k.is_empty()
            && k.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            && !v.trim_start().contains(' ')
    })
}

/// Reads stderr with `-progress pipe:2` mixed in: the error lines, each with the decoder's
/// position (seconds) when it was printed, and the last frame count.
fn progress_and_errors(text: &str) -> (Vec<(f64, String)>, Option<u64>) {
    let mut at = 0.0;
    let mut frames = None;
    let mut errors = Vec::new();
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        if is_progress_line(l) {
            let (k, v) = l.split_once('=').unwrap_or_default();
            match k {
                "out_time_us" | "out_time_ms" => {
                    if let Ok(us) = v.parse::<i64>() {
                        at = (us.max(0) as f64) / 1e6;
                    }
                }
                "frame" => frames = v.parse().ok(),
                _ => {}
            }
        } else {
            errors.push((at, l.to_string()));
        }
    }
    (errors, frames)
}

/// The damage lines and their merged time spans.
fn damage_spans(errors: &[(f64, String)]) -> (u32, Vec<(f64, f64)>) {
    let mut n = 0;
    let mut spans: Vec<(f64, f64)> = Vec::new();
    for (t, l) in errors {
        if !matches!(classify_line(l), LineClass::Damage | LineClass::Unknown) {
            continue;
        }
        n += 1;
        let (a, b) = ((t - 0.5).max(0.0), t + 0.5);
        match spans.last_mut() {
            Some(s) if a <= s.1 => s.1 = s.1.max(b),
            _ => spans.push((a, b)),
        }
    }
    (n, spans)
}

fn classify_output(out: &Output) -> (Option<LineClass>, Option<String>) {
    let text = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let class = classify_lines(lines.iter().copied());
    let line = class.and_then(|c| {
        lines
            .iter()
            .find(|l| classify_line(l) == c)
            .map(|l| l.to_string())
    });
    (class, line)
}

fn count_errors(out: &Output) -> (u32, Option<String>) {
    let text = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    (lines.len() as u32, lines.first().map(|l| l.to_string()))
}

fn ffmpeg_cmd(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    c.args(["-nostdin", "-hide_banner", "-v", "error"]);
    c
}

/// Decodes the first video frame. `None` when ffmpeg is not installed, or when the check
/// could not finish (it timed out, or ffmpeg could not start): a check that did not run says
/// nothing about the file.
pub fn first_frame(path: &Path) -> Option<DecodeCheck> {
    first_frame_within(path, Duration::from_secs(20))
}

/// [`first_frame`] with its own time limit.
pub fn first_frame_within(path: &Path, timeout: Duration) -> Option<DecodeCheck> {
    let ffmpeg = ffmpeg_path()?;
    let out = run_with_timeout(
        ffmpeg_cmd(&ffmpeg).arg("-i").arg(path).args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-f",
            "null",
            "-",
        ]),
        timeout,
    );
    // A busy computer or a slow drive can make the check time out. That is not a verdict:
    // reading the file as damaged here turned healthy files into "Unsupported" before they
    // were really read.
    let o = out.ok()?;
    let (errors, first_error) = count_errors(&o);
    let (class, deciding_line) = classify_output(&o);
    Some(DecodeCheck {
        coverage: DecodeCoverage::FirstFrame,
        errors,
        first_error,
        open_failed: !o.status.success(),
        frames: None,
        class,
        deciding_line,
        damage: 0,
        spans: Vec::new(),
    })
}

/// What decoding a few raw frames says about their picture settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureCheck {
    pub errors: u32,
    /// Blocks the frames did not fill (H.264 only: the decoder says how many it made up).
    pub missing_blocks: u32,
}

/// Decodes a raw H.264 or HEVC stream (parameter sets, then frames) from memory. `None` without
/// ffmpeg, after `timeout`, or when cancelled.
pub fn picture_check(
    hevc: bool,
    stream: Vec<u8>,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<PictureCheck> {
    let mut cmd = Command::new(ffmpeg_path()?);
    // "level" puts `[error]` or `[info]` in front of each message.
    cmd.args(["-hide_banner", "-v", "level+info", "-threads", "1"])
        .args(["-f", if hevc { "hevc" } else { "h264" }, "-i", "pipe:0"])
        .args(["-map", "0:v:0", "-f", "null", "-"]);
    let out = run_with_input(&mut cmd, Some(stream), timeout, Some(cancel)).ok()?;
    Some(count_picture_errors(&out))
}

/// [`picture_check`], and the brightness of each picture as `side` by `side` points, one byte each,
/// in display order. At most [`SMALL_FRAMES`] pictures.
pub fn picture_check_with_view(
    hevc: bool,
    stream: Vec<u8>,
    side: usize,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<(PictureCheck, Vec<u8>)> {
    let mut cmd = Command::new(ffmpeg_path()?);
    cmd.args([
        "-hide_banner",
        "-nostats",
        "-v",
        "level+info",
        "-threads",
        "1",
    ])
    .args(["-f", if hevc { "hevc" } else { "h264" }, "-i", "pipe:0"])
    .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
    .args([
        "-vf",
        &format!("scale={side}:{side}:flags=area,format=gray"),
    ])
    .args(["-frames:v", &SMALL_FRAMES.to_string()])
    .args(["-c:v", "rawvideo", "-f", "image2pipe", "-"]);
    let out = run_with_input(&mut cmd, Some(stream), timeout, Some(cancel)).ok()?;
    Some((count_picture_errors(&out), out.stdout))
}

fn count_picture_errors(out: &Output) -> PictureCheck {
    let mut c = PictureCheck {
        errors: !out.status.success() as u32,
        missing_blocks: 0,
    };
    for l in String::from_utf8_lossy(&out.stderr).lines() {
        if l.contains("monotonic") {
            // Raw frames carry no times. From about 120 frames a second on, two of them get the
            // same one, and the output complains. That says nothing about the pictures.
        } else if l.contains("[error]") || l.contains("[fatal]") {
            c.errors += 1;
        } else if let Some(n) = l
            .split("concealing ")
            .nth(1)
            .and_then(|r| r.split(' ').next()?.parse::<u32>().ok())
        {
            c.missing_blocks = c.missing_blocks.max(n);
        }
    }
    c
}

/// Where the decoder first loses its place in the first picture, from [`first_break`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Break {
    /// Column and row of the block of 16 by 16 points.
    At(u32, u32),
    /// It says nothing.
    Nowhere,
    /// The picture cannot be read at all.
    Unreadable,
}

/// Decodes the first picture of a raw H.264 stream and says where it breaks.
pub fn first_break(stream: Vec<u8>, timeout: Duration, cancel: &AtomicBool) -> Break {
    let Some(ffmpeg) = ffmpeg_path() else {
        return Break::Unreadable;
    };
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-v", "error", "-threads", "1"])
        .args(["-f", "h264", "-i", "pipe:0", "-map", "0:v:0"])
        .args(["-frames:v", "1", "-f", "null", "-"]);
    let Ok(out) = run_with_input(&mut cmd, Some(stream), timeout, Some(cancel)) else {
        return Break::Unreadable;
    };
    let text = String::from_utf8_lossy(&out.stderr);
    // "error while decoding MB 45 0, bytestream 1234"
    let place = text.split("error while decoding MB ").nth(1).and_then(|r| {
        let mut n = r.split([' ', ',']);
        Some((n.next()?.parse().ok()?, n.next()?.parse().ok()?))
    });
    match place {
        Some((x, y)) => Break::At(x, y),
        None if text.trim().is_empty() && out.status.success() => Break::Nowhere,
        None => Break::Unreadable,
    }
}

/// The first picture of a raw stream, from [`first_picture`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstPicture {
    /// The planes as the decoder left them, in its own pixel format.
    Raw(Vec<u8>),
    /// This ffmpeg cannot write raw pictures.
    NoRaw,
    /// No picture came out.
    Nothing,
}

/// Decodes the first picture of a raw H.264 or HEVC stream (parameter sets, then frames).
pub fn first_picture(
    hevc: bool,
    stream: Vec<u8>,
    timeout: Duration,
    cancel: &AtomicBool,
) -> FirstPicture {
    let Some(ffmpeg) = ffmpeg_path() else {
        return FirstPicture::NoRaw;
    };
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-v", "error", "-threads", "1"])
        .args(["-f", if hevc { "hevc" } else { "h264" }, "-i", "pipe:0"])
        .args(["-map", "0:v:0", "-frames:v", "1", "-c:v", "rawvideo"])
        .args(["-f", "image2pipe", "-"]);
    match run_with_input(&mut cmd, Some(stream), timeout, Some(cancel)) {
        Ok(o) if !o.stdout.is_empty() => FirstPicture::Raw(o.stdout),
        Ok(o) if String::from_utf8_lossy(&o.stderr).contains("Unknown encoder") => {
            FirstPicture::NoRaw
        }
        _ => FirstPicture::Nothing,
    }
}

/// Most pictures [`small_pictures`] gives.
pub const SMALL_FRAMES: usize = 160;

/// Width of the pictures [`small_pictures`] gives.
pub const SMALL_WIDTH: u32 = 320;

/// How a player shows the numbers in a picture, as the settings say: the whole colour description
/// (black level, matrix, primaries, brightness curve, field order) and the shape of a pixel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown(pub String);

impl Shown {
    /// From the line with which ffmpeg describes a video stream:
    /// "Video: h264 (High), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 25 fps".
    fn read(line: &str) -> Shown {
        let Some(rest) = line.split(" Video: ").nth(1) else {
            return Shown::default();
        };
        // The parts at the outer level, without the commas inside brackets.
        let mut parts: Vec<String> = vec![String::new()];
        let mut depth = 0i32;
        for c in rest.chars() {
            match c {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                _ => {}
            }
            if c == ',' && depth == 0 {
                parts.push(String::new());
            } else {
                parts.last_mut().unwrap().push(c);
            }
        }
        let colour = parts.get(1).map_or("", |p| p.trim());
        let shape = (parts.get(2))
            .and_then(|p| p.split_once('['))
            .map_or("", |(_, s)| s.trim_end_matches(']').trim());
        Shown(format!("{colour} {shape}").trim().to_string())
    }
}

/// What [`small_pictures`] gives.
pub struct Small {
    pub size: (usize, usize),
    /// One byte for each point: the brightness plane and then the two colour planes at half size, picture
    /// after picture.
    pub raw: Vec<u8>,
    pub shown: Shown,
}

/// Decodes a raw H.264 or HEVC stream into small pictures, in display order. `size` is the size of the
/// recording's pictures. `None` when this ffmpeg cannot do it.
pub fn small_pictures(
    hevc: bool,
    stream: Vec<u8>,
    size: (u32, u32),
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<Small> {
    let w = SMALL_WIDTH.min(size.0) & !1;
    // A stated size can be anything: no picture taller than four times its width.
    let h =
        ((size.1 as u64 * w as u64 / size.0.max(1) as u64).min(4 * w as u64) as u32).max(2) & !1;
    if w < 2 {
        return None;
    }
    let mut cmd = Command::new(ffmpeg_path()?);
    cmd.args(["-hide_banner", "-nostats", "-v", "info", "-threads", "1"])
        .args(["-f", if hevc { "hevc" } else { "h264" }, "-i", "pipe:0"])
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-vf", &format!("scale={w}:{h}:flags=area,format=yuv420p")])
        .args(["-frames:v", &SMALL_FRAMES.to_string()])
        .args(["-c:v", "rawvideo", "-f", "image2pipe", "-"]);
    let out = run_with_input(&mut cmd, Some(stream), timeout, Some(cancel)).ok()?;
    // The first such line describes the input, the next one the output.
    let text = String::from_utf8_lossy(&out.stderr);
    let line = text.lines().find(|l| l.contains(" Video: ")).unwrap_or("");
    (!out.stdout.is_empty()).then(|| Small {
        size: (w as usize, h as usize),
        shown: Shown::read(line),
        raw: out.stdout,
    })
}

/// Errors while decoding the first `seconds` of a small file, for choosing between codec
/// settings. Gives up after `timeout` (a wrong setting can make the decoder crawl): then, or
/// when the file does not open, `Some(u32::MAX)`. `None` without ffmpeg.
pub fn quick_errors(
    path: &Path,
    seconds: f64,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<u32> {
    let ffmpeg = ffmpeg_path()?;
    let out = run_until(
        ffmpeg_cmd(&ffmpeg)
            .arg("-i")
            .arg(path)
            .args(["-t", &format!("{seconds:.2}")])
            .args(["-map", "0:v?", "-map", "0:a?", "-f", "null", "-"]),
        timeout,
        Some(cancel),
    );
    Some(match out {
        Ok(o) if o.status.success() => count_errors(&o).0,
        _ => u32::MAX,
    })
}

/// Seconds that the check of a larger file plays: four pieces of 2 s.
pub const SAMPLED_SECONDS: f64 = 8.0;

/// Decodes a candidate: the whole file when it is at most [`FULL_DECODE_LIMIT`] bytes (or
/// `full` is set), else samples. `duration` is the video duration in seconds (for sampling).
/// `None` when ffmpeg is not installed.
pub fn decode_check(path: &Path, duration: f64, full: bool) -> Option<DecodeCheck> {
    decode_check_until(path, duration, full, None)
}

/// [`decode_check`] that stops when `cancel` is set. A stopped check has `open_failed` set
/// and [`CANCELLED`] as its `first_error`.
pub fn decode_check_until(
    path: &Path,
    duration: f64,
    full: bool,
    cancel: Option<&AtomicBool>,
) -> Option<DecodeCheck> {
    let c = decode_check_with(path, duration, full, true, cancel)?;
    // An audio codec this ffmpeg has no decoder for (Apple `apac`) is not damage: check the
    // video alone then.
    if c.open_failed
        && c.first_error
            .as_deref()
            .is_some_and(|e| e.contains("no decoder found"))
    {
        return decode_check_with(path, duration, full, false, cancel);
    }
    Some(c)
}

fn decode_check_with(
    path: &Path,
    duration: f64,
    full: bool,
    audio: bool,
    cancel: Option<&AtomicBool>,
) -> Option<DecodeCheck> {
    let ffmpeg = ffmpeg_path()?;
    let audio_map: &[&str] = if audio { &["-map", "0:a?"] } else { &[] };
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if full || size <= FULL_DECODE_LIMIT || duration <= 10.0 {
        // Progress into the same stream as the errors, so each error has a position.
        let out = run_until(
            ffmpeg_cmd(&ffmpeg)
                .args(["-stats_period", "0.25"])
                .arg("-i")
                .arg(path)
                .args(["-map", "0:v?"])
                .args(audio_map)
                .args(["-nostats", "-progress", "pipe:2"])
                .args(["-f", "null", "-"]),
            Duration::from_secs(4 * 3600),
            cancel,
        );
        let Ok(o) = out else {
            return Some(check_from(out, DecodeCoverage::Full));
        };
        let text = String::from_utf8_lossy(&o.stderr).to_string();
        let (errors, frames) = progress_and_errors(&text);
        let lines: Vec<&str> = errors.iter().map(|(_, l)| l.as_str()).collect();
        let class = classify_lines(lines.iter().copied());
        let deciding_line = class.and_then(|c| {
            lines
                .iter()
                .find(|l| classify_line(l) == c)
                .map(|l| l.to_string())
        });
        let (damage, spans) = damage_spans(&errors);
        return Some(DecodeCheck {
            coverage: DecodeCoverage::Full,
            errors: lines.len() as u32,
            first_error: lines.first().map(|l| l.to_string()),
            open_failed: !o.status.success() && !lines.is_empty(),
            frames,
            class,
            deciding_line,
            damage,
            spans,
        });
    }
    let mut errors = 0;
    let mut first_error = None;
    let mut open_failed = false;
    let mut class: Option<LineClass> = None;
    let mut deciding_line = None;
    let mut damage = 0;
    let mut spans = Vec::new();
    let starts = [
        duration * 0.1,
        duration * 0.5,
        duration * 0.9,
        (duration - 2.0).max(0.0),
    ];
    for start in starts {
        let out = run_until(
            ffmpeg_cmd(&ffmpeg)
                .args(["-ss", &format!("{start:.3}")])
                .arg("-i")
                .arg(path)
                .args(["-t", "2", "-map", "0:v?"])
                .args(audio_map)
                .args(["-f", "null", "-"]),
            Duration::from_secs(600),
            cancel,
        );
        let stopped = matches!(&out, Err(e) if e == CANCELLED);
        let c = check_from(out, DecodeCoverage::Sampled);
        errors += c.errors;
        // A sampled piece has no positions inside it: its whole range is the span.
        if c.damage > 0 {
            damage += c.damage;
            spans.push((start, start + 2.0));
        }
        if rank(c.class) > rank(class) {
            class = c.class;
            deciding_line = c.deciding_line.clone();
        }
        open_failed |= c.open_failed;
        if first_error.is_none() || stopped {
            first_error = c.first_error;
        }
        if stopped {
            break;
        }
    }
    Some(DecodeCheck {
        coverage: DecodeCoverage::Sampled,
        errors,
        first_error,
        open_failed,
        frames: None,
        class,
        deciding_line,
        damage,
        spans,
    })
}

/// How telling a class is: cannot check, then damage, then unknown.
fn rank(c: Option<LineClass>) -> u8 {
    match c {
        Some(LineClass::CannotCheck) => 3,
        Some(LineClass::Damage) => 2,
        Some(LineClass::Unknown) => 1,
        _ => 0,
    }
}

fn check_from(out: Result<Output, String>, coverage: DecodeCoverage) -> DecodeCheck {
    match out {
        Ok(o) => {
            let (errors, first_error) = count_errors(&o);
            let (class, deciding_line) = classify_output(&o);
            let text = String::from_utf8_lossy(&o.stderr).to_string();
            let lines: Vec<(f64, String)> = text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| (0.0, l.to_string()))
                .collect();
            let (damage, _) = damage_spans(&lines);
            DecodeCheck {
                coverage,
                errors,
                first_error,
                open_failed: !o.status.success() && errors > 0,
                frames: None,
                class,
                deciding_line,
                damage,
                spans: Vec::new(),
            }
        }
        // The check did not run to the end (a time limit, or ffmpeg did not start).
        Err(e) => DecodeCheck {
            coverage,
            errors: 1,
            first_error: Some(e.clone()),
            open_failed: true,
            frames: None,
            class: Some(LineClass::CannotCheck),
            deciding_line: Some(e),
            damage: 0,
            spans: Vec::new(),
        },
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    #[test]
    fn errors_get_the_position_where_they_were_printed() {
        let text = "frame=30\nout_time_us=1000000\nprogress=continue\n\
                    [h264 @ 0x1] Invalid NAL unit size (0 > 903).\n\
                    [h264 @ 0x1] error while decoding MB 3 4, bytestream -5\n\
                    frame=60\nout_time_us=2000000\nprogress=continue\n\
                    [mov,mp4 @ 0x2] stream 1, offset 0x5: partial file\n\
                    frame=90\nout_time_us=3000000\nprogress=end\n";
        let (errors, frames) = progress_and_errors(text);
        assert_eq!(frames, Some(90));
        assert_eq!(errors.len(), 3);
        assert_eq!(errors[0].0, 1.0);
        let (n, spans) = damage_spans(&errors);
        assert_eq!(n, 3);
        assert_eq!(spans, vec![(0.5, 2.5)]);
        // A harmless line has no span.
        let (n, spans) = damage_spans(&[(4.0, "[mp4 @ 0x3] Non-monotonic DTS".into())]);
        assert_eq!((n, spans.len()), (0, 0));
    }

    /// Below ten times real time ffmpeg writes `speed= 9.3x`; that is progress, not damage.
    #[test]
    fn padded_progress_values_are_not_errors() {
        let text = "frame=30\nbitrate= 812.4kbits/s\nout_time_us=1000000\nspeed= 9.3x\n\
                    progress=continue\nframe=60\nspeed=12.1x\nprogress=end\n";
        let (errors, frames) = progress_and_errors(text);
        assert_eq!(frames, Some(60));
        assert!(errors.is_empty(), "{errors:?}");
    }
}

#[cfg(test)]
mod first_frame_tests {
    use super::*;

    /// "No decoder" and "cannot open this container" are about the tool, not the file; a
    /// broken NAL unit is damage; the echo lines that follow do not change the class.
    #[test]
    fn ffmpeg_messages_are_sorted_into_classes() {
        let no_decoder = [
            "[vist#0:0/vp9 @ 0x1] Decoding requested, but no decoder found for: vp9",
            "Error opening output file -.",
            "Error opening output files: Invalid argument",
        ];
        assert_eq!(classify_lines(no_decoder), Some(LineClass::CannotCheck));
        let no_reader = [
            "[in#0 @ 0x1] Error opening input: Invalid data found when processing input",
            "Error opening input file a.mkv.",
            "Error opening input files: Invalid data found when processing input",
        ];
        assert_eq!(classify_lines(no_reader), Some(LineClass::CannotCheck));
        let broken = [
            "[h264 @ 0x1] Invalid NAL unit size (-1728520588 > 4839).",
            "[h264 @ 0x1] missing picture in access unit with size 4843",
        ];
        assert_eq!(classify_lines(broken), Some(LineClass::Damage));
        assert_eq!(classify_lines(["[mp4 @ 0x1] Non-monotonic DTS"]), None);
        assert_eq!(classify_lines(["something new"]), Some(LineClass::Unknown));
    }

    /// A check that cannot finish in time says nothing; it never reports a decode error.
    #[test]
    fn a_check_that_times_out_is_no_verdict() {
        let Some(ff) = ffmpeg_path() else { return };
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("ok.mp4");
        let made = Command::new(ff)
            .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=160x90:rate=10")
            .args(["-t", "1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .is_ok_and(|s| s.success());
        assert!(made);
        assert!(first_frame_within(&clip, Duration::ZERO).is_none());
        let c = first_frame(&clip).unwrap();
        assert_eq!((c.errors, c.open_failed), (0, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_colour_description_is_read() {
        let a = Shown::read(
            "  Stream #0:0: Video: h264 (High), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 25 fps",
        );
        assert_eq!(a.0, "yuv420p(tv, bt709, progressive) SAR 1:1 DAR 16:9");
        let b = Shown::read(
            "  Stream #0:0: Video: h264 (High), yuv420p(tv, bt470bg, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 25 fps",
        );
        assert_ne!(a, b);
        let c = Shown::read(
            "  Stream #0:0: Video: hevc (Main 10), yuv420p10le(pc, bt2020nc/bt2020/smpte2084), 3840x2160, 25 fps",
        );
        assert_eq!(c.0, "yuv420p10le(pc, bt2020nc/bt2020/smpte2084)");
        assert_eq!(Shown::read("no video here"), Shown::default());
    }

    /// Creates `dir/name` (with `.exe` on Windows) and returns its path.
    fn fake(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&p, b"").unwrap();
        p
    }

    #[test]
    fn lookup_order_is_env_then_bundled_then_path() {
        let t = tempfile::tempdir().unwrap();
        let env_file = fake(&t.path().join("env"), "my-ffmpeg");
        let bundled = t.path().join("bundled");
        let bundled_file = fake(&bundled, "ffmpeg");
        let path_a = t.path().join("path-a");
        let path_b = t.path().join("path-b");
        let path_file = fake(&path_b, "ffmpeg");
        std::fs::create_dir_all(&path_a).unwrap();
        let path_var = Some(std::env::join_paths([&path_a, &path_b]).unwrap());
        let env = Some(env_file.clone().into_os_string());
        let tool = |path: &PathBuf, source| {
            Some(Tool {
                path: path.clone(),
                source,
            })
        };

        // 1. The override wins over everything.
        assert_eq!(
            locate("ffmpeg", env.clone(), Some(&bundled), path_var.clone()),
            tool(&env_file, ToolSource::Env)
        );
        // 2. Without it, the bundled copy wins over PATH.
        assert_eq!(
            locate("ffmpeg", None, Some(&bundled), path_var.clone()),
            tool(&bundled_file, ToolSource::Bundled)
        );
        // An empty override, or one that names no file, is skipped.
        assert_eq!(
            locate("ffmpeg", Some("".into()), Some(&bundled), None),
            tool(&bundled_file, ToolSource::Bundled)
        );
        let missing = Some(t.path().join("nope").into_os_string());
        assert_eq!(
            locate("ffmpeg", missing, Some(&bundled), None),
            tool(&bundled_file, ToolSource::Bundled)
        );
        // 3. Then the first PATH folder that has it (the CLI: no bundled folder).
        assert_eq!(
            locate("ffmpeg", None, None, path_var.clone()),
            tool(&path_file, ToolSource::Path)
        );
        // A bundled folder without the tool falls through to PATH.
        assert_eq!(
            locate("ffmpeg", None, Some(&path_a), path_var.clone()),
            tool(&path_file, ToolSource::Path)
        );
        // Nothing anywhere.
        assert_eq!(locate("ffprobe", None, Some(&bundled), path_var), None);
        assert_eq!(locate("ffmpeg", None, None, None), None);
    }
}
