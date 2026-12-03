//! Error type shared by the whole crate.
//!
//! Every error has two texts:
//!
//! - `Display` (`to_string()`) is the **technical detail**: exact paths, byte offsets, codec
//!   names. It goes into logs, bug reports and behind a "Details" button.
//! - [`Error::user_message`] is the **plain-words message**: a title, what happened and what to
//!   do next, with no format jargon. The CLI and the desktop app both show this one first.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Where people report cameras that do not work yet.
pub const ISSUES_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues");

/// The issue form for recordings FootageFix cannot read yet, in the repository's
/// `.github/ISSUE_TEMPLATE` folder.
pub const LAYOUT_ISSUE_TEMPLATE: &str = ".github/ISSUE_TEMPLATE/unreadable-recording.yml";

/// Opens a new issue with [`LAYOUT_ISSUE_TEMPLATE`] filled in.
pub const LAYOUT_ISSUE_URL: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/issues/new?template=unreadable-recording.yml"
);

/// What to do when only overridable checks turned a clip away.
const USE_ANYWAY: &str = "If you are sure this clip was recorded on the same camera in the same \
     mode, use it anyway: footagefix fix --reference <clip> --use-anyway. FootageFix still \
     checks every frame against the clip, and the score drops if the sound and picture lengths \
     disagree.";
/// [`USE_ANYWAY`], plus a request to report the fault.
const USE_ANYWAY_REPORT: &str = "If you are sure one of these clips was recorded on the same \
     camera in the same mode, use it anyway: footagefix fix --reference <clip> --use-anyway. \
     FootageFix still checks every frame against it. Please also report this (Copy details, \
     then a GitHub issue) so FootageFix can learn this mode.";

/// Why a candidate reference (a clip or a built-in profile) does not fit a `.DAT`.
///
/// `user` is one plain sentence for the screen. `detail` is the technical reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reason {
    pub user: String,
    pub detail: String,
    /// True when the fault is FootageFix's, not the candidate's: the candidate's settings fit, but
    /// the engine could not follow this `.DAT`'s layout. Another clip would not help.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub engine: bool,
    /// True when the check can be wrong about a real clip (a frame rate or recording-mode
    /// comparison) and the person may use the clip anyway. Every frame is still checked
    /// against the clip's settings.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overridable: bool,
}

impl Reason {
    pub fn new(user: impl Into<String>, detail: impl Into<String>) -> Self {
        Reason {
            user: user.into(),
            detail: detail.into(),
            engine: false,
            overridable: false,
        }
    }

    /// A reason the person may override (see [`Reason::overridable`]).
    pub fn overridable(user: impl Into<String>, detail: impl Into<String>) -> Self {
        Reason {
            overridable: true,
            ..Reason::new(user, detail)
        }
    }

    /// A reason that is FootageFix's fault (see [`Reason::engine`]).
    pub fn engine(user: impl Into<String>, detail: impl Into<String>) -> Self {
        Reason {
            engine: true,
            ..Reason::new(user, detail)
        }
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// An error in plain words, ready to show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UserMessage {
    /// Stable code, for example `empty_dat` or `no_profile`.
    pub kind: &'static str,
    pub title: String,
    /// What happened.
    pub message: String,
    /// What to do now.
    pub next_step: String,
    /// Specific plain reasons, for example why each clip was skipped (at most 8).
    pub reasons: Vec<String>,
}

/// Result alias used across the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can stop an inspection or a repair.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The operating system refused a read or write.
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    /// The `.DAT` file does not contain a usable Canon recovery index.
    #[error("{0}")]
    NotADat(String),

    /// The reference clip is not a readable MP4.
    #[error("the reference clip {path} cannot be used: {reason}")]
    BadReference { path: PathBuf, reason: String },

