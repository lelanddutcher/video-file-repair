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
use footagefix_core::pipeline::{
    self, Applicability, AttemptState, FixOptions, FixReport, FixResult, Loss, PipelineEvent,
    Score, StrategyId,
};
use footagefix_core::repair::ReferenceSource;
use footagefix_core::volume;
use serde::Serialize;

use super::{AppError, AppResult, file_name};

/// The issue form that asks for one broken file and one healthy clip from the same camera.
pub const SAMPLES_ISSUE_URL: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/issues/new?template=broken-sample.yml"
);

/// File extensions a dropped folder is searched for.
const VIDEO_EXTENSIONS: [&str; 15] = [
    "dat", "mp4", "mov", "m4v", "insv", "lrv", "lrf", "3gp", "mts", "m2ts", "mxf", "avi", "rsv",
    "mdt", "braw",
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
}

/// One preview frame.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    /// "Middle" or "End".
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
    /// "full", "mostly" or "partly".
    pub level: &'static str,
    /// "Fully recovered", "Mostly recovered (the last 2.0 s were never saved)", ...
    pub label: String,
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
    /// For a failure: the error to show.
    pub error: Option<AppError>,
    /// The whole engine report, for "Copy details".
    pub details: String,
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
    /// Short tags ("Cut off before saving", "A clip helps").
    pub tags: Vec<String>,
    /// The camera or maker the engine recognised ("Canon EOS R5 Mark II", "GoPro camera").
    pub camera: Option<String>,
    /// "HEVC 3840 × 2160, 59.94 fps".
    pub video: Option<String>,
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
    let mdat_empty = d
        .mp4
        .as_ref()
        .and_then(|m| m.mdat.as_ref())
        .is_some_and(|m| m.payload_in_file == 0);
    if view.unsupported.is_some() {
        tags.push("Format not supported".to_string());
    } else if mdat_empty {
        tags.push("No recording data".to_string());
    } else {
        let tag = match d.verdict.kind {
            VerdictKind::Healthy => "Healthy",
            VerdictKind::HealthyButHard => "Healthy, hard to play",
            VerdictKind::MissingIndex => "Cut off before saving",
            VerdictKind::Truncated => "Incomplete copy",
            VerdictKind::DamagedIndex => "Bad index",
            VerdictKind::DamagedData => "Damage mid-file",
            VerdictKind::Empty => "Empty file",
            VerdictKind::NotAVideo => "Not a video",
            VerdictKind::CardImage => "Card image",
            VerdictKind::Unsupported => "Format not supported",
        };
        tags.push(tag.to_string());
        if d.container == Container::Headerless || d.head_zero_bytes > 0 {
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
    Ok(JobDiagnosis {
        camera: d.camera.clone(),
        view,
        tags,
        video,
    })
}

/// Plain name of a method.
pub fn method_label(s: StrategyId) -> &'static str {
    match s {
        StrategyId::Remux => "Fix the file's table of contents",
        StrategyId::CanonRepi => "Rebuild from Canon's backup index",
        StrategyId::BuiltinProfile => "Rebuild with built-in Canon camera settings",
        StrategyId::GenericScan => "Find every frame and rebuild the file",
        StrategyId::CardCarve => "Search the card image for recordings",
        StrategyId::Salvage => "Keep the parts that play",
    }
}

