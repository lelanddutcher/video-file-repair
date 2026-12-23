//! Puts the rebuilt sound in step with the rebuilt picture.
//!
//! A scan finds samples, not times. Each audio track of a rebuild starts at time 0 and each
//! sample follows the one before it, so the sound is in step with the picture only when the
//! first sound found belongs at the time of the first frame found. Two things break that in
//! a cut-off or damaged recording:
//!
//! - **Sound lost at the start.** Many writers put sound ahead of the picture in the file
//!   (an iPhone writes the first 2 s of sound before the first frame, then keeps the sound
//!   about 1.5 s ahead). When the start of the file is damaged, that sound is gone and the
//!   sound found first belongs seconds later: played from 0, it runs early all the way.
//! - **Uneven ends.** At a cut, the sound written ahead of the picture runs past the last
//!   frame, or the picture runs past the last sound written.
//!
//! [`fit_audio`] measures how far ahead of the picture each sound chunk sits in the file, in
//! the reference's layout (the camera's habit) and in the scan. The difference is sound lost
//! at the start: silence takes its place, or, when the picture lost more, the sound before
//! the first frame is left out. Then every audio track is cut at the last frame, or filled
//! with silence up to it. Silence is PCM zeros or a silent AAC frame; the report says where.
//!
//! Damage in the middle takes picture and sound of different lengths. The picture stands still
//! over it ([`Hold`]), and the same measure, taken on both sides of the damage, says how much
//! sound is missing there: silence of that length keeps the sound after it in step.

use crate::mapping::{Chunk, TrackPlan};
use crate::mp4::reference::{Reference, TrackKind};
use crate::scan::layout::track_runs;

/// What [`fit_audio`] changed, in plain words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioFit {
    /// Sound that was lost or left out: `(from, to, sentence)`, in seconds of the rebuilt
    /// file. `from == 0` is sound lost at the start; otherwise it is the end that was never
    /// written.
    pub losses: Vec<(f64, f64, String)>,
    pub notes: Vec<String>,
    /// Seconds of sound found past the last picture that the camera's habit of writing sound ahead
    /// does not explain: pictures are missing, or picture data was taken for sound.
    pub excess: Option<f64>,
    /// Sound against picture length as found, before any change: the audio track that
    /// differs most from the video.
    pub raw: Option<crate::repair::RawLengths>,
}

/// Sound and picture of a scanned recording may end this far apart without a wrong rate:
/// writers keep the sound up to about 2 s ahead of the picture (an iPhone keeps 1.5 to 2 s).
const RAW_SLACK_SECONDS: f64 = 2.5;
/// Plus this share of the length.
const RAW_SLACK_SHARE: f64 = 0.01;

/// A silent AAC-LC `raw_data_block()` for one or two channels (the frames HLS packagers
/// insert for gaps). `None` for other layouts.
pub fn silent_aac(channels: u32) -> Option<&'static [u8]> {
    match channels {
        1 => Some(&[0x00, 0xc8, 0x00, 0x80, 0x23, 0x80]),
        2 => Some(&[0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80]),
        _ => None,
    }
}

/// A place where the picture stands still because the frames after it are gone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hold {
    /// The frame that stays on screen (0-based, in decode order).
    pub frame: usize,
    /// For how many frames longer than its own length.
    pub extra: u64,
    /// File range without a usable frame: the end of that frame to the start of the next one.
    pub from: u64,
    pub to: u64,
    /// Where the lost data starts.
    pub lost_at: u64,
    /// Where it lies in the rebuilt file and how long it lasts, in seconds.
    pub at: f64,
    pub seconds: f64,
    /// Seconds of silence put in place of lost sound.
    pub silence: f64,
}

/// When each frame of the rebuild starts, before any hold.
pub struct Clock {
    pub offsets: Vec<u64>,
    /// One more than there are frames: the last is the end.
    pub starts: Vec<f64>,
    /// Length of one frame.
    pub frame: f64,
}

impl Clock {
    /// Start of frame `k` with the holds before it.
    pub fn time(&self, k: usize, holds: &[Hold]) -> f64 {
        let held: u64 = holds.iter().filter(|h| h.frame < k).map(|h| h.extra).sum();
        self.starts[k.min(self.starts.len() - 1)] + held as f64 * self.frame
    }
}

