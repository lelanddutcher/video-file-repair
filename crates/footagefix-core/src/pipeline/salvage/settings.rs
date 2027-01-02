//! One flipped bit in the decoder settings (`avcC`, `hvcC`) of an index.
//!
//! Every bit that a decoder uses is tried. Most are ruled out without one: the strict reader
//! ([`crate::codec::strict`]) reads the pictures with the changed settings, and with wrong ones they do not end where
//! they must. ffmpeg judges the rest. What the settings say beside the parameter sets (x265 stores two kilobytes
//! of its own options there) is not tried.
//!
//! How much is tried depends on the recording only ([`MOST_WORK`]), so that the answer is the same on every computer.
//! When a computer is too slow for that, the search says so instead of an answer ([`Search::TooSlow`]).

use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::codec::strict::{Verdict, check_entry};
use crate::mp4::atom::{Atom, Body};
use crate::mp4::remux::{self, TrackTables};
use crate::read_at::ReadAt;

use super::super::picture::{Picture, Shown, Stopped};
use super::Broken;

/// Keyframes that all have to fail before the settings are in doubt.
const KEYS: usize = 3;
/// Pictures between keyframes that show whether the settings suit them too.
const BETWEEN: usize = 12;
/// Bytes of all those pictures together. Larger ones are not tried.
const MOST_BYTES: usize = 32 << 20;
/// Parameter sets take some hundred bytes. What lies behind this many is not tried.
const MOST_SETTINGS: usize = 1024;
/// Work for a decoder: 10 for each bit tried, and 1 for each 100,000 points of its picture. About 960 bits for
/// 1920 x 1080.
const MOST_WORK: u64 = 30_000;
/// Nobody waits longer. A search takes seconds; a computer that needs this long is out of order or very busy.
const MOST_TIME: Duration = Duration::from_secs(600);

/// What the search found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    /// The settings are fine, or no single bit explains what is wrong.
    Nothing,
    Found(WrongBit),
    /// A decoder did not answer in time, so nobody knows.
    TooSlow,
}

/// The bit that is wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrongBit {
    /// The byte in the sample description box (`stsd`), and the bit to turn.
    at: usize,
    mask: u8,
    /// The only correction. False when others work too and may give another picture.
    pub(super) sure: bool,
}

impl WrongBit {
    /// The index with this bit corrected.
    pub(super) fn mend(&self, moov: &Atom) -> Option<Atom> {
        let i = (moov.children().iter()).position(|t| {
            t.find(&[b"mdia", b"hdlr"])
                .and_then(|h| h.payload()?.get(8..12).map(|k| k == b"vide"))
                .unwrap_or(false)
        })?;
        let mut out = moov.clone();
        let stsd = out.children_mut()[i].find_mut(&STSD)?;
        let mut bytes = stsd.payload()?.to_vec();
        *bytes.get_mut(self.at)? ^= self.mask;
        stsd.body = Body::Leaf(bytes);
        Some(out)
    }
}

const STSD: [&[u8; 4]; 4] = [b"mdia", b"minf", b"stbl", b"stsd"];

/// The bytes of the settings that a decoder uses: the head, and the parameter sets. `None` when they cannot
/// be told from the rest, because a length among them is wrong.
fn used(c: &[u8], hevc: bool) -> Option<Vec<Range<usize>>> {
    let length = |at: usize| Some(u16::from_be_bytes([*c.get(at)?, *c.get(at + 1)?]) as usize);
    let mut out = Vec::new();
    let mut at;
    if hevc {
        out.push(0..23);
        at = 23;
        for _ in 0..*c.get(22)? {
            let kind = c.get(at)? & 0x3f;
            let count = length(at + 1)?;
            out.push(at..at + 3);
            at += 3;
            for _ in 0..count {
                let n = length(at)?;
                if (32..=34).contains(&kind) {
                    out.push(at..at + 2 + n);
                }
                at += 2 + n;
            }
        }
    } else {
        out.push(0..6);
        at = 6;
        for sets in 0..2 {
            let mut count = c.get(5)? & 0x1f;
            if sets == 1 {
                count = *c.get(at)?;
                out.push(at..at + 1);
                at += 1;
            }
            for _ in 0..count {
                let n = length(at)?;
                out.push(at..at + 2 + n);
                at += 2 + n;
            }
        }
    }
    (at <= c.len()).then_some(out)
}

