//! AAC LC: every code word of a frame, to the end mark.

use crate::scan::aac::asc_from_esds;
use crate::scan::aac_frame::{Stop, frame_len, supported};

use super::{Check, Verdict};

pub(super) fn check(entry: &[u8]) -> Option<Check> {
    // The `esds` box can sit inside another box of the entry (QuickTime).
    let at = memchr::memmem::find(entry, b"esds")?;
    let len = u32::from_be_bytes(entry.get(at.checked_sub(4)?..at)?.try_into().ok()?) as usize;
    let cfg = asc_from_esds(entry.get(at + 4..(at - 4 + len).min(entry.len()))?)?;
    if !supported(&cfg) {
        return None;
    }
    Some(Box::new(move |b| match frame_len(b, &cfg) {
        // Some writers fill a frame up with zeros.
        Ok(n) if b[n..].iter().all(|&x| x == 0) => Verdict::Whole,
        Ok(_) | Err(Stop::Short | Stop::Invalid) => Verdict::Broken,
        Err(Stop::Unsupported) => Verdict::Unknown,
    }))
}