/// Smallest shift worth making, and the largest believed.
const MIN_SHIFT: f64 = 0.1;
const MAX_SHIFT: f64 = 30.0;
/// The lead must be this steady (spread of the middle half) to be trusted.
const MAX_SPREAD: f64 = 0.25;

/// `(offset, samples)` runs of one track.
type Runs = Vec<(u64, u64)>;

/// How far ahead of the picture the sound sits, in seconds: for each sound chunk but the
/// first, its start time minus the time of the next picture chunk in the file. The median,
/// when at least three chunks agree within [`MAX_SPREAD`].
fn lead(audio: &Runs, audio_dur: f64, video: &Runs, video_dur: f64) -> Option<f64> {
    let mut vstart = Vec::with_capacity(video.len());
    let mut n = 0u64;
    for &(o, s) in video {
        vstart.push((o, n));
        n += s;
    }
    let mut leads = Vec::new();
    let mut a = 0u64;
    for (i, &(o, s)) in audio.iter().enumerate() {
        if i > 0 {
            let next = vstart.partition_point(|v| v.0 < o);
            if let Some(&(_, before)) = vstart.get(next) {
                leads.push(a as f64 * audio_dur - before as f64 * video_dur);
            }
        }
        a += s;
    }
    steady(leads).map(|(m, _)| m)
}

/// The median of at least three values and the spread of their middle half, when that is at
/// most [`MAX_SPREAD`].
fn steady(mut leads: Vec<f64>) -> Option<(f64, f64)> {
    if leads.len() < 3 {
        return None;
    }
    leads.sort_by(f64::total_cmp);
    let q = |f: f64| leads[((leads.len() - 1) as f64 * f).round() as usize];
    let spread = q(0.75) - q(0.25);
    (spread <= MAX_SPREAD).then(|| (q(0.5), spread))
}

/// Like [`lead`], for a rebuild: every sound chunk but the first and those inside a hold, as
/// `(offset, next frame, lead)`, with silence and holds counted.
fn leads(p: &TrackPlan, dur: f64, clock: &Clock, holds: &[Hold]) -> Vec<(u64, usize, f64)> {
    let mut out = Vec::new();
    let mut a = 0u64;
    let mut n = 0usize;
    for (i, c) in p.chunks.iter().enumerate() {
        let next = clock.offsets.partition_point(|&o| o < c.offset);
        let inside = holds.iter().any(|h| (h.from..h.to).contains(&c.offset));
        if i > 0 && !c.silence && !inside && next < clock.offsets.len() {
            out.push((c.offset, next, a as f64 * dur - clock.time(next, holds)));
        }
        let end = n + c.samples as usize;
        a += match p.steps.get(n..end) {
            Some(s) => s.iter().map(|&s| s as u64).sum(),
            None => c.samples as u64,
        };
        n = end;
    }
    out
}

/// Chunks on each side of a hold that say how far the sound is ahead there.
const NEAR: usize = 16;
/// Smallest silence put in the middle, and smallest error of a hold that the sound corrects.
const MIN_SILENCE: f64 = 0.04;
const MIN_LONGER: f64 = 0.1;

/// Seconds of sound missing at hold `hi`: how much further ahead of the picture the sound is
/// before it than after it. Negative when the picture misses more than its hold makes up for.
/// The second value is how exact that is.
fn missing_sound(
    p: &TrackPlan,
    dur: f64,
    clock: &Clock,
    holds: &[Hold],
    hi: usize,
    camera: Option<f64>,
) -> (f64, f64) {
    let h = &holds[hi];
    let start = hi.checked_sub(1).map_or(0, |i| holds[i].to);
    let end = holds.get(hi + 1).map_or(usize::MAX, |n| n.frame);
    let all = leads(p, dur, clock, holds);
    let before: Vec<f64> = all
        .iter()
        .rev()
        .filter(|l| l.0 >= start && l.1 <= h.frame)
        .take(NEAR)
        .map(|l| l.2)
        .collect();
    let after: Vec<f64> = all
        .iter()
        .filter(|l| l.0 >= h.to && l.1 <= end)
        .take(NEAR)
        .map(|l| l.2)
        .collect();
    let before = steady(before).or(camera.map(|c| (c, MIN_LONGER)));
    let few = after.first().copied();
    match (before, steady(after), few) {
        (Some((b, s)), Some((a, t)), _) => (b - a, s.max(t)),
        // Too few chunks follow to see how steady they are: a very regular file needs one.
        (Some((b, s)), None, Some(a)) if s <= MIN_SILENCE => (b - a, MIN_LONGER),
        _ => {
            // Nothing to measure: the sound found inside the hold against its length.
            let mut found = 0u64;
            for c in p.chunks.iter().filter(|c| !c.silence) {
                if (h.from..h.to).contains(&c.offset) {
                    found += c.samples as u64;
                }
            }
            let gap = h.extra as f64 * clock.frame - found as f64 * dur;
            (gap.max(0.0), MIN_LONGER)
        }
    }
}

