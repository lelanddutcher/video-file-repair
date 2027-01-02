//! Walking video whose frames delimit themselves: Apple ProRes and AV1.
//!
//! - **ProRes**: every frame starts with its own size (4 bytes, big-endian) and the tag
//!   `icpf`, then a frame header (size, version, creator, width, height, chroma format,
//!   interlace mode, alpha, quantization matrices) and a picture header. One MP4 sample is one
//!   frame, and every frame is a keyframe.
//! - **AV1**: one MP4 sample is one *temporal unit*: the OBUs of one moment in time, each with
//!   a header and a LEB128 size. A temporal unit holds exactly one shown frame (and any hidden
//!   frames before it). A keyframe sample starts with a sequence header and holds a shown key
//!   frame.
//!
//! Both walkers offer the same operations as the NAL unit walker
//! ([`super::video::VideoScanner`]); [`VideoWalker`] lets the scan loop use either.

use std::io;

use crate::codec::av1::{self, SequenceHeader};

use super::video::{Au, Probe, Run, VideoScanner};
use super::window::Window;

/// Codecs with self-delimiting frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FramedKind {
    ProRes,
    Av1,
}

/// Bytes of a ProRes frame read for the header checks (frame header with both quantization
/// matrices and the picture header fit in 160).
const PRORES_HEAD: usize = 1100;
/// Longest ProRes frame header accepted.
const PRORES_MAX_HDR: usize = 1024;
/// OBUs in one temporal unit at most.
const MAX_OBUS: usize = 256;
/// Bytes of a frame header read for the checks.
const AV1_FRAME_HEAD: usize = 64;
/// Longest sequence header accepted.
const AV1_MAX_SEQ: u64 = 512;

/// AV1 decoding state that the checks use.
#[derive(Clone, Debug, Default)]
struct Av1State {
    seq: Option<SequenceHeader>,
    /// Expected `order_hint` of the next shown frame.
    next_hint: Option<u32>,
    /// A key unit was found. Before one, nothing else is taken: a unit that shows or refers
    /// to earlier frames cannot be decoded, and a first unit that shows an existing frame
    /// makes the whole file fail to open.
    keyed: bool,
}

/// One temporal unit read from the data.
enum Tu {
    Valid {
        end: u64,
        key: bool,
        score: i32,
        state: Av1State,
        /// A new sequence header was learned in this unit.
        learned: bool,
    },
    /// The data ends inside the unit. `start_ok`: what was read checks as a unit start.
    Truncated {
        start_ok: bool,
    },
    Invalid,
}

pub struct FramedScanner {
    pub kind: FramedKind,
    /// ProRes: picture size from the sample entry (0 = unknown).
    width: u32,
    height: u32,
    /// ProRes: picture size of the frames found so far. It can differ from the sample
    /// entry's when the healthy clip was recorded in another mode; the frames must agree
    /// with each other.
    pub dims: Option<(u32, u32)>,
    /// AV1: the sequence header OBU payload from `av1C`.
    config_seq: Option<Vec<u8>>,
    av1: Av1State,
    /// Frames may have been lost since the last one: no order-hint continuity.
    stale: bool,
    pub max_frame: u64,
    /// A run ends after so many frames.
    pub stop_after: usize,
    pub in_band_params: u32,
    seen: u64,
    largest: u64,
    count: i64,
}

fn be16(b: &[u8], at: usize) -> u32 {
    u16::from_be_bytes([b[at], b[at + 1]]) as u32
}

fn be32(b: &[u8], at: usize) -> u64 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64
}

impl FramedScanner {
    /// `config`: the `av1C` payload for AV1. `width`/`height`: the visual sample entry's.
    pub fn new(kind: FramedKind, config: Option<&[u8]>, width: u32, height: u32) -> Self {
        let config_seq = config.and_then(av1::config_sequence_header).flatten();
        let seq = config_seq
            .as_deref()
            .and_then(|s| av1::parse_sequence_header(s).ok());
        FramedScanner {
            kind,
            width,
            height,
            dims: None,
            config_seq: if seq.is_some() { config_seq } else { None },
            av1: Av1State {
                seq,
                next_hint: None,
                keyed: false,
            },
            stale: false,
            max_frame: 256 << 20,
            stop_after: usize::MAX,
            in_band_params: 0,
            seen: 0,
            largest: 0,
            count: 0,
        }
    }

