//! Walking length-prefixed H.264/HEVC NAL units and grouping them into access units (frames).
//!
//! Inside an MP4 every video sample is a run of NAL units, each preceded by its length (1, 2
//! or 4 bytes, big-endian). A run of samples written back to back is therefore a chain: read a
//! length, check the NAL header behind it, jump to the end, repeat. Where the chain breaks, the
//! video chunk has ended and something else (audio, metadata, padding) begins.
//!
//! A NAL is accepted only when its header is legal and its body fits its type:
//!
//! - slices: the complete slice header parses against the known parameter sets (HEVC: up to
//!   the alignment bit; H.264: every field in range and, with CABAC, the alignment ones);
//! - access unit delimiters, end-of-sequence/-stream units: exact length and bit pattern;
//! - SEI: the message list fills the payload exactly and ends with the stop byte;
//! - filler data: `0xFF` bytes then `0x80`;
//! - parameter sets: they parse (and are learned when they occur in-band).
//!
//! Every NAL must also end on a non-zero byte (both standards require it).

use std::io;

use crate::codec::avc::{self, AvcConfig};
use crate::codec::bits::unescape;
use crate::codec::hevc::{self, HevcConfig};

use super::avc_check::{self, FullPps, FullSps, SliceInfo};
use super::entry::VideoKind;
use super::window::Window;

/// Bytes of a slice NAL read for header checks.
const HEVC_HEAD: usize = 4096;
const AVC_HEAD: usize = 2048;
/// Largest SEI or filler NAL read completely for a structure check.
const FULL_CHECK: u64 = 256 << 10;
/// NAL units looked through when searching for the first slice of an access unit.
const MAX_PREFIX_NALS: usize = 32;

/// Parameter sets known so far (from the template or in-band).
#[derive(Clone, Debug)]
pub struct ParamSets {
    pub hevc: HevcConfig,
    pub avc_sps: Vec<FullSps>,
    pub avc_pps: Vec<FullPps>,
    pub avc: AvcConfig,
}

impl ParamSets {
    fn empty(ls: u8) -> Self {
        ParamSets {
            hevc: HevcConfig {
                length_size: ls,
                sps: Vec::new(),
                pps: Vec::new(),
            },
            avc_sps: Vec::new(),
            avc_pps: Vec::new(),
            avc: AvcConfig {
                length_size: ls,
                sps: Vec::new(),
                pps: Vec::new(),
            },
        }
    }

    fn known(&self, kind: VideoKind) -> bool {
        match kind {
            VideoKind::Hevc => !self.hevc.pps.is_empty() && !self.hevc.sps.is_empty(),
            VideoKind::Avc => !self.avc_pps.is_empty() && !self.avc_sps.is_empty(),
        }
    }

    fn apply(&mut self, p: &Param) {
        match p {
            Param::HevcSps(s) => {
                self.hevc.sps.retain(|x| x.id != s.id);
                self.hevc.sps.push(s.clone());
            }
            Param::HevcPps(s) => {
                self.hevc.pps.retain(|x| x.id != s.id);
                self.hevc.pps.push(s.clone());
            }
            Param::AvcSps(f, s) => {
                self.avc_sps.retain(|x| x.id != f.id);
                self.avc_sps.push(f.clone());
                self.avc.sps.retain(|x| x.id != s.id);
                self.avc.sps.push(s.clone());
            }
            Param::AvcPps(f, s) => {
                self.avc_pps.retain(|x| x.id != f.id);
                self.avc_pps.push(f.clone());
                self.avc.pps.retain(|x| x.id != s.id);
                self.avc.pps.push(s.clone());
            }
            Param::Vps => {}
        }
    }
}

/// A parameter set found in the stream.
#[derive(Clone, Debug)]
pub enum Param {
    Vps,
    HevcSps(hevc::Sps),
    HevcPps(hevc::Pps),
    AvcSps(FullSps, avc::Sps),
    AvcPps(FullPps, avc::Pps),
}

/// A slice.
#[derive(Clone, Debug)]
pub struct Vcl {
    pub nal_type: u8,
    /// First slice of a picture.
    pub first: bool,
    /// Header evidence: 3 complete strong parse, 2 complete without an alignment check,
    /// 1 partial, 0 parameter sets unknown.
    pub score: i32,
    pub hevc: Option<hevc::Slice>,
    pub avc_slice: Option<avc::Slice>,
    pub avc_info: Option<SliceInfo>,
}

#[derive(Clone, Debug)]
pub enum Class {
    Vcl(Vcl),
    /// Starts a new access unit when it follows a slice (AUD, SEI, parameter sets).
    Prefix {
        strong: bool,
        param: Option<Param>,
    },
    /// Belongs to the access unit before it (suffix SEI, filler, end of sequence).
    Suffix,
}

#[derive(Clone, Debug)]
pub struct Nal {
    pub start: u64,
    pub end: u64,
    pub class: Class,
}

pub enum Check {
    Valid(Nal),
    /// The header is plausible but the unit runs past the end of the data.
    Truncated,
    Invalid,
}

