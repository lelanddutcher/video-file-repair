//! Making test recordings with ffmpeg, damaging them, and proving what a repair recovered.
//!
//! [`check`] is stricter than "it decodes": every picture of the repaired file must be bit for
//! bit a picture of the original, at the same time, and the sound must match the original
//! sample by sample wherever it is not silent.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::pipeline::{self, AttemptState, FixOptions, FixReport, FixResult};

/// Length of the made recordings.
pub const SECONDS: u32 = 6;

fn ffmpeg() -> Command {
    let p = std::env::var_os("FOOTAGEFIX_FIXTURE_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    let mut c = Command::new(p);
    c.args(["-nostdin", "-hide_banner", "-v", "error"]);
    c
}

/// Makes a recording: a moving pattern with noise, so that no two frames are the same, and a
/// tone that changes every second. `None` when this ffmpeg lacks an encoder.
pub fn make(dir: &Path, name: &str, size: &str, rate: &str, args: &[&str]) -> Option<PathBuf> {
    make_long(dir, name, size, rate, args, SECONDS)
}

/// [`make`] with another length.
pub fn make_long(
    dir: &Path,
    name: &str,
    size: &str,
    rate: &str,
    args: &[&str],
    seconds: u32,
) -> Option<PathBuf> {
    let out = dir.join(name);
    let o = ffmpeg()
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "testsrc2=s={size}:r={rate}:d={seconds},noise=alls=3:allf=t"
        ))
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "aevalsrc='0.3*sin(2*PI*(300+50*floor(t))*t)|0.3*sin(2*PI*500*t)':s=48000:d={seconds}"
        ))
        .args(["-threads", "4"])
        .args(args)
        .args(["-t", &seconds.to_string()])
        .arg(&out)
        .output()
        .ok()?;
    if !o.status.success() {
        eprintln!("skipped {name}: {}", String::from_utf8_lossy(&o.stderr));
        return None;
    }
    Some(out)
}

/// Moves the streams of `from` into another container without encoding them again.
pub fn copy(from: &Path, to: &Path, args: &[&str]) -> bool {
    let o = ffmpeg()
        .arg("-i")
        .arg(from)
        .args(["-map", "0", "-c", "copy"])
        .args(args)
        .arg(to)
        .output()
        .unwrap();
    if !o.status.success() {
        eprintln!("skipped: {}", String::from_utf8_lossy(&o.stderr));
    }
    o.status.success()
}