    /// Largest frame accepted: the configured cap, tightened once the stream is known.
    pub fn frame_limit(&self) -> u64 {
        let mut limit = self.max_frame;
        if self.seen >= 16 {
            limit = limit.min((self.largest * 4).max(4 << 20));
        }
        limit
    }

    /// Cheap test of the bytes at a candidate frame start.
    pub fn prefilter(&self, b: &[u8]) -> bool {
        match self.kind {
            FramedKind::ProRes => {
                b.len() >= 8 && &b[4..8] == b"icpf" && {
                    let size = be32(b, 0);
                    size >= 36 && size <= self.frame_limit()
                }
            }
            FramedKind::Av1 => {
                let Some(&h) = b.first() else { return false };
                if h & 0x83 != 0x02 || !matches!((h >> 3) & 0x0f, 1 | 3 | 5 | 6) {
                    return false;
                }
                match av1::obu_header(b) {
                    Some(o) => o.payload_len <= self.frame_limit(),
                    // The size field runs past the bytes given: let the probe decide.
                    None => b.len() < 10,
                }
            }
        }
    }

    // ----- ProRes ----------------------------------------------------------------------

    /// Checks the ProRes frame header at `b` (the frame's first bytes). Returns the frame
    /// size, the evidence (2 = header fields legal, +1 picture header, +1 picture size
    /// matches the frames found so far or, before any, the sample entry) and the picture
    /// size.
    fn prores_frame(&self, b: &[u8]) -> Option<(u64, i32, (u32, u32))> {
        if b.len() < 36 || &b[4..8] != b"icpf" {
            return None;
        }
        let size = be32(b, 0);
        let h = &b[8..];
        let hdr = be16(h, 0) as usize;
        let version = be16(h, 2);
        if !(20..=PRORES_MAX_HDR).contains(&hdr) || version > 1 {
            return None;
        }
        if size < (8 + hdr + 8) as u64 || size > self.frame_limit() {
            return None;
        }
        let (width, height) = (be16(h, 8), be16(h, 10));
        let chroma = h[12] >> 6;
        let interlace = (h[12] >> 2) & 3;
        let alpha = h[17] & 0x0f;
        let matrices = (h[19] & 3).count_ones() as usize;
        if width == 0
            || height == 0
            || chroma < 2
            || interlace == 3
            || alpha > 2
            || h[12] & 0x33 != 0
            || hdr < 20 + 64 * matrices
        {
            return None;
        }
        let mut score = 2;
        if let Some(p) = h.get(hdr..hdr + 8) {
            // Picture header: its size (in the top 5 bits, at least 8), the picture data
            // size, which fits in the frame.
            let phdr = (p[0] >> 3) as u64;
            let pdata = be32(p, 1);
            if phdr < 8 || pdata < phdr || 8 + hdr as u64 + pdata > size {
                return None;
            }
            score += 1;
        }
        let entry = (self.width > 0 && self.height > 0).then_some((self.width, self.height));
        match self.dims.or(entry) {
            Some(d) if d == (width, height) => score += 1,
            // Frames of one recording all have one size.
            Some(_) if self.dims.is_some() => return None,
            _ => {}
        }
        Some((size, score, (width, height)))
    }

    #[allow(clippy::type_complexity)]
    fn prores_at(
        &self,
        w: &mut Window,
        pos: u64,
        limit: u64,
    ) -> io::Result<Option<(u64, i32, (u32, u32))>> {
        let n = (limit.saturating_sub(pos) as usize).min(PRORES_HEAD);
        if n < 36 {
            return Ok(None);
        }
        let b = w.get(pos, n)?;
        Ok(self.prores_frame(b))
    }

    // ----- AV1 -------------------------------------------------------------------------

