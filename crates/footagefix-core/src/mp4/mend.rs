//! Corrects flipped bits in an index (`moov`).
//!
//! An index says many things twice. A box's length must lead to the next box. A table's length
//! gives its number of entries. The pieces of all tracks lie side by side in the file, so the end
//! of one piece is the start of another, and the sample sizes of a piece add up to the distance
//! between them. The lengths of all pictures add up to the length of the track. When one value
//! breaks such a rule and exactly one change makes it hold again, that change is the correction.
//!
//! [`mend`] never guesses in a healthy index: a value that breaks no rule is not looked at, and a
//! value that breaks one stays as it is unless the correction makes the rule hold *exactly*. Values
//! with one possible meaning only (a version byte, an entry count) are written as they must be.
//!
//! Some values differ in healthy files too: lengths rounded up here and down there, edits that play faster,
//! pixels that are not square, room between the pieces. Two of those that disagree prove nothing. They are
//! corrected only when a third value takes a side, or when no camera or editor writes such a value.
//!
//! A hostile file must not stop the program: every read is checked, and the loops share a fixed budget of
//! steps ([`MOST_WORK`]), so that the answer does not depend on the computer.
//!
//! What it cannot see: a flipped bit in a value nothing else depends on (a name, a date, a colour
//! tag). Damage in the decoder's settings shows only in a decoder; [`crate::pipeline::salvage`]
//! looks there.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use crate::codec::{avc, hevc};
use crate::read_at::ReadAt;

/// A corrected index.
#[derive(Clone, Debug, PartialEq)]
pub struct Mended {
    /// The whole `moov` box, as long as before.
    pub bytes: Vec<u8>,
    pub fixes: Vec<Fix>,
    /// The tables that say when each picture shows still contradict each other.
    pub times_in_doubt: bool,
    /// So do those that say where each sample is.
    pub places_in_doubt: bool,
}

/// One corrected value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    /// Position in the `moov`.
    pub at: usize,
    pub len: usize,
    /// What the value says, for the technical report.
    pub what: &'static str,
}

/// Values corrected in one index, at most. With more, the index is not "a few flipped bits".
const MOST_FIXES: usize = 64;
/// Steps of the search for a readable box structure.
const MOST_STEPS: u32 = 300_000;
/// Box headers corrected inside one box, at most.
const MOST_HEADERS: u32 = 3;
/// Steps of all loops over the tables together. A day of video takes a hundredth of it.
const MOST_WORK: u64 = 1 << 30;
/// Samples of a track whose times and places are listed one by one: 19 hours at 60 a second.
const MOST_SAMPLES: usize = 1 << 22;
/// Boxes side by side in one box.
const MOST_BOXES: usize = 1000;
/// Keyframes looked up in the media data, at most.
const MOST_LOOKUPS: usize = 64;
/// Share of the pieces that must touch another one before their places are used as a rule. Some
/// cameras leave room between pieces.
const TILED: f64 = 0.8;

type Kind = [u8; 4];

const MOOV: &[&Kind] = &[
    b"mvhd", b"trak", b"udta", b"meta", b"iods", b"mvex", b"cmov", b"uuid", b"free", b"skip",
    b"wide",
];
const TRAK: &[&Kind] = &[
    b"tkhd", b"mdia", b"edts", b"tref", b"tapt", b"load", b"udta", b"meta", b"uuid", b"free",
    b"skip", b"wide", b"trgr",
];
const MDIA: &[&Kind] = &[
    b"mdhd", b"hdlr", b"minf", b"elng", b"udta", b"free", b"skip",
];
const MINF: &[&Kind] = &[
    b"vmhd", b"smhd", b"gmhd", b"nmhd", b"hmhd", b"sthd", b"dinf", b"hdlr", b"stbl", b"free",
    b"skip",
];
const STBL: &[&Kind] = &[
    b"stsd", b"stts", b"ctts", b"cslg", b"stss", b"stps", b"stsc", b"stsz", b"stz2", b"stco",
    b"co64", b"sdtp", b"sgpd", b"sbgp", b"saio", b"saiz", b"subs", b"padb", b"stdp", b"stsh",
    b"free", b"skip",
];
const EDTS: &[&Kind] = &[b"elst"];
const DINF: &[&Kind] = &[b"dref"];

/// The boxes a container holds, and those it cannot do without.
fn children_of(kind: &Kind) -> Option<(&'static [&'static Kind], &'static [&'static Kind])> {
    Some(match kind {
        b"moov" => (MOOV, &[b"mvhd", b"trak"]),
        b"trak" => (TRAK, &[b"tkhd", b"mdia"]),
        b"mdia" => (MDIA, &[b"mdhd", b"hdlr", b"minf"]),
        b"minf" => (MINF, &[b"stbl"]),
        b"stbl" => (STBL, &[b"stsd", b"stts", b"stsc", b"stsz", b"stco"]),
        b"edts" => (EDTS, &[b"elst"]),
        b"dinf" => (DINF, &[b"dref"]),
        _ => return None,
    })
}

/// Bytes of one entry of a sample table, and where its entries start in the payload.
fn table(kind: &Kind) -> Option<(usize, usize)> {
    Some(match kind {
        b"stts" | b"ctts" | b"co64" => (8, 8),
        b"stsc" => (12, 8),
        b"stco" | b"stss" | b"stps" => (4, 8),
        b"stsz" => (4, 12),
        _ => return None,
    })
}

fn be32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]))
}

fn be64(b: &[u8], at: usize) -> u64 {
    (be32(b, at) as u64) << 32 | be32(b, at + 4) as u64
}

fn one_bit(a: u64, b: u64) -> bool {
    (a ^ b).count_ones() == 1
}

fn near(a: &Kind, b: &Kind) -> bool {
    one_bit(u32::from_be_bytes(*a) as u64, u32::from_be_bytes(*b) as u64)
}

fn printable(k: &Kind) -> bool {
    k.iter().all(|&c| (0x20..0x7f).contains(&c) || c == 0xa9)
}

/// A box in the `moov`: where its header, its payload and its end are.
#[derive(Clone, Copy, Debug)]
struct Place {
    kind: Kind,
    at: usize,
    body: usize,
    end: usize,
}

/// A header the structure search changes.
#[derive(Clone, Copy, Debug)]
struct Header {
    at: usize,
    size: u32,
    kind: Kind,
}

/// Which box types [`chain`] takes without a change.
#[derive(Clone, Copy, PartialEq)]
enum Types {
    /// Those that belong here.
    Known,
    /// Also ones nobody knows (a camera maker's own). Not one that belongs somewhere else: a length
    /// that is 8 too large hides the header of the next box and leads to the first box inside it.
    Own,
    Any,
}

/// Belongs in a box of an index, whichever.
fn belongs(k: &Kind) -> bool {
    [MOOV, TRAK, MDIA, MINF, STBL, EDTS, DINF]
        .iter()
        .any(|l| l.contains(&k))
}

/// Finds headers so that the boxes from `pos` on end exactly at `end`, with `budget` changes.
#[allow(clippy::too_many_arguments)]
fn chain(
    b: &[u8],
    pos: usize,
    end: usize,
    known: &[&Kind],
    types: Types,
    budget: u32,
    depth: usize,
    steps: &mut u32,
    out: &mut Vec<Header>,
) -> bool {
    if end - pos < 8 {
        return b[pos..end].iter().all(|&x| x == 0);
    }
    *steps += 1;
    if *steps > MOST_STEPS || depth > MOST_BOXES {
        return false;
    }
    let size = be32(b, pos);
    let kind: Kind = b[pos + 4..pos + 8].try_into().unwrap();
    let is_known = known.iter().any(|k| **k == kind);
    let room = end - pos;
    let mut kinds: Vec<(Kind, u32)> = Vec::new();
    let taken = match types {
        Types::Known => false,
        Types::Own => printable(&kind) && !belongs(&kind),
        Types::Any => printable(&kind),
    };
    if is_known || taken {
        kinds.push((kind, 0));
    }
    if !is_known && budget > 0 {
        kinds.extend(known.iter().filter(|k| near(k, &kind)).map(|k| (**k, 1)));
    }
    let fits = |s: u32| (8..=room as u64).contains(&(s as u64));
    for (k, kind_cost) in kinds {
        // A size of 0 (up to the end) and 64-bit sizes do not occur inside an index worth mending.
        let sizes = fits(size)
            .then_some((size, 0))
            .into_iter()
            .chain((0..32).map(|i| (size ^ (1 << i), 1)).filter(|s| fits(s.0)));
        for (s, size_cost) in sizes {
            let cost = kind_cost + size_cost;
            if cost > budget {
                break;
            }
            let mark = out.len();
            if cost > 0 {
                out.push(Header {
                    at: pos,
                    size: s,
                    kind: k,
                });
            }
            if chain(
                b,
                pos + s as usize,
                end,
                known,
                types,
                budget - cost,
                depth + 1,
                steps,
                out,
            ) {
                return true;
            }
            out.truncate(mark);
        }
    }
    false
}

/// The changes to the headers between `a` and `b` after which the boxes there can be read, fewest and
/// least strange first.
fn headers_that_fit(b: &[u8], a: usize, end: usize, known: &[&Kind]) -> Option<Vec<Header>> {
    let mut steps = 0;
    let mut order = vec![
        (0, Types::Known),
        (0, Types::Own),
        (1, Types::Known),
        (1, Types::Own),
        (0, Types::Any),
    ];
    for budget in 2..=MOST_HEADERS {
        order.extend([(budget, Types::Known), (budget, Types::Own)]);
    }
    order.into_iter().find_map(|(budget, types)| {
        let mut out = Vec::new();
        chain(b, a, end, known, types, budget, 0, &mut steps, &mut out).then_some(out)
    })
}

struct Mender<'a, R: ?Sized> {
    b: Vec<u8>,
    src: &'a R,
    /// `[start, end)` of the media data.
    media: &'a [(u64, u64)],
    fixes: Vec<Fix>,
    work: Cell<u64>,
}

/// Corrects the values of `moov` (the whole box, header included) that contradict the rest of it.
/// `media` holds the payloads of the file's `mdat` boxes. `None` when nothing was corrected.
pub fn mend<R: ReadAt + ?Sized>(moov: &[u8], src: &R, media: &[(u64, u64)]) -> Option<Mended> {
    if moov.len() < 16 || &moov[4..8] != b"moov" {
        return None;
    }
    let mut m = Mender {
        b: moov.to_vec(),
        src,
        media,
        fixes: Vec::new(),
        work: Cell::new(0),
    };
    if !m.structure(b"moov", 8, moov.len()) {
        return None;
    }
    let traks: Vec<Place> = m
        .places(8, moov.len())
        .into_iter()
        .filter(|p| &p.kind == b"trak")
        .collect();
    for t in &traks {
        m.headers(t);
        m.handler(t);
        m.entry(t);
        m.counts(t);
    }
    m.pieces(&traks);
    for t in &traks {
        m.times(t);
        m.keyframes(t);
    }
    m.clocks(&traks);
    for t in &traks {
        m.placement(t);
    }
    let times_in_doubt = traks.iter().any(|t| m.times_contradict(t));
    let places_in_doubt = m.places_contradict(&traks);
    (1..=MOST_FIXES).contains(&m.fixes.len()).then_some(Mended {
        bytes: m.b,
        fixes: m.fixes,
        times_in_doubt,
        places_in_doubt,
    })
}