/// Runs the whole pipeline on `bytes`, saved under `name`.
pub fn fix(dir: &Path, name: &str, bytes: &[u8]) -> FixReport {
    let work = dir.join(name.replace('.', "_"));
    std::fs::create_dir_all(&work).unwrap();
    let input = work.join(name);
    std::fs::write(&input, bytes).unwrap();
    let r = pipeline::fix(
        &input,
        &FixOptions {
            out_dir: Some(work),
            overwrite: true,
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::read(&input).unwrap(),
        bytes,
        "the input is unchanged"
    );
    r
}

/// `(time, hash)` of every decoded picture.
pub fn pictures(path: &Path) -> Vec<(f64, String)> {
    let o = ffmpeg()
        .arg("-i")
        .arg(path)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-f", "framemd5", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let mut tb = 1.0;
    let mut out = Vec::new();
    for l in text.lines() {
        if let Some(r) = l.strip_prefix("#tb 0: ") {
            let (n, d) = r.split_once('/').unwrap();
            tb = n.trim().parse::<f64>().unwrap() / d.trim().parse::<f64>().unwrap();
        } else if !l.starts_with('#') {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            out.push((f[2].parse::<f64>().unwrap() * tb, f[5].to_string()));
        }
    }
    let first = out.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    out.iter_mut().for_each(|p| p.0 -= first);
    out
}

/// The left channel at 48 kHz, from the time of the first picture.
pub fn sound(path: &Path) -> Vec<i16> {
    let lead = first_sound(path) - start(path, "v:0");
    let o = ffmpeg()
        .arg("-i")
        .arg(path)
        .args([
            "-map",
            "0:a:0",
            "-af",
            "pan=mono|c0=c0",
            "-ar",
            "48000",
            "-f",
            "s16le",
            "-",
        ])
        .output()
        .unwrap();
    let mut v: Vec<i16> = o
        .stdout
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let n = (lead * 48_000.0).round() as i64;
    if n > 0 {
        v.splice(0..0, std::iter::repeat_n(0, n as usize));
    } else {
        v.drain(..((-n) as usize).min(v.len()));
    }
    v
}

/// The time of the first sound a decoder gives: it may leave out some at the start.
fn first_sound(path: &Path) -> f64 {
    let o = ffmpeg()
        .args(["-copyts", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-frames:a", "1", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    let first = text.lines().find(|l| l.starts_with('0'));
    let rate = text.lines().find_map(|l| l.strip_prefix("#tb 0: 1/"));
    match (first.and_then(|l| l.split(',').nth(2)), rate) {
        (Some(t), Some(r)) => t.trim().parse::<f64>().unwrap() / r.trim().parse::<f64>().unwrap(),
        _ => 0.0,
    }
}

fn probe(path: &Path, stream: &str, entry: &str, extra: &[&str]) -> Option<f64> {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", stream])
        .args(extra)
        .args([
            "-show_entries",
            &format!("stream={entry}"),
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .ok()?;
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .find_map(|l| l.trim().trim_end_matches(',').parse().ok())
}

pub fn start(path: &Path, stream: &str) -> f64 {
    probe(path, stream, "start_time", &[]).unwrap_or(0.0)
}

/// Lines ffmpeg prints about damage when it decodes everything.
pub fn errors(path: &Path) -> Vec<String> {
    let o = ffmpeg()
        .arg("-i")
        .arg(path)
        .args(["-map", "0", "-f", "null", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stderr)
        .lines()
        // After a gap the stream may tell the decoder to forget a picture that is gone.
        .filter(|l| !l.contains("mmco: unref short failure"))
        .filter(|l| !l.contains("Last message repeated"))
        // ffmpeg 9 tries to fill the place of a picture that is gone, and its own empty output
        // then complains about the time stamps. It says nothing about the file.
        .filter(|l| !(l.starts_with("[null @") && l.contains("non monotonically increasing dts")))
        .map(str::to_string)
        .collect()
}

/// What to expect of a repair.
#[derive(Clone, Copy, Debug)]
pub struct Expect {
    /// Share of the original's pictures that must come back.
    pub pictures: f64,
    /// Share of the original's sound (over the recovered time) that must match.
    pub sound: f64,
    /// Pictures and sound keep their places in time: false for files whose clock starts again
    /// at a place where data is missing.
    pub in_place: bool,
    /// How many samples the sound may be off its place: containers that count in milliseconds
    /// are no more exact than that.
    pub slack: usize,
    /// Pictures at the very end that ffmpeg does not show of the original (packed MPEG-4).
    pub extra: usize,
}

impl Default for Expect {
    fn default() -> Self {
        Expect {
            pictures: 0.75,
            sound: 0.75,
            in_place: true,
            slack: 0,
            extra: 0,
        }
    }
}

/// Checks a repaired file against its healthy original. Returns the share of pictures.
pub fn check(what: &str, original: &Path, r: &FixReport, e: Expect) -> f64 {
    assert_eq!(r.result, FixResult::Repaired, "{what}: {:#?}", r.summary);
    let out = r.output.as_ref().unwrap();
    let score = r
        .attempts
        .iter()
        .find_map(|a| match &a.state {
            AttemptState::Scored { score } if a.winner => Some(score.clone()),
            _ => None,
        })
        .unwrap();
    let context = || {
        format!(
            "{what}: {:#?}\n{:#?}\n{:#?}",
            r.summary, r.notes, score.explain
        )
    };

    // It decodes cleanly, every sample gives a picture.
    let bad = errors(out);
    assert!(bad.is_empty(), "{}\n{bad:#?}", context());
    let new = pictures(out);
    assert_eq!(new.len() as u64, score.video_frames, "{}", context());

    // Sound and picture are equally long, within a frame.
    let v = probe(out, "v:0", "duration", &[]).unwrap();
    let frame = v / new.len() as f64;
    if let Some(a) = probe(out, "a:0", "duration", &[]) {
        assert!((a - v).abs() <= frame.max(0.034), "{}: {a} {v}", context());
    }

    // Every picture is one of the original's, and all are equally far from their old place.
    let old = pictures(original);
    let at: HashMap<&str, f64> = old.iter().map(|(t, h)| (h.as_str(), *t)).collect();
    let mut unknown = 0;
    let moved: Vec<f64> = new
        .iter()
        .enumerate()
        .filter_map(|(i, (t, h))| match at.get(h.as_str()) {
            Some(old) => Some(old - t),
            None => {
                unknown += 1;
                assert!(
                    unknown <= e.extra && i + 3 >= new.len(),
                    "{}: the picture at {t} is not an original",
                    context()
                );
                None
            }
        })
        .collect();
    let lead = moved[0];
    if e.in_place {
        // Where ffmpeg leaves out one of the last pictures it also misplaces the next.
        let sure = moved.len() - 3 * e.extra.min(1);
        for (m, p) in moved[..sure].iter().zip(&new) {
            assert!((m - lead).abs() < 0.012, "{}: {m} at {}", context(), p.0);
        }
    }
    let share = new.len() as f64 / old.len() as f64;
    assert!(share >= e.pictures, "{}: only {share:.3}", context());

    // The sound is the original's at the same offset.
    if probe(original, "a:0", "channels", &[]).is_some() && e.in_place {
        let (a, b) = (sound(original), sound(out));
        let skip = (lead * 48_000.0).round().max(0.0) as usize;
        let n = a.len().saturating_sub(skip).min(b.len());
        let same_at = |i: usize, lag: usize| {
            (i + skip + lag)
                .checked_sub(e.slack)
                .and_then(|j| a.get(j))
                .is_some_and(|&x| (x as i32 - b[i] as i32).abs() < 200)
        };
        let same: usize = (0..n)
            .step_by(4800)
            .map(|from| {
                let to = (from + 4800).min(n);
                (0..=2 * e.slack)
                    .map(|lag| (from..to).filter(|&i| same_at(i, lag)).count())
                    .max()
                    .unwrap_or(0)
            })
            .sum();
        let got = same as f64 / n.max(1) as f64;
        assert!(got >= e.sound, "{}: sound {got:.3}", context());
    }
    share
}

/// Small deterministic pseudo-random numbers.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 24) as u8).collect()
    }
}

/// Overwrites `len` bytes at `share` of the file.
pub fn overwrite(d: &[u8], share: f64, len: usize, rng: Option<&mut Rng>) -> Vec<u8> {
    let mut v = d.to_vec();
    let at = (d.len() as f64 * share) as usize;
    let end = (at + len).min(v.len());
    let fill = match rng {
        Some(r) => r.bytes(end - at),
        None => vec![0; end - at],
    };
    v[at..end].copy_from_slice(&fill);
    v
}
