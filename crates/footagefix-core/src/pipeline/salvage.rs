//! `salvage`: damage inside the pictures and sounds of an MP4 or MOV whose index can be read.
//!
//! A flipped bit in a picture leaves no sign in the index, and most leave none in the structure of
//! the data. Three witnesses find such pictures ([`crate::diagnose::datacheck`] has already named the
//! ones whose structure is broken):
//!
//! 1. [`crate::codec::strict`] reads the coded data to its last bit, for the codecs whose decoders keep
//!    quiet about damage.
//! 2. [`locate`] decodes the recording with ffmpeg and notes which picture each complaint belongs to.
//! 3. After the new file is written, the decoder plays it again. What it still finds goes too.
//!
//! What is broken is left out together with the pictures that build on it, up to the next keyframe.
//! The picture holds still there and the sound plays on ([`crate::mp4::remux`]). Nothing is concealed
//! or guessed: every picture in the new file is one the camera recorded.
//!
//! The decoder settings in the index can be hit as well. When none of the first keyframes decodes,
//! [`settings`] looks for the one bit that makes them decode.

mod locate;
mod settings;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use crate::diagnose::{Diagnosis, MoovState};
use crate::error::{Error, Result};
use crate::mp4::atom::{Atom, parse_atoms, scan_top_level};
use crate::mp4::remux::{self, TrackTables};
use crate::read_at::{FileSource, ReadAt};

use super::report::{Loss, LossKind};
use super::strategies::rewrite_index;
use super::{Applicability, Candidate, Context, Outcome, PipelineEvent, Strategy, StrategyId};

/// How many times the new file is written, decoded, and its broken places left out.
const ROUNDS: usize = 5;

pub struct Salvage;

/// Whether one flipped bit in the decoder settings explains why the pictures do not decode.
pub(crate) fn wrong_settings(d: &Diagnosis, cancel: &std::sync::atomic::AtomicBool) -> bool {
    FileSource::open(&d.path).is_ok_and(|src| {
        d.whole_moov(&src).is_ok_and(|moov| {
            let tracks = tracks_of(&moov, src.size());
            settings::mend(&src, &moov, &tracks, &Broken::new(), cancel).is_some()
        })
    })
}

/// Broken samples of each track, by track id and 0-based number in the file's index.
type Broken = BTreeMap<u32, BTreeSet<u32>>;

