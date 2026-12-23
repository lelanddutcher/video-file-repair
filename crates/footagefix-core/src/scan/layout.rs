//! Learning how a device lays out its `mdat` from a healthy file of the same device and mode.
//!
//! A camera interleaves its tracks in a fixed rhythm: for example 30 video frames, then one
//! timecode chunk, then 0.5 s of audio, repeated. Many cameras also leave bytes between
//! chunks that no track uses (a vendor header, padding to a block size). The healthy file's
//! sample table shows all of it. This module turns that table into a [`LayoutModel`]: per
//! track, the usual chunk sizes and sample counts; per pair of tracks, how often one follows
//! the other and the gap between them. The scanner uses it to predict where the next chunk of
//! a broken file starts and how long it is.

use std::collections::HashMap;

use serde::Serialize;

use crate::mp4::atom::Atom;
use crate::mp4::reference::{RefTrack, Reference};
use crate::mp4::tables;
use crate::read_at::ReadAt;

/// Values kept per histogram.
const TOP: usize = 32;
/// Samples expanded per track at most (larger tracks are summarized from chunks only).
const MAX_SAMPLES: u64 = 20_000_000;

/// What the scanner knows about one track's layout.
#[derive(Clone, Debug, Default, Serialize)]
pub struct TrackLayout {
    /// Contiguous runs of this track's samples in the reference.
    pub runs: u64,
    pub samples: u64,
    /// Size of every sample, or 0 when sizes vary.
    pub fixed_sample_size: u32,
    pub min_sample: u32,
    pub max_sample: u32,
    pub mean_sample: f64,
    /// Most common run sizes in bytes, with how often each occurs (most common first).
    pub run_bytes: Vec<(u64, u32)>,
    /// Most common samples per run.
    pub run_samples: Vec<(u32, u32)>,
    /// Greatest common divisor of all run sizes (for PCM: the packet size of the writer).
    pub byte_gcd: u64,
    /// AAC: the reference's frames start with data stream elements (`None`: not read).
    pub aac_lead_in: Option<bool>,
    /// Opus and APAC: the first two bytes of the reference's chunks that occur in at least
    /// one chunk in ten (empty: not read).
    pub chunk_lead: Vec<[u8; 2]>,
    /// Opus: the first byte (TOC) of every reference packet read (empty: not read).
    pub sample_lead: Vec<u8>,
}

/// How often track `to` follows track `from`, and the bytes between them.
#[derive(Clone, Debug, Serialize)]
pub struct Transition {
    pub from: usize,
    pub to: usize,
    pub count: u32,
    /// Most common gaps in bytes (most common first).
    pub gaps: Vec<(u64, u32)>,
    pub gap_min: u64,
    pub gap_max: u64,
}

/// The layout of a reference `mdat`, indexed like [`super::templates_from_reference`].
#[derive(Clone, Debug, Default, Serialize)]
pub struct LayoutModel {
    pub tracks: Vec<TrackLayout>,
    pub transitions: Vec<Transition>,
    /// Whether the reference marks HEVC CRA pictures as sync samples (`None`: not known).
    pub cra_is_sync: Option<bool>,
    /// The track of the first chunk and its distance from the start of the `mdat` payload
    /// (`None` when the payload start is not known).
    pub first: Option<(usize, u64)>,
}

impl LayoutModel {
    /// Transitions out of `from` (or out of "start of data" for `None`), most common first.
    pub fn after(&self, from: Option<usize>) -> Vec<&Transition> {
        let mut v: Vec<&Transition> = match from {
            Some(f) => self.transitions.iter().filter(|t| t.from == f).collect(),
            None => Vec::new(),
        };
        v.sort_by(|a, b| b.count.cmp(&a.count).then(a.to.cmp(&b.to)));
        v
    }

