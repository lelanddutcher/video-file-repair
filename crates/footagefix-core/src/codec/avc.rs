//! Just enough H.264 (AVC) parsing to rebuild keyframe and display-order tables.
//!
//! Keyframes are IDR pictures (NAL type 5). Display order comes from the picture order count
//! (POC). Only `pic_order_cnt_type` 0 (POC sent in every slice) and 2 (display order equals
//! decode order) are supported; type 1 is rare in camera files. Section numbers refer to
//! ITU-T H.264.

use super::bits::{BitReader, unescape};

/// Fields of an SPS that slice parsing needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Sps {
    pub id: u32,
    pub separate_colour_plane: bool,
    pub log2_max_frame_num: u32,
    pub poc_type: u32,
    pub log2_max_poc_lsb: u32,
    pub frame_mbs_only: bool,
    pub width: u32,
    pub height: u32,
    /// Picture size after the frame cropping rectangle (what a player shows).
    pub display: (u32, u32),
    /// Frame rate from the VUI timing information, when the SPS carries it.
    pub fps: Option<f64>,
    /// Most reference pictures a decoder keeps.
    pub max_refs: u32,
    /// 0 monochrome, 1 for 4:2:0, 2 for 4:2:2, 3 for 4:4:4.
    pub chroma_format_idc: u32,
    pub bit_depth: u32,
    /// Shape of a pixel (width : height) from the VUI; `None` when not given (square).
    pub sar: Option<(u32, u32)>,
}

/// Fields of a PPS that slice parsing needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Pps {
    pub id: u32,
    pub sps_id: u32,
}

/// Parameter sets from an `avcC` box.
#[derive(Clone, Debug, PartialEq)]
pub struct AvcConfig {
    pub length_size: u8,
    pub sps: Vec<Sps>,
    pub pps: Vec<Pps>,
}

/// NAL unit type from the 1-byte H.264 NAL header.
pub fn nal_type(header0: u8) -> u8 {
    header0 & 0x1f
}

/// True for coded slices (types 1–5).
pub fn is_vcl(t: u8) -> bool {
    (1..=5).contains(&t)
}

impl AvcConfig {
    /// Parses an `avcC` payload (ISO/IEC 14496-15 §5.3.3).
    pub fn from_avcc(avcc: &[u8]) -> Result<Self, String> {
        let get = |i: usize| avcc.get(i).copied().ok_or("avcC truncated".to_string());
        let length_size = (get(4)? & 3) + 1;
        let mut cfg = AvcConfig {
            length_size,
            sps: Vec::new(),
            pps: Vec::new(),
        };
        let mut pos = 5;
        for kind in [7u8, 8u8] {
            let count = if kind == 7 {
                get(pos)? & 0x1f
            } else {
                get(pos)?
            };
            pos += 1;
            for _ in 0..count {
                let len = u16::from_be_bytes([get(pos)?, get(pos + 1)?]) as usize;
                let nal = avcc
                    .get(pos + 2..pos + 2 + len)
                    .ok_or("avcC NAL truncated")?;
                pos += 2 + len;
                let rbsp = unescape(nal.get(1..).ok_or("empty NAL")?);
                if kind == 7 {
                    cfg.sps
                        .push(parse_sps(&rbsp).map_err(|e| format!("SPS: {e}"))?);
                } else {
                    cfg.pps
                        .push(parse_pps(&rbsp).map_err(|e| format!("PPS: {e}"))?);
                }
            }
        }
        if cfg.sps.is_empty() || cfg.pps.is_empty() {
            return Err("avcC holds no SPS or no PPS".into());
        }
        Ok(cfg)
    }
}

/// Skips one scaling list (§7.3.2.1.1.1).
fn skip_scaling_list(r: &mut BitReader, size: usize) -> Result<(), String> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

