//! Checks the media data that a complete index points to.
//!
//! A file can have a perfect index (`moov`) and still be broken: a card error or a failed copy
//! can zero or overwrite a block in the middle of the media data. The index then points at
//! bytes that are no longer frames. Players show a frozen or smeared picture there, or stop.
//!
//! [`check`] reads a little of every sample the index lists and asks whether it still looks
//! like what the index says it is:
//!
//! - **H.264/HEVC video**: the sample splits into length-prefixed NAL units that end exactly at
//!   the sample's end, each with a legal header. Inside a NAL unit, three zero bytes in a row
//!   are illegal (emulation prevention), so a probe that reads 32 zero bytes there is damage.
//! - **ProRes**: the frame header (`size`, `icpf`) is intact, and probes inside find no long
//!   zero run.
//! - **H.264/HEVC without their configuration box**: probes inside find no long zero run (a
//!   zero run is illegal in these codecs whatever the framing).
//! - **AV1**: the sample splits into units (OBUs) with legal headers that end exactly at its end.
//! - **Other video** (VP9, DNxHD/DNxHR, DV, CineForm, raw formats, ...) is not checked
//!   here: some of these codecs pad every frame with zeros, so a zero run proves nothing. The
//!   first-frame decode and the player probes judge them.
//! - **AAC**: neither the first 16 bytes nor the last 8 bytes are all zero (every AAC frame
//!   ends with a non-zero `ID_END` byte).
//! - PCM and metadata are not checked: zeros there are silence or padding, and play.
//!
//! Up to 2 GiB of samples it probes every unit densely; beyond that at most 60 000 probes,
//! at least 256 KiB apart, so it stays fast on large files. It stops after [`TIME_BUDGET`].

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::codec::VideoCodec;
use crate::fourcc::FourCC;
use crate::mp4::atom::Atom;
use crate::mp4::remux::TrackTables;
use crate::read_at::ReadAt;

/// A run of zeros at least this long inside compressed data is damage.
const ZERO_PROBE: usize = 32;
/// Smallest distance between zero probes inside one sample.
const MIN_STRIDE: u64 = 64 << 10;
/// Zero probes for a large file, at most (the stride grows with the file).
const MAX_PROBES: u64 = 60_000;
/// Sample bytes up to which every unit is probed densely.
const DENSE_LIMIT: u64 = 2 << 30;
/// Smallest probe distance in a larger file.
const LARGE_STRIDE: u64 = 256 << 10;
/// NAL units shorter than this are probed every [`SMALL_STRIDE`] bytes.
const SMALL_UNIT: u64 = 256 << 10;
const SMALL_STRIDE: u64 = 4 << 10;
/// Bytes left out of the zero probes at each end of a NAL unit or frame (padding lives there).
const EDGE: u64 = 64;
/// Most NAL units walked in one sample.
const MAX_UNITS: usize = 512;
/// Damaged spans listed in the report, at most.
const MAX_SPANS: usize = 32;
/// Readers that check samples at once, and samples each takes at a time.
const READERS: usize = 8;
const PER_TASK: usize = 64;
/// The check stops after this long.
pub const TIME_BUDGET: Duration = Duration::from_secs(30);

/// What the data check found.
#[derive(Clone, Debug, Default, Serialize)]
pub struct DataCheck {
    /// Samples whose data was checked.
    pub samples_checked: u64,
    /// Every listed sample of the checked tracks was checked (not stopped by the time budget).
    pub complete: bool,
    /// Samples whose data is damaged.
    pub damaged_samples: u64,
    /// Runs of damaged samples, per track, in plain words for the report.
    pub spans: Vec<DamagedSpan>,
    /// Per track id: the 0-based numbers of the damaged samples.
    #[serde(skip)]
    pub damaged: Vec<(u32, Vec<u32>)>,
}

impl DataCheck {
    /// True when damage was found.
    pub fn is_damaged(&self) -> bool {
        self.damaged_samples > 0
    }

    /// The damaged sample numbers of one track.
    pub fn damaged_of(&self, track_id: u32) -> &[u32] {
        self.damaged
            .iter()
            .find(|(t, _)| *t == track_id)
            .map_or(&[], |(_, v)| v.as_slice())
    }