    /// Reads the temporal unit at `pos` with the state `st`.
    fn av1_tu(&self, w: &mut Window, pos: u64, limit: u64, st: &Av1State) -> io::Result<Tu> {
        let mut state = st.clone();
        let mut p = pos;
        let mut shown = false;
        let mut has_seq = false;
        let mut key = false;
        let mut learned = false;
        let mut score = 0;
        let mut tiles_open = false;
        let mut any_frame = false;
        // Evidence of the unit's first frame, and whether every later frame continues it.
        let mut first_ev: Option<i32> = None;
        let mut later_ok = true;
        let mut frames = 0u32;
        for i in 0..MAX_OBUS {
            if p >= limit {
                break;
            }
            let head = w.get(p, 16)?.to_vec();
            let Some(h) = av1::obu_header(&head) else {
                break;
            };
            let t = h.obu_type;
            if i == 0 && !matches!(t, 1 | 3 | 5 | 6) {
                return Ok(Tu::Invalid);
            }
            // A shown frame closes the unit: the next sequence header, metadata or frame
            // starts the next one.
            if shown && matches!(t, 1 | 3 | 5 | 6) {
                break;
            }
            let start = p + h.header_len as u64;
            let end = start.saturating_add(h.payload_len);
            if h.payload_len > self.frame_limit() {
                break;
            }
            if end > limit {
                // Only a unit that already convinced, or whose cut OBU checks as strongly as
                // a whole unit would, shows that the data ends inside a frame: any bytes near
                // the end can look like the start of a long OBU.
                let avail = limit.saturating_sub(start).min(AV1_MAX_SEQ) as usize;
                let b = w.get(start, avail)?.to_vec();
                let cut_ok = match t {
                    av1::OBU_SEQUENCE_HEADER => self
                        .config_seq
                        .as_ref()
                        .is_some_and(|c| b.len() >= 8 && c.starts_with(&b[..b.len().min(c.len())])),
                    av1::OBU_FRAME_HEADER | av1::OBU_FRAME => {
                        state.seq.as_ref().is_some_and(|seq| {
                            let n = b.len().min(AV1_FRAME_HEAD);
                            av1::parse_frame_start(&b[..n], seq, t).is_ok_and(|f| {
                                let mask = (1u32 << seq.order_hint_bits.max(1)) - 1;
                                let (Some(h), Some(x), false) =
                                    (f.order_hint, state.next_hint, self.stale)
                                else {
                                    return false;
                                };
                                // Only a shown frame with the next hint: a hidden frame's hint is
                                // too loose a check (random OBU headers near the end pass it).
                                f.show_frame && h.wrapping_sub(x) & mask == 0
                            })
                        })
                    }
                    _ => false,
                };
                return Ok(Tu::Truncated {
                    start_ok: score >= 3 || cut_ok,
                });
            }
            match t {
                av1::OBU_SEQUENCE_HEADER => {
                    if any_frame || h.payload_len > AV1_MAX_SEQ || has_seq {
                        break;
                    }
                    let payload = w.get(start, h.payload_len as usize)?.to_vec();
                    let Ok(seq) = av1::parse_sequence_header(&payload) else {
                        break;
                    };
                    // Writers may rewrite fields the scanner does not read (colour description):
                    // a header that parses to the same settings counts as equal.
                    match &self.config_seq {
                        Some(c) if *c == payload || self.av1.seq.as_ref() == Some(&seq) => {
                            score = score.max(3)
                        }
                        Some(_) => score = score.max(2),
                        None => score = score.max(3),
                    }
                    if state.seq.as_ref() != Some(&seq) {
                        learned = true;
                    }
                    state.seq = Some(seq);
                    has_seq = true;
                }
                av1::OBU_METADATA => {
                    let b = w.get(start, (h.payload_len as usize).min(16))?.to_vec();
                    let last = w
                        .get(end.saturating_sub(1), 1)?
                        .first()
                        .copied()
                        .unwrap_or(0);
                    let ok = matches!(av1::leb128(&b), Some((1..=31, _)))
                        && h.payload_len >= 2
                        && last != 0;
                    if !ok {
                        break;
                    }
                    tiles_open = false;
                }
                av1::OBU_FRAME_HEADER | av1::OBU_FRAME => {
                    let Some(seq) = state.seq.as_ref() else {
                        break;
                    };
                    if h.payload_len == 0 {
                        break;
                    }
                    let n = (h.payload_len as usize).min(AV1_FRAME_HEAD);
                    let b = w.get(start, n)?.to_vec();
                    let Ok(f) = av1::parse_frame_start(&b, seq, t) else {
                        break;
                    };
                    // A frame header that shows an existing frame is a unit of its own.
                    if f.show_existing_frame && (h.payload_len as usize > n || any_frame) {
                        break;
                    }
                    if t == av1::OBU_FRAME_HEADER && !f.show_existing_frame {
                        // A frame header OBU ends with trailing bits.
                        let last = w.get(end - 1, 1)?.first().copied().unwrap_or(0);
                        if last == 0 {
                            break;
                        }
                    }
                    let mut ev = 1;
                    if f.show_existing_frame {
                        ev = 3;
                        state.next_hint = state.next_hint.map(|x| x + 1);
                    } else if let Some(hint) = f.order_hint {
                        // Shown frames, key frames included, count up in display order.
                        let mask = (1u32 << seq.order_hint_bits) - 1;
                        let ahead = state
                            .next_hint
                            .filter(|_| !self.stale)
                            .map(|x| hint.wrapping_sub(x) & mask);
                        if f.show_frame {
                            if ahead == Some(0) {
                                ev = 3;
                            }
                            state.next_hint = Some(hint + 1);
                        } else if ahead.is_some_and(|a| (1..=32).contains(&a)) {
                            // A hidden frame is decoded ahead of its display time.
                            ev = 2;
                        }
                    }
                    if let Some(x) = state.next_hint.as_mut() {
                        *x &= (1u32 << seq.order_hint_bits.max(1)) - 1;
                    }
                    if f.frame_type == av1::KEY_FRAME && f.show_frame && !f.show_existing_frame {
                        key = true;
                    }
                    match first_ev {
                        None => first_ev = Some(ev),
                        Some(_) => later_ok &= ev >= 2,
                    }
                    frames += 1;
                    any_frame = true;
                    shown = f.show_frame;
                    tiles_open = t == av1::OBU_FRAME_HEADER && !f.show_existing_frame;
                }
                av1::OBU_TILE_GROUP => {
                    if !tiles_open || h.payload_len == 0 {
                        break;
                    }
                }
                av1::OBU_PADDING => {
                    // Padding is kept only when another OBU of the stream follows it.
                    let next = w.get(end, 16)?.to_vec();
                    if end < limit && av1::obu_header(&next).is_none() {
                        break;
                    }
                }
                _ => break,
            }
            p = end;
        }
        if !shown || p == pos || !(key || st.keyed) {
            return Ok(Tu::Invalid);
        }
        state.keyed = true;
        // A unit is as believable as its start: its first frame, raised by one when later
        // frames continue the order hints (a chance start can run into a real frame).
        if let Some(f) = first_ev {
            let f = if frames > 1 && later_ok {
                (f + 1).min(3).max(f)
            } else {
                f
            };
            score = score.max(f);
        }
        Ok(Tu::Valid {
            end: p,
            key,
            score,
            state,
            learned,
        })
    }

