//! Cutting a sound elementary stream into frames, and making silence.
//!
//! AAC (with ADTS headers), AC-3, E-AC-3 and MPEG audio carry a sync word and a length in every
//! frame. [`Splitter`] follows that chain. After missing or damaged bytes it searches for the
//! next frame whose successor is also a frame of the same stream, so a chance sync word is not
//! taken for one.
//!
//! Lost sound is replaced by silence, so that what follows stays in step with the picture.
//! [`Format::silence`] makes one silent frame of the same format.

use std::collections::VecDeque;

use crate::scan::audio::{Ac3Config, ac3_crc_ok, ac3_header};

/// Sound codecs a [`Splitter`] cuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    Aac,
    Ac3,
    Eac3,
    /// MPEG audio layer I, II or III.
    Mpeg(u8),
}

/// What a stream's frames have in common.
#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub codec: Codec,
    pub rate: u32,
    pub channels: u16,
    /// Sound samples (per channel) in one frame.
    pub samples: u32,
    /// The decoder configuration the sample entry needs: AAC's AudioSpecificConfig, the
    /// `dac3` or `dec3` payload, or the MPEG audio header.
    pub config: Vec<u8>,
    /// Bytes of the first frame (a constant-rate stream's bit rate follows from it).
    pub frame_bytes: u32,
}

impl Format {
    /// Bits per second at the first frame's size.
    pub fn bitrate(&self) -> u32 {
        (self.frame_bytes as u64 * 8 * self.rate as u64 / self.samples.max(1) as u64) as u32
    }

    /// One silent frame, when FootageFix can make one for this format.
    pub fn silence(&self) -> Option<Vec<u8>> {
        match self.codec {
            Codec::Aac => {
                crate::pipeline::audiofit::silent_aac(self.channels as u32).map(<[u8]>::to_vec)
            }
            Codec::Ac3 => silent_ac3(&self.config, self.frame_bytes as usize),
            Codec::Mpeg(layer @ (2 | 3)) => silent_mpeg(&self.config, layer),
            _ => None,
        }
    }
}

/// One sound frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub data: Vec<u8>,
    /// Time in the source's ticks, when the stream stamps this frame.
    pub pts: Option<i64>,
    /// Bytes are missing before it.
    pub after_gap: bool,
    pub source: u64,
}

#[derive(Clone, Debug)]
struct Header {
    /// Whole frame, header included.
    size: usize,
    /// Bytes at its start that an MP4 sample leaves out (the ADTS header).
    skip: usize,
    format: Format,
}

const AAC_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

fn adts(b: &[u8]) -> Option<Header> {
    if b.len() < 7 || b[0] != 0xff || b[1] & 0xf6 != 0xf0 {
        return None;
    }
    let object = (b[2] >> 6) + 1;
    let index = (b[2] >> 2) & 15;
    let rate = *AAC_RATES.get(index as usize)?;
    let channels = ((b[2] & 1) << 2) | (b[3] >> 6);
    let size = ((b[3] as usize & 3) << 11) | (b[4] as usize) << 3 | (b[5] as usize) >> 5;
    let skip = if b[1] & 1 == 1 { 7 } else { 9 };
    // More than one block per frame cannot become one MP4 sample.
    if size <= skip || channels == 0 || b[6] & 3 != 0 {
        return None;
    }
    let asc = (object as u16) << 11 | (index as u16) << 7 | (channels as u16) << 3;
    Some(Header {
        size,
        skip,
        format: Format {
            codec: Codec::Aac,
            rate,
            channels: if channels == 7 { 8 } else { channels as u16 },
            samples: 1024,
            config: asc.to_be_bytes().to_vec(),
            frame_bytes: (size - skip) as u32,
        },
    })
}

