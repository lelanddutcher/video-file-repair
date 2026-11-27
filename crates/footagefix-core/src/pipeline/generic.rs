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

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::codec::{FrameAnalyzer, FrameInfo, VideoCodec};
use crate::diagnose::{Container, Diagnosis, MoovState};
use crate::error::{Error, Result};
use crate::fourcc::FourCC;
use crate::mapping::{Chunk, TrackPlan};
use crate::mp4::reference::{Reference, TrackKind};
use crate::mp4::tables::MP4_EPOCH_OFFSET;
use crate::mp4::writer::{self, MoovOptions, TrackOutput};
use crate::read_at::{FileSource, ReadAt};
use crate::repair::ReferenceSource;
use crate::timing;

use super::{
    Applicability, Candidate, Context, Expectation, Loss, Outcome, PipelineEvent, Strategy,
    StrategyId,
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
                        t.audio
                            .as_ref()
                            .map(|a| a.channels * a.bits_per_sample.div_ceil(8))
                            .filter(|&b| b > 0)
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
                    p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "mov"))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The clip whose settings the rebuild uses: the user's clip, the first healthy clip in the
/// user's folder, or (automatic) the first healthy clip with the same extension next to the
/// input.
pub fn template_clip(d: &Diagnosis, reference: &ReferenceSource) -> Option<PathBuf> {
    match reference {
        ReferenceSource::File(p) => Some(p.clone()),
        ReferenceSource::Dir(dir) => video_files(dir).into_iter().find(|p| healthy_clip(p)),
        ReferenceSource::Auto => {
            let dir = crate::volume::parent_dir(&d.path);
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

/// Rebuilds the index of an MP4/MOV without one: scanner output + a healthy clip's settings.
pub struct GenericScan;

impl Strategy for GenericScan {
    fn id(&self) -> StrategyId {
        StrategyId::GenericScan
    }

    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability {
        let na = |why: &str| Applicability::NotApplicable { why: why.into() };
        if d.canon.is_some() {
            return na("Canon's recovery index is used instead");
        }
        match (&d.container, &d.mp4) {
            (Container::Headerless, _) => {}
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
        if template_clip(d, &ctx.reference).is_none() {
            return Applicability::NeedsReference {
                why: "the codec settings are not in the file; a healthy clip from the same \
                      camera with the same settings is needed"
                    .into(),
            };
        }
        Applicability::Applicable {
            why: "media data without an index; settings from a healthy clip".into(),
        }
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        let scanner = ctx
            .scanner
            .clone()
            .ok_or_else(|| Error::Unsupported("the frame scanner is not built yet".into()))?;
        let clip = template_clip(d, &ctx.reference)
            .ok_or_else(|| Error::Unsupported("no healthy clip to take settings from".into()))?;
        let reference = Reference::open(&clip)?;
        let templates = templates_from(&reference);
        let vt = reference
            .video_track()
            .ok_or_else(|| Error::Unsupported("the healthy clip has no video track".into()))?;
        let vf = vt.video.as_ref();
        let codec = VideoCodec::from_config(
            vt.codec,
            vf.and_then(|v| v.config_kind),
            vf.map_or(&[][..], |v| &v.config),
        )
        .map_err(|e| Error::BadReference {
            path: clip.clone(),
            reason: e,
        })?;
        let src = FileSource::open(&d.path)
            .map_err(|e| Error::io(format!("cannot open {}", d.path.display()), e))?;
        let start = d
            .payload_offset
            .ok_or_else(|| Error::Unsupported("no media data".into()))?;
        let payload_end = d
            .mp4
            .as_ref()
            .and_then(|m| m.mdat.as_ref())
            .map_or(src.size(), |m| start + m.payload_in_file);
        let end = payload_end
            .min(src.size().saturating_sub(d.tail_zero_bytes))
            .max(start);
        events(&PipelineEvent::Phase {
            strategy: self.id(),
            message: format!(
                "scanning {:.1} MB for frames with {}'s settings",
                (end - start) as f64 / 1e6,
                clip.display()
            ),
        });
        let input = ScanInput {
            src: &src,
            range: start..end,
            tracks: &templates,
            nal_length_size: codec.length_size(),
            reference: Some(&reference),
        };
        let id = self.id();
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
        let built = build_output(&reference, &templates, &codec, &src, &scan)?;
        let mtime = std::fs::metadata(&d.path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_secs() + MP4_EPOCH_OFFSET);
        let outputs: Vec<TrackOutput> = built
            .plans
            .iter()
            .map(|p| TrackOutput {
                ref_track: &reference.tracks[p.ref_track],
                plan: p,
                video: (p.ref_track == built.video_index).then_some(&built.timing),
            })
            .collect();
        let opts = MoovOptions::default();
        let (probe, _) = writer::build_moov_with(&reference, &outputs, 0, mtime, &opts)
            .map_err(Error::Unsupported)?;
        let payload_at = reference.ftyp.len() as u64 + probe.encoded_len() + 16;
        let delta = payload_at as i64 - built.copy_start as i64;
        let (moov, summary) = writer::build_moov_with(&reference, &outputs, delta, mtime, &opts)
            .map_err(Error::Unsupported)?;
        src.sequential_hint(true);
        writer::write_file(
            out,
            &reference.ftyp,
            &moov.to_bytes(),
            &src,
            built.copy_start,
            built.copy_end,
            0,
            &mut |done, total| {
                events(&PipelineEvent::Progress {
                    strategy: id,
                    stage: "writing".into(),
                    done,
                    total,
                });
                !ctx.cancelled()
            },
        )
        .inspect_err(|_| {
            let _ = std::fs::remove_file(out);
        })?;
        let unassigned: u64 = scan.unassigned.iter().map(|r| r.end - r.start).sum();
        let mut losses = Vec::new();
        if unassigned > 1 << 20 {
            losses.push(Loss::new(
                None,
                format!(
                    "{:.1} MB of data could not be assigned to any track and were left out.",
                    unassigned as f64 / 1e6
                ),
            ));
        }
        let mut notes = scan.notes.clone();
        notes.push(format!(
            "codec settings from {} (scanner: {})",
            clip.display(),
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
        Ok(Outcome::Candidate(Candidate {
            strategy: id,
            path: out.to_path_buf(),
            expected: Expectation {
                frames: None,
                seconds: None,
                basis: "no index; estimate only".into(),
            },
            losses,
            dropped_bytes: unassigned,
            detail: None,
            notes,
        }))
    }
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
}

/// Turns scanner output into one [`TrackPlan`] per track and the video timing tables.
pub fn build_output<R: ReadAt + ?Sized>(
    reference: &Reference,
    templates: &[TrackTemplate],
    codec: &VideoCodec,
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
    let mut analyzer = FrameAnalyzer::new(codec.clone());
    let mut frames: Vec<FrameInfo> = Vec::with_capacity(vp.sample_count as usize);
    let mut damaged = 0u64;
    for (i, (o, s)) in vp.sample_locations().enumerate() {
        let f = match analyzer.analyze(src, o, s) {
            Ok(f) => f,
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
    Ok(Built {
        plans,
        timing,
        video_index,
        copy_start,
        copy_end,
        damaged,
    })
}
