//! Works out the frame rate of a recording that has no index.
//!
//! The media data holds frames, not times. In this order of trust:
//!
//! 1. **The sound.** Its samples say how long it lasts, and a camera writes sound and picture
//!    side by side. So the number of frames between two pieces of sound, over the length of the
//!    sound between them, is the frame rate ([`measure`]).
//! 2. **What the recording says itself:** the lengths in fragment headers that survived for a few
//!    frames, or a rate in the video stream.
//! 3. **Healthy clips from the same camera** beside the recording, or the clip or built-in profile
//!    the settings came from.
//!
//! The result of [`decide`] is still an estimate and the report says so. Rates that stay possible
//! are listed ([`LikelyRate`]), so that the app can ask. Two guesses are never put on top of each
//! other: when neither the frame rate nor the sample rate of the sound is known, the sound counts
//! only if one pair of standard rates fits ([`joint`]).

use std::path::PathBuf;

use serde::Serialize;

use super::generic::{FrameRate, ScanOutput, exact_rate, reference_varies};
use crate::mp4::reference::{RefTrack, Reference};

/// What speaks for a rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RateBasis {
    /// The sound is as long as the picture at this rate.
    Sound,
    /// The recording says so itself.
    Recording,
    /// A healthy clip was recorded at it.
    Clip,
    /// The built-in profile of the camera has it.
    Profile,
}

impl RateBasis {
    /// One sentence for the person.
    pub fn sentence(self) -> &'static str {
        match self {
            RateBasis::Sound => "The sound is as long as the picture at this rate.",
            RateBasis::Recording => "The recording itself names this rate.",
            RateBasis::Clip => "A healthy clip from the same camera has this rate.",
            RateBasis::Profile => "The built-in profile of this camera has this rate.",
        }
    }
}

/// A rate that something speaks for.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct LikelyRate {
    pub rate: FrameRate,
    pub basis: RateBasis,
}

/// Frames per second of sound.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measured {
    pub fps: f64,
    /// The largest error to expect, as a share of `fps`.
    pub error: f64,
}

/// The standard rates.
const STANDARD: [(u32, u32); 13] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (48, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
    (100, 1),
    (120000, 1001),
    (120, 1),
    (240, 1),
];

/// Pieces of sound needed for a measurement, and seconds between the first and the last.
const MIN_PIECES: usize = 4;
const MIN_SPAN: f64 = 3.0;
/// A measurement with a larger error says nothing.
const MAX_ERROR: f64 = 0.3;
/// Up to this error it can give the rate of frames that vary, and be relied on.
const GOOD: f64 = 0.02;
/// A recording of a few seconds, or one whose pieces do not lie on a line, still tells 30 from 60:
/// the length of its sound is that of its picture but for one stretch of either.
const MAX_COARSE: f64 = 0.6;
const MIN_COARSE_SECONDS: f64 = 1.5;
/// Above this error it only speaks against a rate that is 1.5 times off (30 or 60).
const ROUGH: f64 = 0.1;
const FAR: f64 = 1.5;
/// Sound and picture may disagree this much with a known rate before the sound is believed.
const DOUBT: f64 = 0.01;
/// A measurement this exact tells 29.97 from 30.
const EXACT: f64 = 0.0004;

/// Clips beside the recording that are opened, at most.
const NEARBY: usize = 8;

/// The rate as a fraction: a standard one within 0.02 %, else to a thousandth.
pub fn fraction(fps: f64) -> Option<FrameRate> {
    if !fps.is_finite() {
        return None;
    }
    STANDARD
        .iter()
        .filter_map(|&(n, d)| FrameRate::new(n, d))
        .find(|r| (r.fps() - fps).abs() <= fps * 2e-4)
        .or_else(|| FrameRate::new((fps * 1000.0).round().max(0.0) as u32, 1000))
}

/// The mean rate of a clip's video track.
pub fn rate_of(t: &RefTrack) -> Option<FrameRate> {
    let t = exact_rate(t).unwrap_or_else(|| t.clone());
    (t.mean_delta > 0.0 && t.timescale > 0)
        .then(|| fraction(t.timescale as f64 / t.mean_delta))
        .flatten()
}

/// Measures the frame rate against the sound of track `audio`, where `seconds` gives the length
/// of one found sample. `step` is one frame in units of the scan's time hints. `None` when there
/// is too little sound or it is not mixed with the picture.
pub fn measure(
    scan: &ScanOutput,
    video: usize,
    audio: usize,
    step: i64,
    seconds: impl Fn(u32) -> f64,
) -> Option<Measured> {
    let line = line(scan, video, audio, step, &seconds);
    if line.is_some_and(|m| m.error <= ROUGH) {
        return line;
    }
    let coarse = coarse(scan, video, audio, step, &seconds);
    match (line, coarse) {
        (Some(l), Some(c)) if c.error < l.error => Some(c),
        (l, c) => l.or(c),
    }
}

