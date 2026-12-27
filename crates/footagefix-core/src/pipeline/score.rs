//! Scoring candidates: hard gates, then points. Deterministic.
//!
//! [`measure`] reads a candidate with our own MP4 parser and, when ffmpeg is installed,
//! decodes it. [`score`] turns the measurements into points; it is pure, so tests can feed it
//! made-up numbers.
//!
//! | Points | Measure |
//! |---|---|
//! | 400 | Recovered video duration ÷ expected (≥ 98 % counts as full) |
//! | 200 | Video frames ÷ frames the index promised |
//! | 250 | No decode errors (125 when not checked) |
//! | 100 | Every audio track within one video frame of the video |
//! | 50  | Starts on a keyframe; keyframes at most 10 s apart |

use std::path::Path;

use serde::Serialize;

use crate::diagnose::Estimate;
use crate::ffmpeg::{self, DecodeCheck};
use crate::fourcc::FourCC;
use crate::mp4::atom::{self, Atom};
use crate::mp4::remux;
use crate::mp4::tables;
use crate::read_at::{FileSource, ReadAt};

use super::Expectation;

/// Largest keyframe distance that still counts as sane.
const MAX_KEY_GAP_SECONDS: f64 = 10.0;
/// Recovered share of the expected duration that counts as "everything".
const FULL_SHARE: f64 = 0.98;
/// A clip's data rate varies with the picture, but a recording does not hold less than half
/// the seconds the reference clip's data rate predicts for its media bytes. A recovery shorter
/// than that is short, whatever share of the bytes it placed.
const RATE_TOLERANCE: f64 = 0.5;

/// How much decoding the scorer does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecodeMode {
    /// Whole file up to 2 GB, samples above.
    #[default]
    Auto,
    /// Whole file always.
    Full,
    /// No decoding.
    Off,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ScoreOptions {
    pub decode: DecodeMode,
}

/// One track of a candidate.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MeasuredTrack {
    pub track_id: u32,
    pub handler: FourCC,
    pub codec: FourCC,
    pub samples: u64,
    pub seconds: f64,
    /// Keyframes listed in `stss`; `None` when every sample is a keyframe.
    pub keyframes: Option<u64>,
    pub first_is_keyframe: bool,
    pub max_keyframe_gap: Option<f64>,
    /// Samples whose bytes are not inside the file.
    pub samples_outside: u64,
    pub offset_box: FourCC,
}

/// What [`measure`] found in a candidate.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Measurements {
    pub file_size: u64,
    /// Why the file does not open with our parser.
    pub open_error: Option<String>,
    pub tracks: Vec<MeasuredTrack>,
    pub decode: Option<DecodeCheck>,
}

impl Measurements {
    pub fn video(&self) -> Option<&MeasuredTrack> {
        self.tracks.iter().find(|t| t.handler.0 == *b"vide")
    }
}

/// One line of the score.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScorePart {
    pub name: String,
    pub points: u32,
    pub max: u32,
    pub note: String,
}

/// A candidate's score.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Score {
    /// 0..=1000; 0 when a gate failed.
    pub total: u32,
    pub passed_gates: bool,
    pub gate_failures: Vec<String>,
    pub parts: Vec<ScorePart>,
    /// Nothing more can be recovered: full duration, every promised frame, no decode errors,
    /// audio in sync.
    pub complete: bool,
    pub video_seconds: f64,
    pub video_frames: u64,
    /// The longest sound track.
    pub audio_seconds: f64,
    pub tracks: usize,
    pub decode: Option<DecodeCheck>,
    /// The length the duration was compared with, and where it comes from.
    pub expected_seconds: Option<f64>,
    pub expected_basis: Option<String>,
    /// One plain sentence per line.
    pub explain: Vec<String>,
}

/// The length a candidate is compared with.
#[derive(Clone, Debug, PartialEq)]
struct Expected {
    seconds: f64,
    frames: Option<u64>,
    basis: String,
}

