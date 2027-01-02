//! The general repair flow: "show me the broken file".
//!
//! The person drops any video (MP4, MOV, Canon `.DAT`, GoPro, DJI, iPhone, `.insv`, a file with
//! no extension). This module calls the same library functions as `footagefix diagnose` and
//! `footagefix fix` (`pipeline::diagnose_and_plan` and `pipeline::fix`) and turns their results
//! into plain words for the page:
//!
//! 1. [`diagnose_file`]: what the file is, what is wrong, and whether a healthy clip from the same
//!    camera is needed.
//! 2. [`fix_file`]: runs the repair pipeline, forwards progress per strategy, then extracts two
//!    preview frames with the bundled ffmpeg and labels the result ("Fully recovered", ...).
//!
//! Like the rest of `engine`, nothing here knows about Tauri.
//!
//! Safety rules kept here:
//!
//! - The input is only read. The pipeline opens it read-only; this module never opens it.
//! - The output is always a new file whose name differs from the input's. [`suggest_output`]
//!   never returns an existing path, and [`preflight`] refuses the input itself.
//! - Before a repair, the output folder must accept new files (a locked card or a read-only
//!   share fails here) and must hold a file the size of the input (free space, and the 4 GiB
//!   limit of FAT32 drives).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use footagefix_core::Error as CoreError;
use footagefix_core::diagnose::{Container, Diagnosis, VerdictKind};
use footagefix_core::ffmpeg;
use footagefix_core::pipeline::generic::FrameRate;
use footagefix_core::pipeline::{
    self, Applicability, AttemptState, FixOptions, FixReport, FixResult, Loss, LossKind,
    PipelineEvent, Score, StrategyId,
};
use footagefix_core::playability::decision::DecisionKind;
use footagefix_core::repair::ReferenceSource;
use footagefix_core::volume;
use serde::Serialize;

use super::{AppError, AppResult, file_name};
use crate::job::rates;

/// The issue form that asks for one broken file and one healthy clip from the same camera.
pub const SAMPLES_ISSUE_URL: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/issues/new?template=broken-sample.yml"
);

/// File extensions a dropped folder is searched for.
const VIDEO_EXTENSIONS: [&str; 20] = [
    "dat", "mp4", "mov", "m4v", "insv", "lrv", "lrf", "3gp", "mts", "m2ts", "mxf", "avi", "rsv",
    "mdt", "braw", "m2t", "ts", "tod", "mkv", "webm",
];
/// How deep a dropped folder is searched (a card's `DCIM/100GOPRO` is two levels down).
const FOLDER_DEPTH: usize = 4;
/// At most this many files from one dropped folder.
const MAX_FOLDER_FILES: usize = 200;
/// Preview frames are scaled to this width.
const PREVIEW_WIDTH: u32 = 640;

// ---------------------------------------------------------------------------------------------
// Types sent to the page
// ---------------------------------------------------------------------------------------------

/// Whether a healthy clip from the same camera is needed.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ClipNeed {
    /// The repair works without one.
    No,
    /// Nothing can be repaired without one.
    Needed,
    /// A repair runs without one, but a clip may recover more.
    Helps,
}

/// A format FootageFix cannot repair yet, named honestly.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unsupported {
    /// "MXF", "AVCHD (.MTS)", "Apple ProRes RAW".
    pub name: String,
    /// One plain sentence.
    pub message: String,
    /// The community-samples issue form.
    pub link: String,
}

/// A repair method, for the progress list and "Details".
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MethodView {
    /// The engine's id (`remux`, `generic_scan`, ...).
    pub id: &'static str,
    /// Plain name, for example "Fix the file's table of contents".
    pub label: &'static str,
    /// "ready" (will run), "needsClip" or "no".
    pub state: &'static str,
    /// Why (the engine's sentence), for "Details".
    pub why: String,
}

/// What the file is and what is wrong with it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiagnosis {
    pub path: PathBuf,
    pub file_name: String,
    pub size_bytes: u64,
    /// "broken", "healthy", "unsupported", "empty", "notVideo" or "cardImage".
    pub status: &'static str,
    /// One plain sentence: what is wrong.
    pub headline: String,
    /// One more plain sentence: what FootageFix can do about it.
    pub explanation: String,
    /// The kind of file, for example "MP4 video" or "Canon .DAT recording".
    pub format: String,
    pub camera: Option<String>,
    /// "1280 × 720, 30 fps, H.264".
    pub picture: Option<String>,
    pub sound: Option<String>,
    /// How long the recording should be, when the file says.
    pub expected_seconds: Option<f64>,
    /// A repair method applies.
    pub can_repair: bool,
    pub clip_need: ClipNeed,
    /// Why a clip is needed or would help, one plain sentence.
    pub clip_why: Option<String>,
    /// The healthy clip that will be used (the person's, or one found next to the file).
    pub clip: Option<PathBuf>,
    /// True when `clip` was found next to the file, not chosen by the person.
    pub clip_found: bool,
    pub unsupported: Option<Unsupported>,
    /// Things the person should know before repairing (left-out tracks, in-camera fixes).
    pub warnings: Vec<String>,
    pub methods: Vec<MethodView>,
    /// The engine's own sentence and notes, for "Details".
    pub technical: String,
    /// The decision over the likely players, when the file is a video.
    pub decision: Option<DecisionKind>,
    /// One line per player family.
    pub players: Vec<PlayerLine>,
    /// Can FootageFix repair it: "notNeeded", "available", "needsClip" or "notYet".
    pub repair: &'static str,
}

/// One player family's line in the inspector.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerLine {
    /// "QuickTime Player".
    pub players: &'static str,
    /// "yes", "issues", "no" or "unknown".
    pub plays: &'static str,
    /// Measured on this computer; otherwise expected from a rule.
    pub measured: bool,
    /// One sentence; a rule's says "expected".
    pub text: String,
}

/// Progress of a repair.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum FixProgress {
    /// A method started.
    #[serde(rename_all = "camelCase")]
    MethodStarted {
        method: &'static str,
        label: &'static str,
    },
    /// A new stage inside the method. `label` is ready to show.
    #[serde(rename_all = "camelCase")]
    Stage { method: &'static str, label: String },
    /// Amount done in the current stage (bytes or frames).
    #[serde(rename_all = "camelCase")]
    Step {
        method: &'static str,
        done: u64,
        total: u64,
        unit: &'static str,
    },
    /// The method made a file and it was checked.
    #[serde(rename_all = "camelCase")]
    Scored {
        method: &'static str,
        score: u32,
        complete: bool,
    },
    /// The method did not work. `reason` is plain words.
    #[serde(rename_all = "camelCase")]
    MethodFailed {
        method: &'static str,
        reason: String,
    },
    /// The method was not run.
    #[serde(rename_all = "camelCase")]
    MethodSkipped {
        method: &'static str,
        reason: String,
    },
    /// Extracting the preview frames.
    Previews,
}

/// A stretch of the recording that is not in the repaired file.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LostView {
    pub message: String,
    pub seconds: Option<f64>,
    /// Where it lies in the recording, seconds.
    pub from: Option<f64>,
    pub to: Option<f64>,
    /// The picture holds still over it (the time is still in the file).
    pub held: bool,
    /// What kind of loss it is: a cut-off end, damage inside the file, a track left out.
    pub kind: LossKind,
    /// Only the sound is missing there.
    pub audio_only: bool,
}

/// One preview frame.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    /// "Middle" or "Last GOP".
    pub label: &'static str,
    pub at_seconds: f64,
    /// A `data:image/jpeg;base64,...` URL, or `None` when the frame could not be extracted.
    pub image: Option<String>,
}

/// One method's result, for "Details".
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptView {
    pub id: &'static str,
    pub label: &'static str,
    /// "won", "scored", "failed" or "skipped".
    pub state: &'static str,
    pub score: Option<u32>,
    pub note: String,
    /// The score's lines ("frames 524 of 524 (index)").
    pub explain: Vec<String>,
}

/// The quality label of a repair.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quality {
    /// "full", "ends_early" or "partly". "ends_early" is a recording that stopped before it was
    /// saved: everything the file holds came back, and the end was never there.
    pub level: &'static str,
    /// "Fully recovered", "Recovered (ends 3.3 s early: never saved)", "Partly recovered (…)".
    pub label: String,
    /// A short note for the row: "ends early · last 3.3 s never saved".
    pub note: Option<String>,
}

/// What a repair produced.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FixOutcome {
    /// "repaired", "healthy" or "failed".
    pub result: &'static str,
    pub output: Option<PathBuf>,
    pub quality: Option<Quality>,
    /// The engine's first sentence ("Recovered 24.42 s (524 frames) ...").
    pub headline: String,
    pub recovered_seconds: Option<f64>,
    pub expected_seconds: Option<f64>,
    pub video_frames: Option<u64>,
    pub lost: Vec<LostView>,
    /// Tracks that are not in the output, one plain sentence each.
    pub left_out: Vec<String>,
    /// Decode errors the checker found in the winner; `None` when it was not checked.
    pub decode_errors: Option<u32>,
    pub previews: Vec<Preview>,
    pub attempts: Vec<AttemptView>,
    /// Plain sentences from the engine.
    pub summary: Vec<String>,
    /// The winner's score passed every gate and recovered everything the file holds.
    pub complete: Option<bool>,
    /// Where the codec settings came from ("a healthy clip found nearby (…)").
    pub settings: Option<String>,
    /// Input bytes the winner did not place in any track.
    pub unassigned_bytes: Option<u64>,
    /// The healthy clip the winner took its settings from, when it used one.
    pub clip_used: Option<String>,
    /// The engine's notes (resyncs, unassigned ranges, left-out boxes).
    pub notes: Vec<String>,
    /// For a failure: the error to show.
    pub error: Option<AppError>,
    /// The whole engine report, for "Copy details".
    pub details: String,
    /// Clips a check that can be wrong turned away (frame rate, recording mode, padding): the
    /// person may repair with one anyway ("Use this clip anyway").
    pub use_anyway: Vec<PathBuf>,
    /// One sentence when the frame timing is estimated (every frame given the same length).
    pub timing_note: Option<String>,
    /// What to ask about the frame rate ([`crate::job::rates`]).
    pub rate: Option<job_protocol::RateQuestion>,
    /// The results of other methods, each as if it had won ([`crate::job::compare`]).
    pub alternatives: Vec<FixOutcome>,
    /// The repaired file's players, measured on this computer (and the rules for the rest), as
    /// the inspector shows them for any file. Empty when there is no repaired file.
    pub players: Vec<PlayerLine>,
}

