//! Codecs as Matroska and AVI name them: what they need in an MP4 or MOV, and how to tell a
//! whole picture or sound frame from a damaged one.
//!
//! Both containers hand over one picture or sound frame at a time, so nothing has to be cut.
//! H.264, HEVC and MPEG-2 still go through [`super::video::Splitter`], which knows what refers
//! to what. For the other codecs the first bits of each picture say enough.

use std::collections::VecDeque;

use crate::codec::av1;
use crate::codec::bits::BitReader;
use crate::diagnose::VideoFacts;
use crate::error::Result;
use crate::fourcc::FourCC;
use crate::mp4::atom::Atom;
use crate::mp4::bytes::PutBe;

use super::audio;
use super::build::{Builder, PictureTrack, SoundKind};
use super::entries::{self, Pcm};
use super::intra::Intra;
use super::video::{self, Key, Picture, Splitter};

/// What a container says about a stream, and the first bytes of its data.
pub struct Described<'a> {
    /// Matroska's codec id.
    pub codec: &'a str,
    pub private: &'a [u8],
    pub size: (u32, u32),
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub sample: &'a [u8],
}

// ---------------------------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Form {
    /// H.264, HEVC or MPEG-2. `length`: bytes of the length before each unit, 0 for start codes.
    Units {
        codec: video::Codec,
        length: u8,
    },
    Mpeg4(Mpeg4),
    Av1,
    Vp8,
    Vp9 {
        profile: u8,
        bits: u8,
        chroma: u8,
    },
    Intra {
        intra: Intra,
        label: Option<[u8; 16]>,
    },
    Jpeg,
}

/// A picture stream FootageFix can write.
#[derive(Clone, Debug)]
pub struct Video {
    form: Form,
    width: u32,
    height: u32,
    sar: Option<(u32, u32)>,
    fps: Option<f64>,
    chroma: Option<u32>,
    bits: Option<u32>,
    /// `av1C`, the MPEG-4 headers, or the parameter sets with start codes.
    config: Vec<u8>,
}

/// Video by its Matroska id.
pub fn matroska_video(d: &Described) -> Option<Video> {
    match d.codec {
        "V_MPEG4/ISO/AVC" => units(video::Codec::Avc, d),
        "V_MPEGH/ISO/HEVC" => units(video::Codec::Hevc, d),
        "V_MPEG1" | "V_MPEG2" => units(video::Codec::Mpeg2, d),
        "V_MPEG4/ISO/SP" | "V_MPEG4/ISO/ASP" | "V_MPEG4/ISO/AP" => mpeg4_video(d),
        "V_AV1" => av1_video(d),
        "V_VP8" => vp8_video(d),
        "V_VP9" => vp9_video(d),
        "V_MJPEG" => jpeg_video(d),
        "V_PRORES" => intra_video(d, d.private.get(..4)),
        "V_MS/VFW/FOURCC" => {
            // A BITMAPINFOHEADER, then the codec's own headers.
            let kind: [u8; 4] = d.private.get(16..20)?.try_into().ok()?;
            let inner = Described {
                private: d.private.get(40..).unwrap_or_default(),
                ..*d
            };
            fourcc_video(&kind, &inner)
        }
        _ => None,
    }
}

/// Video by its AVI code.
pub fn fourcc_video(kind: &[u8; 4], d: &Described) -> Option<Video> {
    match &kind.map(|c| c.to_ascii_uppercase()) {
        b"H264" | b"X264" | b"AVC1" | b"DAVC" | b"VSSH" => units(video::Codec::Avc, d),
        b"HEVC" | b"H265" | b"X265" | b"HEV1" | b"HVC1" => units(video::Codec::Hevc, d),
        b"MPG1" | b"MPG2" | b"MPEG" | b"MP2V" | b"M2V1" | [1 | 2, 0, 0, 0x10] => {
            units(video::Codec::Mpeg2, d)
        }
        b"DIVX" | b"DX50" | b"XVID" | b"FMP4" | b"MP4V" | b"M4S2" | b"3IV2" | b"RMP4" | b"SEDG"
        | b"UMP4" | b"WV1F" => mpeg4_video(d),
        b"MJPG" | b"JPEG" | b"AVRN" | b"DMB1" | b"MJPA" | b"LJPG" => jpeg_video(d),
        b"VP80" => vp8_video(d),
        b"VP90" => vp9_video(d),
        b"AV01" => av1_video(d),
        _ => intra_video(d, Some(kind)),
    }
}

fn plain(form: Form, d: &Described) -> Video {
    Video {
        form,
        width: d.size.0,
        height: d.size.1,
        sar: None,
        fps: None,
        chroma: Some(1),
        bits: Some(8),
        config: Vec::new(),
    }
}

fn started(sets: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::new();
    for s in sets {
        v.extend_from_slice(&[0, 0, 0, 1]);
        v.extend_from_slice(s);
    }
    v
}

/// The length size and the parameter sets of an `avcC`, with start codes.
fn avcc(p: &[u8]) -> Option<(u8, Vec<u8>)> {
    if p.len() < 7 || p[0] != 1 {
        return None;
    }
    let mut sets: Vec<&[u8]> = Vec::new();
    let mut at = 6;
    let mut count = (p[5] & 31) as usize;
    for turn in 0..2 {
        for _ in 0..count {
            let n = u16::from_be_bytes(p.get(at..at + 2)?.try_into().ok()?) as usize;
            sets.push(p.get(at + 2..at + 2 + n)?);
            at += 2 + n;
        }
        if turn == 0 {
            count = *p.get(at)? as usize;
            at += 1;
        }
    }
    Some(((p[4] & 3) + 1, started(&sets)))
}

/// The same for an `hvcC`.
fn hvcc(p: &[u8]) -> Option<(u8, Vec<u8>)> {
    // Version 1; early files say 0.
    if p.len() < 23 || p[0] > 1 {
        return None;
    }
    let mut sets: Vec<&[u8]> = Vec::new();
    let mut at = 23;
    for _ in 0..p[22] {
        let count = u16::from_be_bytes(p.get(at + 1..at + 3)?.try_into().ok()?);
        at += 3;
        for _ in 0..count {
            let n = u16::from_be_bytes(p.get(at..at + 2)?.try_into().ok()?) as usize;
            sets.push(p.get(at + 2..at + 2 + n)?);
            at += 2 + n;
        }
    }
    Some(((p[21] & 3) + 1, started(&sets)))
}

