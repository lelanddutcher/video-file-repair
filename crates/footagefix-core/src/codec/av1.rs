//! AV1 headers: OBU headers, the sequence header, the start of the frame header, and the
//! `av1C` configuration box (AV1 bitstream specification, sections 5.3–5.9; AV1 in ISOBMFF,
//! section 2.3).
//!
//! In an MP4, each AV1 sample is one *temporal unit*: the OBUs ("open bitstream units") of one
//! moment in time, written back to back. Each OBU starts with a one- or two-byte header and,
//! in MP4, a LEB128 size, so a sample is a chain like an H.264 sample is a chain of NAL units.
//! Temporal delimiter OBUs are removed in MP4.

use super::bits::BitReader;

/// OBU types (spec section 6.2.2).
pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_FRAME_HEADER: u8 = 3;
pub const OBU_TILE_GROUP: u8 = 4;
pub const OBU_METADATA: u8 = 5;
pub const OBU_FRAME: u8 = 6;
pub const OBU_REDUNDANT_FRAME_HEADER: u8 = 7;
pub const OBU_TILE_LIST: u8 = 8;
pub const OBU_PADDING: u8 = 15;

/// Frame types (spec section 6.8.2).
pub const KEY_FRAME: u8 = 0;
pub const INTRA_ONLY_FRAME: u8 = 2;
pub const SWITCH_FRAME: u8 = 3;

/// An OBU header with its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObuHeader {
    pub obu_type: u8,
    pub temporal_id: u8,
    pub spatial_id: u8,
    pub has_extension: bool,
    /// Bytes of the header and the size field.
    pub header_len: usize,
    /// Payload bytes after the header.
    pub payload_len: u64,
}

