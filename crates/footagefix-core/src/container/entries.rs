//! Sample entries (`stsd`) for streams that came without an MP4 index.

use crate::fourcc::FourCC;
use crate::mp4::atom::Atom;
use crate::mp4::bytes::PutBe;
use crate::mp4::synth;

use super::audio;

/// Uncompressed sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: u16,
    /// Bits stored per sample: 8, 16, 24 or 32.
    pub bits: u16,
    pub big_endian: bool,
    pub float: bool,
}

impl Pcm {
    /// Bytes of one sample of every channel.
    pub fn frame_bytes(&self) -> u32 {
        self.channels as u32 * (self.bits as u32).div_ceil(8)
    }

    pub fn describe(&self) -> String {
        format!(
            "{}-bit PCM, {} ch, {} Hz",
            self.bits, self.channels, self.rate
        )
    }
}

fn header(kind: &[u8; 4], body: Vec<u8>) -> Vec<u8> {
    let mut e = Vec::with_capacity(16 + body.len());
    e.put_u32((16 + body.len()) as u32);
    e.extend_from_slice(kind);
    e.extend_from_slice(&[0; 6]);
    e.put_u16(1); // data reference index
    e.extend(body);
    e
}

/// The QuickTime sample entry of a PCM track.
pub fn pcm(p: &Pcm) -> Vec<u8> {
    let bytes = (p.bits as u32).div_ceil(8);
    if p.rate > u16::MAX as u32 {
        // Version 2 holds the rate as a floating-point number.
        let mut b = Vec::new();
        b.put_u16(2);
        b.extend_from_slice(&[0; 6]);
        b.put_u16(3);
        b.put_u16(16);
        b.put_u16(0xfffe);
        b.put_u16(0);
        b.put_u32(0x0001_0000);
        b.put_u32(72);
        b.put_u64((p.rate as f64).to_bits());
        b.put_u32(p.channels as u32);
        b.put_u32(0x7f00_0000);
        b.put_u32(p.bits as u32);
        let sign = if p.float { 1 } else { 4 };
        b.put_u32(sign | 8 | if p.big_endian { 2 } else { 0 });
        b.put_u32(p.frame_bytes());
        b.put_u32(1);
        return header(b"lpcm", b);
    }
    let kind: &[u8; 4] = match (p.bits, p.big_endian, p.float) {
        (8, _, _) => b"raw ",
        (16, true, _) => b"twos",
        (16, false, _) => b"sowt",
        (24, _, _) => b"in24",
        (_, _, true) => b"fl32",
        _ => b"in32",
    };
    let v1 = p.bits > 16;
    let mut b = Vec::new();
    b.put_u16(v1 as u16);
    b.extend_from_slice(&[0; 6]);
    b.put_u16(p.channels);
    b.put_u16(16.min(p.bits));
    b.put_u16(0);
    b.put_u16(0);
    b.put_u32(p.rate << 16);
    if v1 {
        b.put_u32(1); // samples per packet
        b.put_u32(bytes); // bytes per packet
        b.put_u32(p.frame_bytes());
        b.put_u32(bytes); // bytes per sample
        if !p.big_endian {
            // Little-endian samples are marked in a `wave` box.
            let mut wave = Vec::new();
            wave.extend(Atom::leaf(b"frma", kind.to_vec()).to_bytes());
            wave.extend(Atom::leaf(b"enda", vec![0, 1]).to_bytes());
            wave.extend(Atom::leaf(&[0; 4], Vec::new()).to_bytes());
            b.extend(Atom::leaf(b"wave", wave).to_bytes());
        }
    }
    header(kind, b)
}

/// An MPEG-4 descriptor with a one-byte or longer length.
fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let n = body.len();
    let mut d = vec![
        tag,
        0x80 | ((n >> 21) & 0x7f) as u8,
        0x80 | ((n >> 14) & 0x7f) as u8,
        0x80 | ((n >> 7) & 0x7f) as u8,
        (n & 0x7f) as u8,
    ];
    d.extend_from_slice(body);
    d
}

/// An `esds` box. `object` is the MPEG-4 object type, `stream` 4 for video and 5 for sound.
pub fn esds(object: u8, stream: u8, bitrate: u32, specific: &[u8]) -> Atom {
    let mut dc = vec![object, (stream << 2) | 1, 0, 0, 0];
    dc.put_u32(bitrate);
    dc.put_u32(bitrate);
    if !specific.is_empty() {
        dc.extend(descriptor(5, specific));
    }
    let mut es = vec![0, 0, 0];
    es.extend(descriptor(4, &dc));
    es.extend(descriptor(6, &[2]));
    let mut p = vec![0; 4];
    p.extend(descriptor(3, &es));
    Atom::leaf(b"esds", p)
}

/// A version 0 sound entry with one configuration box.
pub fn sound(kind: &[u8; 4], channels: u16, rate: u32, config: Option<&Atom>) -> Vec<u8> {
    let mut b = vec![0; 8];
    b.put_u16(channels);
    b.put_u16(16);
    b.put_u32(0);
    b.put_u32(if rate > u16::MAX as u32 {
        0
    } else {
        rate << 16
    });
    if let Some(c) = config {
        b.extend(c.to_bytes());
    }
    header(kind, b)
}

