//! What a `.DAT` says about the recording mode, without any reference clip.
//!
//! The `repi` index, the per-frame records and the frames themselves reveal:
//!
//! - the **family** (spec section 4): which streams are indexed and how;
//! - the **frame rate**: measured from the PCM bytes per interval, or from the total AAC
//!   frames against the total video frames. Without either, the frames per video group only
//!   narrow it down (12 frames is 23.976p, 24p or 25p), and [`RateSource::GroupSize`] says so;
//! - the **body**: bytes 1–3 of every 128-byte per-frame record are a body code;
//! - the **codec** and **GOP** structure, from the NAL headers of the first frames;
//! - the **start time**, from the timecode counter and the Canon file name.
//!
//! This is enough to pick decoder settings from the built-in profile bank and to refuse a
//! reference recorded at another frame rate, when the rate was measured.

use serde::{Deserialize, Serialize};

use crate::fourcc::FourCC;
use crate::read_at::ReadAt;
use crate::repi::{DatIndex, Group, StreamShape};

/// Bytes in one per-frame record (spec section 6).
pub const RECORD_SIZE: u64 = 128;
/// Audio sample rate of every Canon body in the corpus.
pub const AUDIO_RATE: u32 = 48_000;
/// Offset of the 7-bit frame counter inside a per-frame record.
const RECORD_COUNTER: usize = 0x54;
/// Spare bytes allowed before a `repi` header. Real AAC recordings (family B′) align some
/// group headers to 4 or 8 bytes, so up to 7 bytes between groups are layout, not damage.
pub const ALIGN_SLACK: u64 = 7;
/// Audio samples in one AAC frame.
const AAC_FRAME_SAMPLES: f64 = 1024.0;
/// AAC frames needed before their count is trusted as a frame-rate measurement (about 8.5 s).
const MIN_AAC_FRAMES: u64 = 400;
/// AAC frames by which one unbroken run of intervals may be off: the encoder may hold a few
/// frames back at the start and the end.
const AAC_SLACK_PER_RUN: f64 = 4.0;
/// Shortest and longest interval (seconds) of a Canon recording. 12 frames last 0.5005 s at
/// 23.976p, 0.5 s at 24p and 0.48 s at 25p.
const INTERVAL_SECONDS: std::ops::RangeInclusive<f64> = 0.45..=0.55;

/// Frame rates Canon bodies record, as `timescale / frame_duration`.
pub const CANON_RATES: [(u32, u32); 17] = [
    (24_000, 1001),
    (24_000, 1000),
    (25_000, 1000),
    (30_000, 1001),
    (30_000, 1000),
    (50_000, 1000),
    (60_000, 1001),
    (60_000, 1000),
    (100_000, 1000),
    (120_000, 1001),
    (120_000, 1000),
    (150_000, 1000),
    (180_000, 1001),
    (180_000, 1000),
    (200_000, 1000),
    (240_000, 1001),
    (240_000, 1000),
];

/// How the frame rate in a [`DatLayout`] was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateSource {
    /// Measured: video frames per interval against the PCM samples of that interval. Exact.
    Pcm,
    /// Measured: all video frames against all AAC frames (1024 samples each at 48 kHz).
    /// Precise to [`DatLayout::frame_rate_tolerance`].
    AacCount,
    /// Not measured: the frames per group at the NTSC interval of 0.5005 s. Several rates
    /// share a group size, so this is only a placeholder until a reference clip says more.
    GroupSize,
    /// Taken from the reference clip that passed the checks.
    Reference,
}

/// Body codes from the per-frame records (spec section 6) and the names Canon writes in `modl`.
pub const BODIES: [([u8; 3], &str); 5] = [
    ([0x00, 0x00, 0x45], "Canon EOS R3"),
    ([0x00, 0x10, 0x42], "Canon EOS R5"),
    ([0x00, 0x30, 0x45], "Canon EOS R6"),
    ([0x00, 0x10, 0x48], "Canon EOS R6m2"),
    ([0x00, 0x60, 0x49], "Canon EOS R5m2"),
];

