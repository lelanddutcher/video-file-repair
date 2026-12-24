//! Damage in the middle of a scanned recording.
//!
//! A zeroed or overwritten block takes some frames away. The frames after it are intact, but
//! many of them are drawn from a picture that is gone: a decoder shows garbage for them, or
//! reports errors. And a rebuild that puts the remaining frames one after another plays the
//! rest of the recording too early.
//!
//! [`close`] walks the found frames in decode order and
//!
//! 1. leaves out the frames a block of zeros runs through,
//! 2. leaves out the frames that need a lost picture, and no others: HEVC frames list the
//!    pictures they need (the reference picture set), H.264 reference frames are numbered
//!    (`frame_num`), so a lost one shows. The next picture that needs nothing from before the
//!    damage is kept, and the recording goes on there,
//! 3. works out how many frames are gone, so that the last good picture can stand still for
//!    that long and everything after it keeps its place in time.
//!
//! Nothing is left out unless there is a trace of damage: a frame with zeros inside, or bytes
//! between two frames that belong to no track. When the frames' own references do not add up
//! away from any damage, the settings do not describe them well enough to judge, and only the
//! simple rule is used: after a large block of zeros, go on at the next keyframe.

use std::collections::HashSet;

use super::generic::{ScanOutput, self_delimiting, zero_bytes};
use crate::Result;
use crate::codec::bits::{BitReader, unescape};
use crate::codec::{FrameAnalyzer, VideoCodec, avc, hevc};
use crate::fourcc::FourCC;
use crate::read_at::ReadAt;

/// What [`close`] left out and where time is missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Closed {
    /// Frames left out before the first one kept.
    pub lead: usize,
    /// The places where frames are missing between two kept frames.
    pub holes: Vec<Hole>,
    /// Frames left out after the last one kept.
    pub tail: usize,
}

/// One place where frames are missing.
#[derive(Clone, Debug, PartialEq)]
pub struct Hole {
    /// Kept video frames before it.
    pub before: usize,
    /// Frames missing: those left out plus an estimate of those the damage took.
    pub frames: u32,
    /// Frames that were found and left out: damaged, or drawn from a lost picture.
    pub left_out: u32,
}

/// Unclaimed bytes between two frames that count as a trace of damage. Smaller gaps are
/// padding.
const TRACE: u64 = 16;
/// Zero bytes between two frames that are damage by themselves, when they would also hold half
/// a frame.
const ZEROS: u64 = 4096;
/// The same when the frames' references cannot be judged.
const BLIND_ZEROS: u64 = 64 << 10;
/// More such places than this are a habit of the camera (padding), not damage.
const MANY: usize = 12;
/// Gaps of one size that are a habit of the camera.
const OFTEN: usize = 3;
/// Reading a stretch of unclaimed data for zeros stops after this many bytes.
const ZERO_BUDGET: u64 = 8 << 20;
/// Share of frames away from any damage whose references may fail to add up.
const UNRELIABLE: f64 = 0.02;
/// Bytes of a slice read for its header.
const SLICE_HEAD: usize = 512;

/// What one frame says about the pictures it needs.
#[derive(Clone, Debug, Default)]
struct Facts {
    /// The frame's header was read.
    known: bool,
    /// `(sequence, picture order count)`.
    order: (u32, i64),
    /// Decoding can start here whatever came before.
    fresh: bool,
    /// Later frames may refer to it.
    reference: bool,
    /// HEVC: the pictures that must still be there, as distances in picture order count.
    needs: Option<Vec<i32>>,
    /// H.264: `(frame_num, max_frame_num, field)`.
    number: Option<(u32, u32, bool)>,
    /// H.264: made of I slices only, without a mark (IDR, recovery point) that says so.
    full: bool,
    /// H.264: needs the reference frame just before it and no other.
    follows: bool,
    /// HEVC: starts a new count (IDR or BLA).
    restarts: bool,
}

