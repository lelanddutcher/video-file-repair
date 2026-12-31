//! What is left of an MP4 or MOV behind a lost start.
//!
//! A failed copy or a card fault often zeroes or overwrites the first kilobytes of a file. The
//! file type, the head of the media box and the first pictures are gone, and nothing at the start
//! says what the file is. The rest is untouched: most cameras write the index (`moov`) behind the
//! media, and a fragmented file has a small index (`moof`) in front of every stretch of media.
//!
//! [`boxes`] finds them. The letters `moov` alone prove nothing: an archive or a disk image can hold
//! a whole MP4 somewhere inside. An index counts only when the places it lists, counted from the
//! start of *this* file, hold what it says.

use std::io;

use crate::fourcc::FourCC;
use crate::mp4::atom::{self, Atom, TopBox};
use crate::mp4::flatten::{self, Tail};
use crate::mp4::remux::{self, TrackTables};
use crate::read_at::ReadAt;

use super::datacheck;

/// How far from the end of the file the index is looked for.
const FROM_END: u64 = 64 << 20;
/// How far behind the lost start the first fragment is looked for.
const FROM_START: u64 = 64 << 20;
const READ: u64 = 4 << 20;
/// Largest index read.
const MAX_MOOV: u64 = 1 << 30;

/// The boxes behind a lost start of `lost` bytes, in the order of the file. The first is an `mdat`
/// without a header that stands for everything before the index. `None` when nothing proves that
/// this is an MP4 or MOV.
pub fn boxes<R: ReadAt + Sync + ?Sized>(src: &R, lost: u64) -> Option<Vec<TopBox>> {
    match index(src, lost) {
        Ok(Some(b)) => Some(b),
        // Phones write `moof` boxes into the media of an ordinary file too, so this comes second.
        _ => fragments(src, lost).ok().flatten(),
    }
}

/// The file's index, looked for from the end.
fn index<R: ReadAt + Sync + ?Sized>(src: &R, lost: u64) -> io::Result<Option<Vec<TopBox>>> {
    let len = src.size();
    let floor = len.saturating_sub(FROM_END).max(lost);
    let mut hi = len;
    while hi > floor {
        let lo = hi.saturating_sub(READ).max(floor);
        // A name that lies across the edge of two reads.
        let b = src.read_vec(lo, ((hi + 16).min(len) - lo) as usize)?;
        for i in memchr::memmem::rfind_iter(&b, b"moov") {
            let Some(at) = i.checked_sub(4) else { continue };
            // Every index starts with the movie header.
            if b.get(at + 12..at + 16) != Some(b"mvhd") {
                continue;
            }
            let size = u32::from_be_bytes(b[at..i].try_into().expect("four bytes")) as u64;
            let at = lo + at as u64;
            if size > MAX_MOOV || at + size > len {
                continue;
            }
            let bytes = src.read_vec(at, size as usize)?;
            let Some(moov) = atom::parse_atoms(&bytes).ok().and_then(|mut v| v.pop()) else {
                continue;
            };
            if describes(src, &moov, at, lost) {
                let mut out = vec![TopBox {
                    kind: FourCC::new(b"mdat"),
                    offset: 0,
                    header_len: 0,
                    size: at,
                }];
                out.extend(boxes_from(src, at)?);
                return Ok(Some(out));
            }
        }
        hi = lo;
    }
    Ok(None)
}

/// The chain of boxes that starts at `at`.
fn boxes_from<R: ReadAt + ?Sized>(src: &R, at: u64) -> io::Result<Vec<TopBox>> {
    let rest = atom::scan_top_level(&Tail { src, from: at })?;
    Ok(rest
        .into_iter()
        .map(|b| TopBox {
            offset: b.offset + at,
            ..b
        })
        .collect())
}

/// Whether the places an index at `at` lists hold what it says.
fn describes<R: ReadAt + Sync + ?Sized>(src: &R, moov: &Atom, at: u64, lost: u64) -> bool {
    let tracks: Vec<TrackTables> = remux::read_tracks(moov, src.size())
        .into_iter()
        .flatten()
        .collect();
    let Some(v) = tracks.iter().find(|t| t.handler.0 == *b"vide") else {
        return false;
    };
    // The index follows the media.
    if v.is_empty() || tracks.iter().any(|t| t.samples_within(at) < t.len()) {
        return false;
    }
    let samples: Vec<(u64, u32)> = v
        .offsets
        .iter()
        .copied()
        .zip(v.sizes.iter().copied())
        .filter(|s| s.0 >= lost)
        .collect();
    let trak = &moov.children()[v.moov_index];
    match datacheck::try_some(src, v.codec, trak, &samples) {
        Some((good, tried)) => good > 0 && good * 2 >= tried,
        // A codec that cannot be checked: the media must end exactly where the index or another
        // box starts.
        None => {
            let end = (tracks.iter())
                .flat_map(|t| t.offsets.iter().zip(&t.sizes))
                .map(|(&o, &s)| o + s as u64)
                .max()
                .unwrap_or(0);
            end == at || boxes_from(src, end).is_ok_and(|b| b.iter().any(|b| b.offset == at))
        }
    }
}

/// The fragments behind the lost start: each a `moof` with its `mdat` right behind it.
fn fragments<R: ReadAt + ?Sized>(src: &R, lost: u64) -> io::Result<Option<Vec<TopBox>>> {
    let len = src.size();
    let to = lost.saturating_add(FROM_START).min(len);
    let mut from = lost;
    while let Some(at) = flatten::next_moof(src, from, to)? {
        let chain = boxes_from(src, at)?;
        let is = |i: usize, k: &[u8; 4]| chain.get(i).is_some_and(|b| b.kind.0 == *k);
        let next = |b: &TopBox| {
            b.offset.saturating_add(b.size) >= len
                || chain
                    .get(2)
                    .is_some_and(|n| flatten::is_fragment_box(&n.kind))
        };
        if is(0, b"moof") && is(1, b"mdat") && next(&chain[1]) {
            return flatten::all_boxes_from(src, at).map(Some);
        }
        from = at + 8;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_alone_prove_nothing() {
        // Noise with the names of boxes strewn in: neither an index nor a fragment.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut b: Vec<u8> = (0..3 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        for (i, name) in [b"moov", b"moof", b"mdat", b"mvhd"]
            .iter()
            .cycle()
            .enumerate()
        {
            let at = 1000 + i * 40_000;
            if at + 32 > b.len() {
                break;
            }
            b[at..at + 4].copy_from_slice(&200u32.to_be_bytes());
            b[at + 4..at + 8].copy_from_slice(*name);
            b[at + 8..at + 12].copy_from_slice(&16u32.to_be_bytes());
            b[at + 12..at + 16].copy_from_slice(if i % 2 == 0 { b"mvhd" } else { b"mfhd" });
        }
        assert!(boxes(&b, 0).is_none());
        assert!(boxes(&vec![0u8; 100_000], 100_000).is_none());
        assert!(boxes(&Vec::<u8>::new(), 0).is_none());
    }
}
