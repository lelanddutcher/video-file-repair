//! Fragmented MP4: reading `moof` boxes and cutting a file inside its last fragment.
//!
//! A fragmented MP4 (screen recorders, OBS, browsers, DASH downloads, some action cameras) has
//! an index (`moov`) that lists no samples. The samples are described piece by piece: each
//! fragment is a `moof` (the tables for the next stretch of time) followed by an `mdat` (its
//! data). Every complete fragment plays on its own, so a cut-off file loses only the fragment
//! the cut falls in.
//!
//! [`plan_trim`] keeps every complete fragment and rebuilds the last one from its own `trun`
//! tables: the samples whose bytes are inside the file stay, the rest are removed from the
//! table. The rebuilt `moof` is followed by a `free` box that fills the bytes the shorter table
//! no longer uses, so every data offset (relative to the `moof` or absolute) still points to
//! the same bytes. Boxes that describe the whole file and would now be wrong (`sidx`, `mfra`,
//! `mehd`) are turned into `free` boxes of the same size.

use super::atom::TopBox;
use super::bytes::{ByteReader, PutBe};

/// `tfhd` flags.
const BASE_DATA_OFFSET: u32 = 0x01;
const SAMPLE_DESCRIPTION: u32 = 0x02;
const DEFAULT_DURATION: u32 = 0x08;
const DEFAULT_SIZE: u32 = 0x10;
const DEFAULT_BASE_IS_MOOF: u32 = 0x020000;
/// `trun` flags.
const DATA_OFFSET: u32 = 0x001;
const FIRST_FLAGS: u32 = 0x004;
const S_DURATION: u32 = 0x100;
const S_SIZE: u32 = 0x200;
const S_FLAGS: u32 = 0x400;
const S_CTO: u32 = 0x800;

/// Most samples one `trun` may list (a hostile count must not allocate gigabytes).
const MAX_RUN: u32 = 1 << 22;

/// One sample of a `trun`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RunSample {
    pub duration: u32,
    pub size: u32,
    /// The raw per-sample fields, written back unchanged.
    pub flags: Option<u32>,
    pub cto: Option<u32>,
}

/// One `trun`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub version: u8,
    pub flags: u32,
    pub data_offset: Option<i32>,
    pub first_flags: Option<u32>,
    pub samples: Vec<RunSample>,
}

/// One `traf`, with the `tfhd` defaults applied to its runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackFragment {
    pub track_id: u32,
    pub tfhd_flags: u32,
    pub base_offset: Option<u64>,
    pub default_duration: Option<u32>,
    pub default_size: Option<u32>,
    pub decode_time: Option<u64>,
    pub runs: Vec<Run>,
}

/// Defaults from the `moov`'s `trex` boxes, per track id: (duration, size).
pub type TrackDefaults = Vec<(u32, u32, u32)>;

/// Reads the `trex` defaults from a `moov` (`mvex/trex`).
pub fn trex_defaults(moov: &super::atom::Atom) -> TrackDefaults {
    let Some(mvex) = moov.child(b"mvex") else {
        return Vec::new();
    };
    mvex.children()
        .iter()
        .filter(|a| a.kind.0 == *b"trex")
        .filter_map(|a| {
            let p = a.payload()?;
            let mut r = ByteReader::new(p);
            r.skip(4).ok()?;
            let id = r.u32().ok()?;
            r.skip(4).ok()?;
            let dur = r.u32().ok()?;
            let size = r.u32().ok()?;
            Some((id, dur, size))
        })
        .collect()
}

