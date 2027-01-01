//! One flipped bit in the decoder settings (`avcC`, `hvcC`) of an index.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::codec::strict::{Verdict, check_entry};
use crate::mp4::atom::{Atom, Body};
use crate::mp4::remux::{self, TrackTables};
use crate::read_at::ReadAt;

use super::super::picture::{Picture, Shown};
use super::Broken;

/// Keyframes that all have to fail before the settings are in doubt.
const KEYS: usize = 3;
/// Pictures between keyframes that show whether the settings suit them too.
const BETWEEN: usize = 12;
/// Keyframes larger than this are not tried.
const MOST_BYTES: u32 = 32 << 20;
/// The parameter sets come first in the settings. What lies behind this many bytes is something else.
const MOST_SETTINGS: usize = 1024;

/// The index with the one bit corrected that keeps every keyframe from decoding. `None` when the
/// settings are fine, or no single bit explains it. Also whether it is the only correction: false when
/// others work too and give another picture.
pub(super) fn mend(
    src: &(impl ReadAt + Sync),
    moov: &Atom,
    tracks: &[TrackTables],
    broken: &Broken,
    cancel: &AtomicBool,
) -> Option<(Atom, bool)> {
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
    let keys_decode = now
        .as_ref()
        .is_some_and(|p| frames.iter().any(|f| good(p, f)));
    let kind: &[u8; 4] = if hevc { b"hvcC" } else { b"avcC" };
    let from = memchr::memmem::find(&stsd[..end], kind)? + 4;
    let to = (from + u32::from_be_bytes(stsd.get(from - 8..from - 4)?.try_into().ok()?) as usize)
        .saturating_sub(8)
        .min(end)
        .min(from + MOST_SETTINGS);
    if to <= from {
        return None;
    }
    let sample = |i: &usize| src.read_vec(t.offsets[*i], t.sizes[*i] as usize).ok();
    let mut raw: Vec<Vec<u8>> = keys.iter().filter_map(sample).collect();
    // A reader of the coded data is exact and fast: the bits it agrees with come first, and only
    // when none of them works does the decoder try the others.
    let changed = |k: usize| {
        let mut b = stsd[8..end].to_vec();
        b[from - 8 + k / 8] ^= 0x80 >> (k % 8);
        b
    };
    let whole = |v: Verdict| matches!(v, Verdict::Whole | Verdict::Likely);
    if keys_decode {
        // Some settings matter only between keyframes, such as the list of pictures to refer to.
        let between: Vec<Vec<u8>> = (0..t.len())
            .step_by((t.len() / (2 * BETWEEN)).max(1))
            .filter(|i| !sync.contains(&(*i as u32 + 1)) && t.sizes[*i] <= MOST_BYTES)
            .take(BETWEEN)
            .filter_map(|i| sample(&i))
            .collect();
        let check = check_entry(&t.codec.0, &stsd[8..end])?;
        let bad = between.iter().filter(|f| check(f) == Verdict::Broken);
        if bad.count() * 2 <= between.len() {
            return None;
        }
        raw.extend(between);
    }
    let fits = |k: &usize| {
        check_entry(&t.codec.0, &changed(*k)).is_some_and(|c| raw.iter().all(|f| whole(c(f))))
    };
    let (first, rest): (Vec<usize>, Vec<usize>) = (0..(to - from) * 8).partition(fits);
    if keys_decode && first.is_empty() {
        return None;
    }
    let works = [first, rest].iter().find_map(|bits| {
        let next = AtomicUsize::new(0);
        let found: Mutex<Vec<(usize, Shown)>> = Mutex::default();
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6));
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    while let Some(&k) = bits.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let Some(p) = Picture::from_entry(&changed(k)) else {
                            continue;
                        };
                        if frames.iter().all(|f| good(&p, f)) {
                            let shown = p.first_shown(&frames[0], cancel);
                            found.lock().unwrap().push((k, shown));
                        }
                    }
                });
            }
        });
        let mut found = found.into_inner().unwrap();
        found.sort_unstable();
        (!found.is_empty()).then_some(found)
    })?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    // Several bits can work. The sample description states the size of the picture too; what then still
    // looks different is a guess.
    let stated = |i: usize| u16::from_be_bytes([stsd[i], stsd[i + 1]]) as u32;
    let size = (stsd.len() > 44).then(|| (stated(40), stated(42)));
    let mut works = works;
    if works.iter().any(|w| w.1.0 == size) {
        works.retain(|w| w.1.0 == size);
    }
    let k = works[0].0;
    let sure = works.iter().all(|w| w.1 == works[0].1);
    let mut fixed = stsd;
    fixed[from + k / 8] ^= 0x80 >> (k % 8);
    let mut out = moov.clone();
    out.children_mut()[t.moov_index].find_mut(&path)?.body = Body::Leaf(fixed);
    Some((out, sure))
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
