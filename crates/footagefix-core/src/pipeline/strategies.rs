//! The strategies built on existing code: remux, the Canon engine, card carving, salvage.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::card;
use crate::carve::{self, ScanEvent, ScanOptions, ScanPhase};
use crate::diagnose::{Container, Diagnosis, MoovState};
use crate::error::{Error, Result};
use crate::mp4::reference::Reference;
use crate::mp4::{remux, writer};
use crate::read_at::{FileSource, ReadAt};
use crate::repair::{self, ReferenceSource, RepairOptions, RepairReport};
use crate::repi::DatIndex;

use super::score::clock;
use super::{
    Applicability, Candidate, Context, ExpandedItem, Expectation, Loss, LossKind, Outcome,
    PipelineEvent, Strategy, StrategyId, engine_event,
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
        if m.moov == MoovState::Truncated
            && d.moov.is_some()
            && m.tracks.iter().any(|t| t.handler.0 == *b"vide")
        {
            return applicable(
                "the index is cut at the end; its readable tracks and tables are used",
            );
        }
        if m.moov != MoovState::Present || d.moov.is_none() {
            return not_applicable("the file has no readable index to rewrite");
        }
        if let Some(c) = m
            .data_check
            .as_ref()
            .filter(|c| m.fragmented && c.is_damaged())
        {
            return applicable(format!(
                "the fragments point to {} damaged sample(s); they can be left out",
                c.damaged_samples
            ));
        }
        if m.fragmented && !m.lost_fragments.is_empty() {
            return applicable("a fragment in the middle is gone; the ones after it are kept");
        }
        if m.fragmented {
            if !m.last_fragment_complete {
                return applicable(
                    "the file was cut inside its last fragment; the complete fragments are kept",
                );
            }
            return not_applicable("every fragment is complete");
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
        if let Some(c) = m.data_check.as_ref().filter(|c| c.is_damaged()) {
            return applicable(format!(
                "the index points to {} damaged sample(s); they can be left out",
                c.damaged_samples
            ));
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
        let fragmented = d.mp4.as_ref().is_some_and(|m| m.fragmented);
        let hurt = |m: &crate::diagnose::Mp4Facts| {
            m.data_check.as_ref().is_some_and(|c| c.is_damaged()) || !m.lost_fragments.is_empty()
        };
        // One index for the whole file can leave out the damaged samples.
        let whole;
        let moov = if fragmented {
            if !d.mp4.as_ref().is_some_and(hurt) {
                return trim_fragments(d, ctx, &src, moov, out, events);
            }
            let boxes = crate::mp4::flatten::all_boxes(&src)
                .map_err(|e| Error::io(format!("cannot read {}", d.path.display()), e))?;
            whole = crate::mp4::flatten::flatten(&src, moov, &boxes).map_err(|e| {
                Error::Unsupported(format!("the fragments cannot be put in one index: {e}"))
            })?;
            &whole.moov
        } else {
            moov
        };
        events(&PipelineEvent::Phase {
            strategy: self.id(),
            message: "rewriting the index".into(),
        });
        let damaged = d
            .mp4
            .as_ref()
            .and_then(|m| m.data_check.as_ref())
            .map(|c| c.damaged.clone())
            .unwrap_or_default();
        let plan = remux::plan_remux_dropping(&src, d.ftyp.clone(), moov, src.size(), &damaged)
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
        let gap_frames: usize = plan.dropped_gaps.iter().map(|g| g.frames).sum();
        let tail_frames = plan.video_frames_indexed - plan.video_frames_kept - gap_frames;
        if tail_frames > 0 && plan.video_frames_in_file < plan.video_frames_indexed {
            losses.push(
                Loss::new(
                    Some(missing),
                    format!(
                        "The last {} ({} frames) listed in the file's index are not in the file: \
                     the file was cut short.",
                        clock(missing),
                        plan.video_frames_indexed - plan.video_frames_in_file
                    ),
                )
                .kind(LossKind::Cutoff)
                .with_span(plan.video_seconds_kept, plan.video_seconds_indexed),
            );
        } else if tail_frames > 0 && missing > 0.0 {
            losses.push(
                Loss::new(
                    Some(missing),
                    format!(
                        "The last {} ({tail_frames} frames) were damaged and were left out.",
                        clock(missing),
                    ),
                )
                .kind(LossKind::Damaged)
                .with_span(plan.video_seconds_kept, plan.video_seconds_indexed),
            );
        }
        for g in &plan.dropped_gaps {
            let lost = g.end_seconds - g.start_seconds;
            losses.push(
                Loss::held(
                    lost,
                    format!(
                        "{} of video from {} to {} ({} frames) was damaged and was left out; the \
                     picture holds still there while the sound plays on.",
                        clock(lost),
                        clock(g.start_seconds),
                        clock(g.end_seconds),
                        g.frames
                    ),
                )
                .with_span(g.start_seconds, g.end_seconds),
            );
        }
        let lost = d.mp4.as_ref().map_or(&[][..], |m| &m.lost_fragments);
        for &[from, to] in lost {
            // Frames before it that were left out as damaged end at the same place.
            let known = losses
                .iter()
                .filter_map(|l| l.span)
                .any(|s| s[0] <= from && s[1] >= to - 1e-3);
            if !known {
                losses.push(
                    Loss::held(
                        to - from,
                        format!(
                            "{} of video from {} to {} was damaged and was left out; the picture \
                             holds still there.",
                            clock(to - from),
                            clock(from),
                            clock(to)
                        ),
                    )
                    .with_span(from, to),
                );
            }
        }
        let audio_left_out: usize = plan
            .kept
            .iter()
            .filter(|k| k.1.0 != *b"vide")
            .filter_map(|k| damaged.iter().find(|(id, _)| *id == k.0))
            .map(|(_, v)| v.len())
            .sum();
        if audio_left_out > 0 {
            losses.push(Loss::new(
                None,
                format!(
                    "{audio_left_out} damaged audio packet(s) were left out (a short silence at \
                     each)."
                ),
            )
            .kind(LossKind::Damaged));
        }
        // An index that ends early says nothing about the tables that were behind the cut.
        let mut short = false;
        let mut media = (None, None);
        if let Some(m) = d.mp4.as_ref().filter(|m| m.moov == MoovState::Truncated) {
            let held = m.mdat.as_ref().map_or(0, |x| x.payload_in_file);
            let listed: u64 = crate::mp4::remux::read_tracks(moov, src.size())
                .iter()
                .flatten()
                .flat_map(|t| &t.sizes)
                .map(|&s| s as u64)
                .sum();
            let missing = held.saturating_sub(listed);
            if missing > (held / 1000).max(4096) {
                short = true;
                media = (Some(held), Some(listed.min(held)));
                losses.push(Loss::new(
                    None,
                    format!(
                        "The index is cut off. About {:.1} MB of the recording is still in the \
                         file, but the part of the index that lists it is gone.",
                        missing as f64 / 1e6
                    ),
                ));
            }
        }
        if plan.misplaced > 0 {
            short = true;
            losses.push(
                Loss::new(
                    None,
                    format!(
                        "The index is damaged: it places {} pieces of picture or sound outside \
                         the file. They were left out.",
                        plan.misplaced
                    ),
                )
                .kind(LossKind::Damaged),
            );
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
                // The frames an incomplete index lists are not what the file holds.
                frames: media.0.is_none().then_some(plan.video_frames_kept as u64),
                seconds: media.0.is_none().then_some(plan.video_seconds_kept),
                media_bytes: media.0,
                covered_bytes: media.1,
                short,
                basis: if plan.dropped_gaps.is_empty() {
                    "frames of the file's index that are inside the file".into()
                } else {
                    "frames of the file's index that are inside the file and undamaged".into()
                },
                ..Default::default()
            },
            losses,
            dropped_bytes: 0,
            detail: None,
            notes,
            settings: Some(Box::new(super::settings::SettingsSource {
                kind: super::settings::SettingsKind::OwnIndex,
                detail: "the file's index".into(),
                description: "the file's own index".into(),
            })),
            timing: Some(Box::new(super::generic::FrameTiming::OwnIndex)),
            likely_rates: Vec::new(),
        }))
    }
}

