//! Cutting a video elementary stream into pictures.
//!
//! A transport stream (and MXF, for some codecs) carries H.264, HEVC and MPEG-2 video as one
//! run of bytes in which every unit starts with `00 00 01`. An MP4 sample is one whole
//! picture. [`Splitter`] takes the bytes as they come, with the time stamps and the places
//! where bytes are missing, and returns [`Picture`]s in the form an MP4 sample needs:
//!
//! - H.264 and HEVC: units with a 4-byte length in front instead of the start code
//!   (ISO/IEC 14496-15). Parameter sets move to the sample entry. The coded data itself is
//!   copied unchanged.
//! - MPEG-2: the bytes as they are.
//!
//! Two fields coded one after the other become one picture, as players expect.
//!
//! A picture says how it depends on others ([`Picture::key`], [`Picture::reference`]) and
//! whether bytes are missing inside or before it, so the timeline can leave out exactly the
//! pictures that can no longer be decoded.

use std::collections::VecDeque;

use memchr::memmem;

use crate::codec::avc::{self, AvcConfig};
use crate::codec::bits::{BitReader, unescape};
use crate::codec::hevc::{self, HevcConfig};
use crate::fourcc::FourCC;
use crate::mp4::synth;

/// Longest unit (between two start codes) that is still taken for one: larger ones are data
/// the splitter lost its place in.
const MAX_UNIT: usize = 64 << 20;
/// Bytes of a slice read for its header.
const SLICE_HEAD: usize = 96;

/// Video codecs a [`Splitter`] cuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    Avc,
    Hevc,
    /// MPEG-1 and MPEG-2 video.
    Mpeg2,
}

/// How decoding can start at a picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Key {
    #[default]
    No,
    /// All its blocks are intra, but the stream does not mark it as a place to start.
    Intra,
    /// A marked place to start, but the pictures shown before it may refer to older ones
    /// (H.264 recovery point, HEVC CRA, MPEG-2 open GOP).
    Open,
    /// Nothing after it refers to anything before it.
    Clean,
}

/// Whether the pictures this one refers to are all there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Refs {
    /// The stream does not say.
    #[default]
    Unknown,
    Complete,
    Missing,
}

/// A display position as the stream stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderBits {
    /// The low bits, and how many values they have.
    pub low: u32,
    pub range: u32,
    /// H.264: the picture's place in the count of reference pictures, the range of that count,
    /// and how many such pictures a decoder keeps. A decoder makes up pictures for a jump in
    /// the count.
    pub count: Option<(u32, u32, u32)>,
}

/// One coded picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picture {
    pub data: Vec<u8>,
    /// Display and decode time in the source's ticks.
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub key: Key,
    /// Other pictures may refer to it.
    pub reference: bool,
    pub refs: Refs,
    /// `(sequence, display position)`: sorting by it gives display order.
    pub order: Option<(u32, i64)>,
    pub order_bits: Option<OrderBits>,
    /// Bytes are missing inside it.
    pub broken: bool,
    /// Bytes are missing somewhere between the picture before and this one.
    pub after_gap: bool,
    /// Where it starts in the input file.
    pub source: u64,
}

/// What the stream says about its picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    /// Shape of a pixel.
    pub sar: Option<(u32, u32)>,
    pub fps: Option<f64>,
    pub chroma: u32,
    pub bit_depth: u32,
    pub interlaced: bool,
    pub profile: u8,
    pub level: u8,
}

/// A time stamp and where in the stream it applies.
#[derive(Clone, Copy, Debug)]
struct Mark {
    at: u64,
    pts: Option<i64>,
    dts: Option<i64>,
    source: u64,
}

#[derive(Clone, Debug, Default)]
struct ParamSet {
    kind: u8,
    id: u32,
    nal: Vec<u8>,
    /// A later set reused the id with other content, so samples keep their own copies.
    varied: bool,
}

/// The picture being put together.
#[derive(Default)]
struct Open {
    pic: Picture,
    slices: u32,
    all_intra: bool,
    avc: Option<avc::Slice>,
    /// Which field came first, while its partner is still to come.
    field: Option<bool>,
    /// MPEG-2 `picture_structure` (3 is a whole frame).
    structure: u8,
    picture_type: u8,
    temporal_reference: u32,
}

