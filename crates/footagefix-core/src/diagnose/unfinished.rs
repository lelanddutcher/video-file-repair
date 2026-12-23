//! Working copies that cameras leave behind when a recording stops too early: Sony `.RSV`,
//! Panasonic `.MDT` and Blackmagic `.braw` without an index. What is publicly known about them,
//! and which samples are missing, is in `docs/format/unfinished-camera-files.md`.

use serde::Serialize;

use super::{Container, Diagnosis, MoovState, Verdict, VerdictKind};
use crate::fourcc::FourCC;
use crate::read_at::ReadAt;

/// Which camera's working copy it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unfinished {
    /// Blocks of camera data, pictures and sound, recognized by content ([`crate::scan::rsv`]).
    SonyRsv,
    /// The media data of an MP4 or MOV, recognized by its extension.
    PanasonicMdt,
    /// Blackmagic RAW pictures without an index, recognized by content.
    BlackmagicRaw,
}

/// Bytes after the start of the media data in which the first Blackmagic picture is looked for:
/// sound or motion data can come first.
const LOOK: usize = 4 << 20;

/// True when a Blackmagic RAW picture starts in `b`: a box of picture settings (`bmdf`), then
/// the picture (`braw`).
fn has_braw(b: &[u8]) -> bool {
    memchr::memmem::find_iter(b, b"bmdf").any(|i| {
        let Some(at) = i.checked_sub(4) else {
            return false;
        };
        let size = b[at..i].iter().fold(0usize, |a, &x| a << 8 | x as usize);
        (16..=1 << 16).contains(&size) && b.get(at + size..at + size + 4) == Some(b"braw")
    })
}

/// Looks at a file that has no index. `None` for every other file.
pub fn find(src: &(dyn ReadAt + Sync), d: &Diagnosis) -> Option<Unfinished> {
    let no_index = match (d.container, &d.mp4) {
        (Container::Headerless | Container::Unknown, _) => true,
        (Container::Mp4 | Container::Mov, Some(m)) => m.moov != MoovState::Present && !m.fragmented,
        _ => false,
    };
    if !no_index || d.canon.is_some() {
        return None;
    }
    if crate::scan::rsv::applies(src, 0) {
        return Some(Unfinished::SonyRsv);
    }
    let media = d.payload_offset.unwrap_or(0);
    let n = src.size().saturating_sub(media).min(LOOK as u64) as usize;
    if has_braw(&src.read_vec(media, n).unwrap_or_default()) {
        return Some(Unfinished::BlackmagicRaw);
    }
    (d.extension.as_deref() == Some("mdt")
        && d.container != Container::Unknown
        && d.video.is_some())
    .then_some(Unfinished::PanasonicMdt)
}

impl Unfinished {
    /// The codec of the pictures, when the kind of file fixes it.
    pub fn codec(self) -> Option<FourCC> {
        (self == Unfinished::BlackmagicRaw).then(|| FourCC::new(b"braw"))
    }

    pub fn verdict(self, name: &str) -> Verdict {
        let (kind, message) = match self {
            Unfinished::SonyRsv => (
                VerdictKind::MissingIndex,
                format!(
                    "{name} is an unfinished Sony recording (.RSV). The camera stopped before it \
                     made a video file of it; the picture and the sound are still there. Copy \
                     the card first. Then put it back into the camera: it may offer to repair the \
                     recording. \
                     FootageFix needs a healthy clip from the same camera with the same settings."
                ),
            ),
            Unfinished::PanasonicMdt => (
                VerdictKind::MissingIndex,
                format!(
                    "{name} is an unfinished Panasonic recording (.MDT). The camera stopped \
                     before it wrote the index; the picture and the sound are still there. Copy \
                     the card first. Then put it back into the camera: it may offer to repair the \
                     recording. \
                     FootageFix needs a healthy clip from the same camera with the same settings."
                ),
            ),
            Unfinished::BlackmagicRaw => (
                VerdictKind::Unsupported,
                format!(
                    "{name} is an unfinished Blackmagic RAW recording. The camera stopped before \
                     it wrote the index; the pictures are still there. FootageFix cannot rebuild \
                     Blackmagic RAW yet. Keep the file: other services can, and a sample would \
                     help FootageFix learn it."
                ),
            ),
        };
        Verdict { kind, message }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blackmagic_pictures_are_recognized() {
        let mut b = vec![7u8; 100];
        b.extend(256u32.to_be_bytes());
        b.extend(b"bmdf");
        b.resize(100 + 256, 0);
        assert!(!has_braw(&b));
        b.extend(b"braw");
        assert!(has_braw(&b));
        // The letters alone are not enough.
        assert!(!has_braw(b"bmdf braw"));
        assert!(!has_braw(b"\0\0\0\x08bmdf braw braw"));
    }
}
