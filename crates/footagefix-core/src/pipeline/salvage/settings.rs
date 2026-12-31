//! One flipped bit in the decoder settings (`avcC`, `hvcC`) of an index.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::codec::strict::{Verdict, check_entry};
use crate::mp4::atom::{Atom, Body};
use crate::mp4::remux::{self, TrackTables};
use crate::read_at::ReadAt;

use super::super::picture::Picture;
use super::Broken;

/// Keyframes that all have to fail before the settings are in doubt.
const KEYS: usize = 3;
/// Keyframes larger than this are not tried.
const MOST_BYTES: u32 = 32 << 20;
/// Settings longer than this hold more than parameter sets.
const MOST_SETTINGS: usize = 1024;

/// The index with the one bit corrected that keeps every keyframe from decoding. `None` when the
/// settings are fine, or no single bit explains it.
pub(super) fn mend(
    src: &(impl ReadAt + Sync),
    moov: &Atom,
    tracks: &[TrackTables],
    broken: &Broken,
    cancel: &AtomicBool,
) -> Option<Atom> {
    let t = tracks.iter().find(|t| t.handler.0 == *b"vide")?;
    let trak = &moov.children()[t.moov_index];
    let path: [&[u8; 4]; 4] = [b"mdia", b"minf", b"stbl", b"stsd"];
    let stsd = trak.find(&path)?.payload()?.to_vec();
    let size = u32::from_be_bytes(stsd.get(8..12)?.try_into().ok()?) as usize;
    let end = (8 + size).min(stsd.len());
    let hevc = matches!(&t.codec.0, b"hvc1" | b"hev1");
    if !hevc && !matches!(&t.codec.0, b"avc1" | b"avc3") {
        return None;
    }
    // Keyframes nobody complained about, the smallest first.
    let bad = broken.get(&t.track_id);
    let sync = remux::sync_samples(trak)?;
    let all: Vec<usize> = (sync.iter())
        .map(|&s| s as usize)
        .filter(|&s| s >= 1 && s <= t.len())
        .map(|s| s - 1)
        .filter(|&i| t.sizes[i] <= MOST_BYTES)
        .collect();
    let whole = |i: &&usize| bad.is_none_or(|b| !b.contains(&(**i as u32)));
    let mut keys: Vec<usize> = all.iter().filter(whole).take(16).copied().collect();
    if keys.len() < 2 {
        // With wrong settings every picture can look broken.
        keys = all.into_iter().take(16).collect();
    }
    keys.sort_by_key(|&i| t.sizes[i]);
    keys.truncate(KEYS);
    let length = |p: Option<&Picture>| p.map_or(4, |p| p.length_size);
    let now = Picture::from_entry(&stsd[8..end]);
    let read = |i: usize, n: usize| {
        src.read_vec(t.offsets[i], t.sizes[i] as usize)
            .ok()
            .and_then(|b| start_codes(&b, n))
    };
    let frames: Vec<Vec<u8>> = keys
        .iter()
        .filter_map(|&i| read(i, length(now.as_ref())).or_else(|| read(i, 4)))
        .collect();
    if frames.len() < 2 {
        return None;
    }
    let good = |p: &Picture, f: &Vec<u8>| {
        p.decodes(f, cancel) && (!hevc || p.filled(f, cancel) != Some(false))
    };
    if let Some(p) = &now {
        if frames.iter().any(|f| good(p, f)) {
            return None;
        }
    }
    let kind: &[u8; 4] = if hevc { b"hvcC" } else { b"avcC" };
    let from = memchr::memmem::find(&stsd[..end], kind)? + 4;
    let to = (from + u32::from_be_bytes(stsd.get(from - 8..from - 4)?.try_into().ok()?) as usize)
        .saturating_sub(8)
        .min(end);
    if to <= from || to - from > MOST_SETTINGS {
        return None;
    }
    let raw: Vec<Vec<u8>> = (keys.iter())
        .filter_map(|&i| src.read_vec(t.offsets[i], t.sizes[i] as usize).ok())
        .collect();
    // A reader of the coded data is exact and fast: the bits it agrees with come first, and only
    // when none of them works does the decoder try the others.
    let changed = |k: usize| {
        let mut b = stsd[8..end].to_vec();
        b[from - 8 + k / 8] ^= 0x80 >> (k % 8);
        b
    };
    let fits = |k: &usize| {
        check_entry(&t.codec.0, &changed(*k))
            .is_some_and(|c| raw.iter().all(|f| c(f) == Verdict::Whole))
    };
    let (first, rest): (Vec<usize>, Vec<usize>) = (0..(to - from) * 8).partition(fits);
    // The first bit that works, in the order of the file, however many run at once.
    let k = [first, rest].iter().find_map(|bits| {
        let next = AtomicUsize::new(0);
        let best = AtomicUsize::new(usize::MAX);
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6));
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    while let Some(&k) = bits.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if k > best.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let Some(p) = Picture::from_entry(&changed(k)) else {
                            continue;
                        };
                        if frames.iter().all(|f| good(&p, f)) {
                            best.fetch_min(k, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        Some(best.into_inner()).filter(|&k| k != usize::MAX)
    })?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let mut fixed = stsd;
    fixed[from + k / 8] ^= 0x80 >> (k % 8);
    let mut out = moov.clone();
    out.children_mut()[t.moov_index].find_mut(&path)?.body = Body::Leaf(fixed);
    Some(out)
}

/// A sample with start codes in place of the lengths of its NAL units.
fn start_codes(sample: &[u8], length: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(sample.len() + 64);
    let mut at = 0;
    while at + length < sample.len() {
        let n = sample[at..at + length]
            .iter()
            .fold(0usize, |a, &b| a << 8 | b as usize);
        at += length;
        let nal = sample.get(at..at.checked_add(n)?)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
        at += n;
    }
    (!out.is_empty()).then_some(out)
}
