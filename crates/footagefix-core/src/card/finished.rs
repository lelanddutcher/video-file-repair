//! Lost recordings that the camera finished: they still have their index.
//!
//! The index says where in the file every picture starts and how long it is, and each picture
//! starts with its own length. So every piece of such a file can be checked against its index, and
//! when another file's pieces lie in between, the place where the recording goes on is the one where
//! the next picture has exactly the length that the index states.

use std::ops::Range;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::space::Joined;
use super::stream::{Break, BreakPlace, Look, Stream, place_break};
use crate::FourCC;
use crate::mp4::atom::{self, TopBox};
use crate::mp4::reference::Reference;
use crate::mp4::remux;
use crate::read_at::ReadAt;
use crate::scan;

/// Clusters tried after a break.
pub const MAX_STEPS: u64 = 1 << 16;
/// Pictures skipped at once while everything fits.
const STRIDE: usize = 16;
/// Most pictures from a keyframe to the one with the break.
const MAX_GROUP: usize = crate::ffmpeg::SMALL_FRAMES;

/// The boxes at the start of a file.
pub struct Boxes {
    pub list: Vec<TopBox>,
    /// End of the last box that something valid (or nothing) follows.
    pub end: u64,
    /// Media data whose length the camera had not written yet: its first byte.
    pub open: Option<u64>,
    /// Media data with a length, but no box where it ends.
    pub broken: Option<Range<u64>>,
}

impl Boxes {
    pub fn find(&self, kind: &[u8; 4]) -> Option<&TopBox> {
        self.list.iter().find(|b| b.kind.0 == *kind)
    }

    pub fn in_fragments(&self) -> bool {
        self.find(b"moof").is_some()
    }
}

fn known(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"ftyp"
            | b"moov"
            | b"mdat"
            | b"free"
            | b"skip"
            | b"wide"
            | b"uuid"
            | b"moof"
            | b"mfra"
            | b"sidx"
            | b"ssix"
            | b"styp"
            | b"udta"
            | b"meta"
            | b"pnot"
            | b"prft"
            | b"emsg"
            | b"hoov"
    )
}

/// Reads the boxes from the start of `src` for as long as each one leads to the next.
pub fn boxes(src: &dyn ReadAt) -> Boxes {
    let mut out = Boxes {
        list: Vec::new(),
        end: 0,
        open: None,
        broken: None,
    };
    let mut at = 0u64;
    let mut b = [0u8; 16];
    while out.list.len() < 1_000_000 && at + 16 <= src.size() {
        if src.read_exact_at(&mut b, at).is_err() {
            break;
        }
        let kind = &b[4..8];
        let short = u32::from_be_bytes(b[..4].try_into().unwrap()) as u64;
        let (header, size) = match short {
            1 => (16, u64::from_be_bytes(b[8..].try_into().unwrap())),
            n => (8, n),
        };
        if !known(kind) || (at > 0 && kind == b"ftyp") {
            break;
        }
        let fits = size >= header && at.checked_add(size).is_some_and(|e| e <= src.size());
        if kind == b"mdat" && (!fits || size == header) {
            // An empty box before the real one is legal; an empty one at the end is unfinished.
            let mut n = [0u8; 8];
            let more = size == header
                && src.read_exact_at(&mut n, at + size).is_ok()
                && known(&n[4..])
                && &n[4..] != b"ftyp";
            if !more {
                out.open = Some(at + header);
                return out;
            }
        }
        if !fits {
            break;
        }
        out.list.push(TopBox {
            kind: FourCC::from_slice(kind),
            offset: at,
            header_len: header,
            size,
        });
        at += size;
        out.end = at;
    }
    if let Some(l) = out.list.last().filter(|l| l.kind.0 == *b"mdat") {
        let had_index = out
            .list
            .iter()
            .any(|b| matches!(&b.kind.0, b"moov" | b"moof"));
        if !had_index {
            out.broken = Some(l.offset + l.header_len..l.offset + l.size);
        }
    }
    out
}

/// Pictures that are not in place.
pub struct Missing {
    pub at: Range<u64>,
    /// Bytes of the pictures alone.
    pub bytes: u64,
}

/// An index, and the pictures it lists that can be checked.
pub struct Index {
    pub reference: Reference,
    looks: Vec<Look>,
    /// `(position, size, look)`, in file order.
    pictures: Vec<(u64, u32, usize)>,
    /// First and last byte of any sample.
    pub span: Range<u64>,
    pub seconds: Option<f64>,
}