/// Leaves out the video frames that are damaged or need a lost picture, and sets the time hint
/// of the others to their place in the recording, in units of `duration` ticks. Without damage
/// the scan stays as it is. `pps`: the clip's H.264 picture parameter sets.
pub fn close<R: ReadAt + Sync + ?Sized>(
    src: &R,
    scan: &mut ScanOutput,
    video: usize,
    fourcc: FourCC,
    codec: Option<&VideoCodec>,
    pps: &[Vec<u8>],
    duration: u32,
) -> Result<Closed> {
    let at: Vec<(u64, u32)> = scan
        .samples
        .iter()
        .filter(|s| s.track == video)
        .map(|s| (s.offset, s.size))
        .collect();
    if at.len() < 2 {
        return Ok(Closed::default());
    }
    let keys: Vec<bool> = scan
        .samples
        .iter()
        .filter(|s| s.track == video)
        .map(|s| s.keyframe)
        .collect();
    // Bytes of the recording per frame, sound included.
    let covered: u64 = scan.samples.iter().map(|s| s.size as u64).sum();
    let per_frame = (covered as f64 / at.len() as f64).max(1.0);
    let gaps = gaps(src, scan, &at)?;
    let bad = crate::diagnose::datacheck::damaged_frames(src, fourcc, codec, &at);
    let mut damaged = vec![false; at.len()];
    for i in bad {
        damaged[i] = true;
    }
    let mut empty = gaps
        .iter()
        .map(|g| g.zeros >= ZEROS && g.zeros as f64 >= per_frame / 2.0)
        .collect::<Vec<bool>>();
    if empty.iter().filter(|&&e| e).count() > MANY {
        empty.fill(false);
    }
    let habitual = habitual(&gaps);
    let odd = |i: usize| gaps[i].bytes >= TRACE && !habitual[i];
    if !damaged.contains(&true) && !(0..at.len()).any(odd) {
        return Ok(Closed::default());
    }
    let interval = key_interval(&keys, &gaps, &damaged);
    let facts = match codec {
        Some(c) => facts(src, c, pps, &at),
        None => Vec::new(),
    };
    let trace: Vec<bool> = (0..at.len())
        .map(|i| odd(i) || damaged[i] || (i > 0 && damaged[i - 1]))
        .collect();
    // Frames the bytes of each gap would hold, beyond what the camera always puts there (a
    // track the scan does not know).
    let habit = usual_gap(&gaps);
    let unseen: Vec<f64> = gaps
        .iter()
        .map(|g| g.bytes.saturating_sub(habit) as f64 / per_frame)
        .collect();
    // A gap that must have held a keyframe: what comes after it cannot be judged by numbers
    // that started anew inside it.
    let far: Vec<bool> = {
        let mut since = 0usize;
        (0..at.len())
            .map(|i| {
                let lost =
                    empty[i] && interval.is_some_and(|n| since as f64 + unseen[i] >= n as f64);
                since = if keys[i] { 1 } else { since + 1 };
                lost
            })
            .collect()
    };
    let keep = match codec {
        Some(VideoCodec::Hevc(_)) if reliable(&hevc_missing(&facts), &trace, &facts) => {
            hevc_keep(&facts, &damaged, &trace, &far)
        }
        Some(VideoCodec::Avc(_)) if reliable(&avc_breaks(&facts), &trace, &facts) => {
            avc_keep(&facts, &damaged, &trace, &far)
        }
        // Every ProRes frame stands alone.
        None if self_delimiting(fourcc) && fourcc.0 != *b"av01" => {
            damaged.iter().map(|&d| !d).collect()
        }
        _ => {
            let large: Vec<bool> = gaps.iter().map(|g| g.zeros >= BLIND_ZEROS).collect();
            let few = large.iter().filter(|&&l| l).count() <= MANY;
            blind_keep(&keys, &damaged, &large, few)
        }
    };
    // A stream that restarts only once (intra refresh) would lose everything after the damage.
    // Showing it with faults is better.
    let restarts = keys.iter().filter(|&&k| k).count() > 1 || facts.iter().skip(1).any(|f| f.fresh);
    let keep = if restarts {
        keep
    } else {
        damaged.iter().map(|&d| !d).collect()
    };
    if keep.iter().all(|&k| k) && !empty.contains(&true) {
        return Ok(Closed::default());
    }

    // Frames missing at each gap.
    let mut lost: Vec<u32> = (0..at.len())
        .map(|i| {
            let hit = empty[i] || !keep[i] || (i > 0 && !keep[i - 1]);
            if hit && unseen[i] >= 0.5 {
                unseen[i].round().max(1.0) as u32
            } else {
                u32::from(!keep[i] && !damaged[i] && (i == 0 || keep[i - 1]))
            }
        })
        .collect();
    if let Some(n) = interval {
        fit_interval(&mut lost, &keys, n, n - leading(&facts, &keys).min(n - 1));
    }

    let mut closed = Closed::default();
    let (mut kept, mut time, mut waiting, mut left_out) = (0usize, 0i64, 0u32, 0u32);
    let mut times: Vec<Option<i64>> = Vec::with_capacity(at.len());
    for i in 0..at.len() {
        waiting += lost[i];
        if !keep[i] {
            waiting += 1;
            left_out += 1;
            times.push(None);
            continue;
        }
        if kept == 0 {
            closed.lead = left_out as usize;
        } else if waiting > 0 {
            closed.holes.push(Hole {
                before: kept,
                frames: waiting,
                left_out,
            });
            time += waiting as i64;
        }
        (waiting, left_out) = (0, 0);
        times.push(Some(time));
        time += 1;
        kept += 1;
    }
    closed.tail = left_out as usize;
    if kept == 0 {
        // Nothing would be left: better a file with faults than none.
        return Ok(Closed::default());
    }
    let mut n = 0usize;
    scan.samples.retain_mut(|s| {
        if s.track != video {
            return true;
        }
        let t = times[n];
        n += 1;
        if let Some(t) = t {
            s.time_hint = Some(t * duration as i64);
        }
        t.is_some()
    });
    Ok(closed)
}

