//! The honest loss report: what was recovered, what was lost and why, which strategy won.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::diagnose::{Diagnosis, VerdictKind};
use crate::error::Error;
use crate::repair::RepairReport;

use super::score::{Score, clock};
use super::{Candidate, ExpandedItem, StrategyId};

/// What kind of loss a [`Loss`] is. The app labels and draws each kind differently.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LossKind {
    /// The recording ends early: the time at the end was never saved in this file (the camera
    /// or the copy stopped). Everything the file holds can still be recovered.
    Cutoff,
    /// Recorded data inside the file is damaged or unreadable and was left out.
    Damaged,
    /// A whole track (a sound track, a second angle) was left out.
    Track,
    /// Nothing says how long the frames last: the picture may play at the wrong speed or drift
    /// from the sound.
    Timing,
    /// Several picture settings fit and give other tones: brightness and colours may be a little off.
    Tones,
    /// Anything else: data no track claimed, a shortfall no other loss explains.
    #[default]
    Other,
}

/// Something that is not in the output, and why.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Loss {
    /// What kind of loss this is.
    pub kind: LossKind,
    /// Seconds of video, when the loss has a length.
    pub seconds: Option<f64>,
    /// One plain sentence: what is missing and why.
    pub message: String,
    /// The lost time is still inside the output's duration (the picture holds still over a
    /// gap), so it does not add to the length the recording should have.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// Where the lost time lies in the recording, `[from, to]` in seconds, when known. The app
    /// draws it on a timeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<[f64; 2]>,
    /// Only the sound is missing over [`Loss::span`]; the picture is there.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub audio_only: bool,
}

impl Loss {
    pub fn new(seconds: Option<f64>, message: impl Into<String>) -> Self {
        Loss {
            kind: LossKind::Other,
            seconds,
            message: message.into(),
            held: false,
            span: None,
            audio_only: false,
        }
    }

    /// The same loss, of kind `kind`.
    pub fn kind(mut self, kind: LossKind) -> Self {
        self.kind = kind;
        self
    }

    /// The same loss, for the sound only.
    pub fn audio_only(mut self) -> Self {
        self.audio_only = true;
        self
    }

    /// The same loss, placed at `from..to` seconds in the recording.
    pub fn with_span(mut self, from: f64, to: f64) -> Self {
        self.span = Some([from, to]);
        self
    }

    /// A loss whose time stays in the output as a held picture.
    pub fn held(seconds: f64, message: impl Into<String>) -> Self {
        Loss {
            held: true,
            kind: LossKind::Damaged,
            ..Loss::new(Some(seconds), message)
        }
    }
}

/// This many damage messages for each picture mean that the picture is broken all over, not in a
/// few places.
const MANY_BROKEN: f64 = 0.2;
/// The report's sentence for it.
pub const MANY_BROKEN_MESSAGE: &str = "Many pictures in the repaired file are broken. Either the \
     picture settings do not fit this recording, and a healthy clip from the same camera helps, or \
     its data is damaged.";

/// Whether the pictures are broken all over.
pub(super) fn many_broken(s: &Score) -> bool {
    let damage = s.decode.as_ref().map_or(0, |d| d.damage);
    damage as f64 >= (s.video_frames as f64 * MANY_BROKEN).max(3.0)
}

/// What happened to one strategy.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AttemptState {
    Skipped {
        reason: String,
    },
    Failed {
        reason: String,
        detail: String,
        /// Clips turned away only by checks that can be wrong ([`Error::use_anyway_clips`]):
        /// the person may repair with one anyway.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        use_anyway: Vec<PathBuf>,
    },
    Scored {
        score: Box<Score>,
    },
    /// The strategy found inputs inside this one (recordings on a card image).
    Expanded {
        inputs: usize,
    },
}

/// One strategy's attempt.
#[derive(Clone, Debug, Serialize)]
pub struct Attempt {
    pub strategy: StrategyId,
    #[serde(flatten)]
    pub state: AttemptState,
    pub winner: bool,
    /// Where its file is now: the output, a kept alternative, or nowhere (deleted).
    pub kept: Option<PathBuf>,
}

impl Attempt {
    pub fn new(strategy: StrategyId, state: AttemptState) -> Self {
        Attempt {
            strategy,
            state,
            winner: false,
            kept: None,
        }
    }
}

