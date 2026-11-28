//! Optional checks with an installed `ffmpeg`.
//!
//! FootageFix never needs ffmpeg to repair a file. When the user has it on `PATH`, the diagnosis
//! asks it whether the first frame decodes, and the scorer counts decode errors in each
//! candidate. ffmpeg runs as a separate program; nothing links to it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

pub use crate::select::ffmpeg_path;

/// Files at or below this size are decoded completely; larger files are sampled.
pub const FULL_DECODE_LIMIT: u64 = 2_000_000_000;

/// Runs `cmd` and waits at most `timeout`. Kills it on timeout.
pub fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {:?}: {e}", cmd.get_program()))?;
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
}

/// The last `frame=` value of `-progress` output.
fn progress_frames(out: &Output) -> Option<u64> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("frame="))
        .filter_map(|v| v.trim().parse().ok())
        .next_back()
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

/// Decodes the first video frame. `None` when ffmpeg is not installed.
pub fn first_frame(path: &Path) -> Option<DecodeCheck> {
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
        Duration::from_secs(20),
    );
    Some(match out {
        Ok(o) => {
            let (errors, first_error) = count_errors(&o);
            DecodeCheck {
                coverage: DecodeCoverage::FirstFrame,
                errors,
                first_error,
                open_failed: !o.status.success(),
                frames: None,
            }
        }
        Err(e) => DecodeCheck {
            coverage: DecodeCoverage::FirstFrame,
            errors: 1,
            first_error: Some(e),
            open_failed: true,
            frames: None,
        },
    })
}

/// Decodes a candidate: the whole file when it is at most [`FULL_DECODE_LIMIT`] bytes (or
/// `full` is set), else samples. `duration` is the video duration in seconds (for sampling).
/// `None` when ffmpeg is not installed.
pub fn decode_check(path: &Path, duration: f64, full: bool) -> Option<DecodeCheck> {
    let c = decode_check_with(path, duration, full, true)?;
    // An audio codec this ffmpeg has no decoder for (Apple `apac`) is not damage: check the
    // video alone then.
    if c.open_failed
        && c.first_error
            .as_deref()
            .is_some_and(|e| e.contains("no decoder found"))
    {
        return decode_check_with(path, duration, full, false);
    }
    Some(c)
}

fn decode_check_with(path: &Path, duration: f64, full: bool, audio: bool) -> Option<DecodeCheck> {
    let ffmpeg = ffmpeg_path()?;
    let audio_map: &[&str] = if audio { &["-map", "0:a?"] } else { &[] };
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if full || size <= FULL_DECODE_LIMIT || duration <= 10.0 {
        let out = run_with_timeout(
            ffmpeg_cmd(&ffmpeg)
                .arg("-i")
                .arg(path)
                .args(["-map", "0:v?"])
                .args(audio_map)
                .args(["-nostats", "-progress", "pipe:1"])
                .args(["-f", "null", "-"]),
            Duration::from_secs(4 * 3600),
        );
        let frames = out.as_ref().ok().and_then(progress_frames);
        let mut c = check_from(out, DecodeCoverage::Full);
        c.frames = frames;
        return Some(c);
    }
    let mut errors = 0;
    let mut first_error = None;
    let mut open_failed = false;
    let starts = [
        duration * 0.1,
        duration * 0.5,
        duration * 0.9,
        (duration - 2.0).max(0.0),
    ];
    for start in starts {
        let out = run_with_timeout(
            ffmpeg_cmd(&ffmpeg)
                .args(["-ss", &format!("{start:.3}")])
                .arg("-i")
                .arg(path)
                .args(["-t", "2", "-map", "0:v?"])
                .args(audio_map)
                .args(["-f", "null", "-"]),
            Duration::from_secs(600),
        );
        let c = check_from(out, DecodeCoverage::Sampled);
        errors += c.errors;
        open_failed |= c.open_failed;
        if first_error.is_none() {
            first_error = c.first_error;
        }
    }
    Some(DecodeCheck {
        coverage: DecodeCoverage::Sampled,
        errors,
        first_error,
        open_failed,
        frames: None,
    })
}

fn check_from(out: Result<Output, String>, coverage: DecodeCoverage) -> DecodeCheck {
    match out {
        Ok(o) => {
            let (errors, first_error) = count_errors(&o);
            DecodeCheck {
                coverage,
                errors,
                first_error,
                open_failed: !o.status.success() && errors > 0,
                frames: None,
            }
        }
        Err(e) => DecodeCheck {
            coverage,
            errors: 1,
            first_error: Some(e),
            open_failed: true,
            frames: None,
        },
    }
}

/// `ffprobe` next to `ffmpeg`, when present.
pub fn ffprobe_path() -> Option<PathBuf> {
    let ffmpeg = ffmpeg_path()?;
    let name = if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    };
    let p = ffmpeg.with_file_name(name);
    p.is_file().then_some(p)
}
