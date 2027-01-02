//! HEVC: every syntax element of the slice data (ITU-T H.265 §7.3.8), without making a picture.
//!
//! The arithmetic coding gives a value for any bits, so a decoder that meets a flipped bit goes on with
//! nonsense to the end of the slice and seldom notices. The nonsense does not end where the encoder
//! ended the slice, though: the last block must be followed by the end mark, and the end mark by a 1
//! and zeros to the end of the unit. [`check`] follows the syntax and tests that. A flipped bit passes only when
//! the reader falls back into step behind it with the same number of blocks, which is rare.
//!
//! What a block looks like does not matter for its syntax, with a few exceptions that are kept here: the
//! depth of the block tree, which blocks are skipped, and the direction of intra prediction (it chooses
//! the order of the coefficients).

use std::sync::Arc;

use crate::codec::bits::unescape;

use super::cabac::{Cabac, Context, start_state};
use super::hevc_head::{self as head, Pps, Read, Slice, Sps};
use super::{Check, Room, Verdict, room};

const PLANAR: u8 = 0;
const DC: u8 = 1;

// Where each syntax element's contexts start.
const SAO_MERGE: usize = 0;
const SAO_TYPE: usize = 1;
const SPLIT: usize = 2;
const BYPASS: usize = 5;
const SKIP: usize = 6;
const QP_DELTA: usize = 9;
const INTRA: usize = 11;
const PART: usize = 12;
const LIKELY_LUMA: usize = 16;
const CHROMA_MODE: usize = 17;
const MERGE: usize = 18;
const MERGE_INDEX: usize = 19;
const DIRECTION: usize = 20;
const REFERENCE: usize = 25;
const MOVE_0: usize = 27;
const MOVE_1: usize = 28;
const PREDICTOR: usize = 29;
const ROOT_CBF: usize = 30;
const TREE: usize = 31;
const CBF_LUMA: usize = 34;
const CBF_CHROMA: usize = 36;
const NO_TRANSFORM: usize = 41;
const RDPCM: usize = 43;
const RDPCM_DIRECTION: usize = 45;
const LAST_X: usize = 47;
const LAST_Y: usize = 65;
const GROUP: usize = 83;
const SIGNIFICANT: usize = 87;
const GREATER_1: usize = 131;
const GREATER_2: usize = 155;
const SCALE: usize = 161;
const SCALE_SIGN: usize = 169;
const CHROMA_OFFSET: usize = 171;
const CHROMA_OFFSET_INDEX: usize = 172;
const CONTEXTS: usize = 173;

/// Start values (tables 9-5 to 9-37), for I, P and B slices.
const START: [[u8; CONTEXTS]; 3] = [
    [
        153, 200, 139, 141, 157, 154, 154, 154, 154, 154, 154, 154, 184, 154, 154, 154, 184, 63,
        154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 153, 138, 138, 111, 141,
        94, 138, 182, 154, 154, 139, 139, 139, 139, 139, 139, 110, 110, 124, 125, 140, 153, 125,
        127, 140, 109, 111, 143, 127, 111, 79, 108, 123, 63, 110, 110, 124, 125, 140, 153, 125,
        127, 140, 109, 111, 143, 127, 111, 79, 108, 123, 63, 91, 171, 134, 141, 111, 111, 125, 110,
        110, 94, 124, 108, 124, 107, 125, 141, 179, 153, 125, 107, 125, 141, 179, 153, 125, 107,
        125, 141, 179, 153, 125, 140, 139, 182, 182, 152, 136, 152, 136, 153, 136, 139, 111, 136,
        139, 111, 141, 111, 140, 92, 137, 138, 140, 152, 138, 139, 153, 74, 149, 92, 139, 107, 122,
        152, 140, 179, 166, 182, 140, 227, 122, 197, 138, 153, 136, 167, 152, 152, 154, 154, 154,
        154, 154, 154, 154, 154, 154, 154, 154, 154,
    ],
    [
        153, 185, 107, 139, 126, 154, 197, 185, 201, 154, 154, 149, 154, 139, 154, 154, 154, 152,
        110, 122, 95, 79, 63, 31, 31, 153, 153, 140, 198, 168, 79, 124, 138, 94, 153, 111, 149,
        107, 167, 154, 154, 139, 139, 139, 139, 139, 139, 125, 110, 94, 110, 95, 79, 125, 111, 110,
        78, 110, 111, 111, 95, 94, 108, 123, 108, 125, 110, 94, 110, 95, 79, 125, 111, 110, 78,
        110, 111, 111, 95, 94, 108, 123, 108, 121, 140, 61, 154, 155, 154, 139, 153, 139, 123, 123,
        63, 153, 166, 183, 140, 136, 153, 154, 166, 183, 140, 136, 153, 154, 166, 183, 140, 136,
        153, 154, 170, 153, 123, 123, 107, 121, 107, 121, 167, 151, 183, 140, 151, 183, 140, 140,
        140, 154, 196, 196, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 137, 169,
        194, 166, 167, 154, 167, 137, 182, 107, 167, 91, 122, 107, 167, 154, 154, 154, 154, 154,
        154, 154, 154, 154, 154, 154, 154,
    ],
    [
        153, 160, 107, 139, 126, 154, 197, 185, 201, 154, 154, 134, 154, 139, 154, 154, 183, 152,
        154, 137, 95, 79, 63, 31, 31, 153, 153, 169, 198, 168, 79, 224, 167, 122, 153, 111, 149,
        92, 167, 154, 154, 139, 139, 139, 139, 139, 139, 125, 110, 124, 110, 95, 94, 125, 111, 111,
        79, 125, 126, 111, 111, 79, 108, 123, 93, 125, 110, 124, 110, 95, 94, 125, 111, 111, 79,
        125, 126, 111, 111, 79, 108, 123, 93, 121, 140, 61, 154, 170, 154, 139, 153, 139, 123, 123,
        63, 124, 166, 183, 140, 136, 153, 154, 166, 183, 140, 136, 153, 154, 166, 183, 140, 136,
        153, 154, 170, 153, 138, 138, 122, 121, 122, 121, 167, 151, 183, 140, 151, 183, 140, 140,
        140, 154, 196, 167, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 122, 169,
        208, 166, 167, 154, 152, 167, 182, 107, 167, 91, 107, 107, 167, 154, 154, 154, 154, 154,
        154, 154, 154, 154, 154, 154, 154,
    ],
];