/// One frame found.
#[derive(Clone, Debug)]
pub struct Au {
    pub offset: u64,
    pub size: u64,
    pub keyframe: bool,
    /// `(sequence, poc)`, display order key.
    pub order: Option<(u32, i64)>,
    /// NAL type of the first slice.
    pub nal_type: u8,
}

/// Result of probing for a frame start.
#[derive(Debug)]
pub struct Probe {
    pub score: i32,
    /// End of the first slice NAL unit.
    pub vcl_end: u64,
    /// A valid NAL unit (or the end of the data) follows that slice.
    pub next_valid: bool,
    /// The header cannot follow from the last frame's.
    pub contradicts: bool,
}

/// Facts about the last frame, for continuity checks.
#[derive(Clone, Copy, Debug, Default)]
struct Last {
    avc_frame_num: Option<u32>,
    avc_ref_frame_num: Option<u32>,
    hevc_poc_lsb: Option<(u32, u32)>,
}

pub struct VideoScanner {
    pub kind: VideoKind,
    pub ls: u8,
    pub layered: bool,
    /// Dolby Vision RPU NAL units (HEVC type 62) are part of the stream.
    pub dolby: bool,
    pub params: ParamSets,
    /// The template supplied parameter sets: in-band ones must agree with them.
    config_params: bool,
    pub max_nal: u64,
    pub max_au: u64,
    /// HEVC CRA pictures are keyframes: `Some` as told, `None` = only when no RASL picture
    /// follows (decided by the caller after the scan).
    pub cra_sync: Option<bool>,
    pub in_band_params: u32,
    last: Option<Last>,
    /// Frames may have been lost since `last`: a mismatch is no evidence against a frame.
    stale: bool,
    hevc_poc: hevc::PocTracker,
    avc_poc: avc::PocTracker,
    pub poc_errors: u32,
    /// Frames committed and the largest seen, to tighten the length limit as the scan
    /// learns the stream.
    seen: u64,
    largest: u64,
}

/// Splits an `avcC`/`hvcC` payload into its parameter set NAL units.
pub(crate) fn config_nals(kind: VideoKind, cfg: &[u8]) -> (Option<u8>, Vec<Vec<u8>>) {
    let mut out = Vec::new();
    let get = |i: usize| cfg.get(i).copied();
    match kind {
        VideoKind::Avc => {
            let Some(ls) = get(4).map(|b| (b & 3) + 1) else {
                return (None, out);
            };
            let mut pos = 5;
            for k in 0..2 {
                let Some(c) = get(pos) else { break };
                let count = if k == 0 { c & 0x1f } else { c };
                pos += 1;
                for _ in 0..count {
                    let (Some(a), Some(b)) = (get(pos), get(pos + 1)) else {
                        return (Some(ls), out);
                    };
                    let len = u16::from_be_bytes([a, b]) as usize;
                    let Some(nal) = cfg.get(pos + 2..pos + 2 + len) else {
                        return (Some(ls), out);
                    };
                    out.push(nal.to_vec());
                    pos += 2 + len;
                }
            }
            (Some(ls), out)
        }
        VideoKind::Hevc => {
            let Some(ls) = get(21).map(|b| (b & 3) + 1) else {
                return (None, out);
            };
            let n = get(22).unwrap_or(0) as usize;
            let mut pos = 23;
            for _ in 0..n {
                let (Some(_), Some(a), Some(b)) = (get(pos), get(pos + 1), get(pos + 2)) else {
                    break;
                };
                let count = u16::from_be_bytes([a, b]);
                pos += 3;
                for _ in 0..count {
                    let (Some(a), Some(b)) = (get(pos), get(pos + 1)) else {
                        return (Some(ls), out);
                    };
                    let len = u16::from_be_bytes([a, b]) as usize;
                    let Some(nal) = cfg.get(pos + 2..pos + 2 + len) else {
                        return (Some(ls), out);
                    };
                    out.push(nal.to_vec());
                    pos += 2 + len;
                }
            }
            (Some(ls), out)
        }
    }
}

/// Parses a parameter set NAL unit (header included).
fn parse_param(kind: VideoKind, nal: &[u8]) -> Option<Param> {
    match kind {
        VideoKind::Hevc => {
            let t = hevc::nal_type(*nal.first()?);
            let rbsp = unescape(nal.get(2..)?);
            match t {
                32 => Some(Param::Vps),
                33 => hevc::parse_sps(&rbsp).ok().map(Param::HevcSps),
                34 => hevc::parse_pps(&rbsp).ok().map(Param::HevcPps),
                _ => None,
            }
        }
        VideoKind::Avc => {
            let t = *nal.first()? & 0x1f;
            let rbsp = unescape(nal.get(1..)?);
            match t {
                7 => Some(Param::AvcSps(
                    avc_check::parse_sps(&rbsp).ok()?,
                    avc::parse_sps(&rbsp).ok()?,
                )),
                8 => Some(Param::AvcPps(
                    avc_check::parse_pps(&rbsp).ok()?,
                    avc::parse_pps(&rbsp).ok()?,
                )),
                _ => None,
            }
        }
    }
}

