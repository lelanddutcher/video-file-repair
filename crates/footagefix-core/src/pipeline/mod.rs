//! The repair pipeline: diagnose → try strategies → score → keep the best.
//!
//! [`fix`] is the general entry point. It accepts a file, a folder or a card image, and never
//! opens its input for writing. Design: `docs/design/pipeline.md`.
//!
//! 1. [`crate::diagnose`] says what the file is and what is wrong.
//! 2. Each [`Strategy`] says whether it applies. The applicable ones run in order, least
//!    invasive first. Each writes a new candidate file into a hidden work folder.
//! 3. [`score`] measures every candidate with the same rules. A complete candidate stops the
//!    search: later strategies are more invasive and cannot do better.
//! 4. The best candidate becomes the output; the others are deleted (or kept on request).
//!    [`report::FixReport`] says what was recovered, what was lost and why.

pub mod aacframes;
pub mod audiofit;
pub mod generic;
mod holes;
mod pcm_order;
mod pcm_rows;
pub mod picture;
pub mod rate;
pub mod report;
pub mod rewrap;
pub mod salvage;
pub mod score;
pub mod settings;
pub mod strategies;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::diagnose::{self, Diagnosis};
use crate::error::{Error, Result};
use crate::ffmpeg;
use crate::repair::{RecordingHint, ReferenceSource, RepairOptions, RepairReport};

pub use generic::UnindexedScanner;
pub use report::{Attempt, AttemptState, FixReport, FixResult, Loss, LossKind, Recovered};
pub use score::{DecodeMode, Measurements, Score, ScoreOptions};

/// The strategies, in the order they run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyId {
    Remux,
    CanonRepi,
    BuiltinProfile,
    GenericScan,
    BuiltinScan,
    CardCarve,
    Salvage,
    Rewrap,
}

impl StrategyId {
    /// Machine name, used in file names and JSON.
    pub fn name(self) -> &'static str {
        match self {
            StrategyId::Remux => "remux",
            StrategyId::CanonRepi => "canon_repi",
            StrategyId::BuiltinProfile => "builtin_profile",
            StrategyId::GenericScan => "generic_scan",
            StrategyId::BuiltinScan => "builtin_scan",
            StrategyId::CardCarve => "card_carve",
            StrategyId::Salvage => "salvage",
            StrategyId::Rewrap => "rewrap",
        }
    }

    /// What the strategy does, in plain words.
    pub fn describe(self) -> &'static str {
        match self {
            StrategyId::Remux => "rewrite the file's own index without the missing parts",
            StrategyId::CanonRepi => "rebuild the index from Canon's recovery index",
            StrategyId::BuiltinProfile => {
                "rebuild from Canon's recovery index with FootageFix's built-in camera settings"
            }
            StrategyId::GenericScan => {
                "find every frame in the data and rebuild the index with a healthy clip's settings"
            }
            StrategyId::BuiltinScan => {
                "find every frame in the data and rebuild the index without the healthy clip"
            }
            StrategyId::CardCarve => "search the card image for recordings",
            StrategyId::Salvage => {
                "decode the recording and leave out the pictures and sounds that are broken"
            }
            StrategyId::Rewrap => {
                "read the picture and sound packets that are left and write them into a new file"
            }
        }
    }
}

impl std::fmt::Display for StrategyId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether a strategy can work on a diagnosed file.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Applicability {
    Applicable {
        why: String,
    },
    /// Would apply with a healthy clip from the same camera and settings.
    NeedsReference {
        why: String,
    },
    NotApplicable {
        why: String,
    },
}

impl Applicability {
    pub fn is_applicable(&self) -> bool {
        matches!(self, Applicability::Applicable { .. })
    }

    pub fn why(&self) -> &str {
        match self {
            Applicability::Applicable { why }
            | Applicability::NeedsReference { why }
            | Applicability::NotApplicable { why } => why,
        }
    }
}

/// One strategy and whether it applies (for the diagnosis).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Planned {
    pub strategy: StrategyId,
    pub applicability: Applicability,
}