fn children(p: &[u8]) -> Vec<(&[u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= p.len() {
        let size = u32::from_be_bytes(p[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: &[u8; 4] = p[pos + 4..pos + 8].try_into().unwrap();
        if size < 8 || pos + size > p.len() {
            break;
        }
        out.push((kind, &p[pos + 8..pos + size]));
        pos += size;
    }
    out
}

/// Parses the payload of a `moof` box (its 8-byte header left out).
pub fn parse_moof(payload: &[u8], defaults: &TrackDefaults) -> Result<Vec<TrackFragment>, String> {
    let mut out = Vec::new();
    for (kind, body) in children(payload) {
        if kind != b"traf" {
            continue;
        }
        let mut tf = TrackFragment::default();
        let mut runs = Vec::new();
        for (k, b) in children(body) {
            match k {
                b"tfhd" => {
                    let mut r = ByteReader::new(b);
                    let vf = r.u32()?;
                    let flags = vf & 0xff_ffff;
                    tf.tfhd_flags = flags;
                    tf.track_id = r.u32()?;
                    if flags & BASE_DATA_OFFSET != 0 {
                        tf.base_offset = Some(r.u64()?);
                    }
                    if flags & SAMPLE_DESCRIPTION != 0 {
                        r.skip(4)?;
                    }
                    if flags & DEFAULT_DURATION != 0 {
                        tf.default_duration = Some(r.u32()?);
                    }
                    if flags & DEFAULT_SIZE != 0 {
                        tf.default_size = Some(r.u32()?);
                    }
                }
                b"tfdt" => {
                    let mut r = ByteReader::new(b);
                    let v = r.u8()?;
                    r.skip(3)?;
                    tf.decode_time = Some(if v == 1 { r.u64()? } else { r.u32()? as u64 });
                }
                b"trun" => runs.push(b),
                _ => {}
            }
        }
        let trex = defaults.iter().find(|d| d.0 == tf.track_id);
        let dd = tf.default_duration.or(trex.map(|d| d.1)).unwrap_or(0);
        let ds = tf.default_size.or(trex.map(|d| d.2)).unwrap_or(0);
        for b in runs {
            tf.runs.push(parse_trun(b, dd, ds)?);
        }
        out.push(tf);
    }
    Ok(out)
}

fn parse_trun(b: &[u8], dd: u32, ds: u32) -> Result<Run, String> {
    let mut r = ByteReader::new(b);
    let vf = r.u32()?;
    let flags = vf & 0xff_ffff;
    let count = r.u32()?;
    // Each sample takes 4 bytes per field the flags list. A run whose samples all use the
    // defaults (iPhones write one for a metadata track) lists none, and its count is bounded
    // only by MAX_RUN.
    let per_sample = 4 * [S_DURATION, S_SIZE, S_FLAGS, S_CTO]
        .iter()
        .filter(|&&f| flags & f != 0)
        .count();
    if count > MAX_RUN || count as usize * per_sample > b.len() {
        return Err("trun lists implausibly many samples".into());
    }
    let mut run = Run {
        version: (vf >> 24) as u8,
        flags,
        ..Default::default()
    };
    if flags & DATA_OFFSET != 0 {
        run.data_offset = Some(r.u32()? as i32);
    }
    if flags & FIRST_FLAGS != 0 {
        run.first_flags = Some(r.u32()?);
    }
    for _ in 0..count {
        let duration = if flags & S_DURATION != 0 {
            r.u32()?
        } else {
            dd
        };
        let size = if flags & S_SIZE != 0 { r.u32()? } else { ds };
        let sflags = if flags & S_FLAGS != 0 {
            Some(r.u32()?)
        } else {
            None
        };
        let cto = if flags & S_CTO != 0 {
            Some(r.u32()?)
        } else {
            None
        };
        run.samples.push(RunSample {
            duration,
            size,
            flags: sflags,
            cto,
        });
    }
    Ok(run)
}

fn trun_bytes(run: &Run) -> Vec<u8> {
    let mut p = Vec::new();
    p.put_u32((u32::from(run.version) << 24) | run.flags);
    p.put_u32(run.samples.len() as u32);
    if let Some(o) = run.data_offset {
        p.put_u32(o as u32);
    }
    if let Some(f) = run.first_flags {
        p.put_u32(f);
    }
    for s in &run.samples {
        if run.flags & S_DURATION != 0 {
            p.put_u32(s.duration);
        }
        if run.flags & S_SIZE != 0 {
            p.put_u32(s.size);
        }
        if let Some(f) = s.flags {
            p.put_u32(f);
        }
        if let Some(c) = s.cto {
            p.put_u32(c);
        }
    }
    p
}

/// Rebuilds a `moof` payload with each `trun` cut to `keep[traf][run]` samples. Boxes other than
/// `trun` are copied unchanged. Returns the new payload (8-byte header left out).
fn cut_moof(payload: &[u8], keep: &[Vec<usize>], parsed: &[TrackFragment]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ti = 0;
    for (kind, body) in children(payload) {
        if kind != b"traf" {
            put_box(&mut out, kind, body);
            continue;
        }
        let mut traf = Vec::new();
        let mut ri = 0;
        for (k, b) in children(body) {
            if k == b"trun" {
                let mut run = parsed[ti].runs[ri].clone();
                run.samples.truncate(keep[ti][ri]);
                if !run.samples.is_empty() {
                    put_box(&mut traf, b"trun", &trun_bytes(&run));
                }
                ri += 1;
            } else {
                put_box(&mut traf, k, b);
            }
        }
        put_box(&mut out, b"traf", &traf);
        ti += 1;
    }
    out
}

fn put_box(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.put_u32(body.len() as u32 + 8);
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
}

/// A `free` box of exactly `size` bytes (at least 8).
pub fn free_box(size: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(size as usize);
    v.put_u32(size as u32);
    v.extend_from_slice(b"free");
    v.resize(size as usize, 0);
    v
}

/// How to write a fragmented file that was cut inside its last fragment.
#[derive(Clone, Debug, PartialEq)]
pub struct TrimPlan {
    /// Copy the input bytes `[0, copy_end)`, then apply `patches` (offset, bytes) on top.
    pub copy_end: u64,
    pub patches: Vec<(u64, Vec<u8>)>,
    /// Complete fragments kept as they are.
    pub fragments_kept: usize,
    /// Samples kept from the cut fragment, and samples it listed, over all tracks.
    pub last_kept: usize,
    pub last_listed: usize,
    /// Per track id: samples and seconds in the output (only tracks with a known timescale).
    pub video_samples: u64,
    /// Video samples the cut fragment listed but the file does not hold.
    pub video_lost: u64,
    /// Seconds of video lost (when the timescale is known).
    pub video_seconds_lost: Option<f64>,
}

/// Plans keeping every complete fragment of a cut fragmented file and the part of the last
/// fragment whose samples are inside the file. `boxes` are the top-level boxes, `read` reads
/// file bytes. `video` is the video track's (id, timescale), when known; samples of other
/// tracks that would play past the video's end are dropped too, so sound and picture end
/// together.
pub fn plan_trim(
    boxes: &[TopBox],
    file_size: u64,
    defaults: &TrackDefaults,
    video: Option<(u32, u32)>,
    timescales: &[(u32, u32)],
    read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
) -> Result<TrimPlan, String> {
    let last_moof = boxes
        .iter()
        .rposition(|b| b.kind.0 == *b"moof")
        .ok_or("the file has no fragments")?;
    let moof = &boxes[last_moof];
    let complete = |b: &TopBox| b.offset.saturating_add(b.size) <= file_size;
    let mut patches = Vec::new();
    // Boxes that describe the whole file become free space.
    for b in boxes.iter().filter(|b| complete(b)) {
        if matches!(&b.kind.0, b"sidx" | b"mfra") && b.size >= 8 && b.size <= u32::MAX as u64 {
            patches.push((b.offset, free_box(b.size)[..8].to_vec()));
        }
    }
    let fragments_kept = boxes[..last_moof]
        .iter()
        .filter(|b| b.kind.0 == *b"moof")
        .count();
    let mut plan = TrimPlan {
        copy_end: moof.offset,
        patches,
        fragments_kept,
        last_kept: 0,
        last_listed: 0,
        video_samples: 0,
        video_lost: 0,
        video_seconds_lost: None,
    };
    if !complete(moof) || moof.size > (64 << 20) || moof.header_len != 8 {
        // The cut is inside the last moof: everything before it is complete.
        return Ok(plan);
    }
    let bytes = read(moof.offset + 8, (moof.size - 8) as usize).ok_or("cannot read the moof")?;
    let trafs = parse_moof(&bytes, defaults)?;
    let mdat = boxes
        .get(last_moof + 1)
        .filter(|b| b.kind.0 == *b"mdat")
        .ok_or("the last fragment has no media data")?;
    let mdat_payload = mdat.offset + mdat.header_len;
    // Where each sample of each run lies, and whether it is inside the file.
    let mut keep: Vec<Vec<usize>> = Vec::new();
    let mut ends: Vec<(u32, u64)> = Vec::new(); // (track, decode end of kept samples, ticks)
    let mut prior_end_data = mdat_payload;
    for tf in &trafs {
        let base = tf.base_offset.unwrap_or(moof.offset);
        let mut per_run = Vec::new();
        let mut t = tf.decode_time.unwrap_or(0);
        let mut pos = prior_end_data;
        for run in &tf.runs {
            if let Some(o) = run.data_offset {
                pos = (base as i64 + o as i64).max(0) as u64;
            } else if tf.base_offset.is_some() || tf.tfhd_flags & DEFAULT_BASE_IS_MOOF != 0 {
                pos = base;
            }
            let mut n = 0;
            for s in &run.samples {
                if pos + s.size as u64 > file_size {
                    break;
                }
                pos += s.size as u64;
                t += s.duration as u64;
                n += 1;
            }
            plan.last_listed += run.samples.len();
            plan.last_kept += n;
            if video.is_some_and(|v| v.0 == tf.track_id) {
                plan.video_samples += n as u64;
                plan.video_lost += (run.samples.len() - n) as u64;
            }
            // Skip the rest of a cut run.
            for s in &run.samples[n..] {
                pos += s.size as u64;
            }
            per_run.push(n);
        }
        prior_end_data = pos;
        ends.push((tf.track_id, t));
        keep.push(per_run);
    }
    // Other tracks end with the video (in seconds).
    if let Some((vid, vts)) = video {
        if let Some(&(_, vend)) = ends.iter().find(|e| e.0 == vid) {
            let vend_s = vend as f64 / vts.max(1) as f64;
            for (ti, tf) in trafs.iter().enumerate() {
                if tf.track_id == vid {
                    continue;
                }
                let Some(&(_, ts)) = timescales.iter().find(|t| t.0 == tf.track_id) else {
                    continue;
                };
                let mut t = tf.decode_time.unwrap_or(0);
                for (ri, run) in tf.runs.iter().enumerate() {
                    let mut n = 0;
                    for s in run.samples.iter().take(keep[ti][ri]) {
                        if (t + s.duration as u64) as f64 / ts.max(1) as f64 > vend_s + 1e-9 {
                            break;
                        }
                        t += s.duration as u64;
                        n += 1;
                    }
                    plan.last_kept -= keep[ti][ri] - n;
                    keep[ti][ri] = n;
                }
            }
            let mut lost = 0u64;
            for (ti, tf) in trafs.iter().enumerate() {
                if tf.track_id != vid {
                    continue;
                }
                for (ri, r) in tf.runs.iter().enumerate() {
                    lost += r.samples[keep[ti][ri]..]
                        .iter()
                        .map(|s| s.duration as u64)
                        .sum::<u64>();
                }
            }
            plan.video_seconds_lost = Some(lost as f64 / vts.max(1) as f64);
        }
    }
    if plan.last_kept == 0 {
        return Ok(plan);
    }
    // The kept samples' data: up to the end of the last kept sample of any track.
    let mut data_end = mdat_payload;
    for (ti, tf) in trafs.iter().enumerate() {
        let base = tf.base_offset.unwrap_or(moof.offset);
        let mut pos = mdat_payload;
        for (ri, run) in tf.runs.iter().enumerate() {
            if let Some(o) = run.data_offset {
                pos = (base as i64 + o as i64).max(0) as u64;
            }
            for s in &run.samples[..keep[ti][ri]] {
                pos += s.size as u64;
            }
            if keep[ti][ri] > 0 {
                data_end = data_end.max(pos);
            }
            for s in &run.samples[keep[ti][ri]..] {
                pos += s.size as u64;
            }
        }
    }
    let new_moof = cut_moof(&bytes, &keep, &trafs);
    let mut moof_box = Vec::new();
    put_box(&mut moof_box, b"moof", &new_moof);
    let slack = moof.size - moof_box.len() as u64;
    if slack > 0 && slack < 8 {
        return Err("the rebuilt fragment header leaves too little room for padding".into());
    }
    if slack >= 8 {
        moof_box.extend_from_slice(&free_box(slack));
    }
    plan.patches.push((moof.offset, moof_box));
    // The mdat header: its new size.
    let size = data_end - mdat.offset;
    let header = if mdat.header_len == 16 {
        let mut h = Vec::new();
        h.put_u32(1);
        h.extend_from_slice(b"mdat");
        h.put_u64(size);
        h
    } else {
        if size > u32::MAX as u64 {
            return Err("media data too large for its header".into());
        }
        let mut h = Vec::new();
        h.put_u32(size as u32);
        h.extend_from_slice(b"mdat");
        h
    };
    plan.patches.push((mdat.offset, header));
    plan.copy_end = data_end;
    plan.fragments_kept += 1;
    Ok(plan)
}

/// Samples and decode ticks of one track in the fragments before `end` (a file offset).
pub fn count_track(
    boxes: &[TopBox],
    end: u64,
    defaults: &TrackDefaults,
    track_id: u32,
    read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
) -> (u64, u64) {
    let mut samples = 0u64;
    let mut ticks = 0u64;
    for b in boxes
        .iter()
        .filter(|b| b.kind.0 == *b"moof" && b.offset < end)
    {
        if b.size > (64 << 20) || b.size < b.header_len {
            continue;
        }
        let Some(bytes) = read(b.offset + b.header_len, (b.size - b.header_len) as usize) else {
            continue;
        };
        for tf in parse_moof(&bytes, defaults).unwrap_or_default() {
            if tf.track_id != track_id {
                continue;
            }
            for s in tf.runs.iter().flat_map(|r| &r.samples) {
                samples += 1;
                ticks += s.duration as u64;
            }
        }
    }
    (samples, ticks)
}

/// Calls `f(track_id, data offset, size, duration)` for every sample of every fragment, in
/// file order. Fragments whose header cannot be read are skipped.
pub fn for_each_sample(
    boxes: &[TopBox],
    defaults: &TrackDefaults,
    read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
    f: &mut dyn FnMut(u32, u64, u32, u32),
) {
    for (i, b) in boxes.iter().enumerate() {
        if b.kind.0 != *b"moof" || b.size > (64 << 20) || b.size < b.header_len {
            continue;
        }
        let Some(bytes) = read(b.offset + b.header_len, (b.size - b.header_len) as usize) else {
            continue;
        };
        let mdat_payload = boxes
            .get(i + 1)
            .filter(|m| m.kind.0 == *b"mdat")
            .map_or(b.offset + b.size + 8, |m| m.offset + m.header_len);
        let mut prior_end = mdat_payload;
        for tf in parse_moof(&bytes, defaults).unwrap_or_default() {
            let base = tf.base_offset.unwrap_or(b.offset);
            let mut pos = prior_end;
            for run in &tf.runs {
                if let Some(o) = run.data_offset {
                    pos = (base as i64 + o as i64).max(0) as u64;
                } else if tf.base_offset.is_some() || tf.tfhd_flags & DEFAULT_BASE_IS_MOOF != 0 {
                    pos = base;
                }
                for s in &run.samples {
                    f(tf.track_id, pos, s.size, s.duration);
                    pos += s.size as u64;
                }
            }
            prior_end = pos;
        }
    }
}

/// Patches that cap the durations a fragmented file's `moov` declares (`mvhd`, each `tkhd`, and
/// a single-edit `elst`) at `seconds`. Offsets are relative to the start of the `moov` box.
/// Players show these durations; after a cut they would claim the uncut length.
pub fn cap_durations(moov: &[u8], seconds: f64) -> Vec<(usize, Vec<u8>)> {
    let mut out = Vec::new();
    let Some(mvhd) = find_child_box(moov, &[b"mvhd"]) else {
        return out;
    };
    let get = |at: usize, n: usize| moov.get(at..at + n);
    let be = |b: &[u8]| b.iter().fold(0u64, |a, &x| (a << 8) | x as u64);
    let Some(v) = get(mvhd + 8, 1).map(|b| b[0]) else {
        return out;
    };
    let (ts_at, w) = if v == 1 {
        (mvhd + 8 + 20, 8)
    } else {
        (mvhd + 8 + 12, 4)
    };
    let Some(ts) = get(ts_at, 4).map(be).filter(|&t| t > 0) else {
        return out;
    };
    let movie_cap = (seconds * ts as f64).round() as u64;
    let patch = |at: usize, w: usize, cap: u64| {
        get(at, w)
            .map(be)
            .filter(|&old| old > cap)
            .map(|_| (at, cap.to_be_bytes()[8 - w..].to_vec()))
    };
    out.extend(patch(ts_at + 4, w, movie_cap));
    // Each trak: tkhd duration and a single edit.
    let mut pos = 8;
    while pos + 8 <= moov.len() {
        let size = be(&moov[pos..pos + 4]) as usize;
        if size < 8 || pos + size > moov.len() {
            break;
        }
        if &moov[pos + 4..pos + 8] == b"trak" {
            let trak = &moov[pos..pos + size];
            if let Some(tk) = find_child_box(trak, &[b"tkhd"]) {
                let v = trak.get(tk + 8).copied().unwrap_or(0);
                let (at, w) = if v == 1 {
                    (tk + 8 + 28, 8)
                } else {
                    (tk + 8 + 20, 4)
                };
                out.extend(patch(pos + at, w, movie_cap));
            }
            if let Some(md) = find_child_box(trak, &[b"mdia", b"mdhd"]) {
                let v = trak.get(md + 8).copied().unwrap_or(0);
                let (ts_at, w) = if v == 1 {
                    (md + 8 + 20, 8)
                } else {
                    (md + 8 + 12, 4)
                };
                if let Some(mts) = trak.get(ts_at..ts_at + 4).map(be).filter(|&t| t > 0) {
                    let cap = (seconds * mts as f64).round() as u64;
                    out.extend(patch(pos + ts_at + 4, w, cap));
                }
            }
            if let Some(el) = find_child_box(trak, &[b"edts", b"elst"]) {
                let v = trak.get(el + 8).copied().unwrap_or(0);
                let n = trak.get(el + 12..el + 16).map(be).unwrap_or(0);
                if n == 1 {
                    let w = if v == 1 { 8 } else { 4 };
                    out.extend(patch(pos + el + 16, w, movie_cap));
                }
            }
        }
        pos += size;
    }
    out
}

/// Offset (inside `moov`, the box itself starting at 0) of the box at `path` below `moov`.
pub fn find_child_box(moov: &[u8], path: &[&[u8; 4]]) -> Option<usize> {
    let mut start = 8;
    let mut end = moov.len();
    let mut found = None;
    for kind in path {
        let mut pos = start;
        found = None;
        while pos + 8 <= end {
            let size = u32::from_be_bytes(moov[pos..pos + 4].try_into().ok()?) as usize;
            if size < 8 || pos + size > end {
                return None;
            }
            if &moov[pos + 4..pos + 8] == *kind {
                found = Some(pos);
                start = pos + 8;
                end = pos + size;
                break;
            }
            pos += size;
        }
        found?;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::atom::scan_top_level;

    fn moof(seq: u32, track: u32, sizes: &[u32], dur: u32, data_offset: i32) -> Vec<u8> {
        let mut mfhd = Vec::new();
        mfhd.put_u32(0);
        mfhd.put_u32(seq);
        let mut tfhd = Vec::new();
        tfhd.put_u32(DEFAULT_BASE_IS_MOOF | DEFAULT_DURATION);
        tfhd.put_u32(track);
        tfhd.put_u32(dur);
        let mut trun = Vec::new();
        trun.put_u32(DATA_OFFSET | S_SIZE);
        trun.put_u32(sizes.len() as u32);
        trun.put_u32(data_offset as u32);
        for &s in sizes {
            trun.put_u32(s);
        }
        let mut traf = Vec::new();
        put_box(&mut traf, b"tfhd", &tfhd);
        put_box(&mut traf, b"trun", &trun);
        let mut body = Vec::new();
        put_box(&mut body, b"mfhd", &mfhd);
        put_box(&mut body, b"traf", &traf);
        let mut out = Vec::new();
        put_box(&mut out, b"moof", &body);
        out
    }

    /// A moof + mdat pair; the trun's data offset points just past the mdat header.
    fn fragment(seq: u32, sizes: &[u32]) -> Vec<u8> {
        let probe = moof(seq, 1, sizes, 100, 0);
        let mut f = moof(seq, 1, sizes, 100, probe.len() as i32 + 8);
        let data: Vec<u8> = sizes
            .iter()
            .enumerate()
            .flat_map(|(i, &s)| std::iter::repeat_n(i as u8 + 1, s as usize))
            .collect();
        put_box(&mut f, b"mdat", &data);
        f
    }

    #[test]
    fn keeps_complete_fragments_and_trims_the_last() {
        let mut file = Vec::new();
        put_box(&mut file, b"ftyp", b"iso5\0\0\0\0");
        file.extend(fragment(1, &[100, 50, 50]));
        let second = file.len() as u64;
        file.extend(fragment(2, &[80, 40, 40, 40]));
        // Cut inside the third sample of the second fragment.
        let full = file.len();
        file.truncate(full - 40 - 20);
        let boxes = scan_top_level(&file).unwrap();
        let len = file.len() as u64;
        let plan = plan_trim(
            &boxes,
            len,
            &Vec::new(),
            Some((1, 1000)),
            &[(1, 1000)],
            &mut |o, n| file.get(o as usize..o as usize + n).map(<[u8]>::to_vec),
        )
        .unwrap();
        assert_eq!(plan.fragments_kept, 2);
        assert_eq!(plan.last_listed, 4);
        assert_eq!(plan.last_kept, 2);
        assert_eq!(plan.video_lost, 2);
        assert_eq!(plan.video_seconds_lost, Some(0.2));
        // Apply the plan and read it back: the last fragment lists two samples, the moof keeps
        // its size, and the mdat ends after the second sample.
        let mut out = file[..plan.copy_end as usize].to_vec();
        for (o, b) in &plan.patches {
            out[*o as usize..*o as usize + b.len()].copy_from_slice(b);
        }
        let boxes = scan_top_level(&out).unwrap();
        let kinds: Vec<_> = boxes.iter().map(|b| b.kind.to_string()).collect();
        assert_eq!(kinds, ["ftyp", "moof", "mdat", "moof", "free", "mdat"]);
        assert!(boxes.iter().all(|b| b.offset + b.size <= out.len() as u64));
        let m = &boxes[3];
        assert_eq!(m.offset, second);
        let trafs = parse_moof(
            &out[m.offset as usize + 8..(m.offset + m.size) as usize],
            &Vec::new(),
        )
        .unwrap();
        assert_eq!(trafs[0].runs[0].samples.len(), 2);
        assert_eq!(boxes[5].size, 8 + 120);
    }

    #[test]
    fn cut_inside_the_last_moof_keeps_the_fragments_before() {
        let mut file = Vec::new();
        put_box(&mut file, b"ftyp", b"iso5\0\0\0\0");
        file.extend(fragment(1, &[100]));
        let second = file.len();
        file.extend(fragment(2, &[80]));
        file.truncate(second + 20);
        let boxes = scan_top_level(&file).unwrap();
        let plan = plan_trim(
            &boxes,
            file.len() as u64,
            &Vec::new(),
            None,
            &[],
            &mut |_, _| None,
        )
        .unwrap();
        assert_eq!(plan.copy_end, second as u64);
        assert_eq!(plan.fragments_kept, 1);
    }
}

#[cfg(test)]
mod default_run_tests {
    use super::*;

    /// A run whose samples all take the defaults has no per-sample bytes; its count may exceed
    /// the box's length (iPhones write such runs for a metadata track).
    #[test]
    fn a_run_of_default_samples_is_read() {
        let mut b = Vec::new();
        b.extend_from_slice(&DATA_OFFSET.to_be_bytes());
        b.extend_from_slice(&600u32.to_be_bytes());
        b.extend_from_slice(&64i32.to_be_bytes());
        let run = parse_trun(&b, 20, 8).unwrap();
        assert_eq!(run.samples.len(), 600);
        assert_eq!(run.samples[0].duration, 20);
        // With a per-sample size the bytes must be there.
        let mut b = Vec::new();
        b.extend_from_slice(&(DATA_OFFSET | S_SIZE).to_be_bytes());
        b.extend_from_slice(&600u32.to_be_bytes());
        b.extend_from_slice(&64i32.to_be_bytes());
        assert!(parse_trun(&b, 20, 8).is_err());
    }
}