impl Index {
    /// Reads the index at `at..at + size` of `src`, for a file of `file_size` bytes.
    pub fn read(
        src: &dyn ReadAt,
        at: u64,
        size: u64,
        ftyp: Vec<u8>,
        file_size: u64,
    ) -> Option<Index> {
        if size > super::signs::MAX_MOOV {
            return None;
        }
        let raw = src.read_vec(at, size as usize).ok()?;
        let moov = atom::parse_atoms(&raw).ok()?.pop()?;
        let tables = remux::read_tracks(&moov, file_size);
        let ftyp = if ftyp.len() < 12 {
            b"\0\0\0\x14ftypqt  \0\0\0\0qt  ".to_vec()
        } else {
            ftyp
        };
        let reference = Reference::from_parts(Path::new("card"), file_size, ftyp, moov).ok()?;
        reference.video_track()?;
        let templates = scan::templates_from_reference(&reference);
        let mut out = Index {
            looks: Vec::new(),
            pictures: Vec::new(),
            span: Range {
                start: u64::MAX,
                end: 0,
            },
            seconds: None,
            reference,
        };
        for t in tables.into_iter().flatten() {
            for (&o, &n) in t.offsets.iter().zip(&t.sizes) {
                out.span.start = out.span.start.min(o);
                out.span.end = out.span.end.max(o.saturating_add(n as u64));
            }
            if t.handler.0 != *b"vide" {
                continue;
            }
            let seconds = t.seconds_of(t.len());
            out.seconds = Some(out.seconds.unwrap_or(0.0).max(seconds));
            let i = (out.reference.tracks.iter()).position(|r| r.moov_index == t.moov_index)?;
            let kind = scan::entry::classify(&templates[i]);
            if let Some(look) = Look::of(&kind, &t.codec.0) {
                let l = out.looks.len();
                out.looks.push(look);
                let pics = t.offsets.iter().zip(&t.sizes).filter(|p| *p.1 > 0);
                out.pictures.extend(pics.map(|(&o, &n)| (o, n, l)));
            }
        }
        out.pictures.sort();
        (out.span.start < out.span.end).then_some(out)
    }

    fn fits(&self, src: &dyn ReadAt, i: usize) -> bool {
        let (at, size, l) = self.pictures[i];
        self.looks[l].fits(src, at, size)
    }

    /// Whether any picture can be checked.
    pub fn can_check(&self) -> bool {
        !self.pictures.is_empty()
    }

    /// Share of up to `n` pictures, spread over the file, that are where the index says.
    pub fn share(&self, src: &dyn ReadAt, n: usize) -> f64 {
        let step = (self.pictures.len() / n).max(1);
        let (mut ok, mut all) = (0, 0);
        for i in (0..self.pictures.len()).step_by(step) {
            all += 1;
            ok += self.fits(src, i) as u32;
        }
        ok as f64 / all.max(1) as f64
    }

    /// The stretches whose pictures are not where the index says: each from the first such picture to the
    /// next one in place.
    pub fn missing(&self, src: &dyn ReadAt) -> Vec<Missing> {
        let mut out: Vec<Missing> = Vec::new();
        let mut open = false;
        for (i, &(at, size, _)) in self.pictures.iter().enumerate() {
            let fits = self.fits(src, i);
            match out.last_mut() {
                Some(m) if open && fits => m.at.end = at,
                Some(m) if open => {
                    m.at.end = at + size as u64;
                    m.bytes += size as u64;
                }
                _ if !fits => out.push(Missing {
                    at: at..at + size as u64,
                    bytes: size as u64,
                }),
                _ => {}
            }
            open = !fits;
        }
        out
    }

    /// Whether this index belongs to the file that starts here: one of its first pictures is in place.
    pub fn belongs(&self, src: &dyn ReadAt) -> bool {
        (0..self.pictures.len().min(4)).any(|i| self.fits(src, i))
    }

    /// The pictures from a keyframe up to number `i`, of the same track.
    fn group(&self, src: &dyn ReadAt, i: usize) -> Vec<(u64, u32)> {
        let l = self.pictures[i].2;
        let mut out = Vec::new();
        for &(at, size, k) in self.pictures[..=i].iter().rev().take(MAX_GROUP) {
            if k != l {
                continue;
            }
            out.push((at, size));
            // To see that a picture fits, the decoder needs a few before it.
            if out.len() >= 4 && self.looks[l].is_key(src, at, size) {
                out.reverse();
                return out;
            }
        }
        // The start of the file, or no keyframe near.
        out.reverse();
        out
    }
}

/// The free space read `delta` bytes further on.
pub struct Shifted<'s, 'a> {
    pub space: &'s Joined<'a>,
    pub delta: u64,
}

impl ReadAt for Shifted<'_, '_> {
    fn size(&self) -> u64 {
        self.space.size().saturating_sub(self.delta)
    }
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        self.space.read_at(buf, offset + self.delta)
    }
}

/// How far to skip, in the order to try: the distances met before, then every cluster.
pub fn skips(met: &[u64], unit: u64, most: u64) -> impl Iterator<Item = u64> + Clone + '_ {
    let mut seen: Vec<u64> = Vec::new();
    for &m in met.iter().rev() {
        if !seen.contains(&m) {
            seen.push(m);
        }
        if seen.len() == 16 {
            break;
        }
    }
    seen.into_iter().chain((1..=most).map(move |k| k * unit))
}

