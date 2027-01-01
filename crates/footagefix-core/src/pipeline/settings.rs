//! Where a rebuild without an index gets its codec settings.
//!
//! A recording cut off before its index was written holds its frames and sound, but the
//! decoder settings (H.264/HEVC parameter sets, the audio configuration, the frame rate)
//! usually lived only in the index. [`resolve`] finds them, in this order:
//!
//! 1. **The file's own provisional header.** iPhones (and AVFoundation apps) write a full
//!    `moov` as a `hoov` box into the media data a few seconds into a recording, so that a
//!    cut recording can be recovered. It describes this very recording: codec settings,
//!    sample layout, rotation and creation date. No clip knows these better. But the media data can
//!    also hold the index of another video: the header is used only when its picture settings decode
//!    the first pictures. With a chosen clip that must be shown; without one, a header that does not
//!    decode them is only one candidate of step 3.
//! 2. **The user's clip** (`--reference`): used as given. Its picture settings are tried on the
//!    first pictures ([`Settings::clip_decodes`]); when they do not fit, the pipeline also tries
//!    the steps below ([`super::generic::BuiltinScan`]) and keeps the better result.
//! 3. **A healthy clip found nearby**: the same folder, its sibling folders, and the
//!    memory card's root (the folder above `DCIM`, `PRIVATE`, ...). Every candidate is tried
//!    on the first megabytes of the broken file; the one whose settings explain the most
//!    bytes wins. Outputs of FootageFix are never used.
//! 4. **The stream's own parameter sets.** Some writers repeat the SPS/PPS before each
//!    keyframe (renders, some drones); ProRes frames carry their own picture size and rate.
//! 5. **The built-in profile bank** ([`crate::bank`]): codec settings of common camera and
//!    phone modes, tried the same way as nearby clips.
//!
//! Candidates of steps 3–5 are ranked together by how many bytes of the first megabytes
//! their settings place in a track, picture first. The first frames are then decoded: the
//! first candidate whose picture settings decode them without an error wins. When none does,
//! the best candidate keeps its sound and layout and takes picture settings that do
//! ([`super::picture`]).

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::bank;
use crate::codec::VideoCodec;
use crate::codec::bits::unescape;
use crate::codec::{avc, hevc};
use crate::container::entries;
use crate::diagnose::{Container, Diagnosis};
use crate::error::{Error, Result};
use crate::mp4::atom::{self, Atom};
use crate::mp4::reference::{Reference, TrackKind};
use crate::mp4::synth;
use crate::mp4::tables::TimedHeader;
use crate::read_at::{FileSource, ReadAt};
use crate::repair::ReferenceSource;
use crate::scan::first::{self, First};
use crate::scan::framed::FramedKind;

use super::generic::{self, ScanInput, ScanOutput, ScannedSample, TrackTemplate, UnindexedScanner};
use super::picture::{self, Frames, Picture, Run, VideoEntry};
use super::{Context, PipelineEvent, StrategyId};

/// Where the codec settings of a rebuild came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsKind {
    /// The file's own index (remux, Canon `repi`).
    OwnIndex,
    /// A healthy clip the user chose.
    UserClip,
    /// A healthy clip FootageFix found next to the file.
    AutoClip,
    /// A provisional header the camera wrote into the media data (`hoov`).
    InFileHeader,
    /// Parameter sets repeated inside the stream.
    InBand,
    /// A built-in profile of a common camera mode.
    BuiltinProfile,
}

impl SettingsKind {
    /// True when no healthy clip was needed.
    pub fn needs_no_clip(self) -> bool {
        !matches!(self, SettingsKind::UserClip | SettingsKind::AutoClip)
    }
}

/// The settings source as the report shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingsSource {
    pub kind: SettingsKind,
    /// The clip's path or the profile id.
    pub detail: String,
    /// One plain sentence.
    pub description: String,
}

/// What is known about the tones (brightness and colours) that picture settings give. A decoder does
/// not notice when they are wrong.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Tones {
    /// Nothing speaks against them.
    #[default]
    Sure,
    /// Other settings fit as well and give other tones, and nothing says which are right.
    Guess,
    /// The clip a person chose is of another camera or mode. `used`: whose picture settings took the place
    /// of the clip's, when others fit better.
    OtherClip { used: Option<String> },
}

impl Tones {
    /// The report's sentence, when there is something to say.
    pub fn sentence(&self) -> Option<String> {
        match self {
            Tones::Sure => None,
            Tones::Guess => Some(
                "The settings of several cameras fit this recording, and each gives slightly \
                 different tones. Compare the picture with another clip from this camera."
                    .into(),
            ),
            Tones::OtherClip { used: None } => Some(
                "The healthy clip is from another camera than this recording. Their picture \
                 settings can differ, so the tones may be a little off."
                    .into(),
            ),
            Tones::OtherClip { used: Some(used) } => Some(format!(
                "The picture settings of the healthy clip are not those of this recording. Those of \
                 {used} fit better and were used. Compare the picture with another clip from this \
                 camera."
            )),
        }
    }
}

/// Settings for a rebuild: a reference (real or built) plus how far to trust it.
#[derive(Clone)]
pub struct Settings {
    pub reference: Reference,
    pub source: SettingsSource,
    /// The reference's sample table describes real bytes that can be read (a healthy clip or
    /// the file's own provisional header): the scanner may learn the chunk layout from it.
    pub learn_layout: bool,
    /// The reference describes this very recording: its metadata, rotation and creation time
    /// belong in the output.
    pub own_recording: bool,
    /// Creation time from the file's own metadata (seconds since 1904).
    pub creation_time: Option<u64>,
    /// The audio was not described by any clip or profile: AAC sample rate chosen by default
    /// and corrected after the scan ([`InBandSpec::with_rate`]).
    pub inband: Option<InBandSpec>,
    /// The camera varies its frame length, as its built-in profile says.
    pub varies: bool,
    /// The sound is plain AAC that no clip or profile describes ([`other_aac`]): its sample rate
    /// is assumed.
    pub assumed_aac: bool,
    /// Whether the picture settings of the clip a person chose decode the first pictures without an
    /// error. `None`: not a chosen clip, or nothing could tell.
    pub clip_decodes: Option<bool>,
    /// Whether the settings give the right tones.
    pub tones: Tones,
    pub notes: Vec<String>,
}

/// How many bytes of the payload each candidate is tried on, first round and final round.
const PROBE_SMALL: u64 = 2 << 20;
const PROBE_FULL: u64 = 8 << 20;
/// How far the first keyframe is looked for when the probe holds none.
const PROBE_KEYFRAME: u64 = 128 << 20;
/// Frames in the first round that tell the candidates apart.
const SEVERAL: usize = 8;
/// Candidates kept for the final round.
const FINAL_ROUND: usize = 12;
/// Most candidates kept when they tie, apart from those with picture settings of their own: a
/// decode tells which of them are right, so none may be missing ([`limit_tied`]).
const MAX_TIED: usize = 48;
/// Video frames in the small file a candidate is decoded from.
const DECODE_FRAMES: usize = 6;
/// Frames that settings put together from several profiles must decode.
const LONG_RUN: usize = 40;
/// Most frames decoded to compare the pictures of settings that all fit, how many keyframes they go
/// over, and how far they are looked for.
const COMPARED_FRAMES: usize = 100;
const COMPARED_KEYS: usize = 2;
const PROBE_COMPARED: u64 = 64 << 20;
/// How far into the payload the provisional header is searched for.
const HEADER_SEARCH: u64 = 160 << 20;
/// Most clips looked at when searching nearby folders.
const MAX_NEARBY: usize = 400;

/// True when a rebuild could get settings without a clip: an in-file header, in-band
/// parameter sets or self-describing frames, or a built-in profile for the codec. Cheap: no
/// candidate is scanned.
pub fn clipless_possible(d: &Diagnosis) -> bool {
    let Ok(src) = FileSource::open(&d.path) else {
        return false;
    };
    let Some(start) = d.payload_offset else {
        return false;
    };
    if in_file_header(d, &src, start).is_some() {
        return true;
    }
    let family = payload_family(&src, start);
    if family.is_some_and(|f| matches!(f, "ProRes" | "AV1")) {
        return true;
    }
    if family.is_some() && inband_video(&src, start).is_some() {
        return true;
    }
    !bank_candidates(family).is_empty()
}