/// What a strategy promised to recover, for scoring.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Expectation {
    /// Video frames listed in an index the strategy read (Canon `repi`, the file's `moov`).
    pub frames: Option<u64>,
    /// Seconds of video in that index.
    pub seconds: Option<f64>,
    /// Where the numbers come from, in plain words.
    pub basis: String,
    /// A strategy without an index: bytes of media data it searched (zero bytes left out).
    pub media_bytes: Option<u64>,
    /// Of `media_bytes`, the bytes it placed in a track.
    pub covered_bytes: Option<u64>,
    /// Seconds that `media_bytes` hold at the reference clip's data rate.
    pub bitrate_seconds: Option<f64>,
    /// Sound against picture length before the sound was fitted to the picture. After
    /// fitting they agree by construction, so only these show a wrong frame rate.
    pub raw_lengths: Option<crate::repair::RawLengths>,
    /// The strategy knows that the file holds more than it recovered: another one may get it.
    pub short: bool,
    /// Whether the picture settings of the clip a person chose decode the first pictures without
    /// an error. `None`: not a chosen clip, or nothing could tell.
    pub clip_decodes: Option<bool>,
}

impl Expectation {
    /// Share of the media data placed in a track (0..=1), when the strategy measured it.
    pub fn coverage(&self) -> Option<f64> {
        match (self.media_bytes, self.covered_bytes) {
            (Some(m), Some(c)) if m > 0 => Some((c as f64 / m as f64).clamp(0.0, 1.0)),
            _ => None,
        }
    }
}

/// A file a strategy wrote.
#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    pub strategy: StrategyId,
    pub path: PathBuf,
    pub expected: Expectation,
    /// What this strategy knows is missing, in plain words.
    pub losses: Vec<Loss>,
    /// Input bytes not placed in any track.
    pub dropped_bytes: u64,
    /// The Canon engine's report, when it made the file.
    pub detail: Option<Box<RepairReport>>,
    pub notes: Vec<String>,
    /// Where the codec settings came from (the file's own index, a clip, a profile, ...).
    pub settings: Option<Box<settings::SettingsSource>>,
    /// Where each frame's length came from; `None` when the strategy does not say (Canon
    /// recordings, whose frames all last the same).
    pub timing: Option<Box<generic::FrameTiming>>,
    /// Frame rates that something speaks for, when the timing is an estimate.
    pub likely_rates: Vec<rate::LikelyRate>,
}

/// One input a strategy found inside another (a recording on a card image).
#[derive(Clone, Debug)]
pub struct ExpandedItem {
    pub path: PathBuf,
    pub hint: Option<RecordingHint>,
    pub reference: ReferenceSource,
}

/// What a strategy produced.
#[derive(Debug)]
// One value per strategy run, so its size does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Outcome {
    Candidate(Candidate),
    /// New inputs to repair one by one (a card image's recordings).
    Expanded {
        items: Vec<ExpandedItem>,
        notes: Vec<String>,
    },
}

/// Everything a strategy may use besides the diagnosis.
#[derive(Clone)]
pub struct Context {
    /// Where decoder settings come from (Canon strategies, reference graft).
    pub reference: ReferenceSource,
    /// Rotation, read-error policy, metadata policy, recording hint.
    pub repair: RepairOptions,
    /// The hidden folder candidates are written into.
    pub work_dir: PathBuf,
    /// The folder the final outputs go to (card images write recovered recordings here).
    pub out_dir: PathBuf,
    pub scanner: Option<Arc<dyn UnindexedScanner>>,
    pub cancel: Arc<AtomicBool>,
    /// The Canon index, walked once and shared by the Canon strategies.
    pub canon_index: std::sync::OnceLock<Arc<crate::repi::DatIndex>>,
    /// ffmpeg may be used (off with `--no-decode`).
    pub decode: bool,
    /// [`FixOptions::frame_rate`].
    pub frame_rate: Option<generic::FrameRate>,
}

impl Context {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// A way to repair a file. Every strategy writes a new file and never touches its input.
pub trait Strategy: Send + Sync {
    fn id(&self) -> StrategyId;
    /// Whether this strategy can work on the file.
    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability;
    /// Writes a candidate to `out` (a fresh path in the work folder).
    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome>;
}

/// Progress and findings, one JSON object per line with `--json`.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PipelineEvent {
    /// A new input (a folder member, or a recording found on a card).
    Input {
        path: PathBuf,
    },
    Diagnosed {
        diagnosis: Box<Diagnosis>,
    },
    StrategySkipped {
        strategy: StrategyId,
        reason: String,
    },
    StrategyStarted {
        strategy: StrategyId,
        message: String,
    },
    Phase {
        strategy: StrategyId,
        message: String,
    },
    /// `done` and `total` share a unit: bytes, or frames for `analyzing_video`.
    Progress {
        strategy: StrategyId,
        stage: String,
        done: u64,
        total: u64,
    },
    Note {
        strategy: Option<StrategyId>,
        message: String,
    },
    StrategyFailed {
        strategy: StrategyId,
        reason: String,
    },
    Scored {
        strategy: StrategyId,
        score: Box<Score>,
    },
    Chosen {
        strategy: StrategyId,
        output: PathBuf,
    },
}

