//! Pictures that stand alone and say their own size: DNxHD and DNxHR (SMPTE ST 2019-1),
//! ProRes (SMPTE RDD 36) and DV (SMPTE ST 314 and ST 370).

use std::io;

use memchr::memmem;

use crate::diagnose::VideoFacts;
use crate::fourcc::FourCC;
use crate::mp4::atom::Atom;
use crate::mp4::bytes::PutBe;
use crate::read_at::ReadAt;

use super::build::PictureTrack;
use super::entries;
use super::video::VideoInfo;

/// Bytes of a picture that [`Intra::read`] needs.
pub const HEAD: usize = 640;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// The compression id: 1235 to 1260 are DNxHD, 1270 to 1274 DNxHR.
    Dnx {
        id: u32,
    },
    ProRes,
    /// Bytes in a frame.
    Dv {
        size: u32,
        ntsc: bool,
        k411: bool,
    },
}

/// What a picture's own header says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Intra {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub sar: Option<(u32, u32)>,
    pub fps: Option<f64>,
    /// 2 for 4:2:2, 3 for 4:4:4, 1 for 4:2:0, 4 for 4:1:1.
    pub chroma: u32,
    pub bit_depth: Option<u32>,
    pub interlaced: bool,
    /// The first field of the frame, for DNxHD stored field by field.
    pub first_field: bool,
    /// Colour primaries, transfer and matrix (ISO/IEC 23091-2).
    pub colour: Option<(u8, u8, u8)>,
}

fn u16_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32)
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn dnx(b: &[u8]) -> Option<Intra> {
    if b.get(..4)? != [0, 0, 2, 0x80] || !matches!(b[4], 1..=3) {
        return None;
    }
    let (lines, width, id) = (u16_at(b, 24)?, u16_at(b, 26)?, u32_at(b, 40)?);
    let hr = (1270..=1274).contains(&id);
    if !(hr || (1235..=1260).contains(&id)) || width < 64 || lines < 64 {
        return None;
    }
    let interlaced = b[5] & 2 != 0;
    Some(Intra {
        codec: Codec::Dnx { id },
        width,
        height: lines * if interlaced { 2 } else { 1 },
        sar: None,
        fps: None,
        chroma: if b.get(44)? & 0x40 != 0 { 3 } else { 2 },
        bit_depth: match b[33] >> 5 {
            1 => Some(8),
            2 => Some(10),
            3 => Some(12),
            _ => None,
        },
        interlaced,
        first_field: !interlaced || b[5] & 1 == 0,
        colour: None,
    })
}

fn prores(b: &[u8]) -> Option<Intra> {
    if b.get(4..8)? != b"icpf" {
        return None;
    }
    let header = u16_at(b, 8)?;
    let (width, height) = (u16_at(b, 16)?, u16_at(b, 18)?);
    let (flags, rate) = (*b.get(20)?, *b.get(21)?);
    if !(20..=512).contains(&header) || width < 16 || height < 16 || flags >> 6 < 2 {
        return None;
    }
    const RATES: [f64; 12] = [
        0.0,
        24_000.0 / 1001.0,
        24.0,
        25.0,
        30_000.0 / 1001.0,
        30.0,
        50.0,
        60_000.0 / 1001.0,
        60.0,
        100.0,
        120_000.0 / 1001.0,
        120.0,
    ];
    let c = (*b.get(22)?, *b.get(23)?, *b.get(24)?);
    Some(Intra {
        codec: Codec::ProRes,
        width,
        height,
        sar: None,
        fps: RATES
            .get((rate & 15) as usize)
            .copied()
            .filter(|&f| f > 0.0),
        chroma: (flags >> 6) as u32,
        bit_depth: None,
        interlaced: (flags >> 2) & 3 != 0,
        first_field: true,
        colour: (c.0 > 0 && c.1 > 0 && c.2 > 0 && c.0 != 2).then_some(c),
    })
}

