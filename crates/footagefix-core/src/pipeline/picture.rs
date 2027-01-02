//! Finds picture settings (H.264/HEVC parameter sets) that decode a recording, when no healthy
//! clip or built-in profile has exactly its mode.
//!
//! A profile bundles picture settings, sound settings and a sample layout. A recording can
//! need the picture settings of one profile and the sound of another, or a picture size no
//! profile has. The settings that matter to a decoder are few, and one maker's encoder keeps
//! them across models and sizes. So [`search`] tries, on the first keyframe and the frames
//! after it:
//!
//! 1. every distinct set of picture settings at its own size;
//! 2. every distinct set with its picture size replaced.
//!
//! The arithmetic coding of H.264 and HEVC loses its place at once with a wrong setting or a
//! wrong width, and ffmpeg reports it. An H.264 picture also shows its height: decoded into a
//! picture that is too tall, the decoder says how many blocks were missing; decoded into one that is too
//! wide, it breaks at the true width. So any H.264 size is found, up to the crop of its last blocks. An HEVC decoder says nothing when a frame ends
//! before the picture does, and a wrong width can pass that way too. So the keyframe must fill
//! the picture to its last row ([`Picture::filled`]), and only known sizes are tried: the widths
//! from the most to the least common, and the tallest picture of each width first.
//!
//! A decoder does not notice a wrong table for the picture detail (scaling lists) or a wrong colour
//! offset: the pictures come out in wrong tones without an error. [`tell_apart`] compares the pictures
//! that such settings give. What is left stays a guess, and the caller says so.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::codec::bits::{BitReader, unescape};
use crate::ffmpeg::{self, PictureCheck};
use crate::mp4::atom::Atom;
use crate::mp4::reference::Reference;

/// Most settings tried in the search for a picture size. A count and not a time: a busy computer must
/// not give another result than an idle one.
const MAX_TRIES: usize = 2400;
/// One decode of a few frames; a wrong setting can make the decoder crawl. Settings that run out of
/// time count as wrong, so this has to be long enough for the right ones on a slow or busy
/// computer: 32 frames of 4K 4:2:2 take 3.4 s of one fast core.
const DECODE_LIMIT: Duration = Duration::from_secs(60);

/// The size of a picture and a checksum of it ([`Picture::first_shown`]). No checksum: it could not be seen.
pub(super) type Shown = (Option<(u32, u32)>, Option<u64>);

/// A decoder was stopped, because the time ran out or the repair was cancelled. What it would have said is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stopped;

/// Picture sizes cameras and phones record, most common first.
const SIZES: &[(u32, u32)] = &[
    (1920, 1080),
    (3840, 2160),
    (1280, 720),
    (4096, 2160),
    (1080, 1920),
    (2160, 3840),
    (720, 1280),
    (2704, 1520),
    (2688, 1512),
    (2720, 1530),
    (1920, 1440),
    (1440, 1920),
    (2560, 1440),
    (2048, 1080),
    (2704, 2028),
    (4000, 3000),
    (4032, 3024),
    (5312, 2988),
    (5120, 2880),
    (5120, 2700),
    (7680, 4320),
    (8192, 4320),
    (1440, 1080),
    (1440, 1440),
    (2880, 2880),
    (3840, 3840),
    (3840, 1920),
    (5760, 2880),
    (960, 540),
    (848, 480),
    (854, 480),
    (640, 480),
    (640, 360),
    (720, 480),
    (720, 576),
    (480, 360),
    (320, 240),
];

/// An H.264 or HEVC sample entry, taken apart.
#[derive(Clone, Debug)]
pub struct Picture {
    entry: Vec<u8>,
    pub hevc: bool,
    pub length_size: usize,
    vps: Vec<Vec<u8>>,
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
}

/// Bytes of a visual sample entry before its boxes.
const VISUAL_HEAD: usize = 86;

/// `(start, size)` of the `avcC`/`hvcC` box inside a sample entry.
fn config_box(entry: &[u8]) -> Option<(usize, usize, bool)> {
    let mut at = VISUAL_HEAD;
    while at + 8 <= entry.len() {
        let n = u32::from_be_bytes(entry[at..at + 4].try_into().ok()?) as usize;
        if n < 8 || at + n > entry.len() {
            return None;
        }
        match &entry[at + 4..at + 8] {
            b"avcC" => return Some((at, n, false)),
            b"hvcC" => return Some((at, n, true)),
            _ => at += n,
        }
    }
    None
}

fn take_nal(b: &[u8], at: &mut usize) -> Option<Vec<u8>> {
    let n = u16::from_be_bytes([*b.get(*at)?, *b.get(*at + 1)?]) as usize;
    let nal = b.get(*at + 2..*at + 2 + n)?.to_vec();
    *at += 2 + n;
    Some(nal)
}

impl Picture {
    /// The picture parameter sets, as NAL units.
    pub fn pps(&self) -> &[Vec<u8>] {
        &self.pps
    }

