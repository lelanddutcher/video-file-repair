//! The arithmetic decoder of HEVC (ITU-T H.265 §9.3.4.3) and H.264, which is the same, with the place of every bit it reads.

/// `rangeTabLps` (table 9-52), by probability state and range quarter.
const LPS: [[u8; 4]; 64] = [
    [128, 176, 208, 240],
    [128, 167, 197, 227],
    [128, 158, 187, 216],
    [123, 150, 178, 205],
    [116, 142, 169, 195],
    [111, 135, 160, 185],
    [105, 128, 152, 175],
    [100, 122, 144, 166],
    [95, 116, 137, 158],
    [90, 110, 130, 150],
    [85, 104, 123, 142],
    [81, 99, 117, 135],
    [77, 94, 111, 128],
    [73, 89, 105, 122],
    [69, 85, 100, 116],
    [66, 80, 95, 110],
    [62, 76, 90, 104],
    [59, 72, 86, 99],
    [56, 69, 81, 94],
    [53, 65, 77, 89],
    [51, 62, 73, 85],
    [48, 59, 69, 80],
    [46, 56, 66, 76],
    [43, 53, 63, 72],
    [41, 50, 59, 69],
    [39, 48, 56, 65],
    [37, 45, 54, 62],
    [35, 43, 51, 59],
    [33, 41, 48, 56],
    [32, 39, 46, 53],
    [30, 37, 43, 50],
    [29, 35, 41, 48],
    [27, 33, 39, 45],
    [26, 31, 37, 43],
    [24, 30, 35, 41],
    [23, 28, 33, 39],
    [22, 27, 32, 37],
    [21, 26, 30, 35],
    [20, 24, 29, 33],
    [19, 23, 27, 31],
    [18, 22, 26, 30],
    [17, 21, 25, 28],
    [16, 20, 23, 27],
    [15, 19, 22, 25],
    [14, 18, 21, 24],
    [14, 17, 20, 23],
    [13, 16, 19, 22],
    [12, 15, 18, 21],
    [12, 14, 17, 20],
    [11, 14, 16, 19],
    [11, 13, 15, 18],
    [10, 12, 15, 17],
    [10, 12, 14, 16],
    [9, 11, 13, 15],
    [9, 11, 12, 14],
    [8, 10, 12, 14],
    [8, 9, 11, 13],
    [7, 9, 11, 12],
    [7, 9, 10, 12],
    [7, 8, 10, 11],
    [6, 8, 9, 11],
    [6, 7, 9, 10],
    [6, 7, 8, 9],
    [2, 2, 2, 2],
];

/// `transIdxLps` (table 9-53).
const AFTER_LPS: [u8; 64] = [
    0, 0, 1, 2, 2, 4, 4, 5, 6, 7, 8, 9, 9, 11, 11, 12, 13, 13, 15, 15, 16, 16, 18, 18, 19, 19, 21,
    21, 22, 22, 23, 24, 24, 25, 26, 26, 27, 27, 28, 29, 29, 30, 30, 30, 31, 32, 32, 33, 33, 33, 34,
    34, 35, 35, 35, 36, 36, 36, 37, 37, 37, 38, 38, 63,
];

/// One adaptive probability: the state times two, plus the more likely value.
pub(super) type Context = u8;

/// The state of a context at the start of a slice (§9.3.2.2).
pub(super) fn start_state(value: u8, qp: i32) -> Context {
    start_on(
        (value >> 4) as i32 * 5 - 45,
        (value & 15) as i32 * 8 - 16,
        qp,
    )
}

/// The same from a line over the quantizer: its slope and where it starts (ITU-T H.264 §9.3.1.1).
pub(super) fn start_on(slope: i32, offset: i32, qp: i32) -> Context {
    let pre = (((slope * qp.clamp(0, 51)) >> 4) + offset).clamp(1, 126);
    if pre <= 63 {
        ((63 - pre) as u8) << 1
    } else {
        ((pre - 64) as u8) << 1 | 1
    }
}