/// Cuts one elementary stream into pictures.
pub struct Splitter {
    codec: Codec,
    buf: Vec<u8>,
    /// Stream position of `buf[0]`.
    base: u64,
    /// Stream position up to which start codes were looked for.
    scanned: u64,
    /// Stream position of the unit that is still open (its `00 00 01`).
    unit: Option<u64>,
    marks: VecDeque<Mark>,
    gaps: VecDeque<u64>,
    open: Option<Open>,
    /// A gap was seen since the last finished picture.
    gap_pending: bool,
    recovery_point: bool,
    closed_gop: bool,
    sets: Vec<ParamSet>,
    avc: AvcConfig,
    hevc: HevcConfig,
    avc_poc: avc::PocTracker,
    hevc_poc: hevc::PocTracker,
    last_ref_frame_num: Option<u32>,
    gop: u32,
    info: VideoInfo,
    sequence_header: Vec<u8>,
    done: VecDeque<Picture>,
}

impl Splitter {
    pub fn new(codec: Codec) -> Self {
        Splitter {
            codec,
            buf: Vec::new(),
            base: 0,
            scanned: 0,
            unit: None,
            marks: VecDeque::new(),
            gaps: VecDeque::new(),
            open: None,
            gap_pending: false,
            recovery_point: false,
            closed_gop: false,
            sets: Vec::new(),
            avc: AvcConfig {
                length_size: 4,
                sps: Vec::new(),
                pps: Vec::new(),
            },
            hevc: HevcConfig {
                length_size: 4,
                sps: Vec::new(),
                pps: Vec::new(),
            },
            avc_poc: avc::PocTracker::default(),
            hevc_poc: hevc::PocTracker::default(),
            last_ref_frame_num: None,
            gop: 0,
            info: VideoInfo::default(),
            sequence_header: Vec::new(),
            done: VecDeque::new(),
        }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// The next finished picture.
    pub fn next_picture(&mut self) -> Option<Picture> {
        self.done.pop_front()
    }

    /// Time stamps for the first picture that starts in the bytes pushed next. `source` is
    /// their place in the input file.
    pub fn stamp(&mut self, pts: Option<i64>, dts: Option<i64>, source: u64) {
        self.marks.push_back(Mark {
            at: self.end(),
            pts,
            dts,
            source,
        });
    }

    /// Bytes are missing here.
    pub fn gap(&mut self) {
        let at = self.end();
        if self.gaps.back() != Some(&at) {
            self.gaps.push_back(at);
        }
    }

    fn end(&self) -> u64 {
        self.base + self.buf.len() as u64
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        // A start code can straddle two pushes.
        let mut from = (self.scanned - self.base) as usize;
        let finder = memmem::Finder::new(&[0u8, 0, 1]);
        while let Some(i) = self.buf.get(from..).and_then(|b| finder.find(b)) {
            // The byte after the start code names the unit.
            if from + i + 3 >= self.buf.len() {
                break;
            }
            let at = self.base + (from + i) as u64;
            if let Some(start) = self.unit {
                self.unit(start, at);
            } else {
                self.drop_marks_before(at);
            }
            self.unit = Some(at);
            from += i + 3;
        }
        self.scanned = self
            .end()
            .saturating_sub(3)
            .max(self.base + from as u64)
            .min(self.end());
        // Let go of what is finished.
        let keep = self.unit.unwrap_or(self.scanned);
        let mut cut = (keep - self.base) as usize;
        if self.buf.len() - cut > MAX_UNIT {
            cut = self.buf.len();
            self.unit = None;
            self.gap_pending = true;
            self.scanned = self.end();
        }
        if cut > 1 << 20 || cut == self.buf.len() {
            self.buf.drain(..cut);
            self.base += cut as u64;
        }
    }

    /// The end of the stream, or of one packet that holds whole pictures. `whole`: the last
    /// unit is known to be complete.
    pub fn flush(&mut self, whole: bool) {
        if !whole {
            self.gap();
        }
        let end = self.end();
        if let Some(start) = self.unit.take() {
            self.unit(start, end);
        }
        self.finish_picture();
        self.buf.clear();
        self.base = end;
        self.scanned = end;
        self.marks.clear();
        // A gap at the very end concerns the last picture only.
        self.gap_pending = !whole;
        self.gaps.clear();
    }

    /// Bytes are missing here, and the unit before them is known to be complete.
    pub fn break_after(&mut self) {
        let marks = std::mem::take(&mut self.marks);
        self.flush(true);
        self.marks = marks;
        self.gap_pending = true;
    }

    fn drop_marks_before(&mut self, at: u64) {
        // Bytes before the first start code belong to no picture: a gap there is still a gap.
        while self.gaps.front().is_some_and(|&g| g <= at) {
            self.gaps.pop_front();
            self.gap_pending = true;
        }
    }

    /// Whether bytes are missing inside `start..end` (or right after it).
    fn take_gap(&mut self, start: u64, end: u64) -> bool {
        let mut hit = false;
        while let Some(&g) = self.gaps.front() {
            if g > end {
                break;
            }
            if g <= start {
                self.gap_pending = true;
            } else {
                hit = true;
            }
            self.gaps.pop_front();
        }
        hit
    }

    /// Handles one unit, `00 00 01` included.
    fn unit(&mut self, start: u64, end: u64) {
        let broken = self.take_gap(start, end);
        let a = (start - self.base) as usize;
        let b = (end - self.base) as usize;
        let mut unit = std::mem::take(&mut self.buf);
        if let Some(bytes) = unit.get(a..b) {
            match self.codec {
                Codec::Avc => self.avc_unit(trim(&bytes[3..]), start, broken),
                Codec::Hevc => self.hevc_unit(trim(&bytes[3..]), start, broken),
                Codec::Mpeg2 => self.mpeg2_unit(bytes, start, broken),
            }
        }
        std::mem::swap(&mut self.buf, &mut unit);
        if broken {
            self.gap_pending = true;
        }
    }

    /// The open picture, started now when there is none.
    fn open_at(&mut self, start: u64) -> &mut Open {
        if self.open.is_none() {
            // The last stamp at or before the picture's first unit is its own.
            let mut mark = None;
            while self.marks.front().is_some_and(|m| m.at <= start) {
                mark = self.marks.pop_front();
            }
            let after_gap = std::mem::take(&mut self.gap_pending);
            self.open = Some(Open {
                pic: Picture {
                    pts: mark.and_then(|m| m.pts),
                    dts: mark.and_then(|m| m.dts.or(m.pts)),
                    source: mark.map_or(0, |m| m.source),
                    after_gap,
                    ..Picture::default()
                },
                all_intra: true,
                structure: 3,
                ..Open::default()
            });
        }
        self.open.as_mut().expect("just made")
    }

    fn finish_picture(&mut self) {
        let Some(mut o) = self.open.take() else {
            return;
        };
        if o.slices == 0 {
            // Parameter sets, delimiters or messages without a picture: nothing to show. Put
            // a pending gap back for the next picture.
            self.gap_pending |= o.pic.after_gap || o.pic.broken;
            return;
        }
        match self.codec {
            Codec::Avc => {
                if o.all_intra && o.pic.key == Key::No {
                    o.pic.key = if self.recovery_point {
                        Key::Open
                    } else {
                        Key::Intra
                    };
                }
                self.recovery_point = false;
            }
            Codec::Mpeg2 => {
                o.pic.reference = o.picture_type != 3;
                if o.picture_type == 1 {
                    o.pic.key = if self.closed_gop {
                        Key::Clean
                    } else {
                        Key::Open
                    };
                    self.closed_gop = false;
                }
                o.pic.order = Some((self.gop, o.temporal_reference as i64));
            }
            Codec::Hevc => {}
        }
        if o.field.is_some() {
            // One field without its partner is half a picture.
            o.pic.broken = true;
        }
        self.done.push_back(o.pic);
    }

    // ---- parameter sets -------------------------------------------------------------------

    /// Remembers a parameter set. Returns whether samples must carry it themselves.
    fn keep_set(&mut self, kind: u8, id: u32, nal: &[u8]) -> bool {
        match self.sets.iter_mut().find(|s| s.kind == kind && s.id == id) {
            Some(s) => {
                if s.nal != nal {
                    s.varied = true;
                }
                s.varied
            }
            None => {
                self.sets.push(ParamSet {
                    kind,
                    id,
                    nal: nal.to_vec(),
                    varied: false,
                });
                false
            }
        }
    }

    fn sets_of(&self, kind: u8) -> Vec<Vec<u8>> {
        let mut v: Vec<&ParamSet> = self.sets.iter().filter(|s| s.kind == kind).collect();
        v.sort_by_key(|s| s.id);
        v.into_iter().map(|s| s.nal.clone()).collect()
    }

    /// Takes the parameter sets of another splitter (a healthy piece of the same stream).
    pub fn sets_known(&self) -> bool {
        match self.codec {
            Codec::Avc => !self.avc.sps.is_empty() && !self.avc.pps.is_empty(),
            Codec::Hevc => !self.hevc.sps.is_empty() && !self.hevc.pps.is_empty(),
            Codec::Mpeg2 => self.info.width > 0,
        }
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// The raw sequence header with its extension (MPEG-2).
    pub fn sequence_header(&self) -> &[u8] {
        &self.sequence_header
    }

    /// The MP4 sample entry's type and configuration box.
    pub fn config(&self) -> Option<(FourCC, crate::mp4::atom::Atom)> {
        let varied = self.sets.iter().any(|s| s.varied);
        match self.codec {
            Codec::Avc => {
                let sps = self.sets_of(7);
                let pps = self.sets_of(8);
                let mut a = synth::avcc(&sps, &pps)?;
                // High profiles state chroma format and bit depth after the sets.
                if let (crate::mp4::atom::Body::Leaf(p), true) = (
                    &mut a.body,
                    matches!(self.info.profile, 100 | 110 | 122 | 144 | 244 | 44),
                ) {
                    let d = 0xf8 | (self.info.bit_depth.saturating_sub(8) & 7) as u8;
                    p.extend_from_slice(&[0xfc | (self.info.chroma & 3) as u8, d, d, 0]);
                }
                Some((FourCC::new(if varied { b"avc3" } else { b"avc1" }), a))
            }
            Codec::Hevc => {
                let sps = self.sets_of(33);
                let first = self.hevc.sps.first()?;
                let a = synth::hvcc(
                    &self.sets_of(32),
                    &sps,
                    &self.sets_of(34),
                    &unescape(sps.first()?.get(2..)?),
                    first.chroma_format_idc,
                    first.bit_depth,
                    first.bit_depth_chroma,
                )?;
                Some((FourCC::new(if varied { b"hev1" } else { b"hvc1" }), a))
            }
            Codec::Mpeg2 => None,
        }
    }

    // ---- H.264 ------------------------------------------------------------------------------

    fn avc_unit(&mut self, nal: &[u8], start: u64, broken: bool) {
        let Some(&h) = nal.first() else { return };
        if h & 0x80 != 0 {
            self.gap_pending = true;
            return;
        }
        let t = avc::nal_type(h);
        let had_slices = self.open.as_ref().is_some_and(|o| o.slices > 0);
        match t {
            1 | 5 => self.avc_slice(nal, start, broken),
            // Data partitions: no camera writes them; keep them with the picture.
            2..=4 => self.append(nal, start, broken),
            _ => {
                if had_slices && (matches!(t, 6..=9) || (14..=18).contains(&t)) {
                    self.end_or_wait_for_field();
                }
                match t {
                    7 if !broken => {
                        let rbsp = unescape(&nal[1..]);
                        if let Ok(sps) = avc::parse_sps(&rbsp) {
                            let inband = self.keep_set(7, sps.id, nal);
                            if self.info.width == 0 {
                                self.info = VideoInfo {
                                    width: sps.display.0,
                                    height: sps.display.1,
                                    sar: sps.sar,
                                    fps: sps.fps,
                                    chroma: sps.chroma_format_idc,
                                    bit_depth: sps.bit_depth,
                                    interlaced: !sps.frame_mbs_only,
                                    profile: nal.get(1).copied().unwrap_or(0),
                                    level: nal.get(3).copied().unwrap_or(0),
                                };
                            }
                            self.avc.sps.retain(|s| s.id != sps.id);
                            self.avc.sps.push(sps);
                            if inband {
                                self.append(nal, start, false);
                            } else {
                                self.open_at(start);
                            }
                        }
                    }
                    8 if !broken => {
                        if let Ok(pps) = avc::parse_pps(&unescape(&nal[1..])) {
                            let inband = self.keep_set(8, pps.id, nal);
                            self.avc.pps.retain(|p| p.id != pps.id);
                            self.avc.pps.push(pps);
                            if inband {
                                self.append(nal, start, false);
                            } else {
                                self.open_at(start);
                            }
                        }
                    }
                    6 if !broken => {
                        if has_recovery_point(&nal[1..]) {
                            self.recovery_point = true;
                        }
                        self.append(nal, start, false);
                    }
                    // Delimiters and filler carry nothing an MP4 sample needs.
                    9 | 12 => {
                        self.open_at(start);
                    }
                    // The end of the sequence belongs to the picture before it.
                    10 | 11 => {}
                    _ if !broken => self.append(nal, start, false),
                    _ => {}
                }
            }
        }
    }

    /// A unit that can only come before a picture arrived after a picture's slices: the
    /// picture is finished, unless it is a first field whose partner may follow.
    fn end_or_wait_for_field(&mut self) {
        if self.open.as_ref().is_some_and(|o| o.field.is_some()) {
            return;
        }
        self.finish_picture();
    }

    fn append(&mut self, nal: &[u8], start: u64, broken: bool) {
        let o = self.open_at(start);
        o.pic.data.extend((nal.len() as u32).to_be_bytes());
        o.pic.data.extend_from_slice(nal);
        o.pic.broken |= broken;
    }

    fn avc_slice(&mut self, nal: &[u8], start: u64, broken: bool) {
        let head = &nal[..nal.len().min(SLICE_HEAD)];
        let s = match avc::parse_slice(head, &self.avc) {
            Ok(s) => s,
            Err(_) => {
                // The settings it uses are not known (yet), or its header is damaged.
                let o = self.open_at(start);
                o.pic.broken = true;
                o.pic.reference |= nal[0] & 0x60 != 0;
                o.slices += 1;
                o.all_intra = false;
                return;
            }
        };
        if let Some(o) = &mut self.open {
            if let Some(prev) = o.avc {
                if prev.starts_new_picture(&s) {
                    let second_field = match (o.field, s.field) {
                        (Some(a), Some(b)) => a != b && prev.frame_num == s.frame_num,
                        _ => false,
                    };
                    if second_field {
                        o.field = None;
                        // The second field's own time stamp is not the next picture's.
                        while self.marks.front().is_some_and(|m| m.at <= start) {
                            self.marks.pop_front();
                        }
                    } else {
                        self.finish_picture();
                    }
                }
            }
        }
        let fresh = self.open.as_ref().is_none_or(|o| o.avc.is_none());
        let order = if fresh {
            self.avc_poc.next(&s).ok()
        } else {
            None
        };
        let refs = if fresh {
            self.check_frame_num(&s)
        } else {
            Refs::Unknown
        };
        let max_refs = self.avc.sps.iter().map(|s| s.max_refs).max().unwrap_or(0);
        let o = self.open_at(start);
        if fresh {
            o.pic.order = order;
            o.pic.order_bits = (s.poc_type == 0).then_some(OrderBits {
                low: s.poc_lsb,
                range: s.max_poc_lsb,
                count: Some((s.frame_num, s.max_frame_num, max_refs)),
            });
            o.pic.refs = refs;
            o.field = s.field;
            if s.nal_type == 5 {
                o.pic.key = Key::Clean;
            }
            // The slices before this one are lost.
            if s.first_mb != 0 {
                o.pic.broken = true;
            }
        }
        o.pic.reference |= s.is_reference;
        o.all_intra &= matches!(s.slice_type, 2 | 4);
        o.slices += 1;
        o.avc = Some(s);
        self.append(nal, start, broken);
    }

    /// Whether a reference picture is missing before this one: `frame_num` counts them
    /// (§7.4.3).
    fn check_frame_num(&mut self, s: &avc::Slice) -> Refs {
        let state = match (s.nal_type, self.last_ref_frame_num) {
            (5, _) => Refs::Complete,
            (_, None) => Refs::Unknown,
            (_, Some(last)) => {
                if s.frame_num == (last + 1) % s.max_frame_num || s.frame_num == last {
                    Refs::Complete
                } else {
                    Refs::Missing
                }
            }
        };
        if s.is_reference {
            self.last_ref_frame_num = Some(s.frame_num);
        } else if state == Refs::Missing {
            // Later pictures count on from the lost one.
            self.last_ref_frame_num = Some((s.frame_num + s.max_frame_num - 1) % s.max_frame_num);
        }
        state
    }

    // ---- HEVC -------------------------------------------------------------------------------

    fn hevc_unit(&mut self, nal: &[u8], start: u64, broken: bool) {
        if nal.len() < 3 {
            return;
        }
        if nal[0] & 0x80 != 0 || nal[1] & 7 == 0 {
            self.gap_pending = true;
            return;
        }
        let t = hevc::nal_type(nal[0]);
        let layer = ((nal[0] & 1) << 5) | (nal[1] >> 3);
        if layer != 0 {
            // A second layer (depth, 3D): keep it with its picture.
            if self.open.as_ref().is_some_and(|o| o.slices > 0) {
                self.append(nal, start, broken);
            }
            return;
        }
        let had_slices = self.open.as_ref().is_some_and(|o| o.slices > 0);
        if hevc::is_vcl(t) {
            let first = nal[2] & 0x80 != 0;
            if first && had_slices {
                self.finish_picture();
            }
            let fresh = !self.open.as_ref().is_some_and(|o| o.slices > 0);
            let parsed = if fresh && first {
                hevc::parse_slice(&nal[..nal.len().min(SLICE_HEAD)], &self.hevc).ok()
            } else {
                None
            };
            let order = parsed.as_ref().map(|s| self.hevc_poc.next(s));
            let o = self.open_at(start);
            if fresh {
                o.pic.order = order;
                o.pic.order_bits = parsed.as_ref().map(|s| OrderBits {
                    low: s.poc_lsb,
                    range: s.max_poc_lsb,
                    count: None,
                });
                o.pic.broken |= parsed.is_none();
                // Even types up to 14 are never referred to within their layer (Table 7-1).
                o.pic.reference = !(t <= 14 && t % 2 == 0);
                o.pic.key = match t {
                    16..=20 => Key::Clean,
                    21 => Key::Open,
                    _ => Key::No,
                };
                if o.pic.key == Key::Clean {
                    o.pic.refs = Refs::Complete;
                }
            }
            o.slices += 1;
            self.append(nal, start, broken);
            return;
        }
        if had_slices && matches!(t, 32..=35 | 39 | 41..=44 | 48..=55) {
            self.finish_picture();
        }
        match t {
            32 if !broken => {
                let id = (nal[2] >> 4) as u32;
                self.set_or_append(32, id, nal, start);
            }
            33 if !broken => {
                if let Ok(sps) = hevc::parse_sps(&unescape(&nal[2..])) {
                    if self.info.width == 0 {
                        let (sar, fps) = (None, sps.ext.as_ref().and_then(|e| e.fps));
                        self.info = VideoInfo {
                            width: sps.display.0,
                            height: sps.display.1,
                            sar,
                            fps,
                            chroma: sps.chroma_format_idc,
                            bit_depth: sps.bit_depth,
                            interlaced: false,
                            profile: nal.get(3).map_or(0, |b| b & 0x1f),
                            level: 0,
                        };
                    }
                    let id = sps.id;
                    self.hevc.sps.retain(|s| s.id != id);
                    self.hevc.sps.push(sps);
                    self.set_or_append(33, id, nal, start);
                }
            }
            34 if !broken => {
                if let Ok(pps) = hevc::parse_pps(&unescape(&nal[2..])) {
                    let id = pps.id;
                    self.hevc.pps.retain(|p| p.id != id);
                    self.hevc.pps.push(pps);
                    self.set_or_append(34, id, nal, start);
                }
            }
            35 | 38 => {
                self.open_at(start);
            }
            36 | 37 => {}
            _ if !broken => self.append(nal, start, false),
            _ => {}
        }
    }

    fn set_or_append(&mut self, kind: u8, id: u32, nal: &[u8], start: u64) {
        if self.keep_set(kind, id, nal) {
            self.append(nal, start, false);
        } else {
            self.open_at(start);
        }
    }

    // ---- MPEG-2 -----------------------------------------------------------------------------

    fn mpeg2_unit(&mut self, unit: &[u8], start: u64, broken: bool) {
        // The data can end right after a start code's `00 00 01`.
        let Some(&code) = unit.get(3) else {
            return;
        };
        let p = &unit[4..];
        let had_slices = self.open.as_ref().is_some_and(|o| o.slices > 0);
        let waiting = had_slices && self.open.as_ref().is_some_and(|o| o.field.is_some());
        let second_field = waiting && code == 0;
        if had_slices && !second_field && matches!(code, 0x00 | 0xb3 | 0xb8) {
            self.finish_picture();
        }
        match code {
            0xb3 if p.len() >= 8 && !broken => {
                let width = (p[0] as u32) << 4 | (p[1] as u32) >> 4;
                let height = ((p[1] & 15) as u32) << 8 | p[2] as u32;
                if self.info.width == 0 && width > 0 && height > 0 {
                    self.info = VideoInfo {
                        width,
                        height,
                        sar: None,
                        fps: mpeg2_rate(p[3] & 15),
                        chroma: 1,
                        bit_depth: 8,
                        interlaced: false,
                        profile: 0,
                        level: 0,
                    };
                    // The aspect code gives the shape of the whole picture.
                    let shape = match p[3] >> 4 {
                        2 => Some((4u32, 3u32)),
                        3 => Some((16, 9)),
                        4 => Some((221, 100)),
                        _ => None,
                    };
                    self.info.sar = shape.map(|(a, b)| reduce(a * height, b * width));
                    self.sequence_header = trim(unit).to_vec();
                }
            }
            0xb5 if p.len() >= 5 && !broken => match p[0] >> 4 {
                1 if self.info.width > 0 && self.info.profile == 0 => {
                    self.info.profile = p[0] << 4 | p[1] >> 4;
                    self.info.interlaced = p[1] & 8 == 0;
                    self.info.chroma = ((p[1] >> 1) & 3) as u32;
                    let (n, d) = ((p[5.min(p.len() - 1)] >> 5) & 3, p[5.min(p.len() - 1)] & 31);
                    if p.len() > 5 && (n > 0 || d > 0) {
                        self.info.fps = self.info.fps.map(|f| f * (n + 1) as f64 / (d + 1) as f64);
                    }
                    self.sequence_header.extend_from_slice(trim(unit));
                }
                8 => {
                    let structure = p[2] & 3;
                    let o = self.open_at(start);
                    if o.slices == 0 {
                        o.structure = structure;
                        o.field = (structure != 3).then_some(structure == 2);
                    } else {
                        // The second field: the pair is whole when it has the other parity.
                        o.field = match o.field {
                            Some(b) if structure != 3 && b != (structure == 2) => None,
                            other => other,
                        };
                    }
                }
                _ => {}
            },
            0xb8 if p.len() >= 4 => {
                self.gop += 1;
                self.closed_gop = p[3] & 0x40 != 0;
            }
            0x00 if p.len() >= 2 => {
                let tr = (p[0] as u32) << 2 | (p[1] as u32) >> 6;
                let kind = (p[1] >> 3) & 7;
                if second_field {
                    while self.marks.front().is_some_and(|m| m.at <= start) {
                        self.marks.pop_front();
                    }
                }
                let o = self.open_at(start);
                if o.slices == 0 {
                    o.temporal_reference = tr;
                    o.picture_type = kind;
                    o.pic.broken |= !(1..=4).contains(&kind);
                }
            }
            _ => {}
        }
        // Every unit but the end-of-sequence code belongs to a picture.
        if code == 0xb7 {
            return;
        }
        let slice = (0x01..=0xaf).contains(&code);
        let o = self.open_at(start);
        o.pic.data.extend_from_slice(unit);
        o.pic.broken |= broken;
        if slice {
            if o.picture_type == 0 {
                // Its header is lost.
                o.pic.broken = true;
            }
            o.slices += 1;
        }
    }
}

/// Without the zero bytes after a unit (they belong to the next start code or are padding).
fn trim(nal: &[u8]) -> &[u8] {
    let end = nal.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    &nal[..end]
}

/// `a : b` in lowest terms.
pub fn reduce(a: u32, b: u32) -> (u32, u32) {
    let (mut x, mut y) = (a, b);
    while y != 0 {
        (x, y) = (y, x % y);
    }
    let g = x.max(1);
    (a / g, b / g)
}

/// Frames per second of an MPEG-2 `frame_rate_code` (Table 6-4).
pub fn mpeg2_rate(code: u8) -> Option<f64> {
    Some(match code {
        1 => 24_000.0 / 1001.0,
        2 => 24.0,
        3 => 25.0,
        4 => 30_000.0 / 1001.0,
        5 => 30.0,
        6 => 50.0,
        7 => 60_000.0 / 1001.0,
        8 => 60.0,
        _ => return None,
    })
}

/// True when an SEI unit holds a recovery point that is exact at once (D.1.8).
fn has_recovery_point(sei: &[u8]) -> bool {
    let b = unescape(&sei[..sei.len().min(1024)]);
    let mut at = 0;
    while at + 2 < b.len() {
        let (mut kind, mut size) = (0usize, 0usize);
        while b.get(at) == Some(&0xff) {
            kind += 255;
            at += 1;
        }
        kind += *b.get(at).unwrap_or(&0) as usize;
        at += 1;
        while b.get(at) == Some(&0xff) {
            size += 255;
            at += 1;
        }
        size += *b.get(at).unwrap_or(&0) as usize;
        at += 1;
        if kind == 6 {
            return b.get(at..).is_some_and(|p| BitReader::new(p).ue() == Ok(0));
        }
        at += size;
    }
    false
}

/// Which codec an elementary stream's first bytes look like: the kinds of unit that occur.
pub fn guess_codec(es: &[u8]) -> Option<Codec> {
    let (mut avc_n, mut hevc_n, mut m2) = (0u32, 0u32, 0u32);
    let (mut avc_set, mut hevc_set, mut m2_set) = (false, false, false);
    for i in memmem::find_iter(es, &[0u8, 0, 1]) {
        let Some(&h) = es.get(i + 3) else { break };
        let h1 = es.get(i + 4).copied().unwrap_or(0);
        match h {
            0xb3 | 0xb8 => m2_set = true,
            0xb5 | 0x00 => m2 += 1,
            _ => {}
        }
        if h & 0x80 == 0 {
            match h & 0x1f {
                7 if h & 0x60 != 0 && matches!(h1, 44 | 66 | 77 | 88 | 100 | 110 | 122 | 244) => {
                    avc_set = true
                }
                1 | 5 | 6 | 8 | 9 => avc_n += 1,
                _ => {}
            }
            if h & 1 == 0 && h1 == 1 {
                match (h >> 1) & 0x3f {
                    32..=34 => hevc_set = true,
                    0..=21 | 35 | 39 | 40 => hevc_n += 1,
                    _ => {}
                }
            }
        }
    }
    if m2_set && m2 > 0 {
        Some(Codec::Mpeg2)
    } else if hevc_set && hevc_n > 0 {
        Some(Codec::Hevc)
    } else if avc_set && avc_n > 0 {
        Some(Codec::Avc)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recovery_point_is_read_from_its_message() {
        // Payload type 6, 1 byte, recovery_frame_cnt ue(0) = bit 1.
        assert!(has_recovery_point(&[6, 1, 0xc4, 0x80]));
        // recovery_frame_cnt 1 (010): not usable at once.
        assert!(!has_recovery_point(&[6, 1, 0x44, 0x80]));
        // Another message first.
        assert!(has_recovery_point(&[1, 2, 9, 9, 6, 1, 0xc4, 0x80]));
        assert!(!has_recovery_point(&[1, 1, 0, 0x80]));
    }

    #[test]
    fn the_shape_of_a_pixel_comes_from_the_picture_shape() {
        assert_eq!(reduce(16 * 1080, 9 * 1440), (4, 3));
        assert_eq!(reduce(0, 0), (0, 0));
    }

    /// Found by fuzzing (`fuzz/fuzz_targets/containers.rs`): MPEG-2 data that ends right after
    /// `00 00 01` stopped the program.
    #[test]
    fn data_that_ends_in_a_start_code_is_not_a_crash() {
        for codec in [Codec::Mpeg2, Codec::Avc, Codec::Hevc] {
            for end in [&[0u8, 0, 1][..], &[0, 0, 1, 0xb3], &[0, 0, 0, 1]] {
                let mut s = Splitter::new(codec);
                s.push(&[0, 0, 1, 0x00, 0, 8, 0xff, 0xf8]);
                s.push(end);
                s.flush(true);
                while s.next_picture().is_some() {}
            }
        }
    }

    /// Two MPEG-2 pictures fed in odd pieces, with a gap inside the second.
    #[test]
    fn a_gap_marks_only_the_picture_it_hits() {
        let mut es = Vec::new();
        // Sequence header 720x480, 29.97; group of pictures, closed.
        es.extend([0, 0, 1, 0xb3, 0x2d, 0x01, 0xe0, 0x24, 0, 0, 0, 0]);
        es.extend([0, 0, 1, 0xb8, 0, 8, 0, 0x40]);
        let first = es.len();
        for kind in [1u8, 2, 3] {
            es.extend([0, 0, 1, 0x00, 0, kind << 3, 0xff, 0xf8]);
            es.extend([0, 0, 1, 0x01, 1, 2, 3, 4, 5, 6, 7, 8]);
        }
        let _ = first;
        let mut s = Splitter::new(Codec::Mpeg2);
        let hole = es.len() - 24; // inside the second picture's slice
        s.stamp(Some(100), None, 7);
        for piece in es[..hole].chunks(5) {
            s.push(piece);
        }
        s.gap();
        for piece in es[hole..].chunks(5) {
            s.push(piece);
        }
        s.flush(true);
        let pics: Vec<Picture> = std::iter::from_fn(|| s.next_picture()).collect();
        assert_eq!(pics.len(), 3);
        assert_eq!((pics[0].key, pics[0].pts), (Key::Clean, Some(100)));
        assert_eq!(
            pics.iter().map(|p| p.broken).collect::<Vec<_>>(),
            [false, true, false]
        );
        assert!(pics[1].reference && !pics[2].reference);
        assert!(pics[2].after_gap && !pics[0].after_gap);
        assert_eq!(s.info().width, 720);
        // Nothing is lost or changed: the pieces make up the stream.
        assert_eq!(pics.iter().map(|p| p.data.len()).sum::<usize>(), es.len());
    }
}