    /// The reference clip is a valid MP4 but was recorded with different settings.
    #[error(
        "the reference clip {path} does not match this .DAT:\n{}\nPick a healthy clip recorded on the same camera with the same resolution, frame rate, codec and audio settings.",
        .reasons.iter().map(|r| format!("  - {r}")).collect::<Vec<_>>().join("\n")
    )]
    Incompatible { path: PathBuf, reasons: Vec<Reason> },

    /// No file in a reference folder matched.
    #[error(
        "no compatible reference clip found in {}.\n{}",
        .dir.display(),
        .tried.iter().map(|(p, r)| format!("  - {}: {r}", p.display())).collect::<Vec<_>>().join("\n")
    )]
    NoReference {
        dir: PathBuf,
        tried: Vec<(PathBuf, Reason)>,
    },

    /// The `.DAT` is empty, or holds only zero bytes.
    #[error(
        "{} holds no recording data ({detail}): the data isn't in this file. The card's file \
         table points at empty space. Search the card (or an image of it) for the recording \
         with `footagefix scan` (in the app: \"Recover from a memory card\"); it only reads the card. \
         If that finds nothing, try PhotoRec (free, https://www.cgsecurity.org) and run footagefix \
         on the .DAT or .MP4 pieces it finds.",
        .path.display()
    )]
    EmptyDat { path: PathBuf, detail: String },

    /// The file is not a Canon camera recording.
    #[error("this isn't a Canon camera file: {0}")]
    NotCanon(String),

    /// A Canon recording that this version cannot repair.
    #[error("{0}")]
    Unsupported(String),

    /// No built-in profile fits and no reference was given.
    #[error(
        "no built-in profile fits this .DAT ({summary}).\n{}\nPass --reference with a healthy MP4 \
         recorded on the same camera with the same resolution, frame rate and codec.",
        .tried.iter().map(|(p, r)| format!("  - {p}: {r}")).collect::<Vec<_>>().join("\n")
    )]
    NoProfile {
        summary: String,
        /// The recording in plain words, for example `Canon EOS R5 Mark II, 4K 119.88p`.
        camera: String,
        tried: Vec<(String, String)>,
    },

    /// Several built-in profiles fit and they would decode differently.
    #[error(
        "several built-in profiles fit this .DAT ({summary}) and the frames alone cannot tell \
         them apart:\n{}\nPass --reference with a healthy clip from the same camera and mode.",
        .candidates.iter().map(|c| format!("  - {c}")).collect::<Vec<_>>().join("\n")
    )]
    AmbiguousProfile {
        summary: String,
        camera: String,
        candidates: Vec<String>,
    },

    /// The output already exists and the caller did not allow overwriting it.
    #[error("{0} already exists. Choose another output name, or pass --force to replace it.")]
    OutputExists(PathBuf),

    /// The output path is the input path.
    #[error("the output path is the same file as the input. The input is never modified.")]
    OutputIsInput,

    /// The file given as the healthy clip is something else (a photo, the `.DAT` itself...).
    #[error("{} cannot be the reference clip: it is {what}", .path.display())]
    NotAClip { path: PathBuf, what: String },

    /// The `.DAT` is really a finished, playable MP4 (renamed, or copied under the wrong name).
    #[error(
        "{} is already a complete MP4 ({detail}); it does not need repairing. Rename it to .MP4 \
         or open it directly.",
        .path.display()
    )]
    AlreadyPlayable { path: PathBuf, detail: String },

    /// The `.DAT` has a recovery index but not one complete video frame.
    #[error("{} holds no complete video frame: {detail}", .path.display())]
    NoFrames { path: PathBuf, detail: String },

    /// The output volume cannot hold a file this large (FAT32: 4 GiB - 1 byte).
    #[error(
        "the repaired file would be {size} bytes, but {} is on a {fs} volume, which cannot hold \
         files larger than {limit} bytes",
        .dir.display()
    )]
    FileTooLargeForVolume {
        dir: PathBuf,
        fs: String,
        size: u64,
        limit: u64,
    },

    /// Not enough free space for the output.
    #[error("the repaired file needs {need} bytes but {} has only {free} bytes free", .dir.display())]
    NotEnoughSpace { dir: PathBuf, need: u64, free: u64 },

    /// The output folder does not exist or cannot be written.
    #[error("cannot write to the folder {}: {source}", .dir.display())]
    OutputNotWritable {
        dir: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// So much of the `.DAT` could not be read that the card is probably gone or dead.
    #[error(
        "{unreadable} of {total} bytes could not be read (last error at byte {last_offset}: \
         {source}); stopped, because a result this incomplete would not be useful"
    )]
    TooMuchUnreadable {
        unreadable: u64,
        total: u64,
        last_offset: u64,
        #[source]
        source: std::io::Error,
    },

    /// The settings fit, but FootageFix cannot follow how this recording is laid out. Not the
    /// reference's fault: choosing another clip does not help.
    #[error(
        "this .DAT's layout is not supported yet: {detail}. The decoder settings fit; the \
         sample layout could not be followed. Please report it: {}",
        LAYOUT_ISSUE_URL
    )]
    LayoutNotSupported { detail: String },

    /// The caller asked to stop.
    #[error("cancelled")]
    Cancelled,
}

