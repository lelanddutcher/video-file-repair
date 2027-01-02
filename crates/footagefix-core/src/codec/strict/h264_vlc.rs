//! H.264 with variable-length codes (CAVLC): every syntax element of the slice data (ITU-T H.264 §7.3.4,
//! §7.3.5 and §9.2), without making a picture.
//!
//! ffmpeg stops at the last macroblock and does not mind what is left of the slice: a picture half full of
//! `FF` bytes decodes "without an error". Here the last macroblock must end at the slice's end mark.
//!
//! A wrong sign or a wrong direction has the same length as the right one, so a third of single flipped
//! bits leave a slice that ends right.

use std::sync::OnceLock;

use crate::scan::avc_check::{FullPps, FullSps, SliceInfo};

type Read<T> = Result<T, &'static str>;

/// Coefficients in each block of a macroblock, by place. The neighbours' numbers choose the code table.
#[derive(Clone, Default)]
pub(super) struct Counts {
    /// The slice it belongs to, from 1.
    slice: u32,
    luma: [u8; 16],
    chroma: [[u8; 8]; 2],
}

/// Length and value of each code.
type Codes = (&'static [u8], &'static [u8]);

/// Table 9-5: rows by the number of coefficients, columns by the number of trailing ones. For 0 to 1,
/// 2 to 3 and 4 to 7 coefficients beside the block, then the colour DC of 4:2:0 and of 4:2:2.
#[rustfmt::skip]
const TOKEN: [Codes; 5] = [
    (&[1,0,0,0, 6,2,0,0, 8,6,3,0, 9,8,7,5, 10,9,8,6, 11,10,9,7, 13,11,10,8, 13,13,11,9, 13,13,13,10,
       14,14,13,11, 14,14,14,13, 15,15,14,14, 15,15,15,14, 16,15,15,15, 16,16,16,15, 16,16,16,16, 16,16,16,16],
     &[1,0,0,0, 5,1,0,0, 7,4,1,0, 7,6,5,3, 7,6,5,3, 7,6,5,4, 15,6,5,4, 11,14,5,4, 8,10,13,4,
       15,14,9,4, 11,10,13,12, 15,14,9,12, 11,10,13,8, 15,1,9,12, 11,14,13,8, 7,10,9,12, 4,6,5,8]),
    (&[2,0,0,0, 6,2,0,0, 6,5,3,0, 7,6,6,4, 8,6,6,4, 8,7,7,5, 9,8,8,6, 11,9,9,6, 11,11,11,7,
       12,11,11,9, 12,12,12,11, 12,12,12,11, 13,13,13,12, 13,13,13,13, 13,14,13,13, 14,14,14,13, 14,14,14,14],
     &[3,0,0,0, 11,2,0,0, 7,7,3,0, 7,10,9,5, 7,6,5,4, 4,6,5,6, 7,6,5,8, 15,6,5,4, 11,14,13,4,
       15,10,9,4, 11,14,13,12, 8,10,9,8, 15,14,13,12, 11,10,9,12, 7,11,6,8, 9,8,10,1, 7,6,5,4]),
    (&[4,0,0,0, 6,4,0,0, 6,5,4,0, 6,5,5,4, 7,5,5,4, 7,5,5,4, 7,6,6,4, 7,6,6,4, 8,7,7,5,
       8,8,7,6, 9,8,8,7, 9,9,8,8, 9,9,9,8, 10,9,9,9, 10,10,10,10, 10,10,10,10, 10,10,10,10],
     &[15,0,0,0, 15,14,0,0, 11,15,13,0, 8,12,14,12, 15,10,11,11, 11,8,9,10, 9,14,13,9, 8,10,9,8, 15,14,13,13,
       11,14,10,12, 15,10,13,12, 11,14,9,12, 8,10,13,8, 13,7,9,12, 9,12,11,10, 5,8,7,6, 1,4,3,2]),
    (&[2,0,0,0, 6,1,0,0, 6,6,3,0, 6,7,7,6, 6,8,8,7],
     &[1,0,0,0, 7,1,0,0, 4,6,1,0, 3,3,2,5, 2,3,2,0]),
    (&[1,0,0,0, 7,2,0,0, 7,7,3,0, 9,7,7,5, 9,9,7,6, 10,10,9,7, 11,11,10,7, 12,12,11,10, 13,12,12,11],
     &[1,0,0,0, 15,1,0,0, 14,13,1,0, 7,12,11,1, 6,5,10,1, 7,6,4,9, 7,6,5,8, 7,6,5,4, 7,5,4,4]),
];
/// Tables 9-7 and 9-8: zeros before the last coefficient, by the number of coefficients less 1.
#[rustfmt::skip]
const ZEROS: [Codes; 15] = [
    (&[1,3,3,4,4,5,5,6,6,7,7,8,8,9,9,9], &[1,3,2,3,2,3,2,3,2,3,2,3,2,3,2,1]),
    (&[3,3,3,3,3,4,4,4,4,5,5,6,6,6,6], &[7,6,5,4,3,5,4,3,2,3,2,3,2,1,0]),
    (&[4,3,3,3,4,4,3,3,4,5,5,6,5,6], &[5,7,6,5,4,3,4,3,2,3,2,1,1,0]),
    (&[5,3,4,4,3,3,3,4,3,4,5,5,5], &[3,7,5,4,6,5,4,3,3,2,2,1,0]),
    (&[4,4,4,3,3,3,3,3,4,5,4,5], &[5,4,3,7,6,5,4,3,2,1,1,0]),
    (&[6,5,3,3,3,3,3,3,4,3,6], &[1,1,7,6,5,4,3,2,1,1,0]),
    (&[6,5,3,3,3,2,3,4,3,6], &[1,1,5,4,3,3,2,1,1,0]),
    (&[6,4,5,3,2,2,3,3,6], &[1,1,1,3,3,2,2,1,0]),
    (&[6,6,4,2,2,3,2,5], &[1,0,1,3,2,1,1,1]),
    (&[5,5,3,2,2,2,4], &[1,0,1,3,2,1,1]),
    (&[4,4,3,3,1,3], &[0,1,1,2,1,3]),
    (&[4,4,2,1,3], &[0,1,1,1,1]),
    (&[3,3,1,2], &[0,1,1,1]),
    (&[2,2,1], &[0,1,1]),
    (&[1,1], &[0,1]),
];
/// Table 9-9: the same for the colour DC of 4:2:0 and of 4:2:2.
#[rustfmt::skip]
const ZEROS_DC: [&[Codes]; 2] = [
    &[(&[1,2,3,3], &[1,1,1,0]), (&[1,2,2], &[1,1,0]), (&[1,1], &[1,0])],
    &[
        (&[1,3,3,4,4,4,5,5], &[1,2,3,2,3,1,1,0]),
        (&[3,2,3,3,3,3,3], &[0,1,1,4,5,6,7]),
        (&[3,3,2,2,3,3], &[0,1,1,2,6,7]),
        (&[3,2,2,2,3], &[6,0,1,2,7]),
        (&[2,2,2,2], &[0,1,2,3]),
        (&[2,2,1], &[0,1,1]),
        (&[1,1], &[0,1]),
    ],
];
/// Table 9-10: zeros before one coefficient, by the zeros left less 1.
#[rustfmt::skip]
const RUN: [Codes; 7] = [
    (&[1,1], &[1,0]),
    (&[1,2,2], &[1,1,0]),
    (&[2,2,2,2], &[3,2,1,0]),
    (&[2,2,2,3,3], &[3,2,1,1,0]),
    (&[2,2,3,3,3,3], &[3,2,3,2,1,0]),
    (&[2,3,3,3,3,3,3], &[3,0,1,3,2,5,4]),
    (&[3,3,3,3,3,3,3,4,5,6,7,8,9,10,11], &[7,6,5,4,3,2,1,1,1,1,1,1,1,1,1]),
];
/// Table 9-4: which quarters (and colour, in the high bits) have coefficients, for intra and inter
/// macroblocks, with and without colour.
#[rustfmt::skip]
const PATTERN: [[u8; 48]; 2] = [
    [47,31,15,0,23,27,29,30,7,11,13,14,39,43,45,46,16,3,5,10,12,19,21,26,28,35,37,42,44,1,2,4,
     8,17,18,20,24,6,9,22,25,32,33,34,36,40,38,41],
    [0,16,1,2,4,8,32,3,5,10,12,15,47,7,11,13,14,6,9,31,35,37,42,44,33,34,36,40,39,43,45,46,
     17,18,20,24,19,21,26,28,23,27,29,30,22,25,38,41],
];
#[rustfmt::skip]
const PATTERN_GREY: [[u8; 16]; 2] = [
    [15,0,7,11,13,14,3,5,10,12,1,2,4,8,6,9],
    [0,1,2,4,8,3,5,10,12,15,7,11,13,14,6,9],
];