fn units(codec: video::Codec, d: &Described) -> Option<Video> {
    let start_codes = |b: &[u8]| b.starts_with(&[0, 0, 1]) || b.starts_with(&[0, 0, 0, 1]);
    let boxed = match codec {
        video::Codec::Avc => avcc(d.private),
        video::Codec::Hevc => hvcc(d.private),
        video::Codec::Mpeg2 => None,
    };
    let (length, config) = match boxed {
        Some((n, sets)) => (n, sets),
        None if codec == video::Codec::Mpeg2 || start_codes(d.sample) => {
            let p = if start_codes(d.private) {
                d.private
            } else {
                &[]
            };
            (0, p.to_vec())
        }
        // The settings are gone, but the pictures may carry them.
        None => (4, Vec::new()),
    };
    let mut v = plain(Form::Units { codec, length }, d);
    v.config = config;
    let mut s = v.splitter()?;
    let mut data = d.sample.to_vec();
    if length > 0 {
        data = restart(&data, length as usize).0;
    }
    s.push(&data);
    s.flush(false);
    if !s.sets_known() {
        return None;
    }
    let i = s.info();
    v.width = i.width;
    v.height = i.height;
    v.sar = i.sar;
    v.fps = i.fps;
    v.chroma = Some(i.chroma);
    v.bits = Some(i.bit_depth);
    Some(v)
}

/// Turns lengths into start codes. The second value is false when the lengths do not add up.
pub(super) fn restart(b: &[u8], length: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(b.len() + 64);
    let mut at = 0;
    while at < b.len() {
        let Some(n) = b.get(at..at + length) else {
            return (out, false);
        };
        let n = n.iter().fold(0usize, |a, &x| a << 8 | x as usize);
        at += length;
        let to = (at + n).min(b.len());
        out.extend_from_slice(&[0, 0, 1]);
        out.extend_from_slice(&b[at..to]);
        if n == 0 || at + n > b.len() {
            return (out, false);
        }
        at = to;
    }
    (out, true)
}

/// The payload of an `av1C` box, from a sequence header and the whole unit (OBU) it came in.
pub(crate) fn av1c(header: &[u8], unit: &[u8]) -> Option<Vec<u8>> {
    let seq = av1::parse_sequence_header(header).ok()?;
    // Profile, level, tier, depth, chroma. The level stands after 5 + 12 bits when there is
    // no timing information.
    let mut r = BitReader::new(header);
    let _ = r.u(5);
    let level = match (r.flag(), r.u(6), r.u(12), r.u(5)) {
        (Ok(false), Ok(_), Ok(_), Ok(l)) => l as u8,
        _ => 31,
    };
    let deep = seq.bit_depth > 8;
    let mut c = vec![
        0x81,
        seq.profile << 5 | level,
        (deep as u8) << 6
            | ((seq.bit_depth == 12) as u8) << 5
            | (seq.mono_chrome as u8) << 4
            | if seq.profile == 0 { 0x0c } else { 0 },
        0,
    ];
    c.extend_from_slice(unit);
    Some(c)
}

fn av1_video(d: &Described) -> Option<Video> {
    // `av1C` as it stands, or made from the first picture's sequence header.
    let known = av1::config_sequence_header(d.private).flatten();
    let own = || {
        let mut at = 0;
        while let Some(h) = av1::obu_header(d.sample.get(at..)?) {
            let from = at + h.header_len;
            let to = from.checked_add(h.payload_len as usize)?;
            if h.obu_type == av1::OBU_SEQUENCE_HEADER {
                return Some((d.sample.get(from..to)?.to_vec(), at..to));
            }
            at = to;
        }
        None
    };
    let (header, config) = match known {
        Some(h) => (h, d.private.to_vec()),
        None => {
            let (h, at) = own()?;
            let c = av1c(&h, &d.sample[at])?;
            (h, c)
        }
    };
    let seq = av1::parse_sequence_header(&header).ok()?;
    let mut v = plain(Form::Av1, d);
    v.config = config;
    v.width = seq.max_width;
    v.height = seq.max_height;
    v.chroma = Some(if seq.profile == 1 { 3 } else { 1 });
    v.bits = Some(seq.bit_depth as u32);
    Some(v)
}

/// Whether a VP8 frame starts with a sane header, and its size when it stands alone.
pub(super) fn vp8_head(b: &[u8]) -> Option<Option<(u32, u32)>> {
    let h = b.get(..3)?;
    // The first part must fit.
    let first = (h[0] as usize | (h[1] as usize) << 8 | (h[2] as usize) << 16) >> 5;
    if (h[0] >> 1) & 7 > 3 || first == 0 || first > b.len() {
        return None;
    }
    if h[0] & 1 != 0 {
        return Some(None);
    }
    let k = b.get(3..10)?;
    if k[..3] != [0x9d, 1, 0x2a] {
        return None;
    }
    let size = |a: u8, b: u8| (a as u32 | (b as u32) << 8) & 0x3fff;
    Some(Some((size(k[3], k[4]), size(k[5], k[6]))))
}

fn vp8_video(d: &Described) -> Option<Video> {
    let mut v = plain(Form::Vp8, d);
    // The first picture may be damaged: the container knows the size too.
    if let Some(Some((w, h))) = vp8_head(d.sample) {
        (v.width, v.height) = (w, h);
    }
    (v.width > 0 && v.height > 0).then_some(v)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Vp9Head {
    pub key: bool,
    profile: u8,
    bits: u8,
    chroma: u8,
    pub size: (u32, u32),
}

pub(super) fn vp9_head(b: &[u8]) -> Option<Vp9Head> {
    let mut r = BitReader::new(b.get(..b.len().min(32))?);
    let mut u = |n| r.u(n).ok();
    if u(2)? != 2 {
        return None;
    }
    let low = u(1)?;
    let profile = (u(1)? << 1 | low) as u8;
    if profile == 3 && u(1)? != 0 {
        return None;
    }
    let mut h = Vp9Head {
        key: false,
        profile,
        bits: 8,
        chroma: 1,
        size: (0, 0),
    };
    if u(1)? == 1 {
        return Some(h); // shows an earlier frame again
    }
    if u(1)? == 1 {
        return Some(h);
    }
    u(2)?;
    if u(24)? != 0x49_8342 {
        return None;
    }
    if profile >= 2 {
        h.bits = if u(1)? == 1 { 12 } else { 10 };
    }
    let odd = profile & 1 == 1;
    if u(3)? != 7 {
        u(1)?;
        if odd {
            // Subsampling across and down.
            h.chroma = match (u(1)?, u(1)?) {
                (1, 1) => 1,
                (1, 0) => 2,
                _ => 3,
            };
            u(1)?;
        }
    } else {
        h.chroma = 3;
        if odd {
            u(1)?;
        }
    }
    h.size = (u(16)? + 1, u(16)? + 1);
    h.key = true;
    Some(h)
}

fn vp9_video(d: &Described) -> Option<Video> {
    let h = vp9_head(d.sample);
    let key = h.filter(|h| h.key);
    let form = Form::Vp9 {
        profile: h.map_or(0, |h| h.profile),
        bits: key.map_or(8, |h| h.bits),
        chroma: key.map_or(1, |h| h.chroma),
    };
    let mut v = plain(form, d);
    if let Some(h) = key {
        (v.width, v.height) = h.size;
        v.chroma = Some(h.chroma as u32);
        v.bits = Some(h.bits as u32);
    }
    (v.width > 0 && v.height > 0).then_some(v)
}

/// The size in a JPEG's frame header, and whether it brings its own Huffman tables.
pub(super) fn jpeg_head(b: &[u8]) -> Option<((u32, u32), bool)> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2;
    let mut size = None;
    let mut tables = false;
    loop {
        let m = b.get(at..at + 4)?;
        if m[0] != 0xff {
            return None;
        }
        if m[1] == 0xff {
            at += 1;
            continue;
        }
        let n = u16::from_be_bytes([m[2], m[3]]) as usize;
        match m[1] {
            0xc4 => tables = true,
            0xc0..=0xc3 => {
                let s = b.get(at + 5..at + 9)?;
                size = Some((
                    u16::from_be_bytes([s[2], s[3]]) as u32,
                    u16::from_be_bytes([s[0], s[1]]) as u32,
                ));
            }
            0xda => return size.map(|s| (s, tables)),
            _ => {}
        }
        at += 2 + n.max(2);
    }
}

