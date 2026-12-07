//! Finding the videos inside dropped folders.
//!
//! There is no depth limit and no file limit. The walk uses the `ignore` crate's parallel
//! walker (the one inside ripgrep): several threads read folders at once, which matters on slow
//! and network drives. Found videos stream out in batches, so the list fills while the walk
//! runs, and a cancel flag stops it within one folder.
//!
//! Skipped:
//!
//! - hidden files and folders (names that start with `.`), including FootageFix's own work
//!   folders and temporary files, the macOS system folders on a drive (`.Trashes`,
//!   `.Spotlight-V100`, `.fseventsd`) and AppleDouble files (`._GX01.MP4`);
//! - system folders (`$RECYCLE.BIN`, `System Volume Information`, `lost+found`, …), the
//!   `__MACOSX` folder a zip archive leaves, and app bundles or libraries (`.app`,
//!   `.photoslibrary`, `.fcpbundle`, …);
//! - camera thumbnail folders (`THMBNL`);
//! - FootageFix's own outputs (`<name>_repaired.mp4`, `<name>_repaired-2.mp4`, and the older
//!   `<name>_repaired (2).MP4`);
//! - any file whose extension is not a video one. Proxies and sidecars (`.LRV`, `.LRF`, `.THM`,
//!   `.XML`, `.SRT`, `.JPG`) are not videos to repair.
//!
//! Every nested folder is entered, at any depth: camera card trees such as `DCIM/100CANON`,
//! `PRIVATE/M4ROOT/CLIP`, `AVCHD/BDMV/STREAM`, `XDROOT/Clip` and `CONTENTS/CLIPS001`.
//!
//! Symbolic links inside the folder are not followed, so a link loop cannot trap the walk
//! and a linked folder is not read twice. A dropped folder that is itself a link is followed
//! once (an alias to a card or a share). A folder that cannot be opened (no permission) is
//! skipped and listed in [`WalkStats::unreadable`]; the job shows a note.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ignore::{DirEntry, WalkBuilder, WalkState};

/// Extensions of files a folder walk keeps (lower case).
const VIDEO_EXTENSIONS: [&str; 32] = [
    "mp4", "mov", "m4v", "dat", "insv", "360", "3gp", "mts", "m2ts", "mxf", "avi", "rsv", "mdt",
    "braw", "crm", "r3d", "mkv", "webm", "mpg", "vob", "ts", "m2t", "wmv", "asf", "flv", "f4v",
    "mpeg", "m2v", "ogv", "mod", "tod", "dv",
];
/// Suffixes browsers add to an unfinished download (`clip.mp4.part`). A file with one is kept
/// when the extension under it is a video extension.
const DOWNLOAD_SUFFIXES: [&str; 5] = ["part", "crdownload", "download", "partial", "opdownload"];
/// Folder names that never hold a camera's own recordings.
const SKIP_DIRS: [&str; 9] = [
    "$RECYCLE.BIN",
    "__MACOSX",
    "System Volume Information",
    "RECYCLER",
    "lost+found",
    "node_modules",
    "THMBNL",
    "Thumbnails",
    "Library",
];
/// Folder extensions of app bundles and media libraries.
const SKIP_BUNDLES: [&str; 10] = [
    "app",
    "photoslibrary",
    "fcpbundle",
    "imovielibrary",
    "aplibrary",
    "lrdata",
    "bundle",
    "framework",
    "xcarchive",
    "tvlibrary",
];
/// Found files are handed over in batches of this size, or after this much time.
const BATCH: usize = 256;
const BATCH_TIME: Duration = Duration::from_millis(80);

/// One video the walk found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    /// The folder, from the dropped folder's own name down, `/`-separated.
    pub folder: String,
}

/// Totals of one walk, for the performance notes.
#[derive(Clone, Debug, Default)]
pub struct WalkStats {
    pub entries: u64,
    pub videos: u64,
    pub elapsed: Duration,
    /// Folders that could not be opened (no permission, a drive error), at most
    /// [`MAX_UNREADABLE`]; `unreadable_count` counts them all.
    pub unreadable: Vec<PathBuf>,
    pub unreadable_count: u64,
}

/// Unreadable folders listed by name in [`WalkStats::unreadable`].
pub const MAX_UNREADABLE: usize = 20;

