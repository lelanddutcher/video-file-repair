//! H.264 with arithmetic coding: every syntax element of the slice data (ITU-T H.264 §7.3.4 and
//! §7.3.5), without making a picture.
//!
//! As in HEVC ([`super::hevc`]), a decoder goes on after a flipped bit and seldom notices: in a small
//! picture between two others, ffmpeg reports about one flipped bit in four. The slice then does not
//! end where the encoder ended it, and [`check`] tests that.
//!
//! Slices with variable-length codes (CAVLC) are read in [`super::h264_vlc`]. Not followed: 4:4:4, and
//! pictures that mix frame and field blocks (MBAFF).

use crate::codec::bits::unescape;
use crate::scan::avc_check::{self, FullPps, FullSps, SliceInfo};

use super::cabac::{Cabac, Context, start_on};
use super::{Check, Room, Verdict, h264_vlc, room};

const CONTEXTS: usize = 460;

// Where each syntax element's contexts start (table 9-34).
const TYPE_I: usize = 3;
const SKIP_P: usize = 11;
const TYPE_P: usize = 14;
const INTRA_IN_P: usize = 17;
const PART_P: usize = 21;
const SKIP_B: usize = 24;
const TYPE_B: usize = 27;
const INTRA_IN_B: usize = 32;
const PART_B: usize = 36;
const MOVE: [usize; 2] = [40, 47];
const REFERENCE: usize = 54;
const QP_DELTA: usize = 60;
const CHROMA_MODE: usize = 64;
const LIKELY: usize = 68;
const MODE: usize = 69;
const LUMA: usize = 73;
const CHROMA: usize = 77;
const CODED: usize = 85;
const SIGNIFICANT: [usize; 2] = [105, 277];
const SIGNIFICANT_8: [usize; 2] = [402, 436];
const LAST: [usize; 2] = [166, 338];
const LAST_8: [usize; 2] = [417, 451];
const LEVEL: usize = 227;
const LEVEL_8: usize = 426;
const TRANSFORM_8: usize = 399;

/// Kinds of coefficient blocks (table 9-42), and where the contexts of each start.
const LUMA_DC: usize = 0;
const LUMA_AC: usize = 1;
const LUMA_4: usize = 2;
const CHROMA_DC: usize = 3;
const CHROMA_AC: usize = 4;
const LUMA_8: usize = 5;
const MAP_AT: [usize; 5] = [0, 15, 29, 44, 47];
const LEVEL_AT: [usize; 5] = [0, 10, 20, 30, 39];

/// Table 9-43: contexts of the 8x8 block, for frames and fields.
const MAP_8: [[u8; 63]; 2] = [
    [
        0, 1, 2, 3, 4, 5, 5, 4, 4, 3, 3, 4, 4, 4, 5, 5, 4, 4, 4, 4, 3, 3, 6, 7, 7, 7, 8, 9, 10, 9,
        8, 7, 7, 6, 11, 12, 13, 11, 6, 7, 8, 9, 14, 10, 9, 8, 6, 11, 12, 13, 11, 6, 9, 14, 10, 9,
        11, 12, 13, 11, 14, 10, 12,
    ],
    [
        0, 1, 1, 2, 2, 3, 3, 4, 5, 6, 7, 7, 7, 8, 4, 5, 6, 9, 10, 10, 8, 11, 12, 11, 9, 9, 10, 10,
        8, 11, 12, 11, 9, 9, 10, 10, 8, 11, 12, 11, 9, 9, 10, 10, 8, 13, 13, 9, 9, 10, 10, 8, 13,
        13, 9, 9, 10, 10, 14, 14, 14, 14, 14,
    ],
];
const LAST_IN_8: [u8; 63] = [
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8,
];