impl Error {
    /// The clips this error turned away only with checks that can be wrong about a real clip
    /// (frame rate, recording mode, padding; [`Reason::overridable`]). The person may use one
    /// anyway ("Use this clip anyway"). Empty when any other check, for example the codec or
    /// a frame header, turned a clip away.
    pub fn use_anyway_clips(&self) -> Vec<PathBuf> {
        match self {
            Error::Incompatible { path, reasons }
                if !reasons.is_empty() && reasons.iter().all(|r| r.overridable) =>
            {
                vec![path.clone()]
            }
            Error::NoReference { tried, .. } => tried
                .iter()
                .filter(|(_, r)| r.overridable)
                .map(|(p, _)| p.clone())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Wraps an I/O error with a short description of what was being done.
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Error::Io {
            context: context.into(),
            source,
        }
    }

    /// [`Error::user_message`] worded for the kind of file the user gave: `kind` is its format
    /// in capitals (`MP4`, `MOV`, `INSV`). The messages are written for Canon `.DAT` files;
    /// for any other file they name that file's format instead. `None` or `DAT` keeps them.
    pub fn user_message_for(&self, kind: Option<&str>) -> UserMessage {
        let mut m = self.user_message();
        let Some(k) = kind.filter(|k| !k.eq_ignore_ascii_case("dat")) else {
            return m;
        };
        let fix = |s: &str| -> String {
            s.replace("This camera's .DAT can't", &format!("This {k} file can't"))
                .replace("this .DAT file", &format!("this {k} file"))
                .replace("the .DAT file", &format!("the {k} file"))
                .replace("This .DAT file", &format!("This {k} file"))
                .replace("this .DAT", &format!("this {k} file"))
                .replace("the .DAT", &format!("the {k} file"))
                .replace("This .DAT", &format!("This {k} file"))
                .replace("in a .DAT", &format!("in a {k} file"))
                .replace("in .DAT", &format!("in {k} files"))
        };
        m.title = fix(&m.title);
        m.message = fix(&m.message);
        m.next_step = fix(&m.next_step);
        for r in &mut m.reasons {
            *r = fix(r);
        }
        m
    }

    /// The error in plain words: title, message, next step. The technical text stays in
    /// `to_string()`.
    pub fn user_message(&self) -> UserMessage {
        let msg = |kind, title: &str, message: String, next: &str| UserMessage {
            kind,
            title: title.into(),
            message,
            next_step: next.into(),
            reasons: Vec::new(),
        };
        match self {
            Error::Io { context, source } => {
                let reading = context.starts_with("cannot open")
                    || context.starts_with("cannot read")
                    || context.contains("the recording");
                if reading
                    && matches!(
                        source.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::ReadOnlyFilesystem
                    )
                {
                    msg(
                        "input_unreadable",
                        "FootageFix can't open this file",
                        "The system did not let FootageFix read it.".into(),
                        "Check that the file opens in Finder or Explorer. On a Mac, allow \
                         FootageFix in System Settings > Privacy & Security > Files and Folders.",
                    )
                } else {
                    io_message(source)
                }
            }
            Error::NotADat(_) => msg(
                "not_a_dat",
                "This file can't be repaired",
                "It doesn't contain the recovery index that Canon cameras write into a .DAT \
                 file while they record."
                    .into(),
                "Check that it is the .DAT file from a Canon camera card.",
            ),
            Error::BadReference { path, .. } => msg(
                "bad_reference",
                "The healthy clip can't be read",
                format!(
                    "{} can't be opened as a video. It may be damaged or still copying.",
                    file_name(path)
                ),
                "Choose a clip that plays normally, recorded on the same camera.",
            ),
            Error::Incompatible { path, reasons } => UserMessage {
                reasons: reasons.iter().map(|r| r.user.clone()).collect(),
                ..msg(
                    "incompatible_reference",
                    "The clip doesn't match this .DAT",
                    format!(
                        "{} was recorded with different settings than this .DAT.",
                        file_name(path)
                    ),
                    if !reasons.is_empty() && reasons.iter().all(|r| r.overridable) {
                        USE_ANYWAY
                    } else {
                        "Choose a clip recorded on the same camera with the same resolution, \
                         frame rate and sound settings. Or repair without a clip: FootageFix then \
                         uses its built-in settings."
                    },
                )
            },
            Error::NoReference { dir, tried } => UserMessage {
                reasons: tried
                    .iter()
                    .take(8)
                    .map(|(p, r)| format!("{}: {}", file_name(p), r.user))
                    .collect(),
                ..if tried.is_empty() {
                    msg(
                        "no_reference_found",
                        "No matching clip found",
                        format!("There are no .MP4 clips in {}.", dir.display()),
                        "Choose a clip recorded on the same camera with the same resolution, \
                         frame rate and sound settings.",
                    )
                } else {
                    // The person gave clips; asking for "a healthy clip" again would be wrong.
                    msg(
                        "no_reference_found",
                        "None of your clips passed FootageFix's check",
                        format!(
                            "FootageFix checked {} clip(s) in {} and turned each one away. If they \
                             were recorded in the same mode as this .DAT, this may be a fault in \
                             FootageFix, not in your clips.",
                            tried.len(),
                            dir.display()
                        ),
                        if tried.iter().any(|(_, r)| r.overridable) {
                            USE_ANYWAY_REPORT
                        } else {
                            "Choose a clip recorded on the same camera with the same resolution, \
                             frame rate and sound settings. If you are sure these clips match, \
                             please report it (Copy details, then a GitHub issue)."
                        },
                    )
                }
            },
            Error::EmptyDat { path, detail } => msg(
                "empty_dat",
                "This .DAT file is empty",
                format!(
                    "{} holds no recording data ({detail}). The camera created the file, but \
                     the video was never saved into it, so there is nothing to rebuild here.",
                    file_name(path)
                ),
                "The video may still be on the card. Stop using the card and do not format \
                 it. Let FootageFix search the card for the recording: in the FootageFix app, choose \
                 \"Recover from a memory card\"; on the command line, run `footagefix scan` on the \
                 card or an image of it. Both only read the card. If FootageFix finds nothing, a \
                 general recovery tool such as PhotoRec (free, https://www.cgsecurity.org) may \
                 still help.",
            ),
            Error::NotCanon(what) => msg(
                "not_canon",
                "This isn't a Canon camera .DAT",
                format!("This file is not a recording from a Canon camera: {what}"),
                "FootageFix only repairs the .DAT files that Canon cameras leave when a recording \
                 is cut off.",
            ),
            Error::Unsupported(what) => msg(
                "unsupported",
                "This camera's .DAT can't be repaired yet",
                capitalize(what),
                &format!(
                    "Keep the .DAT file unchanged. Please share a sample in a GitHub issue \
                     ({ISSUES_URL}) so a later version of FootageFix can support this camera."
                ),
            ),
            Error::NoProfile { camera, .. } => msg(
                "no_profile",
                "No built-in settings fit this recording",
                format!(
                    "FootageFix has no built-in settings for this recording ({camera}). It needs \
                     one clip that plays normally, so it can copy the settings from it."
                ),
                "Choose a clip recorded on the same camera with the same resolution, frame \
                 rate and sound settings. A clip shot just before or after this one is best.",
            ),
            Error::AmbiguousProfile { camera, .. } => msg(
                "ambiguous_profile",
                "FootageFix needs a healthy clip to be sure",
                format!(
                    "More than one set of built-in settings fits this recording ({camera}), and \
                     the video alone can't tell which one is right."
                ),
                "Choose a clip that plays normally, recorded on the same camera with the same \
                 settings.",
            ),
            Error::OutputExists(path) => msg(
                "output_exists",
                "A file with that name already exists",
                format!(
                    "{} already exists. FootageFix never replaces files.",
                    path.display()
                ),
                "Choose another name or folder for the repaired video.",
            ),
            Error::OutputIsInput => msg(
                "output_is_input",
                "That would overwrite the original",
                "The save location is the .DAT file itself. The original is never changed.".into(),
                "Choose another name for the repaired video.",
            ),
            Error::NotAClip { path, what } => msg(
                "not_a_clip",
                "That file can't be the healthy clip",
                format!(
                    "{} is {what}. FootageFix needs a video clip that plays normally.",
                    file_name(path)
                ),
                "Choose an .MP4 clip that plays, recorded on the same camera with the same \
                 settings. Or repair without a clip: FootageFix then uses its built-in settings.",
            ),
            Error::AlreadyPlayable { path, .. } => msg(
                "already_playable",
                "This file already plays",
                format!(
                    "{} is a complete video file, not a broken recording. Only its name ends in \
                     .DAT.",
                    file_name(path)
                ),
                "Make a copy and give the copy a name that ends in .MP4, then open it in any \
                 video player. Nothing needs repairing.",
            ),
            Error::NoFrames { path, .. } => msg(
                "no_frames",
                "No video was saved in this .DAT",
                format!(
                    "{} is a Canon recording, but it stopped before the first complete video \
                     frame was written, so there is no picture to recover.",
                    file_name(path)
                ),
                "If you expected a longer clip, the rest may still be on the card. Stop using \
                 the card and let FootageFix search it (\"Recover from a memory card\" in the app, \
                 `footagefix scan` on the command line). If that finds nothing, try PhotoRec (free, \
                 https://www.cgsecurity.org).",
            ),
            Error::FileTooLargeForVolume {
                dir,
                fs,
                size,
                limit,
            } => msg(
                "file_too_large_for_volume",
                "The save drive can't hold a file this big",
                format!(
                    "The repaired video will be {}, but the drive with {} uses {fs}, which \
                     can't store files larger than {}.",
                    gb(*size),
                    dir.display(),
                    if *limit == crate::volume::FAT_MAX_FILE {
                        "4 GB".to_string()
                    } else {
                        gb(*limit)
                    }
                ),
                "Save to another drive (your computer's internal drive, or one formatted as \
                 exFAT, APFS or NTFS).",
            ),
            Error::NotEnoughSpace { dir, need, free } => msg(
                "disk_full",
                "Not enough free space",
                format!(
                    "The repaired video needs about {} but {} has only {} free.",
                    gb(*need),
                    dir.display(),
                    gb(*free)
                ),
                "Free up space, or choose another drive to save to.",
            ),
            Error::OutputNotWritable { dir, source } => msg(
                "output_not_writable",
                "FootageFix can't save in that folder",
                format!(
                    "The folder {} {}.",
                    dir.display(),
                    match source.kind() {
                        std::io::ErrorKind::NotFound => "does not exist",
                        std::io::ErrorKind::ReadOnlyFilesystem =>
                            "is on a read-only drive (a locked card or a read-only share)",
                        _ => "can't be written to",
                    }
                ),
                "Choose another folder to save the repaired video, for example one on your \
                 computer's internal drive.",
            ),
            Error::TooMuchUnreadable { .. } => msg(
                "too_much_unreadable",
                "Too much of the card can't be read",
                "Large parts of the .DAT can't be read. The card or drive may have been removed, \
                 or it is failing."
                    .into(),
                "Reconnect the card and try again. If it still fails, make a full copy of the \
                 card with a recovery tool (such as ddrescue or PhotoRec), then repair the .DAT \
                 from that copy.",
            ),
            Error::LayoutNotSupported { .. } => msg(
                "layout_not_supported",
                "FootageFix can't read this recording yet",
                "The settings fit this .DAT, but the camera arranged the video inside it in a \
                 way FootageFix does not understand yet. This is a gap in FootageFix, not a problem \
                 with your clip: choosing another clip will not help."
                    .into(),
                &format!(
                    "Keep the .DAT file unchanged. Please report it so a later version can \
                     repair it: {LAYOUT_ISSUE_URL} (include the details below)."
                ),
            ),
            Error::Cancelled => msg(
                "cancelled",
                "Stopped",
                "The repair was stopped. No partial file was left behind.".into(),
                "Start the repair again when you are ready.",
            ),
        }
    }
}

fn gb(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{:.0} MB", (bytes as f64 / 1e6).ceil())
    }
}

