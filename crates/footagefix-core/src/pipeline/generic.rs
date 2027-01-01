//! Files without an index and without Canon's recovery index: the scanner interface and the
//! `generic_scan` strategy.
//!
//! A phone, drone, action camera or screen recorder that loses power leaves an MP4/MOV whose
//! `mdat` holds the media but whose `moov` (the index) was never written. Rebuilding it takes
//! two things:
//!
//! 1. **Track templates**: the codec settings of each track (the `stsd` sample entry) and the
//!    timing. In this version they come from a healthy clip recorded with the same settings.
//! 2. **A scanner** that walks the unindexed bytes and says which bytes are which track's
//!    samples ([`UnindexedScanner`]). [`crate::scan::Scanner`] implements it and
//!    [`super::default_scanner`] returns it.
//!
//! [`GenericScan`] then writes `ftyp + moov + mdat` with the existing MP4 writer.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::codec::{FrameAnalyzer, FrameInfo, VideoCodec};
use crate::diagnose::unfinished::Unfinished;
use crate::diagnose::{Container, Diagnosis, MoovState};
use crate::error::{Error, Result};
use crate::fourcc::FourCC;
use crate::mapping::{Chunk, TrackPlan};
use crate::mp4::reference::{RefTrack, Reference, TrackKind};
use crate::mp4::tables::MP4_EPOCH_OFFSET;
use crate::mp4::writer::{self, MoovOptions, TrackOutput};
use crate::read_at::{FileSource, ReadAt};
use crate::repair::ReferenceSource;
use crate::timing;

use super::audiofit::Hold;
use super::picture::{Picture, VideoEntry};
use super::rate::{self, Known, LikelyRate, Measured, RateBasis};
use super::settings::SettingsKind;
use super::{
    Applicability, Candidate, Context, Expectation, Loss, LossKind, Outcome, PipelineEvent,
    Strategy, StrategyId,
};

// ---------------------------------------------------------------------------------------------
// Interface for the scanner (implemented in src/scan/)
// ---------------------------------------------------------------------------------------------

/// One output track the scanner may assign bytes to. Built from a reference clip's `trak`
/// (later also from in-band parameter sets).
#[derive(Clone, Debug)]
pub struct TrackTemplate {
    /// `vide`, `soun`, `tmcd`, `meta`, ...
    pub handler: FourCC,
    /// Sample entry type: `avc1`, `hvc1`, `mp4a`, `ipcm`, `twos`, ...
    pub codec: FourCC,
    /// The raw `stsd` sample entry, its 8-byte header included.
    pub sample_entry: Vec<u8>,
    pub timescale: u32,
    /// Constant sample duration in `timescale` ticks, when known.
    pub sample_duration: Option<u32>,
    /// PCM: bytes per audio frame (all channels).
    pub pcm_frame_bytes: Option<u32>,
}

/// What the scanner works on.
pub struct ScanInput<'a> {
    pub src: &'a (dyn ReadAt + Sync),
    /// The unindexed `mdat` payload.
    pub range: Range<u64>,
    pub tracks: &'a [TrackTemplate],
    /// From the video template's `avcC`/`hvcC` (1, 2 or 4).
    pub nal_length_size: u8,
    /// The healthy clip the templates came from, when there is one. A scanner may learn the
    /// device's chunk layout from its sample table.
    pub reference: Option<&'a Reference>,
}

/// One sample the scanner found.
#[derive(Clone, Debug, PartialEq)]
pub struct ScannedSample {
    /// Index into [`ScanInput::tracks`].
    pub track: usize,
    pub offset: u64,
    pub size: u32,
    pub keyframe: bool,
    /// Decode time in the track timescale, when known.
    pub time_hint: Option<i64>,
}

/// What the scanner found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanOutput {
    /// Sorted by offset. Samples of one track are in decode order. A PCM sample is a run of
    /// whole audio frames (`size % pcm_frame_bytes == 0`); every other sample is one access
    /// unit.
    pub samples: Vec<ScannedSample>,
    /// Bytes no track claimed.
    pub unassigned: Vec<Range<u64>>,
    /// Plain sentences for the report.
    pub notes: Vec<String>,
    /// How long each video frame lasts, by file offset, in ticks of the video track, when it was
    /// worked out after the scan. Empty: every frame lasts as long as the others.
    pub frame_lengths: HashMap<u64, u32>,
    /// Set when the file's layout says how many pictures belong where: `(pictures before, lost
    /// pictures)` of each damaged place. Sound and picture then start together, and the places
    /// of the sound in the file say nothing about lost sound.
    pub lost_pictures: Option<Vec<(usize, usize)>>,
    /// The sound of a part of such a layout is exactly as long as its pictures: frame rate and sound
    /// of the settings are right.
    pub layout_fits: bool,
}

/// Scanner progress: bytes of [`ScanInput::range`] done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanProgress {
    pub done: u64,
    pub total: u64,
}

/// Walks an unindexed `mdat` and assigns its bytes to tracks.
pub trait UnindexedScanner: Send + Sync {
    fn name(&self) -> &'static str;
    fn scan(
        &self,
        input: &ScanInput,
        events: &mut dyn FnMut(ScanProgress),
        cancel: &AtomicBool,
    ) -> Result<ScanOutput>;
}

// ---------------------------------------------------------------------------------------------
// Templates from a reference clip
// ---------------------------------------------------------------------------------------------

/// The first sample entry of a reference track, header included.
fn sample_entry(reference: &Reference, i: usize) -> Option<Vec<u8>> {
    let trak = reference.trak(&reference.tracks[i]);
    let stsd = trak
        .find(&[b"mdia", b"minf", b"stbl", b"stsd"])?
        .payload()?;
    let size = u32::from_be_bytes(stsd.get(8..12)?.try_into().ok()?) as usize;
    stsd.get(8..8 + size).map(<[u8]>::to_vec)
}

/// One template per reference track, in the reference's track order.
pub fn templates_from(reference: &Reference) -> Vec<TrackTemplate> {
    reference
        .tracks
        .iter()
        .enumerate()
        .map(|(i, t)| TrackTemplate {
            handler: t.handler,
            codec: t.codec,
            sample_entry: sample_entry(reference, i).unwrap_or_default(),
            timescale: t.timescale,
            sample_duration: Some(t.sample_delta),
            pcm_frame_bytes: if t.kind == TrackKind::PcmAudio {
                // The entry's own frame size first (QuickTime v1/v2 extensions), then the
                // channel count and bit depth, then the fixed sample size.
                sample_entry(reference, i)
                    .and_then(|e| crate::scan::entry::pcm_frame_bytes(&e, t.codec))
                    .or_else(|| {
                        t.audio.as_ref().and_then(|a| {
                            crate::scan::entry::frame_bytes(a.channels, a.bits_per_sample)
                        })
                    })
                    .or(Some(t.fixed_sample_size).filter(|&b| b > 0))
            } else {
                None
            },
        })
        .collect()
}

/// True when `path` holds a readable MP4/MOV with a video track.
fn healthy_clip(path: &Path) -> bool {
    Reference::open(path).is_ok_and(|r| r.video_track().is_some())
}

fn video_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                        matches!(
                            e.to_ascii_lowercase().as_str(),
                            "mp4" | "mov" | "insv" | "lrv"
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The clip whose settings the rebuild uses: the user's clip, the first healthy clip in the
/// user's folder, or (automatic) the first healthy clip with the same extension next to the
/// input (or next to the place FootageFix moved it from).
pub fn template_clip(d: &Diagnosis, reference: &ReferenceSource) -> Option<PathBuf> {
    match reference {
        ReferenceSource::File(p) => Some(p.clone()),
        ReferenceSource::Dir(dir) => video_files(dir).into_iter().find(|p| healthy_clip(p)),
        ReferenceSource::Auto => {
            let dir = crate::moved::home(&d.path);
            let ext = d.extension.clone().unwrap_or_default();
            let me = d.path.canonicalize().ok();
            video_files(&dir).into_iter().find(|p| {
                p.extension()
                    .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(&ext))
                    && p.canonicalize().ok() != me
                    && healthy_clip(p)
            })
        }
        ReferenceSource::Builtin => None,
    }
}

// ---------------------------------------------------------------------------------------------
// The strategy
// ---------------------------------------------------------------------------------------------

/// The error for a healthy clip whose video the scanner cannot follow yet. It names the codec,
/// so the user knows that another clip would not help.
fn unsupported_codec(codec: crate::FourCC, no_config: bool, detail: String) -> Error {
    let name = crate::diagnose::codec_name(codec);
    let known = matches!(&codec.0, b"avc1" | b"avc3" | b"hvc1" | b"hev1");
    if known && no_config {
        return Error::Unsupported(format!(
            "The healthy clip's {name} settings (avcC/hvcC) are missing from its sample entry, \
             so its frames cannot be read ({detail})."
        ));
    }
    Error::Unsupported(format!(
        "The video is {name}. Rebuilding a file without an index works for H.264, HEVC, Apple \
         ProRes and AV1 video so far; {name} frames cannot be found yet."
    ))
}

/// The same scan without the healthy clip a person chose: with the settings in the file itself or
/// inside FootageFix. The runner uses it when the clip does not fit, so that a clip never makes the
/// result worse.
pub struct BuiltinScan;

impl Strategy for BuiltinScan {
    fn id(&self) -> StrategyId {
        StrategyId::BuiltinScan
    }

    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability {
        if !matches!(ctx.reference, ReferenceSource::File(_)) {
            return Applicability::NotApplicable {
                why: "only for a file with a chosen healthy clip".into(),
            };
        }
        match GenericScan.applies(d, ctx) {
            Applicability::Applicable { .. } => Applicability::Applicable {
                why: "tried when the healthy clip does not fit".into(),
            },
            other => other,
        }
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        // "Use this clip anyway" was about the clip: without it, the file's own header counts again.
        let forced = ctx.repair.force_reference;
        let mut ctx = ctx.clone();
        ctx.reference = ReferenceSource::Builtin;
        ctx.repair.force_reference = false;
        let mut o = GenericScan.rebuild(self.id(), d, &ctx, out, events)?;
        if let Outcome::Candidate(c) = &mut o {
            if let Some(s) = &mut c.settings {
                s.description = if forced {
                    format!(
                        "{} (the healthy clip you chose gave no usable file)",
                        s.description
                    )
                } else {
                    format!(
                        "{} (the healthy clip you chose does not fit this recording)",
                        s.description
                    )
                };
            }
        }
        Ok(o)
    }
}

/// Rebuilds the index of an MP4/MOV without one: scanner output + a healthy clip's settings.
pub struct GenericScan;

