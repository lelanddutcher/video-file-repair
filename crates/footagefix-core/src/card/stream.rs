//! A recording as it lies on the card: file positions, and the free space they map to.
//!
//! A camera that writes two files at once (the recording and a small preview copy) gives each a
//! few clusters in turn. In the free space from the recording's start on, its data therefore comes
//! in pieces with the other file's pieces between them. [`Stream`] holds the pieces found so far.
//! Its last piece is open: it goes on to the end of the free space until a break is found.

use std::io;
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::space::{Extent, Joined};
use crate::codec::{avc, hevc};
use crate::ffmpeg;
use crate::read_at::ReadAt;
use crate::scan::video::config_nals;
use crate::scan::{ScanKind, VideoKind};

/// Longest a decode of one group of pictures may take.
const DECODE_LIMIT: Duration = Duration::from_secs(120);
/// Places tried for one break.
const MAX_PLACES: usize = 32;
/// So many errors in a few pictures leave no doubt.
pub const MANY_ERRORS: u32 = 100;
/// Most data decoded for one break, once a few places were tried.
const MOST_DECODED: u64 = 64 << 20;
/// Most data handed to the decoder for one check.
const MAX_DECODE: u64 = 192 << 20;

/// A stretch of the output file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Piece {
    /// Where it lies in the image. `None`: that part is gone, and zeros stand for it.
    pub offset: Option<u64>,
    pub length: u64,
}

/// The mapping from file positions to the free space.
#[derive(Clone)]
pub struct Stream<'a> {
    space: std::sync::Arc<Joined<'a>>,
    /// `(file position, place in the free space)` of each piece, in order.
    segs: Vec<(u64, u64)>,
}

impl<'a> Stream<'a> {
    pub fn new(space: Joined<'a>) -> Self {
        Stream {
            space: std::sync::Arc::new(space),
            segs: vec![(0, 0)],
        }
    }

    pub fn space(&self) -> &Joined<'a> {
        &self.space
    }

    pub fn pieces(&self) -> usize {
        self.segs.len()
    }

    /// The place of file position `x` in the free space.
    pub fn place(&self, x: u64) -> u64 {
        let i = self.segs.partition_point(|s| s.0 <= x).max(1) - 1;
        self.segs[i].1 + (x - self.segs[i].0)
    }

    /// The file position of the byte at `image` of the image, when it lies in the open piece.
    pub fn position_of(&self, image: u64) -> Option<u64> {
        let (at, place) = self.segs[self.segs.len() - 1];
        Some(at + self.space.place_of(image)?.checked_sub(place)?)
    }

    /// The start of the open piece.
    pub fn last_break(&self) -> u64 {
        self.segs.last().map_or(0, |s| s.0)
    }

    /// Lengths of the finished pieces, the newest first.
    pub fn lengths(&self) -> Vec<u64> {
        self.segs
            .windows(2)
            .map(|w| w[1].0 - w[0].0)
            .rev()
            .collect()
    }

    /// The same stream, going on at `skip` bytes further from file position `at`.
    pub fn with_break(&self, at: u64, skip: u64) -> Stream<'a> {
        let place = self.place(at) + skip;
        let mut s = self.clone();
        s.segs.retain(|x| x.0 < at);
        s.segs.push((at, place));
        s
    }

    /// The stretches of the image behind the file range `r`.
    pub fn extents(&self, r: Range<u64>) -> Vec<Extent> {
        let mut out: Vec<Extent> = Vec::new();
        for (i, s) in self.segs.iter().enumerate() {
            let end = self.segs.get(i + 1).map_or(u64::MAX, |n| n.0);
            let (a, z) = (r.start.max(s.0), r.end.min(end));
            if a >= z {
                continue;
            }
            for e in self.space.extents(s.1 + a - s.0, s.1 + z - s.0) {
                match out.last_mut() {
                    Some(l) if l.end() == e.offset => l.length += e.length,
                    _ => out.push(e),
                }
            }
        }
        out
    }
}

impl ReadAt for Stream<'_> {
    fn size(&self) -> u64 {
        let (at, place) = self.segs[self.segs.len() - 1];
        at + self.space.size().saturating_sub(place)
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let i = self.segs.partition_point(|s| s.0 <= offset).max(1) - 1;
        let room = self
            .segs
            .get(i + 1)
            .map_or(u64::MAX, |n| n.0 - offset)
            .min(buf.len() as u64) as usize;
        self.space
            .read_at(&mut buf[..room], self.segs[i].1 + (offset - self.segs[i].0))
    }
}