/// The payloads of the media data boxes, for [`mend`].
pub fn media_of(boxes: &[super::atom::TopBox], file_size: u64) -> Vec<(u64, u64)> {
    boxes
        .iter()
        .filter(|b| b.kind.0 == *b"mdat")
        .map(|b| {
            (
                b.offset + b.header_len,
                b.offset.saturating_add(b.size).min(file_size),
            )
        })
        .filter(|(a, b)| b > a)
        .collect()
}

/// A track's tables, read as they stand.
struct Tables {
    sizes: Option<Place>,
    fixed: u32,
    n: usize,
    /// (payload place, bytes of one offset)
    offsets: Option<(Place, usize)>,
    stsc: Option<Place>,
    chunks: usize,
}

/// One piece (chunk) of a track.
#[derive(Clone, Copy, Debug)]
struct Piece {
    track: usize,
    chunk: usize,
    first: usize,
    count: usize,
    start: u64,
    len: u64,
}

/// The pieces of all tracks in the order of the file.
struct Row {
    pieces: Vec<Piece>,
    /// For the first `i` pieces: the furthest end, whose it is, and the furthest end of the others.
    ends: Vec<(u64, usize, u64)>,
}

impl Piece {
    fn end(&self) -> u64 {
        self.start.saturating_add(self.len)
    }
}

/// The samples of a piece that look whole ([`Mender::whole_samples`]).
struct Whole {
    first: usize,
    /// How many of the first `i` do in their places, and when one in front of them has another size.
    own: Vec<usize>,
    moved: Vec<usize>,
    /// Whether each one does with that size.
    resized: Vec<bool>,
}

impl Whole {
    fn now(&self) -> usize {
        self.own[self.own.len() - 1]
    }

    /// When sample `i` of the track has the other size.
    fn with(&self, i: usize) -> usize {
        let i = i - self.first;
        self.own[i] + self.resized[i] as usize + self.moved[self.moved.len() - 1]
            - self.moved[i + 1]
    }
}

impl Row {
    /// How many times there is room between a piece and the next one.
    fn rooms(&self) -> usize {
        (self.pieces.iter().zip(&self.ends).skip(1))
            .filter(|(p, e)| p.start > e.0)
            .count()
    }

    fn of(mut pieces: Vec<Piece>) -> Row {
        pieces.sort_by_key(|p| p.start);
        let mut ends = vec![(0, usize::MAX, 0)];
        for (i, p) in pieces.iter().enumerate() {
            let (far, whose, second) = ends[i];
            ends.push(if p.end() > far {
                (p.end(), i, far)
            } else {
                (far, whose, second.max(p.end()))
            });
        }
        Row { pieces, ends }
    }

    /// Whether piece `i` at `to` would lie on no other one.
    fn free(&self, i: usize, to: u64) -> bool {
        let end = to.saturating_add(self.pieces[i].len);
        let before = self.pieces.partition_point(|q| q.start < end);
        let (far, whose, second) = self.ends[before];
        (if whose == i { second } else { far }) <= to
    }

    /// The first start behind `at`.
    fn next(&self, at: u64) -> Option<u64> {
        let i = self.pieces.partition_point(|q| q.start <= at);
        self.pieces.get(i).map(|q| q.start)
    }
}

/// The pictures of a track in display order. Their display times are their decode times in another
/// order, moved by a constant. When picture lengths differ, writers move by a number of pictures
/// too: the first ones are decoded early, and as many of the last ones show behind the last decode time.
struct Order {
    shown: Vec<i64>,
    /// The `ctts` row of each sample.
    row: Vec<usize>,
    /// Samples beside the pattern, or two in one place.
    odd: Vec<usize>,
    /// The places left empty, for each constant that fits many pictures.
    empty: Vec<HashSet<i64>>,
}

/// A decoder holds back at most this many pictures.
const HELD: usize = 16;

impl Order {
    /// `None` when the tables do not cover the same samples, or there are too few to tell.
    /// `afford`: takes steps from the budget.
    fn of(decode: &[i64], rows: &[(u32, u32)], afford: &dyn Fn(usize) -> bool) -> Option<Order> {
        let mut shown = Vec::with_capacity(decode.len());
        let mut row = Vec::with_capacity(decode.len());
        for (i, &(n, v)) in rows.iter().enumerate() {
            for _ in 0..(n as usize).min(decode.len() - shown.len()) {
                shown.push(decode[shown.len()] + v as i32 as i64);
                row.push(i);
            }
        }
        if shown.len() != decode.len() || shown.len() < 8 {
            return None;
        }
        let mut sorted = shown.clone();
        sorted.sort_unstable();
        let mut seen: HashMap<i64, usize> = HashMap::new();
        for s in &shown {
            *seen.entry(*s).or_default() += 1;
        }
        let mut o = Order {
            shown,
            row,
            odd: Vec::new(),
            empty: Vec::new(),
        };
        let mut first: Option<(Vec<usize>, Vec<HashSet<i64>>)> = None;
        for early in 0..=HELD.min(decode.len() / 4) {
            // Some fifteen lookups for each picture, each worth some forty steps.
            if !afford(decode.len() * 600) {
                return None;
            }
            (o.odd, o.empty) = o.beside(decode, &sorted, &seen, early);
            if o.odd.len() <= o.few() {
                return Some(o);
            }
            first.get_or_insert((std::mem::take(&mut o.odd), std::mem::take(&mut o.empty)));
        }
        (o.odd, o.empty) = first?;
        Some(o)
    }

    /// The samples beside the pattern when the first `early` ones are decoded early, and the empty places.
    fn beside(
        &self,
        decode: &[i64],
        sorted: &[i64],
        seen: &HashMap<i64, usize>,
        early: usize,
    ) -> (Vec<usize>, Vec<HashSet<i64>>) {
        let decode = &decode[early..];
        let mut votes: HashMap<i64, usize> = HashMap::new();
        for (s, d) in sorted.iter().zip(decode) {
            *votes.entry(s - d).or_default() += 1;
        }
        let mut votes: Vec<(usize, i64)> = votes.into_iter().map(|(k, n)| (n, k)).collect();
        votes.sort_unstable_by(|a, b| b.cmp(a));
        // A picture far off its place moves the sorted ones by one place: the true constant can be
        // one picture beside the one with the most votes.
        let step = decode.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0);
        let top = votes[0].1;
        let mut shifts = vec![top, top - step, top + step];
        shifts.extend(votes.iter().skip(1).take(2).map(|v| v.1));
        let mut odd = Vec::new();
        let mut empty = Vec::new();
        for (k, shift) in shifts.into_iter().enumerate() {
            let places: HashSet<i64> = decode.iter().map(|d| d + shift).collect();
            let end = decode[decode.len() - 1] + shift;
            // Those behind the last decode time follow it closely.
            let far = end + step * (early as i64 + 1);
            let behind = self.shown.iter().filter(|&&s| s > end).count() <= early;
            let off: Vec<usize> = (0..self.shown.len())
                .filter(|&i| {
                    let s = self.shown[i];
                    seen[&s] > 1 || !places.contains(&s) && !(behind && s > end && s <= far)
                })
                .collect();
            if k == 0 {
                odd = off;
                if odd.is_empty() {
                    break;
                }
            }
            empty.push(
                places
                    .into_iter()
                    .filter(|p| !seen.contains_key(p))
                    .collect(),
            );
        }
        (odd, empty)
    }

    /// More odd pictures than this are a stream with its own ideas about time, not a damaged one.
    fn few(&self) -> usize {
        (self.shown.len() / 10).max(4)
    }

    /// The row whose offset differs by one bit from one that puts its pictures into empty places.
    fn correction(&self, decode: &[i64], rows: &[(u32, u32)]) -> Option<(usize, u32)> {
        if self.odd.is_empty() || self.odd.len() > self.few() {
            return None;
        }
        let mut tried: Vec<usize> = self.odd.iter().map(|&i| self.row[i]).collect();
        tried.dedup();
        // A picture whose neighbour is missing is beside the pattern too, with an offset like others.
        let mut used: HashMap<u32, usize> = HashMap::new();
        for r in rows {
            *used.entry(r.1).or_default() += 1;
        }
        tried.retain(|&r| used[&rows[r].1] == 1);
        // One picture and one place: they belong together, however many bits are wrong.
        if let ([i], Some(empty)) = (self.odd.as_slice(), self.empty.first()) {
            let r = self.row[*i];
            if let (true, [place]) = (
                tried.contains(&r) && rows[r].0 == 1,
                empty.iter().collect::<Vec<_>>().as_slice(),
            ) {
                let v = i32::try_from(**place - decode[*i]).ok()? as u32;
                if used.contains_key(&v) {
                    return Some((r, v));
                }
            }
        }
        for empty in &self.empty {
            let mut fit = Vec::new();
            for &r in &tried {
                let first = self.row.partition_point(|&x| x < r);
                let last = self.row.partition_point(|&x| x <= r);
                fit.extend(
                    (0..32)
                        .map(|b| (r, rows[r].1 ^ (1 << b)))
                        .filter(|&(_, v)| {
                            (first..last).all(|i| empty.contains(&(decode[i] + v as i32 as i64)))
                        }),
                );
            }
            if let [one] = fit.as_slice() {
                return Some(*one);
            }
        }
        None
    }
}

/// The start of each sample by the rows of an `stts`, for at most `most` samples.
fn starts_of(rows: &[(u32, u32)], most: usize) -> Vec<i64> {
    let mut out = Vec::new();
    let mut now = 0i64;
    for &(n, d) in rows {
        for _ in 0..(n as usize).min(most - out.len()) {
            out.push(now);
            now += d as i64;
        }
    }
    out
}

/// Samples the rows cover, and how long they last.
fn sums(rows: &[(u32, u32)]) -> (u64, u64) {
    rows.iter().fold((0, 0), |(n, d), r| {
        (n + r.0 as u64, d.saturating_add(r.0 as u64 * r.1 as u64))
    })
}

/// One change to a row: which, whether to its count, and the new value.
type Change = Option<(usize, bool, u32)>;