/// Name of a body code, when known.
pub fn body_name(code: [u8; 3]) -> Option<&'static str> {
    BODIES.iter().find(|(c, _)| *c == code).map(|(_, n)| *n)
}

/// Turns Canon's model string into the name on the camera: `Canon EOS R5m2` becomes
/// `Canon EOS R5 Mark II`.
pub fn friendly_body(modl: &str) -> String {
    let m = modl.trim();
    for (suffix, mark) in [("m2", " Mark II"), ("m3", " Mark III")] {
        if let Some(base) = m.strip_suffix(suffix) {
            if base.ends_with(|c: char| c.is_ascii_alphanumeric()) {
                return format!("{base}{mark}");
            }
        }
    }
    m.to_string()
}

/// A frame rate as people write it: `119.88`, `59.94`, `25`.
pub fn fps_text(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.005 {
        format!("{}", fps.round() as u32)
    } else {
        let s = format!("{fps:.2}");
        s.trim_end_matches('0').to_string()
    }
}

/// A resolution as people say it: `4K`, `8K`, `Full HD`, else `W×H`.
pub fn resolution_text(width: u32, height: u32) -> String {
    match (width, height) {
        (w, _) if w >= 7680 => "8K".into(),
        (w, _) if (5700..=6100).contains(&w) => "6K".into(),
        (w, _) if w >= 3840 => "4K".into(),
        (1920, 1080) => "Full HD".into(),
        (w, h) => format!("{w}x{h}"),
    }
}

/// The recording layouts seen on Canon bodies (spec section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Family {
    /// `CAEP`, video only (R3 with audio off).
    A,
    /// `CAEP` with 16-bit stereo LPCM stored as one big sample per interval.
    B,
    /// `CAEP` with AAC.
    BPrime,
    /// `XFVC` (R5 Mark II, C80): timecode, metadata, four mono 24-bit PCM streams or AAC.
    C,
    /// Something else.
    Unknown,
}

impl Family {
    /// The `ftyp` major brand Canon uses for this family.
    pub fn brand(self) -> FourCC {
        match self {
            Family::C => FourCC::new(b"XFVC"),
            _ => FourCC::new(b"CAEP"),
        }
    }

    /// Short description for messages.
    pub fn describe(self) -> &'static str {
        match self {
            Family::A => "CAEP, video only",
            Family::B => "CAEP with 16-bit LPCM",
            Family::BPrime => "CAEP with AAC",
            Family::C => "XF-HEVC S (XFVC) with 24-bit LPCM",
            Family::Unknown => "unknown layout",
        }
    }
}

/// A frame rate as `timescale / frame_duration`, for example 120000/1001.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FrameRate {
    pub timescale: u32,
    pub frame_duration: u32,
}

impl FrameRate {
    pub fn fps(self) -> f64 {
        self.timescale as f64 / self.frame_duration as f64
    }

    /// Nominal integer rate (30 for 29.97).
    pub fn nominal(self) -> u32 {
        self.fps().round() as u32
    }

    /// True when two rates agree within 0.1 %.
    pub fn matches(self, fps: f64) -> bool {
        (self.fps() - fps).abs() <= self.fps() * 0.001
    }

    /// Picks the usual Canon rational for a measured rate (NTSC rates use x/1001).
    pub fn from_fps(fps: f64) -> FrameRate {
        let ntsc = fps * 1.001;
        if (ntsc - ntsc.round()).abs() < (fps - fps.round()).abs() {
            FrameRate {
                timescale: ntsc.round() as u32 * 1000,
                frame_duration: 1001,
            }
        } else {
            FrameRate {
                timescale: (fps * 1000.0).round() as u32,
                frame_duration: 1000,
            }
        }
    }
}

impl std::fmt::Display for FrameRate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.3}p", self.fps())
    }
}

