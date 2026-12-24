//! Sony's unfinished recordings (`.RSV`).
//!
//! A Sony camera writes its working copy of a recording in blocks, one for each group of
//! pictures, and only turns them into an MP4 when the recording stops. The file has no header
//! and no index. Each block holds, in this order:
//!
//! 1. the camera data (`rtmd`), one packet of a fixed size for each picture;
//! 2. the pictures, H.264 or HEVC with a length before each unit, each starting with an access
//!    unit delimiter;
//! 3. the sound of the same time, uncompressed; when there are several tracks, one after the
//!    other.
//!
//! This layout was worked out and published by the makers of other tools from files of the FX3,
//! FX30 and A7S III (`docs/format/unfinished-camera-files.md` names the source). We have no real
//! file to check it with. So nothing here is taken on trust: every packet, unit and length must
//! fit the next, and a block that does not is left out and reported.

use std::ops::Range;

use crate::error::{Error, Result};
use crate::pipeline::generic::{ScanInput, ScanOutput, ScanProgress, ScannedSample, TrackTemplate};
use crate::read_at::ReadAt;

/// The first and the last four bytes of a packet's 12-byte head. Those between them vary.
const HEAD: [u8; 4] = [0x00, 0x1c, 0x01, 0x00];
const TAG: [u8; 4] = [0xf0, 0x01, 0x00, 0x10];
/// Packets of 11 to 30 KB are known.
const MAX_PACKET: usize = 256 << 10;
const READ: usize = 1 << 20;
/// A finished recording that lost its index can have a small box behind its last sound.
const BEHIND: u64 = 1024;
/// Largest unit of a picture.
const MAX_UNIT: u64 = 64 << 20;

/// Whether a camera data packet starts at `b[0]`.
pub fn starts(b: &[u8]) -> bool {
    b.get(..4) == Some(&HEAD) && b.get(8..12) == Some(&TAG)
}

/// Whether the data is laid out in Sony's blocks: a packet at the start and one after it.
pub fn applies(src: &(dyn ReadAt + Sync), from: u64) -> bool {
    packet_size(src, from).is_some()
}

fn read(src: &(dyn ReadAt + Sync), at: u64, n: usize) -> Vec<u8> {
    let n = (src.size().saturating_sub(at)).min(n as u64) as usize;
    src.read_vec(at, n).unwrap_or_default()
}

/// Whether nothing but zeros follows at `at`: cameras reserve space ahead of the recording.
fn empty(src: &(dyn ReadAt + Sync), at: u64, end: u64) -> bool {
    let b = read(src, at, (end.saturating_sub(at)).min(READ as u64) as usize);
    b.iter().all(|&b| b == 0)
}

fn packet_size(src: &(dyn ReadAt + Sync), from: u64) -> Option<u64> {
    let b = read(src, from, MAX_PACKET + 12);
    if !starts(&b) {
        return None;
    }
    memchr::memmem::find_iter(&b[12..], &HEAD)
        .map(|i| i + 12)
        .find(|&i| starts(&b[i..]))
        .map(|i| i as u64)
}

