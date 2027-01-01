//! The places on a card where a recording can start.
//!
//! The Canon search ([`crate::carve::scan`]) reads the whole card once, front to back. A card of
//! 512 GB takes the better part of an hour, so nobody should wait for a second pass. [`Listener`]
//! stands between that search and the card and looks at the same bytes as they go by.

use std::io;
use std::sync::Mutex;

use memchr::memmem::Finder;

use crate::carve::DAT_HEADER;
use crate::read_at::ReadAt;

/// Files start on a sector.
const SECTOR: u64 = 512;
/// Bytes carried over from one read to the next, so that no sign is split.
const CARRY: usize = 64;
/// An index is never larger.
pub const MAX_MOOV: u64 = 512 << 20;

/// The last bytes of a file from an Insta360 camera. The length of the camera's own data, which they end,
/// stands 8 bytes before them.
const TRAILER: &[u8; 32] = b"8db42d694ccc418790edff439fe026bf";

/// What a recording starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartKind {
    /// `ftyp`: MP4 and MOV.
    Ftyp,
    /// The media data at once, without a header before it (Panasonic `.MDT`, old QuickTime).
    Mdat,
    /// Sony's unfinished recording.
    Rsv,
}

/// The signs found, each list in order.
#[derive(Clone, Debug, Default)]
pub struct Signs {
    pub starts: Vec<(u64, StartKind)>,
    /// Boxes that hold an index: `(offset, size)`. They can stand anywhere.
    pub moovs: Vec<(u64, u64)>,
    /// Data that a camera puts behind the video: `(its end, its length)`.
    pub trailers: Vec<(u64, u64)>,
}

struct State {
    /// Everything before this place was looked at.
    seen: u64,
    carry: Vec<u8>,
    signs: Signs,
}

/// Reads through to the card and notes the signs in the bytes that go by.
pub struct Listener<'a> {
    src: &'a (dyn ReadAt + Sync),
    state: Mutex<State>,
}

impl<'a> Listener<'a> {
    pub fn new(src: &'a (dyn ReadAt + Sync)) -> Self {
        Listener {
            src,
            state: Mutex::new(State {
                seen: 0,
                carry: Vec::new(),
                signs: Signs::default(),
            }),
        }
    }

    /// The signs, after the whole card was read.
    pub fn finish(self) -> io::Result<Signs> {
        // Small reads at the start and everything read out of order do not count, so the rest is
        // read here. After a full front to back pass there is none.
        let mut buf = vec![0u8; 8 << 20];
        loop {
            let at = self.state.lock().unwrap().seen;
            if at >= self.src.size() {
                break;
            }
            if self.read_at(&mut buf, at)? == 0 {
                break;
            }
        }
        let mut s = self.state.into_inner().unwrap();
        look(
            &s.carry,
            s.seen - s.carry.len() as u64,
            s.carry.len(),
            &mut s.signs,
        );
        s.signs.starts.sort_by_key(|x| x.0);
        s.signs.starts.dedup_by_key(|x| x.0);
        s.signs.moovs.sort();
        s.signs.moovs.dedup();
        s.signs.trailers.sort();
        s.signs.trailers.dedup();
        Ok(s.signs)
    }
}

impl ReadAt for Listener<'_> {
    fn size(&self) -> u64 {
        self.src.size()
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let n = self.src.read_at(buf, offset)?;
        let mut s = self.state.lock().unwrap();
        let end = offset + n as u64;
        // Only bytes that go on where the last ones ended are new.
        if offset <= s.seen && end > s.seen {
            let fresh = &buf[(s.seen - offset) as usize..n];
            let base = s.seen - s.carry.len() as u64;
            let mut data = std::mem::take(&mut s.carry);
            data.extend_from_slice(fresh);
            let limit = data.len().saturating_sub(CARRY);
            look(&data, base, limit, &mut s.signs);
            s.carry = data.split_off(limit);
            s.seen = end;
        }
        Ok(n)
    }

    fn sequential_hint(&self, sequential: bool) {
        self.src.sequential_hint(sequential);
    }
}