    pub fn from_entry(entry: &[u8]) -> Option<Picture> {
        let (start, n, hevc) = config_box(entry)?;
        let c = &entry[start + 8..start + n];
        let (mut vps, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
        let length_size;
        if hevc {
            length_size = (c.get(21)? & 3) as usize + 1;
            let mut at = 23;
            for _ in 0..*c.get(22)? {
                let kind = c.get(at)? & 0x3f;
                let count = u16::from_be_bytes([*c.get(at + 1)?, *c.get(at + 2)?]);
                at += 3;
                for _ in 0..count {
                    let nal = take_nal(c, &mut at)?;
                    match kind {
                        32 => vps.push(nal),
                        33 => sps.push(nal),
                        34 => pps.push(nal),
                        _ => {}
                    }
                }
            }
        } else {
            length_size = (c.get(4)? & 3) as usize + 1;
            let mut at = 6;
            for _ in 0..c.get(5)? & 0x1f {
                sps.push(take_nal(c, &mut at)?);
            }
            let count = *c.get(at)?;
            at += 1;
            for _ in 0..count {
                pps.push(take_nal(c, &mut at)?);
            }
        }
        (!sps.is_empty() && !pps.is_empty()).then(|| Picture {
            entry: entry.to_vec(),
            hevc,
            length_size,
            vps,
            sps,
            pps,
        })
    }

    /// The sample entry these settings came from, or were rebuilt into.
    pub fn entry(&self) -> &[u8] {
        &self.entry
    }

    /// Displayed size, as the sample entry states it.
    pub fn size(&self) -> (u32, u32) {
        let at = |i: usize| u16::from_be_bytes([self.entry[i], self.entry[i + 1]]) as u32;
        (at(32), at(34))
    }

    /// Whether these are the parameter sets `sps` and `pps`, byte for byte.
    pub fn has_sets(&self, sps: &[Vec<u8>], pps: &[Vec<u8>]) -> bool {
        self.sps == sps && self.pps == pps
    }

    pub fn same_settings(&self, o: &Picture) -> bool {
        self.sps == o.sps && self.pps == o.pps
    }

    /// H.264: whether these settings are those of `o`, but let a picture build on fewer others. The decoder
    /// then drops pictures that are still needed and takes the wrong ones, without an error. Room for more than
    /// needed does no harm: of two such settings that give different pictures, these are wrong.
    pub fn too_few_references(&self, o: &Picture) -> bool {
        let read = |p: &Picture| Sps::read(p.sps.first()?, p.hevc);
        let (Some(a), Some(b)) = (read(self), read(o)) else {
            return false;
        };
        let (Some(few), Some(more)) = (a.references(), b.references()) else {
            return false;
        };
        few < more
            && self.pps == o.pps
            && (a.coded, &a.flags) == (b.coded, &b.flags)
            && a.before_references() == b.before_references()
    }

    /// The settings with `frames` as a raw stream for ffmpeg.
    fn stream(&self, frames: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames.len() + 1024);
        for n in self.vps.iter().chain(&self.sps).chain(&self.pps) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(n);
        }
        out.extend_from_slice(frames);
        out
    }

    fn check(&self, frames: &[u8], cancel: &AtomicBool) -> Option<PictureCheck> {
        ffmpeg::picture_check(self.hevc, self.stream(frames), DECODE_LIMIT, cancel)
    }

    /// H.264: the frames without those that name a set of picture settings (PPS) which these
    /// settings do not have, and how many slices went. Sony cameras choose among several sets, and
    /// another recording's list can lack one of them: that says nothing against the others.
    fn readable(&self, frames: &[u8]) -> (Vec<u8>, usize) {
        let numbers = |nal: &[u8], n: usize| -> Option<u32> {
            let b = nal.get(1..nal.len().min(24))?;
            let mut at = 0;
            let mut bit = || -> Option<u32> {
                let v = b.get(at / 8)? >> (7 - at % 8) & 1;
                at += 1;
                Some(v as u32)
            };
            let mut last = 0;
            for _ in 0..n {
                let mut zeros = 0;
                while bit()? == 0 {
                    zeros += 1;
                    if zeros > 24 {
                        return None;
                    }
                }
                last = 1;
                for _ in 0..zeros {
                    last = last << 1 | bit()?;
                }
                last -= 1;
            }
            Some(last)
        };
        let known: Vec<u32> = self.pps.iter().filter_map(|p| numbers(p, 1)).collect();
        let starts: Vec<usize> = memchr::memmem::find_iter(frames, &[0, 0, 0, 1]).collect();
        let mut out = Vec::with_capacity(frames.len());
        let mut left_out = 0;
        for (k, &from) in starts.iter().enumerate() {
            let to = starts.get(k + 1).copied().unwrap_or(frames.len());
            let nal = &frames[from + 4..to];
            let slice = nal.first().is_some_and(|h| matches!(h & 31, 1 | 5));
            // First block, kind of slice, picture settings.
            if slice && numbers(nal, 3).is_some_and(|id| !known.contains(&id)) {
                left_out += 1;
            } else {
                out.extend_from_slice(&frames[from..to]);
            }
        }
        (out, left_out)
    }

    /// Whether a decoder is told the same.
    pub(super) fn says_the_same(&self, o: &Picture) -> bool {
        self.length_size == o.length_size
            && (&self.vps, &self.sps, &self.pps) == (&o.vps, &o.sps, &o.pps)
    }

    /// True when ffmpeg decodes the frames without a word.
    pub(super) fn decodes(&self, frames: &[u8], cancel: &AtomicBool) -> bool {
        self.check(frames, cancel)
            .is_some_and(|c| c.errors == 0 && c.missing_blocks == 0)
    }

    /// The size of the pictures, as the settings say.
    pub(super) fn display(&self) -> Option<(u32, u32)> {
        let sps = self.sps.first()?;
        let display = if self.hevc {
            crate::codec::hevc::parse_sps(&unescape(sps.get(2..)?))
                .ok()?
                .display
        } else {
            crate::codec::avc::parse_sps(&unescape(sps.get(1..)?))
                .ok()?
                .display
        };
        Some((display.0, display.1))
    }

    /// Whether a decoder takes the keyframe without a word and fills the whole picture. An error when it was
    /// stopped: that says nothing.
    pub(super) fn suits(&self, key: &[u8], cancel: &AtomicBool) -> Result<bool, Stopped> {
        let c = self.check(key, cancel).ok_or(Stopped)?;
        if c.errors > 0 || c.missing_blocks > 0 {
            return Ok(false);
        }
        if !self.hevc {
            return Ok(true);
        }
        match ffmpeg::first_picture(true, self.stream(key), DECODE_LIMIT, cancel) {
            ffmpeg::FirstPicture::Stopped => Err(Stopped),
            ffmpeg::FirstPicture::Nothing => Ok(false),
            ffmpeg::FirstPicture::NoRaw => Ok(true),
            ffmpeg::FirstPicture::Raw(raw) => Ok(self.fills(&raw) != Some(false)),
        }
    }

    /// What the first picture looks like with these settings.
    pub(super) fn first_shown(&self, key: &[u8], cancel: &AtomicBool) -> Result<Shown, Stopped> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let sum = match ffmpeg::first_picture(self.hevc, self.stream(key), DECODE_LIMIT, cancel) {
            ffmpeg::FirstPicture::Raw(raw) => {
                let mut h = DefaultHasher::new();
                raw.hash(&mut h);
                Some(h.finish())
            }
            ffmpeg::FirstPicture::Stopped => return Err(Stopped),
            _ => None,
        };
        Ok((self.display(), sum))
    }

    /// HEVC: true when the keyframe fills the whole picture. A decoder says nothing when a frame
    /// ends before the picture does, so a wrong size can decode without an error; the part no
    /// block was written to is still zero, a colour no camera writes. `None` when this ffmpeg
    /// cannot say.
    fn filled(&self, key: &[u8], cancel: &AtomicBool) -> Option<bool> {
        let raw = match ffmpeg::first_picture(true, self.stream(key), DECODE_LIMIT, cancel) {
            ffmpeg::FirstPicture::Raw(raw) => raw,
            ffmpeg::FirstPicture::NoRaw => return None,
            ffmpeg::FirstPicture::Nothing | ffmpeg::FirstPicture::Stopped => return Some(false),
        };
        self.fills(&raw)
    }

    /// HEVC: whether the last rows of a decoded picture hold something.
    fn fills(&self, raw: &[u8]) -> Option<bool> {
        let sps = crate::codec::hevc::parse_sps(&unescape(self.sps.first()?.get(2..)?)).ok()?;
        let bytes = if sps.bit_depth > 8 { 2 } else { 1 };
        let (w, h) = (sps.display.0 as usize, sps.display.1 as usize);
        let (cw, ch) = match sps.chroma_format_idc {
            1 => (w.div_ceil(2), h.div_ceil(2)),
            2 => (w.div_ceil(2), h),
            3 => (w, h),
            _ => return None,
        };
        // The first colour plane follows the brightness plane.
        let end = (w * h + cw * ch) * bytes;
        let row = raw.get(end - cw * bytes..end);
        Some(row.is_some_and(|row| {
            let set = row
                .chunks_exact(bytes)
                .filter(|v| v.iter().any(|&b| b != 0))
                .count();
            set * 50 >= cw * 49
        }))
    }

    /// The same settings for another picture size. `grid`: the coded size is rounded up to a
    /// multiple of it and cropped. `None` when the SPS cannot be read that far.
    fn resized(&self, size: (u32, u32), grid: u32) -> Option<Picture> {
        let sps = Sps::read(self.sps.first()?, self.hevc)?.write(size, grid)?;
        let mut p = self.clone();
        p.sps = vec![sps];
        // A larger picture needs a higher level than the old size stated; a decoder may refuse
        // it otherwise. Level 5.1 covers 4K at 60 fps, 6.2 everything above.
        let pixels = size.0 as u64 * size.1 as u64;
        let level = match (self.hevc, pixels) {
            (_, 0..=2_228_224) => 0,
            (false, 2_228_225..=9_437_184) => 51,
            (false, _) => 62,
            (true, 2_228_225..=8_912_896) => 153,
            (true, _) => 186,
        };
        p.raise_level(level)?;
        p.rebuild(size)?;
        Some(p)
    }

    /// Raises the level in the SPS and in the configuration box to at least `level`.
    fn raise_level(&mut self, level: u8) -> Option<()> {
        let (start, _, hevc) = config_box(&self.entry)?;
        let (in_sps, in_box) = if hevc { (14, 12) } else { (3, 3) };
        // The bytes before an HEVC level can hold emulation prevention: find its place in the
        // escaped unit.
        let sps = self.sps.first_mut()?;
        let (mut at, mut raw, mut zeros) = (0, 0, 0);
        while raw < in_sps || (zeros >= 2 && *sps.get(at)? == 3) {
            let b = *sps.get(at)?;
            at += 1;
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            raw += 1;
        }
        let b = sps.get_mut(at)?;
        *b = level.max(*b);
        let c = self.entry.get_mut(start + 8 + in_box)?;
        *c = level.max(*c);
        Some(())
    }

    /// Writes the parameter sets and the size back into the sample entry.
    fn rebuild(&mut self, size: (u32, u32)) -> Option<()> {
        let (start, n, hevc) = config_box(&self.entry)?;
        let old = &self.entry[start + 8..start + n];
        let list = |out: &mut Vec<u8>, nals: &[Vec<u8>]| {
            for nal in nals {
                out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
                out.extend_from_slice(nal);
            }
        };
        let mut c: Vec<u8>;
        if hevc {
            c = old[..22].to_vec();
            c.push(3);
            for (kind, nals) in [(32u8, &self.vps), (33, &self.sps), (34, &self.pps)] {
                c.push(0x80 | kind);
                c.extend_from_slice(&(nals.len() as u16).to_be_bytes());
                list(&mut c, nals);
            }
        } else {
            c = old[..5].to_vec();
            c.push(0xe0 | self.sps.len() as u8);
            list(&mut c, &self.sps);
            c.push(self.pps.len() as u8);
            list(&mut c, &self.pps);
            // The High profile fields after the last PPS stay as they were.
            let mut at = 6;
            for _ in 0..old[5] & 0x1f {
                take_nal(old, &mut at)?;
            }
            let count = *old.get(at)?;
            at += 1;
            for _ in 0..count {
                take_nal(old, &mut at)?;
            }
            c.extend_from_slice(&old[at..]);
        }
        let mut e = self.entry[..VISUAL_HEAD].to_vec();
        e[32..34].copy_from_slice(&(size.0 as u16).to_be_bytes());
        e[34..36].copy_from_slice(&(size.1 as u16).to_be_bytes());
        let mut at = VISUAL_HEAD;
        while at + 8 <= self.entry.len() {
            let n = u32::from_be_bytes(self.entry[at..at + 4].try_into().ok()?) as usize;
            if n < 8 || at + n > self.entry.len() {
                break;
            }
            match &self.entry[at + 4..at + 8] {
                b"avcC" | b"hvcC" => {
                    e.extend_from_slice(&(c.len() as u32 + 8).to_be_bytes());
                    e.extend_from_slice(&self.entry[at + 4..at + 8]);
                    e.extend_from_slice(&c);
                }
                // A clean aperture and a pixel shape belong to the old size.
                b"clap" | b"pasp" => {}
                _ => e.extend_from_slice(&self.entry[at..at + n]),
            }
            at += n;
        }
        let total = (e.len() as u32).to_be_bytes();
        e[..4].copy_from_slice(&total);
        self.entry = e;
        Some(())
    }
}

