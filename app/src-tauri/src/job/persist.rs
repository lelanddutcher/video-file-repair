//! The job on disk, so an unfinished job comes back after a crash or a restart.
//!
//! **Why JSON files and not SQLite.** There is one job, and the rule is simple: the whole job
//! file is rewritten after a change, at most twice a second. Each write goes to a temporary
//! file that is flushed to disk and then renamed over the old one. A rename is atomic, so a
//! crash leaves either the old file or the new one, never half of one. At 10,000 files the job
//! file is about 4 MB and takes milliseconds to write. JSON needs no C library (SQLite would
//! add one to build for macOS and Windows), and a person can read the file when something goes
//! wrong. If a history of jobs arrives (P2), SQLite becomes the better fit.
//!
//! Layout, in the app's data folder:
//!
//! - `job/job.json`: the job ([`Saved`]): roots, clips, and one record per file.
//! - `job/files/<id>.json`: the inspector's detail for one file (diagnosis, result, log),
//!   written once when the diagnosis or the repair finishes. Kept apart so the job file stays
//!   small.
//! - `job/moving.json`: the one file that is on its way to another drive ([`InFlight`]). There only
//!   while it is copied, so after a start it names the file whose move was cut off.
//! - `settings.json` (in the config folder): the person's settings.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use job_protocol::{FileDetail, FileId, Settings};
use serde::{Deserialize, Serialize};

use super::FileRec;
use super::moving::InFlight;

/// The format version of `job.json`. A file with another version is ignored.
pub const VERSION: u32 = 1;

/// Everything about a job that must survive a restart.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub version: u32,
    pub roots: Vec<PathBuf>,
    /// Every folder walk finished.
    pub walked: bool,
    /// Camera group → healthy clip.
    pub clips: BTreeMap<String, PathBuf>,
    /// A repair has run in this job.
    pub ran: bool,
    pub next_id: FileId,
    pub files: Vec<FileRec>,
    /// The job repairs files as they are found. A job saved before this existed keeps the
    /// old manual behaviour.
    #[serde(default)]
    pub auto_repair: bool,
    #[serde(default)]
    pub on_card: bool,
    /// Folders that damaged files were moved to ([`super::moving`]).
    #[serde(default)]
    pub move_folders: BTreeSet<PathBuf>,
}

/// [`Saved`] with borrowed parts, so a save does not copy the job.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedRef<'a> {
    pub version: u32,
    pub roots: &'a [PathBuf],
    pub walked: bool,
    pub clips: &'a BTreeMap<String, PathBuf>,
    pub ran: bool,
    pub next_id: FileId,
    pub files: Vec<&'a FileRec>,
    pub auto_repair: bool,
    pub on_card: bool,
    pub move_folders: &'a BTreeSet<PathBuf>,
}

/// Writes `bytes` to `file` through a temporary file and a rename.
pub fn write_atomic(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, file)
}

pub fn job_file(dir: &Path) -> PathBuf {
    dir.join("job.json")
}

fn detail_file(dir: &Path, id: FileId) -> PathBuf {
    dir.join("files").join(format!("{id}.json"))
}

/// Reads the saved job. A missing, broken or other-version file gives `None`.
pub fn load(dir: &Path) -> Option<Saved> {
    let bytes = std::fs::read(job_file(dir)).ok()?;
    let saved: Saved = serde_json::from_slice(&bytes).ok()?;
    (saved.version == VERSION).then_some(saved)
}

pub fn save_detail(dir: &Path, d: &FileDetail) {
    if let Ok(bytes) = serde_json::to_vec(d) {
        let _ = write_atomic(&detail_file(dir, d.id), &bytes);
    }
}

pub fn load_detail(dir: &Path, id: FileId) -> Option<FileDetail> {
    let bytes = std::fs::read(detail_file(dir, id)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn flight_file(dir: &Path) -> PathBuf {
    dir.join("moving.json")
}

/// Notes the file that is about to be copied. Without the note a crash leaves two whole files, and
/// nothing is deleted at the next start: so an error here is no reason to stop.
pub fn note_flight(dir: &Path, f: &InFlight) {
    if let Ok(bytes) = serde_json::to_vec(f) {
        let _ = write_atomic(&flight_file(dir), &bytes);
    }
}

pub fn load_flight(dir: &Path) -> Option<InFlight> {
    serde_json::from_slice(&std::fs::read(flight_file(dir)).ok()?).ok()
}

pub fn clear_flight(dir: &Path) {
    let _ = std::fs::remove_file(flight_file(dir));
}

/// Deletes the saved job and its details (a new job).
pub fn clear(dir: &Path) {
    clear_flight(dir);
    let _ = std::fs::remove_file(job_file(dir));
    let _ = std::fs::remove_dir_all(dir.join("files"));
}

/// The settings file. A missing or broken file gives the defaults.
pub fn load_settings(file: &Path) -> Settings {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_settings(file: &Path, s: &Settings) -> std::io::Result<()> {
    write_atomic(file, &serde_json::to_vec_pretty(s)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_tolerate_damage() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cfg/settings.json");
        assert_eq!(load_settings(&file), Settings::default());
        let s = Settings {
            repairs_at_once: 3,
            folder: Some("/x".into()),
            ..Settings::default()
        };
        save_settings(&file, &s).unwrap();
        assert_eq!(load_settings(&file), s);
        std::fs::write(&file, b"{ not json").unwrap();
        assert_eq!(load_settings(&file), Settings::default());
    }

    #[test]
    fn a_broken_job_file_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).is_none());
        std::fs::write(job_file(dir.path()), b"{\"version\":1,").unwrap();
        assert!(load(dir.path()).is_none());
        std::fs::write(job_file(dir.path()), b"{\"version\":99}").unwrap();
        assert!(load(dir.path()).is_none());
    }
}
