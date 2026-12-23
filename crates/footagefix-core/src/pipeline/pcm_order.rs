//! The byte order of uncompressed sound. The bytes of a sample can be stored either way round, and
//! only the sample entry says which. Settings from a built-in profile or put together from the
//! picture can have it wrong: the sound is then as long as it should be, and plays as noise.
//!
//! The sound itself tells: read the right way, neighbouring samples are close to each other.

use std::ops::Range;

use crate::mp4::reference::{RefTrack, Reference, TrackKind};
use crate::read_at::ReadAt;
use crate::scan::pcm_frame_bytes;

use super::generic::ScanOutput;

/// Bytes looked at in one chunk, and the most chunks of a track.
const PART: usize = 48 << 10;
const PARTS: usize = 24;
/// The other order has to be this many times smoother before the settings are overruled.
const CLEARLY: f64 = 4.0;

/// The order a sample entry states (`true`: big-endian), and where in the entry it does so.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stated {
    /// `twos` and `sowt`: the name of the entry.
    Name,
    /// `lpcm`: bit 1 of the format flags (a big-endian number whose last byte is here).
    Flag(usize),
    /// `ipcm`: bit 0 of the format flags in `pcmC` is set for little-endian.
    PcmC(usize),
    /// `in24`, `in32`: the `enda` box is 1 for little-endian (its last byte is here).
    Enda(usize),
}

fn stated(entry: &[u8]) -> Option<(Stated, bool)> {
    let within = |tag: &[u8; 4]| {
        entry
            .windows(4)
            .position(|w| w == tag)
            .map(|i| i + 4)
            .filter(|i| i + 6 <= entry.len())
    };
    match entry.get(4..8)? {
        b"twos" => Some((Stated::Name, true)),
        b"sowt" => Some((Stated::Name, false)),
        b"lpcm" if entry.get(16..18)? == [0, 2] => {
            let at = 60 + 3;
            let f = *entry.get(at)?;
            // Not for floating point.
            (f & 1 == 0).then_some((Stated::Flag(at), f & 2 != 0))
        }
        b"ipcm" => {
            let at = within(b"pcmC")? + 4;
            Some((Stated::PcmC(at), entry[at] & 1 == 0))
        }
        b"in24" | b"in32" => {
            let at = entry
                .windows(4)
                .position(|w| w == b"enda")
                .map(|i| i + 5)
                .filter(|&i| i < entry.len())?;
            Some((Stated::Enda(at), entry[at] == 0))
        }
        _ => None,
    }
}

fn turn(entry: &mut [u8], how: Stated) {
    match how {
        Stated::Name => {
            let other = if &entry[4..8] == b"twos" {
                b"sowt"
            } else {
                b"twos"
            };
            entry[4..8].copy_from_slice(other);
        }
        Stated::Flag(at) => entry[at] ^= 2,
        Stated::PcmC(at) | Stated::Enda(at) => entry[at] ^= 1,
    }
}

/// How far neighbouring samples lie apart, read both ways: (big-endian, little-endian).
/// `width` is the size of one sample in bytes, `frame` that of one sample of every channel.
pub(super) fn steps(data: &[u8], width: usize, frame: usize) -> (f64, f64) {
    let value = |at: usize, big: bool| {
        let (hi, lo) = if big {
            (data[at], data[at + 1])
        } else {
            (data[at + width - 1], data[at + width - 2])
        };
        i16::from_be_bytes([hi, lo]) as f64
    };
    let mut sum = (0.0, 0.0);
    let mut at = 0;
    while at + 2 * frame <= data.len() {
        for c in (0..frame).step_by(width) {
            let (a, b) = (at + c, at + frame + c);
            sum.0 += (value(b, true) - value(a, true)).abs();
            sum.1 += (value(b, false) - value(a, false)).abs();
        }
        at += frame;
    }
    sum
}

/// The order the sound of track `i` is really in, when it is clear.
fn heard<R: ReadAt + ?Sized>(
    src: &R,
    scan: &ScanOutput,
    i: usize,
    width: usize,
    frame: usize,
) -> Option<bool> {
    let chunks: Vec<_> = scan.samples.iter().filter(|s| s.track == i).collect();
    let step = chunks.len().div_ceil(PARTS).max(1);
    let (mut big, mut little) = (0.0, 0.0);
    for s in chunks.iter().step_by(step) {
        let n = (s.size as usize).min(PART) / frame * frame;
        let (b, l) = steps(&src.read_vec(s.offset, n).ok()?, width, frame);
        big += b;
        little += l;
    }
    if little > big * CLEARLY && little > 0.0 {
        Some(true)
    } else if big > little * CLEARLY && big > 0.0 {
        Some(false)
    } else {
        None
    }
}