/// Compares the length of the sound with the number of frames in the longest part of the file
/// without lost frames.
fn coarse(
    scan: &ScanOutput,
    video: usize,
    audio: usize,
    step: i64,
    seconds: &impl Fn(u32) -> f64,
) -> Option<Measured> {
    #[derive(Clone, Default)]
    struct Part {
        frames: u64,
        time: f64,
        /// The longest stretch of either without the other.
        most_frames: u64,
        most_time: f64,
        sound_bytes: u64,
        /// Bytes in no track: they may be sound that was not recognized.
        unknown: u64,
        /// Whether it starts and ends with picture, and the length of its last stretch.
        first: Option<bool>,
        last: bool,
        last_frames: u64,
        last_time: f64,
    }
    let mut parts = vec![Part::default()];
    let (mut stretch_frames, mut stretch_time) = (0u64, 0.0);
    let (mut end, mut gap, mut last_hint) = (None::<u64>, 0u64, None);
    // Sound behind missing bytes belongs to the part of the next frame.
    let mut held = (0.0, 0u64);
    for s in &scan.samples {
        gap += end.map_or(0, |e| s.offset.saturating_sub(e));
        end = Some(s.offset + s.size as u64);
        let mut part = parts.last_mut()?;
        if s.track == video {
            let mut lost = std::mem::take(&mut gap);
            if let (Some(a), Some(b)) = (last_hint, s.time_hint) {
                if b - a > step && lost > 0 {
                    parts.push(Part::default());
                    part = parts.last_mut()?;
                    stretch_frames = 0;
                    lost = 0;
                }
            }
            part.unknown += lost;
            if held.0 > 0.0 {
                part.time += held.0;
                part.most_time = part.most_time.max(held.0);
                part.sound_bytes += held.1;
                part.first.get_or_insert(false);
                held = (0.0, 0);
            }
            last_hint = s.time_hint;
            stretch_frames += 1;
            stretch_time = 0.0;
            part.frames += 1;
            part.most_frames = part.most_frames.max(stretch_frames);
            part.first.get_or_insert(true);
            part.last = true;
            part.last_frames = stretch_frames;
        } else if s.track == audio {
            let t = seconds(s.size);
            stretch_time += t;
            stretch_frames = 0;
            if gap > 0 {
                held = (held.0 + t, held.1 + s.size as u64);
                continue;
            }
            part.time += t;
            part.most_time = part.most_time.max(stretch_time);
            part.sound_bytes += s.size as u64;
            part.first.get_or_insert(false);
            part.last = false;
            part.last_time = stretch_time;
        }
    }
    let mut p = parts.into_iter().max_by(|a, b| a.time.total_cmp(&b.time))?;
    // As many stretches of picture as of sound: the one that is over has no partner.
    match (p.first?, p.last) {
        (true, true) => p.frames -= p.last_frames,
        (false, false) => p.time -= p.last_time,
        _ => {}
    }
    if p.time < MIN_COARSE_SECONDS || p.frames == 0 || p.unknown > p.sound_bytes {
        return None;
    }
    let error = (p.most_time / p.time).max(p.most_frames as f64 / p.frames as f64);
    let fps = p.frames as f64 / p.time;
    // Never better than a line that was refused.
    let error = error.max(ROUGH * 1.01);
    (error <= MAX_COARSE && (1.0..=1000.0).contains(&fps)).then_some(Measured { fps, error })
}