/// The path an error of the walk is about, when it is an I/O error (not a link loop).
fn unreadable_path(e: &ignore::Error) -> Option<PathBuf> {
    match e {
        ignore::Error::WithPath { path, err } => {
            matches!(**err, ignore::Error::Io(_)).then(|| path.clone())
        }
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            unreadable_path(err)
        }
        _ => None,
    }
}

/// True for a name FootageFix gives its outputs.
pub fn is_our_output(name: &str) -> bool {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let Some(pos) = stem.rfind("_repaired") else {
        return false;
    };
    let rest = &stem[pos + "_repaired".len()..];
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    rest.is_empty()
        || rest.strip_prefix('-').is_some_and(digits)
        || rest
            .strip_prefix(" (")
            .and_then(|r| r.strip_suffix(')'))
            .is_some_and(digits)
}

/// True for a file a folder walk keeps.
pub fn is_video_name(name: &str) -> bool {
    if name.starts_with('.') || is_our_output(name) {
        return false;
    }
    let ext_of = |n: &str| {
        n.rsplit_once('.')
            .map(|(stem, e)| (stem.to_string(), e.to_ascii_lowercase()))
    };
    let Some((stem, ext)) = ext_of(name) else {
        return false;
    };
    if DOWNLOAD_SUFFIXES.contains(&ext.as_str()) {
        return ext_of(&stem).is_some_and(|(_, e)| VIDEO_EXTENSIONS.contains(&e.as_str()));
    }
    VIDEO_EXTENSIONS.contains(&ext.as_str())
}

/// True for a folder the walk does not enter.
fn skip_dir(name: &str) -> bool {
    if name.starts_with('.') || SKIP_DIRS.contains(&name) {
        return true;
    }
    name.rsplit_once('.')
        .is_some_and(|(_, e)| SKIP_BUNDLES.contains(&e.to_ascii_lowercase().as_str()))
}

/// `Shoot/DCIM/100CANON` for a file in `<root>/DCIM/100CANON`, where the root folder is named
/// `Shoot`.
pub fn folder_label(root: &Path, file: &Path) -> String {
    let base = root.file_name().map(|n| n.to_string_lossy().into_owned());
    let rel = file
        .parent()
        .and_then(|p| p.strip_prefix(root).ok())
        .map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut parts: Vec<String> = base.into_iter().collect();
    parts.extend(rel);
    if parts.is_empty() {
        root.display().to_string()
    } else {
        parts.join("/")
    }
}