/// What a full recovery holds: the strategy's index when it read one. Otherwise the largest
/// of the estimates that exist, so that a short recovery is never taken for a whole one:
///
/// - the diagnosis's estimate (file size and data rate, Canon);
/// - the recovered length divided by the share of the media data placed in a track (a scan
///   that placed 9 % of the bytes recovered about 9 % of the recording);
/// - half the length the reference clip's data rate gives the media data ([`RATE_TOLERANCE`]).
///
/// For a given file every estimate is fixed or grows with what is recovered more slowly than
/// the recovery itself, so the score never falls when more is recovered.
fn expectation(
    expected: &Expectation,
    estimate: Option<&Estimate>,
    video_seconds: f64,
    video_frames: u64,
) -> Option<Expected> {
    if let Some(s) = expected.seconds.filter(|&s| s > 0.0) {
        return Some(Expected {
            seconds: s,
            frames: expected.frames,
            basis: expected.basis.clone(),
        });
    }
    let fps = (video_seconds > 0.0).then(|| video_frames as f64 / video_seconds);
    let mut best: Option<Expected> = None;
    let mut offer = |seconds: f64, frames: Option<u64>, basis: String| {
        if seconds.is_finite() && seconds > 0.0 && best.as_ref().is_none_or(|b| seconds > b.seconds)
        {
            let frames = frames.or_else(|| fps.map(|f| (seconds * f).round() as u64));
            best = Some(Expected {
                seconds,
                frames,
                basis,
            });
        }
    };
    if let Some(e) = estimate {
        offer(e.seconds, e.frames, e.basis.clone());
    }
    if let Some(c) = expected.coverage() {
        if c > 0.0 && video_seconds > 0.0 {
            offer(
                video_seconds / c,
                None,
                format!(
                    "the share of the media data placed in a track ({:.1} %)",
                    c * 100.0
                ),
            );
        }
    }
    if let Some(b) = expected.bitrate_seconds {
        offer(
            b * RATE_TOLERANCE,
            None,
            format!(
                "the reference clip's data rate (the media data holds about {})",
                clock(b)
            ),
        );
    }
    best
}

/// Reads a candidate with our own parser and, unless turned off, decodes it with ffmpeg.
pub fn measure(path: &Path, opts: &super::ScoreOptions) -> Measurements {
    measure_until(path, opts, None)
}