// ---------------------------------------------------------------------------------------------
// Diagnosis
// ---------------------------------------------------------------------------------------------

/// Diagnoses one file. Reads only; about a second, longer for a large file whose data is
/// checked. `clip` is a healthy clip the person chose, if any.
pub fn diagnose_file(path: &Path, clip: Option<&Path>) -> AppResult<FileDiagnosis> {
    let meta = std::fs::metadata(path).map_err(|e| io_error(path, e))?;
    if meta.is_dir() {
        return Err(AppError::new(
            "not_a_file",
            "This is a folder",
            format!("{} is a folder.", path.display()),
            "Drop the video file itself, or drop the folder to repair every video in it.",
        ));
    }
    let reference = clip.map(|c| ReferenceSource::File(c.to_path_buf()));
    let d =
        pipeline::diagnose_and_plan(path, reference.clone()).map_err(|e| map_error_for(e, path))?;
    Ok(describe(&d, clip))
}

/// A diagnosis for the job list: the plain-words view plus the short facts a row and the
/// inspector need.
#[derive(Clone, Debug)]
pub struct JobDiagnosis {
    pub view: FileDiagnosis,
    /// The file holds no recording: 0 bytes, only zeros, or a header with nothing after it.
    pub nothing_recorded: bool,
    /// Short tags ("Cut off before saving", "A clip helps").
    pub tags: Vec<String>,
    /// The camera or maker the engine recognised ("Canon EOS R5 Mark II", "GoPro camera").
    pub camera: Option<String>,
    /// "HEVC 3840 × 2160, 59.94 fps".
    pub video: Option<String>,
    /// The recording mode, for grouping files no camera is known for: "H.264 1920 × 1080 25p".
    pub mode: Option<String>,
    /// The file type signature ([`footagefix_core::diagnose::device::ftyp_signature`]): files
    /// of one camera model share it.
    pub signature: Option<String>,
}

/// [`diagnose_file`] for the job queue. Reads only.
pub fn diagnose_for_job(path: &Path, clip: Option<&Path>) -> AppResult<JobDiagnosis> {
    let meta = std::fs::metadata(path).map_err(|e| io_error(path, e))?;
    if meta.is_dir() {
        return Err(AppError::new(
            "not_a_file",
            "This is a folder",
            format!("{} is a folder.", path.display()),
            "Drop the video file itself.",
        ));
    }
    let reference = clip.map(|c| ReferenceSource::File(c.to_path_buf()));
    let d = pipeline::diagnose_and_plan(path, reference).map_err(|e| map_error_for(e, path))?;
    let view = describe(&d, clip);
    let mut tags = Vec::new();
    if view.unsupported.is_some() {
        tags.push("Format not supported".to_string());
    } else if d.nothing_recorded && d.mp4.is_some() {
        tags.push("No recording data".to_string());
    } else {
        let tag = match d.verdict.kind {
            VerdictKind::Healthy => "Healthy",
            VerdictKind::HealthyButHard => "Healthy, hard to play",
            VerdictKind::MissingIndex => "Cut off before saving",
            VerdictKind::Truncated => "Incomplete copy",
            VerdictKind::MinorFault => "Plays, minor fault",
            VerdictKind::DamagedIndex => "Bad index",
            VerdictKind::DamagedData => "Damage mid-file",
            VerdictKind::Empty => "Empty file",
            VerdictKind::NotAVideo => "Not a video",
            VerdictKind::CardImage => "Card image",
            VerdictKind::Unsupported => "Format not supported",
        };
        if !(d.verdict.kind == VerdictKind::DamagedData && start_lost(&d)) {
            tags.push(tag.to_string());
        }
        if start_lost(&d) {
            tags.push("Header missing".to_string());
        }
    }
    match view.clip_need {
        ClipNeed::Needed => tags.push("Needs a healthy clip".to_string()),
        ClipNeed::Helps => tags.push("A clip helps".to_string()),
        ClipNeed::No => {}
    }
    let video = d.video.as_ref().filter(|v| v.width >= 64).map(|v| {
        let mut s = format!("{} {} × {}", v.codec, v.width, v.height);
        if let Some(f) = v.fps {
            s.push_str(&format!(", {} fps", fps_text(f)));
        }
        s
    });
    let mode = d.video.as_ref().filter(|v| v.width >= 64).map(|v| {
        let mut s = format!("{} {} × {}", v.codec, v.width, v.height);
        if let Some(f) = v.fps {
            s.push_str(&format!(" {}p", fps_text(f)));
        }
        s
    });
    let signature = d
        .ftyp
        .as_deref()
        .and_then(footagefix_core::diagnose::device::ftyp_signature);
    Ok(JobDiagnosis {
        nothing_recorded: d.nothing_recorded,
        signature,
        // A file exported by an app names the app ("Exported with FFmpeg").
        camera: d.camera.clone().or_else(|| d.device.name()),
        view,
        tags,
        video,
        mode,
    })
}

/// File names for a sentence: "A001.MP4", "A001.MP4 and A002.MP4", "A001.MP4, A002.MP4 and
/// 2 more".
fn names(paths: &[PathBuf]) -> String {
    let n: Vec<String> = paths
        .iter()
        .map(|p| {
            p.file_name()
                .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
        })
        .collect();
    match n.len() {
        0 => String::new(),
        1 => n[0].clone(),
        2 | 3 => format!("{} and {}", n[..n.len() - 1].join(", "), n[n.len() - 1]),
        k => format!("{}, {} and {} more", n[0], n[1], k - 2),
    }
}

/// Plain name of a method.
pub fn method_label(s: StrategyId) -> &'static str {
    match s {
        StrategyId::Remux => "Fix the file's table of contents",
        StrategyId::CanonRepi => "Rebuild from Canon's backup index",
        StrategyId::BuiltinProfile => "Rebuild with built-in Canon camera settings",
        StrategyId::GenericScan => "Find every frame and rebuild the file",
        StrategyId::BuiltinScan => "Find every frame without the healthy clip",
        StrategyId::CardCarve => "Search the card image for recordings",
        StrategyId::Salvage => "Keep the parts that play",
        StrategyId::Rewrap => "Move the picture and sound into a new file",
    }
}

/// In place of who uses a format: the file is of no format FootageFix knows.
const UNKNOWN_DATA: &str = "unknown-data";
/// The same, for an index whose video is in another file.
const OTHER_FILE: &str = "other-file";

/// Whether the start of the file is empty or holds other data.
fn start_lost(d: &Diagnosis) -> bool {
    d.container == Container::Headerless
        || d.head_zero_bytes > 0
        || d.mp4.as_ref().is_some_and(|m| m.lost_start.is_some())
        || d.contents.as_ref().is_some_and(|c| c.lost_settings)
}

/// The plain name of a format FootageFix cannot repair yet, if the file is one.
fn unsupported_format(d: &Diagnosis) -> Option<(String, &'static str)> {
    if d.contents
        .as_ref()
        .is_some_and(|c| c.repairable || c.needs_clip())
    {
        return None;
    }
    // A file whose header is gone says nothing about its format but its name. An MXF or AVCHD
    // file with a blank header is still an MXF or AVCHD file: FootageFix cannot rebuild those,
    // and scanning them as MP4 data fails. Say Unsupported, not Failed.
    if matches!(d.container, Container::Headerless | Container::Unknown) {
        let by_ext = match d
            .extension
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("mxf") => Some(("MXF", "Sony, Canon and broadcast cameras")),
            Some("mts" | "m2ts") => Some(("AVCHD (.MTS / .M2TS)", "camcorders")),
            Some("mpg" | "mpeg" | "vob") => Some((
                "MPEG program stream (.MPG / .VOB)",
                "DVD and older camcorders",
            )),
            Some("r3d") => Some(("RED R3D", "RED cameras")),
            Some("avi") => Some(("AVI", "older cameras")),
            Some("mkv") => Some(("MKV", "screen recorders and other apps")),
            Some("webm") => Some(("WebM", "web browsers and screen recorders")),
            Some("braw") => Some(("Blackmagic RAW", "Blackmagic cameras")),
            _ => None,
        };
        if let Some((name, used_by)) = by_ext {
            return Some((name.to_string(), used_by));
        }
    }
    let (name, used_by) = match d.container {
        Container::Mxf => ("MXF", "Sony, Canon and broadcast cameras"),
        Container::MpegTs => ("AVCHD (.MTS / .M2TS)", "camcorders"),
        Container::MpegPs => (
            "MPEG program stream (.MPG / .VOB)",
            "DVD and older camcorders",
        ),
        Container::R3d => ("RED R3D", "RED cameras"),
        Container::Avi => ("AVI", "older cameras"),
        Container::Matroska => ("MKV", "screen recorders and other apps"),
        Container::WebM => ("WebM", "web browsers and screen recorders"),
        Container::Asf => ("Windows Media (WMV)", "Windows apps and older cameras"),
        Container::Flv => ("Flash video (FLV)", "older web downloads"),
        Container::Ogg => ("Ogg video", "open-source apps"),
        Container::RawH264 | Container::RawHevc => ("raw video stream", "some drones and apps"),
        _ => {
            let raw = d.mp4.as_ref().is_some_and(|m| {
                m.tracks
                    .iter()
                    .any(|t| matches!(&t.codec.0, b"aprn" | b"aprh"))
            });
            if raw {
                ("Apple ProRes RAW", "Atomos recorders and some cameras")
            } else if d.data_elsewhere() {
                return Some((d.container.describe().to_string(), OTHER_FILE));
            } else if d.holds_unknown_data() {
                return Some((d.container.describe().to_string(), UNKNOWN_DATA));
            } else if d.verdict.kind == VerdictKind::Unsupported {
                return Some((d.container.describe().to_string(), "this file"));
            } else {
                return None;
            }
        }
    };
    Some((name.to_string(), used_by))
}