/// Puts `n` silent samples before the first chunk that starts at or after `offset`.
fn insert_silence(p: &mut TrackPlan, offset: u64, n: u64, aac: Option<&[u8]>) -> bool {
    let Some(ci) = p
        .chunks
        .iter()
        .position(|c| !c.silence && c.offset >= offset)
    else {
        return false;
    };
    let n = n.min(u32::MAX as u64) as u32;
    if p.fixed_size == 0 {
        let at: usize = p.chunks[..ci].iter().map(|c| c.samples as usize).sum();
        let size = aac.map_or(0, |f| f.len() as u32);
        p.sizes
            .splice(at..at, std::iter::repeat_n(size, n as usize));
    }
    p.chunks.insert(
        ci,
        Chunk {
            offset: 0,
            samples: n,
            group: 0,
            silence: true,
        },
    );
    p.sample_count += n as u64;
    true
}

/// Makes the last sample before `offset` last `n` samples longer. For sound that has no silence to
/// put in (AC-3, Opus): players are silent until the next sample is due.
fn wait(p: &mut TrackPlan, offset: u64, n: u64) -> bool {
    let before: usize = p
        .chunks
        .iter()
        .take_while(|c| c.silence || c.offset < offset)
        .map(|c| c.samples as usize)
        .sum();
    if before == 0 || p.fixed_size > 0 || before >= p.sample_count as usize {
        return false;
    }
    if p.steps.is_empty() {
        p.steps = vec![1; p.sample_count as usize];
    }
    let step = &mut p.steps[before - 1];
    *step = (*step as u64 + n).min(u32::MAX as u64) as u32;
    true
}

fn ref_runs(reference: &Reference, i: usize) -> Option<Runs> {
    let runs = track_runs(reference, &reference.tracks[i]).ok()?;
    Some(runs.iter().map(|r| (r.offset, r.samples as u64)).collect())
}

/// Mean frame length of the healthy clip itself. The track's own numbers can already hold this
/// recording's frame rate.
fn clip_frame_seconds(reference: &Reference, i: usize) -> f64 {
    let index = reference.tracks[i].moov_index;
    crate::mp4::remux::read_tracks(&reference.moov, u64::MAX)
        .into_iter()
        .flatten()
        .find(|t| t.moov_index == index && !t.durations.is_empty() && t.timescale > 0)
        .map_or_else(
            || {
                let t = &reference.tracks[i];
                t.mean_delta / t.timescale.max(1) as f64
            },
            |t| {
                let sum: u64 = t.durations.iter().map(|&d| d as u64).sum();
                sum as f64 / t.samples_of(t.len()) as f64 / t.timescale as f64
            },
        )
}

/// Seconds per sample of a track (one PCM frame, or one compressed packet).
fn sample_seconds(reference: &Reference, i: usize) -> f64 {
    let t = &reference.tracks[i];
    if t.timescale == 0 {
        return 0.0;
    }
    t.sample_delta as f64 / t.timescale as f64
}

/// Puts `n` silent samples before (`front`) or after the plan's samples.
fn add_silence(p: &mut TrackPlan, n: u64, front: bool, aac: Option<&[u8]>) {
    if n == 0 {
        return;
    }
    let chunk = Chunk {
        offset: 0,
        samples: n.min(u32::MAX as u64) as u32,
        group: 0,
        silence: true,
    };
    if p.fixed_size == 0 {
        let size = aac.map_or(0, |f| f.len() as u32);
        let add = std::iter::repeat_n(size, chunk.samples as usize);
        if front {
            p.sizes.splice(0..0, add);
        } else {
            p.sizes.extend(add);
        }
    }
    if front {
        p.chunks.insert(0, chunk);
    } else {
        p.chunks.push(chunk);
    }
    p.sample_count += n;
}