/// Finds the settings for a rebuild. `scanner` tries candidates on the first megabytes.
pub fn resolve(
    d: &Diagnosis,
    ctx: &Context,
    scanner: &Arc<dyn UnindexedScanner>,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<Settings> {
    let src = FileSource::open(&d.path)
        .map_err(|e| Error::io(format!("cannot open {}", d.path.display()), e))?;
    let start = d
        .payload_offset
        .ok_or_else(|| Error::Unsupported("no media data".into()))?;
    let chosen = matches!(ctx.reference, ReferenceSource::File(_));
    // A header that does not prove itself, kept as a candidate.
    let mut header = None;
    // "Use this clip anyway" is the person's word against everything else.
    if !ctx.repair.force_reference {
        if let Some(s) = in_file_header(d, &src, start) {
            match first_pictures_decode(&s, &src, start, scanner, ctx) {
                Some(true) => return Ok(s),
                // Nothing could tell (no ffmpeg, ProRes): the header as before, when no clip was chosen.
                None if !chosen => return Ok(s),
                _ => header = Some(s),
            }
        }
    }
    if let ReferenceSource::File(p) = &ctx.reference {
        let reference = Reference::open(p)?;
        let mut s = clip_settings(reference, p, SettingsKind::UserClip);
        if let Some((p, frames)) = clip_frames(&s, &src, start, scanner, ctx) {
            let decodes = p.decodes(&frames.stream, &ctx.cancel);
            s.clip_decodes = Some(decodes);
            if decodes {
                s = with_right_tones(s, p, &frames, &src, start, scanner, ctx);
            }
        }
        return Ok(s);
    }
    let note = |events: &mut dyn FnMut(&PipelineEvent), m: String| {
        events(&PipelineEvent::Phase {
            strategy: StrategyId::GenericScan,
            message: m,
        })
    };
    let family = payload_family(&src, start);
    let mut cands: Vec<Cand> = header.into_iter().map(|s| Cand::new(s, 0)).collect();
    let clips = match &ctx.reference {
        ReferenceSource::Dir(dir) => clips_in(dir, 3),
        ReferenceSource::Auto => nearby_clips(&d.path, &ctx.out_dir),
        _ => Vec::new(),
    };
    let kind = if matches!(ctx.reference, ReferenceSource::Dir(_)) {
        SettingsKind::UserClip
    } else {
        SettingsKind::AutoClip
    };
    let mut seen_configs: Vec<Vec<u8>> = Vec::new();
    for p in clips {
        let Ok(r) = Reference::open(&p) else { continue };
        let Some(v) = r.video_track() else { continue };
        if family.is_some_and(|f| f != family_of(v.codec)) {
            continue;
        }
        // One candidate per distinct set of sample entries: clips of one mode are alike.
        let key = entries_key(&r);
        if seen_configs.contains(&key) {
            continue;
        }
        seen_configs.push(key);
        let s = clip_settings(r, &p, kind);
        cands.push(Cand::new(s, 0));
    }
    if !cands.is_empty() {
        note(
            events,
            format!("trying {} healthy clip(s) found nearby", cands.len()),
        );
    }
    cands.extend(inband_candidates(d, &src, start, family));
    let profiles = bank_candidates(family);
    if !profiles.is_empty() {
        note(
            events,
            format!("trying {} built-in camera profile(s)", profiles.len()),
        );
    }
    cands.extend(profiles.into_iter().filter_map(profile_cand));
    if cands.is_empty() {
        return Err(no_settings());
    }
    let end = src.size();
    // Big frames (ProRes at 4K and above) need a longer probe to hold a few of them.
    let frame =
        start_of(&src, start).and_then(|b| prores_frame(&b).map(|at| be32(&b[at..]) as u64));
    let floor = frame.map_or(0, |f| (f * 4).min(128 << 20));
    let probe_end = |n: u64| start.saturating_add(n.max(floor)).min(end);
    // First round on a short prefix when there are many candidates. Every candidate that
    // ties with the best on video stays in: settings that differ only in picture size read
    // the same, and only a decode tells them apart.
    if cands.len() > FINAL_ROUND {
        for size in [PROBE_SMALL, PROBE_FULL] {
            for c in cands.iter_mut() {
                if ctx.cancelled() {
                    return Err(Error::Cancelled);
                }
                c.probe(&src, start..probe_end(size), scanner, ctx);
                c.scan = None;
            }
            cands.sort_by_key(|c| std::cmp::Reverse(c.rank_key()));
            // A first frame larger than the prefix shows nothing: the right settings then look
            // no better than any other. Few frames can be missed at the end of the prefix.
            if cands[0].video_bytes >= cands[0].probed / 4 && cands[0].frames >= SEVERAL {
                break;
            }
        }
        let most = cands[0].found();
        let mut n = 0;
        cands.retain(|c| {
            n += 1;
            n <= FINAL_ROUND || c.as_many(most)
        });
        limit_tied(&mut cands, MAX_TIED);
    }
    for c in cands.iter_mut() {
        if ctx.cancelled() {
            return Err(Error::Cancelled);
        }
        c.probe(&src, start..probe_end(PROBE_FULL), scanner, ctx);
    }
    if std::env::var_os("FOOTAGEFIX_SETTINGS_DEBUG").is_some() {
        for c in &cands {
            eprintln!(
                "settings: {:>9} video {:>9} bytes {:>5} frames  {}",
                c.video_bytes, c.covered, c.frames, c.settings.source.detail
            );
        }
    }
    cands.retain(|c| c.frames >= 3);
    if cands.is_empty() {
        return Err(no_settings());
    }
    cands.sort_by_key(|c| std::cmp::Reverse(c.rank_key()));
    // Every candidate that finds the frames; its picture settings may be the right ones even
    // when its sound is another.
    let most = cands[0].found();
    cands.retain(|c| c.as_many(most));
    best_first(&mut cands, most.1);
    let mut chosen = None;
    if ctx.decode && crate::ffmpeg::ffmpeg_path().is_some() {
        note(
            events,
            format!(
                "decoding a few frames with up to {} close candidates",
                cands.len()
            ),
        );
        chosen = match pictures(&cands) {
            Some(p) => fit_picture(&src, start, &mut cands, p, scanner, ctx, events)?,
            None => cleanest(&src, &mut cands, ctx)?,
        };
    }
    if ctx.cancelled() {
        return Err(Error::Cancelled);
    }
    let mut chosen = chosen.unwrap_or_else(|| cands.remove(0));
    if let Some(c) = other_aac(&chosen, &src, start, scanner, ctx) {
        chosen = c;
    } else if let Some(c) = other_pcm(&chosen, &src, start, scanner, ctx) {
        chosen = c;
    }
    if chosen.settings.tones == Tones::Sure && chosen.of_another_camera(&src, start) {
        chosen.settings.tones = Tones::OtherClip { used: None };
    }
    let mut s = chosen.settings;
    s.notes.push(format!(
        "codec settings: {} (it placed {:.0} % of the first {:.1} MB in a track)",
        s.source.description,
        100.0 * chosen.covered as f64 / chosen.probed.max(1) as f64,
        chosen.probed as f64 / 1e6
    ));
    Ok(s)
}

/// A clip's picture settings, and the first pictures of the recording that they find. `None` when they
/// find none or ffmpeg is missing.
fn clip_frames(
    s: &Settings,
    src: &FileSource,
    start: u64,
    scanner: &Arc<dyn UnindexedScanner>,
    ctx: &Context,
) -> Option<(Picture, Frames)> {
    if !ctx.decode {
        return None;
    }
    crate::ffmpeg::ffmpeg_path()?;
    let p = Picture::from_entry(&s.reference.video_entry()?)?;
    let mut c = Cand::new(s.clone(), 0);
    let end = src.size().min(start.saturating_add(PROBE_FULL));
    c.probe(src, start..end, scanner, ctx);
    let frames = c.first_frames(src, p.length_size)?;
    Some((p, frames))
}

/// Whether the picture settings of a clip or of a header decode the first pictures of the recording
/// without an error. `None` when these settings find no picture there or ffmpeg is missing.
fn first_pictures_decode(
    s: &Settings,
    src: &FileSource,
    start: u64,
    scanner: &Arc<dyn UnindexedScanner>,
    ctx: &Context,
) -> Option<bool> {
    let (p, frames) = clip_frames(s, src, start, scanner, ctx)?;
    Some(p.decodes(&frames.stream, &ctx.cancel))
}

/// The settings of a clip that decodes the recording, compared with the built-in ones of the same picture
/// size. Two cameras of one maker can differ only in tables that a decoder does not check. When
/// others fit better, or the recording names another camera than the clip, the clip keeps its sound,
/// layout, speed and orientation, and [`Settings::tones`] says what happened.
fn with_right_tones(
    clip: Settings,
    picture: Picture,
    frames: &Frames,
    src: &FileSource,
    start: u64,
    scanner: &Arc<dyn UnindexedScanner>,
    ctx: &Context,
) -> Settings {
    let family = clip.reference.video_track().map(|t| family_of(t.codec));
    let mut cands = vec![Cand::new(clip, 0)];
    let mut pictures = vec![picture];
    for c in bank_candidates(family).into_iter().filter_map(profile_cand) {
        let entry = c.settings.reference.video_entry();
        let Some(p) = entry.and_then(|e| Picture::from_entry(&e)) else {
            continue;
        };
        if p.size() == pictures[0].size() && p.hevc == pictures[0].hevc {
            cands.push(c);
            pictures.push(p);
        }
    }
    // The clip decodes the recording: no other picture size is looked for.
    let found = picture::compare(&pictures, frames, &ctx.cancel);
    let (best, unsure) = match found.filter(|f| !f.resized && f.from == 0) {
        Some(f) => {
            let t = right_tones(src, start, &cands, &f.rivals, scanner, ctx);
            (f.rivals[t.first].0, t.unsure)
        }
        None => (0, false),
    };
    let other_camera = cands[0].of_another_camera(src, start);
    // What proves that the clip is of this camera: both files name the same model, or the recording
    // carries the clip's very settings.
    let proven = cands[0].of_the_same_camera(src, start)
        || inband_video(src, start).is_some_and(|v| pictures[0].has_sets(&v.sps, &v.pps));
    let donor = cands[best].settings.source.description.clone();
    let mut clip = cands.swap_remove(0).settings;
    let better = !pictures[best].same_settings(&pictures[0]);
    clip.tones = Tones::Sure;
    // "Use this clip anyway" is the person's word: nothing is replaced.
    let replaced = (better && !ctx.repair.force_reference)
        .then(|| {
            let p = &pictures[best];
            clip.reference.with_video_entry(p.entry(), p.size())
        })
        .flatten();
    if let Some(r) = replaced {
        clip.reference = r;
        let s = &mut clip.source;
        s.description = format!(
            "{} for the sound, and {donor} for the picture",
            s.description
        );
        clip.tones = Tones::OtherClip { used: Some(donor) };
    } else if better || other_camera {
        clip.tones = Tones::OtherClip { used: None };
    } else if unsure && !proven {
        clip.tones = Tones::Guess;
    }
    clip
}

/// AAC frames that show a recording has AAC sound: each was read to its last bit.
const AAC_SEEN: usize = 12;

/// The chosen settings with plain AAC sound instead of their own, when theirs finds no AAC in the
/// recording and plain AAC does. A profile or a clip can fit the picture and have other sound:
/// one channel instead of two, or uncompressed sound, which has no syntax and is "found" in
/// anything. (48 and 44.1 kHz read alike; the rebuild tells them apart by the sound's length.)
fn other_aac(
    chosen: &Cand,
    src: &FileSource,
    start: u64,
    scanner: &Arc<dyn UnindexedScanner>,
    ctx: &Context,
) -> Option<Cand> {
    // In-band settings were tried with every kind of sound already.
    if chosen.aac.0 >= AAC_SEEN || chosen.settings.source.kind == SettingsKind::InBand {
        return None;
    }
    let mut best: Option<Cand> = None;
    for channels in [2, 1] {
        let mut settings = chosen.settings.clone();
        let track = |id| synth::aac_trak(id, channels, 48_000, 0);
        settings.reference = with_sound(&settings.reference, track)?;
        // The clip's layout is that of its own sound.
        settings.learn_layout = false;
        settings.assumed_aac = true;
        let mut c = Cand::new(settings, chosen.order);
        let end = start.saturating_add(chosen.probed).min(src.size());
        c.probe(src, start..end, scanner, ctx);
        let (frames, bytes) = c.aac;
        // Frames of silence are a few bytes long: many of those prove little.
        let real = frames >= AAC_SEEN && bytes >= frames as u64 * 40;
        if real
            && c.video_bytes as f64 >= chosen.video_bytes as f64 * 0.99
            && best.as_ref().is_none_or(|b| b.aac.0 < frames)
        {
            // Of settings put together from two sources, only the picture's are left.
            let from = &chosen.settings.source.description;
            let picture = from
                .split_once(" for the sound, and ")
                .map_or(from.as_str(), |(_, picture)| picture);
            c.settings.source.description = match channels {
                1 => format!("{picture}, with mono AAC sound"),
                _ => format!("{picture}, with stereo AAC sound"),
            };
            best = Some(c);
        }
    }
    best
}

/// The chosen settings with uncompressed stereo sound instead of AAC, when no AAC is in the
/// recording and what the scan left over sounds like that.
fn other_pcm(
    chosen: &Cand,
    src: &FileSource,
    start: u64,
    scanner: &Arc<dyn UnindexedScanner>,
    ctx: &Context,
) -> Option<Cand> {
    let has_pcm = |r: &Reference| r.tracks.iter().any(|t| t.kind == TrackKind::PcmAudio);
    if chosen.aac.0 > 0
        || chosen.settings.source.kind == SettingsKind::InBand
        || has_pcm(&chosen.settings.reference)
    {
        return None;
    }
    let end = start.saturating_add(chosen.probed).min(src.size());
    // The probe that was scored may be gone: a decode follows it.
    let mut again = Cand::new(chosen.settings.clone(), chosen.order);
    again.probe(src, start..end, scanner, ctx);
    let (scan, _) = again.scan.as_ref()?;
    // The last one is a frame that the end of the probe cuts off.
    let mut left = scan.unassigned.clone();
    left.retain(|r| r.end < end);
    let kind = match super::pcm_order::stereo_width(src, &left)? {
        2 => PcmCand::Sowt16,
        _ => PcmCand::In24,
    };
    let mut settings = chosen.settings.clone();
    settings.reference = with_sound(&settings.reference, |id| Some(pcm_trak(id, kind)))?;
    settings.learn_layout = false;
    let mut c = Cand::new(settings, chosen.order);
    c.probe(src, start..end, scanner, ctx);
    if c.sound_bytes == 0 || (c.video_bytes as f64) < chosen.video_bytes as f64 * 0.99 {
        return None;
    }
    let from = &chosen.settings.source.description;
    let picture = from
        .split_once(" for the sound, and ")
        .map_or(from.as_str(), |(_, picture)| picture);
    c.settings.source.description = format!("{picture}, with uncompressed stereo sound");
    Some(c)
}

/// `r` with one track in place of its sound; `track` makes it from a track number.
fn with_sound(r: &Reference, track: impl Fn(u32) -> Option<Atom>) -> Option<Reference> {
    let mut moov = r.moov.clone();
    let mut sound: Vec<usize> = r
        .tracks
        .iter()
        .filter(|t| t.handler.0 == *b"soun")
        .map(|t| t.moov_index)
        .collect();
    sound.sort_unstable();
    let id = r.tracks.iter().map(|t| t.track_id).max()? + 1;
    let new = track(id)?;
    let traks = moov.children_mut();
    let at = sound
        .first()
        .copied()
        .or_else(|| r.tracks.iter().map(|t| t.moov_index + 1).max())?;
    for i in sound.into_iter().rev() {
        traks.remove(i);
    }
    traks.insert(at.min(traks.len()), new);
    Reference::from_parts(&r.path, r.file_size, r.ftyp.clone(), moov).ok()
}

/// Puts the candidates that also place the sound first. All of them find the frames; `most` are the
/// bytes of the most frames one finds.
fn best_first(cands: &mut [Cand], most: u64) {
    let best = cands.iter().map(|c| c.covered).max().unwrap_or(0);
    // Sound is a small share of the bytes: it is compared on its own.
    let sound = cands.iter().map(|c| c.sound_bytes).max().unwrap_or(0);
    cands.sort_by(|a, b| {
        let rest = |c: &Cand| {
            // A frame or two at the end of the probe is no advantage.
            let less = most.saturating_sub(c.video_bytes);
            ((c.covered + less) as f64) < best as f64 * 0.99
                || (c.sound_bytes as f64) < sound as f64 * 0.95
        };
        // Sony's blocks fit only settings with the right frame rate and sound. Others can seem to find
        // more: uncompressed sound has no syntax, and they take the camera's own data for it.
        b.in_blocks()
            .cmp(&a.in_blocks())
            .then(rest(a).cmp(&rest(b)))
            .then(a.order.cmp(&b.order))
            .then(a.size_misfit().total_cmp(&b.size_misfit()))
            .then(b.covered.cmp(&a.covered))
    });
}

/// The candidates' picture settings, when every one is H.264 or HEVC.
fn pictures(cands: &[Cand]) -> Option<Vec<Picture>> {
    cands
        .iter()
        .map(|c| Picture::from_entry(&c.settings.reference.video_entry()?))
        .collect()
}

/// Leaves `most` candidates, and besides them the first one of each kind of picture settings. The
/// built-in profiles that find the frames equally well are many, and the right one can be the last.
fn limit_tied(cands: &mut Vec<Cand>, most: usize) {
    let mut kinds: Vec<Picture> = Vec::new();
    let mut n = 0;
    cands.retain(|c| {
        n += 1;
        let entry = c.settings.reference.video_entry();
        let Some(p) = entry.and_then(|e| Picture::from_entry(&e)) else {
            return n <= most;
        };
        let new = !kinds.iter().any(|k| k.same_settings(&p));
        if new {
            kinds.push(p);
        }
        new || n <= most
    });
}

/// The first candidate whose own picture settings decode the first frames. When none does,
/// the first candidate with picture settings that do ([`picture::search`]): another
/// candidate's, or one's with another picture size. `None` when nothing decodes.
fn fit_picture(
    src: &FileSource,
    start: u64,
    cands: &mut Vec<Cand>,
    pictures: Vec<Picture>,
    scanner: &Arc<dyn UnindexedScanner>,
    ctx: &Context,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<Option<Cand>> {
    // From the settings that find the most: a frame that is not there is an error for all others.
    let (mut fullest, mut most) = (0, 0);
    for (i, c) in cands.iter().enumerate() {
        if c.frames > most {
            (fullest, most) = (i, c.frames);
        }
    }
    let mut frames = cands[fullest].first_frames(src, pictures[fullest].length_size);
    if frames.is_none() {
        // The start of the recording is gone and the next keyframe is further on.
        let end = start.saturating_add(PROBE_KEYFRAME).min(src.size());
        cands[0].probe(src, start..end, scanner, ctx);
        frames = cands[0].first_frames(src, pictures[0].length_size);
    }
    let Some(frames) = frames else {
        return Ok(None);
    };
    // A long search says how far it is.
    let mut report = |done: usize, total: usize| {
        events(&PipelineEvent::Progress {
            strategy: StrategyId::GenericScan,
            stage: "picture_size".into(),
            done: done as u64,
            total: total as u64,
        })
    };
    // The file's own header, which could not show itself on the first pictures (they can be damaged):
    // the candidates are compared at their own sizes, and when none is better the header stays.
    let header = (cands.iter()).position(|c| c.settings.source.kind == SettingsKind::InFileHeader);
    let found = match header {
        Some(_) => picture::compare(&pictures, &frames, &ctx.cancel),
        None => picture::search(&pictures, &frames, &ctx.cancel, &mut report),
    };
    let Some(mut found) = found else {
        return Ok(header.map(|h| cands.swap_remove(h)));
    };
    let mut unsure = false;
    // The candidate that gives the sound, the layout and the timing.
    let mut base = found.from;
    if !found.rivals.is_empty() {
        let t = right_tones(src, start, cands, &found.rivals, scanner, ctx);
        unsure = t.unsure;
        // The tones say little about the frame rate and the sound: those stay with the likeliest
        // candidate, unless the camera is known or a clip is the only one that fits.
        let first = found.rivals[t.possible].0;
        (found.from, found.picture) = found.rivals.swap_remove(t.best);
        let clip = cands[found.from].settings.source.kind != SettingsKind::BuiltinProfile;
        base = if t.of_camera || (clip && !unsure) {
            found.from
        } else {
            first
        };
    }
    if ctx.cancelled() {
        return Err(Error::Cancelled);
    }
    let as_good = |c: &Cand| {
        let less = cands[0].video_bytes.saturating_sub(c.video_bytes);
        (c.in_blocks() || !cands[0].in_blocks())
            && (c.covered + less) as f64 >= cands[0].covered as f64 * 0.99
            && c.sound_bytes as f64 >= cands[0].sound_bytes as f64 * 0.95
    };
    let whole = !found.resized && as_good(&cands[base]);
    if whole && pictures[base].same_settings(&found.picture) {
        let mut c = cands.swap_remove(base);
        c.settings.tones = if unsure { Tones::Guess } else { Tones::Sure };
        return Ok(Some(c));
    }
    if !whole {
        // The first candidate keeps its sound, its layout and its timing.
        base = 0;
    }
    let donor = cands[found.from].settings.source.clone();
    let (w, h) = found.picture.size();
    let mut c = cands.swap_remove(base);
    let Some(reference) = c
        .settings
        .reference
        .with_video_entry(found.picture.entry(), (w, h))
    else {
        return Ok(Some(c));
    };
    c.settings.reference = reference;
    c.settings.tones = if unsure { Tones::Guess } else { Tones::Sure };
    let s = &mut c.settings.source;
    let (sound, picture) = (&s.description, &donor.description);
    s.description = if found.resized {
        format!("{sound} for the sound, and {picture} for the picture, set to {w}x{h}")
    } else {
        format!("{sound} for the sound, and {picture} for the picture")
    };
    s.detail = format!("{} + picture of {} ({w}x{h})", s.detail, donor.detail);
    if !whole {
        c.settings.notes.push(
            "No known camera mode fits this recording as a whole. Its picture settings were put \
             together from known ones and checked by decoding its first frames. A decoder cannot \
             notice slightly wrong colours: compare them with another clip of this camera."
                .into(),
        );
    }
    let end = start.saturating_add(c.probed).min(src.size());
    c.probe(src, start..end, scanner, ctx);
    Ok(Some(c))
}

/// What [`right_tones`] finds.
struct RightTones {
    /// The candidate, by its place among the rivals.
    best: usize,
    /// The first candidate that gives the same pictures.
    first: usize,
    /// The likeliest candidate that is not proven wrong.
    possible: usize,
    /// It stays a guess.
    unsure: bool,
    /// The settings are the recording's own, or of the camera that it names.
    of_camera: bool,
}

/// Of candidates whose picture settings all decode the first frames, the one that most likely gives the
/// right tones. A decoder does not notice a wrong table for the picture
/// detail; cameras of one maker have different ones.
///
/// 1. Settings from the stream itself are the recording's own.
/// 2. The pictures decide when one kind is clearly better ([`picture::tell_apart`]). Settings with room for
///    too few references are out ([`Picture::too_few_references`]).
/// 3. Else the camera that the recording names, when a profile is of that model.
/// 4. Else it is a guess: a healthy clip nearby, then the settings that most profiles share.
///
/// Settings that give the same pictures can say to show them differently ([`crate::ffmpeg::Shown`]). There the
/// camera's name decides, then a clip; else it is a guess, and the likeliest candidate stays.
fn right_tones(
    src: &FileSource,
    start: u64,
    cands: &[Cand],
    rivals: &[(usize, Picture)],
    scanner: &Arc<dyn UnindexedScanner>,
    ctx: &Context,
) -> RightTones {
    let certain = |best, of_camera| RightTones {
        best,
        first: best,
        possible: best,
        unsure: false,
        of_camera,
    };
    // From here on a candidate is its place in `rivals`.
    let same = |a: usize, b: usize| rivals[a].1.same_settings(&rivals[b].1);
    let cand = |k: usize| &cands[rivals[k].0];
    if (1..rivals.len()).all(|k| same(k, 0)) {
        return certain(0, false);
    }
    let kind = |k: usize| cand(k).settings.source.kind;
    if let Some(own) = (0..rivals.len()).find(|&k| kind(k) == SettingsKind::InBand) {
        return certain(own, true);
    }
    let compared: Vec<&Picture> = rivals.iter().map(|r| &r.1).collect();
    let verdict = cand(0)
        .run_over_keyframes(src, start, rivals[0].1.length_size, scanner, ctx)
        .and_then(|run| picture::tell_apart(&compared, &run, &ctx.cancel));
    let (mut left, shown) = match verdict {
        Some(v) => (v.left, v.shown),
        // Nothing could be compared: each kind of settings is a group.
        None => (split((0..rivals.len()).collect(), same), Vec::new()),
    };
    for g in &mut left {
        g.sort_unstable();
    }
    // Room for too few references gives wrong pictures; room for more does no harm.
    let too_few = |a: &Vec<usize>, b: &Vec<usize>| {
        (a.iter()).any(|&x| (b.iter()).any(|&y| rivals[x].1.too_few_references(&rivals[y].1)))
    };
    let enough: Vec<Vec<usize>> = (left.iter())
        .filter(|a| !left.iter().any(|b| too_few(a, b)))
        .cloned()
        .collect();
    let mut possible = 0;
    if !enough.is_empty() {
        let has = |all: &[Vec<usize>], k| all.iter().any(|g| g.contains(&k));
        if has(&left, 0) && !has(&enough, 0) {
            possible = enough.iter().flatten().copied().min().unwrap_or(0);
        }
        left = enough;
    }
    let model = |i: usize| cand(i).model.as_deref();
    let named = models_named(src, start);
    let is_named =
        |i: usize| !named.is_empty() && cand(i).models().iter().any(|m| named.contains(m));
    let of_camera = |g: &Vec<usize>| g.iter().any(|&i| is_named(i));
    let clip = |g: &Vec<usize>| g.iter().any(|&i| kind(i) != SettingsKind::BuiltinProfile);
    let models = |g: &Vec<usize>| {
        let m: std::collections::HashSet<_> = g.iter().map(|&i| model(i)).collect();
        m.len()
    };
    // `max_by_key` takes the last of equals; the first is the likeliest.
    let likeliest = |all: &[Vec<usize>]| -> Vec<usize> {
        (all.iter().rev().max_by_key(|g| (clip(g), models(g))))
            .cloned()
            .unwrap_or_default()
    };
    if left.iter().any(of_camera) {
        left.retain(of_camera);
    }
    let mut unsure = left.len() > 1;
    let mut group = likeliest(&left);
    // The same pictures can still be shown in two ways: another black and white, or HDR. Nothing in the
    // pictures tells which is right.
    let mut ways = split(group.clone(), |a, b| shown.get(a) == shown.get(b));
    if ways.len() > 1 {
        if ways.iter().any(of_camera) {
            ways.retain(of_camera);
        } else if ways.iter().any(clip) {
            ways.retain(clip);
        }
        // The first way is that of the likeliest candidate.
        unsure |= ways.len() > 1;
        group = ways.swap_remove(0);
    }
    let own = group.iter().copied().find(|&i| is_named(i));
    let first = group.first().copied().unwrap_or(0);
    let best = own.unwrap_or(first);
    if std::env::var_os("FOOTAGEFIX_SETTINGS_DEBUG").is_some() {
        eprintln!(
            "settings: {} of {} candidates fit, {} kind(s) of tones left; taken: {}",
            rivals.len(),
            cands.len(),
            left.len(),
            cand(best).settings.source.detail
        );
    }
    RightTones {
        best,
        first,
        possible,
        unsure,
        of_camera: own.is_some(),
    }
}

/// Splits candidates into groups of equal ones; both keep their order.
fn split(all: Vec<usize>, same: impl Fn(usize, usize) -> bool) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    for k in all {
        match out.iter_mut().find(|g| same(g[0], k)) {
            Some(g) => g.push(k),
            None => out.push(vec![k]),
        }
    }
    out
}

/// Which of the camera models that FootageFix knows a file names in its own data: Sony and DJI write the
/// model with every picture, and Sony also after the media data.
fn models_named(src: &FileSource, start: u64) -> Vec<String> {
    let read = |from: u64, n: u64| {
        let n = n.min(src.size().saturating_sub(from)) as usize;
        src.read_vec(from, n).unwrap_or_default()
    };
    let head = read(start, PROBE_FULL);
    let tail = read(src.size().saturating_sub(1 << 20), 1 << 20);
    let mut known: Vec<String> = Vec::new();
    for m in bank::bank().iter().map(camera_name) {
        if !known.contains(&m) {
            known.push(m);
        }
    }
    let (a, b) = (named_in(&head, &known), named_in(&tail, &known));
    known.retain(|m| a.contains(m) || b.contains(m));
    known
}

/// Which of `models` `data` names as a whole: "ILCE-7M4" is not in "ILCE-7M4A", and "iPhone 11" is not
/// in "iPhone 11 Pro" when that is a model too. A file that names both, each in its own place, keeps both.
fn named_in(data: &[u8], models: &[String]) -> Vec<String> {
    let mut hits: Vec<(usize, &str)> = Vec::new();
    for m in models.iter().filter(|m| m.len() >= 6) {
        for at in memchr::memmem::find_iter(data, m.as_bytes()) {
            let rest = &data[at + m.len()..];
            if !rest.first().is_some_and(u8::is_ascii_alphanumeric) && !rest.starts_with(b" Mark") {
                hits.push((at, m));
            }
        }
    }
    let longer = |at: usize, m: &str| {
        (hits.iter()).any(|&(a, n)| a == at && n.len() > m.len() && n.starts_with(m))
    };
    let mut out: Vec<String> = Vec::new();
    for &(at, m) in &hits {
        if !longer(at, m) && !out.iter().any(|o| o == m) {
            out.push(m.to_string());
        }
    }
    out
}

/// The candidate with the fewest errors in a small rebuilt file; the first of equals. For
/// video that carries its own picture settings (ProRes, AV1).
fn cleanest(src: &FileSource, cands: &mut Vec<Cand>, ctx: &Context) -> Result<Option<Cand>> {
    let mut best = (u32::MAX, 0);
    for (i, c) in cands.iter().enumerate() {
        if ctx.cancelled() {
            return Err(Error::Cancelled);
        }
        let errors = c.decode_errors(src, &ctx.work_dir.join(format!("settings-{i}.mp4")), ctx);
        if errors < best.0 {
            best = (errors, i);
        }
        if errors == 0 {
            break;
        }
    }
    Ok((best.0 < u32::MAX).then(|| cands.remove(best.1)))
}

/// A built-in profile as a candidate.
fn profile_cand(p: &bank::GeneralProfile) -> Option<Cand> {
    let settings = Settings {
        reference: p.to_reference().ok()?,
        source: SettingsSource {
            kind: SettingsKind::BuiltinProfile,
            detail: p.id.clone(),
            description: format!("the built-in profile for {}", p.plain()),
        },
        // Profiles keep the start of their clip's sample table: the camera's layout.
        learn_layout: true,
        own_recording: false,
        creation_time: None,
        inband: None,
        varies: p.varies,
        assumed_aac: false,
        clip_decodes: None,
        tones: Tones::Sure,
        notes: Vec::new(),
    };
    let mut c = Cand::new(settings, 2);
    c.mean_frame = Some(p.mean_frame_bytes);
    c.model = Some(camera_name(p));
    Some(c)
}

/// The camera model of a profile, as the camera writes it.
fn camera_name(p: &bank::GeneralProfile) -> String {
    p.model.replace('_', " ")
}

pub(super) fn no_settings() -> Error {
    Error::Unsupported(
        "The codec settings are not in the file and no built-in profile or nearby clip fits \
         it. A healthy clip recorded with the same camera and settings is needed."
            .into(),
    )
}

fn clip_settings(reference: Reference, path: &Path, kind: SettingsKind) -> Settings {
    let what = if kind == SettingsKind::AutoClip {
        "a healthy clip found nearby"
    } else {
        "the healthy clip"
    };
    Settings {
        reference,
        source: SettingsSource {
            kind,
            detail: path.display().to_string(),
            description: format!("{what} ({})", path.display()),
        },
        learn_layout: true,
        own_recording: false,
        creation_time: None,
        inband: None,
        varies: false,
        assumed_aac: false,
        clip_decodes: None,
        tones: Tones::Sure,
        notes: Vec::new(),
    }
}

/// One candidate and how it did on the first megabytes.
struct Cand {
    settings: Settings,
    /// Preference among equals: 0 clip, 1 in-band, 2 profile.
    order: u8,
    covered: u64,
    video_bytes: u64,
    sound_bytes: u64,
    /// AAC frames found, and their bytes.
    aac: (usize, u64),
    probed: u64,
    frames: usize,
    mean_seen: f64,
    mean_frame: Option<f64>,
    /// The camera model of a built-in profile, as the camera writes it.
    model: Option<String>,
    scan: Option<(ScanOutput, Vec<TrackTemplate>)>,
}

impl Cand {
    fn new(settings: Settings, order: u8) -> Cand {
        Cand {
            settings,
            order,
            covered: 0,
            video_bytes: 0,
            sound_bytes: 0,
            aac: (0, 0),
            probed: 0,
            frames: 0,
            mean_seen: 0.0,
            mean_frame: None,
            model: None,
            scan: None,
        }
    }

    /// The camera models these settings are known to come from: the profile's, or what the clip names.
    fn models(&self) -> Vec<String> {
        if let Some(m) = &self.model {
            return vec![m.clone()];
        }
        let source = &self.settings.source;
        if !matches!(source.kind, SettingsKind::UserClip | SettingsKind::AutoClip) {
            return Vec::new();
        }
        FileSource::open(Path::new(&source.detail))
            .map(|src| models_named(&src, 0))
            .unwrap_or_default()
    }

    /// Whether these settings come from a clip that names a camera the recording names too.
    fn of_the_same_camera(&self, src: &FileSource, start: u64) -> bool {
        let kind = self.settings.source.kind;
        if !matches!(kind, SettingsKind::UserClip | SettingsKind::AutoClip) {
            return false;
        }
        let recording = models_named(src, start);
        self.models().iter().any(|m| recording.contains(m))
    }

    /// Whether these settings come from a clip that names another camera than the recording does.
    fn of_another_camera(&self, src: &FileSource, start: u64) -> bool {
        let kind = self.settings.source.kind;
        if !matches!(kind, SettingsKind::UserClip | SettingsKind::AutoClip) {
            return false;
        }
        let (own, recording) = (self.models(), models_named(src, start));
        !own.is_empty() && !recording.is_empty() && !own.iter().any(|m| recording.contains(m))
    }

    /// Frames found, and their bytes.
    fn found(&self) -> (usize, u64) {
        (self.frames, self.video_bytes)
    }

    /// Whether the recording is laid out in Sony's blocks and the sound of these settings is as long
    /// as the pictures of each.
    fn in_blocks(&self) -> bool {
        let scan = self.scan.as_ref();
        self.sound_bytes > 0 && scan.is_some_and(|(s, _)| s.layout_fits)
    }

    /// Whether these settings find the frames as well as the best ones do. Near the end of the
    /// probe, settings with sound of their own can miss a frame or two that settings without any
    /// find; a keyframe is long.
    fn as_many(&self, best: (usize, u64)) -> bool {
        let share = |s: f64| self.video_bytes as f64 >= best.1 as f64 * s;
        share(0.99) || (self.frames + 2 >= best.0 && best.0 >= SEVERAL && share(0.75))
    }

    /// Video first: a wrong audio template can claim video bytes as sound (PCM has no
    /// syntax), but only the right video settings find frames.
    fn rank_key(&self) -> (u64, u64) {
        (self.video_bytes, self.covered)
    }

    /// How far the frames seen are from the profile's mean frame size (log ratio); a weak
    /// hint of the picture size, used last.
    fn size_misfit(&self) -> f64 {
        match self.mean_frame {
            Some(m) if m > 0.0 && self.mean_seen > 0.0 => (self.mean_seen / m).ln().abs(),
            _ => 0.0,
        }
    }

    fn probe(
        &mut self,
        src: &FileSource,
        range: Range<u64>,
        scanner: &Arc<dyn UnindexedScanner>,
        ctx: &Context,
    ) {
        self.covered = 0;
        self.video_bytes = 0;
        self.sound_bytes = 0;
        self.aac = (0, 0);
        self.frames = 0;
        self.scan = None;
        self.probed = range.end - range.start;
        let r = &self.settings.reference;
        let Some(vt) = r.video_track() else { return };
        let vi = r
            .tracks
            .iter()
            .position(|t| t.kind == TrackKind::Video)
            .unwrap_or(0);
        let nal = if generic::self_delimiting(vt.codec) {
            0
        } else {
            let vf = vt.video.as_ref();
            match VideoCodec::from_config(
                vt.codec,
                vf.and_then(|v| v.config_kind),
                vf.map_or(&[][..], |v| &v.config),
            ) {
                Ok(c) => c.length_size(),
                Err(_) => return,
            }
        };
        let templates = generic::templates_from(r);
        let input = ScanInput {
            src,
            range,
            tracks: &templates,
            nal_length_size: nal,
            reference: self.settings.learn_layout.then_some(r),
        };
        let Ok(out) = scanner.scan(&input, &mut |_| {}, &ctx.cancel) else {
            return;
        };
        let video: Vec<_> = out.samples.iter().filter(|s| s.track == vi).collect();
        self.frames = video.len();
        self.mean_seen = if video.is_empty() {
            0.0
        } else {
            video.iter().map(|s| s.size as f64).sum::<f64>() / video.len() as f64
        };
        self.covered = out.samples.iter().map(|s| s.size as u64).sum();
        self.video_bytes = video.iter().map(|s| s.size as u64).sum();
        self.sound_bytes = out
            .samples
            .iter()
            .filter(|s| templates[s.track].handler.0 == *b"soun")
            .map(|s| s.size as u64)
            .sum();
        let aac = |s: &&ScannedSample| templates[s.track].codec.0 == *b"mp4a";
        self.aac = out
            .samples
            .iter()
            .filter(aac)
            .fold((0, 0), |(n, b), s| (n + 1, b + s.size as u64));
        self.scan = Some((out, templates));
    }

    /// The first keyframe the probe found and up to [`LONG_RUN`] frames after it.
    fn first_frames(&self, src: &FileSource, length_size: usize) -> Option<Frames> {
        let (scan, _) = self.scan.as_ref()?;
        let vi = self
            .settings
            .reference
            .tracks
            .iter()
            .position(|t| t.kind == TrackKind::Video)?;
        let mut out = Frames::default();
        let run = scan
            .samples
            .iter()
            .filter(|s| s.track == vi)
            .skip_while(|s| !s.keyframe)
            .take(LONG_RUN);
        for (i, s) in run.enumerate() {
            push_raw(src, s, length_size, &mut out.stream)?;
            if i == 0 {
                out.key = out.stream.len();
            }
            if i < DECODE_FRAMES {
                out.few = out.stream.len();
            }
        }
        (out.key > 0).then_some(out)
    }

    /// The frames from the first keyframe to a little after the next ones ([`COMPARED_KEYS`]). `None`
    /// when no other keyframe is near.
    fn run_over_keyframes(
        &self,
        src: &FileSource,
        start: u64,
        length_size: usize,
        scanner: &Arc<dyn UnindexedScanner>,
        ctx: &Context,
    ) -> Option<Run> {
        let mut c = Cand::new(self.settings.clone(), self.order);
        for size in [PROBE_FULL, PROBE_COMPARED] {
            let end = start.saturating_add(size).min(src.size());
            c.probe(src, start..end, scanner, ctx);
            let (scan, templates) = c.scan.as_ref()?;
            let video: Vec<&ScannedSample> = (scan.samples.iter())
                .filter(|s| templates[s.track].handler.0 == *b"vide")
                .skip_while(|s| !s.keyframe)
                .take(COMPARED_FRAMES)
                .collect();
            let mut keys: Vec<usize> = (1..video.len()).filter(|&i| video[i].keyframe).collect();
            // A little after the last one, for pictures shown in another order than stored.
            keys.retain(|&k| k + 3 < video.len());
            keys.truncate(COMPARED_KEYS);
            let Some(&last) = keys.last() else {
                if end == src.size() || video.len() == COMPARED_FRAMES {
                    return None;
                }
                continue;
            };
            let mut run = Run {
                keys,
                ..Run::default()
            };
            for s in &video[..last + 4] {
                push_raw(src, s, length_size, &mut run.stream)?;
            }
            return Some(run);
        }
        None
    }

    /// Errors ffmpeg reports on a small file rebuilt from the probe; `u32::MAX` when it does
    /// not open or cannot be built.
    fn decode_errors(&self, src: &FileSource, path: &Path, ctx: &Context) -> u32 {
        let Some((scan, templates)) = &self.scan else {
            return u32::MAX;
        };
        let r = &self.settings.reference;
        // The first few frames and the samples between them: enough to see a wrong picture
        // size or audio layout, small enough to write and decode in a moment.
        let vi = r
            .tracks
            .iter()
            .position(|t| t.kind == TrackKind::Video)
            .unwrap_or(0);
        let cut = scan
            .samples
            .iter()
            .filter(|s| s.track == vi)
            .nth(DECODE_FRAMES - 1)
            .map_or(u64::MAX, |s| s.offset + s.size as u64);
        let mut small = scan.clone();
        small.samples.retain(|s| s.offset + s.size as u64 <= cut);
        let res = generic::write_rebuild(
            r,
            templates,
            src,
            &small,
            path,
            &crate::mp4::writer::MoovOptions::default(),
            0,
            &mut |_, _| true,
        );
        let t0 = std::time::Instant::now();
        let errors = match res {
            Ok(_) => crate::ffmpeg::quick_errors(
                path,
                2.0,
                std::time::Duration::from_secs(60),
                &ctx.cancel,
            )
            .unwrap_or(0),
            Err(_) => u32::MAX,
        };
        if std::env::var_os("FOOTAGEFIX_SETTINGS_DEBUG").is_some() {
            eprintln!(
                "settings: decode {} errors in {:.1} s  {}",
                errors,
                t0.elapsed().as_secs_f64(),
                self.settings.source.detail
            );
        }
        let _ = std::fs::remove_file(path);
        errors
    }
}

/// Adds a frame to a raw stream: a start code in place of each length.
fn push_raw(
    src: &FileSource,
    s: &ScannedSample,
    length_size: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    let b = src.read_vec(s.offset, s.size as usize).ok()?;
    let mut at = 0;
    while at + length_size < b.len() {
        let n = b[at..at + length_size]
            .iter()
            .fold(0usize, |n, &x| n << 8 | x as usize);
        at += length_size;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(b.get(at..at + n)?);
        at += n;
    }
    Some(())
}

/// One key per distinct set of sample entries (codec settings) of a clip.
fn entries_key(r: &Reference) -> Vec<u8> {
    let mut k = Vec::new();
    for t in generic::templates_from(r) {
        k.extend_from_slice(&t.sample_entry);
        k.extend_from_slice(&t.timescale.to_be_bytes());
    }
    k
}

/// `H.264`, `HEVC`, `ProRes`, `AV1` or the codec's FourCC.
fn family_of(codec: crate::FourCC) -> &'static str {
    match &codec.0 {
        b"avc1" | b"avc3" => "H.264",
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => "HEVC",
        b"av01" => "AV1",
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "ProRes",
        _ => "other",
    }
}