    /// How the writer takes turns between `tracks`, when it does so in the same way nearly every time.
    pub fn turns(&self, tracks: &[usize]) -> Option<Turns> {
        /// Share of the turns that follow the order. ffmpeg now and then swaps a pair at the start.
        const STEADY: f64 = 0.9;
        if tracks.len() < 2 {
            return None;
        }
        let count = |from: &dyn Fn(usize) -> bool, to: usize| -> u32 {
            (self.transitions.iter())
                .filter(|t| t.to == to && from(t.from))
                .map(|t| t.count)
                .sum()
        };
        // The track that comes first after another kind of data, then the one that follows it.
        let outside = |f: usize| !tracks.contains(&f);
        let first = *tracks.iter().max_by_key(|&&t| count(&outside, t))?;
        let entries: u32 = tracks.iter().map(|&t| count(&outside, t)).sum();
        let mut order = vec![first];
        while order.len() < tracks.len() {
            let last = *order.last()?;
            let next = (tracks.iter())
                .filter(|t| !order.contains(t))
                .max_by_key(|&&t| count(&|f| f == last, t))?;
            order.push(*next);
        }
        // Most steps inside a stretch must go to the next one in that order.
        let (mut in_order, mut steps, mut wraps) = (0, 0, 0);
        for (i, &from) in order.iter().enumerate() {
            for &to in &order {
                let n = count(&|f| f == from, to);
                steps += n;
                if order[(i + 1) % order.len()] == to {
                    in_order += n;
                    if i + 1 == order.len() {
                        wraps += n;
                    }
                }
            }
        }
        if steps == 0 || (in_order as f64) < steps as f64 * STEADY {
            return None;
        }
        // Frames per turn, when it never changes.
        let mut sizes = tracks
            .iter()
            .flat_map(|&t| self.tracks[t].run_samples.iter().map(|r| r.0));
        let one = sizes.next()?;
        let each = sizes.all(|s| s == one).then_some(one as usize);
        if each.is_none() && wraps as f64 > steps as f64 * (1.0 - STEADY) {
            return None;
        }
        Some(Turns {
            order,
            each,
            starts_first: count(&outside, first) as f64 >= entries as f64 * STEADY,
        })
    }

    /// True when the model has nothing in it (a synthesized reference).
    pub fn is_empty(&self) -> bool {
        self.tracks.iter().all(|t| t.runs == 0)
    }
}

/// How a writer takes turns between tracks whose samples look the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Turns {
    pub order: Vec<usize>,
    /// Samples per turn, when always the same; otherwise each stretch holds one turn of each
    /// track, equally long.
    pub each: Option<usize>,
    /// Every stretch starts with the first track of `order`.
    pub starts_first: bool,
}

impl Turns {
    /// The track of sample `k` in a stretch of `n`. `next` is what [`Turns::after`] gave for the
    /// stretch before it.
    pub fn track(&self, k: usize, n: usize, next: usize) -> usize {
        let tracks = self.order.len();
        let turn = match self.each {
            Some(each) if self.starts_first => k / each,
            Some(each) => (k + next) / each,
            // The first turns are the longer ones when the stretch does not divide.
            None => {
                let (short, longer) = (n / tracks, n % tracks);
                let head = longer * (short + 1);
                if k < head {
                    k / (short + 1)
                } else {
                    longer + (k - head) / short.max(1)
                }
            }
        };
        self.order[turn % tracks]
    }

    /// Where in the round the next stretch starts, in samples.
    pub fn after(&self, n: usize, next: usize) -> usize {
        match self.each {
            Some(each) if !self.starts_first => (next + n) % (each * self.order.len()).max(1),
            _ => 0,
        }
    }
}

/// One chunk of a track: absolute offset, sample count, bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkRun {
    pub offset: u64,
    pub samples: u32,
    pub bytes: u64,
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn top<K: std::hash::Hash + Eq + Copy + Ord>(m: HashMap<K, u32>) -> Vec<(K, u32)> {
    let mut v: Vec<(K, u32)> = m.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(TOP);
    v
}

fn stbl(reference: &Reference, track: &RefTrack) -> Option<Atom> {
    reference
        .trak(track)
        .find(&[b"mdia", b"minf", b"stbl"])
        .cloned()
}

/// Sample sizes of a track: `(fixed, sizes)`.
fn sizes(stbl: &Atom) -> Result<(u32, u32, Vec<u32>), String> {
    tables::parse_stsz(
        stbl.child(b"stsz")
            .and_then(Atom::payload)
            .ok_or("no stsz")?,
    )
}