/// What following a recording gave.
pub struct Followed<'a> {
    pub stream: Stream<'a>,
    /// The breaks: file position, and whether the place is sure.
    pub breaks: Vec<BreakPlace>,
    /// File ranges whose data is gone.
    pub lost: Vec<Range<u64>>,
    /// Bytes of single pictures that are damaged, with others in place behind them.
    pub damaged: u64,
}

/// Follows a finished recording through the free space. `index_place` is where its index lies
/// there and `index_at` where it belongs in the file, behind the media data. With an index at the
/// start of the file there is no `index_place`, and `index_at` is the end of the media data. `None` when
/// index and data do not fit together.
#[allow(clippy::too_many_arguments)]
pub fn follow<'a>(
    stream: Stream<'a>,
    index: &Index,
    index_at: u64,
    index_place: Option<u64>,
    unit: u64,
    starts: &[u64],
    decode: bool,
    cancel: &AtomicBool,
) -> Option<Followed<'a>> {
    let mut f = Followed {
        stream,
        breaks: Vec::new(),
        lost: Vec::new(),
        damaged: 0,
    };
    let space = f.stream.space().size();
    let n = index.pictures.len();
    let at = |i: usize| index.pictures[i].0;
    let mut met: Vec<u64> = Vec::new();
    let mut i = (0..n.min(4)).find(|&i| index.fits(&f.stream, i))?;
    // Where the last picture seen in place starts.
    let mut low = at(i);
    while i + 1 < n {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let far = (i + STRIDE).min(n - 1);
        if index.fits(&f.stream, far) {
            (i, low) = (far, at(far));
            continue;
        }
        // Behind a break nothing is in place, so the first one that is not can be halved in on.
        let (mut good, mut bad) = (i, far);
        while bad - good > 1 {
            let mid = (good + bad) / 2;
            if index.fits(&f.stream, mid) {
                good = mid;
            } else {
                bad = mid;
            }
        }
        (i, low) = (good, at(good));
        // Pictures further on that are in place: only the data here is damaged.
        if let Some(k) = (bad + 1..n.min(bad + 64)).find(|&k| index.fits(&f.stream, k)) {
            (i, low) = (k, at(k));
            continue;
        }
        let found = (bad..n.min(bad + 8)).find_map(|t| {
            let place = f.stream.place(at(t));
            // Not behind the index, nor behind the end of the card.
            let most = index_place
                .unwrap_or(space)
                .min(space)
                .saturating_sub(place + 1);
            skips(&met, unit, MAX_STEPS.min(most / unit))
                .filter(|&s| s <= most)
                .find(|&skip| {
                    let shifted = Shifted {
                        space: f.stream.space(),
                        delta: place + skip - at(t),
                    };
                    index.fits(&shifted, t)
                        && (!matches!(index.looks[index.pictures[t].2], Look::Jpeg)
                            || t + 1 == n
                            || index.fits(&shifted, t + 1))
                })
                .map(|skip| (t, skip))
        });
        let Some((t, skip)) = found else {
            // The rest was overwritten, or lies further away than cameras ever put it.
            f.lost.push(at(bad)..index_at);
            break;
        };
        let group = index.group(&f.stream, i);
        let mut place = place_break(
            &f.stream,
            Some(&index.looks[index.pictures[i].2]),
            &Break {
                low,
                high: at(t),
                skip,
                pictures: &group,
                starts,
            },
            unit,
            decode,
            cancel,
        )?;
        place.proven &= t == bad;
        f.stream = f.stream.with_break(place.at, skip);
        f.breaks.push(place);
        met.push(skip);
        (i, low) = (t, at(t));
    }
    let all_lost = f.lost.clone();
    let damaged = index.missing(&f.stream).into_iter();
    f.damaged = (damaged.filter(|m| !all_lost.iter().any(|l| l.contains(&m.at.start))))
        .map(|m| m.bytes)
        .sum();
    let Some(index_place) = index_place else {
        return Some(f);
    };
    // The index itself.
    let expected = f.stream.place(index_at);
    if index_place < expected || (index_place - expected) % unit != 0 {
        return None;
    }
    if index_place > expected {
        let skip = index_place - expected;
        if let Some(l) = f.lost.last() {
            let from = l.start.next_multiple_of(unit).min(index_at / unit * unit);
            f.stream = f.stream.with_break(from.max(1), skip);
        } else {
            let group = index.group(&f.stream, i);
            let look = &index.looks[index.pictures[i].2];
            let b = Break {
                low,
                high: index_at,
                skip,
                pictures: &group,
                starts,
            };
            let place = place_break(&f.stream, Some(look), &b, unit, decode, cancel)?;
            f.stream = f.stream.with_break(place.at, skip);
            f.breaks.push(place);
        }
    }
    Some(f)
}