/// The overall result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixResult {
    Repaired,
    NothingToRepair,
    /// No strategy applies, or every strategy failed.
    Failed,
    /// A folder or card image: see `children`.
    Collection,
}

/// What the output holds.
#[derive(Clone, Debug, Serialize)]
pub struct Recovered {
    pub seconds: f64,
    pub video_frames: u64,
    pub tracks: usize,
}

/// The report of one [`super::fix`] run.
#[derive(Clone, Debug, Serialize)]
pub struct FixReport {
    pub input: PathBuf,
    pub result: FixResult,
    pub diagnosis: Option<Box<Diagnosis>>,
    pub output: Option<PathBuf>,
    pub winner: Option<StrategyId>,
    /// Where the winner's codec settings came from.
    pub settings_source: Option<super::settings::SettingsSource>,
    /// Where the winner's frame lengths came from ([`super::generic::FrameTiming`]).
    pub frame_timing: Option<super::generic::FrameTiming>,
    /// Frame rates that something in the recording or a healthy clip speaks for, most likely
    /// first, when the timing is an estimate. The app asks the person with them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub likely_rates: Vec<super::rate::LikelyRate>,
    pub attempts: Vec<Attempt>,
    pub recovered: Option<Recovered>,
    pub lost: Vec<Loss>,
    /// Input bytes the winner did not place in any track (scanner resyncs, junk, unreadable
    /// sectors). Zero for strategies that read an index.
    pub dropped_bytes: u64,
    /// Plain sentences; the first answers "did it work?".
    pub summary: Vec<String>,
    /// Why the winner won.
    pub explain: Vec<String>,
    /// The Canon engine's own report, when it made the winner.
    pub repair: Option<Box<RepairReport>>,
    pub notes: Vec<String>,
    /// A folder's files, or a card image's recordings.
    pub children: Vec<FixReport>,
    /// Set while a card image's recordings wait to be repaired.
    #[serde(skip)]
    pub expanded: Option<Vec<ExpandedItem>>,
    /// Technical error text, when the input could not be processed.
    pub error: Option<String>,
    /// The losing candidates that were kept ([`super::FixOptions::keep_dir`]), each reported as
    /// if it had won; `output` is its file.
    #[serde(skip)]
    pub alternatives: Vec<FixReport>,
}

impl FixReport {
    /// Every clip an attempt turned away only by checks that can be wrong, first seen first,
    /// without repeats ("Use this clip anyway").
    pub fn use_anyway_clips(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for a in &self.attempts {
            if let AttemptState::Failed { use_anyway, .. } = &a.state {
                for p in use_anyway {
                    if !out.contains(p) {
                        out.push(p.clone());
                    }
                }
            }
        }
        out
    }

    fn base(input: &Path, result: FixResult) -> Self {
        FixReport {
            input: input.to_path_buf(),
            result,
            diagnosis: None,
            output: None,
            winner: None,
            settings_source: None,
            frame_timing: None,
            likely_rates: Vec::new(),
            attempts: Vec::new(),
            recovered: None,
            lost: Vec::new(),
            dropped_bytes: 0,
            summary: Vec::new(),
            explain: Vec::new(),
            repair: None,
            notes: Vec::new(),
            children: Vec::new(),
            expanded: None,
            error: None,
            alternatives: Vec::new(),
        }
    }

    /// The input is healthy.
    pub fn nothing_to_repair(d: Diagnosis) -> Self {
        let mut r = Self::base(&d.path, FixResult::NothingToRepair);
        r.summary.push(d.verdict.message.clone());
        if d.verdict.kind == VerdictKind::HealthyButHard {
            if let Some(n) = &d.decode.hardware_note {
                r.summary.push(n.clone());
            }
        }
        if let Some(n) = d.decode.whole_file.as_ref().and_then(|w| w.sentence()) {
            r.summary.push(n);
        }
        r.diagnosis = Some(Box::new(d));
        r
    }

    /// No strategy applies.
    pub fn no_strategy(d: Diagnosis) -> Self {
        let mut r = Self::base(&d.path, FixResult::Failed);
        r.summary.push(d.verdict.message.clone());
        let needs_ref = d
            .strategies
            .iter()
            .any(|p| matches!(p.applicability, super::Applicability::NeedsReference { .. }));
        if needs_ref {
            r.summary.push(
                "Nothing was written. Give FootageFix a healthy clip recorded on the same camera with \
                 the same settings (--reference), and try again."
                    .into(),
            );
        } else if matches!(
            d.verdict.kind,
            VerdictKind::Empty | VerdictKind::NotAVideo | VerdictKind::CardImage
        ) {
            r.summary.push("Nothing was written.".into());
        } else {
            r.summary
                .push("Nothing was written: no repair method applies to this file yet.".into());
        }
        for a in &d.advice {
            r.summary.push(a.message.clone());
        }
        r.diagnosis = Some(Box::new(d));
        r
    }