/// The usual Huffman tables (ITU-T T.81, annex K.3), which many AVI files leave out.
fn jpeg_tables() -> Vec<u8> {
    let mut t = Vec::new();
    let dc = |class: u8, counts: [u8; 16], t: &mut Vec<u8>| {
        t.push(class);
        t.extend(counts);
        t.extend(0..12u8);
    };
    dc(
        0x00,
        [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
        &mut t,
    );
    t.push(0x10);
    t.extend([0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d]);
    t.extend(AC_LUMA);
    dc(
        0x01,
        [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0],
        &mut t,
    );
    t.push(0x11);
    t.extend([0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77]);
    t.extend(AC_CHROMA);
    let mut v = vec![0xff, 0xc4];
    v.put_u16(t.len() as u16 + 2);
    v.extend(t);
    v
}

const AC_LUMA: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
const AC_CHROMA: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

fn jpeg_video(d: &Described) -> Option<Video> {
    let mut v = plain(Form::Jpeg, d);
    v.chroma = None;
    v.bits = None;
    // Two fields one after the other leave half the height in each: the container knows better.
    if v.width == 0 || v.height == 0 {
        (v.width, v.height) = jpeg_head(d.sample)?.0;
    }
    Some(v)
}

fn intra_video(d: &Described, kind: Option<&[u8]>) -> Option<Video> {
    // Matroska takes the size and the name off ProRes pictures.
    let mut head = Vec::new();
    if d.codec == "V_PRORES" && d.sample.get(4..8) != Some(b"icpf") {
        head.put_u32(d.sample.len() as u32 + 8);
        head.extend_from_slice(b"icpf");
    }
    head.extend_from_slice(&d.sample[..d.sample.len().min(super::intra::HEAD)]);
    let intra = Intra::read(&head)?;
    let label = kind
        .and_then(|k| {
            [b"apco", b"apcs", b"apcn", b"apch", b"ap4h", b"ap4x"]
                .iter()
                .position(|p| *p == k)
        })
        .map(|i| {
            let mut c = [0; 16];
            c[8..14].copy_from_slice(&[4, 1, 2, 2, 3, 6]);
            c[14] = i as u8 + 1;
            c
        });
    let mut v = plain(Form::Intra { intra, label }, d);
    v.width = intra.width;
    v.height = intra.height;
    v.sar = intra.sar;
    v.fps = intra.fps;
    Some(v)
}

// ---- MPEG-4 part 2 (DivX, Xvid) -----------------------------------------------------------

/// What the MPEG-4 headers say (ISO/IEC 14496-2, 6.2.3).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Mpeg4 {
    /// Ticks in one second, and the bits that count them.
    resolution: u32,
    bits: u32,
    fixed: Option<u32>,
    size: Option<(u32, u32)>,
    sar: Option<(u32, u32)>,
}

const VOP: u8 = 0xb6;

/// Units of an MPEG-4 stream: `(code, start, end)`, start codes included.
fn mpeg4_units(b: &[u8]) -> Vec<(u8, usize, usize)> {
    let mut at: Vec<usize> = memchr::memmem::find_iter(b, &[0, 0, 1])
        .filter(|&i| i + 3 < b.len())
        .collect();
    at.push(b.len());
    at.windows(2).map(|w| (b[w[0] + 3], w[0], w[1])).collect()
}

fn mpeg4_layer(b: &[u8]) -> Option<Mpeg4> {
    let mut r = BitReader::new(b.get(4..)?);
    let mut u = |n| r.u(n).ok();
    let mut m = Mpeg4::default();
    u(9)?; // random access, type
    let mut version = 1;
    if u(1)? == 1 {
        version = u(4)?;
        u(3)?;
    }
    m.sar = match u(4)? {
        2 => Some((12, 11)),
        3 => Some((10, 11)),
        4 => Some((16, 11)),
        5 => Some((40, 33)),
        15 => Some((u(8)?, u(8)?)),
        _ => None,
    };
    if u(1)? == 1 {
        u(3)?; // chroma, low delay
        if u(1)? == 1 {
            for n in [15, 1, 15, 1, 15, 1, 3, 11, 1, 15, 1] {
                u(n)?;
            }
        }
    }
    let shape = u(2)?;
    if shape == 3 && version != 1 {
        u(4)?;
    }
    u(1)?;
    m.resolution = u(16)?;
    u(1)?;
    if m.resolution == 0 {
        return None;
    }
    m.bits = (32 - (m.resolution - 1).leading_zeros()).max(1);
    if u(1)? == 1 {
        m.fixed = Some(u(m.bits)?);
    }
    if shape == 0 {
        u(1)?;
        let w = u(13)?;
        u(1)?;
        m.size = Some((w, u(13)?));
    }
    Some(m)
}

/// The type of a picture (0 I, 1 P, 2 B, 3 S), its whole seconds, ticks, and whether it is
/// coded at all.
fn mpeg4_picture(b: &[u8], m: &Mpeg4) -> Option<(u8, i64, i64, bool)> {
    let mut r = BitReader::new(b.get(4..b.len().min(64))?);
    let kind = r.u(2).ok()? as u8;
    let mut seconds = 0;
    while r.flag().ok()? {
        seconds += 1;
        if seconds > 60 {
            return None;
        }
    }
    if !r.flag().ok()? {
        return None;
    }
    let ticks = r.u(m.bits).ok()?;
    if !r.flag().ok()? {
        return None;
    }
    Some((kind, seconds, ticks as i64, r.flag().ok()?))
}

fn mpeg4_video(d: &Described) -> Option<Video> {
    let mut all = d.private.to_vec();
    all.extend_from_slice(d.sample);
    let units = mpeg4_units(&all);
    // Everything before the first picture belongs to the sample entry.
    let mut config = Vec::new();
    let mut layer = None;
    for (code, a, b) in units {
        match code {
            VOP | 0xb3 if layer.is_some() => break,
            VOP | 0xb3 => {}
            _ => {
                if (0x20..=0x2f).contains(&code) {
                    layer = layer.or(mpeg4_layer(&all[a..b]));
                }
                config.extend_from_slice(&all[a..b]);
            }
        }
    }
    let m = layer?;
    let mut v = plain(Form::Mpeg4(m), d);
    if let Some((w, h)) = m.size {
        (v.width, v.height) = (w, h);
    }
    v.sar = m.sar;
    v.fps = m
        .fixed
        .filter(|&n| n > 0)
        .map(|n| m.resolution as f64 / n as f64);
    v.config = config;
    Some(v)
}

