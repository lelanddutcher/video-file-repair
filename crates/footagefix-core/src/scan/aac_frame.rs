//! Reads one raw AAC LC frame from its first bit to its last.
//!
//! An MP4 stores AAC as bare `raw_data_block()`s and only the lost index knew their sizes.
//! [`super::aac`] recognizes a frame by its first bits and by the shape of its last byte;
//! both also occur by chance inside a frame. This module follows the whole syntax
//! (ISO/IEC 14496-3 §4.4.2: section data, scale factors, pulses, noise shaping and every
//! spectral code word), so the end of a frame is known, not guessed. It decodes nothing: it
//! only counts bits and checks the ranges a decoder would refuse.
//!
//! The code books are the standard's (Annex 4.A). They are kept as `(length, symbol)` pairs
//! in ascending code order; every book is complete, so the lengths alone give the codes. A
//! test checks that.

use std::sync::OnceLock;

use super::aac::AacConfig;

/// Why a frame could not be read to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The bytes ended first.
    Short,
    /// These bits are not a frame of this configuration.
    Invalid,
    /// A valid part of AAC that this reader does not follow (a program config element, a
    /// coupling channel). It says nothing about the bytes.
    Unsupported,
}

/// True when [`frame_len`] can read frames of this configuration: AAC LC, 1024 samples.
pub fn supported(cfg: &AacConfig) -> bool {
    cfg.object_type == 2
        && cfg.frame_length == 1024
        && (1..=7).contains(&cfg.channel_config)
        && cfg.sf_index <= 11
}

/// Length in bytes of the frame that starts at `data[0]`.
pub fn frame_len(data: &[u8], cfg: &AacConfig) -> Result<usize, Stop> {
    if !supported(cfg) {
        return Err(Stop::Unsupported);
    }
    let mut r = Bits { data, pos: 0 };
    let r = &mut r;
    let bands = Bands::of(cfg.sf_index);
    // The channel elements the configuration demands, in order.
    let mut due = match cfg.channel_config {
        1 => &[SCE][..],
        2 => &[CPE],
        3 => &[SCE, CPE],
        4 => &[SCE, CPE, SCE],
        5 => &[SCE, CPE, CPE],
        6 => &[SCE, CPE, CPE, LFE],
        _ => &[SCE, CPE, CPE, CPE, LFE],
    };
    for _ in 0..64 {
        let id = r.u(3)?;
        match id {
            SCE | CPE | LFE => {
                if due.first() != Some(&id) {
                    return Err(Stop::Invalid);
                }
                due = &due[1..];
                r.u(4)?;
                if id == CPE {
                    pair(r, bands)?;
                } else {
                    channel(r, bands, None, false)?;
                }
            }
            DSE => {
                r.u(4)?;
                let align = r.u(1)? == 1;
                let mut n = r.u(8)?;
                if n == 255 {
                    n += r.u(8)?;
                }
                if align {
                    r.pos = r.pos.next_multiple_of(8);
                }
                r.skip(n as usize * 8)?;
            }
            FIL => {
                let mut n = r.u(4)?;
                if n == 15 {
                    n = 14 + r.u(8)?;
                }
                r.skip(n as usize * 8)?;
            }
            END => {
                if !due.is_empty() {
                    return Err(Stop::Invalid);
                }
                let pad = r.pos.next_multiple_of(8) - r.pos;
                if pad > 0 && r.u(pad as u32)? != 0 {
                    return Err(Stop::Invalid);
                }
                return Ok(r.pos / 8);
            }
            _ => return Err(Stop::Unsupported),
        }
    }
    Err(Stop::Invalid)
}

const SCE: u32 = 0;
const CPE: u32 = 1;
const LFE: u32 = 3;
const DSE: u32 = 4;
const FIL: u32 = 6;
const END: u32 = 7;
const EIGHT_SHORT: u32 = 2;
const NOISE: u8 = 13;

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    /// The next `n` bits (at most 24), zeros past the end.
    fn peek(&self, n: u32) -> u32 {
        let at = self.pos / 8;
        let mut w = [0u8; 4];
        match self.data.get(at..at + 4) {
            Some(b) => w.copy_from_slice(b),
            None => {
                let b = self.data.get(at..).unwrap_or(&[]);
                w[..b.len()].copy_from_slice(b);
            }
        }
        (u32::from_be_bytes(w) << (self.pos % 8)) >> (32 - n)
    }

    fn skip(&mut self, n: usize) -> Result<(), Stop> {
        self.pos += n;
        if self.pos > self.data.len() * 8 {
            return Err(Stop::Short);
        }
        Ok(())
    }

    /// `n` bits, 1 to 24.
    fn u(&mut self, n: u32) -> Result<u32, Stop> {
        let v = self.peek(n);
        self.skip(n as usize)?;
        Ok(v)
    }
}

#[derive(Clone)]
struct Ics {
    short: bool,
    max_sfb: usize,
    /// Windows in each window group (one group of one window for long windows).
    groups: Vec<u8>,
}