/// Reads a LEB128 number (at most 8 bytes, spec section 4.10.5). Returns the value and the
/// bytes used.
pub fn leb128(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for i in 0..8 {
        let x = *b.get(i)?;
        v |= ((x & 0x7f) as u64) << (7 * i);
        if x & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// Parses an OBU header that carries a size field. `None` when the forbidden or reserved
/// bits are set, the type is reserved, the size field is missing, or the bytes end.
pub fn obu_header(b: &[u8]) -> Option<ObuHeader> {
    let h = *b.first()?;
    if h & 0x80 != 0 || h & 0x01 != 0 {
        return None;
    }
    let obu_type = (h >> 3) & 0x0f;
    if !matches!(obu_type, 1..=8 | 15) {
        return None;
    }
    let has_extension = h & 0x04 != 0;
    let has_size = h & 0x02 != 0;
    if !has_size {
        return None;
    }
    let (mut at, mut temporal_id, mut spatial_id) = (1, 0, 0);
    if has_extension {
        let e = *b.get(1)?;
        if e & 0x07 != 0 {
            return None;
        }
        temporal_id = e >> 5;
        spatial_id = (e >> 3) & 3;
        at = 2;
    }
    let (payload_len, n) = leb128(b.get(at..)?)?;
    Some(ObuHeader {
        obu_type,
        temporal_id,
        spatial_id,
        has_extension,
        header_len: at + n,
        payload_len,
    })
}

/// The sequence header fields the frame header and the scanner need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u8,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub decoder_model_info_present: bool,
    pub equal_picture_interval: bool,
    pub frame_presentation_time_length: u32,
    pub frame_id_numbers_present: bool,
    /// `idLen` of the frame header (0 without frame ids).
    pub frame_id_length: u32,
    /// 0 = off, 1 = on, 2 = chosen per frame.
    pub force_screen_content_tools: u8,
    pub force_integer_mv: u8,
    /// Bits of `order_hint` (0 when order hints are off).
    pub order_hint_bits: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub bit_depth: u8,
    pub mono_chrome: bool,
    /// The operating points use more than one layer (OBU extension headers are expected).
    pub scalable: bool,
}

fn uvlc(r: &mut BitReader) -> Result<u32, String> {
    let mut zeros = 0;
    while !r.flag()? {
        zeros += 1;
        if zeros >= 32 {
            return Err("uvlc too long".into());
        }
    }
    Ok(((1u64 << zeros) - 1 + r.u(zeros)? as u64).min(u32::MAX as u64) as u32)
}

/// True when the bits from the reader's position to the end of `len` bytes are one `1` bit
/// and then zeros (`trailing_bits`, spec section 5.3.4).
pub fn trailing_ok(data: &[u8], bit_pos: usize) -> bool {
    let len = data.len();
    if bit_pos >= len * 8 {
        return false;
    }
    // The last non-zero byte holds the trailing one bit, at the reader's position.
    let Some(last) = data.iter().rposition(|&x| x != 0) else {
        return false;
    };
    let one = last * 8 + (7 - data[last].trailing_zeros() as usize);
    one == bit_pos
}

/// Parses a sequence header OBU payload (spec section 5.5). The payload must end exactly
/// with the trailing bits.
pub fn parse_sequence_header(p: &[u8]) -> Result<SequenceHeader, String> {
    let mut r = BitReader::new(p);
    let profile = r.u(3)? as u8;
    if profile > 2 {
        return Err(format!("seq_profile {profile}"));
    }
    let still_picture = r.flag()?;
    let reduced = r.flag()?;
    if reduced && !still_picture {
        return Err("reduced still picture header without still_picture".into());
    }
    let mut decoder_model_info_present = false;
    let mut equal_picture_interval = false;
    let mut frame_presentation_time_length = 0;
    let mut scalable = false;
    if reduced {
        r.u(5)?; // seq_level_idx[0]
    } else {
        let timing_info_present = r.flag()?;
        let mut buffer_delay_length = 0;
        if timing_info_present {
            let units = r.u(32)?;
            let scale = r.u(32)?;
            if units == 0 || scale == 0 {
                return Err("zero timing info".into());
            }
            equal_picture_interval = r.flag()?;
            if equal_picture_interval {
                uvlc(&mut r)?;
            }
            decoder_model_info_present = r.flag()?;
            if decoder_model_info_present {
                buffer_delay_length = r.u(5)? + 1;
                if r.u(32)? == 0 {
                    return Err("zero decoding tick".into());
                }
                r.u(5)?; // buffer_removal_time_length_minus_1
                frame_presentation_time_length = r.u(5)? + 1;
            }
        }
        let initial_display_delay_present = r.flag()?;
        let points = r.u(5)? + 1;
        for _ in 0..points {
            let idc = r.u(12)?;
            if idc != 0 {
                scalable = true;
            }
            let level = r.u(5)?;
            if level > 7 {
                r.flag()?; // seq_tier
            }
            if decoder_model_info_present && r.flag()? {
                r.u(buffer_delay_length)?;
                r.u(buffer_delay_length)?;
                r.flag()?;
            }
            if initial_display_delay_present && r.flag()? {
                r.u(4)?;
            }
        }
    }
    let wbits = r.u(4)? + 1;
    let hbits = r.u(4)? + 1;
    let max_width = r.u(wbits)? + 1;
    let max_height = r.u(hbits)? + 1;
    let mut frame_id_numbers_present = false;
    let mut frame_id_length = 0;
    if !reduced {
        frame_id_numbers_present = r.flag()?;
    }
    if frame_id_numbers_present {
        let delta = r.u(4)? + 2;
        let additional = r.u(3)? + 1;
        frame_id_length = delta + additional;
        if frame_id_length > 16 {
            return Err("frame id length".into());
        }
    }
    r.flag()?; // use_128x128_superblock
    r.flag()?; // enable_filter_intra
    r.flag()?; // enable_intra_edge_filter
    let mut force_screen_content_tools = 2;
    let mut force_integer_mv = 2;
    let mut order_hint_bits = 0;
    if !reduced {
        r.flag()?; // enable_interintra_compound
        r.flag()?; // enable_masked_compound
        r.flag()?; // enable_warped_motion
        r.flag()?; // enable_dual_filter
        let enable_order_hint = r.flag()?;
        if enable_order_hint {
            r.flag()?; // enable_jnt_comp
            r.flag()?; // enable_ref_frame_mvs
        }
        if !r.flag()? {
            force_screen_content_tools = r.u(1)? as u8;
        }
        if force_screen_content_tools > 0 {
            if !r.flag()? {
                force_integer_mv = r.u(1)? as u8;
            }
        } else {
            force_integer_mv = 2;
        }
        if enable_order_hint {
            order_hint_bits = r.u(3)? + 1;
        }
    }
    r.flag()?; // enable_superres
    r.flag()?; // enable_cdef
    r.flag()?; // enable_restoration
    // color_config (spec section 5.5.2)
    let high_bitdepth = r.flag()?;
    let mut bit_depth = if high_bitdepth { 10 } else { 8 };
    if profile == 2 && high_bitdepth && r.flag()? {
        bit_depth = 12;
    }
    let mono_chrome = if profile == 1 { false } else { r.flag()? };
    let (mut cp, mut tc, mut mc) = (2, 2, 2);
    if r.flag()? {
        cp = r.u(8)?;
        tc = r.u(8)?;
        mc = r.u(8)?;
    }
    if mono_chrome {
        r.flag()?; // color_range
    } else {
        let srgb = cp == 1 && tc == 13 && mc == 0;
        let (mut sx, mut sy) = (false, false);
        if !srgb {
            r.flag()?; // color_range
            match profile {
                0 => (sx, sy) = (true, true),
                1 => {}
                _ => {
                    if bit_depth == 12 {
                        sx = r.flag()?;
                        if sx {
                            sy = r.flag()?;
                        }
                    } else {
                        sx = true;
                    }
                }
            }
            if sx && sy {
                r.u(2)?; // chroma_sample_position
            }
        } else if profile != 1 && !(profile == 2 && bit_depth == 12) {
            return Err("sRGB needs 4:4:4".into());
        }
        r.flag()?; // separate_uv_delta_q
    }
    r.flag()?; // film_grain_params_present
    if !trailing_ok(p, r.bit_pos()) {
        return Err("sequence header does not end with its trailing bits".into());
    }
    Ok(SequenceHeader {
        profile,
        still_picture,
        reduced_still_picture_header: reduced,
        decoder_model_info_present,
        equal_picture_interval,
        frame_presentation_time_length,
        frame_id_numbers_present,
        frame_id_length,
        force_screen_content_tools,
        force_integer_mv,
        order_hint_bits,
        max_width,
        max_height,
        bit_depth,
        mono_chrome,
        scalable,
    })
}

/// The first fields of a frame header (spec section 5.9.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameStart {
    pub show_existing_frame: bool,
    pub frame_type: u8,
    pub show_frame: bool,
    pub order_hint: Option<u32>,
    /// A frame header OBU for `show_existing_frame` ends exactly with its trailing bits.
    pub exact: bool,
}