/// The next packet at `from` or later.
fn next_packet(src: &(dyn ReadAt + Sync), from: u64, to: u64) -> Option<u64> {
    let mut at = from;
    while at + 12 <= to {
        let b = read(src, at, READ.min((to - at) as usize));
        if b.len() < 12 {
            break;
        }
        let hit = memchr::memmem::find_iter(&b, &HEAD).find(|&i| starts(&b[i..]));
        if let Some(i) = hit {
            return Some(at + i as u64);
        }
        // A packet's head can straddle two reads.
        at += (b.len() - 11) as u64;
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
enum Codec {
    Avc,
    Hevc,
}

struct Frame {
    at: u64,
    end: u64,
    key: bool,
    /// It has picture data, not only the units before it.
    picture: bool,
    /// Where its last picture data (or the filler after it) ends. What follows may be sound
    /// that looks like a unit.
    data_end: u64,
}

impl Frame {
    fn new(at: u64, end: u64) -> Self {
        Frame {
            at,
            end,
            key: false,
            picture: false,
            data_end: end,
        }
    }
}

/// Follows the pictures from `at` on. Returns them and the places where one ends, so where the
/// sound can start: sound can look like one more unit for a while.
fn frames(src: &(dyn ReadAt + Sync), at: u64, to: u64, codec: Codec, prefix: usize) -> Vec<Frame> {
    let mut out: Vec<Frame> = Vec::new();
    let mut pos = at;
    while pos + prefix as u64 + 2 <= to {
        let b = read(src, pos, prefix + 2);
        if b.len() < prefix + 2 {
            break;
        }
        let len = b[..prefix].iter().fold(0u64, |a, &x| a << 8 | x as u64);
        let h = b[prefix];
        let end = pos + prefix as u64 + len;
        if h & 0x80 != 0 || !(2..=MAX_UNIT).contains(&len) || end > to {
            break;
        }
        // What kind of unit: a delimiter starts a picture, slices of some types stand alone.
        let (delimiter, slice, key, known, filler) = match codec {
            Codec::Avc => {
                let t = h & 31;
                (
                    t == 9,
                    matches!(t, 1 | 5),
                    t == 5,
                    matches!(t, 1..=12),
                    t == 12,
                )
            }
            Codec::Hevc => {
                let t = h >> 1;
                let slice = t <= 21;
                (
                    t == 35,
                    slice,
                    (16..=21).contains(&t),
                    slice || (32..=40).contains(&t),
                    t == 38,
                )
            }
        };
        if !known || (delimiter && len > 8) {
            break;
        }
        match out.last_mut() {
            // Messages may stand before the delimiter.
            Some(f) if delimiter && !f.picture => f.end = end,
            None => {
                let mut f = Frame::new(pos, end);
                (f.key, f.picture) = (slice && key, slice);
                out.push(f);
            }
            _ if delimiter => out.push(Frame::new(pos, end)),
            Some(f) => {
                f.end = end;
                f.key |= slice && key;
                f.picture |= slice;
                if slice || filler {
                    f.data_end = end;
                }
            }
        }
        pos = end;
    }
    out
}

struct Tracks {
    video: usize,
    data: Option<usize>,
    /// `(track, bytes of one sample of all its channels)`.
    sound: Vec<(usize, u64)>,
    codec: Codec,
    /// Sound samples in one picture.
    per_frame: f64,
}

fn tracks(t: &[TrackTemplate]) -> Option<Tracks> {
    let video = t.iter().position(|t| t.handler.0 == *b"vide")?;
    let v = &t[video];
    let codec = match &v.codec.0 {
        b"avc1" | b"avc3" => Codec::Avc,
        b"hvc1" | b"hev1" => Codec::Hevc,
        _ => return None,
    };
    let sound: Vec<(usize, u64)> = t
        .iter()
        .enumerate()
        .filter_map(|(i, t)| Some((i, t.pcm_frame_bytes.filter(|&b| b > 0)? as u64)))
        .collect();
    let rate = sound.first().map_or(48_000, |s| t[s.0].timescale);
    Some(Tracks {
        video,
        data: t.iter().position(|t| t.codec.0 == *b"rtmd"),
        sound,
        codec,
        per_frame: v.sample_duration? as f64 / v.timescale.max(1) as f64 * rate as f64,
    })
}

/// Scans a file of Sony's blocks. `None` when it is not one, or when the healthy clip does not
/// fit such a file.
pub fn scan(
    input: &ScanInput,
    events: &mut dyn FnMut(ScanProgress),
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<Result<ScanOutput>> {
    let src = input.src;
    let Range { start, end } = input.range;
    let size = packet_size(src, start)?;
    let t = tracks(input.tracks)?;
    let prefix = input.nal_length_size.max(1) as usize;
    let one: u64 = t.sound.iter().map(|s| s.1).sum();
    let mut out = ScanOutput::default();
    let mut found: Vec<Block> = Vec::new();
    let lost = |out: &mut ScanOutput, from: u64, to: u64| match out.unassigned.last_mut() {
        _ if to <= from => {}
        Some(r) if r.end == from => r.end = to,
        _ => out.unassigned.push(from..to),
    };
    let mut pos = start;
    let (mut blocks, mut odd, mut usual) = (0u64, 0u64, 0usize);
    let mut skipped = 0u64;
    while pos < end {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Some(Err(Error::Cancelled));
        }
        events(ScanProgress {
            done: pos - start,
            total: end - start,
        });
        if !starts(&read(src, pos, 12)) {
            let next = next_packet(src, pos + 1, end).unwrap_or(end);
            lost(&mut out, pos, next);
            pos = next;
            continue;
        }
        let block_start = pos;
        // The camera data: one packet for each picture.
        let mut packets = 0;
        while pos + size <= end && starts(&read(src, pos, 12)) {
            match t.data {
                Some(track) => out.samples.push(ScannedSample {
                    track,
                    offset: pos,
                    size: size as u32,
                    keyframe: true,
                    time_hint: None,
                }),
                None => skipped += size,
            }
            packets += 1;
            pos += size;
        }
        if end - pos < size && starts(&read(src, pos, 12)) {
            // The file ends inside a packet.
            lost(&mut out, pos, end);
            break;
        }
        // The pictures.
        let next = next_packet(src, pos, end);
        let block_end = next.unwrap_or(end);
        // Quiet sound can read as one more unit that is longer than the block: it is not part of
        // the last picture.
        let mut f = frames(src, pos, block_end, t.codec, prefix);
        let whole = |n: usize| (n as f64 * t.per_frame).round() as u64 * one;
        // The sound fills the rest of the block. Its length follows from the number of
        // pictures; one sample more or less is allowed for uneven frame rates.
        let sound = (one > 0 && !f.is_empty())
            .then(|| match next {
                Some(next) => {
                    // The exact length first: the first bytes of the sound can look like one
                    // more small unit.
                    let last = f.last()?;
                    let fits = whole(f.len());
                    [0i64, -1, 1, -2, 2].into_iter().find_map(|k| {
                        let bytes = fits.checked_add_signed(k * one as i64)?;
                        let end = next.checked_sub(bytes)?;
                        (end > last.at && unit_ends_at(src, last, end, prefix)).then_some(end)
                    })
                }
                // The last block may lack some or all of its sound.
                None => {
                    let from = f.last()?.data_end;
                    let full = f.len() == packets || (usual > 0 && f.len() >= usual);
                    let most = whole(f.len()) + 2 * one;
                    let ends = end - from <= most + BEHIND || empty(src, from + most, end);
                    // Old data can lie in the space the camera reserved ahead. As many pictures as
                    // packets, behind a block whose sound has the right length, are proof enough.
                    let counted = found.iter().any(|b| b.fits) && f.len() == packets;
                    (counted || (full && ends)).then_some(from)
                }
            })
            .flatten();
        blocks += 1;
        match sound {
            Some(from) => {
                if let Some(last) = f.last_mut() {
                    last.end = from;
                }
            }
            // Nothing says that the last picture is whole.
            None if one > 0 => {
                f.pop();
            }
            None => {}
        }
        f.retain(|f| f.picture);
        found.push(Block {
            before: found.last().map_or(0, |b| b.before + b.pictures),
            pictures: f.len(),
            bytes: block_end - block_start,
            damaged: next.is_some() && one > 0 && sound.is_none(),
            whole: f.len() == packets && (one == 0 || sound.is_some()),
            fits: sound.is_some_and(|from| {
                next.is_some() || (block_end - from).abs_diff(whole(f.len())) <= 2 * one
            }),
        });
        for f in &f {
            out.samples.push(ScannedSample {
                track: t.video,
                offset: f.at,
                size: (f.end - f.at) as u32,
                keyframe: f.key,
                time_hint: None,
            });
        }
        let after = f.last().map_or(pos, |f| f.end);
        // Where the sound starts, how many samples of each track the block has, and how many go
        // with the pictures that are left.
        let sound = match (sound, next) {
            (Some(from), Some(next)) => {
                usual = usual.max(f.len());
                let n = (next - from) / one;
                Some((from, n, n))
            }
            (Some(from), None) => {
                let n = whole(f.len()) / one;
                Some((from, n, n))
            }
            // Some pictures of the block are damaged. Its sound still ends where the block does.
            (None, Some(next)) if usual > f.len() && one > 0 => next
                .checked_sub(whole(usual))
                .filter(|&from| from >= after)
                .map(|from| (from, whole(usual) / one, whole(f.len()) / one)),
            _ => None,
        };
        match sound {
            Some((from, n, wanted)) => {
                lost(&mut out, after, from);
                let mut at = from;
                for &(track, bytes) in &t.sound {
                    let there = (n * bytes).min(block_end - at) / bytes * bytes;
                    let have = there.min(wanted * bytes);
                    if have > 0 {
                        out.samples.push(ScannedSample {
                            track,
                            offset: at,
                            size: have as u32,
                            keyframe: true,
                            time_hint: None,
                        });
                    }
                    lost(&mut out, at + have, at + there);
                    at += there;
                }
                lost(&mut out, at, block_end);
            }
            None => {
                if next.is_some() && one > 0 {
                    odd += 1;
                }
                lost(&mut out, after, block_end);
            }
        }
        pos = block_end;
    }
    // A single block is no pattern, unless it is whole.
    let alone = blocks < 2
        && found
            .iter()
            .any(|b| b.damaged || b.pictures == 0 || !b.whole);
    // Sound that fits no block belongs to another frame rate than the settings have: the general
    // scan does not need to know it. (The last block proves nothing by itself: some of its sound
    // can be missing, or other data can follow.)
    let strange = one > 0 && blocks > 1 && !found.iter().any(|b| b.fits);
    if alone || strange || !out.samples.iter().any(|s| s.track == t.video) {
        return None;
    }
    out.lost_pictures = Some(lost_pictures(&found, size));
    out.layout_fits = found.iter().any(|b| b.fits);
    out.notes.push(format!(
        "the file is laid out like a Sony .RSV: {blocks} blocks of camera data, pictures and sound"
    ));
    if skipped > 0 {
        out.notes.push(
            "the healthy clip has no camera data track (rtmd), so this file's camera data was \
             left out"
                .into(),
        );
    }
    if odd > 0 {
        out.notes.push(format!(
            "the sound of {odd} block(s) could not be told from the pictures"
        ));
    }
    Some(Ok(out))
}

struct Block {
    /// Pictures found before it.
    before: usize,
    pictures: usize,
    /// All of it, up to the next block's camera data.
    bytes: u64,
    damaged: bool,
    /// As many pictures as packets of camera data, and sound behind them.
    whole: bool,
    /// Its sound is as long as its pictures at the frame rate of the settings.
    fits: bool,
}

/// `(pictures before, lost pictures)` of the damaged blocks. Every block has as many pictures
/// as most others.
fn lost_pictures(blocks: &[Block], packet: u64) -> Vec<(usize, usize)> {
    let whole: Vec<&Block> = blocks.iter().filter(|b| !b.damaged).collect();
    let Some(usual) = whole.iter().map(|b| b.pictures).max().filter(|&n| n > 0) else {
        return Vec::new();
    };
    let mean = whole.iter().map(|b| b.bytes).sum::<u64>() / whole.len() as u64;
    blocks
        .iter()
        .filter(|b| b.damaged)
        // Damage inside the camera data ends one block and starts the next; no picture is gone.
        .filter(|b| b.pictures > 0 || b.bytes > usual as u64 * packet)
        .filter_map(|b| {
            // Without its camera data a block looks like the end of the one before it.
            let count = (b.bytes as f64 / mean.max(1) as f64).round().max(1.0) as usize;
            let lost = (count * usual).saturating_sub(b.pictures);
            (lost > 0).then_some((b.before, lost))
        })
        .collect()
}

/// Whether a unit of `f` ends exactly at `end`.
fn unit_ends_at(src: &(dyn ReadAt + Sync), f: &Frame, end: u64, prefix: usize) -> bool {
    let mut pos = f.at;
    while pos < end {
        let b = read(src, pos, prefix);
        if b.len() < prefix {
            return false;
        }
        pos += prefix as u64 + b.iter().fold(0u64, |a, &x| a << 8 | x as u64);
    }
    pos == end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fourcc::FourCC;

    /// `blocks` blocks of four pictures, with sound of 16 bits in two channels.
    fn file(blocks: usize) -> Vec<u8> {
        let mut v = Vec::new();
        for b in 0..blocks {
            for _ in 0..4 {
                v.extend(HEAD);
                v.extend([1, 2, 3, 4]);
                v.extend(TAG);
                v.resize(v.len() + 1000, b as u8);
            }
            for p in 0..4u8 {
                v.extend([0, 0, 0, 2, 9, 0x10]);
                v.extend([0, 0, 1, 0, if p == 0 { 0x65 } else { 0x41 }]);
                v.resize(v.len() + 255, p | 0x10);
            }
            v.resize(v.len() + 4 * 1920 * 4, 0);
        }
        v
    }

    fn found(b: &[u8]) -> Option<ScanOutput> {
        found_at(b, 25)
    }

    /// The same with settings of `rate` pictures a second.
    fn found_at(b: &[u8], rate: u32) -> Option<ScanOutput> {
        let t = |handler: &[u8; 4], codec: &[u8; 4], timescale, duration, pcm| TrackTemplate {
            handler: FourCC::new(handler),
            codec: FourCC::new(codec),
            sample_entry: Vec::new(),
            timescale,
            sample_duration: Some(duration),
            pcm_frame_bytes: pcm,
        };
        let tracks = [
            t(b"vide", b"avc1", rate, 1, None),
            t(b"soun", b"twos", 48_000, 1, Some(4)),
        ];
        let input = ScanInput {
            src: &b,
            range: 0..b.len() as u64,
            tracks: &tracks,
            nal_length_size: 4,
            reference: None,
        };
        scan(&input, &mut |_| {}, &Default::default()).map(|r| r.unwrap())
    }

    #[test]
    fn every_picture_and_sound_sample_is_found() {
        let out = found(&file(5)).unwrap();
        let of = |t| out.samples.iter().filter(move |s| s.track == t);
        assert_eq!(of(0).count(), 20);
        assert_eq!(of(0).filter(|s| s.keyframe).count(), 5);
        assert_eq!(of(1).map(|s| s.size).sum::<u32>(), 5 * 4 * 1920 * 4);
        assert_eq!(out.lost_pictures, Some(Vec::new()));
    }

    /// A finished recording that lost its index: the last sound is a sample short, and a small
    /// box follows it.
    #[test]
    fn a_small_box_behind_the_last_sound_costs_no_picture() {
        let whole = file(3);
        let video = |o: &ScanOutput| o.samples.iter().filter(|s| s.track == 0).count();
        let all = video(&found(&whole).unwrap());
        let mut b = whole[..whole.len() - 4].to_vec();
        b.extend([0, 0, 0, 200]);
        b.extend(b"uuid");
        b.extend([0x11; 192]);
        assert_eq!(video(&found(&b).unwrap()), all);
    }

    /// A camera reserves space ahead: zeros follow the last sound. The packets of camera data say how
    /// many pictures there are, also in a file of a single block.
    #[test]
    fn reserved_space_behind_the_last_sound_costs_no_picture() {
        for blocks in [1, 3] {
            let mut b = file(blocks);
            // The tone goes on to the end of the sound.
            let n = b.len();
            b[n - 4 * 1920 * 4..].fill(7);
            b.resize(n + 200_000, 0);
            let out = found(&b).unwrap();
            let of = |t| out.samples.iter().filter(move |s| s.track == t);
            assert_eq!(of(0).count(), 4 * blocks);
            let sound: u32 = of(1).map(|s| s.size).sum();
            assert_eq!(sound as usize, blocks * 4 * 1920 * 4);
        }
    }

    /// The reserved space is not empty: it holds what the card had there before.
    #[test]
    fn old_data_behind_the_last_sound_costs_no_picture() {
        let whole = file(3);
        let mut b = whole.clone();
        b.extend((0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8 | 0x80));
        assert_eq!(found(&b).unwrap().samples, found(&whole).unwrap().samples);
    }

    /// Settings with another frame rate than the recording's expect more or less sound in each block.
    /// They must not pass because of the last block, where the length of the sound says little.
    #[test]
    fn settings_with_another_frame_rate_do_not_fit() {
        let mut whole = file(4);
        // A tone: silence would read as padding behind the last picture.
        let block = whole.len() / 4;
        for b in whole.chunks_mut(block) {
            b[block - 4 * 1920 * 4..].fill(7);
        }
        let mut more = whole.clone();
        more.extend((0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8 | 0x80));
        let cut = whole[..whole.len() - 9000].to_vec();
        for (what, b) in [("whole", whole), ("old data behind", more), ("cut", cut)] {
            assert!(found(&b).is_some(), "{what}");
            for rate in [20, 30, 50] {
                assert!(found_at(&b, rate).is_none(), "{what} at {rate}");
            }
        }
    }

    /// A short recording is a single block. It is read with other settings too, but only the right ones
    /// may say that they fit.
    #[test]
    fn a_single_block_fits_only_the_right_frame_rate() {
        let mut b = file(1);
        let n = b.len();
        b[n - 4 * 1920 * 4..].fill(7);
        assert!(found(&b).unwrap().layout_fits);
        for rate in [20, 30, 50] {
            assert!(!found_at(&b, rate).is_some_and(|o| o.layout_fits), "{rate}");
        }
    }

    /// Quiet sound that reads as one more unit, longer than the rest of its block.
    #[test]
    fn sound_like_a_long_unit_costs_no_picture() {
        let mut b = file(4);
        let whole = found(&b).unwrap();
        let sound = whole
            .samples
            .iter()
            .filter(|s| s.track == 1)
            .nth(1)
            .unwrap();
        let at = sound.offset as usize;
        b[at..at + 5].copy_from_slice(&[0, 0, 0x90, 0, 1]);
        assert_eq!(found(&b).unwrap().samples, whole.samples);
    }

    #[test]
    fn random_damage_never_stops_the_scan() {
        let whole = file(5);
        let mut x = 0x2545_f491u32;
        let mut below = |n: usize| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as usize % n
        };
        for _ in 0..3000 {
            let mut b = whole.clone();
            for _ in 0..1 + below(4) {
                let (at, n) = (below(b.len()), below(6000));
                let to = (at + n).min(b.len());
                match below(3) {
                    0 => b[at..to].fill(below(256) as u8),
                    1 => drop(b.drain(at..to)),
                    _ => b[at] ^= 1 << below(8),
                }
            }
            b.truncate(b.len() - below(b.len() / 2));
            let Some(out) = found(&b) else { continue };
            // Every sample lies in the file, and none twice.
            let mut end = 0;
            for s in &out.samples {
                assert!(s.offset >= end, "{s:?} starts before {end}");
                end = s.offset + s.size as u64;
            }
            assert!(end <= b.len() as u64);
        }
    }

    #[test]
    fn lost_pictures_are_counted_by_block() {
        let block = |before, pictures, bytes, damaged| Block {
            before,
            pictures,
            bytes,
            damaged,
            whole: !damaged,
            fits: !damaged,
        };
        let blocks = [
            block(0, 12, 1000, false),
            block(12, 5, 1100, true),
            // Two blocks: the camera data between them is gone.
            block(17, 3, 2100, true),
            // Damage inside the camera data only.
            block(20, 0, 100, true),
            block(20, 12, 900, false),
        ];
        assert_eq!(lost_pictures(&blocks, 10), [(12, 7), (17, 21)]);
    }
}