/// Turns a diagnosis into plain words.
pub fn describe(d: &Diagnosis, clip: Option<&Path>) -> FileDiagnosis {
    let name = file_name(&d.path);
    let format = match d.container {
        Container::CanonDat => "Canon .DAT recording".to_string(),
        Container::Headerless => match &d.extension {
            Some(e) => format!(".{} file without its header", e.to_ascii_uppercase()),
            None => "video data without a file header".to_string(),
        },
        c => c.describe().to_string(),
    };
    let methods: Vec<MethodView> = d
        .strategies
        .iter()
        .map(|p| MethodView {
            id: p.strategy.name(),
            label: method_label(p.strategy),
            state: match p.applicability {
                Applicability::Applicable { .. } => "ready",
                Applicability::NeedsReference { .. } => "needsClip",
                Applicability::NotApplicable { .. } => "no",
            },
            why: p.applicability.why().to_string(),
        })
        .collect();
    let can_repair = methods.iter().any(|m| m.state == "ready");
    let needs_clip = methods.iter().any(|m| m.state == "needsClip");
    let clip_need = match (can_repair, needs_clip) {
        (false, true) => ClipNeed::Needed,
        (true, true) => ClipNeed::Helps,
        _ => ClipNeed::No,
    };
    // The clip the scan will use: the person's, or one found next to the file.
    let scan_ready = d
        .strategies
        .iter()
        .any(|p| p.strategy == StrategyId::GenericScan && p.applicability.is_applicable());
    let (clip_path, clip_found) = match clip {
        Some(c) => (Some(c.to_path_buf()), false),
        None if scan_ready => (
            pipeline::generic::template_clip(d, &ReferenceSource::Auto),
            true,
        ),
        None => (None, false),
    };
    let clip_why = match clip_need {
        ClipNeed::Needed => Some(
            "This file lost the part that says how the video was recorded. A short healthy clip \
             from the same camera, recorded with the same settings, lets FootageFix fill it in."
                .to_string(),
        ),
        ClipNeed::Helps => Some(
            "A healthy clip from the same camera, recorded with the same settings, may let \
             FootageFix recover more."
                .to_string(),
        ),
        ClipNeed::No => None,
    };

    // A healthy file is healthy in any container; "can't repair" is only news when it is not.
    let unsupported = if d.is_healthy() {
        None
    } else {
        unsupported_format(d)
    };
    let unsupported = unsupported.map(|(fmt_name, used_by)| Unsupported {
        message: if used_by == UNKNOWN_DATA {
            "FootageFix does not recognize the data in this file, so it cannot tell whether the \
             file is damaged."
                .to_string()
        } else if used_by == OTHER_FILE {
            "This file holds only an index. The index says that the video is in another file, so \
             FootageFix cannot check it."
                .to_string()
        } else if used_by == "this file" {
            format!("FootageFix can't repair this kind of file ({fmt_name}) yet.")
        } else {
            format!(
                "This is {} {fmt_name} file, a format used by {used_by}. FootageFix can't repair \
                 {fmt_name} files yet.",
                article(&fmt_name)
            )
        },
        name: fmt_name,
        link: SAMPLES_ISSUE_URL.to_string(),
    });

    let what = if d.container == Container::CanonDat {
        "the camera"
    } else {
        "the camera or app"
    };
    let (status, headline, explanation) = if let Some(u) = &unsupported {
        (
            "unsupported",
            u.message.clone(),
            "You can help: offer a broken file and a healthy clip from the same camera, so a \
             later version can repair it."
                .to_string(),
        )
    } else {
        match d.verdict.kind {
            VerdictKind::Healthy => (
                "healthy",
                "This file's structure is complete.".to_string(),
                "Nothing needs repairing. No player was checked.".to_string(),
            ),
            VerdictKind::HealthyButHard => (
                "healthy",
                "This file looks healthy, but this computer may struggle to play it.".to_string(),
                d.decode.hardware_note.clone().unwrap_or_else(|| {
                    "Nothing needs repairing. Try another player, such as VLC.".to_string()
                }),
            ),
            VerdictKind::Empty => (
                "empty",
                if d.file_size == 0 {
                    "This file is empty: it has no recorded data at all.".to_string()
                } else if d.mp4.is_some() {
                    "This file has a header but none of the recording's data.".to_string()
                } else {
                    "This file holds only zeros: the recording was never written into it."
                        .to_string()
                },
                if d.container == Container::CanonDat || d.extension.as_deref() == Some("DAT") {
                    "The recording may still be on the memory card. Stop using the card and \
                     don't format it; FootageFix can search it."
                        .to_string()
                } else {
                    "There is nothing in this file to repair. If it came off a memory card, the \
                     recording may still be on the card."
                        .to_string()
                },
            ),
            VerdictKind::NotAVideo => (
                "notVideo",
                format!(
                    "This is not a video file{}.",
                    if d.container == Container::Image {
                        " (it is a picture)"
                    } else {
                        ""
                    }
                ),
                "Check that you picked the right file.".to_string(),
            ),
            VerdictKind::CardImage => (
                "cardImage",
                "This is a copy of a whole memory card or disk, not a single video.".to_string(),
                "FootageFix can search it for recordings.".to_string(),
            ),
            kind => {
                let headline = if start_lost(d) {
                    "The start of this file is missing or blank, so players can't open it."
                        .to_string()
                } else {
                    match kind {
                        VerdictKind::MissingIndex => {
                            format!("This recording was cut off before {what} finished saving it.")
                        }
                        VerdictKind::MinorFault => d.verdict.message.clone(),
                        VerdictKind::Truncated => "This file is incomplete: it stops before the \
                                                   end of the recording, often because a copy \
                                                   or download stopped early."
                            .to_string(),
                        VerdictKind::DamagedIndex => "The part of this file that tells players \
                                                      where the video is has been damaged."
                            .to_string(),
                        VerdictKind::DamagedData => "Part of this recording is damaged: some of \
                                                     its video was overwritten, often by a card \
                                                     or copy error."
                            .to_string(),
                        _ => d.verdict.message.clone(),
                    }
                };
                let explanation = if can_repair {
                    match kind {
                        VerdictKind::MinorFault => "It plays as it is in the players checked. A \
                                                    repair is optional: it rebuilds the index so \
                                                    it ends where the data ends."
                            .to_string(),
                        VerdictKind::DamagedData => "FootageFix can make a copy that skips the \
                                                     damaged part and keeps the sound in sync."
                            .to_string(),
                        _ => "The video data is still there. FootageFix can rebuild a file that \
                              plays."
                            .to_string(),
                    }
                } else if clip_need == ClipNeed::Needed {
                    "The video data is still there. FootageFix needs one more thing to rebuild \
                     it."
                    .to_string()
                } else {
                    "FootageFix has no way to repair this file yet.".to_string()
                };
                ("broken", headline, explanation)
            }
        }
    };

    // The decision over the likely players (`playability::decision`) leads. Only a measured
    // failure caused by damage makes a file "needs repair"; a missing codec never does.
    let decision = d.playability.decision.as_ref();
    let (status, headline, explanation) = match decision {
        Some(dec)
            if matches!(
                dec.kind,
                DecisionKind::Healthy | DecisionKind::HealthyLimited | DecisionKind::MinorFault
            ) =>
        {
            let explanation = match dec.kind {
                DecisionKind::MinorFault => {
                    "It plays as it is. Nothing needs repairing; a repair would only end the \
                     file's index where its data ends."
                }
                DecisionKind::HealthyLimited => {
                    "Nothing needs repairing. Players lists which players open it and which lack \
                     what it needs."
                }
                _ => "Nothing needs repairing.",
            };
            ("healthy", dec.line.clone(), explanation.to_string())
        }
        Some(dec) if status != "healthy" => {
            let mut line = dec.line.clone();
            // The old headline moves into the explanation, unless it is the "can't repair"
            // message, which the line already carries.
            let explanation = if let Some(u) = &unsupported {
                line.push(' ');
                line.push_str(&u.message);
                explanation
            } else {
                format!("{headline} {explanation}")
            };
            (status, line, explanation)
        }
        _ => (status, headline, explanation),
    };
    let players = player_lines(d);
    let repair = if status == "healthy" {
        "notNeeded"
    } else if can_repair && unsupported.is_none() {
        "available"
    } else if clip_need == ClipNeed::Needed {
        "needsClip"
    } else {
        "notYet"
    };

    let mut warnings = Vec::new();
    let apac = d
        .mp4
        .as_ref()
        .is_some_and(|m| m.tracks.iter().any(|t| t.codec.0 == *b"apac"))
        || d.audio.as_deref().is_some_and(|a| a.contains("APAC"));
    if apac && status == "broken" {
        warnings.push(
            "This iPhone recording has spatial audio. Spatial audio can't be rebuilt; the video \
             and the normal sound can."
                .to_string(),
        );
    }
    for a in &d.advice {
        warnings.push(if a.before_offload {
            format!(
                "{}: before you copy anything off the card: {}",
                a.vendor, a.message
            )
        } else {
            format!("{}: {}", a.vendor, a.message)
        });
    }

    let picture = d.video.as_ref().filter(|v| v.width >= 64).map(|v| {
        let mut s = format!("{} × {}", v.width, v.height);
        if let Some(f) = v.fps {
            s.push_str(&format!(", {} fps", fps_text(f)));
        }
        s.push_str(&format!(", {}", v.codec));
        s
    });
    let mut technical = vec![d.verdict.message.clone()];
    technical.extend(d.notes.iter().cloned());
    for m in &methods {
        technical.push(format!("{} ({}): {}", m.id, m.state, m.why));
    }

    FileDiagnosis {
        path: d.path.clone(),
        file_name: name,
        size_bytes: d.file_size,
        status,
        headline,
        explanation,
        format,
        camera: d.camera.clone(),
        picture,
        sound: d.audio.clone(),
        expected_seconds: d
            .estimate
            .as_ref()
            .map(|e| e.seconds)
            .or_else(|| d.video_track().map(|t| t.seconds).filter(|&s| s > 0.0)),
        can_repair: can_repair && status == "broken",
        clip_need: if status == "broken" {
            clip_need
        } else {
            ClipNeed::No
        },
        clip_why: clip_why.filter(|_| status == "broken"),
        clip: clip_path,
        clip_found,
        unsupported,
        warnings,
        methods,
        technical: technical.join("\n"),
        decision: decision.map(|x| x.kind),
        players,
        repair,
    }
}

