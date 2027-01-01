//! Reading a track template's raw sample entry: what kind of data the track carries and the
//! settings the scanner needs (NAL length size and parameter sets, AAC configuration, PCM
//! frame size).

use crate::fourcc::FourCC;

use super::TrackTemplate;
use super::aac::AacConfig;

/// Video codecs the scanner can walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoKind {
    Avc,
    Hevc,
}

/// What the scanner does with a track.
#[derive(Clone, Debug)]
pub enum ScanKind {
    Video {
        kind: VideoKind,
        /// Payload of `avcC`/`hvcC`, when the entry has one.
        config: Option<Vec<u8>>,
        /// The entry declares a second layer (`lhvC`, MV-HEVC spatial video).
        layered: bool,
        /// Dolby Vision: RPU NAL units (type 62) follow each picture.
        dolby: bool,
    },
    /// Video whose frames delimit themselves (ProRes, AV1).
    Framed {
        kind: super::framed::FramedKind,
        /// `av1C` payload (AV1).
        config: Option<Vec<u8>>,
        /// Picture size from the visual sample entry.
        width: u32,
        height: u32,
    },
    Aac(AacConfig),
    /// Dolby AC-3 or E-AC-3: sync word, frame size from the header, CRC.
    Ac3(super::audio::Ac3Config),
    /// Opus: a TOC byte and no length; split only when the reference's packets all have the
    /// same size.
    Opus(super::audio::OpusConfig),
    /// Apple Positional Audio (APAC). The format is not published: its chunks are recognized
    /// by the bytes the reference's chunks start with and left unassigned.
    Apac,
    /// Uncompressed audio; `frame_bytes` = channels × bytes per sample.
    Pcm {
        frame_bytes: u32,
    },
    /// QuickTime timecode: one big-endian frame counter per sample.
    Tmcd,
    /// GoPro GPMF telemetry (KLV records starting with `DEVC`).
    Gpmd,
    /// Sony real-time metadata (samples start with `00 1c 01 00`).
    Rtmd,
    /// Apple timed metadata (boxed key/value items). `keys` are the local key ids the
    /// sample entry declares, each with the value size its data type fixes (if any); an empty
    /// list accepts any id.
    Mebx {
        keys: Vec<(u32, Option<u32>)>,
    },
    /// GoPro `fdsc` recovery records: 16 bytes, `GP`, a type, the size of the next sample.
    Fdsc,
    /// DJI protobuf metadata (`djmd` telemetry, `dbgi` debug records): length-delimited
    /// protobuf fields, written next to each video frame.
    DjiMeta,
    /// Camera metadata of Pixel phones, one sample for each frame ([`super::meta::phone_records`]).
    PhoneMeta,
    /// Anything else: placed only by the reference layout.
    Other,
}

impl ScanKind {
    pub fn is_video(&self) -> bool {
        matches!(self, ScanKind::Video { .. } | ScanKind::Framed { .. })
    }
}

/// Sound sample entry types that carry uncompressed PCM.
pub(crate) const PCM_CODECS: [&[u8; 4]; 12] = [
    b"ipcm", b"fpcm", b"lpcm", b"sowt", b"twos", b"in24", b"in32", b"raw ", b"NONE", b"fl32",
    b"fl64", b"in16",
];

/// Type of a raw sample entry (bytes 4..8).
pub fn entry_type(entry: &[u8]) -> Option<FourCC> {
    entry.get(4..8).map(FourCC::from_slice)
}

/// Child boxes of a sample entry starting at `at`, as `(type, payload)`.
fn children(entry: &[u8], at: usize) -> Vec<(FourCC, &[u8])> {
    let mut out = Vec::new();
    let mut pos = at;
    while pos + 8 <= entry.len() && out.len() < 64 {
        let size = u32::from_be_bytes([entry[pos], entry[pos + 1], entry[pos + 2], entry[pos + 3]])
            as usize;
        if size < 8 || pos + size > entry.len() {
            break;
        }
        out.push((
            FourCC::from_slice(&entry[pos + 4..]),
            &entry[pos + 8..pos + size],
        ));
        pos += size;
    }
    out
}

/// Finds a box by type among the children at `at`, looking one level into `wave` boxes
/// (QuickTime sound entries keep `esds` there).
fn find_child<'e>(entry: &'e [u8], at: usize, kind: &[u8; 4]) -> Option<&'e [u8]> {
    for (k, p) in children(entry, at) {
        if k.0 == *kind {
            return Some(p);
        }
        if k.0 == *b"wave" {
            if let Some((_, q)) = children(p, 0).into_iter().find(|(k2, _)| k2.0 == *kind) {
                return Some(q);
            }
        }
    }
    None
}

/// `mebx` local key ids, each with the value size its data type fixes (if any).
pub type MebxKeys = Vec<(u32, Option<u32>)>;

/// The local key ids in a `mebx` sample entry's `keys` box (each child box's type), with
/// the value size fixed by the key's well-known data type (`dtyp`), if it has one.
fn mebx_keys(entry: &[u8]) -> MebxKeys {
    let Some(keys) = find_child(entry, 16, b"keys") else {
        return Vec::new();
    };
    children(keys, 0)
        .into_iter()
        .map(|(k, body)| {
            let dtyp = children(body, 0)
                .into_iter()
                .find(|(c, _)| c.0 == *b"dtyp")
                .map(|(_, d)| d);
            let size = dtyp.and_then(|d| match (be32(d, 0)?, be32(d, 4)?) {
                // Well-known types (QuickTime File Format, "Well-Known Types").
                (0, 65 | 75) => Some(1),
                (0, 66 | 76) => Some(2),
                (0, 23 | 67 | 77) => Some(4),
                (0, 24 | 70 | 71 | 74 | 78) => Some(8),
                (0, 72) => Some(16),
                _ => None,
            });
            (u32::from_be_bytes(k.0), size)
        })
        .filter(|&(k, _)| k != 0)
        .collect()
}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]) as u32)
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Offset of the first child box in a sound sample entry, from its version field.
fn sound_children_at(entry: &[u8]) -> usize {
    match be16(entry, 16) {
        Some(1) => 52,
        Some(2) => 72,
        _ => 36,
    }
}