/// The rate as the slope of the frame count over the time of the sound.
fn line(
    scan: &ScanOutput,
    video: usize,
    audio: usize,
    step: i64,
    seconds: &impl Fn(u32) -> f64,
) -> Option<Measured> {
    // Each piece of sound: when it starts, and how many frames lie before it in the file. A
    // place with lost frames ends a run: how many are gone there is itself an estimate.
    let mut runs: Vec<Vec<(f64, f64)>> = vec![Vec::new()];
    let (mut frames, mut time) = (0u64, 0.0);
    let (mut after_video, mut last_hint) = (false, None);
    // Without a byte between the samples nothing is lost there: a jump of the picture count then
    // comes from picture settings that do not fit.
    let (mut end, mut missing) = (None, false);
    // Sound behind missing bytes: the next frame tells whether frames are gone there.
    let mut held = None;
    let (mut unknown, mut sound) = (0u64, 0u64);
    for s in &scan.samples {
        missing |= end.is_some_and(|e| e != s.offset);
        unknown += end.map_or(0, |e| s.offset.saturating_sub(e));
        end = Some(s.offset + s.size as u64);
        if s.track == video {
            let bytes_missing = std::mem::take(&mut missing);
            if let (Some(a), Some(b)) = (last_hint, s.time_hint) {
                if b - a > step && bytes_missing {
                    runs.push(Vec::new());
                }
            }
            runs.last_mut()?.extend(held.take());
            last_hint = s.time_hint;
            frames += 1;
            after_video = true;
        } else if s.track == audio {
            if after_video {
                let point = (time, frames as f64);
                if missing {
                    held = Some(point);
                } else {
                    runs.last_mut()?.push(point);
                }
                after_video = false;
            }
            time += seconds(s.size);
            sound += s.size as u64;
        }
    }
    let span = |r: &[(f64, f64)]| match (r.first(), r.last()) {
        (Some(a), Some(b)) => b.0 - a.0,
        _ => 0.0,
    };
    let run = runs
        .into_iter()
        .max_by(|a, b| span(a).total_cmp(&span(b)))?;
    // Many writers put more sound at the start than later.
    let whole = run;
    let run = whole.get(1..)?;
    let length = span(run);
    let sample = scan
        .samples
        .iter()
        .find(|s| s.track == audio)
        .map_or(0.0, |s| seconds(s.size));
    if run.len() < MIN_PIECES || length < MIN_SPAN {
        // Bytes that no track explains may be sound; so few pieces cannot show it.
        // The start counts here: when it is out of line, the other stretches outvote it.
        let begins = scan.samples.first().is_some_and(|s| s.track == audio)
            && whole.first().is_some_and(|p| p.0 > 0.0);
        let mut all = if begins { vec![(0.0, 0.0)] } else { Vec::new() };
        all.extend(&whole);
        return few(run, sample)
            .or_else(|| few(&all, sample))
            .filter(|_| unknown <= sound);
    }
    // The line through the pieces: its slope is the frame rate.
    let n = run.len() as f64;
    let (mx, my) = (
        run.iter().map(|p| p.0).sum::<f64>() / n,
        run.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let sxx: f64 = run.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let sxy: f64 = run.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    if sxx <= 0.0 || sxy <= 0.0 {
        return None;
    }
    let fps = sxy / sxx;
    let rest: f64 = run
        .iter()
        .map(|p| (p.1 - my - fps * (p.0 - mx)).powi(2))
        .sum();
    let slope_error = (rest / (n - 2.0) / sxx).sqrt();
    // Three standard errors, and half a frame at each end: the pieces have whole frames.
    let mut error = 3.0 * slope_error / fps + 1.0 / (fps * length);
    // Phones write a second of picture and a second of sound in turn, in whole frames: 31 frames
    // and 47 AAC frames, 1.033 s and 1.003 s. The picture runs ahead by 3 % in the file until the
    // writer puts in one more stretch of sound. So the line can be off by one stretch over its
    // whole length, however straight it is; and by no more than a frame and a sample of sound in
    // each stretch. A line that hits a usual rate is no such accident.
    if fits(Measured { fps, error }).is_empty() {
        let mut steps: Vec<f64> = run.windows(2).map(|w| w[1].0 - w[0].0).collect();
        steps.sort_by(f64::total_cmp);
        let step = steps[steps.len() / 2];
        let each = (1.0 / fps + sample) / step;
        error += (step / length).min(each);
        // That one more stretch of sound is a step in the line. Nearly every single stretch still
        // has the rate, but for the frame and the sample that end it.
        if error > each {
            if let Some(fps) = usual_slope(run, each) {
                return Some(Measured { fps, error: each });
            }
        }
    }
    (error <= MAX_ERROR && (1.0..=1000.0).contains(&fps)).then_some(Measured { fps, error })
}

/// The rate from three or four pieces: at least two stretches, and two in three, say the same but
/// for the frame and the sample of sound that end them (`sample`, in seconds; a piece of
/// uncompressed sound is one sample here, and exact).
fn few(run: &[(f64, f64)], sample: f64) -> Option<Measured> {
    let mut steps: Vec<(f64, f64)> = run
        .windows(2)
        .map(|w| (w[1].1 - w[0].1, w[1].0 - w[0].0))
        .filter(|s| s.0 >= 1.0 && s.1 > 0.0)
        .collect();
    steps.sort_by(|a, b| (a.0 / a.1).total_cmp(&(b.0 / b.1)));
    let &(frames, seconds) = steps.get(steps.len() / 2)?;
    let last = if sample < seconds / 2.0 { sample } else { 0.0 };
    let (fps, error) = (frames / seconds, 1.0 / frames + last / seconds);
    let agree = steps
        .iter()
        .filter(|s| (s.0 / s.1 / fps - 1.0).abs() <= error)
        .count();
    (agree >= 2 && agree * 3 >= steps.len() * 2 && error <= ROUGH)
        .then_some(Measured { fps, error })
}

/// Frames per second of the usual stretch, when at least three in four stretches agree with it
/// within the share `error`.
fn usual_slope(run: &[(f64, f64)], error: f64) -> Option<f64> {
    let mut slopes: Vec<f64> = run
        .windows(2)
        .filter(|w| w[1].0 > w[0].0)
        .map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0))
        .collect();
    slopes.sort_by(f64::total_cmp);
    let usual = *slopes.get(slopes.len() / 2)?;
    let agree = slopes
        .iter()
        .filter(|&s| (s / usual - 1.0).abs() <= error)
        .count();
    (slopes.len() >= 6 && agree * 4 >= slopes.len() * 3 && error <= ROUGH).then_some(usual)
}

/// Where sound and picture meet in the file: `(frames before, seconds of sound before)` at the
/// start of each stretch of picture that follows sound. A writer that mixes the two finely puts
/// each frame right behind the sound of the time before it, so these are the frames' times.
#[derive(Clone, Debug, PartialEq)]
pub struct Knots {
    at: Vec<(usize, f64)>,
    /// Usual distance of two knots, in seconds.
    step: f64,
}

/// Knots this close show where a frame lies; phones that write a second of sound at a time do
/// not (their frames are up to half a second off).
const FINE_STEP: f64 = 0.1;
/// A frame may lie this far from the line between two knots, in seconds.
pub const KNOT_SLACK: f64 = 0.04;
/// Sound and picture this close are in step for a person.
pub const IN_STEP: f64 = 0.1;