/// Unclaimed bytes between a video frame and the one before it.
#[derive(Clone, Copy, Debug, Default)]
struct Gap {
    bytes: u64,
    zeros: u64,
}

fn gaps<R: ReadAt + ?Sized>(src: &R, scan: &ScanOutput, at: &[(u64, u32)]) -> Result<Vec<Gap>> {
    let mut out = vec![Gap::default(); at.len()];
    for r in &scan.unassigned {
        let i = at.partition_point(|a| a.0 < r.start);
        // Before the first frame and after the last one nothing is between two frames.
        if i == 0 || i == at.len() || r.end <= r.start {
            continue;
        }
        out[i].bytes += r.end - r.start;
        if r.end - r.start >= ZEROS {
            out[i].zeros += zero_bytes(src, std::slice::from_ref(r), ZERO_BUDGET)?;
        }
    }
    Ok(out)
}

/// Gaps of one size that come back (within 5 %, at least [`OFTEN`] times): a record of the camera
/// that the scan does not know, such as the telemetry a GoPro writes once a second. Damage does
/// not take the same number of bytes again and again.
fn habitual(gaps: &[Gap]) -> Vec<bool> {
    let small = |g: &Gap| g.bytes >= TRACE && g.zeros < ZEROS;
    let mut sizes: Vec<u64> = gaps.iter().filter(|g| small(g)).map(|g| g.bytes).collect();
    sizes.sort_unstable();
    gaps.iter()
        .map(|g| {
            let near = g.bytes / 20;
            let from = sizes.partition_point(|&s| s < g.bytes - near);
            let to = sizes.partition_point(|&s| s <= g.bytes + near);
            small(g) && to - from >= OFTEN
        })
        .collect()
}

/// Unclaimed bytes that sit between frames all through the recording: the middle value, when
/// there are more such places than damage would leave.
fn usual_gap(gaps: &[Gap]) -> u64 {
    let mut b: Vec<u64> = gaps
        .iter()
        .map(|g| g.bytes)
        .filter(|&b| b >= TRACE)
        .collect();
    if b.len() <= MANY {
        return 0;
    }
    b.sort_unstable();
    b[b.len() / 2]
}

/// The distance between keyframes, when it is the same everywhere away from damage, as cameras
/// write it. An encoder that also starts a group at a scene change gives no such distance. The
/// first group can be shorter: with open groups, every later one also holds the pictures shown
/// just before its keyframe.
fn key_interval(keys: &[bool], gaps: &[Gap], damaged: &[bool]) -> Option<usize> {
    let at: Vec<usize> = (0..keys.len()).filter(|&i| keys[i]).collect();
    let clean = |a: usize, b: usize| {
        (a + 1..=b).all(|i| gaps[i].zeros < ZEROS) && !damaged[a..b].contains(&true)
    };
    let steps: Vec<usize> = at
        .windows(2)
        .skip(1)
        .filter(|w| clean(w[0], w[1]))
        .map(|w| w[1] - w[0])
        .collect();
    if steps.len() < 3 {
        return None;
    }
    let first = steps[0];
    (first > 1 && steps.iter().all(|&s| s == first)).then_some(first)
}

/// Pictures decoded after a keyframe but shown before it: the usual number.
fn leading(facts: &[Facts], keys: &[bool]) -> usize {
    let mut n: Vec<usize> = (1..facts.len())
        .filter(|&i| keys[i])
        .map(|i| {
            facts[i + 1..]
                .iter()
                .take_while(|f| f.order < facts[i].order)
                .count()
        })
        .collect();
    n.sort_unstable();
    n.get(n.len() / 2).copied().unwrap_or(0)
}

/// Makes the frames lost between two keyframes fill whole keyframe intervals: the bytes only
/// give a rough number. `first` is the length of the first group.
fn fit_interval(lost: &mut [u32], keys: &[bool], interval: usize, first: usize) {
    let at: Vec<usize> = (0..keys.len()).filter(|&i| keys[i]).collect();
    for (k, w) in at.windows(2).enumerate() {
        // The first group counts as whole ones too.
        let short = if k == 0 && w[0] == 0 {
            interval - first
        } else {
            0
        };
        // The largest of the holes between these keyframes takes the difference.
        let Some(i) = (w[0] + 1..=w[1])
            .filter(|&i| lost[i] > 0)
            .max_by_key(|&i| lost[i])
        else {
            continue;
        };
        let others: usize = (w[0] + 1..=w[1])
            .filter(|&k| k != i)
            .map(|k| lost[k] as usize)
            .sum();
        let found = w[1] - w[0] + others + short;
        let total = found + lost[i] as usize;
        let m = ((total as f64 / interval as f64).round() as usize).max(found.div_ceil(interval));
        lost[i] = (m * interval - found) as u32;
    }
}

