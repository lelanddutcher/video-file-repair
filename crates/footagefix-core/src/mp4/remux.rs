//! Repairing an MP4/MOV whose index (`moov`) is present but points at the wrong place.
//!
//! Two faults are common in files that still have their `moov`:
//!
//! - **Samples past the end of the file.** The file was cut short after the camera or the
//!   copy wrote the index (a `moov`-first file copied off a card that was pulled, an upload
//!   that stopped). Players stop at the first missing sample or refuse the file.
//! - **Wrapped 32-bit offsets.** Some writers use `stco` (32-bit chunk offsets) in a file over
//!   4 GiB. Each offset past 4 GiB wraps around to the start of the file.
//!
//! The fix keeps the `moov` and rewrites only what is wrong: offsets are unwrapped, every track
//! is cut to the samples that are inside the file (other tracks then end with the video), and
//! the tables are written again with `co64`. The output is `ftyp + moov + mdat`, with the
//! payload bytes copied unchanged. No sample is re-encoded.

use crate::fourcc::FourCC;
use crate::read_at::ReadAt;

use super::atom::{Atom, Body};
use super::bytes::{ByteReader, PutBe};
use super::tables::{self, MAX_EXPANDED_SAMPLES, TimedHeader};

/// One track's sample table, expanded so it can be cut at any sample.
#[derive(Clone, Debug)]
pub struct TrackTables {
    /// Index of the `trak` among the children of `moov`.
    pub moov_index: usize,
    pub track_id: u32,
    pub handler: FourCC,
    /// Sample entry type (`avc1`, `mp4a`, ...).
    pub codec: FourCC,
    pub timescale: u32,
    /// Decode duration of each sample, in `timescale` ticks.
    pub durations: Vec<u32>,
    pub sizes: Vec<u32>,
    /// Absolute file offset of each sample (after unwrapping).
    pub offsets: Vec<u64>,
    /// Chunk number (0-based) of each sample.
    pub chunk_of: Vec<u32>,
    /// Chunk offsets (after unwrapping) and the sample description index of each chunk.
    pub chunks: Vec<(u64, u32)>,
    /// Composition offset of each sample (display minus decode time); empty without `ctts`.
    pub composition: Vec<i64>,
    /// `stco` or `co64`.
    pub offset_box: FourCC,
    /// True when 32-bit offsets wrapped around 4 GiB and were unwrapped.
    pub wrapped: bool,
    /// For hours of uncompressed sound, each entry above stands for up to [`GROUP`] samples of
    /// one size and duration that lie side by side.
    pub grouped: Option<Grouped>,
}

/// What the samples of a [`TrackTables::grouped`] track have in common.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grouped {
    /// Bytes of one sample.
    pub size: u32,
    /// Duration of one sample, in ticks.
    pub duration: u32,
}

/// Samples in one entry of a grouped track, at most: 1.3 ms of 48 kHz sound.
const GROUP: u32 = 64;
/// Uncompressed sound has one sample for each point in time, 173 million in an hour. From this
/// many on they are grouped.
const GROUP_FROM: u32 = 1 << 20;

impl TrackTables {
    /// Number of entries: samples, or groups of them in a [`TrackTables::grouped`] track.
    pub fn len(&self) -> usize {
        self.sizes.len()
    }

    /// True for a track without samples.
    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }

    /// Samples in entry `i`: 1, except in a grouped track.
    pub fn samples_in(&self, i: usize) -> u32 {
        self.grouped.map_or(1, |g| self.sizes[i] / g.size)
    }

    /// Samples in the first `n` entries.
    pub fn samples_of(&self, n: usize) -> u64 {
        match self.grouped {
            Some(_) => (0..n).map(|i| self.samples_in(i) as u64).sum(),
            None => n as u64,
        }
    }

    /// Duration of the first `n` samples in ticks.
    pub fn duration_of(&self, n: usize) -> u64 {
        self.durations[..n].iter().map(|&d| d as u64).sum()
    }

    /// Seconds of the first `n` samples.
    pub fn seconds_of(&self, n: usize) -> f64 {
        self.duration_of(n) as f64 / self.timescale.max(1) as f64
    }

    /// The largest `n <= limit` such that the first `n` samples form a complete stretch of
    /// display time: no sample after them is shown before one of them. Cutting a B-frame
    /// stream anywhere else leaves frames whose display slot follows missing frames; players
    /// drop those.
    pub fn closed_prefix(&self, limit: usize) -> usize {
        if self.composition.is_empty() || limit == 0 {
            return limit;
        }
        let n = self.len();
        let mut display = Vec::with_capacity(n);
        let mut dts = 0i64;
        for i in 0..n {
            display.push(dts + self.composition.get(i).copied().unwrap_or(0));
            dts += self.durations[i] as i64;
        }
        // suffix_min[i] = smallest display time of samples i.. (all indexed samples).
        let mut suffix_min = vec![i64::MAX; n + 1];
        for i in (0..n).rev() {
            suffix_min[i] = suffix_min[i + 1].min(display[i]);
        }
        let mut best = 0;
        let mut max = i64::MIN;
        for k in 1..=limit.min(n) {
            max = max.max(display[k - 1]);
            if max < suffix_min[k] {
                best = k;
            }
        }
        best
    }

    /// Number of leading samples whose bytes end at or before `limit`.
    pub fn samples_within(&self, limit: u64) -> usize {
        self.offsets
            .iter()
            .zip(&self.sizes)
            .take_while(|&(&o, &s)| o.checked_add(s as u64).is_some_and(|e| e <= limit))
            .count()
    }
}

/// Fixes chunk offsets that wrapped around 4 GiB. Chunks of one track are stored in file
/// order, so an offset smaller than its predecessor means another 4 GiB has passed. Only used
/// for `stco` in a file larger than 4 GiB. Returns the offsets and whether anything changed.
pub fn unwrap_offsets(raw: &[u64], file_size: u64) -> (Vec<u64>, bool) {
    if file_size <= u32::MAX as u64 {
        return (raw.to_vec(), false);
    }
    let mut base = 0u64;
    let mut prev = 0u64;
    let mut changed = false;
    let out = raw
        .iter()
        .map(|&o| {
            let mut v = base + o;
            if v < prev && base + (1u64 << 32) + o < file_size {
                base += 1 << 32;
                v = base + o;
            }
            if base > 0 {
                changed = true;
            }
            prev = v;
            v
        })
        .collect();
    (out, changed)
}

fn payload<'a>(stbl: &'a Atom, kind: &[u8; 4]) -> Result<&'a [u8], String> {
    stbl.child(kind)
        .and_then(Atom::payload)
        .ok_or_else(|| format!("no {}", String::from_utf8_lossy(kind)))
}