/// `what` with a capital first letter and a full stop, so it reads as a sentence.
fn capitalize(what: &str) -> String {
    let mut c = what.trim().chars();
    let mut s: String = match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => return String::new(),
    };
    if !s.ends_with(['.', '!', '?', ')']) {
        s.push('.');
    }
    s
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Explains common disk and card errors in plain words.
pub fn io_message(source: &std::io::Error) -> UserMessage {
    use std::io::ErrorKind as K;
    let (kind, title, message, next): (&'static str, &str, &str, &str) = match source.kind() {
        K::NotFound => (
            "not_found",
            "File not found",
            "A file is missing. The card or drive may have been removed.",
            "Reconnect the card or drive, then add the file again.",
        ),
        // A network share or a USB drive that went to sleep (ETIMEDOUT, os error 60 on macOS).
        K::TimedOut => (
            "drive_timeout",
            "The drive did not answer",
            "Reading stopped because the drive did not answer in time. Network drives and USB \
             drives that go to sleep do this.",
            "Wake or reconnect the drive. FootageFix reads the file again when it can.",
        ),
        K::PermissionDenied | K::ReadOnlyFilesystem => (
            "permission_denied",
            "No permission",
            "FootageFix is not allowed to read or write here. A locked card or a read-only folder \
             causes this.",
            "Choose another folder to save to. On a Mac, check System Settings > Privacy & \
             Security > Files and Folders.",
        ),
        K::StorageFull => (
            "disk_full",
            "The disk is full",
            "The drive ran out of space while writing. The partial file was removed.",
            "Free up space, or choose another drive to save to.",
        ),
        K::FileTooLarge => (
            "file_too_large_for_volume",
            "The save drive can't hold a file this big",
            "The drive refused to make the file any larger. Drives formatted as FAT32 can't \
             store files of 4 GB or more.",
            "Save to another drive (your computer's internal drive, or one formatted as exFAT, \
             APFS or NTFS).",
        ),
        K::UnexpectedEof => (
            "read_error",
            "The file ended early",
            "The file is shorter than expected. It may still be copying.",
            "Wait until the copy is finished, then try again.",
        ),
        // EIO on macOS/Linux; ERROR_CRC, ERROR_READ_FAULT and friends on Windows.
        _ if crate::read_at::is_media_error(source) => (
            "read_error",
            "The card or disk reported a read error",
            "Part of the file could not be read from the card or disk.",
            "Copy the file to your computer's internal drive first (a card recovery tool can \
             help), then repair the copy.",
        ),
        _ => (
            "io",
            "A disk error stopped the job",
            "The operating system reported an error while reading or writing.",
            "Check that the card or drive is still connected and has free space, then try again.",
        ),
    };
    UserMessage {
        kind,
        title: title.into(),
        message: message.into(),
        next_step: next.into(),
        reasons: Vec::new(),
    }
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn every_disk_failure_has_a_short_plain_message() {
        use std::io::{Error as E, ErrorKind as K};
        let cases = [
            (
                Error::io("cannot write the output", E::from(K::StorageFull)),
                "disk_full",
            ),
            (
                Error::io("cannot create the output", E::from(K::ReadOnlyFilesystem)),
                "permission_denied",
            ),
            (
                Error::io("cannot open a.mp4", E::from(K::PermissionDenied)),
                "input_unreadable",
            ),
            (
                Error::io("cannot open a.mp4", E::from(K::NotFound)),
                "not_found",
            ),
        ];
        for (e, kind) in cases {
            let m = e.user_message();
            assert_eq!(m.kind, kind, "{e}");
            assert!(m.title.len() <= 48, "{}", m.title);
            assert!(m.message.split(". ").count() <= 2, "{}", m.message);
            assert!(!m.next_step.is_empty());
        }
        let full = Error::NotEnoughSpace {
            dir: "/Volumes/CARD".into(),
            need: 3_000_000_000,
            free: 1_000_000_000,
        };
        assert_eq!(full.user_message().kind, "disk_full");
    }

    #[test]
    fn messages_name_the_format_the_user_gave() {
        let e = Error::Unsupported("the scan found no video frames in the file".into());
        let m = e.user_message_for(Some("MP4"));
        assert_eq!(m.title, "This MP4 file can't be repaired yet");
        assert_eq!(m.message, "The scan found no video frames in the file.");
        assert!(!m.next_step.contains(".DAT"), "{}", m.next_step);
        assert_eq!(
            e.user_message_for(Some("DAT")).title,
            e.user_message().title
        );
        assert!(e.user_message().title.contains(".DAT"));
    }
}