/// Recording start as read from the `.DAT` and its name.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StartTime {
    /// Date and time from a Canon file name such as `A_0002D054H010203_040506C0_ABC04`, as
    /// seconds since 1970 in the camera's local time.
    pub name_local: Option<i64>,
    /// Time of day from the first timecode sample, in seconds after local midnight.
    pub timecode_seconds: Option<f64>,
    /// The first timecode sample as read (frames since local midnight), kept so the time can
    /// be worked out again when the frame rate changes.
    #[serde(skip)]
    pub timecode_counter: Option<u32>,
}

/// Everything [`analyze`] found.
#[derive(Clone, Debug, Serialize)]
pub struct DatLayout {
    pub family: Family,
    /// Frames in a full video group (one interval of about half a second).
    pub frames_per_group: u32,
    pub frame_rate: Option<FrameRate>,
    /// How `frame_rate` was found. Only a measured rate may turn a reference clip away.
    pub frame_rate_source: RateSource,
    /// Relative precision of `frame_rate` (0.001 = 0.1 %).
    pub frame_rate_tolerance: f64,
    #[serde(serialize_with = "ser_code")]
    pub body_code: Option<[u8; 3]>,
    pub body: Option<&'static str>,
    /// `hvc1` or `avc1`, from the first frame's NAL header.
    pub codec: Option<FourCC>,
    /// True when the first groups hold non-key frames.
    pub long_gop: Option<bool>,
    /// True when each video group is followed by n × 128-byte records.
    pub has_records: bool,
    /// PCM streams per interval and bytes per audio frame (3 = 24-bit mono, 4 = 16-bit stereo).
    pub pcm_streams: u32,
    pub pcm_frame_bytes: u32,
    pub shapes: Vec<StreamShape>,
    pub start: StartTime,
}

fn ser_code<S: serde::Serializer>(c: &Option<[u8; 3]>, s: S) -> Result<S::Ok, S::Error> {
    match c {
        Some(c) => s.serialize_str(&hex(c)),
        None => s.serialize_none(),
    }
}

