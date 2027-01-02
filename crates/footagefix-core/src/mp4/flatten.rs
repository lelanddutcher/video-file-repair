//! One index for a fragmented MP4.
//!
//! A fragmented file describes its samples piece by piece, in the `moof` in front of each
//! stretch of data. [`flatten`] gathers those tables into the sample tables of an ordinary
//! `moov`, with every offset still pointing at the same bytes of the same file. The checks and
//! the remux that read an ordinary index then work on a fragmented file too: a damaged stretch
//! in the middle is found, and left out.

use std::collections::HashMap;

use crate::fourcc::FourCC;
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

/// The samples of one track, from all fragments.
#[derive(Default)]
pub(crate) struct Samples {
    pub durations: Vec<u32>,
    pub sizes: Vec<u32>,
    pub composition: Vec<i32>,
    /// 1-based numbers of the keyframes.
    sync: Vec<u32>,
    /// Offset and sample count of each run.
    chunks: Vec<(u64, u32)>,
    /// Decode time after the last sample, and of the first one.
    pub time: u64,
    start: Option<u64>,
    /// Pauses between two fragments, in ticks.
    gaps: Vec<(u64, u64)>,
}

impl Samples {
    /// Offset and size of every sample.
    pub fn places(&self) -> Vec<(u64, u32)> {
        let mut sizes = self.sizes.iter();
        let mut out = Vec::with_capacity(self.sizes.len());
        for &(from, n) in &self.chunks {
            let mut at = from;
            for &s in sizes.by_ref().take(n as usize) {
                out.push((at, s));
                at = at.saturating_add(s as u64);
            }
        }
        out
    }
}

/// Bytes read at a time while looking for the next fragment, and how far past damage to look.
const WINDOW: usize = 4 << 20;
const MAX_SEARCH: u64 = 4 << 30;
/// Most boxes listed behind a lost start or damage: days of fragments.
const MAX_BOXES: usize = 2_000_000;
/// Holes stepped over, at most.
const MAX_HOLES: usize = 256;
/// A longer pause between two fragments is a lost one, in seconds.
const MIN_LOST: f64 = 0.05;

/// The top-level boxes of a fragmented file, also behind damage: when the chain of boxes breaks,
/// it goes on at the next `moof`.
pub fn all_boxes<R: ReadAt + ?Sized>(src: &R) -> std::io::Result<Vec<TopBox>> {
    go_on(src, scan_top_level(src)?)
}

/// [`all_boxes`] from the box at `at` on: what is before it is lost.
pub fn all_boxes_from<R: ReadAt + ?Sized>(src: &R, at: u64) -> std::io::Result<Vec<TopBox>> {
    go_on(src, chain(src, at, MAX_BOXES)?)
}

/// The boxes in a row from `at` on, `most` at most. Else as [`scan_top_level`] reads them.
pub(crate) fn chain<R: ReadAt + ?Sized>(
    src: &R,
    mut at: u64,
    most: usize,
) -> std::io::Result<Vec<TopBox>> {
    let len = src.size();
    let mut out = Vec::new();
    while out.len() < most && at.saturating_add(8) <= len {
        let h = src.read_vec(at, (len - at).min(16) as usize)?;
        let kind = FourCC::from_slice(&h[4..8]);
        let (size, header_len) = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            0 => (len - at, 8),
            1 => match h.get(8..16) {
                Some(n) => (u64::from_be_bytes(n.try_into().expect("eight bytes")), 16),
                None => break,
            },
            n => (n as u64, 8),
        };
        if size < header_len || !kind.is_printable() {
            break;
        }
        out.push(TopBox {
            kind,
            offset: at,
            header_len,
            size,
        });
        at = at.saturating_add(size);
    }
    Ok(out)
}