    /// Seconds of the video track covered by damaged samples (decode time), when known.
    pub fn video_seconds(&self) -> f64 {
        self.spans
            .iter()
            .filter(|s| s.handler.0 == *b"vide")
            .map(|s| s.end_seconds - s.start_seconds)
            .sum()
    }
}

/// A run of consecutive damaged samples in one track.
#[derive(Clone, Debug, Serialize)]
pub struct DamagedSpan {
    pub track_id: u32,
    pub handler: FourCC,
    /// First and last damaged sample (0-based).
    pub first: u32,
    pub last: u32,
    /// Decode time of the first sample and the end of the last one.
    pub start_seconds: f64,
    pub end_seconds: f64,
    /// File bytes the damaged samples cover.
    pub start_offset: u64,
    pub end_offset: u64,
    /// What was wrong with the first damaged sample.
    pub reason: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Nal {
        hevc: bool,
        length_size: u8,
    },
    ProRes,
    /// `strict`: a unit that does not fit is damage. Else only when zeros stand there: an index with a
    /// wrong size costs less when the picture stays, as most decoders get over it.
    Av1 {
        strict: bool,
    },
    /// H.264 or HEVC whose NAL length size is unknown: probe for zero runs only.
    NalUnframed,
    Aac,
}

/// Where other data at the start of the file ends, as far as damaged samples show it. Now and then a
/// sample of other data passes for a whole one, so a few may lie between damaged ones.
fn overwritten<R: ReadAt + ?Sized>(
    c: &DataCheck,
    src: &R,
    moov: &Atom,
    tracks: &[TrackTables],
) -> u64 {
    const BETWEEN: usize = 8;
    let mut all: Vec<(u64, u64, bool, Option<Kind>)> = Vec::new();
    for t in tracks.iter().filter(|t| checked(t.codec)) {
        let kind = kind_of(t.codec, &moov.children()[t.moov_index])
            .filter(|k| matches!(k, Kind::Av1 { .. }));
        let bad = c.damaged.iter().find(|d| d.0 == t.track_id);
        let mut bad = bad.map_or(&[][..], |d| &d.1).iter().peekable();
        all.extend((0..t.len()).map(|i| {
            let is_bad = bad.next_if(|&&b| b as usize == i).is_some();
            (t.offsets[i], t.sizes[i] as u64, is_bad, kind)
        }));
    }
    all.sort_unstable_by_key(|s| s.0);
    let mut cache = Cache::new(src);
    let (mut end, mut good) = (0, 0);
    for (at, size, bad, kind) in all {
        let inside = at.saturating_add(size) <= src.size() && size > 0;
        let bad = bad
            || kind.is_some_and(|k| {
                inside && check_sample(&mut cache, k, at, size as u32, LARGE_STRIDE).is_some()
            });
        if bad {
            (end, good) = (at + size, 0);
        } else if good == BETWEEN {
            break;
        } else {
            good += 1;
        }
    }
    end
}

/// Whether a sample of this codec shows that other data was written over it. AAC does not: only zeros are
/// found there.
fn checked(codec: FourCC) -> bool {
    matches!(&codec.0, b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"av01")
        || codec.0.starts_with(b"ap")
}

fn kind_of(fourcc: FourCC, trak: &Atom) -> Option<Kind> {
    let codec = &fourcc.0;
    match codec {
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" => {
            let hevc = matches!(codec, b"hvc1" | b"hev1");
            // Without avcC/hvcC the length size is unknown: probe for zeros only.
            let ls = crate::diagnose::probe::sample_entry(trak)
                .and_then(|e| crate::diagnose::probe::video_from_entry(fourcc, &e))
                .and_then(|v| v.nal_length_size)
                .filter(|l| matches!(l, 1 | 2 | 4));
            Some(match ls {
                Some(length_size) => Kind::Nal { hevc, length_size },
                None => Kind::NalUnframed,
            })
        }
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => Some(Kind::ProRes),
        b"av01" => Some(Kind::Av1 { strict: true }),
        b"mp4a" => Some(Kind::Aac),
        _ => None,
    }
}

/// A small read cache: samples and NAL headers are read in increasing offsets.
struct Cache<'a, R: ?Sized> {
    src: &'a R,
    at: u64,
    buf: Vec<u8>,
}

const BLOCK: usize = 16 << 10;

impl<'a, R: ReadAt + ?Sized> Cache<'a, R> {
    fn new(src: &'a R) -> Self {
        Cache {
            src,
            at: 0,
            buf: Vec::new(),
        }
    }