/// Finds the [`Knots`] of a scan without lost frames. `step` and `seconds` as in [`measure`].
pub fn knots(
    scan: &ScanOutput,
    video: usize,
    audio: usize,
    step: i64,
    seconds: impl Fn(u32) -> f64,
) -> Option<Knots> {
    let mut at: Vec<(usize, f64)> = Vec::new();
    let (mut frames, mut time) = (0usize, 0.0);
    let (mut after_sound, mut last_hint) = (false, None);
    for s in &scan.samples {
        if s.track == video {
            if let (Some(a), Some(b)) = (last_hint, s.time_hint) {
                if b - a > step {
                    return None;
                }
            }
            last_hint = s.time_hint;
            if after_sound && frames > 0 {
                at.push((frames, time));
            }
            after_sound = false;
            frames += 1;
        } else if s.track == audio {
            time += seconds(s.size);
            after_sound = true;
        }
    }
    // Many writers put more sound at the start than later.
    at.drain(..1.min(at.len()));
    if at.len() < MIN_PIECES {
        return None;
    }
    let mut steps: Vec<f64> = at.windows(2).map(|w| w[1].1 - w[0].1).collect();
    steps.sort_by(f64::total_cmp);
    let step = steps[steps.len() / 2];
    Some(Knots { at, step })
}

impl Knots {
    /// The farthest the sound is from the picture when every frame lasts `1 / fps`, once the two
    /// are lined up as well as they can be.
    pub fn off(&self, fps: f64) -> f64 {
        let (lo, hi) = self
            .at
            .iter()
            .map(|&(n, t)| t - n as f64 / fps)
            .fold((f64::MAX, f64::MIN), |(lo, hi), e| (lo.min(e), hi.max(e)));
        (hi - lo) / 2.0
    }

    /// True when the knots lie close enough to tell where each frame belongs.
    pub fn fine(&self) -> bool {
        self.step <= FINE_STEP
    }

    /// The start of each of `frames` frames, and the end of the last, in seconds from the first:
    /// straight lines through as few knots as keep every other within [`KNOT_SLACK`].
    pub fn times(&self, frames: usize) -> Vec<f64> {
        let p = &self.at;
        let mut keep = vec![0, p.len() - 1];
        let mut todo = vec![(0, p.len() - 1)];
        while let Some((a, b)) = todo.pop() {
            let line = |i: usize| {
                let share = (p[i].0 - p[a].0) as f64 / (p[b].0 - p[a].0).max(1) as f64;
                (p[i].1 - p[a].1 - (p[b].1 - p[a].1) * share).abs()
            };
            let Some(far) = (a + 1..b).max_by(|&x, &y| line(x).total_cmp(&line(y))) else {
                continue;
            };
            if line(far) > KNOT_SLACK {
                keep.push(far);
                todo.push((a, far));
                todo.push((far, b));
            }
        }
        keep.sort_unstable();
        let (first, last) = (p[0], p[p.len() - 1]);
        let mean = (last.1 - first.1) / (last.0 - first.0).max(1) as f64;
        let mut out = Vec::with_capacity(frames + 1);
        let mut k = 0;
        for n in 0..=frames {
            while k + 2 < keep.len() && n >= p[keep[k + 1]].0 {
                k += 1;
            }
            let (a, b) = (p[keep[k]], p[keep[k + 1]]);
            out.push(if n < first.0 {
                first.1 - (first.0 - n) as f64 * mean
            } else if n > last.0 {
                last.1 + (n - last.0) as f64 * mean
            } else {
                a.1 + (b.1 - a.1) * (n - a.0) as f64 / (b.0 - a.0).max(1) as f64
            });
        }
        let start = out[0];
        out.iter_mut().for_each(|t| *t -= start);
        out
    }
}

/// The standard rates a measurement allows, closest first.
fn fits(m: Measured) -> Vec<FrameRate> {
    let off = |r: &FrameRate| (r.fps() / m.fps - 1.0).abs();
    let mut out: Vec<FrameRate> = STANDARD
        .iter()
        .filter_map(|&(n, d)| FrameRate::new(n, d))
        .filter(|r| off(r) <= m.error)
        .collect();
    out.sort_by(|a, b| off(a).total_cmp(&off(b)));
    out
}

/// The frame rate and the sample rate of AAC sound when neither is known. `m` was measured as if
/// the sound had `assumed` samples a second. Recordings have 48 000 or 44 100; a pair is taken
/// only when every fitting frame rate goes with the same sample rate.
pub fn joint(m: Measured, assumed: u32) -> Option<(u32, Vec<FrameRate>)> {
    let mut found: Vec<(u32, Vec<FrameRate>)> = [48_000u32, 44_100]
        .into_iter()
        .map(|rate| {
            let fps = m.fps * rate as f64 / assumed as f64;
            (rate, fits(Measured { fps, ..m }))
        })
        .filter(|(_, f)| !f.is_empty())
        .collect();
    (found.len() == 1).then(|| found.remove(0))
}

/// What is known about the rate besides the sound.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// The rate the rebuild would use, and what it rests on. `None`: nothing speaks for it.
    pub current: Option<LikelyRate>,
    /// The rate the recording's own video stream states.
    pub stated: Option<FrameRate>,
    /// The frames of that clip vary in length.
    pub varies: bool,
    /// Rates of healthy clips beside the recording with the same picture, most frequent first.
    pub nearby: Vec<FrameRate>,
}

/// The rate to use and every rate that something speaks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decision {
    /// `None`: keep the clip's or profile's.
    pub rate: Option<FrameRate>,
    /// Best first; the rate in use is the first one when anything speaks for it.
    pub likely: Vec<LikelyRate>,
    /// The rate in use is more than a guess: the sound agrees with it, or there is no sound to
    /// ask and the recording or a healthy clip names it.
    pub sure: bool,
}

