//! Results of other repair methods, kept so a person can compare them with the one FootageFix
//! chose, and keep the one they want.
//!
//! A repair tries more methods only while none recovered everything. The losers that passed the
//! checks wait in a hidden folder beside the output ([`DIR`], on the same drive, so keeping one is
//! a rename). They are temporary: a new repair of the file, "New job" and closing the app
//! delete them, and so does the next start after a crash. They are never written to a camera
//! card, because outputs never are.

use std::path::{Path, PathBuf};

use footagefix_core::volume;
use job_protocol::{FileDetail, FileRow};
use serde::{Deserialize, Serialize};

/// The hidden folder's name. Folder walks skip names that start with a dot.
pub const DIR: &str = ".footagefix-compare";
/// Other results are kept only while the drive has this much room left, beyond the file itself.
const ROOM: u64 = 5 << 30;

/// Another method's result: its file, and what the file's row and inspector say if it is kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Other {
    pub path: PathBuf,
    pub row: FileRow,
    pub detail: FileDetail,
}

/// Where the other results of a repair to `output` go, or `None` when the drive is nearly full.
pub fn dir_for(output: &Path, size: u64) -> Option<PathBuf> {
    let dir = volume::parent_dir(output);
    let free = volume::volume_info(&dir).free_bytes;
    // The losers and the winner exist at once during every repair; keeping them only leaves
    // them there longer.
    (free.is_none_or(|f| f > size.saturating_mul(2).saturating_add(ROOM))).then(|| dir.join(DIR))
}

/// Deletes one other result, and the folder once it is empty. Touches nothing outside [`DIR`].
pub fn delete(path: &Path) {
    let Some(dir) = path.parent() else { return };
    if dir.file_name().is_none_or(|n| n != DIR) {
        return;
    }
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir(dir); // fails while other files are in it
}

/// Puts `other` in the place of `output`, and `output` in the place of `other`. On an error both
/// files are where they were.
pub fn swap(output: &Path, other: &Path) -> std::io::Result<()> {
    if !other.is_file() {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    let aside = other.with_extension("swap");
    std::fs::rename(output, &aside)?;
    if let Err(e) = std::fs::rename(other, output) {
        let _ = std::fs::rename(&aside, output);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&aside, other) {
        // Back to the start, so no file is lost under a name nobody knows.
        let _ = std::fs::rename(output, other);
        let _ = std::fs::rename(&aside, output);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapping_exchanges_the_files_and_an_error_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("A_repaired.mp4");
        let dir = d.path().join(DIR);
        std::fs::create_dir(&dir).unwrap();
        let other = dir.join("A_repaired.remux.mp4");
        std::fs::write(&out, "chosen").unwrap();
        std::fs::write(&other, "other").unwrap();
        swap(&out, &other).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"other");
        assert_eq!(std::fs::read(&other).unwrap(), b"chosen");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        assert!(swap(&out, &dir.join("gone.mp4")).is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"other");

        delete(&other);
        assert!(!dir.exists());
        // Never a file outside the hidden folder.
        delete(&out);
        assert!(out.exists());
    }
}