    /// The input could not be processed at all.
    pub fn error(input: &Path, e: &Error) -> Self {
        let mut r = Self::base(input, FixResult::Failed);
        let m = e.user_message_for(super::file_kind(input).as_deref());
        r.summary.push(format!("{}. {}", m.title, m.message));
        r.error = Some(e.to_string());
        r
    }

    /// A folder: one report per file.
    pub fn folder(dir: &Path, children: Vec<FixReport>) -> Self {
        let mut r = Self::base(dir, FixResult::Collection);
        r.children = children;
        r.summary.push(collection_summary(&r.children, "file"));
        r
    }

    /// A card image whose recordings are repaired next.
    pub fn expanding(d: Diagnosis, attempts: Vec<Attempt>, items: Vec<ExpandedItem>) -> Self {
        let mut r = Self::base(&d.path, FixResult::Collection);
        r.diagnosis = Some(Box::new(d));
        r.attempts = attempts;
        r.winner = Some(StrategyId::CardCarve);
        r.expanded = Some(items);
        r
    }

    /// Adds how a recording was found on a card. What may be missing counts as a loss: the label must
    /// not promise a whole recording.
    pub fn found_on_card(&mut self, item: &ExpandedItem) {
        // "Nothing that was recorded is missing" is only known of the copy.
        if !item.doubts.is_empty() {
            for s in &mut self.summary {
                *s = s.replace(
                    " Nothing that was recorded is missing.",
                    " That is all of what was found.",
                );
            }
            // "Looks healthy, needs no repair" is only known of the index and of a few pictures.
            if self.result == FixResult::NothingToRepair && !self.summary.is_empty() {
                self.summary[0] =
                    "The index of this recording is complete, so there was nothing to \
                                   repair. But a part of its data is missing or not certain."
                        .into();
            }
        }
        self.summary.extend(item.found.iter().cloned());
        self.lost
            .extend(item.doubts.iter().map(|d| Loss::new(None, d.clone())));
    }

    /// Summary after a card image's recordings were repaired.
    pub fn finish_expanded(&mut self) {
        let n = self.children.len();
        self.summary.insert(
            0,
            if n == 0 {
                "No lost recordings were found on the card.".into()
            } else {
                format!(
                    "Found {n} recording(s) on the card. {}",
                    collection_summary(&self.children, "recording")
                )
            },
        );
    }