/// Reads what every frame says about the pictures it needs.
fn facts<R: ReadAt + ?Sized>(
    src: &R,
    codec: &VideoCodec,
    pps: &[Vec<u8>],
    at: &[(u64, u32)],
) -> Vec<Facts> {
    let heads: Vec<PpsHead> = pps.iter().filter_map(|p| PpsHead::read(p)).collect();
    let mut an = FrameAnalyzer::new(codec.clone());
    // The last count of pictures that began with an IDR or BLA picture.
    let mut restarted = None;
    at.iter()
        .map(|&(o, s)| {
            let Some((nal, recovery)) = first_slice(src, codec, o, s) else {
                return Facts::default();
            };
            let Ok(info) = an.analyze(src, o, s) else {
                return Facts::default();
            };
            let mut f = Facts {
                known: true,
                order: info.order,
                fresh: info.sync || info.cra,
                reference: true,
                restarts: info.sync,
                ..Facts::default()
            };
            match codec {
                VideoCodec::Hevc(cfg) => {
                    if f.restarts {
                        restarted = Some(f.order.0);
                    }
                    f.needs = needed_pictures(&nal, cfg);
                    if restarted == Some(f.order.0) {
                        drop_impossible(&mut f);
                    }
                }
                VideoCodec::Avc(cfg) => {
                    if let Ok(s) = avc::parse_slice(&nal, cfg) {
                        f.reference = s.is_reference;
                        f.fresh = info.sync || (s.slice_type == 2 && recovery);
                        f.number = Some((s.frame_num, s.max_frame_num, s.field.is_some()));
                        let whole = s.field.is_none();
                        f.full = whole && !f.fresh && every_slice(&nal) == Some(2);
                        f.follows = whole && names_only_the_last(&nal, cfg, &heads) == Some(true);
                    }
                }
            }
            f
        })
        .collect()
}

/// What a slice header needs from an H.264 picture parameter set.
struct PpsHead {
    id: u32,
    bottom_field_order: bool,
    /// Reference pictures of a P slice that says nothing else, minus one.
    references: u32,
    redundant_count: bool,
}

impl PpsHead {
    /// Reads a PPS NAL unit (§7.3.2.2). `None` for slice groups, which no camera uses.
    fn read(nal: &[u8]) -> Option<PpsHead> {
        let rbsp = unescape(nal.get(1..)?);
        let mut r = BitReader::new(&rbsp);
        let id = r.ue().ok()?;
        r.ue().ok()?;
        r.flag().ok()?;
        let bottom_field_order = r.flag().ok()?;
        if r.ue().ok()? != 0 {
            return None;
        }
        let references = r.ue().ok()?;
        r.ue().ok()?;
        r.skip(3).ok()?;
        for _ in 0..3 {
            r.se().ok()?;
        }
        r.skip(2).ok()?;
        Some(PpsHead {
            id,
            bottom_field_order,
            references,
            redundant_count: r.flag().ok()?,
        })
    }
}

/// The type of every slice of an H.264 picture (0 P, 1 B, 2 I), when the first one says that all
/// are the same (`slice_type` 5 to 9).
fn every_slice(nal: &[u8]) -> Option<u32> {
    let rbsp = unescape(nal.get(1..)?);
    let mut r = BitReader::new(&rbsp);
    r.ue().ok()?;
    r.ue().ok()?.checked_sub(5)
}

/// True for an H.264 picture of P slices with one reference picture, in the usual order: the
/// reference frame decoded just before it (§8.2.4.2.1). `None` when the header cannot be read.
fn names_only_the_last(nal: &[u8], cfg: &avc::AvcConfig, heads: &[PpsHead]) -> Option<bool> {
    if every_slice(nal)? != 0 {
        return Some(false);
    }
    let rbsp = unescape(nal.get(1..)?);
    let mut r = BitReader::new(&rbsp);
    r.ue().ok()?;
    r.ue().ok()?;
    let id = r.ue().ok()?;
    let head = heads.iter().find(|h| h.id == id)?;
    let sps_id = cfg.pps.iter().find(|p| p.id == id)?.sps_id;
    let sps = cfg.sps.iter().find(|s| s.id == sps_id)?;
    if sps.separate_colour_plane {
        r.skip(2).ok()?;
    }
    r.u(sps.log2_max_frame_num).ok()?;
    if !sps.frame_mbs_only && r.flag().ok()? {
        return Some(false);
    }
    match sps.poc_type {
        0 => {
            r.u(sps.log2_max_poc_lsb).ok()?;
            if head.bottom_field_order {
                r.se().ok()?;
            }
        }
        2 => {}
        _ => return None,
    }
    if head.redundant_count {
        r.ue().ok()?;
    }
    let references = if r.flag().ok()? {
        r.ue().ok()?
    } else {
        head.references
    };
    let reordered = r.flag().ok()?;
    Some(references == 0 && !reordered)
}

/// Some encoders (GoPro HERO6) list the same distances in every frame, also where they reach back
/// over a keyframe that starts a new count. No picture shown after such a keyframe can use one
/// from before it, so none is lost there.
fn drop_impossible(f: &mut Facts) {
    let at = f.order.1;
    if let Some(n) = f.needs.as_mut().filter(|_| at > 0) {
        n.retain(|&d| at + d as i64 >= 0);
    }
}

