//! The scan loop. See `docs/design/generic-scan.md` for the algorithm in plain words.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Error, Result};

use super::aac::{self, AacConfig, FrameStart};
use super::aac_frame;
use super::audio::{self, Ac3Config, OpusConfig};
use super::entry::{MebxKeys, ScanKind};
use super::framed::VideoWalker;
use super::layout::LayoutModel;
use super::meta;
use super::video::{Au, VideoScanner};
use super::window::Window;
use super::{ScanOutput, ScannedSample};

/// Chunks looked ahead to confirm a chunk whose end cannot be checked on its own.
const VERIFY_DEPTH: u32 = 8;
/// Shortest AAC frame whose exact repeat right after it proves a frame boundary.
const AAC_REPEAT_MIN: usize = 16;
/// Most proposals one look-ahead may try, over all its levels. Without a cap the search is
/// exponential: up to `MAX_CANDIDATES` pairs per level, several proposals per pair, eight
/// levels. A DJI Osmo Pocket 3 file without an index (HEVC, AAC and two metadata tracks) ran
/// for minutes on 51 MB before this cap.
const VERIFY_BUDGET: u32 = 1024;
/// Look-ahead results remembered before the memo is cleared.
const VERIFY_MEMO_MAX: usize = 1 << 20;
/// Candidate (track, gap) pairs tried at one position.
const MAX_CANDIDATES: usize = 96;
/// Bytes per block in the PCM statistics walk.
const PCM_BLOCK: u64 = 8192;
/// Longest PCM chunk searched without a layout.
const MAX_PCM_CHUNK: u64 = 256 << 20;
/// Most samples kept (memory cap; far above any real recording).
const MAX_SAMPLES: usize = 60_000_000;
/// Most unassigned ranges kept separately; later ones are merged into the last one.
const MAX_UNASSIGNED: usize = 200_000;
/// Progress is reported at least this often (bytes).
const PROGRESS_STEP: u64 = 4 << 20;
/// Bytes read to find the end of a run of DJI protobuf records (a `dbgi` record is ~11 KB).
const DJI_READ: usize = 256 << 10;
/// Most protobuf record fields in one run.
const DJI_MAX_FIELDS: usize = 64;

/// Where a PCM chunk ends and why, when it ends here.
type PcmEnd = Option<(u64, Ending)>;

/// How an audio chunk ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ending {
    Video,
    Limit,
    Other,
    Open,
}

/// One candidate chunk of a non-video track.
#[derive(Clone, Debug)]
struct Proposal {
    track: usize,
    start: u64,
    end: u64,
    samples: Vec<(u64, u32)>,
    /// The chunk's end is confirmed by what follows it (a frame start, the data end).
    verified: bool,
    aac_last: Option<FrameStart>,
    tmcd_last: Option<u32>,
    /// A frame was found at this offset after the chunk (the bytes between are unassigned).
    then_video: Option<u64>,
}

/// What the header of a Canon group says about the samples behind it.
struct CanonGroup {
    kind: [u8; 4],
    /// Size of each sample, or 0 when they differ.
    fixed: u32,
    data: u64,
    end: u64,
}

enum Step {
    Video(u64),
    Chunk(Proposal),
    /// Recognized metadata no track can claim alone: the bytes up to here stay unassigned.
    Skip(u64),
    /// A container header (Canon `repi`) ends here; the previous track still applies.
    Header(u64),
}

pub struct Engine<'a, 'p> {
    w: Window<'a>,
    start: u64,
    limit: u64,
    kinds: Vec<ScanKind>,
    /// A DJI protobuf metadata track exists.
    dji: bool,
    layout: Option<&'a LayoutModel>,
    video: Option<(usize, VideoWalker)>,
    aac_prev: Vec<Option<FrameStart>>,
    /// Per track: sizes of the last accepted AAC frames ([`AAC_RECENT`] at most).
    aac_recent: Vec<std::collections::VecDeque<u32>>,
    tmcd_last: Vec<Option<u32>>,
    out: ScanOutput,
    orders: Vec<Option<(u32, i64)>>,
    vtypes: Vec<u8>,
    cancel: &'p AtomicBool,
    progress: &'p mut dyn FnMut(u64),
    next_progress: u64,
    resyncs: u64,
    /// A GoPro `fdsc` record just before this offset gave the size of the sample here.
    size_hint: Option<(u64, u32)>,
    /// Proposals the current look-ahead may still try ([`VERIFY_BUDGET`]).
    verify_budget: u32,
    /// Nesting depth of [`Engine::verify`]; the budget is reset only at the outermost call.
    verify_nesting: u32,
    /// Set when a look-ahead ran out of budget; such a result is not remembered.
    verify_exhausted: bool,
    /// Proposals tried by every look-ahead of this scan (`FOOTAGEFIX_SCAN_DEBUG`).
    lookahead_spent: u64,
    started: std::time::Instant,
    /// [`Engine::pcm_window`] results by (track, from, to, alignment); cleared when a
    /// sample is kept.
    pcm_window_memo: std::collections::HashMap<(usize, u64, u64, u64), PcmEnd>,
    /// [`Engine::pcm_block`] results by (track, position, length, first block); cleared when
    /// a sample is kept.
    pcm_block_memo: std::collections::HashMap<(usize, u64, u64, bool), (bool, PcmEnd)>,
    /// Per track: bytes and chunks recognized but left unassigned (samples that cannot be
    /// split: APAC, variable-rate Opus).
    opaque: Vec<(u64, u32)>,
    /// The last run of zero bytes measured: `[start, end)`.
    zero_run: Option<(u64, u64)>,
    /// Per track: a PCM chunk with sound (not all zero bytes) was found. From then on, zero
    /// blocks are damage or unwritten space, not silence.
    pcm_heard: Vec<bool>,
    /// The last group of uncompressed sound of a Canon recording: where it ends, and which of
    /// the sound tracks it belongs to (counted among the uncompressed ones).
    canon_sound: Option<(u64, usize)>,
    /// The recording holds such groups: every sound chunk has a header.
    canon_groups: bool,
    /// Look-ahead results by (end, track): `(true, d)` = confirmed with depth `d`,
    /// `(false, d)` = nothing found with depth `d`. The same position is asked about again
    /// and again while chunk ends are searched.
    verify_memo: std::collections::HashMap<(u64, usize), (bool, u32)>,
}

/// AAC frames remembered per track for the running median frame size.
const AAC_RECENT: usize = 64;

fn io_err(e: io::Error) -> Error {
    Error::io("cannot read the recording", e)
}

