//! One index for a fragmented MP4.
//!
//! A fragmented file describes its samples piece by piece, in the `moof` in front of each
//! stretch of data. [`flatten`] gathers those tables into the sample tables of an ordinary
//! `moov`, with every offset still pointing at the same bytes of the same file. The checks and
//! the remux that read an ordinary index then work on a fragmented file too: a damaged stretch
//! in the middle is found, and left out.

use std::collections::{HashMap, HashSet};

use crate::read_at::ReadAt;

use super::atom::{Atom, TopBox, scan_top_level};
use super::fragment;
use super::remux;
use super::tables::{self, MAX_EXPANDED_SAMPLES, TimedHeader};

/// Largest `moof` read.
const MAX_MOOF: u64 = 64 << 20;
/// `tfhd` flag: the box holds default sample flags.
const DEFAULT_FLAGS: u32 = 0x20;
/// Sample flag: not a keyframe.
const NON_SYNC: u32 = 0x1_0000;
/// Tracks may start this far apart (seconds) and still be called in step.
const START_SLACK: f64 = 0.01;

#[derive(Default)]
struct Samples {
    durations: Vec<u32>,
    sizes: Vec<u32>,
    composition: Vec<i32>,
    /// 1-based numbers of the keyframes.
    sync: Vec<u32>,
    /// Offset and sample count of each run.
    chunks: Vec<(u64, u32)>,
    /// Decode time after the last sample, and of the first one.
    time: u64,
    start: Option<u64>,
    /// Pauses between two fragments, in ticks.
    gaps: Vec<(u64, u64)>,
}

/// Bytes read at a time while looking for the next fragment, and how far past damage to look.
const WINDOW: usize = 4 << 20;
const MAX_SEARCH: u64 = 4 << 30;
/// Holes stepped over, at most.
const MAX_HOLES: usize = 256;
/// Bytes of fragment headers read again to find a flipped bit, for a whole file.
const MOST_WORK: u64 = 1 << 28;
/// A longer pause between two fragments is a lost one, in seconds.
const MIN_LOST: f64 = 0.05;

/// The top-level boxes of a fragmented file, also behind damage ([`chain`]).
pub fn all_boxes<R: ReadAt + ?Sized>(src: &R) -> std::io::Result<Vec<TopBox>> {
    chain(src).map(|c| c.0)
}

/// The top-level boxes of a fragmented file, and how often their chain breaks: it then goes on at the next
/// `moof`. That one can lie inside the last box too, when the length of that box is wrong.
pub fn chain<R: ReadAt + ?Sized>(src: &R) -> std::io::Result<(Vec<TopBox>, u64)> {
    let mut boxes = scan_top_level(src)?;
    let mut breaks = 0;
    let len = src.size();
    for _ in 0..MAX_HOLES {
        // The last box a writer of fragments knows; what follows is not a box.
        while boxes.last().is_some_and(|b| {
            !matches!(
                &b.kind.0,
                b"ftyp"
                    | b"styp"
                    | b"moov"
                    | b"moof"
                    | b"mdat"
                    | b"sidx"
                    | b"mfra"
                    | b"free"
                    | b"skip"
                    | b"emsg"
                    | b"prft"
                    | b"uuid"
                    | b"wide"
            )
        }) {
            boxes.pop();
        }
        let end = |b: &TopBox| b.offset.saturating_add(b.size.max(8));
        let to = boxes.last().map_or(0, end);
        // Too little is left for another box.
        if to <= len && to.saturating_add(16) > len {
            break;
        }
        let from = boxes.last().map_or(0, |b| b.offset + 8);
        let Some(at) = next_moof(src, from, len)? else {
            break;
        };
        breaks += 1;
        if let Some(b) = boxes.last_mut().filter(|b| end(b) > at) {
            b.size = at - b.offset;
        }
        // `scan_top_level` of the rest, moved to its place.
        let rest = scan_top_level(&Tail { src, from: at })?;
        boxes.extend(rest.into_iter().map(|b| TopBox {
            offset: b.offset + at,
            ..b
        }));
    }
    Ok((boxes, breaks))
}

/// The part of a file from `from` on.
struct Tail<'a, R: ?Sized> {
    src: &'a R,
    from: u64,
}