/// The start of a frame's first slice, and whether a recovery point message comes before it.
fn first_slice<R: ReadAt + ?Sized>(
    src: &R,
    codec: &VideoCodec,
    offset: u64,
    size: u32,
) -> Option<(Vec<u8>, bool)> {
    let ls = codec.length_size() as u64;
    let end = offset + size as u64;
    let mut pos = offset;
    let mut recovery = false;
    while pos + ls + 2 < end {
        let h = src.read_vec(pos, ls as usize + 2).ok()?;
        let len = h[..ls as usize]
            .iter()
            .fold(0u64, |a, &b| (a << 8) | b as u64);
        let at = pos + ls;
        if len == 0 || at + len > end {
            return None;
        }
        let b = h[ls as usize];
        let (slice, sei) = match codec {
            VideoCodec::Hevc(_) => (hevc::is_vcl(hevc::nal_type(b)), false),
            VideoCodec::Avc(_) => (avc::is_vcl(avc::nal_type(b)), avc::nal_type(b) == 6),
        };
        if slice {
            let n = (len as usize).min(SLICE_HEAD);
            return Some((src.read_vec(at, n).ok()?, recovery));
        }
        if sei {
            let n = (len as usize).min(SLICE_HEAD);
            recovery |= has_recovery_point(&unescape(&src.read_vec(at, n).ok()?[1..]));
        }
        pos = at + len;
    }
    None
}

/// True when an SEI message list holds a recovery point (payload type 6).
fn has_recovery_point(sei: &[u8]) -> bool {
    let mut i = 0usize;
    let number = |i: &mut usize| -> Option<usize> {
        let mut v = 0usize;
        loop {
            let b = *sei.get(*i)?;
            *i += 1;
            v += b as usize;
            if b != 0xff {
                return Some(v);
            }
        }
    };
    while i + 2 < sei.len() {
        let (Some(kind), Some(size)) = (number(&mut i), number(&mut i)) else {
            return false;
        };
        if kind == 6 {
            return true;
        }
        i = i.saturating_add(size);
    }
    false
}

/// The pictures an HEVC frame needs, as distances in picture order count (the short-term
/// reference picture set of its first slice). `None` when it cannot be read; empty for a
/// picture that starts anew.
fn needed_pictures(nal: &[u8], cfg: &hevc::HevcConfig) -> Option<Vec<i32>> {
    let t = hevc::nal_type(*nal.first()?);
    if hevc::is_irap(t) {
        return Some(Vec::new());
    }
    let rbsp = unescape(nal.get(2..)?);
    let mut r = BitReader::new(&rbsp);
    if !r.flag().ok()? {
        return None;
    }
    let id = r.ue().ok()?;
    let pps = cfg.pps.iter().find(|p| p.id == id)?;
    let sps = cfg.sps.iter().find(|s| s.id == pps.sps_id)?;
    let sets = &sps.ext.as_ref()?.st_rps;
    r.skip(pps.num_extra_slice_header_bits as usize).ok()?;
    if r.ue().ok()? > 2 {
        return None;
    }
    if pps.output_flag_present {
        r.skip(1).ok()?;
    }
    if sps.separate_colour_plane {
        r.skip(2).ok()?;
    }
    r.skip(sps.log2_max_poc_lsb as usize).ok()?;
    if r.flag().ok()? {
        let bits = usize::BITS - sets.len().saturating_sub(1).leading_zeros();
        let i = if bits > 0 { r.u(bits).ok()? } else { 0 };
        let s = sets.get(i as usize)?;
        return Some(s.delta_s0.iter().chain(&s.delta_s1).copied().collect());
    }
    slice_set(&mut r, sets)
}

/// `st_ref_pic_set(num_short_term_ref_pic_sets)` in a slice header (§7.3.7).
fn slice_set(r: &mut BitReader, sets: &[hevc::StRps]) -> Option<Vec<i32>> {
    if !sets.is_empty() && r.flag().ok()? {
        // Predicted from one of the sets in the SPS (equations 7-61 and 7-62; the order of the
        // pictures does not matter here).
        let back = r.ue().ok()? as usize + 1;
        let from = sets.get(sets.len().checked_sub(back)?)?;
        let minus = r.flag().ok()?;
        let step = i32::try_from(r.ue().ok()?).ok()?.checked_add(1)?;
        if step > 1 << 15 {
            return None;
        }
        let step = if minus { -step } else { step };
        let mut out = Vec::new();
        for d in from.delta_s0.iter().chain(&from.delta_s1).chain(&[0]) {
            let used = r.flag().ok()?;
            let listed = used || r.flag().ok()?;
            if listed && d + step != 0 {
                out.push(d + step);
            }
        }
        return Some(out);
    }
    let (before, after) = (r.ue().ok()?, r.ue().ok()?);
    if before > 16 || after > 16 {
        return None;
    }
    let mut out = Vec::new();
    for (n, sign) in [(before, -1), (after, 1)] {
        let mut d = 0i32;
        for _ in 0..n {
            d = d.checked_add(i32::try_from(r.ue().ok()?).ok()?.checked_add(1)?)?;
            r.flag().ok()?;
            out.push(d.checked_mul(sign)?);
        }
    }
    Some(out)
}