    /// `len` bytes at `pos` (at most [`BLOCK`]); `None` on a read error.
    fn get(&mut self, pos: u64, len: usize) -> Option<&[u8]> {
        let end = pos.checked_add(len as u64)?;
        if pos < self.at || end > self.at + self.buf.len() as u64 {
            let want = BLOCK.max(len) as u64;
            let n = want.min(self.src.size().saturating_sub(pos));
            if n < len as u64 {
                return None;
            }
            self.buf.resize(n as usize, 0);
            self.src.read_exact_at(&mut self.buf, pos).ok()?;
            self.at = pos;
        }
        let s = (pos - self.at) as usize;
        Some(&self.buf[s..s + len])
    }

    /// A probe: from the cache when it holds the bytes, else one small read that leaves the
    /// cache alone (probes far apart must not pull whole blocks).
    fn probe(&mut self, pos: u64, out: &mut [u8; ZERO_PROBE]) -> bool {
        if pos >= self.at && pos + ZERO_PROBE as u64 <= self.at + self.buf.len() as u64 {
            let s = (pos - self.at) as usize;
            out.copy_from_slice(&self.buf[s..s + ZERO_PROBE]);
            return true;
        }
        self.src.read_exact_at(out, pos).is_ok()
    }
}

fn be(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, &x| (a << 8) | x as u64)
}

/// Zero probes over `[start, end)`, `stride` apart. `Some(offset)` of the first all-zero probe.
fn zero_probe<R: ReadAt + ?Sized>(
    c: &mut Cache<R>,
    start: u64,
    end: u64,
    stride: u64,
) -> Option<u64> {
    if end < start + ZERO_PROBE as u64 {
        return None;
    }
    let last = end - ZERO_PROBE as u64;
    let mut p = start;
    let mut b = [0u8; ZERO_PROBE];
    loop {
        if c.probe(p, &mut b) && b.iter().all(|&x| x == 0) {
            return Some(p);
        }
        if p == last {
            return None;
        }
        // The last probe sits at the end, so a zeroed tail is seen too.
        p = (p + stride).min(last);
    }
}

/// True when `rest` is one H.264 unit that says the sequence (type 10) or the stream (type 11) ends:
/// a header without any data, the only units of one byte (§7.3.2.5, §7.3.2.6). Streams and
/// downloads made of pieces have one behind the last picture of each piece.
fn ends_sequence(rest: &[u8], length_size: usize) -> bool {
    rest.len() == length_size + 1
        && be(&rest[..length_size]) == 1
        && matches!(rest[length_size], 10 | 11)
}