/// Reads a track's tables. `file_size` decides whether `stco` offsets may have wrapped and how
/// many samples of one size are believable. 0 means the size is not known: the offsets are taken
/// as written and only the general limit on samples counts.
pub fn read_track(moov_index: usize, trak: &Atom, file_size: u64) -> Result<TrackTables, String> {
    let tkhd = trak
        .child(b"tkhd")
        .and_then(Atom::payload)
        .ok_or("no tkhd")?;
    let tk = TimedHeader::parse(tkhd, 8)?;
    let track_id = u32::from_be_bytes([tk.middle[0], tk.middle[1], tk.middle[2], tk.middle[3]]);
    let mdia = trak.child(b"mdia").ok_or("no mdia")?;
    let mdhd = mdia
        .child(b"mdhd")
        .and_then(Atom::payload)
        .ok_or("no mdhd")?;
    let timescale = TimedHeader::parse(mdhd, 4)?.timescale();
    let hdlr = mdia
        .child(b"hdlr")
        .and_then(Atom::payload)
        .ok_or("no hdlr")?;
    let handler = FourCC::from_slice(hdlr.get(8..12).ok_or("hdlr too short")?);
    let stbl = mdia.find(&[b"minf", b"stbl"]).ok_or("no stbl")?;
    let stsd = payload(stbl, b"stsd")?;
    let codec = FourCC::from_slice(stsd.get(12..16).unwrap_or(b"????"));

    let (fixed, count, mut sizes) = tables::parse_stsz(payload(stbl, b"stsz")?)?;
    let stts = tables::parse_stts(payload(stbl, b"stts")?)?;
    let grouped = (count >= GROUP_FROM
        && fixed > 0
        && fixed <= u32::MAX / GROUP
        && handler.0 == *b"soun"
        && codec.0 != *b"mp4a"
        && stbl.child(b"ctts").is_none())
    .then(|| {
        let duration = stts.first()?.1;
        let one = duration <= u32::MAX / GROUP && stts.iter().all(|s| s.1 == duration);
        one.then_some(Grouped {
            size: fixed,
            duration,
        })
    })
    .flatten();
    let entries = count as u64 / grouped.map_or(1, |_| GROUP as u64);
    if entries > MAX_EXPANDED_SAMPLES {
        return Err("stsz describes implausibly many samples".into());
    }
    if file_size > 0 {
        tables::check_fixed_count(fixed, count, file_size)?;
    }
    if grouped.is_some() {
        // Filled in with the chunks: a group does not cross their borders.
    } else if fixed > 0 {
        sizes = vec![fixed; count as usize];
    } else if sizes.len() < count as usize {
        return Err("stsz lists fewer sizes than samples".into());
    }
    let n = count as usize;

    let mut durations = Vec::new();
    for (c, d) in stts.into_iter().filter(|_| grouped.is_none()) {
        let take = (c as usize).min(n - durations.len());
        durations.extend(std::iter::repeat_n(d, take));
        if durations.len() == n {
            break;
        }
    }
    // A short stts: repeat the last duration (players do the same).
    let last = durations.last().copied().unwrap_or(0);
    if grouped.is_none() {
        durations.resize(n, last);
    }

    let co = stbl
        .child(b"co64")
        .or_else(|| stbl.child(b"stco"))
        .ok_or("no stco/co64")?;
    let offset_box = co.kind;
    let raw = tables::parse_chunk_offsets(co)?;
    let (chunk_offsets, wrapped) = if offset_box.0 == *b"stco" {
        unwrap_offsets(&raw, file_size)
    } else {
        (raw, false)
    };
    let stsc = tables::parse_stsc(payload(stbl, b"stsc")?)?;
    let composition = match stbl.child(b"ctts").and_then(Atom::payload) {
        Some(p) => tables::parse_ctts_first(p, n)?,
        None => Vec::new(),
    };

    let mut offsets = Vec::with_capacity(sizes.len());
    let mut chunk_of = Vec::with_capacity(sizes.len());
    let mut chunks = Vec::with_capacity(chunk_offsets.len());
    let mut sample = 0usize;
    let mut entries = tables::ChunkEntries::new(&stsc);
    for (ci, &chunk_off) in chunk_offsets.iter().enumerate() {
        let chunk_no = ci as u32 + 1;
        let entry = entries
            .of(chunk_no)
            .ok_or("stsc does not cover the first chunk")?;
        chunks.push((chunk_off, entry.2));
        let mut off = chunk_off;
        if let Some(g) = grouped {
            let mut left = (entry.1 as usize).min(n - sample);
            sample += left;
            while left > 0 {
                let k = left.min(GROUP as usize) as u32;
                offsets.push(off);
                chunk_of.push(ci as u32);
                sizes.push(g.size * k);
                durations.push(g.duration * k);
                off = off.saturating_add((g.size * k) as u64);
                left -= k as usize;
            }
        }
        let single = if grouped.is_some() { 0 } else { entry.1 };
        for _ in 0..single {
            if sample == n {
                break;
            }
            offsets.push(off);
            chunk_of.push(ci as u32);
            off = off.saturating_add(sizes[sample] as u64);
            sample += 1;
        }
        if sample == n {
            chunks.truncate(ci + 1);
            break;
        }
    }
    if sample < n {
        return Err(format!(
            "the chunk tables place {sample} of {n} samples (track {track_id})"
        ));
    }
    Ok(TrackTables {
        moov_index,
        track_id,
        handler,
        codec,
        timescale,
        durations,
        sizes,
        offsets,
        chunk_of,
        chunks,
        composition,
        offset_box,
        wrapped,
        grouped,
    })
}

/// Reads every track of a `moov`. Tracks that cannot be read are returned as errors.
pub fn read_tracks(moov: &Atom, file_size: u64) -> Vec<Result<TrackTables, String>> {
    moov.children()
        .iter()
        .enumerate()
        .filter(|(_, a)| a.kind.0 == *b"trak")
        .map(|(i, a)| read_track(i, a, file_size))
        .collect()
}

/// A planned remux.
#[derive(Clone, Debug)]
pub struct RemuxPlan {
    pub ftyp: Vec<u8>,
    pub moov: Vec<u8>,
    /// Input bytes `[copy_start, copy_end)` become the `mdat` payload.
    pub copy_start: u64,
    pub copy_end: u64,
    /// Per track: (track id, handler, samples kept, samples in the original index).
    pub kept: Vec<(u32, FourCC, usize, usize)>,
    /// Seconds of video in the original index and in the output.
    pub video_seconds_indexed: f64,
    pub video_seconds_kept: f64,
    pub video_frames_indexed: usize,
    pub video_frames_kept: usize,
    /// Video frames of the index inside the file (before damaged ones were left out).
    pub video_frames_in_file: usize,
    /// Runs of video frames left out because their data (or a frame they refer to) is damaged.
    pub dropped_gaps: Vec<DroppedGap>,
    /// Tracks left out because none of their samples are in the file.
    pub dropped_tracks: Vec<String>,
    /// Boxes left out because they could not be cut correctly.
    pub dropped_boxes: Vec<String>,
    pub unwrapped: bool,
    /// Samples left out because the index places them outside the file while later ones are
    /// inside it: the index is damaged there.
    pub misplaced: usize,
    /// Seconds of the recording before the first picture of the new file, when it starts there
    /// ([`plan_remux_from_first_picture`]).
    pub start_seconds: f64,
    /// Video frames of the index before that picture.
    pub start_frames: usize,
    /// Seconds of video in the index that stand before it. Places in the new file count without them.
    pub start_cut: f64,
    /// First entry kept of each track, by track id.
    pub first_kept: Vec<(u32, usize)>,
}

/// A run of video frames a remux left out.
#[derive(Clone, Debug, PartialEq)]
pub struct DroppedGap {
    /// First frame left out (0-based, decode order).
    pub first: usize,
    pub frames: usize,
    pub start_seconds: f64,
    pub end_seconds: f64,
}

impl RemuxPlan {
    /// Size of the output file.
    pub fn output_size(&self) -> u64 {
        self.ftyp.len() as u64 + self.moov.len() as u64 + 16 + (self.copy_end - self.copy_start)
    }
}

/// A default `ftyp` for files that have none.
fn default_ftyp() -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(b"isom");
    p.put_u32(0x200);
    for b in [b"isom", b"iso2", b"mp41"] {
        p.extend_from_slice(b);
    }
    Atom::leaf(b"ftyp", p).to_bytes()
}

