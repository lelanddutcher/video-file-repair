//! Is there really nothing in a file?
//!
//! "Nothing was recorded" is a promise: the app tells the person that the file holds nothing to
//! rescue, and "Move damaged files" picks it. So it is said only when every byte was looked at: the
//! file has no bytes, or only zeros, or a file header and only zeros after it. Data of an unknown
//! kind is not nothing.

use std::time::Instant;

use crate::mp4::atom::TopBox;
use crate::read_at::ReadAt;

/// Boxes that describe a recording and hold none of it.
const ABOUT: [&[u8; 4]; 8] = [
    b"ftyp", b"styp", b"moov", b"uuid", b"meta", b"udta", b"pnot", b"PICT",
];
/// Boxes for the recording, or for room. They must hold only zeros.
const ROOM: [&[u8; 4]; 5] = [b"mdat", b"free", b"skip", b"wide", b"junk"];
/// Larger than any header but an index: a box of this size may hold anything.
const MAX_ABOUT: u64 = 4 << 20;

const PROBES: u64 = 512;
const PROBE: u64 = 64 << 10;
const BLOCK: u64 = 4 << 20;

/// True when `src` holds nothing but the headers in `boxes` and zeros. `every_byte` reads all of the
/// zeros; without it, places spread over the file are enough (for an answer nobody acts on). A read
/// error, or `until` passing, gives `false`: not known.
pub(super) fn nothing_recorded<R: ReadAt + ?Sized>(
    src: &R,
    boxes: &[TopBox],
    every_byte: bool,
    until: Option<Instant>,
) -> bool {
    let len = src.size();
    let mut room = Vec::new();
    let mut pos = 0;
    for b in boxes {
        let is = |l: &[&[u8; 4]]| l.iter().any(|k| **k == b.kind.0);
        let body = b.offset.saturating_add(b.header_len).min(len);
        let end = b.offset.saturating_add(b.size).min(len);
        let small = b.size <= MAX_ABOUT || b.kind.0 == *b"moov";
        if is(&ROOM) {
            room.push((body, end));
        } else if !(is(&ABOUT) && small && b.offset.saturating_add(b.size) <= len) {
            return false;
        }
        pos = end;
    }
    room.push((pos, len));
    // Places all over the file first: a recording shows at once, however large the file is.
    room.iter().all(|&(a, b)| spread(src, a, b))
        && (!every_byte || room.iter().all(|&(a, b)| zeros(src, a, b, until)))
}

fn blank<R: ReadAt + ?Sized>(src: &R, at: u64, n: u64) -> bool {
    src.read_vec(at, n as usize)
        .is_ok_and(|v| v.iter().all(|&x| x == 0))
}

fn spread<R: ReadAt + ?Sized>(src: &R, from: u64, to: u64) -> bool {
    let step = ((to - from) / PROBES).max(PROBE);
    (from..to)
        .step_by(step as usize)
        .all(|at| blank(src, at, PROBE.min(to - at)))
}

fn zeros<R: ReadAt + ?Sized>(src: &R, from: u64, to: u64, until: Option<Instant>) -> bool {
    (from..to)
        .step_by(BLOCK as usize)
        .all(|at| until.is_none_or(|t| Instant::now() < t) && blank(src, at, BLOCK.min(to - at)))
}

#[cfg(test)]
mod tests {
    use super::super::{Container, DiagnoseOptions, Diagnosis, VerdictKind, diagnose_source};
    use std::path::Path;

    fn diag(bytes: &[u8]) -> Diagnosis {
        let opts = DiagnoseOptions {
            decode_check: false,
            ..Default::default()
        };
        diagnose_source(Path::new("A.MP4"), bytes, &opts).unwrap()
    }

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = (body.len() as u32 + 8).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn ftyp() -> Vec<u8> {
        atom(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41")
    }

    /// Bytes without any order: no format has them.
    fn noise(n: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        };
        (0..n).map(|_| next()).collect()
    }

    #[test]
    fn nothing_means_no_bytes_or_only_zeros_after_the_header() {
        let zeros = vec![0u8; 3 << 20];
        let cut = [
            ftyp(),
            (5u32 << 20).to_be_bytes().to_vec(),
            b"mdat".to_vec(),
        ]
        .concat();
        for (what, bytes) in [
            ("no bytes", Vec::new()),
            ("zeros", zeros.clone()),
            ("a header", ftyp()),
            ("a header and zeros", [ftyp(), zeros.clone()].concat()),
            ("ends at its data", cut.clone()),
            ("zeros for data", [cut, zeros.clone()].concat()),
            ("room only", [ftyp(), atom(b"free", &zeros)].concat()),
        ] {
            let d = diag(&bytes);
            assert!(d.nothing_recorded, "{what}");
            assert_eq!(d.verdict.kind, VerdictKind::Empty, "{what}");
        }
    }

    /// The mistake this guards against: a file with a header and 400 KB of unknown data was called
    /// empty, "only zeros".
    #[test]
    fn unknown_data_is_not_nothing() {
        let zeros = vec![0u8; 3 << 20];
        let mut one = zeros.clone();
        one[(1 << 20) + 70_001] = 7;
        for (what, bytes) in [
            (
                "a header and noise",
                [ftyp(), atom(b"free", &[]), noise(400_000)].concat(),
            ),
            ("zeros and noise", [zeros.clone(), noise(400_000)].concat()),
            ("one byte", one.clone()),
            (
                "one byte after a header",
                [ftyp(), atom(b"free", &one)].concat(),
            ),
        ] {
            let d = diag(&bytes);
            assert!(!d.nothing_recorded, "{what}");
            assert_eq!(
                d.verdict.kind,
                VerdictKind::Unsupported,
                "{what}: {:?}",
                d.verdict
            );
            assert!(d.holds_unknown_data(), "{what}");
            assert_ne!(d.container, Container::Empty, "{what}");
        }
        // An index whose damaged size covers the recording behind it.
        let swallowed = |size: u32| {
            let index = [&size.to_be_bytes()[..], b"moov"].concat();
            [ftyp(), index, noise(50), atom(b"mdat", &noise(400_000))].concat()
        };
        for size in [u32::MAX, 300_000] {
            let d = diag(&swallowed(size));
            assert!(!d.nothing_recorded, "{size}");
            assert_ne!(d.verdict.kind, VerdictKind::Empty, "{size}");
        }
        // Between the places that are looked at first.
        let mut large = vec![0u8; 80 << 20];
        large[(160 << 10) * 7 + (100 << 10)] = 7;
        assert!(super::nothing_recorded(&large[..], &[], false, None));
        assert!(!super::nothing_recorded(&large[..], &[], true, None));
    }
}