/// An SPS split at its picture size.
#[derive(Clone, Debug, PartialEq)]
struct Sps {
    hevc: bool,
    before: Vec<bool>,
    /// Coded size in pixels.
    coded: (u32, u32),
    cropped: bool,
    chroma: u32,
    /// H.264: `frame_mbs_only_flag` and the one or two flags after it.
    frame_mbs_only: bool,
    flags: Vec<bool>,
    after: Vec<bool>,
    /// H.264: where `max_num_ref_frames` starts and ends in `before`, and its value.
    references: Option<(usize, usize, u32)>,
}

fn skip_scaling_list(r: &mut BitReader, size: usize) -> Result<(), String> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            next = (last + r.se()? + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

impl Sps {
    fn read(nal: &[u8], hevc: bool) -> Option<Sps> {
        let rbsp = unescape(nal);
        // Without the stop bit and the zeros after it.
        let last = rbsp.iter().rposition(|&b| b != 0)?;
        let end = last * 8 + 7 - rbsp[last].trailing_zeros() as usize;
        let bits = |a: usize, b: usize| -> Vec<bool> {
            (a..b)
                .map(|i| rbsp[i / 8] >> (7 - i % 8) & 1 == 1)
                .collect()
        };
        let mut r = BitReader::new(&rbsp);
        Self::fields(&mut r, hevc)
            .ok()
            .filter(|_| r.bit_pos() <= end)
            .map(|(at, mut s)| {
                s.before = bits(0, at);
                s.after = bits(r.bit_pos(), end);
                s
            })
    }

    /// Reads up to the end of the cropping fields; also gives where the size starts.
    fn fields(r: &mut BitReader, hevc: bool) -> Result<(usize, Sps), String> {
        let mut s = Sps {
            hevc,
            before: Vec::new(),
            coded: (0, 0),
            cropped: false,
            chroma: 1,
            frame_mbs_only: true,
            flags: Vec::new(),
            after: Vec::new(),
            references: None,
        };
        let at;
        if hevc {
            r.skip(16 + 4)?;
            let sub_layers = r.u(3)? as usize;
            r.skip(1 + 96)?;
            let mut present = Vec::new();
            for _ in 0..sub_layers {
                present.push((r.flag()?, r.flag()?));
            }
            if sub_layers > 0 {
                r.skip(2 * (8 - sub_layers))?;
            }
            for (profile, level) in present {
                r.skip(88 * profile as usize + 8 * level as usize)?;
            }
            r.ue()?;
            s.chroma = r.ue()?;
            if s.chroma == 3 {
                r.skip(1)?;
            }
            at = r.bit_pos();
            s.coded = (r.ue()?, r.ue()?);
        } else {
            r.skip(8)?;
            let profile = r.u(8)?;
            r.skip(16)?;
            r.ue()?;
            if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128) {
                s.chroma = r.ue()?;
                if s.chroma == 3 {
                    r.skip(1)?;
                }
                r.ue()?;
                r.ue()?;
                r.skip(1)?;
                if r.flag()? {
                    for i in 0..if s.chroma == 3 { 12 } else { 8 } {
                        if r.flag()? {
                            skip_scaling_list(r, if i < 6 { 16 } else { 64 })?;
                        }
                    }
                }
            }
            r.ue()?;
            match r.ue()? {
                0 => {
                    r.ue()?;
                }
                1 => {
                    r.skip(1)?;
                    r.se()?;
                    r.se()?;
                    for _ in 0..r.ue()?.min(255) {
                        r.se()?;
                    }
                }
                _ => {}
            }
            let (from, n) = (r.bit_pos(), r.ue()?);
            s.references = Some((from, r.bit_pos(), n));
            r.skip(1)?;
            at = r.bit_pos();
            let (w, h) = (r.ue()? + 1, r.ue()? + 1);
            s.frame_mbs_only = r.flag()?;
            if !s.frame_mbs_only {
                s.flags.push(r.flag()?);
            }
            s.flags.push(r.flag()?);
            let unit = if s.frame_mbs_only { 16 } else { 32 };
            s.coded = (w.saturating_mul(16), h.saturating_mul(unit));
        }
        s.cropped = r.flag()?;
        if s.cropped {
            for _ in 0..4 {
                r.ue()?;
            }
        }
        Ok((at, s))
    }

    /// The SPS as a NAL unit for a picture of `size` pixels.
    fn write(&self, size: (u32, u32), grid: u32) -> Option<Vec<u8>> {
        let mut b = self.before.clone();
        let ue = |b: &mut Vec<bool>, v: u32| {
            let x = v as u64 + 1;
            let n = 64 - x.leading_zeros();
            b.extend(std::iter::repeat_n(false, n as usize - 1));
            b.extend((0..n).rev().map(|i| x >> i & 1 == 1));
        };
        let (mut sx, mut sy) = match self.chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let unit = match (self.hevc, self.frame_mbs_only) {
            (true, _) => grid,
            (false, true) => 16,
            (false, false) => 32,
        };
        let w = size.0.next_multiple_of(if self.hevc { grid } else { 16 });
        let h = size.1.next_multiple_of(unit);
        if self.hevc {
            ue(&mut b, w);
            ue(&mut b, h);
        } else {
            ue(&mut b, w / 16 - 1);
            ue(&mut b, h / unit - 1);
            b.push(self.frame_mbs_only);
            b.extend(&self.flags);
            if !self.frame_mbs_only {
                sy *= 2;
            }
        }
        let (cx, cy) = (w - size.0, h - size.1);
        if cx % sx != 0 || cy % sy != 0 {
            (sx, sy) = (0, 0);
        }
        if sx == 0 {
            return None;
        }
        b.push(cx + cy > 0);
        if cx + cy > 0 {
            for v in [0, cx / sx, 0, cy / sy] {
                ue(&mut b, v);
            }
        }
        b.extend(&self.after);
        b.push(true);
        let mut out = Vec::new();
        let mut zeros = 0;
        for c in b.chunks(8) {
            let byte = c
                .iter()
                .enumerate()
                .fold(0u8, |a, (i, &x)| a | (x as u8) << (7 - i));
            if zeros >= 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            out.push(byte);
        }
        Some(out)
    }

    /// Everything but the size and the level: equal for one encoder's modes.
    fn family(&self) -> (Vec<bool>, Vec<bool>, Vec<bool>) {
        let mut before = self.before.clone();
        let level = if self.hevc { 16 + 8 + 88 } else { 24 };
        if before.len() >= level + 8 {
            before[level..level + 8].fill(false);
        }
        (before, self.flags.clone(), self.after.clone())
    }

    /// How many other pictures one may build on (H.264).
    fn references(&self) -> Option<u32> {
        self.references.map(|r| r.2)
    }

    /// H.264: the part before the picture size without the level, the notes next to it that change nothing
    /// for a decoder, and the number of references.
    fn before_references(&self) -> Vec<bool> {
        let mut b = self.family().0;
        b[16..24].fill(false);
        if let Some((from, to, _)) = self.references {
            b.drain(from..to);
        }
        b
    }

    /// The coded size grid the encoder uses: a cropped height that is a multiple of 16 says 16.
    fn grid(&self) -> u32 {
        if self.cropped && self.coded.0 % 16 == 0 && self.coded.1 % 16 == 0 {
            16
        } else {
            8
        }
    }
}

