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
    pub tracks: usize,
    pub decode: Option<DecodeCheck>,
    /// One plain sentence per line.
    pub explain: Vec<String>,
}

/// Reads a candidate with our own parser and, unless turned off, decodes it with ffmpeg.
pub fn measure(path: &Path, opts: &super::ScoreOptions) -> Measurements {
    let mut m = match FileSource::open(path) {
        Ok(src) => measure_source(&src),
        Err(e) => Measurements {
            open_error: Some(format!("cannot open: {e}")),
            ..Default::default()
        },
    };
    if m.open_error.is_none() && opts.decode != DecodeMode::Off {
        let secs = m.video().map_or(0.0, |v| v.seconds);
        m.decode = ffmpeg::decode_check(path, secs, opts.decode == DecodeMode::Full);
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
        m.tracks.push(MeasuredTrack {
            track_id: t.track_id,
            handler: t.handler,
            codec: t.codec,
            samples: t.len() as u64,
            seconds: t.seconds_of(t.len()),
            keyframes,
            first_is_keyframe: first_key,
            max_keyframe_gap: max_gap,
            samples_outside: (t.len() - inside) as u64,
            offset_box: t.offset_box,
        });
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
    if m.decode.as_ref().is_some_and(|d| d.open_failed) {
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
            tracks: m.tracks.len(),
            decode: m.decode.clone(),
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
    let exp_seconds = expected
        .seconds
        .or_else(|| estimate.map(|e| e.seconds))
        .filter(|&s| s > 0.0);
    let duration_full = match exp_seconds {
        Some(e) => {
            let r = video_seconds / e;
            let full = r >= FULL_SHARE;
            part(
                "duration",
                if full { 400.0 } else { 400.0 * r },
                400,
                format!(
                    "{} of about {} recovered ({:.1} %)",
                    clock(video_seconds),
                    clock(e),
                    (r * 100.0).min(100.0)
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
    let exp_frames = expected.frames.or_else(|| estimate.and_then(|e| e.frames));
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

    // Decode errors.
    let decode_clean = match &m.decode {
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
            let pts = 250.0 * (1.0 - d.errors as f64 / 20.0);
            part(
                "decode",
                pts,
                250,
                if d.errors == 0 {
                    format!("{how}: no errors")
                } else {
                    format!(
                        "{how}: {} error(s), first: {}",
                        d.errors,
                        d.first_error.as_deref().unwrap_or("")
                    )
                },
            );
            d.errors == 0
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
        .filter(|a| (a.seconds - video_seconds).abs() <= frame + 1e-6)
        .count();
    let sync_ok = in_sync == audio.len();
    if audio.is_empty() {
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
    let complete = duration_full && frames_exact && decode_clean && sync_ok;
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
        tracks: m.tracks.len(),
        decode: m.decode.clone(),
        explain,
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
            }),
        }
    }

    fn exp(frames: u64) -> Expectation {
        Expectation {
            frames: Some(frames),
            seconds: Some(frames as f64 / 30.0),
            basis: "index".into(),
        }
    }

    #[test]
    fn perfect_candidate_is_complete_and_scores_full() {
        let s = score(&clean(300), &exp(300), None);
        assert!(s.passed_gates);
        assert!(s.complete);
        assert_eq!(s.total, 1000);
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
        let s = score(&m, &exp(300), None);
        assert!(!s.complete);
        assert_eq!(s.parts[2].points, 187);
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

    #[test]
    fn deterministic() {
        let a = score(&clean(299), &exp(300), None);
        let b = score(&clean(299), &exp(300), None);
        assert_eq!(a, b);
    }
}