const DOLBY_RATES: [u32; 3] = [48_000, 44_100, 32_000];
/// Full-range channels of an `acmod` (A/52 table 5.8).
const ACMOD_CHANNELS: [u16; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

fn ac3(b: &[u8]) -> Option<Header> {
    let f = ac3_header(b, &Ac3Config::default())?;
    let fscod = b[4] >> 6;
    let code = b[4] & 0x3f;
    let bsid = b[5] >> 3;
    let bsmod = b[5] & 7;
    let acmod = b[6] >> 5;
    // The low-frequency flag follows the mix levels that this mode has.
    let mut bit = 3;
    if acmod & 1 != 0 && acmod != 1 {
        bit += 2;
    }
    if acmod & 4 != 0 {
        bit += 2;
    }
    if acmod == 2 {
        bit += 2;
    }
    let two = u16::from_be_bytes([b[6], *b.get(7)?]);
    let lfe = ((two >> (15 - bit)) & 1) as u8;
    // dac3 (ETSI TS 102 366 F.4): fscod 2, bsid 5, bsmod 3, acmod 3, lfeon 1, bit_rate_code 5,
    // reserved 5.
    let v = (fscod as u32) << 22
        | (bsid as u32) << 17
        | (bsmod as u32) << 14
        | (acmod as u32) << 11
        | (lfe as u32) << 10
        | ((code >> 1) as u32) << 5;
    Some(Header {
        size: f.size,
        skip: 0,
        format: Format {
            codec: Codec::Ac3,
            rate: *DOLBY_RATES.get(fscod as usize)?,
            channels: ACMOD_CHANNELS[acmod as usize] + lfe as u16,
            samples: 1536,
            config: v.to_be_bytes()[1..].to_vec(),
            frame_bytes: f.size as u32,
        },
    })
}

fn eac3(b: &[u8]) -> Option<Header> {
    let cfg = Ac3Config {
        eac3: true,
        ..Default::default()
    };
    let f = ac3_header(b, &cfg)?;
    // Only the common shape: one independent stream with six blocks in each frame.
    if f.dependent || f.substream != 0 || f.blocks != 6 {
        return None;
    }
    let fscod = b[4] >> 6;
    let acmod = (b[4] >> 1) & 7;
    let lfe = b[4] & 1;
    let bsid = b[5] >> 3;
    let rate = *DOLBY_RATES.get(fscod as usize)?;
    let kbps = f.size as u32 * 8 * rate / 1536 / 1000;
    // dec3 (F.6): data_rate 13, num_ind_sub 3, then fscod 2, bsid 5, reserved 1, asvc 1,
    // bsmod 3, acmod 3, lfeon 1, reserved 3, num_dep_sub 4, reserved 1.
    let v: u64 = (kbps as u64 & 0x1fff) << 27
        | (fscod as u64) << 22
        | (bsid as u64) << 17
        | (acmod as u64) << 9
        | (lfe as u64) << 8;
    Some(Header {
        size: f.size,
        skip: 0,
        format: Format {
            codec: Codec::Eac3,
            rate,
            channels: ACMOD_CHANNELS[acmod as usize] + lfe as u16,
            samples: 1536,
            config: v.to_be_bytes()[3..].to_vec(),
            frame_bytes: f.size as u32,
        },
    })
}

fn mpeg(b: &[u8]) -> Option<Header> {
    if b.len() < 4 || b[0] != 0xff || b[1] & 0xe0 != 0xe0 {
        return None;
    }
    let version = (b[1] >> 3) & 3; // 0: 2.5, 2: MPEG-2, 3: MPEG-1
    let layer = 4 - ((b[1] >> 1) & 3);
    if version == 1 || layer == 4 {
        return None;
    }
    const V1L1: [u32; 15] = [
        0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ];
    const V1L2: [u32; 15] = [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ];
    const V1L3: [u32; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const V2L1: [u32; 15] = [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ];
    const V2L23: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let table = match (version, layer) {
        (3, 1) => &V1L1,
        (3, 2) => &V1L2,
        (3, _) => &V1L3,
        (_, 1) => &V2L1,
        _ => &V2L23,
    };
    let kbps = *table.get((b[2] >> 4) as usize).filter(|&&k| k > 0)?;
    let base = *[44_100u32, 48_000, 32_000].get(((b[2] >> 2) & 3) as usize)?;
    let rate = match version {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let pad = ((b[2] >> 1) & 1) as u32;
    let (samples, size) = match layer {
        1 => (384, (12_000 * kbps / rate + pad) * 4),
        2 => (1152, 144_000 * kbps / rate + pad),
        _ if version == 3 => (1152, 144_000 * kbps / rate + pad),
        _ => (576, 72_000 * kbps / rate + pad),
    };
    Some(Header {
        size: size as usize,
        skip: 0,
        format: Format {
            codec: Codec::Mpeg(layer),
            rate,
            channels: if b[3] >> 6 == 3 { 1 } else { 2 },
            samples,
            config: b[..4].to_vec(),
            frame_bytes: size,
        },
    })
}

fn header(codec: Codec, b: &[u8]) -> Option<Header> {
    match codec {
        Codec::Aac => adts(b),
        Codec::Ac3 => ac3(b),
        Codec::Eac3 => eac3(b),
        Codec::Mpeg(l) => mpeg(b).filter(|h| l == 0 || h.format.codec == Codec::Mpeg(l)),
    }
}

/// Longest header [`header`] looks at.
const HEADER: usize = 8;

/// Reads the format of the frames in `es`: two frames in a row must agree.
pub fn guess(es: &[u8]) -> Option<Format> {
    for codec in [Codec::Ac3, Codec::Eac3, Codec::Aac, Codec::Mpeg(0)] {
        for at in 0..es.len().min(8192) {
            let Some(a) = header(codec, &es[at..]) else {
                continue;
            };
            let Some(b) = es.get(at + a.size..).and_then(|b| header(codec, b)) else {
                continue;
            };
            let third = es.get(at + a.size + b.size..).unwrap_or_default();
            let more = third.len() < HEADER || header(codec, third).is_some();
            if more && same(&a.format, &b.format) {
                return Some(a.format);
            }
        }
    }
    None
}

/// Reads the header of the frame at the start of `b`: its size and format.
pub fn frame(codec: Codec, b: &[u8]) -> Option<(usize, Format)> {
    if b.len() < HEADER {
        return None;
    }
    header(codec, b).map(|h| (h.size, h.format))
}

/// Frames of one stream agree in everything but their size.
pub fn same(a: &Format, b: &Format) -> bool {
    a.codec == b.codec && a.rate == b.rate && a.channels == b.channels && a.samples == b.samples
}

/// Cuts one sound stream into frames.
pub struct Splitter {
    format: Format,
    buf: Vec<u8>,
    base: u64,
    /// `(stream position, pts, source)`.
    marks: VecDeque<(u64, Option<i64>, u64)>,
    gaps: VecDeque<u64>,
    /// Following the chain of frames (else searching).
    locked: bool,
    after_gap: bool,
    done: VecDeque<Frame>,
    /// Bytes that belong to no frame.
    pub skipped: u64,
}

impl Splitter {
    pub fn new(format: Format) -> Self {
        Splitter {
            format,
            buf: Vec::new(),
            base: 0,
            marks: VecDeque::new(),
            gaps: VecDeque::new(),
            locked: false,
            after_gap: false,
            done: VecDeque::new(),
            skipped: 0,
        }
    }

    pub fn format(&self) -> &Format {
        &self.format
    }

    pub fn next_frame(&mut self) -> Option<Frame> {
        self.done.pop_front()
    }

    /// The time of the first frame that starts in the bytes pushed next.
    pub fn stamp(&mut self, pts: Option<i64>, source: u64) {
        self.marks
            .push_back((self.base + self.buf.len() as u64, pts, source));
    }

    pub fn gap(&mut self) {
        self.gaps.push_back(self.base + self.buf.len() as u64);
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        self.walk(false);
    }

    pub fn flush(&mut self) {
        self.walk(true);
        self.skipped += self.buf.len() as u64;
        self.base += self.buf.len() as u64;
        self.buf.clear();
        self.marks.clear();
        self.gaps.clear();
    }

    fn walk(&mut self, end: bool) {
        let mut at = 0usize;
        loop {
            let rest = &self.buf[at..];
            if rest.len() < HEADER {
                break;
            }
            let h = header(self.format.codec, rest).filter(|h| same(&h.format, &self.format));
            let Some(h) = h else {
                self.locked = false;
                self.after_gap = true;
                self.skipped += 1;
                at += 1;
                continue;
            };
            if rest.len() < h.size {
                if end {
                    // The last frame is cut off.
                    break;
                }
                // A gap inside means the rest of this frame never comes.
                let from = self.base + at as u64;
                if self.gaps.iter().any(|&g| g > from) {
                    self.after_gap = true;
                    self.locked = false;
                    self.skipped += 1;
                    at += 1;
                    continue;
                }
                break;
            }
            // The frame after it must look like one too, except at the very end.
            let next = &rest[h.size..];
            if next.len() < HEADER && !end {
                break;
            }
            let chained = next.len() < HEADER
                || header(self.format.codec, next).is_some_and(|n| same(&n.format, &self.format));
            let from = self.base + at as u64;
            let to = from + h.size as u64;
            let torn = self.gaps.iter().any(|&g| g > from && g < to);
            let sound = match self.format.codec {
                Codec::Ac3 | Codec::Eac3 => ac3_crc_ok(&rest[..h.size]),
                _ => self.locked || chained,
            };
            if torn || !sound {
                self.locked = false;
                self.after_gap = true;
                self.skipped += 1;
                at += 1;
                continue;
            }
            if self.gaps.front().is_some_and(|&g| g <= from) {
                self.after_gap = true;
            }
            while self.gaps.front().is_some_and(|&g| g <= from) {
                self.gaps.pop_front();
            }
            // The stamp goes to the first frame that starts at or after it. Frames that start
            // before it but end after it are not it.
            let mut stamp = None;
            while let Some(&(m, pts, source)) = self.marks.front() {
                if m > from {
                    break;
                }
                stamp = Some((pts, source));
                self.marks.pop_front();
            }
            self.done.push_back(Frame {
                data: rest[h.skip..h.size].to_vec(),
                pts: stamp.and_then(|s| s.0),
                source: stamp.map_or(0, |s| s.1),
                after_gap: std::mem::take(&mut self.after_gap),
            });
            self.locked = chained;
            at += h.size;
        }
        self.buf.drain(..at);
        self.base += at as u64;
    }
}

// ---------------------------------------------------------------------------------------------
// Silence
// ---------------------------------------------------------------------------------------------

/// An MPEG audio frame that plays silence: the header, and zeros. Zero bits give no subband
/// (layer II) and no spectral line (layer III) any data.
fn silent_mpeg(head: &[u8], layer: u8) -> Option<Vec<u8>> {
    let mut h: [u8; 4] = head.get(..4)?.try_into().ok()?;
    h[1] |= 1; // no checksum
    h[2] &= !2; // no padding byte
    let size = mpeg(&h)
        .filter(|m| m.format.codec == Codec::Mpeg(layer))?
        .size;
    let mut f = vec![0; size];
    f[..4].copy_from_slice(&h);
    Some(f)
}

/// Writes bits, most significant first.
struct Bits {
    out: Vec<u8>,
    bit: usize,
}

impl Bits {
    fn put(&mut self, n: u32, v: u32) {
        for i in (0..n).rev() {
            if (v >> i) & 1 == 1 {
                self.out[self.bit / 8] |= 0x80 >> (self.bit % 8);
            }
            self.bit += 1;
        }
    }
}

/// An AC-3 frame that plays silence (A/52 section 5): every exponent at its smallest
/// amplitude and a signal-to-noise offset of 0, which gives no coefficient any bits.
/// `dac3` is the stream's configuration and `size` its frame size in bytes.
fn silent_ac3(dac3: &[u8], size: usize) -> Option<Vec<u8>> {
    let v = u32::from_be_bytes([0, *dac3.first()?, *dac3.get(1)?, *dac3.get(2)?]);
    let (fscod, acmod, lfe) = (v >> 22, (v >> 11) & 7, (v >> 10) & 1);
    let code = ((v >> 5) & 31) << 1;
    let channels = ACMOD_CHANNELS[acmod as usize] as u32;
    if size < 128 {
        return None;
    }
    let mut b = Bits {
        out: vec![0; size],
        bit: 0,
    };
    b.put(16, 0x0b77);
    b.put(16, 0); // crc1, below
    b.put(2, fscod);
    b.put(6, code);
    b.put(5, 8); // bsid
    b.put(3, 0); // bsmod
    b.put(3, acmod);
    if acmod & 1 != 0 && acmod != 1 {
        b.put(2, 0);
    }
    if acmod & 4 != 0 {
        b.put(2, 0);
    }
    if acmod == 2 {
        b.put(2, 0);
    }
    b.put(1, lfe);
    for _ in 0..if acmod == 0 { 2 } else { 1 } {
        b.put(5, 31); // dialnorm
        b.put(3, 0); // no compression gain, language or room information
    }
    b.put(5, 0); // copyright, original, time codes, extra information
    for block in 0..6 {
        let first = block == 0;
        b.put(channels, 0); // long transforms
        b.put(channels, 0); // no dither: it would be audible noise
        b.put(if acmod == 0 { 2 } else { 1 }, 0); // no dynamic range words
        b.put(1, first as u32);
        if first {
            b.put(1, 0); // no coupling
        }
        if acmod == 2 {
            b.put(1, first as u32);
            if first {
                b.put(4, 0);
            }
        }
        for _ in 0..channels {
            b.put(2, if first { 3 } else { 0 }); // D45, then reuse
        }
        if lfe == 1 {
            b.put(1, first as u32);
        }
        if first {
            for _ in 0..channels {
                b.put(6, 0); // bandwidth code 0: 73 coefficients
            }
            for _ in 0..channels {
                b.put(4, 15);
                for _ in 0..6 {
                    b.put(7, 62); // three steps of 0
                }
                b.put(2, 0);
            }
            if lfe == 1 {
                b.put(4, 15);
                b.put(7, 62);
                b.put(7, 62);
            }
        }
        b.put(1, first as u32);
        if first {
            b.put(11, 0); // decay, gain, knee and floor codes
        }
        b.put(1, first as u32);
        if first {
            b.put(6, 0); // coarse offset 0
            for _ in 0..channels + lfe {
                b.put(7, 0);
            }
        }
        b.put(2, 0); // no delta allocation, no skipped bytes
    }
    if b.bit > (size - 3) * 8 {
        return None;
    }
    let mut f = b.out;
    // crc1 covers the first 5/8 of the frame and stands at their start.
    let words = size / 2;
    let part = ((words >> 1) + (words >> 3)) * 2;
    let c1 = crc_before(&f[4..part]);
    f[2..4].copy_from_slice(&c1.to_be_bytes());
    let c2 = crc(&f[2..size - 2]);
    f[size - 2..].copy_from_slice(&c2.to_be_bytes());
    Some(f)
}

/// CRC-16, x^16 + x^15 + x^2 + 1.
fn crc(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |mut c, &b| {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x8005
            } else {
                c << 1
            };
        }
        c
    })
}