/// Bytes per sample (2 or 3) of the uncompressed stereo sound in `ranges`, when some of them clearly
/// are such sound (damaged pictures lie beside it): read the right way it is smooth or quiet, any other way it is noise.
pub fn stereo_width<R: ReadAt + ?Sized>(src: &R, ranges: &[Range<u64>]) -> Option<usize> {
    const PIECE: u64 = 12 << 10;
    const VOTES: usize = 4;
    let mut pieces: Vec<u64> = ranges
        .iter()
        .flat_map(|r| (1..=(r.end - r.start) / PIECE).map(|k| r.end - k * PIECE))
        .collect();
    let step = pieces.len().div_ceil(4 * PARTS).max(1);
    pieces = pieces.into_iter().step_by(step).collect();
    let mut votes = [0usize; 4];
    for &at in &pieces {
        let data = src.read_vec(at, PIECE as usize).ok()?;
        if data.iter().filter(|&&b| b == 0).count() * 2 > data.len() {
            continue;
        }
        // Where a sample starts is not known either.
        let best = |width: usize| {
            (0..width)
                .map(|from| {
                    let (big, little) = steps(&data[from..], width, 2 * width);
                    big.min(little) * width as f64
                })
                .fold(f64::INFINITY, f64::min)
        };
        let (two, three) = (best(2), best(3));
        if two * CLEARLY < three {
            votes[2] += 1;
        } else if three * CLEARLY < two {
            votes[3] += 1;
        }
    }
    let width = if votes[2] > votes[3] { 2 } else { 3 };
    (votes[width] >= VOTES).then_some(width)
}

fn is_pcm(t: &RefTrack) -> bool {
    t.kind == TrackKind::PcmAudio
}

/// The uncompressed sound tracks of the settings, when they are all of one kind: their numbers, the
/// bytes of one sample, and those of one sample of every channel.
pub fn tracks(reference: &Reference) -> Option<(Vec<usize>, usize, usize)> {
    let mut found = Vec::new();
    let mut sizes = None;
    for (i, t) in reference.tracks.iter().enumerate().filter(|x| is_pcm(x.1)) {
        let own = sizes_of(reference, t)?;
        if *sizes.get_or_insert(own) != own {
            return None;
        }
        found.push(i);
    }
    sizes.map(|(width, frame)| (found, width, frame))
}

/// Bytes of one sample, and of one sample of every channel.
fn sizes_of(reference: &Reference, t: &RefTrack) -> Option<(usize, usize)> {
    let stsd = entries(reference, t)?;
    let codec = crate::fourcc::FourCC::new(stsd.get(12..16)?.try_into().ok()?);
    let frame = pcm_frame_bytes(&stsd[8..], codec)? as usize;
    let width = [2usize, 3, 4]
        .into_iter()
        .find(|w| frame == w * channels(&stsd[8..]))?;
    Some((width, frame))
}

/// The payload of the track's `stsd` box; the first entry starts at byte 8.
fn entries(reference: &Reference, t: &RefTrack) -> Option<Vec<u8>> {
    let stsd = reference
        .trak(t)
        .find(&[b"mdia", b"minf", b"stbl", b"stsd"])?;
    Some(stsd.payload()?.to_vec())
}

/// The settings with the byte order that the sound found in the file is in. `None` when they are
/// right, or when the sound does not tell (silence, noise).
pub fn corrected<R: ReadAt + ?Sized>(
    src: &R,
    scan: &ScanOutput,
    reference: &Reference,
) -> Option<Reference> {
    let mut moov = reference.moov.clone();
    let mut changed = false;
    // Tracks of one kind are recorded alike: a silent one follows the others.
    let mut verdict: Option<bool> = None;
    let mut wrong = Vec::new();
    for (i, t) in reference.tracks.iter().enumerate().filter(|x| is_pcm(x.1)) {
        let Some((_, big)) = entries(reference, t).and_then(|e| stated(e.get(8..)?)) else {
            continue;
        };
        let Some((width, frame)) = sizes_of(reference, t) else {
            continue;
        };
        let own = heard(src, scan, i, width, frame);
        verdict = verdict.or(own);
        wrong.push((t.moov_index, big, own));
    }
    for (at, big, own) in wrong {
        if own.or(verdict).is_none_or(|v| v == big) {
            continue;
        }
        let stsd = moov.children_mut()[at].find_mut(&[b"mdia", b"minf", b"stbl", b"stsd"])?;
        let mut p = stsd.payload()?.to_vec();
        let (how, _) = stated(&p[8..])?;
        turn(&mut p[8..], how);
        *stsd = crate::mp4::atom::Atom::leaf(b"stsd", p);
        changed = true;
    }
    if !changed {
        return None;
    }
    Reference::from_parts(
        &reference.path,
        reference.file_size,
        reference.ftyp.clone(),
        moov,
    )
    .ok()
}