/// Lower-case hex.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl DatLayout {
    pub fn shape(&self, kind: &[u8; 4]) -> Option<&StreamShape> {
        self.shapes.iter().find(|s| s.kind.0 == *kind)
    }

    /// The camera as people know it (`Canon EOS R5 Mark II`), when the body code is known.
    pub fn camera(&self) -> Option<String> {
        self.body.map(friendly_body)
    }

    /// The `ftyp` brand this recording would have had (`XFVC` or `CAEP`), when known.
    pub fn brand(&self) -> Option<FourCC> {
        (self.family != Family::Unknown).then(|| self.family.brand())
    }

    /// True when the frame rate was measured or came from a reference clip, not guessed.
    pub fn rate_known(&self) -> bool {
        self.frame_rate.is_some() && self.frame_rate_source != RateSource::GroupSize
    }

    /// The Canon rates whose interval fits the group size (12 frames: 23.976, 24 and 25).
    pub fn group_size_rates(&self) -> Vec<FrameRate> {
        if self.frames_per_group == 0 {
            return Vec::new();
        }
        CANON_RATES
            .iter()
            .map(|&(timescale, frame_duration)| FrameRate {
                timescale,
                frame_duration,
            })
            .filter(|r| INTERVAL_SECONDS.contains(&(self.frames_per_group as f64 / r.fps())))
            .collect()
    }

    /// True when a clip recorded at `fps` can share this recording's frame rate. A measured
    /// rate must agree within its precision. A rate guessed from the group size only rules
    /// out clips whose interval could not hold that many frames; the caller then compares
    /// the group sizes themselves.
    pub fn rate_fits(&self, fps: f64) -> bool {
        let Some(rate) = self.frame_rate else {
            return true;
        };
        if self.frame_rate_source == RateSource::GroupSize {
            return self.frames_per_group == 0
                || INTERVAL_SECONDS.contains(&(self.frames_per_group as f64 / fps));
        }
        (rate.fps() - fps).abs() <= rate.fps() * self.frame_rate_tolerance.max(0.001)
    }

    /// This layout at the exact rate of the reference clip that passed the checks. The time of
    /// day from the timecode is worked out again at that rate.
    pub fn with_rate(&self, rate: FrameRate) -> DatLayout {
        let mut out = self.clone();
        out.frame_rate = Some(rate);
        out.frame_rate_source = RateSource::Reference;
        out.frame_rate_tolerance = 0.001;
        if let Some(c) = out.start.timecode_counter {
            out.start.timecode_seconds = Some(c as f64 / rate.fps());
        }
        out
    }

    /// The frame rate as people write it: `25p`, or `23.98p, 24p or 25p (estimated)` when only
    /// the group size is known.
    pub fn rate_text(&self) -> Option<String> {
        let rate = self.frame_rate?;
        if self.frame_rate_source == RateSource::GroupSize {
            let all: Vec<String> = self
                .group_size_rates()
                .iter()
                .map(|r| format!("{}p", fps_text(r.fps())))
                .collect();
            if all.len() > 1 {
                let (last, rest) = all.split_last().expect("two or more");
                return Some(format!("{} or {last} (estimated)", rest.join(", ")));
            }
        }
        let estimated = if self.rate_known() {
            ""
        } else {
            " (estimated)"
        };
        Some(format!("{}p{estimated}", fps_text(rate.fps())))
    }

    /// How the frame rate was found, for technical messages.
    pub fn rate_origin(&self) -> String {
        match self.frame_rate_source {
            RateSource::Pcm => "measured against its PCM audio".into(),
            RateSource::AacCount => format!(
                "measured from its AAC sound frames, to within {:.2} %",
                self.frame_rate_tolerance.max(0.001) * 100.0
            ),
            RateSource::GroupSize => format!(
                "not measured: {} frames per index group fit several rates",
                self.frames_per_group
            ),
            RateSource::Reference => "taken from the reference clip".into(),
        }
    }

    /// Plain summary such as `Canon EOS R5 Mark II, HEVC video at 119.88p`.
    pub fn describe_plain(&self) -> String {
        let body = self.camera().unwrap_or_else(|| "Canon camera".into());
        let codec = match self.codec.map(|c| c.0) {
            Some(c) if c == *b"hvc1" => "HEVC video",
            Some(c) if c == *b"avc1" => "H.264 video",
            _ => "video",
        };
        match self.rate_text() {
            Some(r) => format!("{body}, {codec} at {r}"),
            None => format!("{body}, {codec}"),
        }
    }

    /// One-line summary such as `Canon EOS R5m2, HEVC 119.880p Long GOP, XFVC with 24-bit LPCM`.
    pub fn describe(&self) -> String {
        let body = self.body.unwrap_or("unknown Canon body");
        let codec = match self.codec.map(|c| c.0) {
            Some(c) if c == *b"hvc1" => "HEVC",
            Some(c) if c == *b"avc1" => "H.264",
            _ => "unknown codec",
        };
        let rate = match (self.frame_rate, self.frame_rate_source) {
            (None, _) => "unknown frame rate".to_string(),
            (Some(_), RateSource::GroupSize) => self.rate_text().unwrap_or_default(),
            (Some(r), _) => r.to_string(),
        };
        let gop = match self.long_gop {
            Some(true) => " Long GOP",
            Some(false) => " All-Intra",
            None => "",
        };
        format!("{body}, {codec} {rate}{gop}, {}", self.family.describe())
    }
}

/// Reads the per-frame record block after a video group, if it is there.
pub fn records_of<R: ReadAt + ?Sized>(src: &R, g: &Group) -> Option<Vec<u8>> {
    if g.complete != g.declared {
        return None;
    }
    let at = g.declared_end();
    let len = RECORD_SIZE * g.declared as u64;
    let block = src.read_vec(at, len as usize).ok()?;
    // Every record starts with 0x04 and the same body code.
    let ok = block
        .chunks_exact(RECORD_SIZE as usize)
        .all(|r| r[0] == 0x04 && r[1..4] == block[1..4]);
    ok.then_some(block)
}

/// 7-bit frame counter of the first record after a video group (counts frames mod 128).
pub fn record_counter<R: ReadAt + ?Sized>(src: &R, g: &Group) -> Option<u32> {
    let block = records_of(src, g)?;
    Some(block[RECORD_COUNTER] as u32 & 0x7f)
}

