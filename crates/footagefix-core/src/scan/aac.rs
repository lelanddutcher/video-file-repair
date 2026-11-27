//! Recognizing raw AAC frames (no ADTS header) inside an `mdat`.
//!
//! An MP4 stores AAC as bare `raw_data_block()`s (ISO/IEC 14496-3 §4.4.2). Nothing marks where
//! one ends and the next begins; the sample table in `moov` is the only record of their sizes.
//! Without it, a frame boundary is recognized by two weaker clues that together are strong:
//!
//! - **Start**: the first syntax element must be the one the channel configuration demands
//!   (an SCE for mono, a CPE for stereo) with instance tag 0, a valid `ics_info()` and a
//!   `section_data()` whose section lengths add up exactly to `max_sfb`.
//! - **End**: every frame ends with the `ID_END` element (`111`) followed by zero to seven zero
//!   bits of byte alignment. So the last byte is non-zero and its lowest set bit closes a run
//!   of three one bits.
//!
//! Frame-to-frame consistency (window sequence transitions, `max_sfb`, `global_gain`) is
//! scored separately so the caller can prefer real boundaries over chance matches.

use crate::codec::bits::BitReader;

/// Settings from an `AudioSpecificConfig`.
#[derive(Clone, Debug, PartialEq)]
pub struct AacConfig {
    /// Core audio object type (2 = AAC LC).
    pub object_type: u8,
    /// Sampling frequency index of the AAC core (0..=12).
    pub sf_index: u8,
    /// Channel configuration (0 = defined by a program config element).
    pub channel_config: u8,
    /// Samples per frame of the core: 1024 or 960.
    pub frame_length: u32,
    /// Spectral band replication (HE-AAC) signalled explicitly.
    pub sbr: bool,
    /// Frames may start with data stream elements before the first channel element. Off
    /// unless a reference shows it: allowing it makes chance matches far more likely. (Fill
    /// elements are always allowed; their extension type is checked.)
    pub lead_in: bool,
    /// Constant bit rate: the size every frame has (give or take a byte of rounding), from
    /// the `esds` when its maximum and average bit rates are equal. A preference only: a
    /// frame end there is tried first, the usual search follows.
    pub cbr_frame_bytes: Option<u32>,
}

impl AacConfig {
    /// Channels implied by the channel configuration (0 when unknown).
    pub fn channels(&self) -> u32 {
        match self.channel_config {
            1..=6 => self.channel_config as u32,
            7 => 8,
            _ => 0,
        }
    }

    /// Largest plausible frame in bytes: 6144 bits per channel (§4.5.3.2), plus room for
    /// fill and SBR elements.
    pub fn max_frame_bytes(&self) -> u32 {
        768 * self.channels().clamp(1, 8) + 512
    }
}

/// Scale factor bands per long and short window by sampling frequency index (§4.5.4).
const SWB_LONG: [u8; 13] = [41, 41, 47, 49, 49, 51, 47, 47, 43, 43, 43, 40, 40];
const SWB_SHORT: [u8; 13] = [12, 12, 12, 14, 14, 14, 15, 15, 15, 15, 15, 15, 15];
const RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

fn object_type(r: &mut BitReader) -> Result<u8, String> {
    let t = r.u(5)?;
    Ok(if t == 31 { 32 + r.u(6)? } else { t } as u8)
}

fn sf_index(r: &mut BitReader) -> Result<u8, String> {
    let i = r.u(4)?;
    if i == 15 {
        let f = r.u(24)?;
        // Nearest standard rate.
        let best = RATES
            .iter()
            .enumerate()
            .min_by_key(|(_, x)| x.abs_diff(f))
            .map(|(i, _)| i)
            .unwrap_or(4);
        return Ok(best as u8);
    }
    if i > 12 {
        return Err("reserved sampling frequency index".into());
    }
    Ok(i as u8)
}

/// Parses an `AudioSpecificConfig` (§1.6.2.1).
pub fn parse_asc(b: &[u8]) -> Option<AacConfig> {
    let mut r = BitReader::new(b);
    let mut aot = object_type(&mut r).ok()?;
    let sfi = sf_index(&mut r).ok()?;
    let channel_config = r.u(4).ok()? as u8;
    let mut sbr = false;
    if aot == 5 || aot == 29 {
        sbr = true;
        sf_index(&mut r).ok()?;
        aot = object_type(&mut r).ok()?;
    }
    let frame_length = if matches!(aot, 1..=4 | 6 | 7 | 17 | 19..=23) {
        if r.flag().ok()? { 960 } else { 1024 }
    } else {
        1024
    };
    if channel_config > 7 {
        return None;
    }
    Some(AacConfig {
        object_type: aot,
        sf_index: sfi,
        channel_config,
        frame_length,
        sbr,
        lead_in: false,
        cbr_frame_bytes: None,
    })
}

