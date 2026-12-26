//! Where a repaired file goes.
//!
//! The person chooses in Settings: **next to the original** (the default) or **in one folder**.
//! The name is always `<name>_repaired.mp4`, then `<name>_repaired-2.mp4` and so on (`.mov`
//! for recordings whose sound or picture belongs in a MOV, such as AVCHD with uncompressed
//! sound); an existing file is never replaced.
//!
//! "Next to the original" falls back to a folder, with a one-line notice, when the original's
//! folder cannot take the file:
//!
//! - it is on a camera memory card (FootageFix never writes to a card it is rescuing: a failing
//!   card may lose more data, and the camera may reuse the space);
//! - it is read-only;
//! - its drive is FAT32 (or FAT16) and the file would be 4 GiB or larger;
//! - its drive lacks the space.
//!
//! The fallback folder is the folder chosen in Settings, or `Movies/FootageFix`
//! (`Videos/FootageFix` on Windows) in the person's home.
//!
//! This is the same rule as DATfix (`dat-file-repair`, `engine/output.rs`), on FootageFix's own
//! volume checks.

use std::path::{Path, PathBuf};

use footagefix_core::pipeline::rewrap;
use footagefix_core::volume::{self, VolumeInfo};
use job_protocol::{OutputMode, Settings};
use serde::Serialize;

use super::{AppError, AppResult, gb};

/// Folders a camera card has at its top.
const CARD_MARKERS: [&str; 4] = ["DCIM", "XFVC", "PRIVATE", "CONTENTS"];

/// Why the file does not go next to the original.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Fallback {
    MemoryCard,
    ReadOnly,
    FileTooLarge,
    NoSpace,
}

/// Where one repaired file goes.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputPlan {
    pub path: PathBuf,
    /// Set when the file goes to the fallback folder instead of next to the original.
    pub fallback: Option<Fallback>,
    /// One plain line for the page, set with `fallback`.
    pub notice: Option<String>,
}

/// Facts about a folder that decide whether a file can go there.
#[derive(Clone, Debug, Default)]
pub struct DirFacts {
    /// The folder exists and a new file can be created in it.
    pub writable: bool,
    /// The top folder of the camera card the folder is on, if it is on one.
    pub card_root: Option<PathBuf>,
    pub volume: VolumeInfo,
}

/// Reads [`DirFacts`] from the real file system. `writable` creates and deletes a small file.
pub fn dir_facts(dir: &Path) -> DirFacts {
    DirFacts {
        writable: volume::check_writable(dir).is_ok(),
        card_root: card_root(dir),
        volume: volume::volume_info(dir),
    }
}

/// Facts read without writing anything, for a folder on a camera card.
fn card_facts(dir: &Path) -> Option<DirFacts> {
    card_root(dir).map(|root| DirFacts {
        card_root: Some(root),
        ..DirFacts::default()
    })
}

/// True when `dir` holds a `DCIM`, `XFVC`, `PRIVATE` or `CONTENTS` folder. The name must match
/// exactly: on a case-insensitive disk, `/private` would otherwise read as `PRIVATE`.
pub fn has_card_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        CARD_MARKERS.contains(&name.as_ref()) && e.file_type().is_ok_and(|t| t.is_dir())
    })
}

/// The top folder of the camera card that holds `dir`: a drive's top folder (a mount point)
/// with a `DCIM`, `XFVC`, `PRIVATE` or `CONTENTS` folder in it. A copy of a card's folders on
/// a hard disk does not count, because its top folder is not the top of a drive.
pub fn card_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .take(6)
        .find(|d| has_card_marker(d))
        .filter(|d| is_drive_root(d))
        .map(Path::to_path_buf)
}

/// True when `dir` is the top folder of a drive.
pub fn is_drive_root(dir: &Path) -> bool {
    let Some(parent) = dir.parent() else {
        return true; // `E:\` or `/`
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(dir), std::fs::metadata(parent)) {
            (Ok(a), Ok(b)) => a.dev() != b.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        false
    }
}

/// Plans where the repaired copy of `input` goes. `size` is the expected output size (about
/// the input's size). `default_fallback` is used when the settings name no folder. `taken`
/// holds paths already promised to other files of the job.
pub fn plan_output(
    input: &Path,
    size: u64,
    settings: &Settings,
    default_fallback: &Path,
    taken: &dyn Fn(&Path) -> bool,
) -> AppResult<OutputPlan> {
    let chosen = settings.folder.as_ref().map(PathBuf::from);
    plan_output_with(input, size, settings, default_fallback, taken, &|d| {
        // The default fallback folder is made on first use; a chosen folder must exist.
        if d == default_fallback && chosen.is_none() {
            let _ = std::fs::create_dir_all(d);
        }
        // Never probe a camera card by writing to it.
        card_facts(d).unwrap_or_else(|| dir_facts(d))
    })
}