/// What the search needs from a reference clip.
pub trait VideoEntry: Sized {
    /// The video track's sample entry (box header included).
    fn video_entry(&self) -> Option<Vec<u8>>;
    /// The same reference with another video sample entry and picture size.
    fn with_video_entry(&self, entry: &[u8], size: (u32, u32)) -> Option<Self>;
}

impl VideoEntry for Reference {
    fn video_entry(&self) -> Option<Vec<u8>> {
        let stsd = self
            .trak(self.video_track()?)
            .find(&[b"mdia", b"minf", b"stbl", b"stsd"])?
            .payload()?;
        let n = u32::from_be_bytes(stsd.get(8..12)?.try_into().ok()?) as usize;
        stsd.get(8..8 + n).map(<[u8]>::to_vec)
    }

    fn with_video_entry(&self, entry: &[u8], size: (u32, u32)) -> Option<Reference> {
        let mut moov = self.moov.clone();
        let trak = moov
            .children_mut()
            .get_mut(self.video_track()?.moov_index)?;
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend_from_slice(entry);
        *trak.find_mut(&[b"mdia", b"minf", b"stbl", b"stsd"])? = Atom::leaf(b"stsd", stsd);
        // The track header ends with the picture size in 16.16 fixed point.
        let tkhd = trak.find_mut(&[b"tkhd"])?;
        let mut h = tkhd.payload()?.to_vec();
        let at = h.len().checked_sub(8)?;
        h[at..at + 4].copy_from_slice(&(size.0 << 16).to_be_bytes());
        h[at + 4..].copy_from_slice(&(size.1 << 16).to_be_bytes());
        *tkhd = Atom::leaf(b"tkhd", h);
        Reference::from_parts(&self.path, self.file_size, self.ftyp.clone(), moov).ok()
    }
}

