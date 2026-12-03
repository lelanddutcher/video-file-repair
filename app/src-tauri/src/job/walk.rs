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
//!   folders and temporary files;
//! - system folders (`$RECYCLE.BIN`, `System Volume Information`, `lost+found`, …) and
//!   app bundles or libraries (`.app`, `.photoslibrary`, `.fcpbundle`, …);
//! - camera thumbnail folders (`THMBNL`);
//! - FootageFix's own outputs (`<name>_repaired.mp4`, `<name>_repaired-2.mp4`, and the older
//!   `<name>_repaired (2).MP4`);
//! - any file whose extension is not a video one. Proxies and sidecars (`.LRV`, `.LRF`, `.THM`,
//!   `.XML`, `.SRT`, `.JPG`) are not videos to repair.
//!
//! Symbolic links are not followed, so a link loop cannot trap the walk.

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
const SKIP_DIRS: [&str; 8] = [
    "$RECYCLE.BIN",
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
#[derive(Clone, Copy, Debug, Default)]
pub struct WalkStats {
    pub entries: u64,
    pub videos: u64,
    pub elapsed: Duration,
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
    let entries = AtomicU64::new(0);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let (tx, rx) = mpsc::channel::<PathBuf>();
    let mut stats = WalkStats::default();
    std::thread::scope(|s| {
        let entries = &entries;
        s.spawn(move || {
            WalkBuilder::new(root)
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
                        let Ok(e) = res else {
                            // An unreadable folder: skip it, keep walking.
                            return WalkState::Continue;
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