fn dv(b: &[u8]) -> Option<Intra> {
    // The header block of sequence 0, the subcode block after it, and the video source pack.
    let h = b.get(..8)?;
    if h[0] != 0x1f || h[1] & 0xf7 != 0x07 || h[2] != 0 || h[3] & 0x7f != 0x3f {
        return None;
    }
    if b.get(80)? >> 5 != 1 || b.get(240)? >> 5 != 2 {
        return None;
    }
    let ntsc = h[3] & 0x80 == 0;
    let kind = b.get(451)? & 0x1f;
    let k411 = ntsc || h[4] & 7 != 0;
    let seq = if ntsc { 120_000 } else { 144_000 };
    let (size, width, height, sar, fps_doubled) = match kind {
        0 => (seq, 720, if ntsc { 480 } else { 576 }, None, false),
        4 => (seq * 2, 720, if ntsc { 480 } else { 576 }, None, false),
        0x14 if ntsc => (seq * 4, 1280, 1080, Some((3, 2)), false),
        0x14 => (seq * 4, 1440, 1080, Some((4, 3)), false),
        0x18 => (seq * 2, 960, 720, Some((4, 3)), true),
        _ => return None,
    };
    let fps = if ntsc { 30_000.0 / 1001.0 } else { 25.0 };
    Some(Intra {
        codec: Codec::Dv { size, ntsc, k411 },
        width,
        height,
        sar,
        fps: Some(if fps_doubled { fps * 2.0 } else { fps }),
        chroma: match (kind, k411) {
            (0, true) => 4,
            (0, false) => 1,
            _ => 2,
        },
        bit_depth: Some(8),
        interlaced: kind != 0x18,
        first_field: true,
        colour: None,
    })
}

impl Intra {
    /// Reads the header of the picture that starts at `b[0]`.
    pub fn read(b: &[u8]) -> Option<Intra> {
        dnx(b).or_else(|| prores(b)).or_else(|| dv(b))
    }

    /// The size the picture gives itself.
    pub fn stated_len(&self, b: &[u8]) -> Option<usize> {
        match self.codec {
            Codec::ProRes => u32_at(b, 0).map(|n| n as usize).filter(|&n| n > 28),
            Codec::Dv { size, .. } => Some(size as usize),
            Codec::Dnx { .. } => None,
        }
    }

    /// DV: every block of 80 bytes says what it holds and its number. False when some do not
    /// stand where they belong. True for the other formats, which have no such marks.
    pub fn in_order(&self, b: &[u8]) -> bool {
        let Codec::Dv { size, .. } = self.codec else {
            return true;
        };
        b.len() >= size as usize
            && b[..size as usize]
                .chunks_exact(80)
                .enumerate()
                .all(|(i, d)| {
                    // A sequence: one header, two subcode and three auxiliary blocks, then nine
                    // times one sound and fifteen picture blocks.
                    let n = i % 150;
                    let kind = match n {
                        0 => 0,
                        1 | 2 => 1,
                        3..=5 => 2,
                        _ if (n - 6) % 16 == 0 => 3,
                        _ => 4,
                    };
                    d[0] >> 5 == kind
                })
    }

    /// Whether all pictures of a stream have the same size.
    pub fn fixed_size(&self) -> bool {
        !matches!(self.codec, Codec::ProRes)
    }

    pub fn info(&self) -> VideoInfo {
        VideoInfo {
            width: self.width,
            height: self.height,
            sar: self.sar,
            fps: self.fps,
            chroma: self.chroma,
            bit_depth: self.bit_depth.unwrap_or(0),
            interlaced: self.interlaced,
            ..VideoInfo::default()
        }
    }

    pub fn facts(&self) -> VideoFacts {
        VideoFacts {
            codec: match self.codec {
                Codec::Dnx { id } if id >= 1270 => "DNxHR",
                Codec::Dnx { .. } => "DNxHD",
                Codec::ProRes => "Apple ProRes",
                Codec::Dv { .. } => "DV",
            }
            .into(),
            width: self.width,
            height: self.height,
            fps: self.fps,
            chroma: Some(if self.chroma == 4 {
                "4:1:1".into()
            } else {
                crate::diagnose::probe::chroma_text(self.chroma)
            }),
            bit_depth: self.bit_depth,
            ..VideoFacts::default()
        }
    }

    /// The sample entry type. `coding`: the label the metadata has for the picture.
    fn kind(&self, coding: Option<[u8; 16]>) -> FourCC {
        FourCC::new(match self.codec {
            Codec::Dnx { id } if id >= 1270 => b"AVdh",
            Codec::Dnx { .. } => b"AVdn",
            Codec::ProRes => match prores_label(coding) {
                Some(1) => b"apco",
                Some(2) => b"apcs",
                Some(3) => b"apcn",
                Some(4) => b"apch",
                Some(5) => b"ap4h",
                Some(6) => b"ap4x",
                _ if self.chroma == 3 => b"ap4h",
                _ => b"apch",
            },
            Codec::Dv { size, ntsc, k411 } => match (self.height, size, ntsc) {
                (1080, _, true) => b"dvh6",
                (1080, _, false) => b"dvh5",
                (720, _, true) => b"dvhp",
                (720, _, false) => b"dvhq",
                (_, 240_000.., true) => b"dv5n",
                (_, 240_000.., false) => b"dv5p",
                (_, _, true) => b"dvc ",
                _ if k411 => b"dvpp",
                _ => b"dvcp",
            },
        })
    }