/// Picture settings that decode the frames.
#[derive(Clone, Debug)]
pub struct Found {
    pub picture: Picture,
    /// Index of the candidate they came from.
    pub from: usize,
    /// The candidate's picture size was replaced.
    pub resized: bool,
    /// Every candidate whose settings decode the frames as well, at the size found. Of equal settings
    /// each one is listed.
    pub rivals: Vec<(usize, Picture)>,
}

/// The start of a recording as a raw stream: a keyframe and the frames after it.
#[derive(Clone, Debug, Default)]
pub struct Frames {
    pub stream: Vec<u8>,
    /// Where the keyframe ends in `stream`, and where the first few frames end.
    pub key: usize,
    pub few: usize,
}

/// Looks for settings that decode the frames without an error. `cands`: most likely first.
///
/// A wrong HEVC setting can pass a few frames by chance, so settings that pass must also decode
/// the longer run. When none decodes all of it (the run itself can be damaged), the settings
/// with the fewest errors on it are taken.
/// `report` hears how many of the tries of a long search are done.
pub fn search(
    cands: &[Picture],
    frames: &Frames,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(usize, usize),
) -> Option<Found> {
    search_in(cands, frames, cancel, report, true)
}

/// [`search`] among the candidates as they are, without looking for another picture size: for settings
/// that are known to fit, such as those of a clip that decodes the recording.
pub fn compare(cands: &[Picture], frames: &Frames, cancel: &AtomicBool) -> Option<Found> {
    search_in(cands, frames, cancel, &mut |_, _| {}, false)
}