/// True when the frames' references add up away from any damage, so that a frame whose
/// references do not is really one that lost them.
fn reliable(wrong: &[bool], trace: &[bool], facts: &[Facts]) -> bool {
    let known = facts.iter().filter(|f| f.known).count();
    if known * 10 < facts.len() * 9 {
        return false;
    }
    // Judge only frames whose last trace of damage lies two fresh starts back.
    let (mut calm, mut judged, mut bad) = (0u32, 0usize, 0usize);
    for i in 0..facts.len() {
        if trace[i] {
            calm = 0;
        }
        if facts[i].fresh {
            calm += 1;
        }
        if calm >= 2 {
            judged += 1;
            bad += usize::from(wrong[i]);
        }
    }
    // Cameras that write unknown data between all frames leave no calm frame: judge them all,
    // against damage in a small part of the file.
    if judged * 10 < facts.len() {
        bad = wrong.iter().filter(|&&w| w).count();
        return (bad as f64) <= facts.len() as f64 * 0.25;
    }
    (bad as f64) <= judged as f64 * UNRELIABLE
}

/// Per HEVC frame: a picture it needs is not there, although every found frame was decoded.
fn hevc_missing(facts: &[Facts]) -> Vec<bool> {
    let mut there = HashSet::new();
    facts
        .iter()
        .map(|f| {
            let missing = lacks(f, &there);
            // Leading pictures of the first fresh start always lack the pictures before it.
            keep_picture(f, &mut there);
            missing
        })
        .collect()
}

/// True when a picture the frame needs is not in `there`.
fn lacks(f: &Facts, there: &HashSet<(u32, i64)>) -> bool {
    f.needs.as_ref().is_some_and(|n| {
        n.iter()
            .any(|&d| !there.contains(&(f.order.0, f.order.1 + d as i64)))
    })
}

/// Updates the decoded picture buffer: a decoder keeps the pictures a frame lists, and the
/// frame itself.
fn keep_picture(f: &Facts, there: &mut HashSet<(u32, i64)>) {
    if f.restarts {
        there.clear();
    } else if !f.fresh {
        if let Some(n) = &f.needs {
            let listed: HashSet<i64> = n.iter().map(|&d| f.order.1 + d as i64).collect();
            there.retain(|p| p.0 == f.order.0 && listed.contains(&p.1));
        }
    }
    there.insert(f.order);
}

fn hevc_keep(facts: &[Facts], damaged: &[bool], trace: &[bool], far: &[bool]) -> Vec<bool> {
    let mut there = HashSet::new();
    // Fresh starts still to come before the frames can no longer reach back over the damage.
    let mut watch = 0u32;
    let mut blind = false;
    (0..facts.len())
        .map(|i| {
            let f = &facts[i];
            if trace[i] {
                watch = 2;
            }
            if far[i] {
                there.clear();
                blind = true;
            }
            if damaged[i] {
                blind = true;
                return false;
            }
            if f.fresh {
                watch = watch.saturating_sub(1);
                blind = false;
            } else if watch > 0 {
                // A frame that does not say what it needs waits for the next fresh start.
                let unsure = f.needs.is_none() && blind;
                if lacks(f, &there) || unsure {
                    return false;
                }
            }
            keep_picture(f, &mut there);
            true
        })
        .collect()
}

/// H.264: a reference frame is missing before this one (§7.4.3, `frame_num`).
fn number_breaks(f: &Facts, last: Option<u32>) -> bool {
    match (f.number, last) {
        (Some((n, max, field)), Some(p)) if !f.restarts => n != (p + 1) % max && !(field && n == p),
        _ => false,
    }
}

fn next_number(f: &Facts, last: Option<u32>) -> Option<u32> {
    match f.number {
        Some((n, ..)) if f.reference => Some(n),
        Some(_) => last,
        None => None,
    }
}

fn avc_breaks(facts: &[Facts]) -> Vec<bool> {
    let mut last = None;
    facts
        .iter()
        .map(|f| {
            let b = number_breaks(f, last);
            last = next_number(f, last);
            b
        })
        .collect()
}

/// True when the recording can go on at frame `i`, a picture of I slices that no mark announces
/// (GoPro HERO6 writes one between two IDR pictures): every frame up to the next mark or the next
/// damage needs only the one before it, so none reaches back to a lost picture.
fn goes_on(facts: &[Facts], damaged: &[bool], trace: &[bool], i: usize) -> bool {
    facts[i].full
        && (i + 1..facts.len())
            .take_while(|&k| !facts[k].fresh && !damaged[k] && !trace[k])
            .all(|k| facts[k].full || facts[k].follows)
}