/// One code table, by the zeros a code starts with and the three bits behind its first one. Holds the
/// length of the code and its place in the list; a length of 0 is no code.
#[derive(Clone)]
struct Lookup([(u8, u8); 17 * 8]);

impl Lookup {
    fn new((lengths, values): Codes) -> Lookup {
        let mut t = [(0, 0); 17 * 8];
        for (i, entry) in t.iter_mut().enumerate() {
            // The first 20 bits that lead here.
            let bits = ((8 | (i as u32 % 8)) << 16) >> (i / 8);
            for (k, (&n, &v)) in lengths.iter().zip(values).enumerate() {
                if n > 0 && bits >> (20 - n) == v as u32 {
                    *entry = (n, k as u8);
                }
            }
        }
        Lookup(t)
    }
}

struct Tables {
    token: Vec<Lookup>,
    zeros: Vec<Lookup>,
    zeros_dc: [Vec<Lookup>; 2],
    run: Vec<Lookup>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    let all = |c: &[Codes]| c.iter().map(|&c| Lookup::new(c)).collect::<Vec<_>>();
    TABLES.get_or_init(|| Tables {
        token: all(&TOKEN),
        zeros: all(&ZEROS),
        zeros_dc: ZEROS_DC.map(all),
        run: all(&RUN),
    })
}