fn search_in(
    cands: &[Picture],
    frames: &Frames,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(usize, usize),
    resize: bool,
) -> Option<Found> {
    let few = &frames.stream[..frames.few];
    let mut own: Vec<(usize, &Picture)> = Vec::new();
    for (i, p) in cands.iter().enumerate() {
        if !own.iter().any(|(_, o)| o.same_settings(p)) {
            own.push((i, p));
        }
    }
    let key = &frames.stream[..frames.key.min(frames.few)];
    let judge = |q: &Picture, resized: bool| -> Option<u32> {
        // A decoder stops where its picture is full and says nothing about the rest of the data.
        // No camera spends a byte on each pixel, not even at the highest rates.
        let (w, h) = q.size();
        if q.hevc && key.len() as u64 > w as u64 * h as u64 {
            return None;
        }
        if q.hevc {
            // A size of our own making needs this proof; a clip's own settings only must not
            // fail it.
            match q.filled(key, cancel) {
                Some(true) => {}
                None if !resized => {}
                _ => return None,
            }
        }
        if q.hevc {
            if !q.decodes(few, cancel) {
                return None;
            }
            if frames.few == frames.stream.len() {
                return Some(0);
            }
            let c = q.check(&frames.stream, cancel)?;
            return Some(c.errors + (c.missing_blocks > 0) as u32);
        }
        // The keyframe has to be readable, and most of the others.
        if q.readable(key).1 > 0 {
            return None;
        }
        let (some, left_out) = q.readable(few);
        if some.len() * 2 < few.len() || !q.decodes(&some, cancel) {
            return None;
        }
        if frames.few == frames.stream.len() {
            return Some(left_out as u32);
        }
        let (all, left_out) = q.readable(&frames.stream);
        let c = q.check(&all, cancel)?;
        Some(c.errors + (c.missing_blocks > 0) as u32 + left_out as u32)
    };
    let debug = std::env::var_os("FOOTAGEFIX_SETTINGS_DEBUG").is_some();
    let all = |(i, p): &(usize, &Picture)| {
        if debug {
            let (a, b) = (p.check(few, cancel), p.check(&frames.stream, cancel));
            eprintln!(
                "picture: candidate {i} {:?}: {a:?}, longer run {b:?}",
                p.size()
            );
        }
        judge(p, false).map(|e| (e, ()))
    };
    // All of them, not only the first that fits: a decoder does not notice every wrong setting.
    let fits = passing(&own, cancel, false, &mut |_, _| {}, all);
    if let Some(least) = fits.iter().map(|f| f.1).min() {
        let equal: Vec<&Picture> = (fits.iter())
            .filter(|f| f.1 == least)
            .map(|f| own[f.0].1)
            .collect();
        let size = equal[0].size();
        let rivals: Vec<(usize, Picture)> = (cands.iter().enumerate())
            .filter(|(_, p)| p.size() == size && equal.iter().any(|q| q.same_settings(p)))
            .map(|(i, p)| (i, p.clone()))
            .collect();
        return Some(Found {
            picture: rivals[0].1.clone(),
            from: rivals[0].0,
            resized: false,
            rivals,
        });
    }
    if !resize {
        return None;
    }
    // One candidate per encoder: settings that differ only in picture size are one.
    let mut families: Vec<(usize, &Picture, Sps)> = Vec::new();
    for &(i, p) in &own {
        let Some(s) = Sps::read(&p.sps[0], p.hevc) else {
            continue;
        };
        if !families
            .iter()
            .any(|(_, q, t)| q.pps == p.pps && t.family() == s.family())
        {
            families.push((i, p, s));
        }
    }
    let mut sizes = SIZES.to_vec();
    for (_, p) in &own {
        if !sizes.contains(&p.size()) {
            sizes.push(p.size());
        }
    }
    let (from, picture, grid) = if families.first()?.1.hevc {
        // A picture that is cut too short decodes without an error and is full: of the sizes
        // of one width, the tallest that fits is right.
        let rank: Vec<u32> = sizes.iter().map(|s| s.0).collect();
        sizes.sort_by_key(|s| {
            let at = rank.iter().position(|&w| w == s.0);
            (at, std::cmp::Reverse(s.1))
        });
        let mut tries = Vec::new();
        for &size in &sizes {
            for (f, (_, _, s)) in families.iter().enumerate() {
                let grid = s.grid();
                tries.push((f, size, grid));
                if size.0 % 16 != 0 || size.1 % 16 != 0 {
                    tries.push((f, size, 24 - grid));
                }
            }
        }
        tries.truncate(MAX_TRIES);
        let (k, q) = fewest(&tries, cancel, report, |&(f, size, grid)| {
            let q = families[f].1.resized(size, grid)?;
            judge(&q, true).map(|e| (e, q))
        })?;
        (tries[k].0, q, tries[k].2)
    } else {
        // The first keyframe itself says how wide it is ([`widths`]); the height follows from the
        // blocks a tall picture lacks.
        let coded = |s: &(u32, u32)| (s.0.next_multiple_of(16), s.1.next_multiple_of(16));
        let mut known: Vec<u32> = Vec::new();
        for (w, _) in sizes.iter().map(coded) {
            if !known.contains(&w) {
                known.push(w);
            }
        }
        let key = &few[..frames.key];
        let measured = passing(&families, cancel, false, &mut |_, _| {}, |(_, p, _)| {
            Some((0, widths(p, key, cancel)))
        });
        let mut tries: Vec<(usize, u32)> = Vec::new();
        for n in 0..=PAST_THE_EDGE as usize {
            for (f, _, w) in &measured {
                tries.extend(w.as_ref().and_then(|w| w.get(n)).map(|&w| (*f, w)));
            }
        }
        // Then the widths cameras use, for every encoder: a decoder can go on further than measured.
        // It never breaks before the edge, so a width past the break is not tried; settings that read
        // nothing at any width get none.
        for w in known {
            for (f, _, m) in &measured {
                let below = match m {
                    Some(m) => m.last().is_some_and(|&least| w < least),
                    None => true,
                };
                if below && !tries.contains(&(*f, w)) {
                    tries.push((*f, w));
                }
            }
        }
        tries.truncate(MAX_TRIES);
        let (k, q) = fewest(&tries, cancel, report, |&(f, w)| {
            let p = families[f].1;
            let h = avc_height(p, w, key, cancel)?;
            let size = sizes.iter().find(|s| coded(s) == (w, h)).copied();
            let q = p.resized(size.unwrap_or((w, h)), 16)?;
            if debug {
                eprintln!(
                    "picture: family {f} at {w}: height {h}, {:?}",
                    judge(&q, true)
                );
            }
            judge(&q, true).map(|e| (e, q))
        })?;
        (tries[k].0, q, 16)
    };
    // The other encoders at the size that was found: they can differ in what a decoder does not notice.
    let size = picture.size();
    let mut fits = passing(&families, cancel, false, &mut |_, _| {}, |(_, p, _)| {
        let q = p.resized(size, grid)?;
        judge(&q, true).map(|e| (e, q))
    });
    let least = fits.iter().map(|f| f.1).min().unwrap_or(0);
    fits.retain(|f| f.1 == least);
    let mut rivals: Vec<(usize, Picture)> = Vec::new();
    for (i, p) in cands.iter().enumerate() {
        let Some(s) = Sps::read(&p.sps[0], p.hevc) else {
            continue;
        };
        let of = (fits.iter()).find(|(f, _, _)| {
            let (_, q, t) = &families[*f];
            q.pps == p.pps && t.family() == s.family()
        });
        rivals.extend(of.map(|(_, _, q)| (i, q.clone())));
    }
    Some(Found {
        picture,
        from: families[from].0,
        resized: true,
        rivals,
    })
}

/// How many blocks past the right edge a decoder can go on before it notices.
const PAST_THE_EDGE: u32 = 10;

/// The widths an H.264 keyframe can have with these settings, the likeliest first. Decoded into a picture
/// far too wide, its first row is read as it was written, up to the true width; there the decoder loses its
/// place, at once or a few blocks later. With settings of another encoder that happens after a few
/// blocks. On recordings of 16 cameras and 27 clips of x264 the break was never before the edge and at
/// most five blocks behind it. Empty: these settings do not fit at any width. `None`: the decoder does not say.
fn widths(p: &Picture, key: &[u8], cancel: &AtomicBool) -> Option<Vec<u32>> {
    // As tall as the largest picture: a recording with one slice per row starts its last slice far
    // into the picture, and in a lower one that slice would lie outside and say nothing.
    let wide = p.resized((8192, 4320), 16)?;
    match ffmpeg::first_break(wide.stream(key), DECODE_LIMIT, cancel) {
        ffmpeg::Break::At(x, 0) => {
            let from = x.saturating_sub(PAST_THE_EDGE).max(SMALLEST);
            Some((from..=x).rev().map(|n| n * 16).collect())
        }
        ffmpeg::Break::Unreadable => Some(Vec::new()),
        ffmpeg::Break::At(..) | ffmpeg::Break::Nowhere => None,
    }
}

/// The narrowest picture looked for, in blocks of 16 points.
const SMALLEST: u32 = 8;

/// The coded height of an H.264 keyframe at width `w`: decoded into a picture far too tall,
/// it leaves whole rows of blocks missing and gives no other error. `None` at a wrong width.
fn avc_height(p: &Picture, w: u32, key: &[u8], cancel: &AtomicBool) -> Option<u32> {
    let tall = (w * 9 / 4 + 64).next_multiple_of(32);
    let c = p.resized((w, tall), 16)?.check(key, cancel)?;
    let row = w / 16;
    (c.errors == 0 && c.missing_blocks > 0 && c.missing_blocks % row == 0)
        .then(|| tall.saturating_sub(c.missing_blocks / row * 16))
        .filter(|&h| h >= 64)
}