/// Parses the start of a frame header, up to `order_hint`. `obu_type` is
/// [`OBU_FRAME_HEADER`] or [`OBU_FRAME`]; for a frame header that shows an existing frame the
/// whole payload is checked, trailing bits included.
pub fn parse_frame_start(
    p: &[u8],
    seq: &SequenceHeader,
    obu_type: u8,
) -> Result<FrameStart, String> {
    let mut r = BitReader::new(p);
    if seq.reduced_still_picture_header {
        return Ok(FrameStart {
            show_existing_frame: false,
            frame_type: KEY_FRAME,
            show_frame: true,
            order_hint: None,
            exact: false,
        });
    }
    let temporal_point = seq.decoder_model_info_present && !seq.equal_picture_interval;
    if r.flag()? {
        // show_existing_frame
        if obu_type == OBU_FRAME {
            return Err("a frame OBU cannot show an existing frame".into());
        }
        r.u(3)?; // frame_to_show_map_idx
        if temporal_point {
            r.u(seq.frame_presentation_time_length)?;
        }
        if seq.frame_id_numbers_present {
            r.u(seq.frame_id_length)?;
        }
        if !trailing_ok(p, r.bit_pos()) {
            return Err("frame header does not end with its trailing bits".into());
        }
        return Ok(FrameStart {
            show_existing_frame: true,
            frame_type: 0,
            show_frame: true,
            order_hint: None,
            exact: true,
        });
    }
    let frame_type = r.u(2)? as u8;
    let show_frame = r.flag()?;
    if show_frame && temporal_point {
        r.u(seq.frame_presentation_time_length)?;
    }
    if !show_frame {
        r.flag()?; // showable_frame
    }
    if !(frame_type == SWITCH_FRAME || (frame_type == KEY_FRAME && show_frame)) {
        r.flag()?; // error_resilient_mode
    }
    r.flag()?; // disable_cdf_update
    let screen = if seq.force_screen_content_tools == 2 {
        r.flag()?
    } else {
        seq.force_screen_content_tools == 1
    };
    if screen && seq.force_integer_mv == 2 {
        r.flag()?; // force_integer_mv
    }
    if seq.frame_id_numbers_present {
        r.u(seq.frame_id_length)?;
    }
    if frame_type != SWITCH_FRAME {
        r.flag()?; // frame_size_override_flag
    }
    let order_hint = if seq.order_hint_bits > 0 {
        Some(r.u(seq.order_hint_bits)?)
    } else {
        None
    };
    Ok(FrameStart {
        show_existing_frame: false,
        frame_type,
        show_frame,
        order_hint,
        exact: false,
    })
}