/// First timecode counter of a `tmcd` group (a frame count since local midnight).
pub fn tmcd_counter<R: ReadAt + ?Sized>(src: &R, g: &Group) -> Option<u32> {
    if g.kind.0 != *b"tmcd" || g.fixed_size != 4 || g.complete == 0 {
        return None;
    }
    let b = src.read_vec(g.data_offset(), 4).ok()?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Guesses the codec from the first NAL header of a frame.
fn guess_codec<R: ReadAt + ?Sized>(src: &R, g: &Group) -> Option<(FourCC, bool)> {
    // Look at the first few frames: codec from the first, GOP from all of them.
    let mut codec = None;
    let mut long = false;
    for (off, size) in g.samples(g.complete.min(g.declared)).take(64) {
        if size < 6 {
            continue;
        }
        let b = src.read_vec(off, 6).ok()?;
        let nal_len = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        if nal_len == 0 || nal_len as u64 + 4 > size as u64 {
            continue;
        }
        let (h0, h1) = (b[4], b[5]);
        let hevc_type = (h0 >> 1) & 0x3f;
        let is_hevc =
            h0 & 0x81 == 0 && h1 == 1 && (hevc_type <= 21 || (32..=40).contains(&hevc_type));
        let avc_type = h0 & 0x1f;
        let is_avc = h0 & 0x80 == 0
            && (1..=12).contains(&avc_type)
            && !(matches!(avc_type, 6 | 9) && h0 & 0x60 != 0);
        let this = if is_hevc {
            FourCC::new(b"hvc1")
        } else if is_avc {
            FourCC::new(b"avc1")
        } else {
            continue;
        };
        codec.get_or_insert(this);
        // A frame whose first VCL NAL is not a random access point means Long GOP. Only the
        // first NAL is checked here; prefix SEI/AUD units make this a lower bound.
        if this.0 == *b"hvc1" && hevc_type < 16 {
            long = true;
        }
        if this.0 == *b"avc1" && avc_type == 1 {
            long = true;
        }
    }
    codec.map(|c| (c, long))
}

/// Parses `H010203_040506` (or `A241029_…`) out of a Canon file name: a letter, YYMMDD,
/// underscore, HHMMSS. Returns seconds since 1970 in local time.
pub fn time_from_name(name: &str) -> Option<i64> {
    let b = name.as_bytes();
    for i in 0..b.len().saturating_sub(14) {
        let w = &b[i..i + 14];
        if !w[0].is_ascii_uppercase() || w[7] != b'_' {
            continue;
        }
        let digits = |r: std::ops::Range<usize>| -> Option<i64> {
            w[r].iter().try_fold(0i64, |a, &c| {
                c.is_ascii_digit().then(|| a * 10 + (c - b'0') as i64)
            })
        };
        let (Some(date), Some(time)) = (digits(1..7), digits(8..14)) else {
            continue;
        };
        let (y, mo, d) = (2000 + date / 10000, date / 100 % 100, date % 100);
        let (h, mi, s) = (time / 10000, time / 100 % 100, time % 100);
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
            continue;
        }
        return Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s);
    }
    None
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Analyzes the layout of a walked `.DAT`. `name` is the file name (for the start time).
pub fn analyze<R: ReadAt + ?Sized>(src: &R, index: &DatIndex, name: &str) -> DatLayout {
    let shapes = index.shapes();
    let has = |k: &[u8; 4]| shapes.iter().any(|s| s.kind.0 == *k);
    let pcm = shapes.iter().find(|s| s.kind.0 == *b"lpcm");
    let pcm_streams = pcm.map_or(0, |p| p.streams);
    let pcm_frame_bytes = match pcm {
        Some(p) if p.fixed_size > 0 && p.fixed_size <= 8 => p.fixed_size,
        Some(_) => 4, // one big sample of 16-bit stereo frames
        None => 0,
    };
    let family = if has(b"tdmt") || (pcm_frame_bytes == 3 && pcm_streams == 4) {
        Family::C
    } else if has(b"aac ") {
        Family::BPrime
    } else if pcm.is_some() {
        Family::B
    } else if has(b"vide") && shapes.len() == 1 {
        Family::A
    } else {
        Family::Unknown
    };
    let video = shapes.iter().find(|s| s.kind.0 == *b"vide");
    let frames_per_group = video.map_or(0, |v| v.typical_samples);

    let first_video = index
        .groups
        .iter()
        .find(|g| g.kind.0 == *b"vide" && g.complete > 0);
    let full_video = index
        .groups
        .iter()
        .find(|g| g.kind.0 == *b"vide" && g.complete == g.declared);
    let records = full_video.and_then(|g| records_of(src, g));

    // Frame rate: frames per group against the PCM audio of one interval; else all video
    // frames against all AAC frames; else a guess from the group size at 0.5005 s.
    let measured = match pcm {
        Some(p) => {
            pcm_rate(frames_per_group, p, pcm_frame_bytes).map(|r| (r, RateSource::Pcm, 0.001))
        }
        None if has(b"aac ") => aac_rate(index, frames_per_group, records.is_some())
            .map(|(r, tol)| (r, RateSource::AacCount, tol)),
        None => None,
    };
    let (frame_rate, frame_rate_source, frame_rate_tolerance) = match measured {
        Some((r, s, t)) => (Some(r), s, t),
        None if frames_per_group > 0 => (
            Some(FrameRate::from_fps(frames_per_group as f64 / 0.5005)),
            RateSource::GroupSize,
            0.001,
        ),
        None => (None, RateSource::GroupSize, 0.001),
    };
    let body_code = records.as_ref().map(|r| [r[1], r[2], r[3]]);
    let (codec, long_gop) = match first_video.and_then(|g| guess_codec(src, g)) {
        Some((c, l)) => (Some(c), Some(l)),
        None => (None, None),
    };

    let timecode_counter = index.groups.iter().find_map(|g| tmcd_counter(src, g));
    let timecode_seconds = timecode_counter
        .zip(frame_rate)
        .map(|(c, r)| c as f64 / r.fps());
    DatLayout {
        family,
        frames_per_group,
        frame_rate,
        frame_rate_source,
        frame_rate_tolerance,
        body_code,
        body: body_code.and_then(body_name),
        codec,
        long_gop,
        has_records: records.is_some(),
        pcm_streams,
        pcm_frame_bytes,
        shapes,
        start: StartTime {
            name_local: time_from_name(name),
            timecode_seconds,
            timecode_counter,
        },
    }
}

