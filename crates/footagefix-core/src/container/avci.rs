//! AVC-Intra (SMPTE RP 2027) without its decoder settings.
//!
//! Panasonic P2 cameras leave the H.264 parameter sets out of the recording, because the class
//! and the picture size fix them. These sets were made with x264's `avcintra-class` option,
//! which writes the same settings into its own streams.

use crate::codec::bits::BitReader;

/// What fixes the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    /// Class 50 (4:2:0, narrower picture); otherwise class 100 or 200 (4:2:2).
    pub class_50: bool,
    pub lines: u32,
    pub interlaced: bool,
    /// 29.97 or 59.94 pictures a second instead of 25 or 50.
    pub ntsc: bool,
}

const PPS_100: &str = "68ce3348d0";
const PPS_100_720: &str = "68ce311211";
const PPS_50: &str = "68ee311211";

impl Mode {
    /// The sequence and picture parameter sets, with start codes.
    pub fn sets(&self) -> Vec<u8> {
        let (sps, pps) = match (self.class_50, self.lines, self.interlaced, self.ntsc) {
            (false, 720, _, false) => (
                "677a1029b6d4202a331dc762a1084054663b8ec542021025642c89e885e4214b90830695d10646972\
                 0c8d7430811c21e4c910f014016ec0440000003004000001921",
                PPS_100_720,
            ),
            (false, 720, _, true) => (
                "677a1029b6d4202a331dc762a1084054663b8ec542021025642c89e885e4214b90830695d10646972\
                 0c8d7430811c21e4c910f014016ec04400000fa4000753021",
                PPS_100_720,
            ),
            (false, _, true, false) => (
                "677a1029b6d420223319c6632321011198ce33191821033a46656a6524ade91232141a2634ada4418\
                 22301502b1a24694830402e111208c68c0441284c34f01e0113f2e0220000030002000003006508",
                PPS_100,
            ),
            (false, _, true, true) => (
                "677a1029b6d420223319c6632321011198ce33191821033a46656a6524ade91232141a2634ada4418\
                 22301502b1a24694830402e111208c68c0441284c34f01e0113f2e022000007d20001d4c108",
                PPS_100,
            ),
            (false, _, false, false) => (
                "677a1029b6d420223319c6632321011198ce331918210256b93d7d7e4fe33f11f19e08b88c5443c07\
                 80227e270110000030001000003003284",
                PPS_100,
            ),
            (false, _, false, true) => (
                "677a1029b6d420223319c6632321011198ce331918210256b93d7d7e4fe33f11f19e08b88c5443c07\
                 80227e2701100000303e90000ea6084",
                PPS_100,
            ),
            (true, 720, _, false) => (
                "676e1020a6d42032330c7118886210191986388c44302102564e6f37cdf9bf816bf37cde6e6cd33c0\
                 f016ec3840000030004000003019210",
                PPS_50,
            ),
            (true, 720, _, true) => (
                "676e1020a6d42032330c7118886210191986388c44302102564e6f37cdf9bf816bf37cde6e6cd33c0\
                 f016ec38400000fa40007530210",
                PPS_50,
            ),
            (true, _, true, false) => (
                "676e1028a6d42032330c7118886210191986388c44302102564e6e61873e734d980c03069c0b73e6c\
                 0b518630d39e05b02d4c6191a798c323424f0168113f787080000030008000003019420",
                PPS_50,
            ),
            (true, _, true, true) => (
                "676e1028a6d42032330c7118886210191986388c44302102564e6e61873e734d980c03069c0b73e6c\
                 0b518630d39e05b02d4c6191a798c323424f0168113f7870800001f480007530420",
                PPS_50,
            ),
            (true, _, false, false) => (
                "676e1028a6d42032330c7118886210191986388c44302102564e6f37cdf9bf816bf37cde6e6cd33c0\
                 5a0227e5c3840000003004000000ca1",
                PPS_50,
            ),
            (true, _, false, true) => (
                "676e1028a6d42032330c7118886210191986388c44302102564e6f37cdf9bf816bf37cde6e6cd33c0\
                 5a0227e5c38400000fa40003a9821",
                PPS_50,
            ),
        };
        [vec![0, 0, 0, 1], hex(sps), vec![0, 0, 0, 1], hex(pps)].concat()
    }
}

fn hex(s: &str) -> Vec<u8> {
    let digits: Vec<u8> = s
        .bytes()
        .filter_map(|c| (c as char).to_digit(16).map(|d| d as u8))
        .collect();
    digits.chunks_exact(2).map(|p| p[0] << 4 | p[1]).collect()
}

/// For H.264 intra pictures without parameter sets: the highest place a slice starts at, in
/// blocks of 16 by 16 pixels. An interlaced picture counts them per field or in pairs, so its
/// last slice starts in the lower half of the range.
pub fn last_slice(v: &[u8]) -> Option<u32> {
    let mut last = None;
    let mut first = true;
    for i in memchr::memmem::find_iter(v, &[0u8, 0, 1]) {
        let Some(&h) = v.get(i + 3) else { break };
        // An access unit delimiter comes first; no parameter sets.
        if h & 0x80 != 0 || h & 31 == 7 || first && h & 31 != 9 {
            return None;
        }
        first = false;
        // The second field is not marked as a place to start.
        if matches!(h & 31, 1 | 5) {
            let head = &v[i + 4..v.len().min(i + 12)];
            let at = BitReader::new(head).ue().ok()?;
            last = Some(last.unwrap_or(0).max(at));
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{avc, bits};

    #[test]
    fn every_mode_has_settings_that_fit_it() {
        for class_50 in [false, true] {
            for (lines, interlaced) in [(1080, true), (1080, false), (720, false)] {
                for ntsc in [false, true] {
                    let sets = Mode {
                        class_50,
                        lines,
                        interlaced,
                        ntsc,
                    }
                    .sets();
                    let end = 4 + memchr::memmem::find(&sets[4..], &[0, 0, 0, 1]).unwrap();
                    let sps = avc::parse_sps(&bits::unescape(&sets[5..end])).unwrap();
                    let width = match (class_50, lines) {
                        (false, 720) => 1280,
                        (true, 720) => 960,
                        (false, _) => 1920,
                        (true, _) => 1440,
                    };
                    assert_eq!(sps.display, (width, lines));
                    assert_eq!(sps.frame_mbs_only, !interlaced);
                    assert_eq!(sps.chroma_format_idc, if class_50 { 1 } else { 2 });
                    assert_eq!(sps.bit_depth, 10);
                }
            }
        }
    }
}