/// Chroma prediction directions of 4:2:2 (table 8-3).
const DIRECTION_422: [u8; 35] = [
    0, 1, 2, 2, 2, 2, 3, 5, 7, 8, 10, 11, 13, 15, 16, 18, 19, 20, 21, 22, 23, 23, 24, 24, 25, 25,
    26, 27, 27, 28, 28, 29, 29, 30, 31,
];

/// Orders of the coefficients (§6.5.3 to §6.5.5): diagonal, across, down; for blocks of 1, 2, 4 and 8.
type Order = Vec<(u8, u8)>;

fn orders() -> &'static [[Order; 4]; 3] {
    static ORDERS: std::sync::OnceLock<[[Order; 4]; 3]> = std::sync::OnceLock::new();
    ORDERS.get_or_init(|| {
        let make = |f: fn(u8) -> Order| [f(1), f(2), f(4), f(8)];
        [
            make(|n| {
                let mut v = Vec::new();
                for sum in 0..2 * n - 1 {
                    for x in 0..=sum {
                        if x < n && sum - x < n {
                            v.push((x, sum - x));
                        }
                    }
                }
                v
            }),
            make(|n| (0..n * n).map(|i| (i % n, i / n)).collect()),
            make(|n| (0..n * n).map(|i| (i / n, i % n)).collect()),
        ]
    })
}

#[derive(Clone)]
struct State {
    contexts: [Context; CONTEXTS],
    rice: [u8; 4],
}

impl State {
    fn start(h: &Slice) -> State {
        State {
            contexts: std::array::from_fn(|i| start_state(START[h.table][i], h.qp)),
            rice: [0; 4],
        }
    }
}

/// What later blocks need to know about earlier ones, for blocks of 4 by 4 points.
#[derive(Clone, Copy)]
struct Cell {
    /// The slice (its first block, plus one); 0: nothing read yet.
    slice: u32,
    tile: u16,
    depth: u8,
    skipped: bool,
    direction: u8,
}

const NOTHING: Cell = Cell {
    slice: 0,
    tile: 0,
    depth: 0,
    skipped: false,
    direction: DC,
};

/// The blocks of one picture.
struct Picture {
    cells: Vec<Cell>,
    stride: usize,
    /// Raster number of each block in coding order, and its tile.
    order: Vec<(u32, u16)>,
    place: Vec<u32>,
    /// Blocks read so far, in coding order.
    done: usize,
    saved: Option<State>,
    row: Option<State>,
}

impl Picture {
    /// Bytes a picture of this size takes.
    fn memory(s: &Sps) -> usize {
        let blocks = s.columns() as usize * s.rows() as usize;
        let cells = blocks << (2 * (s.ctb - 2));
        blocks * (size_of::<(u32, u16)>() + size_of::<u32>()) + cells * size_of::<Cell>()
    }

    fn new(s: &Sps, p: &Pps) -> Read<Picture> {
        let (w, h) = (s.columns(), s.rows());
        let (cols, rows) = p.tile_bounds(w, h)?;
        let mut order = Vec::with_capacity((w * h) as usize);
        let mut tile = 0;
        for y in rows.windows(2) {
            for x in cols.windows(2) {
                for r in y[0]..y[1] {
                    order.extend((x[0]..x[1]).map(|c| (r * w + c, tile)));
                }
                tile += 1;
            }
        }
        let mut place = vec![0; order.len()];
        for (i, o) in order.iter().enumerate() {
            place[o.0 as usize] = i as u32;
        }
        let stride = ((w as usize) << s.ctb) / 4;
        Ok(Picture {
            cells: vec![NOTHING; stride * (((h as usize) << s.ctb) / 4)],
            stride,
            order,
            place,
            done: 0,
            saved: None,
            row: None,
        })
    }
}

struct Unit {
    bypass: bool,
    intra: bool,
    /// Four luma directions, and four of chroma after the tables.
    luma: [u8; 4],
    chroma: [u8; 4],
    /// The chroma direction is that of luma.
    same: [bool; 4],
    split: bool,
    max_depth: u32,
    whole: bool,
}

struct Reader<'a> {
    c: Cabac<'a>,
    st: State,
    s: &'a Sps,
    p: &'a Pps,
    h: &'a Slice,
    pic: &'a mut Picture,
    slice: u32,
    tile: u16,
    qp_coded: bool,
    offset_coded: bool,
}

/// No coefficient needs longer codes.
const MOST_RICE: u32 = 20;