impl<R: ReadAt + ?Sized> ReadAt for Tail<'_, R> {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        self.src.read_at(buf, self.from.saturating_add(offset))
    }

    fn size(&self) -> u64 {
        self.src.size().saturating_sub(self.from)
    }
}

/// Where the next `moof` starts: its size, its name and the `mfhd` it begins with.
fn next_moof<R: ReadAt + ?Sized>(src: &R, from: u64, len: u64) -> std::io::Result<Option<u64>> {
    let mut at = from;
    while at + 16 <= len && at - from < MAX_SEARCH {
        let n = (len - at).min(WINDOW as u64) as usize;
        let b = src.read_vec(at, n)?;
        let hit = b.windows(16).position(|w| {
            &w[4..8] == b"moof"
                && &w[12..16] == b"mfhd"
                && w[8..12] == [0, 0, 0, 16]
                && (24..=MAX_MOOF as u32).contains(&u32::from_be_bytes([w[0], w[1], w[2], w[3]]))
        });
        if let Some(i) = hit {
            return Ok(Some(at + i as u64));
        }
        if at + n as u64 >= len {
            break;
        }
        at += (n - 15) as u64;
    }
    Ok(None)
}

/// A fragmented file's index as an ordinary one.
pub struct Flat {
    pub moov: Atom,
    /// Stretches of video no fragment covers, `(from, to)` in seconds: fragments whose header is
    /// gone. The frame before one lasts until the next.
    pub lost: Vec<(f64, f64)>,
    /// Fragment headers with a flipped bit that was corrected.
    pub mended: u64,
}