fn avc_keep(facts: &[Facts], damaged: &[bool], trace: &[bool], far: &[bool]) -> Vec<bool> {
    let mut last = None;
    let mut broken = false;
    // After going on at a picture that is no IDR: frames shown before it need lost ones.
    let mut from: Option<(u32, i64)> = None;
    (0..facts.len())
        .map(|i| {
            let f = &facts[i];
            if far[i] || (trace[i] && number_breaks(f, last)) {
                broken = true;
            }
            if damaged[i] {
                broken |= f.reference || !f.known;
                return false;
            }
            let go_on = f.fresh || (broken && goes_on(facts, damaged, trace, i));
            if go_on && (broken || f.restarts) {
                from = (broken && !f.restarts).then_some(f.order);
                broken = false;
                last = next_number(f, None);
                return true;
            }
            if broken || from.is_some_and(|o| f.order < o) {
                return false;
            }
            last = next_number(f, last);
            true
        })
        .collect()
}

/// Without references to go by: after damage, go on at the next keyframe.
fn blind_keep(keys: &[bool], damaged: &[bool], large: &[bool], few: bool) -> Vec<bool> {
    let mut broken = false;
    (0..keys.len())
        .map(|i| {
            broken |= large[i] && few;
            if damaged[i] {
                broken = true;
                return false;
            }
            broken &= !keys[i];
            !broken
        })
        .collect()
}