type Step = Result<(), &'static str>;

impl Reader<'_> {
    #[inline]
    fn bin(&mut self, context: usize) -> bool {
        self.c.bin(&mut self.st.contexts[context])
    }

    /// The cell at a point, when this slice and tile may look at it.
    fn cell(&self, x: i32, y: i32) -> Option<&Cell> {
        if x < 0 || y < 0 {
            return None;
        }
        let c = &self.pic.cells[(y as usize >> 2) * self.pic.stride + (x as usize >> 2)];
        (c.slice == self.slice && c.tile == self.tile).then_some(c)
    }

    fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, f: impl Fn(&mut Cell)) {
        let stride = self.pic.stride;
        for r in y >> 2..(y + h) >> 2 {
            let at = r as usize * stride + (x >> 2) as usize;
            self.pic.cells[at..at + (w >> 2) as usize]
                .iter_mut()
                .for_each(&f);
        }
    }

    /// `most` ones at most, the first ones with contexts.
    fn unary(&mut self, most: u32, first: usize, contexts: u32) -> u32 {
        let mut n = 0;
        while n < most
            && (if n < contexts {
                self.bin(first + n as usize)
            } else {
                self.c.bypass()
            })
        {
            n += 1;
        }
        n
    }

    fn golomb(&mut self, mut k: u32) -> Result<u32, &'static str> {
        let mut v = 0u32;
        while self.c.bypass() {
            v = v.saturating_add(1 << k);
            k += 1;
            if k > 31 {
                return Err("a number is too large");
            }
        }
        Ok(v.saturating_add(self.c.bits(k)))
    }

    fn sao(&mut self, rx: u32, ry: u32) {
        let size = self.s.ctb;
        let (x, y) = ((rx << size) as i32, (ry << size) as i32);
        if self.cell(x - 1, y).is_some() && self.bin(SAO_MERGE) {
            return;
        }
        if self.cell(x, y - 1).is_some() && self.bin(SAO_MERGE) {
            return;
        }
        let mut kind = 0;
        for c in 0..if self.s.chroma != 0 { 3 } else { 1 } {
            if !self.h.sao[(c > 0) as usize] {
                continue;
            }
            if c < 2 {
                kind = match self.bin(SAO_TYPE) {
                    false => 0,
                    true => 1 + self.c.bypass() as u32,
                };
            }
            if kind == 0 {
                continue;
            }
            let most = (1 << (self.s.depth[(c > 0) as usize].min(10) - 5)) - 1;
            let mut set = 0;
            for _ in 0..4 {
                set += (self.unary(most, 0, 0) > 0) as u32;
            }
            if kind == 1 {
                self.c.bits(set + 5);
            } else if c < 2 {
                self.c.bits(2);
            }
        }
    }

    fn tree(&mut self, x: u32, y: u32, log2: u32, depth: u8) -> Step {
        let size = 1 << log2;
        let split = if x + size <= self.s.width && y + size <= self.s.height && log2 > self.s.min_cb
        {
            let deeper = |c: Option<&Cell>| c.is_some_and(|c| c.depth > depth) as usize;
            let k = deeper(self.cell(x as i32 - 1, y as i32))
                + deeper(self.cell(x as i32, y as i32 - 1));
            self.bin(SPLIT + k)
        } else {
            log2 > self.s.min_cb
        };
        let own = |d: u32| log2 + d >= self.s.ctb;
        if self.p.qp_delta.is_some_and(own) {
            self.qp_coded = false;
        }
        if self.h.chroma_offsets && self.p.chroma_offsets.is_some_and(|o| own(o.0)) {
            self.offset_coded = false;
        }
        if !split {
            return self.unit(x, y, log2, depth);
        }
        let half = size / 2;
        for (dx, dy) in [(0, 0), (half, 0), (0, half), (half, half)] {
            if x + dx < self.s.width && y + dy < self.s.height {
                self.tree(x + dx, y + dy, log2 - 1, depth + 1)?;
            }
        }
        if self.c.past_the_end() {
            return Err("the slice is longer than its data");
        }
        Ok(())
    }

    fn unit(&mut self, x: u32, y: u32, log2: u32, depth: u8) -> Step {
        let size = 1u32 << log2;
        let bypass = self.p.bypass && self.bin(BYPASS);
        let (slice, tile) = (self.slice, self.tile);
        let mut skipped = false;
        if self.h.kind != 2 {
            let k = [(x as i32 - 1, y as i32), (x as i32, y as i32 - 1)]
                .iter()
                .filter(|p| self.cell(p.0, p.1).is_some_and(|c| c.skipped))
                .count();
            skipped = self.bin(SKIP + k);
        }
        let fresh = Cell {
            slice,
            tile,
            depth,
            skipped,
            direction: DC,
        };
        if skipped {
            self.merge_index();
            self.fill(x, y, size, size, |c| *c = fresh);
            return Ok(());
        }
        let intra = self.h.kind == 2 || self.bin(INTRA);
        let mut parts: Vec<(u32, u32)> = vec![(size, size)];
        let mut whole = true;
        let mut quarters = false;
        if !intra || log2 == self.s.min_cb {
            whole = self.bin(PART);
            if !whole && intra {
                quarters = true;
            } else if !whole {
                parts = self.parts(size, log2);
            }
        }
        // Later blocks may ask about this one from here on.
        self.fill(x, y, size, size, |c| *c = fresh);
        let mut u = Unit {
            bypass,
            intra,
            luma: [DC; 4],
            chroma: [DC; 4],
            same: [false; 4],
            split: quarters,
            max_depth: self.s.tree_inter,
            whole,
        };
        let mut coded = true;
        if intra {
            if let Some(pcm) = self
                .s
                .pcm
                .filter(|p| whole && (p.min..=p.max).contains(&log2))
            {
                if self.c.terminate() {
                    return self.raw(log2, pcm);
                }
            }
            self.directions(&mut u, x, y, size);
            u.max_depth = self.s.tree_intra + quarters as u32;
        } else {
            let mut merged = false;
            for (w, h) in parts {
                merged = self.motion(w, h, depth)?;
            }
            if !(whole && merged) {
                coded = self.bin(ROOT_CBF);
            }
        }
        if coded {
            self.transforms(&u, (x, y), log2, 0, 0, [[true; 2]; 2])?;
        }
        Ok(())
    }

    fn merge_index(&mut self) {
        if self.h.merge > 1 {
            self.unary(self.h.merge - 1, MERGE_INDEX, 1);
        }
    }

    /// The parts of an inter block, when it is not one whole.
    fn parts(&mut self, size: u32, log2: u32) -> Vec<(u32, u32)> {
        let across = self.bin(PART + 1);
        let pair = |a: u32| {
            if across {
                vec![(size, a), (size, size - a)]
            } else {
                vec![(a, size), (size - a, size)]
            }
        };
        if log2 == self.s.min_cb {
            if !across && log2 > 3 && !self.bin(PART + 2) {
                return vec![(size / 2, size / 2); 4];
            }
            return pair(size / 2);
        }
        if !self.s.amp || self.bin(PART + 3) {
            return pair(size / 2);
        }
        pair(if self.c.bypass() {
            size / 4 * 3
        } else {
            size / 4
        })
    }

    /// True when the part takes its motion from a neighbour.
    fn motion(&mut self, w: u32, h: u32, depth: u8) -> Result<bool, &'static str> {
        if self.bin(MERGE) {
            self.merge_index();
            return Ok(true);
        }
        let (mut l0, mut l1) = (true, false);
        if self.h.kind == 0 {
            if w + h != 12 && self.bin(DIRECTION + depth as usize) {
                l1 = true;
            } else if self.bin(DIRECTION + 4) {
                (l0, l1) = (false, true);
            }
        }
        for (list, used) in [l0, l1].into_iter().enumerate() {
            if !used {
                continue;
            }
            if self.h.refs[list] > 1 {
                self.unary(self.h.refs[list] - 1, REFERENCE, 2);
            }
            if !(list == 1 && l0 && self.h.mvd_l1_zero) {
                let some = [self.bin(MOVE_0), self.bin(MOVE_0)];
                let more = some.map(|s| s && self.bin(MOVE_1));
                for (s, m) in some.into_iter().zip(more) {
                    if m && self.golomb(1)? > 1 << 15 {
                        return Err("a motion is too long");
                    }
                    if s {
                        self.c.bypass();
                    }
                }
            }
            self.bin(PREDICTOR);
        }
        Ok(false)
    }

    fn raw(&mut self, log2: u32, pcm: head::Pcm) -> Step {
        let (ends, at) = self.c.finish();
        let luma = pcm.depth[0] as usize * (1 << (2 * log2));
        let chroma = pcm.depth[1] as usize
            * match self.s.chroma {
                0 => 0,
                1 => 1 << (2 * log2 - 1),
                2 => 1 << (2 * log2),
                _ => 2 << (2 * log2),
            };
        if !ends {
            return Err("raw samples do not start at a byte");
        }
        self.c.restart(at + (luma + chroma).div_ceil(8));
        Ok(())
    }

    /// The directions of intra prediction (§8.4.2, §8.4.3).
    fn directions(&mut self, u: &mut Unit, x: u32, y: u32, size: u32) {
        let n = if u.split { 4 } else { 1 };
        let part = size >> u.split as u32;
        let likely: Vec<bool> = (0..n).map(|_| self.bin(LIKELY_LUMA)).collect();
        for (i, likely) in likely.into_iter().enumerate() {
            let (px, py) = (x + part * (i as u32 & 1), y + part * (i as u32 >> 1));
            let a = self
                .cell(px as i32 - 1, py as i32)
                .map_or(DC, |c| c.direction);
            let b = if py & ((1 << self.s.ctb) - 1) == 0 {
                DC
            } else {
                self.cell(px as i32, py as i32 - 1)
                    .map_or(DC, |c| c.direction)
            };
            let mut near: [u8; 3] = if a == b {
                if a < 2 {
                    [PLANAR, DC, 26]
                } else {
                    [a, 2 + (a + 29) % 32, 2 + (a - 2 + 1) % 32]
                }
            } else {
                let third = if a != PLANAR && b != PLANAR {
                    PLANAR
                } else if a != DC && b != DC {
                    DC
                } else {
                    26
                };
                [a, b, third]
            };
            let mode = if likely {
                near[self.unary(2, 0, 0) as usize]
            } else {
                near.sort_unstable();
                let mut m = self.c.bits(5) as u8;
                for c in near {
                    m += (m >= c) as u8;
                }
                m
            };
            u.luma[i] = mode;
            self.fill(px, py, part.max(4), part.max(4), |c| c.direction = mode);
        }
        if self.s.chroma == 0 {
            return;
        }
        for i in 0..if self.s.chroma == 3 { n } else { 1 } {
            let luma = u.luma[i];
            let (mut mode, mut same) = (luma, true);
            if self.bin(CHROMA_MODE) {
                same = false;
                mode = [PLANAR, 26, 10, DC][self.c.bits(2) as usize];
                if mode == luma {
                    mode = 34;
                }
            }
            if self.s.chroma == 2 {
                mode = DIRECTION_422[mode as usize];
            }
            u.chroma[i] = mode;
            u.same[i] = same;
        }
        if n == 1 || self.s.chroma != 3 {
            u.chroma = [u.chroma[0]; 4];
            u.same = [u.same[0]; 4];
        }
        if n == 1 {
            u.luma = [u.luma[0]; 4];
        }
    }

    /// `cbf`: for the two chroma planes, whether each of up to two blocks above has coefficients.
    fn transforms(
        &mut self,
        u: &Unit,
        at: (u32, u32),
        log2: u32,
        depth: u32,
        index: usize,
        above: [[bool; 2]; 2],
    ) -> Step {
        let s = self.s;
        let forced = s.tree_inter == 0 && !u.intra && !u.whole && depth == 0;
        let quarters = u.split && depth == 0;
        let split = if log2 <= s.max_tb && log2 > s.min_tb && depth < u.max_depth && !quarters {
            self.bin(TREE + 5 - log2 as usize)
        } else {
            log2 > s.max_tb || quarters || forced
        };
        let mut cbf = [[false; 2]; 2];
        if log2 > 2 && s.chroma != 0 || s.chroma == 3 {
            for (c, above) in cbf.iter_mut().zip(above) {
                if above[0] || above[1] {
                    c[0] = self
                        .c
                        .bin(&mut self.st.contexts[CBF_CHROMA + depth as usize]);
                    if s.chroma == 2 && (!split || log2 == 3) {
                        c[1] = self
                            .c
                            .bin(&mut self.st.contexts[CBF_CHROMA + depth as usize]);
                    }
                }
            }
        } else if log2 == 2 && s.chroma != 0 && depth > 0 {
            cbf = above;
        }
        if split {
            let half = 1 << (log2 - 1);
            for (i, (dx, dy)) in [(0, 0), (half, 0), (0, half), (half, half)]
                .into_iter()
                .enumerate()
            {
                // The four parts of an intra block each have a direction.
                let k = if depth == 0 { i } else { index };
                let blk = if log2 == 3 { i } else { 4 };
                self.child(u, (at.0 + dx, at.1 + dy), log2 - 1, depth + 1, k, blk, cbf)?;
            }
            return Ok(());
        }
        self.leaf(u, at, log2, depth, index, 4, cbf)
    }

    #[allow(clippy::too_many_arguments)]
    fn child(
        &mut self,
        u: &Unit,
        at: (u32, u32),
        log2: u32,
        depth: u32,
        index: usize,
        blk: usize,
        above: [[bool; 2]; 2],
    ) -> Step {
        if log2 == 2 && self.s.chroma != 3 {
            // 4 by 4 luma blocks share the chroma of the block above.
            return self.leaf(u, at, log2, depth, index, blk, above);
        }
        self.transforms(u, at, log2, depth, index, above)
    }

    #[allow(clippy::too_many_arguments)]
    fn leaf(
        &mut self,
        u: &Unit,
        _at: (u32, u32),
        log2: u32,
        depth: u32,
        index: usize,
        blk: usize,
        cbf: [[bool; 2]; 2],
    ) -> Step {
        let chroma = self.s.chroma != 0 && cbf.iter().flatten().any(|&c| c);
        let luma = if u.intra || depth != 0 || chroma {
            self.bin(CBF_LUMA + (depth == 0) as usize)
        } else {
            true
        };
        if !luma && !chroma {
            return Ok(());
        }
        if self.p.qp_delta.is_some() && !self.qp_coded {
            self.qp_coded = true;
            let mut n = self.bin(QP_DELTA) as u32;
            while n > 0 && n < 5 && self.bin(QP_DELTA + 1) {
                n += 1;
            }
            if n == 5 {
                n += self.golomb(0)?;
            }
            if n > 26 + self.s.depth[0] * 3 {
                return Err("a quantizer step is too large");
            }
            if n > 0 {
                self.c.bypass();
            }
        }
        if self.h.chroma_offsets && chroma && !u.bypass && !self.offset_coded {
            self.offset_coded = true;
            if self.bin(CHROMA_OFFSET) {
                let more = self.p.chroma_offsets.map_or(0, |o| o.1);
                for _ in 0..more {
                    if !self.bin(CHROMA_OFFSET_INDEX) {
                        break;
                    }
                }
            }
        }
        let part = if u.split { index } else { 0 };
        if luma {
            self.coefficients(u, log2, 0, u.luma[part])?;
        }
        if log2 > 2 || self.s.chroma == 3 {
            let size = log2 - (self.s.chroma != 3) as u32;
            for (c, has) in cbf.into_iter().enumerate() {
                if self.p.cross_component && luma && (!u.intra || u.same[part]) {
                    let mut n = 0;
                    while n < 4 && self.bin(SCALE + 4 * c + n) {
                        n += 1;
                    }
                    if n > 0 {
                        self.bin(SCALE_SIGN + c);
                    }
                }
                for h in has {
                    if h && self.s.chroma != 0 {
                        self.coefficients(u, size, c + 1, u.chroma[part])?;
                    }
                }
            }
        } else if blk == 3 {
            for (c, has) in cbf.into_iter().enumerate() {
                for h in has {
                    if h && self.s.chroma != 0 {
                        self.coefficients(u, 2, c + 1, u.chroma[0])?;
                    }
                }
            }
        }
        Ok(())
    }

    /// §7.3.8.11.
    fn coefficients(&mut self, u: &Unit, log2: u32, plane: usize, direction: u8) -> Step {
        let c = (plane > 0) as usize;
        let mut plain = false;
        if self.p.transform_skip && !u.bypass && log2 <= self.p.max_skip {
            plain = self.bin(NO_TRANSFORM + c);
        }
        let untouched = plain || u.bypass;
        let mut explicit = false;
        if !u.intra && self.s.explicit_rdpcm && untouched {
            explicit = self.bin(RDPCM + c);
            if explicit {
                self.bin(RDPCM_DIRECTION + c);
            }
        }
        let (offset, shift) = if c == 0 {
            (3 * (log2 - 2) + ((log2 - 1) >> 2), (log2 + 1) >> 2)
        } else {
            (15, log2 - 2)
        };
        let mut last = [0u32; 2];
        for (l, first) in last.iter_mut().zip([LAST_X, LAST_Y]) {
            while *l < 2 * log2 - 1
                && self
                    .c
                    .bin(&mut self.st.contexts[first + (offset + (*l >> shift)) as usize])
            {
                *l += 1;
            }
        }
        for l in &mut last {
            if *l > 3 {
                let n = (*l >> 1) - 1;
                *l = (1 << n) * (2 + (*l & 1)) + self.c.bits(n);
            }
        }
        let scan = if u.intra && (log2 == 2 || log2 == 3 && (c == 0 || self.s.chroma == 3)) {
            match direction {
                6..=14 => 2,
                22..=30 => 1,
                _ => 0,
            }
        } else {
            0
        };
        if scan == 2 {
            last.swap(0, 1);
        }
        let [lx, ly] = last;
        let groups = &orders()[scan][log2 as usize - 2];
        let inside = &orders()[scan][2];
        let find = |o: &Order, x: u32, y: u32| {
            o.iter()
                .position(|p| (p.0 as u32, p.1 as u32) == (x, y))
                .unwrap_or(0)
        };
        let last_group = find(groups, lx >> 2, ly >> 2);
        let last_inside = find(inside, lx & 3, ly & 3);
        let mut coded = [[false; 9]; 9];
        let mut above_1 = 1usize;
        let hide = self.p.sign_hiding
            && !(u.bypass
                || u.intra && self.s.implicit_rdpcm && untouched && matches!(direction, 10 | 26)
                || explicit);
        for g in (0..=last_group).rev() {
            let (gx, gy) = (groups[g].0 as usize, groups[g].1 as usize);
            let right = coded[gy][gx + 1];
            let below = coded[gy + 1][gx];
            let mut guess = false;
            let has = if g < last_group && g > 0 {
                guess = true;
                self.bin(GROUP + (right || below) as usize + 2 * c)
            } else {
                true
            };
            coded[gy][gx] = has;
            if !has {
                continue;
            }
            let mut found = [0u8; 16];
            let mut n = 0;
            let from = if g == last_group {
                found[0] = last_inside as u8;
                n = 1;
                last_inside
            } else {
                16
            };
            for k in (0..from).rev() {
                if k == 0 && guess {
                    // The group has one, and it is not another.
                    found[n] = 0;
                    n += 1;
                    break;
                }
                let (x, y) = (inside[k].0 as usize, inside[k].1 as usize);
                let ctx = if self.s.skip_context && untouched {
                    if c == 0 { 42 } else { 43 }
                } else {
                    let near = right as usize | (below as usize) << 1;
                    significant(log2, scan, c, (gx, gy), (x, y), near)
                };
                if self.bin(SIGNIFICANT + ctx) {
                    found[n] = k as u8;
                    n += 1;
                    guess = false;
                }
            }
            if n == 0 {
                continue;
            }
            let mut set = if g == 0 || c > 0 { 0 } else { 2 };
            if g != last_group && above_1 == 0 {
                set += 1;
            }
            above_1 = 1;
            let mut level = [1u32; 16];
            let mut first_big = None;
            for (i, l) in level.iter_mut().enumerate().take(n.min(8)) {
                let ctx = GREATER_1 + set * 4 + above_1 + 16 * c;
                if self.c.bin(&mut self.st.contexts[ctx]) {
                    *l = 2;
                    above_1 = 0;
                    first_big = first_big.or(Some(i));
                } else if above_1 > 0 && above_1 < 3 {
                    above_1 += 1;
                }
            }
            if let Some(i) = first_big {
                level[i] += self.bin(GREATER_2 + set + 4 * c) as u32;
            }
            let hidden = hide && found[0] - found[n - 1] > 3;
            self.c.bits(n as u32 - hidden as u32);
            let kind = 2 * (c == 0) as usize + untouched as usize;
            let mut rice = if self.s.persistent_rice {
                self.st.rice[kind] as u32 / 4
            } else {
                0
            };
            let mut first = true;
            for (i, &l) in level.iter().enumerate().take(n) {
                let full = if i >= 8 {
                    1
                } else if first_big.is_none_or(|f| f == i) && first_big.is_some() {
                    3
                } else {
                    2
                };
                if l != full {
                    continue;
                }
                let more = self.remaining(rice)?;
                if l + more > 3 << rice {
                    rice = (rice + 1).min(if self.s.persistent_rice { MOST_RICE } else { 4 });
                }
                if l.saturating_add(more) > 1 << 16 {
                    return Err("a coefficient is too large");
                }
                if first && self.s.persistent_rice {
                    let r = &mut self.st.rice[kind];
                    if more >= 3 << (*r / 4) {
                        *r = (*r + 1).min(4 * MOST_RICE as u8);
                    } else if 2 * more < 1 << (*r / 4) && *r > 0 {
                        *r -= 1;
                    }
                }
                first = false;
            }
        }
        Ok(())
    }

    /// `coeff_abs_level_remaining` (§9.3.3.11).
    fn remaining(&mut self, rice: u32) -> Result<u32, &'static str> {
        let mut prefix = 0;
        while self.c.bypass() {
            prefix += 1;
            if prefix > 20 {
                return Err("a coefficient is too large");
            }
        }
        // A coefficient has 16 bits.
        if prefix > 3 && prefix - 3 + rice > 24 {
            return Err("a coefficient is too large");
        }
        Ok(if prefix <= 3 {
            (prefix << rice) + self.c.bits(rice)
        } else {
            (((1 << (prefix - 3)) + 3 - 1) << rice) + self.c.bits(prefix - 3 + rice)
        })
    }
}