/// Options for [`fix`].
#[derive(Clone, Default)]
pub struct FixOptions {
    /// Output file for a single input. Default: `<stem>_repaired.MP4` in `out_dir`.
    pub output: Option<PathBuf>,
    /// Output folder. Default: the current folder.
    pub out_dir: Option<PathBuf>,
    /// Decoder settings source; `None` means [`ReferenceSource::Auto`].
    pub reference: Option<ReferenceSource>,
    /// Keep losing candidates next to the output as `<stem>_repaired.<strategy>.MP4`.
    pub keep_candidates: bool,
    /// Keep losing candidates that passed the gates in this folder (made when needed, on the
    /// output's drive) so a person can compare them: [`FixReport::alternatives`]. The caller
    /// deletes them. [`FixOptions::keep_candidates`] is not used then.
    pub keep_dir: Option<PathBuf>,
    /// Run every applicable strategy even after a complete candidate.
    pub try_all: bool,
    /// Replace an existing output.
    pub overwrite: bool,
    pub cancel: Option<Arc<AtomicBool>>,
    /// Passed to the Canon engine (rotation, read errors, metadata, hint).
    pub repair: RepairOptions,
    pub score: ScoreOptions,
    /// The unindexed-`mdat` scanner; `None` uses [`default_scanner`].
    pub scanner: Option<Arc<dyn UnindexedScanner>>,
    /// The frame rate a person chose for a recording whose frame timing did not survive
    /// ([`generic::FrameTiming::Constant`]). Only the frame scan uses it, and only when the
    /// recording holds no record of its own.
    pub frame_rate: Option<generic::FrameRate>,
}

/// The frame scanner for files without an index ([`crate::scan::Scanner`]).
pub fn default_scanner() -> Option<Arc<dyn UnindexedScanner>> {
    Some(Arc::new(crate::scan::Scanner))
}

/// All strategies, in the order they run.
pub fn default_strategies() -> Vec<Box<dyn Strategy>> {
    vec![
        Box::new(strategies::Remux),
        Box::new(strategies::CanonRepi),
        Box::new(strategies::BuiltinProfile),
        Box::new(generic::GenericScan),
        Box::new(generic::BuiltinScan),
        Box::new(strategies::CardCarve),
        Box::new(salvage::Salvage),
        Box::new(rewrap::Rewrap),
    ]
}

/// Which strategies apply to a diagnosed file.
pub fn plan(d: &Diagnosis, ctx: &Context, strategies: &[Box<dyn Strategy>]) -> Vec<Planned> {
    strategies
        .iter()
        .map(|s| Planned {
            strategy: s.id(),
            applicability: s.applies(d, ctx),
        })
        .collect()
}

/// A context for planning only (no work folder is created).
pub fn planning_context(reference: Option<ReferenceSource>) -> Context {
    Context {
        reference: reference.unwrap_or(ReferenceSource::Auto),
        repair: RepairOptions::default(),
        work_dir: std::env::temp_dir(),
        out_dir: PathBuf::from("."),
        scanner: default_scanner(),
        cancel: Arc::new(AtomicBool::new(false)),
        canon_index: Default::default(),
        decode: true,
        frame_rate: None,
    }
}

/// Diagnoses `path` and lists which strategies apply.
pub fn diagnose_and_plan(path: &Path, reference: Option<ReferenceSource>) -> Result<Diagnosis> {
    diagnose_and_plan_with(path, reference, &diagnose::DiagnoseOptions::default())
}

/// [`diagnose_and_plan`] with diagnosis options (structure only, for private diagnosis).
pub fn diagnose_and_plan_with(
    path: &Path,
    reference: Option<ReferenceSource>,
    opts: &diagnose::DiagnoseOptions,
) -> Result<Diagnosis> {
    let mut d = diagnose::diagnose_with(path, opts)?;
    let mut ctx = planning_context(reference);
    ctx.decode = !opts.structure_only;
    d.strategies = plan(&d, &ctx, &default_strategies());
    Ok(d)
}