/// The `moov` of a fragmented file with the samples of all its fragments. `boxes` are the
/// file's top-level boxes. `Err` when the index lists samples of its own beside the fragments,
/// or when the tracks do not start together.
pub fn flatten<R: ReadAt + ?Sized>(src: &R, moov: &Atom, boxes: &[TopBox]) -> Result<Flat, String> {
    let mut found: HashMap<u32, Samples> = HashMap::new();
    let defaults = fragment::trex_defaults(moov);
    let flags = trex_flags(moov);
    let mut total = 0u64;
    let moofs: Vec<(usize, &TopBox)> = (boxes.iter().enumerate())
        .filter(|(_, b)| b.kind.0 == *b"moof" && b.size <= MAX_MOOF && b.size >= b.header_len)
        .collect();
    let mut read = Vec::new();
    let mut work = MOST_WORK;
    let mut mended = 0;
    for (n, &(i, b)) in moofs.iter().enumerate() {
        let Ok(mut bytes) = src.read_vec(b.offset + b.header_len, (b.size - b.header_len) as usize)
        else {
            continue; // cut inside this header
        };
        let mut fragments = fragment::parse_moof(&bytes, &defaults);
        // A wrong length can also hide a track without an error.
        let media = (boxes.get(i + 1))
            .filter(|m| m.kind.0 == *b"mdat")
            .map(|m| m.size.saturating_sub(m.header_len));
        if let Some(m) = media.filter(|&m| fragments.as_ref().map_or(true, |f| bytes_in(f) != m)) {
            if let Some((f, b)) = mend_header(&bytes, &defaults, m, &mut work) {
                mended += 1;
                (fragments, bytes) = (Ok(f), b);
            }
        }
        let fragments = match fragments {
            Ok(f) => f,
            // The times of its neighbours show what is missing. Nothing does for the first and the last one.
            Err(_) if n > 0 && n + 1 < moofs.len() => continue,
            Err(e) => return Err(e),
        };
        total += (fragments.iter().flat_map(|f| &f.runs))
            .map(|r| r.samples.len() as u64)
            .sum::<u64>();
        if total > MAX_EXPANDED_SAMPLES {
            return Err("the fragments list implausibly many samples".into());
        }
        read.push((i, b, fragments, tfhd_flags(&bytes)));
    }
    let wrong = wrong_times(read.iter().map(|r| &r.2[..]));
    for (n, (i, b, fragments, run_flags)) in read.iter().enumerate() {
        let mut next = boxes
            .get(i + 1)
            .filter(|m| m.kind.0 == *b"mdat")
            .map_or(b.offset + b.size + 8, |m| m.offset + m.header_len);
        for (k, tf) in fragments.iter().enumerate() {
            let t = found.entry(tf.track_id).or_default();
            let time = tf.decode_time.filter(|_| !wrong.contains(&(n, k)));
            if let Some(at) = time {
                let start = *t.start.get_or_insert(at.saturating_sub(t.time));
                // A pause between two fragments: the last sample lasts until the next one.
                let gap = at.saturating_sub(start).saturating_sub(t.time);
                if gap > 0 && !t.durations.is_empty() {
                    t.gaps.push((t.time, t.time + gap));
                }
                if let Some(d) = t.durations.last_mut().filter(|_| gap > 0) {
                    let longer = (*d as u64 + gap).min(u32::MAX as u64) as u32;
                    t.time += (longer - *d) as u64;
                    *d = longer;
                }
            }
            let default = run_flags
                .get(k)
                .copied()
                .flatten()
                .or_else(|| flags.get(&tf.track_id).copied())
                .unwrap_or(0);
            let base = tf.base_offset.unwrap_or(b.offset);
            let mut pos = next;
            for run in &tf.runs {
                if let Some(o) = run.data_offset {
                    pos = base.saturating_add_signed(o as i64);
                }
                if run.samples.is_empty() {
                    continue;
                }
                t.chunks.push((pos, run.samples.len() as u32));
                for (j, s) in run.samples.iter().enumerate() {
                    let f = match run.first_flags {
                        Some(f) if j == 0 => f,
                        _ => s.flags.unwrap_or(default),
                    };
                    t.durations.push(s.duration);
                    t.time += s.duration as u64;
                    t.sizes.push(s.size);
                    t.composition.push(s.cto.unwrap_or(0) as i32);
                    if f & NON_SYNC == 0 {
                        t.sync.push(t.sizes.len() as u32);
                    }
                    pos = pos.saturating_add(s.size as u64);
                }
            }
            next = pos;
        }
    }
    let movie_ts = moov
        .child(b"mvhd")
        .and_then(Atom::payload)
        .ok_or("no mvhd")
        .and_then(|p| TimedHeader::parse(p, 4).map_err(|_| "bad mvhd"))?
        .timescale()
        .max(1);
    let mut starts: Vec<f64> = Vec::new();
    let mut lost = Vec::new();
    let mut out = Vec::new();
    for child in moov.children() {
        match &child.kind.0 {
            b"mvex" => {}
            b"trak" => {
                let (id, timescale) = id_and_timescale(child)?;
                // A track without samples has nothing to play.
                let Some(t) = found.get(&id).filter(|t| !t.sizes.is_empty()) else {
                    continue;
                };
                starts.push(t.start.unwrap_or(0) as f64 / timescale as f64);
                if is_video(child) {
                    let s = |t: u64| t as f64 / timescale as f64;
                    let gaps = t.gaps.iter().map(|&(a, b)| (s(a), s(b)));
                    lost.extend(gaps.filter(|(a, b)| b - a >= MIN_LOST));
                }
                out.push(with_samples(child, t, timescale, movie_ts)?);
            }
            _ => out.push(child.clone()),
        }
    }
    let first = starts.iter().copied().fold(f64::MAX, f64::min);
    if starts.iter().any(|s| s - first > START_SLACK) {
        return Err("the tracks of the first fragment do not start together".into());
    }
    if starts.is_empty() {
        return Err("no fragment lists a sample".into());
    }
    Ok(Flat {
        moov: Atom::container(b"moov", out),
        lost,
        mended,
    })
}

/// Bytes of all samples of a fragment.
fn bytes_in(fragments: &[fragment::TrackFragment]) -> u64 {
    (fragments.iter().flat_map(|f| &f.runs))
        .flat_map(|r| &r.samples)
        .map(|s| s.size as u64)
        .sum()
}