    /// The report after the strategies ran.
    pub fn from_run(
        d: Diagnosis,
        attempts: Vec<Attempt>,
        winner: Option<&(Candidate, Score)>,
        output: Option<PathBuf>,
    ) -> Self {
        let mut r = Self::base(&d.path, FixResult::Failed);
        r.attempts = attempts;
        let Some((c, s)) = winner else {
            r.summary.push(
                "FootageFix could not repair this file. Every method it tried failed; nothing was \
                 written."
                    .into(),
            );
            for a in &r.attempts {
                match &a.state {
                    AttemptState::Failed { reason, .. } => {
                        r.summary.push(format!("{}: {reason}", a.strategy))
                    }
                    AttemptState::Scored { score } if !score.passed_gates => r.summary.push(
                        format!("{}: {}", a.strategy, score.gate_failures.join("; ")),
                    ),
                    _ => {}
                }
            }
            for a in &d.advice {
                r.summary.push(a.message.clone());
            }
            r.diagnosis = Some(Box::new(d));
            return r;
        };
        r.result = FixResult::Repaired;
        r.output = output;
        r.winner = Some(c.strategy);
        r.dropped_bytes = c.dropped_bytes;
        r.settings_source = c.settings.as_deref().cloned();
        r.frame_timing = c.timing.as_deref().cloned();
        r.likely_rates = c.likely_rates.clone();
        r.repair = c.detail.clone();
        r.explain = s.explain.clone();
        r.recovered = Some(Recovered {
            seconds: s.video_seconds,
            video_frames: s.video_frames,
            tracks: s.tracks,
        });
        r.lost = c.losses.clone();
        r.notes = c.notes.clone();
        // Anything the estimate expected that no listed loss explains. Without an index of its
        // own, the strategy is compared with the scorer's estimate (file size and data rate,
        // share of the media data placed, the reference clip's data rate).
        if let (None, Some(exp)) = (c.expected.seconds, s.expected_seconds) {
            let listed: f64 = r.lost.iter().filter_map(|l| l.seconds).sum();
            let gap = exp - s.video_seconds - listed;
            if gap > (exp * 0.02).max(1.0) {
                r.lost.push(Loss::new(
                    Some(gap),
                    format!(
                        "About {} less than the file's size suggests (estimate from {}). That \
                         part may be damaged or in a form FootageFix did not recognize.",
                        clock(gap),
                        s.expected_basis.as_deref().unwrap_or("the file's size")
                    ),
                ));
            }
        }
        if many_broken(s) {
            r.lost
                .push(Loss::new(None, MANY_BROKEN_MESSAGE).kind(LossKind::Damaged));
        }
        let lost_s: f64 = r
            .lost
            .iter()
            .filter(|l| !l.held)
            .filter_map(|l| l.seconds)
            .sum();
        let total = s.video_seconds + lost_s;
        let held = r.lost.iter().any(|l| l.held);
        r.summary.push(if held && lost_s <= 0.0 {
            format!(
                "Recovered {} ({} frames); some damaged frames were left out.",
                clock(s.video_seconds),
                s.video_frames
            )
        } else if lost_s > 0.0 {
            format!(
                "Recovered {} of about {} ({} frames).",
                clock(s.video_seconds),
                clock(total),
                s.video_frames
            )
        } else if !r.lost.is_empty() && r.lost.iter().all(|l| l.kind == LossKind::Timing) {
            format!(
                "Recovered {} ({} frames); how long each frame lasts is not known.",
                clock(s.video_seconds),
                s.video_frames
            )
        } else if !r.lost.is_empty()
            && (r.lost.iter()).all(|l| matches!(l.kind, LossKind::Tones | LossKind::Timing))
        {
            format!(
                "Recovered {} ({} frames); the tones of the picture may be a little off.",
                clock(s.video_seconds),
                s.video_frames
            )
        } else if !r.lost.is_empty() {
            format!(
                "Recovered {} ({} frames); some data was left out.",
                clock(s.video_seconds),
                s.video_frames
            )
        } else {
            format!(
                "Recovered {} ({} frames). Nothing that was recorded is missing.",
                clock(s.video_seconds),
                s.video_frames
            )
        });
        r.summary.extend(r.lost.iter().map(|l| l.message.clone()));
        if let Some(t) = r.frame_timing.as_ref().and_then(|t| t.sentence()) {
            r.summary.push(t);
        }
        r.summary.push(format!(
            "Method: {} ({}).",
            c.strategy.describe(),
            c.strategy
        ));
        let others: Vec<String> = r
            .attempts
            .iter()
            .filter(|a| !a.winner)
            .filter_map(|a| match &a.state {
                AttemptState::Scored { score } => Some(format!(
                    "{} scored {}{}",
                    a.strategy,
                    score.total,
                    a.kept
                        .as_ref()
                        .map_or(" (deleted)".to_string(), |p| format!(
                            " (kept as {})",
                            p.display()
                        ))
                )),
                AttemptState::Failed { reason, .. } => {
                    Some(format!("{} failed: {reason}", a.strategy))
                }
                _ => None,
            })
            .collect();
        if !others.is_empty() {
            r.summary
                .push(format!("Other methods: {}.", others.join("; ")));
        }
        r.diagnosis = Some(Box::new(d));
        r
    }
}

fn collection_summary(children: &[FixReport], noun: &str) -> String {
    let count = |k: FixResult| children.iter().filter(|c| c.result == k).count();
    let damaged = (children.iter())
        .filter(|c| c.result == FixResult::NothingToRepair && !c.lost.is_empty())
        .count();
    let in_part = match damaged {
        0 => String::new(),
        n => format!(" {n} with a complete index but missing or uncertain data,"),
    };
    format!(
        "{} {noun}(s): {} repaired, {} healthy,{in_part} {} not repaired.",
        children.len(),
        count(FixResult::Repaired),
        count(FixResult::NothingToRepair) - damaged,
        count(FixResult::Failed)
    )
}