/// The first [`INBAND_SCAN`] bytes of the payload, fewer when the file is shorter.
fn start_of(src: &FileSource, start: u64) -> Option<Vec<u8>> {
    let n = src.size().saturating_sub(start).min(INBAND_SCAN as u64) as usize;
    src.read_vec(start, n).ok()
}

/// The first ProRes or AV1 picture in the first [`INBAND_SCAN`] bytes of the payload.
fn framed(src: &FileSource, start: u64) -> Option<First> {
    first::find(src, start, start.saturating_add(INBAND_SCAN as u64)).ok()?
}

/// The codec family of the payload's first frames, when the diagnosis walk recognizes it.
fn payload_family(src: &FileSource, start: u64) -> Option<&'static str> {
    // ProRes and AV1 pictures prove themselves.
    if let Some(f) = framed(src, start) {
        return Some(match f.kind {
            FramedKind::ProRes => "ProRes",
            FramedKind::Av1 => "AV1",
        });
    }
    let buf = start_of(src, start)?;
    if prores_frame(&buf).is_some() && crate::diagnose::find_frames(&buf).is_none() {
        return Some("ProRes");
    }
    let (_, name) = crate::diagnose::find_frames(&buf)?;
    Some(match name {
        "HEVC" => "HEVC",
        "H.264" => "H.264",
        "Apple ProRes" => "ProRes",
        _ => return None,
    })
}