/// True when an SEI RBSP is a list of messages that fills it exactly, then the stop byte.
fn sei_ok(rbsp: &[u8]) -> bool {
    // Some writers keep zero bytes after the stop bit (trailing_zero_8bits).
    let end = rbsp.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let rbsp = &rbsp[..end];
    let mut i = 0;
    for _ in 0..64 {
        let read = |i: &mut usize| -> Option<usize> {
            let mut v = 0usize;
            loop {
                let b = *rbsp.get(*i)?;
                *i += 1;
                v += b as usize;
                if b != 0xff {
                    return Some(v);
                }
            }
        };
        let Some(kind) = read(&mut i) else {
            return false;
        };
        let Some(size) = read(&mut i) else {
            return false;
        };
        // Empty messages and unassigned payload types do not occur in real streams.
        if size == 0 || kind > 255 {
            return false;
        }
        i += size;
        if i + 1 == rbsp.len() && rbsp[i] == 0x80 {
            return true;
        }
        if i + 1 > rbsp.len() {
            return false;
        }
    }
    false
}

/// Whether the zero bytes at the end of a NAL unit are legal padding. `tail` is the unit's last
/// (up to 32) bytes and `unit` its size with the length prefix.
///
/// - Up to 7 zero bytes after the stop bit: Canon pads with up to 3, and `trailing_zero_8bits`
///   is legal.
/// - Up to 15 zero bytes when the unit, prefix included, fills a whole number of 16-byte blocks:
///   the encoder of many Android phones (Samsung, Motorola) pads every frame like that.
/// - Up to 31 zero bytes when the unit, prefix included, fills a whole number of 32-byte
///   blocks: Ambarella encoders (Insta360) pad every frame to a multiple of 32 bytes inside the
///   last NAL unit's length.
///
/// A longer run means a wrong length ran into padding or empty space.
pub fn trailing_zeros_ok(tail: &[u8], unit: u64) -> bool {
    let z = tail.iter().rev().take_while(|&&b| b == 0).count();
    if z == tail.len() {
        return false;
    }
    z <= 7 || (z < 16 && unit % 16 == 0) || (z < 32 && unit % 32 == 0)
}

impl VideoScanner {
    pub fn new(kind: VideoKind, config: Option<&[u8]>, ls_hint: u8, layered: bool) -> Self {
        let (cfg_ls, nals) = config.map_or((None, Vec::new()), |c| config_nals(kind, c));
        let ls = if matches!(ls_hint, 1 | 2 | 4) {
            ls_hint
        } else {
            cfg_ls.filter(|l| matches!(l, 1 | 2 | 4)).unwrap_or(4)
        };
        let mut params = ParamSets::empty(ls);
        for n in &nals {
            if let Some(p) = parse_param(kind, n) {
                params.apply(&p);
            }
        }
        let config_params = params.known(kind);
        VideoScanner {
            kind,
            ls,
            layered,
            dolby: false,
            config_params,
            params,
            max_nal: 64 << 20,
            max_au: 128 << 20,
            cra_sync: None,
            in_band_params: 0,
            last: None,
            stale: false,
            hevc_poc: hevc::PocTracker::default(),
            avc_poc: avc::PocTracker::default(),
            poc_errors: 0,
            seen: 0,
            largest: 0,
        }
    }

    /// Longest NAL unit accepted: the configured cap, tightened to 8× the largest frame once
    /// enough frames have been seen.
    pub fn nal_limit(&self) -> u64 {
        let mut limit = self.max_nal;
        // A coded H.264 picture is never much larger than the raw picture: 256 luma samples
        // per macroblock, at most 3 planes of 16 bits (4:4:4), plus slack for headers.
        let mbs = self.params.avc_sps.iter().map(|s| s.mbs as u64).max();
        if let Some(mbs) = mbs.filter(|&m| m > 0) {
            limit = limit.min(mbs * 1536 + (1 << 20));
        }
        if self.seen >= 16 {
            limit = limit.min((self.largest * 4).max(2 << 20));
        }
        limit
    }

    /// Whether a frame of `len` bytes is like the ones seen so far: none was half as large.
    pub fn usual(&self, len: u64) -> bool {
        self.seen < 8 || len <= (self.largest * 2).max(64 << 10)
    }

    /// True once parameter sets are known (from the template or the stream).
    pub fn has_params(&self) -> bool {
        self.params.known(self.kind)
    }

    /// Cheap test of the bytes at a candidate NAL start: length and header byte(s).
    pub fn prefilter(&self, b: &[u8]) -> bool {
        let ls = self.ls as usize;
        if b.len() < ls + 2 {
            return false;
        }
        let len = b[..ls].iter().fold(0u64, |a, &x| (a << 8) | x as u64);
        if len < 1 || len > self.nal_limit() {
            return false;
        }
        let h0 = b[ls];
        if h0 & 0x80 != 0 {
            return false;
        }
        match self.kind {
            VideoKind::Hevc => {
                let t = (h0 >> 1) & 0x3f;
                let h1 = b[ls + 1];
                let layer = ((h0 & 1) << 5) | (h1 >> 3);
                (t <= 9 || (16..=21).contains(&t) || (32..=40).contains(&t) || self.rpu(t))
                    && h1 & 7 != 0
                    && (layer == 0 || (self.layered && layer == 1))
            }
            VideoKind::Avc => match h0 & 0x1f {
                2..=4 => self.partitions(),
                t => (1..=13).contains(&t),
            },
        }
    }

