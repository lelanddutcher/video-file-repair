//! A fragmented MP4 whose first index (`moov`) is gone.
//!
//! Such a file has a small index (`moof`) in front of every stretch of media: the place, size,
//! length and kind of every sample. Only the first index says how to decode them. So nothing has to be
//! searched for: the decoder settings come from a healthy clip, from the stream itself or from a
//! built-in profile, as for any file without an index ([`super::settings`]), and everything else from
//! the fragments.
//!
//! What the first index also held and the fragments do not repeat:
//!
//! - which track is the picture. The data tells: its samples must read as the settings say.
//! - the ticks in a second of each track. Compressed sound has a fixed number of samples in a frame, so
//!   its sample rate is its clock; the picture lasts as long as the sound.

use std::collections::HashMap;
use std::path::Path;

use crate::diagnose::{Diagnosis, datacheck};
use crate::error::{Error, Result};
use crate::ffmpeg;
use crate::mp4::atom::{Atom, TopBox};
use crate::mp4::bytes::PutBe;
use crate::mp4::flatten::{self, Samples};
use crate::mp4::fragment;
use crate::mp4::reference::{RefTrack, Reference, TrackKind};
use crate::mp4::tables::{self, MP4_EPOCH_OFFSET, TimedHeader};
use crate::mp4::{remux, synth};
use crate::read_at::{FileSource, ReadAt};

use super::generic::FrameTiming;
use super::report::broken_all_over;
use super::settings::{Settings, SettingsKind, no_settings};
use super::{Context, Loss, LossKind, Outcome, PipelineEvent, StrategyId};

/// Tracks may differ this much in length and still have the clock of the settings.
const SAME_LENGTH: f64 = 0.03;

/// One track of the recording: its id in the fragments, the track of the settings that reads it,
/// and its ticks in a second.
struct Match {
    id: u32,
    track: usize,
    timescale: u32,
}