fn ics_info(r: &mut Bits, bands: &Bands) -> Result<Ics, Stop> {
    if r.u(1)? != 0 {
        return Err(Stop::Invalid);
    }
    let short = r.u(2)? == EIGHT_SHORT;
    r.u(1)?;
    let (max_sfb, groups) = if short {
        let m = r.u(4)? as usize;
        let grouping = r.u(7)?;
        let mut g = vec![1u8];
        for i in (0..7).rev() {
            if grouping >> i & 1 == 1 {
                *g.last_mut().expect("one group") += 1;
            } else {
                g.push(1);
            }
        }
        (m, g)
    } else {
        let m = r.u(6)? as usize;
        // Prediction is not part of AAC LC.
        if r.u(1)? != 0 {
            return Err(Stop::Invalid);
        }
        (m, vec![1])
    };
    if max_sfb >= bands.edges(short).len() {
        return Err(Stop::Invalid);
    }
    Ok(Ics {
        short,
        max_sfb,
        groups,
    })
}

fn pair(r: &mut Bits, bands: &Bands) -> Result<(), Stop> {
    let common = if r.u(1)? == 1 {
        let ics = ics_info(r, bands)?;
        match r.u(2)? {
            1 => r.skip(ics.groups.len() * ics.max_sfb)?,
            3 => return Err(Stop::Invalid),
            _ => {}
        }
        Some(ics)
    } else {
        None
    };
    channel(r, bands, common.as_ref(), false)?;
    channel(r, bands, common.as_ref(), true)
}

/// `individual_channel_stream()`. `second` = the second channel of a pair, the only place
/// where intensity code books (14, 15) are legal.
fn channel(r: &mut Bits, bands: &Bands, common: Option<&Ics>, second: bool) -> Result<(), Stop> {
    let gain = r.u(8)? as i32;
    let own;
    let ics = match common {
        Some(i) => i,
        None => {
            own = ics_info(r, bands)?;
            &own
        }
    };
    let intensity_ok = second && common.is_some();

    // section_data(): one code book per run of bands.
    let (bits, esc) = if ics.short { (3, 7) } else { (5, 31) };
    // (group, first band, band after the last, code book)
    let mut sections: Vec<(usize, usize, usize, u8)> = Vec::new();
    for g in 0..ics.groups.len() {
        let mut k = 0;
        while k < ics.max_sfb {
            let cb = r.u(4)? as u8;
            if cb == 12 || cb >= 14 && !intensity_ok {
                return Err(Stop::Invalid);
            }
            let mut len = 0;
            loop {
                let inc = r.u(bits)?;
                len += inc as usize;
                if inc != esc {
                    break;
                }
            }
            if len == 0 || k + len > ics.max_sfb {
                return Err(Stop::Invalid);
            }
            sections.push((g, k, k + len, cb));
            k += len;
        }
    }

    // scale_factor_data()
    let books = books();
    let (mut sf, mut noise_seen) = (gain, false);
    for &(_, a, b, cb) in &sections {
        for _ in a..b {
            match cb {
                0 => {}
                NOISE if !noise_seen => {
                    noise_seen = true;
                    r.u(9)?;
                }
                NOISE | 14 | 15 => {
                    books.scale.next(r)?;
                }
                _ => {
                    sf += books.scale.next(r)?.symbol as i32 - 60;
                    if !(0..=255).contains(&sf) {
                        return Err(Stop::Invalid);
                    }
                }
            }
        }
    }

    // pulse_data()
    if r.u(1)? == 1 {
        if ics.short {
            return Err(Stop::Invalid);
        }
        let n = r.u(2)? + 1;
        if r.u(6)? as usize >= bands.long.len() {
            return Err(Stop::Invalid);
        }
        r.skip(n as usize * 9)?;
    }
    // tns_data()
    if r.u(1)? == 1 {
        let (windows, n_bits, len_bits, order_bits) = if ics.short {
            (8, 1, 4, 3)
        } else {
            (1, 2, 6, 5)
        };
        for _ in 0..windows {
            let filters = r.u(n_bits)?;
            if filters == 0 {
                continue;
            }
            let res = r.u(1)?;
            for _ in 0..filters {
                r.u(len_bits)?;
                let order = r.u(order_bits)?;
                if order > 12 {
                    return Err(Stop::Invalid);
                }
                if order > 0 {
                    r.u(1)?;
                    let compress = r.u(1)?;
                    r.skip((order * (3 + res - compress)) as usize)?;
                }
            }
        }
    }
    // gain_control_data(): not part of AAC LC.
    if r.u(1)? == 1 {
        return Err(Stop::Invalid);
    }

    // spectral_data()
    let edges = bands.edges(ics.short);
    for &(g, a, b, cb) in &sections {
        if cb == 0 || cb >= NOISE {
            continue;
        }
        let lines = (edges[b] - edges[a]) as usize * ics.groups[g] as usize;
        let per_word = if cb <= 4 { 4 } else { 2 };
        let book = &books.spectral[cb as usize - 1];
        for _ in 0..lines / per_word {
            let w = book.next(r)?;
            r.skip(w.signs as usize)?;
            for _ in 0..w.escapes {
                let mut n = 4;
                while r.u(1)? == 1 {
                    n += 1;
                    // A value has at most 13 bits.
                    if n > 12 {
                        return Err(Stop::Invalid);
                    }
                }
                r.u(n)?;
            }
        }
    }
    Ok(())
}

