//! The first ProRes or AV1 picture in data of an unknown kind.
//!
//! H.264 and HEVC frames are found by their rows of units
//! ([`crate::diagnose::find_frames`]). ProRes and AV1 frames stand alone between pieces of sound, so
//! there is no row, but each describes itself in detail. One picture that reads well is not enough
//! to call unknown data a recording: a second one that agrees with it must follow.

use std::io;

use crate::codec::av1;
use crate::read_at::ReadAt;

use super::framed::{FramedKind, FramedScanner};
use super::window::Window;

/// Where the pictures start, and what they are.
#[derive(Clone, Debug, PartialEq)]
pub struct First {
    pub at: u64,
    pub kind: FramedKind,
    pub width: u32,
    pub height: u32,
    /// AV1: the unit (OBU) with the sequence header, its own header included.
    pub sequence: Vec<u8>,
}

/// How far behind the first picture the second one may start: pictures of 8K ProRes fill megabytes, and
/// AV1 repeats its sequence header only at a keyframe.
const SECOND: u64 = 64 << 20;
const READ: usize = 1 << 20;
/// A sequence header is short.
const MAX_SEQUENCE: usize = 128;

/// Looks for the first picture that starts in `from..to`.
pub fn find(src: &dyn ReadAt, from: u64, to: u64) -> io::Result<Option<First>> {
    let size = src.size();
    let to = to.min(size);
    let mut w = Window::new(src, 8 << 20);
    let mut at = from;
    while at < to {
        // A little more than the piece, for a picture that starts at its end.
        let b = w.get(at, READ + 256)?.to_vec();
        let n = READ.min(b.len()).min((to - at) as usize);
        for i in memchr::memchr2_iter(b'i', 0x0a, &b[..n]) {
            let first = if b[i] == b'i' {
                match i.checked_sub(4) {
                    Some(i) if b[i + 4..].starts_with(b"icpf") => {
                        prores(&mut w, at + i as u64, size)?
                    }
                    _ => None,
                }
            } else {
                sequence(&b[i..]).map(|(width, height, n)| First {
                    at: at + i as u64,
                    kind: FramedKind::Av1,
                    width,
                    height,
                    sequence: b[i..i + n].to_vec(),
                })
            };
            let Some(first) = first else { continue };
            if confirmed(&mut w, &first, size)? {
                return Ok(Some(first));
            }
        }
        // `icpf` stands 4 bytes behind the start of its picture.
        at += (n as u64).saturating_sub(8).max(1);
        if n < READ {
            break;
        }
    }
    Ok(None)
}

fn prores(w: &mut Window, at: u64, size: u64) -> io::Result<Option<First>> {
    let mut s = FramedScanner::new(FramedKind::ProRes, None, 0, 0);
    let run = s.walk_run(w, at, size)?;
    Ok(s.dims
        .filter(|_| !run.aus.is_empty())
        .map(|(width, height)| First {
            at,
            kind: FramedKind::ProRes,
            width,
            height,
            sequence: Vec::new(),
        }))
}

/// A sequence header at the start of `b`: picture size and length of the unit.
fn sequence(b: &[u8]) -> Option<(u32, u32, usize)> {
    let h = av1::obu_header(b)?;
    let n = h.header_len + h.payload_len as usize;
    if h.obu_type != av1::OBU_SEQUENCE_HEADER || n > MAX_SEQUENCE || h.payload_len < 5 {
        return None;
    }
    let s = av1::parse_sequence_header(b.get(h.header_len..n)?).ok()?;
    let ok = (16..=16_384).contains(&s.max_width) && (16..=16_384).contains(&s.max_height);
    // A picture, or a description of one, comes next.
    let next = av1::obu_header(b.get(n..)?)?;
    (ok && matches!(next.obu_type, 3 | 5 | 6)).then_some((s.max_width, s.max_height, n))
}

/// Whether the picture is whole and another one like it follows.
fn confirmed(w: &mut Window, f: &First, size: u64) -> io::Result<bool> {
    let mut s = FramedScanner::new(f.kind, None, 0, 0);
    let run = s.walk_run(w, f.at, size)?;
    let Some(first) = run.aus.first().filter(|a| a.keyframe) else {
        return Ok(false);
    };
    if run.aus.len() > 1 {
        return Ok(true);
    }
    let mut at = first.offset + first.size;
    let to = at.saturating_add(SECOND).min(size);
    while at < to {
        let b = w.get(at, READ + MAX_SEQUENCE)?.to_vec();
        let n = READ.min(b.len()).min((to - at) as usize);
        let next = match f.kind {
            FramedKind::ProRes => memchr::memmem::find_iter(&b, b"icpf")
                .filter_map(|i| i.checked_sub(4))
                .map(|i| at + i as u64)
                .collect::<Vec<_>>(),
            FramedKind::Av1 => memchr::memmem::find_iter(&b, &f.sequence)
                .map(|i| at + i as u64)
                .collect(),
        };
        for p in next {
            let mut s = FramedScanner::new(f.kind, None, 0, 0);
            let run = s.walk_run(w, p, size)?;
            let same = f.kind == FramedKind::Av1 || s.dims == Some((f.width, f.height));
            if same && run.aus.first().is_some_and(|a| a.keyframe) {
                return Ok(true);
            }
        }
        if n < READ {
            break;
        }
        at += n as u64 - 8;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::super::framed::tests::{frame, obu, prores_frame};
    use super::*;

    fn noise(n: usize, seed: u64) -> Vec<u8> {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    fn found(b: &[u8]) -> Option<First> {
        find(&b, 0, b.len() as u64).unwrap()
    }

    #[test]
    fn prores_between_sound() {
        let mut b = noise(5001, 1);
        for _ in 0..3 {
            b.extend(prores_frame(9000, 640, 360, 0x5a));
            b.extend(noise(7680, 2));
        }
        let f = found(&b).unwrap();
        assert_eq!((f.at, f.kind), (5001, FramedKind::ProRes));
        assert_eq!((f.width, f.height), (640, 360));
        // One picture alone says too little, and so does a second of another size.
        let mut b = noise(5001, 1);
        b.extend(prores_frame(9000, 640, 360, 0x5a));
        b.extend(noise(7680, 2));
        assert_eq!(found(&b), None);
        b.extend(prores_frame(9000, 320, 180, 0x5a));
        b.extend(noise(7680, 2));
        assert_eq!(found(&b), None);
    }

    #[test]
    fn av1_between_sound() {
        let seq = obu(1, &av1::tests::sequence_header(640, 360));
        let mut b = noise(3000, 3);
        for _ in 0..2 {
            b.extend(&seq);
            b.extend(frame(0, true, 0, 4000));
            b.extend(noise(500, 4));
        }
        let f = found(&b).unwrap();
        assert_eq!((f.at, f.kind), (3000, FramedKind::Av1));
        assert_eq!((f.width, f.height, f.sequence), (640, 360, seq));
    }

    #[test]
    fn noise_is_no_picture() {
        for seed in 1..=8 {
            assert_eq!(found(&noise(4 << 20, seed)), None, "seed {seed}");
        }
    }
}
