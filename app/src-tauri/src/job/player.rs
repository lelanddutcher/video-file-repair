//! The player: a repaired (or healthy) file's picture and sound inside the app, before the
//! person trusts it or deletes anything.
//!
//! **Two ways to play.** The web view plays the file itself when it can ([`Probe::native`]): it
//! gets the file through Tauri's asset protocol, which serves only files that [`open`]
//! allowed. When it cannot (10-bit 4:2:2, ProRes, a web view without the decoder), the page asks
//! for [`segment`]s: a few seconds of small JPEG frames and plain sound that the bundled ffmpeg
//! makes from the repaired file. The page says "Preview, lower quality" over it.
//!
//! **No temporary files.** A segment goes from ffmpeg's output through memory to the page, and is
//! gone when the page drops it. One segment is made at a time for the newest request
//! ([`Player::segment`] stops the one before).

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use footagefix_core::ffmpeg;
use serde::Deserialize;

/// Frames a second of a preview segment.
pub const FPS: u32 = 12;
/// The frames' width in pixels, at most.
const WIDTH: u32 = 640;
/// Sound: 32 kHz, two channels, 16 bits.
const RATE: u32 = 32_000;
/// The longest segment, in seconds.
const MAX_SECONDS: f64 = 8.0;
const TIMEOUT: Duration = Duration::from_secs(60);

/// The part of a file a segment holds.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub from: f64,
    pub seconds: f64,
    pub sound: bool,
    /// Skip frames that no other frame needs: less smooth, for large pictures on slow computers.
    pub fast: bool,
}

/// What the player needs to know about a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Probe {
    /// The web view can probably play the file itself. It may still fail; the page then falls
    /// back to segments.
    pub native: bool,
    /// Degrees to turn the preview frames clockwise (0, 90, 180, 270). ffmpeg does not turn them:
    /// the bundled build has no filter for it.
    pub turn: u32,
    pub sound: bool,
}

/// Reads the streams with ffprobe. A file it cannot read is played with segments, which then say
/// what is wrong.
pub fn probe(path: &Path) -> Probe {
    let Some(bin) = ffmpeg::ffprobe_path() else {
        return Probe::default();
    };
    let mut cmd = Command::new(bin);
    cmd.args(["-v", "error", "-of", "json", "-show_streams"])
        .arg(path);
    quiet(&mut cmd);
    ffmpeg::run_with_timeout(&mut cmd, Duration::from_secs(20))
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .map(|v| read_probe(&v))
        .unwrap_or_default()
}

fn read_probe(v: &serde_json::Value) -> Probe {
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let of = |kind: &str| streams.iter().find(|s| s["codec_type"] == kind);
    let Some(video) = of("video") else {
        return Probe {
            sound: of("audio").is_some(),
            ..Probe::default()
        };
    };
    let codec = video["codec_name"].as_str().unwrap_or("");
    let pixels = video["pix_fmt"].as_str().unwrap_or("");
    let plays = matches!(
        (codec, pixels),
        ("h264", "yuv420p" | "yuvj420p") | ("hevc", "yuv420p" | "yuvj420p" | "yuv420p10le")
    );
    // ffprobe's rotation is counter-clockwise.
    let ccw = video["side_data_list"]
        .as_array()
        .and_then(|l| l.iter().find_map(|d| d["rotation"].as_f64()))
        .unwrap_or(0.0);
    Probe {
        // WebKitGTK hands media to GStreamer, which cannot read from the app's own addresses.
        native: plays && !cfg!(target_os = "linux"),
        turn: ((-ccw).rem_euclid(360.0) / 90.0).round() as u32 % 4 * 90,
        sound: of("audio").is_some(),
    }
}

/// No console window on Windows. The player's ffmpeg keeps its normal priority: someone waits.
fn quiet(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Makes segments, one at a time.
#[derive(Clone, Default)]
pub struct Player(Arc<Mutex<Arc<AtomicBool>>>);

impl Player {
    /// Stops the segment in work.
    pub fn stop(&self) {
        self.next();
    }

    /// A new cancel flag; the one before is set.
    fn next(&self) -> Arc<AtomicBool> {
        let new = Arc::new(AtomicBool::new(false));
        let mut now = self.0.lock().unwrap_or_else(|e| e.into_inner());
        now.store(true, Ordering::Relaxed);
        *now = new.clone();
        new
    }

    /// The picture and sound of a part, packed for the page ([`pack`]).
    pub fn segment(&self, path: &Path, part: &Part) -> Result<Vec<u8>, String> {
        let cancel = self.next();
        let t0 = Instant::now();
        let part = Part {
            from: part.from.max(0.0),
            seconds: part.seconds.clamp(0.1, MAX_SECONDS),
            ..*part
        };
        let (jpegs, pcm) = std::thread::scope(|s| {
            let pcm = s.spawn(|| {
                part.sound
                    .then(|| run(path, &part, &cancel, false).ok())
                    .flatten()
                    .unwrap_or_default()
            });
            let jpegs = run(path, &part, &cancel, true);
            (jpegs, pcm.join().unwrap_or_default())
        });
        if cancel.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        let jpegs = jpegs?;
        let frames = split_jpegs(&jpegs);
        if frames.is_empty() && pcm.is_empty() {
            return Err("No picture came out of this part of the file.".into());
        }
        Ok(pack(&frames, &pcm, t0.elapsed()))
    }
}

/// One ffmpeg run: the picture as a row of JPEGs, or the sound as 16-bit samples.
fn run(path: &Path, part: &Part, cancel: &AtomicBool, picture: bool) -> Result<Vec<u8>, String> {
    let ff = ffmpeg::ffmpeg_path()
        .ok_or("The preview needs ffmpeg, which is missing from this install.")?;
    let mut cmd = Command::new(ff);
    cmd.args(["-v", "error", "-nostdin"]);
    if picture {
        cmd.arg("-noautorotate");
        if part.fast {
            cmd.args(["-skip_frame", "noref"]);
        }
    }
    cmd.args([
        "-ss",
        &format!("{:.3}", part.from),
        "-t",
        &format!("{:.3}", part.seconds),
    ])
    .arg("-i")
    .arg(path);
    if picture {
        cmd.args(["-map", "0:v:0", "-an", "-sn", "-dn", "-vf"])
            .arg(format!(
                "scale=w=min({WIDTH}\\,iw):h=-2:flags=fast_bilinear,format=yuvj420p"
            ))
            .args(["-r", &FPS.to_string(), "-c:v", "mjpeg", "-q:v", "5"]);
    } else {
        cmd.args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "2"])
            .args(["-ar", &RATE.to_string(), "-c:a", "pcm_s16le"]);
    }
    cmd.args(["-f", "image2pipe", "-"]);
    quiet(&mut cmd);
    let out = ffmpeg::run_until(&mut cmd, TIMEOUT, Some(cancel))?;
    Ok(out.stdout)
}