/// The sequence header OBU payload in an `av1C` payload's `configOBUs`, if there is one.
/// `None` when the box is not a version 1 `av1C`.
pub fn config_sequence_header(av1c: &[u8]) -> Option<Option<Vec<u8>>> {
    if av1c.len() < 4 || av1c[0] != 0x81 {
        return None;
    }
    let mut pos = 4;
    while pos < av1c.len() {
        let h = obu_header(&av1c[pos..])?;
        let start = pos + h.header_len;
        let end = start.checked_add(h.payload_len as usize)?;
        if end > av1c.len() {
            return None;
        }
        if h.obu_type == OBU_SEQUENCE_HEADER {
            return Some(Some(av1c[start..end].to_vec()));
        }
        pos = end;
    }
    Some(None)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Writes bits most-significant first.
    #[derive(Default)]
    pub struct BitWriter {
        pub bytes: Vec<u8>,
        bit: usize,
    }

    impl BitWriter {
        pub fn put(&mut self, n: u32, v: u64) {
            for i in (0..n).rev() {
                if self.bit % 8 == 0 {
                    self.bytes.push(0);
                }
                if (v >> i) & 1 == 1 {
                    let last = self.bytes.len() - 1;
                    self.bytes[last] |= 0x80 >> (self.bit % 8);
                }
                self.bit += 1;
            }
        }

        /// One `1` bit, then zeros to the byte end.
        pub fn trailing(mut self) -> Vec<u8> {
            self.put(1, 1);
            while self.bit % 8 != 0 {
                self.put(1, 0);
            }
            self.bytes
        }
    }

    /// A 4:2:0 8-bit Main-profile sequence header, `width`×`height`, 7-bit order hints.
    pub fn sequence_header(width: u32, height: u32) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(3, 0); // profile
        w.put(1, 0); // still
        w.put(1, 0); // reduced
        w.put(1, 0); // timing info
        w.put(1, 0); // initial display delay
        w.put(5, 0); // one operating point
        w.put(12, 0);
        w.put(5, 8); // level 4.0
        w.put(1, 0); // tier
        w.put(4, 15);
        w.put(4, 15);
        w.put(16, (width - 1) as u64);
        w.put(16, (height - 1) as u64);
        w.put(1, 0); // frame ids
        w.put(3, 0); // sb128, filter intra, edge filter
        w.put(4, 0); // compound tools
        w.put(1, 1); // order hint
        w.put(2, 0); // jnt, ref mvs
        w.put(1, 1); // choose screen content tools
        w.put(1, 1); // choose integer mv
        w.put(3, 6); // order hint bits 7
        w.put(3, 0); // superres, cdef, restoration
        w.put(1, 0); // high bitdepth
        w.put(1, 0); // mono
        w.put(1, 0); // color description
        w.put(1, 0); // color range
        w.put(2, 0); // chroma sample position
        w.put(1, 0); // separate uv delta q
        w.put(1, 0); // film grain
        w.trailing()
    }

    #[test]
    fn parses_headers() {
        let sh = sequence_header(1920, 1080);
        let s = parse_sequence_header(&sh).unwrap();
        assert_eq!(
            (s.max_width, s.max_height, s.order_hint_bits),
            (1920, 1080, 7)
        );
        assert_eq!(s.force_screen_content_tools, 2);
        // One byte more or one bit less breaks the trailing bits.
        let mut longer = sh.clone();
        longer.push(0x80);
        assert!(parse_sequence_header(&longer).is_err());
        // A shown key frame, order hint 0.
        let mut w = BitWriter::default();
        w.put(1, 0);
        w.put(2, 0);
        w.put(1, 1);
        w.put(1, 0); // disable cdf update
        w.put(1, 0); // screen content tools
        w.put(1, 0); // size override
        w.put(7, 0);
        let f = parse_frame_start(&w.trailing(), &s, OBU_FRAME).unwrap();
        assert_eq!(
            (f.frame_type, f.show_frame, f.order_hint),
            (0, true, Some(0))
        );
        // show_existing_frame: 1, index 3, trailing bits.
        let f = parse_frame_start(&[0b1011_1000], &s, OBU_FRAME_HEADER).unwrap();
        assert!(f.show_existing_frame && f.exact);
        assert!(parse_frame_start(&[0b1011_1001], &s, OBU_FRAME_HEADER).is_err());
        assert!(parse_frame_start(&[0b1011_1000], &s, OBU_FRAME).is_err());
        assert_eq!(leb128(&[0x80, 0x01]), Some((128, 2)));
        let h = obu_header(&[0x32, 0x05]).unwrap();
        assert_eq!((h.obu_type, h.header_len, h.payload_len), (6, 2, 5));
        assert!(obu_header(&[0x30, 0x05]).is_none()); // no size field
        assert!(obu_header(&[0x02, 0x00]).is_none()); // reserved type 0
    }
}