/// Notes the signs that start in the first `limit` bytes of `data`, which lies at `base`.
fn look(data: &[u8], base: u64, limit: usize, out: &mut Signs) {
    let be32 = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()) as u64)
    };
    for t in Finder::new(b"ftyp").find_iter(data) {
        let Some(p) = t.checked_sub(4).filter(|&p| p < limit) else {
            continue;
        };
        if (base + p as u64) % SECTOR == 0
            && be32(p).is_some_and(|n| (12..=512).contains(&n))
            && data.get(p + 8..p + 12).is_some_and(is_video_brand)
        {
            out.starts.push((base + p as u64, StartKind::Ftyp));
        }
    }
    for t in Finder::new(b"mdat").find_iter(data) {
        // The box itself, or the empty `wide` box that QuickTime writers put before it.
        for back in [4, 12] {
            let Some(p) = t.checked_sub(back).filter(|&p| p < limit) else {
                continue;
            };
            let head = &data[p..];
            if (base + p as u64) % SECTOR == 0
                && !head.starts_with(&DAT_HEADER)
                && (back == 4 || head.starts_with(b"\0\0\0\x08wide"))
            {
                out.starts.push((base + p as u64, StartKind::Mdat));
            }
        }
    }
    for t in Finder::new(b"moov").find_iter(data) {
        let Some(p) = t.checked_sub(4).filter(|&p| p < limit) else {
            continue;
        };
        let size = be32(p).unwrap_or(0);
        let first = data.get(t + 8..t + 12).unwrap_or_default();
        if (64..=MAX_MOOV).contains(&size)
            && be32(t + 4).is_some_and(|n| n >= 8 && n + 8 <= size)
            && [b"mvhd", b"udta", b"iods", b"meta", b"trak"]
                .contains(&first.try_into().unwrap_or(b"    "))
        {
            out.moovs.push((base + p as u64, size));
        }
    }
    for t in Finder::new(TRAILER).find_iter(data) {
        let Some(p) = t.checked_sub(8).filter(|&p| p < limit) else {
            continue;
        };
        let length = u32::from_le_bytes(data[p..p + 4].try_into().unwrap()) as u64;
        out.trailers
            .push((base + (t + TRAILER.len()) as u64, length));
    }
    let mut p = (SECTOR - base % SECTOR) % SECTOR;
    while (p as usize) < limit {
        if crate::scan::rsv::starts(&data[p as usize..]) {
            out.starts.push((base + p, StartKind::Rsv));
        }
        p += SECTOR;
    }
}

/// Whether files of this brand are video. The same box starts photos (HEIC, AVIF, Canon CR3) and
/// sound files.
fn is_video_brand(b: &[u8]) -> bool {
    !matches!(
        b,
        b"heic"
            | b"heix"
            | b"heim"
            | b"heis"
            | b"hevc"
            | b"hevx"
            | b"mif1"
            | b"msf1"
            | b"mif2"
            | b"avif"
            | b"avis"
            | b"crx "
            | b"jxl "
            | b"jp2 "
            | b"M4A "
            | b"M4B "
            | b"M4P "
    ) && b.iter().all(|c| (0x20..0x7f).contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_are_found_across_reads_and_only_where_files_start() {
        let mut img = vec![0u8; 8192];
        let put = |img: &mut Vec<u8>, at: usize, b: &[u8]| img[at..at + b.len()].copy_from_slice(b);
        put(&mut img, 512, b"\0\0\0\x18ftypmp42");
        put(&mut img, 700, b"\0\0\0\x18ftypmp42"); // inside a file
        put(&mut img, 1024, b"\0\0\0\x18ftypheic"); // a photo
        put(&mut img, 1536, &DAT_HEADER); // Canon's search finds these
        put(&mut img, 2048, b"\0\0\0\x08wide\0\0\0\0mdat");
        put(&mut img, 4090, b"\0\0\x02\0moov\0\0\0\x6cmvhd");
        put(&mut img, 5100, &900u32.to_le_bytes());
        put(&mut img, 5108, TRAILER);
        for step in [7, 512, 4096, 8192] {
            let l = Listener::new(&img);
            l.read_vec(0, 512).unwrap();
            l.read_vec(6000, 100).unwrap();
            let mut at = 0;
            while at < 4096 {
                let n = step.min(4096 - at);
                l.read_vec(at as u64, n).unwrap();
                at += n;
            }
            let s = l.finish().unwrap();
            assert_eq!(
                s.starts,
                [(512, StartKind::Ftyp), (2048, StartKind::Mdat)],
                "reads of {step}"
            );
            assert_eq!(s.moovs, [(4090, 512)]);
            assert_eq!(s.trailers, [(5140, 900)]);
        }
    }
}