/// Samples to leave out of a remux because their data is damaged, per track id (0-based
/// sample numbers, from [`crate::diagnose::datacheck`]).
pub type DamagedSamples<'a> = &'a [(u32, Vec<u32>)];

/// Plans a remux of `src` with the parsed `moov`. `ftyp` is the original `ftyp` box, if any.
/// `limit` is the last byte the samples may use (normally the file size).
pub fn plan_remux<R: ReadAt + ?Sized>(
    src: &R,
    ftyp: Option<Vec<u8>>,
    moov: &Atom,
    limit: u64,
) -> Result<RemuxPlan, String> {
    plan_remux_dropping(src, ftyp, moov, limit, &[])
}

/// [`plan_remux`] that also leaves out damaged samples. A damaged video frame takes the rest of
/// its group of pictures with it (every frame up to the next keyframe, and the leading
/// pictures shown before that keyframe), because those frames refer to it. The time of every
/// left-out sample goes to the sample before it, so the rest keep their times: the picture
/// holds still over the gap while the sound plays on, in sync.
pub fn plan_remux_dropping<R: ReadAt + ?Sized>(
    src: &R,
    ftyp: Option<Vec<u8>>,
    moov: &Atom,
    limit: u64,
    damaged: DamagedSamples,
) -> Result<RemuxPlan, String> {
    plan(src, ftyp, moov, limit, damaged, None)
}

/// [`plan_remux_dropping`] for a file whose start is lost: the new file starts at the first picture
/// that can be shown, with the sound that belongs to it, instead of waiting for it. `starts` says
/// when the first sample of a track is decoded (track id, seconds); a track it leaves out starts at 0.
pub fn plan_remux_from_first_picture<R: ReadAt + ?Sized>(
    src: &R,
    ftyp: Option<Vec<u8>>,
    moov: &Atom,
    limit: u64,
    damaged: DamagedSamples,
    starts: &[(u32, f64)],
) -> Result<RemuxPlan, String> {
    plan(src, ftyp, moov, limit, damaged, Some(starts))
}

fn plan<R: ReadAt + ?Sized>(
    src: &R,
    ftyp: Option<Vec<u8>>,
    moov: &Atom,
    limit: u64,
    damaged: DamagedSamples,
    starts: Option<&[(u32, f64)]>,
) -> Result<RemuxPlan, String> {
    let file_size = src.size();
    let mut tracks = Vec::new();
    for t in read_tracks(moov, file_size) {
        tracks.push(t?);
    }
    let video = tracks
        .iter()
        .position(|t| t.handler.0 == *b"vide")
        .ok_or("the index has no video track")?;
    // Samples inside the file, per track.
    let mut keep: Vec<usize> = tracks.iter().map(|t| t.samples_within(limit)).collect();
    // A cut takes every sample from some place on. When later samples are inside the file, the
    // file is whole there and the index entry is wrong: leave out only the samples it names.
    let mut misplaced = 0usize;
    let mut bad: Vec<Vec<u32>> = vec![Vec::new(); tracks.len()];
    for (i, t) in tracks.iter().enumerate() {
        let inside = |s: usize| {
            t.offsets[s]
                .checked_add(t.sizes[s] as u64)
                .is_some_and(|e| e <= limit)
        };
        let end = (keep[i]..t.len())
            .rposition(inside)
            .map_or(keep[i], |k| keep[i] + k + 1);
        bad[i] = (keep[i]..end)
            .filter(|&s| !inside(s))
            .map(|s| s as u32)
            .collect();
        misplaced += bad[i].len();
        keep[i] = end;
    }
    keep[video] = tracks[video].closed_prefix(keep[video]);
    if keep[video] == 0 {
        return Err("no video frame of the index is inside the file".into());
    }
    let mut masks: Vec<Vec<bool>> = keep.iter().map(|&n| vec![true; n]).collect();
    let mut gaps = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        let mut list = std::mem::take(&mut bad[i]);
        if let Some((_, l)) = damaged.iter().find(|(id, _)| *id == t.track_id) {
            list.extend(l);
            list.sort_unstable();
            list.dedup();
        }
        if list.is_empty() {
            continue;
        }
        if i == video {
            let sync = sync_samples(&moov.children()[t.moov_index]);
            gaps = drop_damaged_gops(t, &mut masks[i], &list, sync.as_deref(), &|key, i| {
                starts.is_some() && stands_alone(src, moov, t, key, i)
            });
        } else {
            for &s in &list {
                if let Some(m) = masks[i].get_mut(s as usize) {
                    *m = false;
                }
            }
        }
    }
    let v = &tracks[video];
    if !masks[video].iter().any(|&k| k) {
        return Err("every video frame in the file is damaged".into());
    }
    // Other tracks end with the video, when the video's end was cut. (A full-length video
    // keeps the other tracks whole: AAC priming makes them look a little longer.)
    let video_end = v.seconds_of(masks[video].len());
    let video_cut = masks[video].len() < v.len();
    for (i, t) in tracks.iter().enumerate() {
        if i == video || !video_cut {
            continue;
        }
        let mut n = masks[i].len();
        while n > 0 && t.seconds_of(n) > video_end + 1e-9 {
            n -= 1;
        }
        masks[i].truncate(n);
    }

    // Where the new file starts, and when each track does.
    let first_picture = masks[video].iter().position(|&k| k).unwrap_or(0);
    let mut begin: Option<Begin> = None;
    let mut start_seconds = 0.0;
    if let Some(starts) = starts {
        let movie_ts = movie_timescale(moov)? as f64;
        let mut at: Vec<f64> = tracks
            .iter()
            .map(|t| {
                let known = starts
                    .iter()
                    .find(|s| s.0 == t.track_id)
                    .map_or(0.0, |s| s.1);
                let wait = moov.children()[t.moov_index]
                    .find(&[b"edts", b"elst"])
                    .and_then(Atom::payload)
                    .and_then(waiting_edit)
                    .map_or(0.0, |e| e.0 as f64 / movie_ts);
                known + wait
            })
            .collect();
        start_seconds = at[video] + v.seconds_of(first_picture);
        let shown = shown_after(moov, v, &masks[video]);
        at[video] += shown as f64 / v.timescale.max(1) as f64;
        let origin = at[video] + v.seconds_of(first_picture);
        // Sound and other data that ends before the first picture has nothing to go with.
        for (i, t) in tracks.iter().enumerate().filter(|(i, _)| *i != video) {
            let ts = t.timescale.max(1) as f64;
            let mut end = at[i];
            let begins = t.durations.iter().take(masks[i].len()).position(|&d| {
                end += d as f64 / ts;
                end > origin + 1e-9
            });
            // The packets right before it prepare the decoder. The edit list skips them.
            let begins = begins.unwrap_or(masks[i].len());
            let ready = masks[i][..begins]
                .iter()
                .rev()
                .take(preparing(t.codec))
                .take_while(|&&k| k)
                .count();
            masks[i][..begins - ready].fill(false);
        }
        begin = Some(Begin {
            origin,
            at,
            video,
            shown,
        });
    }

    let mut dropped_tracks = Vec::new();
    let mut dropped_boxes = Vec::new();
    let mut copy_start = u64::MAX;
    let mut copy_end = 0u64;
    for (t, m) in tracks.iter().zip(&masks) {
        if !m.iter().any(|&k| k) {
            dropped_tracks.push(format!("track {} ({})", t.track_id, t.handler));
            continue;
        }
        // Every sample, not the first and the last: a damaged index can be out of order.
        for (s, _) in m.iter().enumerate().filter(|(_, k)| **k) {
            copy_start = copy_start.min(t.offsets[s]);
            copy_end = copy_end.max(t.offsets[s] + t.sizes[s] as u64);
        }
    }
    if copy_start >= copy_end {
        return Err("nothing to copy".into());
    }

    let ftyp = ftyp.unwrap_or_else(default_ftyp);
    let build = |delta: i64, dropped_boxes: &mut Vec<String>| -> Result<Atom, String> {
        rebuild_moov(moov, &tracks, &masks, delta, begin.as_ref(), dropped_boxes)
    };
    let probe = build(0, &mut Vec::new())?;
    let payload_at = ftyp.len() as u64 + probe.encoded_len() + 16;
    let delta = payload_at as i64 - copy_start as i64;
    let moov_out = build(delta, &mut dropped_boxes)?;
    dropped_boxes.sort();
    dropped_boxes.dedup();
    let video_kept = masks[video].iter().filter(|&&k| k).count();
    let ts = v.timescale.max(1) as f64;
    // The part before the first picture is not in the new file: it counts on its own.
    let mut before = 0.0;
    if begin.is_some() {
        before = v.seconds_of(first_picture);
        gaps.retain(|&(a, _)| a >= first_picture);
    }
    let start_frames = begin.as_ref().map_or(0, |_| first_picture);
    Ok(RemuxPlan {
        ftyp,
        moov: moov_out.to_bytes(),
        copy_start,
        copy_end,
        kept: tracks
            .iter()
            .zip(&masks)
            .map(|(t, m)| {
                (
                    t.track_id,
                    t.handler,
                    (0..m.len())
                        .filter(|&i| m[i])
                        .map(|i| t.samples_in(i) as usize)
                        .sum(),
                    t.samples_of(t.len()) as usize,
                )
            })
            .collect(),
        video_seconds_indexed: v.seconds_of(v.len()) - before,
        video_seconds_kept: video_end - before,
        video_frames_indexed: v.len() - start_frames,
        video_frames_kept: video_kept,
        video_frames_in_file: keep[video] - start_frames,
        dropped_gaps: gaps
            .iter()
            .map(|&(a, b)| DroppedGap {
                first: a,
                frames: b - a,
                start_seconds: v.duration_of(a) as f64 / ts - before,
                end_seconds: v.duration_of(b) as f64 / ts - before,
            })
            .collect(),
        dropped_tracks,
        dropped_boxes,
        unwrapped: tracks.iter().any(|t| t.wrapped),
        misplaced,
        start_seconds,
        start_frames,
        start_cut: before,
        first_kept: (tracks.iter().zip(&masks))
            .filter_map(|(t, m)| Some((t.track_id, m.iter().position(|&k| k)?)))
            .collect(),
    })
}