/// Whether the sound rules out `r`.
fn against(m: Measured, r: FrameRate) -> bool {
    let ratio = r.fps() / m.fps;
    let off = (ratio - 1.0).abs();
    off > m.error + DOUBT && (m.error <= ROUGH || ratio.max(1.0 / ratio) >= FAR)
}

/// Picks the rate from the sound first, then what the recording says, then healthy clips.
pub fn decide(measured: Option<Measured>, known: &Known) -> Decision {
    let same = |a: FrameRate, b: FrameRate| (a.fps() - b.fps()).abs() < 0.005;
    let others = known.nearby.iter().map(|&rate| LikelyRate {
        rate,
        basis: RateBasis::Clip,
    });
    // Without the sound: the recording's own word, then the clips beside it, then the profile.
    let mut order: Vec<LikelyRate> = known
        .stated
        .map(|rate| LikelyRate {
            rate,
            basis: RateBasis::Recording,
        })
        .into_iter()
        .collect();
    match known.current {
        Some(c) if matches!(c.basis, RateBasis::Recording | RateBasis::Clip) => {
            order.push(c);
            order.extend(others);
        }
        c => {
            order.extend(others);
            order.extend(c);
        }
    }
    let mut first: Vec<LikelyRate> = Vec::new();
    let mut odd = false;
    if let Some(m) = measured {
        let sound = |rate| LikelyRate {
            rate,
            basis: RateBasis::Sound,
        };
        let off = |r: FrameRate| (r.fps() / m.fps - 1.0).abs();
        let mut fit = fits(m);
        // Two rates can fit (29.97 and 30): the one something else speaks for goes first.
        fit.sort_by_key(|r| {
            order
                .iter()
                .position(|o| same(o.rate, *r))
                .unwrap_or(usize::MAX)
        });
        // A known rate that is no standard one (a phone's mean) can fit too.
        let agrees = order.iter().find(|o| off(o.rate) <= m.error).copied();
        if let Some(a) = agrees {
            first.push(a);
        } else if m.error <= EXACT || order.iter().all(|o| against(m, o.rate)) {
            if fit.is_empty() && m.error <= GOOD && (known.varies || order.is_empty()) {
                // Frames of varying length: their mean keeps the sound in step.
                fit.extend(fraction(m.fps));
                odd = !known.varies;
            }
            // A rough measurement allows many rates. Cameras offer a rate together with its half
            // and its double: those go first.
            if let Some(known) = order.first().filter(|_| m.error > ROUGH) {
                let octave = |r: &FrameRate| {
                    let steps = (r.fps() / known.rate.fps()).log2();
                    (steps - steps.round()).abs()
                };
                fit.sort_by(|a, b| octave(a).total_cmp(&octave(b)));
            }
        } else {
            fit.clear();
        }
        first.extend(fit.into_iter().map(sound));
    }
    first.extend(order);
    let mut likely: Vec<LikelyRate> = Vec::new();
    for l in first {
        if !likely.iter().any(|k| same(k.rate, l.rate)) {
            likely.push(l);
        }
    }
    let current = known.current.map(|c| c.rate);
    let sure = likely.first().is_some_and(|l| match measured {
        // An odd rate that only the sound speaks for can also mean that the sound was misread.
        Some(_) if odd && l.basis == RateBasis::Sound => false,
        Some(m) => {
            let named = matches!(l.basis, RateBasis::Recording | RateBasis::Clip);
            (l.rate.fps() / m.fps - 1.0).abs() <= m.error && (named || m.error <= GOOD)
        }
        None => match l.basis {
            RateBasis::Recording => true,
            // Clips of several rates beside the recording leave it open.
            RateBasis::Clip => likely.iter().filter(|k| k.basis == RateBasis::Clip).count() == 1,
            _ => false,
        },
    });
    Decision {
        sure,
        rate: likely
            .first()
            .map(|l| l.rate)
            .filter(|&r| current.is_none_or(|c| !same(c, r))),
        likely,
    }
}