pub(super) fn rebuild(
    id: StrategyId,
    d: &Diagnosis,
    ctx: &Context,
    settings: &Settings,
    out: &Path,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<Outcome> {
    let fail =
        |e: String| Error::Unsupported(format!("the fragments cannot be put in one index: {e}"));
    let io = |e| Error::io(format!("cannot read {}", d.path.display()), e);
    let src = FileSource::open(&d.path)
        .map_err(|e| Error::io(format!("cannot open {}", d.path.display()), e))?;
    events(&PipelineEvent::Phase {
        strategy: id,
        message: format!(
            "reading the index of every fragment, with {}",
            settings.source.description
        ),
    });
    let r = &settings.reference;
    let first = d
        .mp4
        .as_ref()
        .and_then(|m| m.boxes.iter().find(|b| b.kind.0 == *b"moof"))
        .map_or(0, |b| b.offset);
    let boxes = flatten::all_boxes_from(&src, first).map_err(io)?;
    let mut found = flatten::listed(&src, None, &boxes).map_err(fail)?;
    // Some programs write the usual length of a sample only in the first index.
    let lengths = lost_lengths(&src, &boxes);
    if !lengths.is_empty() {
        let moov = Atom::container(b"moov", vec![defaults(&lengths)]);
        found = flatten::listed(&src, Some(&moov), &boxes).map_err(fail)?;
    }
    let matches = matches(&src, &found, r)?;
    let time = settings.creation_time.unwrap_or_else(|| {
        std::fs::metadata(&d.path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_secs() + MP4_EPOCH_OFFSET)
    });
    let moov = first_index(r, &matches, &lengths, time).map_err(fail)?;
    let flat = flatten::flatten_apart(&src, &moov, &boxes).map_err(fail)?;
    let tables: Vec<_> = remux::read_tracks(&flat.moov, src.size())
        .into_iter()
        .flatten()
        .collect();
    let zeros = d.mp4.as_ref().and_then(|m| m.lost_start);
    // A fragment whose own index is whole lies behind the lost start, with all its samples.
    let check = datacheck::check_for(&src, &flat.moov, &tables, src.size(), None);

    // Fragments count from the start of the recording, so the first one says how much is lost before
    // it. A piece cut out of a longer stream counts from the start of that: nothing is lost there.
    let mut starts = flat.starts.clone();
    let begins = starts.iter().map(|s| s.1).fold(f64::MAX, f64::min);
    if zeros.is_none() || begins > could_hold(first, &tables, src.size()) {
        starts.iter_mut().for_each(|s| s.1 -= begins);
    }
    let plan = remux::plan_remux_from_first_picture(
        &src,
        Some(synth::plain_ftyp(false)),
        &flat.moov,
        src.size(),
        &check.damaged,
        &starts,
    )
    .map_err(fail)?;
    let lost: Vec<[f64; 2]> = flat.lost.iter().map(|&(a, b)| [a, b]).collect();
    let frames = plan.video_frames_kept as u64;
    let mut c =
        super::strategies::write_plan(id, plan, &src, &check.damaged, &lost, ctx, out, events)?;
    // The best of the built-in settings can still be wrong, and nothing else is left to try. Say what
    // is needed rather than write a broken film.
    let guessed = settings.source.kind == SettingsKind::BuiltinProfile;
    if guessed && ctx.decode && frames > 0 {
        let seconds = c.expected.seconds.unwrap_or(0.0);
        let played = ffmpeg::decode_check_until(out, seconds, false, Some(&ctx.cancel));
        if played.is_some_and(|p| p.open_failed || broken_all_over(p.damage, frames)) {
            return Err(no_settings());
        }
    }
    for (id, s) in &found {
        if !s.sizes.is_empty() && !matches.iter().any(|m| m.id == *id) {
            c.losses.push(
                Loss::new(
                    None,
                    "One track other than the picture was left out: the settings do not say what \
                     it is.",
                )
                .kind(LossKind::Track),
            );
        }
    }
    if let Some(m) = settings.tones.sentence() {
        c.losses.push(Loss::new(None, m).kind(LossKind::Tones));
    }
    c.notes.extend(settings.notes.iter().cloned());
    c.notes.push(format!(
        "codec settings from {}; places and times of the samples from the {} fragments",
        settings.source.description,
        boxes.iter().filter(|b| b.kind.0 == *b"moof").count()
    ));
    c.expected.basis = "samples listed in the file's fragments".into();
    c.expected.clip_decodes = settings.clip_decodes;
    c.settings = Some(Box::new(settings.source.clone()));
    c.timing = Some(Box::new(FrameTiming::Headers { frames, of: frames }));
    Ok(Outcome::Candidate(c))
}

/// The usual length of a sample of each track whose fragments do not say it, in ticks of the track: the
/// time from one fragment to the next, shared out to its samples.
fn lost_lengths<R: ReadAt + ?Sized>(src: &R, boxes: &[TopBox]) -> Vec<(u32, u32)> {
    // Track, lengths seen, and time and samples of the last fragment.
    type Seen = (u32, Vec<u32>, Option<(u64, u64)>);
    const ENOUGH: usize = 200;
    let mut tracks: Vec<Seen> = Vec::new();
    for b in boxes.iter().filter(|b| b.kind.0 == *b"moof").take(ENOUGH) {
        let size = b.size.saturating_sub(b.header_len).min(64 << 20);
        let Ok(bytes) = src.read_vec(b.offset + b.header_len, size as usize) else {
            continue;
        };
        for tf in fragment::parse_moof(&bytes, &Vec::new()).unwrap_or_default() {
            let samples = || tf.runs.iter().flat_map(|r| &r.samples);
            if samples().next().is_none() || samples().any(|s| s.duration > 0) {
                continue;
            }
            let i = match tracks.iter().position(|t| t.0 == tf.track_id) {
                Some(i) => i,
                None => {
                    tracks.push((tf.track_id, Vec::new(), None));
                    tracks.len() - 1
                }
            };
            let Some(at) = tf.decode_time else { continue };
            let t = &mut tracks[i];
            if let Some((from, n)) = t.2.filter(|l| l.0 < at) {
                t.1.push(((at - from) as f64 / n as f64).round().min(u32::MAX as f64) as u32);
            }
            t.2 = Some((at, samples().count() as u64));
        }
    }
    (tracks.into_iter())
        .map(|(id, lengths, _)| (id, usual(&lengths)))
        .collect()
}

/// An `mvex` box with the usual length of a sample of each track.
fn defaults(lengths: &[(u32, u32)]) -> Atom {
    let trex = |&(id, length): &(u32, u32)| {
        let mut p = Vec::new();
        for v in [0, id, 1, length, 0, 0] {
            p.put_u32(v);
        }
        Atom::leaf(b"trex", p)
    };
    Atom::container(b"mvex", lengths.iter().map(trex).collect())
}

/// Generous upper limit, in seconds, for what the first `bytes` of the file can have held.
fn could_hold(bytes: u64, tracks: &[remux::TrackTables], size: u64) -> f64 {
    let seconds = tracks
        .iter()
        .map(|t| t.seconds_of(t.len()))
        .fold(0.0, f64::max);
    let rate = size.saturating_sub(bytes).max(1) as f64 / seconds.max(0.1);
    5.0 + 5.0 * bytes as f64 / rate
}

/// Finds the settings' track for each track of the fragments, and its clock. The picture comes first.
fn matches<R: ReadAt + ?Sized>(
    src: &R,
    found: &HashMap<u32, Samples>,
    r: &Reference,
) -> Result<Vec<Match>> {
    let video = r
        .tracks
        .iter()
        .position(|t| t.kind == TrackKind::Video)
        .ok_or_else(|| Error::Unsupported("the healthy clip has no video track".into()))?;
    let vt = &r.tracks[video];
    let bytes = |s: &Samples| s.sizes.iter().map(|&n| n as u64).sum::<u64>();
    let mut ids: Vec<u32> = found
        .iter()
        .filter(|(_, s)| !s.sizes.is_empty())
        .map(|(id, _)| *id)
        .collect();
    ids.sort_unstable();
    let reads = |id: u32| datacheck::try_some(src, vt.codec, r.trak(vt), &found[&id].places());
    let picture = match ids.first().and_then(|&id| reads(id)) {
        // A codec that cannot be checked: the track with the clip's number, else the largest.
        None => ids
            .iter()
            .copied()
            .find(|&id| id == vt.track_id)
            .or_else(|| ids.iter().copied().max_by_key(|id| bytes(&found[id]))),
        Some(_) => ids
            .iter()
            .copied()
            .filter(|&id| reads(id).is_some_and(|(good, tried)| good > 0 && good * 2 >= tried))
            .max_by_key(|id| bytes(&found[id])),
    };
    let picture = picture.ok_or_else(|| {
        Error::Unsupported(
            "The settings do not fit: no track of this recording holds such pictures. Use a healthy \
             clip from the same camera or app with the same settings."
                .into(),
        )
    })?;

    // The sound: each frame lasts as long as the settings say, in ticks of its sample rate.
    let usual = |s: &Samples| usual(&s.durations);
    // Tracks with the number they have in the settings come first, then the larger ones.
    ids.sort_by_key(|id| {
        let same = (r.tracks.iter()).any(|t| t.track_id == *id && t.kind != TrackKind::Video);
        (!same, std::cmp::Reverse(bytes(&found[id])))
    });
    let mut out: Vec<Match> = Vec::new();
    let mut seconds = None;
    for &id in ids.iter().filter(|&&id| id != picture) {
        let s = &found[&id];
        let free = |i: usize| !out.iter().any(|m| m.track == i);
        let fits = |i: usize, t: &RefTrack| {
            free(i)
                && matches!(t.kind, TrackKind::CompressedAudio | TrackKind::PcmAudio)
                && t.sample_delta > 0
                && (t.codec.0 != *b"mp4a" || is_aac(src, &s.places()))
        };
        let track = (r.tracks.iter().enumerate())
            .filter(|(i, t)| fits(*i, t))
            .min_by_key(|(_, t)| t.track_id != id)
            .map(|(i, _)| i);
        let Some(track) = track else { continue };
        let t = &r.tracks[track];
        // Without any length (a single fragment), the clock of the settings is the best there is.
        let (ticks, time) = match usual(s) {
            0 => (1.0, s.sizes.len() as f64 * t.sample_delta as f64),
            n => (n as f64 / t.sample_delta as f64, s.time as f64),
        };
        let timescale = (t.timescale as f64 * ticks).round().max(1.0) as u32;
        if seconds.is_none() {
            seconds = Some(time / timescale as f64);
        }
        out.push(Match {
            id,
            track,
            timescale,
        });
    }
    let timescale = picture_clock(&found[&picture], vt, seconds);
    out.insert(
        0,
        Match {
            id: picture,
            track: video,
            timescale,
        },
    );
    Ok(out)
}

/// Whether some samples of a track can be AAC: each starts with a channel, a pair of them or data, and
/// ends with the mark of the end.
fn is_aac<R: ReadAt + ?Sized>(src: &R, places: &[(u64, u32)]) -> bool {
    let (mut good, mut tried) = (0, 0);
    for &(at, n) in places.iter().step_by(places.len().div_ceil(64).max(1)) {
        let Ok(b) = src.read_vec(at, n.min(1 << 16) as usize) else {
            continue;
        };
        tried += 1;
        good += crate::container::may_be_aac(&b) as usize;
    }
    good * 4 >= tried * 3
}

/// The most common length of a sample.
fn usual(d: &[u32]) -> u32 {
    let mut count: HashMap<u32, usize> = HashMap::new();
    for &d in d.iter().take(10_000).filter(|&&d| d > 0) {
        *count.entry(d).or_default() += 1;
    }
    count
        .into_iter()
        .max_by_key(|&(d, n)| (n, d))
        .map_or(0, |c| c.0)
}

/// Ticks in a second of the picture: those of the settings when picture and sound then last equally
/// long, else the usual clock that makes them so.
fn picture_clock(s: &Samples, t: &RefTrack, sound: Option<f64>) -> u32 {
    // Without any length of its own, the track gets the one of the settings.
    let (step, time) = match usual(&s.durations) {
        0 => (t.sample_delta, s.sizes.len() as u64 * t.sample_delta as u64),
        n => (n, s.time),
    };
    let off = |scale: f64, seconds: f64| (time as f64 / scale / seconds - 1.0).abs();
    match sound.filter(|&s| s > 0.5) {
        Some(seconds) => {
            if off(t.timescale as f64, seconds) <= SAME_LENGTH {
                return t.timescale;
            }
            let exact = time as f64 / seconds;
            let step = step.max(1) as f64;
            [
                600, 1000, 2500, 3000, 10_000, 11_988, 12_288, 12_800, 15_360, 16_000, 19_200,
                24_000, 25_000, 30_000, 48_000, 50_000, 57_600, 60_000, 90_000, 120_000, 1_000_000,
            ]
            .into_iter()
            .filter(|&c| off(c as f64, seconds) <= SAME_LENGTH)
            // A clock that gives a rate cameras have.
            .min_by_key(|&c| (rate_error(c as f64 / step) * 1e6) as u64)
            .unwrap_or(exact.round().max(1.0) as u32)
        }
        None => {
            // The settings' rate, whatever the clock.
            let step = step as f64;
            let fps = t.timescale as f64 / t.sample_delta.max(1) as f64;
            if step == 0.0 || rate_error(t.timescale as f64 / step) < 1e-3 {
                t.timescale
            } else {
                (step * fps).round().max(1.0) as u32
            }
        }
    }
}

/// How far a frame rate is from the nearest one that cameras have (0.01: one per cent).
fn rate_error(fps: f64) -> f64 {
    [
        15.0,
        24_000.0 / 1001.0,
        24.0,
        25.0,
        30_000.0 / 1001.0,
        30.0,
        50.0,
        60_000.0 / 1001.0,
        60.0,
        100.0,
        120_000.0 / 1001.0,
        120.0,
        240.0,
    ]
    .iter()
    .map(|r| (fps / r - 1.0).abs())
    .fold(f64::MAX, f64::min)
}

/// The first index as it may have been: the tracks of the settings with the ids and clocks of the
/// recording, and no samples.
fn first_index(
    r: &Reference,
    matches: &[Match],
    lengths: &[(u32, u32)],
    time: u64,
) -> std::result::Result<Atom, String> {
    const MOVIE: u32 = 90_000;
    let mut children = vec![synth::mvhd(MOVIE, 1000)];
    let mut defaults = Vec::new();
    let clip = r.moov.child(b"mvex");
    for m in matches {
        let t = &r.tracks[m.track];
        let mut trak = r.trak(t).clone();
        // References to other tracks and the clip's own descriptions mean nothing here.
        trak.children_mut()
            .retain(|a| matches!(&a.kind.0, b"tkhd" | b"mdia"));
        let h = trak.find_mut(&[b"tkhd"]).ok_or("no tkhd")?;
        let mut v = TimedHeader::parse(h.payload().unwrap_or_default(), 8)?;
        (v.creation_time, v.modification_time, v.duration) = (time, time, 0);
        *h = Atom::leaf(b"tkhd", v.to_payload());
        synth::set_track_id(&mut trak, m.id)?;
        let h = trak.find_mut(&[b"mdia", b"mdhd"]).ok_or("no mdhd")?;
        let mut v = TimedHeader::parse(h.payload().unwrap_or_default(), 4)?;
        (v.creation_time, v.modification_time, v.duration) = (time, time, 0);
        v.middle[..4].copy_from_slice(&m.timescale.to_be_bytes());
        *h = Atom::leaf(b"mdhd", v.to_payload());
        let stbl = trak
            .find_mut(&[b"mdia", b"minf", b"stbl"])
            .ok_or("no stbl")?;
        let stsd = stbl.child(b"stsd").ok_or("no stsd")?.clone();
        *stbl = Atom::container(b"stbl", vec![stsd, tables::build_stsz(&[])]);

        // Compressed sound starts with frames that only prepare the decoder. When the first picture is
        // shown, the plan finds out.
        let clip_time = t.edit_media_time.unwrap_or(0).max(0) as f64;
        let ahead = match t.kind {
            TrackKind::Video => 0,
            _ => (clip_time * m.timescale as f64 / t.timescale.max(1) as f64).round() as i64,
        };
        if ahead > 0 {
            let edts = Atom::container(b"edts", vec![tables::build_elst(0, ahead)]);
            trak.children_mut().insert(1, edts);
        }
        children.push(trak);

        // What a sample is when a fragment does not say.
        let flags = clip
            .into_iter()
            .flat_map(Atom::children)
            .filter_map(Atom::payload)
            .find(|p| p.get(4..8) == Some(&t.track_id.to_be_bytes()[..]))
            .and_then(|p| p.get(20..24))
            .map_or(0, |f| u32::from_be_bytes(f.try_into().expect("four bytes")));
        let mut p = Vec::new();
        p.put_u32(0);
        p.put_u32(m.id);
        p.put_u32(1);
        p.put_u32(match lengths.iter().find(|l| l.0 == m.id) {
            Some((_, 0)) => t.sample_delta,
            Some(&(_, n)) => n,
            None => 0,
        });
        p.put_u32(0);
        p.put_u32(flags);
        defaults.push(Atom::leaf(b"trex", p));
    }
    children.push(Atom::container(b"mvex", defaults));
    Ok(Atom::container(b"moov", children))
}