/// Checks one sample. `Some(reason)` when it is damaged.
fn check_sample<R: ReadAt + ?Sized>(
    c: &mut Cache<R>,
    kind: Kind,
    offset: u64,
    size: u32,
    stride: u64,
) -> Option<String> {
    let end = offset + size as u64;
    match kind {
        Kind::Nal { hevc, length_size } => {
            let ls = length_size as u64;
            if size as u64 <= ls + 1 {
                return Some(format!(
                    "a {size}-byte frame is too small to hold a picture"
                ));
            }
            let mut pos = offset;
            let mut units = 0;
            while pos < end && units < MAX_UNITS {
                if end - pos < ls + 2 {
                    // Padding after the last unit; it must be zeros.
                    let rest = c.get(pos, (end - pos) as usize)?;
                    if rest.iter().any(|&b| b != 0) && (hevc || !ends_sequence(rest, ls as usize)) {
                        return Some("the frame ends inside a NAL unit header".into());
                    }
                    break;
                }
                let h = c.get(pos, ls as usize + 2)?;
                let len = be(&h[..ls as usize]);
                let (h0, h1) = (h[ls as usize], h[ls as usize + 1]);
                if len == 0 {
                    // Zero bytes to the end are padding (a few writers pad frames).
                    let tail = (end - pos).min(64) as usize;
                    if units > 0 && end - pos <= 64 && c.get(pos, tail)?.iter().all(|&b| b == 0) {
                        break;
                    }
                    return Some(format!(
                        "zero bytes where a NAL unit should start ({} bytes into the frame)",
                        pos - offset
                    ));
                }
                let bad_header = h0 & 0x80 != 0 || (hevc && (h1 & 7 == 0 || len < 2));
                if bad_header {
                    return Some(format!(
                        "an invalid NAL unit header {} bytes into the frame",
                        pos - offset
                    ));
                }
                let nal_end = pos + ls + len;
                if nal_end > end {
                    return Some(format!(
                        "a NAL unit {} bytes into the frame runs past the end of the frame",
                        pos - offset
                    ));
                }
                // Small units are probed densely: their bytes are in the read cache anyway.
                let step = if len < SMALL_UNIT {
                    SMALL_STRIDE
                } else {
                    stride
                };
                if let Some(z) = zero_probe(c, pos + ls + EDGE, nal_end.saturating_sub(EDGE), step)
                {
                    return Some(format!(
                        "a run of zero bytes inside the frame ({} bytes in)",
                        z - offset
                    ));
                }
                pos = nal_end;
                units += 1;
            }
            if pos < end && units >= MAX_UNITS {
                if let Some(z) = zero_probe(c, pos + EDGE, end.saturating_sub(EDGE), stride) {
                    return Some(format!(
                        "a run of zero bytes inside the frame ({} bytes in)",
                        z - offset
                    ));
                }
            }
            None
        }
        Kind::ProRes => {
            if size < 8 {
                return Some("the frame is too small".into());
            }
            let h = c.get(offset, 8)?;
            if &h[4..8] != b"icpf" || be(&h[..4]) > size as u64 || be(&h[..4]) < 8 {
                return Some("the ProRes frame header is missing".into());
            }
            zero_probe(c, offset + 256, end.saturating_sub(EDGE), stride).map(|z| {
                format!(
                    "a run of zero bytes inside the frame ({} bytes in)",
                    z - offset
                )
            })
        }
        Kind::Av1 { strict } => {
            use crate::codec::av1;
            let mut pos = offset;
            let mut units = 0;
            // A unit that holds a picture or a part of one was there.
            let mut picture = false;
            while pos < end && units < MAX_UNITS {
                let n = (end - pos).min(16) as usize;
                let b = c.get(pos, n)?;
                // Zeros behind the last unit are padding.
                if picture && b.iter().all(|&b| b == 0) {
                    break;
                }
                let kind = (b[0] >> 3) & 15;
                // A unit without a length runs to the end of the sample: the last one may do that. Tiles
                // alone need a header before them.
                let last = b[0] & 0x82 == 0 && !matches!(kind, 0 | 9..=14);
                if last && (!strict || b[0] & 0x05 == 0 && (kind == 6 || kind == 4 && picture)) {
                    break;
                }
                let h = av1::obu_header(b).filter(|_| !last);
                let next = h
                    .filter(|h| !matches!(h.obu_type, 0 | 9..=14))
                    // A mark between two pictures is empty.
                    .filter(|h| h.obu_type != 2 || h.payload_len == 0)
                    .and_then(|h| pos.checked_add(h.header_len as u64 + h.payload_len))
                    .filter(|&e| e <= end);
                let Some(next) = next else {
                    if !strict && b.iter().any(|&b| b != 0) {
                        break;
                    }
                    return Some(format!(
                        "an invalid AV1 unit header {} bytes into the frame",
                        pos - offset
                    ));
                };
                picture |= matches!(kind, 3 | 4 | 6);
                pos = next;
                units += 1;
            }
            None
        }
        Kind::NalUnframed => {
            zero_probe(c, offset + EDGE, end.saturating_sub(EDGE), stride).map(|z| {
                format!(
                    "a run of zero bytes inside the frame ({} bytes in)",
                    z - offset
                )
            })
        }
        Kind::Aac => {
            let head = (size as usize).min(16);
            if head >= 8 && c.get(offset, head)?.iter().all(|&b| b == 0) {
                return Some("the audio packet is zeros".into());
            }
            if size >= 8 && c.get(end - 8, 8)?.iter().all(|&b| b == 0) {
                return Some("the audio packet ends in zeros".into());
            }
            None
        }
    }
}

/// Up to 2 GiB of samples: probes at least every 64 KiB, small units every 4 KiB. Larger
/// files: at least 256 KiB apart and at most [`MAX_PROBES`] in all, so the check stays a few
/// seconds on any size.
fn stride_for(bytes: u64) -> u64 {
    if bytes <= DENSE_LIMIT {
        MIN_STRIDE
    } else {
        (bytes / MAX_PROBES).max(LARGE_STRIDE)
    }
}