/// Reads an MPEG-4 descriptor length (up to four 7-bit groups).
fn desc_len(b: &[u8], pos: &mut usize) -> Option<usize> {
    let mut n = 0usize;
    for _ in 0..4 {
        let x = *b.get(*pos)?;
        *pos += 1;
        n = (n << 7) | (x & 0x7f) as usize;
        if x & 0x80 == 0 {
            return Some(n);
        }
    }
    Some(n)
}

/// Finds the `DecoderSpecificInfo` (tag 5) inside a descriptor list.
fn find_dsi(b: &[u8], depth: u32) -> Option<&[u8]> {
    let mut pos = 0;
    while pos < b.len() && depth < 4 {
        let tag = b[pos];
        pos += 1;
        let len = desc_len(b, &mut pos)?;
        let body = b.get(pos..pos.checked_add(len)?.min(b.len()))?;
        pos += len;
        match tag {
            5 => return Some(body),
            3 => {
                // ES_ID, flags, optional fields.
                let flags = *body.get(2)?;
                let mut skip = 3;
                if flags & 0x80 != 0 {
                    skip += 2;
                }
                if flags & 0x40 != 0 {
                    skip += 1 + *body.get(skip)? as usize;
                }
                if flags & 0x20 != 0 {
                    skip += 2;
                }
                if let Some(d) = find_dsi(body.get(skip..)?, depth + 1) {
                    return Some(d);
                }
            }
            4 => {
                if let Some(d) = find_dsi(body.get(13..)?, depth + 1) {
                    return Some(d);
                }
            }
            _ => {}
        }
    }
    None
}

/// AAC settings from an `esds` box payload.
pub fn asc_from_esds(esds: &[u8]) -> Option<AacConfig> {
    let mut cfg = parse_asc(find_dsi(esds.get(4..)?, 0)?)?;
    cfg.cbr_frame_bytes = find_dcd(esds.get(4..)?, 0).and_then(|d| cbr_frame_bytes(d, &cfg));
    Some(cfg)
}