/// Leaves out the first `n` samples.
fn drop_front(p: &mut TrackPlan, mut n: u64) {
    n = n.min(p.sample_count);
    let mut sizes_dropped = 0usize;
    if !p.steps.is_empty() {
        p.steps.drain(..n as usize);
    }
    while n > 0 {
        let Some(c) = p.chunks.first_mut() else { break };
        let take = (c.samples as u64).min(n);
        let bytes: u64 = if p.fixed_size > 0 {
            p.fixed_size as u64 * take
        } else {
            p.sizes[sizes_dropped..sizes_dropped + take as usize]
                .iter()
                .map(|&s| s as u64)
                .sum()
        };
        if p.fixed_size == 0 {
            sizes_dropped += take as usize;
        }
        c.samples -= take as u32;
        c.offset += bytes;
        if c.samples == 0 {
            p.chunks.remove(0);
        }
        p.sample_count -= take;
        n -= take;
    }
    if sizes_dropped > 0 {
        p.sizes.drain(..sizes_dropped);
    }
}

/// The silent AAC frame for a plan's track, and whether silence can be added to it at all.
fn padding(reference: &Reference, p: &TrackPlan) -> (Option<&'static [u8]>, bool) {
    let t = &reference.tracks[p.ref_track];
    let pcm = t.kind == TrackKind::PcmAudio;
    let aac = (!pcm && matches!(&t.codec.0, b"mp4a"))
        .then(|| t.audio.as_ref().and_then(|a| silent_aac(a.channels)))
        .flatten();
    (aac, (pcm && p.fixed_size > 0) || aac.is_some())
}