fn bank_candidates(family: Option<&str>) -> Vec<&'static bank::GeneralProfile> {
    bank::bank()
        .iter()
        .filter(|p| {
            let f = family_of(p.fourcc());
            match family {
                Some(fam) => f == fam,
                // Frames the walk does not recognize: AV1 (deliberately unrecognized) or
                // damaged data. Try everything.
                None => true,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The file's own provisional header
// ---------------------------------------------------------------------------------------------

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// A provisional `moov` (`hoov`, or a `moov` box inside the media data) with a video track.
fn in_file_header(d: &Diagnosis, src: &FileSource, start: u64) -> Option<Settings> {
    let end = src.size().min(start.saturating_add(HEADER_SEARCH));
    let block = 8u64 << 20;
    let mut at = start;
    while at < end {
        // 8 bytes more, for a name on the border of two blocks; never past the end of the file,
        // or the read fails and a header in the last block is missed.
        let len = (block.min(end - at) + 8).min(src.size() - at) as usize;
        let buf = src.read_vec(at, len).ok()?;
        let mut i = 4;
        while i + 4 <= buf.len() {
            let k = &buf[i..i + 4];
            if (k == b"hoov" || k == b"moov") && i >= 4 {
                let size = be32(&buf[i - 4..]) as u64;
                let box_at = at + i as u64 - 4;
                if (256..16 << 20).contains(&size)
                    && box_at + size <= src.size()
                    && src.read_vec(box_at + 12, 4).ok().as_deref() == Some(b"mvhd")
                {
                    if let Some(s) = header_settings(d, src, box_at, size) {
                        return Some(s);
                    }
                }
            }
            i += 1;
        }
        at += block;
    }
    None
}

fn header_settings(d: &Diagnosis, src: &FileSource, at: u64, size: u64) -> Option<Settings> {
    let mut bytes = src.read_vec(at, size as usize).ok()?;
    bytes[4..8].copy_from_slice(b"moov");
    let mut moov = atom::parse_atoms(&bytes).ok()?.pop()?;
    // Fragment defaults per track (`trex`), for tracks whose own table is still empty.
    let mut durations = Vec::new();
    if let Some(mvex) = moov.child(b"mvex") {
        for t in mvex.children().iter().filter(|a| a.kind.0 == *b"trex") {
            if let Some(p) = t.payload().filter(|p| p.len() >= 16) {
                durations.push((be32(&p[4..]), be32(&p[12..])));
            }
        }
    }
    // The output is a plain file: no fragments follow its index.
    moov.children_mut()
        .retain(|a| !matches!(&a.kind.0, b"mvex" | b"free" | b"skip"));
    let ftyp = src
        .read_vec(0, 64)
        .ok()
        .filter(|h| h.len() >= 16 && &h[4..8] == b"ftyp")
        .and_then(|h| {
            let n = be32(&h) as usize;
            (16..=4096)
                .contains(&n)
                .then(|| src.read_vec(0, n).ok())
                .flatten()
        })
        .unwrap_or_else(|| synth::plain_ftyp(is_mov(d)));
    let creation_time = moov
        .child(b"mvhd")
        .and_then(Atom::payload)
        .and_then(|p| TimedHeader::parse(p, 4).ok())
        .map(|h| h.creation_time)
        .filter(|&t| t > 0);
    let mut reference =
        Reference::from_parts_with(&d.path, src.size(), ftyp.clone(), moov.clone(), &durations)
            .ok();
    if reference.is_none() {
        // A track the parser refuses (an empty metadata track): leave it out.
        let keep: Vec<Atom> = moov
            .children()
            .iter()
            .filter(|a| {
                a.kind.0 != *b"trak"
                    || Reference::from_parts_with(
                        &d.path,
                        0,
                        ftyp.clone(),
                        Atom::container(
                            b"moov",
                            vec![moov.child(b"mvhd").cloned().unwrap(), (*a).clone()],
                        ),
                        &durations,
                    )
                    .is_ok()
            })
            .cloned()
            .collect();
        moov = Atom::container(b"moov", keep);
        reference = Reference::from_parts_with(&d.path, src.size(), ftyp, moov, &durations).ok();
    }
    let mut reference = reference?;
    reference.video_track()?;
    // The header covers the first seconds only, where phones vary the frame duration most:
    // its mean is snapped to the nearest standard rate within 1 %.
    for t in reference
        .tracks
        .iter_mut()
        .filter(|t| t.kind == TrackKind::Video)
    {
        if t.mean_delta > 0.0 && t.timescale > 0 {
            let fps = t.timescale as f64 / t.mean_delta;
            if let Some(std) = standard_rate(fps, 0.01) {
                t.mean_delta = t.timescale as f64 / std;
            }
        }
    }
    Some(Settings {
        reference,
        source: SettingsSource {
            kind: SettingsKind::InFileHeader,
            detail: format!("byte {at}"),
            description: "the recording's own provisional header (written by the camera while \
                          it recorded)"
                .into(),
        },
        learn_layout: true,
        own_recording: true,
        creation_time,
        inband: None,
        varies: false,
        assumed_aac: false,
        clip_decodes: None,
        tones: Tones::Sure,
        notes: vec![format!(
            "the camera wrote a provisional header at byte {at}; its codec settings, rotation \
             and date are used"
        )],
    })
}

/// The standard frame rate (NTSC `n × 1000/1001` or whole) within `tolerance` of `fps`.
fn standard_rate(fps: f64, tolerance: f64) -> Option<f64> {
    let mut best: Option<f64> = None;
    for base in [24.0, 25.0, 30.0, 48.0, 50.0, 60.0, 100.0, 120.0, 240.0] {
        for r in [base * 1000.0 / 1001.0, base] {
            let err = (fps - r).abs() / r;
            if err <= tolerance && best.is_none_or(|b| err < (fps - b).abs() / b) {
                best = Some(r);
            }
        }
    }
    best
}

fn is_mov(d: &Diagnosis) -> bool {
    d.container == Container::Mov
        || d.extension
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case("mov"))
}

// ---------------------------------------------------------------------------------------------
// Healthy clips nearby
// ---------------------------------------------------------------------------------------------

const CLIP_EXTENSIONS: [&str; 5] = ["mp4", "mov", "m4v", "insv", "lrv"];

/// The extensions of files that can be a healthy clip for `input`: a Matroska or AVI file needs one of
/// its own kind. What was found in the file says more than its name.
fn clip_extensions(input: &Path, found: Option<Container>) -> &'static [&'static str] {
    let own = match found {
        Some(Container::Matroska | Container::WebM) => Some("mkv".into()),
        Some(Container::Avi) => Some("avi".into()),
        Some(_) => None,
        None => input
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase()),
    };
    match own.as_deref() {
        Some("mkv" | "webm") => &["mkv", "webm"],
        Some("avi") => &["avi"],
        _ => &CLIP_EXTENSIONS,
    }
}