/// The context of `sig_coeff_flag` (§9.3.4.2.5).
fn significant(
    log2: u32,
    scan: usize,
    c: usize,
    group: (usize, usize),
    at: (usize, usize),
    near: usize,
) -> usize {
    let (x, y) = at;
    let k = if log2 == 2 {
        [0, 1, 4, 5, 2, 3, 4, 5, 6, 6, 8, 8, 7, 7, 8, 8][y * 4 + x]
    } else if (x, y) == (0, 0) && group == (0, 0) {
        0
    } else {
        let k = match near {
            0 if x + y == 0 => 2,
            0 => (x + y < 3) as usize,
            1 => 2usize.saturating_sub(y),
            2 => 2usize.saturating_sub(x),
            _ => 2,
        };
        if c == 0 {
            k + if group != (0, 0) { 3 } else { 0 }
                + match (log2, scan) {
                    (3, 0) => 9,
                    (3, _) => 15,
                    _ => 21,
                }
        } else {
            k + if log2 == 3 { 9 } else { 12 }
        }
    };
    k + 27 * c
}

/// Reads one slice segment. `rbsp` starts at the slice data.
fn segment(rbsp: &[u8], s: &Sps, p: &Pps, h: &Slice, pic: &mut Picture) -> Step {
    if *pic.place.get(h.address as usize).ok_or("address")? as usize != pic.done {
        return Err("blocks are missing before the slice");
    }
    let w = s.columns();
    // A dependent part belongs to the slice before it.
    let slice = if h.dependent {
        let before = pic.order[pic.done - 1].0;
        let (x, y) = ((before % w) << s.ctb, (before / w) << s.ctb);
        pic.cells[(y as usize >> 2) * pic.stride + (x as usize >> 2)].slice
    } else {
        h.address + 1
    };
    let start = State::start(h);
    let mut r = Reader {
        c: Cabac::new(rbsp, 0),
        st: start.clone(),
        s,
        p,
        h,
        slice,
        tile: 0,
        pic,
        qp_coded: false,
        offset_coded: false,
    };
    let mut begin = true;
    loop {
        let (block, tile) = r.pic.order[r.pic.done];
        let (rx, ry) = (block % w, block / w);
        let new_tile = r.pic.done == 0 || r.pic.order[r.pic.done - 1].1 != tile;
        r.tile = tile;
        let (x, y) = (rx << s.ctb, ry << s.ctb);
        let first_column =
            rx == 0 || r.pic.order[r.pic.place[block as usize - 1] as usize].1 != tile;
        if begin || new_tile || p.sync && first_column {
            r.st = if new_tile {
                start.clone()
            } else if p.sync && first_column {
                // The state behind the second block of the row above.
                let above = r.cell((x + (1 << s.ctb)) as i32, y as i32 - 1).is_some()
                    && x + (1 << s.ctb) < w << s.ctb;
                match r.pic.row.clone().filter(|_| above) {
                    Some(st) => st,
                    None => start.clone(),
                }
            } else if h.dependent {
                r.pic.saved.clone().ok_or("nothing to go on from")?
            } else {
                start.clone()
            };
        }
        begin = false;
        if h.sao[0] || h.sao[1] {
            r.sao(rx, ry);
        }
        r.tree(x, y, s.ctb, 0)?;
        if r.c.past_the_end() {
            return Err("the slice is longer than its data");
        }
        r.pic.done += 1;
        let ends = r.c.terminate();
        if p.sync {
            let second = if first_column {
                // A tile, or a picture, of one column has no second block.
                false
            } else {
                rx == 1 || {
                    let two = r.pic.place[block as usize - 2] as usize;
                    r.pic.order[two].1 != tile
                }
            };
            if second {
                r.pic.row = Some(r.st.clone());
            }
        }
        if ends {
            r.pic.saved = Some(r.st.clone());
            let (good, next) = r.c.finish();
            // Zero words may follow (§7.3.2.10), each behind a byte that is not in `rbsp`.
            return if good && rbsp.get(next..).is_none_or(|b| b.iter().all(|&x| x == 0)) {
                Ok(())
            } else {
                Err("the slice does not end where its data ends")
            };
        }
        let Some(&(next, tile_after)) = r.pic.order.get(r.pic.done) else {
            return Err("the picture is full and the slice goes on");
        };
        let new_row = p.sync
            && (next % w == 0
                || r.pic.order[r.pic.place[next as usize - 1] as usize].1 != tile_after);
        if tile_after != tile || new_row {
            if !r.c.terminate() {
                return Err("a part does not end");
            }
            let (good, at) = r.c.finish();
            if !good {
                return Err("a part does not end where its data ends");
            }
            r.c.restart(at);
        }
    }
}