/// [`measure`] that stops decoding when `cancel` is set (the decode then reports
/// [`ffmpeg::CANCELLED`]; the caller checks the flag).
pub fn measure_until(
    path: &Path,
    opts: &super::ScoreOptions,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Measurements {
    let mut m = match FileSource::open(path) {
        Ok(src) => measure_source(&src),
        Err(e) => Measurements {
            open_error: Some(format!("cannot open: {e}")),
            ..Default::default()
        },
    };
    if m.open_error.is_none() && opts.decode != DecodeMode::Off {
        let secs = m.video().map_or(0.0, |v| v.seconds);
        m.decode = ffmpeg::decode_check_until(path, secs, opts.decode == DecodeMode::Full, cancel);
    }
    m
}

/// [`measure`] without decoding, over any source.
pub fn measure_source<R: ReadAt + ?Sized>(src: &R) -> Measurements {
    let size = src.size();
    let mut m = Measurements {
        file_size: size,
        ..Default::default()
    };
    let fail = |mut m: Measurements, e: String| {
        m.open_error = Some(e);
        m
    };
    let boxes = match atom::scan_top_level(src) {
        Ok(b) => b,
        Err(e) => return fail(m, format!("cannot read the boxes: {e}")),
    };
    if !boxes.iter().any(|b| b.kind.0 == *b"ftyp") {
        return fail(m, "no ftyp box".into());
    }
    let Some(moov) = boxes.iter().find(|b| b.kind.0 == *b"moov") else {
        return fail(m, "no moov box".into());
    };
    if moov.offset + moov.size > size || moov.size > 1 << 30 {
        return fail(m, "the moov box is cut off".into());
    }
    let moov: Atom = match src
        .read_vec(moov.offset, moov.size as usize)
        .map_err(|e| e.to_string())
        .and_then(|b| atom::parse_atoms(&b))
    {
        Ok(mut a) if !a.is_empty() => a.remove(0),
        Ok(_) => return fail(m, "empty moov".into()),
        Err(e) => return fail(m, format!("broken moov: {e}")),
    };
    for (i, trak) in moov.children().iter().enumerate() {
        if trak.kind.0 != *b"trak" {
            continue;
        }
        // Read offsets as written: no unwrapping, a wrong offset must count as outside.
        let t = match remux::read_track(i, trak, 0) {
            Ok(t) => t,
            Err(e) => {
                let n = m.tracks.len() + 1;
                return fail(m, format!("track {n}: {e}"));
            }
        };
        let inside = t.samples_within(size);
        let stss = trak
            .find(&[b"mdia", b"minf", b"stbl", b"stss"])
            .and_then(Atom::payload)
            .and_then(|p| tables::parse_stss(p).ok());
        let (keyframes, first_key, max_gap) = match &stss {
            None => (None, true, None),
            Some(list) => {
                let mut gap = 0.0f64;
                let mut prev = 0usize;
                let mut prev_t = 0u64;
                for &k in list {
                    let idx = (k as usize).saturating_sub(1).min(t.len());
                    prev_t += t.durations[prev..idx]
                        .iter()
                        .map(|&d| d as u64)
                        .sum::<u64>();
                    prev = idx;
                    gap = gap.max(prev_t as f64 / t.timescale.max(1) as f64);
                    prev_t = 0;
                }
                let tail: u64 = t.durations[prev.min(t.len())..]
                    .iter()
                    .map(|&d| d as u64)
                    .sum();
                gap = gap.max(tail as f64 / t.timescale.max(1) as f64);
                (Some(list.len() as u64), list.first() == Some(&1), Some(gap))
            }
        };
        // Audio encoders put priming samples first, and the edit list skips them: the
        // audio that plays is that much shorter than its sample table.
        let priming = if t.handler.0 == *b"soun" {
            trak.find(&[b"edts", b"elst"])
                .and_then(Atom::payload)
                .and_then(|p| tables::parse_elst_first_media_time(p).ok().flatten())
                .filter(|&mt| mt > 0)
                .map_or(0.0, |mt| mt as f64 / t.timescale.max(1) as f64)
        } else {
            0.0
        };
        m.tracks.push(MeasuredTrack {
            track_id: t.track_id,
            handler: t.handler,
            codec: t.codec,
            samples: t.samples_of(t.len()),
            seconds: (t.seconds_of(t.len()) - priming).max(0.0),
            keyframes,
            first_is_keyframe: first_key,
            max_keyframe_gap: max_gap,
            samples_outside: t.samples_of(t.len()) - t.samples_of(inside),
            offset_box: t.offset_box,
        });
    }
    // A fragmented file lists its samples in the fragments (`moof`), not in the `moov`.
    if moov.child(b"mvex").is_some() {
        let defaults = crate::mp4::fragment::trex_defaults(&moov);
        let mut read = |o: u64, n: usize| src.read_vec(o, n).ok();
        let timescales: Vec<(u32, u32)> = moov
            .children()
            .iter()
            .filter(|a| a.kind.0 == *b"trak")
            .filter_map(|trak| {
                let tk = trak.child(b"tkhd")?.payload()?;
                let id = tables::TimedHeader::parse(tk, 8)
                    .ok()?
                    .middle
                    .get(..4)?
                    .to_vec();
                let mdhd = trak.find(&[b"mdia", b"mdhd"])?.payload()?;
                let ts = tables::TimedHeader::parse(mdhd, 4).ok()?.timescale();
                Some((u32::from_be_bytes(id.try_into().ok()?), ts))
            })
            .collect();
        let mut per: Vec<(u32, u64, u64, u64)> = Vec::new(); // id, samples, ticks, outside
        crate::mp4::fragment::for_each_sample(&boxes, &defaults, &mut read, &mut |id, o, n, d| {
            let i = match per.iter().position(|p| p.0 == id) {
                Some(i) => i,
                None => {
                    per.push((id, 0, 0, 0));
                    per.len() - 1
                }
            };
            per[i].1 += 1;
            per[i].2 += d as u64;
            if o.saturating_add(n as u64) > size {
                per[i].3 += 1;
            }
        });
        for (id, n, ticks, outside) in per {
            let Some(t) = m.tracks.iter_mut().find(|t| t.track_id == id) else {
                continue;
            };
            let ts = timescales
                .iter()
                .find(|x| x.0 == id)
                .map_or(1, |x| x.1.max(1));
            t.samples += n;
            t.seconds += ticks as f64 / ts as f64;
            t.samples_outside += outside;
            if t.keyframes.is_some() {
                t.keyframes = None;
                t.max_keyframe_gap = None;
                t.first_is_keyframe = true;
            }
        }
    }
    m
}

/// Scores measurements against what the strategy promised and what the diagnosis estimated.
pub fn score(m: &Measurements, expected: &Expectation, estimate: Option<&Estimate>) -> Score {
    let mut gates = Vec::new();
    if let Some(e) = &m.open_error {
        gates.push(format!("the file does not open: {e}"));
    }
    let video = m.video();
    if m.open_error.is_none() && video.is_none() {
        gates.push("there is no video track".into());
    }
    for t in &m.tracks {
        if t.samples == 0 {
            gates.push(format!("track {} ({}) is empty", t.track_id, t.handler));
        }
        if t.samples_outside > 0 {
            gates.push(format!(
                "track {} points {} sample(s) outside the file",
                t.track_id, t.samples_outside
            ));
        }
        if m.file_size > u32::MAX as u64 && t.offset_box.0 == *b"stco" {
            gates.push(format!(
                "track {} uses 32-bit offsets (stco) in a file over 4 GiB",
                t.track_id
            ));
        }
    }
    // ffmpeg could not open the candidate. A missing decoder or container reader in this
    // ffmpeg says nothing about the candidate: that is "not checked", not a rejection.
    let cannot_check = m
        .decode
        .as_ref()
        .is_some_and(|d| d.open_failed && d.class == Some(ffmpeg::LineClass::CannotCheck));
    if m.decode.as_ref().is_some_and(|d| d.open_failed) && !cannot_check {
        gates.push(format!(
            "ffmpeg cannot open the file: {}",
            m.decode
                .as_ref()
                .and_then(|d| d.first_error.clone())
                .unwrap_or_default()
        ));
    }
    let video_seconds = video.map_or(0.0, |v| v.seconds);
    let video_frames = video.map_or(0, |v| v.samples);
    // A whole decode that shows no picture and reports damage: the codec settings are not this
    // recording's. Such a file helps nobody, and it would pass for a partial recovery.
    let no_picture = |d: &ffmpeg::DecodeCheck| {
        d.coverage == ffmpeg::DecodeCoverage::Full
            && d.frames == Some(0)
            && d.damage > 0
            && d.class != Some(ffmpeg::LineClass::CannotCheck)
    };
    if video_frames > 0 && m.decode.as_ref().is_some_and(no_picture) {
        gates.push(format!(
            "none of the {video_frames} pictures found can be shown with the codec settings used"
        ));
    }
    if !gates.is_empty() {
        return Score {
            total: 0,
            passed_gates: false,
            explain: gates.iter().map(|g| format!("Rejected: {g}.")).collect(),
            gate_failures: gates,
            parts: Vec::new(),
            complete: false,
            video_seconds,
            video_frames,
            audio_seconds: audio_seconds(m),
            tracks: m.tracks.len(),
            decode: m.decode.clone(),
            expected_seconds: None,
            expected_basis: None,
        };
    }
    let mut parts = Vec::new();
    let mut part = |name: &str, points: f64, max: u32, note: String| {
        parts.push(ScorePart {
            name: name.into(),
            points: (points.clamp(0.0, max as f64)).floor() as u32,
            max,
            note,
        });
    };

    // Duration.
    let exp = expectation(expected, estimate, video_seconds, video_frames);
    let coverage = expected.coverage();
    let covered_note = coverage.map_or(String::new(), |c| {
        format!(
            "; {:.1} % of the media data was placed in a track",
            c * 100.0
        )
    });
    let duration_full = match &exp {
        Some(e) => {
            let r = video_seconds / e.seconds;
            let full = r >= FULL_SHARE;
            part(
                "duration",
                if full { 400.0 } else { 400.0 * r },
                400,
                format!(
                    "{} of about {} recovered ({:.1} %, expected from {}){covered_note}",
                    clock(video_seconds),
                    clock(e.seconds),
                    (r * 100.0).min(100.0),
                    e.basis
                ),
            );
            full
        }
        None => {
            part(
                "duration",
                if video_seconds > 0.0 { 400.0 } else { 0.0 },
                400,
                format!(
                    "{} recovered (no estimate to compare with)",
                    clock(video_seconds)
                ),
            );
            true
        }
    };

    // Frames. A frame in the table that the decoder does not output counts as missing.
    let decoded = m.decode.as_ref().and_then(|d| d.frames);
    let shown = decoded.map_or(video_frames, |d| d.min(video_frames));
    let all_shown = decoded.is_none_or(|d| d >= video_frames);
    let not_shown = if all_shown {
        String::new()
    } else {
        format!("; only {} of them decode", decoded.unwrap_or(0))
    };
    let exp_frames = exp.as_ref().and_then(|e| e.frames);
    let frames_match = match exp_frames.filter(|&f| f > 0) {
        Some(e) => {
            let r = shown.min(e) as f64 / shown.max(e) as f64;
            let basis = if expected.frames.is_some() {
                "index"
            } else {
                "estimate"
            };
            part(
                "frames",
                200.0 * r,
                200,
                format!("{video_frames} of {e} frames ({basis}){not_shown}"),
            );
            // An estimate is never exact; only an index count must match.
            video_frames == e || expected.frames.is_none() && r >= FULL_SHARE
        }
        None => {
            part(
                "frames",
                200.0 * shown as f64 / video_frames.max(1) as f64,
                200,
                format!("{video_frames} frames (no count to compare with){not_shown}"),
            );
            true
        }
    };
    let frames_exact = all_shown && frames_match;

    // Decode errors: only lines that mean damage (or that nobody has sorted yet) count, with
    // where they are. Harmless lines (time stamps, side data) do not.
    let decode_clean = match &m.decode {
        Some(d) if cannot_check => {
            part(
                "decode",
                125.0,
                250,
                format!(
                    "not checked: this ffmpeg cannot read it ({})",
                    d.deciding_line.as_deref().unwrap_or("")
                ),
            );
            true
        }
        None => {
            part(
                "decode",
                125.0,
                250,
                "not checked (ffmpeg not installed or turned off)".into(),
            );
            true
        }
        Some(d) => {
            let how = match d.coverage {
                ffmpeg::DecodeCoverage::Full => "full decode",
                ffmpeg::DecodeCoverage::Sampled => "sampled decode",
                ffmpeg::DecodeCoverage::FirstFrame => "first frame",
            };
            // Every picture decoded and the damage sits only in the last second: the last
            // packets (usually sound) are missing. The file plays to its end; that is an end
            // that stops early, not damage inside the recording.
            let at_end = d.damage > 0
                && all_shown
                && !d.spans.is_empty()
                // In a recording of a second or two that would be all of it.
                && d.spans
                    .iter()
                    .all(|(a, _)| *a >= (video_seconds - 1.5).max(video_seconds * 0.5));
            let damage = if at_end { 0 } else { d.damage };
            let pts = 250.0 * (1.0 - damage as f64 / 20.0).max(0.0);
            let at = d
                .spans
                .iter()
                .take(3)
                .map(|(a, b)| format!("{a:.1}–{b:.1} s"))
                .collect::<Vec<_>>()
                .join(", ");
            part(
                "decode",
                pts,
                250,
                if at_end {
                    format!(
                        "{how}: no damage; the last packets at {:.1} s are missing",
                        d.spans[0].0 + 0.5
                    )
                } else if d.damage == 0 {
                    format!("{how}: no damage")
                } else {
                    format!(
                        "{how}: {} damaged spot(s){}, first: {}",
                        d.damage,
                        if at.is_empty() {
                            String::new()
                        } else {
                            format!(" at {at}")
                        },
                        d.deciding_line.as_deref().unwrap_or("")
                    )
                },
            );
            damage == 0
        }
    };

    // A/V sync.
    let frame = if video_frames > 0 {
        video_seconds / video_frames as f64
    } else {
        0.0
    };
    let audio: Vec<&MeasuredTrack> = m
        .tracks
        .iter()
        .filter(|t| t.handler.0 == *b"soun")
        .collect();
    let in_sync = audio
        .iter()
        .filter(|a| (a.seconds - video_seconds).abs() <= frame + packet_slack(a) + 1e-6)
        .count();
    // After fitting, sound and picture agree by construction; the raw lengths show a wrong
    // frame rate.
    let raw_off = expected.raw_lengths.as_ref().filter(|r| !r.agree());
    let sync_ok = in_sync == audio.len() && raw_off.is_none();
    if let Some(r) = raw_off {
        part(
            "sync",
            0.0,
            100,
            format!(
                "before fitting, the sound lasted {:.2} s and the picture {:.2} s: the frame rate \
                 may be wrong",
                r.audio_seconds, r.video_seconds
            ),
        );
    } else if audio.is_empty() {
        part("sync", 100.0, 100, "no audio track".into());
    } else {
        let worst = audio
            .iter()
            .map(|a| a.seconds - video_seconds)
            .fold(0.0f64, |w, d| if d.abs() > w.abs() { d } else { w });
        part(
            "sync",
            100.0 * in_sync as f64 / audio.len() as f64,
            100,
            format!(
                "{in_sync} of {} audio track(s) within one frame of the video (largest \
                 difference {:+.3} s)",
                audio.len(),
                worst
            ),
        );
    }

    // Keyframes.
    let v = video.expect("gates ensure a video track");
    let keys_ok =
        v.first_is_keyframe && v.max_keyframe_gap.is_none_or(|g| g <= MAX_KEY_GAP_SECONDS);
    part(
        "keyframes",
        if keys_ok { 50.0 } else { 0.0 },
        50,
        match (v.keyframes, v.max_keyframe_gap) {
            (None, _) => "every frame is a keyframe".into(),
            (Some(k), Some(g)) => format!(
                "{k} keyframes, at most {g:.2} s apart{}",
                if v.first_is_keyframe {
                    ""
                } else {
                    "; the first frame is not a keyframe"
                }
            ),
            (Some(k), None) => format!("{k} keyframes"),
        },
    );

    let total = parts.iter().map(|p| p.points).sum();
    let complete = duration_full && frames_exact && decode_clean && sync_ok && !expected.short;
    let mut explain: Vec<String> = parts
        .iter()
        .map(|p| format!("{} {}/{}: {}", p.name, p.points, p.max, p.note))
        .collect();
    if complete {
        explain.push("Complete: nothing more can be recovered from this file.".into());
    }
    Score {
        total,
        passed_gates: true,
        gate_failures: Vec::new(),
        parts,
        complete,
        video_seconds,
        video_frames,
        audio_seconds: audio_seconds(m),
        tracks: m.tracks.len(),
        decode: m.decode.clone(),
        expected_seconds: exp.as_ref().map(|e| e.seconds),
        expected_basis: exp.map(|e| e.basis),
        explain,
    }
}

/// The length of the longest sound track.
fn audio_seconds(m: &Measurements) -> f64 {
    (m.tracks.iter())
        .filter(|t| t.handler.0 == *b"soun")
        .map(|t| t.seconds)
        .fold(0.0, f64::max)
}

/// Compressed audio (AAC) starts with encoder priming and ends on a whole packet, so its
/// sample table runs up to about 3 packets (70 ms at 44.1 kHz) past the video even in a
/// healthy file (iPhone: +44 ms). PCM has none.
fn packet_slack(a: &MeasuredTrack) -> f64 {
    let pcm = matches!(
        &a.codec.0,
        b"ipcm"
            | b"fpcm"
            | b"lpcm"
            | b"sowt"
            | b"twos"
            | b"in24"
            | b"in32"
            | b"raw "
            | b"NONE"
            | b"fl32"
            | b"fl64"
            | b"in16"
    );
    if pcm || a.samples == 0 {
        0.0
    } else {
        3.0 * a.seconds / a.samples as f64
    }
}

/// h:mm:ss.s or s.
pub fn clock(s: f64) -> String {
    if s >= 60.0 {
        let whole = s.floor() as u64;
        format!(
            "{}:{:02}:{:04.1}",
            whole / 3600,
            whole / 60 % 60,
            s - (whole - whole % 60) as f64
        )
    } else {
        format!("{s:.2} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(handler: &[u8; 4], samples: u64, seconds: f64) -> MeasuredTrack {
        MeasuredTrack {
            track_id: 1,
            handler: FourCC::new(handler),
            codec: FourCC::new(b"avc1"),
            samples,
            seconds,
            keyframes: Some(samples / 30),
            first_is_keyframe: true,
            max_keyframe_gap: Some(1.0),
            samples_outside: 0,
            offset_box: FourCC::new(b"co64"),
        }
    }

    fn clean(frames: u64) -> Measurements {
        Measurements {
            file_size: 1000,
            open_error: None,
            tracks: vec![
                track(b"vide", frames, frames as f64 / 30.0),
                track(b"soun", frames * 1600, frames as f64 / 30.0),
            ],
            decode: Some(DecodeCheck {
                coverage: ffmpeg::DecodeCoverage::Full,
                errors: 0,
                first_error: None,
                open_failed: false,
                frames: Some(frames),
                class: None,
                deciding_line: None,
                damage: 0,
                spans: Vec::new(),
            }),
        }
    }

    fn exp(frames: u64) -> Expectation {
        Expectation {
            frames: Some(frames),
            seconds: Some(frames as f64 / 30.0),
            basis: "index".into(),
            ..Default::default()
        }
    }

    #[test]
    fn perfect_candidate_is_complete_and_scores_full() {
        let s = score(&clean(300), &exp(300), None);
        assert!(s.passed_gates);
        assert!(s.complete);
        assert_eq!(s.total, 1000);
    }

    /// Sound and picture fitted to each other still lose the sync points when their raw
    /// lengths disagreed: that is how a wrong frame rate shows (DATfix issue #7).
    #[test]
    fn raw_length_mismatch_costs_the_sync_points() {
        let mut e = exp(300);
        e.raw_lengths = Some(crate::repair::RawLengths {
            video_seconds: 10.0,
            audio_seconds: 5.0,
            allowed_seconds: 2.6,
        });
        let s = score(&clean(300), &e, None);
        assert!(!s.complete);
        assert_eq!(s.total, 900);
        assert!(
            s.explain
                .iter()
                .any(|l| l.contains("frame rate may be wrong"))
        );
        e.raw_lengths.as_mut().unwrap().audio_seconds = 9.0;
        assert_eq!(score(&clean(300), &e, None).total, 1000);
    }

    #[test]
    fn missing_frames_lose_points_and_completeness() {
        let s = score(&clean(150), &exp(300), None);
        assert!(!s.complete);
        assert_eq!(s.total, 200 + 100 + 250 + 100 + 50);
        let full = score(&clean(300), &exp(300), None);
        assert!(full.total > s.total);
    }

    #[test]
    fn decode_errors_and_sync_count() {
        let mut m = clean(300);
        m.decode.as_mut().unwrap().errors = 5;
        m.decode.as_mut().unwrap().damage = 5;
        let s = score(&m, &exp(300), None);
        assert!(!s.complete);
        assert_eq!(s.parts[2].points, 187);
        // Harmless lines (time stamps, side data) do not count.
        let mut m = clean(300);
        m.decode.as_mut().unwrap().errors = 3;
        let s = score(&m, &exp(300), None);
        assert!(s.complete, "{:?}", s.explain);
        assert_eq!(s.parts[2].points, 250);
        // A candidate this ffmpeg cannot read is not checked, not rejected.
        let mut m = clean(300);
        let d = m.decode.as_mut().unwrap();
        d.open_failed = true;
        d.errors = 1;
        d.class = Some(ffmpeg::LineClass::CannotCheck);
        d.deciding_line = Some("Decoding requested, but no decoder found for: vp9".into());
        let s = score(&m, &exp(300), None);
        assert!(s.passed_gates, "{:?}", s.explain);
        assert_eq!(s.parts[2].points, 125);
        let mut m = clean(300);
        m.tracks[1].seconds += 0.5;
        let s = score(&m, &exp(300), None);
        assert!(!s.complete);
        assert_eq!(s.parts[3].points, 0);
    }

    #[test]
    fn frames_the_decoder_drops_count_as_missing() {
        let mut m = clean(300);
        m.decode.as_mut().unwrap().frames = Some(298);
        let s = score(&m, &exp(300), None);
        assert!(!s.complete);
        assert_eq!(s.parts[1].points, 198);
        assert!(s.parts[1].note.contains("only 298"));
    }

    #[test]
    fn gates_reject() {
        let mut m = clean(300);
        m.tracks[1].samples = 0;
        let s = score(&m, &exp(300), None);
        assert!(!s.passed_gates);
        assert_eq!(s.total, 0);
        let mut m = clean(300);
        m.file_size = 5 << 30;
        m.tracks[0].offset_box = FourCC::new(b"stco");
        assert!(!score(&m, &exp(300), None).passed_gates);
        let m = Measurements {
            open_error: Some("no moov box".into()),
            ..Default::default()
        };
        assert!(!score(&m, &exp(300), None).passed_gates);
        let mut m = clean(300);
        m.tracks[0].samples_outside = 1;
        assert!(!score(&m, &exp(300), None).passed_gates);
    }

    /// Settings of another camera: ffmpeg opens the file, reports damage and shows nothing.
    #[test]
    fn a_file_without_one_showable_picture_is_rejected() {
        let with = |f: &dyn Fn(&mut DecodeCheck)| {
            let mut m = clean(300);
            let d = m.decode.as_mut().unwrap();
            d.frames = Some(0);
            d.errors = 6;
            d.damage = 6;
            d.class = Some(ffmpeg::LineClass::Damage);
            f(d);
            score(&m, &exp(300), None).passed_gates
        };
        assert!(!with(&|_| ()));
        assert!(with(&|d| d.frames = Some(1)));
        // Nothing is known about the pictures: not a reason to reject.
        assert!(with(&|d| d.frames = None));
        assert!(with(&|d| d.damage = 0));
        assert!(with(&|d| d.coverage = ffmpeg::DecodeCoverage::Sampled));
        assert!(with(&|d| d.class = Some(ffmpeg::LineClass::CannotCheck)));
    }

    #[test]
    fn unchecked_decode_is_neutral_and_estimates_tolerate_drift() {
        let mut m = clean(300);
        m.decode = None;
        let est = Estimate {
            seconds: 10.1,
            frames: Some(303),
            basis: "bytes".into(),
        };
        let s = score(&m, &Expectation::default(), Some(&est));
        assert!(s.complete, "{:?}", s.explain);
        assert_eq!(s.parts[2].points, 125);
    }

    /// A scan without an index: `frames` of 106 recovered at 30 fps, `covered` of 26.9 MB
    /// placed in a track, and a reference whose data rate says the data holds 3.5 s.
    fn no_index(frames: u64, covered: u64) -> (Measurements, Expectation) {
        let mut m = clean(frames);
        m.tracks.truncate(1);
        let e = Expectation {
            basis: "no index; estimate only".into(),
            media_bytes: Some(26_900_000),
            covered_bytes: Some(covered),
            bitrate_seconds: Some(106.0 / 30.0),
            ..Default::default()
        };
        (m, e)
    }

    #[test]
    fn short_recovery_without_an_index_scores_low() {
        // The Insta360 case: 4 of 106 frames, 2.3 MB of 26.9 MB placed.
        let (m, e) = no_index(4, 2_300_000);
        let s = score(&m, &e, None);
        assert!(!s.complete, "{:?}", s.explain);
        assert!(s.total < 450, "{} {:?}", s.total, s.explain);
        assert!(
            s.parts[0].note.contains("placed in a track"),
            "{:?}",
            s.explain
        );
        let (m, e) = no_index(106, 26_800_000);
        let full = score(&m, &e, None);
        assert!(full.complete, "{:?}", full.explain);
        assert_eq!(full.total, 1000);
    }

    #[test]
    fn low_coverage_alone_is_penalized() {
        // The data rate is not available: coverage decides.
        let (m, mut e) = no_index(53, 13_450_000);
        e.bitrate_seconds = None;
        let s = score(&m, &e, None);
        assert!(!s.complete);
        assert!((195..=205).contains(&s.parts[0].points), "{:?}", s.explain);
        // Coverage unknown: the data rate decides (half of 3.5 s is the floor).
        let (m, mut e) = no_index(10, 0);
        e.covered_bytes = None;
        let s = score(&m, &e, None);
        assert!(s.parts[0].points < 400 * 10 / 53 + 1, "{:?}", s.explain);
    }

    #[test]
    fn a_fuller_recovery_never_scores_lower() {
        let mut last = 0;
        for frames in 1..=106u64 {
            let covered = 26_900_000 * frames / 106;
            let (m, e) = no_index(frames, covered);
            let s = score(&m, &e, None);
            assert!(s.total >= last, "{frames} frames: {} < {last}", s.total);
            last = s.total;
        }
        assert_eq!(last, 1000);
    }

    #[test]
    fn aac_priming_is_not_drift() {
        // 300 frames at 30 fps; AAC at 48 kHz, 1024 samples a packet (21.3 ms).
        let mut m = clean(300);
        m.tracks[1].codec = FourCC::new(b"mp4a");
        m.tracks[1].samples = 470;
        m.tracks[1].seconds = 10.0 + 0.044;
        let s = score(&m, &exp(300), None);
        assert_eq!(s.parts[3].points, 100, "{:?}", s.explain);
        // Half a second is drift, whatever the codec.
        m.tracks[1].seconds = 10.5;
        assert_eq!(score(&m, &exp(300), None).parts[3].points, 0);
        // PCM has no priming: 44 ms is more than a frame.
        m.tracks[1].codec = FourCC::new(b"ipcm");
        m.tracks[1].seconds = 10.0 + 0.044;
        assert_eq!(score(&m, &exp(300), None).parts[3].points, 0);
    }

    #[test]
    fn deterministic() {
        let a = score(&clean(299), &exp(300), None);
        let b = score(&clean(299), &exp(300), None);
        assert_eq!(a, b);
    }
}