/// Rates of healthy clips beside the recording that have the same codec and picture size, most
/// frequent first.
pub fn nearby(clips: &[PathBuf], like: &RefTrack) -> Vec<FrameRate> {
    let size = |t: &RefTrack| t.video.as_ref().map(|v| (v.width, v.height));
    let mut found: Vec<(FrameRate, usize)> = Vec::new();
    for r in clips
        .iter()
        .take(NEARBY)
        .filter_map(|p| Reference::open(p).ok())
    {
        let Some(t) = r.video_track() else { continue };
        if t.codec != like.codec || size(t) != size(like) || reference_varies(t) {
            continue;
        }
        let Some(rate) = rate_of(t) else { continue };
        match found.iter_mut().find(|f| f.0 == rate) {
            Some(f) => f.1 += 1,
            None => found.push((rate, 1)),
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.1));
    found.into_iter().map(|f| f.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::generic::ScannedSample;

    /// `seconds` of recording: half a second of frames, then the 48 kHz sound of that time in
    /// whole AAC frames, `ahead` seconds early.
    fn scan(fps: f64, seconds: u32, ahead: f64) -> ScanOutput {
        let mut out = ScanOutput::default();
        let (mut v, mut a, mut offset) = (0u64, 0u64, 0u64);
        let mut put = |track: usize, size: u32| {
            out.samples.push(ScannedSample {
                track,
                offset,
                size,
                keyframe: false,
                time_hint: None,
            });
            offset += size as u64;
        };
        for half in 1..=seconds * 2 {
            let t = half as f64 * 0.5;
            while (a as f64) * 1024.0 / 48000.0 < t + ahead {
                put(1, 300);
                a += 1;
            }
            while (v as f64) / fps < t {
                put(0, 9000);
                v += 1;
            }
        }
        out
    }

    fn rates(l: &[LikelyRate]) -> Vec<String> {
        l.iter().map(|l| format!("{:.2}", l.rate.fps())).collect()
    }

    fn known(fps: f64, basis: RateBasis) -> Known {
        Known {
            current: Some(LikelyRate {
                rate: fraction(fps).unwrap(),
                basis,
            }),
            ..Known::default()
        }
    }

    #[test]
    fn the_sound_gives_the_frame_rate() {
        for fps in [24.0, 25.0, 30000.0 / 1001.0, 50.0, 60000.0 / 1001.0, 120.0] {
            for ahead in [0.0, 1.5] {
                let s = scan(fps, 20, ahead);
                let m = measure(&s, 0, 1, 1, |_| 1024.0 / 48000.0).unwrap();
                assert!((m.fps / fps - 1.0).abs() <= m.error, "{fps}: {m:?}");
                assert!(m.error < 0.01, "{fps}: {m:?}");
                // A profile at another rate does not win against it.
                let wrong = if fps < 40.0 { 60.0 } else { 30.0 };
                let d = decide(Some(m), &known(wrong, RateBasis::Profile));
                let got = d.rate.unwrap().fps();
                assert!((got / fps - 1.0).abs() < 0.0011, "{fps}: {got}");
                assert_eq!(d.likely[0].basis, RateBasis::Sound);
            }
        }
        // Ten minutes tell 29.97 from 30.
        let s = scan(30000.0 / 1001.0, 600, 0.0);
        let m = measure(&s, 0, 1, 1, |_| 1024.0 / 48000.0).unwrap();
        let d = decide(Some(m), &known(30.0, RateBasis::Profile));
        assert_eq!(d.rate, FrameRate::new(30000, 1001));
    }

    /// Android's writer: stretches of a second that end with a whole frame of either kind, the
    /// track that is behind goes next.
    fn phone(fps: f64, seconds: f64) -> ScanOutput {
        let mut out = ScanOutput::default();
        let (mut v, mut a, mut offset) = (0u64, 0u64, 0u64);
        let aac = 1024.0 / 48000.0;
        while (v as f64 / fps) < seconds {
            let picture = v as f64 / fps <= a as f64 * aac;
            let (track, one, size) = if picture {
                (0, 1.0 / fps, 9000)
            } else {
                (1, aac, 300)
            };
            for _ in 0..(1.0 / one).floor() as u64 + 1 {
                out.samples.push(sample(track, offset, size));
                offset += size as u64;
                *(if picture { &mut v } else { &mut a }) += 1;
            }
        }
        out
    }

    #[test]
    fn a_phone_that_writes_a_second_at_a_time_keeps_its_rate() {
        for seconds in [7.0, 20.0, 60.0] {
            for (fps, other) in [(30.0, 60.0), (60.0, 30.0)] {
                let s = phone(fps, seconds);
                let m = measure(&s, 0, 1, 1, |_| 1024.0 / 48000.0);
                // The profile is right: it stays, also when the line says 30.9.
                let d = decide(m, &known(fps, RateBasis::Profile));
                assert_eq!(d.rate, None, "{fps} for {seconds} s: {m:?}");
                // A profile of a cinema camera is no longer close enough.
                if seconds > 10.0 {
                    let d = decide(m, &known(24000.0 / 1001.0, RateBasis::Profile));
                    let got = d.rate.map_or(0.0, |r| r.fps());
                    assert!((got / fps - 1.0).abs() < 0.04, "{fps}: {got} {m:?}");
                }
                // The profile has half or twice the rate.
                let d = decide(m, &known(other, RateBasis::Profile));
                let got = d.rate.expect("the sound speaks against it").fps();
                assert!((got / fps - 1.0).abs() < 0.04, "{fps}: {got} {m:?}");
            }
        }
    }

    /// A Canon clip of 2 s: half a second of sound before each 12 frames, and silence that is no
    /// sound at the start.
    /// A camera that no profile knows writes a second of uncompressed sound before each second of
    /// picture. Four are enough, and the start is one of them.
    #[test]
    fn four_seconds_of_sound_and_picture_in_turn_give_the_rate() {
        for (frames, sound, fps) in [(24, 1.001, 24.0 / 1.001), (25, 1.0, 25.0)] {
            let mut scan = ScanOutput::default();
            let mut offset = 0;
            for _ in 0..4 {
                let size = (sound * 48_000.0) as u32 * 4;
                scan.samples.push(sample(1, offset, size));
                offset += size as u64;
                for _ in 0..frames {
                    scan.samples.push(sample(0, offset, 1000));
                    offset += 1000;
                }
            }
            let m = measure(&scan, 0, 1, 1, |n| n as f64 / 192_000.0).unwrap();
            assert!((m.fps / fps - 1.0).abs() < 1e-3, "{m:?}");
            assert!((fits(m)[0].fps() / fps - 1.0).abs() < 1e-4, "{:?}", fits(m));
        }
    }

    #[test]
    fn three_even_pieces_tell_24_from_60() {
        let mut out = ScanOutput::default();
        let mut offset = 0;
        for (sound, frames) in [(4.8, 12), (0.512, 12), (0.512, 12), (0.512, 12), (0.512, 6)] {
            let size = (sound * 48_000.0) as u32 * 4;
            out.samples.push(sample(1, offset, size));
            offset += size as u64;
            for _ in 0..frames {
                out.samples.push(sample(0, offset, 700_000));
                offset += 700_000;
            }
        }
        let m = measure(&out, 0, 1, 1, |size| size as f64 / 192_000.0).unwrap();
        assert!((m.fps / 24.0 - 1.0).abs() <= m.error, "{m:?}");
        let d = decide(Some(m), &known(60000.0 / 1001.0, RateBasis::Profile));
        assert!((d.rate.unwrap().fps() / 24.0 - 1.0).abs() < 0.002, "{d:?}");
        assert!(!d.sure);
    }

    /// Frames before and seconds of sound before each stretch of sound, from a real phone: it
    /// wrote two stretches of sound in a row once, to catch up.
    #[test]
    fn a_writer_that_catches_up_once_keeps_its_rate() {
        let mut out = ScanOutput::default();
        let mut offset = 0;
        for (v, a) in [
            (33, 96),
            (61, 47),
            (30, 47),
            (31, 94),
            (60, 94),
            (60, 94),
            (60, 47),
            (30, 47),
            (31, 94),
            (31, 47),
            (31, 47),
            (31, 47),
        ] {
            for (track, n, size) in [(0, v, 9000), (1, a, 340)] {
                for _ in 0..n {
                    out.samples.push(sample(track, offset, size));
                    offset += size as u64;
                }
            }
        }
        let m = measure(&out, 0, 1, 1, |_| 1024.0 / 48000.0).unwrap();
        assert!(
            (m.fps / 30.0 - 1.0).abs() <= m.error && m.error < 0.06,
            "{m:?}"
        );
        let d = decide(Some(m), &known(24000.0 / 1001.0, RateBasis::Profile));
        assert!((d.rate.unwrap().fps() / 30.0 - 1.0).abs() < 0.002, "{d:?}");
        assert!(!d.sure);
    }

    /// A hole ends a stretch of sound; the sound behind it says nothing about the frames before.
    #[test]
    fn a_hole_before_sound_does_not_bend_the_line() {
        let mut s = phone(30.0, 40.0);
        let frames = s.samples.iter_mut().filter(|s| s.track == 0);
        for (n, f) in frames.enumerate() {
            f.time_hint = Some(n as i64);
        }
        // Two seconds are gone; what follows starts with sound.
        let sound = |s: &ScannedSample| s.track == 1;
        let from = s.samples.len() / 2;
        let to = from + 160;
        let to = to
            + s.samples[to..]
                .windows(2)
                .position(|w| !sound(&w[0]) && sound(&w[1]))
                .unwrap()
            + 1;
        s.samples.drain(from..to);
        let m = measure(&s, 0, 1, 1, |_| 1024.0 / 48000.0).unwrap();
        assert!(
            (m.fps / 30.0 - 1.0).abs() < 0.04 && m.error < ROUGH,
            "{m:?}"
        );
        let d = decide(Some(m), &known(24000.0 / 1001.0, RateBasis::Profile));
        assert!((d.rate.unwrap().fps() / 30.0 - 1.0).abs() < 0.002);
    }

    /// A few seconds hold too few pieces for a line, but 30 and 60 are still far apart.
    #[test]
    fn a_few_seconds_tell_30_from_60() {
        let mut decided = 0;
        for seconds in [3.2, 3.7, 4.4, 5.0, 5.7, 6.5] {
            for (fps, other) in [(30.0, 60.0), (60.0, 30.0), (30.0, 59.4), (60.0, 28.3)] {
                let s = phone(fps, seconds);
                let m = measure(&s, 0, 1, 1, |_| 1024.0 / 48000.0);
                let d = decide(m, &known(fps, RateBasis::Profile));
                assert_eq!(d.rate, None, "{fps} for {seconds} s: {m:?}");
                // Never a third rate, and never called sure.
                let d = decide(m, &known(other, RateBasis::Profile));
                assert!(!d.sure);
                if let Some(got) = d.rate {
                    assert!((got.fps() / fps - 1.0).abs() < 0.04, "{fps}: {got:?} {m:?}");
                    decided += 1;
                }
            }
        }
        assert!(decided >= 18, "{decided} of 24");
        // Bytes that no track explains may be sound: nothing is concluded then.
        let mut s = phone(30.0, 5.0);
        for (i, f) in s.samples.iter_mut().enumerate() {
            f.offset += i as u64 * 400;
        }
        assert_eq!(measure(&s, 0, 1, 1, |_| 1024.0 / 48000.0), None);
    }

    #[test]
    fn a_jump_in_the_picture_count_is_a_loss_only_where_bytes_are_missing() {
        let mut s = scan(25.0, 20, 0.0);
        let frames = s.samples.iter_mut().filter(|s| s.track == 0);
        for (n, f) in frames.enumerate() {
            f.time_hint = Some(n as i64 * 7 % 90);
        }
        let seconds = |_| 1024.0 / 48000.0;
        let m = measure(&s, 0, 1, 1, seconds).unwrap();
        assert!((m.fps - 25.0).abs() < 0.2, "{m:?}");
        for (i, f) in s.samples.iter_mut().enumerate() {
            f.offset += i as u64 * 8;
        }
        assert_eq!(measure(&s, 0, 1, 1, seconds), None);
    }

    #[test]
    fn sound_between_the_frames_gives_each_frame_its_time() {
        // 30 frames a second with a pause of 0.7 s every 3 s, and sound in packets of 20 ms.
        let truth: Vec<f64> = (0..400)
            .scan(0.0, |t, i| {
                let at = *t;
                *t += if i % 70 == 69 { 0.7 } else { 1.0 / 30.0 };
                Some(at)
            })
            .collect();
        let mut out = ScanOutput::default();
        let (mut sound, mut offset) = (0.0, 0u64);
        for &t in &truth {
            while sound < t {
                sound += 0.02;
                offset += 100;
                out.samples.push(sample(1, offset, 100));
            }
            offset += 9000;
            out.samples.push(sample(0, offset, 9000));
        }
        let k = knots(&out, 0, 1, 1, |_| 0.02).unwrap();
        assert!(k.fine());
        let fps = 400.0 / truth[399];
        assert!(k.off(fps) > 0.2, "{}", k.off(fps));
        let got = k.times(400);
        assert_eq!(got.len(), 401);
        assert!(got.windows(2).all(|w| w[1] > w[0]), "time runs forward");
        for (a, b) in got.iter().zip(&truth) {
            assert!((a - b).abs() < 0.08, "{a} for {b}");
        }
        // A second of sound at a time says where the sound is, not where a frame is.
        let k = knots(&scan(30.0, 20, 0.0), 0, 1, 1, |_| 1024.0 / 48000.0).unwrap();
        assert!(!k.fine());
        assert!(k.off(30.0) < 0.05, "{}", k.off(30.0));
        // Frames are lost between two others.
        let video = out.samples.iter_mut().filter(|s| s.track == 0);
        for (n, s) in video.enumerate() {
            s.time_hint = Some(n as i64 + if n > 200 { 5 } else { 0 });
        }
        assert_eq!(knots(&out, 0, 1, 1, |_| 0.02), None);
    }

    fn sample(track: usize, offset: u64, size: u32) -> ScannedSample {
        ScannedSample {
            track,
            offset,
            size,
            keyframe: false,
            time_hint: None,
        }
    }

    #[test]
    fn a_short_recording_lists_both_rates_it_cannot_tell_apart() {
        let s = scan(30000.0 / 1001.0, 20, 0.0);
        let m = measure(&s, 0, 1, 1, |_| 1024.0 / 48000.0).unwrap();
        let d = decide(Some(m), &known(30.0, RateBasis::Clip));
        assert_eq!(d.rate, None, "the clip's 30 fits and stays");
        assert_eq!(rates(&d.likely), ["30.00", "29.97"]);
        assert_eq!(d.likely[0].basis, RateBasis::Clip);
        assert_eq!(d.likely[1].basis, RateBasis::Sound);
    }

    #[test]
    fn without_sound_the_clips_beside_it_come_before_the_profile() {
        assert_eq!(measure(&scan(25.0, 1, 0.0), 0, 1, 1, |_| 0.02), None);
        let mut k = known(30.0, RateBasis::Profile);
        k.nearby = vec![fraction(25.0).unwrap(), fraction(50.0).unwrap()];
        let d = decide(None, &k);
        assert_eq!(d.rate, FrameRate::new(25, 1));
        assert_eq!(rates(&d.likely), ["25.00", "50.00", "30.00"]);
        // The recording's own word comes first.
        k.stated = fraction(24.0);
        assert_eq!(decide(None, &k).rate, FrameRate::new(24, 1));
        k.stated = None;
        k.current.as_mut().unwrap().basis = RateBasis::Recording;
        assert_eq!(decide(None, &k).rate, None);
        // Nothing speaks for any rate: nothing is claimed.
        assert_eq!(decide(None, &Known::default()), Decision::default());
    }

    #[test]
    fn a_varying_rate_keeps_its_mean_and_a_steady_clip_is_not_doubted_for_it() {
        let m = Measured {
            fps: 27.3,
            error: 0.003,
        };
        let mut k = known(29.4, RateBasis::Clip);
        assert_eq!(decide(Some(m), &k).rate, None);
        k.varies = true;
        assert_eq!(decide(Some(m), &k).rate, FrameRate::new(27300, 1000));
    }

    #[test]
    fn lost_frames_end_a_run() {
        let mut s = scan(25.0, 40, 0.0);
        // A hole of 100 frames after 20 s, found frames numbered with it.
        let frames = s.samples.iter_mut().filter(|x| x.track == 0);
        for (n, x) in frames.enumerate() {
            let n = n as i64;
            x.time_hint = Some((n + if n >= 500 { 100 } else { 0 }) * 40);
        }
        let m = measure(&s, 0, 1, 40, |_| 1024.0 / 48000.0).unwrap();
        assert!((m.fps / 25.0 - 1.0).abs() <= m.error);
    }

    #[test]
    fn two_unknown_rates_count_only_as_one_clear_pair() {
        let m = |fps| Measured { fps, error: 0.004 };
        // 25 frames a second with 44.1 kHz sound, measured as 48 kHz.
        let (rate, fps) = joint(m(25.0 * 48000.0 / 44100.0), 48_000).unwrap();
        assert_eq!((rate, fps), (44_100, vec![FrameRate::new(25, 1).unwrap()]));
        let (rate, fps) = joint(m(30.0), 48_000).unwrap();
        assert_eq!((rate, fps.len()), (48_000, 2));
        assert_eq!(joint(m(27.9), 48_000), None);
    }
}