/// Start values (tables 9-12 to 9-33) as pairs of slope and offset, for I slices and for the three choices of other slices.
const START: [[i8; 2 * CONTEXTS]; 4] = [
    [
        20, -15, 2, 54, 3, 74, 20, -15, 2, 54, 3, 74, -28, 127, -23, 104, -6, 53, -1, 54, 7, 51, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 41, 0, 63, 0, 63, 0, 63, -9, 83, 4, 86, 0, 97, -7, 72, 13, 41, 3,
        62, 0, 11, 1, 55, 0, 69, -17, 127, -13, 102, 0, 82, -7, 74, -21, 107, -27, 127, -31, 127,
        -24, 127, -18, 95, -27, 127, -21, 114, -30, 127, -17, 123, -12, 115, -16, 122, -11, 115,
        -12, 63, -2, 68, -15, 84, -13, 104, -3, 70, -8, 93, -10, 90, -30, 127, -1, 74, -6, 97, -7,
        91, -20, 127, -4, 56, -5, 82, -7, 76, -22, 125, -7, 93, -11, 87, -3, 77, -5, 71, -4, 63,
        -4, 68, -12, 84, -7, 62, -7, 65, 8, 61, 5, 56, -2, 66, 1, 64, 0, 61, -2, 78, 1, 50, 7, 52,
        10, 35, 0, 44, 11, 38, 1, 45, 0, 46, 5, 44, 31, 17, 1, 51, 7, 50, 28, 19, 16, 33, 14, 62,
        -13, 108, -15, 100, -13, 101, -13, 91, -12, 94, -10, 88, -16, 84, -10, 86, -7, 83, -13, 87,
        -19, 94, 1, 70, 0, 72, -5, 74, 18, 59, -8, 102, -15, 100, 0, 95, -4, 75, 2, 72, -11, 75,
        -3, 71, 15, 46, -13, 69, 0, 62, 0, 65, 21, 37, -15, 72, 9, 57, 16, 54, 0, 62, 12, 72, 24,
        0, 15, 9, 8, 25, 13, 18, 15, 9, 13, 19, 10, 37, 12, 18, 6, 29, 20, 33, 15, 30, 4, 45, 1,
        58, 0, 62, 7, 61, 12, 38, 11, 45, 15, 39, 11, 42, 13, 44, 16, 45, 12, 41, 10, 49, 30, 34,
        18, 42, 10, 55, 17, 51, 17, 46, 0, 89, 26, -19, 22, -17, 26, -17, 30, -25, 28, -20, 33,
        -23, 37, -27, 33, -23, 40, -28, 38, -17, 33, -11, 40, -15, 41, -6, 38, 1, 41, 17, 30, -6,
        27, 3, 26, 22, 37, -16, 35, -4, 38, -8, 38, -3, 37, 3, 38, 5, 42, 0, 35, 16, 39, 22, 14,
        48, 27, 37, 21, 60, 12, 68, 2, 97, -3, 71, -6, 42, -5, 50, -3, 54, -2, 62, 0, 58, 1, 63,
        -2, 72, -1, 74, -9, 91, -5, 67, -5, 27, -3, 39, -2, 44, 0, 46, -16, 64, -8, 68, -10, 78,
        -6, 77, -10, 86, -12, 92, -15, 55, -10, 60, -6, 62, -4, 65, -12, 73, -8, 76, -7, 80, -9,
        88, -17, 110, -11, 97, -20, 84, -11, 79, -6, 73, -4, 74, -13, 86, -13, 96, -11, 97, -19,
        117, -8, 78, -5, 33, -4, 48, -2, 53, -3, 62, -13, 71, -10, 79, -12, 86, -13, 90, -14, 97,
        0, 0, -6, 93, -6, 84, -8, 79, 0, 66, -1, 71, 0, 62, -2, 60, -2, 59, -5, 75, -3, 62, -4, 58,
        -9, 66, -1, 79, 0, 71, 3, 68, 10, 44, -7, 62, 15, 36, 14, 40, 16, 27, 12, 29, 1, 44, 20,
        36, 18, 32, 5, 42, 1, 48, 10, 62, 17, 46, 9, 64, -12, 104, -11, 97, -16, 96, -7, 88, -8,
        85, -7, 85, -9, 85, -13, 88, 4, 66, -3, 77, -3, 76, -6, 76, 10, 58, -1, 76, -1, 83, -7, 99,
        -14, 95, 2, 95, 0, 76, -5, 74, 0, 70, -11, 75, 1, 68, 0, 65, -14, 73, 3, 62, 4, 62, -1, 68,
        -13, 75, 11, 55, 5, 64, 12, 70, 15, 6, 6, 19, 7, 16, 12, 14, 18, 13, 13, 11, 13, 15, 15,
        16, 12, 23, 13, 23, 15, 20, 14, 26, 14, 44, 17, 40, 17, 47, 24, 17, 21, 21, 25, 22, 31, 27,
        22, 29, 19, 35, 14, 50, 10, 57, 7, 63, -2, 77, -4, 82, -3, 94, 9, 69, -12, 109, 36, -35,
        36, -34, 32, -26, 37, -30, 44, -32, 34, -18, 34, -15, 40, -15, 33, -7, 35, -5, 33, 0, 38,
        2, 33, 13, 23, 35, 13, 58, 29, -3, 26, 0, 22, 30, 31, -7, 35, -15, 34, -3, 34, 3, 36, -1,
        34, 5, 32, 11, 35, 5, 34, 12, 39, 11, 30, 29, 34, 26, 29, 39, 19, 66, 31, 21, 31, 31, 25,
        50, -17, 120, -20, 112, -18, 114, -11, 85, -15, 92, -14, 89, -26, 71, -15, 81, -14, 80, 0,
        68, -14, 70, -24, 56, -23, 68, -24, 50, -11, 74, 23, -13, 26, -13, 40, -15, 49, -14, 44, 3,
        45, 6, 44, 34, 33, 54, 19, 82, -3, 75, -1, 23, 1, 34, 1, 43, 0, 54, -2, 55, 0, 61, 1, 64,
        0, 68, -9, 92, -14, 106, -13, 97, -15, 90, -12, 90, -18, 88, -10, 73, -9, 79, -14, 86, -10,
        73, -10, 70, -10, 69, -5, 66, -9, 64, -5, 58, 2, 59, 21, -10, 24, -11, 28, -8, 28, -1, 29,
        3, 29, 9, 35, 20, 29, 36, 14, 67,
    ],
    [
        20, -15, 2, 54, 3, 74, 20, -15, 2, 54, 3, 74, -28, 127, -23, 104, -6, 53, -1, 54, 7, 51,
        23, 33, 23, 2, 21, 0, 1, 9, 0, 49, -37, 118, 5, 57, -13, 78, -11, 65, 1, 62, 12, 49, -4,
        73, 17, 50, 18, 64, 9, 43, 29, 0, 26, 67, 16, 90, 9, 104, -46, 127, -20, 104, 1, 67, -13,
        78, -11, 65, 1, 62, -6, 86, -17, 95, -6, 61, 9, 45, -3, 69, -6, 81, -11, 96, 6, 55, 7, 67,
        -5, 86, 2, 88, 0, 58, -3, 76, -10, 94, 5, 54, 4, 69, -3, 81, 0, 88, -7, 67, -5, 74, -4, 74,
        -5, 80, -7, 72, 1, 58, 0, 41, 0, 63, 0, 63, 0, 63, -9, 83, 4, 86, 0, 97, -7, 72, 13, 41, 3,
        62, 0, 45, -4, 78, -3, 96, -27, 126, -28, 98, -25, 101, -23, 67, -28, 82, -20, 94, -16, 83,
        -22, 110, -21, 91, -18, 102, -13, 93, -29, 127, -7, 92, -5, 89, -7, 96, -13, 108, -3, 46,
        -1, 65, -1, 57, -9, 93, -3, 74, -9, 92, -8, 87, -23, 126, 5, 54, 6, 60, 6, 59, 6, 69, -1,
        48, 0, 68, -4, 69, -8, 88, -2, 85, -6, 78, -1, 75, -7, 77, 2, 54, 5, 50, -3, 68, 1, 50, 6,
        42, -4, 81, 1, 63, -4, 70, 0, 67, 2, 57, -2, 76, 11, 35, 4, 64, 1, 61, 11, 35, 18, 25, 12,
        24, 13, 29, 13, 36, -10, 93, -7, 73, -2, 73, 13, 46, 9, 49, -7, 100, 9, 53, 2, 53, 5, 53,
        -2, 61, 0, 56, 0, 56, -13, 63, -5, 60, -1, 62, 4, 57, -6, 69, 4, 57, 14, 39, 4, 51, 13, 68,
        3, 64, 1, 61, 9, 63, 7, 50, 16, 39, 5, 44, 4, 52, 11, 48, -5, 60, -1, 59, 0, 59, 22, 33, 5,
        44, 14, 43, -1, 78, 0, 60, 9, 69, 11, 28, 2, 40, 3, 44, 0, 49, 0, 46, 2, 44, 2, 51, 0, 47,
        4, 39, 2, 62, 6, 46, 0, 54, 3, 54, 2, 58, 4, 63, 6, 51, 6, 57, 7, 53, 6, 52, 6, 55, 11, 45,
        14, 36, 8, 53, -1, 82, 7, 55, -3, 78, 15, 46, 22, 31, -1, 84, 25, 7, 30, -7, 28, 3, 28, 4,
        32, 0, 34, -1, 30, 6, 30, 6, 32, 9, 31, 19, 26, 27, 26, 30, 37, 20, 28, 34, 17, 70, 1, 67,
        5, 59, 9, 67, 16, 30, 18, 32, 18, 35, 22, 29, 24, 31, 23, 38, 18, 43, 20, 41, 11, 63, 9,
        59, 9, 64, -1, 94, -2, 89, -9, 108, -6, 76, -2, 44, 0, 45, 0, 52, -3, 64, -2, 59, -4, 70,
        -4, 75, -8, 82, -17, 102, -9, 77, 3, 24, 0, 42, 0, 48, 0, 55, -6, 59, -7, 71, -12, 83, -11,
        87, -30, 119, 1, 58, -3, 29, -1, 36, 1, 38, 2, 43, -6, 55, 0, 58, 0, 64, -3, 74, -10, 90,
        0, 70, -4, 29, 5, 31, 7, 42, 1, 59, -2, 58, -3, 72, -3, 81, -11, 97, 0, 58, 8, 5, 10, 14,
        14, 18, 13, 27, 2, 40, 0, 58, -3, 70, -6, 79, -8, 85, 0, 0, -13, 106, -16, 106, -10, 87,
        -21, 114, -18, 110, -14, 98, -22, 110, -21, 106, -18, 103, -21, 107, -23, 108, -26, 112,
        -10, 96, -12, 95, -5, 91, -9, 93, -22, 94, -5, 86, 9, 67, -4, 80, -10, 85, -1, 70, 7, 60,
        9, 58, 5, 61, 12, 50, 15, 50, 18, 49, 17, 54, 10, 41, 7, 46, -1, 51, 7, 49, 8, 52, 9, 41,
        6, 47, 2, 55, 13, 41, 10, 44, 6, 50, 5, 53, 13, 49, 4, 63, 6, 64, -2, 69, -2, 59, 6, 70,
        10, 44, 9, 31, 12, 43, 3, 53, 14, 34, 10, 38, -3, 52, 13, 40, 17, 32, 7, 44, 7, 38, 13, 50,
        10, 57, 26, 43, 14, 11, 11, 14, 9, 11, 18, 11, 21, 9, 23, -2, 32, -15, 32, -15, 34, -21,
        39, -23, 42, -33, 41, -31, 46, -28, 38, -12, 21, 29, 45, -24, 53, -45, 48, -26, 65, -43,
        43, -19, 39, -10, 30, 9, 18, 26, 20, 27, 0, 57, -14, 82, -5, 75, -19, 97, -35, 125, 27, 0,
        28, 0, 31, -4, 27, 6, 34, 8, 30, 10, 24, 22, 33, 19, 22, 32, 26, 31, 21, 41, 26, 44, 23,
        47, 16, 65, 14, 71, 8, 60, 6, 63, 17, 65, 21, 24, 23, 20, 26, 23, 27, 32, 28, 23, 28, 24,
        23, 40, 24, 32, 28, 29, 23, 42, 19, 57, 22, 53, 22, 61, 11, 86, 12, 40, 11, 51, 14, 59, -4,
        79, -7, 71, -5, 69, -9, 70, -8, 66, -10, 68, -19, 73, -12, 69, -16, 70, -15, 67, -20, 62,
        -19, 70, -16, 66, -22, 65, -20, 63, 9, -2, 26, -9, 33, -9, 39, -7, 41, -2, 45, 3, 49, 9,
        45, 27, 36, 59, -6, 66, -7, 35, -7, 42, -8, 45, -5, 48, -12, 56, -6, 60, -5, 62, -8, 66,
        -8, 76, -5, 85, -6, 81, -10, 77, -7, 81, -17, 80, -18, 73, -4, 74, -10, 83, -9, 71, -9, 67,
        -1, 61, -8, 66, -14, 66, 0, 59, 2, 59, 21, -13, 33, -14, 39, -7, 46, -2, 51, 2, 60, 6, 61,
        17, 55, 34, 42, 62,
    ],
    [
        20, -15, 2, 54, 3, 74, 20, -15, 2, 54, 3, 74, -28, 127, -23, 104, -6, 53, -1, 54, 7, 51,
        22, 25, 34, 0, 16, 0, -2, 9, 4, 41, -29, 118, 2, 65, -6, 71, -13, 79, 5, 52, 9, 50, -3, 70,
        10, 54, 26, 34, 19, 22, 40, 0, 57, 2, 41, 36, 26, 69, -45, 127, -15, 101, -4, 76, -6, 71,
        -13, 79, 5, 52, 6, 69, -13, 90, 0, 52, 8, 43, -2, 69, -5, 82, -10, 96, 2, 59, 2, 75, -3,
        87, -3, 100, 1, 56, -3, 74, -6, 85, 0, 59, -3, 81, -7, 86, -5, 95, -1, 66, -1, 77, 1, 70,
        -2, 86, -5, 72, 0, 61, 0, 41, 0, 63, 0, 63, 0, 63, -9, 83, 4, 86, 0, 97, -7, 72, 13, 41, 3,
        62, 13, 15, 7, 51, 2, 80, -39, 127, -18, 91, -17, 96, -26, 81, -35, 98, -24, 102, -23, 97,
        -27, 119, -24, 99, -21, 110, -18, 102, -36, 127, 0, 80, -5, 89, -7, 94, -4, 92, 0, 39, 0,
        65, -15, 84, -35, 127, -2, 73, -12, 104, -9, 91, -31, 127, 3, 55, 7, 56, 7, 55, 8, 61, -3,
        53, 0, 68, -7, 74, -9, 88, -13, 103, -13, 91, -9, 89, -14, 92, -8, 76, -12, 87, -23, 110,
        -24, 105, -10, 78, -20, 112, -17, 99, -78, 127, -70, 127, -50, 127, -46, 127, -4, 66, -5,
        78, -4, 71, -8, 72, 2, 59, -1, 55, -7, 70, -6, 75, -8, 89, -34, 119, -3, 75, 32, 20, 30,
        22, -44, 127, 0, 54, -5, 61, 0, 58, -1, 60, -3, 61, -8, 67, -25, 84, -14, 74, -5, 65, 5,
        52, 2, 57, 0, 61, -9, 69, -11, 70, 18, 55, -4, 71, 0, 58, 7, 61, 9, 41, 18, 25, 9, 32, 5,
        43, 9, 47, 0, 44, 0, 51, 2, 46, 19, 38, -4, 66, 15, 38, 12, 42, 9, 34, 0, 89, 4, 45, 10,
        28, 10, 31, 33, -11, 52, -43, 18, 15, 28, 0, 35, -22, 38, -25, 34, 0, 39, -18, 32, -12,
        102, -94, 0, 0, 56, -15, 33, -4, 29, 10, 37, -5, 51, -29, 39, -9, 52, -34, 69, -58, 67,
        -63, 44, -5, 32, 7, 55, -29, 32, 1, 0, 0, 27, 36, 33, -25, 34, -30, 36, -28, 38, -28, 38,
        -27, 34, -18, 35, -16, 34, -14, 32, -8, 37, -6, 35, 0, 30, 10, 28, 18, 26, 25, 29, 41, 0,
        75, 2, 72, 8, 77, 14, 35, 18, 31, 17, 35, 21, 30, 17, 45, 20, 42, 18, 45, 27, 26, 16, 54,
        7, 66, 16, 56, 11, 73, 10, 67, -10, 116, -23, 112, -15, 71, -7, 61, 0, 53, -5, 66, -11, 77,
        -9, 80, -9, 84, -10, 87, -34, 127, -21, 101, -3, 39, -5, 53, -7, 61, -11, 75, -15, 77, -17,
        91, -25, 107, -25, 111, -28, 122, -11, 76, -10, 44, -10, 52, -10, 57, -9, 58, -16, 72, -7,
        69, -4, 69, -5, 74, -9, 86, 2, 66, -9, 34, 1, 32, 11, 31, 5, 52, -2, 55, -2, 67, 0, 73, -8,
        89, 3, 52, 7, 4, 10, 8, 17, 8, 16, 19, 3, 37, -1, 61, -5, 73, -1, 70, -4, 78, 0, 0, -21,
        126, -23, 124, -20, 110, -26, 126, -25, 124, -17, 105, -27, 121, -27, 117, -17, 102, -26,
        117, -27, 116, -33, 122, -10, 95, -14, 100, -8, 95, -17, 111, -28, 114, -6, 89, -2, 80, -4,
        82, -9, 85, -8, 81, -1, 72, 5, 64, 1, 67, 9, 56, 0, 69, 1, 69, 7, 69, -7, 69, -6, 67, -16,
        77, -2, 64, 2, 61, -6, 67, -3, 64, 2, 57, -3, 65, -3, 66, 0, 62, 9, 51, -1, 66, -2, 71, -2,
        75, -1, 70, -9, 72, 14, 60, 16, 37, 0, 47, 18, 35, 11, 37, 12, 41, 10, 41, 2, 48, 12, 41,
        13, 41, 0, 59, 3, 50, 19, 40, 3, 66, 18, 50, 19, -6, 18, -6, 14, 0, 26, -12, 31, -16, 33,
        -25, 33, -22, 37, -28, 39, -30, 42, -30, 47, -42, 45, -36, 49, -34, 41, -17, 32, 9, 69,
        -71, 63, -63, 66, -64, 77, -74, 54, -39, 52, -35, 41, -10, 36, 0, 40, -1, 30, 14, 28, 26,
        23, 37, 12, 55, 11, 65, 37, -33, 39, -36, 40, -37, 38, -30, 46, -33, 42, -30, 40, -24, 49,
        -29, 38, -12, 40, -10, 38, -3, 46, -5, 31, 20, 29, 30, 25, 44, 12, 48, 11, 49, 26, 45, 22,
        22, 23, 22, 27, 21, 33, 20, 26, 28, 30, 24, 27, 34, 18, 42, 25, 39, 18, 50, 12, 70, 21, 54,
        14, 71, 11, 83, 25, 32, 21, 49, 21, 54, -5, 85, -6, 81, -10, 77, -7, 81, -17, 80, -18, 73,
        -4, 74, -10, 83, -9, 71, -9, 67, -1, 61, -8, 66, -14, 66, 0, 59, 2, 59, 17, -10, 32, -13,
        42, -9, 49, -5, 53, 0, 64, 3, 68, 10, 66, 27, 47, 57, -5, 71, 0, 24, -1, 36, -2, 42, -2,
        52, -9, 57, -6, 63, -4, 65, -4, 67, -7, 82, -3, 81, -3, 76, -7, 72, -6, 78, -12, 72, -14,
        68, -3, 70, -6, 76, -5, 66, -5, 62, 0, 57, -4, 61, -9, 60, 1, 54, 2, 58, 17, -10, 32, -13,
        42, -9, 49, -5, 53, 0, 64, 3, 68, 10, 66, 27, 47, 57,
    ],
    [
        20, -15, 2, 54, 3, 74, 20, -15, 2, 54, 3, 74, -28, 127, -23, 104, -6, 53, -1, 54, 7, 51,
        29, 16, 25, 0, 14, 0, -10, 51, -3, 62, -27, 99, 26, 16, -4, 85, -24, 102, 5, 57, 6, 57,
        -17, 73, 14, 57, 20, 40, 20, 10, 29, 0, 54, 0, 37, 42, 12, 97, -32, 127, -22, 117, -2, 74,
        -4, 85, -24, 102, 5, 57, -6, 93, -14, 88, -6, 44, 4, 55, -11, 89, -15, 103, -21, 116, 19,
        57, 20, 58, 4, 84, 6, 96, 1, 63, -5, 85, -13, 106, 5, 63, 6, 75, -3, 90, -1, 101, 3, 55,
        -4, 79, -2, 75, -12, 97, -7, 50, 1, 60, 0, 41, 0, 63, 0, 63, 0, 63, -9, 83, 4, 86, 0, 97,
        -7, 72, 13, 41, 3, 62, 7, 34, -9, 88, -20, 127, -36, 127, -17, 91, -14, 95, -25, 84, -25,
        86, -12, 89, -17, 91, -31, 127, -14, 76, -18, 103, -13, 90, -37, 127, 11, 80, 5, 76, 2, 84,
        5, 78, -6, 55, 4, 61, -14, 83, -37, 127, -5, 79, -11, 104, -11, 91, -30, 127, 0, 65, -2,
        79, 0, 72, -4, 92, -6, 56, 3, 68, -8, 71, -13, 98, -4, 86, -12, 88, -5, 82, -3, 72, -4, 67,
        -8, 72, -16, 89, -9, 69, -1, 59, 5, 66, 4, 57, -4, 71, -2, 71, 2, 58, -1, 74, -4, 44, -1,
        69, 0, 62, -7, 51, -4, 47, -6, 42, -3, 41, -6, 53, 8, 76, -9, 78, -11, 83, 9, 52, 0, 67,
        -5, 90, 1, 67, -15, 72, -5, 75, -8, 80, -21, 83, -21, 64, -13, 31, -25, 64, -29, 94, 9, 75,
        17, 63, -8, 74, -5, 35, -2, 27, 13, 91, 3, 65, -7, 69, 8, 77, -10, 66, 3, 62, -3, 68, -20,
        81, 0, 30, 1, 7, -3, 23, -21, 74, 16, 66, -23, 124, 17, 37, 44, -18, 50, -34, -22, 127, 4,
        39, 0, 42, 7, 34, 11, 29, 8, 31, 6, 37, 7, 42, 3, 40, 8, 33, 13, 43, 13, 36, 4, 47, 3, 55,
        2, 58, 6, 60, 8, 44, 11, 44, 14, 42, 7, 48, 4, 56, 4, 52, 13, 37, 9, 49, 19, 58, 10, 48,
        12, 45, 0, 69, 20, 33, 8, 63, 35, -18, 33, -25, 28, -3, 24, 10, 27, 0, 34, -14, 52, -44,
        39, -24, 19, 17, 31, 25, 36, 29, 24, 33, 34, 15, 30, 20, 22, 73, 20, 34, 19, 31, 27, 44,
        19, 16, 15, 36, 15, 36, 21, 28, 25, 21, 30, 20, 31, 12, 27, 16, 24, 42, 0, 93, 14, 56, 15,
        57, 26, 38, -24, 127, -24, 115, -22, 82, -9, 62, 0, 53, 0, 59, -14, 85, -13, 89, -13, 94,
        -11, 92, -29, 127, -21, 100, -14, 57, -12, 67, -11, 71, -10, 77, -21, 85, -16, 88, -23,
        104, -15, 98, -37, 127, -10, 82, -8, 48, -8, 61, -8, 66, -7, 70, -14, 75, -10, 79, -9, 83,
        -12, 92, -18, 108, -4, 79, -22, 69, -16, 75, -2, 58, 1, 58, -13, 78, -9, 83, -4, 81, -13,
        99, -13, 81, -6, 38, -13, 62, -6, 58, -2, 59, -16, 73, -10, 76, -13, 86, -9, 83, -10, 87,
        0, 0, -22, 127, -25, 127, -25, 120, -27, 127, -19, 114, -23, 117, -25, 118, -26, 117, -24,
        113, -28, 118, -31, 120, -37, 124, -10, 94, -15, 102, -10, 99, -13, 106, -50, 127, -5, 92,
        17, 57, -5, 86, -13, 94, -12, 91, -2, 77, 0, 71, -1, 73, 4, 64, -7, 81, 5, 64, 15, 57, 1,
        67, 0, 68, -10, 67, 1, 68, 0, 77, 2, 64, 0, 68, -5, 78, 7, 55, 5, 59, 2, 65, 14, 54, 15,
        44, 5, 60, 2, 70, -2, 76, -18, 86, 12, 70, 5, 64, -12, 70, 11, 55, 5, 56, 0, 69, 2, 65, -6,
        74, 5, 54, 7, 54, -6, 76, -11, 82, -2, 77, -2, 77, 25, 42, 17, -13, 16, -9, 17, -12, 27,
        -21, 37, -30, 41, -40, 42, -41, 48, -47, 39, -32, 46, -40, 52, -51, 46, -41, 52, -39, 43,
        -19, 32, 11, 61, -55, 56, -46, 62, -50, 81, -67, 45, -20, 35, -2, 28, 15, 34, 1, 39, 1, 30,
        17, 20, 38, 18, 45, 15, 54, 0, 79, 36, -16, 37, -14, 37, -17, 32, 1, 34, 15, 29, 15, 24,
        25, 34, 22, 31, 16, 35, 18, 31, 28, 33, 41, 36, 28, 27, 47, 21, 62, 18, 31, 19, 26, 36, 24,
        24, 23, 27, 16, 24, 30, 31, 29, 22, 41, 22, 42, 16, 60, 15, 52, 14, 60, 3, 78, -16, 123,
        21, 53, 22, 56, 25, 61, 21, 33, 19, 50, 17, 61, -3, 78, -8, 74, -9, 72, -10, 72, -18, 75,
        -12, 71, -11, 63, -5, 70, -17, 75, -14, 72, -16, 67, -8, 53, -14, 59, -9, 52, -11, 68, 9,
        -2, 30, -10, 31, -4, 33, -1, 33, 7, 31, 12, 37, 23, 31, 38, 20, 64, -9, 71, -7, 37, -8, 44,
        -11, 49, -10, 56, -12, 59, -8, 63, -9, 67, -6, 68, -10, 79, -3, 78, -8, 74, -9, 72, -10,
        72, -18, 75, -12, 71, -11, 63, -5, 70, -17, 75, -14, 72, -16, 67, -8, 53, -14, 59, -9, 52,
        -11, 68, 9, -2, 30, -10, 31, -4, 33, -1, 33, 7, 31, 12, 37, 23, 31, 38, 20, 64,
    ],
];

