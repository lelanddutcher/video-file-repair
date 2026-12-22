//! How exact a number may be when it leaves (`docs/design/agent-privacy.md` §5).
//!
//! Every number belongs to a [`Grid`]. A grid has a known, small set of values at each
//! [`Level`], so the largest amount of information in an answer can be computed.

use serde::{Deserialize, Serialize};

/// How much the person lets the agent know.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    #[default]
    Standard,
    Strict,
}

impl Level {
    pub fn word(self) -> &'static str {
        match self {
            Level::Standard => "standard",
            Level::Strict => "strict",
        }
    }

    /// Equal parts a file is divided into when an answer says where something is.
    pub fn bands(self) -> usize {
        match self {
            Level::Standard => 20,
            Level::Strict => 10,
        }
    }

    /// Step of every share of a whole, in percent.
    fn percent_step(self) -> i64 {
        match self {
            Level::Standard => 1,
            Level::Strict => 5,
        }
    }

    /// Step of the scan window an agent may choose, in percent.
    pub fn window_step(self) -> i64 {
        match self {
            Level::Standard => 5,
            Level::Strict => 10,
        }
    }

    /// Repair attempts allowed on one file.
    pub fn attempts(self) -> u32 {
        match self {
            Level::Standard => 24,
            Level::Strict => 8,
        }
    }

    /// A finished attempt is reported at the next multiple of this many milliseconds.
    pub fn publish_tick_ms(self) -> u64 {
        match self {
            Level::Standard => 1000,
            Level::Strict => 5000,
        }
    }
}

/// The set of values a number may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grid {
    /// 0 to the limit, exact. Only for numbers that say nothing about a file's content: how
    /// many files, attempts and jobs there are, and values the agent itself chose.
    Exact(i64),
    /// Sizes and counts: two digits, or 1-2-5 steps when strict. Up to 10^10.
    Digits,
    /// Seconds of recording, the same way. Up to 10^6.
    Seconds,
    /// 0 to 100.
    Percent,
    /// 0 to 1000.
    Score,
    /// Sound length minus picture length, in milliseconds; at most 2 s either way.
    SyncMs,
    /// How far a running job is, in steps of 5.
    Progress,
}

const MAX_DIGITS: i64 = 10_000_000_000;
const MAX_SECONDS: i64 = 1_000_000;
const MAX_SYNC: i64 = 2000;

/// Which way to round.
#[derive(Clone, Copy, PartialEq)]
enum To {
    Down,
    Near,
    Up,
}

impl Grid {
    fn range(self) -> (i64, i64) {
        match self {
            Grid::Exact(max) => (0, max),
            Grid::Digits => (0, MAX_DIGITS),
            Grid::Seconds => (0, MAX_SECONDS),
            Grid::Percent | Grid::Progress => (0, 100),
            Grid::Score => (0, 1000),
            Grid::SyncMs => (-MAX_SYNC, MAX_SYNC),
        }
    }

    /// The largest grid value that is not above `v`, for `v` in range.
    fn floor(self, level: Level, v: i64) -> i64 {
        let step = |s: i64| v.div_euclid(s) * s;
        match self {
            Grid::Exact(_) => v,
            Grid::Digits | Grid::Seconds => match level {
                Level::Standard => {
                    let mut unit = 1;
                    while v / unit >= 100 {
                        unit *= 10;
                    }
                    v / unit * unit
                }
                Level::Strict => {
                    let mut unit = 1;
                    while v / unit >= 10 {
                        unit *= 10;
                    }
                    match v / unit {
                        0 => 0,
                        1 => unit,
                        2..=4 => 2 * unit,
                        _ => 5 * unit,
                    }
                }
            },
            Grid::Percent => step(level.percent_step()),
            Grid::Progress => step(5),
            Grid::Score => step(match level {
                Level::Standard => 5,
                Level::Strict => 25,
            }),
            Grid::SyncMs => step(match level {
                Level::Standard => 10,
                Level::Strict => 40,
            }),
        }
    }