/// Scale factor band edges by sampling frequency (§4.5.4): spectral lines, from 0.
struct Bands {
    long: &'static [u16],
    short: &'static [u16],
}

impl Bands {
    fn edges(&self, short: bool) -> &'static [u16] {
        if short { self.short } else { self.long }
    }

    fn of(sf_index: u8) -> &'static Bands {
        &BANDS[match sf_index {
            0 | 1 => 0,
            2 => 1,
            3 | 4 => 2,
            5 => 3,
            6 | 7 => 4,
            8..=10 => 5,
            _ => 6,
        }]
    }
}

#[derive(Clone, Copy, Default)]
struct Word {
    len: u8,
    /// Sign bits that follow the code word.
    signs: u8,
    /// Escape sequences that follow the sign bits.
    escapes: u8,
    symbol: u16,
}

/// Longest code word of any book (scale factors).
const LONGEST: u32 = 19;
const FAST: u32 = 10;

struct Book {
    /// First code of each word, left-aligned to [`LONGEST`] bits, ascending.
    starts: Vec<u32>,
    words: Vec<Word>,
    /// Words of at most [`FAST`] bits by their first [`FAST`] bits; `len` 0 = longer.
    fast: Vec<Word>,
}

impl Book {
    fn new(table: &[(u8, u16)], values: impl Fn(u16) -> (u8, u8)) -> Book {
        let mut b = Book {
            starts: Vec::new(),
            words: Vec::new(),
            fast: vec![Word::default(); 1 << FAST],
        };
        let mut at = 0u32;
        for &(len, symbol) in table {
            let (signs, escapes) = values(symbol);
            let w = Word {
                len,
                signs,
                escapes,
                symbol,
            };
            b.starts.push(at);
            b.words.push(w);
            let next = at + (1 << (LONGEST - len as u32));
            if len as u32 <= FAST {
                let shift = LONGEST - FAST;
                b.fast[(at >> shift) as usize..(next >> shift) as usize].fill(w);
            }
            at = next;
        }
        b
    }

    fn next(&self, r: &mut Bits) -> Result<Word, Stop> {
        let v = r.peek(LONGEST);
        let mut w = self.fast[(v >> (LONGEST - FAST)) as usize];
        if w.len == 0 {
            w = self.words[self.starts.partition_point(|&s| s <= v) - 1];
        }
        r.skip(w.len as usize)?;
        Ok(w)
    }
}

struct Books {
    scale: Book,
    spectral: Vec<Book>,
}

fn books() -> &'static Books {
    static BOOKS: OnceLock<Books> = OnceLock::new();
    BOOKS.get_or_init(|| Books {
        scale: Book::new(SCALE, |_| (0, 0)),
        spectral: SPECTRAL
            .iter()
            .enumerate()
            .map(|(i, t)| {
                // A symbol is its spectral values as digits. Books 1, 2, 5 and 6 hold signed
                // values; the others are followed by one sign bit per value that is not 0.
                let (digits, base) = match i + 1 {
                    3 | 4 => (4, 3),
                    7 | 8 => (2, 8),
                    9 | 10 => (2, 13),
                    11 => (2, 17),
                    _ => (0, 1),
                };
                Book::new(t, |mut symbol| {
                    let (mut signs, mut escapes) = (0, 0);
                    for _ in 0..digits {
                        let v = symbol % base;
                        symbol /= base;
                        signs += (v != 0) as u8;
                        escapes += (v == 16) as u8;
                    }
                    (signs, escapes)
                })
            })
            .collect(),
    })
}