/// Places of the 4x4 blocks in a macroblock, in coding order.
const X: [usize; 16] = [0, 1, 0, 1, 2, 3, 2, 3, 0, 1, 0, 1, 2, 3, 2, 3];
const Y: [usize; 16] = [0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 2, 2, 3, 3];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Kind {
    #[default]
    Skipped,
    Direct,
    Inter,
    Intra4,
    Intra16,
    Raw,
}

/// What later macroblocks need to know about one.
#[derive(Clone, Default)]
struct Block {
    /// The slice it belongs to, from 1.
    slice: u32,
    kind: Kind,
    luma: u8,
    chroma: u8,
    chroma_mode: bool,
    transform_8: bool,
    /// Blocks with coefficients: DC of luma, Cb and Cr; luma by place; Cb and Cr by place.
    dc: [bool; 3],
    coded: u16,
    coded_chroma: [u8; 2],
    /// Per list, the quarters that refer to another picture than the first.
    refs: [u8; 2],
    /// Per list and 4x4 place: how far the motion is off its prediction, across and down.
    moves: [[[u8; 2]; 16]; 2],
}

impl Block {
    fn intra(&self) -> bool {
        matches!(self.kind, Kind::Intra4 | Kind::Intra16 | Kind::Raw)
    }
}

/// Which lists a part of a macroblock uses, as bits.
const L0: u8 = 1;
const L1: u8 = 2;
const BI: u8 = 3;