    /// The grid value after `v` (itself a grid value), or the largest one.
    fn next(self, level: Level, v: i64) -> i64 {
        let (_, max) = self.range();
        if v >= max {
            return max;
        }
        // The first integer above `v` whose floor differs: found by doubling, then halving.
        let (mut lo, mut hi) = (v, v + 1);
        while hi < max && self.floor(level, hi) == v {
            lo = hi;
            hi = v + (hi - v) * 2;
        }
        let mut hi = hi.min(max);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if self.floor(level, mid) == v {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        if self.floor(level, hi) == v { max } else { hi }
    }

    fn round(self, level: Level, raw: f64, to: To) -> i64 {
        let (min, max) = self.range();
        if raw.is_nan() {
            return min.max(0);
        }
        let raw = raw.clamp(min as f64, max as f64);
        let low = self.floor(level, raw.floor() as i64);
        if raw == low as f64 || to == To::Down {
            return low;
        }
        let high = self.next(level, low);
        if to == To::Up || raw - low as f64 >= high as f64 - raw {
            high
        } else {
            low
        }
    }

    pub(crate) fn down(self, level: Level, raw: f64) -> i64 {
        self.round(level, raw, To::Down)
    }

    pub(crate) fn near(self, level: Level, raw: f64) -> i64 {
        self.round(level, raw, To::Near)
    }

    pub(crate) fn up(self, level: Level, raw: f64) -> i64 {
        self.round(level, raw, To::Up)
    }

    /// Whether `v` is one of this grid's values.
    pub fn contains(self, level: Level, v: i64) -> bool {
        let (min, max) = self.range();
        (min..=max).contains(&v) && self.floor(level, v) == v
    }

    /// How many values the grid has.
    pub fn len(self, level: Level) -> u64 {
        let (min, max) = self.range();
        if let Grid::Exact(max) = self {
            return max as u64 + 1;
        }
        let mut n = 1;
        let mut v = min;
        while v < max {
            v = self.next(level, v);
            n += 1;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRIDS: [Grid; 7] = [
        Grid::Exact(9),
        Grid::Digits,
        Grid::Seconds,
        Grid::Percent,
        Grid::Score,
        Grid::SyncMs,
        Grid::Progress,
    ];

    #[test]
    fn rounding_examples() {
        use Level::*;
        assert_eq!(Grid::Digits.near(Standard, 4_736_912.0), 4_700_000);
        assert_eq!(Grid::Digits.near(Strict, 4_736_912.0), 5_000_000);
        assert_eq!(Grid::Seconds.near(Standard, 61.4), 61);
        assert_eq!(Grid::Seconds.near(Standard, 3_725.0), 3_700);
        assert_eq!(Grid::Seconds.near(Strict, 61.4), 50);
        // Shares stay honest: 100 means all, 0 means none.
        assert_eq!(Grid::Percent.down(Standard, 99.99), 99);
        assert_eq!(Grid::Percent.up(Standard, 0.01), 1);
        assert_eq!(Grid::Percent.up(Strict, 0.01), 5);
        assert_eq!(Grid::Percent.down(Strict, 100.0), 100);
        assert_eq!(Grid::SyncMs.near(Standard, -43.0), -40);
        assert_eq!(Grid::SyncMs.near(Strict, 1e9), 2000);
        assert_eq!(Grid::Digits.near(Standard, f64::NAN), 0);
        assert_eq!(Grid::Digits.near(Standard, f64::INFINITY), MAX_DIGITS);
    }

    /// Rounding gives a grid value, never moves past a neighbour, and is stable.
    #[test]
    fn every_result_is_on_the_grid() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for level in [Level::Standard, Level::Strict] {
            for g in GRIDS {
                for i in 0..4000 {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let raw = (x >> (i % 60)) as f64 / 7.0 - 3000.0;
                    let (d, n, u) = (g.down(level, raw), g.near(level, raw), g.up(level, raw));
                    assert!(d <= n && n <= u, "{g:?} {raw}: {d} {n} {u}");
                    for v in [d, n, u] {
                        assert!(g.contains(level, v), "{g:?} {level:?} {raw} -> {v}");
                        assert_eq!(g.near(level, v as f64), v);
                    }
                }
            }
        }
    }

    #[test]
    fn grids_are_small() {
        assert_eq!(Grid::Percent.len(Level::Standard), 101);
        assert_eq!(Grid::Percent.len(Level::Strict), 21);
        assert_eq!(Grid::Digits.len(Level::Standard), 100 + 90 * 8 + 1);
        assert_eq!(Grid::Digits.len(Level::Strict), 1 + 3 * 10 + 1);
    }
}