/// [`plan_output`] with the folder facts given (tests use made-up folders).
pub fn plan_output_with(
    input: &Path,
    size: u64,
    settings: &Settings,
    default_fallback: &Path,
    taken: &dyn Fn(&Path) -> bool,
    facts: &dyn Fn(&Path) -> DirFacts,
) -> AppResult<OutputPlan> {
    let source_dir = volume::parent_dir(input);
    let source_card = facts(&source_dir).card_root;
    let fallback_dir = settings
        .folder
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| default_fallback.to_path_buf());

    let (dir, fallback) = match settings.output {
        OutputMode::Folder => (fallback_dir, None),
        OutputMode::NextToOriginal => {
            let f = facts(&source_dir);
            match problem(&f, size) {
                None => (source_dir.clone(), None),
                Some(why) => (fallback_dir, Some(why)),
            }
        }
    };

    let f = facts(&dir);
    if f.card_root.is_some() && f.card_root == source_card {
        return Err(AppError::new(
            "output_on_card",
            "Choose a folder that is not on the memory card",
            format!(
                "{} is on the memory card the original is on. FootageFix never writes to the \
                 card it is rescuing.",
                dir.display()
            ),
            "Choose a folder on your computer's drive in Settings.",
        ));
    }
    if let Some(why) = problem(&f, size) {
        return Err(folder_error(&dir, why, size, &f.volume));
    }

    let path = unique_name(input, &dir, taken);
    let notice = fallback.map(|why| {
        let reason = match why {
            Fallback::MemoryCard => "the original is on a memory card",
            Fallback::ReadOnly => "the original's folder is read-only",
            Fallback::FileTooLarge => "the original's drive cannot hold files of 4 GB or more",
            Fallback::NoSpace => "the original's drive does not have enough free space",
        };
        format!("Saved in {} because {reason}.", dir.display())
    });
    Ok(OutputPlan {
        path,
        fallback,
        notice,
    })
}

/// What stops a file of `size` bytes from going into a folder, if anything.
fn problem(f: &DirFacts, size: u64) -> Option<Fallback> {
    if f.card_root.is_some() {
        return Some(Fallback::MemoryCard);
    }
    if !f.writable {
        return Some(Fallback::ReadOnly);
    }
    if f.volume.max_file_size.is_some_and(|max| size > max) {
        return Some(Fallback::FileTooLarge);
    }
    if f.volume
        .free_bytes
        .is_some_and(|free| free < size.saturating_add(volume::SPACE_HEADROOM))
    {
        return Some(Fallback::NoSpace);
    }
    None
}

fn folder_error(dir: &Path, why: Fallback, size: u64, v: &VolumeInfo) -> AppError {
    let shown = dir.display();
    match why {
        Fallback::MemoryCard => AppError::new(
            "output_on_card",
            "Choose a folder that is not on a memory card",
            format!("{shown} is on a camera memory card."),
            "Choose a folder on your computer's drive in Settings.",
        ),
        Fallback::ReadOnly => AppError::new(
            "output_not_writable",
            "FootageFix cannot save in that folder",
            format!("{shown} is missing or read-only."),
            "Choose another folder in Settings.",
        ),
        Fallback::FileTooLarge => AppError::new(
            "file_too_large_for_volume",
            "That drive cannot hold the repaired video",
            format!(
                "The repaired video is about {}, but {shown} is on a {} drive, which cannot hold \
                 files of 4 GB or more.",
                gb(size),
                v.fs_label()
            ),
            "Choose a folder on another drive in Settings.",
        ),
        Fallback::NoSpace => AppError::new(
            "disk_full",
            "Not enough free space",
            format!(
                "The repaired video needs about {} but {shown} has only {} free.",
                gb(size),
                gb(v.free_bytes.unwrap_or(0))
            ),
            "Free up space, or choose another folder in Settings.",
        ),
    }
}