fn channels(entry: &[u8]) -> usize {
    let be = |at: usize, n: usize| {
        entry
            .get(at..at + n)
            .map_or(0, |b| b.iter().fold(0usize, |v, &x| v << 8 | x as usize))
    };
    if be(16, 2) == 2 { be(48, 4) } else { be(24, 2) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::generic::ScannedSample;

    /// A quiet tone in 24 bits, two tracks; the second is silent.
    fn sound(big: bool) -> Vec<u8> {
        let mut d = Vec::new();
        for i in 0..8000 {
            let v = ((i as f64 / 30.0).sin() * 400_000.0) as i32;
            let b = v.to_be_bytes();
            if big {
                d.extend([b[1], b[2], b[3]]);
            } else {
                d.extend([b[3], b[2], b[1]]);
            }
        }
        d.extend(vec![0u8; 24_000]);
        d
    }

    fn profile(kind: &str) -> (Reference, Vec<usize>) {
        let r = crate::bank::bank()
            .iter()
            .filter_map(|p| p.to_reference().ok())
            .find(|r| {
                let mut n = r.tracks.iter().filter(|t| is_pcm(t));
                n.next().is_some_and(|t| t.codec.to_string() == kind) && n.next().is_some()
            })
            .unwrap();
        let pcm = r
            .tracks
            .iter()
            .enumerate()
            .filter(|x| is_pcm(x.1))
            .map(|x| x.0)
            .collect();
        (r, pcm)
    }

    fn order(r: &Reference, i: usize) -> bool {
        let stsd = r
            .trak(&r.tracks[i])
            .find(&[b"mdia", b"minf", b"stbl", b"stsd"])
            .unwrap();
        stated(&stsd.payload().unwrap()[8..]).unwrap().1
    }

    #[test]
    fn sound_in_the_other_byte_order_is_noticed() {
        for kind in ["ipcm", "lpcm"] {
            let (r, pcm) = profile(kind);
            let scan = ScanOutput {
                samples: (0..2)
                    .map(|k| ScannedSample {
                        track: pcm[k],
                        offset: 24_000 * k as u64,
                        size: 24_000,
                        keyframe: true,
                        time_hint: None,
                    })
                    .collect(),
                ..Default::default()
            };
            let has = order(&r, pcm[0]);
            // Right as it is: nothing to do.
            assert!(corrected(&sound(has).as_slice(), &scan, &r).is_none());
            let new = corrected(&sound(!has).as_slice(), &scan, &r).unwrap();
            assert_eq!(order(&new, pcm[0]), !has, "{kind}");
            assert_eq!(order(&new, pcm[1]), !has, "the silent track follows");
            // Silence says nothing.
            assert!(corrected(&vec![0u8; 48_000].as_slice(), &scan, &r).is_none());
        }
    }

    #[test]
    fn stereo_sound_in_unknown_bytes_is_recognized() {
        let tone = |width: usize, big: bool| -> Vec<u8> {
            (0..30_000)
                .flat_map(|i| {
                    let v = ((i as f64 / 50.0 + (i % 2) as f64).sin() * 1.0e9) as i32;
                    let mut b = v.to_be_bytes()[..width].to_vec();
                    if !big {
                        b.reverse();
                    }
                    b
                })
                .collect()
        };
        for (width, big) in [(2, true), (2, false), (3, true), (3, false)] {
            let d = tone(width, big);
            let all = 0..d.len() as u64;
            assert_eq!(stereo_width(&d.as_slice(), &[all]), Some(width), "{big}");
        }
        let mut x = 7u64;
        let noise: Vec<u8> = (0..90_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        let all = 0..90_000;
        assert_eq!(
            stereo_width(&noise.as_slice(), std::slice::from_ref(&all)),
            None
        );
        assert_eq!(stereo_width(&vec![0u8; 90_000].as_slice(), &[all]), None);
    }

    #[test]
    fn each_sample_entry_is_turned_in_its_own_place() {
        let mut twos = b"\0\0\0\x24twos".to_vec();
        twos.extend([0; 28]);
        let (how, big) = stated(&twos).unwrap();
        assert!(big);
        turn(&mut twos, how);
        assert_eq!(&twos[4..8], b"sowt");
        assert!(!stated(&twos).unwrap().1);

        let mut in24 = b"\0\0\0\x30in24".to_vec();
        in24.extend([0; 28]);
        in24.extend(b"\0\0\0\x0aenda\0\x01\0\0");
        let (how, big) = stated(&in24).unwrap();
        assert!(!big);
        turn(&mut in24, how);
        assert!(stated(&in24).unwrap().1);
    }
}