struct Sets {
    sps: Vec<Sps>,
    pps: Vec<Pps>,
}

impl Sets {
    fn take(&mut self, kind: u8, rbsp: &[u8]) -> Read<()> {
        if kind == 33 {
            let s = head::sps(rbsp)?;
            self.sps.retain(|x| x.id != s.id);
            self.sps.push(s);
        } else if kind == 34 {
            let p = head::pps(rbsp)?;
            self.pps.retain(|x| x.id != p.id);
            self.pps.push(p);
        }
        Ok(())
    }
}

/// `entry`: the sample entry.
pub(super) fn check(entry: &[u8]) -> Option<Check> {
    let at = memchr::memmem::find(entry, b"hvcC")? + 4;
    let c = entry.get(at..)?;
    let length = (c.get(21)? & 3) as usize + 1;
    let mut sets = Sets {
        sps: Vec::new(),
        pps: Vec::new(),
    };
    let mut at = 23;
    for _ in 0..*c.get(22)? {
        let count = u16::from_be_bytes([*c.get(at + 1)?, *c.get(at + 2)?]);
        at += 3;
        for _ in 0..count {
            let n = u16::from_be_bytes([*c.get(at)?, *c.get(at + 1)?]) as usize;
            let nal = c.get(at + 2..at + 2 + n)?;
            at += 2 + n;
            // The sets of a second layer (depth, the other eye) are not read.
            if n > 2 && nal[0] & 1 == 0 && nal[1] >> 3 == 0 {
                sets.take(nal[0] >> 1 & 63, &unescape(&nal[2..])).ok()?;
            }
        }
    }
    let sets = Arc::new(sets);
    Some(Box::new(move |b| sample(b, length, &sets)))
}