/// `<stem>_repaired.MP4`.
pub fn default_output_name(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    PathBuf::from(format!("{stem}_repaired.MP4"))
}

/// [`default_output_name`] with the extension of the container the repair writes.
pub fn output_name(d: &Diagnosis) -> PathBuf {
    default_output_name(&d.path).with_extension(rewrap::output_extension(d))
}

/// File extensions `fix <folder>` looks at.
const VIDEO_EXTENSIONS: [&str; 16] = [
    "dat", "mp4", "mov", "m4v", "rsv", "mdt", "insv", "lrf", "3gp", "mts", "m2ts", "m2t", "ts",
    "tod", "mxf", "avi",
];

/// Repairs a file, every video file in a folder, or the recordings on a card image.
pub fn fix(
    input: &Path,
    opts: &FixOptions,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<FixReport> {
    if input.is_dir() {
        return fix_folder(input, opts, events);
    }
    let strategies = default_strategies();
    fix_with(input, opts, &strategies, events)
}

/// Whether the name ends like the name of a video.
pub fn has_video_name(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The video files directly in `dir` (not in subfolders), sorted. Hidden files are left out.
/// `fix <folder>` repairs these.
pub fn video_files_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| Error::io(format!("cannot read the folder {}", dir.display()), e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !name.starts_with('.') && has_video_name(p)
        })
        .collect();
    files.sort();
    Ok(files)
}