/// The JPEG pictures in ffmpeg's output. Inside a picture's data `FF` is always followed by 0 or a
/// restart marker, so `FF D9` ends it.
fn split_jpegs(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == 0xff && b[i + 1] == 0xd9 {
            if b[start..].starts_with(&[0xff, 0xd8]) {
                out.push(&b[start..i + 2]);
            }
            start = i + 2;
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

/// Little-endian: frames a second, sample rate, milliseconds of work, number of frames; then each
/// frame's length and bytes; then the sound (two channels, 16 bits) to the end.
fn pack(frames: &[&[u8]], pcm: &[u8], work: Duration) -> Vec<u8> {
    let size: usize = frames.iter().map(|f| f.len() + 4).sum();
    let mut b = Vec::with_capacity(16 + size + pcm.len());
    for n in [FPS, RATE, work.as_millis() as u32, frames.len() as u32] {
        b.extend(n.to_le_bytes());
    }
    for f in frames {
        b.extend((f.len() as u32).to_le_bytes());
        b.extend_from_slice(f);
    }
    b.extend_from_slice(&pcm[..pcm.len() / 4 * 4]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn streams(codec: &str, pixels: &str, rotation: Option<i32>) -> serde_json::Value {
        let side = rotation.map(|r| serde_json::json!([{ "rotation": r }]));
        serde_json::json!({ "streams": [
            { "codec_type": "video", "codec_name": codec, "pix_fmt": pixels, "side_data_list": side },
            { "codec_type": "audio", "codec_name": "aac" },
        ]})
    }

    #[test]
    fn only_common_formats_are_left_to_the_web_view() {
        let here = !cfg!(target_os = "linux");
        assert_eq!(read_probe(&streams("h264", "yuv420p", None)).native, here);
        assert_eq!(
            read_probe(&streams("hevc", "yuv420p10le", None)).native,
            here
        );
        for (c, p) in [
            ("hevc", "yuv422p10le"),
            ("prores", "yuv422p10le"),
            ("h264", "yuv422p10le"),
            ("av1", "yuv420p"),
        ] {
            assert!(!read_probe(&streams(c, p, None)).native, "{c} {p}");
        }
    }

    #[test]
    fn phone_rotation_turns_the_preview() {
        for (r, turn) in [(-90, 90), (90, 270), (180, 180), (-180, 180), (0, 0)] {
            assert_eq!(
                read_probe(&streams("h264", "yuv420p", Some(r))).turn,
                turn,
                "{r}"
            );
        }
    }

    #[test]
    fn jpegs_are_told_apart() {
        let a = [0xff, 0xd8, 1, 2, 0xff, 0x00, 3, 0xff, 0xd9];
        let b = [0xff, 0xd8, 9, 0xff, 0xd9];
        let all = [&a[..], &b[..], &[0xff, 0xd8, 5][..]].concat();
        assert_eq!(split_jpegs(&all), [&a[..], &b[..]]);
    }

    /// A real segment from a file made with ffmpeg: about as many frames and as much sound as
    /// asked for, and nothing written beside the file.
    #[test]
    fn a_segment_holds_picture_and_sound() {
        let Some(ff) = ffmpeg::ffmpeg_path() else {
            eprintln!("ffmpeg not installed; skipped");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("clip.mp4");
        let made = Command::new(ff)
            .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=1280x720:rate=25")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
            .args(["-t", "6", "-c:v", "libx264", "-pix_fmt", "yuv422p10le"])
            .args(["-c:a", "aac"])
            .arg(&f)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("this ffmpeg has no libx264; skipped");
            return;
        }
        let p = probe(&f);
        assert!(p.sound && !p.native);
        let b = Player::default()
            .segment(
                &f,
                &Part {
                    from: 2.0,
                    seconds: 2.0,
                    sound: true,
                    fast: false,
                },
            )
            .unwrap();
        let n = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!((n(0), n(1)), (FPS, RATE));
        assert!((22..=26).contains(&n(3)), "{} frames", n(3));
        let mut at = 16;
        for _ in 0..n(3) {
            let len = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            assert_eq!(b[at + 4..at + 6], [0xff, 0xd8]);
            at += 4 + len;
        }
        let seconds = (b.len() - at) as f64 / 4.0 / RATE as f64;
        assert!((seconds - 2.0).abs() < 0.1, "{seconds} s of sound");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