    // ----- Shared operations -----------------------------------------------------------

    /// Scores a frame start at `pos`.
    pub fn probe(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Option<Probe>> {
        match self.kind {
            FramedKind::ProRes => {
                let Some((size, mut score, _)) = self.prores_at(w, pos, limit)? else {
                    return Ok(None);
                };
                let end = pos + size;
                if end > limit {
                    return Ok(None);
                }
                let mut next_valid = true;
                if end == limit {
                    score += 1;
                } else if self.prores_at(w, end, limit)?.is_some() {
                    score += 2;
                } else {
                    next_valid = false;
                }
                Ok(Some(Probe {
                    score,
                    vcl_end: end,
                    next_valid,
                }))
            }
            FramedKind::Av1 => {
                let Tu::Valid {
                    end,
                    mut score,
                    state,
                    ..
                } = self.av1_tu(w, pos, limit, &self.av1)?
                else {
                    return Ok(None);
                };
                let mut next_valid = true;
                if end == limit {
                    score += 1;
                } else if matches!(self.av1_tu(w, end, limit, &state)?, Tu::Valid { .. }) {
                    score += 2;
                } else {
                    next_valid = false;
                }
                Ok(Some(Probe {
                    score,
                    vcl_end: end,
                    next_valid,
                }))
            }
        }
    }

    /// Walks a run of frames starting at `pos` (already probed).
    pub fn walk_run(&mut self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Run> {
        let mut run = Run {
            aus: Vec::new(),
            end: pos,
            truncated: false,
        };
        let mut p = pos;
        while p < limit && run.aus.len() < self.stop_after {
            let (end, key) = match self.kind {
                FramedKind::ProRes => match self.prores_at(w, p, limit)? {
                    Some((size, score, dims)) if p + size <= limit => {
                        if score < 3 && p != pos {
                            break;
                        }
                        self.dims.get_or_insert(dims);
                        (p + size, true)
                    }
                    Some((_, score, _)) => {
                        run.truncated = score >= 3;
                        break;
                    }
                    None => break,
                },
                FramedKind::Av1 => match self.av1_tu(w, p, limit, &self.av1)? {
                    Tu::Valid {
                        end,
                        key,
                        score,
                        state,
                        learned,
                    } => {
                        if p != pos && score < 3 {
                            // A weak unit continues the run only when another follows it.
                            let follows = end == limit
                                || matches!(self.av1_tu(w, end, limit, &state)?, Tu::Valid { .. });
                            if !follows {
                                break;
                            }
                        }
                        if learned {
                            self.in_band_params += 1;
                        }
                        self.av1 = state;
                        (end, key)
                    }
                    Tu::Truncated { start_ok } => {
                        run.truncated = start_ok;
                        break;
                    }
                    Tu::Invalid => break,
                },
            };
            self.stale = false;
            self.seen += 1;
            self.largest = self.largest.max(end - p);
            run.aus.push(Au {
                offset: p,
                size: end - p,
                keyframe: key,
                order: Some((0, self.count)),
                nal_type: 0,
            });
            self.count += 1;
            p = end;
        }
        run.end = p;
        Ok(run)
    }

    /// True when a frame with a convincing header starts at `pos` but runs past the end.
    pub fn cut_at(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<bool> {
        Ok(match self.kind {
            FramedKind::ProRes => self
                .prores_at(w, pos, limit)?
                .is_some_and(|(size, score, _)| score >= 3 && pos + size > limit),
            FramedKind::Av1 => matches!(
                self.av1_tu(w, pos, limit, &self.av1)?,
                Tu::Truncated { start_ok: true }
            ),
        })
    }

    pub fn forget_continuity(&mut self) {
        self.stale = true;
    }
}

/// The video walker of a scan: NAL units (H.264, HEVC) or self-delimiting frames.
pub enum VideoWalker {
    Nal(VideoScanner),
    Framed(FramedScanner),
}

impl VideoWalker {
    pub fn prefilter(&self, b: &[u8]) -> bool {
        match self {
            VideoWalker::Nal(v) => v.prefilter(b),
            VideoWalker::Framed(f) => f.prefilter(b),
        }
    }

    pub fn probe_here(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Option<Probe>> {
        match self {
            VideoWalker::Nal(v) => v.probe_here(w, pos, limit),
            VideoWalker::Framed(f) => f.probe(w, pos, limit),
        }
    }

    pub fn walk_run(&mut self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Run> {
        match self {
            VideoWalker::Nal(v) => v.walk_run(w, pos, limit),
            VideoWalker::Framed(f) => f.walk_run(w, pos, limit),
        }
    }

    /// Whether a frame of `len` bytes is like the ones seen so far. Self-delimiting frames say
    /// how long they are in a way that chance does not imitate.
    pub fn usual(&self, len: u64) -> bool {
        match self {
            VideoWalker::Nal(v) => v.usual(len),
            VideoWalker::Framed(_) => true,
        }
    }

    pub fn zero_pad(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Option<u64>> {
        match self {
            VideoWalker::Nal(v) => v.zero_pad(w, pos, limit),
            VideoWalker::Framed(_) => Ok(None),
        }
    }

    pub fn cut_at(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<bool> {
        match self {
            VideoWalker::Nal(v) => v.cut_at(w, pos, limit),
            VideoWalker::Framed(f) => f.cut_at(w, pos, limit),
        }
    }

    pub fn forget_continuity(&mut self) {
        match self {
            VideoWalker::Nal(v) => v.forget_continuity(),
            VideoWalker::Framed(f) => f.forget_continuity(),
        }
    }

    /// HEVC CRA pictures still wait for the RASL rule after the scan.
    pub fn cra_pending(&self) -> bool {
        matches!(self, VideoWalker::Nal(v) if v.kind == super::entry::VideoKind::Hevc && v.cra_sync.is_none())
    }

    pub fn in_band_params(&self) -> u32 {
        match self {
            VideoWalker::Nal(v) => v.in_band_params,
            VideoWalker::Framed(f) => f.in_band_params,
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    pub use crate::codec::av1::tests::{BitWriter, sequence_header};

    /// A ProRes frame of `size` bytes, `w`×`h`, 4:2:2, both matrices.
    pub fn prores_frame(size: usize, w: u16, h: u16, fill: u8) -> Vec<u8> {
        let mut f = vec![fill; size];
        f[..4].copy_from_slice(&(size as u32).to_be_bytes());
        f[4..8].copy_from_slice(b"icpf");
        f[8..10].copy_from_slice(&148u16.to_be_bytes());
        f[10..12].copy_from_slice(&0u16.to_be_bytes());
        f[12..16].copy_from_slice(b"apl0");
        f[16..18].copy_from_slice(&w.to_be_bytes());
        f[18..20].copy_from_slice(&h.to_be_bytes());
        f[20] = 0x80;
        f[21] = 0;
        f[25] = 0;
        f[27] = 3;
        let ph = 8 + 148;
        f[ph] = 8 << 3;
        f[ph + 1..ph + 5].copy_from_slice(&((size - ph) as u32).to_be_bytes());
        f
    }

    /// An `av1C` payload holding `sh` as its configuration OBU.
    pub fn av1c(sh: &[u8]) -> Vec<u8> {
        let mut cfg = vec![0x81, 0x08, 0x0c, 0x00];
        cfg.extend(obu(av1::OBU_SEQUENCE_HEADER, sh));
        cfg
    }

    fn walk(s: &mut FramedScanner, data: &[u8]) -> Run {
        let mut w = Window::new(&data, 1 << 16);
        s.walk_run(&mut w, 0, data.len() as u64).unwrap()
    }

    #[test]
    fn prores_frames_chain_and_stop_at_other_bytes() {
        let mut data = Vec::new();
        for i in 0..5 {
            data.extend(prores_frame(3000 + i * 17, 1920, 1080, 0x5a));
        }
        let video_end = data.len();
        data.extend(vec![0x11u8; 4096]); // PCM-like bytes
        let mut s = FramedScanner::new(FramedKind::ProRes, None, 1920, 1080);
        let r = walk(&mut s, &data);
        assert_eq!(r.aus.len(), 5);
        assert_eq!(r.end, video_end as u64);
        assert!(r.aus.iter().all(|a| a.keyframe));
        // A healthy clip of another picture size still finds the frames; a frame of another
        // size than the frames before it ends the run.
        let mut other = FramedScanner::new(FramedKind::ProRes, None, 1280, 720);
        assert_eq!(walk(&mut other, &data).aus.len(), 5);
        assert_eq!(other.dims, Some((1920, 1080)));
        let mut mixed = data[..video_end].to_vec();
        mixed.extend(prores_frame(3000, 1280, 720, 0x5a));
        let mut s2 = FramedScanner::new(FramedKind::ProRes, None, 1920, 1080);
        assert_eq!(walk(&mut s2, &mixed).aus.len(), 5);
        // Cut inside the last frame: incomplete, reported as cut.
        let cut = &data[..video_end - 100];
        let r = walk(&mut s, cut);
        assert_eq!(r.aus.len(), 4);
        assert!(r.truncated);
        let mut w = Window::new(&data, 1 << 16);
        let p = s.probe(&mut w, 0, data.len() as u64).unwrap().unwrap();
        assert!(VideoScanner::accepts(&p, false));
    }

    pub fn obu(t: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![(t << 3) | 2];
        let mut n = payload.len();
        loop {
            let b = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                v.push(b);
                break;
            }
            v.push(b | 0x80);
        }
        v.extend_from_slice(payload);
        v
    }

    /// A frame OBU: type, shown, order hint, then `body` bytes of tile data.
    pub fn frame(kind: u8, shown: bool, hint: u32, body: usize) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(1, 0);
        w.put(2, kind as u64);
        w.put(1, shown as u64);
        if !shown {
            w.put(1, 1); // showable
        }
        if !(kind == 0 && shown) {
            w.put(1, 0); // error resilient
        }
        w.put(1, 0); // disable cdf update
        w.put(1, 0); // screen content
        w.put(1, 0); // size override
        w.put(7, hint as u64 & 0x7f);
        let mut p = w.bytes;
        p.extend((0..body).map(|i| (i * 37 + 11) as u8 | 1));
        obu(av1::OBU_FRAME, &p)
    }

    /// The part of a file that is searched can end anywhere, also between the two bytes of a header.
    #[test]
    fn av1_data_that_ends_anywhere() {
        let sh = sequence_header(1920, 1080);
        let mut data = obu(av1::OBU_SEQUENCE_HEADER, &sh);
        data.extend(frame(0, true, 0, 300));
        data.extend(frame(1, true, 1, 200));
        let c = av1c(&sh);
        for limit in 0..=data.len() as u64 {
            let mut s = FramedScanner::new(FramedKind::Av1, Some(&c), 1920, 1080);
            let mut w = Window::new(&data, 1 << 16);
            let r = s.walk_run(&mut w, 0, limit).unwrap();
            assert!(r.end <= limit, "{} {limit}", r.end);
        }
    }

    #[test]
    fn av1_temporal_units() {
        let sh = sequence_header(640, 360);
        let mut cfg = vec![0x81, 0x08, 0x0c, 0x00];
        cfg.extend(obu(av1::OBU_SEQUENCE_HEADER, &sh));
        // Key unit, a unit with a hidden frame then a shown one, a show-existing unit, and
        // a plain inter unit; then AAC-like bytes.
        let mut units: Vec<Vec<u8>> = Vec::new();
        let mut k = obu(av1::OBU_SEQUENCE_HEADER, &sh);
        k.extend(frame(0, true, 0, 900));
        units.push(k);
        let mut h = frame(1, false, 2, 300);
        h.extend(frame(1, true, 1, 200));
        units.push(h);
        units.push(obu(av1::OBU_FRAME_HEADER, &[0b1001_1000]));
        units.push(frame(1, true, 3, 250));
        let mut data: Vec<u8> = units.concat();
        let video_end = data.len();
        data.extend([0x21, 0x1a, 0x4c, 0x00, 0x99, 0x31]);
        data.extend(vec![0x77u8; 500]);
        let mut s = FramedScanner::new(FramedKind::Av1, Some(&cfg), 640, 360);
        let r = walk(&mut s, &data);
        let sizes: Vec<u64> = r.aus.iter().map(|a| a.size).collect();
        let want: Vec<u64> = units.iter().map(|u| u.len() as u64).collect();
        assert_eq!(sizes, want);
        assert_eq!(r.end, video_end as u64);
        let keys: Vec<bool> = r.aus.iter().map(|a| a.keyframe).collect();
        assert_eq!(keys, [true, false, false, false]);
        // Every unit start convinces a fresh scanner at a structural position; the key unit
        // also convinces a blind search.
        let fresh = FramedScanner::new(FramedKind::Av1, Some(&cfg), 640, 360);
        let mut w = Window::new(&data, 1 << 16);
        let p = fresh.probe(&mut w, 0, data.len() as u64).unwrap().unwrap();
        assert!(VideoScanner::accepts(&p, false));
        // Without the configuration nothing can be checked before a sequence header.
        let mut bare = FramedScanner::new(FramedKind::Av1, None, 640, 360);
        let tail = &data[units[0].len()..];
        assert!(walk(&mut bare, tail).aus.is_empty());
        let r = walk(&mut bare, &data);
        assert_eq!(r.aus.len(), 4);
        assert_eq!(bare.in_band_params, 1);
        // Cut inside the last unit.
        let r = walk(&mut s_fresh(&cfg), &data[..video_end - 20]);
        assert_eq!(r.aus.len(), 3);
        assert!(r.truncated);
    }

    fn s_fresh(cfg: &[u8]) -> FramedScanner {
        FramedScanner::new(FramedKind::Av1, Some(cfg), 640, 360)
    }
}