/// How the pictures of a track are recognized and decoded.
#[derive(Clone, Debug)]
pub enum Look {
    /// H.264 and HEVC: units with their length in front.
    Units {
        hevc: bool,
        prefix: usize,
        /// The parameter sets of the sample entry.
        sets: Vec<Vec<u8>>,
    },
    ProRes,
    Av1,
    Jpeg,
}

impl Look {
    pub fn of(kind: &ScanKind, codec: &[u8; 4]) -> Option<Look> {
        match (kind, codec) {
            (ScanKind::Video { kind, config, .. }, _) => {
                let (prefix, sets) = config
                    .as_deref()
                    .map_or((None, Vec::new()), |c| config_nals(*kind, c));
                Some(Look::Units {
                    hevc: *kind == VideoKind::Hevc,
                    prefix: prefix.unwrap_or(4) as usize,
                    sets,
                })
            }
            (_, b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x") => Some(Look::ProRes),
            (_, b"av01") => Some(Look::Av1),
            (_, b"jpeg" | b"mjpa" | b"mjpb") => Some(Look::Jpeg),
            _ => None,
        }
    }

    /// Whether a picture of exactly `size` bytes starts at `at`. The lengths of its units must add
    /// up to the byte: that does not happen by chance.
    pub fn fits(&self, src: &dyn ReadAt, at: u64, size: u32) -> bool {
        let mut b = [0u8; 8];
        match self {
            Look::Units { prefix, .. } => {
                let end = at + size as u64;
                let mut pos = at;
                for _ in 0..4096 {
                    if pos == end {
                        return true;
                    }
                    let n = prefix + 1;
                    if pos + n as u64 > end || src.read_exact_at(&mut b[..n], pos).is_err() {
                        return false;
                    }
                    let len = b[..*prefix].iter().fold(0u64, |a, &x| a << 8 | x as u64);
                    if len == 0 || b[*prefix] & 0x80 != 0 {
                        return false;
                    }
                    pos += *prefix as u64 + len;
                    if pos > end {
                        return false;
                    }
                }
                false
            }
            Look::ProRes => {
                src.read_exact_at(&mut b, at).is_ok()
                    && b[..4] == size.to_be_bytes()
                    && b[4..] == *b"icpf"
            }
            Look::Av1 => {
                // Units with a header and their own length, until the picture ends.
                let end = at + size as u64;
                let mut pos = at;
                let mut b = [0u8; 10];
                for _ in 0..4096 {
                    let n = (end - pos).min(10) as usize;
                    if n == 0 {
                        return true;
                    }
                    if n < 2 || src.read_exact_at(&mut b[..n], pos).is_err() {
                        return false;
                    }
                    // Bits: 0, type (4), extension, has a length, 0.
                    if b[0] & 0x83 != 2 || !matches!(b[0] >> 3, 1..=8 | 15) {
                        return false;
                    }
                    let mut i = 1 + (b[0] >> 2 & 1) as usize;
                    let mut len = 0u64;
                    for shift in (0..56).step_by(7) {
                        let Some(&x) = b[..n].get(i) else {
                            return false;
                        };
                        i += 1;
                        len |= ((x & 0x7f) as u64) << shift;
                        if x & 0x80 == 0 {
                            break;
                        }
                    }
                    pos += i as u64 + len;
                    if pos > end {
                        return false;
                    }
                }
                false
            }
            Look::Jpeg => {
                src.read_exact_at(&mut b[..3], at).is_ok() && b[..3] == [0xff, 0xd8, 0xff]
            }
        }
    }

    /// The units of the picture at `at`: `(position after the prefix, length)`.
    fn units(&self, src: &dyn ReadAt, at: u64, size: u32) -> Vec<(u64, u64)> {
        let Look::Units { prefix, .. } = self else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let (mut pos, end) = (at, at + size as u64);
        let mut b = [0u8; 4];
        while pos + (*prefix as u64) < end && out.len() < 4096 {
            if src.read_exact_at(&mut b[..*prefix], pos).is_err() {
                break;
            }
            let len = b[..*prefix].iter().fold(0u64, |a, &x| a << 8 | x as u64);
            pos += *prefix as u64;
            out.push((pos, len.min(end - pos)));
            pos += len;
        }
        out
    }

    /// Whether a decoder can start at this picture.
    pub fn is_key(&self, src: &dyn ReadAt, at: u64, size: u32) -> bool {
        let Look::Units { hevc, .. } = self else {
            return true;
        };
        self.units(src, at, size).iter().any(|&(p, _)| {
            let mut b = [0u8; 1];
            src.read_exact_at(&mut b, p).is_ok()
                && if *hevc {
                    (16..=21).contains(&hevc::nal_type(b[0]))
                } else {
                    avc::is_vcl(b[0] & 31) && b[0] & 31 == 5
                }
        })
    }
}

/// Errors a decoder reports for `pictures` (file position and size, the first one a keyframe).
/// `None` when nothing can tell: no ffmpeg, a codec it is not asked about, too much data.
pub fn decode_errors(
    src: &dyn ReadAt,
    look: &Look,
    pictures: &[(u64, u32)],
    cancel: &AtomicBool,
) -> Option<u32> {
    let (hevc, stream) = raw_stream(src, look, pictures)?;
    let c = ffmpeg::picture_check(hevc, stream, DECODE_LIMIT, cancel)?;
    Some(c.errors + c.missing_blocks)
}

/// The pictures as a raw stream, and whether it is HEVC.
fn raw_stream(src: &dyn ReadAt, look: &Look, pictures: &[(u64, u32)]) -> Option<(bool, Vec<u8>)> {
    let Look::Units { hevc, sets, .. } = look else {
        return None;
    };
    let total: u64 = pictures.iter().map(|p| p.1 as u64).sum();
    if pictures.is_empty() || total > MAX_DECODE || ffmpeg::ffmpeg_path().is_none() {
        return None;
    }
    let mut stream = Vec::with_capacity(total as usize + 4096);
    for s in sets {
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(s);
    }
    for &(at, size) in pictures {
        for (p, n) in look.units(src, at, size) {
            stream.extend_from_slice(&[0, 0, 0, 1]);
            stream.extend(src.read_vec(p, n as usize).ok()?);
        }
    }
    Some((*hevc, stream))
}

/// What decoded pictures look like.
#[derive(Clone)]
pub struct Judged {
    pub errors: u32,
    /// The largest change from one picture to the next in any strip of the picture.
    pub change: f64,
    /// The usual change.
    pub usual: f64,
    /// All changes, in the order of time.
    changes: Vec<f64>,
    /// The pictures, `SIDE` by `SIDE` points each.
    view: Vec<u8>,
}

/// Points in each direction of the small pictures.
const SIDE: usize = 96;

impl std::fmt::Debug for Judged {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (errors, n) = (self.errors, self.changes.len());
        write!(f, "{errors} errors, usual {:.1}, {n} steps", self.usual)?;
        f.debug_list()
            .entries(self.changes.iter().map(|c| c.round()))
            .finish()
    }
}