/// Aligns and fits every audio plan to the picture (see the module comment). A hold that the
/// sound shows to be too short is made longer. `in_step`: sound and picture are known to start
/// together ([`super::generic::ScanOutput::lost_pictures`]).
pub fn fit_audio(
    plans: &mut [TrackPlan],
    reference: &Reference,
    video_index: usize,
    clock: &Clock,
    holds: &mut [Hold],
    in_step: bool,
) -> AudioFit {
    let mut fit = AudioFit::default();
    let video_dur = clock.frame;
    let ref_video = ref_runs(reference, video_index);
    let ref_vdur = clip_frame_seconds(reference, video_index);
    // How far ahead the camera keeps the sound, from the healthy clip.
    let camera = |track: usize| {
        ref_video
            .as_ref()
            .zip(ref_runs(reference, track))
            .and_then(|(v, a)| lead(&a, sample_seconds(reference, track), v, ref_vdur))
    };
    let sound: Vec<usize> = plans
        .iter()
        .filter(|p| {
            matches!(
                reference.tracks[p.ref_track].kind,
                TrackKind::PcmAudio | TrackKind::CompressedAudio
            ) && p.steps.is_empty()
                && sample_seconds(reference, p.ref_track) > 0.0
                && video_dur > 0.0
        })
        .map(|p| p.ref_track)
        .collect();
    let is_sound = |p: &TrackPlan| sound.contains(&p.ref_track);
    // 0. Damage in the middle.
    for hi in 0..holds.len() {
        let mut first = true;
        for p in plans.iter_mut().filter(|p| is_sound(p)) {
            let adur = sample_seconds(reference, p.ref_track);
            let (aac, can_pad) = padding(reference, p);
            let (mut gap, mut exact) =
                missing_sound(p, adur, clock, holds, hi, camera(p.ref_track));
            if first && gap <= -MIN_LONGER.max(exact) && -gap <= MAX_SHIFT {
                holds[hi].extra += (-gap / video_dur).round() as u64;
                (gap, exact) = missing_sound(p, adur, clock, holds, hi, camera(p.ref_track));
            }
            first = false;
            let most = holds[hi].extra as f64 * video_dur + MAX_SPREAD;
            if gap >= MIN_SILENCE.max(exact) && gap <= most {
                let n = (gap / adur).round() as u64;
                let filled = if can_pad {
                    insert_silence(p, holds[hi].lost_at, n, aac)
                } else {
                    wait(p, holds[hi].lost_at, n)
                };
                if filled {
                    holds[hi].silence = holds[hi].silence.max(n as f64 * adur);
                }
            }
        }
    }
    for hi in 0..holds.len() {
        holds[hi].at = clock.time(holds[hi].frame + 1, &holds[..hi]);
        holds[hi].seconds = holds[hi].extra as f64 * video_dur;
    }
    let video_seconds = clock.time(clock.offsets.len(), holds);
    // Before anything is cut or padded: do sound and picture last about as long at this rate?
    // A wrong frame rate shows here and nowhere after the fitting below.
    fit.raw = plans
        .iter()
        .filter(|p| is_sound(p))
        .map(|p| {
            let adur = sample_seconds(reference, p.ref_track);
            crate::repair::RawLengths {
                video_seconds,
                audio_seconds: p.duration_units() as f64 * adur,
                allowed_seconds: RAW_SLACK_SECONDS + video_seconds * RAW_SLACK_SHARE + adur,
            }
        })
        .max_by(|a, b| {
            (a.audio_seconds - a.video_seconds)
                .abs()
                .total_cmp(&(b.audio_seconds - b.video_seconds).abs())
        });
    if let Some(r) = fit.raw.as_ref().filter(|r| !r.agree()) {
        fit.notes.push(format!(
            "Frame rate uncertain: the sound found lasts {:.2} s but the picture {:.2} s at the \
             rate used. The repaired file may play at the wrong speed.",
            r.audio_seconds, r.video_seconds
        ));
    }
    for p in plans.iter_mut() {
        if !is_sound(p) {
            continue;
        }
        let adur = sample_seconds(reference, p.ref_track);
        let (aac, can_pad) = padding(reference, p);
        // 1. Sound lost at the start, from the lead the camera keeps.
        let camera = camera(p.ref_track).filter(|_| !in_step);
        let seen = steady(
            leads(p, adur, clock, holds)
                .into_iter()
                .map(|l| l.2)
                .collect(),
        )
        .map(|(m, _)| m);
        if let (Some(camera), Some(seen)) = (camera, seen) {
            let shift = camera - seen;
            if (MIN_SHIFT..=MAX_SHIFT).contains(&shift) && can_pad {
                add_silence(p, (shift / adur).round() as u64, true, aac);
                fit.losses.push((
                    0.0,
                    shift,
                    format!(
                        "The first {shift:.2} s of sound were lost with the start of the file; \
                         silence takes their place so the sound stays in step with the picture."
                    ),
                ));
            } else if (MIN_SHIFT..=MAX_SHIFT).contains(&-shift) {
                drop_front(p, (-shift / adur).round() as u64);
                fit.notes.push(format!(
                    "{:.2} s of sound from before the first recovered frame were left out, so \
                     the sound stays in step with the picture",
                    -shift
                ));
            }
        }
        // 2. Ends: cut the sound at the last frame, or fill it up to it.
        let want = (video_seconds / adur).round() as u64;
        let have = p.duration_units();
        if have > want {
            // The camera is ahead by its usual lead, and by one more stretch of sound at a cut.
            let stretch = ref_runs(reference, p.ref_track)
                .and_then(|r| r.iter().map(|r| r.1).max())
                .map_or(0.0, |n| n as f64 * adur);
            let usual = match camera {
                Some(lead) => lead.max(0.0) + stretch + MAX_SPREAD,
                None => RAW_SLACK_SECONDS,
            };
            let over = (have - want) as f64 * adur - usual;
            if over > 0.0 {
                fit.excess = Some(fit.excess.unwrap_or(0.0).max(over + usual));
            }
            // A sample can last longer than one unit (see `wait`).
            let mut at = 0u64;
            let whole = p.steps.iter().take_while(|&&s| {
                at += s as u64;
                at <= want
            });
            let keep = match whole.count() as u64 {
                _ if p.steps.is_empty() => want,
                n => n,
            };
            p.truncate(keep);
        } else if have < want {
            let short = (want - have) as f64 * adur;
            if short > video_dur / 2.0 && can_pad {
                add_silence(p, want - have, false, aac);
                fit.losses.push((
                    (video_seconds - short).max(0.0),
                    video_seconds,
                    format!(
                        "The last {short:.2} s have no sound: it had not been written when the \
                         recording stopped. Silence fills it."
                    ),
                ));
            }
        }
    }
    fit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fourcc::FourCC;

    fn plan(track: usize, chunks: &[(u64, u32)], fixed: u32) -> TrackPlan {
        let n: u64 = chunks.iter().map(|c| c.1 as u64).sum();
        TrackPlan {
            ref_track: track,
            repi_type: FourCC::new(b"soun"),
            chunks: chunks
                .iter()
                .enumerate()
                .map(|(i, &(o, s))| Chunk::data(o, s, i))
                .collect(),
            fixed_size: fixed,
            sizes: if fixed == 0 {
                vec![10; n as usize]
            } else {
                Vec::new()
            },
            sample_count: n,
            steps: Vec::new(),
            ticks: Vec::new(),
        }
    }

    #[test]
    fn lead_is_the_median_of_steady_chunks() {
        // Video: 15 frames per chunk at 1/30 s; audio chunks 1.5 s ahead (after a first chunk
        // that holds the first 2 s, as an iPhone writes it).
        let video: Runs = (0..8).map(|i| (1000 + i * 1000, 15)).collect();
        let mut audio: Runs = vec![(0, 94)];
        for i in 1..8u64 {
            audio.push((1000 + i * 1000 - 100, 22));
        }
        let l = lead(&audio, 1024.0 / 48000.0, &video, 1.0 / 30.0).unwrap();
        assert!((l - 1.5).abs() < 0.2, "{l}");
    }

    #[test]
    fn silence_and_drops_keep_sizes_in_step() {
        let mut p = plan(1, &[(100, 3), (500, 2)], 0);
        add_silence(&mut p, 2, true, silent_aac(2));
        assert_eq!(p.sample_count, 7);
        assert_eq!(p.sizes, vec![9, 9, 10, 10, 10, 10, 10]);
        assert!(p.chunks[0].silence);
        let mut q = plan(1, &[(100, 3), (500, 2)], 0);
        drop_front(&mut q, 4);
        assert_eq!(q.sample_count, 1);
        assert_eq!(q.chunks.len(), 1);
        assert_eq!(q.chunks[0].offset, 510);
        assert_eq!(q.sizes.len(), 1);
        let mut r = plan(1, &[(100, 300)], 4);
        drop_front(&mut r, 100);
        assert_eq!((r.chunks[0].offset, r.chunks[0].samples), (500, 200));
    }

    #[test]
    fn sound_lost_in_the_middle_is_measured_and_filled() {
        // Ten frames of 0.1 s and one second of sound per group; the sound is 0.5 s ahead.
        // Group 5 of 10 lost its sound and seven of its frames.
        let mut offsets = Vec::new();
        let mut sound = vec![(0u64, 5u32)];
        for g in 0..10u64 {
            for f in 0..if g == 5 { 3 } else { 10 } {
                offsets.push(1000 * g + 100 + f * 10);
            }
            if g != 5 {
                sound.push((1000 * g + 800, 10));
            }
        }
        let n = offsets.len();
        let clock = Clock {
            offsets,
            starts: (0..=n).map(|i| i as f64 * 0.1).collect(),
            frame: 0.1,
        };
        let mut p = plan(1, &sound, 0);
        let hold = |extra| Hold {
            frame: 52,
            extra,
            from: 5130,
            to: 6100,
            lost_at: 5130,
            ..Hold::default()
        };
        let (gap, _) = missing_sound(&p, 0.1, &clock, &[hold(7)], 0, None);
        assert!((gap - 1.0).abs() < 1e-6, "{gap}");
        // The hold is a second too short: the sound says so.
        let mut whole = sound.clone();
        whole.insert(6, (5800, 20));
        let q = plan(1, &whole, 0);
        let (gap, _) = missing_sound(&q, 0.1, &clock, &[hold(7)], 0, None);
        assert!((gap + 1.0).abs() < 1e-6, "{gap}");
        assert!(insert_silence(&mut p, 5130, 10, silent_aac(2)));
        let (gap, _) = missing_sound(&p, 0.1, &clock, &[hold(7)], 0, None);
        assert!(gap.abs() < 1e-6, "{gap}");
        assert_eq!(p.sizes.len() as u64, p.sample_count);
        assert_eq!(p.sizes[54..66], [10, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 10]);
        // Sound that knows no silence waits instead.
        let mut w = plan(1, &sound, 0);
        assert!(wait(&mut w, 5130, 10));
        assert_eq!(w.steps[54], 11);
        assert_eq!(w.sample_count + 10, w.duration_units());
        let (gap, _) = missing_sound(&w, 0.1, &clock, &[hold(7)], 0, None);
        assert!(gap.abs() < 1e-6, "{gap}");
    }

    #[test]
    fn silent_frames_end_with_the_aac_end_element() {
        for ch in [1, 2] {
            let f = silent_aac(ch).unwrap();
            let last = *f.last().unwrap();
            assert_ne!(last, 0);
        }
        assert!(silent_aac(6).is_none());
    }
}