/// True for files FootageFix wrote: they never serve as a reference.
pub fn is_footagefix_output(p: &Path) -> bool {
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.contains("_repaired")
        || p.components().any(|c| {
            c.as_os_str()
                .to_string_lossy()
                .ends_with(super::WORK_SUFFIX)
        })
}

fn clip_files(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file())
                .filter(|p| {
                    let hidden = p
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'));
                    !hidden
                        && p.extension().is_some_and(|e| {
                            extensions.contains(&e.to_string_lossy().to_ascii_lowercase().as_str())
                        })
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_dir()
                        && !p
                            .file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Clips in `dir` and its subfolders, `depth` levels deep (at most a few hundred).
pub fn clips_in(dir: &Path, depth: u32) -> Vec<PathBuf> {
    clips_of(dir, depth, &CLIP_EXTENSIONS)
}

/// [`clips_in`] for files that can be a healthy clip for `input`.
pub fn clips_like(dir: &Path, depth: u32, input: &Path, found: Option<Container>) -> Vec<PathBuf> {
    clips_of(dir, depth, clip_extensions(input, found))
}

fn clips_of(dir: &Path, depth: u32, extensions: &[&str]) -> Vec<PathBuf> {
    let mut out = clip_files(dir, extensions);
    if depth > 0 {
        for s in subdirs(dir) {
            out.extend(clips_of(&s, depth - 1, extensions));
            if out.len() > MAX_NEARBY {
                break;
            }
        }
    }
    out
}

/// Folder names that mark the top of a camera's folder tree on a card.
fn is_card_folder(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "DCIM" | "PRIVATE" | "M4ROOT" | "AVCHD" | "CLIP" | "XDROOT" | "CONTENTS"
    )
}

/// Healthy-clip candidates near `input`, nearest first: its folder, sibling folders, and the
/// card root when the file sits in a camera folder tree. Never `input` itself, files in
/// `out_dir`'s work folders, or FootageFix outputs. For a file FootageFix moved out of the way,
/// "near" is where it came from ([`crate::moved::home`]), then the folder it is in now.
pub fn nearby_clips(input: &Path, out_dir: &Path) -> Vec<PathBuf> {
    nearby_clips_of(input, out_dir, None)
}

/// [`nearby_clips`] for a file whose container is known.
pub fn nearby_clips_of(input: &Path, out_dir: &Path, found: Option<Container>) -> Vec<PathBuf> {
    let like = clip_extensions(input, found);
    let me = input.canonicalize().ok();
    let dir = crate::moved::home(input);
    let mut out: Vec<PathBuf> = clip_files(&dir, like);
    let now = crate::volume::parent_dir(input);
    if now != dir {
        out.extend(clip_files(&now, like));
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        for s in subdirs(parent) {
            if s != dir {
                out.extend(clip_files(&s, like));
            }
        }
        // Up to the card root: the folder that holds DCIM (or another camera tree).
        let mut up = Some(dir.as_path());
        for _ in 0..4 {
            let Some(cur) = up else { break };
            if cur
                .file_name()
                .is_some_and(|n| is_card_folder(&n.to_string_lossy()))
            {
                if let Some(root) = cur.parent() {
                    out.extend(clips_of(root, 3, like));
                }
                break;
            }
            up = cur.parent();
        }
    }
    let _ = out_dir;
    let mut seen = std::collections::HashSet::new();
    out.into_iter()
        .filter(|p| !is_footagefix_output(p))
        .filter(|p| {
            let c = p.canonicalize().ok();
            c.is_some() && c != me && seen.insert(c.clone())
        })
        .take(MAX_NEARBY)
        .collect()
}

/// How well a healthy clip's codec settings read a file that has no index.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipFit {
    /// Video frames the settings found in the probed bytes.
    pub frames: usize,
    /// Share of the probed bytes the settings placed in a track (0 to 1).
    pub share: f64,
}