/// The 16 bits that, put before `data`, make the CRC of both zero: the register run
/// backwards.
fn crc_before(data: &[u8]) -> u16 {
    let mut c = 0u16;
    let mut back = |bit: u16| {
        let low = c & 1;
        let shifted = if low == 1 { c ^ 0x8005 } else { c };
        c = (shifted >> 1) | ((low ^ bit) << 15);
    };
    for &b in data.iter().rev() {
        for i in 0..8 {
            back(((b >> i) & 1) as u16);
        }
    }
    for _ in 0..16 {
        back(0);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_ac3_frame_is_a_valid_frame() {
        // 48 kHz, bit stream 8, stereo and 5.1, 384 kb/s (code 14 << 1).
        for (acmod, lfe, channels) in [(2u32, 0u32, 2), (7, 1, 6), (1, 0, 1)] {
            let v = 8 << 17 | acmod << 11 | lfe << 10 | 14 << 5;
            let cfg = v.to_be_bytes()[1..].to_vec();
            let f = silent_ac3(&cfg, 1536).unwrap();
            assert!(ac3_crc_ok(&f), "crc2");
            assert_eq!(crc(&f[2..960]), 0, "crc1 over the first 5/8");
            let h = ac3(&f).unwrap();
            assert_eq!((h.size, h.format.channels), (1536, channels));
            assert_eq!(h.format.config, cfg);
        }
    }

    fn adts_frame(n: usize, fill: u8) -> Vec<u8> {
        let size = n + 7;
        let mut f = vec![
            0xff,
            0xf1,
            0x4c, // LC, 48 kHz
            0x80 | (size >> 11) as u8,
            (size >> 3) as u8,
            ((size & 7) << 5) as u8 | 0x1f,
            0xfc,
        ];
        f.resize(size, fill);
        f
    }

    #[test]
    fn frames_are_found_again_after_damage() {
        let mut es: Vec<u8> = Vec::new();
        for i in 0..6 {
            es.extend(adts_frame(40 + i, i as u8));
        }
        let format = guess(&es).unwrap();
        assert_eq!((format.rate, format.channels), (48_000, 2));
        let mut s = Splitter::new(format);
        s.stamp(Some(5), 0);
        // Bytes 60..110 are lost: they hit the second and the third frame.
        s.push(&es[..60]);
        s.gap();
        s.push(&es[110..]);
        s.flush();
        let got: Vec<Frame> = std::iter::from_fn(|| s.next_frame()).collect();
        assert_eq!(
            got.iter().map(|f| f.data[0]).collect::<Vec<_>>(),
            [0, 3, 4, 5]
        );
        assert_eq!(got[0].pts, Some(5));
        assert!(got[1].after_gap && !got[2].after_gap);
    }

    #[test]
    fn mpeg_audio_headers_give_the_frame_size() {
        // MPEG-1 layer II, 384 kb/s, 48 kHz: 1152 bytes.
        let h = mpeg(&[0xff, 0xfd, 0xe4, 0x00]).unwrap();
        assert_eq!((h.size, h.format.samples), (1152, 1152));
        let s = silent_mpeg(&[0xff, 0xfc, 0xe4, 0x00], 2).unwrap();
        assert_eq!(s.len(), 1152);
        assert!(mpeg(&[0xff, 0xfd, 0xf4, 0x00]).is_none());
    }
}