impl<'a, 'p> Engine<'a, 'p> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        w: Window<'a>,
        range: std::ops::Range<u64>,
        kinds: Vec<ScanKind>,
        layout: Option<&'a LayoutModel>,
        video: Option<(usize, VideoWalker)>,
        cancel: &'p AtomicBool,
        progress: &'p mut dyn FnMut(u64),
    ) -> Self {
        let n = kinds.len();
        Engine {
            w,
            start: range.start,
            limit: range.end,
            dji: kinds.iter().any(|k| matches!(k, ScanKind::DjiMeta)),
            kinds,
            layout,
            video,
            aac_prev: vec![None; n],
            aac_recent: vec![std::collections::VecDeque::new(); n],
            tmcd_last: vec![None; n],
            out: ScanOutput::default(),
            orders: Vec::new(),
            vtypes: Vec::new(),
            cancel,
            progress,
            next_progress: range.start,
            resyncs: 0,
            size_hint: None,
            verify_budget: VERIFY_BUDGET,
            verify_nesting: 0,
            verify_exhausted: false,
            lookahead_spent: 0,
            started: std::time::Instant::now(),
            pcm_window_memo: std::collections::HashMap::new(),
            pcm_block_memo: std::collections::HashMap::new(),
            opaque: vec![(0, 0); n],
            zero_run: None,
            pcm_heard: vec![false; n],
            canon_sound: None,
            canon_groups: false,
            verify_memo: std::collections::HashMap::new(),
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn report(&mut self, pos: u64) {
        if pos >= self.next_progress {
            (self.progress)(pos.min(self.limit) - self.start);
            self.next_progress = pos + PROGRESS_STEP;
        }
    }

    fn unassigned(&mut self, a: u64, b: u64) {
        if b <= a {
            return;
        }
        let u = &mut self.out.unassigned;
        let full = u.len() >= MAX_UNASSIGNED;
        if let Some(last) = u.last_mut() {
            if last.end == a || full {
                last.end = b.max(last.end);
                return;
            }
        }
        u.push(a..b);
    }

    fn push_sample(&mut self, s: ScannedSample) -> Result<()> {
        self.pcm_window_memo.clear();
        self.pcm_block_memo.clear();
        if self.out.samples.len() >= MAX_SAMPLES {
            return Err(Error::LayoutNotSupported {
                detail: "the recording holds implausibly many samples".into(),
            });
        }
        self.out.samples.push(s);
        Ok(())
    }

    fn video_index(&self) -> Option<usize> {
        self.video.as_ref().map(|v| v.0)
    }

    /// Whether a frame starts at `s`, tested at a candidate end inside an audio chunk. Many
    /// positions are tried there, so a bare header match is not enough: the frame must
    /// also be followed by something recognizable.
    fn video_ok_inside(&mut self, s: u64) -> io::Result<bool> {
        let Some((_, v)) = &self.video else {
            return Ok(false);
        };
        if s >= self.limit {
            return Ok(false);
        }
        let head = self.w.get(s, 8)?;
        if !v.prefilter(head) {
            return Ok(false);
        }
        let Some(p) = v.probe_here(&mut self.w, s, self.limit)? else {
            return Ok(false);
        };
        if p.score >= 4 {
            return Ok(true);
        }
        if p.score == 3 && !p.next_valid {
            return self.follows_known(p.vcl_end);
        }
        Ok(false)
    }

    /// Whether a frame starts at `s`.
    fn video_ok(&mut self, s: u64, predicted: bool) -> io::Result<bool> {
        let Some((_, v)) = &self.video else {
            return Ok(false);
        };
        if s >= self.limit {
            return Ok(false);
        }
        let head = self.w.get(s, 8)?;
        if !v.prefilter(head) {
            return Ok(false);
        }
        let Some(p) = v.probe_here(&mut self.w, s, self.limit)? else {
            return Ok(false);
        };
        if VideoScanner::accepts(&p, predicted) {
            return Ok(true);
        }
        // One point short in a blind search: a single-slice frame followed by audio or
        // metadata of a known kind is still convincing.
        if !predicted && p.score == 3 && !p.next_valid {
            return self.follows_known(p.vcl_end);
        }
        Ok(false)
    }

    /// True when a sample of one of the non-video tracks plausibly starts at `e`.
    fn follows_known(&mut self, e: u64) -> io::Result<bool> {
        if e >= self.limit {
            return Ok(true);
        }
        let head = self.w.get(e, 4096)?.to_vec();
        if meta::phone_records(&head).is_some() {
            return Ok(true);
        }
        for (t, k) in self.kinds.iter().enumerate() {
            let ok = match k {
                // The last frame seen may be far back; only the element type must agree.
                ScanKind::Aac(cfg) => {
                    aac::check_start(&head, cfg)
                        .is_some_and(|i| self.aac_prev[t].is_none_or(|p| p.element == i.element))
                        && aac_frame::frame_len(&head, cfg) != Err(aac_frame::Stop::Invalid)
                }
                ScanKind::Pcm { frame_bytes } => {
                    head.len() == 4096 && meta::pcm_like(&head, *frame_bytes)
                }
                ScanKind::Gpmd => meta::gpmd_start(&head),
                ScanKind::Rtmd => head.starts_with(&meta::RTMD_PREFIX),
                ScanKind::Fdsc => meta::fdsc_record(&head).is_some(),
                ScanKind::DjiMeta => meta::dji_records_at(&head),
                ScanKind::Mebx { keys } => {
                    !keys.is_empty() && meta::mebx_sample_len(&head, keys).is_some()
                }
                ScanKind::Ac3(cfg) => ac3_frame_ok(&head, cfg),
                // Only with the reference's lead bytes: a TOC byte alone fits almost anything.
                ScanKind::Opus(cfg) => {
                    self.layout.and_then(|l| l.tracks.get(t)).is_some_and(|tl| {
                        !tl.sample_lead.is_empty() && audio::opus_start(&head, cfg, &tl.sample_lead)
                    })
                }
                ScanKind::Apac => self.layout.and_then(|l| l.tracks.get(t)).is_some_and(|tl| {
                    head.len() >= 2 && tl.chunk_lead.contains(&[head[0], head[1]])
                }),
                _ => false,
            };
            if ok {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn at_payload_start(&self, prev: Option<usize>) -> bool {
        prev.is_none() && self.out.samples.is_empty() && self.layout.is_none()
    }

    /// (track, gap) pairs to try after a chunk of `prev`, most likely first.
    fn candidates(&self, prev: Option<usize>) -> Vec<(usize, u64)> {
        let mut v: Vec<(usize, u64)> = Vec::new();
        if let (None, Some((t, g))) = (prev, self.layout.and_then(|l| l.first)) {
            if t < self.kinds.len() {
                v.push((t, g));
            }
        }
        if let Some(l) = self.layout {
            for tr in l.after(prev) {
                if tr.to >= self.kinds.len() {
                    continue;
                }
                for &(g, _) in &tr.gaps {
                    v.push((tr.to, g));
                }
                if tr.gap_max.saturating_sub(tr.gap_min) <= 64 {
                    for g in tr.gap_min..=tr.gap_max {
                        if !v.contains(&(tr.to, g)) {
                            v.push((tr.to, g));
                        }
                    }
                }
            }
        }
        let mut order: Vec<usize> = Vec::new();
        if let Some(vi) = self.video_index() {
            order.push(vi);
        }
        // Writers put the single timecode sample first: try it before audio there.
        if self.at_payload_start(prev) {
            order
                .extend((0..self.kinds.len()).filter(|&i| matches!(self.kinds[i], ScanKind::Tmcd)));
        }
        let rest: Vec<usize> = (0..self.kinds.len())
            .filter(|i| !order.contains(i))
            .collect();
        order.extend(rest);
        for t in order {
            if matches!(self.kinds[t], ScanKind::Other) && self.layout.is_none() {
                continue;
            }
            if !v.contains(&(t, 0)) {
                v.push((t, 0));
            }
        }
        v.truncate(MAX_CANDIDATES);
        v
    }

    pub fn run(mut self) -> Result<ScanOutput> {
        let mut pos = self.start;
        let mut prev: Option<usize> = None;
        self.canon_groups = self.has_canon_sound().map_err(io_err)?;
        while pos < self.limit {
            if self.cancelled() {
                return Err(Error::Cancelled);
            }
            self.report(pos);
            if self.video.is_some() && self.video_ok(pos, true).map_err(io_err)? {
                let (vi, v) = self.video.as_mut().expect("checked");
                let vi = *vi;
                let run = v.walk_run(&mut self.w, pos, self.limit).map_err(io_err)?;
                if !run.aus.is_empty() {
                    for au in run.aus {
                        self.push_au(vi, au)?;
                    }
                    pos = run.end;
                    prev = Some(vi);
                    if run.truncated {
                        self.out.notes.push(format!(
                            "the data ends inside a video frame; the last {} bytes are incomplete",
                            self.limit - pos
                        ));
                        self.unassigned(pos, self.limit);
                        pos = self.limit;
                    }
                    continue;
                }
            }
            // Zero bytes that pad the last frame to an 8-byte boundary.
            if prev.is_some() && prev == self.video_index() {
                let (_, v) = self.video.as_ref().expect("video track");
                if let Some(z) = v.zero_pad(&mut self.w, pos, self.limit).map_err(io_err)? {
                    if self.video_ok(pos + z, true).map_err(io_err)? {
                        self.unassigned(pos, pos + z);
                        pos += z;
                        continue;
                    }
                }
            }
            if self.between_canon_groups(pos).map_err(io_err)? {
                let y = self.resync(pos + 1)?;
                self.unassigned(pos, y);
                if self.group_at(y).map_err(io_err)?.is_none() {
                    if let Some((_, v)) = self.video.as_mut() {
                        v.forget_continuity();
                    }
                }
                pos = y;
                prev = None;
                continue;
            }
            match self.explain_step(pos, prev).map_err(io_err)? {
                Some(Step::Video(s)) => {
                    self.unassigned(pos, s);
                    // The frame was confirmed at `s`; walk it next round.
                    let (vi, v) = self.video.as_mut().expect("video step needs video");
                    let vi = *vi;
                    let run = v.walk_run(&mut self.w, s, self.limit).map_err(io_err)?;
                    if run.aus.is_empty() {
                        let y = self.resync(s + 1)?;
                        self.unassigned(s, y);
                        pos = y;
                        prev = None;
                        continue;
                    }
                    for au in run.aus {
                        self.push_au(vi, au)?;
                    }
                    pos = run.end;
                    prev = Some(vi);
                    if run.truncated {
                        self.unassigned(pos, self.limit);
                        pos = self.limit;
                    }
                }
                Some(Step::Header(e)) => {
                    self.unassigned(pos, e);
                    pos = e;
                }
                Some(Step::Skip(e)) => {
                    self.unassigned(pos, e);
                    pos = e;
                    prev = None;
                }
                Some(Step::Chunk(p)) => {
                    self.unassigned(pos, p.start);
                    self.commit(&p)?;
                    pos = p.end;
                    prev = Some(p.track);
                    if let Some(v) = p.then_video {
                        self.unassigned(pos, v);
                        pos = v;
                    }
                }
                None => {
                    let y = self.resync(pos + 1)?;
                    if let Some(p) = self.seek_audio(pos, y).map_err(io_err)? {
                        self.unassigned(pos, p.start);
                        self.commit(&p)?;
                        pos = p.end;
                        prev = Some(p.track);
                        continue;
                    }
                    self.unassigned(pos, y);
                    if y < self.limit {
                        self.resyncs += 1;
                    }
                    if let Some((_, v)) = self.video.as_mut() {
                        v.forget_continuity();
                    }
                    pos = y;
                    prev = None;
                }
            }
        }
        (self.progress)(self.limit - self.start);
        self.finish()
    }

    fn push_au(&mut self, vi: usize, au: Au) -> Result<()> {
        self.pcm_window_memo.clear();
        self.pcm_block_memo.clear();
        self.orders.push(au.order);
        self.vtypes.push(au.nal_type);
        self.push_sample(ScannedSample {
            track: vi,
            offset: au.offset,
            size: au.size.min(u32::MAX as u64) as u32,
            keyframe: au.keyframe,
            pts_hint: None,
        })
    }

    fn commit(&mut self, p: &Proposal) -> Result<()> {
        if p.samples.is_empty() {
            // A chunk whose samples cannot be split: recognized, but left unassigned.
            self.unassigned(p.start, p.end);
            let o = &mut self.opaque[p.track];
            o.0 += p.end - p.start;
            o.1 += 1;
        }
        for &(off, size) in &p.samples {
            let keyframe = !self.kinds[p.track].is_video();
            self.push_sample(ScannedSample {
                track: p.track,
                offset: off,
                size,
                keyframe,
                pts_hint: None,
            })?;
        }
        if p.aac_last.is_some() {
            self.aac_prev[p.track] = p.aac_last;
            let r = &mut self.aac_recent[p.track];
            for &(_, size) in &p.samples {
                if r.len() == AAC_RECENT {
                    r.pop_front();
                }
                r.push_back(size);
            }
        }
        if matches!(self.kinds[p.track], ScanKind::Pcm { .. }) && !self.pcm_heard[p.track] {
            let n = (p.end - p.start).min(4096) as usize;
            if self
                .w
                .get(p.start, n)
                .map_err(io_err)?
                .iter()
                .any(|&b| b != 0)
            {
                self.pcm_heard[p.track] = true;
            }
        }
        if p.tmcd_last.is_some() {
            self.tmcd_last[p.track] = p.tmcd_last;
        }
        self.size_hint = None;
        if matches!(self.kinds[p.track], ScanKind::Fdsc) {
            let head = self.w.get(p.start, 16).map_err(io_err)?.to_vec();
            if let Some(size) = meta::fdsc_record(&head) {
                self.size_hint = Some((p.end, size));
            }
        }
        Ok(())
    }

    fn explain_step(&mut self, p: u64, prev: Option<usize>) -> io::Result<Option<Step>> {
        if let Some(step) = self.canon_group(p)? {
            return Ok(Some(step));
        }
        // Without a layout nothing predicts what follows a header: skip it first. With one,
        // the layout's gaps already count it.
        if self.layout.is_none() {
            if let Some(n) = meta::container_header(self.w.get(p, 20)?) {
                return Ok(Some(Step::Header((p + n as u64).min(self.limit))));
            }
        }
        // `mebx` items here: only a `mebx` track may explain them.
        if let Some(e) = self.mebx_run(p)? {
            for t in 0..self.kinds.len() {
                if matches!(self.kinds[t], ScanKind::Mebx { .. }) {
                    if let Some(prop) = self.propose(t, p)?.into_iter().next() {
                        if prop.verified || self.verify(prop.end, t, VERIFY_DEPTH)? {
                            return Ok(Some(Step::Chunk(prop)));
                        }
                    }
                }
            }
            return Ok(Some(Step::Skip(e)));
        }
        // The metadata of a Pixel phone gives its own length, whether the settings know of such a
        // track or not.
        if let Some(n) = self.phone_records(p)? {
            let track = self
                .kinds
                .iter()
                .position(|k| matches!(k, ScanKind::PhoneMeta));
            return Ok(Some(match track {
                Some(t) => Step::Chunk(phone_sample(t, p, n)),
                None => Step::Skip(p + n),
            }));
        }
        for (t, g) in self.candidates(prev) {
            let s = p + g;
            if s >= self.limit {
                continue;
            }
            if Some(t) == self.video_index() {
                if self.video_ok(s, true)? {
                    return Ok(Some(Step::Video(s)));
                }
                continue;
            }
            for prop in self.propose(t, s)? {
                if prop.verified || self.verify(prop.end, t, VERIFY_DEPTH)? {
                    return Ok(Some(Step::Chunk(prop)));
                }
            }
        }
        // DJI protobuf records no candidate explains (several such tracks and no layout to
        // tell them apart): skip the whole run. Its bytes must never reach the AAC search.
        if self.kinds.iter().any(|k| matches!(k, ScanKind::DjiMeta)) {
            let data = self.w.get(p, DJI_READ)?.to_vec();
            if let Some(&e) = meta::dji_record_ends(&data, DJI_MAX_FIELDS).last() {
                return Ok(Some(Step::Skip((p + e as u64).min(self.limit))));
            }
        }
        // A GoPro record announced a sample that no track takes (telemetry the clip did not have):
        // step over it.
        if let Some((at, size)) = self.size_hint {
            let e = p + size as u64;
            if at == p && self.fdsc_at(e)? {
                return Ok(Some(Step::Skip(e)));
            }
        }
        // A Canon `repi` group header no candidate explains: skip it, its samples follow.
        if let Some(n) = meta::container_header(self.w.get(p, 20)?) {
            return Ok(Some(Step::Header((p + n as u64).min(self.limit))));
        }
        Ok(None)
    }

    /// A Canon recording with uncompressed sound says where each group of samples ends and what it
    /// holds. Sound has no other mark: the chunks of four mono tracks lie side by side and look
    /// alike. Pictures and AAC sound explain themselves and are left to the scan. A layout learned
    /// from another recording is no better: its groups can be of another length.
    fn canon_group(&mut self, p: u64) -> io::Result<Option<Step>> {
        let pcm: Vec<(usize, u64)> = self
            .kinds
            .iter()
            .enumerate()
            .filter_map(|(i, k)| match k {
                ScanKind::Pcm { frame_bytes } => Some((i, *frame_bytes as u64)),
                _ => None,
            })
            .collect();
        if pcm.is_empty() {
            return Ok(None);
        }
        let Some(g) = self.group_at(p)? else {
            return Ok(None);
        };
        match &g.kind {
            b"vide" | b"aac " | b"mp4a" => return Ok(None),
            b"lpcm" => {}
            _ => {
                if !self.group_ends(g.end)? {
                    return Ok(None);
                }
                for t in 0..self.kinds.len() {
                    if self.kinds[t].is_video() || matches!(self.kinds[t], ScanKind::Pcm { .. }) {
                        continue;
                    }
                    let whole = |c: &Proposal| c.start == g.data && c.end == g.end;
                    if let Some(c) = self.propose(t, g.data)?.into_iter().find(whole) {
                        return Ok(Some(Step::Chunk(c)));
                    }
                }
                return Ok(Some(Step::Skip(g.end)));
            }
        }
        let cut = g.end > self.limit;
        if !cut && !self.group_ends(g.end)? {
            return Ok(None);
        }
        let nth = match self.canon_sound {
            Some((end, n)) if end == p => n + 1,
            _ => {
                // The first of a row, or the first one left of it behind a damaged place: the
                // last of a row is always the last track.
                let mut row = 1;
                let mut at = g.end;
                while row < pcm.len() {
                    match self.group_at(at)? {
                        Some(next) if next.kind == *b"lpcm" => at = next.end,
                        _ => break,
                    }
                    row += 1;
                }
                if at >= self.limit { 0 } else { pcm.len() - row }
            }
        };
        let end = g.end.min(self.limit);
        self.canon_sound = Some((end, nth));
        let Some(&(track, frame)) = pcm.get(nth) else {
            return Ok(Some(Step::Skip(end)));
        };
        // Sound of another kind than the settings say: no track for it.
        if g.fixed as u64 % frame != 0 || (g.fixed < 64 && g.fixed as u64 != frame) {
            return Ok(None);
        }
        let len = (end - g.data) / frame * frame;
        if len == 0 {
            return Ok(Some(Step::Skip(end)));
        }
        Ok(Some(Step::Chunk(Proposal {
            track,
            start: g.data,
            end: g.data + len,
            samples: vec![(g.data, len as u32)],
            verified: true,
            aac_last: None,
            tmcd_last: None,
            then_video: None,
        })))
    }

    /// True between the groups of a Canon recording with uncompressed sound. Nothing there is
    /// sound, however much it looks like it: the next frame or the next group is what counts.
    fn between_canon_groups(&mut self, p: u64) -> io::Result<bool> {
        Ok(self.canon_groups && self.group_at(p)?.is_none())
    }

    /// Looks for the first group of uncompressed sound. A long interval of pictures can come
    /// before it.
    fn has_canon_sound(&mut self) -> io::Result<bool> {
        const FAR: u64 = 64 << 20;
        const PART: u64 = 1 << 20;
        let pcm = |k: &ScanKind| matches!(k, ScanKind::Pcm { .. });
        if !self.kinds.iter().any(pcm) || self.kinds.iter().any(|k| matches!(k, ScanKind::Aac(_))) {
            return Ok(false);
        }
        let end = self.limit.min(self.start.saturating_add(FAR));
        let mut at = self.start;
        while at < end {
            let b = self.w.get(at, (PART + 20) as usize)?;
            let here = b.windows(20).any(|h| {
                h[0] == b'r' && meta::repi_group(h).is_some_and(|g| g.0 == *b"lpcm" && g.2 > 0)
            });
            if here {
                return Ok(true);
            }
            at += PART;
        }
        Ok(false)
    }

    /// The Canon group whose header is at `p`.
    fn group_at(&mut self, p: u64) -> io::Result<Option<CanonGroup>> {
        let Some((kind, header, fixed, n)) = meta::repi_group(self.w.get(p, 20)?) else {
            return Ok(None);
        };
        let data = p + header as u64;
        let len = if fixed > 0 {
            fixed as u64 * n as u64
        } else {
            let sizes = self.w.get(p, header)?;
            if sizes.len() < header {
                return Ok(None);
            }
            sizes[20..]
                .chunks_exact(4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64)
                .sum()
        };
        if data >= self.limit || len > u32::MAX as u64 {
            return Ok(None);
        }
        Ok(Some(CanonGroup {
            kind,
            fixed,
            data,
            end: data + len,
        }))
    }

    /// True when a Canon group can end at `e`: the next one, a frame or the end follows.
    fn group_ends(&mut self, e: u64) -> io::Result<bool> {
        Ok(e == self.limit
            || (e < self.limit && (self.next_group(e)?.is_some() || self.video_ok(e, true)?)))
    }

    /// The next Canon group header, at `p` or a little after it.
    fn next_group(&mut self, p: u64) -> io::Result<Option<u64>> {
        const NEAR: u64 = 4096;
        let n = self.limit.saturating_sub(p).min(NEAR) as usize;
        let b = self.w.get(p, n)?;
        Ok((0..b.len())
            .find(|&i| b[i..].starts_with(b"repi") && meta::repi_header(&b[i..]).is_some())
            .map(|i| p + i as u64))
    }

    /// Length of a Pixel phone's metadata at `p` ([`meta::phone_records`]).
    fn phone_records(&mut self, p: u64) -> io::Result<Option<u64>> {
        let n = self.limit.saturating_sub(p).min(1024) as usize;
        let data = self.w.get(p, n)?;
        Ok(meta::phone_records(&data[..n.min(data.len())]).map(|n| n as u64))
    }

    /// Looks a little past unknown bytes, and before the next frame at `stop`, for an audio
    /// chunk that confirms itself (an AAC chain or a GPMF record).
    fn seek_audio(&mut self, p: u64, stop: u64) -> io::Result<Option<Proposal>> {
        // Phones put a second of their own metadata before each second of sound. Far from the
        // start, only several whole AAC frames in a row count.
        const NEAR: u64 = 4096;
        const FAR: u64 = 512 << 10;
        const ROW: usize = 8;
        let aac: Vec<(usize, AacConfig)> = self
            .kinds
            .iter()
            .enumerate()
            .filter_map(|(i, k)| match k {
                ScanKind::Aac(c) => Some((i, c.clone())),
                _ => None,
            })
            .collect();
        let gpmd = self.kinds.iter().position(|k| matches!(k, ScanKind::Gpmd));
        let ac3: Vec<(usize, Ac3Config)> = self
            .kinds
            .iter()
            .enumerate()
            .filter_map(|(i, k)| match k {
                ScanKind::Ac3(c) => Some((i, *c)),
                _ => None,
            })
            .collect();
        if aac.is_empty() && gpmd.is_none() && ac3.is_empty() {
            return Ok(None);
        }
        // Zero padding first (some cameras pad every frame to a slot): the window starts
        // after it.
        let from = p;
        let mut p = p;
        while p < stop {
            let b = self.w.get(p, (stop - p).min(1 << 16) as usize)?;
            let z = b.iter().take_while(|&&x| x == 0).count() as u64;
            p += z;
            if z < b.len() as u64 || b.is_empty() {
                break;
            }
        }
        // The search below starts one byte after `p`: start it at the first non-zero byte.
        let p = if p > from { p - 1 } else { p };
        // Only up to the next frame found: a chain must not start inside it or cross it.
        let exact = aac.iter().any(|(_, c)| aac_frame::supported(c));
        let end = (p + if exact { FAR } else { NEAR }).min(stop);
        if end <= p + 1 {
            return Ok(None);
        }
        let buf = self.w.get(p, (end - p + 96) as usize)?.to_vec();
        for i in 1..(end - p) as usize {
            let q = p + i as u64;
            let b = &buf[i..];
            let near = (i as u64) < NEAR;
            // DJI protobuf records from here on: a chain must not start inside them.
            if self.dji && meta::dji_records_at(b) {
                break;
            }
            if let Some(t) = gpmd.filter(|_| near) {
                if meta::gpmd_start(b) {
                    if let Some(prop) = self.propose_gpmd(t, q)?.into_iter().next() {
                        if prop.end <= stop {
                            return Ok(Some(prop));
                        }
                    }
                }
            }
            for (t, cfg) in &ac3 {
                if !near || audio::ac3_header(b, cfg).is_none() {
                    continue;
                }
                if let Some(prop) = self.propose_ac3(*t, q, cfg)?.into_iter().next() {
                    if prop.end <= stop {
                        return Ok(Some(prop));
                    }
                }
            }
            for (t, cfg) in &aac {
                if !(near || aac_frame::supported(cfg)) || aac::check_start(b, cfg).is_none() {
                    continue;
                }
                if let Some(prop) = self.propose_aac(*t, q, cfg)?.into_iter().next() {
                    if prop.verified && prop.end <= stop && (near || prop.samples.len() >= ROW) {
                        return Ok(Some(prop));
                    }
                }
            }
        }
        Ok(None)
    }

    /// True when a frame that the end of the data cuts starts at `e`.
    fn video_cut(&mut self, e: u64) -> io::Result<bool> {
        match &self.video {
            Some((_, v)) if e < self.limit => v.cut_at(&mut self.w, e, self.limit),
            _ => Ok(false),
        }
    }

    /// True when something valid follows a chunk of `t` that ends at `e`. Gives up (false)
    /// when the look-ahead has spent its [`VERIFY_BUDGET`].
    fn verify(&mut self, e: u64, t: usize, depth: u32) -> io::Result<bool> {
        match self.verify_memo.get(&(e, t)) {
            Some(&(true, d)) if d <= depth => return Ok(true),
            Some(&(false, d)) if d >= depth => return Ok(false),
            _ => {}
        }
        let outer = self.verify_nesting == 0;
        if outer {
            self.verify_budget = VERIFY_BUDGET;
            self.verify_exhausted = false;
        }
        self.verify_nesting += 1;
        let r = self.verify_inner(e, t, depth);
        self.verify_nesting -= 1;
        let r = r?;
        if r || !self.verify_exhausted {
            if self.verify_memo.len() >= VERIFY_MEMO_MAX {
                self.verify_memo.clear();
            }
            self.verify_memo.insert((e, t), (r, depth));
        }
        Ok(r)
    }

    fn verify_inner(&mut self, e: u64, t: usize, depth: u32) -> io::Result<bool> {
        if e == self.limit {
            return Ok(true);
        }
        if e > self.limit {
            return Ok(false);
        }
        // A DJI protobuf record is a signature of its own, even when the tracks it may belong
        // to cannot be told apart.
        if self.dji && meta::dji_records_at(self.w.get(e, 4096)?) {
            return Ok(true);
        }
        for (t2, g) in self.candidates(Some(t)) {
            let s = e + g;
            if s > self.limit {
                continue;
            }
            if Some(t2) == self.video_index() {
                // A frame starts here, or one that the end of the data cuts.
                if self.video_ok(s, true)? || self.video_cut(s)? {
                    return Ok(true);
                }
                continue;
            }
            if depth == 0 {
                continue;
            }
            if self.verify_budget == 0 {
                self.verify_exhausted = true;
                continue;
            }
            self.verify_budget -= 1;
            self.lookahead_spent += 1;
            for prop in self.propose(t2, s)? {
                if prop.verified || self.verify(prop.end, t2, depth - 1)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn propose(&mut self, t: usize, s: u64) -> io::Result<Vec<Proposal>> {
        let kind = self.kinds[t].clone();
        if let Some(p) = self.propose_hinted(t, s, &kind)? {
            return Ok(vec![p]);
        }
        match kind {
            ScanKind::Video { .. } | ScanKind::Framed { .. } => Ok(Vec::new()),
            ScanKind::Aac(cfg) => self.propose_aac(t, s, &cfg),
            ScanKind::Pcm { frame_bytes } => self.propose_pcm(t, s, frame_bytes as u64),
            ScanKind::Gpmd => self.propose_gpmd(t, s),
            ScanKind::Fdsc => self.propose_fdsc(t, s),
            ScanKind::DjiMeta => self.propose_dji(t, s),
            ScanKind::PhoneMeta => Ok(self
                .phone_records(s)?
                .map(|n| phone_sample(t, s, n))
                .into_iter()
                .collect()),
            ScanKind::Mebx { keys } => self.propose_mebx(t, s, &keys),
            ScanKind::Ac3(cfg) => self.propose_ac3(t, s, &cfg),
            ScanKind::Opus(cfg) => self.propose_opus(t, s, &cfg),
            ScanKind::Apac => self.propose_opaque(t, s),
            ScanKind::Tmcd | ScanKind::Rtmd | ScanKind::Other => self.propose_fixed(t, s, &kind),
        }
    }

    /// A sample whose size a GoPro `fdsc` record announced. The record vouches for the
    /// size; the sample's own start must still fit its track.
    fn propose_hinted(
        &mut self,
        t: usize,
        s: u64,
        kind: &ScanKind,
    ) -> io::Result<Option<Proposal>> {
        let Some((at, size)) = self.size_hint else {
            return Ok(None);
        };
        if at != s || s + size as u64 > self.limit {
            return Ok(None);
        }
        let head = self.w.get(s, 96.min(size as usize))?.to_vec();
        let mut aac_last = None;
        let fits = match kind {
            ScanKind::Aac(cfg) => {
                aac_last = aac::check_start(&head, cfg);
                aac_last.is_some() && size as u64 <= self.aac_max(t, cfg)
            }
            ScanKind::Tmcd => size == 4,
            ScanKind::Gpmd => meta::gpmd_start(&head),
            ScanKind::Rtmd => head.starts_with(&meta::RTMD_PREFIX),
            ScanKind::DjiMeta => meta::dji_records_at(&head),
            ScanKind::Mebx { keys } => {
                let d = self.w.get(s, size as usize)?;
                meta::mebx_sample_len(d, keys) == Some(size as usize)
            }
            _ => false,
        };
        if !fits {
            return Ok(None);
        }
        Ok(Some(Proposal {
            track: t,
            start: s,
            end: s + size as u64,
            samples: vec![(s, size)],
            verified: true,
            aac_last,
            tmcd_last: None,
            then_video: None,
        }))
    }

    // ----- AAC ---------------------------------------------------------------------------

    fn propose_aac(&mut self, t: usize, s: u64, cfg: &AacConfig) -> io::Result<Vec<Proposal>> {
        if aac_frame::supported(cfg) {
            return self.propose_aac_exact(t, s, cfg);
        }
        // Frames found so far: (start, end, start info, where the end search resumes when
        // this frame's end has to be re-chosen).
        let mut frames: Vec<(u64, u64, FrameStart)> = Vec::new();
        let mut best: Vec<(u64, u64, FrameStart)> = Vec::new();
        let mut p = s;
        let mut resume = 0u64;
        let mut ending = Ending::Open;
        let max = self.aac_max(t, cfg);
        let mut backtracks = 0;
        for _ in 0..200_000 {
            if p >= self.limit {
                ending = Ending::Limit;
                break;
            }
            let head = self.w.get(p, 96)?.to_vec();
            // Another track's sample starts here: the chunk ends.
            if !frames.is_empty() && self.other_start(t, &head) {
                ending = Ending::Other;
                break;
            }
            // Inside a chunk every frame must continue the one before. The first frame of a
            // chunk is not held to the previous chunk: a wrong frame there would otherwise
            // block the rest of the stream.
            let prev = frames.last().map(|f| f.2);
            let info = aac::check_start(&head, cfg)
                .filter(|i| prev.is_none_or(|pr| aac::continuity(&pr, i) > -10));
            let running = self.aac_running(t, &frames);
            let found = match info {
                Some(info) => self
                    .aac_frame_end(t, p, &info, max, cfg, resume, running)?
                    .map(|e| (info, e)),
                None => None,
            };
            match found {
                Some((info, (q, ev))) => {
                    if std::env::var_os("FOOTAGEFIX_SCAN_TRACE").is_some() {
                        eprintln!("aac frame {p}..{q} {ev:?} {info:?}");
                    }
                    frames.push((p, q, info));
                    p = q;
                    resume = 0;
                    if ev != Ending::Open {
                        ending = ev;
                        break;
                    }
                }
                None => {
                    // Dead end: the last boundary may have been a chance match. Search for
                    // that frame's end again beyond it. The chain that reached furthest is
                    // kept: junk after good frames is a dead end too.
                    let reach = frames.last().map_or(0, |f| f.1);
                    if reach > best.last().map_or(0, |f: &(u64, u64, FrameStart)| f.1) {
                        best = frames.clone();
                    }
                    if backtracks >= 16 || frames.is_empty() {
                        break;
                    }
                    let (fs, fe, _) = frames.pop().expect("not empty");
                    backtracks += 1;
                    p = fs;
                    resume = fe + 1;
                }
            }
        }
        // A long chain is trusted over the shorter reach that backtracking found.
        if ending == Ending::Open
            && best.len() >= 4
            && best.last().map(|f| f.1) > frames.last().map(|f| f.1)
        {
            frames = best;
        }
        if frames.is_empty() {
            return Ok(Vec::new());
        }
        let frames = self.aac_resplit(t, cfg, frames)?;
        let mut frames: Vec<(u64, u32, FrameStart)> = frames
            .into_iter()
            .map(|(a, b, i)| (a, (b - a) as u32, i))
            .collect();
        // A frame that ends exactly at the end of the data may be cut short there: keep it
        // only when its size is ordinary for this stream.
        if ending == Ending::Limit {
            if let Some(&(_, size, _)) = frames.last() {
                let sizes: Vec<(u64, u32)> = frames.iter().map(|f| (f.0, f.1)).collect();
                let typical = self.aac_typical(t, &sizes);
                if (size as f64) < typical * 0.5 || (size as f64) > typical * 2.0 {
                    frames.pop();
                    if frames.is_empty() {
                        return Ok(Vec::new());
                    }
                }
            }
        }
        let end = frames.last().map(|&(o, s, _)| o + s as u64).unwrap_or(s);
        let last = frames.last().map(|f| f.2);
        Ok(vec![Proposal {
            track: t,
            start: s,
            end,
            samples: frames.iter().map(|f| (f.0, f.1)).collect(),
            // A chain of frames that confirm each other is evidence on its own even when what
            // follows it cannot be recognized.
            verified: matches!(ending, Ending::Video | Ending::Limit) || frames.len() >= 2,
            aac_last: last,
            tmcd_last: None,
            then_video: None,
        }])
    }

    /// A chunk of AAC LC frames, each read to its last bit ([`aac_frame`]): no frame end is
    /// searched or guessed. A frame that cannot be read to its end (damaged, or cut by the end
    /// of the data) ends the chunk before it.
    fn propose_aac_exact(
        &mut self,
        t: usize,
        s: u64,
        cfg: &AacConfig,
    ) -> io::Result<Vec<Proposal>> {
        let max = cfg.max_frame_bytes() as u64;
        let mut samples: Vec<(u64, u32)> = Vec::new();
        let mut last: Option<FrameStart> = None;
        let mut confirmed = false;
        let mut p = s;
        while p < self.limit && !self.cancelled() {
            let n = max.min(self.limit - p) as usize;
            let buf = self.w.get(p, n)?;
            let Some(info) = aac::check_start(buf, cfg)
                .filter(|i| last.is_none_or(|pr| aac::continuity(&pr, i) > -10))
            else {
                break;
            };
            let Ok(len) = aac_frame::frame_len(buf, cfg) else {
                break;
            };
            samples.push((p, len as u32));
            last = Some(info);
            p += len as u64;
            // Another track or a box: the chunk ends, whatever the bytes also look like.
            confirmed = p == self.limit
                || self.video_ok_inside(p)?
                || self.video_cut(p)?
                || self.phone_records(p)?.is_some();
            if confirmed {
                break;
            }
            let head = self.w.get(p, 96)?.to_vec();
            if self.other_start(t, &head) || zero_padding(&head) {
                break;
            }
        }
        if samples.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![Proposal {
            track: t,
            start: s,
            end: p,
            // Two frames in a row, each complete, are evidence on their own.
            verified: confirmed || samples.len() >= 2,
            samples,
            aac_last: last,
            tmcd_last: None,
            then_video: None,
        }])
    }

    fn aac_max(&self, t: usize, cfg: &AacConfig) -> u64 {
        let spec = cfg.max_frame_bytes() as u64;
        match self.layout.and_then(|l| l.tracks.get(t)) {
            Some(tl) if tl.max_sample > 0 => spec.min(tl.max_sample as u64 * 3).max(64),
            _ => spec,
        }
    }

    /// The frame size range of a constant-bit-rate AAC track. It needs a reference layout.
    /// A layout whose frame sizes vary by at most 1/32 gives the range. Otherwise the `esds`
    /// size (±2 bytes of rounding) is used, but only when the layout agrees with it.
    ///
    /// Writers declare a constant rate for streams that are not constant: Apple for its
    /// variable-rate AAC, DJI for modes whose frames vary by a few percent. The `esds`
    /// alone is therefore never trusted.
    fn aac_cbr_sizes(&self, t: usize, cfg: &AacConfig) -> Option<(u64, u64)> {
        let tl = self
            .layout
            .and_then(|l| l.tracks.get(t))
            .filter(|tl| tl.samples >= 16)?;
        let (lo, hi) = (tl.min_sample as u64, tl.max_sample as u64);
        // A reference whose frames are already tight is exact: Canon declares 682 bytes and
        // writes 675 to 676.
        if lo >= 16 && hi - lo <= (hi / 32).max(2) {
            return Some((lo, hi));
        }
        match cfg.cbr_frame_bytes {
            // The reference agrees: its mean frame is the declared size (within 2 %) and its
            // frames spread by at most 10 % of the mean. Apple declares a constant rate for
            // variable-rate streams, and some DJI modes vary by up to 60 %: a frame shorter
            // than the declared size is then often followed by a protobuf record, and
            // positions inside that record look like record starts too.
            Some(b)
                if (tl.mean_sample - b as f64).abs() <= (b as f64 * 0.02).max(2.0)
                    && (hi - lo) as f64 <= tl.mean_sample * 0.1 =>
            {
                Some((b.saturating_sub(2) as u64, b as u64 + 2))
            }
            _ => None,
        }
    }

    /// The reference's mean frame size when its encoder is rate-controlled (even its
    /// smallest frame is at least half the mean: DJI). `None` for variable-rate encoders.
    fn aac_rate_mean(&self, t: usize) -> Option<f64> {
        let tl = self.layout.and_then(|l| l.tracks.get(t))?;
        (tl.samples >= 32 && tl.min_sample >= 64 && tl.min_sample as f64 >= tl.mean_sample / 2.0)
            .then_some(tl.mean_sample)
    }

    /// Smallest plausible frame: half the reference's smallest when even its smallest frame
    /// is at least half the mean (a rate-controlled encoder that never writes small frames:
    /// DJI). Variable-rate encoders write tiny frames for silence, so no bound is set for
    /// them.
    fn aac_min_size(&self, t: usize) -> u64 {
        match self.layout.and_then(|l| l.tracks.get(t)) {
            Some(tl)
                if tl.samples >= 32
                    && tl.min_sample >= 64
                    && tl.min_sample as f64 >= tl.mean_sample / 2.0 =>
            {
                tl.min_sample as u64 / 2
            }
            _ => 4,
        }
    }

    fn aac_typical(&self, t: usize, frames: &[(u64, u32)]) -> f64 {
        if let Some(tl) = self.layout.and_then(|l| l.tracks.get(t)) {
            if tl.mean_sample > 0.0 {
                return tl.mean_sample;
            }
        }
        let n = frames.len().saturating_sub(1);
        if n == 0 {
            return frames.first().map_or(1.0, |f| f.1 as f64);
        }
        frames[..n].iter().map(|f| f.1 as f64).sum::<f64>() / n as f64
    }

    /// Splits again a frame that is oversized for the stream, together with the frame before
    /// it. A chance boundary inside a frame often makes the next "frame" swallow the rest of it
    /// and the frames after (281 + 323 + 322 bytes read as 215 + 711). Every split of the pair's
    /// bytes at a valid end followed by a valid frame start is scored by how far each frame's
    /// size is from the running median (squared log ratio); a split that costs less than half
    /// of the found one replaces it.
    fn aac_resplit(
        &mut self,
        t: usize,
        cfg: &AacConfig,
        frames: Vec<(u64, u64, FrameStart)>,
    ) -> io::Result<Vec<(u64, u64, FrameStart)>> {
        let Some(m) = self.aac_running(t, &frames) else {
            return Ok(frames);
        };
        let cost = |n: u64| ((n.max(1) as f64) / m).ln().powi(2);
        let mut out: Vec<(u64, u64, FrameStart)> = Vec::with_capacity(frames.len());
        for f in frames {
            let n = f.1 - f.0;
            let Some(prev) = out.last().copied().filter(|_| n as f64 > m * 1.5) else {
                out.push(f);
                continue;
            };
            let (a, b) = (prev.0, f.1);
            let len = (b - a) as usize;
            if len > 8 * m as usize + 64 {
                out.push(f);
                continue;
            }
            let buf = self.w.get(a, len + 96)?.to_vec();
            // Positions where a frame may start: the pair's start and every valid end that a
            // valid frame start follows.
            let mut pos: Vec<(usize, Option<FrameStart>)> = vec![(0, Some(prev.2))];
            for i in 2..len {
                if aac::end_ok(buf[i - 2], buf[i - 1]) {
                    if let Some(st) = aac::check_start(&buf[i..], cfg) {
                        pos.push((i, Some(st)));
                    }
                }
            }
            pos.push((len, None));
            // Least cost to reach each position, and from where.
            let k = pos.len();
            let mut best = vec![(f64::INFINITY, usize::MAX); k];
            best[0] = (0.0, usize::MAX);
            for j in 1..k {
                for i in 0..j {
                    let size = (pos[j].0 - pos[i].0) as u64;
                    if best[i].0.is_infinite() || (size as f64) < m / 4.0 || size as f64 > m * 2.0 {
                        continue;
                    }
                    // Each frame must continue the one before it.
                    if let (Some(x), Some(y)) = (pos[i].1, pos[j].1) {
                        if aac::continuity(&x, &y) < 3 {
                            continue;
                        }
                    }
                    let c = best[i].0 + cost(size);
                    if c < best[j].0 {
                        best[j] = (c, i);
                    }
                }
            }
            let found = cost(prev.1 - prev.0) + cost(n);
            if best[k - 1].0 < found / 2.0 {
                let mut path = vec![k - 1];
                while let Some(&j) = path.last() {
                    if best[j].1 == usize::MAX {
                        break;
                    }
                    path.push(best[j].1);
                }
                path.reverse();
                out.pop();
                for w in path.windows(2) {
                    let (i, j) = (w[0], w[1]);
                    let st = pos[i].1.unwrap_or(prev.2);
                    out.push((a + pos[i].0 as u64, a + pos[j].0 as u64, st));
                }
            } else {
                out.push(f);
            }
        }
        Ok(out)
    }

    /// The median size of the last [`AAC_RECENT`] frames of track `t`, from earlier chunks and
    /// the chain being built. `None` with fewer than 16 frames.
    fn aac_running(&self, t: usize, chain: &[(u64, u64, FrameStart)]) -> Option<f64> {
        let mut v: Vec<u32> = self.aac_recent[t].iter().copied().collect();
        v.extend(chain.iter().map(|f| (f.1 - f.0) as u32));
        if v.len() > AAC_RECENT {
            v.drain(..v.len() - AAC_RECENT);
        }
        if v.len() < 16 {
            return None;
        }
        v.sort_unstable();
        Some(v[v.len() / 2] as f64)
    }

    /// Finds where the AAC frame starting at `p` ends. Returns the end and what follows it
    /// (`Open` = another frame of the same stream).
    ///
    /// `running` is the median size of recent frames ([`Engine::aac_running`]). A frame end
    /// found below a quarter of it is often a chance match: the end marker and a valid frame
    /// start both occur by chance inside a frame about once in several thousand frames. The
    /// search then goes on to twice the median, and an end that is also confirmed and is
    /// within half to twice the median wins.
    #[allow(clippy::too_many_arguments)]
    fn aac_frame_end(
        &mut self,
        t: usize,
        p: u64,
        info: &FrameStart,
        max: u64,
        cfg: &AacConfig,
        resume: u64,
        running: Option<f64>,
    ) -> io::Result<Option<(u64, Ending)>> {
        let hi = (p + max).min(self.limit);
        let lo = (p + self.aac_min_size(t)).max(resume);
        if lo > hi {
            return Ok(None);
        }
        let buf = self.w.get(p, (hi - p + 96) as usize)?.to_vec();
        let video_gaps: Vec<u64> = self
            .candidates(Some(t))
            .into_iter()
            .filter(|&(t2, g)| Some(t2) == self.video_index() && g > 0)
            .map(|(_, g)| g)
            .take(8)
            .collect();
        // A constant-bit-rate stream (from the `esds`, or a reference whose frames all have
        // nearly the same size): the frame end at that size comes first, when what follows
        // confirms it. Chance boundaries inside the frame are skipped.
        let sizes = self.aac_cbr_sizes(t, cfg);
        if let Some((a, b)) = sizes {
            for q in (p + a).max(lo)..=(p + b).min(hi) {
                let i = (q - p) as usize;
                if i < 2 || i > buf.len() || !aac::end_ok(buf[i - 2], buf[i - 1]) {
                    continue;
                }
                if q == self.limit {
                    return Ok(Some((q, Ending::Limit)));
                }
                if self.video_ok_inside(q)? {
                    return Ok(Some((q, Ending::Video)));
                }
                if self.dji && meta::dji_records_at(&buf[i..]) {
                    return Ok(Some((q, Ending::Other)));
                }
                if aac::check_start(&buf[i..], cfg).is_some_and(|n| aac::continuity(info, &n) >= 3)
                {
                    return Ok(Some((q, Ending::Open)));
                }
                if self.other_start(t, &buf[i..]) {
                    return Ok(Some((q, Ending::Other)));
                }
                // A track without a signature (Canon's 4-byte `tmcd`) between this frame and
                // the video: the reference's gap before video, or a chunk the layout places.
                for &g in &video_gaps {
                    if self.video_ok_inside(q + g)? {
                        return Ok(Some((q, Ending::Video)));
                    }
                }
                if self.layout.is_some() && self.verify_other(q, t)? {
                    return Ok(Some((q, Ending::Other)));
                }
            }
        }
        let mut fallback: Option<(u64, Ending)> = None;
        let mut gap_end: Option<(u64, Ending)> = None;
        // A confirmed end that is suspiciously small for the stream (see above).
        let mut early: Option<(u64, Ending)> = None;
        let ordinary = |q: u64| {
            running.is_none_or(|m| {
                let n = (q - p) as f64;
                n >= m / 2.0 && n <= m * 2.0
            })
        };
        let tiny = |q: u64| running.is_some_and(|m| ((q - p) as f64) < m / 4.0);
        // A rate-controlled stream: every confirmed end is collected and the one whose frame
        // size is closest to the reference's mean wins (a chance boundary early inside a
        // frame is confirmed by a chance frame start just as well).
        let mean = self.aac_rate_mean(t);
        let mut confirmed: Vec<(u64, Ending)> = Vec::new();
        let pick = |c: &[(u64, Ending)], m: f64| {
            c.iter()
                .min_by(|a, b| {
                    let d = |q: u64| ((q - p) as f64 - m).abs();
                    d(a.0).total_cmp(&d(b.0))
                })
                .copied()
        };
        for q in lo..=hi {
            if let (Some(e), Some(m)) = (early, running) {
                if (q - p) as f64 > m * 2.0 {
                    return Ok(Some(e));
                }
            }
            let i = (q - p) as usize;
            if i < 2 || i > buf.len() || !aac::end_ok(buf[i - 2], buf[i - 1]) {
                continue;
            }
            // Structure ends the frame for sure; no later end is possible.
            let structural = if q == self.limit {
                Some(Ending::Limit)
            } else if self.video_ok_inside(q)?
                || match &self.video {
                    Some((_, v)) => v.cut_at(&mut self.w, q, self.limit)?,
                    None => false,
                }
            {
                Some(Ending::Video)
            } else if self.dji && meta::dji_records_at(&buf[i..])
                || meta::container_header(&buf[i..]).is_some()
                || zero_padding(&buf[i..])
            {
                // A DJI protobuf record, a box written into the media data (iPhone
                // `hoov`, `moof`, `mdat`) or zero padding is never AAC: the frame ends
                // before it.
                Some(Ending::Other)
            } else {
                None
            };
            if let Some(ev) = structural {
                if let Some(e) = early.filter(|_| !ordinary(q)) {
                    return Ok(Some(e));
                }
                return Ok(match mean {
                    Some(m) => {
                        confirmed.push((q, ev));
                        pick(&confirmed, m)
                    }
                    None => Some((q, ev)),
                });
            }
            if let Some(next) = aac::check_start(&buf[i..], cfg) {
                if aac::continuity(info, &next) >= 3 {
                    // The same bytes again right after this end: two identical frames (an
                    // encoder's priming frames, or digital silence). Never one frame, even
                    // when the pair's size is closer to the mean: one sample holding two
                    // frames decodes as two, and the timestamps after it repeat.
                    if i >= AAC_REPEAT_MIN && buf.get(i..2 * i).is_some_and(|b| b == &buf[..i]) {
                        return Ok(Some((q, Ending::Open)));
                    }
                    if mean.is_some() {
                        confirmed.push((q, Ending::Open));
                        continue;
                    }
                    if early.is_some() {
                        if ordinary(q) {
                            return Ok(Some((q, Ending::Open)));
                        }
                        continue;
                    }
                    if tiny(q) {
                        early = Some((q, Ending::Open));
                        continue;
                    }
                    return Ok(Some((q, Ending::Open)));
                }
                if fallback.is_none() {
                    fallback = Some((q, Ending::Open));
                }
                continue;
            }
            // A frame after the gap the reference leaves before video. Taken only when no
            // frame that continues this one starts later: the gap's bytes are unknown, and
            // a long one can hold the true end of this frame.
            if gap_end.is_none() {
                for &g in &video_gaps {
                    if self.video_ok_inside(q + g)? {
                        gap_end = Some((q, Ending::Video));
                        break;
                    }
                }
                if gap_end.is_some() {
                    continue;
                }
            }
            if fallback.is_none() && self.other_start(t, &buf[i..]) {
                fallback = Some((q, Ending::Other));
            }
        }
        if let (Some(m), false) = (mean, confirmed.is_empty()) {
            return Ok(pick(&confirmed, m));
        }
        if early.is_some() {
            return Ok(early);
        }
        if gap_end.is_some() {
            return Ok(gap_end);
        }
        if fallback.is_some() {
            return Ok(fallback);
        }
        // Second pass: the frame may be followed by a track without a signature, placed by
        // the layout.
        for q in lo..=hi {
            let i = (q - p) as usize;
            if i < 2 || i > buf.len() || !aac::end_ok(buf[i - 2], buf[i - 1]) {
                continue;
            }
            if self.layout.is_some() && self.verify_other(q, t)? {
                return Ok(Some((q, Ending::Other)));
            }
        }
        Ok(None)
    }

    /// True when a chunk of a track other than `t` and other than video, placed by the
    /// layout, starts at `e` and is itself confirmed.
    fn verify_other(&mut self, e: u64, t: usize) -> io::Result<bool> {
        for (t2, g) in self.candidates(Some(t)) {
            if t2 == t || Some(t2) == self.video_index() {
                continue;
            }
            if matches!(self.kinds[t2], ScanKind::Aac(_)) {
                continue;
            }
            for prop in self.propose(t2, e + g)? {
                if prop.verified || self.verify(prop.end, t2, 2)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// True when `data` starts with the signature of a track other than `t`.
    fn other_start(&self, t: usize, data: &[u8]) -> bool {
        meta::container_header(data).is_some()
            || self.kinds.iter().enumerate().any(|(i, k)| {
                i != t
                    && match k {
                        ScanKind::Gpmd => meta::gpmd_start(data),
                        ScanKind::Rtmd => data.starts_with(&meta::RTMD_PREFIX),
                        ScanKind::Fdsc => meta::fdsc_record(data).is_some(),
                        ScanKind::DjiMeta => meta::dji_records_at(data),
                        ScanKind::Mebx { keys } => {
                            !keys.is_empty() && meta::mebx_sample_len(data, keys).is_some()
                        }
                        ScanKind::Ac3(cfg) => ac3_frame_ok(data, cfg),
                        _ => false,
                    }
            })
    }

    // ----- PCM ---------------------------------------------------------------------------

    fn propose_pcm(&mut self, t: usize, s: u64, fb: u64) -> io::Result<Vec<Proposal>> {
        // Sony's camera data is no sound, however smooth it is.
        if super::rsv::starts(self.w.get(s, 12)?) {
            return Ok(Vec::new());
        }
        let mut out: Vec<Proposal> = Vec::new();
        let mk = |start: u64, end: u64, verified: bool, then_video: Option<u64>| Proposal {
            track: t,
            start,
            end,
            samples: vec![(start, (end - start) as u32)],
            verified,
            aac_last: None,
            tmcd_last: None,
            then_video,
        };
        let tl = self
            .layout
            .and_then(|l| l.tracks.get(t))
            .filter(|tl| tl.runs > 0);
        // Without a layout, chunks of two PCM tracks look the same: which one a chunk
        // belongs to cannot be known, so none is claimed.
        if tl.is_none()
            && self
                .kinds
                .iter()
                .filter(|k| matches!(k, ScanKind::Pcm { .. }))
                .count()
                > 1
        {
            return Ok(out);
        }
        // A frame starts here: not audio, however much its bytes look like it (smooth ProRes
        // pictures pass the audio statistics).
        if self.video.is_some() && self.video_ok(s, true)? {
            return Ok(out);
        }
        if let Some(tl) = tl {
            for &(bytes, _) in &tl.run_bytes {
                if bytes == 0 || bytes % fb != 0 || bytes > u32::MAX as u64 {
                    continue;
                }
                let e = s + bytes;
                if e > self.limit {
                    continue;
                }
                let sample = self.w.get(s, bytes.min(PCM_BLOCK * 2) as usize)?;
                if !meta::pcm_like(sample, fb as u32) {
                    continue;
                }
                if self.pcm_heard[t] && self.all_zero_probes(s, e)? {
                    continue;
                }
                out.push(mk(s, e, false, None));
            }
        }
        // Without a layout, bytes that do not look like audio before the chunk are left
        // out (vendor headers, padding).
        let start = if tl.is_none() {
            match self.pcm_start(s, fb)? {
                Some(x) => x,
                None => return Ok(out),
            }
        } else {
            s
        };
        // With a layout, a chunk at most twice the reference's longest: a longer run of
        // audio-like bytes is something else (a zeroed block after silent audio).
        let longest = tl.and_then(|tl| tl.run_bytes.iter().map(|r| r.0).max());
        if let Some((e, ending)) = self.pcm_edge(t, start, fb)? {
            let end = start + (e - start) / fb * fb;
            let too_long = longest.is_some_and(|m| end - start > m.saturating_mul(2));
            if end > start
                && !too_long
                && !out.iter().any(|p| p.end == end)
                && end - start <= u32::MAX as u64
            {
                let then = (ending == Ending::Video && e != end).then_some(e);
                let verified = matches!(ending, Ending::Video | Ending::Limit);
                // One PCM track: audio that runs up to a frame is one chunk. It goes before
                // the layout's sizes, which can chain through a long chunk when the reference
                // has only a few chunks of different sizes. (With several PCM tracks the
                // run can hold chunks of all of them, so the layout decides.)
                let single = self
                    .kinds
                    .iter()
                    .filter(|k| matches!(k, ScanKind::Pcm { .. }))
                    .count()
                    == 1;
                let p = mk(start, end, verified, then);
                // A chunk of a length the reference knows, with a frame right after it, is no
                // accident. The start found by looking at every byte can be one.
                let mut known = None;
                if ending == Ending::Video && single {
                    for (i, q) in out.iter().enumerate() {
                        if self.video_ok(q.end, true)? {
                            known = Some(i);
                            break;
                        }
                    }
                }
                if let Some(i) = known {
                    let mut q = out.remove(i);
                    q.verified = true;
                    out.insert(0, q);
                    out.push(p);
                } else if verified && single {
                    out.insert(0, p);
                } else {
                    out.push(p);
                }
            }
        }
        Ok(out)
    }

    /// First position at or after `s` (in whole PCM frames) where audio-like bytes begin,
    /// looking at most a few blocks ahead.
    fn pcm_start(&mut self, s: u64, fb: u64) -> io::Result<Option<u64>> {
        const WIN: u64 = 512;
        let win = WIN.div_ceil(fb) * fb;
        let mut p = s;
        // Timecode counters look like quiet audio: skip a run of them.
        if self.kinds.iter().any(|k| matches!(k, ScanKind::Tmcd)) {
            let d = self.w.get(s, 4096)?.to_vec();
            for off in 0..d.len().saturating_sub(32) {
                if meta::tmcd_run(&d[off..off + 32]) {
                    let mut e = off + 32;
                    while e + 4 <= d.len() && meta::tmcd_run(&d[e - 4..e + 4]) {
                        e += 4;
                    }
                    p = s + (e as u64).div_ceil(fb) * fb;
                    break;
                }
            }
        }
        let stop = (s + 4 * PCM_BLOCK).min(self.limit);
        while p + win <= stop {
            let d = self.w.get(p, (win * 4) as usize)?;
            if d.len() as u64 >= win * 4 && meta::pcm_like(d, fb as u32) {
                // Refine: the first small window that looks like audio.
                let mut q = p;
                while q + win <= p + win * 4 {
                    let d = self.w.get(q, win as usize)?;
                    if meta::pcm_like(d, fb as u32) {
                        return Ok(Some(q));
                    }
                    q += fb;
                }
                return Ok(Some(p));
            }
            p += win;
        }
        Ok(None)
    }

    /// Walks PCM from `s` block by block until the statistics stop looking like audio, then
    /// looks for a frame start around that point (at every byte: vendor headers can sit
    /// between the audio and the next frame).
    fn pcm_edge(&mut self, t: usize, s: u64, fb: u64) -> io::Result<Option<(u64, Ending)>> {
        let block = PCM_BLOCK.div_ceil(fb) * fb;
        let max_len = match self.layout.and_then(|l| l.tracks.get(t)) {
            Some(tl) if !tl.run_bytes.is_empty() => {
                // Twice the reference's longest chunk: `propose_pcm` refuses longer ones.
                let m = tl.run_bytes.iter().map(|r| r.0).max().unwrap_or(0);
                (m * 2 + block).clamp(block * 4, MAX_PCM_CHUNK)
            }
            _ => MAX_PCM_CHUNK,
        };
        // A chunk must start with audio-like bytes.
        let probe = (1536u64.div_ceil(fb) * fb).min(self.limit - s);
        let first = self.w.get(s, probe as usize)?;
        if probe >= fb * 64 && !meta::pcm_like(first, fb as u32) {
            return Ok(None);
        }
        let mut pos = s;
        let mut searched_to = s;
        loop {
            if self.cancelled() {
                return Ok(None);
            }
            if pos >= self.limit {
                let e = s + (self.limit - s) / fb * fb;
                return Ok((e > s).then_some((e, Ending::Limit)));
            }
            if pos - s > max_len {
                return Ok(None);
            }
            // Zero bytes always look like quiet audio and hide nothing: skip whole zero
            // blocks at once (the last one is checked as usual).
            let z = self.zero_blocks(pos, block, max_len + 1 - (pos - s))?;
            if z > 1 && self.pcm_heard[t] {
                // Sound before, zeros now: the chunk ended (damage or unwritten space).
                return Ok((pos > s).then_some((pos, Ending::Other)));
            }
            if z > 1 {
                pos += (z - 1) * block;
                continue;
            }
            let n = block.min(self.limit - pos);
            let key = (t, pos, n, pos == s);
            let (like, found) = match self.pcm_block_memo.get(&key) {
                Some(&r) => r,
                None => {
                    let r = self.pcm_block(pos, n, block, fb, pos == s)?;
                    if self.pcm_block_memo.len() >= VERIFY_MEMO_MAX {
                        self.pcm_block_memo.clear();
                    }
                    self.pcm_block_memo.insert(key, r);
                    r
                }
            };
            if found.is_some() {
                return Ok(found);
            }
            if !like {
                let from = pos.saturating_sub(block).max(s + fb).max(searched_to);
                let to = (pos + 2 * block).min(self.limit);
                let key = (t, from, to, s % fb);
                let found = match self.pcm_window_memo.get(&key) {
                    Some(&r) => r,
                    None => {
                        let r = self.pcm_window(t, s, fb, from, to)?;
                        if self.pcm_window_memo.len() >= VERIFY_MEMO_MAX {
                            self.pcm_window_memo.clear();
                        }
                        self.pcm_window_memo.insert(key, r);
                        r
                    }
                };
                if found.is_some() {
                    return Ok(found);
                }
                searched_to = to + 1;
            }
            pos += block;
        }
    }

    /// One block of a PCM chunk: whether it looks like audio, and where the chunk ends inside
    /// it (a run of metadata items, timecode counters or a small frame start). It depends
    /// only on the bytes and the block's place, so [`Engine::pcm_edge`] remembers it until
    /// the next sample is kept.
    fn pcm_block(
        &mut self,
        pos: u64,
        n: u64,
        block: u64,
        fb: u64,
        first: bool,
    ) -> io::Result<(bool, Option<(u64, Ending)>)> {
        let data = self.w.get(pos, n as usize)?;
        let like = n == block && meta::pcm_like(data, fb as u32);
        if like
            && self
                .kinds
                .iter()
                .any(|k| matches!(k, ScanKind::Mebx { .. }))
        {
            // A run of metadata items inside audio-like bytes ends the chunk.
            let mut i = if first { fb } else { 0 };
            while i < n {
                let e = pos + i;
                if let Some(r) = self.mebx_run(e)? {
                    if r - e >= 64 {
                        return Ok((like, Some((e, Ending::Other))));
                    }
                }
                i += fb;
            }
        }
        if like && self.kinds.iter().any(|k| matches!(k, ScanKind::Tmcd)) {
            // Timecode counters inside audio-like bytes end the chunk.
            let buf = self.w.get(pos, (n + 32) as usize)?.to_vec();
            let from = if first { fb } else { 0 };
            let mut i = from as usize;
            while i < n as usize {
                if meta::counters_at(&buf[i..]) {
                    return Ok((like, Some((pos + i as u64, Ending::Other))));
                }
                i += fb as usize;
            }
        }
        if let (true, Some((_, v))) = (like, &self.video) {
            // A few small frames can hide in a block that still looks like audio: any
            // frame start that passes the blind test ends the chunk.
            let buf = self.w.get(pos, (n + 16) as usize)?.to_vec();
            let from = if first { fb } else { 0 };
            for i in from as usize..n as usize {
                if !v.prefilter(&buf[i..]) {
                    continue;
                }
                // Only small frames can hide there: a long one would have made the
                // block stop looking like audio.
                let q = pos + i as u64;
                // ProRes frames carry `icpf` and their size: a frame of any size counts
                // (smooth pictures can make ProRes blocks look like quiet audio).
                let framed = matches!(v, VideoWalker::Framed(_));
                let hit = v.probe_here(&mut self.w, q, self.limit)?.is_some_and(|p| {
                    VideoScanner::accepts(&p, false) && (framed || p.vcl_end - q <= 1 << 16)
                });
                if hit {
                    return Ok((like, Some((q, Ending::Video))));
                }
            }
        }
        Ok((like, None))
    }

    /// Where a PCM chunk that stopped looking like audio ends: the first frame start, other
    /// track's sample or timecode in `[from, to]`. `None`: nothing there. The answer depends
    /// only on the bytes, the chunk's alignment (`s % fb`) and what the scan has kept so far,
    /// so [`Engine::pcm_edge`] remembers it until the next sample is kept.
    fn pcm_window(
        &mut self,
        t: usize,
        s: u64,
        fb: u64,
        from: u64,
        to: u64,
    ) -> io::Result<Option<(u64, Ending)>> {
        let mut e = from;
        // A frame start whose chain continues wins at once; a weaker one only if
        // nothing better follows in the window (a chance match inside the audio
        // must not end the chunk early).
        let mut weak: Option<u64> = None;
        // Sixteen-bit sound holds the start of a frame by chance now and then, with a length far
        // beyond any frame of this recording: that one is taken last of all.
        let mut huge: Option<u64> = None;
        while e <= to {
            if e == self.limit {
                let start = weak.or(huge);
                return Ok(Some((
                    start.unwrap_or(e),
                    start.map_or(Ending::Limit, |_| Ending::Video),
                )));
            }
            let head = self.w.get(e, 16)?.to_vec();
            let aligned = (e - s) % fb == 0;
            if let Some((_, v)) = &self.video {
                if v.prefilter(&head) {
                    if let Some(p) = v.probe_here(&mut self.w, e, self.limit)? {
                        if !v.usual(p.vcl_end - e) {
                            if huge.is_none() && p.score >= 4 {
                                huge = Some(e);
                            }
                        } else if p.score >= 4 {
                            return Ok(Some((e, Ending::Video)));
                        } else if weak.is_none() && self.video_ok(e, true)? {
                            weak = Some(e);
                        }
                    }
                }
            }
            if aligned && self.other_start(t, &head) {
                return Ok(Some((e, Ending::Other)));
            }
            if aligned
                && self.kinds.iter().any(|k| matches!(k, ScanKind::Tmcd))
                && meta::counters_at(self.w.get(e, 32)?)
            {
                return Ok(Some((e, Ending::Other)));
            }
            e += 1;
        }
        Ok(weak.or(huge).map(|e| (e, Ending::Video)))
    }

    // ----- AC-3, Opus, APAC --------------------------------------------------------------

    /// A chunk of AC-3 or E-AC-3 frames at `s`. Every frame's CRC must check, so the chunk
    /// confirms itself. E-AC-3 frames are grouped into samples of six blocks of substream 0
    /// (with the dependent substreams that follow them).
    fn propose_ac3(&mut self, t: usize, s: u64, cfg: &Ac3Config) -> io::Result<Vec<Proposal>> {
        let mut samples: Vec<(u64, u32)> = Vec::new();
        let mut cur: Option<(u64, u8)> = None;
        let mut p = s;
        for _ in 0..100_000 {
            if p >= self.limit {
                break;
            }
            let head = self.w.get(p, 8)?.to_vec();
            let Some(h) = audio::ac3_header(&head, cfg) else {
                break;
            };
            if p + h.size as u64 > self.limit || !audio::ac3_crc_ok(self.w.get(p, h.size)?) {
                break;
            }
            if cfg.eac3 {
                let first = !h.dependent && h.substream == 0;
                cur = match cur {
                    Some((st, b)) if first && b >= 6 => {
                        samples.push((st, (p - st) as u32));
                        Some((p, h.blocks))
                    }
                    Some((st, b)) if first => Some((st, b + h.blocks)),
                    Some(c) => Some(c),
                    None if first => Some((p, h.blocks)),
                    None => break,
                };
            } else {
                samples.push((p, h.size as u32));
            }
            p += h.size as u64;
        }
        if let Some((st, b)) = cur {
            if b >= 6 {
                samples.push((st, (p - st) as u32));
            }
        }
        let Some(&(o, n)) = samples.last() else {
            return Ok(Vec::new());
        };
        Ok(vec![Proposal {
            track: t,
            start: s,
            end: o + n as u64,
            samples,
            verified: true,
            aac_last: None,
            tmcd_last: None,
            then_video: None,
        }])
    }

    /// Opus packets at `s`. They carry no length: with a reference whose packets all have
    /// one size (constant bit rate), the chunk is split at that size; otherwise the chunk is
    /// only recognized ([`Engine::propose_opaque`]).
    fn propose_opus(&mut self, t: usize, s: u64, cfg: &OpusConfig) -> io::Result<Vec<Proposal>> {
        let Some(tl) = self.layout.and_then(|l| l.tracks.get(t)) else {
            return Ok(Vec::new());
        };
        let leads = tl.sample_lead.clone();
        if !audio::opus_start(self.w.get(s, 2)?, cfg, &leads) {
            return Ok(Vec::new());
        }
        if tl.fixed_sample_size == 0 {
            return self.propose_opaque(t, s);
        }
        let size = tl.fixed_sample_size as u64;
        let counts: Vec<u32> = tl.run_samples.iter().map(|r| r.0).collect();
        let most = counts.iter().copied().max().unwrap_or(64).max(1) as usize * 2;
        let mut samples: Vec<(u64, u32)> = Vec::new();
        let mut p = s;
        while samples.len() < most && p + size <= self.limit {
            if !samples.is_empty() && self.video_ok(p, true)? {
                break;
            }
            if !audio::opus_start(self.w.get(p, 2)?, cfg, &leads) {
                break;
            }
            samples.push((p, size as u32));
            p += size;
        }
        // The data ends inside the next packet: the chain is complete up to the cut.
        let cut = p < self.limit
            && p + size > self.limit
            && audio::opus_start(self.w.get(p, 2)?, cfg, &leads);
        let mut out = Vec::new();
        let mut lens: Vec<usize> = vec![samples.len()];
        lens.extend(
            counts
                .iter()
                .map(|&c| c as usize)
                .filter(|&c| c < samples.len()),
        );
        for n in lens {
            if n == 0 || out.iter().any(|q: &Proposal| q.samples.len() == n) {
                continue;
            }
            let end = s + n as u64 * size;
            let verified = end == self.limit
                || (cut && n == samples.len())
                || self.video_ok(end, true)?
                || self.video_cut(end)?;
            out.push(Proposal {
                track: t,
                start: s,
                end,
                samples: samples[..n].to_vec(),
                verified,
                aac_last: None,
                tmcd_last: None,
                then_video: None,
            });
        }
        Ok(out)
    }

    /// A chunk of a track whose samples cannot be split (APAC; variable-rate Opus). It must
    /// start with bytes the reference's chunks start with; it ends at the next frame start or
    /// another track's signature. It holds no samples: its bytes are left unassigned, and
    /// they never reach the AAC or PCM search.
    fn propose_opaque(&mut self, t: usize, s: u64) -> io::Result<Vec<Proposal>> {
        let Some(tl) = self.layout.and_then(|l| l.tracks.get(t)) else {
            return Ok(Vec::new());
        };
        let head = self.w.get(s, 2)?;
        // Opus: the TOC byte of the reference's packets (the second byte is payload).
        let lead = match self.kinds[t] {
            ScanKind::Opus(_) => head.first().is_some_and(|b| tl.sample_lead.contains(b)),
            _ => head.len() >= 2 && tl.chunk_lead.contains(&[head[0], head[1]]),
        };
        if !lead {
            return Ok(Vec::new());
        }
        let longest = tl.run_bytes.iter().map(|r| r.0).max().unwrap_or(0);
        if longest == 0 {
            return Ok(Vec::new());
        }
        let stop = (s + longest * 2).min(self.limit);
        const BLOCK: u64 = 1 << 16;
        let mut q = s + 1;
        let mut end = None;
        'search: while q < stop {
            if self.cancelled() {
                return Ok(Vec::new());
            }
            let n = BLOCK.min(stop - q);
            let buf = self.w.get(q, (n + 32) as usize)?.to_vec();
            for i in 0..n as usize {
                let e = q + i as u64;
                let b = &buf[i..];
                let video = match &self.video {
                    Some((_, v)) => v.prefilter(b),
                    None => false,
                };
                if (video && self.video_ok_inside(e)?) || self.other_start(t, b) {
                    end = Some(e);
                    break 'search;
                }
            }
            q += n;
        }
        let end = match end {
            Some(e) => e,
            None if stop == self.limit => self.limit,
            None => return Ok(Vec::new()),
        };
        Ok(vec![Proposal {
            track: t,
            start: s,
            end,
            samples: Vec::new(),
            verified: true,
            aac_last: None,
            tmcd_last: None,
            then_video: None,
        }])
    }

    /// True when the start, middle and end (4 KiB each) of `[a, b)` are all zero bytes.
    fn all_zero_probes(&mut self, a: u64, b: u64) -> io::Result<bool> {
        for at in [a, a + (b - a) / 2, b.saturating_sub(4096).max(a)] {
            let n = (b - at).min(4096) as usize;
            if self.w.get(at, n)?.iter().any(|&x| x != 0) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whole blocks of `block` zero bytes from `pos` on (at most about `max` bytes looked
    /// at). The run's extent is remembered: the look-ahead asks about the same zeroed region
    /// from many positions.
    fn zero_blocks(&mut self, pos: u64, block: u64, max: u64) -> io::Result<u64> {
        let end = match self.zero_run {
            Some((a, b)) if pos >= a && pos < b => b,
            _ => {
                let first = self.w.get(pos, block as usize)?;
                if (first.len() as u64) < block || first.iter().any(|&x| x != 0) {
                    return Ok(0);
                }
                let mut q = pos + block;
                while q < self.limit && q - pos < max {
                    let c = self.w.get(q, 1 << 16)?;
                    let z = c.iter().take_while(|&&x| x == 0).count() as u64;
                    q += z;
                    if c.is_empty() || z < c.len() as u64 {
                        break;
                    }
                }
                self.zero_run = Some((pos, q));
                q
            }
        };
        Ok((end - pos) / block)
    }

    // ----- Metadata ----------------------------------------------------------------------

    /// End of the `mebx` samples (of any track with declared keys) that start at `p`.
    fn mebx_run(&mut self, p: u64) -> io::Result<Option<u64>> {
        let keys: Vec<MebxKeys> = self
            .kinds
            .iter()
            .filter_map(|k| match k {
                ScanKind::Mebx { keys } if !keys.is_empty() => Some(keys.clone()),
                _ => None,
            })
            .collect();
        if keys.is_empty() {
            return Ok(None);
        }
        let mut q = p;
        for _ in 0..4096 {
            if q >= self.limit {
                break;
            }
            let d = self.w.get(q, 1 << 16)?;
            match keys
                .iter()
                .filter_map(|k| meta::mebx_sample_len(d, k))
                .max()
            {
                Some(n) => q += n as u64,
                None => break,
            }
        }
        Ok((q > p).then_some(q))
    }

    /// Apple `mebx` samples, back to back, each sized by walking its items. Without declared
    /// keys only the reference layout places them. Local key ids restart at 1 in every
    /// track, so a sample that another `mebx` track could equally own is not claimed.
    fn propose_mebx(
        &mut self,
        t: usize,
        s: u64,
        keys: &[(u32, Option<u32>)],
    ) -> io::Result<Vec<Proposal>> {
        if keys.is_empty() {
            return self.propose_fixed(t, s, &ScanKind::Mebx { keys: Vec::new() });
        }
        let others: Vec<(usize, MebxKeys)> = self
            .kinds
            .iter()
            .enumerate()
            .filter_map(|(i, k)| match k {
                ScanKind::Mebx { keys } if i != t => Some((i, keys.clone())),
                _ => None,
            })
            .collect();
        // The reference's sample size range for a track, when it has one.
        let range = |i: usize| {
            self.layout
                .and_then(|l| l.tracks.get(i))
                .filter(|tl| tl.max_sample > 0)
                .map(|tl| (tl.min_sample as usize, tl.max_sample as usize))
        };
        let within = |i: usize, n: usize| range(i).is_none_or(|(a, b)| (a..=b).contains(&n));
        let mut samples = Vec::new();
        let mut p = s;
        while samples.len() < 4096 && p < self.limit {
            let d = self.w.get(p, 1 << 16)?;
            let Some(n) = meta::mebx_sample_len(d, keys) else {
                break;
            };
            if !within(t, n) {
                break;
            }
            // Another track reads the same bytes as a sample at least as long: claim them
            // only when the reference's sample sizes tell the tracks apart.
            if others
                .iter()
                .any(|(i, o)| meta::mebx_sample_len(d, o).is_some_and(|m| m >= n && within(*i, m)))
            {
                break;
            }
            samples.push((p, n as u32));
            p += n as u64;
        }
        if samples.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![Proposal {
            track: t,
            start: s,
            end: p,
            samples,
            verified: p >= self.limit,
            aac_last: None,
            tmcd_last: None,
            then_video: None,
        }])
    }

    /// GoPro `fdsc` records: one 16-byte record per chunk, recognized by its signature.
    /// True when a GoPro `fdsc` record starts at `p`.
    fn fdsc_at(&mut self, p: u64) -> io::Result<bool> {
        Ok(p + 16 <= self.limit && meta::fdsc_record(self.w.get(p, 16)?).is_some())
    }

    fn propose_fdsc(&mut self, t: usize, s: u64) -> io::Result<Vec<Proposal>> {
        let head = self.w.get(s, 16)?.to_vec();
        let size = match meta::fdsc_record(&head) {
            Some(n) if s + 16 <= self.limit => n as u64,
            _ => return Ok(Vec::new()),
        };
        // The next record lies right behind the sample this one announces.
        let verified = self.fdsc_at(s + 16 + size)?;
        Ok(vec![Proposal {
            track: t,
            start: s,
            end: s + 16,
            samples: vec![(s, 16)],
            verified,
            aac_last: None,
            tmcd_last: None,
            then_video: None,
        }])
    }

    fn propose_gpmd(&mut self, t: usize, s: u64) -> io::Result<Vec<Proposal>> {
        let mut items = Vec::new();
        let mut p = s;
        while p < self.limit && items.len() < 64 {
            let head = self.w.get(p, 16)?.to_vec();
            if !meta::gpmd_start(&head) {
                break;
            }
            let Some(len) = meta::gpmf_item_len(&head) else {
                break;
            };
            if p + len > self.limit || len > u32::MAX as u64 {
                break;
            }
            items.push((p, len as u32));
            p += len;
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }
        // One sample per record, all records in one chunk; the layout may say samples hold
        // several records, which only changes how they are counted, not their bytes.
        Ok(vec![Proposal {
            track: t,
            start: s,
            end: p,
            samples: items,
            verified: true,
            aac_last: None,
            tmcd_last: None,
            then_video: None,
        }])
    }

    /// DJI protobuf records at `s`. The run of record fields there holds this track's sample
    /// and possibly the next metadata track's. With a layout, every field end whose size is
    /// in the reference's range for this track is a candidate sample end (closest to the
    /// reference's mean first); the engine verifies what follows each. Without one, the run is
    /// one sample when this is the only such track, and nothing is claimed otherwise.
    fn propose_dji(&mut self, t: usize, s: u64) -> io::Result<Vec<Proposal>> {
        let data = self.w.get(s, DJI_READ)?.to_vec();
        let ends = meta::dji_record_ends(&data, DJI_MAX_FIELDS);
        let Some(&run) = ends.last() else {
            return Ok(Vec::new());
        };
        let run_end = s + run as u64;
        // The run is closed when video (or the end of the data) follows it.
        let closed = run_end >= self.limit || self.video_ok_inside(run_end)?;
        let mk = |e: usize, verified: bool| Proposal {
            track: t,
            start: s,
            end: s + e as u64,
            samples: vec![(s, e as u32)],
            verified,
            aac_last: None,
            tmcd_last: None,
            then_video: None,
        };
        let tl = self
            .layout
            .and_then(|l| l.tracks.get(t))
            .filter(|tl| tl.samples > 0);
        if let Some(tl) = tl {
            let lo = tl.min_sample as f64 * 0.8;
            let hi = tl.max_sample as f64 * 1.25;
            let mut fits: Vec<usize> = ends
                .iter()
                .copied()
                .filter(|&e| (lo..=hi).contains(&(e as f64)))
                .collect();
            fits.sort_by(|a, b| {
                let d = |x: usize| (x as f64 - tl.mean_sample).abs();
                d(*a).total_cmp(&d(*b))
            });
            return Ok(fits
                .into_iter()
                .map(|e| mk(e, closed && e == run))
                .collect());
        }
        let tracks = self
            .kinds
            .iter()
            .filter(|k| matches!(k, ScanKind::DjiMeta))
            .count();
        if tracks == 1 && run <= u32::MAX as usize {
            return Ok(vec![mk(run, closed)]);
        }
        Ok(Vec::new())
    }

    fn propose_fixed(&mut self, t: usize, s: u64, kind: &ScanKind) -> io::Result<Vec<Proposal>> {
        let tl = self.layout.and_then(|l| l.tracks.get(t));
        let size = match (tl, kind) {
            (Some(tl), _) if tl.fixed_sample_size > 0 => tl.fixed_sample_size as u64,
            (_, ScanKind::Tmcd) => 4,
            _ => 0,
        };
        let mut out = Vec::new();
        // Timecode that has counted up never starts a chunk at zero again: zero bytes there
        // are damage or empty space (a zeroed block would otherwise pass, 4 bytes at a time).
        if matches!(kind, ScanKind::Tmcd)
            && size == 4
            && self.tmcd_last[t].is_some_and(|v| v > 0)
            && self.w.get(s, 4)? == [0, 0, 0, 0]
        {
            return Ok(out);
        }
        if size == 0 {
            // Variable sizes: only whole chunks of a size the reference used, one sample each.
            let Some(tl) = tl else { return Ok(out) };
            if tl.run_samples.first().map(|r| r.0) != Some(1) {
                return Ok(out);
            }
            for &(bytes, _) in &tl.run_bytes {
                let e = s + bytes;
                if bytes == 0 || e > self.limit || bytes > u32::MAX as u64 {
                    continue;
                }
                if matches!(kind, ScanKind::Mebx { .. }) {
                    let d = self.w.get(s, bytes as usize)?;
                    if !meta::mebx_ok(d) {
                        continue;
                    }
                }
                out.push(Proposal {
                    track: t,
                    start: s,
                    end: e,
                    samples: vec![(s, bytes as u32)],
                    verified: false,
                    aac_last: None,
                    tmcd_last: None,
                    then_video: None,
                });
            }
            return Ok(out);
        }
        let mut counts: Vec<u32> = tl
            .map(|tl| tl.run_samples.iter().map(|r| r.0).collect())
            .unwrap_or_default();
        if counts.is_empty() {
            if matches!(kind, ScanKind::Tmcd) && size == 4 {
                // Without a layout a timecode chunk is only recognized as counters that
                // count up.
                let d = self.w.get(s, 4096)?.to_vec();
                let k = meta::counting(
                    &d.chunks_exact(4)
                        .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
                        .collect::<Vec<_>>(),
                );
                if k >= 2 {
                    // Some writers end the run with zero entries (still samples).
                    let zeros = d
                        .chunks_exact(4)
                        .skip(k + 1)
                        .take(8)
                        .take_while(|c| c.iter().all(|&b| b == 0))
                        .count();
                    if zeros > 0 {
                        counts.push((k + 1 + zeros) as u32);
                    }
                    counts.push(k as u32 + 1);
                } else if s == self.start && self.out.samples.is_empty() {
                    // The first bytes of the payload: one frame number below 24 hours at
                    // 120 fps. What follows must still be recognized.
                    let n = d
                        .get(..4)
                        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                    if n.is_some_and(|n| n < 10_368_000) {
                        counts.push(1);
                    }
                }
            } else {
                counts.push(1);
            }
        }
        for k in counts {
            if k == 0 {
                continue;
            }
            let e = s + k as u64 * size;
            if e > self.limit {
                continue;
            }
            let data = self.w.get(s, (e - s) as usize)?.to_vec();
            if data.len() as u64 != e - s {
                continue;
            }
            let mut tmcd_last = None;
            match kind {
                ScanKind::Tmcd if size == 4 => {
                    // Trailing zero entries are not counters.
                    let mut counted = data.as_slice();
                    while counted.len() > 8 && counted.ends_with(&[0, 0, 0, 0]) {
                        counted = &counted[..counted.len() - 4];
                    }
                    if k >= 2 && !meta::tmcd_run(counted) {
                        continue;
                    }
                    let lastv = u32::from_be_bytes([
                        counted[counted.len() - 4],
                        counted[counted.len() - 3],
                        counted[counted.len() - 2],
                        counted[counted.len() - 1],
                    ]);
                    // Counters keep rising from chunk to chunk.
                    if let Some(prev) = self.tmcd_last[t] {
                        let first = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                        if first <= prev || first - prev > 1_000_000 {
                            continue;
                        }
                    }
                    tmcd_last = Some(lastv);
                }
                ScanKind::Rtmd
                    if !data
                        .chunks(size as usize)
                        .all(|c| c.starts_with(&meta::RTMD_PREFIX)) =>
                {
                    continue;
                }
                ScanKind::Mebx { .. } if !data.chunks(size as usize).all(meta::mebx_ok) => continue,
                _ => {}
            }
            out.push(Proposal {
                track: t,
                start: s,
                end: e,
                samples: (0..k as u64).map(|i| (s + i * size, size as u32)).collect(),
                verified: false,
                aac_last: None,
                tmcd_last,
                then_video: None,
            });
        }
        Ok(out)
    }

    // ----- Resync ------------------------------------------------------------------------

    /// Finds the next place a frame (or, without video, a known record) starts by a byte
    /// search, using the strict threshold. Returns the end of the data when there is none.
    fn resync(&mut self, from: u64) -> Result<u64> {
        let mut pos = from;
        let step = (self.w.max_get() as u64 / 2).max(1 << 16);
        while pos < self.limit {
            if self.cancelled() {
                return Err(Error::Cancelled);
            }
            self.report(pos);
            let n = step.min(self.limit - pos);
            let buf = self.w.get(pos, (n + 32) as usize).map_err(io_err)?.to_vec();
            for i in 0..n as usize {
                let q = pos + i as u64;
                let b = &buf[i..];
                if b.starts_with(b"repi") && meta::container_header(b).is_some() {
                    return Ok(q);
                }
                if let Some((_, v)) = &self.video {
                    if v.prefilter(b) && self.video_ok(q, false).map_err(io_err)? {
                        return Ok(q);
                    }
                } else if self.kinds.iter().any(|k| match k {
                    ScanKind::Gpmd => meta::gpmd_start(b),
                    ScanKind::Rtmd => b.starts_with(&meta::RTMD_PREFIX),
                    _ => false,
                }) || self.audio_only_resync(q, b).map_err(io_err)?
                {
                    return Ok(q);
                }
            }
            pos += n;
        }
        Ok(self.limit)
    }

    /// Without a video track, an AAC stream is resynchronized on three chained frames.
    fn audio_only_resync(&mut self, q: u64, b: &[u8]) -> io::Result<bool> {
        let Some((t, cfg)) = self.kinds.iter().enumerate().find_map(|(i, k)| match k {
            ScanKind::Aac(c) => Some((i, c.clone())),
            _ => None,
        }) else {
            return Ok(false);
        };
        if aac::check_start(b, &cfg).is_none() {
            return Ok(false);
        }
        let saved = self.aac_prev[t].take();
        let props = self.propose_aac(t, q, &cfg)?;
        self.aac_prev[t] = saved;
        Ok(props.first().is_some_and(|p| p.samples.len() >= 3))
    }

    /// Frames of two sound tracks with the same settings look the same, and the walk gives them
    /// all to one track. How the reference's writer takes turns tells them apart.
    fn share_among_twins(&mut self) {
        let Some(layout) = self.layout else { return };
        let settings = |t: usize| match &self.kinds[t] {
            ScanKind::Aac(c) if layout.tracks.get(t).is_some_and(|l| l.runs > 0) => Some((
                c.object_type,
                c.sf_index,
                c.channel_config,
                c.frame_length,
                c.sbr,
            )),
            _ => None,
        };
        let mut plans = Vec::new();
        for t in 0..self.kinds.len() {
            let Some(of_t) = settings(t) else { continue };
            if (0..t).any(|u| settings(u) == Some(of_t)) {
                continue;
            }
            let twins: Vec<usize> = (t..self.kinds.len())
                .filter(|&u| settings(u) == Some(of_t))
                .collect();
            plans.extend(layout.turns(&twins));
        }
        for turns in plans {
            let mut i = 0;
            let mut next = 0;
            while i < self.out.samples.len() {
                // A stretch of these tracks without a byte between two frames.
                let mut n = 0;
                while let Some(s) = self.out.samples.get(i + n) {
                    let joined = n == 0 || {
                        let p = &self.out.samples[i + n - 1];
                        p.offset + p.size as u64 == s.offset
                    };
                    if !turns.order.contains(&s.track) || !joined {
                        break;
                    }
                    n += 1;
                }
                for k in 0..n {
                    self.out.samples[i + k].track = turns.track(k, n, next);
                }
                if n > 0 {
                    next = turns.after(n, next);
                }
                i += n.max(1);
            }
        }
    }

    fn finish(mut self) -> Result<ScanOutput> {
        if std::env::var_os("FOOTAGEFIX_SCAN_DEBUG").is_some() {
            eprintln!(
                "scan: {} bytes, {} look-ahead proposals, {} samples, {:.2} s",
                self.limit - self.start,
                self.lookahead_spent,
                self.out.samples.len(),
                self.started.elapsed().as_secs_f64()
            );
        }
        self.share_among_twins();
        // Display order for video: rank of each frame's (sequence, POC).
        if let Some((vi, v)) = &self.video {
            let idx: Vec<usize> = self
                .out
                .samples
                .iter()
                .enumerate()
                .filter(|(_, s)| s.track == *vi)
                .map(|(i, _)| i)
                .collect();
            let known = self.orders.iter().filter(|o| o.is_some()).count();
            if !idx.is_empty() && known == idx.len() {
                let mut keyed: Vec<(u32, i64, usize)> = self
                    .orders
                    .iter()
                    .enumerate()
                    .map(|(k, o)| {
                        let (a, b) = o.expect("all known");
                        (a, b, k)
                    })
                    .collect();
                keyed.sort();
                for (rank, &(_, _, k)) in keyed.iter().enumerate() {
                    self.out.samples[idx[k]].pts_hint = Some(rank as i64);
                }
            } else if !idx.is_empty() {
                self.out.notes.push(format!(
                    "display order unknown for {} of {} frames; no composition offsets",
                    idx.len() - known,
                    idx.len()
                ));
            }
            // CRA pictures count as keyframes only when no RASL picture (which needs pictures
            // before the CRA) follows, unless the caller or the reference said otherwise.
            // When no IDR or BLA picture follows the first frame, the CRA pictures are the only
            // seek points and all count (Apple, Nikon; see `timing::video_timing`).
            if v.cra_pending() {
                let idr_later = self.vtypes.iter().skip(1).any(|t| matches!(t, 16..=20));
                for k in 0..self.vtypes.len() {
                    if self.vtypes[k] != 21 {
                        continue;
                    }
                    let rasl = self.vtypes[k + 1..]
                        .iter()
                        .take_while(|&&t| matches!(t, 6..=9))
                        .any(|&t| t == 8 || t == 9);
                    self.out.samples[idx[k]].keyframe = !rasl || !idr_later;
                }
            }
            let frames = idx.len();
            let keys = idx
                .iter()
                .filter(|&&i| self.out.samples[i].keyframe)
                .count();
            self.out.notes.push(format!(
                "video: {frames} frames, {keys} keyframes{}",
                if v.in_band_params() > 0 {
                    ", parameter sets found in the stream"
                } else {
                    ""
                }
            ));
        }
        for (t, k) in self.kinds.iter().enumerate() {
            if k.is_video() {
                continue;
            }
            let n = self.out.samples.iter().filter(|s| s.track == t).count();
            let what = match k {
                ScanKind::Aac(_) => "AAC frames",
                ScanKind::Pcm { .. } => "PCM chunks",
                ScanKind::Ac3(c) if c.eac3 => "E-AC-3 samples",
                ScanKind::Ac3(_) => "AC-3 frames",
                ScanKind::Opus(_) => "Opus packets",
                ScanKind::Apac => "APAC packets",
                _ => "samples",
            };
            self.out.notes.push(format!("track {}: {n} {what}", t + 1));
            let (bytes, chunks) = self.opaque[t];
            if chunks > 0 {
                self.out.notes.push(format!(
                    "track {}: {bytes} bytes in {chunks} chunks recognized but left out (its \
                     packets cannot be told apart without the index)",
                    t + 1
                ));
            }
        }
        let junk: u64 = self.out.unassigned.iter().map(|r| r.end - r.start).sum();
        if junk > 0 {
            self.out.notes.push(format!(
                "{junk} bytes in {} ranges belong to no track{}",
                self.out.unassigned.len(),
                if self.resyncs > 0 {
                    format!(" ({} resyncs)", self.resyncs)
                } else {
                    String::new()
                }
            ));
        }
        Ok(self.out)
    }
}

/// True when `data` starts with a whole AC-3 or E-AC-3 frame whose CRC checks.
fn ac3_frame_ok(data: &[u8], cfg: &Ac3Config) -> bool {
    audio::ac3_header(data, cfg)
        .is_some_and(|h| h.size <= data.len() && audio::ac3_crc_ok(&data[..h.size]))
}

/// True when `data` starts with at least 64 zero bytes: padding some cameras write between
/// chunks. Coded audio never holds such a run.
fn zero_padding(data: &[u8]) -> bool {
    data.len() >= 64 && data[..64].iter().all(|&b| b == 0)
}

/// One sample of a Pixel phone's metadata.
fn phone_sample(track: usize, start: u64, len: u64) -> Proposal {
    Proposal {
        track,
        start,
        end: start + len,
        samples: vec![(start, len as u32)],
        verified: true,
        aac_last: None,
        tmcd_last: None,
        then_video: None,
    }
}