/// Why a clip cannot serve a file, in a few plain words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipMisfit(pub String);

/// Tries a healthy clip's codec settings on the first 8 MB of a file with no index, the same
/// test [`resolve`] runs on every candidate. A clip fits when its settings find at least 3
/// video frames and place at least half of the bytes in a track.
///
/// Used to check a clip a person drops on a camera group, and by the app's group-wide search
/// for a healthy clip. Reads only.
pub fn clip_fit(
    d: &Diagnosis,
    clip: &Path,
    cancel: &Arc<std::sync::atomic::AtomicBool>,
) -> std::result::Result<ClipFit, ClipMisfit> {
    let no = |s: &str| ClipMisfit(s.to_string());
    if is_footagefix_output(clip) {
        return Err(no("it is a FootageFix output, not a camera original"));
    }
    let reference = Reference::open(clip).map_err(|_| no("it is not a readable MP4 or MOV"))?;
    let Some(v) = reference.video_track() else {
        return Err(no("it has no video track"));
    };
    let clip_family = family_of(v.codec);
    let src = FileSource::open(&d.path).map_err(|_| no("the broken file cannot be read"))?;
    let start = d
        .payload_offset
        .ok_or_else(|| no("the broken file holds no media data"))?;
    if let Some(f) = payload_family(&src, start).filter(|f| *f != clip_family) {
        return Err(ClipMisfit(format!(
            "its video is {clip_family}; these files are {f}"
        )));
    }
    let scanner = super::default_scanner().ok_or_else(|| no("the frame scanner is missing"))?;
    let mut ctx = super::planning_context(Some(ReferenceSource::File(clip.to_path_buf())));
    ctx.cancel = cancel.clone();
    let mut c = Cand::new(clip_settings(reference, clip, SettingsKind::UserClip), 0);
    let end = src.size().min(start.saturating_add(PROBE_FULL));
    c.probe(&src, start..end, &scanner, &ctx);
    let share = c.covered as f64 / c.probed.max(1) as f64;
    if c.frames < 3 || share < 0.5 {
        return Err(no("its settings do not read these files (another mode)"));
    }
    Ok(ClipFit {
        frames: c.frames,
        share,
    })
}

// ---------------------------------------------------------------------------------------------
// The stream's own parameter sets
// ---------------------------------------------------------------------------------------------

/// Parameter sets found in the payload, and what they say.
#[derive(Clone, Debug)]
pub struct InBandVideo {
    pub hevc: bool,
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f64>,
    pub chroma: u32,
    pub bit_depth: u32,
    pub bit_depth_chroma: u32,
}

/// Bytes searched for in-band parameter sets: the first 4 MiB of the payload. The search
/// visits every byte once (a parameter set run is parsed only where its first bytes match),
/// so it costs a few milliseconds per file.
pub const INBAND_SCAN: usize = 4 << 20;

/// Looks for a run of length-prefixed parameter sets (VPS, SPS, PPS) in the first 4 MiB.
pub fn inband_video(src: &FileSource, start: u64) -> Option<InBandVideo> {
    let buf = start_of(src, start)?;
    inband_video_in(&buf)
}