/// `<dir>/<stem>_repaired.mp4`, then `<stem>_repaired-2.mp4` and so on: the first name that is
/// neither on disk nor `taken`, and never the input itself.
pub fn unique_name(input: &Path, dir: &Path, taken: &dyn Fn(&Path) -> bool) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("recording");
    let ext = rewrap::output_extension_for(input).to_ascii_lowercase();
    (1..)
        .map(|n| {
            let name = if n == 1 {
                format!("{stem}_repaired.{ext}")
            } else {
                format!("{stem}_repaired-{n}.{ext}")
            };
            dir.join(name)
        })
        .find(|p| !p.exists() && !taken(p) && p.as_path() != input)
        .expect("an unused name exists")
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    fn ok() -> DirFacts {
        DirFacts {
            writable: true,
            card_root: None,
            volume: VolumeInfo {
                fs_name: Some("apfs".into()),
                max_file_size: None,
                free_bytes: Some(1000 * GB),
            },
        }
    }

    /// A made-up file system: `card` is a camera card, `ro` is read-only, `fat` is FAT32,
    /// `full` has 1 GB free. Everything else is fine.
    fn facts(d: &Path) -> DirFacts {
        let s = d.to_string_lossy();
        let mut f = ok();
        if s.contains("card") {
            f.card_root = Some(PathBuf::from("/card"));
        }
        if s.contains("ro") {
            f.writable = false;
        }
        if s.contains("fat") {
            f.volume.fs_name = Some("msdos".into());
            f.volume.max_file_size = Some(volume::FAT_MAX_FILE);
        }
        if s.contains("full") {
            f.volume.free_bytes = Some(GB);
        }
        f
    }

    fn none(_: &Path) -> bool {
        false
    }

    fn plan(input: &str, size: u64, settings: &Settings) -> AppResult<OutputPlan> {
        // The folders are made up; only the name check looks at the disk.
        plan_output_with(
            Path::new(input),
            size,
            settings,
            Path::new("/home/Movies/FootageFix"),
            &none,
            &facts,
        )
    }

    fn folder(mode: OutputMode, f: &str) -> Settings {
        Settings {
            output: mode,
            folder: Some(f.into()),
            ..Settings::default()
        }
    }

    #[test]
    fn names_never_collide() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("MVI_0001.MP4");
        let first = unique_name(&input, dir.path(), &none);
        assert_eq!(first, dir.path().join("MVI_0001_repaired.mp4"));
        std::fs::write(&first, b"x").unwrap();
        let second = unique_name(&input, dir.path(), &none);
        assert_eq!(second, dir.path().join("MVI_0001_repaired-2.mp4"));
        let third = unique_name(&input, dir.path(), &|p| p == second);
        assert_eq!(third, dir.path().join("MVI_0001_repaired-3.mp4"));
        // An input that already has our name is never its own output.
        let own = dir.path().join("x_repaired.mp4");
        let out = unique_name(&dir.path().join("x.mp4"), dir.path(), &|p| p == own);
        assert_ne!(out, own);
    }

    #[test]
    fn default_is_next_to_the_original() {
        let p = plan("/disk/shoot/A.MOV", 10 * GB, &Settings::default()).unwrap();
        assert_eq!(p.path, PathBuf::from("/disk/shoot/A_repaired.mp4"));
        assert_eq!((p.fallback, p.notice), (None, None));
    }

    #[test]
    fn falls_back_with_a_notice() {
        let s = Settings::default();
        for (input, size, why) in [
            ("/card/DCIM/100GOPRO/A.MP4", GB, Fallback::MemoryCard),
            ("/ro/A.MP4", GB, Fallback::ReadOnly),
            ("/fat/A.MP4", 5 * GB, Fallback::FileTooLarge),
            ("/full/A.MP4", 2 * GB, Fallback::NoSpace),
        ] {
            let p = plan(input, size, &s).unwrap();
            assert_eq!(p.fallback, Some(why), "{input}");
            assert_eq!(
                p.path,
                PathBuf::from("/home/Movies/FootageFix/A_repaired.mp4")
            );
            assert!(
                p.notice
                    .unwrap()
                    .starts_with("Saved in /home/Movies/FootageFix because")
            );
        }
        // A small file fits on FAT32.
        assert_eq!(plan("/fat/A.MP4", GB, &s).unwrap().fallback, None);
        // The chosen folder is the fallback when set.
        let chosen = folder(OutputMode::NextToOriginal, "/disk/rescued");
        let p = plan("/ro/A.MP4", GB, &chosen).unwrap();
        assert_eq!(p.path, PathBuf::from("/disk/rescued/A_repaired.mp4"));
    }

    #[test]
    fn folder_mode_uses_the_folder_and_refuses_bad_ones() {
        let s = |f: &str| folder(OutputMode::Folder, f);
        let p = plan("/disk/A.MP4", GB, &s("/disk/out")).unwrap();
        assert_eq!(p.path, PathBuf::from("/disk/out/A_repaired.mp4"));
        assert_eq!(p.fallback, None);
        assert_eq!(
            plan("/disk/A.MP4", GB, &s("/ro/out")).unwrap_err().kind,
            "output_not_writable"
        );
        assert_eq!(
            plan("/disk/A.MP4", GB, &s("/full")).unwrap_err().kind,
            "disk_full"
        );
        // Never onto the card being rescued.
        let e = plan("/card/DCIM/A.MP4", GB, &s("/card/out")).unwrap_err();
        assert_eq!(e.kind, "output_on_card");
        // A broken fallback is an error, not a silent write to the card.
        let bad = folder(OutputMode::NextToOriginal, "/fat/out");
        assert_eq!(
            plan("/card/DCIM/A.MP4", 5 * GB, &bad).unwrap_err().kind,
            "file_too_large_for_volume"
        );
    }

    #[test]
    fn a_copied_card_folder_on_a_disk_is_not_a_card() {
        let dir = tempfile::tempdir().unwrap();
        let reel = dir.path().join("CardDump/DCIM/100CANON");
        std::fs::create_dir_all(&reel).unwrap();
        assert_eq!(card_root(&reel), None);
        assert_eq!(card_root(dir.path()), None);
        assert!(!has_card_marker(Path::new("/")));
        let lower = dir.path().join("lower");
        std::fs::create_dir_all(lower.join("private")).unwrap();
        assert!(!has_card_marker(&lower));
        assert!(has_card_marker(&dir.path().join("CardDump")));
    }
}
