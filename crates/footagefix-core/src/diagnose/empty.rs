//! Is there really nothing in a file?
//!
//! "Nothing was recorded" is a promise: the app tells the person that the file holds nothing to
//! rescue, and "Move damaged files" picks it. So it is said only when every byte was looked at: the
//! file has no bytes, or only zeros, or a short file header and only zeros after it. Data of an unknown
//! kind is not nothing. A file with an index is never "nothing": its recording can be in another file
//! (a reference movie, the first part of a stream).

use std::time::Instant;

use crate::mp4::atom::TopBox;
use crate::read_at::ReadAt;

/// Boxes that describe a recording. Some can also hold a picture or data of an app.
const ABOUT: [&[u8; 4]; 5] = [b"ftyp", b"styp", b"uuid", b"meta", b"udta"];
/// Boxes for the recording, or for room. They must hold only zeros.
const ROOM: [&[u8; 4]; 5] = [b"mdat", b"free", b"skip", b"wide", b"junk"];
/// The most that all of [`ABOUT`] may have together: too little for a picture or a sound that is worth
/// keeping. With more, somebody must look at it.
const MAX_ABOUT: u64 = 4096;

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
    let mut about = 0u64;
    let mut pos = 0;
    for b in boxes {
        let is = |l: &[&[u8; 4]]| l.iter().any(|k| **k == b.kind.0);
        let body = b.offset.saturating_add(b.header_len).min(len);
        let end = b.offset.saturating_add(b.size).min(len);
        if is(&ROOM) {
            room.push((body, end));
        } else {
            about = about.saturating_add(b.size);
            if !is(&ABOUT) || about > MAX_ABOUT || b.offset.saturating_add(b.size) > len {
                return false;
            }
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

    /// An index with one H.264 track of `frames` pictures of 1000 bytes. `dref`: where they are.
    fn index(frames: u32, dref: &[u8]) -> Vec<u8> {
        let n = |v: u32| v.to_be_bytes();
        let full = |parts: &[&[u8]]| [&[0u8; 4][..], &parts.concat()].concat();
        let entry = [&n(16)[..], b"avc1", &[0, 0, 0, 0, 0, 0, 0, 1]].concat();
        let stbl = [
            atom(b"stsd", &full(&[&n(1), &entry])),
            atom(b"stts", &full(&[&n(1), &n(frames), &n(1)])),
            atom(b"stsc", &full(&[&n(1), &n(1), &n(frames), &n(1)])),
            atom(b"stsz", &full(&[&n(1000), &n(frames)])),
            atom(b"stco", &full(&[&n(1), &n(40)])),
        ]
        .concat();
        let dinf = atom(b"dinf", &atom(b"dref", &full(&[&n(1), dref])));
        let minf = atom(b"minf", &[dinf, atom(b"stbl", &stbl)].concat());
        let mdhd = full(&[&[0; 8], &n(25), &n(frames), &[0; 4]]);
        let hdlr = full(&[&[0; 4], b"vide", &[0; 13]]);
        let mdia = [atom(b"mdhd", &mdhd), atom(b"hdlr", &hdlr), minf].concat();
        let tkhd = full(&[&[0; 8], &n(1), &[0; 4], &n(frames), &[0; 60]]);
        let trak = [atom(b"tkhd", &tkhd), atom(b"mdia", &mdia)].concat();
        let mvhd = full(&[&[0; 8], &n(25), &n(frames), &[0; 80]]);
        atom(
            b"moov",
            &[atom(b"mvhd", &mvhd), atom(b"trak", &trak)].concat(),
        )
    }

    /// A reference movie: a good index, and the recording is in another file.
    #[test]
    fn an_index_without_its_recording_is_not_nothing() {
        let own = atom(b"url ", &[0, 0, 0, 1]);
        let other = atom(b"url ", b"\0\0\0\0A002.MP4\0");
        let alias = atom(b"alis", &[&[0u8; 4][..], &noise(120)].concat());
        let rmra = atom(b"moov", &atom(b"rmra", &atom(b"rmda", &other)));
        let zeros = vec![0u8; 100_000];
        for (what, bytes, elsewhere) in [
            ("a link", [ftyp(), index(50, &other)].concat(), true),
            ("an alias", [ftyp(), index(50, &alias)].concat(), true),
            (
                "a link and room",
                [ftyp(), index(50, &other), atom(b"free", &zeros)].concat(),
                true,
            ),
            (
                "a link and no data",
                [ftyp(), index(50, &other), atom(b"mdat", &[])].concat(),
                true,
            ),
            ("a list of files", [ftyp(), rmra].concat(), false),
            ("no pictures", [ftyp(), index(0, &own)].concat(), false),
        ] {
            let d = diag(&bytes);
            assert!(!d.nothing_recorded, "{what}");
            assert_ne!(d.verdict.kind, VerdictKind::Empty, "{what}");
            assert_eq!(d.data_elsewhere(), elsewhere, "{what}: {:?}", d.verdict);
            if elsewhere {
                assert_eq!(d.verdict.kind, VerdictKind::Unsupported, "{what}");
            }
        }
        // Its own data: missing here, or there. That is damage, or a good file.
        for (what, bytes) in [
            ("cut off", [ftyp(), index(50, &own)].concat()),
            (
                "a wrong mark",
                [ftyp(), index(50, &atom(b"url ", &[0; 5]))].concat(),
            ),
            (
                "whole",
                [ftyp(), index(50, &other), atom(b"mdat", &noise(50_000))].concat(),
            ),
        ] {
            assert!(!diag(&bytes).data_elsewhere(), "{what}");
        }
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
            (
                "a header with a note",
                [ftyp(), atom(b"uuid", &noise(300)), atom(b"mdat", &zeros)].concat(),
            ),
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
            // Boxes that an app may fill with anything: a preview, the last picture.
            (
                "a large note",
                [ftyp(), atom(b"uuid", &noise(3 << 20))].concat(),
            ),
            (
                "a large note, and zeros for data",
                [
                    ftyp(),
                    atom(b"uuid", &noise(3 << 20)),
                    atom(b"mdat", &zeros),
                ]
                .concat(),
            ),
            (
                "many notes",
                [ftyp(), atom(b"udta", &noise(900)).repeat(5)].concat(),
            ),
            (
                "a small picture",
                [ftyp(), atom(b"PICT", &noise(900))].concat(),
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