/// What the strict reader says about all pictures together.
fn read_all(codec: &[u8; 4], entry: &[u8], pictures: &[Vec<u8>]) -> Verdict {
    // Settings that cannot be read are wrong ones.
    let Some(check) = check_entry(codec, entry) else {
        return Verdict::Broken;
    };
    let mut all = Verdict::Whole;
    for p in pictures {
        match check(p) {
            Verdict::Broken => return Verdict::Broken,
            Verdict::Unknown => all = Verdict::Unknown,
            Verdict::Whole | Verdict::Likely => {}
        }
    }
    all
}

/// Looks for the one bit that keeps every keyframe, or most pictures between them, from decoding.
pub(super) fn find(
    src: &(impl ReadAt + Sync),
    moov: &Atom,
    tracks: &[TrackTables],
    broken: &Broken,
    cancel: &AtomicBool,
) -> Search {
    search(src, moov, tracks, broken, cancel, MOST_TIME).unwrap_or(Search::Nothing)
}

/// Bits that work, and what the first picture looks like with each.
type Works = Vec<(usize, Option<Shown>)>;

fn search(
    src: &(impl ReadAt + Sync),
    moov: &Atom,
    tracks: &[TrackTables],
    broken: &Broken,
    cancel: &AtomicBool,
    most_time: Duration,
) -> Option<Search> {
    let t = tracks.iter().find(|t| t.handler.0 == *b"vide")?;
    let trak = &moov.children()[t.moov_index];
    let stsd = trak.find(&STSD)?.payload()?.to_vec();
    let size = u32::from_be_bytes(stsd.get(8..12)?.try_into().ok()?) as usize;
    let end = size.checked_add(8)?.min(stsd.len());
    let hevc = matches!(&t.codec.0, b"hvc1" | b"hev1");
    if !hevc && !matches!(&t.codec.0, b"avc1" | b"avc3") {
        return None;
    }
    // Keyframes nobody complained about, the smallest first.
    let bad = broken.get(&t.track_id);
    let sync = remux::sync_samples(trak)?;
    let fits = |i: usize| t.sizes[i] as usize <= MOST_BYTES / (KEYS + BETWEEN);
    let all: Vec<usize> = (sync.iter())
        .map(|&s| s as usize)
        .filter(|&s| s >= 1 && s <= t.len())
        .map(|s| s - 1)
        .filter(|&i| fits(i))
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
    let now = Picture::from_entry(stsd.get(8..end)?);
    let sample = |i: &usize| src.read_vec(t.offsets[*i], t.sizes[*i] as usize).ok();
    let mut raw: Vec<Vec<u8>> = keys.iter().filter_map(sample).collect();
    let frames: Vec<Vec<u8>> = (raw.iter())
        .filter_map(|b| start_codes(b, length(now.as_ref())).or_else(|| start_codes(b, 4)))
        .collect();
    let between = || -> Vec<Vec<u8>> {
        (0..t.len())
            .step_by((t.len() / (2 * BETWEEN)).max(1))
            .filter(|i| !sync.contains(&(*i as u32 + 1)) && fits(*i))
            .take(BETWEEN)
            .filter_map(|i| sample(&i))
            .collect()
    };
    // One keyframe that does not decode can be broken itself. With wrong settings the others are too.
    let single = frames.len() == 1;
    if frames.is_empty() {
        return None;
    }

    let kind: &[u8; 4] = if hevc { b"hvcC" } else { b"avcC" };
    // Behind the head of the description: a box has a length in front of its name.
    let from = 8 + memchr::memmem::find(stsd.get(8..end)?, kind)? + 4;
    let box_size = u32::from_be_bytes(stsd.get(from - 8..from - 4)?.try_into().ok()?) as usize;
    let to = (from + box_size.checked_sub(8)?).min(end);
    let settings = &stsd[from..to];
    let bytes: Vec<usize> = match used(settings, hevc) {
        Some(r) => r.into_iter().flatten().collect(),
        None => (0..settings.len()).collect(),
    };
    let bits: Vec<usize> = (bytes.into_iter().filter(|&b| b < MOST_SETTINGS))
        .flat_map(|b| b * 8..b * 8 + 8)
        .collect();

    // `stop` ends what runs; `slow` says that it was no answer.
    let stop = AtomicBool::new(false);
    let slow = AtomicBool::new(false);
    let late = |_: Stopped| {
        slow.store(true, Ordering::Relaxed);
        stop.store(true, Ordering::Relaxed);
    };
    std::thread::scope(|s| {
        let clock = s.spawn(|| {
            let start = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) || start.elapsed() > most_time {
                    late(Stopped);
                }
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        let found = (|| -> Option<(Works, bool)> {
            let good = |p: &Picture, f: &Vec<u8>| p.suits(f, &stop).map_err(late);
            let mut keys_decode = false;
            for f in now.iter().flat_map(|p| frames.iter().map(move |f| (p, f))) {
                keys_decode = good(f.0, f.1).ok()?;
                if keys_decode {
                    break;
                }
            }
            if keys_decode {
                // Some settings matter only between keyframes, such as the list of pictures to refer to.
                let between = between();
                let check = check_entry(&t.codec.0, &stsd[8..end])?;
                let bad = between.iter().filter(|f| check(f) == Verdict::Broken);
                if bad.count() * 2 <= between.len() {
                    return None;
                }
                raw.extend(between);
            } else if single {
                let between = between();
                if between.len() < 2 {
                    return None;
                }
                raw.extend(between);
            }
            let changed = |k: usize| {
                let mut b = stsd[8..end].to_vec();
                b[from - 8 + k / 8] ^= 0x80 >> (k % 8);
                b
            };
            // A bit that changes nothing a decoder is told changes nothing it says.
            let news = |k: usize| {
                let p = Picture::from_entry(&changed(k))?;
                (now.as_ref().is_none_or(|n| !n.says_the_same(&p))).then_some(p)
            };
            let judged: Vec<(usize, Verdict)> = side_by_side(&bits, &stop, |k| {
                news(k)?;
                Some(read_all(&t.codec.0, &changed(k), &raw))
            });
            let mut work = MOST_WORK;
            let mut all_tried = true;
            // Those the decoder has time for.
            let mut of = |v: Verdict| -> Vec<usize> {
                let mut out = Vec::new();
                for &(k, _) in judged.iter().filter(|j| j.1 == v) {
                    let points = news(k).and_then(|p| p.display()).unwrap_or((0, 0));
                    let cost = 10 + points.0 as u64 * points.1 as u64 / 100_000;
                    let Some(left) = work.checked_sub(cost) else {
                        all_tried = false;
                        break;
                    };
                    work = left;
                    out.push(k);
                }
                out
            };
            if keys_decode {
                // The decoder has nothing to say about the keyframes here, and all pictures read well.
                let works = of(Verdict::Whole).into_iter().map(|k| (k, None)).collect();
                return Some((works, all_tried));
            }
            // Where the strict reader cannot tell, the decoder has to. One keyframe is too little for it.
            let kinds: &[Verdict] = if single {
                &[Verdict::Whole]
            } else {
                &[Verdict::Whole, Verdict::Unknown]
            };
            for &v in kinds {
                let works = side_by_side(&of(v), &stop, |k| {
                    let p = news(k)?;
                    for f in &frames {
                        if !good(&p, f).ok()? {
                            return None;
                        }
                    }
                    Some(Some(p.first_shown(&frames[0], &stop).map_err(late).ok()?))
                });
                if !works.is_empty() {
                    return Some((works, all_tried));
                }
            }
            None
        })();
        stop.store(true, Ordering::Relaxed);
        clock.thread().unpark();
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if slow.load(Ordering::Relaxed) {
            return Some(Search::TooSlow);
        }
        let (works, all_tried) = found?;
        // The sample description states the size of the picture too.
        let stated = |i: usize| u16::from_be_bytes([stsd[i], stsd[i + 1]]) as u32;
        let size = (stsd.len() > 44).then(|| (stated(40), stated(42)));
        let (k, sure) = choose(works, size)?;
        Some(Search::Found(WrongBit {
            at: from + k / 8,
            mask: 0x80 >> (k % 8),
            sure: sure && all_tried,
        }))
    })
}

/// The bit to take of those that work, and whether that is no guess. Those come first whose picture has the
/// `size` the index states. What then still looks different, or could not be looked at, is a guess.
fn choose(mut works: Works, size: Option<(u32, u32)>) -> Option<(usize, bool)> {
    let right = |w: &(usize, Option<Shown>)| w.1.is_some_and(|s| s.0 == size);
    if works.iter().any(right) {
        works.retain(right);
    }
    let (k, first) = *works.first()?;
    let same = |w: &(usize, Option<Shown>)| matches!((w.1, first), (Some((a, Some(x))), Some((b, Some(y)))) if (a, x) == (b, y));
    Some((k, works.len() == 1 || works.iter().all(same)))
}

/// Runs `f` for each bit on several threads. The answers come in the order of `bits`.
fn side_by_side<T: Send>(
    bits: &[usize],
    stop: &AtomicBool,
    f: impl Fn(usize) -> Option<T> + Sync,
) -> Vec<(usize, T)> {
    let next = AtomicUsize::new(0);
    let found: Mutex<Vec<(usize, T)>> = Mutex::default();
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6));
    std::thread::scope(|s| {
        for _ in 0..workers.min(bits.len()) {
            s.spawn(|| {
                while let Some(&k) = bits.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Some(x) = f(k) {
                        found.lock().unwrap().push((k, x));
                    }
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|x| x.0);
    found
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_corrections_are_a_guess_unless_they_look_the_same() {
        let size = Some((640, 360));
        let shown = |w, sum| Some((Some((w, 360)), sum));
        let of = |works: &[(usize, Option<Shown>)]| choose(works.to_vec(), size);
        assert_eq!(of(&[]), None);
        assert_eq!(of(&[(7, None)]), Some((7, true)));
        let same = [(7, shown(640, Some(5))), (9, shown(640, Some(5)))];
        assert_eq!(of(&same), Some((7, true)));
        let different = [(7, shown(640, Some(5))), (9, shown(640, Some(6)))];
        assert_eq!(of(&different), Some((7, false)));
        // No picture came out, so nobody compared them.
        let unseen = [(7, shown(640, None)), (9, shown(640, None))];
        assert_eq!(of(&unseen), Some((7, false)));
        // Settings that matter only between keyframes: the first picture says nothing.
        assert_eq!(of(&[(7, None), (9, None)]), Some((7, false)));
        // The index knows the size.
        let other = [(7, shown(704, Some(5))), (9, shown(640, Some(6)))];
        assert_eq!(of(&other), Some((9, true)));
    }

    #[test]
    fn only_what_a_decoder_uses_is_tried() {
        // Two arrays: a parameter set of 5 bytes, and a message (39) of 2000.
        let mut c = vec![0u8; 23];
        c[22] = 2;
        c.extend([33, 0, 1, 0, 5, 1, 2, 3, 4, 5]);
        c.extend([39, 0, 1, 7, 208]);
        c.extend([9; 2000]);
        assert_eq!(used(&c, true).unwrap(), [0..23, 23..26, 26..33, 33..36]);
        // A wrong length: nobody can tell.
        c[26] = 0x80;
        assert_eq!(used(&c, true), None);
        let a = [
            1, 100, 0, 40, 255, 225, 0, 2, 7, 7, 1, 0, 1, 8, 253, 248, 248, 0,
        ];
        assert_eq!(used(&a, false).unwrap(), [0..6, 6..10, 10..11, 11..14]);
    }
}