#[rustfmt::skip]
static BANDS: [Bands; 7] = [
    // 96 and 88.2 kHz
    Bands {
        long: &[
            0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 96, 108,
            120, 132, 144, 156, 172, 188, 212, 240, 276, 320, 384, 448, 512, 576, 640, 704, 768,
            832, 896, 960, 1024,
        ],
        short: &[
            0, 4, 8, 12, 16, 20, 24, 32, 40, 48, 64, 92, 128,
        ],
    },
    // 64 kHz
    Bands {
        long: &[
            0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 100, 112,
            124, 140, 156, 172, 192, 216, 240, 268, 304, 344, 384, 424, 464, 504, 544, 584, 624,
            664, 704, 744, 784, 824, 864, 904, 944, 984, 1024,
        ],
        short: &[
            0, 4, 8, 12, 16, 20, 24, 32, 40, 48, 64, 92, 128,
        ],
    },
    // 48 and 44.1 kHz
    Bands {
        long: &[
            0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 72, 80, 88, 96, 108, 120, 132,
            144, 160, 176, 196, 216, 240, 264, 292, 320, 352, 384, 416, 448, 480, 512, 544, 576,
            608, 640, 672, 704, 736, 768, 800, 832, 864, 896, 928, 1024,
        ],
        short: &[
            0, 4, 8, 12, 16, 20, 28, 36, 44, 56, 68, 80, 96, 112, 128,
        ],
    },
    // 32 kHz
    Bands {
        long: &[
            0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 72, 80, 88, 96, 108, 120, 132,
            144, 160, 176, 196, 216, 240, 264, 292, 320, 352, 384, 416, 448, 480, 512, 544, 576,
            608, 640, 672, 704, 736, 768, 800, 832, 864, 896, 928, 960, 992, 1024,
        ],
        short: &[
            0, 4, 8, 12, 16, 20, 28, 36, 44, 56, 68, 80, 96, 112, 128,
        ],
    },
    // 24 and 22.05 kHz
    Bands {
        long: &[
            0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 52, 60, 68, 76, 84, 92, 100, 108, 116,
            124, 136, 148, 160, 172, 188, 204, 220, 240, 260, 284, 308, 336, 364, 396, 432, 468,
            508, 552, 600, 652, 704, 768, 832, 896, 960, 1024,
        ],
        short: &[
            0, 4, 8, 12, 16, 20, 24, 28, 36, 44, 52, 64, 76, 92, 108, 128,
        ],
    },
    // 16, 12 and 11.025 kHz
    Bands {
        long: &[
            0, 8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 88, 100, 112, 124, 136, 148, 160, 172, 184,
            196, 212, 228, 244, 260, 280, 300, 320, 344, 368, 396, 424, 456, 492, 532, 572, 616,
            664, 716, 772, 832, 896, 960, 1024,
        ],
        short: &[
            0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 60, 72, 88, 108, 128,
        ],
    },
    // 8 kHz
    Bands {
        long: &[
            0, 12, 24, 36, 48, 60, 72, 84, 96, 108, 120, 132, 144, 156, 172, 188, 204, 220, 236,
            252, 268, 288, 308, 328, 348, 372, 396, 420, 448, 476, 508, 544, 580, 620, 664, 712,
            764, 820, 880, 944, 1024,
        ],
        short: &[
            0, 4, 8, 12, 16, 20, 24, 28, 36, 44, 52, 60, 72, 88, 108, 128,
        ],
    },
];

static SPECTRAL: [&[(u8, u16)]; 11] = [
    BOOK_1, BOOK_2, BOOK_3, BOOK_4, BOOK_5, BOOK_6, BOOK_7, BOOK_8, BOOK_9, BOOK_10, BOOK_11,
];