/// Bytes per PCM frame, from two numbers of a sound sample entry. `None` when they make no sense:
/// both are 32 bits of input.
pub fn frame_bytes(channels: u32, bits: u32) -> Option<u32> {
    let fb = channels.checked_mul(bits.div_ceil(8))?;
    (1..=1024).contains(&fb).then_some(fb)
}

/// Bytes per PCM frame read from a sound sample entry.
pub fn pcm_frame_bytes(entry: &[u8], codec: FourCC) -> Option<u32> {
    let version = be16(entry, 16)?;
    let (channels, mut bits) = if version == 2 {
        // QuickTime v2: numAudioChannels at 48, constBitsPerChannel at 56,
        // constBytesPerAudioPacket at 64, constLPCMFramesPerAudioPacket at 68.
        let ch = be32(entry, 48)?;
        let bits = be32(entry, 56)?;
        let bpp = be32(entry, 64).unwrap_or(0);
        let fpp = be32(entry, 68).unwrap_or(0);
        if fpp == 1 && bpp > 0 && bpp <= 1024 {
            return Some(bpp);
        }
        (ch, bits)
    } else {
        if version == 1 {
            // bytesPerFrame of the v1 extension.
            if let Some(bpf) = be32(entry, 44) {
                if bpf > 0 && bpf <= 1024 {
                    return Some(bpf);
                }
            }
        }
        (be16(entry, 24)?, be16(entry, 26)?)
    };
    match &codec.0 {
        b"in24" => bits = 24,
        b"in32" | b"fl32" => bits = 32,
        b"fl64" => bits = 64,
        b"ipcm" | b"fpcm" => {
            if let Some(p) = find_child(entry, sound_children_at(entry), b"pcmC") {
                if p.len() >= 6 {
                    bits = p[5] as u32;
                }
            }
        }
        _ => {}
    }
    frame_bytes(channels, bits)
}

/// Classifies a template.
pub fn classify(t: &TrackTemplate) -> ScanKind {
    let e = &t.sample_entry;
    let Some(codec) = entry_type(e) else {
        return ScanKind::Other;
    };
    match (&t.handler.0, &codec.0) {
        (_, b"avc1" | b"avc3" | b"avc2" | b"avc4") => ScanKind::Video {
            kind: VideoKind::Avc,
            config: find_child(e, 86, b"avcC").map(<[u8]>::to_vec),
            layered: false,
            dolby: false,
        },
        (_, b"hvc1" | b"hev1" | b"dvh1" | b"dvhe") => ScanKind::Video {
            kind: VideoKind::Hevc,
            config: find_child(e, 86, b"hvcC").map(<[u8]>::to_vec),
            layered: find_child(e, 86, b"lhvC").is_some(),
            dolby: [b"dvcC", b"dvvC", b"dvwC"]
                .iter()
                .any(|k| find_child(e, 86, k).is_some()),
        },
        (_, b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x") => ScanKind::Framed {
            kind: super::framed::FramedKind::ProRes,
            config: None,
            width: be16(e, 32).unwrap_or(0),
            height: be16(e, 34).unwrap_or(0),
        },
        (_, b"av01") => ScanKind::Framed {
            kind: super::framed::FramedKind::Av1,
            config: find_child(e, 86, b"av1C").map(<[u8]>::to_vec),
            width: be16(e, 32).unwrap_or(0),
            height: be16(e, 34).unwrap_or(0),
        },
        (_, b"mp4a") => {
            let esds = find_child(e, sound_children_at(e), b"esds");
            match esds.and_then(super::aac::asc_from_esds) {
                Some(cfg) => ScanKind::Aac(cfg),
                None => ScanKind::Other,
            }
        }
        (_, b"ac-3" | b"ec-3") => {
            let eac3 = codec.0 == *b"ec-3";
            let cfg = find_child(
                e,
                sound_children_at(e),
                if eac3 { b"dec3" } else { b"dac3" },
            );
            ScanKind::Ac3(super::audio::Ac3Config::from_box(eac3, cfg))
        }
        (_, b"Opus") => ScanKind::Opus(super::audio::OpusConfig::from_dops(find_child(
            e,
            sound_children_at(e),
            b"dOps",
        ))),
        (b"soun", b"apac") => ScanKind::Apac,
        (b"soun", _) if PCM_CODECS.iter().any(|c| **c == codec.0) => {
            match t.pcm_frame_bytes.or_else(|| pcm_frame_bytes(e, codec)) {
                Some(frame_bytes) if frame_bytes > 0 => ScanKind::Pcm { frame_bytes },
                _ => ScanKind::Other,
            }
        }
        (_, b"tmcd") => ScanKind::Tmcd,
        (_, b"gpmd") => ScanKind::Gpmd,
        (_, b"rtmd") => ScanKind::Rtmd,
        (_, b"mebx") => ScanKind::Mebx { keys: mebx_keys(e) },
        (_, b"fdsc") => ScanKind::Fdsc,
        (_, b"djmd" | b"dbgi") => ScanKind::DjiMeta,
        (_, b"mett") if e.windows(17).any(|w| w == b"application/meta\0") => ScanKind::PhoneMeta,
        _ => ScanKind::Other,
    }
}