/// [`inband_video`] on bytes. Only the first [`INBAND_SCAN`] bytes are searched.
pub fn inband_video_in(buf: &[u8]) -> Option<InBandVideo> {
    let buf = &buf[..buf.len().min(INBAND_SCAN)];
    let n = buf.len();
    let mut i = 0;
    let mut best: Option<InBandVideo> = None;
    while i + 6 < n {
        let len = be32(&buf[i..]) as usize;
        if !(4..=4096).contains(&len) || i + 4 + len > n {
            i += 1;
            continue;
        }
        let h = buf[i + 4];
        let hevc_sps = h == 0x42 && buf[i + 5] == 0x01;
        let hevc_vps = h == 0x40 && buf[i + 5] == 0x01;
        let avc_sps = h & 0x9f == 0x07 && h & 0x60 != 0;
        if !(hevc_sps || hevc_vps || avc_sps) {
            i += 1;
            continue;
        }
        let hevc = hevc_sps || hevc_vps;
        // Walk the run of parameter sets (and SEI) that starts here.
        let mut v = InBandVideo {
            hevc,
            vps: Vec::new(),
            sps: Vec::new(),
            pps: Vec::new(),
            width: 0,
            height: 0,
            fps: None,
            chroma: 1,
            bit_depth: 8,
            bit_depth_chroma: 8,
        };
        let mut j = i;
        while j + 6 < n {
            let l = be32(&buf[j..]) as usize;
            if l < 2 || j + 4 + l > n || l > 1 << 16 {
                break;
            }
            let nal = &buf[j + 4..j + 4 + l];
            if nal[0] & 0x80 != 0 {
                break;
            }
            if hevc {
                match (nal[0] >> 1) & 0x3f {
                    32 => v.vps.push(nal.to_vec()),
                    33 => v.sps.push(nal.to_vec()),
                    34 => v.pps.push(nal.to_vec()),
                    35 | 39 | 40 => {}
                    _ => break,
                }
            } else {
                match nal[0] & 0x1f {
                    7 => v.sps.push(nal.to_vec()),
                    8 => v.pps.push(nal.to_vec()),
                    6 | 9 | 13 => {}
                    _ => break,
                }
            }
            j += 4 + l;
        }
        let ok = if hevc {
            !v.vps.is_empty()
                && !v.pps.is_empty()
                && v.sps.first().is_some_and(|s| {
                    hevc::parse_sps(&unescape(&s[2..])).is_ok_and(|p| {
                        v.width = p.display.0;
                        v.height = p.display.1;
                        v.fps = p.ext.as_ref().and_then(|e| e.fps);
                        v.chroma = p.chroma_format_idc;
                        v.bit_depth = p.bit_depth;
                        v.bit_depth_chroma = p.bit_depth_chroma;
                        p.width > 0 && p.height > 0
                    })
                })
        } else {
            !v.pps.is_empty()
                && v.sps.first().is_some_and(|s| {
                    avc::parse_sps(&unescape(&s[1..])).is_ok_and(|p| {
                        v.width = p.display.0;
                        v.height = p.display.1;
                        v.fps = p.fps;
                        p.width > 0 && p.height > 0
                    })
                })
        };
        if ok {
            // Some recordings start with a tiny placeholder frame (a thumbnail or a test
            // frame). Prefer the largest real picture among the parameter sets in the first
            // megabytes.
            let area = |b: &InBandVideo| b.width as u64 * b.height as u64;
            if best.as_ref().is_none_or(|b| area(&v) > area(b)) {
                best = Some(v);
            }
            // The run is read; continue after it.
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    best
}

/// What an in-band reference was built from, so the audio rate can be corrected after the
/// scan (44.1 and 48 kHz AAC frames look alike).
#[derive(Clone, Debug)]
pub struct InBandSpec {
    video: Atom,
    audio: Option<InBandAudio>,
    quicktime: bool,
    fps: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum InBandAudio {
    Aac { rate: u32, channels: u16 },
    Pcm(PcmCand),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PcmCand {
    Twos16,
    Sowt16,
    In24,
}

impl InBandSpec {
    fn reference(&self, path: &Path) -> Option<Reference> {
        let mut traks = vec![self.video.clone()];
        match self.audio {
            Some(InBandAudio::Aac { rate, channels }) => {
                traks.push(synth::aac_trak(2, channels, rate, 0)?);
            }
            Some(InBandAudio::Pcm(p)) => traks.push(pcm_trak(2, p)),
            None => {}
        }
        let moov = synth::movie(traks).ok()?;
        Reference::from_parts(path, 0, synth::plain_ftyp(self.quicktime), moov).ok()
    }

    /// The AAC sample rate, when the audio is AAC.
    pub fn aac_rate(&self) -> Option<u32> {
        match self.audio {
            Some(InBandAudio::Aac { rate, .. }) => Some(rate),
            _ => None,
        }
    }

    pub fn fps(&self) -> f64 {
        self.fps
    }

    /// The same reference with another AAC sample rate.
    pub fn with_rate(&self, path: &Path, rate: u32) -> Option<Reference> {
        let mut s = self.clone();
        if let Some(InBandAudio::Aac { channels, .. }) = s.audio {
            s.audio = Some(InBandAudio::Aac { rate, channels });
        }
        s.reference(path)
    }
}

/// The sample rate of a track of plain AAC (AAC-LC) at 48 or 44.1 kHz.
pub fn plain_aac_rate(r: &Reference) -> Option<u32> {
    let t = r.tracks.iter().find(|t| t.codec.0 == *b"mp4a")?;
    let trak = r.moov.children().get(t.moov_index)?;
    let stsd = trak
        .find(&[b"mdia", b"minf", b"stbl", b"stsd"])?
        .payload()?;
    aac_config_at(stsd).map(|(_, rate)| rate)
}

/// Where the AAC settings of an `stsd` start, and the sample rate they name.
fn aac_config_at(stsd: &[u8]) -> Option<(usize, u32)> {
    let esds = stsd.windows(4).position(|w| w == b"esds")? + 8;
    (esds..stsd.len()).find_map(|i| {
        if stsd[i] != 5 {
            return None;
        }
        // The length takes one byte, or four with the first three 0x80.
        let n = i
            + 1
            + stsd[i + 1..]
                .iter()
                .take(3)
                .take_while(|&&b| b == 0x80)
                .count();
        let (len, a, b) = (*stsd.get(n)?, *stsd.get(n + 1)?, *stsd.get(n + 2)?);
        if !(2..=5).contains(&len) || a >> 3 != 2 {
            return None;
        }
        match (a & 7) << 1 | b >> 7 {
            3 => Some((n + 1, 48_000)),
            4 => Some((n + 1, 44_100)),
            _ => None,
        }
    })
}

/// The same settings with the other AAC sample rate (48 or 44.1 kHz). The two share their coding
/// tables, so frames of one read well as the other and only play at the wrong speed.
pub fn with_plain_aac_rate(r: &Reference, rate: u32) -> Option<Reference> {
    let index: u8 = match rate {
        48_000 => 3,
        44_100 => 4,
        _ => return None,
    };
    let mut moov = r.moov.clone();
    for t in r.tracks.iter().filter(|t| t.codec.0 == *b"mp4a") {
        let trak = moov.children_mut().get_mut(t.moov_index)?;
        let stsd = trak.find_mut(&[b"mdia", b"minf", b"stbl", b"stsd"])?;
        let mut p = stsd.payload()?.to_vec();
        let (at, old) = aac_config_at(&p)?;
        p[at] = (p[at] & !7) | index >> 1;
        p[at + 1] = (p[at + 1] & 0x7f) | (index & 1) << 7;
        // The sample entry names the rate too, in 16.16 fixed point.
        let named = p.get_mut(8 + 32..8 + 36)?;
        if named == (old << 16).to_be_bytes() {
            named.copy_from_slice(&(rate << 16).to_be_bytes());
        }
        *stsd = Atom::leaf(b"stsd", p);
        let mdhd = trak.find_mut(&[b"mdia", b"mdhd"])?;
        let mut h = mdhd.payload()?.to_vec();
        let at = if *h.first()? == 1 { 20 } else { 12 };
        let scale = h.get_mut(at..at + 4)?;
        // Sound counted in another unit than its own samples is left alone.
        if scale != old.to_be_bytes() {
            return None;
        }
        scale.copy_from_slice(&rate.to_be_bytes());
        *mdhd = Atom::leaf(b"mdhd", h);
    }
    Reference::from_parts(&r.path, r.file_size, r.ftyp.clone(), moov).ok()
}

/// A 48 kHz stereo track. The byte order is settled later, by the sound itself (`pcm_order`).
fn pcm_trak(id: u32, p: PcmCand) -> Atom {
    let mut t = synth::pcm_trak(id, synth::PcmKind::Twos);
    let format = entries::Pcm {
        rate: 48_000,
        channels: 2,
        bits: if p == PcmCand::In24 { 24 } else { 16 },
        big_endian: p == PcmCand::Twos16,
        float: false,
    };
    if let Some(stsd) = t.find_mut(&[b"mdia", b"minf", b"stbl", b"stsd"]) {
        let mut pl = vec![0, 0, 0, 0, 0, 0, 0, 1];
        pl.extend(entries::pcm(&format));
        *stsd = Atom::leaf(b"stsd", pl);
    }
    if let Some(stsz) = t.find_mut(&[b"mdia", b"minf", b"stbl", b"stsz"]) {
        *stsz = crate::mp4::tables::build_stsz_fixed(format.frame_bytes(), 0);
    }
    t
}

/// The first ProRes frame in `buf`: a size, `icpf`, and a frame header with a legal size,
/// version and a picture size. One frame is enough: a 4K or 8K frame can fill megabytes.
fn prores_frame(buf: &[u8]) -> Option<usize> {
    let mut i = 0;
    while let Some(k) = buf
        .get(i + 4..)
        .and_then(|b| b.windows(4).position(|w| w == b"icpf"))
    {
        let at = i + k;
        if let Some(h) = buf.get(at..at + 22) {
            let size = be32(h) as usize;
            let hdr = u16::from_be_bytes([h[8], h[9]]) as usize;
            let version = u16::from_be_bytes([h[10], h[11]]);
            let w = u16::from_be_bytes([h[16], h[17]]);
            let ht = u16::from_be_bytes([h[18], h[19]]);
            if size > 1024 && (20..=1024).contains(&hdr) && version <= 1 && w > 0 && ht > 0 {
                return Some(at);
            }
        }
        i = at + 1;
    }
    None
}

/// ProRes frame rate codes (Apple ProRes bitstream syntax, `frame_rate_code`).
fn prores_rate(code: u8) -> Option<f64> {
    Some(match code {
        1 => 24000.0 / 1001.0,
        2 => 24.0,
        3 => 25.0,
        4 => 30000.0 / 1001.0,
        5 => 30.0,
        6 => 50.0,
        7 => 60000.0 / 1001.0,
        8 => 60.0,
        9 => 100.0,
        10 => 120000.0 / 1001.0,
        11 => 120.0,
        _ => return None,
    })
}

/// The frame rate that Canon's own index gives: how much sound belongs to how many pictures.
fn canon_rate(src: &FileSource, start: u64, head: &[u8]) -> Option<f64> {
    if !head
        .windows(20)
        .any(|w| w.starts_with(b"repi") && crate::scan::repi_header(w).is_some())
    {
        return None;
    }
    let index = crate::repi::walk_window(src, start, 40, 32 << 20, &mut |_| true).ok()?;
    let lay = crate::layout::analyze(src, &index, "");
    let sure = lay.frame_rate_source != crate::layout::RateSource::GroupSize
        && lay.frame_rate_twin.is_none();
    lay.frame_rate.filter(|_| sure).map(|r| r.fps())
}

/// The frame rate the recording states: in Canon's index, or in its own video stream, in ProRes frame headers or in H.264
/// and HEVC parameter sets repeated in the stream.
pub fn stated_rate(src: &FileSource, start: u64) -> Option<f64> {
    let buf = start_of(src, start)?;
    if let Some(fps) = canon_rate(src, start, &buf) {
        return Some(fps);
    }
    if let Some(at) = prores_frame(&buf) {
        return prores_rate(buf.get(at + 21)? & 0x0f);
    }
    inband_video_in(&buf)?.fps
}

/// The video track built from the stream itself, with its frame rate.
fn inband_video_trak(src: &FileSource, start: u64) -> Option<(Atom, f64, String)> {
    let buf = start_of(src, start)?;
    // ProRes: every frame says its size, chroma format and rate.
    let prores = match crate::diagnose::find_frames(&buf) {
        Some((at, "ProRes")) => Some(at),
        Some(_) => None,
        None => prores_frame(&buf),
    };
    if let Some(at) = prores {
        let h = buf.get(at..at + 22)?;
        let w = u16::from_be_bytes([h[16], h[17]]) as u32;
        let ht = u16::from_be_bytes([h[18], h[19]]) as u32;
        let chroma = h[20] >> 6;
        let fps = prores_rate(h[21] & 0x0f);
        let kind: &[u8; 4] = if chroma == 3 { b"ap4h" } else { b"apcn" };
        let fps = fps.unwrap_or(30000.0 / 1001.0);
        let (ts, delta) = synth::rate_for(fps);
        // ProRes entries carry no configuration box: an empty `free` keeps the entry valid.
        let entry = synth::visual_entry(kind, w, ht, &Atom::leaf(b"free", Vec::new()));
        let t = synth::video_trak(1, entry, ts, delta, (w, ht));
        return Some((t, fps, format!("ProRes frames ({w}x{ht})")));
    }
    if let Some(f) = framed(src, start).filter(|f| f.kind == FramedKind::Av1) {
        let head = crate::codec::av1::obu_header(&f.sequence)?.header_len;
        let config = crate::container::codecs::av1c(&f.sequence[head..], &f.sequence)?;
        let fps = 30.0;
        let (ts, delta) = synth::rate_for(fps);
        let entry = synth::visual_entry(b"av01", f.width, f.height, &Atom::leaf(b"av1C", config));
        let t = synth::video_trak(1, entry, ts, delta, (f.width, f.height));
        let what = format!("AV1 sequence headers ({}x{})", f.width, f.height);
        return Some((t, fps, what));
    }
    let v = inband_video_in(&buf)?;
    let fps = v.fps.unwrap_or(30000.0 / 1001.0);
    let (ts, delta) = synth::rate_for(fps);
    let (config, kind): (Atom, &[u8; 4]) = if v.hevc {
        let rbsp = unescape(&v.sps[0][2..]);
        (
            synth::hvcc(
                &v.vps,
                &v.sps,
                &v.pps,
                &rbsp,
                v.chroma,
                v.bit_depth,
                v.bit_depth_chroma,
            )?,
            b"hev1",
        )
    } else {
        (synth::avcc(&v.sps, &v.pps)?, b"avc3")
    };
    let entry = synth::visual_entry(kind, v.width, v.height, &config);
    let t = synth::video_trak(1, entry, ts, delta, (v.width, v.height));
    let what = format!(
        "{} parameter sets repeated in the stream ({}x{}{})",
        if v.hevc { "HEVC" } else { "H.264" },
        v.width,
        v.height,
        v.fps.map_or(
            ", frame rate not stated: 29.97 fps assumed".into(),
            |f| format!(", {} fps", crate::layout::fps_text(f))
        )
    );
    Some((t, fps, what))
}

/// Candidates built from the stream itself: the video track plus each common audio layout.
fn inband_candidates(
    d: &Diagnosis,
    src: &FileSource,
    start: u64,
    family: Option<&str>,
) -> Vec<Cand> {
    if !matches!(family, Some("H.264" | "HEVC" | "ProRes" | "AV1")) {
        return Vec::new();
    }
    let Some((video, fps, what)) = inband_video_trak(src, start) else {
        return Vec::new();
    };
    let quicktime = is_mov(d);
    let mut audios: Vec<Option<InBandAudio>> = vec![None];
    for (rate, channels) in [(48_000, 2), (44_100, 2), (48_000, 1), (44_100, 1)] {
        audios.push(Some(InBandAudio::Aac { rate, channels }));
    }
    for p in [PcmCand::Sowt16, PcmCand::Twos16, PcmCand::In24] {
        audios.push(Some(InBandAudio::Pcm(p)));
    }
    let mut out = Vec::new();
    for audio in audios {
        let spec = InBandSpec {
            video: video.clone(),
            audio,
            quicktime,
            fps,
        };
        let Some(reference) = spec.reference(&d.path) else {
            continue;
        };
        let c = Cand::new(
            Settings {
                reference,
                source: SettingsSource {
                    kind: SettingsKind::InBand,
                    detail: what.clone(),
                    description: format!("the stream's own settings: {what}"),
                },
                learn_layout: false,
                own_recording: false,
                creation_time: None,
                inband: matches!(audio, Some(InBandAudio::Aac { .. })).then(|| spec.clone()),
                varies: false,
                assumed_aac: false,
                clip_decodes: None,
                tones: Tones::Sure,
                notes: Vec::new(),
            },
            1,
        );
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_longer_model_name_hides_the_shorter_one_in_the_same_place() {
        let models = ["iPhone 11".to_string(), "iPhone 11 Pro".to_string()];
        let only = named_in(b"\0\0iPhone 11 Pro\0\0", &models);
        assert_eq!(only, vec!["iPhone 11 Pro".to_string()]);
        let both = named_in(b"iPhone 11 Pro, and iPhone 11\0", &models);
        assert_eq!(both.len(), 2, "{both:?}");
        assert!(named_in(b"ILCE-7M4A", &["ILCE-7M4".to_string()]).is_empty());
    }

    fn nal(len_prefixed: &mut Vec<u8>, n: &[u8]) {
        len_prefixed.extend_from_slice(&(n.len() as u32).to_be_bytes());
        len_prefixed.extend_from_slice(n);
    }

    /// The profiles of the other codecs find nothing in ProRes, slowly.
    #[test]
    fn prores_frames_name_their_codec() {
        let mut d = Vec::new();
        for _ in 0..3 {
            d.extend(2000u32.to_be_bytes());
            d.extend(b"icpf");
            d.resize(d.len() + 1992, 0x5a);
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("frames");
        std::fs::write(&p, &d).unwrap();
        assert_eq!(
            payload_family(&FileSource::open(&p).unwrap(), 0),
            Some("ProRes")
        );
    }

    /// Most H.264 profiles find the frames of an H.264 recording equally well. Whatever their
    /// number, the picture settings of each one get their decode.
    #[test]
    fn no_picture_settings_are_left_out_of_a_tie() {
        let all: Vec<Cand> = crate::bank::bank()
            .iter()
            .filter(|p| p.codec == "avc1")
            .filter_map(|p| {
                let s = clip_settings(
                    p.to_reference().ok()?,
                    Path::new("profile"),
                    SettingsKind::AutoClip,
                );
                Some(Cand::new(s, 2))
            })
            .collect();
        let picture = |c: &Cand| Picture::from_entry(&c.settings.reference.video_entry()?);
        let kinds: Vec<Picture> = all.iter().filter_map(picture).collect();
        assert!(kinds.len() > MAX_TIED);
        let mut left = all;
        limit_tied(&mut left, 5);
        for k in &kinds {
            let kept = |c: &Cand| picture(c).is_some_and(|p| p.same_settings(k));
            assert!(left.iter().any(kept));
        }
        assert!(left.len() < kinds.len());
    }

    /// The end of the probe can cut off a frame that settings without sound still find.
    #[test]
    fn a_frame_or_two_do_not_decide() {
        let r = crate::bank::bank()[0].to_reference().unwrap();
        let s = clip_settings(r, Path::new("profile"), SettingsKind::AutoClip);
        let cand = |frames, video_bytes| Cand {
            frames,
            video_bytes,
            ..Cand::new(s.clone(), 2)
        };
        assert!(cand(12, 6_357_830).as_many((13, 7_590_060)));
        assert!(!cand(10, 6_357_830).as_many((13, 7_590_060)));
        // With one frame in the probe, nothing is close.
        assert!(!cand(0, 0).as_many((1, 1_656_363)));
        assert!(cand(130, 9_950_000).as_many((134, 10_000_000)));
    }

    /// Sony's camera data is no sound. Settings that take it for sound find more of it than the right
    /// ones, and must not come first for that.
    #[test]
    fn camera_data_taken_for_sound_is_no_advantage() {
        let r = crate::bank::bank()[0].to_reference().unwrap();
        // The numbers of a Sony recording: the first settings fit its blocks, the others do not.
        let cand = |name: &str, sound_bytes, covered, blocks: bool, mean_frame| Cand {
            frames: 36,
            video_bytes: 7_501_405,
            sound_bytes,
            covered,
            mean_seen: 208_372.0,
            mean_frame: Some(mean_frame),
            scan: blocks.then(|| {
                let scan = ScanOutput {
                    layout_fits: true,
                    ..Default::default()
                };
                (scan, Vec::new())
            }),
            ..Cand::new(
                clip_settings(r.clone(), Path::new(name), SettingsKind::AutoClip),
                2,
            )
        };
        let right = || cand("right", 192_192, 8_200_477, true, 196_260.0);
        let greedy = |mean| cand("greedy", 530_112, 8_031_517, false, mean);
        let silent = || cand("silent", 0, 7_501_405, false, 208_372.0);
        let first = |mut c: Vec<Cand>| {
            best_first(&mut c, 7_651_174);
            c[0].settings.source.detail.clone()
        };
        // The size of the frames speaks for the others, but it is a weak hint.
        assert_eq!(first(vec![greedy(208_372.0), silent(), right()]), "right");
        // Sound still counts.
        assert_eq!(first(vec![silent(), greedy(577_049.0)]), "greedy");
    }

    #[test]
    fn finds_inband_h264_parameter_sets_with_frame_rate() {
        // 1920x1080 High profile SPS with VUI timing 30000/1001 (x264 defaults), and a PPS.
        let sps = [
            0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0xc0, 0x44, 0x00,
            0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xf0, 0x3c, 0x60, 0xc6, 0x58,
        ];
        let pps = [0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];
        let mut buf = vec![0x11; 1000];
        nal(&mut buf, &sps);
        nal(&mut buf, &pps);
        nal(&mut buf, &[0x65, 0x88, 0x84, 0x00, 0x33]);
        buf.extend_from_slice(&[0x22; 100]);
        let v = inband_video_in(&buf).expect("parameter sets");
        assert!(!v.hevc);
        assert_eq!((v.width, v.height), (1920, 1080));
        let fps = v.fps.expect("VUI timing");
        assert!((fps - 30.0).abs() < 0.5, "{fps}");
        let c = synth::avcc(&v.sps, &v.pps).unwrap();
        let cfg = avc::AvcConfig::from_avcc(c.payload().unwrap()).unwrap();
        assert_eq!(cfg.sps.len(), 1);
    }

    #[test]
    fn one_large_prores_frame_is_enough_to_know_the_codec() {
        let mut buf = vec![0x55u8; 100];
        let at = buf.len();
        buf.extend_from_slice(&(6_000_000u32).to_be_bytes());
        buf.extend_from_slice(b"icpf");
        buf.extend_from_slice(&[0, 148, 0, 0, b'a', b'p', b'l', b'0']);
        buf.extend_from_slice(&5472u16.to_be_bytes());
        buf.extend_from_slice(&3078u16.to_be_bytes());
        buf.extend_from_slice(&[0x80, 0x04]);
        buf.extend_from_slice(&[0x11; 200]);
        assert_eq!(prores_frame(&buf), Some(at));
        assert_eq!(prores_rate(buf[at + 21] & 0x0f), Some(30000.0 / 1001.0));
        assert_eq!(prores_frame(&buf[at + 1..]), None);
    }

    #[test]
    fn footagefix_outputs_are_never_references() {
        assert!(is_footagefix_output(Path::new("/x/GX010001_repaired.MP4")));
        assert!(is_footagefix_output(Path::new(
            "/x/.a_repaired.MP4.footagefix-work/generic_scan.mp4"
        )));
        assert!(!is_footagefix_output(Path::new("/x/GX010001.MP4")));
    }

    #[test]
    fn nearby_search_walks_folder_siblings_and_card_root() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let dcim = root.join("DCIM");
        let a = dcim.join("100GOPRO");
        let b = dcim.join("101GOPRO");
        let other = root.join("MISC");
        for d in [&a, &b, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let broken = a.join("GX010003.MP4");
        for p in [
            broken.clone(),
            a.join("GX010002.MP4"),
            a.join("GX010002_repaired.MP4"),
            b.join("GX010010.MP4"),
            other.join("clip.mov"),
            a.join("notes.txt"),
        ] {
            std::fs::write(&p, b"x").unwrap();
        }
        let found = nearby_clips(&broken, root);
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names[0], "GX010002.MP4", "same folder first: {names:?}");
        assert!(names.contains(&"GX010010.MP4".to_string()), "{names:?}");
        assert!(
            names.contains(&"clip.mov".to_string()),
            "card root: {names:?}"
        );
        assert!(!names.iter().any(|n| n.contains("_repaired")), "{names:?}");
        assert!(!names.contains(&"GX010003.MP4".to_string()), "{names:?}");
    }
}