type Read<T> = Result<T, &'static str>;

struct Reader<'a> {
    c: Cabac<'a>,
    contexts: [Context; CONTEXTS],
    /// Macroblocks of the picture, row by row.
    blocks: &'a mut [Block],
    width: usize,
    slice: u32,
    /// 0: P, 1: B, 2: I.
    kind: u32,
    field: usize,
    refs: [u32; 2],
    eight: bool,
    direct_eight: bool,
    /// 8x8 blocks of one chroma plane in a macroblock; 0 without colour.
    chroma: usize,
    raw_bytes: usize,
    most_qp_delta: u32,
    moved_qp: bool,
    now: Block,
    left: Option<usize>,
    above: Option<usize>,
}

impl Reader<'_> {
    #[inline]
    fn bin(&mut self, c: usize) -> bool {
        self.c.bin(&mut self.contexts[c])
    }

    fn near(&self, f: impl Fn(&Block) -> bool) -> (usize, usize) {
        let one = |i: Option<usize>| i.is_some_and(|i| f(&self.blocks[i])) as usize;
        (one(self.left), one(self.above))
    }

    /// Reads macroblocks from `first` on. Returns the number of the one behind the last.
    fn slice(&mut self, first: usize) -> Read<usize> {
        for at in first..self.blocks.len() {
            let mine = |i: usize| (self.blocks[i].slice == self.slice).then_some(i);
            self.left = (at % self.width > 0).then(|| at - 1).and_then(mine);
            self.above = at.checked_sub(self.width).and_then(mine);
            self.now = Block {
                slice: self.slice,
                ..Block::default()
            };
            let mut skipped = false;
            if self.kind != 2 {
                let (a, b) = self.near(|b| b.kind != Kind::Skipped);
                let base = if self.kind == 0 { SKIP_P } else { SKIP_B };
                skipped = self.bin(base + a + b);
            }
            if skipped {
                self.moved_qp = false;
            } else {
                self.macroblock()?;
            }
            self.blocks[at] = std::mem::take(&mut self.now);
            if self.c.past_the_end() {
                return Err("the slice is too short");
            }
            if self.c.terminate() {
                return Ok(at + 1);
            }
        }
        Err("the slice does not end")
    }

    fn intra_type(&mut self, base: usize, own: bool) -> Read<Option<(u8, u8)>> {
        // `own`: in an I slice, where one more context tells the neighbours apart.
        let first = if own {
            let (a, b) = self.near(|b| b.kind != Kind::Intra4);
            base + a + b
        } else {
            base
        };
        if !self.bin(first) {
            self.now.kind = Kind::Intra4;
            return Ok(None);
        }
        if self.c.terminate() {
            self.now.kind = Kind::Raw;
            return Ok(None);
        }
        let (s, own) = (if own { base + 2 } else { base }, own as usize);
        self.now.kind = Kind::Intra16;
        let luma = if self.bin(s + 1) { 15 } else { 0 };
        let mut chroma = 0;
        if self.bin(s + 2) {
            chroma = 1 + self.bin(s + 2 + own) as u8;
        }
        self.bin(s + 3 + own);
        self.bin(s + 3 + 2 * own);
        Ok(Some((luma, chroma)))
    }

    fn macroblock(&mut self) -> Read<()> {
        // Parts: (place, size, lists), in 4x4 blocks.
        let mut parts: Vec<(usize, usize, usize, usize, u8)> = Vec::new();
        let mut quarters = false;
        let mut sixteen = None;
        self.now.kind = Kind::Inter;
        match self.kind {
            2 => sixteen = self.intra_type(TYPE_I, true)?,
            0 => {
                if self.bin(TYPE_P) {
                    sixteen = self.intra_type(INTRA_IN_P, false)?;
                } else if !self.bin(TYPE_P + 1) {
                    if self.bin(TYPE_P + 2) {
                        quarters = true;
                    } else {
                        parts.push((0, 0, 4, 4, L0));
                    }
                } else if self.bin(TYPE_P + 3) {
                    parts.extend([(0, 0, 4, 2, L0), (0, 2, 4, 2, L0)]);
                } else {
                    parts.extend([(0, 0, 2, 4, L0), (2, 0, 2, 4, L0)]);
                }
            }
            _ => {
                let (a, b) = self.near(|b| !matches!(b.kind, Kind::Skipped | Kind::Direct));
                if !self.bin(TYPE_B + a + b) {
                    self.now.kind = Kind::Direct;
                } else if !self.bin(TYPE_B + 3) {
                    let list = if self.bin(TYPE_B + 5) { L1 } else { L0 };
                    parts.push((0, 0, 4, 4, list));
                } else {
                    let mut n = self.bin(TYPE_B + 4) as u8;
                    for _ in 0..3 {
                        n = n << 1 | self.bin(TYPE_B + 5) as u8;
                    }
                    let mut two = |t: u8| {
                        // Table 7-14 from B_L0_L0_16x8 (4) to B_Bi_Bi_8x16 (21).
                        const LISTS: [(u8, u8); 9] = [
                            (L0, L0),
                            (L1, L1),
                            (L0, L1),
                            (L1, L0),
                            (L0, BI),
                            (L1, BI),
                            (BI, L0),
                            (BI, L1),
                            (BI, BI),
                        ];
                        let (x, y) = LISTS[(t as usize - 4) / 2];
                        if t % 2 == 0 {
                            parts.extend([(0, 0, 4, 2, x), (0, 2, 4, 2, y)]);
                        } else {
                            parts.extend([(0, 0, 2, 4, x), (2, 0, 2, 4, y)]);
                        }
                    };
                    match n {
                        0 => parts.push((0, 0, 4, 4, BI)),
                        1..=7 => two(n + 3),
                        13 => sixteen = self.intra_type(INTRA_IN_B, false)?,
                        14 => two(11),
                        15 => quarters = true,
                        _ => {
                            let n = n << 1 | self.bin(TYPE_B + 5) as u8;
                            two(n - 4);
                        }
                    }
                }
            }
        }
        if self.now.kind == Kind::Raw {
            let (whole, next) = self.c.finish_h264();
            if !whole {
                return Err("no end mark before raw samples");
            }
            self.c.restart(next + self.raw_bytes);
            self.now.luma = 15;
            self.now.chroma = 2;
            self.now.dc = [true; 3];
            self.now.coded = 0xffff;
            self.now.coded_chroma = [0xff; 2];
            self.moved_qp = false;
            return Ok(());
        }
        // The 8x8 transform needs parts of at least that size.
        let mut large = self.now.kind != Kind::Direct || self.direct_eight;
        if self.now.intra() {
            if self.now.kind == Kind::Intra4 {
                if self.eight {
                    self.transform_size();
                }
                for _ in 0..if self.now.transform_8 { 4 } else { 16 } {
                    if !self.bin(LIKELY) {
                        for _ in 0..3 {
                            self.bin(MODE);
                        }
                    }
                }
            }
            if self.chroma > 0 {
                let (a, b) = self.near(|b| b.chroma_mode);
                if self.bin(CHROMA_MODE + a + b) {
                    self.now.chroma_mode = true;
                    let _ = self.bin(CHROMA_MODE + 3) && self.bin(CHROMA_MODE + 3);
                }
            }
        } else if quarters {
            large = self.quarters()?;
        } else if self.now.kind == Kind::Inter {
            self.references(&parts)?;
            for list in 0..2 {
                for &(x, y, w, h, _) in parts.iter().filter(|p| p.4 >> list & 1 == 1) {
                    self.motion(list, x, y, w, h)?;
                }
            }
        }
        if let Some((luma, chroma)) = sixteen {
            if chroma > 0 && self.chroma == 0 {
                return Err("colour in a recording without");
            }
            self.now.luma = luma;
            self.now.chroma = chroma;
        } else {
            self.pattern();
            if self.now.luma > 0 && self.eight && !self.now.intra() && large {
                self.transform_size();
            }
        }
        if self.now.luma == 0 && self.now.chroma == 0 && self.now.kind != Kind::Intra16 {
            self.moved_qp = false;
            return Ok(());
        }
        let mut n = 0;
        let mut c = self.moved_qp as usize;
        while self.bin(QP_DELTA + c) {
            c = 2 + (c >> 1);
            n += 1;
            if n > self.most_qp_delta {
                return Err("a step of the quantizer is too large");
            }
        }
        self.moved_qp = n > 0;
        self.residual()
    }

    fn transform_size(&mut self) {
        let (a, b) = self.near(|b| b.transform_8);
        self.now.transform_8 = self.bin(TRANSFORM_8 + a + b);
    }

    /// Four quarters with parts of their own. Returns whether none is smaller than 8x8.
    fn quarters(&mut self) -> Read<bool> {
        let mut large = true;
        let mut parts = [(0usize, 0usize, 0u8); 4];
        for p in &mut parts {
            // (width, height) in 4x4 blocks, and the lists. No list: direct.
            *p = if self.kind == 0 {
                if self.bin(PART_P) {
                    (2, 2, L0)
                } else if !self.bin(PART_P + 1) {
                    (2, 1, L0)
                } else if self.bin(PART_P + 2) {
                    (1, 2, L0)
                } else {
                    (1, 1, L0)
                }
            } else {
                self.quarter_in_b()
            };
            large &= if p.2 == 0 {
                self.direct_eight
            } else {
                (p.0, p.1) == (2, 2)
            };
        }
        let whole: Vec<_> = (0..4)
            .map(|i| (i % 2 * 2, i / 2 * 2, 2, 2, parts[i].2))
            .collect();
        self.references(&whole)?;
        for list in 0..2 {
            for (i, &(w, h, lists)) in parts.iter().enumerate() {
                if lists >> list & 1 == 0 {
                    continue;
                }
                for y in (0..2).step_by(h) {
                    for x in (0..2).step_by(w) {
                        self.motion(list, i % 2 * 2 + x, i / 2 * 2 + y, w, h)?;
                    }
                }
            }
        }
        Ok(large)
    }

    fn quarter_in_b(&mut self) -> (usize, usize, u8) {
        if !self.bin(PART_B) {
            return (2, 2, 0);
        }
        if !self.bin(PART_B + 1) {
            return (2, 2, if self.bin(PART_B + 3) { L1 } else { L0 });
        }
        let mut n = 3;
        if self.bin(PART_B + 2) {
            if self.bin(PART_B + 3) {
                return (1, 1, if self.bin(PART_B + 3) { BI } else { L1 });
            }
            n += 4;
        }
        n += 2 * self.bin(PART_B + 3) as usize;
        n += self.bin(PART_B + 3) as usize;
        // Table 7-18 from B_Bi_8x8 (3) to B_L0_4x4 (10).
        [
            (2, 2, BI),
            (2, 1, L0),
            (1, 2, L0),
            (2, 1, L1),
            (1, 2, L1),
            (2, 1, BI),
            (1, 2, BI),
            (1, 1, L0),
        ][n - 3]
    }

    /// The reference of each part, for both lists.
    fn references(&mut self, parts: &[(usize, usize, usize, usize, u8)]) -> Read<()> {
        for list in 0..2 {
            if self.refs[list] < 2 {
                continue;
            }
            for &(x, y, w, h, _) in parts.iter().filter(|p| p.4 >> list & 1 == 1) {
                let (qx, qy) = (x / 2, y / 2);
                let set = |b: &Block, q: usize| b.refs[list] >> q & 1 == 1;
                let a = if qx > 0 {
                    set(&self.now, qy * 2)
                } else {
                    self.left.is_some_and(|i| set(&self.blocks[i], qy * 2 + 1))
                };
                let b = if qy > 0 {
                    set(&self.now, qx)
                } else {
                    self.above.is_some_and(|i| set(&self.blocks[i], 2 + qx))
                };
                let mut c = a as usize + 2 * b as usize;
                let mut n = 0;
                while self.bin(REFERENCE + c) {
                    c = (c >> 2) + 4;
                    n += 1;
                    if n >= self.refs[list] {
                        return Err("a reference that does not exist");
                    }
                }
                if n > 0 {
                    for q in 0..4 {
                        if (x..x + w).contains(&(q % 2 * 2)) && (y..y + h).contains(&(q / 2 * 2)) {
                            self.now.refs[list] |= 1 << q;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn motion(&mut self, list: usize, x: usize, y: usize, w: usize, h: usize) -> Read<()> {
        let a = if x > 0 {
            self.now.moves[list][y * 4 + x - 1]
        } else {
            self.left
                .map_or([0; 2], |i| self.blocks[i].moves[list][y * 4 + 3])
        };
        let b = if y > 0 {
            self.now.moves[list][y * 4 - 4 + x]
        } else {
            self.above
                .map_or([0; 2], |i| self.blocks[i].moves[list][12 + x])
        };
        let mut both = [0u8; 2];
        for (k, out) in both.iter_mut().enumerate() {
            let sum = a[k] as u32 + b[k] as u32;
            let base = MOVE[k];
            if !self.bin(base + (sum > 2) as usize + (sum > 32) as usize) {
                continue;
            }
            let mut n = 1u32;
            let mut c = 3;
            while n < 9 && self.bin(base + c) {
                c = (c + 1).min(6);
                n += 1;
            }
            if n == 9 {
                n += self.escape(3)?;
            }
            // Motion reaches 2048 pixels (table A-1), in quarters.
            if n > 1 << 14 {
                return Err("a motion vector is too long");
            }
            self.c.bypass();
            *out = n.min(100) as u8;
        }
        for row in y..y + h {
            for column in x..x + w {
                self.now.moves[list][row * 4 + column] = both;
            }
        }
        Ok(())
    }

    /// The rest of a large number (Exp-Golomb code of order `k`).
    fn escape(&mut self, mut k: u32) -> Read<u32> {
        let mut n = 0;
        while self.c.bypass() {
            n += 1 << k;
            k += 1;
            if k > 24 {
                return Err("a number is too large");
            }
        }
        Ok(n + self.c.bits(k))
    }

    /// Which parts of the macroblock have coefficients.
    fn pattern(&mut self) {
        for q in 0..4 {
            // A neighbour without coefficients counts, one that is not there does not.
            let none = |b: &Block, q: usize| b.luma >> q & 1 == 0;
            let a = if q % 2 == 1 {
                none(&self.now, q - 1)
            } else {
                self.left.is_some_and(|i| none(&self.blocks[i], q + 1))
            };
            let b = if q >= 2 {
                none(&self.now, q - 2)
            } else {
                self.above.is_some_and(|i| none(&self.blocks[i], q + 2))
            };
            let bit = self.bin(LUMA + a as usize + 2 * b as usize);
            self.now.luma |= (bit as u8) << q;
        }
        if self.chroma > 0 {
            let (a, b) = self.near(|b| b.chroma > 0);
            if self.bin(CHROMA + a + 2 * b) {
                let (a, b) = self.near(|b| b.chroma == 2);
                self.now.chroma = 1 + self.bin(CHROMA + 4 + a + 2 * b) as u8;
            }
        }
    }

    fn residual(&mut self) -> Read<()> {
        let sixteen = self.now.kind == Kind::Intra16;
        // What a neighbour that is not there counts as.
        let missing = self.now.intra();
        let of = |r: &Self, i: Option<usize>, f: &dyn Fn(&Block) -> bool| {
            i.map_or(missing, |i| f(&r.blocks[i]))
        };
        if sixteen {
            let a = of(self, self.left, &|b| b.dc[0]);
            let b = of(self, self.above, &|b| b.dc[0]);
            self.now.dc[0] = self.coefficients(LUMA_DC, 16, Some((a, b)))?;
        }
        let luma = self.now.luma;
        for q in (0..4).filter(|q| luma >> q & 1 == 1) {
            if self.now.transform_8 {
                self.coefficients(LUMA_8, 64, None)?;
                self.now.coded |= 0x33 << (q % 2 * 2 + q / 2 * 8);
                continue;
            }
            for i in q * 4..q * 4 + 4 {
                let (x, y) = (X[i], Y[i]);
                let set = |b: &Block, p: usize| b.coded >> p & 1 == 1;
                let a = if x > 0 {
                    set(&self.now, y * 4 + x - 1)
                } else {
                    of(self, self.left, &|b| set(b, y * 4 + 3))
                };
                let b = if y > 0 {
                    set(&self.now, y * 4 - 4 + x)
                } else {
                    of(self, self.above, &|b| set(b, 12 + x))
                };
                let (cat, n) = if sixteen { (LUMA_AC, 15) } else { (LUMA_4, 16) };
                let coded = self.coefficients(cat, n, Some((a, b)))?;
                self.now.coded |= (coded as u16) << (y * 4 + x);
            }
        }
        if self.now.chroma == 0 {
            return Ok(());
        }
        for plane in 1..3 {
            let a = of(self, self.left, &|b| b.dc[plane]);
            let b = of(self, self.above, &|b| b.dc[plane]);
            self.now.dc[plane] = self.coefficients(CHROMA_DC, 4 * self.chroma, Some((a, b)))?;
        }
        if self.now.chroma < 2 {
            return Ok(());
        }
        let blocks = 4 * self.chroma;
        for plane in 0..2 {
            for i in 0..blocks {
                let set = |b: &Block, p: usize| b.coded_chroma[plane] >> p & 1 == 1;
                let a = if i % 2 == 1 {
                    set(&self.now, i - 1)
                } else {
                    of(self, self.left, &|b| set(b, i + 1))
                };
                let b = if i >= 2 {
                    set(&self.now, i - 2)
                } else {
                    of(self, self.above, &|b| set(b, blocks - 2 + i))
                };
                let coded = self.coefficients(CHROMA_AC, 15, Some((a, b)))?;
                self.now.coded_chroma[plane] |= (coded as u8) << i;
            }
        }
        Ok(())
    }

    /// One block of at most `n` coefficients. `near`: whether the blocks beside it have any; `None` for
    /// a kind that does not say so for itself. Returns whether it has any.
    fn coefficients(&mut self, cat: usize, n: usize, near: Option<(bool, bool)>) -> Read<bool> {
        if let Some((a, b)) = near {
            if !self.bin(CODED + 4 * cat + a as usize + 2 * b as usize) {
                return Ok(false);
            }
        }
        let f = self.field;
        let (map, last, level) = if cat == LUMA_8 {
            (SIGNIFICANT_8[f], LAST_8[f], LEVEL_8)
        } else {
            (
                SIGNIFICANT[f] + MAP_AT[cat],
                LAST[f] + MAP_AT[cat],
                LEVEL + LEVEL_AT[cat],
            )
        };
        let mut count = 0;
        let mut ended = false;
        for i in 0..n - 1 {
            let (m, l) = match cat {
                LUMA_8 => (MAP_8[f][i] as usize, LAST_IN_8[i] as usize),
                CHROMA_DC => [(i / self.chroma).min(2); 2].into(),
                _ => (i, i),
            };
            if self.bin(map + m) {
                count += 1;
                if self.bin(last + l) {
                    ended = true;
                    break;
                }
            }
        }
        // Without an end mark the last one is there.
        count += !ended as usize;
        let (mut ones, mut more) = (0usize, 0usize);
        for _ in 0..count {
            let c = if more > 0 { 0 } else { (1 + ones).min(4) };
            if self.bin(level + c) {
                let c = 5 + more.min(4 - (cat == CHROMA_DC) as usize);
                let mut n = 1;
                while n < 14 && self.bin(level + c) {
                    n += 1;
                }
                if n == 14 {
                    self.escape(0)?;
                }
                more += 1;
            } else {
                ones += 1;
            }
            self.c.bypass();
        }
        Ok(true)
    }
}

/// The parameter sets of an H.264 recording.
pub(crate) struct Sets {
    pub(crate) sps: Vec<FullSps>,
    pub(crate) pps: Vec<FullPps>,
}

impl Sets {
    /// Takes a parameter set, in place of an older one with its number.
    fn take(&mut self, nal: &[u8]) -> Result<(), String> {
        let rbsp = unescape(&nal[1..]);
        if nal[0] & 31 == 7 {
            let s = avc_check::parse_sps(&rbsp)?;
            self.sps.retain(|x| x.id != s.id);
            self.sps.push(s);
        } else {
            let p = avc_check::parse_pps(&rbsp)?;
            self.pps.retain(|x| x.id != p.id);
            self.pps.push(p);
        }
        Ok(())
    }
}

/// The parameter sets in a sample description, and how many bytes the length of a unit takes.
pub(crate) fn avc_sets(entry: &[u8]) -> Option<(usize, Sets)> {
    let at = memchr::memmem::find(entry, b"avcC")? + 4;
    let c = entry.get(at..)?;
    let length = (c.get(4)? & 3) as usize + 1;
    let mut sets = Sets {
        sps: Vec::new(),
        pps: Vec::new(),
    };
    let mut at = 5;
    for mask in [31, 255] {
        let count = c.get(at)? & mask;
        at += 1;
        for _ in 0..count {
            let n = u16::from_be_bytes([*c.get(at)?, *c.get(at + 1)?]) as usize;
            let nal = c.get(at + 2..at + 2 + n)?;
            at += 2 + n;
            if n > 1 {
                sets.take(nal).ok()?;
            }
        }
    }
    Some((length, sets))
}

pub(super) fn check(entry: &[u8]) -> Option<Check> {
    let (length, sets) = avc_sets(entry)?;
    Some(Box::new(move |b| sample(b, length, &sets)))
}

fn sample(b: &[u8], length: usize, sets: &Sets) -> Verdict {
    let mut own: Option<Sets> = None;
    let mut blocks: Vec<Block> = Vec::new();
    let mut counts: Vec<h264_vlc::Counts> = Vec::new();
    // Macroblocks in the picture.
    let mut all = 0;
    let mut _room: Option<Room> = None;
    // The macroblock the next slice must start with.
    let mut next = 0;
    let mut slices = 0;
    let mut whole = Verdict::Whole;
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
        if n < 2 {
            continue;
        }
        if nal[0] & 0x80 != 0 {
            return Verdict::Broken;
        }
        match nal[0] & 31 {
            1 | 5 => {}
            // Slices in three parts.
            2..=4 => return Verdict::Unknown,
            7 | 8 => {
                let s = own.get_or_insert_with(|| Sets {
                    sps: sets.sps.clone(),
                    pps: sets.pps.clone(),
                });
                if s.take(nal).is_err() {
                    return Verdict::Broken;
                }
                continue;
            }
            _ => continue,
        }
        let s = own.as_ref().unwrap_or(sets);
        if s.sps.is_empty() || s.pps.is_empty() {
            return Verdict::Unknown;
        }
        let rbsp = unescape(&nal[1..]);
        let h = match avc_check::parse_slice(nal, &rbsp, &s.sps, &s.pps) {
            Ok(h) if h.complete => h,
            Ok(_) => return Verdict::Unknown,
            Err(_) => return Verdict::Broken,
        };
        let Some(pps) = s.pps.iter().find(|p| p.id == h.pps_id) else {
            return Verdict::Broken;
        };
        let Some(sps) = s.sps.iter().find(|s| s.id == pps.sps_id) else {
            return Verdict::Broken;
        };
        if sps.chroma_array_type == 3
            || sps.separate_colour_plane
            || (sps.mbaff && !h.field)
            || h.slice_type % 5 > 2
            || h.redundant
        {
            return Verdict::Unknown;
        }
        let first = h.first_mb as usize;
        if first == 0 && next == all {
            all = (sps.mbs / if h.field { 2 } else { 1 }) as usize;
            (blocks, counts) = (Vec::new(), Vec::new());
            _room = None;
            let each = if pps.cabac {
                size_of::<Block>()
            } else {
                size_of::<h264_vlc::Counts>()
            };
            _room = room(all * each, b.len());
            if _room.is_none() {
                return Verdict::Unknown;
            }
        } else if first != next || first >= all {
            return Verdict::Broken;
        }
        slices += 1;
        // Slices of both kinds in one picture would need room for both.
        if if pps.cabac {
            !counts.is_empty()
        } else {
            !blocks.is_empty()
        } {
            return Verdict::Unknown;
        }
        let read = if pps.cabac {
            blocks.resize(all, Block::default());
            slice(&rbsp, &h, sps, pps, &mut blocks, slices)
        } else {
            whole = Verdict::Likely;
            counts.resize(all, Default::default());
            h264_vlc::slice(&rbsp, &h, sps, pps, &mut counts, slices)
        };
        match read {
            Ok(n) => next = n,
            Err(_) => return Verdict::Broken,
        }
    }
    if slices == 0 {
        Verdict::Unknown
    } else if next == all {
        whole
    } else {
        Verdict::Broken
    }
}

/// Reads one slice to its end. Returns the number of the macroblock behind it.
fn slice(
    rbsp: &[u8],
    h: &SliceInfo,
    sps: &FullSps,
    pps: &FullPps,
    blocks: &mut [Block],
    number: u32,
) -> Read<usize> {
    let kind = h.slice_type % 5;
    let start = &START[if kind == 2 {
        0
    } else {
        1 + h.cabac_init as usize
    }];
    let mut contexts = [0; CONTEXTS];
    for (c, line) in contexts.iter_mut().zip(start.chunks_exact(2)) {
        *c = start_on(line[0] as i32, line[1] as i32, h.qp);
    }
    let chroma = sps.chroma_array_type as usize;
    let samples = 256 * sps.bit_depth_luma + 2 * 64 * chroma as u32 * sps.bit_depth_chroma;
    let mut r = Reader {
        c: Cabac::new(rbsp, h.data_at),
        contexts,
        blocks,
        width: sps.width as usize,
        slice: number,
        kind,
        field: h.field as usize,
        refs: h.refs,
        eight: pps.transform_8x8,
        direct_eight: sps.direct_8x8,
        chroma,
        raw_bytes: samples as usize / 8,
        most_qp_delta: 53 + 6 * (sps.bit_depth_luma - 8),
        moved_qp: false,
        now: Block::default(),
        left: None,
        above: None,
    };
    let next = r.slice(h.first_mb as usize)?;
    let (whole, end) = r.c.finish_h264();
    if !whole || rbsp[end.min(rbsp.len())..].iter().any(|&x| x != 0) {
        return Err("the slice goes on behind its end mark");
    }
    Ok(next)
}