impl Video {
    /// QuickTime files are where these codecs are at home.
    pub fn quicktime(&self) -> bool {
        matches!(
            self.form,
            Form::Units {
                codec: video::Codec::Mpeg2,
                ..
            } | Form::Intra { .. }
                | Form::Jpeg
        )
    }

    pub fn fps(&self) -> Option<f64> {
        self.fps
    }

    fn name(&self) -> &'static str {
        match &self.form {
            Form::Units { codec, .. } => match codec {
                video::Codec::Avc => "H.264",
                video::Codec::Hevc => "HEVC",
                video::Codec::Mpeg2 => "MPEG-2",
            },
            Form::Mpeg4(_) => "MPEG-4 (DivX, Xvid)",
            Form::Av1 => "AV1",
            Form::Vp8 => "VP8",
            Form::Vp9 { .. } => "VP9",
            Form::Intra { .. } => "",
            Form::Jpeg => "Motion JPEG",
        }
    }

    pub fn facts(&self) -> VideoFacts {
        if let Form::Intra { intra, .. } = &self.form {
            return intra.facts();
        }
        VideoFacts {
            codec: self.name().into(),
            width: self.width,
            height: self.height,
            fps: self.fps,
            chroma: self.chroma.map(crate::diagnose::probe::chroma_text),
            bit_depth: self.bits,
            ..VideoFacts::default()
        }
    }

    pub fn note(&self) -> Option<String> {
        match &self.form {
            Form::Intra { intra, label } => intra.note(*label),
            Form::Vp8 | Form::Vp9 { .. } | Form::Av1 | Form::Mpeg4(_) => Some(format!(
                "The picture is {}. Not every player reads it: if yours does not, use VLC.",
                self.name()
            )),
            _ => None,
        }
    }

    fn splitter(&self) -> Option<Splitter> {
        let Form::Units { codec, .. } = self.form else {
            return None;
        };
        let mut s = Splitter::new(codec);
        if !self.config.is_empty() {
            s.push(&self.config);
            s.flush(true);
        }
        Some(s)
    }

    pub fn reader(&self) -> VideoReader {
        VideoReader {
            splitter: self.splitter(),
            video: self.clone(),
            clock: Mpeg4Clock::default(),
            held: VecDeque::new(),
            gap: false,
        }
    }
}

/// Turns the blocks of a stream into pictures.
pub struct VideoReader {
    video: Video,
    splitter: Option<Splitter>,
    clock: Mpeg4Clock,
    /// MPEG-4: pictures that came in one block with the one before them.
    held: VecDeque<Picture>,
    gap: bool,
}

/// Turns the times inside an MPEG-4 stream into the container's.
#[derive(Clone, Copy, Debug, Default)]
struct Mpeg4Clock {
    /// Whole seconds of the last picture others refer to, and of the one before it.
    base: (i64, i64),
    /// Display time in the container, and time in the stream, of the last intra picture.
    anchor: Option<(i64, i64)>,
    /// How much later an intra picture stands in the container than it is shown: files with B
    /// pictures start with empty chunks.
    lag: Option<i64>,
    gap: bool,
}

impl Mpeg4Clock {
    fn count(&mut self, kind: u8, seconds: i64, ticks: i64, m: &Mpeg4, p: &mut Picture) {
        /// Farther off than this, the two clocks run differently.
        const DRIFT: i64 = 30_000_000;
        let base = if kind == 2 {
            self.base.1 + seconds
        } else {
            self.base = (self.base.0 + seconds, self.base.0);
            self.base.0
        };
        let own = base * m.resolution as i64 + ticks;
        let nanos = |t: i64| (t as i128 * 1_000_000_000 / m.resolution as i128) as i64;
        let mut at = self.anchor.map(|(t, o)| t + nanos(own - o));
        if kind == 0 {
            if let Some(dts) = p.dts {
                let from_place = dts - self.lag.unwrap_or(0);
                at = match at {
                    Some(t) if !std::mem::take(&mut self.gap) => {
                        let lag = *self.lag.get_or_insert(dts - t);
                        Some(if (dts - t - lag).abs() > DRIFT {
                            dts - lag
                        } else {
                            t
                        })
                    }
                    _ => Some(from_place),
                };
                self.anchor = at.map(|t| (t, own));
            }
        }
        // Between damage and the next intra picture the seconds may be off.
        p.pts = at.filter(|_| !self.gap);
        p.order = (!self.gap).then_some((0, own));
    }
}

/// The times and the state of a block.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stamp {
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    /// The container says decoding can start here.
    pub key: bool,
    /// No byte is missing in it.
    pub whole: bool,
    /// Bytes are missing before it.
    pub gap: bool,
    pub source: u64,
}

impl VideoReader {
    pub fn take(
        &mut self,
        data: &[u8],
        mut at: Stamp,
        each: &mut dyn FnMut(&Picture) -> Result<()>,
    ) -> Result<()> {
        at.whole &= !super::intra::hollow(data);
        let gap = at.gap | std::mem::take(&mut self.gap);
        let mut p = Picture {
            pts: at.pts,
            dts: at.dts,
            reference: true,
            broken: !at.whole,
            after_gap: gap,
            source: at.source,
            ..Picture::default()
        };
        match self.video.form.clone() {
            Form::Units { length, .. } => {
                let Some(s) = &mut self.splitter else {
                    return Ok(());
                };
                if gap {
                    s.gap();
                }
                s.stamp(at.pts, at.dts, at.source);
                let mut whole = at.whole;
                if length > 0 {
                    let (units, fits) = restart(data, length as usize);
                    whole &= fits;
                    s.push(&units);
                } else {
                    s.push(data);
                }
                s.flush(whole);
                let mut any = false;
                while let Some(mut q) = s.next_picture() {
                    any = true;
                    if at.key && q.key == Key::Intra {
                        q.key = Key::Open;
                    }
                    each(&q)?;
                }
                if !any && !whole {
                    // Nothing in it could be read: it still was a picture.
                    each(&p)?;
                }
                return Ok(());
            }
            Form::Mpeg4(m) => return self.mpeg4(data, m, p, each),
            Form::Av1 => match av1_block(data, &self.video.config) {
                Some(key) => p.key = if key { Key::Clean } else { Key::No },
                None => p.broken = true,
            },
            Form::Vp8 => match vp8_head(data) {
                Some(k) => p.key = if k.is_some() { Key::Clean } else { Key::No },
                None => p.broken = true,
            },
            Form::Vp9 { .. } => match vp9_head(data) {
                Some(h) => p.key = if h.key { Key::Clean } else { Key::No },
                None => p.broken = true,
            },
            Form::Intra { intra, .. } => {
                p.key = Key::Clean;
                p.reference = false;
                let mut head = Vec::new();
                if matches!(intra.codec, super::intra::Codec::ProRes)
                    && data.get(4..8) != Some(b"icpf")
                {
                    head.put_u32(data.len() as u32 + 8);
                    head.extend_from_slice(b"icpf");
                }
                head.extend_from_slice(data);
                let same = Intra::read(&head[..head.len().min(super::intra::HEAD)])
                    .is_some_and(|i| i.width == intra.width && i.height == intra.height);
                let short = intra.stated_len(&head).is_some_and(|n| n > head.len());
                p.broken |= !same || short || !intra.in_order(&head);
                p.data = head;
                return each(&p);
            }
            Form::Jpeg => {
                p.key = Key::Clean;
                p.reference = false;
                match jpeg_head(data) {
                    Some((_, tables)) => {
                        let tail = &data[data.len().saturating_sub(64)..];
                        p.broken |= memchr::memmem::rfind(tail, &[0xff, 0xd9]).is_none();
                        if !tables {
                            p.data = data[..2].to_vec();
                            p.data.extend(jpeg_tables());
                            p.data.extend_from_slice(&data[2..]);
                            return each(&p);
                        }
                    }
                    None => p.broken = true,
                }
            }
        }
        p.data = data.to_vec();
        each(&p)
    }