/// What the pictures around a join show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    One,
    /// A fast pan, or another recording: about 1 in 100 real stretches looks like this.
    Unclear,
    Another,
}

impl Judged {
    /// No picture stands out.
    pub fn is_calm(&self) -> bool {
        self.errors == 0 && self.change <= self.usual * 1.6 + 2.0
    }

    /// Whether the last `behind` pictures show the same scene as those before. Counted from the end: a
    /// decoder leaves out the first ones when they need a keyframe from before. With `ahead` the last one
    /// is not looked at: pictures between it and the one before are not there.
    pub fn scene(&self, behind: usize, ahead: bool) -> Scene {
        let mut all: Vec<&[u8]> = self.view.chunks_exact(SIDE * SIDE).collect();
        let n = all.len().saturating_sub(behind).max(1);
        if ahead {
            all.pop();
        }
        let (Some(before), Some(last)) = (all.get(n - 1), all.last()) else {
            return Scene::Another;
        };
        let worst = (steps(&all).skip(n - 1)).fold(Scene::One, |a, b| match (a, b) {
            (Scene::Another, _) | (_, Scene::Another) => Scene::Another,
            (Scene::Unclear, _) | (_, Scene::Unclear) => Scene::Unclear,
            _ => Scene::One,
        });
        if self.errors > 0 || worst == Scene::Another {
            return Scene::Another;
        }
        // Pictures that only hold what changes turn one scene into another little by little. At the break or
        // at the next keyframe there is a jump, and what comes out is something else. In the same 47 clips,
        // 1 of 100 stretches of 25 pictures is like that.
        let changes = &self.changes[..all.len() - 1];
        let jump = (changes.iter().skip(n - 1)).fold(0.0, |a: f64, &b| a.max(b));
        let jumps = jump > 12.0 && jump > self.usual * 2.5;
        match jumps && likeness(before, last) < 0.4 {
            true => Scene::Unclear,
            false => worst,
        }
    }