/// Frame size of a constant-bit-rate stream from a `DecoderConfigDescriptor` body: maximum
/// and average bit rate equal and non-zero. Not for SBR (its frames cover twice the samples).
fn cbr_frame_bytes(dcd: &[u8], cfg: &AacConfig) -> Option<u32> {
    let be = |i: usize| {
        dcd.get(i..i + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let (max, avg) = (be(5)?, be(9)?);
    let rate = *RATES.get(cfg.sf_index as usize)?;
    if cfg.sbr || max != avg || avg == 0 {
        return None;
    }
    let bytes = avg as u64 * cfg.frame_length as u64 / (8 * rate as u64);
    (16..=cfg.max_frame_bytes() as u64)
        .contains(&bytes)
        .then_some(bytes as u32)
}

/// Finds the `DecoderConfigDescriptor` (tag 4) body inside a descriptor list.
fn find_dcd(b: &[u8], depth: u32) -> Option<&[u8]> {
    let mut pos = 0;
    while pos < b.len() && depth < 4 {
        let tag = b[pos];
        pos += 1;
        let len = desc_len(b, &mut pos)?;
        let body = b.get(pos..pos.checked_add(len)?.min(b.len()))?;
        pos += len;
        match tag {
            4 => return Some(body),
            3 => {
                let flags = *body.get(2)?;
                let mut skip = 3;
                if flags & 0x80 != 0 {
                    skip += 2;
                }
                if flags & 0x40 != 0 {
                    skip += 1 + *body.get(skip)? as usize;
                }
                if flags & 0x20 != 0 {
                    skip += 2;
                }
                if let Some(d) = find_dcd(body.get(skip..)?, depth + 1) {
                    return Some(d);
                }
            }
            _ => {}
        }
    }
    None
}

/// What the start of a frame says, used to score consistency between frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameStart {
    /// First syntax element id (0 SCE, 1 CPE, 3 LFE) after any fill/data elements.
    pub element: u8,
    pub window_sequence: u8,
    pub max_sfb: u8,
    pub global_gain: u8,
    /// Fill or data stream elements came before the first channel element.
    pub lead_in: bool,
}

const ID_SCE: u32 = 0;
const ID_CPE: u32 = 1;
const ID_LFE: u32 = 3;
const ID_DSE: u32 = 4;
const ID_FIL: u32 = 6;
const EIGHT_SHORT: u32 = 2;

struct Ics {
    window_sequence: u8,
    max_sfb: u8,
    groups: u32,
}

fn ics_info(r: &mut BitReader, cfg: &AacConfig) -> Result<Ics, String> {
    if r.flag()? {
        return Err("ics_reserved_bit set".into());
    }
    let ws = r.u(2)?;
    r.skip(1)?; // window_shape
    let sfi = cfg.sf_index.min(12) as usize;
    if ws == EIGHT_SHORT {
        let max_sfb = r.u(4)?;
        if max_sfb > SWB_SHORT[sfi] as u32 {
            return Err("max_sfb too large".into());
        }
        let grouping = r.u(7)?;
        let groups = 1 + (0..7).filter(|i| grouping & (1 << i) == 0).count() as u32;
        Ok(Ics {
            window_sequence: ws as u8,
            max_sfb: max_sfb as u8,
            groups,
        })
    } else {
        let max_sfb = r.u(6)?;
        if max_sfb > SWB_LONG[sfi] as u32 {
            return Err("max_sfb too large".into());
        }
        if r.flag()? {
            // predictor_data_present: not allowed in AAC LC; other object types are not
            // parsed further.
            if cfg.object_type == 2 {
                return Err("predictor data in AAC LC".into());
            }
            return Err("predictor data not supported".into());
        }
        Ok(Ics {
            window_sequence: ws as u8,
            max_sfb: max_sfb as u8,
            groups: 1,
        })
    }
}

/// Parses `section_data()` (§4.6.3) and checks the sections cover exactly `max_sfb` bands in
/// every window group.
fn section_data(r: &mut BitReader, ics: &Ics) -> Result<(), String> {
    let (bits, esc) = if ics.window_sequence as u32 == EIGHT_SHORT {
        (3, 7)
    } else {
        (5, 31)
    };
    for _ in 0..ics.groups {
        let mut k = 0u32;
        let mut sections = 0;
        while k < ics.max_sfb as u32 {
            let cb = r.u(4)?;
            // 12 is reserved; 14/15 (intensity) are only valid in the second channel of a pair.
            if cb == 12 || cb >= 14 {
                return Err("invalid section codebook".into());
            }
            let mut len = 0u32;
            loop {
                let inc = r.u(bits)?;
                len += inc;
                if inc != esc {
                    break;
                }
                if len > 64 {
                    return Err("section too long".into());
                }
            }
            if len == 0 {
                return Err("empty section".into());
            }
            k += len;
            sections += 1;
            if sections > 64 {
                return Err("too many sections".into());
            }
        }
        if k != ics.max_sfb as u32 {
            return Err("sections overrun max_sfb".into());
        }
    }
    Ok(())
}

fn expected_first(cfg: &AacConfig) -> Option<u32> {
    match cfg.channel_config {
        1 | 3..=7 => Some(ID_SCE),
        2 => Some(ID_CPE),
        _ => None,
    }
}

fn parse_start(data: &[u8], cfg: &AacConfig) -> Result<FrameStart, String> {
    let mut r = BitReader::new(data);
    let mut lead_in = false;
    for _ in 0..4 {
        let id = r.u(3)?;
        match id {
            ID_DSE if !cfg.lead_in => {
                return Err("data element before the channel element".into());
            }
            ID_FIL => {
                // Encoders put fill elements first now and then (ffmpeg writes its name in
                // one every few hundred frames). The payload must start with a known
                // extension type: fill, fill data, data element, dynamic range, SBR.
                let mut cnt = r.u(4)? as usize;
                if cnt == 15 {
                    // count = 15 + esc_count - 1
                    cnt = 14 + r.u(8)? as usize;
                }
                if cnt == 0 {
                    return Err("empty fill element".into());
                }
                let ext = r.u(4)?;
                if !matches!(ext, 0 | 1 | 2 | 11 | 13 | 14) {
                    return Err("unknown fill extension".into());
                }
                r.skip(cnt * 8 - 4)?;
                lead_in = true;
            }
            ID_DSE => {
                r.skip(4)?;
                let align = r.flag()?;
                let mut cnt = r.u(8)? as usize;
                if cnt == 255 {
                    cnt += r.u(8)? as usize;
                }
                if align {
                    let p = r.bit_pos();
                    r.skip((8 - p % 8) % 8)?;
                }
                r.skip(cnt * 8)?;
                lead_in = true;
            }
            ID_SCE | ID_CPE | ID_LFE => {
                match expected_first(cfg) {
                    Some(e) if e != id => return Err("unexpected first element".into()),
                    None if id == ID_LFE => return Err("frame starts with LFE".into()),
                    _ => {}
                }
                if r.u(4)? != 0 {
                    return Err("element instance tag is not 0".into());
                }
                let (ics, gain) = if id == ID_CPE {
                    let common = r.flag()?;
                    let mut shared = None;
                    if common {
                        let ics = ics_info(&mut r, cfg)?;
                        let ms = r.u(2)?;
                        if ms == 3 {
                            return Err("reserved ms_mask_present".into());
                        }
                        if ms == 1 {
                            r.skip((ics.groups * ics.max_sfb as u32) as usize)?;
                        }
                        shared = Some(ics);
                    }
                    let gain = r.u(8)?;
                    let ics = match shared {
                        Some(i) => i,
                        None => ics_info(&mut r, cfg)?,
                    };
                    (ics, gain)
                } else {
                    let gain = r.u(8)?;
                    let ics = ics_info(&mut r, cfg)?;
                    if id == ID_LFE && ics.window_sequence as u32 == EIGHT_SHORT {
                        return Err("short windows in LFE".into());
                    }
                    (ics, gain)
                };
                section_data(&mut r, &ics)?;
                return Ok(FrameStart {
                    element: id as u8,
                    window_sequence: ics.window_sequence,
                    max_sfb: ics.max_sfb,
                    global_gain: gain as u8,
                    lead_in,
                });
            }
            _ => return Err("frame does not start with a channel element".into()),
        }
    }
    Err("too many leading elements".into())
}

/// Checks that `data` (the first bytes at a candidate position; 64 are plenty) starts a raw
/// AAC frame for this configuration.
pub fn check_start(data: &[u8], cfg: &AacConfig) -> Option<FrameStart> {
    if data.is_empty() {
        return None;
    }
    // Fast reject on the first byte: element id and the start of the tag.
    let id = (data[0] >> 5) as u32;
    if !matches!(id, ID_SCE | ID_CPE | ID_LFE | ID_FIL) && !(cfg.lead_in && id == ID_DSE) {
        return None;
    }
    if matches!(id, ID_SCE | ID_CPE | ID_LFE) && data[0] & 0x1e != 0 {
        return None;
    }
    parse_start(data, cfg).ok()
}

/// True when a frame may end with the bytes `prev, last`: `ID_END` then zero bits of
/// alignment.
pub fn end_ok(prev: u8, last: u8) -> bool {
    if last == 0 {
        return false;
    }
    let tz = last.trailing_zeros();
    let w = ((prev as u32) << 8) | last as u32;
    (w >> tz) & 7 == 7
}

/// How well `cur` follows `prev` in the same stream (higher is better, 0 neutral).
pub fn continuity(prev: &FrameStart, cur: &FrameStart) -> i32 {
    // An encoder writes the same element sequence in every frame; a change means one of
    // the two starts is a chance match.
    if prev.element != cur.element {
        return -10;
    }
    let mut s = if prev.lead_in == cur.lead_in { 2 } else { 1 };
    let ok = match prev.window_sequence {
        0 | 3 => matches!(cur.window_sequence, 0 | 1),
        1 => matches!(cur.window_sequence, 2 | 3),
        _ => matches!(cur.window_sequence, 2 | 3),
    };
    s += if ok { 1 } else { -2 };
    let long = |w: u8| w as u32 != EIGHT_SHORT;
    if long(prev.window_sequence) && long(cur.window_sequence) {
        let d = prev.max_sfb.abs_diff(cur.max_sfb);
        s += match d {
            0 => 2,
            1..=3 => 0,
            _ => -2,
        };
    }
    let g = prev.global_gain.abs_diff(cur.global_gain);
    s += match g {
        0..=12 => 1,
        13..=40 => 0,
        _ => -2,
    };
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_audio_specific_config() {
        // AAC LC, 48 kHz, stereo.
        let c = parse_asc(&[0x11, 0x90]).unwrap();
        assert_eq!((c.object_type, c.sf_index, c.channel_config), (2, 3, 2));
        assert_eq!(c.frame_length, 1024);
        // HE-AAC: SBR, 24 kHz core in a 48 kHz stream, stereo.
        let c = parse_asc(&[0x2b, 0x11, 0x88, 0x00]).unwrap();
        assert!(c.sbr);
    }

    #[test]
    fn end_marker() {
        assert!(end_ok(0x00, 0xe0)); // 111 00000
        assert!(end_ok(0x00, 0x07)); // ...00000111
        assert!(end_ok(0x01, 0xc0)); // 1 | 11 000000
        assert!(!end_ok(0x00, 0x00));
        assert!(!end_ok(0x00, 0x20)); // 001 00000
    }
}
