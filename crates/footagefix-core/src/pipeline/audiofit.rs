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
    if leads.len() < 3 {
        return None;
    }
    leads.sort_by(f64::total_cmp);
    let q = |f: f64| leads[((leads.len() - 1) as f64 * f).round() as usize];
    (q(0.75) - q(0.25) <= MAX_SPREAD).then(|| q(0.5))
}

fn plan_runs(p: &TrackPlan) -> Runs {
    p.chunks
        .iter()
        .filter(|c| !c.silence)
        .map(|c| (c.offset, c.samples as u64))
        .collect()
}

fn ref_runs(reference: &Reference, i: usize) -> Option<Runs> {
    let runs = track_runs(reference, &reference.tracks[i]).ok()?;
    Some(runs.iter().map(|r| (r.offset, r.samples as u64)).collect())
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

/// Aligns and fits every audio plan to the video plan (see the module comment). `video_dur`
/// is the duration of one rebuilt frame in seconds. `in_step`: sound and picture are known to
/// start together ([`super::generic::ScanOutput::lost_pictures`]).
pub fn fit_audio(
    plans: &mut [TrackPlan],
    reference: &Reference,
    video_index: usize,
    video_dur: f64,
    in_step: bool,
) -> AudioFit {
    let mut fit = AudioFit::default();
    let Some(vp) = plans.iter().find(|p| p.ref_track == video_index) else {
        return fit;
    };
    let video_runs = plan_runs(vp);
    let video_seconds = match reference.tracks[video_index].timescale {
        ts if !vp.ticks.is_empty() && ts > 0 => vp.duration_ticks(0) as f64 / ts as f64,
        _ => vp.duration_units() as f64 * video_dur,
    };
    // Before anything is cut or padded: do sound and picture last about as long at this rate?
    // A wrong frame rate shows here and nowhere after the fitting below.
    fit.raw = plans
        .iter()
        .filter(|p| {
            matches!(
                reference.tracks[p.ref_track].kind,
                TrackKind::PcmAudio | TrackKind::CompressedAudio
            ) && p.steps.is_empty()
        })
        .filter_map(|p| {
            let adur = sample_seconds(reference, p.ref_track);
            (adur > 0.0 && video_dur > 0.0).then(|| crate::repair::RawLengths {
                video_seconds,
                audio_seconds: p.duration_units() as f64 * adur,
                allowed_seconds: RAW_SLACK_SECONDS + video_seconds * RAW_SLACK_SHARE + adur,
            })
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
    let ref_video = ref_runs(reference, video_index);
    let ref_vdur = {
        let t = &reference.tracks[video_index];
        if t.timescale == 0 {
            0.0
        } else {
            t.mean_delta / t.timescale as f64
        }
    };
    for p in plans.iter_mut() {
        let t = &reference.tracks[p.ref_track];
        let pcm = t.kind == TrackKind::PcmAudio;
        if !(pcm || t.kind == TrackKind::CompressedAudio) || !p.steps.is_empty() {
            continue;
        }
        let adur = sample_seconds(reference, p.ref_track);
        if adur <= 0.0 || video_dur <= 0.0 {
            continue;
        }
        let aac = (!pcm && matches!(&t.codec.0, b"mp4a"))
            .then(|| t.audio.as_ref().and_then(|a| silent_aac(a.channels)))
            .flatten();
        let can_pad = (pcm && p.fixed_size > 0) || aac.is_some();
        // 1. Sound lost at the start, from the lead the camera keeps.
        let camera = ref_video
            .as_ref()
            .filter(|_| !in_step)
            .zip(ref_runs(reference, p.ref_track))
            .and_then(|(v, a)| lead(&a, adur, v, ref_vdur));
        let seen = lead(&plan_runs(p), adur, &video_runs, video_dur);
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
            p.truncate(want);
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
    fn silent_frames_end_with_the_aac_end_element() {
        for ch in [1, 2] {
            let f = silent_aac(ch).unwrap();
            let last = *f.last().unwrap();
            assert_ne!(last, 0);
        }
        assert!(silent_aac(6).is_none());
    }
}