    pub fn track(&self, coding: Option<[u8; 16]>) -> PictureTrack {
        let mut boxes = Vec::new();
        if let Codec::Dnx { id } = self.codec {
            // What Avid's QuickTime component looks for.
            let tagged = |name: &[u8; 4], tag: &[u8; 4], n: &[u32]| {
                let mut p = tag.to_vec();
                if tag != b"0001" {
                    p.extend_from_slice(b"0001");
                }
                n.iter().for_each(|&x| p.put_u32(x));
                Atom::leaf(name, p)
            };
            boxes.push(tagged(b"ACLR", b"ACLR", &[1, 0]));
            if id >= 1270 {
                boxes.push(tagged(b"ADHR", b"0001", &[id, 0, 1, 0, 0]));
            } else {
                boxes.push(tagged(b"APRG", b"APRG", &[1, 0]));
                let mut n = [0u32; 26];
                n[..3].copy_from_slice(&[id, self.width, self.height]);
                n[3] = 1;
                n[5] = if self.height == 1080 { 5 } else { 0 };
                if self.interlaced {
                    n[2] = self.height / 2;
                    n[3] = 2;
                    n[5] = 4;
                }
                boxes.push(tagged(b"ARES", b"ARES", &n));
            }
        }
        if let Some((p, t, m)) = self.colour {
            let mut b = b"nclc".to_vec();
            for x in [p, t, m] {
                b.put_u16(x as u16);
            }
            boxes.push(Atom::leaf(b"colr", b));
        }
        let shown = match self.sar {
            Some((h, v)) => self.width * h / v,
            None => self.width,
        };
        PictureTrack {
            entry: entries::picture(self.kind(coding), self.width, self.height, &boxes, self.sar),
            width: shown,
            height: self.height,
            fps: self.fps,
        }
    }

    /// What had to be guessed about the picture.
    pub fn note(&self, coding: Option<[u8; 16]>) -> Option<String> {
        (self.codec == Codec::ProRes && prores_label(coding).is_none()).then(|| {
            format!(
                "The file no longer says which kind of ProRes it is. It is marked as {}; this is \
                 a guess and does not change the picture.",
                if self.chroma == 3 {
                    "ProRes 4444"
                } else {
                    "ProRes 422 HQ"
                }
            )
        })
    }
}

/// The ProRes kind in a coding label (SMPTE RDD 44): 1 Proxy to 6 4444 XQ.
fn prores_label(coding: Option<[u8; 16]>) -> Option<u8> {
    let c = coding?;
    (c[8..14] == [4, 1, 2, 2, 3, 6] && (1..=6).contains(&c[14])).then_some(c[14])
}

/// Where in `b` a picture starts, at `from` or later.
pub fn find(b: &[u8], from: usize) -> Option<usize> {
    let marks: [(&[u8], usize); 3] = [
        (&[0, 0, 2, 0x80], 0),
        (b"icpf", 4),
        (&[0x1f, 0x07, 0x00], 0),
    ];
    let mut best: Option<usize> = None;
    for (mark, back) in marks {
        let mut i = from + back;
        while let Some(k) = b.get(i..).and_then(|b| memmem::find(b, mark)) {
            let at = i + k - back;
            i += k + 1;
            if best.is_some_and(|x| at >= x) {
                break;
            }
            if Intra::read(&b[at..]).is_some_and(|i| i.first_field) {
                best = Some(at);
                break;
            }
        }
    }
    best
}

/// The next place in `from..to` where a picture starts.
pub fn search(src: &(dyn ReadAt + Sync), from: u64, to: u64) -> io::Result<Option<u64>> {
    const READ: usize = 4 << 20;
    let mut at = from;
    while at < to {
        let mut b = vec![0; READ.min((to - at) as usize)];
        src.read_exact_at(&mut b, at)?;
        if let Some(i) = find(&b, 0) {
            return Ok(Some(at + i as u64));
        }
        if b.len() < READ {
            break;
        }
        at += (READ - HEAD) as u64;
    }
    Ok(None)
}

/// Whether a block of zero bytes stands inside a picture. Pictures of a fixed size are filled
/// up with zeros, but only at their end, before a short end mark.
pub fn hollow(v: &[u8]) -> bool {
    const RUN: usize = 4096;
    let mut from = 0;
    while let Some(i) = v.get(from..).and_then(|b| memmem::find(b, &[0; RUN])) {
        let at = from + i;
        let end = at + v[at..].iter().take_while(|&&b| b == 0).count();
        if end + 16 < v.len() {
            return true;
        }
        from = end;
    }
    false
}