    /// One block of MPEG-4. DivX files may hold two pictures in one block, and an empty one
    /// after it that only fills the place of the second. So pictures wait in a row, and each
    /// block hands on one.
    fn mpeg4(
        &mut self,
        data: &[u8],
        m: Mpeg4,
        p: Picture,
        each: &mut dyn FnMut(&Picture) -> Result<()>,
    ) -> Result<()> {
        if p.after_gap {
            self.clock.gap = true;
            self.held.clear();
        }
        let units = mpeg4_units(data);
        let mut from = 0;
        let mut parts: Vec<(usize, usize)> = Vec::new();
        for &(code, _, b) in &units {
            if code == VOP {
                parts.push((from, b));
                from = b;
            }
        }
        let count = parts.len();
        if count == 0 && data.len() > 8 {
            // Not a picture.
            self.held.push_back(Picture {
                broken: true,
                ..p.clone()
            });
        }
        for (k, &(a, b)) in parts.iter().enumerate() {
            let mut q = Picture {
                broken: p.broken && k + 1 == count,
                after_gap: p.after_gap && k == 0,
                ..p.clone()
            };
            let mut coded = true;
            for &(code, s, e) in units.iter().filter(|u| u.1 >= a && u.1 < b) {
                if code == 0xb3 {
                    // A group header sets the clock.
                    let mut r = BitReader::new(&data[(s + 4).min(e)..e]);
                    if let (Ok(h), Ok(n), Ok(_), Ok(c)) = (r.u(5), r.u(6), r.u(1), r.u(6)) {
                        self.clock.base.0 = (h * 3600 + n * 60 + c) as i64;
                    }
                }
                if code != VOP {
                    continue;
                }
                match mpeg4_picture(&data[s..e], &m) {
                    // An empty picture: the one before is shown again.
                    Some((.., false)) => coded = false,
                    Some((kind, seconds, ticks, true)) => {
                        q.reference = kind != 2;
                        q.key = if kind == 0 { Key::Open } else { Key::No };
                        self.clock.count(kind, seconds, ticks, &m, &mut q);
                    }
                    None => q.broken = true,
                }
            }
            if coded || q.broken {
                q.data = data[a..b].to_vec();
                self.held.push_back(q);
            }
        }
        if let Some(mut q) = self.held.pop_front() {
            q.dts = p.dts;
            q.pts = p.pts.or(q.pts);
            return each(&q);
        }
        // The next picture is the first after the gap.
        self.gap = p.after_gap;
        Ok(())
    }

    /// No more blocks follow.
    pub fn finish(&mut self, each: &mut dyn FnMut(&Picture) -> Result<()>) -> Result<()> {
        std::mem::take(&mut self.held).iter().try_for_each(each)
    }

    pub fn track(&self, quicktime: bool) -> Result<PictureTrack> {
        let v = &self.video;
        if let Some(s) = &self.splitter {
            return super::picture_track(s, quicktime);
        }
        let (w, h) = (v.width, v.height);
        let entry = match &v.form {
            Form::Intra { intra, label } => {
                return Ok(intra.track(*label));
            }
            Form::Mpeg4(_) => entries::picture(
                FourCC::new(b"mp4v"),
                w,
                h,
                &[entries::esds(0x20, 4, 0, &v.config)],
                v.sar,
            ),
            Form::Av1 => entries::picture(
                FourCC::new(b"av01"),
                w,
                h,
                &[Atom::leaf(b"av1C", v.config.clone())],
                None,
            ),
            Form::Vp8 => {
                entries::picture(FourCC::new(b"vp08"), w, h, &[vpcc(0, 8, 1, (w, h))], None)
            }
            Form::Vp9 {
                profile,
                bits,
                chroma,
            } => entries::picture(
                FourCC::new(b"vp09"),
                w,
                h,
                &[vpcc(*profile, *bits, *chroma, (w, h))],
                None,
            ),
            Form::Jpeg => entries::picture(FourCC::new(b"jpeg"), w, h, &[], None),
            Form::Units { .. } => unreachable!("handled above"),
        };
        Ok(PictureTrack {
            entry,
            width: match v.sar {
                Some((a, b)) if a > 0 && b > 0 => (w as u64 * a as u64 / b as u64) as u32,
                _ => w,
            },
            height: h,
            fps: v.fps,
        })
    }
}

/// Whether a block is whole, and whether decoding can start at it.
fn av1_block(b: &[u8], config: &[u8]) -> Option<bool> {
    let mut seq = av1::config_sequence_header(config)
        .flatten()
        .and_then(|h| av1::parse_sequence_header(&h).ok());
    let mut key = None;
    let mut at = 0;
    while at < b.len() {
        let h = av1::obu_header(&b[at..])?;
        let from = at + h.header_len;
        let to = from.checked_add(h.payload_len as usize)?;
        let body = b.get(from..to)?;
        match h.obu_type {
            av1::OBU_SEQUENCE_HEADER => seq = av1::parse_sequence_header(body).ok(),
            av1::OBU_FRAME | av1::OBU_FRAME_HEADER if key.is_none() => {
                let f = av1::parse_frame_start(body, seq.as_ref()?, h.obu_type).ok()?;
                key =
                    Some(!f.show_existing_frame && f.frame_type == av1::KEY_FRAME && f.show_frame);
            }
            _ => {}
        }
        at = to;
    }
    key
}

/// The `vpcC` box (VP codec ISO media file format binding, version 1).
fn vpcc(profile: u8, bits: u8, chroma: u8, size: (u32, u32)) -> Atom {
    // The level by picture size (VP9 levels 1 to 6.2; the frame rate is not checked).
    const LEVELS: [(u32, u8); 9] = [
        (36_864, 10),
        (73_728, 11),
        (122_880, 20),
        (245_760, 21),
        (552_960, 30),
        (983_040, 31),
        (2_228_224, 41),
        (8_912_896, 51),
        (35_651_584, 61),
    ];
    let area = size.0.saturating_mul(size.1);
    let level = LEVELS.iter().find(|l| area <= l.0).map_or(62, |l| l.1);
    // Matrix, primaries and transfer: not stated.
    Atom::leaf(
        b"vpcC",
        vec![
            1,
            0,
            0,
            0,
            profile,
            level,
            bits << 4 | chroma << 1,
            2,
            2,
            2,
            0,
            0,
        ],
    )
}

