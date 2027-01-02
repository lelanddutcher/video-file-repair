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
//!
//! The recording is decoded once from start to end. After that only the parts are played again in which the new
//! file goes on behind something that was left out.

mod locate;
mod settings;

pub(crate) use settings::Search;

use std::collections::{BTreeMap, BTreeSet};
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

/// An answer that depends on how busy the computer is would be worse than none.
const TOO_SLOW: &str = "the decoder took too long on this computer. Try again when it is less busy";

pub struct Salvage;

/// Whether a flipped bit in the decoder settings explains why the pictures do not decode.
pub(crate) fn wrong_settings(d: &Diagnosis, cancel: &std::sync::atomic::AtomicBool) -> Search {
    let Ok(src) = FileSource::open(&d.path) else {
        return Search::Nothing;
    };
    let Ok(moov) = d.whole_moov(&src) else {
        return Search::Nothing;
    };
    let tracks = tracks_of(&moov, src.size());
    settings::find(&src, &moov, &tracks, &Broken::new(), cancel)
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
        // The diagnosis may have looked already.
        let wrong = (d.decode.whole_file.as_ref())
            .and_then(|w| w.settings)
            .unwrap_or_else(|| settings::find(&src, &moov, &tracks, &broken, &ctx.cancel));
        let wrong = match wrong {
            Search::Found(w) => Some(w),
            Search::Nothing => None,
            Search::TooSlow => return Err(Error::Unsupported(TOO_SLOW.into())),
        };
        let mended = wrong.and_then(|w| w.mend(&moov));
        let new_settings = mended.is_some();
        let sure = wrong.is_none_or(|w| w.sure);
        if let Some(m) = mended {
            moov = m;
            // Said with the wrong settings.
            broken.clear();
            notes.push(
                "One bit of the decoder settings in the index was wrong and was corrected: with it, \
                 the first pictures decode without an error."
                    .to_string(),
            );
        }
        // Per track, the pictures of which nobody can say that they are whole. Without a reader that knows the
        // recording, that is all of them.
        let mut unproven: BTreeMap<u32, Option<BTreeSet<u32>>> = (tracks.iter())
            .filter(|t| t.handler.0 == *b"vide")
            .map(|t| (t.track_id, None))
            .collect();
        let read =
            crate::codec::strict::read(&src, &moov, &tracks, &ctx.cancel, &mut |done, total| {
                events(&PipelineEvent::Progress {
                    strategy: self.id(),
                    stage: "checking".into(),
                    done,
                    total,
                });
            });
        for r in read.into_iter().filter(|r| r.trusted()) {
            if let Some(u) = unproven.get_mut(&r.track_id) {
                *u = Some(r.unproven);
            }
            broken.entry(r.track_id).or_default().extend(r.broken);
        }
        if ctx.cancelled() {
            return Err(Error::Cancelled);
        }
        // ffmpeg can read the file itself when its own index is in order.
        let inside = |t: &TrackTables| {
            (t.offsets.iter().zip(&t.sizes))
                .all(|(at, n)| at.saturating_add(*n as u64) <= src.size())
        };
        // The times in the fragments of a file can start anywhere; those of the index here start at 0.
        let direct = !new_settings
            && tracks.iter().all(inside)
            && facts.is_some_and(|m| {
                !m.fragmented && m.index_fixes == 0 && m.lost_fragments.is_empty()
            });
        let mut written: Option<(Candidate, Masks)> = None;
        if direct {
            let found = self.look(&d.path, &moov, &tracks, &broken, None, ctx, events)?;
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
            let (candidate, mut plan) =
                rewrite_index(self.id(), d, ctx, &src, &moov, &list, out, events).map_err(|e| {
                    // The pictures can be whole: nobody can tell without the right settings.
                    if e.to_string().contains(remux::ALL_DAMAGED) {
                        Error::Unsupported(
                        "no picture of this recording decodes: the decoder settings in its index, \
                             or the pictures, are damaged"
                            .into(),
                    )
                    } else {
                        e
                    }
                })?;
            let masks: Masks = std::mem::take(&mut plan.masks).into_iter().collect();
            let before = written.replace((candidate, masks)).map(|w| w.1);
            if round + 1 == ROUNDS {
                break;
            }
            let Some((_, masks)) = &written else { break };
            // What was played already, in the file or in the round before, needs no second look: only the
            // places where something was left out since.
            let cuts = (direct || round > 0).then(|| {
                (masks.iter())
                    .map(|(id, m)| (*id, cuts(m, before.as_ref().and_then(|b| b.get(id)))))
                    .collect::<BTreeMap<_, _>>()
            });
            let new = new_index(out)?;
            let new_tracks = tracks_of(&new, 0);
            let found = self.look(
                out,
                &new,
                &new_tracks,
                &Broken::new(),
                cuts.as_ref(),
                ctx,
                events,
            )?;
            // The new file's samples, by their number in the old one.
            let mut mapped = Broken::new();
            for (id, bad) in found {
                let Some(m) = masks.get(&id) else { continue };
                let old: Vec<u32> = (0..m.len() as u32).filter(|&i| m[i as usize]).collect();
                (mapped.entry(id).or_default())
                    .extend(bad.iter().filter_map(|&s| old.get(s as usize)));
            }
            if !add(&mut broken, mapped) {
                break;
            }
        }
        let (mut c, masks) = written.ok_or(Error::Unsupported("nothing was written".into()))?;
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
        let quiet = (unproven.iter()).any(|(id, doubt)| {
            masks.get(id).is_some_and(|m| {
                let kept = |i: &u32| m.get(*i as usize) == Some(&true);
                (doubt.as_ref()).map_or(m.contains(&true), |d| d.iter().any(kept))
            })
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
    /// Decodes every track of the file at `path` that a decoder can judge. `only`: the samples that matter.
    #[allow(clippy::too_many_arguments)]
    fn look(
        &self,
        path: &Path,
        moov: &Atom,
        tracks: &[TrackTables],
        known: &Broken,
        only: Option<&BTreeMap<u32, BTreeSet<u32>>>,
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
            let only = only.map(|o| o.get(&t.track_id).unwrap_or(&none));
            // No sound packet builds on another one.
            if only.is_some_and(|o| !video || o.is_empty()) {
                continue;
            }
            let bad = if video {
                let sync = remux::sync_samples(&moov.children()[t.moov_index]);
                let known = known.get(&t.track_id).unwrap_or(&none);
                locate::broken(
                    path,
                    t,
                    sync,
                    known,
                    only,
                    &ctx.cancel,
                    &mut |done, total| {
                        events(&PipelineEvent::Progress {
                            strategy: self.id(),
                            stage: "checking".into(),
                            done,
                            total,
                        });
                    },
                )
            } else {
                locate::broken_sound(path, t, &ctx.cancel)
            };
            let bad = bad.map_err(|_| Error::Unsupported(TOO_SLOW.into()))?;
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

/// Per track: which samples are in the new file.
type Masks = BTreeMap<u32, Vec<bool>>;

/// The samples of the new file (`now`) in front of which, or behind which, one is missing that was there
/// `before` (or in the old file).
fn cuts(now: &[bool], before: Option<&Vec<bool>>) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    let (mut kept, mut gone) = (0u32, false);
    for (i, &k) in now.iter().enumerate() {
        if k {
            if gone {
                out.insert(kept);
            }
            (kept, gone) = (kept + 1, false);
        } else if before.is_none_or(|b| b.get(i) == Some(&true)) {
            gone = true;
            out.extend(kept.checked_sub(1));
        }
    }
    if before.is_some_and(|b| b.len() > now.len()) {
        out.extend(kept.checked_sub(1));
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_edges_of_new_gaps_are_played_again() {
        let mask = |s: &str| s.bytes().map(|c| c == b'x').collect::<Vec<_>>();
        let of = |now: &str, before: Option<&str>| -> Vec<u32> {
            cuts(&mask(now), before.map(mask).as_ref())
                .into_iter()
                .collect()
        };
        assert_eq!(of("xxxxxx", None), Vec::<u32>::new());
        assert_eq!(of("xx..xx", None), [1, 2]);
        assert_eq!(of("..xxxx", None), [0]);
        assert_eq!(of("xxxx..", None), [3]);
        // The first gap was there before.
        assert_eq!(of("x.xxx.x", Some("x.xxxxx")), [3, 4]);
        // A gap that grew.
        assert_eq!(of("x..xxx", Some("x.xxxx")), [0, 1]);
        assert_eq!(of("x.xxxx", Some("x.xxxx")), Vec::<u32>::new());
    }
}