/// One player family's line for the inspector: the likely players first, then the other
/// measured ones, then the rules ("expected"). Rules that know nothing are left out.
fn player_lines(d: &Diagnosis) -> Vec<PlayerLine> {
    use footagefix_core::playability::{Plays, decision};
    let likely = decision::likely();
    let mut rs: Vec<_> = d
        .playability
        .results
        .iter()
        .filter(|r| r.source.is_measured() || !matches!(r.plays, Plays::Unknown { .. }))
        .collect();
    rs.sort_by_key(|r| {
        (
            !likely.contains(&r.family),
            !r.source.is_measured(),
            r.family,
        )
    });
    rs.into_iter()
        .map(|r| PlayerLine {
            players: r.family.players(),
            plays: match r.plays {
                Plays::Yes => "yes",
                Plays::WithIssues { .. } => "issues",
                Plays::No { .. } => "no",
                Plays::Unknown { .. } => "unknown",
            },
            measured: r.source.is_measured(),
            text: decision::sentence_in(r, d.playability.decision.as_ref()),
        })
        .collect()
}

/// "an" before a name read with a vowel sound ("an MXF", "an AVCHD"), else "a".
fn article(name: &str) -> &'static str {
    match name.chars().next() {
        Some('A' | 'E' | 'I' | 'O' | 'M') => "an",
        _ => "a",
    }
}

fn fps_text(f: f64) -> String {
    if (f - f.round()).abs() < 0.005 {
        format!("{}", f.round() as u64)
    } else {
        format!("{f:.2}")
    }
}

// ---------------------------------------------------------------------------------------------
// Output name and disk checks
// ---------------------------------------------------------------------------------------------

/// A free output path: `<dir>/<stem>_repaired.MP4`, then `<stem>_repaired (2).MP4`, ... (`.MOV`
/// for some recordings, see [`pipeline::rewrap::output_extension`]). `dir`
/// defaults to the input's folder. Never the input, never an existing file, never one of
/// `taken` (names promised to other files of a batch).
pub fn suggest_output(input: &Path, dir: Option<&Path>, taken: &[PathBuf]) -> PathBuf {
    let dir = dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| volume::parent_dir(input));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("recording");
    let ext = pipeline::rewrap::output_extension_for(input);
    (1..)
        .map(|n| {
            let name = if n == 1 {
                format!("{stem}_repaired.{ext}")
            } else {
                format!("{stem}_repaired ({n}).{ext}")
            };
            dir.join(name)
        })
        .find(|p| !p.exists() && !taken.contains(p) && p.as_path() != input)
        .expect("an unused name exists")
}

/// Checks that `output` can be written: it is not the input, its folder accepts new files, and
/// the drive has room for a file the size of the input (FAT32's 4 GiB limit included).
/// Returns the problem in plain words, or `None`.
pub fn output_problem(input: &Path, output: &Path) -> Option<AppError> {
    preflight(input, output).err()
}

fn preflight(input: &Path, output: &Path) -> AppResult<()> {
    let same_file = match (input.canonicalize(), output.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if output == input || same_file {
        return Err(super::map_error(CoreError::OutputIsInput));
    }
    if output.exists() {
        return Err(super::map_error(CoreError::OutputExists(
            output.to_path_buf(),
        )));
    }
    let dir = volume::parent_dir(output);
    volume::check_writable(&dir).map_err(super::map_error)?;
    let need = std::fs::metadata(input).map(|m| m.len()).unwrap_or(0);
    volume::check_fits(&dir, need).map_err(super::map_error)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Repair
// ---------------------------------------------------------------------------------------------

/// Repairs one file. Blocks until done; call it from a background thread. `cancel` stops the
/// repair; the pipeline deletes everything it wrote. `want_previews` extracts two preview
/// frames after the repair (the job queue skips them and makes them when the inspector asks).
/// `force` uses `clip` even when a frame-rate, recording-mode or padding check turns it away
/// ("Use this clip anyway", the CLI's `--use-anyway`); the frame checks still apply.
#[allow(clippy::too_many_arguments)]
pub fn fix_file(
    input: &Path,
    clip: Option<&Path>,
    force: bool,
    output: &Path,
    cancel: Arc<AtomicBool>,
    want_previews: bool,
    on_progress: &mut dyn FnMut(FixProgress),
) -> AppResult<FixOutcome> {
    let reference = clip
        .map(|c| ReferenceSource::File(c.to_path_buf()))
        .unwrap_or(ReferenceSource::Auto);
    fix_file_with_source(
        input,
        reference,
        force,
        None,
        None,
        output,
        cancel,
        want_previews,
        on_progress,
    )
}

/// [`fix_file`] with an explicit settings source. The job uses this so a clip the diagnosis
/// found beside a file is a suggestion, not a forced reference: `Auto` searches for a fitting
/// clip and falls back to the built-in profiles.
#[allow(clippy::too_many_arguments)]
pub fn fix_file_with_source(
    input: &Path,
    reference: ReferenceSource,
    force: bool,
    frame_rate: Option<FrameRate>,
    keep_dir: Option<PathBuf>,
    output: &Path,
    cancel: Arc<AtomicBool>,
    want_previews: bool,
    on_progress: &mut dyn FnMut(FixProgress),
) -> AppResult<FixOutcome> {
    preflight(input, output)?;
    // A Canon name can hold the recording time. A file that got another name when it was moved out
    // of the way still has its own.
    let was = footagefix_core::moved::origin(input)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    let opts = FixOptions {
        output: Some(output.to_path_buf()),
        out_dir: Some(volume::parent_dir(output)),
        reference: Some(reference.clone()),
        overwrite: false,
        cancel: Some(cancel.clone()),
        repair: footagefix_core::repair::RepairOptions {
            force_reference: force && matches!(reference, ReferenceSource::File(_)),
            hint: was.map(|name| footagefix_core::repair::RecordingHint {
                name: Some(name),
                ..Default::default()
            }),
            ..Default::default()
        },
        frame_rate,
        keep_dir,
        ..Default::default()
    };
    let report = pipeline::fix(input, &opts, &mut |ev| forward(ev, on_progress))
        .map_err(|e| map_error_for(e, input))?;
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(o) = &report.output {
            let _ = std::fs::remove_file(o);
        }
        for a in report.alternatives.iter().filter_map(|a| a.output.as_ref()) {
            crate::job::compare::delete(a);
        }
        return Err(AppError::cancelled());
    }
    let mut result = measured(&report);
    result.alternatives = report.alternatives.iter().map(measured).collect();
    if want_previews {
        if let (Some(out), Some(secs)) = (&result.output, result.recovered_seconds) {
            on_progress(FixProgress::Previews);
            result.previews = previews(out, secs, result.video_frames);
        }
    }
    Ok(result)
}

/// The outcome of a report, with the players measured on the repaired file.
fn measured(report: &FixReport) -> FixOutcome {
    let mut outcome = outcome(report);
    // The repaired file is diagnosed like any file: its players are measured on this computer.
    let repaired = outcome.output.as_deref().and_then(|out| {
        let opts = footagefix_core::diagnose::DiagnoseOptions {
            data_check: false,
            ..Default::default()
        };
        footagefix_core::diagnose::diagnose_with(out, &opts).ok()
    });
    if let Some(d) = &repaired {
        outcome.players = player_lines(d);
        confirm_players(&mut outcome, &d.playability.results);
    }
    outcome
}

/// "Fully recovered" needs the repaired file to play in the players this person probably uses,
/// measured on this computer. When one of them fails, the label is "Recovered" and the note
/// says which player and why.
fn confirm_players(o: &mut FixOutcome, results: &[footagefix_core::playability::FamilyResult]) {
    if let Some(q) = o.quality.as_mut() {
        players_label(q, results);
    }
}

/// [`confirm_players`] on the label.
fn players_label(q: &mut Quality, results: &[footagefix_core::playability::FamilyResult]) {
    use footagefix_core::playability::{self, Plays, decision};
    if !matches!(q.level, "full" | "ends_early" | "mostly") {
        return;
    }
    // A missing end or guessed tones must stay in sight: a player's trouble does not replace them.
    let end = (q.level != "full").then(|| (q.label.clone(), q.note.clone()));
    let likely = decision::likely();
    let failing = results.iter().find(|r| {
        likely.contains(&r.family)
            && r.source.is_measured()
            && match &r.plays {
                Plays::No { .. } => true,
                Plays::WithIssues { issues } => issues.iter().any(|i| {
                    matches!(
                        i,
                        playability::Issue::StopsEarly { .. } | playability::Issue::Glitches { .. }
                    )
                }),
                _ => false,
            }
    });
    if let Some(r) = failing {
        // A codec a player lacks takes nothing from the recording. Broken pictures do.
        let broken = !matches!(&r.plays, Plays::No { reason } if !reason.is_damage());
        q.level = if broken { "partly" } else { "mostly" };
        let sentence = decision::sentence(r);
        match (broken, end) {
            (true, end) => {
                q.label = "Partly recovered (a player shows broken pictures or stops)".into();
                q.note = Some(match end.and_then(|e| e.1) {
                    Some(end) => format!("{sentence} · {end}"),
                    None => sentence,
                });
            }
            (false, Some((label, _))) => {
                q.label = label;
                q.note = Some(sentence);
            }
            (false, None) => {
                q.label = "Recovered".into();
                q.note = Some(sentence);
            }
        }
    }
}

/// Turns a pipeline event into a progress update for the page.
fn forward(ev: &PipelineEvent, on_progress: &mut dyn FnMut(FixProgress)) {
    let p = match ev {
        PipelineEvent::StrategyStarted { strategy, .. } => FixProgress::MethodStarted {
            method: strategy.name(),
            label: method_label(*strategy),
        },
        PipelineEvent::Phase { strategy, message } if message.starts_with("Checking that") => {
            FixProgress::Stage {
                method: strategy.name(),
                label: "Checking that the result plays".into(),
            }
        }
        PipelineEvent::Progress {
            strategy,
            stage,
            done,
            total,
        } => {
            // A new stage name first, then the amount.
            on_progress(FixProgress::Stage {
                method: strategy.name(),
                label: stage_label(stage).into(),
            });
            FixProgress::Step {
                method: strategy.name(),
                done: *done,
                total: *total,
                unit: match stage.as_str() {
                    "analyzing_video" => "frames",
                    "picture_size" => "tries",
                    _ => "bytes",
                },
            }
        }
        PipelineEvent::Scored { strategy, score } => FixProgress::Scored {
            method: strategy.name(),
            score: score.total,
            complete: score.complete,
        },
        PipelineEvent::StrategyFailed { strategy, reason } => FixProgress::MethodFailed {
            method: strategy.name(),
            reason: reason.clone(),
        },
        PipelineEvent::StrategySkipped { strategy, reason } => FixProgress::MethodSkipped {
            method: strategy.name(),
            reason: reason.clone(),
        },
        _ => return,
    };
    on_progress(p);
}

fn stage_label(stage: &str) -> &'static str {
    match stage {
        "indexing" => "Reading Canon's backup index",
        "checking_reference" => "Checking the healthy clip",
        "analyzing_video" => "Reading the video frames",
        "scanning" => "Finding the video frames",
        "writing" => "Writing the repaired video",
        "picture_size" => "Working out the picture size",
        _ => "Working",
    }
}