/// Whether writers of fragments put such a box at the top level.
pub(crate) fn is_fragment_box(kind: &FourCC) -> bool {
    matches!(
        &kind.0,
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
}

fn go_on<R: ReadAt + ?Sized>(src: &R, mut boxes: Vec<TopBox>) -> std::io::Result<Vec<TopBox>> {
    let len = src.size();
    for _ in 0..MAX_HOLES {
        // The last box a writer of fragments knows; what follows is not a box.
        while boxes.last().is_some_and(|b| !is_fragment_box(&b.kind)) {
            boxes.pop();
        }
        let from = boxes
            .last()
            .map_or(0, |b| b.offset.saturating_add(b.size.max(8)));
        if from.saturating_add(16) > len {
            break;
        }
        let Some(at) = next_moof(src, from, len)? else {
            break;
        };
        boxes.extend(chain(src, at, MAX_BOXES.saturating_sub(boxes.len()))?);
        if boxes.len() >= MAX_BOXES {
            break;
        }
    }
    Ok(boxes)
}

/// Where the next `moof` starts: its size, its name and the `mfhd` it begins with.
pub(crate) fn next_moof<R: ReadAt + ?Sized>(
    src: &R,
    from: u64,
    len: u64,
) -> std::io::Result<Option<u64>> {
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
    /// When the first sample of each track is decoded: (track id, seconds).
    pub starts: Vec<(u32, f64)>,
}

/// The `moov` of a fragmented file with the samples of all its fragments. `boxes` are the
/// file's top-level boxes. `Err` when the index lists samples of its own beside the fragments,
/// or when the tracks do not start together.
pub fn flatten<R: ReadAt + ?Sized>(src: &R, moov: &Atom, boxes: &[TopBox]) -> Result<Flat, String> {
    let flat = flatten_apart(src, moov, boxes)?;
    let first = flat.starts.iter().map(|s| s.1).fold(f64::MAX, f64::min);
    if flat.starts.iter().any(|s| s.1 - first > START_SLACK) {
        return Err("the tracks of the first fragment do not start together".into());
    }
    Ok(flat)
}

/// The samples the fragments list, by track id. `moov` gives the defaults, when there is one.
pub(crate) fn listed<R: ReadAt + ?Sized>(
    src: &R,
    moov: Option<&Atom>,
    boxes: &[TopBox],
) -> Result<HashMap<u32, Samples>, String> {
    let mut found: HashMap<u32, Samples> = HashMap::new();
    let defaults = moov.map(fragment::trex_defaults).unwrap_or_default();
    let flags = moov.map(trex_flags).unwrap_or_default();
    let mut total = 0u64;
    for (i, b) in boxes.iter().enumerate() {
        if b.kind.0 != *b"moof" || b.size > MAX_MOOF || b.size < b.header_len {
            continue;
        }
        let Ok(bytes) = src.read_vec(b.offset + b.header_len, (b.size - b.header_len) as usize)
        else {
            continue; // cut inside this header
        };
        let fragments = fragment::parse_moof(&bytes, &defaults)?;
        let run_flags = tfhd_flags(&bytes);
        let mut next = boxes
            .get(i + 1)
            .filter(|m| m.kind.0 == *b"mdat")
            .map_or(b.offset + b.size + 8, |m| m.offset + m.header_len);
        for (k, tf) in fragments.iter().enumerate() {
            let t = found.entry(tf.track_id).or_default();
            if let Some(at) = tf.decode_time {
                let start = *t.start.get_or_insert(at);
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
                total += run.samples.len() as u64;
                if total > MAX_EXPANDED_SAMPLES {
                    return Err("the fragments list implausibly many samples".into());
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
    Ok(found)
}

/// [`flatten`] for tracks that need not start together: [`Flat::starts`] says when each does.
pub(crate) fn flatten_apart<R: ReadAt + ?Sized>(
    src: &R,
    moov: &Atom,
    boxes: &[TopBox],
) -> Result<Flat, String> {
    let found = listed(src, Some(moov), boxes)?;
    let movie_ts = moov
        .child(b"mvhd")
        .and_then(Atom::payload)
        .ok_or("no mvhd")
        .and_then(|p| TimedHeader::parse(p, 4).map_err(|_| "bad mvhd"))?
        .timescale()
        .max(1);
    let mut starts: Vec<(u32, f64)> = Vec::new();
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
                starts.push((id, t.start.unwrap_or(0) as f64 / timescale as f64));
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
    if starts.is_empty() {
        return Err("no fragment lists a sample".into());
    }
    Ok(Flat {
        moov: Atom::container(b"moov", out),
        lost,
        starts,
    })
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
            // With B-frames the last picture is shown later than it is decoded, by as much as the first.
            let late = t.composition.first().map_or(0, |&c| c.max(0) as u64);
            let length = (t.time + late).saturating_sub(media_time.max(0) as u64);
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