// ---------------------------------------------------------------------------------------------
// Sound
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Shape {
    /// Frames whose header states their size.
    Framed(audio::Format),
    /// AAC without headers, ALAC.
    Raw,
    Opus {
        samples: u32,
    },
    Flac,
    Vorbis(Vorbis),
    Pcm(Pcm),
    /// A run of frames that the blocks cut anywhere (MP3 and AC-3 in AVI).
    Stream(audio::Format),
}

/// A sound stream FootageFix can write.
#[derive(Clone, Debug)]
pub struct Sound {
    shape: Shape,
    name: &'static str,
    rate: u32,
    channels: u16,
    kind: Option<SoundKind>,
}

/// Block sizes of a Vorbis stream.
#[derive(Clone, Debug, PartialEq)]
struct Vorbis {
    sizes: [u32; 2],
    /// Which size each mode uses.
    modes: Vec<bool>,
}

/// The three headers in a Matroska or MP4 Vorbis configuration.
fn vorbis_headers(p: &[u8]) -> Option<[&[u8]; 3]> {
    if *p.first()? != 2 {
        return None;
    }
    let mut at = 1;
    let mut n = [0usize; 2];
    for n in &mut n {
        loop {
            let x = *p.get(at)?;
            at += 1;
            *n += x as usize;
            if x < 255 {
                break;
            }
        }
    }
    let (a, b) = (at + n[0], at + n[0] + n[1]);
    Some([p.get(at..a)?, p.get(a..b)?, p.get(b..)?])
}

impl Vorbis {
    /// The modes are the last thing in the setup header (Vorbis I, 4.2.4), but where they start
    /// is only known to a decoder that reads all before them. So they are read from the end:
    /// a one bit, then for each mode 8 bits of mapping, 32 zero bits and the size flag, and
    /// their number before the first.
    fn new(p: &[u8]) -> Option<Self> {
        let [id, _, setup] = vorbis_headers(p)?;
        if !id.starts_with(b"\x01vorbis") || !setup.starts_with(b"\x05vorbis") {
            return None;
        }
        let s = *id.get(28)?;
        let back: Vec<u8> = setup.iter().rev().copied().collect();
        let mut r = BitReader::new(&back);
        while !r.flag().ok()? {}
        let mut flags = Vec::new();
        let mut found = 0;
        while flags.len() < 64 {
            let (Ok(map), Ok(0), Ok(0), Ok(long)) = (r.u(8), r.u(16), r.u(16), r.flag()) else {
                break;
            };
            if map > 63 {
                break;
            }
            flags.push(long);
            let mut ahead = BitReader::new(&back);
            ahead.skip(r.bit_pos()).ok()?;
            if ahead.u(6).ok()? as usize + 1 == flags.len() {
                found = flags.len();
            }
        }
        flags.truncate(found);
        flags.reverse();
        (!flags.is_empty()).then_some(Vorbis {
            sizes: [1 << (s & 15), 1 << (s >> 4)],
            modes: flags,
        })
    }

    /// The block size of a packet.
    fn block(&self, b: &[u8]) -> Option<u32> {
        let h = *b.first()? as usize;
        if h & 1 != 0 {
            return None;
        }
        let bits = usize::BITS - (self.modes.len() - 1).leading_zeros();
        let mode = (h >> 1) & ((1 << bits) - 1);
        Some(self.sizes[*self.modes.get(mode)? as usize])
    }
}

/// Samples in an Opus packet at 48 kHz (RFC 6716, 3.1).
pub(super) fn opus_samples(b: &[u8]) -> Option<u32> {
    let toc = *b.first()?;
    let config = toc >> 3;
    let one = match config {
        0..=11 => [480, 960, 1920, 2880][(config & 3) as usize],
        12..=15 => [480, 960][(config & 1) as usize],
        _ => [120, 240, 480, 960][(config & 3) as usize],
    };
    let n = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*b.get(1)? & 63) as u32,
    };
    (n > 0 && one * n <= 5760).then_some(one * n)
}

/// A silent Opus packet for one or two channels.
fn silent_opus(samples: u32, channels: u16) -> Option<Vec<u8>> {
    let stereo = match channels {
        1 => 0,
        2 => 4,
        _ => return None,
    };
    let (config, n) = match samples {
        120 | 240 | 480 | 960 => (28 + samples.trailing_zeros() as u8 - 3, 1),
        s if s % 960 == 0 && s <= 5760 => (31, s / 960),
        _ => return None,
    };
    let toc = config << 3 | stereo;
    let mut v = if n == 1 {
        vec![toc]
    } else {
        vec![toc | 3, n as u8]
    };
    for _ in 0..n {
        v.extend_from_slice(&[0xff, 0xfe]);
    }
    Some(v)
}