/// The winner's score, if a method won.
fn winner_score(r: &FixReport) -> Option<&Score> {
    r.attempts
        .iter()
        .find(|a| a.winner)
        .and_then(|a| match &a.state {
            AttemptState::Scored { score } => Some(score.as_ref()),
            _ => None,
        })
}

/// A left-out track, in plain words, when the loss is one.
fn left_out_track(l: &Loss) -> Option<String> {
    let m = &l.message;
    if l.kind != LossKind::Track
        && !m.contains("audio track could not be rebuilt")
        && !m.contains("video tracks")
    {
        return None;
    }
    Some(if m.contains("APAC") {
        "Spatial audio could not be recovered. The video and the normal sound were.".to_string()
    } else if m.contains("Opus") {
        "The Opus sound track could not be recovered.".to_string()
    } else if m.contains("video tracks") {
        "Only the first camera angle was recovered; the file had more than one.".to_string()
    } else {
        "One sound track could not be recovered.".to_string()
    })
}

/// The page's view of a finished pipeline run.
/// The healthy clip a repair took its settings from: the general settings source, or the
/// Canon engine's reference. `None` for a built-in profile or the file's own settings.
fn clip_used(r: &FixReport) -> Option<String> {
    use footagefix_core::pipeline::settings::SettingsKind;
    if let Some(s) = &r.settings_source {
        if matches!(s.kind, SettingsKind::UserClip | SettingsKind::AutoClip) {
            return Some(s.detail.clone());
        }
    }
    r.repair
        .as_ref()
        .filter(|rep| {
            rep.profile.is_none() && rep.reference_kind != footagefix_core::select::RefKind::Profile
        })
        .map(|rep| rep.reference.display().to_string())
}

pub fn outcome(r: &FixReport) -> FixOutcome {
    let attempts: Vec<AttemptView> = r
        .attempts
        .iter()
        .map(|a| {
            let (state, score, note, explain) = match &a.state {
                AttemptState::Scored { score } => (
                    if a.winner { "won" } else { "scored" },
                    Some(score.total),
                    if score.passed_gates {
                        "Passed the checks of the repaired file".to_string()
                    } else {
                        format!("Rejected: {}", score.gate_failures.join("; "))
                    },
                    score.explain.clone(),
                ),
                AttemptState::Failed { reason, .. } => ("failed", None, reason.clone(), Vec::new()),
                AttemptState::Skipped { reason } => ("skipped", None, reason.clone(), Vec::new()),
                AttemptState::Expanded { inputs } => (
                    "scored",
                    None,
                    format!("Found {inputs} recording(s)"),
                    Vec::new(),
                ),
            };
            AttemptView {
                id: a.strategy.name(),
                label: method_label(a.strategy),
                state,
                score,
                note,
                explain,
            }
        })
        .collect();
    let details = serde_json::to_string_pretty(r).unwrap_or_default();
    let use_anyway = r.use_anyway_clips();
    let timing_note = r.frame_timing.as_ref().and_then(|t| t.sentence());
    let rate = rates::question(r.frame_timing.as_ref(), &rates::likely(r));
    let headline = r.summary.first().cloned().unwrap_or_default();

    match r.result {
        FixResult::NothingToRepair => {
            return FixOutcome {
                result: "healthy",
                output: None,
                quality: unproven(r),
                headline,
                recovered_seconds: None,
                expected_seconds: None,
                video_frames: None,
                lost: Vec::new(),
                left_out: Vec::new(),
                decode_errors: None,
                previews: Vec::new(),
                attempts,
                summary: r.summary.clone(),
                complete: None,
                settings: None,
                unassigned_bytes: None,
                clip_used: None,
                notes: r.notes.clone(),
                error: None,
                details,
                use_anyway,
                timing_note: None,
                rate: None,
                alternatives: Vec::new(),
                players: Vec::new(),
            };
        }
        FixResult::Failed | FixResult::Collection if r.output.is_none() => {
            let reasons: Vec<String> = r
                .attempts
                .iter()
                .filter_map(|a| match &a.state {
                    AttemptState::Failed { reason, .. } => {
                        Some(format!("{}: {reason}", method_label(a.strategy)))
                    }
                    AttemptState::Scored { score } if !score.passed_gates => Some(format!(
                        "{}: the rebuilt file did not play.",
                        method_label(a.strategy),
                    )),
                    _ => None,
                })
                .collect();
            let tried = r
                .attempts
                .iter()
                .any(|a| !matches!(a.state, AttemptState::Skipped { .. }));
            let mut err = AppError::new(
                "repair_failed",
                "FootageFix could not repair this file",
                if tried {
                    "Every repair method FootageFix tried failed. Nothing was saved, and your \
                     file was not changed."
                        .to_string()
                } else {
                    "No repair method fits this file yet. Nothing was saved, and your file was \
                     not changed."
                        .to_string()
                },
                "If you have a healthy clip from the same camera, recorded with the same \
                 settings, choose it and try again. Otherwise, you can offer this file as a \
                 sample so a later version can repair it.",
            );
            if !use_anyway.is_empty() {
                // The person has clips; a check that can be wrong turned them away. Do not ask
                // for "a healthy clip" again (DATfix issue #7).
                err.title = "None of your clips passed FootageFix's check".into();
                err.message = format!(
                    "FootageFix turned away {} on its frame-rate or recording-mode check, and \
                     that check can be wrong. Nothing was saved, and your file was not changed.",
                    names(&use_anyway)
                );
                err.next_step = "If you know the clip was recorded on the same camera in the \
                     same mode, press Use this clip anyway. FootageFix still checks every frame \
                     against it. Please also report this, so FootageFix can learn this mode."
                    .into();
            }
            err.reasons = reasons;
            err.details = details.clone();
            err.link = Some(SAMPLES_ISSUE_URL.to_string());
            return FixOutcome {
                result: "failed",
                output: None,
                quality: None,
                headline,
                recovered_seconds: None,
                expected_seconds: None,
                video_frames: None,
                lost: Vec::new(),
                left_out: Vec::new(),
                decode_errors: None,
                previews: Vec::new(),
                attempts,
                summary: r.summary.clone(),
                complete: None,
                settings: r.settings_source.as_ref().map(|s| s.description.clone()),
                unassigned_bytes: None,
                clip_used: None,
                notes: r.notes.clone(),
                error: Some(err),
                details,
                use_anyway,
                timing_note: None,
                rate: None,
                alternatives: Vec::new(),
                players: Vec::new(),
            };
        }
        _ => {}
    }

    let score = winner_score(r);
    let recovered = r.recovered.as_ref().map(|x| x.seconds).unwrap_or(0.0);
    let mut lost = Vec::new();
    let mut left_out = Vec::new();
    for l in &r.lost {
        if let Some(t) = left_out_track(l) {
            left_out.push(t);
            continue;
        }
        lost.push(LostView {
            message: l.message.clone(),
            seconds: l.seconds,
            from: l.span.map(|s| s[0]),
            to: l.span.map(|s| s[1]),
            held: l.held,
            kind: l.kind,
            audio_only: l.audio_only,
        });
    }
    let missing: f64 = r
        .lost
        .iter()
        .filter(|l| !l.held)
        .filter_map(|l| l.seconds)
        .sum();
    let expected = score
        .and_then(|s| s.expected_seconds)
        .map(|e| e.max(recovered + missing))
        .or(Some(recovered + missing))
        .filter(|&e| e > 0.0);
    // Lines that mean damage; harmless lines (time stamps, side data) do not count.
    let decode_errors = score.and_then(counted_damage);
    let mut q = quality(recovered, expected, &lost, &left_out, decode_errors, score);
    // A copy or download that stopped early: the camera did save the end, just not into this
    // file. Say so instead of "never saved".
    let copy_cut = r.diagnosis.as_ref().is_some_and(|d| {
        matches!(
            d.verdict.kind,
            VerdictKind::Truncated | VerdictKind::MinorFault
        )
    });
    if copy_cut {
        q.label = q.label.replace("never saved", "not in this file");
        q.note = q.note.map(|n| n.replace("never saved", "not in this file"));
    }
    let quality = Some(q);
    FixOutcome {
        result: "repaired",
        output: r.output.clone(),
        quality,
        headline,
        recovered_seconds: Some(recovered),
        expected_seconds: expected,
        video_frames: r.recovered.as_ref().map(|x| x.video_frames),
        lost,
        left_out,
        decode_errors,
        previews: Vec::new(),
        attempts,
        summary: r.summary.clone(),
        complete: score.map(|s| s.complete),
        settings: r.settings_source.as_ref().map(|s| s.description.clone()),
        unassigned_bytes: (r.dropped_bytes > 0).then_some(r.dropped_bytes),
        clip_used: clip_used(r),
        notes: r.notes.clone(),
        error: None,
        details,
        use_anyway,
        timing_note,
        rate,
        alternatives: Vec::new(),
        players: Vec::new(),
    }
}