/// Tests the items a few at a time, in order. `test` gives an error count for an item that
/// passes. The first item without errors ends the search; otherwise the one with the fewest wins.
/// `None` when no item passes.
fn fewest<T: Sync, R: Send>(
    items: &[T],
    cancel: &AtomicBool,
    report: &mut dyn FnMut(usize, usize),
    test: impl Fn(&T) -> Option<(u32, R)> + Sync,
) -> Option<(usize, R)> {
    // The first of equals.
    let best = (passing(items, cancel, true, report, test).into_iter())
        .min_by_key(|(i, errors, _)| (*errors, *i));
    best.map(|(i, _, r)| (i, r))
}

/// Tests the items a few at a time, in order: the place, the error count and the result of each one that
/// passes. `first`: stops after an item without errors. `report` hears how many are done after each
/// batch.
fn passing<T: Sync, R: Send>(
    items: &[T],
    cancel: &AtomicBool,
    first: bool,
    report: &mut dyn FnMut(usize, usize),
    test: impl Fn(&T) -> Option<(u32, R)> + Sync,
) -> Vec<(usize, u32, R)> {
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6));
    let mut out: Vec<(usize, u32, R)> = Vec::new();
    for (at, batch) in items.chunks(workers).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let test = &test;
        let results: Vec<Option<(u32, R)>> = std::thread::scope(|s| {
            let jobs: Vec<_> = batch.iter().map(|x| s.spawn(move || test(x))).collect();
            jobs.into_iter().map(|j| j.join().unwrap_or(None)).collect()
        });
        for (i, r) in results.into_iter().enumerate() {
            if let Some((errors, r)) = r {
                out.push((at * workers + i, errors, r));
            }
        }
        report((at * workers + batch.len()).min(items.len()), items.len());
        if first && out.iter().any(|x| x.1 == 0) {
            break;
        }
    }
    out
}

/// A piece of a recording as a raw stream, over at least one more keyframe.
#[derive(Clone, Debug, Default)]
pub struct Run {
    pub stream: Vec<u8>,
    /// Which frames after the first are keyframes, by their number in the stream.
    pub keys: Vec<usize>,
}

/// One kind of picture that some of the compared settings give.
struct Look {
    /// The settings that give it, by their number.
    of: Vec<usize>,
    raw: Vec<u8>,
    /// For the brightness and the two colour planes: how much the picture changes at the keyframes,
    /// against its contrast. `None` when it cannot be measured.
    jumps: Option<[f64; 3]>,
}

/// The settings that [`tell_apart`] prefers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// The settings that may be right, by their number: all of them give the same picture, or the
    /// pictures cannot be told apart. In groups of equal pictures, the best first.
    pub left: Vec<Vec<usize>>,
    /// How each of the settings says to show its pictures.
    pub shown: Vec<ffmpeg::Shown>,
}

/// This many times more change at the keyframes shows wrong settings. On 31 recordings of 5 makers no
/// wrong table was below the right one by more than 2 %.
const CLEAR: f64 = 1.2;
/// Fewer frames than this between two keyframes hold no error that could grow.
const SHORT_GROUP: usize = 4;

/// Compares the pictures that several settings give for the same frames; all of them decode without an
/// error.
///
/// Between two keyframes each picture builds on the last one, so with wrong settings the error grows,
/// and the next keyframe starts afresh. With the right ones both the last picture and the keyframe are
/// what the camera saw, and the picture goes on without a jump.
///
/// `None` when nothing can be compared (ffmpeg cannot do it).
pub fn tell_apart(cands: &[&Picture], run: &Run, cancel: &AtomicBool) -> Option<Verdict> {
    let mut size = (0, 0);
    let mut looks: Vec<Look> = Vec::new();
    let mut shown = vec![ffmpeg::Shown::default(); cands.len()];
    // Equal settings give equal pictures.
    let mut kinds: Vec<Vec<usize>> = Vec::new();
    for (i, p) in cands.iter().enumerate() {
        match kinds.iter_mut().find(|k| cands[k[0]].same_settings(p)) {
            Some(k) => k.push(i),
            None => kinds.push(vec![i]),
        }
    }
    let small = passing(&kinds, cancel, false, &mut |_, _| {}, |k| {
        let p = cands[k[0]];
        let stream = p.stream(&run.stream);
        ffmpeg::small_pictures(p.hevc, stream, p.size(), DECODE_LIMIT, cancel).map(|r| (0, r))
    });
    if small.len() < kinds.len() {
        return None;
    }
    for (k, _, small) in small {
        size = small.size;
        let raw = small.raw;
        for &i in &kinds[k] {
            shown[i] = small.shown.clone();
        }
        match looks.iter_mut().find(|l| l.raw == raw) {
            Some(l) => l.of.extend(&kinds[k]),
            None => looks.push(Look {
                of: kinds[k].clone(),
                jumps: jumps(&raw, size, &run.keys),
                raw,
            }),
        }
    }
    if std::env::var_os("FOOTAGEFIX_SETTINGS_DEBUG").is_some() {
        for l in &looks {
            eprintln!("picture: settings {:?} change by {:?}", l.of, l.jumps);
        }
    }
    let mut order: Vec<usize> = (0..looks.len()).collect();
    // The least change first; the sort is stable, so equals keep their order.
    let less = |a: usize, b: usize| times_more(&looks[b], &looks[a], size);
    if looks.iter().all(|l| l.jumps.is_some()) {
        order.sort_by(|&a, &b| {
            let of = |i: usize| looks[i].jumps.map_or(0.0, |j| j[0]);
            of(a).total_cmp(&of(b))
        });
        // Settings with the same brightness differ in a colour.
        let mut best = 0;
        for k in 1..order.len() {
            if less(order[best], order[k]) < 1.0 {
                best = k;
            }
        }
        let first = order.remove(best);
        order.insert(0, first);
        order.retain(|&i| i == first || less(first, i) < CLEAR);
    }
    Some(Verdict {
        left: order.into_iter().map(|i| looks[i].of.clone()).collect(),
        shown,
    })
}

