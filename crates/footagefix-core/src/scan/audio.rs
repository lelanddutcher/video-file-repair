//! Audio codecs other than AAC and PCM: Dolby AC-3 and E-AC-3, and Opus.
//!
//! - **AC-3** (`ac-3`, ATSC A/52): every frame starts with the sync word `0B 77`; its size
//!   follows from a table (sample rate code and frame size code), and a CRC covers the whole
//!   frame. One MP4 sample is one frame (1536 audio samples).
//! - **E-AC-3** (`ec-3`, A/52 Annex E): the same sync word, an 11-bit frame size and the same
//!   CRC. One MP4 sample holds the frames of 1536 audio samples: one to six independent
//!   frames of substream 0 (1, 2, 3 or 6 blocks of 256 samples each) and any dependent
//!   substreams that go with them.
//! - **Opus** (`Opus`, RFC 6716 and the Opus-in-ISOBMFF mapping): a packet starts with a TOC
//!   byte (mode and frame size, stereo flag, frame count code) and carries no length. Its end
//!   cannot be found from its bytes; only constant-size packets can be split.

/// AC-3 frame sizes in 16-bit words by frame size code, for 48, 44.1 and 32 kHz (A/52
/// table 5.18).
const AC3_WORDS: [[u16; 38]; 3] = [
    [
        64, 64, 80, 80, 96, 96, 112, 112, 128, 128, 160, 160, 192, 192, 224, 224, 256, 256, 320,
        320, 384, 384, 448, 448, 512, 512, 640, 640, 768, 768, 896, 896, 1024, 1024, 1152, 1152,
        1280, 1280,
    ],
    [
        69, 70, 87, 88, 104, 105, 121, 122, 139, 140, 174, 175, 208, 209, 243, 244, 278, 279, 348,
        349, 417, 418, 487, 488, 557, 558, 696, 697, 835, 836, 975, 976, 1114, 1115, 1253, 1254,
        1393, 1394,
    ],
    [
        96, 96, 120, 120, 144, 144, 168, 168, 192, 192, 240, 240, 288, 288, 336, 336, 384, 384,
        480, 480, 576, 576, 672, 672, 768, 768, 960, 960, 1152, 1152, 1344, 1344, 1536, 1536, 1728,
        1728, 1920, 1920,
    ],
];

/// Largest AC-3 or E-AC-3 frame in bytes.
pub const AC3_MAX_FRAME: usize = 4096;

/// Settings from the sample entry (`dac3`/`dec3`) that every frame must repeat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ac3Config {
    pub eac3: bool,
    pub fscod: Option<u8>,
    pub acmod: Option<u8>,
}

impl Ac3Config {
    /// From an `ac-3` sample entry's `dac3` payload or an `ec-3` entry's `dec3` payload.
    pub fn from_box(eac3: bool, payload: Option<&[u8]>) -> Self {
        let mut c = Ac3Config {
            eac3,
            ..Default::default()
        };
        let Some(p) = payload else { return c };
        if !eac3 && p.len() >= 3 {
            c.fscod = Some(p[0] >> 6);
            c.acmod = Some((p[1] >> 3) & 7);
        } else if eac3 && p.len() >= 5 {
            // data_rate (13), num_ind_sub (3), then substream 0: fscod (2), bsid (5),
            // reserved (1), asvc (1), bsmod (3), acmod (3).
            c.fscod = Some(p[2] >> 6);
            c.acmod = Some((p[3] >> 1) & 7);
        }
        c
    }
}

/// One AC-3 or E-AC-3 syncframe header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ac3Frame {
    pub size: usize,
    /// E-AC-3 stream type 1 (a dependent substream that goes with the independent frame
    /// before it).
    pub dependent: bool,
    pub substream: u8,
    /// Audio blocks of 256 samples (always 6 for AC-3).
    pub blocks: u8,
}

/// Reads the syncframe header at the start of `b` (at least 7 bytes).
pub fn ac3_header(b: &[u8], cfg: &Ac3Config) -> Option<Ac3Frame> {
    if b.len() < 7 || b[0] != 0x0b || b[1] != 0x77 {
        return None;
    }
    let bsid = b[5] >> 3;
    if !cfg.eac3 {
        if bsid > 8 {
            return None;
        }
        let fscod = b[4] >> 6;
        let code = (b[4] & 0x3f) as usize;
        if fscod == 3 || code >= 38 || cfg.fscod.is_some_and(|f| f != fscod) {
            return None;
        }
        if cfg.acmod.is_some_and(|a| a != b[6] >> 5) {
            return None;
        }
        return Some(Ac3Frame {
            size: AC3_WORDS[fscod as usize][code] as usize * 2,
            dependent: false,
            substream: 0,
            blocks: 6,
        });
    }
    if !(11..=16).contains(&bsid) {
        return None;
    }
    let strmtyp = b[2] >> 6;
    if strmtyp == 3 {
        return None;
    }
    let substream = (b[2] >> 3) & 7;
    let size = ((((b[2] & 7) as usize) << 8) | b[3] as usize) * 2 + 2;
    let fscod = b[4] >> 6;
    let blocks = if fscod == 3 {
        if (b[4] >> 4) & 3 == 3 {
            return None;
        }
        6
    } else {
        [1, 2, 3, 6][((b[4] >> 4) & 3) as usize]
    };
    let independent0 = strmtyp != 1 && substream == 0;
    if independent0 {
        if cfg.fscod.is_some_and(|f| f != fscod) {
            return None;
        }
        if cfg.acmod.is_some_and(|a| a != (b[4] >> 1) & 7) {
            return None;
        }
    }
    if size < 8 {
        return None;
    }
    Some(Ac3Frame {
        size,
        dependent: strmtyp == 1,
        substream,
        blocks,
    })
}