struct Bits<'a> {
    b: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next 32 bits; zeros behind the end.
    #[inline]
    fn peek(&self) -> u32 {
        let i = self.at / 8;
        let w = match self.b.get(i..i + 8) {
            Some(x) => u64::from_be_bytes(x.try_into().unwrap()),
            None => (0..8).fold(0, |a, k| {
                a << 8 | self.b.get(i + k).map_or(0, |&x| x as u64)
            }),
        };
        (w << (self.at % 8) >> 32) as u32
    }

    #[inline]
    fn bit(&mut self) -> bool {
        self.take(1) == 1
    }

    /// At most 31 bits.
    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        let v = (self.peek() as u64) << n >> 32;
        self.at += n as usize;
        v as u32
    }

    /// An Exp-Golomb code of at most `most`.
    #[inline]
    fn number(&mut self, most: u32) -> Read<u32> {
        let zeros = self.peek().leading_zeros();
        if zeros > 15 {
            return Err("a number is too large");
        }
        self.at += zeros as usize;
        let v = self.take(zeros + 1) - 1;
        if v > most {
            return Err("a number is out of range");
        }
        Ok(v)
    }

    #[inline]
    fn code(&mut self, t: &Lookup) -> Read<usize> {
        let w = self.peek();
        let zeros = (w.leading_zeros() as usize).min(16);
        let next = (w << zeros >> 28) as usize & 7;
        let (n, k) = t.0[zeros * 8 + next];
        if n == 0 {
            return Err("no such code");
        }
        self.at += n as usize;
        Ok(k as usize)
    }
}

/// A part of a macroblock: lists it uses (1: first, 2: second), and its motion vectors per list.
type Part = (u8, u8);

const PLACE: [usize; 16] = [0, 1, 4, 5, 2, 3, 6, 7, 8, 9, 12, 13, 10, 11, 14, 15];

struct Reader<'a> {
    r: Bits<'a>,
    t: &'static Tables,
    blocks: &'a mut [Counts],
    width: usize,
    slice: u32,
    /// 0: P, 1: B, 2: I.
    kind: u32,
    refs: [u32; 2],
    eight: bool,
    direct_eight: bool,
    /// 8x8 blocks of one chroma plane in a macroblock; 0 without colour.
    chroma: usize,
    raw_bits: usize,
    most_qp_step: u32,
    now: Counts,
    left: Option<usize>,
    above: Option<usize>,
}