/// Checks samples `0..n`, each at the `(offset, size)` that `at` gives. Returns the damaged ones
/// in order, each with its reason, and how many were checked before `limit` ran out.
///
/// Reads are latency-bound (a cold 4.9 GB file took 29 s with one reader): the samples are
/// split into blocks checked by several readers at once.
fn check_all<R: ReadAt + Sync + ?Sized>(
    src: &R,
    kind: Kind,
    n: usize,
    stride: u64,
    started: Instant,
    limit: Option<Duration>,
    at: impl Fn(usize) -> (u64, u32) + Sync,
) -> (Vec<(u32, String)>, usize) {
    let next = AtomicUsize::new(0);
    let found: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());
    let checked = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..READERS.min(n.div_ceil(PER_TASK)) {
            scope.spawn(|| {
                let mut cache = Cache::new(src);
                loop {
                    let start = next.fetch_add(PER_TASK, Ordering::Relaxed);
                    if start >= n || limit.is_some_and(|l| started.elapsed() > l) {
                        break;
                    }
                    let end = (start + PER_TASK).min(n);
                    for i in start..end {
                        let (offset, size) = at(i);
                        if let Some(why) = check_sample(&mut cache, kind, offset, size, stride) {
                            found.lock().unwrap().push((i as u32, why));
                        }
                    }
                    checked.fetch_add(end - start, Ordering::Relaxed);
                }
            });
        }
    });
    let mut reasons = found.into_inner().unwrap();
    reasons.sort_by_key(|r| r.0);
    (reasons, checked.into_inner())
}

/// The numbers of the damaged ones among the video frames at `at` (offset, size), found
/// without an index. Checks all of them, however long it takes. `codec` is `None` for a codec without NAL units.
pub(crate) fn damaged_frames<R: ReadAt + Sync + ?Sized>(
    src: &R,
    fourcc: FourCC,
    codec: Option<&VideoCodec>,
    at: &[(u64, u32)],
) -> Vec<usize> {
    let kind = match codec {
        Some(c) => Kind::Nal {
            hevc: matches!(c, VideoCodec::Hevc(_)),
            length_size: c.length_size(),
        },
        None if fourcc.0.starts_with(b"ap") => Kind::ProRes,
        None => return Vec::new(),
    };
    let stride = stride_for(at.iter().map(|a| a.1 as u64).sum());
    check_all(src, kind, at.len(), stride, Instant::now(), None, |i| at[i])
        .0
        .into_iter()
        .map(|(i, _)| i as usize)
        .collect()
}

/// Samples [`try_some`] looks at.
const SOME: usize = 64;

/// Tries up to 64 of the `samples` (offset, size) of a track, spread over the file: how many are
/// what the track's sample entry says, and how many were tried. `None` for a codec that cannot be
/// checked. Says whether an index belongs to these bytes at all.
pub(crate) fn try_some<R: ReadAt + ?Sized>(
    src: &R,
    codec: FourCC,
    trak: &Atom,
    samples: &[(u64, u32)],
) -> Option<(usize, usize)> {
    let kind = kind_of(codec, trak)?;
    // Runs of zeros alone say only that data is damaged, not that other data is a picture.
    if matches!(kind, Kind::NalUnframed | Kind::Aac) {
        return None;
    }
    let step = samples.len().div_ceil(SOME).max(1);
    let mut c = Cache::new(src);
    let (mut good, mut tried) = (0, 0);
    for &(at, size) in samples.iter().step_by(step) {
        tried += 1;
        let inside = at.saturating_add(size as u64) <= src.size() && size > 0;
        good += (inside && check_sample(&mut c, kind, at, size, LARGE_STRIDE).is_none()) as usize;
    }
    Some((good, tried))
}