    /// Clearly better than `other`.
    fn beats(&self, other: &Judged) -> bool {
        self.errors < other.errors
            || (self.errors == other.errors && self.change * 1.25 + 0.5 < other.change)
    }
}

/// How alike two small pictures are in brightness: 1 for the same one, around 0 for any two.
fn likeness(a: &[u8], b: &[u8]) -> f64 {
    let mean = |x: &[u8]| x.iter().map(|&v| v as f64).sum::<f64>() / x.len().max(1) as f64;
    let (ma, mb) = (mean(a), mean(b));
    let (mut both, mut va, mut vb) = (0.0, 0.0, 0.0);
    for (&x, &y) in a.iter().zip(b) {
        let (dx, dy) = (x as f64 - ma, y as f64 - mb);
        both += dx * dy;
        va += dx * dx;
        vb += dy * dy;
    }
    both / (va * vb).sqrt().max(1e-9)
}

/// For each step from one picture to the next: whether the two have anything to do with each other. In a fast
/// pan the steps beside it are large as well. Of 5,276 steps in 47 clips of several makes, fast pans among
/// them, all show one scene. Where one clip was put behind another one of the same make, 99 in 100 do not.
fn steps<'a>(all: &'a [&[u8]]) -> impl Iterator<Item = Scene> + 'a {
    let alike: Vec<f64> = all.windows(2).map(|w| likeness(w[0], w[1])).collect();
    all.windows(2).enumerate().map(move |(i, w)| {
        let change: u64 = (w[0].iter().zip(w[1]))
            .map(|(x, y)| x.abs_diff(*y) as u64)
            .sum();
        // Dark and even pictures are all noise, and differ little.
        if change as f64 / w[0].len().max(1) as f64 <= 6.0 || alike[i] >= 0.7 {
            return Scene::One;
        }
        if alike[i] < 0.5 {
            return Scene::Another;
        }
        let beside = [i.checked_sub(1), Some(i + 1)].into_iter().flatten();
        let pan = (beside.filter_map(|k| alike.get(k))).any(|&a| a < alike[i] + 0.2);
        if pan { Scene::One } else { Scene::Unclear }
    })
}

/// Decodes `pictures` (see [`decode_errors`]) and looks at them. A decoder does not notice every wrong
/// byte: in HEVC above all, foreign data often reads as blocks like any others. But those blocks have
/// nothing to do with the picture before.
pub fn judge(
    src: &dyn ReadAt,
    look: &Look,
    pictures: &[(u64, u32)],
    cancel: &AtomicBool,
) -> Option<Judged> {
    const STRIP: usize = SIDE * 6;
    if pictures.len() > ffmpeg::SMALL_FRAMES {
        return None;
    }
    let (hevc, stream) = raw_stream(src, look, pictures)?;
    let (c, view) = ffmpeg::picture_check_with_view(hevc, stream, SIDE, DECODE_LIMIT, cancel)?;
    let shown: Vec<&[u8]> = view.chunks_exact(SIDE * SIDE).collect();
    let changes: Vec<f64> = shown
        .windows(2)
        .map(|w| {
            (w[0].chunks(STRIP).zip(w[1].chunks(STRIP)))
                .map(|(a, b)| {
                    let sum: u64 = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u64).sum();
                    sum as f64 / STRIP as f64
                })
                .fold(0.0, f64::max)
        })
        .collect();
    let mut sorted = changes.clone();
    sorted.sort_by(f64::total_cmp);
    Some(Judged {
        errors: c.errors + c.missing_blocks,
        change: sorted.last().copied()?,
        usual: sorted[(sorted.len() - 1) / 2],
        changes,
        view,
    })
}

/// Where a piece ends inside `(low, high]`.
#[derive(Clone, Copy, Debug)]
pub struct BreakPlace {
    pub at: u64,
    /// Only one place was possible, or one gave clearly better pictures than all others.
    pub proven: bool,
}

