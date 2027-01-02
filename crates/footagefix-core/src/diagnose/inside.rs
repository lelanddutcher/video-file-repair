//! Files of another kind that hold a recording.
//!
//! An archive, a document or a database can store a whole recording somewhere inside. Its pictures are
//! found like those behind a lost start, but the file is not a damaged recording: unpacked, the recording
//! is fine.
//!
//! The first bytes alone do not tell. A card or a disk that loses the start of a recording often puts
//! the start of *another file* there, and then the recording must be found. So a file counts as one of
//! another kind only when more of it agrees: it ends the way its start says, or the recording inside it
//! still has its own start.

use std::io;

use crate::mp4::atom::TopBox;
use crate::mp4::flatten;
use crate::read_at::ReadAt;

/// How far into the file the start of a recording is looked for.
const REACH: u64 = 64 << 20;
const READ: u64 = 4 << 20;

/// Whether the file is an archive, a document, a database or sound, and not a recording whose start was
/// overwritten with one. `tail` are its last bytes.
pub fn is_other_file<R: ReadAt + ?Sized>(src: &R, head: &[u8], tail: &[u8]) -> bool {
    let Some(ends) = kind(src.size(), head, tail) else {
        return false;
    };
    ends || starts_before(src, src.size().min(REACH)).unwrap_or(false)
}

/// `None`: the first bytes name no such file. Else whether the file ends the way they say.
fn kind(len: u64, head: &[u8], tail: &[u8]) -> Option<bool> {
    let at = |i: usize, s: &[u8]| head.get(i..i + s.len()) == Some(s);
    let last = |n: usize| &tail[tail.len().saturating_sub(n)..];
    let has = |b: &[u8], s: &[u8]| memchr::memmem::find(b, s).is_some();
    let le = |i: usize, n: usize| {
        let b = head.get(i..i + n).unwrap_or_default();
        b.iter().rev().fold(0u64, |a, &x| a << 8 | x as u64)
    };
    if at(0, b"PK\x03\x04") {
        // The table of contents, and a comment of up to 64 KB.
        return Some(has(last(22 + 65_535), b"PK\x05\x06"));
    }
    if at(0, b"%PDF-") {
        return Some(has(last(2048), b"%%EOF"));
    }
    if at(257, b"ustar") {
        return Some(last(1024).len() == 1024 && last(1024).iter().all(|&b| b == 0));
    }
    if at(0, b"7z\xbc\xaf\x27\x1c") {
        return Some((32u64.saturating_add(le(12, 8))).saturating_add(le(20, 8)) == len);
    }
    if at(0, b"Rar!\x1a\x07") {
        return Some(last(8).windows(3).any(|w| w == [3, 5, 4]) || has(last(7), b"\x7b\0\x40"));
    }
    if at(0, b"SQLite format 3\0") {
        let be = |i: usize, n| {
            (head.get(i..i + n)).map_or(0, |b| b.iter().fold(0, |a, &x| a << 8 | x as u64))
        };
        let page = match be(16, 2) {
            1 => 65_536,
            n => n,
        };
        return Some(page * be(28, 4) == len);
    }
    if at(0, b"RIFF") && (at(8, b"WAVE") || at(8, b"WEBP")) {
        return Some(len.abs_diff(le(4, 4) + 8) <= 1);
    }
    if at(0, b"\x1f\x8b\x08") || at(0, b"\xfd7zXZ\0") || at(0, b"\x28\xb5\x2f\xfd") {
        return Some(false);
    }
    None
}

/// Whether a recording starts behind the first byte and before `to`: the file type of an MP4 or MOV, the
/// header of a Matroska file or of an AVI.
pub(super) fn starts_before<R: ReadAt + ?Sized>(src: &R, to: u64) -> io::Result<bool> {
    any_start(src, to, &|_| true)
}

/// [`starts_before`] for a recording that is whole: the boxes behind its file type lead to its index. The
/// start of an older file in the overwritten part leads nowhere.
pub(super) fn whole_before<R: ReadAt + ?Sized>(src: &R, to: u64) -> io::Result<bool> {
    const BOXES: usize = 64;
    any_start(src, to, &|at| {
        let fits = |b: &TopBox| b.offset.saturating_add(b.size) <= src.size();
        flatten::chain(src, at, BOXES)
            .is_ok_and(|v| v.iter().any(|b| b.kind.0 == *b"moov" && fits(b)))
    })
}

/// `mp4`: whether the MP4 or MOV whose file type is at a place counts.
fn any_start<R: ReadAt + ?Sized>(src: &R, to: u64, mp4: &dyn Fn(u64) -> bool) -> io::Result<bool> {
    let mut at = 1;
    while at < to {
        let n = (to - at).min(READ);
        // A header that lies across the edge of two reads.
        let b = src.read_vec(at, (n + 16).min(src.size() - at) as usize)?;
        let is = |i: usize, s: &[u8]| b.get(i..i + s.len()) == Some(s);
        let found = memchr::memmem::find_iter(&b, b"ftyp").any(|i| {
            // A size, a name of four letters and a version.
            i >= 4
                && matches!(b[i - 4..i], [0, 0, 0, 16..=128])
                && (b.get(i + 4..i + 8)).is_some_and(|n| n.iter().all(|b| (32..127).contains(b)))
                && mp4(at + i as u64 - 4)
        }) || memchr::memmem::find_iter(&b, b"RIFF").any(|i| is(i + 8, b"AVI LIST"))
            || memchr::memmem::find_iter(&b, &[0x1a, 0x45, 0xdf, 0xa3]).any(|i| {
                // The version of the format, or the kind of document, comes first.
                (b.get(i + 4..i + 16))
                    .is_some_and(|h| h.windows(2).any(|w| w == [0x42, 0x86] || w == [0x42, 0x82]))
            });
        if found {
            return Ok(true);
        }
        at += n;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_bytes_are_not_enough() {
        let mut b = vec![0x77u8; 300_000];
        b[..4].copy_from_slice(b"PK\x03\x04");
        let other = |b: &Vec<u8>| is_other_file(b, &b[..65_536], &b[b.len() - 70_000..]);
        assert!(!other(&b));
        // A recording with its own start inside.
        let mut c = b.clone();
        c[200_000..200_012].copy_from_slice(b"\0\0\0\x20ftypisom");
        assert!(other(&c));
        // An archive that is whole.
        b[299_000..299_004].copy_from_slice(b"PK\x05\x06");
        assert!(other(&b));
        b[0] = b'Q';
        assert!(!other(&b));
    }
}