/// Adds every sample that starts in the first `lost` bytes of the file, whatever its codec: they
/// are known to be gone. When other data stands in place of zeros nobody knows how far it reaches,
/// but the head of the media box is gone, so the first picture right behind it is too. [`check_for`]
/// finds it itself in the codecs it can check.
pub(crate) fn add_lost_start<R: ReadAt + ?Sized>(
    c: &mut DataCheck,
    src: &R,
    moov: &Atom,
    tracks: &[TrackTables],
    lost: u64,
) {
    let end = if lost > 0 {
        lost
    } else {
        overwritten(c, src, moov, tracks)
    };
    for t in tracks {
        let lost = match t.offsets.first() {
            Some(&first) if lost == 0 && t.handler.0 == *b"vide" && !checked(t.codec) => {
                end.max(first + 4)
            }
            _ => end,
        };
        // The last zeros may be the first bytes of a length. `check_for` has looked at that sample.
        let gone = (0..t.len()).filter(|&i| t.offsets[i].saturating_add(3) < lost);
        let gone: Vec<u32> = gone.map(|i| i as u32).collect();
        if gone.is_empty() {
            continue;
        }
        match c.damaged.iter_mut().find(|d| d.0 == t.track_id) {
            Some((_, v)) => {
                v.extend(gone);
                v.sort_unstable();
                v.dedup();
            }
            None => c.damaged.push((t.track_id, gone)),
        }
    }
    c.damaged_samples = c.damaged.iter().map(|(_, v)| v.len() as u64).sum();
}

/// [`check_for`], for [`TIME_BUDGET`] at most.
pub fn check<R: ReadAt + Sync + ?Sized>(
    src: &R,
    moov: &Atom,
    tracks: &[TrackTables],
    limit: u64,
) -> DataCheck {
    check_for(src, moov, tracks, limit, Some(TIME_BUDGET))
}

/// Checks every sample the index lists inside the file (`limit`: the file size), for `time` at most.
pub fn check_for<R: ReadAt + Sync + ?Sized>(
    src: &R,
    moov: &Atom,
    tracks: &[TrackTables],
    limit: u64,
    time: Option<Duration>,
) -> DataCheck {
    let started = Instant::now();
    let kinds: Vec<Option<Kind>> = tracks
        .iter()
        .map(|t| match kind_of(t.codec, &moov.children()[t.moov_index]) {
            Some(Kind::Av1 { .. }) => Some(Kind::Av1 { strict: false }),
            k => k,
        })
        .collect();
    let bytes: u64 = tracks
        .iter()
        .zip(&kinds)
        .filter(|(_, k)| k.is_some())
        .map(|(t, _)| t.sizes.iter().map(|&s| s as u64).sum::<u64>())
        .sum();
    let stride = stride_for(bytes);
    let mut out = DataCheck {
        complete: true,
        ..Default::default()
    };
    for (t, kind) in tracks.iter().zip(&kinds) {
        let Some(kind) = *kind else { continue };
        let n = t.samples_within(limit);
        let (reasons, checked) = check_all(src, kind, n, stride, started, time, |i| {
            (t.offsets[i], t.sizes[i])
        });
        out.samples_checked += checked as u64;
        if !reasons.is_empty() {
            out.damaged
                .push((t.track_id, reasons.iter().map(|r| r.0).collect()));
        }
        spans_of(&mut out, t, &reasons);
        if checked < n {
            out.complete = false;
            break;
        }
    }
    out.damaged_samples = out.damaged.iter().map(|(_, v)| v.len() as u64).sum();
    out
}

