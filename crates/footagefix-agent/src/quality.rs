//! Numbers about how a repaired file looks and sounds, without a picture leaving the broker.
//!
//! ffmpeg decodes the file to a small grey picture ten times a second, and the sound to one
//! low-rate channel, into this process's memory. Each picture is reduced to "same as the last",
//! "black" or "one flat colour", then dropped.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use footagefix_core::ffmpeg;

/// Pictures looked at per second.
const RATE: usize = 10;
const W: usize = 96;
const H: usize = 54;
/// A picture that stays the same for this many looks in a row is frozen.
const FREEZE: usize = 5;
/// Sound: samples per second, and samples in one tenth of a second.
const HZ: usize = 8000;
const PART: usize = HZ / 10;
/// The output format: each picture or piece of sound as it is, with nothing around it. The
/// ffmpeg in the app has this one and not `rawvideo` or `s16le` (scripts/build-ffmpeg.sh); the
/// bytes are the same.
const PLAIN: &str = "image2pipe";
/// Loudest sample (of 32 767) in a silent part: about -60 dB.
const SILENT: u16 = 33;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Ok,
    Frozen,
    Flat,
    Black,
}

/// The looks of a file, ten per second.
#[derive(Debug, Default, PartialEq)]
pub struct Looks(pub Vec<Look>);

impl Looks {
    pub fn share(&self, l: Look) -> f64 {
        self.0.iter().filter(|x| **x == l).count() as f64 / self.0.len().max(1) as f64
    }

    pub fn longest_freeze_seconds(&self) -> f64 {
        let longest = self
            .0
            .split(|l| *l != Look::Frozen)
            .map(<[Look]>::len)
            .max();
        longest.unwrap_or(0) as f64 / RATE as f64
    }
}

/// Turns pictures into looks, one at a time.
#[derive(Default)]
struct Watcher {
    last: Vec<u8>,
    same: usize,
    looks: Vec<Look>,
}

impl Watcher {
    fn see(&mut self, picture: &[u8]) {
        let (lo, hi) = picture
            .iter()
            .fold((255, 0), |(lo, hi), &p| (p.min(lo), p.max(hi)));
        let look = if hi <= 24 {
            Look::Black
        } else if hi - lo <= 6 {
            Look::Flat
        } else {
            Look::Ok
        };
        self.same = if self.last == picture {
            self.same + 1
        } else {
            0
        };
        self.looks.push(look);
        if look == Look::Ok && self.same + 1 >= FREEZE {
            let n = self.looks.len();
            self.looks[n - self.same - 1..].fill(Look::Frozen);
        }
        self.last.clear();
        self.last.extend_from_slice(picture);
    }
}

fn start(path: &Path, args: &[&str]) -> Option<Child> {
    ffmpeg::no_window(&mut Command::new(ffmpeg::ffmpeg_path()?))
        .args(["-nostdin", "-hide_banner", "-v", "quiet", "-i"])
        .arg(path)
        .args(args)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

/// Reads whole blocks until the end. `None` when cancelled.
fn blocks(
    mut child: Child,
    size: usize,
    cancel: &AtomicBool,
    mut each: impl FnMut(&[u8]),
) -> Option<()> {
    let mut out = child.stdout.take()?;
    let mut b = vec![0u8; size];
    while !cancel.load(Ordering::Relaxed) {
        if out.read_exact(&mut b).is_err() {
            let _ = child.wait();
            return Some(());
        }
        each(&b);
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Looks at the picture. `None` without ffmpeg, when it cannot decode the file or write raw
/// pictures, or when cancelled. `seen` gets the seconds seen so far.
pub fn look(path: &Path, cancel: &AtomicBool, seen: &dyn Fn(f64)) -> Option<Looks> {
    let size = format!("scale={W}:{H}:flags=area,format=gray");
    let rate = RATE.to_string();
    let child = start(
        path,
        &[
            "-map", "0:v:0", "-vf", &size, "-r", &rate, "-c:v", "rawvideo", "-f", PLAIN,
        ],
    )?;
    let mut w = Watcher::default();
    blocks(child, W * H, cancel, |p| {
        w.see(p);
        seen(w.looks.len() as f64 / RATE as f64);
    })?;
    (!w.looks.is_empty()).then_some(Looks(w.looks))
}

/// The silent share of the first sound track (0 to 1). `None` when it cannot be decoded.
pub fn silent_share(path: &Path, cancel: &AtomicBool) -> Option<f64> {
    let hz = HZ.to_string();
    let child = start(
        path,
        &[
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            &hz,
            "-c:a",
            "pcm_s16le",
            "-f",
            PLAIN,
        ],
    )?;
    let (mut parts, mut silent) = (0u64, 0u64);
    blocks(child, PART * 2, cancel, |b| {
        let peak = b
            .chunks_exact(2)
            .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
            .max();
        parts += 1;
        silent += u64::from(peak.unwrap_or(0) <= SILENT);
    })?;
    (parts > 0).then(|| silent as f64 / parts as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app has only the parts of ffmpeg that its build script names. Without these, a result
    /// would say `not_checked`.
    #[test]
    fn the_apps_ffmpeg_can_measure() {
        let script = include_str!("../../../scripts/build-ffmpeg.sh");
        let has = |option: &str, what: &str| {
            let all: Vec<&str> = script
                .split_whitespace()
                .filter_map(|w| w.strip_prefix(option))
                .flat_map(|w| w.split(','))
                .collect();
            assert!(all.contains(&what), "{option}{what}");
        };
        has("--enable-muxer=", PLAIN);
        has("--enable-encoder=", "rawvideo");
        has("--enable-encoder=", "pcm_s16le");
        for f in ["scale", "format", "aresample", "aformat"] {
            has("--enable-filter=", f);
        }
    }

    #[test]
    fn looks_are_told_apart() {
        let picture = |n: u8| {
            (0..100u8)
                .map(|i| i.wrapping_add(n) | 1)
                .collect::<Vec<_>>()
        };
        let mut w = Watcher::default();
        for n in 0..10 {
            w.see(&picture(n));
        }
        for _ in 0..8 {
            w.see(&picture(9)); // the last one, held
        }
        for _ in 0..5 {
            w.see(&[10; 100]);
        }
        for _ in 0..4 {
            w.see(&[128; 100]);
        }
        let l = Looks(w.looks);
        assert_eq!(l.0.len(), 27);
        // The held picture counts from its first showing.
        assert_eq!(l.0.iter().filter(|x| **x == Look::Frozen).count(), 9);
        assert!((l.longest_freeze_seconds() - 0.9).abs() < 1e-9);
        assert_eq!(l.0.iter().filter(|x| **x == Look::Black).count(), 5);
        assert_eq!(l.0.iter().filter(|x| **x == Look::Flat).count(), 4);
        assert_eq!(l.0[..9], [Look::Ok; 9]);
    }
}