impl Reader<'_> {
    /// Reads macroblocks from `first` on, to the end mark at bit `end`. Returns the number of the one
    /// behind the last.
    fn slice(&mut self, first: usize, end: usize) -> Read<usize> {
        let mut at = first;
        loop {
            if self.kind != 2 {
                let skipped = self.r.number(u16::MAX as u32)? as usize;
                if skipped > self.blocks.len() - at {
                    return Err("more macroblocks than the picture has");
                }
                for b in &mut self.blocks[at..at + skipped] {
                    *b = Counts {
                        slice: self.slice,
                        ..Counts::default()
                    };
                }
                at += skipped;
                if self.r.at == end && skipped > 0 {
                    return Ok(at);
                }
            }
            if at == self.blocks.len() {
                return Err("the slice goes on behind the picture");
            }
            let mine = |i: usize| (self.blocks[i].slice == self.slice).then_some(i);
            self.left = (at % self.width > 0).then(|| at - 1).and_then(mine);
            self.above = at.checked_sub(self.width).and_then(mine);
            self.now = Counts {
                slice: self.slice,
                ..Counts::default()
            };
            self.macroblock()?;
            self.blocks[at] = std::mem::take(&mut self.now);
            at += 1;
            match self.r.at.cmp(&end) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => return Ok(at),
                std::cmp::Ordering::Greater => return Err("the slice is too short"),
            }
        }
    }

    fn macroblock(&mut self) -> Read<()> {
        // Parts of a macroblock that is predicted from other pictures.
        let mut parts: [Part; 4] = [(0, 0); 4];
        let mut n_parts = 0;
        let mut quarters = false;
        let mut first_only = false;
        // The type among the intra ones.
        let mut intra = None;
        match self.kind {
            2 => intra = Some(self.r.number(25)?),
            0 => match self.r.number(30)? {
                0 => (parts[0], n_parts) = ((1, 1), 1),
                1 | 2 => (parts[0], parts[1], n_parts) = ((1, 1), (1, 1), 2),
                t @ (3 | 4) => (quarters, first_only) = (true, t == 4),
                t => intra = Some(t - 5),
            },
            _ => match self.r.number(48)? {
                0 => {}
                t @ 1..=3 => (parts[0], n_parts) = ((t as u8, 1), 1),
                t @ 4..=21 => {
                    // Table 7-14.
                    const LISTS: [(u8, u8); 9] = [
                        (1, 1),
                        (2, 2),
                        (1, 2),
                        (2, 1),
                        (1, 3),
                        (2, 3),
                        (3, 1),
                        (3, 2),
                        (3, 3),
                    ];
                    let (a, b) = LISTS[(t as usize - 4) / 2];
                    (parts[0], parts[1], n_parts) = ((a, 1), (b, 1), 2);
                }
                22 => quarters = true,
                t => intra = Some(t - 23),
            },
        }
        if intra == Some(25) {
            while self.r.at % 8 != 0 {
                if self.r.bit() {
                    return Err("a bit that must be zero");
                }
            }
            self.r.at += self.raw_bits;
            self.now.luma = [16; 16];
            self.now.chroma = [[16; 8]; 2];
            return Ok(());
        }
        // The 8x8 transform needs parts of at least that size.
        let mut large = n_parts > 0 || self.direct_eight;
        if let Some(t) = intra {
            if t == 0 {
                let eight = self.eight && self.r.bit();
                for _ in 0..if eight { 4 } else { 16 } {
                    if !self.r.bit() {
                        self.r.at += 3;
                    }
                }
            }
            if self.chroma > 0 {
                self.r.number(3)?;
            }
        } else {
            if quarters {
                large = true;
                for p in &mut parts {
                    let (size, lists);
                    if self.kind == 0 {
                        (size, lists) = ([1, 2, 2, 4][self.r.number(3)? as usize], 1);
                    } else {
                        // Table 7-18.
                        const B: [Part; 13] = [
                            (0, 0),
                            (1, 1),
                            (2, 1),
                            (3, 1),
                            (1, 2),
                            (1, 2),
                            (2, 2),
                            (2, 2),
                            (3, 2),
                            (3, 2),
                            (1, 4),
                            (2, 4),
                            (3, 4),
                        ];
                        (lists, size) = B[self.r.number(12)? as usize];
                    }
                    *p = (lists, size);
                    large &= if lists == 0 {
                        self.direct_eight
                    } else {
                        size == 1
                    };
                }
                n_parts = 4;
            }
            self.motion(&parts[..n_parts], first_only)?;
        }
        let (luma, colour);
        match intra {
            Some(t @ 1..) => {
                luma = if t > 12 { 15 } else { 0 };
                colour = (t - 1) / 4 % 3;
                if colour > 0 && self.chroma == 0 {
                    return Err("colour in a recording without");
                }
            }
            _ => {
                let i = intra.is_none() as usize;
                let p = if self.chroma > 0 {
                    PATTERN[i][self.r.number(47)? as usize]
                } else {
                    PATTERN_GREY[i][self.r.number(15)? as usize]
                };
                (luma, colour) = (p & 15, p as u32 >> 4);
                if luma > 0 && self.eight && intra.is_none() && large {
                    self.r.bit();
                }
            }
        }
        let sixteen = intra.is_some_and(|t| t > 0);
        if luma == 0 && colour == 0 && !sixteen {
            return Ok(());
        }
        // The step is signed: 1, -1, 2, -2, ...
        self.r.number(self.most_qp_step)?;
        self.residual(sixteen, luma, colour)
    }

    /// The reference and the motion of each part.
    fn motion(&mut self, parts: &[Part], first_only: bool) -> Read<()> {
        for list in 0..2 {
            let most = self.refs[list].saturating_sub(1);
            if most == 0 || first_only {
                continue;
            }
            for _ in parts.iter().filter(|p| p.0 >> list & 1 == 1) {
                if most == 1 {
                    self.r.bit();
                } else {
                    self.r.number(most)?;
                }
            }
        }
        for list in 0..2 {
            for p in parts.iter().filter(|p| p.0 >> list & 1 == 1) {
                for _ in 0..2 * p.1 {
                    // Motion reaches 2048 pixels (table A-1), in quarters, both ways.
                    self.r.number(1 << 15)?;
                }
            }
        }
        Ok(())
    }

    fn residual(&mut self, sixteen: bool, luma: u8, colour: u32) -> Read<()> {
        let t = self.t;
        // The expected number of coefficients, from the blocks beside.
        let table = |a: Option<u8>, b: Option<u8>| match (a, b) {
            (Some(a), Some(b)) => (a + b).div_ceil(2),
            (a, b) => a.or(b).unwrap_or(0),
        };
        let luma_at = |r: &Self, p: usize| {
            let a = if p % 4 > 0 {
                Some(r.now.luma[p - 1])
            } else {
                r.left.map(|i| r.blocks[i].luma[p + 3])
            };
            let b = if p >= 4 {
                Some(r.now.luma[p - 4])
            } else {
                r.above.map(|i| r.blocks[i].luma[p + 12])
            };
            table(a, b)
        };
        if sixteen {
            let beside = luma_at(self, 0);
            self.coefficients(Some(beside), 16, &t.zeros)?;
        }
        for (i, &p) in PLACE.iter().enumerate() {
            if luma >> (i / 4) & 1 == 1 {
                let beside = luma_at(self, p);
                let most = if sixteen { 15 } else { 16 };
                self.now.luma[p] = self.coefficients(Some(beside), most, &t.zeros)?;
            }
        }
        if colour == 0 {
            return Ok(());
        }
        for _ in 0..2 {
            self.coefficients(None, 4 * self.chroma, &t.zeros_dc[self.chroma - 1])?;
        }
        if colour < 2 {
            return Ok(());
        }
        let blocks = 4 * self.chroma;
        for c in 0..2 {
            for p in 0..blocks {
                let a = if p % 2 > 0 {
                    Some(self.now.chroma[c][p - 1])
                } else {
                    self.left.map(|i| self.blocks[i].chroma[c][p + 1])
                };
                let b = if p >= 2 {
                    Some(self.now.chroma[c][p - 2])
                } else {
                    self.above.map(|i| self.blocks[i].chroma[c][blocks - 2 + p])
                };
                self.now.chroma[c][p] = self.coefficients(Some(table(a, b)), 15, &t.zeros)?;
            }
        }
        Ok(())
    }

    /// One block of at most `most` coefficients. `beside`: the number expected from the blocks beside it;
    /// `None` for the colour DC. Returns how many there are.
    fn coefficients(&mut self, beside: Option<u8>, most: usize, zeros: &[Lookup]) -> Read<u8> {
        let token = match beside {
            Some(8..) => match self.r.take(6) as usize {
                3 => 0,
                // The number less 1, and the trailing ones.
                v => v + 4,
            },
            Some(n) => self
                .r
                .code(&self.t.token[[0, 0, 1, 1, 2, 2, 2, 2][n as usize]])?,
            None => self.r.code(&self.t.token[2 + self.chroma])?,
        };
        let (count, ones) = (token / 4, token % 4);
        if ones > count || count > most {
            return Err("more coefficients than the block has");
        }
        if count == 0 {
            return Ok(0);
        }
        self.r.at += ones;
        let mut size = (count > 10 && ones < 3) as u32;
        for i in ones..count {
            let prefix = self.r.peek().leading_zeros();
            if prefix > 24 {
                return Err("a coefficient is too large");
            }
            self.r.at += prefix as usize + 1;
            let bits = match prefix {
                14 if size == 0 => 4,
                0..=14 => size,
                _ => prefix - 3,
            };
            let mut v = (prefix.min(15) << size) + self.r.take(bits);
            if prefix >= 15 && size == 0 {
                v += 15;
            }
            if prefix >= 16 {
                v += (1 << (prefix - 3)) - 4096;
            }
            if i == ones && ones < 3 {
                v += 2;
            }
            size = size.max(1);
            if v / 2 + 1 > 3 << (size - 1) && size < 6 {
                size += 1;
            }
        }
        if count == most {
            return Ok(count as u8);
        }
        let mut left = self.r.code(&zeros[count - 1])?;
        if count + left > most {
            return Err("more coefficients than the block has");
        }
        for _ in 1..count {
            if left == 0 {
                break;
            }
            let run = self.r.code(&self.t.run[left.min(7) - 1])?;
            left = left
                .checked_sub(run)
                .ok_or("more zeros than the block has")?;
        }
        Ok(count as u8)
    }
}