/// The label of a file with nothing to repair when the check leaves something open: a file too
/// large to play in full, a codec whose decoders hide broken pictures, no decoder here.
fn unproven(r: &FixReport) -> Option<Quality> {
    let note = r
        .diagnosis
        .as_ref()?
        .decode
        .whole_file
        .as_ref()?
        .sentence()?;
    Some(Quality {
        level: "unproven",
        label: "no damage found, but not every kind can be ruled out".into(),
        note: Some(note),
    })
}

/// The plain quality label.
///
/// - **Fully recovered**: nothing is missing.
/// - **Recovered, ends early**: the recording stopped before the camera (or the copy) saved its
///   end. Everything the file holds came back; the end was never in it. The row shows a note
///   ("ends early · last 3.3 s never saved").
/// - **Recovered, the tones may be a little off**: everything is there, and more than one kind of
///   picture settings fits. When the end is missing too, the label says both.
/// - **Partly recovered**: recorded data inside the file is lost: a damaged stretch, a track
///   left out, data no track claimed, frames that do not decode, frame lengths nobody knows, or a
///   low score.
///
/// A weaker statement never hides a stronger one: a missing end or missing sound at the end stays in
/// the label or, beside "Partly recovered", in the note.
pub fn quality(
    recovered: f64,
    expected: Option<f64>,
    lost: &[LostView],
    left_out: &[String],
    decode_errors: Option<u32>,
    score: Option<&Score>,
) -> Quality {
    let expected = expected.unwrap_or(recovered).max(recovered).max(1e-6);
    let total = score.map_or(0, |s| s.total);
    let errors = decode_errors.unwrap_or(0);
    let cutoff: f64 = lost
        .iter()
        .filter(|l| l.kind == LossKind::Cutoff && !l.audio_only)
        .filter_map(|l| l.seconds)
        .sum();
    let audio_cut: f64 = lost
        .iter()
        .filter(|l| l.kind == LossKind::Cutoff && l.audio_only)
        .filter_map(|l| Some(l.to? - l.from?))
        .sum();
    // Data that was in the file and did not come back.
    let inside: Vec<&LostView> = lost.iter().filter(|l| l.kind != LossKind::Cutoff).collect();
    // The engine's own tolerance for an estimate (`FixReport::from_run`): a gap under 2 % or 1 s
    // is not reported as a loss, so it does not count against "Fully recovered".
    let whole = recovered + cutoff >= expected - (expected * 0.02).max(1.0);
    // The end that was never saved: the words for the label and for the note.
    let end = if cutoff > 0.0 {
        Some((cutoff, "never saved"))
    } else if audio_cut > 0.0 {
        Some((audio_cut, "had no sound saved"))
    } else {
        None
    };
    let end_label = end.map(|(s, what)| format!("ends {} early: {what}", short_clock(s)));
    let end_note = end.map(|(s, what)| format!("ends early · last {} {what}", short_clock(s)));
    if inside.is_empty() && left_out.is_empty() && errors == 0 && whole && total >= 800 {
        if let Some(e) = end_label {
            return Quality {
                level: "ends_early",
                label: format!("Recovered ({e})"),
                note: end_note,
            };
        }
        return Quality {
            level: "full",
            label: "Fully recovered".into(),
            // A score under 900 with nothing missing: say what kept it down.
            note: (total < 900)
                .then(|| score.and_then(weakest_part).map(str::to_string))
                .flatten(),
        };
    }
    // The main thing missing, for the label.
    let damaged: f64 = inside
        .iter()
        .filter(|l| !l.audio_only)
        .filter_map(|l| l.seconds)
        .sum();
    // Every picture is there, and its brightness and colours may differ a little from what the camera
    // saw: more than "partly", and never "fully".
    let only_tones = !inside.is_empty() && inside.iter().all(|l| l.kind == LossKind::Tones);
    if only_tones && left_out.is_empty() && errors == 0 && whole && total >= 800 {
        const TONES: &str = "the tones may be a little off";
        return match end_label {
            // Everything the file holds is back; the end was never in it.
            Some(e) => Quality {
                level: "ends_early",
                label: format!("Recovered ({e}; {TONES})"),
                note: end_note,
            },
            None => Quality {
                level: "mostly",
                label: format!("Recovered ({TONES})"),
                note: None,
            },
        };
    }
    let held = inside.iter().any(|l| l.held);
    let broken =
        (lost.iter()).any(|l| l.message == footagefix_core::pipeline::report::MANY_BROKEN_MESSAGE);
    let reason = if broken {
        "many pictures are broken".into()
    } else if damaged > 0.0 && damaged < 0.05 {
        format!(
            "less than 0.1 s of damaged video {}",
            if held { "skipped" } else { "left out" }
        )
    } else if damaged > 0.0 {
        format!(
            "{} of damaged video {}",
            short_clock(damaged),
            if held { "skipped" } else { "left out" }
        )
    } else if let Some(l) = left_out.first() {
        if l.starts_with("Spatial") {
            "spatial audio left out".into()
        } else {
            "one track left out".into()
        }
    } else if inside.iter().any(|l| l.audio_only) {
        "sound lost at the start".into()
    } else if errors > 0 {
        "a few frames may show glitches".into()
    } else if (inside.iter()).any(|l| !matches!(l.kind, LossKind::Timing | LossKind::Tones)) {
        "some data could not be placed".into()
    } else if inside.iter().any(|l| l.kind == LossKind::Timing) {
        "the picture may be out of step with the sound".into()
    } else if !inside.is_empty() {
        "the tones may be a little off".into()
    } else if let Some(r) = score.and_then(weakest_part) {
        r.into()
    } else {
        format!(
            "about {} of {}",
            short_clock(recovered),
            short_clock(expected)
        )
    };
    let note = end.map(|(s, what)| match what {
        "never saved" => format!("also ends {} early", short_clock(s)),
        _ => format!("also no sound in the last {}", short_clock(s)),
    });
    Quality {
        level: "partly",
        label: format!("Partly recovered ({reason})"),
        note,
    }
}

/// Decode damage the label counts. The score forgives damage that sits only in the last
/// second of a file whose every picture decoded (its last packets are missing: an end that
/// stops early, not damage inside the recording) and gives the decode line full points. The
/// label must agree, or a clean cut-off recording is called "Partly recovered (a few frames
/// may show glitches)".
fn counted_damage(s: &Score) -> Option<u32> {
    let d = s.decode.as_ref()?;
    let forgiven = s
        .parts
        .iter()
        .any(|p| p.name == "decode" && p.points >= p.max);
    Some(if forgiven { 0 } else { d.damage })
}

/// The score line that lost the most points (by share), in plain words.
fn weakest_part(s: &Score) -> Option<&'static str> {
    let p = s.parts.iter().filter(|p| p.points < p.max).max_by(|a, b| {
        let da = 1.0 - a.points as f64 / a.max.max(1) as f64;
        let db = 1.0 - b.points as f64 / b.max.max(1) as f64;
        da.total_cmp(&db)
    })?;
    Some(match p.name.as_str() {
        "sync" => "the sound and the picture end at different times",
        "frames" => "a few frames are missing",
        "decode" => "a few frames may show glitches",
        "keyframes" => "skipping through it may stutter",
        _ => return None,
    })
}