/// The Canon rate within `tolerance` (relative) of `fps`, the nearest one first.
pub fn nearest_canon_rate(fps: f64, tolerance: f64) -> Option<FrameRate> {
    CANON_RATES
        .iter()
        .map(|&(timescale, frame_duration)| FrameRate {
            timescale,
            frame_duration,
        })
        .filter(|r| (r.fps() - fps).abs() <= r.fps() * tolerance)
        .min_by(|a, b| (a.fps() - fps).abs().total_cmp(&(b.fps() - fps).abs()))
}

/// Measures the frame rate from the PCM sound of one interval: the frames per group against
/// the time its PCM samples cover. A result that is no Canon rate within 0.2 % means the PCM
/// layout was misread (for example 24-bit taken for 16-bit), so it counts as not measured.
pub fn pcm_rate(
    frames_per_group: u32,
    pcm: &StreamShape,
    pcm_frame_bytes: u32,
) -> Option<FrameRate> {
    if frames_per_group == 0 || pcm.typical_samples == 0 || pcm_frame_bytes == 0 {
        return None;
    }
    let bytes = pcm.typical_samples as f64 * pcm.fixed_size.max(1) as f64;
    let span = bytes / pcm_frame_bytes as f64 / AUDIO_RATE as f64;
    nearest_canon_rate(frames_per_group as f64 / span, 0.002)
}