/// Reads one slice to its end. Returns the number of the macroblock behind it.
pub(super) fn slice(
    rbsp: &[u8],
    h: &SliceInfo,
    sps: &FullSps,
    pps: &FullPps,
    blocks: &mut [Counts],
    number: u32,
) -> Read<usize> {
    // The end mark is the last bit that is set.
    let last = rbsp.iter().rposition(|&x| x != 0).ok_or("an empty slice")?;
    let end = last * 8 + 7 - rbsp[last].trailing_zeros() as usize;
    let chroma = sps.chroma_array_type as usize;
    let samples = 256 * sps.bit_depth_luma + 2 * 64 * chroma as u32 * sps.bit_depth_chroma;
    Reader {
        r: Bits {
            b: rbsp,
            at: h.data_bit,
        },
        t: tables(),
        blocks,
        width: sps.width as usize,
        slice: number,
        kind: h.slice_type % 5,
        refs: h.refs,
        eight: pps.transform_8x8,
        direct_eight: sps.direct_8x8,
        chroma,
        raw_bits: samples as usize,
        most_qp_step: 53 + 6 * (sps.bit_depth_luma - 8),
        now: Counts::default(),
        left: None,
        above: None,
    }
    .slice(h.first_mb as usize, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every string of bits starts with one code at most, and the tables leave out no more than the standard does.
    #[test]
    fn the_code_tables_fit_together() {
        let all =
            (TOKEN.iter().chain(&ZEROS).chain(&RUN)).chain(ZEROS_DC.iter().copied().flatten());
        for (k, (lengths, values)) in all.enumerate() {
            assert_eq!(lengths.len(), values.len(), "{k}");
            let mut used = 0u32;
            let codes: Vec<(u32, u32)> = (lengths.iter().zip(*values))
                .filter(|c| *c.0 > 0)
                .map(|(&n, &v)| (n as u32, v as u32))
                .collect();
            for (i, &(n, v)) in codes.iter().enumerate() {
                assert!(v < 1 << n, "{k}");
                used += 1 << (16 - n);
                for &(m, w) in &codes[i + 1..] {
                    let s = n.min(m);
                    assert_ne!(v >> (n - s), w >> (m - s), "{k}: {n} {v} {m} {w}");
                }
                // And the lookup finds it.
                let text = (v << (32 - n)).to_be_bytes();
                let mut r = Bits { b: &text, at: 0 };
                let t = Lookup::new((lengths, values));
                let found = r.code(&t).unwrap();
                assert_eq!((lengths[found] as u32, values[found] as u32), (n, v));
                assert_eq!(r.at, n as usize);
            }
            println!("{k}: {} of 65536 strings are no code", 65536 - used);
            assert!(65536 - used <= 2048, "{k}");
        }
    }
}