/// "2.0 s", "1 min 5 s".
fn short_clock(s: f64) -> String {
    if s < 60.0 {
        format!("{s:.1} s")
    } else {
        let t = s.round() as u64;
        let (h, m, sec) = (t / 3600, (t % 3600) / 60, t % 60);
        if h > 0 {
            format!("{h} h {m} min")
        } else if sec > 0 {
            format!("{m} min {sec} s")
        } else {
            format!("{m} min")
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Preview frames
// ---------------------------------------------------------------------------------------------

/// Frames from the middle and the last GOP of the repaired file, as JPEG data URLs. Uses the
/// bundled ffmpeg; a frame that cannot be extracted is `None`.
///
/// A black or empty frame (a fade, a lens cap, the first frames after power-on) tells the
/// person nothing, so a frame that [`looks_blank`] is passed over for the next keyframe (about
/// a second later; earlier for the end). When every try is blank, the first frame is kept.
pub fn previews(output: &Path, seconds: f64, frames: Option<u64>) -> Vec<Preview> {
    let frame = match frames {
        Some(f) if f > 0 && seconds > 0.0 => seconds / f as f64,
        _ => 1.0 / 30.0,
    };
    let clamp = |t: f64| t.clamp(0.0, (seconds - frame * 1.5).max(0.0));
    let middle = seconds / 2.0;
    let middle_tries: Vec<f64> = [0.0, 1.0, 2.0, -1.0, 3.0, -2.0]
        .iter()
        .map(|d| clamp(middle + d))
        .collect();
    // The last frame's start, then a little earlier if that frame does not come out.
    let end_tries: Vec<f64> = [frame * 1.5, 0.5, 1.5, 2.5, 4.0]
        .iter()
        .map(|d| clamp(seconds - d))
        .collect();
    let (mt, mi) = first_good_frame(output, &middle_tries);
    let (et, ei) = first_good_frame(output, &end_tries);
    vec![
        Preview {
            label: "Middle",
            at_seconds: mt,
            image: mi,
        },
        Preview {
            label: "Last GOP",
            at_seconds: et,
            image: ei,
        },
    ]
}

/// The first of `tries` (seconds) whose frame is not blank; else the first that came out.
fn first_good_frame(path: &Path, tries: &[f64]) -> (f64, Option<String>) {
    let mut fallback: Option<(f64, String)> = None;
    let mut seen = Vec::new();
    for &t in tries {
        if seen.iter().any(|s: &f64| (s - t).abs() < 0.2) {
            continue;
        }
        seen.push(t);
        let Some(jpeg) = extract_jpeg(path, t) else {
            continue;
        };
        if !looks_blank(&jpeg) {
            return (t, Some(data_url(&jpeg)));
        }
        if fallback.is_none() {
            fallback = Some((t, data_url(&jpeg)));
        }
    }
    match fallback {
        Some((t, img)) => (t, Some(img)),
        None => (tries.first().copied().unwrap_or(0.0), None),
    }
}

/// True for a JPEG that holds (almost) nothing: a black, white or flat frame compresses to a
/// few bytes per 8×8 block. The bundled ffmpeg can only write JPEG, so the size is the signal:
/// under 0.02 bytes a pixel (about 4.6 KB at 640×360), where a real picture, even a dark one,
/// takes 10 KB or more.
pub fn looks_blank(jpeg: &[u8]) -> bool {
    let Some((w, h)) = jpeg_size(jpeg) else {
        return false;
    };
    let pixels = (w as f64 * h as f64).max(1.0);
    (jpeg.len() as f64) / pixels < 0.02
}

/// Width and height from a JPEG's start-of-frame marker.
fn jpeg_size(j: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 9 < j.len() {
        if j[i] != 0xff {
            i += 1;
            continue;
        }
        let m = j[i + 1];
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        if (0xc0..=0xc3).contains(&m) {
            let h = u16::from_be_bytes([j[i + 5], j[i + 6]]) as u32;
            let w = u16::from_be_bytes([j[i + 7], j[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

fn data_url(jpeg: &[u8]) -> String {
    format!("data:image/jpeg;base64,{}", base64(jpeg))
}

/// One frame at `at` seconds, scaled to [`PREVIEW_WIDTH`], as JPEG bytes.
fn extract_jpeg(path: &Path, at: f64) -> Option<Vec<u8>> {
    let ffmpeg = ffmpeg::ffmpeg_path()?;
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-ss", &format!("{at:.3}"), "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={PREVIEW_WIDTH}:-2:flags=bilinear,format=yuvj420p"),
            "-c:v",
            "mjpeg",
            "-q:v",
            "4",
            "-f",
            "image2pipe",
            "-",
        ]);
    let out = ffmpeg::run_with_timeout(&mut cmd, Duration::from_secs(30)).ok()?;
    // A JPEG starts with FF D8.
    if !out.status.success() || out.stdout.len() < 100 || out.stdout[..2] != [0xff, 0xd8] {
        return None;
    }
    Some(out.stdout)
}

/// Standard base64 with padding.
fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------------

/// Expands dropped paths: a file stays as it is (any extension, or none); a folder becomes the
/// video files inside it, a few folders deep. Hidden files and our own outputs are skipped.
pub fn expand(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            super::walk(p, FOLDER_DEPTH, &mut |f| {
                let name = file_name(f);
                let ext = super::extension(f);
                if !name.starts_with('.')
                    && !name.contains("_repaired")
                    && VIDEO_EXTENSIONS.contains(&ext.as_str())
                    && out.len() < MAX_FOLDER_FILES
                {
                    out.push(f.to_path_buf());
                }
            });
        } else {
            out.push(p.clone());
        }
    }
    out.dedup();
    out
}

/// Moves (or, across drives, copies) a repaired file to where the person chose. Refuses to
/// write over the input or over the file itself.
pub fn save_as(from: &Path, to: &Path, input: &Path) -> AppResult<PathBuf> {
    let same = |a: &Path, b: &Path| {
        a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
    };
    if same(to, input) {
        return Err(super::map_error(CoreError::OutputIsInput));
    }
    if same(to, from) {
        return Ok(from.to_path_buf());
    }
    let dir = volume::parent_dir(to);
    volume::check_writable(&dir).map_err(super::map_error)?;
    // The save dialog already asked before replacing another file.
    if to.exists() {
        std::fs::remove_file(to).map_err(|e| io_error(to, e))?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(to.to_path_buf());
    }
    let size = std::fs::metadata(from).map(|m| m.len()).unwrap_or(0);
    volume::check_fits(&dir, size).map_err(super::map_error)?;
    std::fs::copy(from, to).map_err(|e| {
        let _ = std::fs::remove_file(to);
        io_error(to, e)
    })?;
    let _ = std::fs::remove_file(from);
    Ok(to.to_path_buf())
}

/// An engine error in the words of the file the person gave (MP4, MOV, ...).
fn map_error_for(e: CoreError, input: &Path) -> AppError {
    if matches!(e, CoreError::Cancelled) {
        return AppError::cancelled();
    }
    let m = e.user_message_for(pipeline::file_kind(input).as_deref());
    AppError {
        link: (m.kind == "unsupported").then(|| SAMPLES_ISSUE_URL.to_string()),
        kind: m.kind,
        title: m.title,
        message: m.message,
        next_step: m.next_step,
        reasons: m.reasons,
        details: e.to_string(),
    }
}

fn io_error(path: &Path, e: std::io::Error) -> AppError {
    super::map_error(CoreError::io(format!("cannot use {}", path.display()), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lost(seconds: f64, held: bool) -> LostView {
        LostView {
            message: String::new(),
            seconds: Some(seconds),
            from: None,
            to: None,
            held,
            kind: if held {
                LossKind::Damaged
            } else {
                LossKind::Cutoff
            },
            audio_only: false,
        }
    }

    #[test]
    fn clip_used_names_only_a_clip_the_winner_used() {
        footagefix_core::init();
        use footagefix_core::pipeline::settings::{SettingsKind, SettingsSource};
        let e = footagefix_core::Error::Io {
            context: "read".into(),
            source: std::io::Error::other("x"),
        };
        let mut r = FixReport::error(Path::new("/x/A.MP4"), &e);
        assert_eq!(clip_used(&r), None);
        let source = |kind| SettingsSource {
            kind,
            detail: "/x/B.MP4".into(),
            description: String::new(),
        };
        r.settings_source = Some(source(SettingsKind::BuiltinProfile));
        assert_eq!(clip_used(&r), None, "a profile is not a clip");
        r.settings_source = Some(source(SettingsKind::AutoClip));
        assert_eq!(clip_used(&r).as_deref(), Some("/x/B.MP4"));
    }

    #[test]
    fn damage_the_score_forgives_at_the_end_is_not_a_glitch() {
        use footagefix_core::ffmpeg::{DecodeCheck, DecodeCoverage};
        use footagefix_core::pipeline::score::ScorePart;
        let mut s = Score {
            total: 1000,
            passed_gates: true,
            gate_failures: Vec::new(),
            parts: vec![ScorePart {
                name: "decode".into(),
                points: 250,
                max: 250,
                note: String::new(),
            }],
            complete: true,
            video_seconds: 5.0,
            video_frames: 150,
            audio_seconds: 0.0,
            tracks: 1,
            decode: Some(DecodeCheck {
                coverage: DecodeCoverage::Full,
                errors: 2,
                first_error: None,
                open_failed: false,
                frames: Some(150),
                class: None,
                deciding_line: None,
                damage: 2,
                spans: vec![(4.5, 5.0)],
            }),
            expected_seconds: None,
            expected_basis: None,
            explain: Vec::new(),
        };
        assert_eq!(counted_damage(&s), Some(0), "a cut-off end");
        s.parts[0].points = 225;
        assert_eq!(counted_damage(&s), Some(2), "damage inside the recording");
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn output_never_collides_with_the_input() {
        footagefix_core::init();
        let dir = tempfile::tempdir().unwrap();
        // An input that already carries our suffix.
        let input = dir.path().join("clip_repaired.MP4");
        std::fs::write(&input, b"x").unwrap();
        let out = suggest_output(&input, None, &[]);
        assert_ne!(out, input);
        assert_eq!(out, dir.path().join("clip_repaired_repaired.MP4"));
        // No extension at all.
        let bare = dir.path().join("VID0001");
        std::fs::write(&bare, b"x").unwrap();
        assert_eq!(
            suggest_output(&bare, None, &[]),
            dir.path().join("VID0001_repaired.MP4")
        );
        // The input itself is refused as an output.
        assert_eq!(
            output_problem(&input, &input).unwrap().kind,
            "output_is_input"
        );
    }

    #[test]
    fn a_read_only_folder_is_refused_before_the_repair() {
        footagefix_core::init();
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.mp4");
        std::fs::write(&input, b"x").unwrap();
        let ro = dir.path().join("locked");
        std::fs::create_dir(&ro).unwrap();
        let mut perm = std::fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&ro, perm.clone()).unwrap();
        let problem = output_problem(&input, &ro.join("out.MP4"));
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&ro, perm).unwrap();
        // Root can write anywhere; only check where permissions apply.
        if let Some(p) = problem {
            assert_eq!(p.kind, "output_not_writable", "{p:?}");
        }
    }

    #[test]
    fn quality_labels() {
        let full = quality(10.0, Some(10.5), &[], &[], Some(0), None);
        // Without a score the label is never "full".
        assert_eq!(full.level, "partly");
        let held = [lost(1.0, true)];
        let q = quality(20.0, Some(20.0), &held, &[], Some(0), None);
        assert_eq!(q.level, "partly");
        assert!(
            q.label.contains("1.0 s of damaged video skipped"),
            "{}",
            q.label
        );
        let q = quality(
            20.0,
            Some(20.0),
            &[],
            &["Spatial audio could not be recovered.".into()],
            Some(0),
            None,
        );
        assert!(q.label.contains("spatial audio left out"), "{}", q.label);
    }

    fn score(total: u32) -> Score {
        Score {
            total,
            passed_gates: true,
            gate_failures: Vec::new(),
            parts: Vec::new(),
            complete: true,
            video_seconds: 0.0,
            video_frames: 0,
            audio_seconds: 0.0,
            tracks: 2,
            decode: None,
            expected_seconds: None,
            expected_basis: None,
            explain: Vec::new(),
        }
    }

    #[test]
    fn a_recording_cut_off_before_saving_is_recovered_with_a_note() {
        // M1 review: a cut-off file showed "Partly recovered" next to 1000 / 1000.
        let mut tail = lost(3.3, false);
        tail.from = Some(18.0);
        tail.to = Some(21.3);
        let s = score(1000);
        let q = quality(18.0, Some(21.3), &[tail.clone()], &[], Some(0), Some(&s));
        assert_eq!(q.level, "ends_early", "{}", q.label);
        assert_eq!(
            q.note.as_deref(),
            Some("ends early · last 3.3 s never saved")
        );
        // Damage inside the file as well: Partly, and the note still says it ends early.
        let mut gap = lost(1.0, false);
        gap.kind = LossKind::Damaged;
        let q = quality(17.0, Some(21.3), &[gap, tail], &[], Some(0), Some(&s));
        assert_eq!(q.level, "partly");
        assert!(
            q.label.contains("1.0 s of damaged video left out"),
            "{}",
            q.label
        );
        assert_eq!(q.note.as_deref(), Some("also ends 3.3 s early"));
        // Every picture is there, but nothing says which of two sets of tones is right.
        let mut tones = lost(0.0, false);
        (tones.seconds, tones.kind) = (None, LossKind::Tones);
        let q = quality(18.0, Some(18.0), &[tones.clone()], &[], Some(0), Some(&s));
        assert_eq!(q.level, "mostly", "{}", q.label);
        // ... and the end is missing too: the label says both.
        let mut cut = lost(3.3, false);
        (cut.from, cut.to) = (Some(18.0), Some(21.3));
        let q = quality(
            18.0,
            Some(21.3),
            &[tones.clone(), cut],
            &[],
            Some(0),
            Some(&s),
        );
        assert_eq!(q.level, "ends_early", "{}", q.label);
        assert_eq!(
            q.label,
            "Recovered (ends 3.3 s early: never saved; the tones may be a little off)"
        );
        // ... or the sound at the end.
        let mut sound = lost(0.0, false);
        (sound.from, sound.to, sound.audio_only) = (Some(17.0), Some(18.0), true);
        let q = quality(
            18.0,
            Some(18.0),
            &[tones.clone(), sound],
            &[],
            Some(0),
            Some(&s),
        );
        assert!(q.label.contains("had no sound saved"), "{}", q.label);
        assert!(q.label.contains("tones"), "{}", q.label);
        // Tones with a low score: partly, and the reason is the tones, not the timing.
        let q = quality(18.0, Some(18.0), &[tones], &[], Some(0), Some(&score(700)));
        assert_eq!(q.label, "Partly recovered (the tones may be a little off)");
        // Nothing missing, a full score: fully recovered.
        let q = quality(18.0, Some(18.0), &[], &[], Some(0), Some(&s));
        assert_eq!((q.level, q.note), ("full", None));
    }

    /// A player's trouble does not hide guessed tones or a missing end, and broken pictures in a player
    /// still lower the label.
    #[test]
    fn a_player_that_fails_does_not_hide_what_the_label_said() {
        use footagefix_core::playability::{
            Coverage, FamilyResult, PlayerFamily, Plays, Probe, Reason, Source,
        };
        let player = |reason: Reason| FamilyResult {
            family: PlayerFamily::VlcClass,
            plays: Plays::No { reason },
            source: Source::Measured {
                probe: Probe::Ffmpeg,
                coverage: Coverage::Full,
                os: String::new(),
                probe_version: 1,
            },
        };
        let tones = || Quality {
            level: "mostly",
            label: "Recovered (the tones may be a little off)".into(),
            note: None,
        };
        let mut q = tones();
        players_label(&mut q, &[player(Reason::Damage("broken".into()))]);
        assert_eq!(q.level, "partly", "{}", q.label);
        let mut q = tones();
        players_label(&mut q, &[player(Reason::CodecNotSupported("hevc".into()))]);
        assert_eq!(q.label, "Recovered (the tones may be a little off)");
        assert!(q.note.is_some());
    }

    #[test]
    fn a_header_less_mxf_is_unsupported_not_repairable() {
        // M1 review: an MXF whose header was zeroed was scanned as MP4 data and ended Failed.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("zero_header.MXF");
        let mut data = vec![0u8; 1 << 20];
        // H.264 start codes after the blank header, so the payload looks like video data.
        for i in (600_000..data.len() - 8).step_by(4096) {
            data[i..i + 5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
        }
        std::fs::write(&p, &data).unwrap();
        let d = footagefix_core::diagnose::diagnose(&p).unwrap();
        let v = describe(&d, None);
        assert_eq!(v.status, "unsupported", "{:?} {:?}", d.container, d.verdict);
        assert!(!v.can_repair);
        let u = v.unsupported.unwrap();
        assert!(u.message.contains("MXF"));
        // The "can't repair" message is said once, not in both the line and the explanation.
        let both = format!("{} {}", v.headline, v.explanation);
        assert_eq!(both.matches(u.message.as_str()).count(), 1, "{both}");
    }

    #[test]
    fn blank_frames_are_told_by_their_size() {
        // A minimal JPEG header: SOI, SOF0 with 640 × 360.
        let mut j = vec![
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x01, 0x68, 0x02, 0x80,
        ];
        j.resize(3_000, 0);
        assert!(looks_blank(&j));
        j.resize(20_000, 0);
        assert!(!looks_blank(&j));
        assert!(!looks_blank(b"not a jpeg"));
    }

    #[test]
    fn a_file_with_no_recording_says_so() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes, nothing) in [
            ("empty.MP4", Vec::new(), true),
            ("zeros.MP4", vec![0u8; 1 << 20], true),
            ("notes.MP4", b"just some words in a file".repeat(100), false),
            (
                "unknown.MP4",
                [
                    &b"\0\0\0\x10ftypisom\0\0\0\0\0\0\0\x08free"[..],
                    &b"no box".repeat(9000),
                ]
                .concat(),
                false,
            ),
        ] {
            let p = dir.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            let d = diagnose_for_job(&p, None).unwrap();
            assert_eq!(d.nothing_recorded, nothing, "{name}: {}", d.view.headline);
            let said = d.view.headline.contains("only zeros") || d.view.headline.contains("empty");
            assert_eq!(said, nothing, "{name}: {}", d.view.headline);
        }
    }

    #[test]
    fn folders_expand_to_videos_only() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("DCIM/100GOPRO");
        std::fs::create_dir_all(&sub).unwrap();
        for n in [
            "GX01.MP4",
            "GX01.THM",
            "._GX01.MP4",
            "GX01_repaired.MP4",
            "A.insv",
        ] {
            std::fs::write(sub.join(n), b"x").unwrap();
        }
        let got = expand(&[dir.path().to_path_buf()]);
        assert_eq!(got, vec![sub.join("A.insv"), sub.join("GX01.MP4")]);
    }
}