/// Parses an SPS (§7.3.2.1.1) up to `frame_mbs_only_flag`.
pub fn parse_sps(rbsp: &[u8]) -> Result<Sps, String> {
    let mut r = BitReader::new(rbsp);
    let profile_idc = r.u(8)?;
    r.skip(16)?; // constraint flags, level_idc
    let id = r.ue()?;
    let mut separate_colour_plane = false;
    let (mut chroma_format_idc, mut bit_depth) = (1, 8);
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma = r.ue()?;
        if chroma == 3 {
            separate_colour_plane = r.flag()?;
        }
        chroma_format_idc = chroma;
        bit_depth = r.ue()?.saturating_add(8);
        r.ue()?; // bit_depth_chroma_minus8
        r.skip(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.flag()? {
            let lists = if chroma == 3 { 12 } else { 8 };
            for i in 0..lists {
                if r.flag()? {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let log2_max_frame_num = r.ue()? + 4;
    if log2_max_frame_num > 16 {
        return Err("log2_max_frame_num out of range".into());
    }
    let poc_type = r.ue()?;
    let mut log2_max_poc_lsb = 0;
    match poc_type {
        0 => {
            log2_max_poc_lsb = r.ue()? + 4;
            if log2_max_poc_lsb > 16 {
                return Err("log2_max_pic_order_cnt_lsb out of range".into());
            }
        }
        1 => {
            r.skip(1)?;
            r.se()?;
            r.se()?;
            let n = r.ue()?;
            for _ in 0..n {
                r.se()?;
            }
        }
        _ => {}
    }
    let max_refs = r.ue()?.min(16);
    r.skip(1)?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.ue()? + 1;
    let height_units = r.ue()? + 1;
    let frame_mbs_only = r.flag()?;
    // Level 6.2 allows 139264 macroblocks per frame; anything near u32 range is garbage.
    if width_mbs > 1 << 16 || height_units > 1 << 16 {
        return Err("picture size out of range".into());
    }
    let width = width_mbs * 16;
    let height = height_units * 16 * if frame_mbs_only { 1 } else { 2 };
    let tail = sps_tail(&mut r, frame_mbs_only, chroma_format_idc, (width, height));
    let (display, vui) = tail.unwrap_or(((width, height), Vui::default()));
    Ok(Sps {
        id,
        separate_colour_plane,
        log2_max_frame_num,
        poc_type,
        log2_max_poc_lsb,
        frame_mbs_only,
        width,
        height,
        display,
        fps: vui.fps,
        max_refs,
        chroma_format_idc,
        bit_depth,
        sar: vui.sar,
    })
}

/// What the SPS's optional "video usability information" adds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Vui {
    fps: Option<f64>,
    sar: Option<(u32, u32)>,
}

/// Reads the SPS after `frame_mbs_only_flag`: the cropping rectangle and the VUI timing
/// (§7.3.2.1.1, Annex E.1.1). Crop units follow the chroma format (Table 6-1).
fn sps_tail(
    r: &mut BitReader,
    frame_mbs_only: bool,
    chroma: u32,
    size: (u32, u32),
) -> Result<((u32, u32), Vui), String> {
    if !frame_mbs_only {
        r.skip(1)?; // mb_adaptive_frame_field_flag
    }
    r.skip(1)?; // direct_8x8_inference_flag
    let mut display = size;
    if r.flag()? {
        let (left, right, top, bottom) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        let ux = if matches!(chroma, 1 | 2) { 2 } else { 1 };
        let uy = if chroma == 1 { 2 } else { 1 } * if frame_mbs_only { 1 } else { 2 };
        let w = size.0.saturating_sub(ux * (left.saturating_add(right)));
        let h = size.1.saturating_sub(uy * (top.saturating_add(bottom)));
        if w > 0 && h > 0 {
            display = (w, h);
        }
    }
    if !r.flag()? {
        return Ok((display, Vui::default()));
    }
    let sar = vui_sar(r)?;
    // A VUI that ends early still gave the pixel shape.
    let fps = vui_after_sar(r, false).unwrap_or(None);
    Ok((display, Vui { fps, sar }))
}

/// Reads the pixel shape at the start of a VUI (Table E-1).
fn vui_sar(r: &mut BitReader) -> Result<Option<(u32, u32)>, String> {
    const SHAPES: [(u32, u32); 17] = [
        (0, 0),
        (1, 1),
        (12, 11),
        (10, 11),
        (16, 11),
        (40, 33),
        (24, 11),
        (20, 11),
        (32, 11),
        (80, 33),
        (18, 11),
        (15, 11),
        (64, 33),
        (160, 99),
        (4, 3),
        (3, 2),
        (2, 1),
    ];
    if !r.flag()? {
        return Ok(None);
    }
    let shape = match r.u(8)? {
        255 => (r.u(16)?, r.u(16)?),
        i => SHAPES.get(i as usize).copied().unwrap_or((0, 0)),
    };
    Ok((shape.0 > 0 && shape.1 > 0).then_some(shape))
}

/// Reads a VUI up to its timing information (H.264 Annex E.1.1; HEVC Annex E.2.1 when
/// `hevc`). Returns frames per second.
pub fn vui_timing(r: &mut BitReader, hevc: bool) -> Result<Option<f64>, String> {
    vui_sar(r)?;
    vui_after_sar(r, hevc)
}

fn vui_after_sar(r: &mut BitReader, hevc: bool) -> Result<Option<f64>, String> {
    if r.flag()? {
        r.skip(1)?; // overscan_appropriate_flag
    }
    if r.flag()? {
        r.skip(4)?; // video_format, video_full_range_flag
        if r.flag()? {
            r.skip(24)?; // colour primaries, transfer, matrix
        }
    }
    if r.flag()? {
        r.ue()?;
        r.ue()?;
    }
    if hevc {
        r.skip(3)?; // neutral_chroma, field_seq, frame_field_info_present
        if r.flag()? {
            for _ in 0..4 {
                r.ue()?;
            }
        }
    }
    if !r.flag()? {
        return Ok(None);
    }
    let units = (r.u(16)? << 16) | r.u(16)?;
    let scale = (r.u(16)? << 16) | r.u(16)?;
    if units == 0 || scale == 0 {
        return Ok(None);
    }
    // H.264 counts field ticks: two per frame.
    let fps = scale as f64 / units as f64 / if hevc { 1.0 } else { 2.0 };
    Ok((1.0..=1000.0).contains(&fps).then_some(fps))
}

/// Parses the start of a PPS (§7.3.2.2).
pub fn parse_pps(rbsp: &[u8]) -> Result<Pps, String> {
    let mut r = BitReader::new(rbsp);
    Ok(Pps {
        id: r.ue()?,
        sps_id: r.ue()?,
    })
}

/// What the first slice header of a frame tells us.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slice {
    pub nal_type: u8,
    pub is_reference: bool,
    pub poc_type: u32,
    pub poc_lsb: u32,
    pub max_poc_lsb: u32,
    /// First macroblock of the slice; 0 starts a picture.
    pub first_mb: u32,
    /// 0 P, 1 B, 2 I, 3 SP, 4 SI (the header's 5–9 folded onto these).
    pub slice_type: u32,
    pub pps_id: u32,
    pub frame_num: u32,
    pub max_frame_num: u32,
    /// `Some(bottom)` for one field of an interlaced picture coded field by field.
    pub field: Option<bool>,
    pub idr_pic_id: u32,
}

impl Slice {
    /// True when `next` belongs to another picture (§7.4.1.2.4).
    pub fn starts_new_picture(&self, next: &Slice) -> bool {
        next.first_mb == 0
            || self.frame_num != next.frame_num
            || self.pps_id != next.pps_id
            || self.field != next.field
            || self.is_reference != next.is_reference
            || (self.nal_type == 5) != (next.nal_type == 5)
            || self.idr_pic_id != next.idr_pic_id
            || self.poc_lsb != next.poc_lsb
    }
}

/// Parses a slice header (§7.3.3) up to `pic_order_cnt_lsb`.
pub fn parse_slice(nal: &[u8], cfg: &AvcConfig) -> Result<Slice, String> {
    if nal.len() < 2 {
        return Err("slice NAL too short".into());
    }
    let t = nal_type(nal[0]);
    let is_reference = (nal[0] >> 5) & 3 != 0;
    let rbsp = unescape(&nal[1..]);
    let mut r = BitReader::new(&rbsp);
    let first_mb = r.ue()?;
    let slice_type = r.ue()?;
    if slice_type > 9 {
        return Err(format!("invalid slice type {slice_type}"));
    }
    let pps_id = r.ue()?;
    let pps = cfg
        .pps
        .iter()
        .find(|p| p.id == pps_id)
        .ok_or_else(|| format!("frame uses PPS {pps_id}, which the reference does not have"))?;
    let sps = cfg.sps.iter().find(|s| s.id == pps.sps_id).ok_or_else(|| {
        format!(
            "PPS refers to SPS {}, which the reference does not have",
            pps.sps_id
        )
    })?;
    if sps.separate_colour_plane {
        r.skip(2)?;
    }
    let frame_num = r.u(sps.log2_max_frame_num)?;
    let field = if !sps.frame_mbs_only && r.flag()? {
        Some(r.flag()?) // bottom_field_flag
    } else {
        None
    };
    let idr_pic_id = if t == 5 { r.ue()? } else { 0 };
    let poc_lsb = if sps.poc_type == 0 {
        r.u(sps.log2_max_poc_lsb)?
    } else {
        0
    };
    Ok(Slice {
        nal_type: t,
        is_reference,
        poc_type: sps.poc_type,
        poc_lsb,
        max_poc_lsb: 1 << sps.log2_max_poc_lsb,
        first_mb,
        slice_type: slice_type % 5,
        pps_id,
        frame_num,
        max_frame_num: 1 << sps.log2_max_frame_num,
        field,
        idr_pic_id,
    })
}

/// Turns POC LSBs into `(sequence, poc)` pairs (§8.2.1.1). See the HEVC tracker for the idea.
#[derive(Default)]
pub struct PocTracker {
    started: bool,
    sequence: u32,
    prev_lsb: u32,
    prev_msb: i64,
    decode_index: i64,
}

impl PocTracker {
    pub fn next(&mut self, s: &Slice) -> Result<(u32, i64), String> {
        let idr = s.nal_type == 5;
        if idr && self.started {
            self.sequence += 1;
        }
        self.started = true;
        self.decode_index += 1;
        match s.poc_type {
            // Display order equals decode order.
            2 => Ok((self.sequence, self.decode_index)),
            0 => {
                if idr {
                    self.prev_lsb = 0;
                    self.prev_msb = 0;
                }
                let max = s.max_poc_lsb as i64;
                let (lsb, prev) = (s.poc_lsb as i64, self.prev_lsb as i64);
                let msb = if lsb < prev && prev - lsb >= max / 2 {
                    self.prev_msb + max
                } else if lsb > prev && lsb - prev > max / 2 {
                    self.prev_msb - max
                } else {
                    self.prev_msb
                };
                if s.is_reference {
                    self.prev_lsb = s.poc_lsb;
                    self.prev_msb = msb;
                }
                Ok((self.sequence, msb + lsb))
            }
            t => Err(format!("H.264 pic_order_cnt_type {t} is not supported yet")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// x264 settings blocks: 4:2:2 10-bit at 1920x1080, and 4:2:0 at 1440x1080 with wide pixels.
    #[test]
    fn crop_and_pixel_shape_follow_the_settings() {
        let sps = |nal: &str| {
            let b: Vec<u8> = (0..nal.len() / 2)
                .map(|i| u8::from_str_radix(&nal[2 * i..2 * i + 2], 16).unwrap())
                .collect();
            parse_sps(&unescape(&b[1..])).unwrap()
        };
        let a = sps("677a0028b6cd940780227e27011000000300100000030320f1831960");
        assert_eq!((a.display, a.sar), ((1920, 1080), Some((1, 1))));
        assert_eq!((a.chroma_format_idc, a.bit_depth), (2, 10));
        assert_eq!(a.fps, Some(25.0));
        let b = sps("67640028acd9405a0227e5c384000003000400000300c83c60c658");
        assert_eq!((b.display, b.sar), ((1440, 1080), Some((4, 3))));
        assert_eq!((b.chroma_format_idc, b.bit_depth), (1, 8));
    }

    #[test]
    fn poc_type0_orders_b_frames() {
        let mut p = PocTracker::default();
        let s = |t, r, lsb| Slice {
            nal_type: t,
            is_reference: r,
            poc_type: 0,
            poc_lsb: lsb,
            max_poc_lsb: 16,
            first_mb: 0,
            slice_type: 0,
            pps_id: 0,
            frame_num: 0,
            max_frame_num: 16,
            field: None,
            idr_pic_id: 0,
        };
        assert_eq!(p.next(&s(5, true, 0)).unwrap(), (0, 0));
        assert_eq!(p.next(&s(1, true, 6)).unwrap(), (0, 6));
        assert_eq!(p.next(&s(1, false, 2)).unwrap(), (0, 2));
        // Wrap: 12 then 2 (=18).
        assert_eq!(p.next(&s(1, true, 12)).unwrap(), (0, 12));
        assert_eq!(p.next(&s(1, true, 2)).unwrap(), (0, 18));
        assert_eq!(p.next(&s(5, true, 0)).unwrap(), (1, 0));
    }
}
