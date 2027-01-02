//! A complete H.264 slice header parse, used to tell real slices from random bytes.
//!
//! [`crate::codec::avc`] reads only as far as the picture order count. The scanner needs more:
//! every field of the slice header must hold a legal value, and with CABAC the header must be
//! followed by `cabac_alignment_one_bit`s (all ones) up to the next byte. Random data almost
//! never passes all of that. Section numbers refer to ITU-T H.264.

use crate::codec::bits::BitReader;

/// SPS fields the slice header depends on.
#[derive(Clone, Debug, PartialEq)]
pub struct FullSps {
    pub id: u32,
    pub profile: u32,
    pub chroma_array_type: u32,
    pub separate_colour_plane: bool,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    pub log2_max_frame_num: u32,
    pub poc_type: u32,
    pub log2_max_poc_lsb: u32,
    pub delta_pic_order_always_zero: bool,
    pub frame_mbs_only: bool,
    /// Pictures can mix frame and field macroblocks.
    pub mbaff: bool,
    pub direct_8x8: bool,
    pub gaps_allowed: bool,
    /// Macroblocks in a row.
    pub width: u32,
    /// Macroblocks in a frame.
    pub mbs: u32,
}

/// PPS fields the slice header depends on.
#[derive(Clone, Debug, PartialEq)]
pub struct FullPps {
    pub id: u32,
    pub sps_id: u32,
    pub cabac: bool,
    pub bottom_field_pic_order: bool,
    /// Flexible macroblock ordering: the header has a field we do not parse.
    pub slice_groups: bool,
    pub num_ref_idx_l0: u32,
    pub num_ref_idx_l1: u32,
    pub weighted_pred: bool,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp: i32,
    pub deblocking_control: bool,
    pub redundant_pic_cnt: bool,
    pub transform_8x8: bool,
}

fn skip_scaling_list(r: &mut BitReader, size: usize) -> Result<(), String> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            if !(-128..=127).contains(&delta) {
                return Err("scaling list delta out of range".into());
            }
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

/// Parses an SPS RBSP (after the NAL header byte) far enough for slice parsing.
pub fn parse_sps(rbsp: &[u8]) -> Result<FullSps, String> {
    let mut r = BitReader::new(rbsp);
    let profile = r.u(8)?;
    r.skip(16)?;
    let id = r.ue()?;
    if id > 31 {
        return Err("sps id out of range".into());
    }
    let mut chroma = 1;
    let mut separate = false;
    let mut bit_depth_luma = 8;
    let mut bit_depth_chroma = 8;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma = r.ue()?;
        if chroma > 3 {
            return Err("chroma_format_idc out of range".into());
        }
        if chroma == 3 {
            separate = r.flag()?;
        }
        bit_depth_luma = 8 + r.ue()?;
        let bdc = r.ue()?;
        bit_depth_chroma = 8 + bdc.min(6);
        if bit_depth_luma > 14 || bdc > 6 {
            return Err("bit depth out of range".into());
        }
        r.skip(1)?;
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
    let mut always_zero = false;
    match poc_type {
        0 => {
            log2_max_poc_lsb = r.ue()? + 4;
            if log2_max_poc_lsb > 16 {
                return Err("log2_max_pic_order_cnt_lsb out of range".into());
            }
        }
        1 => {
            always_zero = r.flag()?;
            r.se()?;
            r.se()?;
            let n = r.ue()?;
            if n > 255 {
                return Err("poc cycle too long".into());
            }
            for _ in 0..n {
                r.se()?;
            }
        }
        2 => {}
        _ => return Err("pic_order_cnt_type out of range".into()),
    }
    let refs = r.ue()?;
    if refs > 16 {
        return Err("max_num_ref_frames out of range".into());
    }
    let gaps = r.flag()?;
    let w = r.ue()? + 1;
    let h = r.ue()? + 1;
    let frame_mbs_only = r.flag()?;
    let mbaff = !frame_mbs_only && r.flag()?;
    let direct_8x8 = r.flag()?;
    if w > 1024 || h > 1024 {
        return Err("picture size out of range".into());
    }
    Ok(FullSps {
        profile,
        id,
        chroma_array_type: if separate { 0 } else { chroma },
        separate_colour_plane: separate,
        bit_depth_luma,
        bit_depth_chroma,
        log2_max_frame_num,
        poc_type,
        log2_max_poc_lsb,
        delta_pic_order_always_zero: always_zero,
        frame_mbs_only,
        mbaff,
        direct_8x8,
        width: w,
        gaps_allowed: gaps,
        mbs: w * h * if frame_mbs_only { 1 } else { 2 },
    })
}