/// Measures the frame rate from the AAC sound: all video frames against all AAC frames
/// (1024 samples each at 48 kHz) over the intervals where both are whole. Returns the nearest
/// Canon rate and the relative precision, or `None` when there is too little sound to tell
/// 25p from 23.976p or the count fits no Canon rate.
///
/// Over 1,000 intervals the count is precise to about 0.02 %, enough to tell 23.976p from
/// 24p. Over 20 intervals it still tells 25p from 23.976p (4 % apart).
pub fn aac_rate(
    index: &DatIndex,
    frames_per_group: u32,
    has_records: bool,
) -> Option<(FrameRate, f64)> {
    if frames_per_group == 0 {
        return None;
    }
    let groups = &index.groups;
    let (mut video, mut aac, mut runs) = (0u64, 0u64, 0u32);
    let mut in_run = false;
    let mut pending: Option<u32> = None;
    for (gi, g) in groups.iter().enumerate() {
        // A gap, a skipped header or a cut group between two groups ends a run.
        if gi > 0 {
            let prev = &groups[gi - 1];
            let records = if prev.kind.0 == *b"vide" && has_records {
                RECORD_SIZE * prev.declared as u64
            } else {
                0
            };
            let skipped = index
                .rejected_headers
                .iter()
                .any(|&r| r > prev.header_offset && r < g.header_offset);
            let expected = prev.declared_end() + records;
            if !(expected..=expected + ALIGN_SLACK).contains(&g.header_offset)
                || skipped
                || prev.complete < prev.declared
            {
                in_run = false;
                pending = None;
            }
        }
        match &g.kind.0 {
            b"aac " => {
                if pending.is_some() {
                    in_run = false;
                }
                pending = (g.complete == g.declared).then_some(g.declared);
            }
            b"vide" => match pending.take() {
                Some(a) if g.complete == g.declared && g.declared == frames_per_group => {
                    aac += a as u64;
                    video += g.declared as u64;
                    if !in_run {
                        runs += 1;
                        in_run = true;
                    }
                }
                _ => in_run = false,
            },
            _ => {}
        }
    }
    if aac < MIN_AAC_FRAMES {
        return None;
    }
    let seconds = aac as f64 * AAC_FRAME_SAMPLES / AUDIO_RATE as f64;
    let fps = video as f64 / seconds;
    let tolerance = (AAC_SLACK_PER_RUN * (runs as f64 + 1.0) / aac as f64).max(0.001);
    nearest_canon_rate(fps, tolerance).map(|r| (r, tolerance))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canon_names() {
        let t = time_from_name("A_0002D054H010203_040506C0_ABC04.DAT").unwrap();
        // 2001-02-03 04:05:06
        assert_eq!(t, 981_173_106);
        assert_eq!(time_from_name("ABC33743.DAT"), None);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn plain_names() {
        assert_eq!(friendly_body("Canon EOS R5m2"), "Canon EOS R5 Mark II");
        assert_eq!(friendly_body("Canon EOS R6m2"), "Canon EOS R6 Mark II");
        assert_eq!(friendly_body("Canon EOS R3"), "Canon EOS R3");
        assert_eq!(fps_text(120_000.0 / 1001.0), "119.88");
        assert_eq!(fps_text(30_000.0 / 1001.0), "29.97");
        assert_eq!(fps_text(24_000.0 / 1001.0), "23.98");
        assert_eq!(fps_text(25.0), "25");
        assert_eq!(resolution_text(4096, 2160), "4K");
        assert_eq!(resolution_text(1920, 1080), "Full HD");
    }

    #[test]
    fn frame_rates() {
        let r = FrameRate::from_fps(60.0 / 0.5005);
        assert_eq!((r.timescale, r.frame_duration), (120_000, 1001));
        let r = FrameRate::from_fps(15.0 / 0.5005);
        assert_eq!((r.timescale, r.frame_duration), (30_000, 1001));
        let r = FrameRate::from_fps(25.0);
        assert_eq!((r.timescale, r.frame_duration), (25_000, 1000));
        assert!(r.matches(25.01));
        assert!(!r.matches(25.1));
    }
}