/// Contiguous runs of a track's samples in the reference: chunks, merged when one chunk ends
/// where the next begins.
pub fn track_runs(reference: &Reference, track: &RefTrack) -> Result<Vec<ChunkRun>, String> {
    let stbl = stbl(reference, track).ok_or("track has no sample table")?;
    let (fixed, count, sz) = sizes(&stbl)?;
    if fixed == 0 && sz.len() < count as usize {
        return Err("stsz lists fewer sizes than samples".into());
    }
    let stsc = tables::parse_stsc(
        stbl.child(b"stsc")
            .and_then(Atom::payload)
            .ok_or("no stsc")?,
    )?;
    let co = stbl
        .child(b"co64")
        .or_else(|| stbl.child(b"stco"))
        .ok_or("no stco/co64")?;
    let chunks = tables::parse_chunk_offsets(co)?;
    let mut out: Vec<ChunkRun> = Vec::new();
    let mut sample = 0u64;
    let mut entries = tables::ChunkEntries::new(&stsc);
    for (ci, &off) in chunks.iter().enumerate() {
        let no = ci as u32 + 1;
        let spc = entries
            .of(no)
            .map(|e| e.1)
            .ok_or("stsc does not cover the first chunk")?;
        let n = (spc as u64).min((count as u64).saturating_sub(sample)) as u32;
        if n == 0 {
            break;
        }
        let bytes = if fixed > 0 {
            fixed as u64 * n as u64
        } else {
            sz[sample as usize..(sample + n as u64) as usize]
                .iter()
                .map(|&s| s as u64)
                .sum()
        };
        sample += n as u64;
        // Offsets are 64 bits of input. Checked once here, every sum of a run below fits.
        off.checked_add(bytes)
            .ok_or("a chunk ends past the 64-bit range")?;
        match out.last_mut() {
            Some(last) if last.offset + last.bytes == off => {
                last.samples += n;
                last.bytes += bytes;
            }
            _ => out.push(ChunkRun {
                offset: off,
                samples: n,
                bytes,
            }),
        }
    }
    Ok(out)
}

/// One track's data for [`build`]: its runs and its sample sizes `(fixed, sizes)`.
struct TrackInput {
    runs: Vec<ChunkRun>,
    fixed: u32,
    sizes: Vec<u32>,
    count: u64,
}

fn build(inputs: Vec<Option<TrackInput>>) -> LayoutModel {
    let mut model = LayoutModel::default();
    let mut all: Vec<(u64, u64, usize)> = Vec::new();
    for (ti, input) in inputs.into_iter().enumerate() {
        let mut tl = TrackLayout::default();
        if let Some(inp) = input {
            tl.fixed_sample_size = inp.fixed;
            tl.samples = inp.count;
            if inp.fixed > 0 {
                tl.min_sample = inp.fixed;
                tl.max_sample = inp.fixed;
                tl.mean_sample = inp.fixed as f64;
            } else if !inp.sizes.is_empty() {
                tl.min_sample = *inp.sizes.iter().min().unwrap_or(&0);
                tl.max_sample = *inp.sizes.iter().max().unwrap_or(&0);
                tl.mean_sample =
                    inp.sizes.iter().map(|&s| s as f64).sum::<f64>() / inp.sizes.len() as f64;
            }
            let mut rb: HashMap<u64, u32> = HashMap::new();
            let mut rs: HashMap<u32, u32> = HashMap::new();
            let mut g = 0;
            for r in &inp.runs {
                *rb.entry(r.bytes).or_default() += 1;
                *rs.entry(r.samples).or_default() += 1;
                g = gcd(g, r.bytes);
                all.push((r.offset, r.offset + r.bytes, ti));
            }
            tl.runs = inp.runs.len() as u64;
            tl.run_bytes = top(rb);
            tl.run_samples = top(rs);
            tl.byte_gcd = g;
        }
        model.tracks.push(tl);
    }
    all.sort();
    type Acc = (u32, HashMap<u64, u32>, u64, u64);
    let mut trans: HashMap<(usize, usize), Acc> = HashMap::new();
    for w in all.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b.0 < a.1 {
            continue;
        }
        let gap = b.0 - a.1;
        let e = trans
            .entry((a.2, b.2))
            .or_insert((0, HashMap::new(), u64::MAX, 0));
        e.0 += 1;
        *e.1.entry(gap).or_default() += 1;
        e.2 = e.2.min(gap);
        e.3 = e.3.max(gap);
    }
    let mut tv: Vec<Transition> = trans
        .into_iter()
        .map(|((from, to), (count, gaps, lo, hi))| Transition {
            from,
            to,
            count,
            gaps: top(gaps),
            gap_min: lo,
            gap_max: hi,
        })
        .collect();
    tv.sort_by_key(|t| (t.from, t.to));
    model.transitions = tv;
    model
}