/// Walks `root` and calls `on_batch` with each batch of videos found and the folder being read.
/// Stops early when `cancel` is set. Blocks until the walk ends.
pub fn walk(
    root: &Path,
    cancel: &AtomicBool,
    on_batch: &mut dyn FnMut(Vec<Found>, &str),
) -> WalkStats {
    let t0 = Instant::now();
    // A dropped folder that is a link (an alias to a card) is walked at its target; the paths
    // found are given back under the dropped name.
    let target = std::fs::symlink_metadata(root)
        .is_ok_and(|m| m.file_type().is_symlink())
        .then(|| std::fs::canonicalize(root).ok())
        .flatten();
    let walk_root = target.as_deref().unwrap_or(root);
    let entries = AtomicU64::new(0);
    let unreadable = std::sync::Mutex::new((Vec::<PathBuf>::new(), 0u64));
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let (tx, rx) = mpsc::channel::<PathBuf>();
    let mut stats = WalkStats::default();
    std::thread::scope(|s| {
        let entries = &entries;
        let unreadable = &unreadable;
        s.spawn(move || {
            WalkBuilder::new(walk_root)
                .standard_filters(false)
                .hidden(false)
                .follow_links(false)
                .threads(threads)
                .filter_entry(|e: &DirEntry| {
                    // The dropped folder itself is always entered, even if hidden.
                    e.depth() == 0
                        || !e.file_type().is_some_and(|t| t.is_dir())
                        || !skip_dir(&e.file_name().to_string_lossy())
                })
                .build_parallel()
                .run(|| {
                    let tx = tx.clone();
                    Box::new(move |res| {
                        if cancel.load(Ordering::Relaxed) {
                            return WalkState::Quit;
                        }
                        let e = match res {
                            Ok(e) => e,
                            Err(err) => {
                                // An unreadable folder: note it, skip it, keep walking.
                                if let Some(p) = unreadable_path(&err) {
                                    let mut u =
                                        unreadable.lock().unwrap_or_else(|e| e.into_inner());
                                    u.1 += 1;
                                    if u.0.len() < MAX_UNREADABLE {
                                        u.0.push(p);
                                    }
                                }
                                return WalkState::Continue;
                            }
                        };
                        entries.fetch_add(1, Ordering::Relaxed);
                        if e.file_type().is_some_and(|t| t.is_file())
                            && is_video_name(&e.file_name().to_string_lossy())
                            && tx.send(e.into_path()).is_err()
                        {
                            return WalkState::Quit;
                        }
                        WalkState::Continue
                    })
                });
            drop(tx);
        });
        let mut batch = Vec::new();
        let mut last = Instant::now();
        let mut current = String::new();
        loop {
            let got = rx.recv_timeout(BATCH_TIME);
            match got {
                Ok(path) => {
                    let path = match target.as_deref().map(|t| path.strip_prefix(t)) {
                        Some(Ok(rel)) => root.join(rel),
                        _ => path,
                    };
                    let folder = folder_label(root, &path);
                    current.clone_from(&folder);
                    batch.push(Found { path, folder });
                    stats.videos += 1;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if batch.len() >= BATCH || (!batch.is_empty() && last.elapsed() >= BATCH_TIME) {
                on_batch(std::mem::take(&mut batch), &current);
                last = Instant::now();
            }
        }
        if !batch.is_empty() {
            on_batch(batch, &current);
        }
    });
    stats.entries = entries.load(Ordering::Relaxed);
    stats.elapsed = t0.elapsed();
    let (list, count) = unreadable.into_inner().unwrap_or_else(|e| e.into_inner());
    stats.unreadable = list
        .into_iter()
        .map(|p| match target.as_deref().map(|t| p.strip_prefix(t)) {
            Some(Ok(rel)) => root.join(rel),
            _ => p,
        })
        .collect();
    stats.unreadable_count = count;
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_leftovers_and_more_containers_are_kept() {
        for n in [
            "clip.mp4.part",
            "clip.MOV.crdownload",
            "a.webm.download",
            "show.wmv",
            "rec.ts",
            "old.flv",
            "tape.dv",
        ] {
            assert!(is_video_name(n), "{n}");
        }
        for n in [
            "notes.txt.part",
            "setup.part",
            "photo.jpg.crdownload",
            "song.mp3",
        ] {
            assert!(!is_video_name(n), "{n}");
        }
    }

    #[test]
    fn our_outputs_are_recognised() {
        for n in [
            "A_repaired.mp4",
            "A_repaired-2.mp4",
            "A_repaired-12.mp4",
            "A_repaired.MP4",
            "A_repaired (2).MP4",
        ] {
            assert!(is_our_output(n), "{n}");
        }
        for n in [
            "A.mp4",
            "my_repaired_cut.mp4",
            "A_repaired-x.mp4",
            "repaired.mp4",
        ] {
            assert!(!is_our_output(n), "{n}");
        }
    }

    #[test]
    fn walks_every_level_and_skips_the_noise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Shoot");
        // Deeper than the old 4-level limit.
        let deep = root.join("a/b/c/d/e/f/DCIM/100GOPRO");
        std::fs::create_dir_all(&deep).unwrap();
        for n in [
            "GX01.MP4",
            "GX01.THM",
            "GX01.LRV",
            "._GX01.MP4",
            "GX01_repaired.mp4",
            "GX01_repaired-2.mp4",
            "A.insv",
            "notes.txt",
        ] {
            std::fs::write(deep.join(n), b"x").unwrap();
        }
        for skipped in [".hidden", "$RECYCLE.BIN", "Big.photoslibrary", "THMBNL"] {
            let d = root.join(skipped);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("x.mp4"), b"x").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut found = Vec::new();
        let stats = walk(&root, &cancel, &mut |b, _| found.extend(b));
        found.sort_by(|a, b| a.path.cmp(&b.path));
        let names: Vec<String> = found
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["A.insv", "GX01.MP4"]);
        assert_eq!(found[0].folder, "Shoot/a/b/c/d/e/f/DCIM/100GOPRO");
        assert_eq!(stats.videos, 2);
    }

    #[test]
    fn camera_card_trees_are_entered_and_system_junk_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Card");
        let keep = [
            "DCIM/100CANON/MVI_0001.MP4",
            "DCIM/101CANON/MVI_0002.MOV",
            "PRIVATE/M4ROOT/CLIP/C0001.MP4",
            "PRIVATE/AVCHD/BDMV/STREAM/00000.MTS",
            "XDROOT/Clip/Clip0001.MXF",
            "CONTENTS/CLIPS001/AA0001/AA000101.MXF",
            "DCIM/100GOPRO/GX010001.MP4",
            "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/deep.mp4",
        ];
        let junk = [
            ".Trashes/501/old.MP4",
            ".Spotlight-V100/Store-V2/x.mov",
            ".fseventsd/y.mp4",
            "__MACOSX/DCIM/100CANON/MVI_0001.MP4",
            "DCIM/100CANON/._MVI_0001.MP4",
            "$RECYCLE.BIN/S-1-5-21/z.mp4",
            "System Volume Information/w.mp4",
            "PRIVATE/M4ROOT/THMBNL/C0001T01.MP4",
        ];
        for f in keep.iter().chain(junk.iter()) {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
        }
        let mut found = Vec::new();
        walk(&root, &AtomicBool::new(false), &mut |b, _| found.extend(b));
        let mut got: Vec<String> = found
            .iter()
            .map(|f| {
                f.path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        got.sort();
        let mut want: Vec<String> = keep.iter().map(|s| s.to_string()).collect();
        want.sort();
        assert_eq!(got, want);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_permission_is_noted_and_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Shoot");
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("A.MP4"), b"x").unwrap();
        std::fs::create_dir_all(root.join("open")).unwrap();
        std::fs::write(root.join("open/B.MP4"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            // Running as root: permissions do not apply.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let mut n = 0;
        let stats = walk(&root, &AtomicBool::new(false), &mut |b, _| n += b.len());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(n, 1);
        assert_eq!(stats.unreadable, vec![locked]);
        assert_eq!(stats.unreadable_count, 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_dropped_link_to_a_folder_is_walked_under_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(real.join("DCIM/100CANON")).unwrap();
        std::fs::write(real.join("DCIM/100CANON/MVI_0001.MP4"), b"x").unwrap();
        let link = dir.path().join("Card");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut found = Vec::new();
        walk(&link, &AtomicBool::new(false), &mut |b, _| found.extend(b));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, link.join("DCIM/100CANON/MVI_0001.MP4"));
        assert_eq!(found[0].folder, "Card/DCIM/100CANON");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_loop_does_not_trap_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        std::fs::create_dir_all(root.join("x")).unwrap();
        std::os::unix::fs::symlink(&root, root.join("x/loop")).unwrap();
        std::fs::write(root.join("x/A.MOV"), b"x").unwrap();
        let mut n = 0;
        walk(&root, &AtomicBool::new(false), &mut |b, _| n += b.len());
        assert_eq!(n, 1);
    }

    /// The walk of a 10,000-file tree, mostly not video. Run with
    /// `cargo test -p footagefix-app --release -- --ignored --nocapture ten_thousand`.
    #[test]
    #[ignore]
    fn ten_thousand_files_walk_in_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Big");
        let t0 = Instant::now();
        for f in 0..100 {
            let d = root.join(format!("day{}/cam{}/DCIM/{f:03}MEDIA", f % 7, f % 3));
            std::fs::create_dir_all(&d).unwrap();
            for i in 0..100 {
                let name = match i % 10 {
                    0 => format!("C{i:04}.MP4"),
                    1 => format!("C{i:04}.THM"),
                    2 => format!("C{i:04}.XML"),
                    _ => format!("IMG_{i:04}.JPG"),
                };
                std::fs::write(d.join(name), b"").unwrap();
            }
        }
        let made = t0.elapsed();
        let mut n = 0;
        let stats = walk(&root, &AtomicBool::new(false), &mut |b, _| n += b.len());
        eprintln!(
            "made 10,000 files in {made:?}; walked {} entries, found {} videos in {:?}",
            stats.entries, n, stats.elapsed
        );
        assert_eq!(n, 1000);
        assert!(stats.elapsed < Duration::from_secs(10));
    }
}
