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

pub(crate) use h264::{Sets, avc_sets};

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::mp4::atom::Atom;
use crate::mp4::remux::TrackTables;
use crate::read_at::ReadAt;

/// A track with a larger share of broken samples is one the check does not understand.
const TRUSTED: f64 = 0.5;
/// Samples larger than this are not read: no camera writes such a picture, and every reader holds one.
const MOST_BYTES: u32 = 16 << 20;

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
    /// Samples nobody can say are whole ([`Verdict::Unknown`] and [`Verdict::Likely`]).
    pub unproven: BTreeSet<u32>,
    /// Samples inside the file.
    pub inside: usize,
}

impl Read {
    /// Whether the check understands this recording.
    pub fn trusted(&self) -> bool {
        self.known > 0 && self.broken.len() as f64 <= self.known as f64 * TRUSTED
    }
}

/// Reads every track a check knows. `progress`: bytes read, and bytes to read.
pub fn read<R: ReadAt + Sync + ?Sized>(
    src: &R,
    moov: &Atom,
    tracks: &[TrackTables],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Vec<Read> {
    let todo: Vec<(&TrackTables, Check)> = (tracks.iter())
        .filter_map(|t| Some((t, check_for(t, &moov.children()[t.moov_index])?)))
        .collect();
    let all: u64 = todo.iter().map(|(t, _)| bytes_of(t, src.size())).sum();
    let done = AtomicU64::new(0);
    (todo.iter())
        .map(|(t, check)| {
            let mut tell = || progress(done.load(Ordering::Relaxed).min(all), all);
            track(src, t, check, cancel, &done, &mut tell)
        })
        .collect()
}

/// Bytes of the samples inside the file.
fn bytes_of(t: &TrackTables, end: u64) -> u64 {
    (t.offsets.iter().zip(&t.sizes))
        .filter(|(at, n)| at.saturating_add(**n as u64) <= end)
        .map(|(_, &n)| n as u64)
        .fold(0, u64::saturating_add)
}

/// Samples looked at first, spread over the track. When none of them is whole, the check does not know
/// the recording (or there is nothing left to save), and the rest is not worth reading.
const FIRST: usize = 256;

fn track<R: ReadAt + Sync + ?Sized>(
    src: &R,
    t: &TrackTables,
    check: &Check,
    cancel: &AtomicBool,
    done: &AtomicU64,
    tell: &mut dyn FnMut(),
) -> Read {
    let end = src.size();
    let inside: Vec<u32> = (0..t.len())
        .filter(|&i| t.offsets[i].saturating_add(t.sizes[i] as u64) <= end)
        .map(|i| i as u32)
        .collect();
    let mut out = Read {
        track_id: t.track_id,
        broken: Vec::new(),
        known: 0,
        unproven: BTreeSet::new(),
        inside: inside.len(),
    };
    // Samples on top of each other are no recording, and reading them could take for ever.
    let sane = bytes_of(t, end) <= end;
    let step = inside.len().div_ceil(FIRST).max(1);
    let few: Vec<u32> = inside.iter().copied().step_by(step).collect();
    let mut read = Found::default();
    if sane {
        read = samples(src, t, check, &few, cancel, &AtomicU64::new(0), &mut || {});
        if read.broken.len() + read.unknown.len() < few.len() && step > 1 {
            read = samples(src, t, check, &inside, cancel, done, tell);
        }
    }
    let judged = |i: &u32| read.seen.binary_search(i).is_ok();
    out.unproven = (inside.iter().copied()).filter(|i| !judged(i)).collect();
    out.unproven.extend(&read.unknown);
    out.unproven.extend(&read.likely);
    out.known = read.seen.len() - read.unknown.len();
    read.broken.sort_unstable();
    out.broken = read.broken;
    out
}

#[derive(Default)]
struct Found {
    /// In order.
    seen: Vec<u32>,
    broken: Vec<u32>,
    unknown: Vec<u32>,
    likely: Vec<u32>,
}

fn samples<R: ReadAt + Sync + ?Sized>(
    src: &R,
    t: &TrackTables,
    check: &Check,
    list: &[u32],
    cancel: &AtomicBool,
    done: &AtomicU64,
    tell: &mut dyn FnMut(),
) -> Found {
    let next = AtomicUsize::new(0);
    let found: Mutex<Found> = Mutex::default();
    let workers = workers().min(list.len().div_ceil(BATCH));
    let running = AtomicUsize::new(workers);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let mut buf = Vec::new();
                loop {
                    let from = next.fetch_add(BATCH, Ordering::Relaxed);
                    if from >= list.len() || cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut own = Found::default();
                    for &i in &list[from..(from + BATCH).min(list.len())] {
                        let (at, size) = (t.offsets[i as usize], t.sizes[i as usize]);
                        done.fetch_add(size as u64, Ordering::Relaxed);
                        own.seen.push(i);
                        if size > MOST_BYTES {
                            own.unknown.push(i);
                            continue;
                        }
                        buf.resize(size as usize, 0);
                        if src.read_exact_at(&mut buf, at).is_err() {
                            own.unknown.push(i);
                            continue;
                        }
                        match check(&buf) {
                            Verdict::Whole => {}
                            Verdict::Likely => own.likely.push(i),
                            Verdict::Broken => own.broken.push(i),
                            Verdict::Unknown => own.unknown.push(i),
                        }
                    }
                    let mut f = found.lock().unwrap();
                    f.seen.extend(own.seen);
                    f.broken.extend(own.broken);
                    f.unknown.extend(own.unknown);
                    f.likely.extend(own.likely);
                }
                running.fetch_sub(1, Ordering::SeqCst);
            });
        }
        let mut wait = 1;
        while running.load(Ordering::SeqCst) > 0 {
            tell();
            std::thread::sleep(Duration::from_millis(wait));
            wait = (wait * 2).min(50);
        }
    });
    let mut f = found.into_inner().unwrap();
    f.seen.sort_unstable();
    f
}

/// Memory for the pictures all readers work on at a time. A file can promise a picture of 32768 x 32768
/// in a few bytes, and an allocation that fails ends the program.
const MOST_MEMORY: usize = 256 << 20;
static USED: Mutex<usize> = Mutex::new(0);
static FREED: Condvar = Condvar::new();

/// The right to use some of that memory, until it is dropped.
struct Room(usize);

/// Memory for a picture of 8192 x 4320, which any sample may ask for.
const USUAL_MEMORY: usize = 16 << 20;

/// Waits for `bytes`, for the picture in a sample of `size` bytes. `None` when that is more than there is, or far
/// more than so small a sample can fill: clearing it for each of a million samples would take hours. A reader
/// holds one at a time.
fn room(bytes: usize, size: usize) -> Option<Room> {
    if bytes > MOST_MEMORY || bytes > USUAL_MEMORY + size.saturating_mul(4096) {
        return None;
    }
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    while *used + bytes > MOST_MEMORY {
        used = FREED.wait(used).unwrap_or_else(|e| e.into_inner());
    }
    *used += bytes;
    Some(Room(bytes))
}

impl Drop for Room {
    fn drop(&mut self) {
        *USED.lock().unwrap_or_else(|e| e.into_inner()) -= self.0;
        FREED.notify_all();
    }
}

const BATCH: usize = 8;

fn workers() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 8)))
}