/// Learns the layout from a reference's sample tables (no media bytes are read).
pub fn learn_layout(reference: &Reference) -> LayoutModel {
    let inputs = reference
        .tracks
        .iter()
        .map(|t| {
            let runs = track_runs(reference, t).ok()?;
            let (fixed, count, sz) = sizes(&stbl(reference, t)?).ok()?;
            let sizes = if (sz.len() as u64) <= MAX_SAMPLES {
                sz
            } else {
                Vec::new()
            };
            Some(TrackInput {
                runs,
                fixed,
                sizes,
                count: count as u64,
            })
        })
        .collect();
    build(inputs)
}

/// Learns a layout from plain sample lists `(offset, size)` per track, in file order (for
/// example from a sample table read elsewhere, or from an earlier repair of the same
/// device). `payload_start`, when known, places the first chunk.
pub fn layout_from_samples(tracks: &[Vec<(u64, u32)>], payload_start: Option<u64>) -> LayoutModel {
    let inputs = tracks
        .iter()
        .map(|samples| {
            let mut runs: Vec<ChunkRun> = Vec::new();
            for &(o, s) in samples {
                match runs.last_mut() {
                    Some(r) if r.offset + r.bytes == o => {
                        r.samples += 1;
                        r.bytes += s as u64;
                    }
                    _ => runs.push(ChunkRun {
                        offset: o,
                        samples: 1,
                        bytes: s as u64,
                    }),
                }
            }
            let first = samples.first().map_or(0, |s| s.1);
            let fixed = if samples.iter().all(|s| s.1 == first) {
                first
            } else {
                0
            };
            let sizes = if fixed == 0 && samples.len() as u64 <= MAX_SAMPLES {
                samples.iter().map(|s| s.1).collect()
            } else {
                Vec::new()
            };
            Some(TrackInput {
                runs,
                fixed,
                sizes,
                count: samples.len() as u64,
            })
        })
        .collect();
    let mut model = build(inputs);
    if let Some(p) = payload_start {
        model.first = tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.first().map(|s| (s.0, i)))
            .filter(|&(o, _)| o >= p)
            .min()
            .map(|(o, i)| (i, o - p));
    }
    model
}

/// Like [`learn_layout`], and also reads a few of the reference's sync samples from `src`
/// (the reference file) to learn whether HEVC CRA pictures count as keyframes.
pub fn learn_layout_from(reference: &Reference, src: &dyn ReadAt) -> LayoutModel {
    let mut model = learn_layout(reference);
    model.cra_is_sync = cra_is_sync(reference, src);
    model.first = first_chunk(reference, src);
    for (i, t) in reference.tracks.iter().enumerate() {
        if t.codec.0 == *b"mp4a" {
            model.tracks[i].aac_lead_in = aac_lead_in(reference, t, src);
        }
        if matches!(&t.codec.0, b"apac" | b"Opus") {
            let locs = reference.sample_locations(t).unwrap_or_default();
            if let Some((chunks, samples)) = lead_bytes(&locs, src) {
                model.tracks[i].chunk_lead = chunks;
                model.tracks[i].sample_lead = samples;
            }
        }
    }
    model
}