/// How many times more the pictures of `a` change at the keyframes than those of `b`, in the planes
/// that differ. 1 when it cannot be said.
fn times_more(a: &Look, b: &Look, size: (usize, usize)) -> f64 {
    let (Some(x), Some(y)) = (a.jumps, b.jumps) else {
        return 1.0;
    };
    let brightness = |l: &Look| -> Vec<u8> {
        let (one, all) = (size.0 * size.1, size.0 * size.1 * 3 / 2);
        (l.raw.chunks_exact(all))
            .flat_map(|p| p[..one].iter().copied())
            .collect()
    };
    let (x, y) = if brightness(a) != brightness(b) {
        (x[0], y[0])
    } else {
        (x[1] + x[2], y[1] + y[2])
    };
    // A picture that does not change at all is no proof.
    (x + 1e-3) / (y + 1e-3)
}

/// The change at the keyframes against the contrast, for each plane; the mean over the keyframes.
fn jumps(raw: &[u8], size: (usize, usize), keys: &[usize]) -> Option<[f64; 3]> {
    let one = size.0 * size.1;
    // A picture of one point has no colour plane.
    if size.0 < 2 || size.1 < 2 {
        return None;
    }
    let planes = [0..one, one..one + one / 4, one + one / 4..one + one / 2];
    let pictures: Vec<&[u8]> = raw.chunks_exact(one * 3 / 2).collect();
    let mut sum = [0.0; 3];
    let mut n = 0;
    let mut last = 0;
    for &k in keys {
        let long = k - last >= SHORT_GROUP;
        last = k;
        if !long || k + 1 >= pictures.len() {
            continue;
        }
        n += 1;
        for (plane, total) in planes.iter().zip(&mut sum) {
            // Pictures come in display order, so the keyframe can be a few places off.
            let from = k.saturating_sub(3);
            let to = (k + 3).min(pictures.len() - 1);
            let jump = (from..to)
                .map(|i| change(&pictures[i][plane.clone()], &pictures[i + 1][plane.clone()]))
                .fold(0.0, f64::max);
            *total += jump / (contrast(&pictures[k][plane.clone()]) + 1.0);
        }
    }
    (n > 0).then(|| sum.map(|s| s / n as f64))
}

/// Mean difference of two planes.
fn change(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u64).sum();
    sum as f64 / a.len().max(1) as f64
}

/// Standard deviation of a plane.
fn contrast(a: &[u8]) -> f64 {
    let n = a.len().max(1) as f64;
    let mean = a.iter().map(|&x| x as f64).sum::<f64>() / n;
    (a.iter().map(|&x| (x as f64 - mean).powi(2)).sum::<f64>() / n).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stated size of one point, or none, measures nothing and does not stop the program.
    #[test]
    fn a_picture_without_size_has_no_jump() {
        assert_eq!(jumps(&[0; 64], (1, 8), &[4]), None);
        assert_eq!(jumps(&[], (0, 0), &[4]), None);
        let cancel = AtomicBool::new(false);
        let small = |size| ffmpeg::small_pictures(false, vec![0; 16], size, DECODE_LIMIT, &cancel);
        assert!(small((0, 1080)).is_none());
        assert!(small((1, 65535)).is_none());
    }

    /// 1920x1080 High profile SPS with VUI timing (x264 defaults).
    const AVC: [u8; 27] = [
        0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0xc0, 0x44, 0x00, 0x00,
        0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xf0, 0x3c, 0x60, 0xc6, 0x58,
    ];

    #[test]
    fn an_sps_written_at_its_own_size_is_unchanged() {
        let s = Sps::read(&AVC, false).unwrap();
        assert_eq!(s.coded, (1920, 1088));
        assert_eq!(s.write((1920, 1080), 16).unwrap(), AVC);
    }

    /// Settings that lack one of the camera's sets of picture settings still read the other frames.
    #[test]
    fn frames_with_unknown_picture_settings_are_left_out() {
        // First block 0, P slice, picture settings 0, 1 and 4: 1 011 1.., 1 011 010, 1 011 00101.
        let p = Picture {
            entry: Vec::new(),
            hevc: false,
            length_size: 4,
            vps: Vec::new(),
            sps: vec![AVC.to_vec()],
            pps: vec![vec![0x68, 0b1110_1110], vec![0x68, 0b0101_1011]],
        };
        let nal = |b: &[u8]| [&[0, 0, 0, 1], b].concat();
        let a = nal(&[0x65, 0b1011_1000, 0x80]);
        let b = nal(&[0x41, 0b1011_0100, 0x80]);
        let c = nal(&[0x01, 0b1011_0010, 0b1000_0000, 0x80]);
        let delimiter = nal(&[0x09, 0x30]);
        let all = [&a[..], &delimiter, &b, &delimiter, &c].concat();
        let (left, gone) = p.readable(&all);
        assert_eq!(gone, 1);
        assert_eq!(left, all[..all.len() - c.len()]);
    }

    #[test]
    fn a_resized_sps_keeps_everything_else() {
        let s = Sps::read(&AVC, false).unwrap();
        for size in [(3840, 2160), (1280, 720), (512, 960), (2720, 1530)] {
            let nal = s.write(size, 16).unwrap();
            let p = crate::codec::avc::parse_sps(&unescape(&nal[1..])).unwrap();
            assert_eq!(p.display, size);
            assert!((p.fps.unwrap() - 30.0).abs() < 0.5);
            let back = Sps::read(&nal, false).unwrap();
            assert_eq!(back.family(), s.family());
        }
    }

    #[test]
    fn settings_with_fewer_references_are_told_from_other_settings() {
        // `max_num_ref_frames` of AVC is 4: 00101. The same with 5 (00110), and with other PPS.
        let s = Sps::read(&AVC, false).unwrap();
        let (from, to, n) = s.references.unwrap();
        assert_eq!((to - from, n), (5, 4));
        let mut more = s.clone();
        more.before[from..to].copy_from_slice(&[false, false, true, true, false]);
        let of = |sps: Vec<u8>, pps: u8| Picture {
            entry: Vec::new(),
            hevc: false,
            length_size: 4,
            vps: Vec::new(),
            sps: vec![sps],
            pps: vec![vec![0x68, pps]],
        };
        let few = of(AVC.to_vec(), 0xee);
        let more = |pps| of(more.write((1920, 1080), 16).unwrap(), pps);
        assert!(few.too_few_references(&more(0xee)));
        assert!(!more(0xee).too_few_references(&few));
        assert!(!few.too_few_references(&few));
        assert!(!few.too_few_references(&more(0xef)));
    }
}