/// The header of a fragment that cannot be read, with the one flipped bit corrected after which its samples
/// fill the `media` bytes behind it exactly. `work`: bytes that may still be read for this.
fn mend_header(
    bytes: &[u8],
    defaults: &fragment::TrackDefaults,
    media: u64,
    work: &mut u64,
) -> Option<(Vec<fragment::TrackFragment>, Vec<u8>)> {
    // The head of each box: its length, its name, its flags, and a count.
    let mut places = vec![false; bytes.len()];
    for (i, w) in bytes.windows(4).enumerate() {
        // The name can be what is wrong.
        let w = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
        let names = [b"mfhd", b"traf", b"tfhd", b"tfdt", b"trun"];
        if (names.iter()).any(|n| (u32::from_be_bytes(**n) ^ w).count_ones() <= 1) {
            let to = (i + 12).min(bytes.len());
            places[i.saturating_sub(4)..to].fill(true);
        }
    }
    let mut found = None;
    let mut b = bytes.to_vec();
    for i in (0..b.len()).filter(|&i| places[i]) {
        *work = work.checked_sub(8 * bytes.len() as u64)?;
        for bit in 0..8 {
            b[i] ^= 1 << bit;
            if let Ok(f) = fragment::parse_moof(&b, defaults) {
                if bytes_in(&f) == media {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((f, b.clone()));
                }
            }
            b[i] ^= 1 << bit;
        }
    }
    found
}

/// The start times (`tfdt`) that cannot be right, by number of the fragment and of the track in it: later than
/// the next one, or, in the last fragment, one flipped bit away from the end of the recording so far and
/// further from it than all of it is long.
fn wrong_times<'a>(
    fragments: impl Iterator<Item = &'a [fragment::TrackFragment]>,
) -> HashSet<(usize, usize)> {
    /// Where it stands, its time, and how long it lasts.
    type Times = Vec<((usize, usize), u64, u64)>;
    let mut tracks: HashMap<u32, Times> = HashMap::new();
    for (n, f) in fragments.enumerate() {
        for (k, tf) in f.iter().enumerate() {
            let long = (tf.runs.iter().flat_map(|r| &r.samples))
                .map(|s| s.duration as u64)
                .sum();
            if let Some(at) = tf.decode_time {
                tracks
                    .entry(tf.track_id)
                    .or_default()
                    .push(((n, k), at, long));
            }
        }
    }
    let mut out = HashSet::new();
    for t in tracks.values() {
        for (i, &(place, at, _)) in t.iter().enumerate() {
            let before = i.checked_sub(1).map(|i| t[i]);
            let wrong = match (before, t.get(i + 1)) {
                (b, Some(next)) => next.1 < at && b.is_none_or(|b| b.1 <= next.1),
                (Some((_, b, long)), None) => {
                    let end = b.saturating_add(long);
                    (at ^ end).is_power_of_two() && at.saturating_sub(end) > end - t[0].1.min(end)
                }
                (None, None) => false,
            };
            if wrong {
                out.insert(place);
            }
        }
    }
    out
}

fn is_video(trak: &Atom) -> bool {
    trak.find(&[b"mdia", b"hdlr"])
        .and_then(Atom::payload)
        .is_some_and(|p| p.get(8..12) == Some(b"vide"))
}

fn id_and_timescale(trak: &Atom) -> Result<(u32, u32), String> {
    let tkhd = trak
        .child(b"tkhd")
        .and_then(Atom::payload)
        .ok_or("no tkhd")?;
    let m = TimedHeader::parse(tkhd, 8)?.middle;
    let mdhd = trak
        .find(&[b"mdia", b"mdhd"])
        .and_then(Atom::payload)
        .ok_or("no mdhd")?;
    Ok((
        u32::from_be_bytes([m[0], m[1], m[2], m[3]]),
        TimedHeader::parse(mdhd, 4)?.timescale().max(1),
    ))
}