/// Reads the first bits of a few AAC frames: does the encoder put data stream elements before
/// the first channel element?
fn aac_lead_in(reference: &Reference, t: &RefTrack, src: &dyn ReadAt) -> Option<bool> {
    let locs = reference.sample_locations(t).ok()?;
    let mut lead = 0;
    let mut n = 0;
    for &(off, size) in locs.iter().take(64) {
        if size == 0 {
            continue;
        }
        let mut b = [0u8; 1];
        src.read_exact_at(&mut b, off).ok()?;
        n += 1;
        if b[0] >> 5 == 4 {
            lead += 1;
        }
    }
    (n > 0).then_some(lead * 2 > n)
}

/// The first two bytes of a track's chunks (those in at least a tenth of the chunks read) and
/// the first byte of its samples, read from up to 256 chunks and 4096 samples. `samples` are
/// the track's `(offset, size)` in file order; a chunk starts where a sample does not follow
/// the one before it.
pub fn lead_bytes(samples: &[(u64, u32)], src: &dyn ReadAt) -> Option<(Vec<[u8; 2]>, Vec<u8>)> {
    let mut chunks: HashMap<[u8; 2], u32> = HashMap::new();
    let mut n = 0u32;
    let mut prev_end = None;
    for &(off, size) in samples {
        let starts = prev_end != Some(off);
        prev_end = Some(off + size as u64);
        if !starts || n >= 256 {
            continue;
        }
        let mut b = [0u8; 2];
        if size < 2 || src.read_exact_at(&mut b, off).is_err() {
            continue;
        }
        *chunks.entry(b).or_default() += 1;
        n += 1;
    }
    let mut lead: Vec<[u8; 2]> = top(chunks)
        .into_iter()
        .filter(|&(_, c)| c * 10 >= n)
        .map(|(k, _)| k)
        .collect();
    lead.sort();
    let mut first: Vec<u8> = Vec::new();
    for &(off, size) in samples.iter().take(4096) {
        let mut b = [0u8; 1];
        if size == 0 || src.read_exact_at(&mut b, off).is_err() {
            continue;
        }
        if !first.contains(&b[0]) {
            first.push(b[0]);
        }
    }
    first.sort();
    (n > 0).then_some((lead, first))
}

/// Track and offset (from the `mdat` payload start) of the reference's first chunk.
fn first_chunk(reference: &Reference, src: &dyn ReadAt) -> Option<(usize, u64)> {
    let boxes = crate::mp4::atom::scan_top_level(src).ok()?;
    let mdat = boxes
        .iter()
        .filter(|b| b.kind.0 == *b"mdat")
        .max_by_key(|b| b.size)?;
    let payload = mdat.offset + mdat.header_len;
    let mut best: Option<(u64, usize)> = None;
    for (i, t) in reference.tracks.iter().enumerate() {
        if let Some(r) = track_runs(reference, t).ok()?.first() {
            if r.offset >= payload && best.is_none_or(|b| r.offset < b.0) {
                best = Some((r.offset, i));
            }
        }
    }
    best.map(|(o, i)| (i, o - payload))
}

fn cra_is_sync(reference: &Reference, src: &dyn ReadAt) -> Option<bool> {
    let t = reference.video_track()?;
    if !matches!(&t.codec.0, b"hvc1" | b"hev1") {
        return None;
    }
    let cfg = &t.video.as_ref()?.config;
    let ls = (*cfg.get(21)? & 3) as u64 + 1;
    let stbl = stbl(reference, t)?;
    let stss = tables::parse_stss(stbl.child(b"stss").and_then(Atom::payload)?).ok()?;
    let locs = reference.sample_locations(t).ok()?;
    for &n in stss.iter().take(16) {
        let &(off, size) = locs.get((n as usize).checked_sub(1)?)?;
        let mut pos = off;
        let end = off + size as u64;
        while pos + ls + 1 < end {
            let mut h = [0u8; 5];
            src.read_exact_at(&mut h[..ls as usize + 1], pos).ok()?;
            let len = h[..ls as usize]
                .iter()
                .fold(0u64, |a, &b| (a << 8) | b as u64);
            let ty = (h[ls as usize] >> 1) & 0x3f;
            if ty < 32 {
                if ty == 21 {
                    return Some(true);
                }
                break;
            }
            pos += ls + len.max(1);
        }
    }
    Some(false)
}