/// CRC-16 with the polynomial x^16 + x^15 + x^2 + 1, most significant bit first.
fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// True when the frame's CRC checks: the CRC over everything after the sync word is zero.
pub fn ac3_crc_ok(frame: &[u8]) -> bool {
    frame.len() > 4 && crc16(&frame[2..]) == 0
}

/// Opus settings from the sample entry's `dOps` box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpusConfig {
    pub channels: u8,
}

impl OpusConfig {
    pub fn from_dops(payload: Option<&[u8]>) -> Self {
        OpusConfig {
            channels: payload.and_then(|p| p.get(1)).copied().unwrap_or(0),
        }
    }
}

/// Frame duration in units of 2.5 ms of an Opus TOC configuration (RFC 6716 section 3.1).
fn opus_frame_units(config: u8) -> u32 {
    match config {
        0..=11 => [4, 8, 16, 24][(config % 4) as usize],
        12..=15 => [4, 8][(config % 2) as usize],
        _ => [1, 2, 4, 8][(config % 4) as usize],
    }
}

/// True when `b` can start an Opus packet of the stream: a legal TOC byte (with the stereo
/// flag clear for mono) and, for frame count code 3, a legal frame count. `leads`: TOC bytes
/// the reference's packets start with (empty = any).
pub fn opus_start(b: &[u8], cfg: &OpusConfig, leads: &[u8]) -> bool {
    let Some(&toc) = b.first() else { return false };
    if !leads.is_empty() && !leads.contains(&toc) {
        return false;
    }
    if cfg.channels == 1 && toc & 4 != 0 {
        return false;
    }
    if toc & 3 == 3 {
        let Some(&c) = b.get(1) else { return false };
        let m = (c & 0x3f) as u32;
        // At most 120 ms of audio in one packet.
        if m == 0 || m * opus_frame_units(toc >> 3) > 48 {
            return false;
        }
    }
    true
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// An AC-3 frame (48 kHz, frame size code `code`, stereo) with a valid CRC.
    pub fn ac3_frame(code: u8, fill: u8) -> Vec<u8> {
        let size = AC3_WORDS[0][code as usize] as usize * 2;
        let mut f: Vec<u8> = (0..size)
            .map(|i| fill.wrapping_add((i as u8).wrapping_mul(7)))
            .collect();
        f[0] = 0x0b;
        f[1] = 0x77;
        f[4] = code; // fscod 0
        f[5] = 8 << 3; // bsid 8
        f[6] = 2 << 5; // acmod 2 (stereo)
        seal(&mut f);
        f
    }

    /// An E-AC-3 frame of `size` bytes: stream type `strmtyp`, substream `sub`, `blocks`.
    pub fn eac3_frame(size: usize, strmtyp: u8, sub: u8, blocks: u8, fill: u8) -> Vec<u8> {
        let mut f: Vec<u8> = (0..size)
            .map(|i| fill.wrapping_add((i as u8).wrapping_mul(13)))
            .collect();
        let frmsiz = size / 2 - 1;
        f[0] = 0x0b;
        f[1] = 0x77;
        f[2] = (strmtyp << 6) | (sub << 3) | (frmsiz >> 8) as u8;
        f[3] = frmsiz as u8;
        let numblk = [1, 2, 3, 6].iter().position(|&b| b == blocks).unwrap() as u8;
        f[4] = (numblk << 4) | (2 << 1); // fscod 0, acmod 2
        f[5] = 16 << 3; // bsid 16
        seal(&mut f);
        f
    }

    /// Sets the last two bytes so that the CRC over the frame after the sync word is zero:
    /// with no initial or final XOR, appending the CRC of the bytes before gives zero.
    fn seal(f: &mut [u8]) {
        let n = f.len();
        let c = crc16(&f[2..n - 2]);
        f[n - 2] = (c >> 8) as u8;
        f[n - 1] = c as u8;
    }

    #[test]
    fn ac3_and_eac3_headers() {
        let cfg = Ac3Config::default();
        let f = ac3_frame(16, 3);
        let h = ac3_header(&f, &cfg).unwrap();
        assert_eq!(h.size, 512);
        assert!(ac3_crc_ok(&f));
        let mut bad = f.clone();
        bad[100] ^= 1;
        assert!(!ac3_crc_ok(&bad));
        let e = Ac3Config {
            eac3: true,
            ..Default::default()
        };
        let g = eac3_frame(384, 0, 0, 3, 9);
        let h = ac3_header(&g, &e).unwrap();
        assert_eq!((h.size, h.blocks, h.dependent), (384, 3, false));
        assert!(ac3_crc_ok(&g));
        // An AC-3 frame is not an E-AC-3 frame and the other way round.
        assert!(ac3_header(&f, &e).is_none());
        assert!(ac3_header(&g, &cfg).is_none());
        // A sample entry with another sample rate rejects the frame.
        let other = Ac3Config {
            fscod: Some(1),
            ..Default::default()
        };
        assert!(ac3_header(&f, &other).is_none());
    }

    #[test]
    fn opus_toc() {
        let stereo = OpusConfig { channels: 2 };
        let mono = OpusConfig { channels: 1 };
        assert!(opus_start(&[0xfc], &stereo, &[]));
        assert!(!opus_start(&[0xfc], &mono, &[]));
        assert!(opus_start(&[0xf8], &mono, &[]));
        assert!(!opus_start(&[0xfc], &stereo, &[0xf8]));
        // Code 3: 6 frames of 20 ms is 120 ms (allowed), 7 is not.
        assert!(opus_start(&[0xff, 6], &stereo, &[]));
        assert!(!opus_start(&[0xff, 7], &stereo, &[]));
    }
}