/// Groups damaged samples into runs (samples at most 2 apart join a run).
fn spans_of(out: &mut DataCheck, t: &TrackTables, reasons: &[(u32, String)]) {
    let mut i = 0;
    while i < reasons.len() && out.spans.len() < MAX_SPANS {
        let first = reasons[i].0;
        let mut last = first;
        let mut j = i + 1;
        while j < reasons.len() && reasons[j].0 <= last + 3 {
            last = reasons[j].0;
            j += 1;
        }
        let ts = t.timescale.max(1) as f64;
        let start = t.duration_of(first as usize) as f64 / ts;
        let end = t.duration_of(last as usize + 1) as f64 / ts;
        out.spans.push(DamagedSpan {
            track_id: t.track_id,
            handler: t.handler,
            first,
            last,
            start_seconds: start,
            end_seconds: end,
            start_offset: t.offsets[first as usize],
            end_offset: t.offsets[last as usize] + t.sizes[last as usize] as u64,
            reason: reasons[i].1.clone(),
        });
        i = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal_frame(len: usize, fill: u8) -> Vec<u8> {
        let mut v = (len as u32 - 4).to_be_bytes().to_vec();
        v.push(0x41); // H.264 non-IDR slice, nal_ref_idc 2
        v.extend(std::iter::repeat_n(fill, len - 5));
        v
    }

    fn run(data: Vec<u8>, kind: Kind, offset: u64, size: u32) -> Option<String> {
        let src = data;
        let mut c = Cache::new(&src);
        check_sample(&mut c, kind, offset, size, MIN_STRIDE)
    }

    const AVC: Kind = Kind::Nal {
        hevc: false,
        length_size: 4,
    };

    #[test]
    fn intact_frames_pass() {
        let f = nal_frame(200_000, 0x5a);
        assert_eq!(run(f, AVC, 0, 200_000), None);
    }

    #[test]
    fn zeroed_frame_start_is_damage() {
        let mut f = nal_frame(1000, 0x5a);
        f[..100].fill(0);
        assert!(run(f, AVC, 0, 1000).is_some());
    }

    #[test]
    fn zero_run_inside_a_large_unit_is_damage() {
        let mut f = nal_frame(400_000, 0x5a);
        f[100_000..300_000].fill(0);
        let why = run(f, AVC, 0, 400_000).unwrap();
        assert!(why.contains("zero bytes inside"), "{why}");
    }

    #[test]
    fn unit_that_overruns_its_frame_is_damage() {
        let f = nal_frame(1000, 0x5a);
        assert!(run(f, AVC, 0, 900).is_some());
    }

    #[test]
    fn trailing_zero_padding_is_fine() {
        let mut f = nal_frame(1000, 0x5a);
        f.extend([0u8; 6]);
        assert_eq!(run(f, AVC, 0, 1006), None);
    }

    #[test]
    fn an_end_of_sequence_behind_the_picture_is_fine() {
        let mark = |kind: u8| [0, 0, 0, 1, kind];
        for marks in [vec![10], vec![11], vec![10, 11]] {
            let mut f = nal_frame(1000, 0x5a);
            marks.iter().for_each(|&m| f.extend(mark(m)));
            let size = f.len() as u32;
            assert_eq!(run(f, AVC, 0, size), None, "{marks:?}");
        }
        // One byte of any other unit is a cut-off header.
        let mut f = nal_frame(1000, 0x5a);
        f.extend(mark(0x41));
        assert!(run(f, AVC, 0, 1005).is_some());
    }

    #[test]
    fn other_data_is_no_av1_picture() {
        const STRICT: Kind = Kind::Av1 { strict: true };
        const LOOSE: Kind = Kind::Av1 { strict: false };
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut passed = 0;
        for _ in 0..5000 {
            let noise: Vec<u8> = (0..600)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x >> 24) as u8
                })
                .collect();
            passed += run(noise, STRICT, 0, 600).is_none() as u32;
        }
        // One in 128 looks like a picture that runs to the end.
        assert!(passed < 100, "{passed} of 5000");
        assert!(run(vec![b' '; 600], STRICT, 0, 600).is_some());
        // A mark and a picture of 500 bytes; then the picture is gone, or only padding follows.
        let mut f = vec![0x12, 0, 0x32, 0xf4, 0x03];
        f.resize(5 + 500, 0x5a);
        let size = f.len() as u32;
        for kind in [STRICT, LOOSE] {
            assert_eq!(run(f.clone(), kind, 0, size), None);
            let mut padded = f.clone();
            padded.extend([0; 40]);
            assert_eq!(run(padded, kind, 0, size + 40), None);
            let mut gone = f.clone();
            gone[2..].fill(0);
            assert!(run(gone, kind, 0, size).is_some());
        }
    }

    #[test]
    fn aac_zero_packets() {
        let mut ok = vec![0x21u8; 300];
        ok[299] = 0x38;
        assert_eq!(run(ok.clone(), Kind::Aac, 0, 300), None);
        assert!(run(vec![0u8; 300], Kind::Aac, 0, 300).is_some());
        let mut tail = ok;
        tail[280..].fill(0);
        assert!(run(tail, Kind::Aac, 0, 300).is_some());
    }

    #[test]
    fn prores_header() {
        let mut f = vec![0x11u8; 5000];
        f[..4].copy_from_slice(&5000u32.to_be_bytes());
        f[4..8].copy_from_slice(b"icpf");
        assert_eq!(run(f.clone(), Kind::ProRes, 0, 5000), None);
        f[..8].fill(0);
        assert!(run(f, Kind::ProRes, 0, 5000).is_some());
    }
}