/// Parses a PPS RBSP far enough for slice parsing.
pub fn parse_pps(rbsp: &[u8]) -> Result<FullPps, String> {
    let mut r = BitReader::new(rbsp);
    let id = r.ue()?;
    let sps_id = r.ue()?;
    if id > 255 || sps_id > 31 {
        return Err("parameter set id out of range".into());
    }
    let cabac = r.flag()?;
    let bottom = r.flag()?;
    let groups = r.ue()?;
    if groups > 7 {
        return Err("too many slice groups".into());
    }
    let mut p = FullPps {
        id,
        sps_id,
        cabac,
        bottom_field_pic_order: bottom,
        slice_groups: groups > 0,
        num_ref_idx_l0: 1,
        num_ref_idx_l1: 1,
        weighted_pred: false,
        weighted_bipred_idc: 0,
        pic_init_qp: 26,
        deblocking_control: false,
        redundant_pic_cnt: false,
        transform_8x8: false,
    };
    if groups > 0 {
        // The slice group map is not parsed; slices of such streams get a weaker check.
        return Ok(p);
    }
    p.num_ref_idx_l0 = r.ue()? + 1;
    p.num_ref_idx_l1 = r.ue()? + 1;
    if p.num_ref_idx_l0 > 32 || p.num_ref_idx_l1 > 32 {
        return Err("num_ref_idx out of range".into());
    }
    p.weighted_pred = r.flag()?;
    p.weighted_bipred_idc = r.u(2)?;
    if p.weighted_bipred_idc > 2 {
        return Err("weighted_bipred_idc out of range".into());
    }
    p.pic_init_qp = 26 + r.se()?;
    let qs = 26 + r.se()?;
    let cqp = r.se()?;
    if !(-26..=51).contains(&p.pic_init_qp) || !(0..=51).contains(&qs) || !(-12..=12).contains(&cqp)
    {
        return Err("PPS quantizer out of range".into());
    }
    p.deblocking_control = r.flag()?;
    r.skip(1)?;
    p.redundant_pic_cnt = r.flag()?;
    // More may follow the fields every PPS has: anything before the end mark.
    let end = (rbsp.iter().rposition(|&b| b != 0))
        .map_or(0, |i| i * 8 + 7 - rbsp[i].trailing_zeros() as usize);
    p.transform_8x8 = r.bit_pos() < end && r.flag()?;
    Ok(p)
}

/// What a full slice header parse found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliceInfo {
    pub nal_type: u8,
    pub nal_ref_idc: u8,
    pub first_mb: u32,
    pub slice_type: u32,
    pub pps_id: u32,
    pub frame_num: u32,
    pub log2_max_frame_num: u32,
    pub gaps_allowed: bool,
    /// One field of a frame.
    pub field: bool,
    /// A second copy of a slice.
    pub redundant: bool,
    /// Pictures each list can name; 0 for a list the slice does not have.
    pub refs: [u32; 2],
    pub cabac_init: u32,
    pub qp: i32,
    /// First byte of the slice data in the RBSP, with CABAC.
    pub data_at: usize,
    /// First bit of the slice data in the RBSP.
    pub data_bit: usize,
    /// The whole header parsed and every check that exists for it passed (CABAC alignment
    /// included). False when the stream uses features the parser skips (slice groups).
    pub complete: bool,
}

fn ref_pic_list_modification(r: &mut BitReader) -> Result<(), String> {
    if r.flag()? {
        for _ in 0..66 {
            let idc = r.ue()?;
            match idc {
                0..=2 => {
                    r.ue()?;
                }
                3 => return Ok(()),
                _ => return Err("bad modification_of_pic_nums_idc".into()),
            }
        }
        return Err("ref_pic_list_modification does not end".into());
    }
    Ok(())
}

fn pred_weight_table(
    r: &mut BitReader,
    sps: &FullSps,
    l0: u32,
    l1: Option<u32>,
) -> Result<(), String> {
    if r.ue()? > 7 {
        return Err("luma_log2_weight_denom out of range".into());
    }
    if sps.chroma_array_type != 0 && r.ue()? > 7 {
        return Err("chroma_log2_weight_denom out of range".into());
    }
    let weight = |r: &mut BitReader| -> Result<(), String> {
        let w = r.se()?;
        let o = r.se()?;
        if !(-128..=127).contains(&w) || !(-128..=127).contains(&o) {
            return Err("weight out of range".into());
        }
        Ok(())
    };
    for n in [Some(l0), l1].into_iter().flatten() {
        for _ in 0..n {
            if r.flag()? {
                weight(r)?;
            }
            if sps.chroma_array_type != 0 && r.flag()? {
                weight(r)?;
                weight(r)?;
            }
        }
    }
    Ok(())
}

fn dec_ref_pic_marking(r: &mut BitReader, idr: bool) -> Result<(), String> {
    if idr {
        r.skip(2)?;
        return Ok(());
    }
    if r.flag()? {
        for _ in 0..66 {
            let op = r.ue()?;
            match op {
                0 => return Ok(()),
                1 | 3 => {
                    r.ue()?;
                    if op == 3 {
                        r.ue()?;
                    }
                }
                2 | 6 => {
                    r.ue()?;
                }
                4 => {
                    r.ue()?;
                }
                5 => {}
                _ => return Err("bad memory_management_control_operation".into()),
            }
        }
        return Err("dec_ref_pic_marking does not end".into());
    }
    Ok(())
}