/// True when the frame at `offset` can be shown without any frame before it, so that the
/// count of pictures may start anew there.
pub(super) fn starts_anew<R: ReadAt + ?Sized>(
    src: &R,
    codec: &VideoCodec,
    offset: u64,
    size: u32,
) -> bool {
    facts(src, codec, &[], &[(offset, size)])
        .first()
        .is_some_and(|f| f.fresh || f.full)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hevc(order: i64, needs: &[i32], fresh: bool) -> Facts {
        Facts {
            known: true,
            order: (0, order),
            fresh,
            reference: true,
            needs: Some(needs.to_vec()),
            ..Facts::default()
        }
    }

    #[test]
    fn only_frames_that_need_a_lost_picture_are_left_out() {
        // CRA 0; P 4 needs 0; b 2 needs 0 and 4; b 1 needs 0, 2 and 4; then 8 needs 4, 6 needs
        // 4 and 8; the CRA 12 with a leading 10 that needs 8 and 12; 16 needs 12.
        let f = vec![
            hevc(0, &[], true),
            hevc(4, &[-4], false),
            hevc(2, &[-2, 2], false),
            hevc(1, &[-1, 1, 3], false),
            hevc(8, &[-4], false),
            hevc(6, &[-2, 2], false),
            hevc(12, &[], true),
            hevc(10, &[-2, 2], false),
            hevc(16, &[-4], false),
        ];
        let none = vec![false; f.len()];
        assert!(hevc_missing(&f).iter().all(|m| !m));
        // Frame 2 is damaged: 1 needs it, 8 does not.
        let mut damaged = none.clone();
        damaged[2] = true;
        let mut trace = damaged.clone();
        trace[3] = true;
        let keep = hevc_keep(&f, &damaged, &trace, &none);
        assert_eq!(
            keep,
            [true, true, false, false, true, true, true, true, true]
        );
        // Frame 8 is damaged: 6 and the leading frame of the CRA need it.
        let mut damaged = none.clone();
        damaged[4] = true;
        let mut trace = damaged.clone();
        trace[5] = true;
        let keep = hevc_keep(&f, &damaged, &trace, &none);
        assert_eq!(
            keep,
            [true, true, true, true, false, false, true, false, true]
        );
        // Without a trace of damage nothing is left out.
        assert!(hevc_keep(&f, &none, &none, &none).iter().all(|&k| k));
    }

    fn avc(n: u32, reference: bool, idr: bool) -> Facts {
        Facts {
            known: true,
            order: (0, 0),
            fresh: idr,
            restarts: idr,
            reference,
            number: Some((n, 16, false)),
            ..Facts::default()
        }
    }

    #[test]
    fn a_gap_that_comes_back_is_a_habit_of_the_camera() {
        let gap = |bytes, zeros| Gap { bytes, zeros };
        let g = [
            gap(4997, 800),
            gap(0, 0),
            gap(4990, 0),
            gap(70_000, 0),
            gap(5100, 10),
            gap(5000, 5000),
        ];
        assert_eq!(habitual(&g), [true, false, true, false, true, false]);
        assert!(!habitual(&g[..4]).contains(&true));
    }

    #[test]
    fn a_distance_over_a_new_count_is_no_lost_picture() {
        // GoPro: each fourth frame is drawn from the one 8 before, also right behind an IDR.
        let gop: Vec<Facts> = (0..24)
            .map(|i| {
                let needs: &[i32] = match i {
                    0 => &[],
                    i if i % 4 == 2 => &[-8],
                    _ => &[-1],
                };
                let mut f = hevc(i, needs, i == 0);
                f.restarts = i == 0;
                drop_impossible(&mut f);
                f
            })
            .collect();
        assert_eq!(gop[2].needs, Some(vec![]));
        assert_eq!(gop[6].needs, Some(vec![]));
        assert_eq!(gop[10].needs, Some(vec![-8]));
        // A leading picture can need another one from before the keyframe's place.
        let mut early = hevc(-1, &[-1, 1], false);
        drop_impossible(&mut early);
        assert_eq!(early.needs, Some(vec![-1, 1]));
    }

    #[test]
    fn a_lost_reference_frame_shows_in_the_numbers() {
        // IDR 0, b 1, P 1, b 2, b 2, P 2, [lost P 3], P 4, IDR 0, P 1.
        let f = vec![
            avc(0, true, true),
            avc(1, false, false),
            avc(1, true, false),
            avc(2, false, false),
            avc(2, false, false),
            avc(2, true, false),
            avc(4, true, false),
            avc(0, true, true),
            avc(1, true, false),
        ];
        let none = vec![false; f.len()];
        let mut trace = none.clone();
        trace[6] = true;
        let keep = avc_keep(&f, &none, &trace, &none);
        assert_eq!(
            keep,
            [true, true, true, true, true, true, false, true, true]
        );
        // A damaged frame that no other refers to takes nothing with it.
        let mut damaged = none.clone();
        damaged[3] = true;
        let mut trace = damaged.clone();
        trace[4] = true;
        let keep = avc_keep(&f[..6], &damaged[..6], &trace[..6], &none[..6]);
        assert_eq!(keep, [true, true, true, false, true, true]);
        // A gap that must have held a keyframe breaks the chain even when the numbers fit.
        let mut far = none.clone();
        far[2] = true;
        let keep = avc_keep(&f, &none, &far, &far);
        assert_eq!(
            keep,
            [true, true, false, false, false, false, false, true, true]
        );
    }

    /// Every second full picture has no mark. The pictures after it are kept only when none of them
    /// can reach back to a lost one.
    #[test]
    fn a_full_picture_without_a_mark_can_go_on() {
        let p = |n| Facts {
            follows: true,
            ..avc(n, true, false)
        };
        let full = |n| Facts {
            full: true,
            ..avc(n, true, false)
        };
        // IDR 0, P 1, [lost P 2], P 3, I 4, P 5, P 6, IDR 0, P 1.
        let mut f = vec![
            avc(0, true, true),
            p(1),
            p(3),
            full(4),
            p(5),
            p(6),
            avc(0, true, true),
            p(1),
        ];
        let none = vec![false; f.len()];
        let mut trace = none.clone();
        trace[2] = true;
        assert_eq!(
            avc_keep(&f, &none, &trace, &none),
            [true, true, false, true, true, true, true, true]
        );
        // One picture with more references: it may need the lost one, so nothing goes on early.
        f[5].follows = false;
        assert_eq!(
            avc_keep(&f, &none, &trace, &none),
            [true, true, false, false, false, false, true, true]
        );
        // Without damage a full picture changes nothing.
        assert_eq!(avc_keep(&f, &none, &none, &none), vec![true; f.len()]);
    }

    #[test]
    fn slice_headers_tell_which_pictures_are_needed() {
        // PPS 0 of SPS 0, one reference picture, and the same with two.
        // ue 0, ue 0, flags 0 0, ue 0, ue 0 | ue 0, 000, se 0 x3, 00, 0, stop.
        let one = PpsHead::read(&[0x68, 0b1100_1110, 0b0011_1000, 0b1000_0000]).unwrap();
        assert_eq!((one.id, one.references), (0, 0));
        assert!(!one.bottom_field_order && !one.redundant_count);
        // Slice type 5 (all P), 7 (all I), 0 (this one P): first block 0, then the type.
        assert_eq!(every_slice(&[0x41, 0b1001_1011, 0x80]), Some(0));
        assert_eq!(every_slice(&[0x41, 0b1000_1000, 0x80]), Some(2));
        assert_eq!(every_slice(&[0x41, 0b1110_0000, 0x80]), None);
    }

    #[test]
    fn lost_frames_fill_whole_keyframe_intervals() {
        let mut keys = vec![false; 60];
        for i in [0, 15, 30, 40, 55] {
            keys[i] = true;
        }
        let mut lost = vec![0u32; 60];
        lost[35] = 3;
        fit_interval(&mut lost, &keys, 15, 15);
        assert_eq!(lost[35], 5, "10 frames found of an interval of 15");
        lost[35] = 24;
        fit_interval(&mut lost, &keys, 15, 15);
        assert_eq!(lost[35], 20);
        // Open groups: the first one has 13 frames.
        let mut keys = vec![false; 40];
        for i in [0, 10, 25] {
            keys[i] = true;
        }
        let mut lost = vec![0u32; 40];
        lost[5] = 4;
        fit_interval(&mut lost, &keys, 15, 13);
        assert_eq!(lost[5], 3);
    }

    #[test]
    fn recovery_points_are_found_among_other_messages() {
        assert!(has_recovery_point(&[1, 2, 0xaa, 0xbb, 6, 1, 0xc4, 0x80]));
        assert!(!has_recovery_point(&[1, 2, 0xaa, 0xbb, 5, 1, 0xc4, 0x80]));
        assert!(!has_recovery_point(&[0xff, 0xff]));
    }
}
