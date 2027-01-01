//! Are these bytes a parameter set, and nothing more?
//!
//! A posted profile goes into every copy of the app, so a decoder setting must be one. H.264 sets are
//! read to their last bit: text behind the last field is found. HEVC sets are read as far as the engine
//! reads them. In both, a long stretch of letters is refused ([`holds_text`]); no known camera has one of
//! more than nine.

use crate::codec::bits::{BitReader, unescape};
use crate::codec::hevc;

/// Longest parameter set taken. The longest known one has 424 bytes.
const MAX_SET: usize = 1024;

/// Longest HEVC video set and AV1 sequence header. The longest known ones have 35 and 18 bytes.
pub(super) const MAX_SHORT: usize = 64;

/// Twelve printable characters in a row are words, not settings.
pub(super) fn holds_text(b: &[u8]) -> bool {
    let mut run = 0;
    b.iter().any(|c| {
        run = if (0x20..0x7f).contains(c) { run + 1 } else { 0 };
        run >= 12
    })
}

type Read = Result<(), String>;

/// Runs `f` over the bits of a set (without its header) and wants it to end where the bits end.
fn to_the_end(body: &[u8], f: impl Fn(&mut BitReader, usize) -> Read) -> bool {
    let b = unescape(body);
    let Some(last) = b.iter().rposition(|&x| x != 0) else {
        return false;
    };
    let end = last * 8 + 7 - b[last].trailing_zeros() as usize;
    let mut r = BitReader::new(&b);
    f(&mut r, end).is_ok() && r.bit_pos() == end
}

/// A sequence (7) or picture (8) parameter set of H.264, or the extension of a sequence one (13).
pub(super) fn avc(nal: &[u8]) -> bool {
    let Some((&h, body)) = nal.split_first() else {
        return false;
    };
    nal.len() <= MAX_SET
        && !holds_text(nal)
        && match h & 31 {
            7 => to_the_end(body, |r, _| avc_sps(r)),
            // The chroma format decides how many scaling lists a picture set has: try both counts.
            8 => [2, 6]
                .iter()
                .any(|&n| to_the_end(body, |r, end| avc_pps(r, end, n))),
            13 => nal.len() <= 16,
            _ => false,
        }
}

/// A video, sequence or picture parameter set of HEVC (32 to 34).
pub(super) fn hevc(nal: &[u8]) -> bool {
    let Some((head, body)) = nal.split_first_chunk::<2>() else {
        return false;
    };
    let b = unescape(body);
    nal.len() <= MAX_SET
        && !holds_text(nal)
        && match (head[0] >> 1) & 63 {
            32 => nal.len() <= MAX_SHORT && b.len() >= 16 && b.get(2..4) == Some(&[0xff, 0xff]),
            33 => {
                hevc::parse_sps(&b).is_ok_and(|s| s.width > 0 && s.height > 0 && s.bit_depth <= 16)
            }
            34 => hevc::parse_pps(&b).is_ok(),
            _ => false,
        }
}

fn scaling_list(r: &mut BitReader, size: usize) -> Read {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            if !(-128..=127).contains(&delta) {
                return Err("scaling list".into());
            }
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

fn below(v: u32, most: u32) -> Result<u32, String> {
    (v <= most)
        .then_some(v)
        .ok_or_else(|| "out of range".into())
}

/// §7.3.2.1.1.
fn avc_sps(r: &mut BitReader) -> Read {
    let profile = r.u(8)?;
    r.skip(16)?;
    below(r.ue()?, 31)?;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma = below(r.ue()?, 3)?;
        if chroma == 3 {
            r.skip(1)?;
        }
        below(r.ue()?, 6)?;
        below(r.ue()?, 6)?;
        r.skip(1)?;
        if r.flag()? {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if r.flag()? {
                    scaling_list(r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    below(r.ue()?, 12)?;
    match below(r.ue()?, 2)? {
        0 => {
            below(r.ue()?, 12)?;
        }
        1 => {
            r.skip(1)?;
            r.se()?;
            r.se()?;
            for _ in 0..below(r.ue()?, 255)? {
                r.se()?;
            }
        }
        _ => {}
    }
    below(r.ue()?, 16)?;
    r.skip(1)?;
    below(r.ue()?, 1023)?;
    below(r.ue()?, 1023)?;
    if !r.flag()? {
        r.skip(1)?;
    }
    r.skip(1)?;
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    if r.flag()? {
        avc_vui(r)?;
    }
    Ok(())
}

/// Annex E.1.1.
fn avc_vui(r: &mut BitReader) -> Read {
    if r.flag()? && r.u(8)? == 255 {
        r.skip(32)?;
    }
    if r.flag()? {
        r.skip(1)?;
    }
    if r.flag()? {
        r.skip(4)?;
        if r.flag()? {
            r.skip(24)?;
        }
    }
    if r.flag()? {
        below(r.ue()?, 5)?;
        below(r.ue()?, 5)?;
    }
    if r.flag()? {
        r.skip(65)?;
    }
    let mut hrd = false;
    for _ in 0..2 {
        if r.flag()? {
            hrd = true;
            let n = below(r.ue()?, 31)?;
            r.skip(8)?;
            for _ in 0..=n {
                r.ue()?;
                r.ue()?;
                r.skip(1)?;
            }
            r.skip(20)?;
        }
    }
    if hrd {
        r.skip(1)?;
    }
    r.skip(1)?;
    if r.flag()? {
        r.skip(1)?;
        for _ in 0..6 {
            r.ue()?;
        }
    }
    Ok(())
}

/// §7.3.2.2, with `large` lists of 8x8 when it has any. No slice groups: no camera uses them.
fn avc_pps(r: &mut BitReader, end: usize, large: usize) -> Read {
    below(r.ue()?, 255)?;
    below(r.ue()?, 31)?;
    r.skip(2)?;
    below(r.ue()?, 0)?;
    below(r.ue()?, 31)?;
    below(r.ue()?, 31)?;
    r.skip(1)?;
    below(r.u(2)?, 2)?;
    for _ in 0..3 {
        r.se()?;
    }
    r.skip(3)?;
    if r.bit_pos() < end {
        let big = r.flag()?;
        if r.flag()? {
            for i in 0..6 + if big { large } else { 0 } {
                if r.flag()? {
                    scaling_list(r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
        r.se()?;
    }
    Ok(())
}