/// Parses a slice header. `nal` starts with the NAL header byte and holds the unescaped
/// RBSP of at least the header (a few hundred bytes are plenty).
pub fn parse_slice(
    nal: &[u8],
    rbsp: &[u8],
    sps_list: &[FullSps],
    pps_list: &[FullPps],
) -> Result<SliceInfo, String> {
    let t = nal[0] & 0x1f;
    let ref_idc = (nal[0] >> 5) & 3;
    let idr = t == 5;
    let mut r = BitReader::new(rbsp);
    let first_mb = r.ue()?;
    let slice_type = r.ue()?;
    if slice_type > 9 {
        return Err("slice_type out of range".into());
    }
    let st = slice_type % 5;
    if idr && !matches!(st, 2 | 4) {
        return Err("IDR slice that is not intra".into());
    }
    let pps_id = r.ue()?;
    let pps = pps_list
        .iter()
        .find(|p| p.id == pps_id)
        .ok_or("unknown PPS")?;
    let sps = sps_list
        .iter()
        .find(|s| s.id == pps.sps_id)
        .ok_or("unknown SPS")?;
    if first_mb >= sps.mbs {
        return Err("first_mb_in_slice past the picture".into());
    }
    if sps.separate_colour_plane {
        r.skip(2)?;
    }
    let frame_num = r.u(sps.log2_max_frame_num)?;
    if idr && frame_num != 0 {
        return Err("IDR with frame_num != 0".into());
    }
    let mut field = false;
    if !sps.frame_mbs_only {
        field = r.flag()?;
        if field {
            r.skip(1)?;
        }
    }
    if idr && r.ue()? > 65535 {
        return Err("idr_pic_id out of range".into());
    }
    if sps.poc_type == 0 {
        r.skip(sps.log2_max_poc_lsb as usize)?;
        if pps.bottom_field_pic_order && !field {
            r.se()?;
        }
    }
    if sps.poc_type == 1 && !sps.delta_pic_order_always_zero {
        r.se()?;
        if pps.bottom_field_pic_order && !field {
            r.se()?;
        }
    }
    let mut redundant = false;
    if pps.redundant_pic_cnt {
        let n = r.ue()?;
        if n > 127 {
            return Err("redundant_pic_cnt out of range".into());
        }
        redundant = n > 0;
    }
    let mut info = SliceInfo {
        nal_type: t,
        nal_ref_idc: ref_idc,
        first_mb,
        slice_type,
        pps_id,
        frame_num,
        log2_max_frame_num: sps.log2_max_frame_num,
        gaps_allowed: sps.gaps_allowed,
        field,
        redundant,
        refs: [0; 2],
        cabac_init: 0,
        qp: 0,
        data_at: 0,
        data_bit: 0,
        complete: false,
    };
    if pps.slice_groups {
        return Ok(info);
    }
    let is_b = st == 1;
    let is_p = st == 0 || st == 3;
    if is_b {
        r.skip(1)?; // direct_spatial_mv_pred_flag
    }
    let max_refs = if field { 32 } else { 16 };
    let (mut l0, mut l1) = (pps.num_ref_idx_l0, pps.num_ref_idx_l1);
    if is_p || is_b {
        if r.flag()? {
            l0 = r.ue()? + 1;
            if is_b {
                l1 = r.ue()? + 1;
            }
        }
        if l0 > max_refs || (is_b && l1 > max_refs) {
            return Err("num_ref_idx_active out of range".into());
        }
    }
    if st != 2 && st != 4 {
        ref_pic_list_modification(&mut r)?;
        if is_b {
            ref_pic_list_modification(&mut r)?;
        }
    }
    if (pps.weighted_pred && is_p) || (pps.weighted_bipred_idc == 1 && is_b) {
        pred_weight_table(&mut r, sps, l0, is_b.then_some(l1))?;
    }
    if ref_idc != 0 {
        dec_ref_pic_marking(&mut r, idr)?;
    }
    info.refs = [if is_p || is_b { l0 } else { 0 }, if is_b { l1 } else { 0 }];
    if pps.cabac && st != 2 && st != 4 {
        info.cabac_init = r.ue()?;
        if info.cabac_init > 2 {
            return Err("cabac_init_idc out of range".into());
        }
    }
    let qp = pps.pic_init_qp + r.se()?;
    let min_qp = -6 * (sps.bit_depth_luma as i32 - 8);
    if qp < min_qp || qp > 51 {
        return Err("slice QP out of range".into());
    }
    if st == 3 || st == 4 {
        if st == 3 {
            r.skip(1)?;
        }
        r.se()?;
    }
    if pps.deblocking_control {
        let idc = r.ue()?;
        if idc > 2 {
            return Err("disable_deblocking_filter_idc out of range".into());
        }
        if idc != 1 {
            let a = r.se()?;
            let b = r.se()?;
            if !(-6..=6).contains(&a) || !(-6..=6).contains(&b) {
                return Err("deblocking offset out of range".into());
            }
        }
    }
    if pps.cabac {
        while r.bit_pos() % 8 != 0 {
            if !r.flag()? {
                return Err("cabac_alignment_one_bit is zero".into());
            }
        }
    }
    info.qp = qp;
    info.data_at = r.bit_pos() / 8;
    info.data_bit = r.bit_pos();
    info.complete = true;
    Ok(info)
}