/// What is known about a break.
pub struct Break<'b> {
    /// The break lies after `low` and at `high` or before.
    pub low: u64,
    pub high: u64,
    /// Bytes to skip.
    pub skip: u64,
    /// Pictures from a keyframe on. The last one may hold the break.
    pub pictures: &'b [(u64, u32)],
    /// Places in the free space where another file is known to start.
    pub starts: &'b [u64],
}

/// Finds the place of a break. Files change on a cluster, so only whole clusters are possible. When
/// there are several, the right one is the one whose picture decodes best: a foreign cluster inside a
/// compressed picture gives errors, or blocks that have nothing to do with the scene.
pub fn place_break(
    s: &Stream,
    look: Option<&Look>,
    b: &Break,
    unit: u64,
    decode: bool,
    cancel: &AtomicBool,
) -> Option<BreakPlace> {
    let first = (b.low / unit + 1) * unit;
    let mut places: Vec<u64> = (first..=b.high).step_by(unit as usize).collect();
    if places.len() <= 1 {
        return places.pop().map(|at| BreakPlace { at, proven: true });
    }
    // The likely ones first: where another file starts, a piece as long as the ones before, then
    // the roundest number, because cards are filled in large blocks.
    let lengths = s.lengths();
    let from = s.last_break();
    places.sort_by_key(|&p| {
        let known = b.starts.contains(&s.place(p));
        let usual = lengths.iter().take(4).position(|&l| l == p - from);
        (
            !known,
            usual.unwrap_or(usize::MAX),
            std::cmp::Reverse((p - from).trailing_zeros()),
            p,
        )
    });
    let guess = BreakPlace {
        at: places[0],
        proven: false,
    };
    let (Some(look), Some(&(at, size)), true) = (look, b.pictures.last(), decode) else {
        return Some(guess);
    };
    let end = at + size as u64;
    // Behind the picture every place gives the same pictures; the first of them stands for all.
    let after: Vec<u64> = places.iter().copied().filter(|&p| p >= end).collect();
    let expected =
        |p: u64| b.starts.contains(&s.place(p)) || lengths.iter().take(4).any(|&l| l == p - from);
    let mut best: Option<(u64, Judged)> = None;
    let mut clear = true;
    // Places tried whose picture was full of errors.
    let mut bad = 0;
    let few = places
        .into_iter()
        .filter(|p| *p < end || Some(p) == after.first());
    let bytes: u64 = b.pictures.iter().map(|p| p.1 as u64).sum();
    let tries = (MOST_DECODED / bytes.max(1)).clamp(8, MAX_PLACES as u64) as usize;
    for (p, tried) in few.take(tries).zip(1u32..) {
        let j = judge(&s.with_break(p, b.skip), look, b.pictures, cancel);
        super::debug(|| format!("  a break at {p}: {j:?} in {} pictures", b.pictures.len()));
        let Some(j) = j else {
            return Some(guess);
        };
        // Another file cannot start inside this one's piece, so that place needs no further proof than
        // that the picture decodes. A moving camera is never calm.
        let other_starts = b.starts.contains(&s.place(p)) && j.errors == 0;
        let often = lengths.iter().take(4).filter(|&&l| l == p - from).count() > 1;
        if (expected(p) && j.is_calm()) || other_starts || (often && j.errors == 0) {
            (best, clear) = (Some((p, j)), true);
            break;
        }
        bad += (j.errors >= MANY_ERRORS) as u32;
        match &best {
            Some((_, had)) if !j.beats(had) => {
                // As good as the best one: nothing tells them apart.
                clear &= had.beats(&j);
            }
            had => (best, clear) = (Some((p, j)), had.is_some() || clear),
        }
        // Where the decoder notices every wrong place, the one without an error is the right one.
        if tried >= 4 && bad == tried - 1 && best.as_ref().is_some_and(|(_, b)| b.errors == 0) {
            clear = true;
            break;
        }
    }
    let (p, _) = best?;
    Some(BreakPlace {
        at: p,
        proven: clear && (p < end || after.len() == 1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_skips_the_other_files_pieces() {
        let img: Vec<u8> = (0..100).collect();
        let free = Joined::new(
            &img,
            &[
                Extent {
                    offset: 10,
                    length: 20,
                },
                Extent {
                    offset: 50,
                    length: 40,
                },
            ],
        );
        let s = Stream::new(free).with_break(8, 4).with_break(16, 10);
        // 10..18, then 22..30, then 60..
        assert_eq!(s.size(), 16 + 40 - 10);
        assert_eq!(
            s.read_vec(6, 12).unwrap(),
            [16, 17, 22, 23, 24, 25, 26, 27, 28, 29, 60, 61]
        );
        let e = |offset, length| Extent { offset, length };
        assert_eq!(s.extents(0..18), [e(10, 8), e(22, 8), e(60, 2)]);
        assert_eq!(s.lengths(), [8, 8]);
        assert_eq!(s.place(16), 30);
    }

    #[test]
    fn a_pan_is_one_scene_and_another_picture_is_not() {
        // Hills of light, `by` points to the left, `bright` lighter.
        let picture = |by: usize, bright: u8, turned: bool| -> Vec<u8> {
            (0..96 * 96)
                .map(|i| {
                    let (x, y) = (i % 96 + by, i / 96);
                    let (x, y) = if turned { (y, x) } else { (x, y) };
                    let v = (x as f64 / 9.0).sin() * 60.0 + (y as f64 / 30.0).cos() * 20.0;
                    (110.0 + v) as u8 + bright
                })
                .collect()
        };
        let first = picture(0, 0, false);
        let step = |a: &Vec<u8>, b: &Vec<u8>| steps(&[a, b]).next().unwrap();
        assert_eq!(step(&first, &first), Scene::One);
        assert_eq!(step(&first, &picture(5, 0, false)), Scene::One, "a pan");
        assert_eq!(step(&first, &picture(1, 40, false)), Scene::One, "a flash");
        assert_eq!(step(&first, &picture(0, 0, true)), Scene::Another);
        // 9 points to the left each time: two pictures alone could be two scenes.
        let fast: Vec<Vec<u8>> = (0..4).map(|k| picture(k * 9, 0, false)).collect();
        let a = likeness(&fast[0], &fast[1]);
        assert!((0.5..0.7).contains(&a), "{a}");
        assert_eq!(step(&fast[0], &fast[1]), Scene::Unclear);
        let fast: Vec<&[u8]> = fast.iter().map(Vec::as_slice).collect();
        assert!(steps(&fast).all(|s| s == Scene::One), "a fast pan");
        // Noise in the dark.
        let dark = |k: usize| (0..96 * 96).map(|i| (i * k % 7) as u8).collect::<Vec<_>>();
        assert_eq!(step(&dark(3), &dark(5)), Scene::One);
        let (pan, other) = (picture(3, 0, false), picture(0, 0, true));
        let j = |errors, view: &[&Vec<u8>], jump| Judged {
            errors,
            change: jump,
            usual: 4.0,
            changes: vec![jump; view.len() - 1],
            view: view.iter().flat_map(|v| v.iter().copied()).collect(),
        };
        assert_eq!(
            j(0, &[&first, &pan, &first], 4.0).scene(2, false),
            Scene::One
        );
        assert_eq!(
            j(0, &[&first, &pan, &other], 4.0).scene(2, false),
            Scene::Another
        );
        assert_ne!(
            j(1, &[&first, &pan, &first], 4.0).scene(2, false),
            Scene::One
        );
        // A cut before the break says nothing about the join.
        assert_eq!(
            j(0, &[&other, &first, &pan], 4.0).scene(1, false),
            Scene::One
        );
        // A picture from further on, in a fast pan.
        assert_ne!(
            j(0, &[&first, &pan, &other], 30.0).scene(2, false),
            Scene::One
        );
        assert_eq!(
            j(0, &[&first, &pan, &other], 4.0).scene(2, true),
            Scene::One
        );
        // Little by little into another scene.
        let between: Vec<Vec<u8>> = (0..=8)
            .map(|k| {
                let mix = |(&a, &b): (&u8, &u8)| ((a as u32 * (8 - k) + b as u32 * k) / 8) as u8;
                first.iter().zip(&other).map(mix).collect()
            })
            .collect();
        let between: Vec<&Vec<u8>> = between.iter().collect();
        assert_eq!(j(0, &between, 30.0).scene(8, false), Scene::Unclear);
        assert_eq!(
            j(0, &between, 5.0).scene(8, false),
            Scene::One,
            "a slow pan"
        );
    }
}