fn sample(b: &[u8], length: usize, sets: &Sets) -> Verdict {
    let mut own: Option<Sets> = None;
    let mut pic: Option<(Picture, Room)> = None;
    let mut before: Option<Slice> = None;
    let mut at = 0;
    while at + length <= b.len() {
        let n = b[at..at + length]
            .iter()
            .fold(0usize, |a, &x| a << 8 | x as usize);
        at += length;
        let Some(nal) = at.checked_add(n).and_then(|e| b.get(at..e)) else {
            return Verdict::Broken;
        };
        at += n;
        if n < 3 {
            if n > 0 || b[at..].iter().all(|&x| x == 0) {
                continue;
            }
            return Verdict::Broken;
        }
        let kind = nal[0] >> 1 & 63;
        if nal[0] & 0x80 != 0 {
            return Verdict::Broken;
        }
        // Other layers build on this one and have settings of their own.
        if nal[0] & 1 != 0 || nal[1] >> 3 != 0 {
            continue;
        }
        if kind == 33 || kind == 34 {
            let s = own.get_or_insert_with(|| Sets {
                sps: sets.sps.clone(),
                pps: sets.pps.clone(),
            });
            match s.take(kind, &unescape(&nal[2..])) {
                Ok(()) => continue,
                Err(e) if head::is_unknown(&e) => return Verdict::Unknown,
                Err(_) => return Verdict::Broken,
            }
        }
        if kind > 31 {
            continue;
        }
        let s = own.as_ref().unwrap_or(sets);
        if s.sps.is_empty() || s.pps.is_empty() {
            return Verdict::Unknown;
        }
        let rbsp = unescape(nal);
        let Ok(h) = head::slice(&rbsp, &s.sps, &s.pps, before.as_ref()) else {
            return Verdict::Broken;
        };
        let (sps, pps) = (&s.sps[h.sps], &s.pps[h.pps]);
        if h.first {
            if pic.is_some() {
                // Two pictures in one sample (two fields, for example).
                if pic.as_ref().is_some_and(|p| p.0.done != p.0.order.len()) {
                    return Verdict::Broken;
                }
            }
            // The old one goes first: a reader holds one at a time.
            drop(pic.take());
            let Some(room) = room(Picture::memory(sps), b.len()) else {
                return Verdict::Unknown;
            };
            match Picture::new(sps, pps) {
                Ok(p) => pic = Some((p, room)),
                Err(_) => return Verdict::Broken,
            }
        }
        let Some((p, _)) = &mut pic else {
            return Verdict::Broken;
        };
        if p.done >= p.order.len()
            || p.order.len() != (sps.columns() * sps.rows()) as usize
            || segment(&rbsp[h.bytes..], sps, pps, &h, p).is_err()
        {
            return Verdict::Broken;
        }
        before = Some(h);
    }
    match pic {
        Some((p, _)) if p.done == p.order.len() => Verdict::Whole,
        Some(_) => Verdict::Broken,
        None => Verdict::Unknown,
    }
}