pub(super) struct Cabac<'a> {
    data: &'a [u8],
    /// Next byte to load.
    next: usize,
    range: u32,
    /// The 9 bits the standard calls `ivlOffset`, with `ahead` bits behind them.
    value: u64,
    ahead: u32,
}

impl<'a> Cabac<'a> {
    /// Starts at byte `at`.
    pub(super) fn new(data: &'a [u8], at: usize) -> Self {
        let mut c = Cabac {
            data,
            next: at,
            range: 510,
            value: 0,
            ahead: 0,
        };
        for _ in 0..2 {
            c.value = c.value << 8 | c.byte();
        }
        c.ahead = 7;
        c
    }

    fn byte(&mut self) -> u64 {
        let b = self.data.get(self.next).copied().unwrap_or(0);
        self.next += 1;
        b as u64
    }

    #[inline]
    fn fill(&mut self) {
        while self.ahead <= 40 {
            self.value = self.value << 8 | self.byte();
            self.ahead += 8;
        }
    }

    /// Starts anew at byte `at`. The contexts are not touched.
    pub(super) fn restart(&mut self, at: usize) {
        *self = Cabac::new(self.data, at);
    }

    /// Bits read so far, from the start of the data.
    pub(super) fn position(&self) -> usize {
        self.next * 8 - self.ahead as usize
    }

    /// More was read than there is.
    pub(super) fn past_the_end(&self) -> bool {
        self.position() > self.data.len() * 8
    }

    #[inline]
    pub(super) fn bin(&mut self, c: &mut Context) -> bool {
        if self.ahead < 8 {
            self.fill();
        }
        let state = (*c >> 1) as usize;
        let likely = *c & 1;
        let lps = LPS[state][(self.range >> 6 & 3) as usize] as u32;
        self.range -= lps;
        let scaled = (self.range as u64) << self.ahead;
        if self.value < scaled {
            if state < 62 {
                *c += 2;
            }
            if self.range < 256 {
                self.range <<= 1;
                self.ahead -= 1;
            }
            likely == 1
        } else {
            self.value -= scaled;
            let n = lps.leading_zeros() - 23;
            self.range = lps << n;
            self.ahead -= n;
            let flip = (state == 0) as u8;
            *c = AFTER_LPS[state] << 1 | (likely ^ flip);
            likely == 0
        }
    }

    #[inline]
    pub(super) fn bypass(&mut self) -> bool {
        if self.ahead == 0 {
            self.fill();
        }
        self.ahead -= 1;
        let scaled = (self.range as u64) << self.ahead;
        if self.value >= scaled {
            self.value -= scaled;
            true
        } else {
            false
        }
    }

    pub(super) fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |a, _| a << 1 | self.bypass() as u32)
    }

    /// The bin that ends a slice, a part of one, or comes before raw samples. After a true one the bit
    /// before [`Cabac::position`] is the last of the coded data: a 1 (§9.3.2.5).
    pub(super) fn terminate(&mut self) -> bool {
        if self.ahead < 8 {
            self.fill();
        }
        self.range -= 2;
        let scaled = (self.range as u64) << self.ahead;
        if self.value >= scaled {
            return true;
        }
        if self.range < 256 {
            self.range <<= 1;
            self.ahead -= 1;
        }
        false
    }

    /// After a true [`Cabac::terminate`]: whether the last bit is 1 and the rest of its byte is 0, and
    /// where the next byte is.
    pub(super) fn finish(&self) -> (bool, usize) {
        let (rest, next) = self.rest();
        (rest == Some(0x80), next)
    }

    /// The same for a slice of H.264. x264 also sets the very last bit in every other slice.
    pub(super) fn finish_h264(&self) -> (bool, usize) {
        let last = (self.position() - 1) % 8;
        let (rest, next) = self.rest();
        let whole = rest.is_some_and(|b| b == 0x80 || last < 7 && b == 0x80 | 1 << last);
        (whole, next)
    }

    /// The last bit read and those behind it in its byte, moved to the top; and where the next byte is.
    fn rest(&self) -> (Option<u8>, usize) {
        let last = self.position() - 1;
        let byte = self.data.get(last / 8);
        (byte.map(|b| b << (last % 8)), last / 8 + 1)
    }
}
