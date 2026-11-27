//! The strategies built on existing code: remux, the Canon engine, card carving, salvage.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::carve::{self, ScanEvent, ScanOptions, ScanPhase};
use crate::diagnose::{Container, Diagnosis, MoovState};
use crate::error::{Error, Result};
use crate::mp4::{remux, writer};
use crate::read_at::{FileSource, ReadAt};
use crate::repair::{self, ReferenceSource, RepairOptions, RepairReport};
use crate::repi::DatIndex;

use super::score::clock;
use super::{
    Applicability, Candidate, Context, ExpandedItem, Expectation, Loss, Outcome, PipelineEvent,
    Strategy, StrategyId, engine_event,
};

fn applicable(why: impl Into<String>) -> Applicability {
    Applicability::Applicable { why: why.into() }
}

fn not_applicable(why: impl Into<String>) -> Applicability {
    Applicability::NotApplicable { why: why.into() }
}

fn open(path: &Path) -> Result<FileSource> {
    FileSource::open(path).map_err(|e| Error::io(format!("cannot open {}", path.display()), e))
}

// ---------------------------------------------------------------------------------------------
// Remux
// ---------------------------------------------------------------------------------------------

/// Rewrites a file's own index: drops samples past the end of the file, unwraps 32-bit
/// offsets, writes `co64`. Pure Rust; the payload is copied unchanged.
pub struct Remux;

impl Strategy for Remux {
    fn id(&self) -> StrategyId {
        StrategyId::Remux
    }