#[rustfmt::skip]
static SCALE: &[(u8, u16)] = &[
    (1, 60), (3, 59), (4, 61), (4, 58), (4, 62), (5, 57), (5, 63), (6, 56), (6, 64), (6, 55),
    (6, 65), (7, 66), (7, 54), (7, 67), (8, 53), (8, 68), (8, 52), (8, 69), (8, 51), (9, 70),
    (9, 50), (9, 49), (9, 71), (10, 72), (10, 48), (10, 73), (10, 47), (10, 74), (10, 46),
    (11, 76), (11, 75), (11, 77), (11, 78), (11, 45), (11, 43), (12, 44), (12, 79), (12, 42),
    (12, 41), (12, 80), (12, 40), (13, 81), (13, 39), (13, 82), (13, 38), (13, 83), (14, 37),
    (14, 35), (14, 85), (14, 33), (14, 36), (14, 34), (14, 84), (14, 32), (15, 87), (15, 89),
    (15, 30), (15, 31), (16, 86), (16, 29), (16, 26), (16, 27), (16, 28), (16, 24), (16, 88),
    (17, 25), (17, 22), (17, 23), (18, 90), (18, 21), (18, 19), (18, 3), (18, 1), (18, 2), (18, 0),
    (19, 98), (19, 99), (19, 100), (19, 101), (19, 102), (19, 117), (19, 97), (19, 91), (19, 92),
    (19, 93), (19, 94), (19, 95), (19, 96), (19, 104), (19, 111), (19, 112), (19, 113), (19, 114),
    (19, 115), (19, 116), (19, 110), (19, 105), (19, 106), (19, 107), (19, 108), (19, 109),
    (19, 118), (19, 6), (19, 8), (19, 9), (19, 10), (19, 5), (19, 103), (19, 120), (19, 119),
    (19, 4), (19, 7), (19, 15), (19, 16), (19, 18), (19, 20), (19, 17), (19, 11), (19, 12),
    (19, 14), (19, 13),
];
#[rustfmt::skip]
static BOOK_1: &[(u8, u16)] = &[
    (1, 40), (5, 67), (5, 13), (5, 39), (5, 49), (5, 41), (5, 37), (5, 43), (5, 31), (7, 58),
    (7, 22), (7, 38), (7, 46), (7, 34), (7, 42), (7, 76), (7, 36), (7, 4), (7, 28), (7, 64),
    (7, 48), (7, 16), (7, 44), (7, 70), (7, 32), (7, 52), (7, 50), (7, 10), (7, 68), (7, 12),
    (7, 66), (7, 14), (7, 30), (9, 73), (9, 19), (9, 61), (9, 51), (9, 47), (9, 35), (9, 33),
    (9, 55), (9, 65), (9, 45), (9, 25), (9, 15), (9, 7), (9, 29), (9, 59), (9, 57), (9, 21),
    (9, 1), (9, 27), (9, 53), (9, 69), (9, 77), (9, 23), (9, 79), (10, 5), (10, 9), (10, 75),
    (10, 63), (10, 11), (10, 3), (10, 17), (10, 71), (11, 60), (11, 20), (11, 24), (11, 56),
    (11, 80), (11, 8), (11, 72), (11, 6), (11, 0), (11, 74), (11, 62), (11, 26), (11, 18), (11, 2),
    (11, 54), (11, 78),
];
#[rustfmt::skip]
static BOOK_2: &[(u8, u16)] = &[
    (3, 40), (4, 67), (5, 13), (5, 41), (5, 37), (5, 39), (5, 31), (5, 43), (5, 49), (6, 34),
    (6, 22), (6, 46), (6, 42), (6, 48), (6, 38), (6, 12), (6, 58), (6, 64), (6, 4), (6, 36),
    (6, 70), (6, 68), (6, 32), (6, 16), (6, 50), (6, 28), (6, 14), (6, 30), (6, 10), (6, 76),
    (6, 52), (6, 44), (6, 66), (7, 47), (7, 65), (7, 19), (7, 33), (7, 61), (7, 75), (7, 71),
    (7, 25), (7, 29), (7, 79), (7, 15), (7, 1), (7, 11), (7, 55), (7, 73), (8, 59), (8, 21),
    (8, 7), (8, 17), (8, 5), (8, 3), (8, 27), (8, 69), (8, 63), (8, 45), (8, 53), (8, 23), (8, 9),
    (8, 51), (8, 57), (8, 35), (8, 77), (8, 60), (8, 20), (9, 56), (9, 0), (9, 24), (9, 26),
    (9, 80), (9, 6), (9, 62), (9, 18), (9, 8), (9, 72), (9, 54), (9, 2), (9, 74), (9, 78),
];
#[rustfmt::skip]
static BOOK_3: &[(u8, u16)] = &[
    (1, 0), (4, 27), (4, 1), (4, 9), (4, 3), (5, 36), (5, 4), (6, 12), (6, 10), (6, 30), (6, 13),
    (6, 28), (6, 39), (7, 40), (7, 31), (7, 37), (8, 54), (8, 2), (8, 5), (8, 63), (8, 48), (9, 7),
    (9, 16), (9, 45), (9, 14), (9, 66), (9, 6), (9, 21), (9, 15), (9, 18), (9, 11), (9, 57),
    (9, 49), (9, 22), (9, 42), (9, 43), (10, 46), (10, 33), (10, 34), (10, 19), (10, 67), (10, 41),
    (10, 64), (10, 32), (10, 8), (10, 17), (10, 75), (10, 51), (10, 29), (10, 55), (10, 25),
    (11, 72), (11, 52), (11, 38), (11, 58), (11, 44), (11, 76), (11, 24), (11, 23), (12, 35),
    (12, 73), (12, 69), (12, 78), (12, 26), (12, 79), (12, 70), (12, 50), (12, 53), (13, 20),
    (13, 60), (13, 47), (14, 61), (14, 68), (14, 65), (15, 80), (15, 77), (15, 71), (15, 59),
    (15, 56), (16, 74), (16, 62),
];
#[rustfmt::skip]
static BOOK_4: &[(u8, u16)] = &[
    (4, 40), (4, 13), (4, 37), (4, 39), (4, 31), (4, 27), (4, 36), (4, 0), (4, 4), (4, 30),
    (5, 28), (5, 12), (5, 1), (5, 10), (5, 3), (5, 9), (7, 67), (7, 43), (7, 49), (7, 41), (7, 66),
    (7, 64), (7, 48), (7, 58), (7, 16), (8, 14), (8, 42), (8, 22), (8, 32), (8, 46), (8, 38),
    (8, 34), (8, 63), (8, 57), (8, 45), (8, 55), (8, 11), (8, 21), (8, 5), (8, 15), (8, 19),
    (8, 29), (8, 7), (8, 33), (8, 54), (8, 2), (9, 18), (9, 6), (9, 52), (9, 76), (9, 70), (9, 44),
    (9, 50), (9, 68), (10, 51), (10, 75), (10, 69), (10, 25), (10, 17), (10, 73), (10, 23),
    (10, 61), (10, 35), (10, 79), (10, 47), (10, 59), (10, 65), (10, 53), (11, 71), (11, 77),
    (11, 24), (11, 72), (11, 8), (11, 60), (11, 20), (11, 56), (11, 80), (11, 26), (11, 78),
    (12, 74), (12, 62),
];
#[rustfmt::skip]
static BOOK_5: &[(u8, u16)] = &[
    (1, 40), (4, 31), (4, 49), (4, 41), (4, 39), (5, 48), (5, 32), (5, 30), (5, 50), (7, 22),
    (7, 42), (7, 58), (7, 38), (8, 21), (8, 59), (8, 29), (8, 51), (8, 23), (8, 57), (8, 33),
    (8, 47), (8, 13), (8, 67), (8, 37), (8, 43), (9, 12), (9, 52), (9, 68), (9, 28), (9, 14),
    (9, 66), (9, 46), (9, 34), (9, 24), (9, 60), (9, 20), (9, 56), (10, 11), (10, 65), (10, 25),
    (10, 55), (10, 69), (10, 61), (10, 15), (10, 19), (10, 36), (10, 4), (10, 77), (10, 76),
    (11, 3), (11, 44), (11, 75), (11, 27), (11, 53), (11, 35), (11, 5), (11, 45), (11, 64),
    (11, 10), (11, 16), (11, 26), (11, 2), (11, 78), (11, 54), (11, 62), (11, 70), (11, 6),
    (12, 18), (12, 74), (12, 63), (12, 1), (12, 7), (12, 71), (12, 17), (12, 79), (12, 73),
    (12, 9), (13, 72), (13, 8), (13, 80), (13, 0),
];
#[rustfmt::skip]
static BOOK_6: &[(u8, u16)] = &[
    (4, 40), (4, 49), (4, 39), (4, 41), (4, 31), (4, 50), (4, 32), (4, 48), (4, 30), (6, 57),
    (6, 59), (6, 23), (6, 21), (6, 22), (6, 33), (6, 58), (6, 47), (6, 51), (6, 38), (6, 29),
    (6, 42), (6, 56), (6, 24), (6, 20), (6, 60), (7, 14), (7, 68), (7, 66), (7, 34), (7, 12),
    (7, 52), (7, 46), (7, 28), (7, 67), (7, 13), (7, 37), (7, 43), (7, 69), (8, 11), (8, 25),
    (8, 61), (8, 65), (8, 55), (8, 19), (8, 15), (8, 70), (9, 64), (9, 10), (9, 16), (9, 45),
    (9, 27), (9, 77), (9, 5), (9, 3), (9, 53), (9, 75), (9, 35), (9, 36), (9, 6), (9, 2), (9, 62),
    (9, 18), (9, 4), (9, 78), (9, 74), (9, 26), (9, 76), (9, 54), (9, 44), (10, 9), (10, 17),
    (10, 63), (10, 73), (10, 71), (10, 79), (10, 7), (10, 1), (11, 80), (11, 8), (11, 0), (11, 72),
];
#[rustfmt::skip]
static BOOK_7: &[(u8, u16)] = &[
    (1, 0), (3, 8), (3, 1), (4, 9), (6, 17), (6, 10), (6, 16), (6, 2), (7, 25), (7, 11), (7, 18),
    (7, 24), (7, 3), (8, 19), (8, 26), (8, 12), (8, 33), (8, 13), (8, 41), (8, 27), (8, 20),
    (8, 4), (8, 32), (9, 34), (9, 21), (9, 42), (9, 5), (9, 49), (9, 40), (9, 14), (9, 35),
    (9, 29), (9, 28), (9, 43), (9, 22), (9, 50), (9, 15), (10, 30), (10, 6), (10, 48), (10, 36),
    (10, 57), (10, 37), (10, 58), (10, 44), (10, 51), (10, 23), (10, 59), (10, 52), (10, 45),
    (10, 38), (10, 31), (11, 56), (11, 7), (11, 53), (11, 46), (11, 60), (11, 39), (11, 47),
    (11, 61), (12, 62), (12, 54), (12, 55), (12, 63),
];
#[rustfmt::skip]
static BOOK_8: &[(u8, u16)] = &[
    (3, 9), (4, 17), (4, 8), (4, 10), (4, 1), (4, 18), (5, 0), (5, 16), (5, 2), (5, 25), (5, 11),
    (5, 26), (5, 19), (6, 27), (6, 33), (6, 12), (6, 34), (6, 20), (6, 24), (6, 3), (6, 35),
    (6, 28), (6, 42), (7, 41), (7, 21), (7, 13), (7, 43), (7, 29), (7, 36), (7, 44), (7, 4),
    (7, 37), (7, 32), (7, 22), (7, 50), (7, 49), (7, 14), (8, 30), (8, 51), (8, 45), (8, 40),
    (8, 52), (8, 5), (8, 38), (8, 57), (8, 58), (8, 23), (8, 53), (8, 59), (8, 15), (8, 46),
    (8, 31), (9, 54), (9, 60), (9, 48), (9, 39), (9, 6), (9, 61), (9, 62), (9, 55), (10, 47),
    (10, 56), (10, 7), (10, 63),
];
#[rustfmt::skip]
static BOOK_9: &[(u8, u16)] = &[
    (1, 0), (3, 13), (3, 1), (4, 14), (6, 27), (6, 15), (6, 26), (6, 2), (7, 40), (7, 28), (7, 16),
    (8, 39), (8, 3), (8, 29), (8, 41), (8, 17), (8, 53), (8, 30), (8, 18), (9, 54), (9, 42),
    (9, 4), (9, 52), (9, 66), (9, 31), (9, 19), (9, 43), (9, 67), (9, 79), (9, 55), (10, 5),
    (10, 32), (10, 65), (10, 20), (10, 44), (10, 21), (10, 105), (10, 56), (10, 68), (10, 80),
    (10, 92), (10, 6), (10, 106), (10, 34), (10, 45), (10, 33), (10, 57), (10, 118), (10, 22),
    (10, 93), (11, 78), (11, 69), (11, 81), (11, 107), (11, 7), (11, 119), (11, 47), (11, 58),
    (11, 46), (11, 8), (11, 131), (11, 82), (11, 35), (11, 70), (11, 104), (11, 91), (11, 94),
    (11, 132), (11, 120), (11, 108), (11, 23), (11, 95), (11, 83), (11, 71), (11, 60), (11, 59),
    (11, 48), (11, 144), (11, 73), (11, 117), (11, 109), (12, 133), (12, 36), (12, 9), (12, 145),
    (12, 121), (12, 84), (12, 157), (12, 61), (12, 110), (12, 24), (12, 122), (12, 134), (12, 72),
    (12, 96), (12, 37), (12, 25), (12, 158), (12, 146), (12, 49), (12, 74), (12, 85), (12, 111),
    (12, 147), (12, 10), (12, 97), (12, 159), (12, 130), (12, 135), (12, 62), (12, 86), (12, 38),
    (12, 123), (12, 124), (12, 63), (12, 143), (12, 87), (12, 50), (12, 75), (13, 112), (13, 99),
    (13, 161), (13, 51), (13, 148), (13, 98), (13, 160), (13, 149), (13, 136), (13, 64), (13, 100),
    (13, 76), (13, 11), (13, 162), (13, 88), (13, 156), (13, 137), (13, 77), (13, 101), (13, 125),
    (13, 12), (13, 150), (13, 113), (13, 126), (13, 138), (13, 102), (13, 163), (13, 89),
    (13, 115), (13, 151), (13, 103), (13, 90), (14, 114), (14, 139), (14, 116), (14, 127),
    (14, 128), (14, 129), (14, 141), (14, 165), (14, 140), (14, 152), (14, 164), (14, 153),
    (14, 166), (14, 167), (15, 142), (15, 154), (15, 155), (15, 168),
];
#[rustfmt::skip]
static BOOK_10: &[(u8, u16)] = &[
    (4, 14), (4, 15), (4, 27), (5, 28), (5, 13), (5, 1), (5, 16), (5, 41), (5, 40), (5, 29),
    (5, 42), (6, 26), (6, 2), (6, 30), (6, 54), (6, 17), (6, 53), (6, 0), (6, 55), (6, 43),
    (6, 39), (6, 3), (6, 56), (6, 31), (6, 67), (7, 18), (7, 66), (7, 68), (7, 44), (7, 69),
    (7, 57), (7, 80), (7, 32), (7, 81), (7, 52), (7, 79), (7, 4), (7, 19), (7, 45), (7, 70),
    (7, 82), (7, 58), (8, 83), (8, 93), (8, 46), (8, 33), (8, 71), (8, 106), (8, 94), (8, 65),
    (8, 92), (8, 5), (8, 105), (8, 20), (8, 107), (8, 95), (8, 59), (8, 34), (8, 84), (8, 96),
    (8, 21), (8, 47), (8, 108), (8, 60), (8, 72), (8, 109), (8, 73), (9, 97), (9, 85), (9, 119),
    (9, 78), (9, 86), (9, 120), (9, 48), (9, 118), (9, 35), (9, 6), (9, 110), (9, 121), (9, 61),
    (9, 132), (9, 22), (9, 98), (9, 111), (9, 122), (9, 99), (9, 133), (9, 74), (9, 134), (9, 36),
    (9, 131), (9, 49), (9, 123), (9, 87), (9, 104), (9, 62), (9, 91), (9, 145), (10, 100),
    (10, 146), (10, 136), (10, 23), (10, 144), (10, 124), (10, 7), (10, 112), (10, 135), (10, 50),
    (10, 75), (10, 113), (10, 148), (10, 8), (10, 147), (10, 37), (10, 101), (10, 88), (10, 137),
    (10, 63), (10, 24), (10, 158), (10, 125), (10, 159), (10, 149), (10, 76), (10, 160), (10, 150),
    (10, 161), (10, 51), (10, 89), (10, 117), (10, 138), (10, 130), (10, 157), (10, 9), (10, 64),
    (10, 126), (10, 162), (10, 38), (10, 114), (11, 127), (11, 25), (11, 151), (11, 163),
    (11, 102), (11, 77), (11, 90), (11, 139), (11, 115), (11, 164), (11, 10), (11, 103), (11, 143),
    (11, 140), (11, 152), (11, 153), (11, 11), (11, 154), (11, 128), (11, 141), (11, 156),
    (11, 116), (12, 165), (12, 142), (12, 129), (12, 155), (12, 167), (12, 12), (12, 166),
    (12, 168),
];
#[rustfmt::skip]
static BOOK_11: &[(u8, u16)] = &[
    (4, 0), (4, 18), (5, 288), (5, 17), (5, 1), (5, 35), (5, 19), (5, 36), (6, 20), (6, 52),
    (6, 53), (6, 34), (6, 37), (6, 2), (6, 54), (7, 69), (7, 21), (7, 70), (7, 38), (7, 71),
    (7, 55), (7, 51), (7, 3), (7, 86), (7, 87), (7, 39), (7, 72), (7, 22), (7, 88), (7, 56),
    (7, 89), (8, 73), (8, 104), (8, 40), (8, 103), (8, 105), (8, 57), (8, 23), (8, 84), (8, 67),
    (8, 277), (8, 275), (8, 276), (8, 106), (8, 278), (8, 68), (8, 74), (8, 4), (8, 50), (8, 90),
    (8, 101), (8, 279), (8, 274), (8, 280), (8, 41), (8, 121), (8, 58), (8, 107), (8, 91),
    (8, 118), (8, 282), (8, 122), (8, 120), (8, 281), (8, 135), (8, 33), (8, 24), (8, 75),
    (8, 283), (8, 123), (8, 284), (8, 152), (8, 273), (8, 108), (8, 169), (8, 42), (8, 92),
    (8, 186), (8, 285), (8, 139), (8, 138), (8, 59), (8, 85), (8, 286), (8, 203), (8, 124),
    (8, 76), (8, 109), (8, 125), (8, 5), (9, 140), (9, 287), (9, 220), (9, 25), (9, 137), (9, 254),
    (9, 93), (9, 237), (9, 60), (9, 141), (9, 126), (9, 43), (9, 142), (9, 155), (9, 156),
    (9, 271), (9, 77), (9, 110), (9, 102), (9, 157), (9, 94), (9, 143), (9, 127), (9, 26),
    (9, 173), (9, 6), (9, 172), (9, 154), (9, 158), (9, 78), (9, 44), (9, 159), (9, 61), (9, 111),
    (9, 174), (9, 144), (9, 175), (9, 160), (9, 190), (9, 27), (9, 119), (9, 176), (9, 128),
    (9, 62), (9, 95), (9, 171), (9, 79), (9, 189), (9, 223), (9, 112), (9, 224), (9, 45), (9, 272),
    (9, 96), (9, 192), (10, 191), (10, 161), (10, 129), (10, 145), (10, 16), (10, 81), (10, 7),
    (10, 64), (10, 193), (10, 222), (10, 225), (10, 207), (10, 47), (10, 226), (10, 146),
    (10, 113), (10, 178), (10, 177), (10, 240), (10, 208), (10, 28), (10, 80), (10, 188), (10, 63),
    (10, 30), (10, 206), (10, 130), (10, 65), (10, 97), (10, 98), (10, 242), (10, 82), (10, 194),
    (10, 241), (10, 209), (10, 227), (10, 210), (10, 136), (10, 195), (10, 46), (10, 162),
    (10, 243), (10, 115), (10, 180), (10, 257), (10, 147), (10, 163), (10, 244), (10, 179),
    (10, 99), (10, 196), (10, 239), (10, 48), (10, 114), (10, 29), (10, 229), (10, 8), (10, 228),
    (10, 131), (10, 211), (10, 132), (10, 258), (10, 205), (10, 116), (10, 49), (10, 260),
    (10, 259), (10, 31), (10, 164), (10, 83), (10, 245), (10, 149), (10, 230), (10, 148),
    (10, 100), (10, 66), (10, 181), (10, 197), (10, 212), (10, 261), (10, 262), (10, 150),
    (10, 256), (10, 133), (10, 153), (10, 9), (10, 166), (10, 165), (10, 213), (10, 246),
    (10, 183), (10, 247), (10, 214), (10, 117), (10, 134), (11, 167), (11, 263), (11, 198),
    (11, 201), (11, 32), (11, 182), (11, 184), (11, 232), (11, 231), (11, 200), (11, 199),
    (11, 151), (11, 249), (11, 233), (11, 217), (11, 264), (11, 248), (11, 170), (11, 215),
    (11, 168), (11, 10), (11, 216), (11, 187), (11, 218), (11, 185), (11, 234), (11, 13),
    (11, 250), (11, 265), (11, 266), (11, 202), (11, 251), (11, 221), (11, 11), (11, 235),
    (11, 267), (11, 268), (11, 219), (11, 238), (11, 252), (11, 236), (11, 204), (11, 253),
    (12, 14), (12, 12), (12, 269), (12, 255), (12, 15), (12, 270),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_book_is_complete() {
        let full = 1u64 << LONGEST;
        for (name, t) in [("scale factors", SCALE)]
            .into_iter()
            .chain(SPECTRAL.iter().map(|t| ("spectral", *t)))
        {
            let used: u64 = t.iter().map(|w| 1u64 << (LONGEST - w.0 as u32)).sum();
            assert_eq!(used, full, "{name}");
            let mut symbols: Vec<u16> = t.iter().map(|w| w.1).collect();
            symbols.sort_unstable();
            assert!(symbols.iter().enumerate().all(|(i, &s)| i == s as usize));
        }
    }

    #[test]
    fn band_tables_end_at_the_window_length() {
        for b in &BANDS {
            assert_eq!((b.long.last(), b.short.last()), (Some(&1024), Some(&128)));
            assert!(b.long.windows(2).all(|w| w[0] < w[1] && w[1] % 4 == 0));
            assert!(b.short.windows(2).all(|w| w[0] < w[1] && w[1] % 4 == 0));
        }
    }
}