fn fix_folder(
    dir: &Path,
    opts: &FixOptions,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<FixReport> {
    let files = video_files_in(dir)?;
    let strategies = default_strategies();
    let mut children = Vec::new();
    for f in files {
        events(&PipelineEvent::Input { path: f.clone() });
        let child_opts = FixOptions {
            output: None,
            ..opts.clone()
        };
        match fix_with(&f, &child_opts, &strategies, events) {
            Ok(r) => children.push(r),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => children.push(FixReport::error(&f, &e)),
        }
    }
    Ok(FixReport::folder(dir, children))
}

/// [`fix`] for one input with an explicit strategy list (tests use fakes).
pub fn fix_with(
    input: &Path,
    opts: &FixOptions,
    strategies: &[Box<dyn Strategy>],
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<FixReport> {
    crate::init();
    let out_dir = opts
        .out_dir
        .clone()
        .or_else(|| opts.output.as_ref().map(|o| crate::volume::parent_dir(o)))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut d = diagnose::diagnose_within(
        input,
        &diagnose::DiagnoseOptions {
            decode_check: opts.score.decode != DecodeMode::Off,
            ..Default::default()
        },
        None,
    )?;
    let output = opts
        .output
        .clone()
        .unwrap_or_else(|| out_dir.join(output_name(&d)));
    let cancel = opts
        .cancel
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let mut ctx = Context {
        reference: opts.reference.clone().unwrap_or(ReferenceSource::Auto),
        repair: RepairOptions {
            cancel: Some(cancel.clone()),
            overwrite: false,
            ..opts.repair.clone()
        },
        work_dir: PathBuf::new(),
        out_dir: out_dir.clone(),
        scanner: opts.scanner.clone().or_else(default_scanner),
        cancel,
        canon_index: Default::default(),
        decode: opts.score.decode != DecodeMode::Off,
        frame_rate: opts.frame_rate,
    };
    // The index and the first and last seconds say nothing about the pictures between them. Nobody
    // may hear "healthy" about a file with a hole in the middle.
    if d.is_healthy() && ctx.decode && d.container != crate::diagnose::Container::CardImage {
        events(&PipelineEvent::Note {
            strategy: None,
            message: "playing the file to look for damage".into(),
        });
        let full = opts.score.decode == DecodeMode::Full;
        diagnose::play_through(&mut d, full, &ctx.cancel);
        if ctx.cancelled() {
            return Err(Error::Cancelled);
        }
    }
    d.strategies = plan(&d, &ctx, strategies);
    events(&PipelineEvent::Diagnosed {
        diagnosis: Box::new(d.clone()),
    });
    if d.is_healthy() {
        return Ok(FixReport::nothing_to_repair(d));
    }
    // A card image writes into a folder, not one output file.
    let expanding = d
        .strategies
        .iter()
        .any(|p| p.strategy == StrategyId::CardCarve && p.applicability.is_applicable());
    if !expanding {
        check_output(input, &output, opts.overwrite)?;
    }
    if !d.strategies.iter().any(|p| p.applicability.is_applicable()) {
        return Ok(FixReport::no_strategy(d));
    }
    std::fs::create_dir_all(&out_dir)
        .map_err(|e| Error::io(format!("cannot create {}", out_dir.display()), e))?;
    ctx.work_dir = make_work_dir(&output)?;
    let result = run(&d, &ctx, strategies, &output, opts, events);
    let _ = std::fs::remove_dir_all(&ctx.work_dir);
    let mut report = result?;
    if let Some(items) = report.expanded.take() {
        let child_strategies = default_strategies();
        for item in items {
            events(&PipelineEvent::Input {
                path: item.path.clone(),
            });
            let child = FixOptions {
                output: None,
                out_dir: Some(crate::volume::parent_dir(&item.path)),
                reference: Some(item.reference.clone()),
                repair: RepairOptions {
                    hint: item.hint.clone(),
                    ..opts.repair.clone()
                },
                ..opts.clone()
            };
            match fix_with(&item.path, &child, &child_strategies, events) {
                Ok(r) => report.children.push(r),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => report.children.push(FixReport::error(&item.path, &e)),
            }
        }
        report.finish_expanded();
    }
    Ok(report)
}

fn check_output(input: &Path, output: &Path, overwrite: bool) -> Result<()> {
    if output.exists() {
        let same = match (input.canonicalize(), output.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if same {
            return Err(Error::OutputIsInput);
        }
        if !overwrite {
            return Err(Error::OutputExists(output.to_path_buf()));
        }
    }
    Ok(())
}

/// The format of the file the user gave, for messages: its extension in capitals (`MP4`,
/// `MOV`). `None` without an extension.
pub fn file_kind(path: &Path) -> Option<String> {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_uppercase())
        .filter(|e| !e.is_empty() && e.len() <= 5)
}

/// Suffix of the hidden folder that holds candidates while a fix runs.
pub const WORK_SUFFIX: &str = ".footagefix-work";

/// `.<output name>.footagefix-work` next to the output, made fresh.
fn make_work_dir(output: &Path) -> Result<PathBuf> {
    let parent = crate::volume::parent_dir(output);
    let name = output
        .file_name()
        .map_or_else(|| "output".into(), |n| n.to_string_lossy().into_owned());
    let short: String = name.chars().take(180).collect();
    for i in 0..100 {
        let tag = if i == 0 {
            String::new()
        } else {
            format!(".{i}")
        };
        let dir = parent.join(format!(".{short}{tag}{WORK_SUFFIX}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Error::io(format!("cannot create {}", dir.display()), e)),
        }
    }
    Err(Error::Unsupported(format!(
        "cannot create a work folder next to {}",
        output.display()
    )))
}

/// Runs the strategies on one diagnosed input and picks the winner.
fn run(
    d: &Diagnosis,
    ctx: &Context,
    strategies: &[Box<dyn Strategy>],
    output: &Path,
    opts: &FixOptions,
    events: &mut dyn FnMut(&PipelineEvent),
) -> Result<FixReport> {
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut scored: Vec<(Candidate, Score)> = Vec::new();
    // Why nothing more needs to be looked for inside the recording.
    let mut nothing_broken_inside = None;
    for (s, planned) in strategies.iter().zip(&d.strategies) {
        if ctx.cancelled() {
            return Err(Error::Cancelled);
        }
        if !planned.applicability.is_applicable() {
            events(&PipelineEvent::StrategySkipped {
                strategy: s.id(),
                reason: planned.applicability.why().to_string(),
            });
            attempts.push(Attempt::new(
                s.id(),
                AttemptState::Skipped {
                    reason: planned.applicability.why().to_string(),
                },
            ));
            continue;
        }
        if scored.iter().any(|(_, sc)| sc.complete) && !opts.try_all {
            let reason =
                "an earlier, less invasive strategy already recovered everything".to_string();
            events(&PipelineEvent::StrategySkipped {
                strategy: s.id(),
                reason: reason.clone(),
            });
            attempts.push(Attempt::new(s.id(), AttemptState::Skipped { reason }));
            continue;
        }
        if s.id() == StrategyId::GenericScan && d.canon.is_some() && !scored.is_empty() {
            let reason = "Canon's recovery index is used instead".to_string();
            events(&PipelineEvent::StrategySkipped {
                strategy: s.id(),
                reason: reason.clone(),
            });
            attempts.push(Attempt::new(s.id(), AttemptState::Skipped { reason }));
            continue;
        }
        // The settings inside the app are for a clip that does not fit. After one that does, a second
        // search costs time and cannot do better. "Use this clip anyway" is the person's word: only a
        // clip that gives no file at all leaves room for the second search.
        let with_clip = |ok: &dyn Fn(&Candidate, &Score) -> bool| {
            (scored.iter()).any(|(c, sc)| c.strategy == StrategyId::GenericScan && ok(c, sc))
        };
        let skip = if s.id() == StrategyId::Salvage {
            // It decodes the whole recording to find what else is broken.
            nothing_broken_inside
                .filter(|_| !opts.try_all)
                .map(|why: &str| why.to_string())
        } else if s.id() != StrategyId::BuiltinScan {
            None
        } else if opts.repair.force_reference && with_clip(&|_, sc| sc.passed_gates) {
            Some("you chose to use this clip anyway".to_string())
        } else if !opts.try_all && with_clip(&|c, sc| !clip_in_doubt(c, sc)) {
            Some("the healthy clip fits this recording".to_string())
        } else if !room_for_a_second_file(d, ctx) {
            Some("there is not enough free space for a second file".to_string())
        } else {
            None
        };
        if let Some(reason) = skip {
            events(&PipelineEvent::StrategySkipped {
                strategy: s.id(),
                reason: reason.clone(),
            });
            attempts.push(Attempt::new(s.id(), AttemptState::Skipped { reason }));
            continue;
        }
        events(&PipelineEvent::StrategyStarted {
            strategy: s.id(),
            message: format!("Trying: {}", s.id().describe()),
        });
        let out = ctx.work_dir.join(format!("{}.mp4", s.id().name()));
        match s.run(d, ctx, &out, events) {
            Ok(Outcome::Candidate(mut c)) => {
                events(&PipelineEvent::Phase {
                    strategy: s.id(),
                    message: "Checking that the result plays".into(),
                });
                let m = score::measure_until(&c.path, &opts.score, Some(&ctx.cancel));
                if ctx.cancelled() {
                    let _ = std::fs::remove_file(&c.path);
                    cleanup(&scored);
                    return Err(Error::Cancelled);
                }
                let mut sc = score::score(&m, &c.expected, d.estimate.as_ref());
                let clean = sc.passed_gates && sc.decode.as_ref().is_some_and(|d| d.damage == 0);
                if s.id() == StrategyId::Remux && clean {
                    nothing_broken_inside = no_quiet_damage(d, ctx, opts, &mut c, &mut sc);
                }
                events(&PipelineEvent::Scored {
                    strategy: s.id(),
                    score: Box::new(sc.clone()),
                });
                attempts.push(Attempt::new(
                    s.id(),
                    AttemptState::Scored {
                        score: Box::new(sc.clone()),
                    },
                ));
                scored.push((c, sc));
            }
            Ok(Outcome::Expanded { items, notes }) => {
                attempts.push(Attempt::new(
                    s.id(),
                    AttemptState::Expanded {
                        inputs: items.len(),
                    },
                ));
                let mut r = FixReport::expanding(d.clone(), attempts, items);
                r.notes.extend(notes);
                return Ok(r);
            }
            Err(Error::Cancelled) => {
                cleanup(&scored);
                return Err(Error::Cancelled);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&out);
                let m = e.user_message_for(file_kind(&d.path).as_deref());
                let mut reason = format!("{}. {}", m.title, m.message).trim().to_string();
                // "Use this clip anyway" and it still does not fit: say so, and why.
                if opts.repair.force_reference && matches!(e, Error::Incompatible { .. }) {
                    for r in &m.reasons {
                        reason.push(' ');
                        reason.push_str(r);
                    }
                }
                events(&PipelineEvent::StrategyFailed {
                    strategy: s.id(),
                    reason: reason.clone(),
                });
                attempts.push(Attempt::new(
                    s.id(),
                    AttemptState::Failed {
                        reason,
                        detail: e.to_string(),
                        use_anyway: e.use_anyway_clips(),
                    },
                ));
            }
        }
    }

    let winner = pick_winner(&scored);
    let mut kept = Vec::new();
    let mut output_path = None;
    for (i, (c, score)) in scored.iter().enumerate() {
        if Some(i) == winner {
            if opts.overwrite && output.exists() {
                let _ = std::fs::remove_file(output);
            }
            std::fs::rename(&c.path, output).map_err(|e| {
                Error::io(format!("cannot move the result to {}", output.display()), e)
            })?;
            output_path = Some(output.to_path_buf());
            events(&PipelineEvent::Chosen {
                strategy: c.strategy,
                output: output.to_path_buf(),
            });
        } else if let Some(dir) = &opts.keep_dir {
            let alt = alternative_path(
                &dir.join(output.file_name().unwrap_or_default()),
                c.strategy,
            );
            let moved = score.passed_gates
                && winner.is_some()
                && !alt.exists()
                && std::fs::create_dir_all(dir).is_ok()
                && std::fs::rename(&c.path, &alt).is_ok();
            if moved {
                kept.push((c.strategy, alt));
            } else {
                let _ = std::fs::remove_file(&c.path);
            }
        } else if opts.keep_candidates {
            let alt = alternative_path(output, c.strategy);
            if std::fs::rename(&c.path, &alt).is_ok() {
                kept.push((c.strategy, alt));
            }
        } else {
            let _ = std::fs::remove_file(&c.path);
        }
    }
    for a in &mut attempts {
        if let Some((_, p)) = kept.iter().find(|(s, _)| *s == a.strategy) {
            a.kept = Some(p.clone());
        }
        if Some(a.strategy) == winner.map(|w| scored[w].0.strategy) {
            a.winner = true;
            a.kept = output_path.clone();
        }
    }
    // Each kept candidate, told as if it had won.
    let mut alternatives = Vec::new();
    if opts.keep_dir.is_some() {
        for s in &scored {
            let Some((_, path)) = kept.iter().find(|(k, _)| *k == s.0.strategy) else {
                continue;
            };
            let mut told = attempts.clone();
            for a in &mut told {
                a.winner = a.strategy == s.0.strategy;
            }
            alternatives.push(FixReport::from_run(
                d.clone(),
                told,
                Some(s),
                Some(path.clone()),
            ));
        }
    }
    let mut r = FixReport::from_run(d.clone(), attempts, winner.map(|w| &scored[w]), output_path);
    r.alternatives = alternatives;
    Ok(r)
}

/// Decoders keep quiet about many broken pictures. Why the recording has none that its new index still lists, as far
/// as anybody looked; when it has some, the result says so and a strategy that leaves them out wins. In a
/// large file only parts are looked at, as in every other check.
fn no_quiet_damage(
    d: &Diagnosis,
    ctx: &Context,
    opts: &FixOptions,
    c: &mut Candidate,
    sc: &mut Score,
) -> Option<&'static str> {
    let all = opts.score.decode == DecodeMode::Full
        || std::fs::metadata(&d.path).is_ok_and(|m| m.len() <= ffmpeg::FULL_DECODE_LIMIT);
    if !all {
        return Some(
            "the file is large: only parts of it were decoded, and no broken picture was seen there",
        );
    }
    let read = diagnose::read_strictly(d, &ctx.cancel).and_then(|r| r.damaged());
    if read == Some(true) {
        const WHY: &str = "Some pictures or sounds in the file are broken, though decoders do not report \
                           it. Players show them with errors.";
        c.losses.push(Loss::new(None, WHY).kind(LossKind::Damaged));
        sc.complete = false;
        sc.total /= 2;
        sc.explain.push(WHY.into());
    }
    (!read.unwrap_or(d.hides_damage())).then_some("every picture that was kept decodes")
}

fn cleanup(scored: &[(Candidate, Score)]) {
    for (c, _) in scored {
        let _ = std::fs::remove_file(&c.path);
    }
}

/// `<stem>.<strategy>.MP4` next to the output.
fn alternative_path(output: &Path, s: StrategyId) -> PathBuf {
    let stem = output
        .file_stem()
        .map_or_else(|| "output".into(), |n| n.to_string_lossy().into_owned());
    let ext = output
        .extension()
        .map_or_else(|| "MP4".into(), |e| e.to_string_lossy().into_owned());
    crate::volume::parent_dir(output).join(format!("{stem}.{}.{ext}", s.name()))
}

/// Less of the media data than this in a track: the clip's settings may not be the recording's.
const LOW_COVERAGE: f64 = 0.8;

/// Whether the result with the clip a person chose gives a reason to try without the clip: the clip
/// does not decode the first pictures and the result has errors, no result came out, most pictures
/// are broken, or much of the data has no place. Errors alone say nothing: damaged data gives them
/// with the right clip too.
fn clip_in_doubt(c: &Candidate, s: &Score) -> bool {
    let damage = s.decode.as_ref().map_or(0, |d| d.damage);
    !s.passed_gates
        || (damage > 0 && c.expected.clip_decodes != Some(true))
        || report::many_broken(s)
        || c.expected.coverage().is_some_and(|x| x < LOW_COVERAGE)
}

/// Pictures that can be shown, less those the decoder complained about.
fn good_pictures(s: &Score) -> f64 {
    let Some(d) = &s.decode else {
        return s.video_frames as f64;
    };
    let shown = d.frames.unwrap_or(s.video_frames) as f64;
    // A sampled check played a few seconds.
    let rate = s.video_frames as f64 / s.video_seconds.max(1e-3);
    let checked = d
        .frames
        .map_or((ffmpeg::SAMPLED_SECONDS * rate).min(shown), |n| n as f64);
    shown * (1.0 - (d.damage as f64 / checked.max(1.0)).min(1.0))
}

/// Whether the result without the clip takes the place of the one with it. The pictures decide,
/// and the sound. The score also has lengths estimated from the clip's or the profile's own data rate,
/// and a clip a person chose knows the speed, the sound and the orientation better than a profile:
/// when both show about the same, the clip stays. A result with much less sound needs a quarter more
/// good pictures.
fn beats_the_clip(without: &Score, with: &Score) -> bool {
    if !without.passed_gates || !with.passed_gates {
        return without.passed_gates;
    }
    let less_sound = without.audio_seconds < with.audio_seconds * 0.9 - 0.5;
    let gain = if less_sound { 1.25 } else { 1.01 };
    good_pictures(without) > good_pictures(with) * gain + 1.0
}

/// Whether the folder for the results holds a second file of the input's size, with room to spare.
/// `true` when it cannot be said.
fn room_for_a_second_file(d: &Diagnosis, ctx: &Context) -> bool {
    let need = std::fs::metadata(&d.path).map_or(0, |m| m.len()) + (256 << 20);
    fs4::available_space(&ctx.work_dir).map_or(true, |free| free >= need)
}

/// Best candidate: gates passed, highest score, fewest dropped bytes, most tracks, earliest
/// strategy. Deterministic. Of the scans with and without the chosen clip only one takes part
/// ([`beats_the_clip`]).
pub fn pick_winner(scored: &[(Candidate, Score)]) -> Option<usize> {
    let of = |id| scored.iter().find(|(c, _)| c.strategy == id);
    let out = of(StrategyId::GenericScan)
        .zip(of(StrategyId::BuiltinScan))
        .map(|((_, with), (_, without))| {
            if beats_the_clip(without, with) {
                StrategyId::GenericScan
            } else {
                StrategyId::BuiltinScan
            }
        });
    scored
        .iter()
        .enumerate()
        .filter(|(_, (c, s))| s.passed_gates && Some(c.strategy) != out)
        .max_by(|(ia, (ca, a)), (ib, (cb, b))| {
            a.total
                .cmp(&b.total)
                .then(cb.dropped_bytes.cmp(&ca.dropped_bytes))
                .then(a.tracks.cmp(&b.tracks))
                .then(ib.cmp(ia))
        })
        .map(|(i, _)| i)
}

/// Translates a Canon engine event into the pipeline vocabulary.
pub fn engine_event(strategy: StrategyId, ev: &crate::repair::Event) -> PipelineEvent {
    use crate::repair::{Event, Phase};
    match ev {
        Event::Phase { message, .. } => PipelineEvent::Phase {
            strategy,
            message: message.clone(),
        },
        Event::Progress { phase, done, total } => PipelineEvent::Progress {
            strategy,
            stage: match phase {
                Phase::Indexing => "indexing",
                Phase::CheckingReference => "checking_reference",
                Phase::AnalyzingVideo => "analyzing_video",
                Phase::Writing => "writing",
            }
            .into(),
            done: *done,
            total: *total,
        },
        Event::ReferenceRejected {
            path, user_reason, ..
        } => PipelineEvent::Note {
            strategy: Some(strategy),
            message: format!("skipped {}: {user_reason}", path.display()),
        },
        Event::ReferenceChosen { path } => PipelineEvent::Note {
            strategy: Some(strategy),
            message: format!("using {}", path.display()),
        },
        Event::Note { message } => PipelineEvent::Note {
            strategy: Some(strategy),
            message: message.clone(),
        },
    }
}

#[cfg(test)]
mod tests;
