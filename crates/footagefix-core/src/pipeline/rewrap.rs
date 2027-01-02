//! `rewrap`: containers other than MP4 and MOV.
//!
//! The strategy reads the packets that are left in a damaged AVCHD, MPEG transport stream, MXF,
//! Matroska, WebM or AVI file and writes their pictures and sound, unchanged, into a new MP4 or MOV
//! ([`crate::container::rebuild`]). It rarely needs a healthy clip: these containers carry the decoder
//! settings inside the recording. Matroska, WebM and AVI have them only at the start. When that is lost
//! and the packets do not repeat them, a healthy file from the same program gives them.

use std::path::{Path, PathBuf};

use crate::container::{self, Job};
use crate::diagnose::Diagnosis;
use crate::error::{Error, Result};
use crate::mp4::tables::MP4_EPOCH_OFFSET;
use crate::read_at::{FileSource, ReadAt, Tolerant};
use crate::repair::ReferenceSource;

use super::settings::{self, SettingsKind, SettingsSource};
use super::{
    Applicability, Candidate, Context, Expectation, Loss, LossKind, Outcome, PipelineEvent,
    Strategy, StrategyId,
};

/// The new file's extension for a diagnosed input: `MOV` for sound and picture formats that
/// MP4 players do not expect in an MP4, else `MP4`.
pub fn output_extension(d: &Diagnosis) -> &'static str {
    match &d.contents {
        Some(f) if f.quicktime && (f.repairable || f.needs_clip()) => "MOV",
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

/// Most files looked at when a healthy one is searched for nearby.
const MOST_CLIPS: usize = 40;

/// A healthy file that describes the streams of a file whose own description is gone.
fn clip_for(d: &Diagnosis, reference: &ReferenceSource, out_dir: &Path) -> Option<PathBuf> {
    let src = FileSource::open(&d.path).ok()?;
    let fits = |p: &PathBuf| container::clip_fits(&src, d.container, p);
    let near = match reference {
        ReferenceSource::File(p) => return Some(p.clone()).filter(fits),
        ReferenceSource::Dir(dir) => settings::clips_like(dir, 3, &d.path, Some(d.container)),
        ReferenceSource::Auto => settings::nearby_clips_of(&d.path, out_dir, Some(d.container)),
        ReferenceSource::Builtin => Vec::new(),
    };
    near.into_iter().take(MOST_CLIPS).find(fits)
}

fn source(clip: &Path, reference: &ReferenceSource) -> SettingsSource {
    let (kind, what) = match reference {
        ReferenceSource::Auto => (SettingsKind::AutoClip, "a healthy clip found nearby"),
        _ => (SettingsKind::UserClip, "the healthy clip"),
    };
    SettingsSource {
        kind,
        detail: clip.display().to_string(),
        description: format!("{what} ({})", clip.display()),
    }
}

impl Strategy for Rewrap {
    fn id(&self) -> StrategyId {
        StrategyId::Rewrap
    }

    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability {
        let na = |why: String| Applicability::NotApplicable { why };
        let Some(f) = &d.contents else {
            return na("only for AVCHD, MPEG transport streams, MXF, MKV, WebM and AVI".into());
        };
        if f.needs_clip() {
            return match clip_for(d, &ctx.reference, &ctx.out_dir) {
                Some(_) => Applicability::Applicable {
                    why: "the packets are still there; a healthy file says how to decode them"
                        .into(),
                },
                None => Applicability::NeedsReference {
                    why: "the decoder settings were at the start of the file, which is lost; a \
                          healthy file from the same app or camera with the same settings is \
                          needed"
                        .into(),
                },
            };
        }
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
        // What the packets say of themselves can be a guess; a healthy file knows.
        let clip = (d.contents.as_ref())
            .filter(|f| f.lost_settings)
            .and_then(|_| clip_for(d, &ctx.reference, &ctx.out_dir));
        let healthy = match &clip {
            Some(p) => Some(
                FileSource::open(p)
                    .map_err(|e| Error::io(format!("cannot open {}", p.display()), e))?,
            ),
            None => None,
        };
        let made = container::rebuild(
            &src,
            d.container,
            out,
            &mut Job {
                time,
                check: ctx.decode,
                clip: healthy.as_ref().map(|h| h as &(dyn ReadAt + Sync)),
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
            settings: clip.map(|p| Box::new(source(&p, &ctx.reference))),
            timing: None,
            likely_rates: Vec::new(),
        }))
    }
}
