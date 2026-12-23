//! `rewrap`: containers other than MP4 and MOV.
//!
//! The strategy reads the packets that are left in a damaged AVCHD, MPEG transport stream, MXF,
//! Matroska, WebM or AVI file and writes their pictures and sound, unchanged, into a new MP4 or MOV
//! ([`crate::container::rebuild`]). It needs no healthy clip: these containers carry the decoder
//! settings inside the recording.

use std::path::Path;

use crate::container::{self, Job};
use crate::diagnose::Diagnosis;
use crate::error::{Error, Result};
use crate::mp4::tables::MP4_EPOCH_OFFSET;
use crate::read_at::{FileSource, ReadAt, Tolerant};

use super::{
    Applicability, Candidate, Context, Expectation, Loss, LossKind, Outcome, PipelineEvent,
    Strategy, StrategyId,
};

/// The new file's extension for a diagnosed input: `MOV` for sound and picture formats that
/// MP4 players do not expect in an MP4, else `MP4`.
pub fn output_extension(d: &Diagnosis) -> &'static str {
    match &d.contents {
        Some(f) if f.quicktime && f.repairable => "MOV",
        _ => "MP4",
    }
}

/// [`output_extension`] for a file that is not diagnosed yet.
pub fn output_extension_for(path: &Path) -> &'static str {
    let mov = || {
        let src = FileSource::open(path).ok()?;
        let head = src.read_vec(0, src.size().min(4 << 20) as usize).ok()?;
        let c = match crate::diagnose::probe::sniff(&head, &[], None) {
            Some(c) => Some(c).filter(|&c| container::handles(c)),
            None => container::find_inside(&src),
        }?;
        container::writes_quicktime(&src, c)
    };
    if mov() == Some(true) { "MOV" } else { "MP4" }
}

pub struct Rewrap;

impl Strategy for Rewrap {
    fn id(&self) -> StrategyId {
        StrategyId::Rewrap
    }

    fn applies(&self, d: &Diagnosis, _: &Context) -> Applicability {
        let na = |why: String| Applicability::NotApplicable { why };
        let Some(f) = &d.contents else {
            return na("only for AVCHD, MPEG transport streams, MXF, MKV, WebM and AVI".into());
        };
        if !f.repairable {
            return na(f
                .obstacle
                .clone()
                .unwrap_or_else(|| "no picture stream was found in it".into()));
        }
        if d.is_healthy() {
            return na("nothing in the file is damaged".into());
        }
        Applicability::Applicable {
            why: "the packets that are left say which stream they belong to and when they play"
                .into(),
        }
    }

    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        let id = self.id();
        let file = FileSource::open(&d.path)
            .map_err(|e| Error::io(format!("cannot open {}", d.path.display()), e))?;
        file.sequential_hint(true);
        // The new file holds the same data, so it is about as large.
        crate::volume::check_fits(&crate::volume::parent_dir(out), file.size())?;
        // Unreadable sectors read as zeros and count as damage.
        let src = Tolerant::new(file, true);
        events(&PipelineEvent::Phase {
            strategy: id,
            message: "reading the packets that are left".into(),
        });
        let time = std::fs::metadata(&d.path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_secs() + MP4_EPOCH_OFFSET);
        let made = container::rebuild(
            &src,
            d.container,
            out,
            &mut Job {
                time,
                check: ctx.decode,
                progress: &mut |stage, done, total| {
                    events(&PipelineEvent::Progress {
                        strategy: id,
                        stage: stage.into(),
                        done,
                        total,
                    })
                },
                cancel: &ctx.cancel,
            },
        )
        .inspect_err(|_| {
            let _ = std::fs::remove_file(out);
        })?;
        let mut losses = made.built.losses;
        let bad = src.bad_bytes();
        if bad > 0 {
            losses.push(
                Loss::new(
                    None,
                    format!(
                        "{:.1} MB of the file could not be read from the disk or card.",
                        bad as f64 / 1e6
                    ),
                )
                .kind(LossKind::Damaged),
            );
        }
        let mut notes = made.built.notes;
        notes.push(
            if made.quicktime {
                "The new file is a MOV: its picture and sound formats belong in one, and editors \
                 expect them there. Nothing was encoded again."
            } else {
                "The new file is an MP4, which nearly every player and editor opens. Nothing was \
                 encoded again."
            }
            .into(),
        );
        Ok(Outcome::Candidate(Candidate {
            strategy: id,
            path: out.to_path_buf(),
            expected: Expectation {
                frames: Some(made.built.expected_frames),
                seconds: Some(made.built.expected_seconds),
                basis: "the recording's own time stamps".into(),
                ..Expectation::default()
            },
            losses,
            dropped_bytes: made.unread_bytes,
            detail: None,
            notes,
            settings: None,
            timing: None,
            likely_rates: Vec::new(),
        }))
    }
}