/// The plain name of a format FootageFix cannot repair yet, if the file is one.
fn unsupported_format(d: &Diagnosis) -> Option<(String, &'static str)> {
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
        Container::RawH264 | Container::RawHevc => ("raw video stream", "some drones and apps"),
        _ => {
            let raw = d.mp4.as_ref().is_some_and(|m| {
                m.tracks
                    .iter()
                    .any(|t| matches!(&t.codec.0, b"aprn" | b"aprh"))
            });
            if raw {
                ("Apple ProRes RAW", "Atomos recorders and some cameras")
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

    let unsupported = unsupported_format(d).map(|(fmt_name, used_by)| Unsupported {
        message: if used_by == "this file" {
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

    let mdat_empty = d
        .mp4
        .as_ref()
        .and_then(|m| m.mdat.as_ref())
        .is_some_and(|m| m.payload_in_file == 0);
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
                "This file looks healthy. It should play as it is.".to_string(),
                "Nothing needs repairing. If it still won't play, try another player, such as VLC."
                    .to_string(),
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
                let headline = if mdat_empty {
                    "This file has a header but none of the recording's data.".to_string()
                } else if d.container == Container::Headerless || d.head_zero_bytes > 0 {
                    "The start of this file is missing or blank, so players can't open it."
                        .to_string()
                } else {
                    match kind {
                        VerdictKind::MissingIndex => {
                            format!("This recording was cut off before {what} finished saving it.")
                        }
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
                let explanation = if mdat_empty {
                    "The recording is not in this file, so there is nothing to rebuild.".to_string()
                } else if can_repair {
                    match kind {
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
    }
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

/// A free output path: `<dir>/<stem>_repaired.MP4`, then `<stem>_repaired (2).MP4`, ... `dir`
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
    (1..)
        .map(|n| {
            let name = if n == 1 {
                format!("{stem}_repaired.MP4")
            } else {
                format!("{stem}_repaired ({n}).MP4")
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
pub fn fix_file(
    input: &Path,
    clip: Option<&Path>,
    output: &Path,
    cancel: Arc<AtomicBool>,
    want_previews: bool,
    on_progress: &mut dyn FnMut(FixProgress),
) -> AppResult<FixOutcome> {
    preflight(input, output)?;
    let opts = FixOptions {
        output: Some(output.to_path_buf()),
        out_dir: Some(volume::parent_dir(output)),
        reference: clip.map(|c| ReferenceSource::File(c.to_path_buf())),
        overwrite: false,
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let report = pipeline::fix(input, &opts, &mut |ev| forward(ev, on_progress))
        .map_err(|e| map_error_for(e, input))?;
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(o) = &report.output {
            let _ = std::fs::remove_file(o);
        }
        return Err(AppError::cancelled());
    }
    let mut outcome = outcome(&report);
    if !want_previews {
        return Ok(outcome);
    }
    if let (Some(out), Some(secs)) = (&outcome.output, outcome.recovered_seconds) {
        on_progress(FixProgress::Previews);
        outcome.previews = previews(out, secs, outcome.video_frames);
    }
    Ok(outcome)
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
                unit: if stage == "analyzing_video" {
                    "frames"
                } else {
                    "bytes"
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
    if !m.contains("audio track could not be rebuilt") && !m.contains("video tracks") {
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
                        format!("Score {} of 1000", score.total)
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
    let headline = r.summary.first().cloned().unwrap_or_default();

    match r.result {
        FixResult::NothingToRepair => {
            return FixOutcome {
                result: "healthy",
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
                error: None,
                details,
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
                error: Some(err),
                details,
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
    let decode_errors = score.and_then(|s| s.decode.as_ref()).map(|d| d.errors);
    let quality = Some(quality(
        recovered,
        expected,
        &lost,
        &left_out,
        decode_errors,
        score,
    ));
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
        error: None,
        details,
    }
}

/// The plain quality label: "Fully recovered", "Mostly recovered (…)" or "Partly recovered".
pub fn quality(
    recovered: f64,
    expected: Option<f64>,
    lost: &[LostView],
    left_out: &[String],
    decode_errors: Option<u32>,
    score: Option<&Score>,
) -> Quality {
    let expected = expected.unwrap_or(recovered).max(recovered).max(1e-6);
    let held: f64 = lost
        .iter()
        .filter(|l| l.held)
        .filter_map(|l| l.seconds)
        .sum();
    let good = ((recovered - held) / expected).clamp(0.0, 1.0);
    // The engine's own tolerance for an estimate (`FixReport::from_run`): a gap under 2 % or 1 s
    // is not reported as a loss, so it does not count against "Fully recovered".
    let whole = recovered - held >= expected - (expected * 0.02).max(1.0);
    let total = score.map_or(0, |s| s.total);
    let errors = decode_errors.unwrap_or(0);
    if lost.is_empty() && left_out.is_empty() && errors == 0 && whole && total >= 900 {
        return Quality {
            level: "full",
            label: "Fully recovered".into(),
        };
    }
    // The main thing missing, for the label.
    let tail = lost.iter().find(|l| !l.held && l.seconds.is_some());
    let held_loss = lost.iter().find(|l| l.held);
    let reason = if let Some(t) = tail {
        format!(
            "the last {} {} never saved",
            short_clock(t.seconds.unwrap_or(0.0)),
            if t.seconds.unwrap_or(0.0) == 1.0 {
                "was"
            } else {
                "were"
            }
        )
    } else if let Some(h) = held_loss {
        format!(
            "{} of damaged video skipped",
            short_clock(h.seconds.unwrap_or(0.0))
        )
    } else if let Some(l) = left_out.first() {
        if l.starts_with("Spatial") {
            "spatial audio left out".into()
        } else {
            "one track left out".into()
        }
    } else if errors > 0 {
        "a few frames may show glitches".into()
    } else if !lost.is_empty() {
        "a few short gaps in the sound".into()
    } else if let Some(r) = score.and_then(weakest_part) {
        r.into()
    } else {
        format!(
            "about {} of {}",
            short_clock(recovered),
            short_clock(expected)
        )
    };
    if good >= 0.9 && total >= 800 {
        Quality {
            level: "mostly",
            label: format!("Mostly recovered ({reason})"),
        }
    } else {
        Quality {
            level: "partly",
            label: format!("Partly recovered ({reason})"),
        }
    }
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

/// Frames from the middle and the end of the repaired file, as JPEG data URLs. Uses the
/// bundled ffmpeg; a frame that cannot be extracted is `None`.
pub fn previews(output: &Path, seconds: f64, frames: Option<u64>) -> Vec<Preview> {
    let frame = match frames {
        Some(f) if f > 0 && seconds > 0.0 => seconds / f as f64,
        _ => 1.0 / 30.0,
    };
    let middle = (seconds / 2.0).max(0.0);
    // The last frame's start, then a little earlier if that frame does not come out.
    let end_tries = [
        (seconds - frame * 1.5).max(0.0),
        (seconds - 0.5).max(0.0),
        (seconds - 2.0).max(0.0),
    ];
    let end = end_tries
        .iter()
        .find_map(|&t| extract_frame(output, t).map(|img| (t, img)));
    vec![
        Preview {
            label: "Middle",
            at_seconds: middle,
            image: extract_frame(output, middle),
        },
        Preview {
            label: "End",
            at_seconds: end.as_ref().map_or(end_tries[0], |e| e.0),
            image: end.map(|e| e.1),
        },
    ]
}

/// One frame at `at` seconds, scaled to [`PREVIEW_WIDTH`], as a `data:image/jpeg` URL.
fn extract_frame(path: &Path, at: f64) -> Option<String> {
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
    Some(format!("data:image/jpeg;base64,{}", base64(&out.stdout)))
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
        }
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
        assert!(
            q.label.contains("1.0 s of damaged video skipped"),
            "{}",
            q.label
        );
        let tail = [lost(2.0, false)];
        let q = quality(18.0, Some(20.0), &tail, &[], Some(0), None);
        assert!(
            q.label.contains("the last 2.0 s were never saved"),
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