/// The `trak` with the sample tables of `t`.
fn with_samples(trak: &Atom, t: &Samples, timescale: u32, movie_ts: u32) -> Result<Atom, String> {
    let mut trak = trak.clone();
    if let Some(elst) = trak.find_mut(&[b"edts", b"elst"]) {
        // A writer that does not know the length yet writes 0: "to the end".
        if let Some((0, media_time)) = elst.payload().and_then(remux::single_edit) {
            let length = t.time.saturating_sub(media_time.max(0) as u64);
            *elst = tables::build_elst(
                super::writer::rescale(length, timescale, movie_ts),
                media_time,
            );
        }
    }
    let stbl = trak
        .find_mut(&[b"mdia", b"minf", b"stbl"])
        .ok_or("no stbl")?;
    let listed = stbl
        .child(b"stsz")
        .and_then(Atom::payload)
        .and_then(|p| tables::parse_stsz(p).ok())
        .is_some_and(|(_, n, _)| n > 0);
    if listed {
        return Err("the index lists samples beside the fragments".into());
    }
    let stsd = stbl.child(b"stsd").ok_or("no stsd")?.clone();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in &t.durations {
        match runs.last_mut() {
            Some((n, v)) if *v == d => *n += 1,
            _ => runs.push((1, d)),
        }
    }
    let mut boxes = vec![stsd, tables::build_stts(&runs)];
    if t.composition.iter().any(|&c| c != 0) {
        let offsets: Vec<u32> = t.composition.iter().map(|&c| c as u32).collect();
        let ctts = tables::build_ctts(&offsets);
        let mut p = ctts.payload().unwrap_or_default().to_vec();
        if t.composition.iter().any(|&c| c < 0) {
            p[0] = 1; // signed offsets
        }
        boxes.push(Atom::leaf(b"ctts", p));
    }
    if t.sync.len() < t.sizes.len() {
        boxes.push(tables::build_stss(&t.sync));
    }
    let counts: Vec<u32> = t.chunks.iter().map(|c| c.1).collect();
    let offsets: Vec<u64> = t.chunks.iter().map(|c| c.0).collect();
    boxes.push(tables::build_stsc(&counts));
    boxes.push(super::remux::sample_sizes(&t.sizes));
    boxes.push(tables::build_co64(&offsets));
    *stbl.children_mut() = boxes;
    Ok(trak)
}

/// Default sample flags of each track, from `mvex/trex`.
fn trex_flags(moov: &Atom) -> HashMap<u32, u32> {
    let Some(mvex) = moov.child(b"mvex") else {
        return HashMap::new();
    };
    mvex.children()
        .iter()
        .filter(|a| a.kind.0 == *b"trex")
        .filter_map(|a| {
            let p = a.payload()?;
            Some((be32(p, 4)?, be32(p, 20)?))
        })
        .collect()
}

/// The default sample flags each `traf` of a `moof` gives in its `tfhd`.
fn tfhd_flags(moof: &[u8]) -> Vec<Option<u32>> {
    let mut out = Vec::new();
    for (kind, traf) in children(moof) {
        if kind != b"traf" {
            continue;
        }
        out.push(
            children(traf)
                .into_iter()
                .find(|(k, _)| *k == b"tfhd")
                .and_then(|(_, p)| {
                    let flags = be32(p, 0)? & 0xff_ffff;
                    if flags & DEFAULT_FLAGS == 0 {
                        return None;
                    }
                    // Base offset (8), description index, duration and size (4 each) come first.
                    let before = [(1, 8), (2, 4), (8, 4), (16, 4)]
                        .iter()
                        .filter(|(bit, _)| flags & bit != 0)
                        .map(|(_, n)| n)
                        .sum::<usize>();
                    be32(p, 8 + before)
                }),
        );
    }
    out
}

fn children(p: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(size) = be32(p, at).map(|s| s as usize) {
        let Some(body) = p.get(at + 8..at.saturating_add(size)).filter(|_| size >= 8) else {
            break;
        };
        out.push((&p[at + 4..at + 8], body));
        at += size;
    }
    out
}

fn be32(p: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(p.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::super::bytes::PutBe;
    use super::*;

    fn boxed(kind: &[u8; 4], p: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        o.put_u32(p.len() as u32 + 8);
        o.extend_from_slice(kind);
        o.extend_from_slice(p);
        o
    }

    #[test]
    fn default_flags_are_read_behind_the_fields_before_them() {
        // Flags 0x38: duration, size, sample flags.
        let mut tfhd = Vec::new();
        for v in [0x38u32, 1, 512, 9, NON_SYNC] {
            tfhd.put_u32(v);
        }
        let mut plain = Vec::new();
        plain.put_u32(0);
        plain.put_u32(2);
        let moof = [
            boxed(b"traf", &boxed(b"tfhd", &tfhd)),
            boxed(b"traf", &boxed(b"tfhd", &plain)),
        ]
        .concat();
        assert_eq!(tfhd_flags(&moof), [Some(NON_SYNC), None]);
    }

    #[test]
    fn hostile_sizes_end_the_walk() {
        assert!(children(&[0, 0, 0, 2, b'a', b'b', b'c', b'd']).is_empty());
        assert!(children(&[0xff, 0xff, 0xff, 0xff, b'a', b'b', b'c', b'd']).is_empty());
    }
}