fn changed(rows: &[(u32, u32)], c: Change) -> Vec<(u32, u32)> {
    let mut rows = rows.to_vec();
    if let Some((i, count, v)) = c {
        *(if count {
            &mut rows[i].0
        } else {
            &mut rows[i].1
        }) = v;
    }
    rows
}

/// The changes of one count after which the rows cover `n` samples.
fn count_changes(rows: &[(u32, u32)], n: usize) -> Vec<Change> {
    let sum = sums(rows).0 as i64;
    let mut hits: Vec<Change> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let want = n as i64 - (sum - r.0 as i64);
        if want > 0 && want <= u32::MAX as i64 && one_bit(want as u64, r.0 as u64) {
            hits.push(Some((i, true, want as u32)));
        }
    }
    // More samples than there are: whatever happened to it, the other rows say what is left.
    let mut too_many = rows.iter().enumerate().filter(|(_, r)| r.0 as usize > n);
    if let (Some((i, r)), None, true) = (too_many.next(), too_many.next(), hits.is_empty()) {
        let others = sum - r.0 as i64;
        if others < n as i64 {
            hits.push(Some((i, true, (n as i64 - others) as u32)));
        }
    }
    hits
}

impl<R: ReadAt + ?Sized> Mender<'_, R> {
    /// Takes `steps` from the budget. False when it is used up.
    fn afford(&self, steps: usize) -> bool {
        self.work.set(self.work.get().saturating_add(steps as u64));
        self.work.get() <= MOST_WORK
    }

    /// The version byte of a box.
    fn version(&self, p: &Place) -> u8 {
        if p.end > p.body { self.b[p.body] } else { 0 }
    }

    /// Whether the box has room for the fields of its version.
    fn has_fields(&self, p: &Place, short: usize, long: usize) -> bool {
        p.end - p.body >= if self.version(p) == 1 { long } else { short }
    }

    fn put(&mut self, at: usize, new: &[u8], what: &'static str) {
        if self.b.get(at..at + new.len()).is_none_or(|old| old == new) {
            return;
        }
        self.b[at..at + new.len()].copy_from_slice(new);
        self.fixes.push(Fix {
            at,
            len: new.len(),
            what,
        });
    }

    fn put32(&mut self, at: usize, v: u32, what: &'static str) {
        self.put(at, &v.to_be_bytes(), what);
    }

    /// Writes `v` when the value there differs from it by one bit.
    fn near32(&mut self, at: usize, v: u32, what: &'static str) {
        if one_bit(be32(&self.b, at) as u64, v as u64) {
            self.put32(at, v, what);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Boxes
    // -----------------------------------------------------------------------------------------

    /// The boxes between `a` and `b`, by their headers.
    fn places(&self, a: usize, b: usize) -> Vec<Place> {
        let mut out = Vec::new();
        let mut at = a;
        while b.saturating_sub(at) >= 8 {
            let size = be32(&self.b, at) as usize;
            if size < 8 || size > b - at {
                break;
            }
            out.push(Place {
                kind: self.b[at + 4..at + 8].try_into().unwrap(),
                at,
                body: at + 8,
                end: at + size,
            });
            at += size;
        }
        out
    }

    fn find(&self, p: &Place, path: &[&Kind]) -> Option<Place> {
        let mut cur = *p;
        for k in path {
            cur = self
                .places(cur.body, cur.end)
                .into_iter()
                .find(|c| c.kind == **k)?;
        }
        Some(cur)
    }

    /// Makes the boxes inside `a..b` readable. False when they are not and no change helps.
    fn structure(&mut self, kind: &Kind, a: usize, b: usize) -> bool {
        let Some((known, needed)) = children_of(kind) else {
            return true;
        };
        let Some(headers) = headers_that_fit(&self.b, a, b, known) else {
            return false;
        };
        for h in headers {
            self.put32(h.at, h.size, "box length");
            self.put(h.at + 4, &h.kind, "box type");
        }
        self.names(a, b, known, needed);
        self.places(a, b)
            .iter()
            .all(|p| self.structure(&p.kind, p.body, p.end))
    }

    /// Box types with one flipped bit: a type nobody knows, or one that is there twice while
    /// another is missing (`stsc` and `stss` differ by one bit).
    fn names(&mut self, a: usize, b: usize, known: &[&Kind], needed: &[&Kind]) {
        let boxes = self.places(a, b);
        let has = |k: &Kind| boxes.iter().filter(|p| p.kind == *k).count();
        let missing = |k: &Kind| {
            has(k) == 0
                && match k {
                    b"stsz" => has(b"stz2") == 0,
                    b"stco" => has(b"co64") == 0,
                    _ => true,
                }
        };
        for m in needed.iter().filter(|m| missing(m)) {
            let hit = boxes.iter().find(|p| {
                near(&p.kind, m)
                    && (!needed.contains(&&p.kind) || has(&p.kind) > 1)
                    && self.fits_table(p, m)
            });
            if let Some(p) = hit {
                self.put(p.at + 4, *m, "box type");
                return self.names(a, b, known, needed);
            }
        }
        for p in &boxes {
            // A type that is there twice, on a table of another shape.
            let twice =
                has(&p.kind) > 1 && table(&p.kind).is_some() && !self.fits_table(p, &p.kind);
            if known.contains(&&p.kind) && !twice {
                continue;
            }
            let mut to = known.iter().filter(|k| {
                near(&p.kind, k)
                    && (has(k) == 0 || **k == b"trak")
                    && self.fits_table(p, k)
                    && !matches!(**k, b"free" | b"skip" | b"wide" | b"uuid")
            });
            if let (Some(k), None) = (to.next(), to.next()) {
                self.put(p.at + 4, *k, "box type");
            }
        }
        // `ctts` turned into a second `stts`: writers put the durations first.
        let twice: Vec<&Place> = boxes.iter().filter(|p| &p.kind == b"stts").collect();
        if let ([_, second], 0) = (twice.as_slice(), has(b"ctts")) {
            self.put(second.at + 4, b"ctts", "box type");
        }
    }

    /// Whether the box could be a table of type `kind`: its length gives a whole number of entries.
    fn fits_table(&self, p: &Place, kind: &Kind) -> bool {
        let Some((entry, first)) = table(kind) else {
            return true;
        };
        let len = p.end - p.body;
        if len < first {
            return false;
        }
        let n = (len - first) / entry;
        (len - first) % entry == 0 && be32(&self.b, p.body + first - 4) as usize == n
            || kind == b"stsz" && len == 12
    }

    /// Version, flags and entry count of the boxes whose layout leaves one possible value.
    fn headers(&mut self, t: &Place) {
        let mdia = [b"mdia"];
        let version_of = |size: usize, short: usize, long: usize| match size {
            s if s == short => Some(0u8),
            s if s == long => Some(1),
            _ => None,
        };
        if let Some(p) = self.find(t, &[b"tkhd"]) {
            if let Some(v) = version_of(p.end - p.body, 84, 96) {
                self.put(p.body, &[v], "version");
            }
        }
        if let Some(p) = self.find(t, &[mdia[0], b"mdhd"]) {
            if let Some(v) = version_of(p.end - p.body, 24, 36) {
                self.put(p.body, &[v], "version");
            }
        }
        if let Some(p) = self.find(t, &[b"edts", b"elst"]) {
            let len = p.end - p.body;
            let n = be32(&self.b, p.body + 4) as usize;
            if len == 20 && (n == 1 || one_bit(n as u64, 1)) {
                self.put(p.body, &[0], "version");
                self.put32(p.body + 4, 1, "entry count");
            } else if len == 28 && (n == 1 || self.version(&p) == 1 && one_bit(n as u64, 1)) {
                self.put(p.body, &[1], "version");
                self.put32(p.body + 4, 1, "entry count");
            }
        }
        let Some(stbl) = self.find(t, &[b"mdia", b"minf", b"stbl"]) else {
            return;
        };
        for p in self.places(stbl.body, stbl.end) {
            let Some((entry, first)) = table(&p.kind) else {
                continue;
            };
            let len = p.end - p.body;
            if len < first {
                continue;
            }
            // Only `ctts` has a second version.
            let version = if &p.kind == b"ctts" && self.version(&p) == 1 {
                1
            } else {
                0
            };
            self.put(p.body, &[version], "version");
            if &p.kind == b"stsz" && len == 12 {
                continue;
            }
            let full = (len - first) / entry;
            let says = be32(&self.b, p.body + first - 4) as usize;
            // Some writers leave room behind a table; that room is empty.
            let spare = (p.body + first).saturating_add(says.saturating_mul(entry));
            let used = says > full
                || one_bit(says as u64, full as u64)
                    && self.b[spare.min(p.end)..p.end].iter().any(|&x| x != 0);
            if says != full && (len - first) % entry == 0 && used {
                self.put32(p.body + first - 4, full as u32, "entry count");
            }
            let listed = full > 0 && be32(&self.b, p.body + 8) as usize == full;
            if &p.kind == b"stsz" && listed && be32(&self.b, p.body + 4).count_ones() == 1 {
                // One size for all samples needs no list of sizes.
                self.put32(p.body + 4, 0, "sample size");
            }
        }
    }

    /// The kind of track, from the header box that only this kind has.
    fn handler(&mut self, t: &Place) {
        let Some(h) = self.find(t, &[b"mdia", b"hdlr"]) else {
            return;
        };
        let at = h.body + 8;
        let Some(is) = self.b.get(at..at + 4).map(|x| <Kind>::try_from(x).unwrap()) else {
            return;
        };
        let minf = self.find(t, &[b"mdia", b"minf"]);
        let has = |k: &Kind| minf.is_some_and(|m| self.find(&m, &[k]).is_some());
        let want: Option<&Kind> = if has(b"vmhd") {
            Some(b"vide")
        } else if has(b"smhd") {
            Some(b"soun")
        } else {
            None
        };
        if let Some(w) = want.filter(|w| near(w, &is)) {
            self.put(at, w, "track type");
        }
    }

    /// The fixed parts of the first sample entry, and the boxes in it.
    fn entry(&mut self, t: &Place) {
        let Some(stsd) = self.find(t, &[b"mdia", b"minf", b"stbl", b"stsd"]) else {
            return;
        };
        let len = stsd.end - stsd.body;
        if len < 24 {
            return;
        }
        if self.version(&stsd).count_ones() == 1 {
            self.put(stsd.body, &[0], "version");
        }
        let at = stsd.body + 8;
        let whole = (len - 8) as u32;
        if one_bit(be32(&self.b, stsd.body + 4) as u64, 1) && be32(&self.b, at) == whole {
            self.put32(stsd.body + 4, 1, "entry count");
        }
        if be32(&self.b, stsd.body + 4) != 1 {
            return;
        }
        // QuickTime may end the description with four zeros that belong to no box.
        let says = be32(&self.b, at);
        let rest = at.saturating_add(says as usize).min(stsd.end);
        if says > whole || self.b[rest..stsd.end].iter().any(|&x| x != 0) {
            self.near32(at, whole, "entry length");
        }
        let kind: Kind = self.b[at + 4..at + 8].try_into().unwrap();
        let handler = self
            .find(t, &[b"mdia", b"hdlr"])
            .and_then(|h| self.b.get(h.body + 8..h.body + 12))
            .map(|x| <Kind>::try_from(x).unwrap());
        const PICTURE: &[&Kind] = &[
            b"avc1", b"hvc1", b"hev1", b"av01", b"vp09", b"mp4v", b"apch", b"apcn", b"apcs",
            b"apco", b"ap4h", b"ap4x", b"mjpa", b"jpeg", b"dvh1", b"dvhe",
        ];
        const SOUND: &[&Kind] = &[
            b"mp4a", b"sowt", b"twos", b"lpcm", b"in24", b"in32", b"ipcm", b"ac-3", b"ec-3",
            b"Opus", b"alac", b"fl32",
        ];
        const OTHER: &[&Kind] = &[b"avc3"];
        let list = match handler.as_ref() {
            Some(b"vide") => PICTURE,
            Some(b"soun") => SOUND,
            _ => return,
        };
        if !list.contains(&&kind) && !OTHER.contains(&&kind) {
            let holds = |k: &[u8]| self.b[at..stsd.end].windows(4).any(|w| w == k);
            let other = |k: &Kind| match k {
                b"avc1" => holds(b"hvcC"),
                b"hvc1" | b"hev1" => holds(b"avcC"),
                _ => false,
            };
            let mut to = list.iter().filter(|k| near(k, &kind) && !other(k));
            if let (Some(k), None) = (to.next(), to.next()) {
                self.put(at + 4, *k, "codec");
            }
        }
        // Six reserved bytes and the number of the data reference, when there is only one. Some
        // writers leave the number 0, and nobody minds.
        let own = be64(&self.b, at + 8);
        let only = self
            .find(t, &[b"mdia", b"minf", b"dinf", b"dref"])
            .is_some_and(|p| be32(&self.b, p.body + 4) == 1);
        if only && own != 0 && one_bit(own, 1) {
            self.put(at + 8, &[0, 0, 0, 0, 0, 0, 0, 1], "data reference");
        }
        if handler.as_ref() == Some(b"vide") && len >= 8 + 86 {
            const INSIDE: &[&Kind] = &[
                b"avcC", b"hvcC", b"av1C", b"vpcC", b"esds", b"colr", b"pasp", b"btrt", b"fiel",
                b"clap", b"gama", b"chrm", b"dvcC", b"dvvC", b"mdcv", b"clli", b"SmDm", b"CoLL",
                b"uuid", b"free", b"skip", b"wide",
            ];
            let (a, b) = (at + 86, stsd.end);
            for h in headers_that_fit(&self.b, a, b, INSIDE).unwrap_or_default() {
                self.put32(h.at, h.size, "box length");
                self.put(h.at + 4, &h.kind, "box type");
            }
            self.names(a, b, INSIDE, &[]);
            self.picture_size(t, at, b);
        }
        if handler.as_ref() == Some(b"soun") && len >= 8 + 36 {
            // The clock of a sound track is its sample rate.
            let clock_at = self.clock_at(t);
            let c = self.clock_of(t);
            let rate = be32(&self.b, at + 32);
            const RATES: [u32; 9] = [8000, 16000, 22050, 24000, 32000, 44100, 48000, 88200, 96000];
            if RATES.contains(&c) && c < 1 << 16 {
                self.near32(at + 32, c << 16, "sample rate");
            } else if rate & 0xffff == 0 && RATES.contains(&(rate >> 16)) {
                self.near32(clock_at, rate >> 16, "clock");
            }
        }
    }

    /// Picture width and height, from the decoder's settings.
    fn picture_size(&mut self, t: &Place, at: usize, end: usize) {
        let config = self
            .places(at + 86, end)
            .into_iter()
            .find_map(|p| match &p.kind {
                b"avcC" => avc::AvcConfig::from_avcc(&self.b[p.body..p.end])
                    .ok()?
                    .sps
                    .first()
                    .map(|s| s.display),
                b"hvcC" => hevc::HevcConfig::from_hvcc(&self.b[p.body..p.end])
                    .ok()?
                    .sps
                    .first()
                    .map(|s| s.display),
                _ => None,
            });
        let Some((w, h)) = config else { return };
        let want = (w << 16) | (h & 0xffff);
        let Some(p) = self
            .find(t, &[b"tkhd"])
            .filter(|p| self.has_fields(p, 84, 96))
        else {
            return;
        };
        let now = be32(&self.b, at + 32);
        let shown = [be32(&self.b, p.end - 8), be32(&self.b, p.end - 4)];
        // Three places state the size. Two that agree are right; the decoder settings can be the wrong one.
        if shown == [w << 16, h << 16] {
            self.near32(at + 32, want, "picture size");
        }
        if be32(&self.b, at + 32) != want || now == 0 {
            return;
        }
        // The shown size differs when pixels are not square, and not every writer says so. No camera has pixels
        // three times as wide as high.
        for (at, v, what) in [
            (p.end - 8, w, "shown width"),
            (p.end - 4, h, "shown height"),
        ] {
            let is = be32(&self.b, at) as f64 / 65536.0;
            if is != 0.0 && !(1.0 / 3.0..=3.0).contains(&(is / v.max(1) as f64)) {
                self.near32(at, v << 16, what);
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Sample tables
    // -----------------------------------------------------------------------------------------

    fn tables(&self, t: &Place) -> Option<Tables> {
        let stbl = self.find(t, &[b"mdia", b"minf", b"stbl"])?;
        let get = |k: &Kind| self.find(&stbl, &[k]).filter(|p| p.end - p.body >= 8);
        let sizes = get(b"stsz").filter(|p| p.end - p.body >= 12);
        let (fixed, count) = sizes.map_or((0, 0), |p| {
            (
                be32(&self.b, p.body + 4),
                be32(&self.b, p.body + 8) as usize,
            )
        });
        let listed = sizes.map_or(0, |p| (p.end - p.body - 12) / 4);
        let offsets = get(b"co64")
            .map(|p| (p, 8))
            .or(get(b"stco").map(|p| (p, 4)));
        let chunks = offsets.map_or(0, |(p, w)| {
            (be32(&self.b, p.body + 4) as usize).min((p.end - p.body - 8) / w)
        });
        Some(Tables {
            sizes,
            fixed,
            n: if fixed > 0 { count } else { count.min(listed) },
            offsets,
            stsc: get(b"stsc"),
            chunks,
        })
    }

    fn size_at(&self, t: &Tables, i: usize) -> u64 {
        match t.sizes {
            Some(p) if t.fixed == 0 => be32(&self.b, p.body + 12 + i * 4) as u64,
            _ => t.fixed as u64,
        }
    }

    /// `(count, value)` rows of an `stts` or `ctts`.
    fn rows(&self, p: &Place) -> Vec<(u32, u32)> {
        let n = (be32(&self.b, p.body + 4) as usize).min((p.end - p.body).saturating_sub(8) / 8);
        (0..n)
            .map(|i| {
                (
                    be32(&self.b, p.body + 8 + i * 8),
                    be32(&self.b, p.body + 12 + i * 8),
                )
            })
            .collect()
    }

    /// Samples in each chunk by the rows of an `stsc`. `None` when the rows make no sense.
    fn per_chunk(rows: &[(u32, u32)], chunks: usize) -> Option<Vec<u32>> {
        let mut out = Vec::with_capacity(chunks);
        if rows.first()?.0 != 1 {
            return None;
        }
        for (i, &(first, per)) in rows.iter().enumerate() {
            let next = rows.get(i + 1).map_or(chunks as u64 + 1, |r| r.0 as u64);
            if next <= first as u64 || next > chunks as u64 + 1 || per == 0 {
                return None;
            }
            out.resize(next as usize - 1, per);
        }
        Some(out)
    }

    fn stsc_rows(&self, p: &Place) -> Vec<(u32, u32)> {
        let n = (be32(&self.b, p.body + 4) as usize).min((p.end - p.body).saturating_sub(8) / 12);
        (0..n)
            .map(|i| {
                (
                    be32(&self.b, p.body + 8 + i * 12),
                    be32(&self.b, p.body + 12 + i * 12),
                )
            })
            .collect()
    }

    /// Counts in one table that another table contradicts.
    fn counts(&mut self, t: &Place) {
        let Some(tb) = self.tables(t) else { return };
        // One description is all there is.
        if let Some(p) = tb.stsc {
            let one = self
                .find(t, &[b"mdia", b"minf", b"stbl", b"stsd"])
                .is_some_and(|s| be32(&self.b, s.body + 4) == 1);
            let n = self.stsc_rows(&p).len();
            // Some writers leave all of them 0.
            let used = (0..n).any(|i| be32(&self.b, p.body + 16 + i * 12) == 1);
            for i in 0..n {
                if one && (used || be32(&self.b, p.body + 16 + i * 12) != 0) {
                    self.near32(p.body + 16 + i * 12, 1, "description number");
                }
            }
        }
        // Uncompressed sound: one size for all, and a count that two other tables state too.
        let (Some(z), Some(c)) = (tb.sizes.filter(|_| tb.fixed > 0), tb.stsc) else {
            return;
        };
        let stts = self.find(t, &[b"mdia", b"minf", b"stbl", b"stts"]);
        let n = stts.map_or(0, |p| sums(&self.rows(&p)).0);
        let pieces = Self::per_chunk(&self.stsc_rows(&c), tb.chunks)
            .map_or(0, |v| v.iter().map(|&x| x as u64).sum());
        if n == pieces && n <= u32::MAX as u64 && n != tb.n as u64 && n > 0 {
            self.put32(z.body + 8, n as u32, "sample count");
        }
    }

    /// The pieces of every track, and the ends and starts that touch nothing.
    fn layout(&self, tables: &[Option<(Tables, Vec<u32>)>]) -> Vec<Piece> {
        let mut out = Vec::new();
        for (track, t) in tables.iter().enumerate() {
            let Some((t, per)) = t else { continue };
            let Some((co, width)) = t.offsets else {
                continue;
            };
            let mut first = 0;
            for (chunk, &count) in per.iter().enumerate().take(t.chunks) {
                let count = (count as usize).min(t.n - first.min(t.n));
                if count == 0 {
                    break;
                }
                let at = co.body + 8 + chunk * width;
                let start = if width == 8 {
                    be64(&self.b, at)
                } else {
                    be32(&self.b, at) as u64
                };
                let len = if t.fixed > 0 {
                    t.fixed as u64 * count as u64
                } else {
                    (first..first + count).map(|i| self.size_at(t, i)).sum()
                };
                out.push(Piece {
                    track,
                    chunk,
                    first,
                    count,
                    start,
                    len,
                });
                first += count;
            }
        }
        out
    }

    /// Pieces that touch no other one at their start, and at their end.
    fn loose(&self, pieces: &[Piece]) -> (HashSet<u64>, HashSet<u64>) {
        let starts: HashSet<u64> = pieces
            .iter()
            .map(|p| p.start)
            .chain(self.media.iter().map(|m| m.1))
            .collect();
        let ends: HashSet<u64> = pieces
            .iter()
            .map(|p| p.start.saturating_add(p.len))
            .chain(self.media.iter().map(|m| m.0))
            .collect();
        let loose_starts = starts.difference(&ends).copied().collect();
        let loose_ends = ends.difference(&starts).copied().collect();
        (loose_starts, loose_ends)
    }

    /// Chunk offsets, sample sizes and samples per chunk: the pieces of all tracks lie side by side.
    fn pieces(&mut self, traks: &[Place]) {
        let read = |m: &Self| -> Vec<Option<(Tables, Vec<u32>)>> {
            traks
                .iter()
                .map(|t| {
                    let tb = m.tables(t)?;
                    let rows = m.stsc_rows(&tb.stsc?);
                    let per = Self::per_chunk(&rows, tb.chunks)?;
                    (tb.n > 0).then_some((tb, per))
                })
                .collect()
        };
        self.samples_per_chunk(traks);
        let tables = read(self);
        if tables.iter().all(Option::is_none) {
            return;
        }
        let mut tables = tables;
        let kinds: Vec<Kind> = traks.iter().map(|t| self.codec(t)).collect();
        for _ in 0..MOST_FIXES {
            let pieces = self.layout(&tables);
            if pieces.len() < 2 || !self.afford(pieces.len() * 64) {
                return;
            }
            let (starts, ends) = self.loose(&pieces);
            if starts.is_empty() && ends.is_empty() {
                return;
            }
            if (starts.len() + ends.len()) as f64 > 2.0 * pieces.len() as f64 * (1.0 - TILED) + 8.0
            {
                return;
            }
            let row = Row::of(pieces);
            let before = self.fixes.len();
            if !self.move_a_piece(&row, &tables, &starts, &ends) {
                self.resize_a_piece(&row, &tables, &kinds, &starts, &ends);
            }
            if self.fixes.len() == before {
                return;
            }
            tables = read(self);
        }
    }

    /// The codec in the first sample description.
    fn codec(&self, t: &Place) -> Kind {
        self.find(t, &[b"mdia", b"minf", b"stbl", b"stsd"])
            .and_then(|p| self.b.get(p.body + 12..p.body + 16)?.try_into().ok())
            .unwrap_or_default()
    }

    /// Whether `start..end` lies in the media data.
    fn in_media(&self, start: u64, end: u64) -> bool {
        // In the order of the file.
        let i = self.media.partition_point(|m| m.0 <= start);
        i > 0 && end <= self.media[i - 1].1
    }

    /// A piece that touches nothing fits one gap: its offset was wrong.
    fn move_a_piece(
        &mut self,
        row: &Row,
        tables: &[Option<(Tables, Vec<u32>)>],
        starts: &HashSet<u64>,
        ends: &HashSet<u64>,
    ) -> bool {
        for (i, p) in row.pieces.iter().enumerate() {
            let free = |to: u64| self.in_media(to, to.saturating_add(p.len)) && row.free(i, to);
            // In a sound index no two pieces overlap and none lies outside the media data.
            if !starts.contains(&p.start) || free(p.start) {
                continue;
            }
            if !self.afford((starts.len() + ends.len()) * 32) {
                return false;
            }
            let end = p.end();
            // The offsets around it, in the order of the track.
            let gaps: Vec<u64> = ends
                .iter()
                .copied()
                .filter(|&g| g != end && starts.contains(&g.saturating_add(p.len)))
                .collect();
            let bits: Vec<u64> = gaps
                .iter()
                .copied()
                .filter(|&g| one_bit(g, p.start))
                .collect();
            let to = match (bits.as_slice(), gaps.as_slice()) {
                ([g], _) => *g,
                ([], [g]) if ends.contains(&end) => *g,
                _ => {
                    // The last piece of the media data, or one beside another damaged one: one side
                    // is enough when one flipped bit explains it.
                    let mut one: Vec<u64> = ends
                        .iter()
                        .copied()
                        .chain(starts.iter().filter_map(|s| s.checked_sub(p.len)))
                        .filter(|&g| g != end && one_bit(g, p.start) && free(g))
                        .collect();
                    one.sort_unstable();
                    one.dedup();
                    match one.as_slice() {
                        [g] if ends.contains(&end) => *g,
                        _ => continue,
                    }
                }
            };
            let Some((
                Tables {
                    offsets: Some((co, w)),
                    ..
                },
                _,
            )) = &tables[p.track]
            else {
                continue;
            };
            let at = co.body + 8 + p.chunk * w;
            if *w == 8 {
                self.put(at, &to.to_be_bytes(), "position");
            } else if to <= u32::MAX as u64 {
                self.put32(at, to as u32, "position");
            } else {
                continue;
            }
            return true;
        }
        false
    }

    /// A piece that starts in its place and ends in the wrong one: one of its sizes was wrong.
    fn resize_a_piece(
        &mut self,
        row: &Row,
        tables: &[Option<(Tables, Vec<u32>)>],
        kinds: &[Kind],
        starts: &HashSet<u64>,
        ends: &HashSet<u64>,
    ) -> bool {
        let rooms = row.rooms();
        for p in &row.pieces {
            if !ends.contains(&p.end()) || starts.contains(&p.start) {
                continue;
            }
            let Some((t, _)) = &tables[p.track] else {
                continue;
            };
            let Some(sizes) = t.sizes.filter(|_| t.fixed == 0) else {
                continue;
            };
            // The next piece in the file starts where this one must end.
            let m = self.media.partition_point(|m| m.1 <= p.start);
            let next = (row.next(p.start).into_iter())
                .chain(self.media.get(m).map(|m| m.1))
                .min();
            let Some(next) = next.filter(|n| starts.contains(n)) else {
                continue;
            };
            let want = next - p.start;
            let mut hits: Vec<(usize, u32)> = (p.first..p.first + p.count)
                .filter_map(|i| {
                    let is = self.size_at(t, i);
                    let to = want.checked_add(is)?.checked_sub(p.len)?;
                    (to > 0 && to <= u32::MAX as u64 && one_bit(is, to)).then_some((i, to as u32))
                })
                .collect();
            if hits.is_empty() && p.count == 1 {
                hits.push((p.first, want.min(u32::MAX as u64) as u32));
            }
            if hits.is_empty() {
                continue;
            }
            let Some(whole) = self.whole_samples(t, &kinds[p.track], p, want) else {
                return false;
            };
            if hits.len() > 1 {
                let best = hits.iter().map(|h| whole.with(h.0)).max().unwrap_or(0);
                hits.retain(|h| whole.with(h.0) == best);
                let some = t.n.clamp(1, 4096);
                let sum: u64 = (0..t.n.min(some)).map(|i| self.size_at(t, i)).sum();
                let mean = sum / some as u64;
                hits.sort_by_key(|h| (h.1 as u64).abs_diff(mean));
            }
            if let Some(&(i, to)) = hits.first() {
                // Pieces that overlap are always wrong. Room between two can be there on purpose: then only
                // the samples themselves can say that one of them is longer. But nobody leaves room that is too
                // small for a box, and only once in the file.
                let (now, then) = (whole.now(), whole.with(i));
                let small = want.saturating_sub(p.len) < 8 && rooms == 1;
                if want > p.len && (then < now || then == now && !small) {
                    continue;
                }
                self.put32(sizes.body + 12 + i * 4, to, "sample size");
                return true;
            }
        }
        false
    }

    /// Which samples of a piece look whole, now and when one of them has another size, so that the piece takes
    /// `want` bytes. `None` when that is too much work.
    fn whole_samples(&self, t: &Tables, kind: &Kind, p: &Piece, want: u64) -> Option<Whole> {
        // Some codecs take up to 64 reads for a sample.
        let each = match kind {
            b"mp4a" | b"ac-3" | b"ec-3" | b"Opus" => 256,
            _ => 1 << 14,
        };
        if !self.afford(p.count.saturating_mul(each)) {
            return None;
        }
        // The packets of a recording start with the same kind of head; they do not say where they end.
        let head = |at| self.src.read_vec(at, 1).ok().map(|b| b[0] >> 2);
        let first = if kind == b"Opus" { head(p.start) } else { None };
        let looks = |at: u64, size: u64| match first {
            Some(_) => size > 0 && head(at) == first,
            None => self.looks_whole(kind, at, size),
        };
        let other = |v: u64| v.saturating_add(want).saturating_sub(p.len);
        let mut w = Whole {
            first: p.first,
            own: vec![0],
            moved: vec![0],
            resized: Vec::new(),
        };
        let mut at = p.start;
        for k in p.first..p.first + p.count {
            let size = self.size_at(t, k);
            let add = |v: &mut Vec<usize>, x: bool| v.push(v[v.len() - 1] + x as usize);
            add(&mut w.own, looks(at, size));
            add(&mut w.moved, looks(other(at), size));
            w.resized.push(looks(at, other(size)));
            at = at.saturating_add(size);
        }
        Some(w)
    }

    /// Whether the bytes at `at` start and end as a sample of this codec does. False for a codec whose
    /// samples say nothing about their length.
    fn looks_whole(&self, kind: &Kind, at: u64, size: u64) -> bool {
        let Some(end) = at.checked_add(size).filter(|_| size >= 2) else {
            return false;
        };
        let read = |at: u64, n: usize| {
            (at.checked_add(n as u64)? <= end).then(|| self.src.read_vec(at, n).ok())?
        };
        match kind {
            b"avc1" | b"avc3" | b"hvc1" | b"hev1" => {
                let mut q = at;
                for _ in 0..64 {
                    let Some(h) = read(q, 4) else { return false };
                    let n = be32(&h, 0) as u64;
                    if n == 0 || n > end - q - 4 {
                        return false;
                    }
                    q += 4 + n;
                    if q == end {
                        return true;
                    }
                }
                false
            }
            // The end mark (ID_END), in front of the filling bits.
            b"mp4a" => read(end - 2, 2).is_some_and(|b| {
                let v = u16::from_be_bytes([b[0], b[1]]);
                v != 0 && v.trailing_zeros() < 8 && (v >> v.trailing_zeros()) & 7 == 7
            }),
            b"ac-3" | b"ec-3" => read(at, 2).is_some_and(|b| b == [0x0b, 0x77]),
            b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => {
                read(at, 8).is_some_and(|b| be32(&b, 0) as u64 == size && &b[4..8] == b"icpf")
            }
            b"av01" => {
                // Every unit but the last states its length.
                let mut q = at;
                for _ in 0..64 {
                    let Some(h) = read(q, 1) else { return false };
                    if h[0] & 0x81 != 0 {
                        return false;
                    }
                    q += 1 + (h[0] >> 2 & 1) as u64;
                    if h[0] & 2 == 0 {
                        return q <= end;
                    }
                    let mut n = 0u64;
                    for k in 0..5 {
                        let Some(b) = read(q, 1) else { return false };
                        q += 1;
                        n |= ((b[0] & 0x7f) as u64) << (7 * k);
                        if b[0] & 0x80 == 0 {
                            break;
                        }
                    }
                    if n > end - q {
                        return false;
                    }
                    q += n;
                    if q == end {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    /// Samples per chunk that do not add up to the number of samples.
    fn samples_per_chunk(&mut self, traks: &[Place]) {
        for t in traks {
            let Some(tb) = self.tables(t) else { continue };
            let Some(p) = tb.stsc.filter(|_| tb.n > 0 && tb.chunks > 0) else {
                continue;
            };
            let sum = |rows: &[(u32, u32)]| {
                Self::per_chunk(rows, tb.chunks).map(|v| v.iter().map(|&x| x as u64).sum::<u64>())
            };
            for _ in 0..3 {
                let rows = self.stsc_rows(&p);
                if sum(&rows) == Some(tb.n as u64) || rows.len() > 4096 {
                    break;
                }
                let mut hits: Vec<(usize, bool, u32)> = Vec::new();
                if !self.afford(rows.len() * 64 * (rows.len() + tb.chunks)) {
                    return;
                }
                for i in 0..rows.len() {
                    for bit in 0..32 {
                        for first in [true, false] {
                            let mut r = rows.clone();
                            let v = if first { &mut r[i].0 } else { &mut r[i].1 };
                            *v ^= 1 << bit;
                            let new = *v;
                            if sum(&r) == Some(tb.n as u64) {
                                hits.push((i, first, new));
                            }
                        }
                    }
                }
                // Several fit: the one after which the pieces lie side by side.
                if hits.len() > 1 {
                    let chunks = traks
                        .iter()
                        .filter_map(|t| self.tables(t))
                        .map(|t| t.chunks);
                    let all: usize = chunks.sum();
                    if !self.afford(hits.len().saturating_mul(all).saturating_mul(16)) {
                        return;
                    }
                    let mut best = (usize::MAX, Vec::new());
                    for &h in &hits {
                        let mut r = rows.clone();
                        if h.1 {
                            r[h.0].0 = h.2;
                        } else {
                            r[h.0].1 = h.2;
                        }
                        let cost = self.gaps_with(traks, t, &r);
                        match cost.cmp(&best.0) {
                            std::cmp::Ordering::Less => best = (cost, vec![h]),
                            std::cmp::Ordering::Equal => best.1.push(h),
                            _ => {}
                        }
                    }
                    hits = best.1;
                }
                if let [(i, first, v)] = hits.as_slice() {
                    let at = p.body + if *first { 8 } else { 12 } + i * 12;
                    self.put32(at, *v, "samples per piece");
                    break;
                }
                // Two flipped rows: mend the one that breaks the order, then look again.
                let Some((i, v)) = self.out_of_order(&rows, tb.chunks) else {
                    break;
                };
                self.put32(p.body + 8 + i * 12, v, "samples per piece");
            }
        }
    }

    /// The row of an `stsc` whose first chunk is out of order, and the one value that is in order.
    fn out_of_order(&self, rows: &[(u32, u32)], chunks: usize) -> Option<(usize, u32)> {
        let i = (0..rows.len()).find(|&i| {
            let before = i.checked_sub(1).map_or(0, |k| rows[k].0);
            let after = rows.get(i + 1).map_or(chunks as u32 + 1, |r| r.0);
            rows[i].0 <= before || rows[i].0 >= after && rows[i].0 as usize > chunks
        })?;
        let before = i.checked_sub(1).map_or(0, |k| rows[k].0);
        let after = rows.get(i + 1).map_or(chunks as u32 + 1, |r| r.0);
        let mut fit = (0..32)
            .map(|b| rows[i].0 ^ (1 << b))
            .filter(|&v| v > before && v < after);
        match (fit.next(), fit.next()) {
            (Some(v), None) => Some((i, v)),
            _ => None,
        }
    }

    /// Pieces that touch nothing when track `t` has the `stsc` rows `rows`.
    fn gaps_with(&self, traks: &[Place], t: &Place, rows: &[(u32, u32)]) -> usize {
        let tables: Vec<_> = traks
            .iter()
            .map(|q| {
                let tb = self.tables(q)?;
                let own;
                let r = if q.at == t.at {
                    rows
                } else {
                    own = self.stsc_rows(&tb.stsc?);
                    &own
                };
                let per = Self::per_chunk(r, tb.chunks)?;
                Some((tb, per))
            })
            .collect();
        let (a, b) = self.loose(&self.layout(&tables));
        a.len() + b.len()
    }

    // -----------------------------------------------------------------------------------------
    // Times
    // -----------------------------------------------------------------------------------------

    fn media_duration(&self, t: &Place) -> u64 {
        let p = self.find(t, &[b"mdia", b"mdhd"]);
        p.filter(|p| self.has_fields(p, 20, 32)).map_or(0, |p| {
            if self.version(&p) == 1 {
                be64(&self.b, p.body + 24)
            } else {
                be32(&self.b, p.body + 16) as u64
            }
        })
    }

    /// Lengths of pictures and their places in display order.
    fn times(&mut self, t: &Place) {
        for _ in 0..4 {
            if !self.time_table(t) {
                break;
            }
        }
        self.display_order(t);
    }

    /// Corrects one row of the picture lengths, one of the display offsets, or one of each: those after
    /// which the counts, the length of the track and the order of the pictures agree. True when
    /// something was corrected.
    fn time_table(&mut self, t: &Place) -> bool {
        let table = |k| self.find(t, &[b"mdia", b"minf", b"stbl", k]);
        let (Some(stts), Some(tb)) = (table(b"stts"), self.tables(t)) else {
            return false;
        };
        let ctts = table(b"ctts");
        let lengths = self.rows(&stts);
        let offsets = ctts.map(|p| self.rows(&p));
        let duration = self.media_duration(t);
        let (n, total) = sums(&lengths);
        let mut a: Vec<Change> = if tb.n == 0 {
            Vec::new()
        } else if n != tb.n as u64 {
            let mut hits = count_changes(&lengths, tb.n);
            let fits = |c: &Change| sums(&changed(&lengths, *c)).1 == duration;
            if hits.iter().any(fits) {
                hits.retain(fits);
            }
            hits
        } else if total != duration && duration > 0 {
            self.length_changes(t, &lengths, total, duration)
        } else {
            Vec::new()
        };
        let mut b: Vec<Change> = match &offsets {
            Some(o) if tb.n > 0 && sums(o).0 != tb.n as u64 => count_changes(o, tb.n),
            _ => Vec::new(),
        };
        if a.is_empty() && b.is_empty() {
            return false;
        }
        for x in [&mut a, &mut b] {
            if x.is_empty() {
                x.push(None);
            }
        }
        if a.len() * b.len() > 1 {
            // The pair after which the pictures fill the places in display order.
            let Some(offsets) = &offsets else {
                return false;
            };
            let each = tb.n.max(lengths.len()).max(offsets.len());
            let pairs = a.len().saturating_mul(b.len());
            if pairs.saturating_mul(each) > 1 << 22 || !self.afford(pairs * each * 64) {
                return false;
            }
            let mut best = (usize::MAX, Vec::new());
            for &x in &a {
                let decode = starts_of(&changed(&lengths, x), tb.n);
                for &y in &b {
                    let odd = Order::of(&decode, &changed(offsets, y), &|n| self.afford(n))
                        .map_or(usize::MAX, |o| o.odd.len());
                    match odd.cmp(&best.0) {
                        std::cmp::Ordering::Less => best = (odd, vec![(x, y)]),
                        std::cmp::Ordering::Equal => best.1.push((x, y)),
                        _ => {}
                    }
                }
            }
            let [(x, y)] = best.1.as_slice() else {
                return false;
            };
            (a, b) = (vec![*x], vec![*y]);
        }
        let before = self.fixes.len();
        for (p, c) in [(Some(stts), a[0]), (ctts, b[0])] {
            if let (Some(p), Some((i, count, v))) = (p, c) {
                let at = p.body + if count { 8 } else { 12 } + i * 8;
                self.put32(
                    at,
                    v,
                    if count {
                        "sample count"
                    } else {
                        "picture length"
                    },
                );
            }
        }
        self.fixes.len() > before
    }

    /// The changes of one picture length after which all add up to the length of the track.
    fn length_changes(
        &self,
        t: &Place,
        rows: &[(u32, u32)],
        total: u64,
        duration: u64,
    ) -> Vec<Change> {
        let mut hits: Vec<(usize, u32)> = Vec::new();
        if total == u64::MAX {
            return Vec::new();
        }
        for (i, r) in rows.iter().enumerate().filter(|(_, r)| r.0 > 0) {
            let others = total - r.0 as u64 * r.1 as u64;
            let Some(own) = duration.checked_sub(others) else {
                continue;
            };
            let v = own / r.0 as u64;
            if own % r.0 as u64 == 0 && v > 0 && v <= u32::MAX as u64 && one_bit(v, r.1 as u64) {
                hits.push((i, v as u32));
            }
        }
        // The length of the track can be the wrong one: a length that others have too decides.
        let mut used: HashMap<u32, usize> = HashMap::new();
        for r in rows {
            *used.entry(r.1).or_default() += 1;
        }
        let common = |v: u32, not: usize| {
            used.get(&v)
                .is_some_and(|&n| n > (rows[not].1 == v) as usize)
        };
        let sure = |&(i, v): &(usize, u32)| {
            if rows.len() > 1 {
                !common(rows[i].1, i) || common(v, i)
            } else {
                // One length for all: does the rest of the index agree? Some programs count the wait for the
                // first picture in display order (16 pictures at most) as part of the track: no damage.
                let more = duration.saturating_sub(total);
                let one = rows[i].1.max(1) as u64;
                let waits = more > 0 && more % one == 0 && more / one <= 16;
                !waits
                    && self.seconds_elsewhere(t).is_some_and(|s| {
                        let ts = self.clock_of(t).max(1) as f64;
                        (duration as f64 / ts - s).abs() < (total as f64 / ts - s).abs()
                    })
            }
        };
        hits.retain(sure);
        let clear = |&(i, v): &(usize, u32)| common(v, i) && !common(rows[i].1, i);
        if hits.iter().filter(|h| clear(h)).count() == 1 {
            hits.retain(clear);
        }
        hits.into_iter().map(|(i, v)| Some((i, false, v))).collect()
    }

    /// Where a track's clock is stated. A track without one is no track.
    fn clock_at(&self, t: &Place) -> usize {
        let p = self.find(t, &[b"mdia", b"mdhd"]);
        p.filter(|p| self.has_fields(p, 20, 32))
            .map_or(self.b.len(), |p| {
                p.body + if self.version(&p) == 1 { 20 } else { 12 }
            })
    }

    fn clock_of(&self, t: &Place) -> u32 {
        be32(&self.b, self.clock_at(t))
    }

    /// The movie's clock.
    fn movie_clock(&self) -> Option<u32> {
        let p = (self.places(8, self.b.len()).into_iter()).find(|p| &p.kind == b"mvhd")?;
        let at = p.body + if self.version(&p) == 1 { 20 } else { 12 };
        Some(be32(&self.b, at)).filter(|&c| c > 0 && self.has_fields(&p, 20, 32))
    }

    /// The length of the track's media in seconds, by the track's header and the movie's: what it shows, and what
    /// lies in front of that.
    fn seconds_elsewhere(&self, t: &Place) -> Option<f64> {
        let scale = self.movie_clock()? as f64;
        let (d, _) = self.shown_length(t)?;
        let (wait, skipped) = self.start(t)?;
        let skipped = skipped as f64 / self.clock_of(t).max(1) as f64;
        (d > 0).then(|| d.saturating_sub(wait) as f64 / scale + skipped)
    }

    /// How a track starts: how long it waits (in the movie's ticks), and how much of its media it leaves out (in its
    /// own). A cut without a new encoding keeps the pictures from the keyframe before it and starts behind them.
    /// `None` when it shows several parts: then its length says little about its media.
    fn start(&self, t: &Place) -> Option<(u64, u64)> {
        let Some(p) = self.find(t, &[b"edts", b"elst"]) else {
            return Some((0, 0));
        };
        let wide = self.version(&p) == 1;
        let (n, each) = (
            be32(&self.b, p.body + 4) as usize,
            if wide { 20 } else { 12 },
        );
        if n == 0 || n > 8 || p.end - p.body != 8 + n * each {
            return None;
        }
        let mut wait = 0u64;
        for i in 0..n {
            let at = p.body + 8 + i * each;
            let (length, from) = if wide {
                (be64(&self.b, at), be64(&self.b, at + 8) as i64)
            } else {
                let from = be32(&self.b, at + 4) as i32 as i64;
                (be32(&self.b, at) as u64, from)
            };
            if from >= 0 {
                // Pictures are stored in another order than they show, so the first one shows a little late. An edit
                // that starts there leaves out nothing.
                let first = self
                    .find(t, &[b"mdia", b"minf", b"stbl", b"ctts"])
                    .and_then(|p| self.rows(&p).first().map(|r| r.1 as i32))
                    .map_or(0, |v| v.max(0) as u64);
                return (i + 1 == n).then_some((wait, (from as u64).saturating_sub(first)));
            }
            wait = wait.saturating_add(length);
        }
        None
    }

    /// The duration in the track header, and where it is.
    fn shown_length(&self, t: &Place) -> Option<(u64, usize)> {
        let p = self
            .find(t, &[b"tkhd"])
            .filter(|p| self.has_fields(p, 24, 36))?;
        Some(if self.version(&p) == 1 {
            (be64(&self.b, p.body + 28), p.body + 28)
        } else {
            (be32(&self.b, p.body + 20) as u64, p.body + 20)
        })
    }

    /// The time each sample is decoded.
    fn decode_times(&self, t: &Place) -> Vec<i64> {
        let most = self.tables(t).map_or(0, |t| t.n);
        if most > MOST_SAMPLES || !self.afford(most * 64) {
            return Vec::new();
        }
        self.find(t, &[b"mdia", b"minf", b"stbl", b"stts"])
            .map_or(Vec::new(), |p| starts_of(&self.rows(&p), most))
    }

    /// A display offset that puts a picture beside the pattern while one place stays empty.
    fn display_order(&mut self, t: &Place) {
        let Some(ctts) = self.find(t, &[b"mdia", b"minf", b"stbl", b"ctts"]) else {
            return;
        };
        let decode = self.decode_times(t);
        if decode.is_empty() {
            return;
        }
        let before = (self.b.clone(), self.fixes.len());
        for _ in 0..8 {
            if !self.afford(decode.len() * 64) {
                break;
            }
            let rows = self.rows(&ctts);
            let Some(o) = Order::of(&decode, &rows, &|n| self.afford(n)) else {
                break;
            };
            if o.odd.is_empty() {
                return;
            }
            let Some((row, v)) = o.correction(&decode, &rows) else {
                break;
            };
            self.put32(ctts.body + 12 + row * 8, v, "display place");
        }
        // A correction after which the pictures still do not fill their places can be a wrong one.
        self.b = before.0;
        self.fixes.truncate(before.1);
    }

    /// Keyframe numbers go up, and each names a picture that needs no other one.
    fn keyframes(&mut self, t: &Place) {
        let Some(p) = self.find(t, &[b"mdia", b"minf", b"stbl", b"stss"]) else {
            return;
        };
        let Some(at) = self.sample_offsets(t) else {
            return;
        };
        let samples = at.len() as u32;
        let n = (be32(&self.b, p.body + 4) as usize).min((p.end - p.body).saturating_sub(8) / 4);
        let list: Vec<u32> = (0..n).map(|i| be32(&self.b, p.body + 8 + i * 4)).collect();
        // Groups are mostly of one length. Only a number that breaks the rhythm is looked up.
        let mut votes: HashMap<u32, usize> = HashMap::new();
        for w in list.windows(2) {
            *votes.entry(w[1].wrapping_sub(w[0])).or_default() += 1;
        }
        let step = votes.iter().max_by_key(|&(k, v)| (*v, *k)).map(|x| *x.0);
        let mut left = MOST_LOOKUPS;
        for i in 0..n {
            let before = i
                .checked_sub(1)
                .map_or(0, |k| be32(&self.b, p.body + 8 + k * 4).min(samples));
            let after = (list[i + 1..].iter().copied().take(64))
                .find(|&a| a <= samples && a > before)
                .unwrap_or(samples + 1);
            let is = list[i];
            let in_order = is > before && is < after;
            let in_step = |a: Option<u32>, b: Option<u32>| match (a, b) {
                (Some(a), Some(b)) => Some(b.wrapping_sub(a)) == step,
                _ => false,
            };
            let previous = i.checked_sub(1).map(|k| list[k]);
            if in_order
                && (in_step(previous, Some(is)) || in_step(Some(is), list.get(i + 1).copied()))
            {
                continue;
            }
            if left == 0 {
                return;
            }
            left -= 1;
            if in_order && self.marked_keyframe(t, &at, is) != Some(false) {
                continue;
            }
            let fit: Vec<u32> = (0..32)
                .map(|b| is ^ (1 << b))
                .filter(|&v| v > before && v < after)
                .collect();
            let marked: Vec<u32> = fit
                .iter()
                .copied()
                .filter(|&v| self.marked_keyframe(t, &at, v) == Some(true))
                .collect();
            match (marked.as_slice(), fit.as_slice()) {
                ([v], _) => self.put32(p.body + 8 + i * 4, *v, "keyframe number"),
                ([], [v]) if !in_order => self.put32(p.body + 8 + i * 4, *v, "keyframe number"),
                _ => {}
            }
        }
    }

    /// Offset and size of every sample.
    fn sample_offsets(&self, t: &Place) -> Option<Vec<(u64, u64)>> {
        let tb = self.tables(t)?;
        if tb.n > MOST_SAMPLES || !self.afford(tb.n) {
            return None;
        }
        let (co, w) = tb.offsets?;
        let per = Self::per_chunk(&self.stsc_rows(&tb.stsc?), tb.chunks)?;
        let mut out = Vec::with_capacity(tb.n);
        for (chunk, &count) in per.iter().enumerate() {
            let o = co.body + 8 + chunk * w;
            let mut at = if w == 8 {
                be64(&self.b, o)
            } else {
                be32(&self.b, o) as u64
            };
            for _ in 0..count {
                if out.len() == tb.n {
                    return Some(out);
                }
                let size = self.size_at(&tb, out.len());
                out.push((at, size));
                at = at.saturating_add(size);
            }
        }
        Some(out)
    }

    /// Whether sample `s` (from 1) holds a picture with a keyframe's mark. `None` when that cannot
    /// be read.
    fn marked_keyframe(&self, t: &Place, samples: &[(u64, u64)], s: u32) -> Option<bool> {
        let stsd = self.find(t, &[b"mdia", b"minf", b"stbl", b"stsd"])?;
        let codec: Kind = self
            .b
            .get(stsd.body + 12..stsd.body + 16)?
            .try_into()
            .ok()?;
        let hevc = match &codec {
            b"avc1" | b"avc3" => false,
            b"hvc1" | b"hev1" => true,
            _ => return None,
        };
        let &(mut at, size) = samples.get((s as usize).checked_sub(1)?)?;
        let end = at.checked_add(size)?;
        for _ in 0..16 {
            if end - at < 5 {
                return None;
            }
            let h = self.src.read_vec(at, 5).ok()?;
            let len = be32(&h, 0) as u64;
            if len == 0 || at + 4 + len > end {
                return None;
            }
            if hevc {
                let k = hevc::nal_type(h[4]);
                if hevc::is_vcl(k) {
                    return Some(hevc::is_irap(k));
                }
            } else {
                let k = avc::nal_type(h[4]);
                if avc::is_vcl(k) {
                    return Some(k == 5);
                }
            }
            at += 4 + len;
        }
        None
    }

    /// Clocks and lengths: each track is as long by its own clock as by the movie's.
    fn clocks(&mut self, traks: &[Place]) {
        let Some(mvhd) = self
            .places(8, self.b.len())
            .into_iter()
            .find(|p| &p.kind == b"mvhd")
        else {
            return;
        };
        match mvhd.end - mvhd.body {
            100 => self.put(mvhd.body, &[0], "version"),
            112 => self.put(mvhd.body, &[1], "version"),
            _ => return,
        }
        let long = self.version(&mvhd) == 1;
        self.matrix(mvhd.body + if long { 48 } else { 36 });
        let scale_at = mvhd.body + if long { 20 } else { 12 };
        let agree = |own: u64, clock: u32, shown: u64, scale: u32| {
            let (a, b) = (
                own as f64 / clock.max(1) as f64,
                shown as f64 / scale.max(1) as f64,
            );
            (a - b).abs() <= (a.max(b) * 0.01).max(0.2)
        };
        let lengths: Vec<(u64, u32, u64, usize, Place)> = traks
            .iter()
            .filter_map(|t| {
                let stts = self.find(t, &[b"mdia", b"minf", b"stbl", b"stts"])?;
                let (wait, skipped) = self.start(t)?;
                let own = sums(&self.rows(&stts)).1.saturating_sub(skipped);
                let (shown, at) = self.shown_length(t)?;
                let shown = shown.saturating_sub(wait);
                (own > 0).then_some((own, self.clock_of(t), shown, at, *t))
            })
            .collect();
        if lengths.is_empty() {
            return;
        }
        let scale = be32(&self.b, scale_at);
        let wrong = |scale: u32| {
            lengths
                .iter()
                .filter(|l| !agree(l.0, l.1, l.2, scale))
                .count()
        };
        // A part that plays faster is shorter than its pictures, and that says nothing about a clock.
        let fast = |m: &Self, t: &Place| {
            let p = m.find(t, &[b"edts", b"elst"]);
            p.is_some_and(|p| be32(&m.b, p.end - 4) != 0x0001_0000)
        };
        if traks.iter().any(|t| fast(self, t)) {
            return;
        }
        // Clocks are round numbers.
        let round = |c: u32| c % 100 == 0 || c % 512 == 0;
        // An edit can show less than there is, so a length that disagrees is no proof. One flipped bit
        // that makes it right to the last tick is.
        let exact = |own: u64, clock: u32, shown: u64, scale: u32| {
            (own as f64 / clock.max(1) as f64 * scale as f64 - shown as f64).abs() <= 1.5
        };
        // A track can show less than it holds: editors cut without a new encoding. It cannot show more.
        let more = |own: u64, clock: u32, shown: u64, scale: u32| {
            shown as f64 / scale.max(1) as f64 > own as f64 / clock.max(1) as f64
        };
        let all_exact = |s: u32| lengths.iter().all(|l| exact(l.0, l.1, l.2, s));
        if wrong(scale) == lengths.len() && lengths.len() > 1 {
            let sure = lengths.iter().all(|l| more(l.0, l.1, l.2, scale));
            let mut fit = (0..32)
                .map(|b| scale ^ (1 << b))
                .filter(|&s| s > 0 && round(s) && wrong(s) == 0)
                .filter(|&s| {
                    all_exact(s) || sure && lengths.iter().any(|l| exact(l.0, l.1, l.2, s))
                })
                .filter(|_| sure || !round(scale));
            if let (Some(s), None) = (fit.next(), fit.next()) {
                self.put32(scale_at, s, "clock");
            }
        }
        let scale = be32(&self.b, scale_at);
        // A small bit makes a clock that is not, and the lengths differ a little.
        for &(own, clock, shown, _, t) in &lengths {
            if round(clock) || exact(own, clock, shown, scale) {
                continue;
            }
            let mut fit = (0..32)
                .map(|b| clock ^ (1 << b))
                .filter(|&c| c > 0 && round(c) && exact(own, c, shown, scale));
            if let (Some(c), None) = (fit.next(), fit.next()) {
                let at = self.clock_at(&t);
                self.put32(at, c, "clock");
            }
        }
        for &(own, _, shown, at, t) in &lengths {
            let clock = self.clock_of(&t);
            if agree(own, clock, shown, scale) || wrong(scale) == lengths.len() {
                continue;
            }
            let wide = self
                .find(&t, &[b"tkhd"])
                .is_some_and(|p| self.version(&p) == 1);
            // The length in the track header, checked against the track's edit.
            let edit = self
                .find(&t, &[b"edts", b"elst"])
                .filter(|p| be32(&self.b, p.body + 4) == 1 && p.end - p.body == 20)
                .map(|p| be32(&self.b, p.body + 8) as u64);
            match edit.filter(|e| one_bit(*e, shown) && agree(own, clock, *e, scale)) {
                Some(e) if wide => self.put(at, &e.to_be_bytes(), "track length"),
                Some(e) => self.put32(at, e as u32, "track length"),
                None => {
                    let mut fit = (0..32)
                        .map(|b| clock ^ (1 << b))
                        .filter(|&c| c > 0 && round(c) && exact(own, c, shown, scale))
                        .filter(|_| more(own, clock, shown, scale));
                    if let (Some(c), None) = (fit.next(), fit.next()) {
                        let at = self.clock_at(&t);
                        self.put32(at, c, "clock");
                    }
                }
            }
        }
    }

    /// The one edit of a track: how long it is and how fast it plays. The track header says how long it is
    /// too, and the lengths of the pictures take a side.
    fn edit(&mut self, t: &Place) {
        let (Some((shown, _)), Some(p), Some(movie)) = (
            self.shown_length(t),
            self.find(t, &[b"edts", b"elst"]),
            self.movie_clock(),
        ) else {
            return;
        };
        let wide = self.version(&p) == 1;
        if be32(&self.b, p.body + 4) != 1 || p.end - p.body != if wide { 28 } else { 20 } {
            return;
        }
        let length = if wide {
            be64(&self.b, p.body + 8)
        } else {
            be32(&self.b, p.body + 8) as u64
        };
        let Some(stts) = self.find(t, &[b"mdia", b"minf", b"stbl", b"stts"]) else {
            return;
        };
        let rows = self.rows(&stts);
        let skipped = self.start(t).map_or(0, |s| s.1);
        let own = sums(&rows).1.saturating_sub(skipped) as f64;
        // The movie's ticks in one of the track's.
        let tick = movie as f64 / self.clock_of(t).max(1) as f64;
        // Lengths are rounded, and some writers count a part of a picture or of a sound packet.
        let longest = rows.iter().map(|r| r.1).max().unwrap_or(0);
        let slack = (longest as f64 * tick).max(2.0);
        let fits = |length: f64, speed: f64| (length * speed - own * tick).abs() <= slack;
        let speed = be32(&self.b, p.end - 4);
        // Editors play parts at 1.25, 1.5, 2, 3 ... times the speed, or hold a picture (0). No one writes
        // 1.0001 or 129.
        let usual = speed % 0x4000 == 0 && speed <= 8 << 16;
        if !usual && fits(shown as f64, 1.0) {
            self.near32(p.end - 4, 0x0001_0000, "edit speed");
        }
        let speed = be32(&self.b, p.end - 4) as f64 / 65536.0;
        if length != 0
            && one_bit(length, shown)
            && fits(shown as f64, speed)
            && !fits(length as f64, speed)
        {
            if wide {
                self.put(p.body + 8, &shown.to_be_bytes(), "edit length");
            } else {
                self.put32(p.body + 8, shown as u32, "edit length");
            }
        }
    }

    /// The edit and the rotation of a track.
    fn placement(&mut self, t: &Place) {
        self.edit(t);
        let Some(p) = self.find(t, &[b"tkhd"]) else {
            return;
        };
        if self.has_fields(&p, 84, 96) {
            self.matrix(p.end - 44);
        }
    }

    /// The matrix that turns the picture: one of the four right angles, unless a bit is wrong.
    fn matrix(&mut self, at: usize) {
        const ONE: u32 = 0x0001_0000;
        const BACK: u32 = 0xffff_0000;
        const W: u32 = 0x4000_0000;
        let turns = [
            [ONE, 0, 0, 0, ONE, 0, 0, 0, W],
            [0, ONE, 0, BACK, 0, 0, 0, 0, W],
            [BACK, 0, 0, 0, BACK, 0, 0, 0, W],
            [0, BACK, 0, ONE, 0, 0, 0, 0, W],
        ];
        for m in &turns {
            let mut off = (m.iter().enumerate())
                .map(|(i, &v)| (i, be32(&self.b, at + i * 4), v))
                .filter(|(_, is, v)| is != v);
            let (Some((i, is, v)), None) = (off.next(), off.next()) else {
                continue;
            };
            // A picture may be moved (6 and 7) and made larger or smaller in one direction. A factor is rarely
            // above 4 and never a little off 1.
            let usual = match i {
                6 | 7 => true,
                0 | 1 | 3 | 4 if v != 0 => {
                    let size = (is as i32).unsigned_abs();
                    size % 0x1000 == 0 && (1..=4 << 16).contains(&size)
                }
                8 => is == 0,
                _ => false,
            };
            if !usual && one_bit(is as u64, v as u64) {
                self.put32(at + i * 4, v, "rotation");
            }
            return;
        }
    }

    /// Whether the corrected index still contradicts itself about how long pictures last and when they
    /// show.
    fn times_contradict(&self, t: &Place) -> bool {
        let Some(tb) = self.tables(t).filter(|t| t.n > 0) else {
            return false;
        };
        let table = |k| self.find(t, &[b"mdia", b"minf", b"stbl", k]);
        let lengths = table(b"stts").map(|p| self.rows(&p)).unwrap_or_default();
        let (n, total) = sums(&lengths);
        let duration = self.media_duration(t);
        if n != tb.n as u64 || total.abs_diff(duration) > total / n.max(1) {
            return true;
        }
        // An edit can leave out a part. It cannot show more than there is.
        let own = total as f64 / self.clock_of(t).max(1) as f64;
        if self
            .seconds_elsewhere(t)
            .is_some_and(|shown| shown > own * 1.01 + 0.2 || own > shown * 2.0 + 0.2)
        {
            return true;
        }
        let Some(offsets) = table(b"ctts").map(|p| self.rows(&p)) else {
            return false;
        };
        if tb.n > MOST_SAMPLES || !self.afford(tb.n * 64) {
            return false;
        }
        sums(&offsets).0 != tb.n as u64
            || Order::of(&starts_of(&lengths, tb.n), &offsets, &|n| self.afford(n))
                .is_some_and(|o| !o.odd.is_empty() && o.odd.len() <= o.few())
    }

    /// Whether the corrected index still contradicts itself about where the samples are: pieces
    /// overlap or lie outside the media data, or a few of many do not touch their neighbours.
    fn places_contradict(&self, traks: &[Place]) -> bool {
        let mut tables = Vec::new();
        for t in traks {
            let Some(tb) = self.tables(t).filter(|t| t.n > 0) else {
                tables.push(None);
                continue;
            };
            let per = (tb.stsc).and_then(|p| Self::per_chunk(&self.stsc_rows(&p), tb.chunks));
            match per {
                Some(v) if v.iter().map(|&x| x as u64).sum::<u64>() == tb.n as u64 => {
                    tables.push(Some((tb, v)));
                }
                _ => return true,
            }
        }
        let pieces = self.layout(&tables);
        if !self.afford(pieces.len() * 64) {
            return false;
        }
        let (starts, ends) = self.loose(&pieces);
        let row = Row::of(pieces);
        let pieces = &row.pieces;
        pieces.windows(2).any(|w| w[0].end() > w[1].start)
            || !pieces.iter().all(|p| self.in_media(p.start, p.end()))
            || pieces.len() >= 20 && (1..=4).contains(&(starts.len() + ends.len()))
    }
}

#[cfg(test)]
mod tests;