/// 1-based keyframe numbers from a `trak`'s `stss`; `None` when every sample is a keyframe.
fn sync_samples(trak: &Atom) -> Option<Vec<u32>> {
    let stss = trak
        .find(&[b"mdia", b"minf", b"stbl", b"stss"])?
        .payload()?;
    tables::parse_stss(stss).ok()
}

/// Clears the mask for every damaged frame and the frames that depend on it. Returns the
/// dropped runs as `[first, end)` sample ranges. `stands(key, i)`: picture `i`, stored behind the
/// keyframe `key` and shown before it, does not need the pictures before the keyframe.
fn drop_damaged_gops(
    t: &TrackTables,
    mask: &mut [bool],
    damaged: &[u32],
    sync: Option<&[u32]>,
    stands: &dyn Fn(usize, usize) -> bool,
) -> Vec<(usize, usize)> {
    let n = mask.len();
    let is_sync = |i: usize| sync.is_none_or(|s| s.binary_search(&(i as u32 + 1)).is_ok());
    let mut display = Vec::with_capacity(t.len());
    let mut dts = 0i64;
    for i in 0..t.len() {
        display.push(dts + t.composition.get(i).copied().unwrap_or(0));
        dts += t.durations[i] as i64;
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &d in damaged {
        let d = d as usize;
        if d >= n || runs.last().is_some_and(|&(_, e)| d < e) {
            continue;
        }
        let mut e = d + 1;
        if sync.is_some() {
            while e < n && !is_sync(e) {
                e += 1;
            }
            // Leading pictures of the next keyframe refer to the frames before it.
            if e < n {
                let mut j = e + 1;
                while j < n && display[j] < display[e] {
                    j += 1;
                }
                for (i, m) in mask.iter_mut().enumerate().take(j).skip(e + 1) {
                    *m &= stands(e, i);
                }
            }
        }
        for m in &mut mask[d..e] {
            *m = false;
        }
        match runs.last_mut() {
            Some((_, end)) if *end == d => *end = e,
            _ => runs.push((d, e)),
        }
    }
    runs
}

/// Copies the `moov` with every track cut to `keep[i]` samples and offsets moved by `delta`.
fn rebuild_moov(
    moov: &Atom,
    tracks: &[TrackTables],
    masks: &[Vec<bool>],
    delta: i64,
    begin: Option<&Begin>,
    dropped_boxes: &mut Vec<String>,
) -> Result<Atom, String> {
    let mvhd = moov
        .child(b"mvhd")
        .and_then(Atom::payload)
        .ok_or("no mvhd")?;
    let mut mvhd_h = TimedHeader::parse(mvhd, 4)?;
    let movie_ts = mvhd_h.timescale().max(1);
    let mut movie_duration = 0u64;
    let mut children = Vec::new();
    for (i, child) in moov.children().iter().enumerate() {
        if child.kind.0 != *b"trak" {
            if child.kind.0 != *b"mvhd" {
                children.push(child.clone());
            }
            continue;
        }
        let Some(ti) = tracks.iter().position(|t| t.moov_index == i) else {
            continue;
        };
        if !masks[ti].iter().any(|&k| k) {
            continue;
        }
        let (trak, dur) = cut_trak(
            child,
            &tracks[ti],
            &masks[ti],
            movie_ts,
            delta,
            begin.map(|b| (b.at[ti] - b.origin, if ti == b.video { b.shown } else { 0 })),
            dropped_boxes,
        )?;
        movie_duration = movie_duration.max(dur);
        children.push(trak);
    }
    mvhd_h.duration = movie_duration;
    children.insert(0, Atom::leaf(b"mvhd", mvhd_h.to_payload()));
    Ok(Atom::container(b"moov", children))
}

/// Builds the cut `trak` with the samples whose `mask` entry is true (samples past the end of
/// `mask` are left out). Returns it and its duration in the movie timescale. `from`: seconds
/// between the start of the new file and the first sample of the track, kept or not, when the new
/// file starts later than the old one; and the ticks by which its first picture is shown late.
fn cut_trak(
    src: &Atom,
    t: &TrackTables,
    mask: &[bool],
    movie_ts: u32,
    delta: i64,
    from: Option<(f64, i64)>,
    dropped_boxes: &mut Vec<String>,
) -> Result<(Atom, u64), String> {
    let kept: Vec<usize> = (0..mask.len()).filter(|&i| mask[i]).collect();
    let first = *kept.first().ok_or("no sample kept")?;
    // Each kept sample also covers the left-out samples after it (up to the next kept one).
    let mut durations = Vec::with_capacity(kept.len());
    for (k, &i) in kept.iter().enumerate() {
        // Left-out samples after the last kept one (inside the mask) are damaged ones: the
        // last kept sample holds over them too. Samples past the mask are cut off.
        let next = kept.get(k + 1).copied().unwrap_or(mask.len());
        let d: u64 = t.durations[i..next].iter().map(|&d| d as u64).sum();
        durations.push(d.min(u32::MAX as u64) as u32);
    }
    let lead = t.duration_of(first);
    let media_duration: u64 = durations.iter().map(|&d| d as u64).sum();
    let ts = t.timescale.max(1);
    // The track waits this long, or starts this many ticks inside its first sample.
    let (lead_movie, inside) = match from {
        None => (super::writer::rescale(lead, ts, movie_ts), 0),
        Some((from, _)) => {
            let wait = from + lead as f64 / ts as f64;
            (
                (wait.max(0.0) * movie_ts as f64).round() as u64,
                ((-wait).max(0.0) * ts as f64).round() as i64,
            )
        }
    };
    let inside_movie = super::writer::rescale(inside as u64, ts, movie_ts);
    let track_duration = (super::writer::rescale(media_duration, ts, movie_ts) + lead_movie)
        .saturating_sub(inside_movie);

    let tkhd = trak_header(src)?;
    let mut trak = src.clone();
    let tk = trak.find_mut(&[b"tkhd"]).ok_or("no tkhd")?;
    let mut h = tkhd;
    h.duration = track_duration;
    tk.body = Body::Leaf(h.to_payload());

    let mdhd = trak.find_mut(&[b"mdia", b"mdhd"]).ok_or("no mdhd")?;
    let mut h = TimedHeader::parse(mdhd.payload().unwrap_or_default(), 4)?;
    h.duration = media_duration;
    mdhd.body = Body::Leaf(h.to_payload());

    // A single edit covers the track; shorten it by exactly the media removed, keeping the
    // writer's own convention (B-frame shift, audio priming) for the rest. Samples left out at
    // the start become an empty edit, so the rest keep their place in time.
    let removed = t.duration_of(t.len()) - media_duration;
    let cut = super::writer::rescale(removed, ts, movie_ts);
    let shown = from.map_or(0, |f| f.1);
    let mut edits_kept = false;
    if let Some(elst) = trak.find_mut(&[b"edts", b"elst"]) {
        if let Some(p) = elst.payload() {
            // An old wait counts in `from`.
            let edit = if from.is_some() {
                waiting_edit(p).map(|e| (e.1, e.2))
            } else {
                single_edit(p)
            };
            if let Some((segment, media_time)) = edit {
                let seg = segment.saturating_sub(cut).saturating_sub(inside_movie);
                let media_time = media_time.saturating_add(inside).saturating_add(shown);
                *elst = if lead_movie > 0 {
                    build_elst_entries(&[(lead_movie, -1), (seg, media_time)])
                } else {
                    tables::build_elst(seg, media_time)
                };
            } else if lead_movie > 0 {
                dropped_boxes.push(format!("edit list (track {})", t.track_id));
            }
        }
        edits_kept = true;
    }
    if !edits_kept && (lead_movie > 0 || inside > 0 || shown > 0) {
        let pos = trak
            .children()
            .iter()
            .position(|a| a.kind.0 == *b"mdia")
            .unwrap_or(0);
        let media = super::writer::rescale(media_duration, ts, movie_ts);
        let media = (
            media.saturating_sub(inside_movie),
            inside.saturating_add(shown),
        );
        let edits = if lead_movie > 0 {
            vec![(lead_movie, -1), media]
        } else {
            vec![media]
        };
        let edts = Atom::container(b"edts", vec![build_elst_entries(&edits)]);
        trak.children_mut().insert(pos, edts);
    }

    let stbl = trak
        .find_mut(&[b"mdia", b"minf", b"stbl"])
        .ok_or("no stbl")?;
    let mut out = Vec::new();
    for a in stbl.children() {
        match &a.kind.0 {
            b"stsd" => out.push(a.clone()),
            b"stts" => out.push(match t.grouped {
                Some(g) => grouped_stts(t, g, &kept, &durations),
                None => cut_stts(&durations),
            }),
            b"ctts" => out.push(cut_runs(a, mask)?),
            // These name single samples, which a grouped track does not have.
            b"stss" | b"stps" | b"sdtp" | b"sbgp" if t.grouped.is_some() => {
                dropped_boxes.push(format!(
                    "{} (track {})",
                    String::from_utf8_lossy(&a.kind.0),
                    t.track_id
                ))
            }
            b"stss" | b"stps" => out.push(cut_sync(a, mask)?),
            b"sdtp" => out.push(cut_sdtp(a, mask)),
            b"sbgp" => match cut_sbgp(a, mask) {
                Some(cut) => out.push(cut),
                None => dropped_boxes.push(format!("sbgp (track {})", t.track_id)),
            },
            b"sgpd" => out.push(a.clone()),
            b"stsc" | b"stsz" | b"stz2" | b"stco" | b"co64" => {}
            other => dropped_boxes.push(format!(
                "{} (track {})",
                String::from_utf8_lossy(other),
                t.track_id
            )),
        }
    }
    // stsc, stsz, co64 rebuilt from the kept samples. A chunk ends where the original chunk
    // ends or where a left-out sample breaks it.
    let mut per_chunk: Vec<u32> = Vec::new();
    let mut chunks: Vec<(u64, u32)> = Vec::new();
    let mut prev: Option<usize> = None;
    for &i in &kept {
        let same = prev.is_some_and(|p| p + 1 == i && t.chunk_of[p] == t.chunk_of[i]);
        if same {
            *per_chunk.last_mut().unwrap() += t.samples_in(i);
        } else {
            per_chunk.push(t.samples_in(i));
            chunks.push((t.offsets[i], t.chunks[t.chunk_of[i] as usize].1));
        }
        prev = Some(i);
    }
    out.push(build_stsc_with_index(&per_chunk, &chunks));
    out.push(match t.grouped {
        Some(g) => {
            let mut p = Vec::new();
            p.put_u32(0);
            p.put_u32(g.size);
            p.put_u32(per_chunk.iter().sum());
            Atom::leaf(b"stsz", p)
        }
        None => {
            let sizes: Vec<u32> = kept.iter().map(|&i| t.sizes[i]).collect();
            sample_sizes(&sizes)
        }
    });
    let offsets = chunks
        .iter()
        .map(|&(o, _)| {
            u64::try_from(o as i64 + delta)
                .map_err(|_| "chunk offset before file start".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    out.push(tables::build_co64(&offsets));
    *stbl = Atom::container(b"stbl", out);
    Ok((trak, track_duration))
}

/// `stsz`: one size when all samples share it, else a list.
pub(super) fn sample_sizes(sizes: &[u32]) -> Atom {
    match sizes.split_first() {
        Some((&size, rest)) if size > 0 && rest.iter().all(|&s| s == size) => {
            tables::build_stsz_fixed(size, sizes.len() as u32)
        }
        _ => tables::build_stsz(sizes),
    }
}

fn trak_header(trak: &Atom) -> Result<TimedHeader, String> {
    TimedHeader::parse(
        trak.child(b"tkhd")
            .and_then(Atom::payload)
            .ok_or("no tkhd")?,
        8,
    )
}

/// `elst` with several edits: `(segment duration in the movie timescale, media time)`, where
/// media time -1 is an empty edit.
fn build_elst_entries(edits: &[(u64, i64)]) -> Atom {
    let v1 = edits
        .iter()
        .any(|&(d, m)| d > u32::MAX as u64 || m > i32::MAX as i64);
    let mut p = Vec::new();
    p.put_u32(if v1 { 1 << 24 } else { 0 });
    p.put_u32(edits.len() as u32);
    for &(d, m) in edits {
        if v1 {
            p.put_u64(d);
            p.put_u64(m as u64);
        } else {
            p.put_u32(d as u32);
            p.put_u32(m as i32 as u32);
        }
        p.put_u16(1);
        p.put_u16(0);
    }
    Atom::leaf(b"elst", p)
}

/// `(segment duration, media time)` of an edit list with exactly one edit.
pub(super) fn single_edit(p: &[u8]) -> Option<(u64, i64)> {
    let mut r = ByteReader::new(p);
    let version = r.u8().ok()?;
    r.skip(3).ok()?;
    if r.u32().ok()? != 1 {
        return None;
    }
    if version == 1 {
        Some((r.u64().ok()?, r.u64().ok()? as i64))
    } else {
        Some((r.u32().ok()? as u64, r.u32().ok()? as i32 as i64))
    }
}

/// An edit list that plays one stretch of the media, perhaps after a wait (empty edits): the wait and
/// the length in the movie timescale, and the media time.
fn waiting_edit(p: &[u8]) -> Option<(u64, u64, i64)> {
    let mut r = ByteReader::new(p);
    let version = r.u8().ok()?;
    r.skip(3).ok()?;
    let n = r.u32().ok()?;
    let mut wait = 0u64;
    for i in 1..=n.min(8) {
        let (length, time) = if version == 1 {
            (r.u64().ok()?, r.u64().ok()? as i64)
        } else {
            (r.u32().ok()? as u64, r.u32().ok()? as i32 as i64)
        };
        r.skip(4).ok()?;
        if time >= 0 {
            return (i == n).then_some((wait, length, time));
        }
        wait = wait.saturating_add(length);
    }
    None
}

/// How many packets a decoder of this sound needs before the first one it gives back unchanged.
fn preparing(codec: FourCC) -> usize {
    match &codec.0 {
        b"mp4a" | b".mp3" | b"ac-3" | b"ec-3" => 1,
        // 80 ms, in the usual packets of 20 ms.
        b"Opus" => 4,
        _ => 0,
    }
}

/// Whether the picture `i`, stored behind the keyframe `key` and shown before it, can be decoded without
/// the pictures before the keyframe.
fn stands_alone<R: ReadAt + ?Sized>(
    src: &R,
    moov: &Atom,
    t: &TrackTables,
    key: usize,
    i: usize,
) -> bool {
    use crate::diagnose::probe;
    let length = probe::sample_entry(&moov.children()[t.moov_index])
        .and_then(|e| probe::video_from_entry(t.codec, &e))
        .and_then(|f| f.nal_length_size)
        .unwrap_or(4) as usize;
    let kind = |i: usize, hevc| picture_kind(src, t.offsets[i], t.sizes[i] as u64, length, hevc);
    match &t.codec.0 {
        // Nothing behind an IDR picture builds on what is before it, whenever it is shown.
        b"avc1" | b"avc3" => kind(key, false) == Some(5),
        // RADL pictures need only the keyframe.
        b"hvc1" | b"hev1" => matches!(kind(i, true), Some(6 | 7)),
        _ => false,
    }
}

/// The type of the first unit (NAL) of a sample that holds a part of the picture.
fn picture_kind<R: ReadAt + ?Sized>(
    src: &R,
    offset: u64,
    size: u64,
    length: usize,
    hevc: bool,
) -> Option<u8> {
    let (mut at, end) = (offset, offset.checked_add(size)?);
    for _ in 0..32 {
        if at.saturating_add(length as u64) >= end {
            return None;
        }
        let b = src.read_vec(at, length + 1).ok()?;
        let (n, head) = (&b[..length], b[length]);
        let (kind, picture) = if hevc {
            (head >> 1 & 63, head >> 1 & 63 < 32)
        } else {
            (head & 31, matches!(head & 31, 1..=5))
        };
        if picture {
            return Some(kind);
        }
        let size = n.iter().fold(0u64, |a, &x| a << 8 | x as u64);
        at = at.checked_add(length as u64)?.checked_add(size)?;
    }
    None
}

/// How many ticks after the first picture kept is decoded a picture is shown, beyond what the edit
/// list takes off. Fragmented files often have no edit list, and their sound then starts too early.
fn shown_after(moov: &Atom, v: &TrackTables, mask: &[bool]) -> i64 {
    let edits = moov.children()[v.moov_index].find(&[b"edts", b"elst"]);
    let media_time = match edits.and_then(Atom::payload).map(waiting_edit) {
        Some(Some(e)) => e.2,
        // Edits that are kept as they are.
        Some(None) => return 0,
        None => 0,
    };
    let first = mask.iter().position(|&k| k).unwrap_or(0);
    let mut time = 0i64;
    (first..mask.len())
        .take(32)
        .filter_map(|i| {
            let shown = time.saturating_add(*v.composition.get(i)?);
            time = time.saturating_add(v.durations[i] as i64);
            mask[i].then_some(shown)
        })
        .min()
        .map_or(0, |t| t.saturating_sub(media_time).max(0))
}

/// Where a new file starts that begins later than the old one. Times in seconds of the old one.
struct Begin {
    origin: f64,
    /// When each track starts.
    at: Vec<f64>,
    video: usize,
    /// [`shown_after`]
    shown: i64,
}

fn movie_timescale(moov: &Atom) -> Result<u32, String> {
    let mvhd = moov
        .child(b"mvhd")
        .and_then(Atom::payload)
        .ok_or("no mvhd")?;
    Ok(TimedHeader::parse(mvhd, 4)?.timescale().max(1))
}

fn cut_stts(durations: &[u32]) -> Atom {
    stts_of(durations.iter().map(|&d| (1, d)))
}

/// The durations of a grouped track. The last sample of a group holds over what was left out
/// behind it.
fn grouped_stts(t: &TrackTables, g: Grouped, kept: &[usize], durations: &[u32]) -> Atom {
    stts_of(kept.iter().zip(durations).flat_map(|(&i, &all)| {
        let n = t.samples_in(i);
        let last = all.saturating_sub(g.duration * (n - 1));
        [(n - 1, g.duration), (1, last)]
    }))
}

fn stts_of(entries: impl Iterator<Item = (u32, u32)>) -> Atom {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for (n, d) in entries.filter(|e| e.0 > 0) {
        match runs.last_mut() {
            Some((c, last)) if *last == d && *c < u32::MAX - n => *c += n,
            _ => runs.push((n, d)),
        }
    }
    tables::build_stts(&runs)
}

/// Keeps the kept samples' entries of a run-length table of `(count, value)` (`ctts`).
fn cut_runs(a: &Atom, mask: &[bool]) -> Result<Atom, String> {
    let p = a.payload().ok_or("ctts is not a leaf")?;
    let mut r = ByteReader::new(p);
    let vf = r.u32()?;
    let entries = r.u32()?;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut i = 0usize;
    'outer: for _ in 0..entries {
        let count = r.u32()?;
        let value = r.u32()?;
        for _ in 0..count {
            if i >= mask.len() {
                break 'outer;
            }
            if mask[i] {
                match runs.last_mut() {
                    Some((c, v)) if *v == value => *c += 1,
                    _ => runs.push((1, value)),
                }
            }
            i += 1;
        }
    }
    let mut out = Vec::new();
    out.put_u32(vf);
    out.put_u32(runs.len() as u32);
    for (c, v) in runs {
        out.put_u32(c);
        out.put_u32(v);
    }
    Ok(Atom::leaf(&a.kind.0, out))
}

/// New 1-based numbers of the kept samples (0 for samples left out).
fn renumber(mask: &[bool]) -> Vec<u32> {
    let mut n = 0;
    mask.iter()
        .map(|&k| {
            if k {
                n += 1;
                n
            } else {
                0
            }
        })
        .collect()
}

/// Keeps the sync sample numbers of kept samples, renumbered.
fn cut_sync(a: &Atom, mask: &[bool]) -> Result<Atom, String> {
    let p = a.payload().ok_or("stss is not a leaf")?;
    let list = tables::parse_stss(p)?;
    let new = renumber(mask);
    let kept: Vec<u32> = list
        .into_iter()
        .filter_map(|s| new.get((s as usize).checked_sub(1)?).copied())
        .filter(|&s| s > 0)
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(&p[..4]);
    out.put_u32(kept.len() as u32);
    for s in kept {
        out.put_u32(s);
    }
    Ok(Atom::leaf(&a.kind.0, out))
}

/// Keeps the kept samples' entries of a sample-to-group box (`sbgp`).
fn cut_sbgp(a: &Atom, mask: &[bool]) -> Option<Atom> {
    let p = a.payload()?;
    let mut r = ByteReader::new(p);
    let vf = r.u32().ok()?;
    let head = if vf >> 24 == 1 { 12 } else { 8 };
    let mut r = ByteReader::new(p.get(head..)?);
    let entries = r.u32().ok()?;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut i = 0usize;
    'outer: for _ in 0..entries {
        let count = r.u32().ok()?;
        let index = r.u32().ok()?;
        for _ in 0..count {
            if i >= mask.len() {
                break 'outer;
            }
            if mask[i] {
                match runs.last_mut() {
                    Some((c, v)) if *v == index => *c += 1,
                    _ => runs.push((1, index)),
                }
            }
            i += 1;
        }
    }
    let mut out = p[..head].to_vec();
    out.put_u32(runs.len() as u32);
    for (c, v) in runs {
        out.put_u32(c);
        out.put_u32(v);
    }
    Some(Atom::leaf(b"sbgp", out))
}

/// `sdtp` holds one byte per sample after its 4-byte header.
fn cut_sdtp(a: &Atom, mask: &[bool]) -> Atom {
    let p = a.payload().unwrap_or_default();
    let mut out = p[..4.min(p.len())].to_vec();
    for (i, &k) in mask.iter().enumerate() {
        if k {
            if let Some(&b) = p.get(4 + i) {
                out.push(b);
            }
        }
    }
    Atom::leaf(b"sdtp", out)
}

/// `stsc` that keeps each chunk's sample description index.
fn build_stsc_with_index(per_chunk: &[u32], chunks: &[(u64, u32)]) -> Atom {
    let mut entries: Vec<(u32, u32, u32)> = Vec::new();
    for (i, (&n, &(_, sdi))) in per_chunk.iter().zip(chunks).enumerate() {
        if entries.last().map(|e| (e.1, e.2)) != Some((n, sdi)) {
            entries.push((i as u32 + 1, n, sdi));
        }
    }
    let mut p = Vec::new();
    p.put_u32(0);
    p.put_u32(entries.len() as u32);
    for (f, n, s) in entries {
        p.put_u32(f);
        p.put_u32(n);
        p.put_u32(s);
    }
    Atom::leaf(b"stsc", p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_offsets_past_4_gib() {
        let g = 1u64 << 32;
        let raw = [100, 2_000_000_000, 4_000_000_000, 50, 1_000_000];
        let (out, changed) = unwrap_offsets(&raw, 6 * (1 << 30));
        assert!(changed);
        assert_eq!(
            out,
            vec![100, 2_000_000_000, 4_000_000_000, g + 50, g + 1_000_000]
        );
        // Small files are never touched.
        let (same, changed) = unwrap_offsets(&raw, 1 << 30);
        assert!(!changed);
        assert_eq!(same, raw.to_vec());
    }

    fn tables(composition: Vec<i64>) -> TrackTables {
        let n = composition.len();
        TrackTables {
            moov_index: 0,
            track_id: 1,
            handler: FourCC::new(b"vide"),
            codec: FourCC::new(b"avc1"),
            timescale: 30,
            durations: vec![1; n],
            sizes: vec![10; n],
            offsets: (0..n as u64).map(|i| i * 10).collect(),
            chunk_of: vec![0; n],
            chunks: vec![(0, 1)],
            composition,
            offset_box: FourCC::new(b"co64"),
            wrapped: false,
            grouped: None,
        }
    }

    #[test]
    fn closed_prefix_skips_frames_shown_after_missing_ones() {
        // Decode order I P B B P B B (display 0 3 1 2 6 4 5), offsets shifted by 1.
        let t = tables(vec![1, 3, 0, 0, 3, 0, 0]);
        assert_eq!(t.closed_prefix(7), 7);
        assert_eq!(t.closed_prefix(6), 4);
        assert_eq!(t.closed_prefix(5), 4);
        assert_eq!(t.closed_prefix(4), 4);
        assert_eq!(t.closed_prefix(3), 1);
        assert_eq!(t.closed_prefix(2), 1);
        // No ctts: any cut is closed.
        assert_eq!(tables(Vec::new()).closed_prefix(3), 3);
    }

    #[test]
    fn pictures_that_need_only_the_keyframe_stay() {
        // Keyframes are samples 1 and 5; the sixth is shown before the fifth.
        let t = tables(vec![1, 1, 1, 1, 2, 0, 1]);
        for stands in [false, true] {
            let mut mask = vec![true; 7];
            drop_damaged_gops(&t, &mut mask, &[1], Some(&[1, 5]), &|key, i| {
                assert_eq!((key, i), (4, 5));
                stands
            });
            assert_eq!(mask, [true, false, false, false, true, stands, true]);
        }
    }

    #[test]
    fn the_type_of_a_picture_is_read_behind_its_other_units() {
        let unit = |head: u8, n: usize| {
            let mut b = (n as u32).to_be_bytes().to_vec();
            b.push(head);
            b.resize(4 + n, 0x55);
            b
        };
        // H.264: delimiter, message, IDR picture.
        let avc = [unit(9, 2), unit(6, 30), unit(0x65, 50)].concat();
        let kind = |b: &Vec<u8>, hevc| picture_kind(b, 0, b.len() as u64, 4, hevc);
        assert_eq!(kind(&avc, false), Some(5));
        // HEVC: delimiter, RADL picture.
        let hevc = [unit(35 << 1, 3), unit(7 << 1, 50)].concat();
        assert_eq!(kind(&hevc, true), Some(7));
        assert_eq!(kind(&vec![0; 40], false), None);
        assert_eq!(kind(&unit(9, 2), false), None);
    }

    #[test]
    fn damaged_frame_takes_its_gop_and_the_next_keyframes_leading_pictures() {
        // Decode order: I0 P1 B2 B3 | I4 B5 B6 P7 (I4 at 4; B5, B6 shown before I4).
        // Display:      0  3  1  2  |  6  4  5  9
        let mut t = tables(vec![0, 2, -1, -1, 2, -1, -1, 2]);
        t.durations = vec![1; 8];
        let mut mask = vec![true; 8];
        let runs = drop_damaged_gops(&t, &mut mask, &[1], Some(&[1, 5]), &|_, _| false);
        assert_eq!(runs, vec![(1, 4)]);
        assert_eq!(mask, [true, false, false, false, true, false, false, true]);
        // Without stss every frame is a keyframe: only the damaged one goes.
        let mut mask = vec![true; 8];
        drop_damaged_gops(&t, &mut mask, &[6], None, &|_, _| false);
        assert_eq!(mask.iter().filter(|&&k| !k).count(), 1);
    }

    #[test]
    fn kept_samples_keep_their_time() {
        let mask = [true, false, false, true, true];
        let sync = {
            let mut p = Vec::new();
            p.put_u32(0);
            p.put_u32(2);
            p.put_u32(1);
            p.put_u32(4);
            Atom::leaf(b"stss", p)
        };
        let cut = cut_sync(&sync, &mask).unwrap();
        assert_eq!(
            tables::parse_stss(cut.payload().unwrap()).unwrap(),
            vec![1, 2]
        );
        assert_eq!(renumber(&mask), vec![1, 0, 0, 2, 3]);
    }

    /// A file of some size; nothing in it is read.
    struct Sized(u64);

    impl ReadAt for Sized {
        fn size(&self) -> u64 {
            self.0
        }

        fn read_at(&self, _: &mut [u8], _: u64) -> std::io::Result<usize> {
            Ok(0)
        }
    }

    /// Two hours of 48 kHz sound are 346 million samples. The index of such a file is read, cut
    /// and written again without a table entry for each.
    /// ffmpeg and VLC take the size of a sample of `ipcm` sound from the table's one size for all.
    /// With a list of equal sizes they read nothing, and the sound is silent.
    #[test]
    fn equal_sizes_are_written_once() {
        let of = |sizes: &[u32]| sample_sizes(sizes).payload().unwrap().to_vec();
        assert_eq!(of(&[3; 1000]), [0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 3, 0xe8]);
        assert_eq!(of(&[3, 4]).len(), 20);
        assert_eq!(of(&[]), [0; 12]);
        // Empty samples have no size to share: 0 would announce a list.
        assert_eq!(of(&[0, 0]).len(), 20);
    }

    const RATE: u32 = 48_000;
    /// Where second `s` of [`film`] starts: one frame of 1,000 bytes, then a second of sound.
    fn second_at(s: u32) -> u64 {
        100 + s as u64 * (1000 + RATE as u64 * 4)
    }

    /// The index of a film with one picture in a second and uncompressed sound.
    fn film(seconds: u32) -> Atom {
        use crate::mp4::synth;
        let mut video = synth::video_trak(1, vec![0; 16], 25, 25, (64, 36));
        let mut sound = synth::pcm_trak(2, synth::PcmKind::Twos);
        let set = |trak: &mut Atom, count: u32, sizes: Atom, per_chunk: u32, first: u64| {
            let stbl = trak.find_mut(&[b"mdia", b"minf", b"stbl"]).unwrap();
            let offsets: Vec<u64> = (0..seconds).map(|s| second_at(s) + first).collect();
            let delta = count.div_ceil(seconds).min(1) * if first == 0 { 25 } else { 1 };
            let new = [
                tables::build_stts(&[(count, delta)]),
                tables::build_stsc(&vec![per_chunk; seconds as usize]),
                sizes,
                tables::build_co64(&offsets),
            ];
            let kinds: Vec<_> = new.iter().map(|a| a.kind).collect();
            stbl.children_mut()
                .retain(|a| a.kind.0 == *b"stsd" && !kinds.contains(&a.kind));
            stbl.children_mut().extend(new);
        };
        let one_size = |size: u32, count: u32| {
            let mut p = Vec::new();
            p.put_u32(0);
            p.put_u32(size);
            p.put_u32(count);
            Atom::leaf(b"stsz", p)
        };
        set(&mut video, seconds, one_size(1000, seconds), 1, 0);
        set(
            &mut sound,
            seconds * RATE,
            one_size(4, seconds * RATE),
            RATE,
            1000,
        );
        synth::movie(vec![video, sound]).unwrap()
    }

    #[test]
    fn hours_of_uncompressed_sound_are_cut_with_the_picture() {
        const SECONDS: u32 = 7200;
        let moov = film(SECONDS);
        let at = second_at;

        // Cut in the middle of the sound of second 5,000.
        let size = at(5000) + 1000 + 4 * 30_000;
        let t = read_track(2, &moov.children()[2], size).unwrap();
        assert_eq!(t.samples_of(t.len()), (SECONDS * RATE) as u64);
        assert_eq!(t.seconds_of(t.len()), SECONDS as f64);
        let within = t.samples_of(t.samples_within(size));
        assert!((5000 * RATE as u64 + 29_936..=5000 * RATE as u64 + 30_000).contains(&within));

        let plan = plan_remux(&Sized(size), None, &moov, size).unwrap();
        assert_eq!(plan.video_frames_kept, 5001);
        let out = atom_of(&plan.moov);
        let t = read_track(2, &out.children()[2], 0).unwrap();
        assert_eq!(t.samples_of(t.len()), within);
        assert_eq!(plan.kept[1].2 as u64, within);
        let delta = t.offsets[0] - (at(0) + 1000);
        assert_eq!(t.chunks.len(), 5001);
        assert_eq!(t.chunks[4000].0, at(4000) + 1000 + delta);
    }

    #[test]
    fn places_in_a_file_that_begins_later_count_from_its_start() {
        let mut moov = film(20);
        let size = second_at(20);
        let damaged = [(1, vec![0, 1, 2, 10, 11])];
        // The sound starts half a second before the picture.
        let starts = [(1, 0.5), (2, 0.0)];
        let plan =
            plan_remux_from_first_picture(&Sized(size), None, &moov, size, &damaged, &starts)
                .unwrap();
        assert_eq!(plan.start_frames, 3);
        let gap = &plan.dropped_gaps[0];
        assert_eq!((gap.start_seconds, gap.end_seconds), (7.0, 9.0));
        assert!(gap.end_seconds < plan.video_seconds_kept);

        // An edit list with a media time that nothing can be added to.
        for trak in moov.children_mut().iter_mut().skip(1) {
            let elst = build_elst_entries(&[(1000, i64::MAX)]);
            trak.children_mut()
                .insert(1, Atom::container(b"edts", vec![elst]));
        }
        let plan =
            plan_remux_from_first_picture(&Sized(size), None, &moov, size, &damaged, &starts);
        assert!(plan.is_ok(), "{plan:?}");
    }

    fn atom_of(bytes: &[u8]) -> Atom {
        crate::mp4::atom::parse_atoms(bytes).unwrap().remove(0)
    }

    #[test]
    fn stsc_keeps_partial_last_chunk() {
        let a = build_stsc_with_index(&[3, 3, 1], &[(0, 1), (10, 1), (20, 1)]);
        let e = tables::parse_stsc(a.payload().unwrap()).unwrap();
        assert_eq!(e, vec![(1, 3, 1), (3, 1, 1)]);
    }

    #[test]
    fn cuts_run_tables() {
        let mut p = Vec::new();
        p.put_u32(0);
        p.put_u32(2);
        p.put_u32(5);
        p.put_u32(1000);
        p.put_u32(5);
        p.put_u32(2000);
        let cut = cut_runs(&Atom::leaf(b"ctts", p), &[true; 7]).unwrap();
        let v = tables::parse_ctts(cut.payload().unwrap()).unwrap();
        assert_eq!(v, vec![1000, 1000, 1000, 1000, 1000, 2000, 2000]);
    }
}