/// The sample entry of a compressed sound stream.
pub fn compressed(f: &audio::Format, quicktime: bool) -> Vec<u8> {
    match f.codec {
        audio::Codec::Aac => sound(
            b"mp4a",
            f.channels,
            f.rate,
            Some(&esds(0x40, 5, f.bitrate(), &f.config)),
        ),
        audio::Codec::Ac3 => sound(
            b"ac-3",
            f.channels,
            f.rate,
            Some(&Atom::leaf(b"dac3", f.config.clone())),
        ),
        audio::Codec::Eac3 => sound(
            b"ec-3",
            f.channels,
            f.rate,
            Some(&Atom::leaf(b"dec3", f.config.clone())),
        ),
        audio::Codec::Mpeg(layer) if quicktime => sound(
            &[b'.', b'm', b'p', b'0' + layer.clamp(1, 3)],
            f.channels,
            f.rate,
            None,
        ),
        audio::Codec::Mpeg(_) => {
            // 0x6b: MPEG-1 sound, 0x69: MPEG-2 sound (half sample rates).
            let object = if f.rate >= 32_000 { 0x6b } else { 0x69 };
            sound(
                b"mp4a",
                f.channels,
                f.rate,
                Some(&esds(object, 5, f.bitrate(), &[])),
            )
        }
    }
}

/// A picture track's sample entry: type, coded size, configuration boxes, pixel shape.
pub fn picture(
    kind: FourCC,
    width: u32,
    height: u32,
    configs: &[Atom],
    sar: Option<(u32, u32)>,
) -> Vec<u8> {
    let mut boxes = configs.to_vec();
    if let Some((h, v)) = sar.filter(|&(h, v)| h > 0 && v > 0 && h != v) {
        let mut p = Vec::new();
        p.put_u32(h);
        p.put_u32(v);
        boxes.push(Atom::leaf(b"pasp", p));
    }
    // `visual_entry` takes one box; an empty `free` box stands in when there is none.
    let first = boxes
        .first()
        .cloned()
        .unwrap_or_else(|| Atom::leaf(b"free", Vec::new()));
    let mut e = synth::visual_entry(&kind.0, width, height, &first);
    for b in boxes.iter().skip(1) {
        e.extend(b.to_bytes());
    }
    let n = e.len() as u32;
    e[..4].copy_from_slice(&n.to_be_bytes());
    e
}

/// The sample entry type of MPEG-2 video in a QuickTime file. Editors tell HDV and XDCAM
/// recordings apart by it; anything else is plain `m2v1`.
pub fn mpeg2_type(width: u32, height: u32, fps: f64, interlaced: bool, chroma: u32) -> FourCC {
    let near = |f: f64| (fps - f).abs() < 0.05;
    let p24 = near(23.976) || near(24.0);
    let (p25, p30) = (near(25.0), near(29.97) || near(30.0));
    let (p50, p60) = (near(50.0), near(59.94) || near(60.0));
    let kind: Option<&[u8; 4]> = match (width, height, chroma, interlaced) {
        (1920, 1080, 2, true) if p30 => Some(b"xd5b"),
        (1920, 1080, 2, true) if p25 => Some(b"xd5c"),
        (1920, 1080, 2, false) if p24 => Some(b"xd5d"),
        (1920, 1080, 2, false) if p25 => Some(b"xd5e"),
        (1920, 1080, 2, false) if p30 => Some(b"xd5f"),
        (1280, 720, 2, false) if p24 => Some(b"xd54"),
        (1280, 720, 2, false) if p25 => Some(b"xd55"),
        (1280, 720, 2, false) if p60 => Some(b"xd59"),
        (1280, 720, 2, false) if p50 => Some(b"xd5a"),
        (1920, 1080, 1, true) if p30 => Some(b"xdvb"),
        (1920, 1080, 1, true) if p25 => Some(b"xdvc"),
        (1920, 1080, 1, false) if p24 => Some(b"xdvd"),
        (1920, 1080, 1, false) if p25 => Some(b"xdve"),
        (1920, 1080, 1, false) if p30 => Some(b"xdvf"),
        (1440, 1080, 1, true) if p30 => Some(b"hdv2"),
        (1440, 1080, 1, true) if p25 => Some(b"hdv3"),
        (1440, 1080, 1, false) if p24 => Some(b"hdv6"),
        (1440, 1080, 1, false) if p25 => Some(b"hdv7"),
        (1440, 1080, 1, false) if p30 => Some(b"hdv8"),
        (1280, 720, 1, false) if p30 => Some(b"hdv1"),
        (1280, 720, 1, false) if p24 => Some(b"hdv4"),
        (1280, 720, 1, false) if p25 => Some(b"hdv5"),
        (1280, 720, 1, false) if p60 => Some(b"hdv9"),
        (1280, 720, 1, false) if p50 => Some(b"hdva"),
        _ => None,
    };
    FourCC::new(kind.unwrap_or(b"m2v1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_entries_say_their_frame_size() {
        for (bits, channels, big_endian) in [(16, 2, true), (24, 4, false), (24, 2, true)] {
            let p = Pcm {
                rate: 48_000,
                channels,
                bits,
                big_endian,
                float: false,
            };
            let e = pcm(&p);
            let kind = FourCC::from_slice(&e[4..]);
            assert_eq!(
                u32::from_be_bytes(e[..4].try_into().unwrap()),
                e.len() as u32
            );
            assert_eq!(
                crate::scan::entry::pcm_frame_bytes(&e, kind),
                Some(p.frame_bytes())
            );
        }
        let e = pcm(&Pcm {
            rate: 96_000,
            channels: 2,
            bits: 24,
            big_endian: false,
            float: false,
        });
        assert_eq!(
            crate::scan::entry::pcm_frame_bytes(&e, FourCC::new(b"lpcm")),
            Some(6)
        );
    }

    #[test]
    fn camera_formats_get_their_editor_names() {
        assert_eq!(mpeg2_type(1440, 1080, 25.0, true, 1).0, *b"hdv3");
        assert_eq!(mpeg2_type(1920, 1080, 29.97, true, 2).0, *b"xd5b");
        assert_eq!(mpeg2_type(720, 576, 25.0, true, 1).0, *b"m2v1");
    }
}
