//! Reads coded data to its last bit and says whether it can be what an encoder wrote.
//!
//! A decoder's job is to show something. Many keep quiet when a flipped bit turns the rest of a
//! picture into nonsense: the arithmetic coding of HEVC gives *some* picture for any bytes, and a
//! ProRes decoder stops reading a slice when it has enough. But the encoder ended each slice at
//! a known place, and after a wrong bit the reader does not end there.
//!
//! Each check proves itself on the recording first: when it calls a large part of a track broken,
//! the recording uses something the check does not know, and the answer counts for nothing.

mod aac;
mod cabac;
mod h264;
mod h264_vlc;
mod hevc;
mod hevc_head;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::mp4::atom::Atom;
use crate::mp4::remux::TrackTables;
use crate::read_at::ReadAt;

/// A track with a larger share of broken samples is one the check does not understand.
const TRUSTED: f64 = 0.5;
/// Samples larger than this are not read.
const MOST_BYTES: u32 = 256 << 20;

/// What a check says about one sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It ends where an encoder ends it.
    Whole,
    /// So does this one, but its codes are such that a wrong bit need not move the end.
    Likely,
    Broken,
    /// It uses something the check does not follow.
    Unknown,
}

pub(crate) type Check = Box<dyn Fn(&[u8]) -> Verdict + Sync + Send>;

fn check_for(t: &TrackTables, trak: &Atom) -> Option<Check> {
    check_entry(&t.codec.0, &crate::diagnose::probe::sample_entry(trak)?)
}

/// The check for a track with this codec and sample description, if there is one.
pub(crate) fn check_entry(codec: &[u8; 4], entry: &[u8]) -> Option<Check> {
    match codec {
        b"mp4a" => aac::check(entry),
        b"avc1" | b"avc3" => h264::check(entry),
        b"hvc1" | b"hev1" => hevc::check(entry),
        _ => None,
    }
}

/// What a check says about a track.
#[derive(Clone, Debug)]
pub struct Read {
    pub track_id: u32,
    /// 0-based numbers of the broken samples.
    pub broken: Vec<u32>,
    /// Samples the check could judge.
    pub known: usize,
    /// Those of them that may be broken all the same ([`Verdict::Likely`]).
    pub likely: usize,
    /// Samples inside the file.
    pub inside: usize,
}

impl Read {
    /// Whether the check understands this recording.
    pub fn trusted(&self) -> bool {
        self.known > 0 && self.broken.len() as f64 <= self.known as f64 * TRUSTED
    }
}

/// Reads every track a check knows.
pub fn read<R: ReadAt + Sync + ?Sized>(
    src: &R,
    moov: &Atom,
    tracks: &[TrackTables],
    cancel: &AtomicBool,
) -> Vec<Read> {
    (tracks.iter())
        .filter_map(|t| {
            let check = check_for(t, &moov.children()[t.moov_index])?;
            let (broken, known, likely) = track(src, t, &check, cancel);
            let inside = (t.offsets.iter().zip(&t.sizes))
                .filter(|(at, n)| at.saturating_add(**n as u64) <= src.size())
                .count();
            Some(Read {
                track_id: t.track_id,
                broken,
                known,
                likely,
                inside,
            })
        })
        .collect()
}

fn track<R: ReadAt + Sync + ?Sized>(
    src: &R,
    t: &TrackTables,
    check: &Check,
    cancel: &AtomicBool,
) -> (Vec<u32>, usize, usize) {
    let n = t.len();
    // Samples on top of each other are no recording, and reading them could take for ever.
    let bytes: u64 = (t.offsets.iter().zip(&t.sizes))
        .filter(|(at, n)| at.saturating_add(**n as u64) <= src.size())
        .map(|(_, &n)| n as u64)
        .sum();
    if bytes > src.size() {
        return (Vec::new(), 0, 0);
    }
    let next = AtomicUsize::new(0);
    let found: Mutex<(Vec<u32>, usize, usize)> = Mutex::default();
    let end = src.size();
    std::thread::scope(|s| {
        for _ in 0..workers().min(n.div_ceil(BATCH)) {
            s.spawn(|| {
                let mut buf = Vec::new();
                loop {
                    let from = next.fetch_add(BATCH, Ordering::Relaxed);
                    if from >= n || cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let (mut bad, mut known, mut likely) = (Vec::new(), 0, 0);
                    for i in from..(from + BATCH).min(n) {
                        let (at, size) = (t.offsets[i], t.sizes[i]);
                        if size > MOST_BYTES || at.saturating_add(size as u64) > end {
                            continue;
                        }
                        buf.resize(size as usize, 0);
                        if src.read_exact_at(&mut buf, at).is_err() {
                            continue;
                        }
                        match check(&buf) {
                            Verdict::Whole => known += 1,
                            Verdict::Likely => {
                                known += 1;
                                likely += 1;
                            }
                            Verdict::Broken => {
                                known += 1;
                                bad.push(i as u32);
                            }
                            Verdict::Unknown => {}
                        }
                    }
                    let mut f = found.lock().unwrap();
                    f.0.extend(bad);
                    f.1 += known;
                    f.2 += likely;
                }
            });
        }
    });
    let (mut bad, known, likely) = found.into_inner().unwrap();
    bad.sort_unstable();
    (bad, known, likely)
}

const BATCH: usize = 8;

fn workers() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 8)))
}