/// The block size in a FLAC frame header, when the frame's checksum is right.
pub(super) fn flac_samples(b: &[u8]) -> Option<u32> {
    if b.len() < 10 || b[0] != 0xff || b[1] & 0xfe != 0xf8 {
        return None;
    }
    let mut crc = 0u16;
    for &x in b {
        crc ^= (x as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                crc << 1 ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    if crc != 0 {
        return None;
    }
    // The frame number is as long as a UTF-8 character.
    let after = 4 + (b[4].leading_ones() as usize).max(1);
    match b[2] >> 4 {
        1 => Some(192),
        n @ 2..=5 => Some(576 << (n - 2)),
        6 => Some(*b.get(after)? as u32 + 1),
        7 => Some(u16::from_be_bytes([*b.get(after)?, *b.get(after + 1)?]) as u32 + 1),
        n @ 8..=15 => Some(256 << (n - 8)),
        _ => None,
    }
}

fn boxed(kind: &[u8; 4], name: &[u8; 4], d: (u32, u16), config: Vec<u8>) -> Vec<u8> {
    entries::sound(kind, d.1, d.0, Some(&Atom::leaf(name, config)))
}

fn aac(d: &Described) -> Option<Sound> {
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    let mut asc = d.private.to_vec();
    if asc.len() < 2 {
        // Old files only name the rate and the channels.
        let i = RATES.iter().position(|&r| r == d.rate)? as u16;
        asc = (2u16 << 11 | i << 7 | d.channels << 3)
            .to_be_bytes()
            .to_vec();
    }
    let mut r = BitReader::new(&asc);
    let object = r.u(5).ok()?;
    let index = r.u(4).ok()?;
    let rate = if index == 15 {
        r.u(24).ok()?
    } else {
        *RATES.get(index as usize)?
    };
    let channels = match r.u(4).ok()? {
        0 => d.channels,
        7 => 8,
        n => n as u16,
    };
    if !matches!(object, 1..=5 | 29) || rate == 0 {
        return None;
    }
    let short = matches!(object, 1..=4) && r.flag().unwrap_or(false);
    let samples = if short { 960 } else { 1024 };
    let format = audio::Format {
        codec: audio::Codec::Aac,
        rate,
        channels,
        samples,
        config: asc,
        frame_bytes: 0,
    };
    // Silence is made for the plain kind.
    let silence = (object == 2 && !short).then(|| format.silence()).flatten();
    Some(Sound {
        shape: Shape::Raw,
        name: "AAC",
        rate,
        channels,
        kind: Some(SoundKind::Compressed {
            entry: entries::compressed(&format, false),
            rate,
            samples,
            silence,
        }),
    })
}

fn opus(d: &Described) -> Option<Sound> {
    let p = d.private;
    if !p.starts_with(b"OpusHead") || p.len() < 19 {
        return None;
    }
    let samples = opus_samples(d.sample)?;
    let channels = p[9] as u16;
    // dOps holds the same, high byte first.
    let mut c = vec![
        0, p[9], p[11], p[10], p[15], p[14], p[13], p[12], p[17], p[16], p[18],
    ];
    if p[18] != 0 {
        c.extend_from_slice(p.get(19..21 + channels as usize)?);
    }
    Some(Sound {
        shape: Shape::Opus { samples },
        name: "Opus",
        rate: 48_000,
        channels,
        kind: Some(SoundKind::Compressed {
            entry: boxed(b"Opus", b"dOps", (48_000, channels), c),
            rate: 48_000,
            samples,
            silence: silent_opus(samples, channels),
        }),
    })
}

fn flac(d: &Described) -> Option<Sound> {
    let info = d
        .private
        .strip_prefix(b"fLaC")
        .unwrap_or(d.private)
        .get(..38)?;
    if info[0] & 0x7f != 0 || info[1..4] != [0, 0, 34] {
        return None;
    }
    let v = u32::from_be_bytes(info[14..18].try_into().ok()?);
    let (rate, channels) = (v >> 12, ((v >> 9) & 7) as u16 + 1);
    // Only the first block, marked as the last one.
    let mut c = vec![0; 4];
    c.extend_from_slice(info);
    c[4] |= 0x80;
    Some(Sound {
        shape: Shape::Flac,
        name: "FLAC",
        rate,
        channels,
        kind: Some(SoundKind::Compressed {
            entry: boxed(b"fLaC", b"dfLa", (rate, channels), c),
            rate,
            samples: 1,
            silence: None,
        }),
    })
}

fn vorbis(d: &Described) -> Option<Sound> {
    let v = Vorbis::new(d.private)?;
    Some(Sound {
        shape: Shape::Vorbis(v),
        name: "Vorbis",
        rate: d.rate,
        channels: d.channels,
        kind: Some(SoundKind::Compressed {
            entry: entries::sound(
                b"mp4a",
                d.channels,
                d.rate,
                Some(&entries::esds(0xdd, 5, 0, d.private)),
            ),
            rate: d.rate,
            samples: 1,
            silence: None,
        }),
    })
}

fn alac(d: &Described) -> Option<Sound> {
    // The cookie, sometimes inside its box.
    let p = d.private;
    let c = if p.get(4..8) == Some(b"alac") {
        p.get(12..36)?
    } else {
        p.get(..24)?
    };
    let samples = u32::from_be_bytes(c[..4].try_into().ok()?);
    let rate = u32::from_be_bytes(c[20..24].try_into().ok()?);
    let channels = c[9] as u16;
    if !(16..=65_536).contains(&samples) || rate == 0 || channels == 0 {
        return None;
    }
    let mut b = vec![0; 4];
    b.extend_from_slice(c);
    Some(Sound {
        shape: Shape::Raw,
        name: "Apple Lossless",
        rate,
        channels,
        kind: Some(SoundKind::Compressed {
            entry: boxed(b"alac", b"alac", (rate, channels), b),
            rate,
            samples,
            silence: None,
        }),
    })
}

/// Sound whose frames describe themselves.
fn framed(d: &Described, codecs: &[audio::Codec], stream: bool) -> Option<Sound> {
    let format = if stream {
        audio::guess(d.sample)?
    } else {
        codecs
            .iter()
            .find_map(|&c| audio::frame(c, d.sample).map(|f| f.1))?
    };
    if !codecs.iter().any(|&c| {
        c == format.codec
            || c == audio::Codec::Mpeg(0) && matches!(format.codec, audio::Codec::Mpeg(_))
    }) {
        return None;
    }
    Some(Sound {
        name: "",
        rate: format.rate,
        channels: format.channels,
        kind: None,
        shape: if stream {
            Shape::Stream(format)
        } else {
            Shape::Framed(format)
        },
    })
}

fn pcm(d: &Described, big_endian: bool, float: bool) -> Option<Sound> {
    let fits = if float {
        d.bits == 32
    } else {
        matches!(d.bits, 8 | 16 | 24 | 32)
    };
    if !fits || d.channels == 0 || d.rate == 0 {
        return None;
    }
    let p = Pcm {
        rate: d.rate,
        channels: d.channels,
        bits: d.bits,
        big_endian,
        float,
    };
    Some(Sound {
        shape: Shape::Pcm(p),
        name: "PCM",
        rate: d.rate,
        channels: d.channels,
        kind: Some(SoundKind::Pcm(p)),
    })
}

/// Sound by its Matroska id.
pub fn matroska_sound(d: &Described) -> Option<Sound> {
    use audio::Codec::*;
    match d.codec {
        c if c.starts_with("A_AAC") => aac(d),
        "A_OPUS" => opus(d),
        "A_FLAC" => flac(d),
        "A_VORBIS" => vorbis(d),
        "A_ALAC" => alac(d),
        "A_AC3" | "A_AC3/BSID9" | "A_AC3/BSID10" => framed(d, &[Ac3], false),
        "A_EAC3" => framed(d, &[Eac3], false),
        "A_MPEG/L3" | "A_MPEG/L2" | "A_MPEG/L1" => framed(d, &[Mpeg(0)], false),
        "A_PCM/INT/LIT" => pcm(d, false, false),
        "A_PCM/INT/BIG" => pcm(d, true, false),
        "A_PCM/FLOAT/IEEE" => pcm(d, false, true),
        "A_MS/ACM" => wave_sound(d.private, d.sample, false),
        _ => None,
    }
}

/// Sound by a `WAVEFORMATEX`, as AVI has it.
pub fn wave_sound(w: &[u8], sample: &[u8], stream: bool) -> Option<Sound> {
    use audio::Codec::*;
    let u16_at = |i: usize| Some(u16::from_le_bytes(w.get(i..i + 2)?.try_into().ok()?));
    let mut tag = u16_at(0)?;
    let extra = w.get(18..).unwrap_or_default();
    if tag == 0xfffe {
        // The real tag starts the sub-format's id.
        tag = u16_at(24)?;
    }
    let d = Described {
        codec: "",
        private: extra,
        size: (0, 0),
        rate: u32::from_le_bytes(w.get(4..8)?.try_into().ok()?),
        channels: u16_at(2)?,
        bits: u16_at(14)?,
        sample,
    };
    match tag {
        1 => pcm(&d, false, false),
        3 => pcm(&d, false, true),
        0x50 | 0x55 => framed(&d, &[Mpeg(0)], stream),
        0x2000 => framed(&d, &[Ac3, Eac3], stream),
        0xff | 0x1600 if sample.first() == Some(&0xff) => framed(&d, &[Aac], stream),
        0xff | 0x706d => aac(&d),
        0xf1ac => flac(&d),
        _ => None,
    }
}

impl Sound {
    pub fn is_pcm(&self) -> bool {
        matches!(self.shape, Shape::Pcm(_))
    }

    pub fn describe(&self) -> String {
        match &self.shape {
            Shape::Framed(f) | Shape::Stream(f) => super::sound_text(f),
            Shape::Pcm(p) => p.describe(),
            _ => format!("{}, {} ch, {} Hz", self.name, self.channels, self.rate),
        }
    }

    pub fn kind(&self, quicktime: bool) -> SoundKind {
        match (&self.kind, &self.shape) {
            (Some(k), _) => k.clone(),
            (None, Shape::Framed(f) | Shape::Stream(f)) => SoundKind::of(f, quicktime),
            (None, _) => unreachable!("every other kind is made with the stream"),
        }
    }

    pub fn note(&self) -> Option<String> {
        matches!(self.name, "Vorbis").then(|| {
            "The sound is Vorbis. Few players read it in an MP4: if yours stays silent, use VLC."
                .into()
        })
    }

    pub fn reader(&self) -> SoundReader {
        SoundReader {
            splitter: match &self.shape {
                Shape::Stream(f) => Some(audio::Splitter::new(f.clone())),
                _ => None,
            },
            shape: self.shape.clone(),
            rate: self.rate.max(1),
            before: None,
            gap: false,
        }
    }
}

/// Turns blocks of sound into frames.
pub struct SoundReader {
    shape: Shape,
    splitter: Option<audio::Splitter>,
    rate: u32,
    /// Vorbis: the block size of the packet before.
    before: Option<u32>,
    gap: bool,
}

impl SoundReader {
    /// One frame, or a block of PCM. `pts` in nanoseconds.
    pub fn take(
        &mut self,
        data: &[u8],
        mut pts: Option<i64>,
        gap: bool,
        source: u64,
        track: usize,
        out: &mut Builder,
    ) -> Result<()> {
        let gap = gap | std::mem::take(&mut self.gap);
        let lasts = match &self.shape {
            Shape::Pcm(_) => return out.pcm(track, data, pts, gap, source),
            Shape::Stream(_) => {
                if let Some(s) = &mut self.splitter {
                    if gap {
                        s.gap();
                    }
                    s.stamp(pts, source);
                    s.push(data);
                }
                return self.drain(track, out);
            }
            Shape::Raw => (!data.is_empty()).then_some(1),
            Shape::Framed(f) => audio::frame(f.codec, data)
                .filter(|h| h.0 == data.len() && audio::same(&h.1, f))
                .map(|_| 1),
            Shape::Opus { samples } => (opus_samples(data) == Some(*samples)).then_some(1),
            Shape::Flac => flac_samples(data),
            Shape::Vorbis(v) => match (v.block(data), if gap { None } else { self.before }) {
                (Some(n), Some(b)) => {
                    self.before = Some(n);
                    Some((n + b) / 4)
                }
                // The first packet only prepares the next: it ends where its time says.
                (Some(n), None) => {
                    self.before = Some(n);
                    let d = n / 2;
                    pts = pts.map(|t| t - d as i64 * 1_000_000_000 / self.rate as i64);
                    Some(d)
                }
                _ => None,
            },
        };
        let Some(samples) = lasts else {
            self.gap = true;
            return Ok(());
        };
        let f = audio::Frame {
            data: data.to_vec(),
            pts,
            after_gap: gap,
            source,
        };
        out.sound_lasting(track, &f, samples)
    }

    fn drain(&mut self, track: usize, out: &mut Builder) -> Result<()> {
        if let Some(s) = &mut self.splitter {
            while let Some(f) = s.next_frame() {
                out.sound(track, &f)?;
            }
        }
        Ok(())
    }

    /// No more blocks follow.
    pub fn finish(&mut self, track: usize, out: &mut Builder) -> Result<()> {
        if let Some(s) = &mut self.splitter {
            s.flush();
        }
        self.drain(track, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_opus_packets_last_as_long_as_the_others() {
        for samples in [120, 240, 480, 960, 1920, 2880, 5760] {
            for channels in [1, 2] {
                let p = silent_opus(samples, channels).unwrap();
                assert_eq!(opus_samples(&p), Some(samples));
            }
        }
        assert_eq!(silent_opus(960, 6), None);
        assert_eq!(opus_samples(&[]), None);
    }

    #[test]
    fn mpeg4_times_go_on_after_damage() {
        let m = Mpeg4 {
            resolution: 25,
            ..Mpeg4::default()
        };
        const F: i64 = 40_000_000;
        let mut c = Mpeg4Clock::default();
        let show = |c: &mut Mpeg4Clock, kind, seconds, ticks, place: i64| {
            let mut p = Picture {
                dts: Some(place * F),
                ..Picture::default()
            };
            c.count(kind, seconds, ticks, &m, &mut p);
            p.pts.map(|t| t / F)
        };
        assert_eq!(show(&mut c, 0, 0, 0, 0), Some(0));
        // One empty chunk, then P and B.
        assert_eq!(show(&mut c, 1, 0, 2, 2), Some(2));
        assert_eq!(show(&mut c, 2, 0, 1, 3), Some(1));
        assert_eq!(show(&mut c, 0, 1, 0, 26), Some(25));
        // Lost: more than a second. Nothing is known until the next intra picture.
        c.gap = true;
        assert_eq!(show(&mut c, 1, 0, 9, 80), None);
        assert_eq!(show(&mut c, 0, 1, 0, 101), Some(100));
        assert_eq!(show(&mut c, 2, 0, 24, 102), Some(99));
    }

    #[test]
    fn a_damaged_flac_frame_is_not_taken() {
        // Four samples of silence would do, but the checksum must be right.
        let mut f = vec![0xff, 0xf8, 0xc9, 0x18, 0, 0, 0, 0, 0, 0];
        assert_eq!(flac_samples(&f), None);
        let crc = |b: &[u8]| {
            b.iter().fold(0u16, |c, &x| {
                (0..8).fold(c ^ (x as u16) << 8, |c, _| {
                    if c & 0x8000 != 0 {
                        c << 1 ^ 0x8005
                    } else {
                        c << 1
                    }
                })
            })
        };
        let c = crc(&f);
        f.extend(c.to_be_bytes());
        assert_eq!(flac_samples(&f), Some(4096));
    }

    #[test]
    fn the_usual_jpeg_tables_are_whole() {
        let t = jpeg_tables();
        assert_eq!(u16::from_be_bytes([t[2], t[3]]) as usize + 2, t.len());
        assert_eq!(t.len(), 420);
    }
}