impl Strategy for GenericScan {
    fn id(&self) -> StrategyId {
        StrategyId::GenericScan
    }

    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability {
        let na = |why: &str| Applicability::NotApplicable { why: why.into() };
        // Canon's own index is exact. The scan is only for a file whose settings are unknown:
        // the parameter sets inside the frames may still give them. A clip the person chose has
        // been judged by the Canon engine.
        let canon = d.canon.is_some();
        if canon
            && !(matches!(d.container, Container::Mp4 | Container::Mov)
                && matches!(
                    ctx.reference,
                    ReferenceSource::Auto | ReferenceSource::Builtin
                )
                && super::settings::clipless_possible(d))
        {
            return na("Canon's recovery index is used instead");
        }
        if d.unfinished == Some(Unfinished::BlackmagicRaw) {
            return na("Blackmagic RAW pictures are not scanned yet");
        }
        match (&d.container, &d.mp4) {
            (Container::Headerless, _) => {}
            // The fragments list the samples; only the settings are lost.
            (Container::FragmentedMp4, Some(m)) if m.moov != MoovState::Present => {}
            (Container::Mp4 | Container::Mov, Some(m)) => {
                if m.moov == MoovState::Present {
                    return na("the file has an index");
                }
                if m.mdat.as_ref().is_none_or(|x| x.payload_in_file == 0) {
                    return na("the file holds no media data");
                }
            }
            _ => return na("only MP4 and MOV payloads are scanned"),
        }
        if ctx.scanner.is_none() {
            return na("the frame scanner for files without an index is not built yet");
        }
        match &ctx.reference {
            ReferenceSource::File(_) => Applicability::Applicable {
                why: "media data without an index; settings from the healthy clip".into(),
            },
            ReferenceSource::Dir(_) if template_clip(d, &ctx.reference).is_some() => {
                Applicability::Applicable {
                    why: "media data without an index; settings from a clip in the folder".into(),
                }
            }
            ReferenceSource::Auto
                if !super::settings::nearby_clips(&d.path, &ctx.out_dir).is_empty() =>
            {
                Applicability::Applicable {
                    why: "media data without an index; settings from a healthy clip nearby, \
                          the file itself or a built-in profile"
                        .into(),
                }
            }
            _ if super::settings::clipless_possible(d) => Applicability::Applicable {
                why: "media data without an index; settings from the file itself or a \
                      built-in camera profile"
                    .into(),
            },
            _ => Applicability::NeedsReference {
                why: "the codec settings are not in the file; a healthy clip from the same \
                      camera with the same settings is needed"
                    .into(),
            },
        }
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        self.rebuild(self.id(), d, ctx, out, events)
    }
}