    fn applies(&self, d: &Diagnosis, _: &Context) -> Applicability {
        let Some(m) = &d.mp4 else {
            return not_applicable("not an MP4 or MOV file");
        };
        if m.moov != MoovState::Present || d.moov.is_none() {
            return not_applicable("the file has no readable index to rewrite");
        }
        if m.fragmented {
            return not_applicable("fragmented files are not rewritten yet");
        }
        if !m.tracks.iter().any(|t| t.handler.0 == *b"vide") {
            return not_applicable("the index has no video track");
        }
        if m.samples_past_end > 0 {
            return applicable(format!(
                "the index lists {} sample(s) past the end of the file",
                m.samples_past_end
            ));
        }
        if m.offsets_wrapped {
            return applicable("32-bit offsets wrapped around 4 GiB");
        }
        not_applicable("the index is complete and points inside the file")
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        let src = open(&d.path)?;
        let moov = d
            .moov
            .as_ref()
            .ok_or(Error::Unsupported("no index".into()))?;
        events(&PipelineEvent::Phase {
            strategy: self.id(),
            message: "rewriting the index".into(),
        });
        let plan = remux::plan_remux(&src, d.ftyp.clone(), moov, src.size())
            .map_err(|e| Error::Unsupported(format!("the index cannot be rewritten: {e}")))?;
        crate::volume::check_fits(&crate::volume::parent_dir(out), plan.output_size())?;
        src.sequential_hint(true);
        let id = self.id();
        writer::write_file(
            out,
            &plan.ftyp,
            &plan.moov,
            &src,
            plan.copy_start,
            plan.copy_end,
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
        let mut losses = Vec::new();
        let missing = plan.video_seconds_indexed - plan.video_seconds_kept;
        if plan.video_frames_kept < plan.video_frames_indexed {
            losses.push(Loss::new(
                Some(missing),
                format!(
                    "The last {} ({} frames) listed in the file's index are not in the file: \
                     the file was cut short.",
                    clock(missing),
                    plan.video_frames_indexed - plan.video_frames_kept
                ),
            ));
        }
        let mut notes = Vec::new();
        if plan.unwrapped {
            notes.push(
                "32-bit chunk offsets that wrapped past 4 GiB were corrected; the new index uses \
                 64-bit offsets."
                    .into(),
            );
        }
        for t in &plan.dropped_tracks {
            notes.push(format!(
                "{t} was left out: none of its samples are in the file"
            ));
        }
        for b in &plan.dropped_boxes {
            notes.push(format!(
                "{b} was left out (it could not be shortened correctly)"
            ));
        }
        Ok(Outcome::Candidate(Candidate {
            strategy: self.id(),
            path: out.to_path_buf(),
            expected: Expectation {
                frames: Some(plan.video_frames_kept as u64),
                seconds: Some(plan.video_seconds_kept),
                basis: "frames of the file's index that are inside the file".into(),
                ..Default::default()
            },
            losses,
            dropped_bytes: 0,
            detail: None,
            notes,
        }))
    }
}

// ---------------------------------------------------------------------------------------------
// Canon engine
// ---------------------------------------------------------------------------------------------

fn canon_applies(d: &Diagnosis) -> Option<Applicability> {
    if d.canon.is_none() {
        return Some(not_applicable("no Canon recovery index (repi) in the file"));
    }
    if d.mp4.as_ref().is_some_and(|m| m.moov == MoovState::Present) {
        return Some(not_applicable("the file already has an index"));
    }
    None
}

/// Walks the `.DAT` once per fix; both Canon strategies share the index.
fn canon_index(
    d: &Diagnosis,
    ctx: &Context,
    strategy: StrategyId,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<Arc<DatIndex>> {
    if let Some(i) = ctx.canon_index.get() {
        return Ok(i.clone());
    }
    let src = open(&d.path)?;
    src.sequential_hint(false);
    let opts = RepairOptions {
        cancel: Some(ctx.cancel.clone()),
        ..Default::default()
    };
    let index = repair::index_dat(&src, &opts, &mut |e| events(&engine_event(strategy, e)))
        .map_err(|e| repair::not_a_dat(&d.path, &src, e))?;
    let index = Arc::new(index);
    let _ = ctx.canon_index.set(index.clone());
    Ok(index)
}

fn run_canon(
    strategy: StrategyId,
    reference: &ReferenceSource,
    d: &Diagnosis,
    ctx: &Context,
    out: &Path,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<Outcome> {
    let index = canon_index(d, ctx, strategy, events)?;
    let frames: u64 = index
        .groups
        .iter()
        .filter(|g| g.kind.0 == *b"vide")
        .map(|g| g.complete as u64)
        .sum();
    let opts = RepairOptions {
        overwrite: false,
        cancel: Some(ctx.cancel.clone()),
        index: Some(index),
        ..ctx.repair.clone()
    };
    let report = repair::repair(&d.path, reference, out, &opts, &mut |e| {
        events(&engine_event(strategy, e))
    })?;
    let fps = if report.duration_seconds > 0.0 && report.video_frames > 0 {
        report.video_frames as f64 / report.duration_seconds
    } else {
        d.canon.as_ref().and_then(|c| c.fps).unwrap_or(0.0)
    };
    let (losses, notes) = canon_losses(d, &report, fps);
    Ok(Outcome::Candidate(Candidate {
        strategy,
        path: out.to_path_buf(),
        expected: Expectation {
            frames: Some(frames),
            seconds: (fps > 0.0).then(|| frames as f64 / fps),
            basis: "complete video frames in Canon's recovery index".into(),
            ..Default::default()
        },
        losses,
        dropped_bytes: report.unreadable_bytes,
        detail: Some(Box::new(report)),
        notes,
    }))
}

/// Plain-language losses and notes from the Canon engine's report.
fn canon_losses(d: &Diagnosis, r: &RepairReport, fps: f64) -> (Vec<Loss>, Vec<String>) {
    let mut losses = Vec::new();
    let mut notes = r.notes.clone();
    if let Some(t) = &r.truncation {
        let video = t.kind.is_some_and(|k| k.0 == *b"vide");
        if video && fps > 0.0 && t.dropped_samples > 0 {
            let s = t.dropped_samples as f64 / fps;
            losses.push(Loss::new(
                Some(s),
                format!(
                    "The last {} ({} frames) were never completely written: the camera \
                     stopped in the middle of them.",
                    clock(s),
                    t.dropped_samples
                ),
            ));
        } else {
            losses.push(Loss::new(
                None,
                format!(
                    "The last {} bytes hold an incomplete piece of {} that the camera never \
                     finished writing; it was left out (less than one group of samples).",
                    t.missing_bytes.min(r.bytes_written),
                    t.kind.map_or("data".to_string(), |k| k.to_string())
                ),
            ));
        }
    }
    if r.lost_seconds > 0.0 {
        let places = r.gaps.len().max(r.unreadable.len());
        let why = if r.unreadable_bytes > 0 {
            format!(
                "{:.1} MB could not be read from the card",
                r.unreadable_bytes as f64 / 1e6
            )
        } else {
            "the data there is damaged".into()
        };
        losses.push(Loss::new(
            Some(r.lost_seconds),
            format!(
                "{} lost in {places} place(s): {why}. The picture holds and the sound is silent \
                 there.",
                clock(r.lost_seconds)
            ),
        ));
    }
    if d.tail_zero_bytes > 1 << 20 {
        notes.push(format!(
            "The last {:.1} MB of the file are empty (zeros): the camera reserved the space but \
             recorded nothing there.",
            d.tail_zero_bytes as f64 / 1e6
        ));
    }
    for t in &r.tracks {
        if t.trimmed_samples > 0 {
            notes.push(format!(
                "track {} ({}): {} sample(s) after the last video frame were left out to keep \
                 sound and picture the same length",
                t.track_id, t.handler, t.trimmed_samples
            ));
        }
    }
    (losses, notes)
}

/// The Canon engine with the user's reference clip or folder, or the clips next to the
/// `.DAT` (then the built-in settings).
pub struct CanonRepi;

impl Strategy for CanonRepi {
    fn id(&self) -> StrategyId {
        StrategyId::CanonRepi
    }

    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability {
        if let Some(a) = canon_applies(d) {
            return a;
        }
        match &ctx.reference {
            ReferenceSource::Builtin => {
                not_applicable("built-in settings were chosen; see builtin_profile")
            }
            ReferenceSource::File(p) => applicable(format!(
                "Canon recovery index found; settings from {}",
                p.display()
            )),
            ReferenceSource::Dir(p) => applicable(format!(
                "Canon recovery index found; settings from a clip in {}",
                p.display()
            )),
            ReferenceSource::Auto => applicable(
                "Canon recovery index found; settings from a clip next to the file, else built in",
            ),
        }
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        run_canon(self.id(), &ctx.reference, d, ctx, out, events)
    }
}

/// The Canon engine with FootageFix's built-in camera settings only.
pub struct BuiltinProfile;

impl Strategy for BuiltinProfile {
    fn id(&self) -> StrategyId {
        StrategyId::BuiltinProfile
    }

    fn applies(&self, d: &Diagnosis, _: &Context) -> Applicability {
        if let Some(a) = canon_applies(d) {
            return a;
        }
        applicable("Canon recovery index found; built-in settings need no reference clip")
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        run_canon(self.id(), &ReferenceSource::Builtin, d, ctx, out, events)
    }
}

// ---------------------------------------------------------------------------------------------
// Card carving
// ---------------------------------------------------------------------------------------------

/// Finished clips tried as references for one recovered recording.
const MAX_REFERENCES: usize = 3;

/// Searches a card image for recordings and hands each to the pipeline.
pub struct CardCarve;

fn scan_event(ev: &ScanEvent) -> PipelineEvent {
    let s = StrategyId::CardCarve;
    match ev {
        ScanEvent::Phase { message, .. } => PipelineEvent::Phase {
            strategy: s,
            message: message.clone(),
        },
        ScanEvent::Progress { phase, done, total } => PipelineEvent::Progress {
            strategy: s,
            stage: match phase {
                ScanPhase::ReadingFileSystem => "reading_file_system",
                ScanPhase::Scanning => "scanning",
                ScanPhase::Following => "following",
                ScanPhase::Extracting => "extracting",
            }
            .into(),
            done: *done,
            total: *total,
        },
        ScanEvent::Found {
            what,
            offset,
            length,
        } => PipelineEvent::Note {
            strategy: Some(s),
            message: format!("found a {what:?} at byte {offset} ({length} bytes)").to_lowercase(),
        },
        ScanEvent::Note { message } => PipelineEvent::Note {
            strategy: Some(s),
            message: message.clone(),
        },
    }
}

impl Strategy for CardCarve {
    fn id(&self) -> StrategyId {
        StrategyId::CardCarve
    }

    fn applies(&self, d: &Diagnosis, _: &Context) -> Applicability {
        if d.container == Container::CardImage {
            applicable("the input is a card or disk image")
        } else {
            not_applicable("not a card or disk image")
        }
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        _out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        let opts = ScanOptions {
            cancel: Some(ctx.cancel.clone()),
            stitch: true,
        };
        let mut on = |e: &ScanEvent| events(&scan_event(e));
        let (src, report) = carve::scan_path(&d.path, &opts, &mut on)?;
        let stem = d
            .path
            .file_stem()
            .map_or_else(|| "card".into(), |s| s.to_string_lossy().into_owned());
        let dir = ctx.out_dir.join(format!("{stem}_recovered"));
        let mut notes = report.notes.clone();
        if report.recordings.is_empty() {
            return Ok(Outcome::Expanded {
                items: Vec::new(),
                notes,
            });
        }
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::io(format!("cannot create {}", dir.display()), e))?;
        let mut items = Vec::new();
        let mut names = std::collections::HashSet::new();
        for rec in &report.recordings {
            let mut name = carve::recovered_name(rec);
            if !names.insert(name.clone()) {
                name = PathBuf::from(format!("recovered_{}.DAT", rec.offset));
            }
            let path = dir.join(name);
            if !path.exists() {
                carve::extract(&src, rec, &path, &opts, &mut on)?;
            }
            let reference = match &ctx.reference {
                ReferenceSource::File(_) | ReferenceSource::Builtin => ctx.reference.clone(),
                _ => {
                    let refs = carve::reference_candidates(&report, rec, MAX_REFERENCES);
                    if refs.is_empty() {
                        ReferenceSource::Builtin
                    } else {
                        let clips = dir.join("clips");
                        std::fs::create_dir_all(&clips).map_err(|e| {
                            Error::io(format!("cannot create {}", clips.display()), e)
                        })?;
                        for c in refs {
                            let p = clips.join(format!("clip_{}.MP4", c.offset));
                            if !p.exists() {
                                carve::extract_clip(&src, c, &p, &opts, &mut on)?;
                            }
                        }
                        ReferenceSource::Dir(clips)
                    }
                }
            };
            notes.push(format!(
                "recording at byte {} saved as {}",
                rec.offset,
                path.display()
            ));
            items.push(ExpandedItem {
                path,
                hint: Some(carve::hint_for(rec)),
                reference,
            });
        }
        Ok(Outcome::Expanded { items, notes })
    }
}

// ---------------------------------------------------------------------------------------------
// Salvage
// ---------------------------------------------------------------------------------------------

/// Keeps only the ranges that decode. Not built yet.
pub struct Salvage;

impl Strategy for Salvage {
    fn id(&self) -> StrategyId {
        StrategyId::Salvage
    }

    fn applies(&self, _: &Diagnosis, _: &Context) -> Applicability {
        not_applicable("not built yet (a later version keeps only the parts that decode)")
    }

    fn run(
        &self,
        _: &Diagnosis,
        _: &Context,
        _: &Path,
        _: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        Err(Error::Unsupported("salvage is not built yet".into()))
    }
}