/// Writes a fragmented file cut inside its last fragment: every complete fragment, and the part
/// of the last one whose samples are in the file (`mp4::fragment`).
fn trim_fragments(
    d: &Diagnosis,
    ctx: &Context,
    src: &FileSource,
    moov: &crate::mp4::atom::Atom,
    out: &Path,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<Outcome> {
    use crate::mp4::fragment;
    events(&PipelineEvent::Phase {
        strategy: StrategyId::Remux,
        message: "keeping the complete fragments".into(),
    });
    let boxes = crate::mp4::atom::scan_top_level(src)
        .map_err(|e| Error::io(format!("cannot read {}", d.path.display()), e))?;
    let defaults = fragment::trex_defaults(moov);
    let tracks = d.mp4.as_ref().map(|m| m.tracks.clone()).unwrap_or_default();
    let video = tracks
        .iter()
        .find(|t| t.handler.0 == *b"vide")
        .map(|t| (t.track_id, t.timescale));
    let timescales: Vec<(u32, u32)> = tracks.iter().map(|t| (t.track_id, t.timescale)).collect();
    let mut read = |o: u64, n: usize| src.read_vec(o, n).ok();
    let mut plan =
        fragment::plan_trim(&boxes, src.size(), &defaults, video, &timescales, &mut read)
            .map_err(|e| Error::Unsupported(format!("the fragments cannot be cut: {e}")))?;
    // The movie extends header (`mehd`) gives the uncut length; players would show it. Turn it
    // into free space (same size, so nothing moves).
    if let Some(mb) = boxes.iter().find(|b| b.kind.0 == *b"moov") {
        if let Some(bytes) = read(mb.offset, mb.size.min(64 << 20) as usize) {
            if let Some(at) = fragment::find_child_box(&bytes, &[b"mvex", b"mehd"]) {
                plan.patches
                    .push((mb.offset + at as u64 + 4, b"free".to_vec()));
            }
            if let Some((vid, ts)) = video {
                let (_, ticks) =
                    fragment::count_track(&boxes, plan.copy_end, &defaults, vid, &mut read);
                let kept = ticks as f64 / ts.max(1) as f64 - plan.video_seconds_lost.unwrap_or(0.0);
                for (at, b) in fragment::cap_durations(&bytes, kept) {
                    plan.patches.push((mb.offset + at as u64, b));
                }
            }
        }
    }
    if plan.fragments_kept == 0 {
        return Err(Error::Unsupported(
            "the file was cut inside its first fragment: no complete fragment is left".into(),
        ));
    }
    crate::volume::check_fits(&crate::volume::parent_dir(out), plan.copy_end)?;
    src.sequential_hint(true);
    copy_with_patches(
        src,
        out,
        plan.copy_end,
        &plan.patches,
        &mut |done, total| {
            events(&PipelineEvent::Progress {
                strategy: StrategyId::Remux,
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
    let mut frames = None;
    let mut seconds = None;
    if let Some((vid, ts)) = video {
        let (n, ticks) = fragment::count_track(&boxes, plan.copy_end, &defaults, vid, &mut read);
        // The last fragment's header was rewritten in the output; count it there.
        let kept_n = n - plan.video_lost.min(n);
        frames = Some(kept_n);
        let lost_s = plan.video_seconds_lost.unwrap_or(0.0);
        seconds = Some(ticks as f64 / ts.max(1) as f64 - lost_s);
        if plan.video_lost > 0 {
            let kept_s = seconds.unwrap_or(0.0).max(0.0);
            let mut l = Loss::new(
                Some(lost_s),
                format!(
                    "The last {} ({} frames) of the last fragment are not in the file: the file \
                     was cut short.",
                    clock(lost_s),
                    plan.video_lost
                ),
            )
            .kind(LossKind::Cutoff);
            if lost_s > 0.0 {
                l = l.with_span(kept_s, kept_s + lost_s);
            }
            losses.push(l);
        }
    }
    let mut notes = vec![format!(
        "{} complete fragment(s) kept; the last fragment keeps {} of its {} samples.",
        plan.fragments_kept, plan.last_kept, plan.last_listed
    )];
    if plan
        .patches
        .iter()
        .any(|p| p.1.get(4..8) == Some(b"free") && p.1.len() == 8)
    {
        notes.push(
            "Whole-file indexes (sidx, mfra) were blanked; they described the uncut file.".into(),
        );
    }
    Ok(Outcome::Candidate(Candidate {
        strategy: StrategyId::Remux,
        path: out.to_path_buf(),
        expected: Expectation {
            frames,
            seconds,
            basis: "frames of the fragments that are inside the file".into(),
            ..Default::default()
        },
        losses,
        dropped_bytes: src.size() - plan.copy_end,
        detail: None,
        notes,
        settings: Some(Box::new(super::settings::SettingsSource {
            kind: super::settings::SettingsKind::OwnIndex,
            detail: "the file's index".into(),
            description: "the file's own index".into(),
        })),
        timing: Some(Box::new(super::generic::FrameTiming::OwnIndex)),
        likely_rates: Vec::new(),
    }))
}

/// Copies `[0, end)` of `src` to a new file at `out`, with `patches` written over the copy.
fn copy_with_patches(
    src: &FileSource,
    out: &Path,
    end: u64,
    patches: &[(u64, Vec<u8>)],
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<()> {
    use std::io::Write;
    let io = |e| Error::io(format!("cannot write {}", out.display()), e);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)
        .map_err(io)?;
    let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
    let mut buf = vec![0u8; 8 << 20];
    let mut pos = 0u64;
    while pos < end {
        let n = (end - pos).min(buf.len() as u64) as usize;
        src.read_exact_at(&mut buf[..n], pos)
            .map_err(|e| Error::io("cannot read the input".to_string(), e))?;
        for (at, bytes) in patches {
            let (a, b) = (*at, at + bytes.len() as u64);
            if b <= pos || a >= pos + n as u64 {
                continue;
            }
            let from = a.max(pos);
            let to = b.min(pos + n as u64);
            buf[(from - pos) as usize..(to - pos) as usize]
                .copy_from_slice(&bytes[(from - a) as usize..(to - a) as usize]);
        }
        w.write_all(&buf[..n]).map_err(io)?;
        pos += n as u64;
        if !progress(pos, end) {
            drop(w);
            let _ = std::fs::remove_file(out);
            return Err(Error::Cancelled);
        }
    }
    w.flush().map_err(io)?;
    Ok(())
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
            raw_lengths: report.raw_lengths.clone(),
            ..Default::default()
        },
        losses,
        dropped_bytes: report.unreadable_bytes,
        detail: Some(Box::new(report)),
        notes,
        settings: None,
        timing: None,
        likely_rates: Vec::new(),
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
            let end = r.duration_seconds.max(0.0);
            losses.push(
                Loss::new(
                    Some(s),
                    format!(
                        "The last {} ({} frames) were never completely written: the camera \
                         stopped in the middle of them.",
                        clock(s),
                        t.dropped_samples
                    ),
                )
                .kind(LossKind::Cutoff)
                .with_span(end, end + s),
            );
        } else {
            losses.push(
                Loss::new(
                    None,
                    format!(
                        "The last {} bytes hold an incomplete piece of {} that the camera never \
                         finished writing; it was left out (less than one group of samples).",
                        t.missing_bytes.min(r.bytes_written),
                        t.kind.map_or("data".to_string(), |k| k.to_string())
                    ),
                )
                .kind(LossKind::Cutoff),
            );
        }
    }
    let why = if r.unreadable_bytes > 0 {
        format!(
            "{:.1} MB could not be read from the card",
            r.unreadable_bytes as f64 / 1e6
        )
    } else {
        "the data there is damaged".into()
    };
    // Each gap at its place on the timeline, when the engine measured where it is.
    let placed: Vec<(f64, f64)> = if fps > 0.0 {
        r.gaps
            .iter()
            .filter(|g| g.lost_frames > 0)
            .map(|g| {
                let to = g.resumes_at_frame.max(0) as f64 / fps;
                ((to - g.lost_frames as f64 / fps).max(0.0), to)
            })
            .collect()
    } else {
        Vec::new()
    };
    let placed_s: f64 = placed.iter().map(|(a, b)| b - a).sum();
    if !placed.is_empty() && (placed_s - r.lost_seconds).abs() <= 1.0 / fps.max(1.0) + 1e-6 {
        for (from, to) in placed {
            losses.push(
                Loss::held(
                    to - from,
                    format!(
                        "{} lost from {} to {}: {why}. The picture holds and the sound is \
                         silent there.",
                        clock(to - from),
                        clock(from),
                        clock(to)
                    ),
                )
                .with_span(from, to),
            );
        }
    } else if r.lost_seconds > 0.0 {
        let places = r.gaps.len().max(r.unreadable.len());
        losses.push(Loss::held(
            r.lost_seconds,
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
        // A file FootageFix moved out of the way: the clips beside its old place, then built in.
        let moved = matches!(ctx.reference, ReferenceSource::Auto)
            .then(|| crate::moved::home(&d.path))
            .filter(|h| *h != crate::volume::parent_dir(&d.path))
            .filter(|h| !super::settings::clips_in(h, 0).is_empty())
            .map(ReferenceSource::Dir);
        let reference = moved.as_ref().unwrap_or(&ctx.reference);
        run_canon(self.id(), reference, d, ctx, out, events)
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
        let (src, report, others) = search_card(&d.path, ctx, true, &mut on)?;
        let stem = d
            .path
            .file_stem()
            .map_or_else(|| "card".into(), |s| s.to_string_lossy().into_owned());
        let dir = ctx.out_dir.join(format!("{stem}_recovered"));
        let mut notes = report.notes.clone();
        notes.extend(others.notes.iter().cloned());
        if report.recordings.is_empty() && others.recordings.is_empty() {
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
                or_reference: None,
                output: None,
                found: Vec::new(),
                doubts: Vec::new(),
            });
        }
        let saved = save_others(&src, &others, &dir, &mut names, ctx, &mut notes, &mut on)?;
        for (rec, path) in saved {
            items.push(other_item(
                &src, &others, rec, path, &dir, &items, ctx, &mut notes, &mut on,
            )?);
        }
        Ok(Outcome::Expanded { items, notes })
    }
}

/// Searches a card for the recordings of every camera ([`crate::carve`] and [`crate::card`]).
/// `join` puts pieces together. Nothing is written but a scratch file in `ctx.work_dir`.
pub fn search_card(
    image: &Path,
    ctx: &Context,
    join: bool,
    on: &mut dyn FnMut(&ScanEvent),
) -> Result<(carve::ImageSource, carve::ScanReport, card::Finds)> {
    let src = carve::ImageSource::open(image)
        .map_err(|e| Error::io(format!("cannot open {}", image.display()), e))?;
    let opts = card::Options {
        cancel: Some(ctx.cancel.clone()),
        join,
        decode: ctx.decode,
        reference: match &ctx.reference {
            ReferenceSource::File(p) => Some(p.clone()),
            _ => None,
        },
    };
    let (mut report, finds) = card::search(&src, &opts, &mut |h| settings_of(h, ctx), on)?;
    report.is_device = src.is_device;
    Ok((src, report, finds))
}

/// [`search_card`] on its own, for `footagefix scan`. `reference`: a healthy clip for recordings that
/// no clip on the card fits.
pub fn scan_card(
    image: &Path,
    join: bool,
    reference: Option<&Path>,
    on: &mut dyn FnMut(&ScanEvent),
) -> Result<(carve::ImageSource, carve::ScanReport, card::Finds)> {
    crate::init();
    let mut ctx = super::planning_context(reference.map(|p| ReferenceSource::File(p.into())));
    ctx.work_dir = super::make_work_dir(&std::env::temp_dir().join("footagefix scan"))?;
    let found = search_card(image, &ctx, join, on);
    let _ = std::fs::remove_dir_all(&ctx.work_dir);
    found
}

/// Copies what [`scan_card`] found besides Canon's unfinished recordings into `dir`. `names` are
/// taken. The items can go to [`super::fix_item`]; `clips` also copies the clips they need for that.
#[allow(clippy::too_many_arguments)]
pub fn save_found(
    src: &carve::ImageSource,
    finds: &card::Finds,
    dir: &Path,
    names: &mut std::collections::HashSet<PathBuf>,
    clips: bool,
    reference: Option<&Path>,
    notes: &mut Vec<String>,
    on: &mut dyn FnMut(&ScanEvent),
) -> Result<Vec<ExpandedItem>> {
    let mut ctx = super::planning_context(reference.map(|p| ReferenceSource::File(p.into())));
    if !clips {
        ctx.reference = ReferenceSource::Builtin;
    }
    let mut items = Vec::new();
    for (rec, path) in save_others(src, finds, dir, names, &ctx, notes, on)? {
        items.push(other_item(
            src, finds, rec, path, dir, &items, &ctx, notes, on,
        )?);
    }
    Ok(items)
}

/// Settings for a recording that no clip on the card fits: what its first bytes and the built-in
/// profiles say. The settings search reads files, so the bytes go into one for a moment.
fn settings_of(head: &dyn ReadAt, ctx: &Context) -> Option<Reference> {
    let path = ctx.work_dir.join("start of a recording.mp4");
    let whole = [card::Piece {
        offset: Some(0),
        length: head.size(),
    }];
    let _ = std::fs::remove_file(&path);
    card::extract(head, &whole, &path, Some(&ctx.cancel), &mut |_| {}).ok()?;
    let own = Context {
        reference: ReferenceSource::Builtin,
        ..ctx.clone()
    };
    let found = crate::diagnose::diagnose(&path).ok().and_then(|d| {
        let scanner = ctx.scanner.clone().or_else(super::default_scanner)?;
        super::settings::resolve(&d, &own, &scanner, &mut |_| {}).ok()
    });
    let _ = std::fs::remove_file(&path);
    found.map(|s| s.reference)
}

/// Copies the recordings into `dir`, for as long as there is room.
fn save_others<'f>(
    src: &carve::ImageSource,
    finds: &'f card::Finds,
    dir: &Path,
    names: &mut std::collections::HashSet<PathBuf>,
    ctx: &Context,
    notes: &mut Vec<String>,
    on: &mut dyn FnMut(&ScanEvent),
) -> Result<Vec<(&'f card::Recording, PathBuf)>> {
    let mut out = Vec::new();
    for rec in &finds.recordings {
        // A file of that name can be from another card.
        let place = PathBuf::from(rec.name_by_place());
        let names_to_try = [PathBuf::from(rec.name()), place.clone()]
            .into_iter()
            .chain((2..).map(|n| {
                let stem = place.file_stem().unwrap_or_default().to_string_lossy();
                let ext = place.extension().unwrap_or_default().to_string_lossy();
                PathBuf::from(format!("{stem}_{n}.{ext}"))
            }));
        let mut path = PathBuf::new();
        for name in names_to_try {
            path = dir.join(&name);
            let usable = !path.exists() || card::is_copy(src, &rec.pieces, &path);
            if usable && names.insert(name) {
                break;
            }
        }
        if !path.exists() {
            // The copy, and the repaired file, which is about as large.
            let need = match rec.state {
                card::State::Finished => rec.length,
                card::State::Unfinished => rec.length * 2,
            };
            if let Err(e) = crate::volume::check_fits(dir, need) {
                notes.push(format!(
                    "The recording at byte {} was found but not saved: {}",
                    rec.offset,
                    e.user_message().message
                ));
                continue;
            }
            let unread = card::extract(src, &rec.pieces, &path, Some(&ctx.cancel), on)?;
            if unread > 0 {
                notes.push(format!(
                    "{:.1} MB of the recording at byte {} could not be read from the card",
                    unread as f64 / 1e6,
                    rec.offset
                ));
            }
        }
        notes.push(format!(
            "recording at byte {} saved as {}",
            rec.offset,
            path.display()
        ));
        out.push((rec, path));
    }
    Ok(out)
}

/// The next input for a saved recording, with the clip whose settings fit it.
#[allow(clippy::too_many_arguments)]
fn other_item(
    src: &carve::ImageSource,
    finds: &card::Finds,
    rec: &card::Recording,
    path: PathBuf,
    dir: &Path,
    before: &[ExpandedItem],
    ctx: &Context,
    notes: &mut Vec<String>,
    on: &mut dyn FnMut(&ScanEvent),
) -> Result<ExpandedItem> {
    // The search followed the recording with this clip, so it fits. A search of the folder judges by the
    // first bytes and can miss it.
    let mut or_reference = None;
    let reference = match (&ctx.reference, rec.clip) {
        (ReferenceSource::Builtin, _) => ReferenceSource::Builtin,
        // The search tried the user's clip along with those on the card.
        (ReferenceSource::File(_), None) => {
            or_reference = Some(ReferenceSource::Builtin);
            ctx.reference.clone()
        }
        (_, None) => ReferenceSource::Builtin,
        (given, Some(i)) => {
            let c = &finds.clips[i];
            let clips = dir.join("clips");
            std::fs::create_dir_all(&clips)
                .map_err(|e| Error::io(format!("cannot create {}", clips.display()), e))?;
            let mut p = clips.join(format!("clip_{}.MP4", c.offset));
            let mut n = 2;
            while p.exists() && !card::is_copy(src, &c.pieces, &p) {
                p = clips.join(format!("clip_{}_{n}.MP4", c.offset));
                n += 1;
            }
            let room = match p.exists() {
                true => Ok(()),
                false => crate::volume::check_fits(dir, c.length),
            };
            or_reference = Some(match given {
                ReferenceSource::File(_) => given.clone(),
                _ => ReferenceSource::Dir(clips),
            });
            match room {
                Ok(()) => {
                    if !p.exists() {
                        card::extract(src, &c.pieces, &p, Some(&ctx.cancel), on)?;
                    }
                    ReferenceSource::File(p)
                }
                Err(e) => {
                    notes.push(format!(
                        "The healthy clip at byte {} was not saved: {}",
                        c.offset,
                        e.user_message().message
                    ));
                    ReferenceSource::Builtin
                }
            }
        }
    };
    // A camera gives a recording and its preview copy one name (`DJI_0001.MP4`, `DJI_0001.LRF`), and
    // both would become `DJI_0001_repaired.MP4`.
    let same = |p: &Path| p.file_stem() == path.file_stem();
    let output = before.iter().any(|i| same(&i.path)).then(|| {
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        dir.join(format!("{stem}_{ext}_repaired.MP4"))
    });
    Ok(ExpandedItem {
        hint: Some(rec.hint()),
        reference,
        or_reference,
        output,
        found: rec.sentences(),
        doubts: rec.doubts(),
        path,
    })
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