impl Strategy for Salvage {
    fn id(&self) -> StrategyId {
        StrategyId::Salvage
    }

    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability {
        let na = |why: &str| Applicability::NotApplicable { why: why.into() };
        let Some(m) = &d.mp4 else {
            return na("only for MP4 and MOV files with an index");
        };
        if m.moov != MoovState::Present || d.moov.is_none() {
            return na("the file has no readable index that says where each picture is");
        }
        if !m.tracks.iter().any(|t| t.handler.0 == *b"vide") {
            return na("the index has no video track");
        }
        if d.is_healthy() {
            return na("nothing in the file is damaged");
        }
        if !ctx.decode || crate::ffmpeg::ffmpeg_path().is_none() {
            return na("finding the broken pictures needs ffmpeg and a test decode");
        }
        Applicability::Applicable {
            why: "a test decode shows which pictures and sounds are broken; they can be left out"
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
        let src = FileSource::open(&d.path)
            .map_err(|e| Error::io(format!("cannot open {}", d.path.display()), e))?;
        let facts = d.mp4.as_ref();
        let mut moov = d.whole_moov(&src).map_err(Error::Unsupported)?;
        let mut notes = Vec::new();
        let mut broken: Broken = facts
            .and_then(|m| m.data_check.as_ref())
            .map(|c| {
                (c.damaged.iter())
                    .map(|(t, v)| (*t, v.iter().copied().collect()))
                    .collect()
            })
            .unwrap_or_default();
        phase(events, "looking for broken pictures");
        let tracks: Vec<TrackTables> = tracks_of(&moov, src.size());
        let mended = settings::mend(&src, &moov, &tracks, &broken, &ctx.cancel);
        let new_settings = mended.is_some();
        let sure = mended.as_ref().is_none_or(|m| m.1);
        if let Some((m, _)) = mended {
            moov = m;
            // Said with the wrong settings.
            broken.clear();
            notes.push(
                "One bit of the decoder settings in the index was wrong and was corrected: with it, \
                 the first pictures decode without an error."
                    .to_string(),
            );
        }
        // Pictures of which nobody can say that they are whole.
        let video = tracks.iter().find(|t| t.handler.0 == *b"vide");
        let mut unread = video.map_or(0, TrackTables::len);
        for r in crate::codec::strict::read(&src, &moov, &tracks, &ctx.cancel) {
            if r.trusted() {
                if video.is_some_and(|t| t.track_id == r.track_id) {
                    unread = r.inside - r.known + r.likely;
                }
                broken.entry(r.track_id).or_default().extend(r.broken);
            }
        }
        if ctx.cancelled() {
            return Err(Error::Cancelled);
        }
        // ffmpeg can read the file itself when its own index is in order.
        let inside = |t: &TrackTables| {
            (t.offsets.iter().zip(&t.sizes))
                .all(|(at, n)| at.saturating_add(*n as u64) <= src.size())
        };
        let direct = !new_settings
            && tracks.iter().all(inside)
            && facts.is_some_and(|m| m.index_fixes == 0 && m.lost_fragments.is_empty());
        let mut written: Option<Candidate> = None;
        if direct {
            let found = self.look(&d.path, &moov, &tracks, &broken, ctx, events)?;
            add(&mut broken, found);
        }
        for round in 0..ROUNDS {
            if direct && broken.values().all(BTreeSet::is_empty) {
                return Err(Error::Unsupported(
                    "the test decode names no picture or sound that is broken".into(),
                ));
            }
            let _ = std::fs::remove_file(out);
            let list: Vec<(u32, Vec<u32>)> = broken
                .iter()
                .map(|(t, v)| (*t, v.iter().copied().collect()))
                .collect();
            let (candidate, plan) =
                rewrite_index(self.id(), d, ctx, &src, &moov, &list, out, events)?;
            written = Some(candidate);
            if round + 1 == ROUNDS {
                break;
            }
            // The new file's samples, by the bytes they are.
            let new = new_index(out)?;
            let back =
                plan.copy_start as i64 - (plan.ftyp.len() as i64 + plan.moov.len() as i64 + 16);
            let new_tracks = tracks_of(&new, 0);
            let found = self.look(out, &new, &new_tracks, &Broken::new(), ctx, events)?;
            let mut mapped = Broken::new();
            for (id, bad) in found {
                let (Some(from), Some(to)) = (track(&new_tracks, id), track(&tracks, id)) else {
                    continue;
                };
                let by_offset: HashMap<(u64, u32), u32> = (0..to.len())
                    .map(|i| ((to.offsets[i], to.sizes[i]), i as u32))
                    .collect();
                mapped
                    .entry(id)
                    .or_default()
                    .extend(bad.iter().filter_map(|&s| {
                        let at = from.offsets[s as usize] as i64 + back;
                        by_offset.get(&(at as u64, from.sizes[s as usize]))
                    }));
            }
            if !add(&mut broken, mapped) {
                break;
            }
        }
        let mut c = written.ok_or(Error::Unsupported("nothing was written".into()))?;
        if !new_settings || !broken.values().all(BTreeSet::is_empty) {
            notes.push(
                "A test decode found the broken pictures and sounds. They are still in the \
                 original file, where some players show them with errors."
                    .into(),
            );
        }
        c.notes.append(&mut notes);
        if !sure {
            c.losses.push(
                Loss::new(
                    None,
                    "The decoder settings in the index were damaged, and several corrections fit. The \
                     picture may differ from the recording.",
                )
                .kind(LossKind::Damaged),
            );
        }
        // Decoders do not report every broken picture.
        let quiet = video.is_some_and(|t| {
            unread
                > broken
                    .get(&t.track_id)
                    .map_or(0, |b: &BTreeSet<u32>| b.len())
        });
        if quiet {
            c.losses.push(
                Loss::new(
                    None,
                    "Other pictures may be broken too: a decoder of this format does not notice every \
                     damaged picture.",
                )
                .kind(LossKind::Damaged),
            );
        }
        Ok(Outcome::Candidate(c))
    }
}

impl Salvage {
    /// Decodes every track of the file at `path` that a decoder can judge.
    fn look(
        &self,
        path: &Path,
        moov: &Atom,
        tracks: &[TrackTables],
        known: &Broken,
        ctx: &Context,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Broken> {
        let none = BTreeSet::new();
        phase(events, "playing the recording to find what is broken");
        let mut out = Broken::new();
        let mut video_done = false;
        for t in tracks {
            let video = t.handler.0 == *b"vide";
            if video && video_done || !video && !locate::judges(t) {
                continue;
            }
            video_done |= video;
            let bad = if video {
                let sync = remux::sync_samples(&moov.children()[t.moov_index]);
                let known = known.get(&t.track_id).unwrap_or(&none);
                locate::broken(path, t, sync, known, &ctx.cancel, &mut |done, total| {
                    events(&PipelineEvent::Progress {
                        strategy: self.id(),
                        stage: "checking".into(),
                        done,
                        total,
                    });
                })
            } else {
                locate::broken_sound(path, t, &ctx.cancel)
            };
            if ctx.cancelled() {
                return Err(Error::Cancelled);
            }
            out.entry(t.track_id).or_default().extend(bad);
        }
        Ok(out)
    }
}

fn phase(events: &mut dyn FnMut(&PipelineEvent), message: &str) {
    events(&PipelineEvent::Phase {
        strategy: StrategyId::Salvage,
        message: message.into(),
    });
}

/// Adds what is new. False when nothing was.
fn add(to: &mut Broken, from: Broken) -> bool {
    let mut new = false;
    for (id, v) in from {
        let list = to.entry(id).or_default();
        for s in v {
            new |= list.insert(s);
        }
    }
    new
}

fn track(tracks: &[TrackTables], id: u32) -> Option<&TrackTables> {
    tracks.iter().find(|t| t.track_id == id)
}

fn tracks_of(moov: &Atom, size: u64) -> Vec<TrackTables> {
    remux::read_tracks(moov, size)
        .into_iter()
        .flatten()
        .collect()
}

/// The index of a file this module wrote.
fn new_index(path: &Path) -> Result<Atom> {
    let bad = || Error::Unsupported("the new index cannot be read back".into());
    let io = |e| Error::io(format!("cannot read {}", path.display()), e);
    let src = FileSource::open(path).map_err(io)?;
    let boxes = scan_top_level(&src).map_err(io)?;
    let b = boxes
        .iter()
        .find(|b| b.kind.0 == *b"moov")
        .ok_or_else(bad)?;
    let bytes = src.read_vec(b.offset, b.size as usize).map_err(io)?;
    parse_atoms(&bytes)
        .ok()
        .and_then(|a| a.into_iter().next())
        .ok_or_else(bad)
}