impl GenericScan {
    /// The scan, the settings and the new file, for both strategies.
    fn rebuild(
        &self,
        id: StrategyId,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        let scanner = ctx
            .scanner
            .clone()
            .ok_or_else(|| Error::Unsupported("the frame scanner is not built yet".into()))?;
        events(&PipelineEvent::Phase {
            strategy: id,
            message: "looking for the codec settings".into(),
        });
        // Its steps belong to the method that runs.
        let settings = {
            let mut own = |e: &PipelineEvent| match e {
                PipelineEvent::Progress {
                    stage, done, total, ..
                } => events(&PipelineEvent::Progress {
                    strategy: id,
                    stage: stage.clone(),
                    done: *done,
                    total: *total,
                }),
                PipelineEvent::Phase { message, .. } => events(&PipelineEvent::Phase {
                    strategy: id,
                    message: message.clone(),
                }),
                e => events(e),
            };
            super::settings::resolve(d, ctx, &scanner, &mut own)?
        };
        if d.container == Container::FragmentedMp4 {
            return super::fragments::rebuild(id, d, ctx, &settings, out, events);
        }
        let mut reference = settings.reference;
        let mut templates = templates_from(&reference);
        let vt = reference
            .video_track()
            .ok_or_else(|| Error::Unsupported("the healthy clip has no video track".into()))?
            .clone();
        let vf = vt.video.as_ref();
        // ProRes and AV1 frames delimit themselves and need no parameter sets; every other
        // codec needs its NAL unit configuration.
        let codec = video_codec(&reference)?;
        let src = FileSource::open(&d.path)
            .map_err(|e| Error::io(format!("cannot open {}", d.path.display()), e))?;
        let mut start = d
            .payload_offset
            .ok_or_else(|| Error::Unsupported("no media data".into()))?;
        // The diagnosis says where it was first sure of a frame. The data starts where the
        // zeros end: up to three groups of pictures earlier, or 2 s of sound that an iPhone
        // writes before the first frame. The scan finds its own way from there. The last zeros
        // may be the first bytes of a length.
        if d.container == Container::Headerless
            && start.saturating_sub(d.head_zero_bytes) <= HEAD_SEARCHED
        {
            start = start.min(d.head_zero_bytes.saturating_sub(3));
        }
        let payload_end = d
            .mp4
            .as_ref()
            .and_then(|m| m.mdat.as_ref())
            .map_or(src.size(), |m| start + m.payload_in_file);
        // Zero bytes at the end of the file were never written, except that ProRes and AV1
        // frames can end in zero padding: their frames carry exact sizes, so zeros are never
        // taken for a frame, and the scan keeps the whole file.
        let tail = if self_delimiting(vt.codec) {
            0
        } else {
            d.tail_zero_bytes
        };
        let end = payload_end.min(src.size().saturating_sub(tail)).max(start);
        events(&PipelineEvent::Phase {
            strategy: id,
            message: format!(
                "scanning {:.1} MB for frames with {}",
                (end - start) as f64 / 1e6,
                settings.source.description
            ),
        });
        let input = ScanInput {
            src: &src,
            range: start..end,
            tracks: &templates,
            nal_length_size: codec.as_ref().map_or(0, VideoCodec::length_size),
            reference: settings.learn_layout.then_some(&reference),
        };
        let scan = scanner.scan(
            &input,
            &mut |p| {
                events(&PipelineEvent::Progress {
                    strategy: id,
                    stage: "scanning".into(),
                    done: p.done,
                    total: p.total,
                })
            },
            &ctx.cancel,
        )?;
        let mut scan = scan;
        // No clip says how long the chunks of uncompressed sound are and which way round the camera
        // stores it: the sound does.
        if matches!(
            settings.source.kind,
            SettingsKind::BuiltinProfile | SettingsKind::InBand
        ) {
            if let Some((tracks, width, frame)) = super::pcm_order::tracks(&reference) {
                super::pcm_rows::mend(
                    &src,
                    &mut scan,
                    &tracks,
                    width,
                    frame,
                    !settings.learn_layout,
                )
                .map_err(|e| Error::io(format!("cannot read {}", d.path.display()), e))?;
            }
            if let Some(r) = super::pcm_order::corrected(&src, &scan, &reference) {
                reference = r;
                templates = templates_from(&reference);
            }
        }
        if codec.is_none() && vt.codec.0 != *b"av01" {
            drop_unfinished_prores_frame(&src, &mut scan);
        }
        drop_impossible_frames(
            &mut scan,
            templates.iter().position(|t| t.handler.0 == *b"vide"),
        );
        let mut notes = settings.notes.clone();
        // Frames before the first keyframe refer to a picture that is gone (a damaged or
        // missing start): they cannot be shown, and decoders report errors on them.
        let mut lead_lost = drop_before_first_keyframe(&mut scan, &reference);
        // Damage in the middle: frames that are damaged or need a lost picture are left out,
        // and the last good picture stands still until the recording can go on.
        // (Not where the file's layout already says what is lost: `lost_pictures` counts by the
        // pictures found.)
        let in_blocks = scan.lost_pictures.is_some();
        let parts = (codec.is_some())
            .then(|| Picture::from_entry(&reference.video_entry()?))
            .flatten();
        let closed = match templates.iter().position(|t| t.handler.0 == *b"vide") {
            Some(vi) if !in_blocks => super::holes::close(
                &src,
                &mut scan,
                vi,
                vt.codec,
                codec.as_ref(),
                parts.as_ref().map_or(&[], |p| p.pps()),
                templates[vi].sample_duration.unwrap_or(1).max(1),
            )?,
            _ => Default::default(),
        };
        lead_lost += closed.lead;
        let frame_s = vt.sample_seconds();
        if lead_lost > 0 {
            notes.push(format!(
                "{lead_lost} frame(s) before the first keyframe were left out: they need the \
                 lost picture before them"
            ));
        }
        // The camera's own habits, before this recording's rate replaces the clip's.
        let clip_bytes = reference_byte_rate(&reference);
        let mut likely: Vec<LikelyRate> = Vec::new();
        let mut varies = false;
        let mut sure = true;
        // Whether the length of the sound is known, not guessed together with the rate.
        let mut sound_known = true;
        let timed = !fragment_durations(&src, &scan).is_empty();
        let mut new_rate = None;
        if !timed {
            let vi = reference
                .tracks
                .iter()
                .position(|t| t.kind == TrackKind::Video)
                .unwrap_or(0);
            let stated = super::settings::stated_rate(&src, start);
            let mut sound = sound_rate(&scan, &reference, &templates, vi);
            // AAC frames of 44.1 and 48 kHz look alike. Without a clip or profile to say which,
            // the sound can settle one unknown: its own rate when the recording states the frame
            // rate, else both only when a single pair of standard rates fits.
            if let Some((spec, assumed)) = settings
                .inband
                .as_ref()
                .and_then(|s| Some((s, s.aac_rate()?)))
            {
                let aac = match stated {
                    Some(fps) => {
                        // The two rates are 9 % apart.
                        let found = sound
                            .filter(|m| m.error <= 0.04)
                            .map(|m| fps / m.fps * assumed as f64);
                        sound = None;
                        found.and_then(|rate| {
                            [48_000u32, 44_100, 32_000, 24_000, 22_050, 16_000]
                                .into_iter()
                                .min_by(|x, y| {
                                    let e = |r: u32| (r as f64 / rate - 1.0).abs();
                                    e(*x).total_cmp(&e(*y))
                                })
                        })
                    }
                    None => {
                        let pair = sound.and_then(|m| rate::joint(m, assumed));
                        sound = sound.zip(pair.as_ref()).map(|(m, p)| Measured {
                            fps: m.fps * p.0 as f64 / assumed as f64,
                            ..m
                        });
                        pair.map(|p| p.0)
                    }
                };
                sound_known = aac.is_some();
                if let Some(rate) = aac.filter(|&r| r != assumed) {
                    if let Some(r) = spec.with_rate(&d.path, rate) {
                        reference = r;
                        templates = templates_from(&reference);
                        notes.push(format!(
                            "the AAC sound is {rate} Hz: at that rate it is as long as the \
                             picture"
                        ));
                    }
                }
            }
            // A built-in profile's sound can be of the other rate. The picture tells: at the right
            // one, the frame rate is one that cameras have.
            if settings.source.kind == SettingsKind::BuiltinProfile || settings.assumed_aac {
                let assumed = super::settings::plain_aac_rate(&reference);
                if let Some((m, assumed)) = sound.zip(assumed) {
                    let other = rate::joint(m, assumed).filter(|p| p.0 != assumed);
                    let own = rate::rate_of(&reference.tracks[vi])
                        .is_some_and(|r| (r.fps() / m.fps - 1.0).abs() <= m.error);
                    if let Some((rate, _)) = other.filter(|_| !own && !settings.varies) {
                        if let Some(r) = super::settings::with_plain_aac_rate(&reference, rate) {
                            reference = r;
                            templates = templates_from(&reference);
                            sound = Some(Measured {
                                fps: m.fps * rate as f64 / assumed as f64,
                                ..m
                            });
                            notes.push(format!(
                                "the AAC sound is {rate} Hz: at that rate it is as long as the \
                                 picture"
                            ));
                        }
                    }
                }
            }
            let track = &reference.tracks[vi];
            varies = settings.varies || reference_varies(track);
            let basis = match settings.source.kind {
                SettingsKind::BuiltinProfile => Some(RateBasis::Profile),
                // Without a stated rate these settings hold a placeholder.
                SettingsKind::InBand => stated.map(|_| RateBasis::Recording),
                SettingsKind::InFileHeader => Some(RateBasis::Recording),
                _ => Some(RateBasis::Clip),
            };
            // A clip whose stream states the same rate was recorded in the same mode: its index
            // knows better than the stream how it was meant to play.
            let same_mode = stated
                .zip(stream_rate(codec.as_ref()))
                .is_some_and(|(a, b)| (a / b - 1.0).abs() < 5e-4);
            let known = Known {
                current: rate::rate_of(track)
                    .zip(basis)
                    .map(|(rate, basis)| LikelyRate { rate, basis }),
                stated: stated.filter(|_| !same_mode).and_then(rate::fraction),
                varies,
                nearby: match &ctx.reference {
                    ReferenceSource::Auto => {
                        rate::nearby(&super::settings::nearby_clips(&d.path, &ctx.out_dir), track)
                    }
                    _ => Vec::new(),
                },
            };
            let decision = rate::decide(sound, &known);
            new_rate = decision.rate;
            likely = decision.likely;
            sure = decision.sure;
            if let Some(l) = likely.first().filter(|_| new_rate.is_some()) {
                notes.push(format!(
                    "the frame rate is taken to be {} fps. {}",
                    crate::layout::fps_text(l.rate.fps()),
                    l.basis.sentence()
                ));
            }
        }
        let mtime = settings.creation_time.unwrap_or_else(|| {
            std::fs::metadata(&d.path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |t| t.as_secs() + MP4_EPOCH_OFFSET)
        });
        // The person said which frame rate it was. The recording's own record of each frame's
        // length, when it survived, is better than that.
        let chosen = ctx.frame_rate.filter(|_| !timed);
        if let Some(rate) = chosen.or(new_rate) {
            for t in &mut reference.tracks {
                if t.kind == TrackKind::Video {
                    (t.timescale, t.sample_delta) = rate.ticks();
                    t.mean_delta = t.sample_delta as f64;
                }
            }
        }
        let frame_s = reference
            .video_track()
            .map_or(frame_s, |t| t.sample_seconds());
        // Is the picture in step with the sound all the way when every frame lasts as long as the
        // others? When it is not, and sound and picture are finely mixed, the sound says when
        // each frame belongs.
        let mut in_step = false;
        if let Some(vi) = (reference.tracks.iter())
            .position(|t| t.kind == TrackKind::Video)
            .filter(|_| !timed && sound_known)
        {
            let step = templates[vi].sample_duration.unwrap_or(1).max(1) as i64;
            let knots = with_sound(&reference, &templates, |i, seconds| {
                rate::knots(&scan, vi, i, step, seconds)
            });
            let track = steady_track(&reference.tracks[vi]);
            let fps = track.timescale as f64 / track.sample_delta.max(1) as f64;
            in_step = knots.as_ref().is_some_and(|k| {
                // Where the sound can do better than "nearly", it does.
                let better = varies && chosen.is_none() && k.fine();
                k.off(fps)
                    <= if better {
                        rate::KNOT_SLACK
                    } else {
                        rate::IN_STEP
                    }
            });
            if let Some(k) = knots.filter(|k| !in_step && varies && chosen.is_none() && k.fine()) {
                let t = &mut reference.tracks[vi];
                // Fine enough that rounding does not show.
                t.timescale = 90_000;
                t.sample_delta = (90_000.0 / fps).round() as u32;
                t.mean_delta = t.sample_delta as f64;
                scan.frame_lengths = lengths_from_sound(&scan, &k, vi, t.timescale);
            }
        }
        // ProRes frames carry their picture size. A healthy clip recorded in another mode
        // gives the wrong size: the rebuilt file takes the frames' own.
        let mut opts = MoovOptions {
            // The provisional header is this recording's own: keep its date, place and
            // orientation.
            keep_reference_metadata: settings.own_recording,
            ..MoovOptions::default()
        };
        let mut size_note = None;
        if codec.is_none() && vt.codec.0 != *b"av01" {
            let vi = reference
                .tracks
                .iter()
                .position(|t| t.kind == TrackKind::Video);
            let first = scan.samples.iter().find(|s| Some(s.track) == vi);
            if let Some(h) = first.and_then(|s| src.read_vec(s.offset, 20).ok()) {
                if h.len() == 20 && &h[4..8] == b"icpf" {
                    let w = u16::from_be_bytes([h[16], h[17]]);
                    let ht = u16::from_be_bytes([h[18], h[19]]);
                    let entry = vf.map(|v| (v.width, v.height));
                    if w > 0 && ht > 0 && entry != Some((w, ht)) {
                        opts.picture_size = Some((w as u32, ht as u32));
                        size_note = Some(format!(
                            "the frames are {w}x{ht} pixels and the healthy clip's are {}; the \
                             rebuilt file uses the frames' size",
                            entry.map_or("unknown".into(), |(a, b)| format!("{a}x{b}"))
                        ));
                    }
                }
            }
        }
        let (built, summary) = write_rebuild(
            &reference,
            &templates,
            &src,
            &scan,
            out,
            &opts,
            mtime,
            &mut |done, total| {
                events(&PipelineEvent::Progress {
                    strategy: id,
                    stage: "writing".into(),
                    done,
                    total,
                });
                !ctx.cancelled()
            },
        )?;
        let unassigned: u64 = scan.unassigned.iter().map(|r| r.end - r.start).sum();
        // What a full recovery holds, for the scorer: the share of the media data placed in a
        // track (zero bytes are padding or never written, not media) and the reference
        // clip's data rate applied to the media data.
        let zeros = zero_bytes(&src, &scan.unassigned, ZERO_SAMPLE_BUDGET)?;
        let media_bytes = (end - start).saturating_sub(zeros);
        let covered_bytes: u64 = scan.samples.iter().map(|s| s.size as u64).sum();
        // A healthy clip of another picture size has another data rate: it says nothing about
        // how long this recording is.
        let bitrate_seconds = clip_bytes
            .filter(|_| opts.picture_size.is_none())
            .map(|r| media_bytes as f64 / r);
        let mut losses = Vec::new();
        let ref_videos = reference
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video)
            .count();
        if ref_videos > 1 {
            losses.push(
                Loss::new(
                    None,
                    format!(
                        "The healthy clip has {ref_videos} video tracks (one per lens or angle). \
                         Only the first was rebuilt; the frames of the others are left out."
                    ),
                )
                .kind(LossKind::Track),
            );
        }
        for (ti, t) in reference.tracks.iter().enumerate() {
            if t.kind == TrackKind::Video || built.plans.iter().any(|p| p.ref_track == ti) {
                continue;
            }
            // A guessed audio layout that found nothing is not a loss.
            if t.handler.0 == *b"soun" && settings.source.kind != SettingsKind::InBand {
                let name = crate::diagnose::codec_name(t.codec);
                let why = match &t.codec.0 {
                    b"apac" => {
                        " Apple does not publish the APAC format, so its packets cannot be found \
                         without the index."
                    }
                    b"Opus" => {
                        " Opus packets carry no length, so only constant-bit-rate Opus can be \
                         split without the index."
                    }
                    _ => "",
                };
                losses.push(
                    Loss::new(
                        None,
                        format!(
                            "The {name} audio track could not be rebuilt and was left out; the \
                             video and the other tracks were rebuilt.{why}"
                        ),
                    )
                    .kind(LossKind::Track),
                );
            }
        }
        // Where the lost time lies. The rebuilt file plays its frames one after another, so a
        // damaged stretch shortens it; its place in the recording is the frames before it plus
        // the earlier losses. Its length is its bytes at this file's own data rate.
        let vi = reference
            .tracks
            .iter()
            .position(|t| t.kind == TrackKind::Video);
        let frames = scan.samples.iter().filter(|s| Some(s.track) == vi).count();
        let recovered_s = frames as f64 * frame_s;
        let rate =
            (recovered_s > 0.0 && covered_bytes > 0).then(|| covered_bytes as f64 / recovered_s);
        let mut shift = 0.0;
        // Data before the first picture that says how to decode it was not even scanned.
        let skipped = start.saturating_sub(d.head_zero_bytes) >= GAP_MIN_OTHER;
        if let (Container::Headerless, true, Some(rate)) = (d.container, skipped, rate) {
            let s = start as f64 / rate;
            losses.push(
                Loss::new(
                    Some(s),
                    format!(
                        "The first {:.1} MB of the file hold no readable data: about {} at the \
                         start, by the file's data rate, is missing.",
                        start as f64 / 1e6,
                        super::score::clock(s)
                    ),
                )
                .kind(LossKind::Damaged)
                .with_span(0.0, s),
            );
            shift += s;
        }
        if lead_lost > 0 && frame_s > 0.0 {
            let s = lead_lost as f64 * frame_s;
            losses.push(
                Loss::new(
                    Some(s),
                    format!(
                        "The first {} ({lead_lost} frames) could not be shown: the picture they \
                         build on was lost with the start of the file.",
                        super::score::clock(s)
                    ),
                )
                .kind(LossKind::Damaged)
                .with_span(0.0, s),
            );
            shift += s;
        }
        for &(before, lost) in scan.lost_pictures.iter().flatten() {
            let (from, secs) = (before as f64 * frame_s + shift, lost as f64 * frame_s);
            losses.push(
                Loss::new(
                    Some(secs),
                    format!(
                        "About {} from {} was damaged in the file and was left out.",
                        super::score::clock(secs),
                        super::score::clock(from)
                    ),
                )
                .kind(LossKind::Damaged)
                .with_span(from, from + secs),
            );
            shift += secs;
        }
        let gaps = match (vi, rate) {
            _ if scan.lost_pictures.is_some() => Vec::new(),
            (Some(vi), Some(rate)) if frame_s > 0.0 => find_gaps(&src, &scan, vi)?
                .into_iter()
                .map(|g| {
                    (
                        g.frames_before as f64 * frame_s,
                        (g.bytes as f64 / rate).max(frame_s),
                        g,
                    )
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut gap_bytes = 0u64;
        // Sound lost at the end sits right after the last recovered frame.
        let mut audio_shift = shift;
        // Time held so far: the picture stands still there, so the output keeps its length.
        let held_before = |frame: usize| -> f64 {
            built
                .holds
                .iter()
                .filter(|h| h.frame < frame)
                .map(|h| h.seconds)
                .sum()
        };
        for h in &built.holds {
            let from = h.at + shift;
            if let Some(c) = closed.holes.iter().find(|c| c.before == h.frame + 1) {
                if c.left_out > 0 {
                    notes.push(format!(
                        "{} frame(s) at {} are damaged or build on a lost picture and were left \
                         out",
                        c.left_out,
                        super::score::clock(from)
                    ));
                }
            }
            if h.silence > 0.0 {
                notes.push(format!(
                    "{:.2} s of sound at {} are lost; silence takes their place",
                    h.silence,
                    super::score::clock(from)
                ));
            }
            losses.push(
                Loss::held(
                    h.seconds,
                    format!(
                        "About {} from {} was damaged in the file. The picture stands still \
                         there and goes on at the next one that can be shown.",
                        super::score::clock(h.seconds),
                        super::score::clock(from),
                    ),
                )
                .with_span(from, from + h.seconds),
            );
        }
        if closed.tail > 0 && frame_s > 0.0 {
            let from = recovered_s + held_before(frames) + shift;
            let secs = closed.tail as f64 * frame_s;
            losses.push(
                Loss::new(
                    Some(secs),
                    format!(
                        "The last {} ({} frames) could not be shown: they are damaged or build \
                         on a picture that is lost.",
                        super::score::clock(secs),
                        closed.tail
                    ),
                )
                .kind(LossKind::Damaged)
                .with_span(from, from + secs),
            );
        }
        for (at, secs, g) in &gaps {
            let from = at + held_before(g.frames_before) + shift;
            // Data after the last frame that holds no whole frame is the end the camera was
            // still writing when it stopped: a cut-off, not damage.
            let tail = g.frames_before >= frames;
            // Already told, as a hold or as the frames left out at the end.
            if built.holds.iter().any(|h| h.frame + 1 == g.frames_before)
                || (tail && closed.tail > 0)
            {
                gap_bytes += g.bytes;
                continue;
            }
            let loss = if tail {
                Loss::new(
                    Some(*secs),
                    format!(
                        "The recording ends about {} early: the last {:.1} MB were never \
                         completely written.",
                        super::score::clock(*secs),
                        g.bytes as f64 / 1e6,
                    ),
                )
                .kind(LossKind::Cutoff)
            } else {
                Loss::new(
                    Some(*secs),
                    format!(
                        "About {} from {} was damaged in the file ({:.1} MB {}) and was left \
                         out.",
                        super::score::clock(*secs),
                        super::score::clock(from),
                        g.bytes as f64 / 1e6,
                        if g.zero {
                            "of zeros"
                        } else {
                            "that hold no readable frame"
                        }
                    ),
                )
                .kind(LossKind::Damaged)
            };
            losses.push(loss.with_span(from, from + secs));
            shift += secs;
            if !tail {
                audio_shift = shift;
            }
            gap_bytes += g.bytes;
        }
        // The cut-off tail: the media data box says how long it should be, and the file ends
        // before that. The missing bytes were never saved in this file.
        let cut = d
            .mp4
            .as_ref()
            .and_then(|m| m.mdat.as_ref())
            .filter(|m| !m.size_field_zero && !m.size_placeholder)
            .map_or(0, |m| m.declared_payload.saturating_sub(m.payload_in_file));
        if let Some(rate) = rate.filter(|_| cut > 0) {
            let secs = cut as f64 / rate;
            if secs >= frame_s.max(1e-3) {
                let from = recovered_s + held_before(frames) + shift;
                losses.push(
                    Loss::new(
                        Some(secs),
                        format!(
                            "The recording ends about {} early: the file stops {:.1} MB before \
                             the end its media data was meant to have, so that part was never \
                             saved in this file.",
                            super::score::clock(secs),
                            cut as f64 / 1e6
                        ),
                    )
                    .kind(LossKind::Cutoff)
                    .with_span(from, from + secs),
                );
            }
        }
        if let Some(over) = built.audio.excess {
            losses.push(Loss::new(
                None,
                format!(
                    "The sound found lasts {over:.1} s longer than the pictures found. Pictures \
                     are missing, or some of their data was taken for sound."
                ),
            ));
        }
        for (from, to, m) in &built.audio.losses {
            // Output time to recording time: sound lost at the start sits at 0; the end that
            // was never written sits at the end of what was recovered.
            let (from, to, kind) = if *from <= 0.0 {
                (0.0, *to, LossKind::Damaged)
            } else {
                (from + audio_shift, to + audio_shift, LossKind::Cutoff)
            };
            losses.push(
                Loss::new(None, m.clone())
                    .kind(kind)
                    .audio_only()
                    .with_span(from, to),
            );
        }
        notes.extend(built.audio.notes.iter().cloned());
        let other = unassigned.saturating_sub(gap_bytes);
        if other > 1 << 20 {
            losses.push(Loss::new(
                None,
                format!(
                    "{:.1} MB of data could not be assigned to any track and were left out.",
                    other as f64 / 1e6
                ),
            ));
        }
        notes.extend(scan.notes.iter().cloned());
        notes.extend(size_note);
        notes.push(format!(
            "codec settings from {} (scanner: {})",
            settings.source.description,
            scanner.name()
        ));
        if built.damaged > 0 {
            notes.push(format!(
                "{} frame(s) could not be read and may show artifacts",
                built.damaged
            ));
        }
        notes.extend(
            summary
                .dropped
                .iter()
                .map(|b| format!("{b} was not rebuilt")),
        );
        if let Some(m) = settings.tones.sentence() {
            losses.push(Loss::new(None, m).kind(LossKind::Tones));
        }
        // Say so when the picture may play at the wrong speed or drift from the sound. A rate the
        // person chose settles the speed, not the unevenness.
        if matches!(built.frame_timing, FrameTiming::Constant { .. })
            && !in_step
            && (varies || !(sure || chosen.is_some()))
        {
            losses.push(
                Loss::new(
                    None,
                    if varies {
                        "How long each frame lasts was saved only in the lost index, and this \
                         camera does not give every frame the same length. The sound can be out \
                         of step with the picture in places."
                    } else {
                        "Nothing in the file says how many frames a second it has. The picture \
                         may play at the wrong speed."
                    },
                )
                .kind(LossKind::Timing),
            );
        }
        Ok(Outcome::Candidate(Candidate {
            strategy: id,
            path: out.to_path_buf(),
            expected: Expectation {
                frames: None,
                seconds: None,
                basis: "no index; estimate only".into(),
                media_bytes: Some(media_bytes),
                covered_bytes: Some(covered_bytes.min(media_bytes)),
                bitrate_seconds,
                raw_lengths: built.audio.raw.clone(),
                clip_decodes: settings.clip_decodes,
                ..Default::default()
            },
            losses,
            dropped_bytes: unassigned,
            detail: None,
            notes,
            settings: Some(Box::new(settings.source.clone())),
            timing: Some(Box::new(match chosen {
                Some(rate) => FrameTiming::Chosen { fps: rate.fps() },
                None => match built.frame_timing.clone() {
                    FrameTiming::Constant { fps, .. } => FrameTiming::Constant {
                        fps,
                        clip_varies: varies,
                    },
                    t => t,
                },
            })),
            likely_rates: likely,
        }))
    }
}

/// How far behind the end of the zeros the diagnosis looks for the first frame.
const HEAD_SEARCHED: u64 = 4 << 20;

/// The length of a found sample of a sound track: seconds for one unit, and the bytes of a unit
/// when a sample holds many (PCM). `None` for a track that cannot measure time.
fn sound_unit(t: &RefTrack, tpl: &TrackTemplate) -> Option<(f64, Option<u32>)> {
    let pcm = t.kind == TrackKind::PcmAudio;
    if !(pcm || t.kind == TrackKind::CompressedAudio) || t.timescale == 0 {
        return None;
    }
    let one = t.sample_delta as f64 / t.timescale as f64;
    let bytes = tpl.pcm_frame_bytes.filter(|&b| b > 0);
    (one > 0.0 && (!pcm || bytes.is_some())).then_some((one, bytes))
}

/// Calls `f(sound track, seconds of a sample of a size)` for each track that can measure time
/// until it gives a result.
fn with_sound<T>(
    reference: &Reference,
    templates: &[TrackTemplate],
    f: impl Fn(usize, &dyn Fn(u32) -> f64) -> Option<T>,
) -> Option<T> {
    let tracks = reference.tracks.iter().zip(templates).enumerate();
    tracks.into_iter().find_map(|(i, (t, tpl))| {
        let (one, bytes) = sound_unit(t, tpl)?;
        f(i, &|size| bytes.map_or(one, |b| (size / b) as f64 * one))
    })
}

/// The frame rate measured against the first sound track that was found.
fn sound_rate(
    scan: &ScanOutput,
    reference: &Reference,
    templates: &[TrackTemplate],
    video: usize,
) -> Option<Measured> {
    let step = templates[video].sample_duration.unwrap_or(1).max(1) as i64;
    with_sound(reference, templates, |i, seconds| {
        rate::measure(scan, video, i, step, seconds)
    })
}

/// How long every scanned frame lasts, by file offset, in the video track's ticks: worked out
/// from the sound between the frames.
fn lengths_from_sound(
    scan: &ScanOutput,
    knots: &rate::Knots,
    video: usize,
    timescale: u32,
) -> HashMap<u64, u32> {
    let offsets: Vec<u64> = scan
        .samples
        .iter()
        .filter(|s| s.track == video)
        .map(|s| s.offset)
        .collect();
    let at: Vec<u64> = knots
        .times(offsets.len())
        .into_iter()
        .map(|t| (t * timescale as f64).round().max(0.0) as u64)
        .collect();
    offsets
        .into_iter()
        .zip(at.windows(2).map(|w| (w[1] - w[0]) as u32))
        .collect()
}

/// The frame rate the settings' video stream states.
fn stream_rate(codec: Option<&VideoCodec>) -> Option<f64> {
    match codec? {
        VideoCodec::Hevc(c) => c.sps.first()?.ext.as_ref()?.fps,
        VideoCodec::Avc(c) => c.sps.first()?.fps,
    }
}

/// A stretch of the scanned data that holds no frame and is too large to be padding.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanGap {
    /// Video frames found before it.
    pub frames_before: usize,
    pub bytes: u64,
    /// Mostly zero bytes (a wiped or never-written stretch).
    pub zero: bool,
}

/// Smallest stretch of zeros taken for lost data. Cameras pad chunks by a few kilobytes.
const GAP_MIN_ZEROS: u64 = 256 << 10;
/// Smallest stretch of other unreadable data taken for lost data.
const GAP_MIN_OTHER: u64 = 1 << 20;
/// More stretches of non-zero data than this are a track the scan does not know (spatial
/// audio, a second angle), spread through the file, not damage.
const GAP_MAX_OTHER: usize = 12;

/// The stretches of the scanned data that hold no frame of any track and are large enough to
/// be lost recording: zero runs of 256 KiB or more, other data of 1 MiB or more. Stretches before
/// the first frame and after the last are included; zeros at the very end were left out of the
/// scan already.
pub fn find_gaps<R: ReadAt + ?Sized>(
    src: &R,
    scan: &ScanOutput,
    video: usize,
) -> Result<Vec<ScanGap>> {
    let video_offsets: Vec<u64> = scan
        .samples
        .iter()
        .filter(|s| s.track == video)
        .map(|s| s.offset)
        .collect();
    let mut out: Vec<ScanGap> = Vec::new();
    for r in &scan.unassigned {
        let len = r.end.saturating_sub(r.start);
        if len < GAP_MIN_ZEROS {
            continue;
        }
        let zeros = zero_bytes(src, std::slice::from_ref(r), 8 << 20)?;
        let zero = zeros * 2 >= len;
        if !zero && len < GAP_MIN_OTHER {
            continue;
        }
        let frames_before = video_offsets.partition_point(|&o| o < r.start);
        match out.last_mut() {
            Some(g) if g.frames_before == frames_before && g.zero == zero => g.bytes += len,
            _ => out.push(ScanGap {
                frames_before,
                bytes: len,
                zero,
            }),
        }
    }
    if out.iter().filter(|g| !g.zero).count() > GAP_MAX_OTHER {
        out.retain(|g| g.zero);
    }
    Ok(out)
}

/// Leaves out the video samples before the first keyframe, when there is one. Returns how
/// many were left out.
pub fn drop_before_first_keyframe(scan: &mut ScanOutput, reference: &Reference) -> usize {
    let Some(vi) = reference
        .tracks
        .iter()
        .position(|t| t.kind == TrackKind::Video)
    else {
        return 0;
    };
    let mut lead = 0usize;
    let mut found = false;
    for s in scan.samples.iter().filter(|s| s.track == vi) {
        if s.keyframe {
            found = true;
            break;
        }
        lead += 1;
    }
    if !found || lead == 0 {
        return 0;
    }
    let mut left = lead;
    scan.samples.retain(|s| {
        if left > 0 && s.track == vi {
            left -= 1;
            return false;
        }
        true
    });
    lead
}

/// The NAL unit configuration of the reference's video, `None` for ProRes and AV1.
fn video_codec(reference: &Reference) -> Result<Option<VideoCodec>> {
    let vt = reference
        .video_track()
        .ok_or_else(|| Error::Unsupported("the healthy clip has no video track".into()))?;
    if self_delimiting(vt.codec) {
        return Ok(None);
    }
    let vf = vt.video.as_ref();
    VideoCodec::from_config(
        vt.codec,
        vf.and_then(|v| v.config_kind),
        vf.map_or(&[][..], |v| &v.config),
    )
    .map(Some)
    .map_err(|e| unsupported_codec(vt.codec, vf.is_some_and(|v| v.config_kind.is_none()), e))
}

/// Writes `ftyp + moov + mdat` for a scan: the sample tables, the video timing at the
/// reference's mean frame rate, and the payload copied from `src`. `progress` returns false
/// to cancel.
#[allow(clippy::too_many_arguments)]
pub fn write_rebuild<R: ReadAt + ?Sized>(
    reference: &Reference,
    templates: &[TrackTemplate],
    src: &R,
    scan: &ScanOutput,
    out: &Path,
    opts: &MoovOptions,
    mtime: u64,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(Built, writer::MoovSummary)> {
    let codec = video_codec(reference)?;
    // One AAC frame per sample: a sample that decodes to more than one frame makes the sound
    // overlap itself (see `aacframes`).
    let aac = super::aacframes::check(templates, src, scan);
    let scan = aac.scan.as_ref().unwrap_or(scan);
    let mut built = build_output(reference, templates, codec.as_ref(), src, scan)?;
    let silenced = super::aacframes::silence(&mut built.plans, reference, &aac.silence);
    built.audio.notes.extend(aac.notes);
    built
        .audio
        .notes
        .extend(super::aacframes::silence_notes(aac.silence.len(), silenced));
    // Inserted silence: PCM zeros in one block after the copied payload, then silent AAC
    // frames.
    let silence = built
        .plans
        .iter()
        .filter(|p| p.fixed_size > 0)
        .map(TrackPlan::silence_bytes)
        .max()
        .unwrap_or(0);
    let mut tail: Vec<u8> = Vec::new();
    for p in built.plans.iter_mut() {
        let t = &reference.tracks[p.ref_track];
        let frame = t
            .audio
            .as_ref()
            .and_then(|a| super::audiofit::silent_aac(a.channels));
        for c in p.chunks.iter_mut() {
            let n = c.samples as usize;
            if c.silence {
                if p.fixed_size > 0 {
                    c.offset = built.copy_end;
                } else if let Some(f) = frame {
                    c.offset = built.copy_end + silence + tail.len() as u64;
                    for _ in 0..n {
                        tail.extend_from_slice(f);
                    }
                }
            }
        }
    }
    // Without per-frame durations every rebuilt frame gets the same duration; give it the
    // reference's mean frame rate, not its most common frame duration. Per-frame durations
    // are in the reference's own timescale, which must then stay.
    let own_lengths = matches!(
        built.frame_timing,
        FrameTiming::Headers { .. } | FrameTiming::Sound
    );
    let steady_video = (!own_lengths).then(|| steady_track(&reference.tracks[built.video_index]));
    let outputs: Vec<TrackOutput> = built
        .plans
        .iter()
        .map(|p| TrackOutput {
            ref_track: match &steady_video {
                Some(v) if p.ref_track == built.video_index => v,
                _ => &reference.tracks[p.ref_track],
            },
            plan: p,
            video: (p.ref_track == built.video_index).then_some(&built.timing),
        })
        .collect();
    let (probe, _) =
        writer::build_moov_with(reference, &outputs, 0, mtime, opts).map_err(Error::Unsupported)?;
    let payload_at = reference.ftyp.len() as u64 + probe.encoded_len() + 16;
    let delta = payload_at as i64 - built.copy_start as i64;
    let (moov, summary) = writer::build_moov_with(reference, &outputs, delta, mtime, opts)
        .map_err(Error::Unsupported)?;
    src.sequential_hint(true);
    writer::write_file_with_tail(
        out,
        &reference.ftyp,
        &moov.to_bytes(),
        src,
        built.copy_start,
        built.copy_end,
        silence,
        &tail,
        progress,
    )
    .inspect_err(|_| {
        let _ = std::fs::remove_file(out);
    })?;
    Ok((built, summary))
}

/// A copy of the reference video track whose timescale and frame duration give its mean
/// frame rate exactly, when its most common frame duration does not.
///
/// iPhones record 29.97 fps in 1/600 s ticks: most frames last 20 ticks (1/30 s), some 21.
/// A rebuild that gives every frame 20 ticks runs 0.1 % fast: 0.23 s short after 4 minutes,
/// and the audio drifts by that much. The mean rate is snapped to the nearest standard rate
/// (NTSC `n × 1000/1001` or whole) within 0.02 %; anything else keeps the reference's timing.
pub fn exact_rate(t: &RefTrack) -> Option<RefTrack> {
    let d = t.sample_delta as f64;
    if t.kind != TrackKind::Video || d <= 0.0 || t.timescale == 0 {
        return None;
    }
    if (t.mean_delta - d).abs() <= d * 1e-4 {
        return None;
    }
    let fps = t.timescale as f64 / t.mean_delta;
    for base in [24u32, 25, 30, 48, 50, 60, 100, 120, 240] {
        let ntsc = base as f64 * 1000.0 / 1001.0;
        let (timescale, delta) = if (fps - ntsc).abs() <= ntsc * 2e-4 {
            (base * 1000, 1001)
        } else if (fps - base as f64).abs() <= base as f64 * 2e-4 {
            if t.timescale % base == 0 {
                (t.timescale, t.timescale / base)
            } else {
                (base * 1000, 1000)
            }
        } else {
            continue;
        };
        let mut v = t.clone();
        v.timescale = timescale;
        v.sample_delta = delta;
        v.mean_delta = delta as f64;
        return Some(v);
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Frame timing from the recording's own fragment headers
// ---------------------------------------------------------------------------------------------

/// How long each frame of a rebuilt file lasts, and where that came from.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum FrameTiming {
    /// The file's own sample table (a remux keeps it).
    OwnIndex,
    /// Headers the file still holds outside the lost index: an iPhone's provisional movie
    /// header (`hoov`) and fragment headers (`moof`) in the media data, or a whole `moov` the
    /// scan stepped over. `frames` of the `of` rebuilt frames are listed there with their own
    /// duration.
    Headers { frames: u64, of: u64 },
    /// No record of each frame's length survived: every frame was given the same length.
    /// `fps` is that rate; `clip_varies` is true when the healthy clip or the profile varies its
    /// frame length, so this recording probably did too.
    Constant { fps: f64, clip_varies: bool },
    /// The camera varies its frame length, and no record of it survived. Sound and picture are
    /// finely mixed in the file, so the sound beside each frame gives its time, to within a few
    /// hundredths of a second.
    Sound,
    /// The person said which rate it was ([`FrameRate`]); every frame has the same length.
    Chosen { fps: f64 },
}

/// A frame rate that a person chose, as a fraction: 30000/1001 is 29.97.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

impl FrameRate {
    /// `None` for a rate no camera records (under 1 or over 1000 frames a second).
    pub fn new(num: u32, den: u32) -> Option<FrameRate> {
        (den > 0 && num <= 1_000_000 && num >= den && num / den <= 1000)
            .then_some(FrameRate { num, den })
    }

    pub fn fps(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// The timescale and the length of one frame in it. The timescale is 1000 or more, so
    /// times can be written finely.
    fn ticks(self) -> (u32, u32) {
        if self.num >= 1000 {
            (self.num, self.den)
        } else {
            (self.num * 1000, self.den * 1000)
        }
    }
}

impl FrameTiming {
    /// True when the frame timing is an estimate, not read from the recording.
    pub fn estimated(&self) -> bool {
        matches!(self, FrameTiming::Constant { .. } | FrameTiming::Sound)
    }

    /// One plain sentence for the report and the app, when the timing is estimated or chosen.
    pub fn sentence(&self) -> Option<String> {
        match self {
            FrameTiming::Constant { fps, clip_varies } => Some(format!(
                "Frame timing is estimated: no record of each frame's length survived, so every \
                 frame was given the same length ({} fps). {}",
                crate::layout::fps_text(*fps),
                if *clip_varies {
                    "This camera varies its frame length, so this recording probably did \
                     too: check that the sound stays in step with the picture."
                } else {
                    "Phones and screen recorders vary frame length; if this one did, the sound \
                     can drift from the picture."
                }
            )),
            FrameTiming::Sound => Some(
                "The length of each frame is worked out from the sound beside it, because the \
                 record of it is gone. It is right to within a few hundredths of a second."
                    .into(),
            ),
            FrameTiming::Chosen { fps } => Some(format!(
                "Every frame has the same length: {} fps, the rate you chose.",
                crate::layout::fps_text(*fps)
            )),
            _ => None,
        }
    }
}

/// True when the reference track's frames really vary in length: its mean frame duration
/// differs from its most common one and is no standard rate that a writer reaches by mixing two
/// durations (see [`exact_rate`]).
pub fn reference_varies(t: &RefTrack) -> bool {
    let d = t.sample_delta as f64;
    d > 0.0 && (t.mean_delta - d).abs() > d * 1e-4 && exact_rate(t).is_none()
}

/// Bytes of one `moof` or provisional `hoov` read at most.
const MOOF_MAX: u64 = 4 << 20;

/// Per-sample timing that headers inside the media data give, keyed by the sample's file
/// offset: `(size, duration)`, with `None` for a sample listed without a duration.
///
/// iPhones write two kinds while they record, so that a recording cut short can be
/// recovered: a provisional movie header (`hoov`, with the sample tables of the recording so
/// far and the fragment defaults) and fragment headers (`moof`) every few seconds, each listing
/// the following samples' sizes and, where a frame's length differs from the default, its
/// duration.
///
/// The headers are looked for where no sample was found: before each sample that follows a
/// gap. `free` and `skip` boxes are stepped over.
pub fn fragment_durations<R: ReadAt + ?Sized>(
    src: &R,
    scan: &ScanOutput,
) -> HashMap<u64, (u32, Option<u32>)> {
    let mut starts: Vec<u64> = Vec::new();
    let mut prev_end = 0u64;
    for s in &scan.samples {
        if s.offset >= prev_end + 24 {
            starts.push(prev_end);
        }
        prev_end = prev_end.max(s.offset + s.size as u64);
    }
    starts.extend(scan.unassigned.iter().map(|r| r.start));
    starts.sort_unstable();
    starts.dedup();
    let (mut moofs, mut movies) = (Vec::new(), Vec::new());
    for start in starts {
        let mut pos = start;
        for _ in 0..8 {
            let Ok(h) = src.read_vec(pos, 16) else { break };
            if h.len() < 16 {
                break;
            }
            let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
            if !(24..MOOF_MAX).contains(&size) && !matches!(&h[4..8], b"free" | b"skip") {
                break;
            }
            match &h[4..8] {
                b"moof" if &h[12..16] == b"mfhd" => {
                    if let Ok(body) = src.read_vec(pos + 8, (size - 8) as usize) {
                        moofs.push((pos, body));
                    }
                }
                b"hoov" | b"moov" if &h[12..16] == b"mvhd" => {
                    if let Ok(body) = src.read_vec(pos, size as usize) {
                        movies.push(body);
                    }
                }
                b"free" | b"skip" if (8..MOOF_MAX).contains(&size) => {}
                _ => break,
            }
            pos += size;
        }
    }
    let mut out = HashMap::new();
    let mut defaults = Vec::new();
    for mut m in movies {
        // Parse a provisional `hoov` as the `moov` it stands for.
        m[4..8].copy_from_slice(b"moov");
        let Ok(mut tree) = crate::mp4::atom::parse_atoms(&m) else {
            continue;
        };
        let Some(moov) = tree.pop() else { continue };
        defaults.extend(crate::mp4::fragment::trex_defaults(&moov));
        for t in crate::mp4::remux::read_tracks(&moov, src.size())
            .into_iter()
            .flatten()
        {
            for ((&o, &size), &d) in t.offsets.iter().zip(&t.sizes).zip(&t.durations) {
                out.insert(o, (size, Some(d).filter(|&d| d > 0)));
            }
        }
    }
    for (pos, body) in moofs {
        add_moof(&mut out, pos, &body, &defaults);
    }
    out
}

fn add_moof(
    out: &mut HashMap<u64, (u32, Option<u32>)>,
    moof: u64,
    body: &[u8],
    defaults: &crate::mp4::fragment::TrackDefaults,
) {
    use crate::mp4::fragment;
    let Ok(trafs) = fragment::parse_moof(body, defaults) else {
        return;
    };
    for tf in trafs {
        // With no base offset given, data offsets count from the moof (ISO/IEC 14496-12
        // 8.8.7.1; iPhones also set default-base-is-moof).
        let base = tf.base_offset.unwrap_or(moof);
        let mut next = base;
        for run in &tf.runs {
            let mut off = match run.data_offset {
                Some(d) => (base as i64 + d as i64).max(0) as u64,
                None => next,
            };
            for smp in &run.samples {
                // parse_moof fills a missing duration from tfhd or trex, 0 when neither has one.
                out.insert(off, (smp.size, Some(smp.duration).filter(|&d| d > 0)));
                off += smp.size as u64;
            }
            next = off;
        }
    }
}

/// The video track's per-frame durations from fragment headers ([`fragment_durations`]), in
/// the track timescale, for frames at `locations` (offset, size) in decode order. A frame the
/// headers do not list, or list without a duration, gets `default`. `None` when fewer than
/// half the frames are listed, or when the listed durations do not fit the reference's frame
/// length (another timescale or another rate).
pub fn video_ticks(
    frags: &HashMap<u64, (u32, Option<u32>)>,
    locations: &[(u64, u32)],
    default: u32,
) -> Option<(Vec<u32>, u64)> {
    if frags.is_empty() || locations.is_empty() || default == 0 {
        return None;
    }
    let mut listed = 0u64;
    let mut explicit: Vec<u32> = Vec::new();
    let ticks: Vec<u32> = locations
        .iter()
        .map(|(o, s)| match frags.get(o) {
            Some((size, d)) if size == s => {
                listed += 1;
                if let Some(d) = d {
                    explicit.push(*d);
                }
                d.unwrap_or(default)
            }
            _ => default,
        })
        .collect();
    if listed * 2 < locations.len() as u64 {
        return None;
    }
    if !explicit.is_empty() {
        // The short frames say the timescale and the rate: dropped frames make others
        // longer, never shorter. Their length must be within a quarter of the clip's
        // (iPhones mix 19, 20 and 21 ticks). A recording at twice the clip's rate, or in
        // another timescale, is left alone.
        explicit.sort_unstable();
        let short = explicit[explicit.len() / 10] as f64;
        if !(0.75..=1.5).contains(&(short / default as f64)) {
            return None;
        }
    }
    Some((ticks, listed))
}

/// Bytes read at most to count zero bytes in unassigned data; larger ranges are sampled.
const ZERO_SAMPLE_BUDGET: u64 = 64 << 20;

/// Zero bytes in `ranges`, counted exactly up to `budget` bytes and estimated from evenly
/// spread 1 MiB samples above that.
pub fn zero_bytes<R: ReadAt + ?Sized>(src: &R, ranges: &[Range<u64>], budget: u64) -> Result<u64> {
    const BLOCK: u64 = 1 << 20;
    let total: u64 = ranges.iter().map(|r| r.end.saturating_sub(r.start)).sum();
    if total == 0 {
        return Ok(0);
    }
    // Read one block in every `stride` blocks of the concatenated ranges.
    let stride = total.div_ceil(budget.max(BLOCK)).max(1);
    let (mut read, mut zeros, mut block) = (0u64, 0u64, 0u64);
    for r in ranges {
        let mut pos = r.start;
        while pos < r.end {
            let n = (r.end - pos).min(BLOCK);
            if block % stride == 0 {
                let b = src
                    .read_vec(pos, n as usize)
                    .map_err(|e| Error::io("cannot read the media data".to_string(), e))?;
                zeros += b.iter().filter(|&&x| x == 0).count() as u64;
                read += n;
            }
            block += 1;
            pos += n;
        }
    }
    Ok(if read == total {
        zeros
    } else {
        (zeros as f64 * total as f64 / read.max(1) as f64).round() as u64
    })
}

/// Bytes per second of the reference clip's media: every track's sample bytes over the video
/// duration.
pub fn reference_byte_rate(reference: &Reference) -> Option<f64> {
    let v = reference.video_track()?;
    let seconds = v.sample_count as f64 * v.sample_seconds();
    let bytes: f64 = reference
        .tracks
        .iter()
        .map(|t| t.mean_sample_size * t.sample_count as f64)
        .sum();
    (seconds.is_finite() && seconds > 0.0 && bytes > 0.0).then(|| bytes / seconds)
}

/// Sample tables built from a scan.
pub struct Built {
    pub plans: Vec<TrackPlan>,
    pub timing: timing::VideoTiming,
    /// Index of the video track among the reference tracks.
    pub video_index: usize,
    pub copy_start: u64,
    pub copy_end: u64,
    pub damaged: u64,
    /// How the sound was put in step with the picture.
    pub audio: super::audiofit::AudioFit,
    /// Where each frame's length came from.
    pub frame_timing: FrameTiming,
    /// Where the picture stands still over lost frames.
    pub holds: Vec<Hold>,
}

/// True for video codecs whose frames delimit themselves (ProRes, AV1): the scanner finds
/// them without NAL unit settings, and display order is decode order.
/// Zero bytes at the end of a ProRes frame's coded picture that mark it as only partly
/// written. Whole frames end within a few bytes of their picture data size.
const PRORES_UNFINISHED_ZEROS: u64 = 1024;

/// True when the ProRes frame at `offset` was only partly written: its coded picture
/// (picture header plus picture data) ends in a run of zero bytes. A camera that stops in the
/// middle of a frame leaves the rest of it as the zeros it preallocated.
pub fn prores_unfinished<R: ReadAt + ?Sized>(src: &R, offset: u64, size: u32) -> bool {
    let Ok(h) = src.read_vec(offset, 10) else {
        return false;
    };
    if h.len() < 10 || &h[4..8] != b"icpf" {
        return false;
    }
    let ph = 8 + u16::from_be_bytes([h[8], h[9]]) as u64;
    let Ok(p) = src.read_vec(offset + ph, 5) else {
        return false;
    };
    if p.len() < 5 {
        return false;
    }
    let pdata = u32::from_be_bytes([p[1], p[2], p[3], p[4]]) as u64;
    let coded_end = (ph + pdata).min(size as u64);
    if coded_end < ph + PRORES_UNFINISHED_ZEROS {
        return false;
    }
    src.read_vec(
        offset + coded_end - PRORES_UNFINISHED_ZEROS,
        PRORES_UNFINISHED_ZEROS as usize,
    )
    .is_ok_and(|z| z.len() == PRORES_UNFINISHED_ZEROS as usize && z.iter().all(|&b| b == 0))
}

/// Leaves out frames that depend on others and are still far larger than every other one. Such a
/// "frame" is a chance match whose length runs over real frames and sound: what it covers is lost,
/// and the report has to say so.
fn drop_impossible_frames(scan: &mut ScanOutput, video: Option<usize>) {
    const MIN: u32 = 256 << 10;
    let frames = || scan.samples.iter().filter(|s| Some(s.track) == video);
    let mut sizes: Vec<u32> = frames().map(|s| s.size).collect();
    sizes.sort_unstable();
    // A few of them must not vouch for each other.
    let Some(&usual) = sizes.len().checked_sub(4).and_then(|i| sizes.get(i)) else {
        return;
    };
    let key = frames().filter(|s| s.keyframe).map(|s| s.size).max();
    let limit = usual.max(key.unwrap_or(0)).saturating_mul(4).max(MIN);
    if sizes.len() < 16 || key.is_none() || sizes.last().is_none_or(|&s| s <= limit) {
        return;
    }
    let mut out = Vec::new();
    scan.samples.retain(|s| {
        let bad = Some(s.track) == video && !s.keyframe && s.size > limit;
        if bad {
            out.push(s.offset..s.offset + s.size as u64);
        }
        !bad
    });
    scan.notes.push(format!(
        "{} stretch(es) of data looked like one frame far larger than all others and were left out",
        out.len()
    ));
    scan.unassigned.extend(out);
    scan.unassigned.sort_by_key(|r| r.start);
}

/// Leaves out the last ProRes frame when it was only partly written ([`prores_unfinished`]):
/// it would decode with its lower part missing.
fn drop_unfinished_prores_frame<R: ReadAt + ?Sized>(src: &R, scan: &mut ScanOutput) {
    let Some(i) = scan.samples.iter().rposition(|s| {
        src.read_vec(s.offset + 4, 4)
            .is_ok_and(|t| t.as_slice() == b"icpf")
    }) else {
        return;
    };
    let s = &scan.samples[i];
    if !prores_unfinished(src, s.offset, s.size) {
        return;
    }
    let range = s.offset..s.offset + s.size as u64;
    scan.samples.remove(i);
    scan.unassigned.push(range);
    scan.unassigned.sort_by_key(|r| r.start);
    scan.notes.push(
        "the last video frame was only partly written (its end is zeros) and was left out".into(),
    );
}

pub fn self_delimiting(codec: FourCC) -> bool {
    matches!(
        &codec.0,
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" | b"av01"
    )
}

/// Turns scanner output into one [`TrackPlan`] per track and the video timing tables.
/// `codec` is `None` for self-delimiting codecs ([`self_delimiting`]): their keyframe flags
/// come from the scan and display order is decode order.
pub fn build_output<R: ReadAt + ?Sized>(
    reference: &Reference,
    templates: &[TrackTemplate],
    codec: Option<&VideoCodec>,
    src: &R,
    scan: &ScanOutput,
) -> Result<Built> {
    let video_index = reference
        .tracks
        .iter()
        .position(|t| t.kind == TrackKind::Video)
        .ok_or_else(|| Error::Unsupported("no video track".into()))?;
    let mut plans: Vec<TrackPlan> = Vec::new();
    let mut copy_start = u64::MAX;
    let mut copy_end = 0u64;
    for (ti, tpl) in templates.iter().enumerate() {
        let samples: Vec<&ScannedSample> = scan.samples.iter().filter(|s| s.track == ti).collect();
        if samples.is_empty() {
            continue;
        }
        let pcm = tpl.pcm_frame_bytes.filter(|&b| b > 0);
        let mut chunks: Vec<Chunk> = Vec::new();
        let mut sizes = Vec::new();
        let mut count = 0u64;
        let mut prev_end = u64::MAX;
        for s in &samples {
            copy_start = copy_start.min(s.offset);
            copy_end = copy_end.max(s.offset + s.size as u64);
            let n = match pcm {
                Some(b) => s.size / b,
                None => {
                    sizes.push(s.size);
                    1
                }
            };
            if n == 0 {
                continue;
            }
            count += n as u64;
            match chunks.last_mut() {
                Some(c) if s.offset == prev_end => c.samples += n,
                _ => chunks.push(Chunk::data(s.offset, n, chunks.len())),
            }
            prev_end = s.offset + n as u64 * pcm.unwrap_or(s.size) as u64;
        }
        if count == 0 {
            continue;
        }
        // Steps from time hints, when every sample has one and the duration is constant.
        let mut steps = Vec::new();
        if let (None, Some(d)) = (pcm, tpl.sample_duration.filter(|&d| d > 0)) {
            let hints: Option<Vec<i64>> = samples.iter().map(|s| s.time_hint).collect();
            if let Some(h) = hints.filter(|h| h.len() > 1) {
                steps = h
                    .windows(2)
                    .map(|w| (((w[1] - w[0]) as f64 / d as f64).round() as i64).max(1) as u32)
                    .collect();
                steps.push(1);
                if steps.iter().all(|&s| s == 1) {
                    steps.clear();
                }
            }
        }
        plans.push(TrackPlan {
            ref_track: ti,
            repi_type: tpl.handler,
            chunks,
            fixed_size: pcm.unwrap_or(0),
            sizes,
            sample_count: count,
            steps,
            ticks: Vec::new(),
        });
    }
    let Some(vp) = plans.iter().find(|p| p.ref_track == video_index) else {
        return Err(Error::Unsupported(
            "the scan found no video frames in the file".into(),
        ));
    };
    let keyflags: Vec<bool> = scan
        .samples
        .iter()
        .filter(|s| s.track == video_index)
        .map(|s| s.keyframe)
        .collect();
    let mut frames: Vec<FrameInfo> = Vec::with_capacity(vp.sample_count as usize);
    let mut damaged = 0u64;
    let video_dur = {
        let t = steady_track(&reference.tracks[video_index]);
        t.mean_delta / t.timescale.max(1) as f64
    };
    // Where the picture stands still over lost frames (`holes`): the scan's time hints say so.
    let mut holds: Vec<Hold> = {
        let vp = plans
            .iter_mut()
            .find(|p| p.ref_track == video_index)
            .expect("checked above");
        let at: Vec<(u64, u32)> = vp.sample_locations().collect();
        std::mem::take(&mut vp.steps)
            .iter()
            .enumerate()
            .filter(|&(i, &s)| s > 1 && i + 1 < at.len())
            .map(|(i, &s)| {
                let (from, to) = (at[i].0 + at[i].1 as u64, at[i + 1].0);
                let lost_at = scan
                    .unassigned
                    .iter()
                    .filter(|r| r.start >= from && r.end <= to)
                    .max_by_key(|r| r.end - r.start)
                    .map_or(from, |r| r.start);
                Hold {
                    frame: i,
                    extra: s as u64 - 1,
                    from,
                    to,
                    lost_at,
                    ..Hold::default()
                }
            })
            .collect()
    };
    // Each frame's own length, when the recording's fragment headers survived; else every
    // frame gets the clip's mean length, and the result says the timing is estimated.
    let frame_timing = {
        let vt = &reference.tracks[video_index];
        let frags = fragment_durations(src, scan);
        let vp = plans
            .iter_mut()
            .find(|p| p.ref_track == video_index)
            .expect("checked above");
        let locations: Vec<(u64, u32)> = vp.sample_locations().collect();
        match video_ticks(&frags, &locations, vt.sample_delta) {
            Some((ticks, listed)) => {
                vp.ticks = ticks;
                FrameTiming::Headers {
                    frames: listed,
                    of: locations.len() as u64,
                }
            }
            None if holds.is_empty()
                && !locations.is_empty()
                && locations
                    .iter()
                    .all(|l| scan.frame_lengths.contains_key(&l.0)) =>
            {
                vp.ticks = locations.iter().map(|l| scan.frame_lengths[&l.0]).collect();
                FrameTiming::Sound
            }
            None => FrameTiming::Constant {
                fps: if video_dur > 0.0 {
                    1.0 / video_dur
                } else {
                    0.0
                },
                clip_varies: reference_varies(vt),
            },
        }
    };
    let locations: Vec<(u64, u32)> = plans
        .iter()
        .find(|p| p.ref_track == video_index)
        .map(|p| p.sample_locations().collect())
        .unwrap_or_default();
    if codec.is_none() {
        frames.extend(keyflags.iter().enumerate().map(|(i, &sync)| FrameInfo {
            sync,
            order: (0, i as i64),
            ..Default::default()
        }));
    }
    let mut analyzer = codec.map(|c| FrameAnalyzer::new(c.clone()));
    // Pictures after a hold are counted anew when decoding starts afresh there.
    let mut sequence = 0u32;
    for (i, &(o, s)) in locations.iter().enumerate() {
        let (Some(codec), Some(an)) = (codec, analyzer.as_mut()) else {
            break;
        };
        if holds.iter().any(|h| h.frame + 1 == i) && super::holes::starts_anew(src, codec, o, s) {
            *an = FrameAnalyzer::new(codec.clone());
            sequence = frames.last().map_or(0, |f| f.order.0 + 1);
        }
        let read = an.analyze(src, o, s).map(|mut f| {
            f.order.0 += sequence;
            f
        });
        let f = match read {
            // The scan marks a CRA picture as a keyframe when the device's healthy clip lists
            // CRA pictures in `stss` (Apple, Nikon). Keep that.
            Ok(mut f) => {
                if f.cra && keyflags.get(i) == Some(&true) {
                    f.sync = true;
                }
                f
            }
            Err(_) => {
                damaged += 1;
                FrameInfo {
                    sync: keyflags.get(i).copied().unwrap_or(false),
                    order: frames.last().map_or((0, 0), |f: &FrameInfo| f.order),
                    ..Default::default()
                }
            }
        };
        frames.push(f);
    }
    let timing = timing::video_timing(&frames);
    let clock = {
        let vt = &reference.tracks[video_index];
        let ticks = plans
            .iter()
            .find(|p| p.ref_track == video_index)
            .map_or(&[][..], |p| &p.ticks);
        let mut at = 0.0;
        let mut starts = vec![0.0];
        for i in 0..locations.len() {
            at += match ticks.get(i) {
                Some(&t) => t as f64 / vt.timescale.max(1) as f64,
                None => video_dur,
            };
            starts.push(at);
        }
        super::audiofit::Clock {
            offsets: locations.iter().map(|l| l.0).collect(),
            starts,
            frame: video_dur,
        }
    };
    let audio = super::audiofit::fit_audio(
        &mut plans,
        reference,
        video_index,
        &clock,
        &mut holds,
        scan.lost_pictures.is_some(),
    );
    if let Some(vp) = plans.iter_mut().find(|p| p.ref_track == video_index) {
        let places = held_places(&frames, &holds, timing.shift_frames > 0);
        let delta = match frame_timing {
            FrameTiming::Headers { .. } | FrameTiming::Sound => {
                reference.tracks[video_index].sample_delta
            }
            _ => steady_track(&reference.tracks[video_index]).sample_delta,
        };
        hold_frames(vp, &places, timing.shift_frames, delta);
    }
    Ok(Built {
        holds,
        plans,
        timing,
        video_index,
        copy_start,
        copy_end,
        damaged,
        audio,
        frame_timing,
    })
}

/// The video track as a rebuild writes it when every frame gets the same length: a standard rate
/// exactly ([`exact_rate`]), else the clip's mean frame length, finely enough written.
fn steady_track(t: &RefTrack) -> RefTrack {
    if let Some(v) = exact_rate(t) {
        return v;
    }
    let mut v = t.clone();
    if t.sample_delta > 0 && (t.mean_delta - t.sample_delta as f64).abs() > t.mean_delta * 1e-4 {
        let fine = (90_000 / t.timescale.max(1)).max(1);
        v.timescale = t.timescale * fine;
        v.sample_delta = (t.mean_delta * fine as f64).round().max(1.0) as u32;
        v.mean_delta = v.sample_delta as f64;
    }
    v
}

/// Frames missing in display order: `(display place of the picture that stays, frames)`.
///
/// A hold lies between two frames in decode order, but frames are not shown in that order: of
/// the pictures lost, some belong before a picture that was decoded earlier, and the ones left
/// out after a fresh start belong before it. The pictures' own count says where places are
/// empty; the rest of each hold lies between the last picture before the damage and the first
/// one after it.
fn held_places(frames: &[FrameInfo], holds: &[Hold], counted: bool) -> Vec<(usize, u64)> {
    if !counted {
        return holds.iter().map(|h| (h.frame, h.extra)).collect();
    }
    let mut shown: Vec<usize> = (0..frames.len()).collect();
    shown.sort_by_key(|&i| (frames[i].order, i));
    let step = {
        let mut d: Vec<i64> = shown
            .windows(2)
            .filter(|w| frames[w[0]].order.0 == frames[w[1]].order.0)
            .map(|w| frames[w[1]].order.1 - frames[w[0]].order.1)
            .filter(|&d| d > 0)
            .collect();
        d.sort_unstable();
        d.get(d.len() / 2).copied().unwrap_or(1)
    };
    let mut out: Vec<(usize, u64)> = Vec::new();
    // One count of pictures after another (from one restart to the next).
    let mut first = 0usize;
    while first < shown.len() {
        let sequence = frames[shown[first]].order.0;
        let end = first
            + shown[first..]
                .iter()
                .take_while(|&&i| frames[i].order.0 == sequence)
                .count();
        // The frames of one count follow each other in decode order too.
        let inside: u64 = holds
            .iter()
            .filter(|h| h.frame >= first && h.frame + 1 < end)
            .map(|h| h.extra)
            .sum();
        let after: u64 = holds
            .iter()
            .filter(|h| h.frame + 1 == end)
            .map(|h| h.extra)
            .sum();
        let near = |i: usize| holds.iter().any(|h| i.abs_diff(h.frame) <= NEAR_HOLD);
        let mut empty = 0u64;
        for k in first..end.saturating_sub(1) {
            let (a, b) = (shown[k], shown[k + 1]);
            let gap = (frames[b].order.1 - frames[a].order.1) / step.max(1) - 1;
            if gap > 0 && (near(a) || near(b)) {
                let gap = (gap as u64).min(inside + after - empty.min(inside + after));
                if gap > 0 {
                    out.push((k, gap));
                    empty += gap;
                }
            }
        }
        if inside > empty && first > 0 {
            out.push((first - 1, inside - empty));
        }
        let rest = after.saturating_sub(empty.saturating_sub(inside));
        if rest > 0 {
            out.push((end - 1, rest));
        }
        first = end;
    }
    out
}

/// Pictures this close to a hold in decode order can have an empty place next to them.
const NEAR_HOLD: usize = 32;

/// Makes the pictures before lost ones last longer. `places` are display places and `shift` is
/// how many frames later than decoded the first picture is shown: the writer looks up display
/// times in the decode times, `shift` frames further on.
fn hold_frames(vp: &mut TrackPlan, places: &[(usize, u64)], shift: u32, delta: u32) {
    let n = vp.sample_count as usize;
    if places.is_empty() || n == 0 {
        return;
    }
    if vp.ticks.is_empty() {
        vp.ticks = vec![delta; n];
    }
    for &(k, extra) in places {
        let i = (k + shift as usize).min(n - 1);
        let t = vp.ticks[i] as u64 + extra * delta as u64;
        vp.ticks[i] = t.min(u32::MAX as u64) as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_pictures_leave_their_own_place_empty() {
        let f = |sequence, poc| FrameInfo {
            order: (sequence, poc),
            ..Default::default()
        };
        let hold = |frame, extra| Hold {
            frame,
            extra,
            ..Hold::default()
        };
        // Decoded: 0, 8, 4, [2 lost], 6, 16, ... The picture 0 stays for the lost 2.
        let frames = [
            f(0, 0),
            f(0, 8),
            f(0, 4),
            f(0, 6),
            f(0, 16),
            f(0, 12),
            f(0, 10),
            f(0, 14),
        ];
        assert_eq!(held_places(&frames, &[hold(2, 1)], true), [(0, 1)]);
        // Decoded: 0, 8, 4, [2, 6 and five more lost], then a new count. Two of the seven lost
        // pictures belong before 8, which is the last one shown before the damage.
        let frames = [
            f(0, 0),
            f(0, 8),
            f(0, 4),
            f(1, 0),
            f(1, 2),
            f(1, 4),
            f(1, 6),
            f(1, 8),
        ];
        assert_eq!(
            held_places(&frames, &[hold(2, 7)], true),
            [(0, 1), (1, 1), (2, 5)]
        );
        // Three pictures left out after a fresh start are shown before it.
        let frames = [f(0, 0), f(0, 2), f(1, 0), f(1, 2), f(1, 4), f(1, 6)];
        assert_eq!(
            held_places(&frames, &[hold(1, 4), hold(2, 3)], true),
            [(1, 4), (1, 3)]
        );
        // Frames shown in decode order.
        assert_eq!(held_places(&frames, &[hold(1, 4)], false), [(1, 4)]);
    }

    #[test]
    fn video_ticks_take_listed_lengths_and_refuse_a_foreign_timescale() {
        let locs: Vec<(u64, u32)> = (0..4).map(|i| (i * 100, 50)).collect();
        let mut f = HashMap::new();
        f.insert(0, (50, None));
        f.insert(100, (50, Some(40)));
        f.insert(200, (50, Some(20)));
        // The last frame is not listed: it gets the clip's length.
        let (t, listed) = video_ticks(&f, &locs, 20).unwrap();
        assert_eq!((t, listed), (vec![20, 40, 20, 20], 3));
        // A size that differs is another sample.
        f.insert(200, (51, Some(20)));
        f.insert(300, (49, Some(20)));
        assert!(video_ticks(&f, &locs, 20).is_none(), "under half listed");
        // Durations in another timescale (1001 vs 20 ticks) are not used.
        let g: HashMap<u64, (u32, Option<u32>)> =
            locs.iter().map(|&(o, s)| (o, (s, Some(1001)))).collect();
        assert!(video_ticks(&g, &locs, 20).is_none());
    }

    #[test]
    fn an_estimate_says_so_and_a_measurement_does_not() {
        let c = FrameTiming::Constant {
            fps: 30000.0 / 1001.0,
            clip_varies: true,
        };
        assert!(c.estimated());
        let s = c.sentence().unwrap();
        assert!(s.starts_with("Frame timing is estimated"), "{s}");
        assert!(s.contains("29.97"), "{s}");
        let m = FrameTiming::Headers { frames: 9, of: 10 };
        assert!(!m.estimated() && m.sentence().is_none());
    }

    fn vs(offset: u64) -> ScannedSample {
        ScannedSample {
            track: 0,
            offset,
            size: 1000,
            keyframe: false,
            time_hint: None,
        }
    }

    #[test]
    fn gaps_are_large_zero_or_unreadable_stretches_between_frames() {
        // 3 frames, a 300 KiB run of zeros, 2 frames, a 2 MiB run of noise, 1 frame, then
        // a 10 KiB run of padding that is not a gap.
        let mut data = vec![0u8; 4 << 20];
        for (i, b) in data.iter_mut().enumerate().skip(1_400_000).take(2 << 20) {
            *b = (i % 251) as u8 | 1;
        }
        let scan = ScanOutput {
            lost_pictures: None,
            layout_fits: false,
            samples: vec![
                vs(0),
                vs(1000),
                vs(2000),
                vs(400_000),
                vs(401_000),
                vs(3_600_000),
            ],
            unassigned: vec![
                3000..310_200,
                402_000..1_400_000 - 1,
                1_400_000..1_400_000 + (2 << 20),
                3_601_000..3_611_240,
            ],
            ..Default::default()
        };
        let g = find_gaps(&data, &scan, 0).unwrap();
        assert_eq!(g.len(), 3, "{g:?}");
        assert_eq!((g[0].frames_before, g[0].zero), (3, true));
        assert_eq!(g[0].bytes, 307_200);
        assert_eq!((g[1].frames_before, g[1].zero), (5, true));
        assert_eq!((g[2].frames_before, g[2].zero), (5, false));
        assert_eq!(g[2].bytes, 2 << 20);
    }

    #[test]
    fn many_unreadable_stretches_are_a_track_not_damage() {
        let mut data = vec![0u8; 40 << 20];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 251) as u8 | 1;
        }
        let mut samples = Vec::new();
        let mut unassigned = Vec::new();
        for k in 0..20u64 {
            samples.push(vs(k * (2 << 20)));
            unassigned.push(k * (2 << 20) + 1000..(k + 1) * (2 << 20));
        }
        let scan = ScanOutput {
            lost_pictures: None,
            layout_fits: false,
            samples,
            unassigned,
            ..Default::default()
        };
        assert!(find_gaps(&data, &scan, 0).unwrap().is_empty());
    }

    #[test]
    fn a_frame_far_larger_than_all_others_is_not_one() {
        let frame = |i: u64, size: u32, keyframe: bool| ScannedSample {
            size,
            keyframe,
            ..vs(i * 1_000_000)
        };
        let scan = |big: ScannedSample| {
            let mut samples: Vec<_> = (0..40).map(|i| frame(i, 30_000, i % 20 == 0)).collect();
            samples[25] = big;
            ScanOutput {
                samples,
                ..Default::default()
            }
        };
        let mut s = scan(frame(25, 900_000, false));
        drop_impossible_frames(&mut s, Some(0));
        assert_eq!(s.samples.len(), 39);
        assert_eq!(s.unassigned, vec![25_000_000..25_900_000]);
        // One large picture that needs no other can be real, and so can a smaller one.
        for big in [frame(25, 900_000, true), frame(25, 200_000, false)] {
            let mut s = scan(big);
            drop_impossible_frames(&mut s, Some(0));
            assert_eq!(s.samples.len(), 40);
        }
    }

    #[test]
    fn partly_written_last_prores_frame_is_left_out() {
        use crate::scan::framed::tests::prores_frame;
        let whole = prores_frame(20_000, 1920, 1080, 0x55);
        let mut padded = prores_frame(20_000, 1920, 1080, 0x55);
        // A whole frame may end in a few zero bytes.
        padded[20_000 - 64..].fill(0);
        let mut cut = prores_frame(20_000, 1920, 1080, 0x55);
        cut[12_000..].fill(0);
        assert!(!prores_unfinished(&whole, 0, 20_000));
        assert!(!prores_unfinished(&padded, 0, 20_000));
        assert!(prores_unfinished(&cut, 0, 20_000));

        let mut data = whole.clone();
        data.extend(&cut);
        let sample = |offset| ScannedSample {
            track: 0,
            offset,
            size: 20_000,
            keyframe: true,
            time_hint: None,
        };
        let mut scan = ScanOutput {
            lost_pictures: None,
            layout_fits: false,
            samples: vec![sample(0), sample(20_000)],
            ..Default::default()
        };
        drop_unfinished_prores_frame(&data, &mut scan);
        assert_eq!(scan.samples, vec![sample(0)]);
        assert_eq!(scan.unassigned, vec![20_000..40_000]);
        // A whole last frame stays.
        let mut scan = ScanOutput {
            lost_pictures: None,
            layout_fits: false,
            samples: vec![sample(0)],
            ..Default::default()
        };
        drop_unfinished_prores_frame(&data, &mut scan);
        assert_eq!(scan.samples.len(), 1);
    }

    fn video_track(timescale: u32, delta: u32, mean: f64) -> RefTrack {
        RefTrack {
            moov_index: 0,
            track_id: 1,
            handler: FourCC::new(b"vide"),
            kind: TrackKind::Video,
            codec: FourCC::new(b"avc1"),
            timescale,
            sample_delta: delta,
            mean_delta: mean,
            sample_count: 7401,
            fixed_sample_size: 0,
            mean_sample_size: 50_000.0,
            samples_per_chunk: 1,
            has_ctts: false,
            has_stss: true,
            edit_media_time: None,
            audio: None,
            video: None,
        }
    }

    #[test]
    fn mixed_frame_durations_get_the_mean_rate() {
        // iPhone: 29.97 fps in 1/600 s ticks, mostly 20 with some 21.
        let v = exact_rate(&video_track(600, 20, 600.0 / (30000.0 / 1001.0))).unwrap();
        assert_eq!((v.timescale, v.sample_delta), (30000, 1001));
        // Constant durations, or a rate that is not a standard one, stay as they are.
        assert!(exact_rate(&video_track(30000, 1001, 1001.0)).is_none());
        assert!(exact_rate(&video_track(600, 20, 20.37)).is_none());
        // 25 fps in a timescale that holds it exactly.
        let v = exact_rate(&video_track(600, 25, 24.0)).unwrap();
        assert_eq!((v.timescale, v.sample_delta), (600, 24));
    }

    #[test]
    fn zero_bytes_are_counted_exactly_then_sampled() {
        // 3 MiB: 1 MiB of zeros, 1 MiB of 0x5a, 1 MiB half zeros.
        let mut d = vec![0u8; 1 << 20];
        d.extend(vec![0x5au8; 1 << 20]);
        d.extend((0..1 << 20).map(|i| if i % 2 == 0 { 0 } else { 7 }));
        let all = std::iter::once(0..d.len() as u64).collect::<Vec<_>>();
        let exact = (1 << 20) + (1 << 19);
        assert_eq!(zero_bytes(&d.as_slice(), &all, 64 << 20).unwrap(), exact);
        // A budget of one block reads every third block: an estimate.
        let est = zero_bytes(&d.as_slice(), &all, 1 << 20).unwrap();
        assert!(est > 0 && est <= d.len() as u64, "{est}");
        assert_eq!(zero_bytes(&d.as_slice(), &[], 1 << 20).unwrap(), 0);
        assert_eq!(
            zero_bytes(&d.as_slice(), std::slice::from_ref(&(5..9)), 1 << 20).unwrap(),
            4
        );
    }
}