    fn rpu(&self, t: u8) -> bool {
        self.dolby && t == 62
    }

    /// Zero bytes (1 to 7) at `pos` that pad a frame to an 8-byte boundary, when a NAL unit
    /// length prefix follows them.
    pub fn zero_pad(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Option<u64>> {
        let b = w.get(pos, 16)?;
        let z = b.iter().take(7).take_while(|&&x| x == 0).count() as u64;
        if z == 0 || (pos + z) % 8 != 0 || pos + z >= limit {
            return Ok(None);
        }
        Ok(self.prefilter(&b[z as usize..]).then_some(z))
    }

    /// H.264 data partitions (NAL types 2-4) exist only in the Extended profile.
    fn partitions(&self) -> bool {
        self.params.avc_sps.iter().any(|s| s.profile == 88)
    }

    /// Checks the NAL unit whose length prefix starts at `pos`, using `params` for slices.
    pub fn check_nal_with(
        &self,
        w: &mut Window,
        pos: u64,
        limit: u64,
        params: &ParamSets,
    ) -> io::Result<Check> {
        let ls = self.ls as u64;
        if pos + ls > limit {
            return Ok(if pos < limit {
                Check::Truncated
            } else {
                Check::Invalid
            });
        }
        let Some(len) = w.be(pos, self.ls as usize)? else {
            return Ok(Check::Truncated);
        };
        let min_len = if self.kind == VideoKind::Hevc { 2 } else { 1 };
        if len < min_len || len > self.nal_limit() {
            return Ok(Check::Invalid);
        }
        let start = pos + ls;
        let end = start + len;
        let head_cap = if self.kind == VideoKind::Hevc {
            HEVC_HEAD
        } else {
            AVC_HEAD
        };
        let head = w.get(start, (len as usize).min(head_cap))?.to_vec();
        if head.is_empty() {
            return Ok(Check::Truncated);
        }
        // Header.
        let (t, header_ok) = match self.kind {
            VideoKind::Hevc => {
                if head.len() < 2 {
                    return Ok(Check::Truncated);
                }
                let t = (head[0] >> 1) & 0x3f;
                let layer = ((head[0] & 1) << 5) | (head[1] >> 3);
                let tid1 = head[1] & 7;
                let mut ok = head[0] & 0x80 == 0
                    && tid1 != 0
                    && (layer == 0 || (self.layered && layer == 1))
                    && (t <= 9 || (16..=21).contains(&t) || (32..=40).contains(&t) || self.rpu(t));
                if (16..=21).contains(&t) || (32..=34).contains(&t) || t == 36 || t == 37 {
                    ok &= tid1 == 1;
                }
                (t, ok)
            }
            VideoKind::Avc => {
                let t = head[0] & 0x1f;
                let ref_idc = (head[0] >> 5) & 3;
                let ok = head[0] & 0x80 == 0
                    && match t {
                        1 => true,
                        2..=4 => self.partitions(),
                        5 => ref_idc != 0,
                        6 | 9..=12 => ref_idc == 0,
                        7 | 8 | 13 => true,
                        _ => false,
                    };
                (t, ok)
            }
        };
        if !header_ok {
            return Ok(Check::Invalid);
        }
        if end > limit {
            return Ok(Check::Truncated);
        }
        // A NAL ends with its stop bit. Some writers (Canon) pad it with a few zero bytes;
        // a long run of zeros at the end is padding a wrong length ran into.
        if w.byte(end - 1)? == Some(0)
            && !trailing_zeros_ok(w.get(end - len.min(32), len.min(32) as usize)?, ls + len)
        {
            return Ok(Check::Invalid);
        }
        let class = match self.classify(w, &head, t, start, len, params)? {
            Some(c) => c,
            None => return Ok(Check::Invalid),
        };
        Ok(Check::Valid(Nal {
            start: pos,
            end,
            class,
        }))
    }

    fn classify(
        &self,
        w: &mut Window,
        head: &[u8],
        t: u8,
        start: u64,
        len: u64,
        params: &ParamSets,
    ) -> io::Result<Option<Class>> {
        let hdr = if self.kind == VideoKind::Hevc { 2 } else { 1 };
        let whole = |w: &mut Window| -> io::Result<Option<Vec<u8>>> {
            if len > FULL_CHECK {
                return Ok(None);
            }
            Ok(Some(w.get(start, len as usize)?.to_vec()))
        };
        match self.kind {
            VideoKind::Hevc => {
                match t {
                    0..=9 | 16..=21 => Ok(self.hevc_slice(head, t, params).map(Class::Vcl)),
                    32..=34 => Ok(match whole(w)? {
                        Some(nal) if nal.len() >= if t == 34 { 4 } else { 12 } => {
                            self.param_class(parse_param(self.kind, &nal))
                        }
                        _ => None,
                    }),
                    35 => Ok(
                        (len == 3 && head[2] & 0x1f == 0x10 && head[2] >> 5 <= 2).then_some(
                            Class::Prefix {
                                strong: true,
                                param: None,
                            },
                        ),
                    ),
                    36 | 37 => Ok((len == 2).then_some(Class::Suffix)),
                    // Dolby Vision RPU: `rpu_nal_prefix` 25 after the header.
                    62 => Ok((self.dolby && len >= 8 && head.get(2) == Some(&0x19))
                        .then_some(Class::Suffix)),
                    38 => Ok(self.filler_ok(w, start, len, hdr)?.then_some(Class::Suffix)),
                    39 | 40 => {
                        let ok = match whole(w)? {
                            Some(nal) => sei_ok(&unescape(&nal[hdr as usize..])),
                            None => true,
                        };
                        Ok(ok.then_some(if t == 39 {
                            Class::Prefix {
                                strong: len <= FULL_CHECK,
                                param: None,
                            }
                        } else {
                            Class::Suffix
                        }))
                    }
                    _ => Ok(None),
                }
            }
            VideoKind::Avc => match t {
                1..=5 => Ok(self.avc_slice(head, params).map(Class::Vcl)),
                7 | 8 => Ok(match whole(w)? {
                    Some(nal) if nal.len() >= if t == 8 { 2 } else { 4 } => {
                        self.param_class(parse_param(self.kind, &nal))
                    }
                    _ => None,
                }),
                9 => Ok(
                    (len == 2 && head[1] & 0x1f == 0x10).then_some(Class::Prefix {
                        strong: true,
                        param: None,
                    }),
                ),
                10 | 11 => Ok((len == 1).then_some(Class::Suffix)),
                12 => Ok(self.filler_ok(w, start, len, hdr)?.then_some(Class::Suffix)),
                6 => {
                    let ok = match whole(w)? {
                        Some(nal) => sei_ok(&unescape(&nal[hdr as usize..])),
                        None => true,
                    };
                    Ok(ok.then_some(Class::Prefix {
                        strong: len <= FULL_CHECK,
                        param: None,
                    }))
                }
                13 => Ok(Some(Class::Prefix {
                    strong: false,
                    param: None,
                })),
                _ => Ok(None),
            },
        }
    }

    /// A parameter set found in the stream. When the template supplied parameter sets, one
    /// with the same id must agree with them: a "parameter set" read from padding before a
    /// frame would otherwise replace the real one.
    fn param_class(&self, p: Option<Param>) -> Option<Class> {
        let p = p?;
        if self.config_params {
            let base = &self.params;
            let conflict = match &p {
                Param::Vps => false,
                Param::HevcSps(x) => base.hevc.sps.iter().any(|y| y.id == x.id && y != x),
                Param::HevcPps(x) => base.hevc.pps.iter().any(|y| y.id == x.id && y != x),
                Param::AvcSps(f, _) => base.avc_sps.iter().any(|y| y.id == f.id && y != f),
                Param::AvcPps(f, _) => base.avc_pps.iter().any(|y| y.id == f.id && y != f),
            };
            if conflict {
                return None;
            }
        }
        Some(Class::Prefix {
            strong: true,
            param: Some(p),
        })
    }

    fn filler_ok(&self, w: &mut Window, start: u64, len: u64, hdr: u64) -> io::Result<bool> {
        if len <= hdr {
            return Ok(false);
        }
        let body = len - hdr;
        let check = body.min(4096);
        let a = w.get(start + hdr, check as usize)?.to_vec();
        let last = w.byte(start + len - 1)?;
        let ff = a[..a.len().saturating_sub(if body <= 4096 { 1 } else { 0 })]
            .iter()
            .all(|&b| b == 0xff);
        Ok(ff && last == Some(0x80))
    }

    fn hevc_slice(&self, head: &[u8], t: u8, params: &ParamSets) -> Option<Vcl> {
        if head.len() < 3 {
            return None;
        }
        let first = head[2] & 0x80 != 0;
        let mut v = Vcl {
            nal_type: t,
            first,
            score: 0,
            hevc: None,
            avc_slice: None,
            avc_info: None,
        };
        if !params.known(VideoKind::Hevc) {
            return Some(v);
        }
        match hevc::check_slice(head, &params.hevc) {
            Ok(Some(c)) => {
                if c.first_in_picture != first {
                    return None;
                }
                if hevc::is_irap(t) && c.slice_type != 2 {
                    return None;
                }
                v.score = 3;
            }
            Ok(None) => v.score = 1,
            Err(_) => return None,
        }
        if first {
            v.hevc = Some(hevc::parse_slice(head, &params.hevc).ok()?);
        }
        Some(v)
    }

    fn avc_slice(&self, head: &[u8], params: &ParamSets) -> Option<Vcl> {
        if head.len() < 2 {
            return None;
        }
        let rbsp = unescape(&head[1..]);
        let first_bit = rbsp.first().is_some_and(|b| b & 0x80 != 0);
        let mut v = Vcl {
            nal_type: head[0] & 0x1f,
            first: first_bit,
            score: 0,
            hevc: None,
            avc_slice: None,
            avc_info: None,
        };
        if !params.known(VideoKind::Avc) {
            return Some(v);
        }
        let info = avc_check::parse_slice(head, &rbsp, &params.avc_sps, &params.avc_pps).ok()?;
        let cabac = params
            .avc_pps
            .iter()
            .find(|p| p.id == info.pps_id)
            .is_some_and(|p| p.cabac);
        v.first = info.first_mb == 0;
        // A complete IDR header is strong on its own (type, intra slice type, frame_num 0);
        // other CAVLC slices have no alignment bits to check.
        v.score = match (info.complete, cabac || info.nal_type == 5) {
            (true, true) => 3,
            (true, false) => 2,
            _ => 1,
        };
        v.avc_info = Some(info);
        if v.first {
            v.avc_slice = avc::parse_slice(head, &params.avc).ok();
        }
        Some(v)
    }

    pub fn check_nal(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Check> {
        self.check_nal_with(w, pos, limit, &self.params)
    }

    /// Continuity of a first slice with the last committed frame: +1 fits, 0 unknown, -2
    /// contradicts.
    fn continuity(&self, v: &Vcl) -> i32 {
        let Some(last) = self.last else { return 0 };
        match self.kind {
            VideoKind::Avc => {
                let Some(info) = v.avc_info else { return 0 };
                if info.nal_type == 5 {
                    return 0;
                }
                let Some(r) = last.avc_ref_frame_num.or(last.avc_frame_num) else {
                    return 0;
                };
                let max = 1u32 << info.log2_max_frame_num;
                if info.frame_num == r || info.frame_num == (r + 1) % max {
                    1
                } else if info.gaps_allowed || self.stale {
                    0
                } else {
                    -2
                }
            }
            VideoKind::Hevc => {
                let (Some(s), Some((lsb, max))) = (v.hevc, last.hevc_poc_lsb) else {
                    return 0;
                };
                if hevc::is_irap(s.nal_type) || max == 0 {
                    return 0;
                }
                let d = (s.poc_lsb as i64 - lsb as i64).rem_euclid(max as i64);
                let d = d.min(max as i64 - d);
                if d <= 16 {
                    1
                } else if d > 64 && !self.stale {
                    -1
                } else {
                    0
                }
            }
        }
    }

    /// Scores a frame start at `pos`: walks prefix NAL units (delimiter, SEI, parameter sets)
    /// to the first slice and adds the evidence up. `None` when no frame can start here.
    pub fn probe(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Option<Probe>> {
        let mut p = pos;
        let mut bonus = 0;
        let mut overlay: Option<ParamSets> = None;
        for _ in 0..MAX_PREFIX_NALS {
            let params = overlay.as_ref().unwrap_or(&self.params);
            let nal = match self.check_nal_with(w, p, limit, params)? {
                Check::Valid(n) => n,
                _ => return Ok(None),
            };
            match &nal.class {
                Class::Vcl(v) => {
                    if !v.first {
                        return Ok(None);
                    }
                    let continuity = self.continuity(v);
                    let mut score = v.score + bonus.min(1) + continuity;
                    let mut next_valid = true;
                    if nal.end == limit {
                        score += 1;
                    } else if let Check::Valid(_) =
                        self.check_nal_with(w, nal.end, limit, params)?
                    {
                        score += 2;
                    } else if let Some(z) = self.zero_pad(w, nal.end, limit)? {
                        // Padding to an 8-byte boundary, then the next frame.
                        if let Check::Valid(_) =
                            self.check_nal_with(w, nal.end + z, limit, params)?
                        {
                            score += 2;
                        } else {
                            next_valid = false;
                        }
                    } else {
                        next_valid = false;
                    }
                    if v.score == 0 && !self.params.known(self.kind) && overlay.is_none() {
                        // Nothing to check the slice against: only a chain says it is video.
                        score = score.min(2);
                    }
                    return Ok(Some(Probe {
                        score,
                        vcl_end: nal.end,
                        next_valid,
                        contradicts: continuity < 0,
                    }));
                }
                Class::Prefix { strong, param } => {
                    if *strong {
                        bonus += 1;
                    }
                    if let Some(prm) = param {
                        overlay
                            .get_or_insert_with(|| self.params.clone())
                            .apply(prm);
                    }
                }
                Class::Suffix => return Ok(None),
            }
            p = nal.end;
        }
        Ok(None)
    }

    /// Like [`VideoScanner::probe`], but gives way to a better start just after `pos`.
    ///
    /// Some cameras pad frames with stale buffer bytes, which can be an exact copy of the
    /// start of a frame (length, NAL header, slice header). Such a copy parses as well as the
    /// real frame, but its length leads nowhere. When the unit at `pos` is not followed by a
    /// valid unit and one starting up to 16 bytes later is, the later one is the frame.
    pub fn probe_here(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Option<Probe>> {
        let Some(p) = self.probe(w, pos, limit)? else {
            return Ok(None);
        };
        if p.next_valid {
            return Ok(Some(p));
        }
        for d in 1..=16u64 {
            let q = pos + d;
            if q >= limit {
                break;
            }
            let head = w.get(q, 8)?;
            if !self.prefilter(head) {
                continue;
            }
            if let Some(o) = self.probe(w, q, limit)? {
                if o.next_valid && o.score > p.score {
                    return Ok(None);
                }
            }
        }
        Ok(Some(p))
    }

    /// Frame start acceptance threshold: `predicted` when the position comes from structure
    /// (end of a chunk or frame), not from a blind byte search.
    pub fn accepts(probe: &Probe, predicted: bool) -> bool {
        probe.score >= if predicted { 3 } else { 4 }
    }

    /// Walks a run of frames starting at `pos` (already probed). Stops where the NAL chain
    /// breaks or the data ends.
    pub fn walk_run(&mut self, w: &mut Window, pos: u64, limit: u64) -> io::Result<Run> {
        let mut run = Run {
            aus: Vec::new(),
            end: pos,
            truncated: false,
        };
        let mut au_start = pos;
        let mut has_vcl = false;
        let mut pending: Option<u64> = None;
        let mut pending_params: Vec<Param> = Vec::new();
        let mut first_vcl: Option<Vcl> = None;
        let mut p = pos;
        loop {
            if p >= limit {
                if has_vcl {
                    let end = pending.unwrap_or(p);
                    self.commit(&mut run, au_start, end, first_vcl.take());
                    run.end = end;
                } else {
                    run.end = au_start;
                }
                return Ok(run);
            }
            let chk = self.check_nal(w, p, limit)?;
            let nal = match chk {
                Check::Valid(n) => n,
                Check::Invalid => {
                    if has_vcl {
                        let end = pending.unwrap_or(p);
                        self.commit(&mut run, au_start, end, first_vcl.take());
                        run.end = end;
                    } else {
                        run.end = au_start;
                    }
                    return Ok(run);
                }
                Check::Truncated => {
                    // A long length near the end proves nothing by itself: only a unit whose
                    // header checks as the first slice of a frame shows the data was cut
                    // inside a frame.
                    let cut_frame = self.cut_at(w, p, limit)?;
                    if has_vcl && pending.is_none() && self.cut_slice_continues(w, p, limit)? {
                        // The cut unit is another slice of this frame: the frame is
                        // incomplete.
                        run.end = au_start;
                        run.truncated = true;
                        return Ok(run);
                    }
                    if has_vcl {
                        let end = pending.unwrap_or(p);
                        self.commit(&mut run, au_start, end, first_vcl.take());
                        run.end = end;
                        run.truncated = cut_frame || pending.is_some();
                    } else {
                        run.end = au_start;
                        run.truncated = cut_frame;
                    }
                    return Ok(run);
                }
            };
            match nal.class {
                Class::Vcl(v) => {
                    if v.first {
                        if has_vcl {
                            let new_start = pending.unwrap_or(p);
                            self.commit(&mut run, au_start, new_start, first_vcl.take());
                            let ok = match self.probe_here(w, new_start, limit)? {
                                Some(pr) => Self::accepts(&pr, true),
                                None => false,
                            };
                            if !ok {
                                run.end = new_start;
                                return Ok(run);
                            }
                            au_start = new_start;
                        }
                        for prm in pending_params.drain(..) {
                            self.params.apply(&prm);
                            self.in_band_params += 1;
                        }
                        // Re-check the slice now that in-band parameter sets are applied.
                        let v = match self.check_nal(w, p, limit)? {
                            Check::Valid(Nal {
                                class: Class::Vcl(v2),
                                ..
                            }) => v2,
                            _ => v,
                        };
                        first_vcl = Some(v);
                        has_vcl = true;
                        pending = None;
                    } else {
                        if !has_vcl {
                            run.end = au_start;
                            return Ok(run);
                        }
                        pending = None;
                    }
                }
                Class::Prefix { param, .. } => {
                    if has_vcl && pending.is_none() {
                        pending = Some(p);
                    }
                    if let Some(prm) = param {
                        if has_vcl {
                            pending_params.push(prm);
                        } else {
                            self.params.apply(&prm);
                            self.in_band_params += 1;
                        }
                    }
                }
                Class::Suffix => {
                    if !has_vcl || pending.is_some() {
                        let end = pending.unwrap_or(p);
                        if has_vcl {
                            self.commit(&mut run, au_start, end, first_vcl.take());
                            run.end = end;
                        } else {
                            run.end = au_start;
                        }
                        return Ok(run);
                    }
                }
            }
            if nal.end - au_start > self.max_au {
                run.end = au_start;
                return Ok(run);
            }
            p = nal.end;
        }
    }

    fn commit(&mut self, run: &mut Run, start: u64, end: u64, v: Option<Vcl>) {
        let Some(v) = v else { return };
        let mut order = None;
        let mut last = Last::default();
        let keyframe;
        match self.kind {
            VideoKind::Hevc => {
                keyframe = matches!(v.nal_type, 16..=20)
                    || (v.nal_type == 21 && self.cra_sync != Some(false));
                if let Some(s) = v.hevc {
                    order = Some(self.hevc_poc.next(&s));
                    last.hevc_poc_lsb = Some((s.poc_lsb, s.max_poc_lsb));
                } else {
                    self.poc_errors += 1;
                }
            }
            VideoKind::Avc => {
                keyframe = v.nal_type == 5;
                if let Some(s) = v.avc_slice {
                    match self.avc_poc.next(&s) {
                        Ok(o) => order = Some(o),
                        Err(_) => self.poc_errors += 1,
                    }
                } else {
                    self.poc_errors += 1;
                }
                if let Some(i) = v.avc_info {
                    last.avc_frame_num = Some(i.frame_num);
                    let prev_ref = self.last.and_then(|l| l.avc_ref_frame_num);
                    last.avc_ref_frame_num = if i.nal_ref_idc != 0 {
                        Some(i.frame_num)
                    } else {
                        prev_ref
                    };
                }
            }
        }
        self.last = Some(last);
        self.stale = false;
        self.seen += 1;
        self.largest = self.largest.max(end - start);
        run.aus.push(Au {
            offset: start,
            size: end - start,
            keyframe,
            order,
            nal_type: v.nal_type,
        });
    }

    /// True when a NAL unit with a plausible header starts at `pos` but runs past the end.
    pub fn cut_at(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<bool> {
        let head = w.get(pos, 8)?;
        if !self.prefilter(head) {
            return Ok(false);
        }
        if !matches!(self.check_nal(w, pos, limit)?, Check::Truncated) {
            return Ok(false);
        }
        // Only the first slice of a frame whose header checks completely counts: any byte
        // near the end of the data can look like the start of a long unit.
        let ls = self.ls as u64;
        let avail = limit.saturating_sub(pos + ls) as usize;
        let cap = if self.kind == VideoKind::Hevc {
            HEVC_HEAD
        } else {
            AVC_HEAD
        };
        let nal = w.get(pos + ls, avail.min(cap))?.to_vec();
        if nal.len() < 3 {
            return Ok(false);
        }
        let v = match self.kind {
            VideoKind::Hevc => {
                let t = (nal[0] >> 1) & 0x3f;
                if !hevc::is_vcl(t) {
                    return Ok(false);
                }
                self.hevc_slice(&nal, t, &self.params)
            }
            VideoKind::Avc => {
                if !avc::is_vcl(nal[0] & 0x1f) {
                    return Ok(false);
                }
                self.avc_slice(&nal, &self.params)
            }
        };
        Ok(v.is_some_and(|v| v.first && v.score + self.continuity(&v) >= 3))
    }

    /// True when the unit cut by the end of the data looks like a later slice of the
    /// current frame (a slice NAL header whose first-slice flag is clear).
    fn cut_slice_continues(&self, w: &mut Window, pos: u64, limit: u64) -> io::Result<bool> {
        let ls = self.ls as u64;
        let h = w
            .get(pos + ls, limit.saturating_sub(pos + ls).min(3) as usize)?
            .to_vec();
        Ok(match self.kind {
            VideoKind::Hevc => {
                h.len() >= 3
                    && h[0] & 0x80 == 0
                    && hevc::is_vcl(hevc::nal_type(h[0]))
                    && h[1] & 7 != 0
                    && h[2] & 0x80 == 0
            }
            VideoKind::Avc => {
                h.len() >= 2 && h[0] & 0x80 == 0 && avc::is_vcl(h[0] & 0x1f) && h[1] & 0x80 == 0
            }
        })
    }

    /// Forgets continuity after a gap (lost frames).
    pub fn forget_continuity(&mut self) {
        self.stale = true;
    }
}

/// Frames found in one run.
pub struct Run {
    pub aus: Vec<Au>,
    /// Where the run stopped (end of the last complete frame).
    pub end: u64,
    /// The data ended inside a frame.
    pub truncated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sei_structure() {
        // type 5 (user data), size 2, payload, stop byte.
        assert!(sei_ok(&[5, 2, 0xaa, 0xbb, 0x80]));
        assert!(!sei_ok(&[5, 0, 0x80]));
        assert!(!sei_ok(&[5, 3, 0xaa, 0xbb, 0x80]));
        assert!(!sei_ok(&[5, 2, 0xaa, 0xbb, 0x81]));
    }

    #[test]
    fn trailing_zero_padding() {
        let tail = |z: usize| {
            let mut v = vec![0x5a; 32 - z.min(31)];
            v.resize(32, 0);
            v
        };
        // Up to 7 zero bytes anywhere.
        assert!(trailing_zeros_ok(&tail(7), 1001));
        assert!(!trailing_zeros_ok(&tail(8), 1001));
        // Android phones: up to 15 zero bytes that fill the unit to a multiple of 16.
        assert!(trailing_zeros_ok(&tail(15), 1008));
        assert!(!trailing_zeros_ok(&tail(16), 1008));
        assert!(!trailing_zeros_ok(&tail(8), 1009));
        // Ambarella (Insta360): up to 31 zero bytes that fill the unit to a multiple of 32.
        assert!(trailing_zeros_ok(&tail(31), 4 + 1020));
        assert!(!trailing_zeros_ok(&tail(31), 4 + 1021));
        // 32 zero bytes: a wrong length ran into empty space.
        assert!(!trailing_zeros_ok(&[0; 32], 1024));
        assert!(!trailing_zeros_ok(&[0; 3], 3));
    }
}
