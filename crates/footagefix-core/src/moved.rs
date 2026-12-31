//! Files that FootageFix moved out of the way, and where they were before.
//!
//! The app can move damaged originals to a folder of their own ("Move damaged files",
//! `docs/design/job-model.md`). A damaged file often needs what is around it: a healthy clip from
//! the same camera in the same folder. So the folder the files go to holds a **record**
//! ([`RECORD`]), a text file with one line per moved file. It serves three readers:
//!
//! - the engine, which looks for healthy clips around the place a file came from ([`home`]);
//! - the app, which can put each file back, also in a later job ([`origin`]);
//! - a person, who can open it and read where each file was.
//!
//! A line is a small JSON object with two paths, both written with `/`:
//!
//! ```text
//! {"file":"DCIM/100CANON/A.MP4","from":"../Shoot/DCIM/100CANON/A.MP4"}
//! ```
//!
//! `file` is below the record's folder. `from` starts with `../` when the file came from a place
//! beside that folder, so both folders can move to another drive together. Otherwise it is a
//! full path.
//!
//! A line is written **before** its file moves. After a crash the disk says what happened: the
//! file is at one of the two places. A line whose file is not there means nothing.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The record's file name.
pub const RECORD: &str = "Moved by FootageFix.txt";

const HEAD: &str = "# FootageFix moved the files in this folder here, because they are damaged.\n\
     # Each line says where a file was (\"from\"). Keep this file: FootageFix uses it to put them\n\
     # back, and to find a healthy clip when it repairs one of them.\n";

/// Folders above a file that may hold the record. Camera folders are about five deep.
const MAX_UP: usize = 12;

#[derive(Serialize, Deserialize)]
struct Line {
    file: String,
    from: String,
}

/// One moved file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// Where it is now.
    pub file: PathBuf,
    /// Where it was.
    pub from: PathBuf,
}

/// `a/b/c` for a path of plain names; `None` for `..`, a root, or a name that is not Unicode.
fn slashed(p: &Path) -> Option<String> {
    let names: Option<Vec<&str>> = p
        .components()
        .map(|c| match c {
            Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect();
    names.filter(|n| !n.is_empty()).map(|n| n.join("/"))
}

/// The opposite of [`slashed`]: only plain names, so a line cannot point above the folder.
fn below(dir: &Path, s: &str) -> Option<PathBuf> {
    let rel: PathBuf = s.split('/').collect();
    // An empty name is a full path or `a//b`; neither is what `slashed` writes.
    (slashed(&rel).as_deref() == Some(s)).then(|| dir.join(rel))
}

fn line_of(folder: &Path, m: &Moved) -> Option<Line> {
    // Beside a link is not beside the folder the link leads to, where the record really is.
    let link = std::fs::symlink_metadata(folder).is_ok_and(|m| m.file_type().is_symlink());
    let beside = folder
        .parent()
        .filter(|_| !link)
        .and_then(|p| m.from.strip_prefix(p).ok());
    Some(Line {
        file: slashed(m.file.strip_prefix(folder).ok()?)?,
        from: match beside.and_then(slashed) {
            Some(rel) => format!("../{rel}"),
            None => m.from.to_str()?.to_string(),
        },
    })
}

/// A network share (`\\server\share`) other than the one the record is on. Windows signs in to a
/// server as soon as a program looks at such a path, so a record from a stranger must not name one.
fn foreign_share(from: &Path, folder: &Path) -> bool {
    use std::path::Prefix;
    let drive = |p: &Path| match p.components().next() {
        Some(Component::Prefix(p)) => Some(p.as_os_str().to_ascii_lowercase()),
        _ => None,
    };
    let share = matches!(
        from.components().next(),
        Some(Component::Prefix(p))
            if !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    share && drive(from) != drive(folder)
}

/// The lines of a record that are not comments.
fn entries(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
}

fn parse(folder: &Path, text: &str) -> Vec<Moved> {
    entries(text)
        .filter_map(|l| serde_json::from_str::<Line>(l).ok())
        .filter_map(|l| {
            let from = match l.from.strip_prefix("../") {
                Some(rel) => below(folder.parent()?, rel)?,
                None => Some(PathBuf::from(&l.from))
                    .filter(|p| p.is_absolute() && !foreign_share(p, folder))?,
            };
            Some(Moved {
                file: below(folder, &l.file)?,
                from,
            })
        })
        .collect()
}

/// A path in one spelling, to compare it. An accented letter can be one character or two (a letter
/// and its accent), and some drives (HFS+, network drives) give back the other spelling than the one
/// a file was made with.
pub fn key(p: &Path) -> PathBuf {
    match p.to_str() {
        Some(s) if !s.is_ascii() => {
            let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
            PathBuf::from(nfc.normalize(s).into_owned())
        }
        _ => p.to_path_buf(),
    }
}

/// Opens the record in `folder`, never what a link with its name leads to: the folder can come from
/// a stranger, and the link can lead to an original.
fn open(folder: &Path, how: &mut OpenOptions) -> io::Result<File> {
    // Without waiting, in case it is a pipe.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(how, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    // FILE_FLAG_OPEN_REPARSE_POINT: opens a link itself.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(how, 0x0020_0000);
    let path = folder.join(RECORD);
    match how.open(&path) {
        Ok(f) if f.metadata()?.is_file() => Ok(f),
        Err(e) if !std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) => Err(e),
        _ => Err(not_ours()),
    }
}

fn not_ours() -> io::Error {
    io::Error::other(format!("\"{RECORD}\" there is a link or not a file"))
}

/// How many names the file has. A second one (a hard link) can be the name of an original.
fn names(f: &File) -> io::Result<u64> {
    #[cfg(unix)]
    let n = std::os::unix::fs::MetadataExt::nlink(&f.metadata()?);
    #[cfg(windows)]
    let n = winapi_util::file::information(f)?.number_of_links();
    Ok(n)
}

fn text(folder: &Path) -> io::Result<String> {
    let mut text = String::new();
    open(folder, OpenOptions::new().read(true))?.read_to_string(&mut text)?;
    Ok(text)
}

/// The files the record in `folder` names, also those that are not there (any more).
pub fn read(folder: &Path) -> Vec<Moved> {
    text(folder).map(|t| parse(folder, &t)).unwrap_or_default()
}

/// Adds a line for a file that is about to move, and waits until the drive has it. Fails when the
/// record is a link or has a second name: the line would go into another file.
pub fn note(folder: &Path, m: &Moved) -> io::Result<()> {
    let line = line_of(folder, m).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the name cannot be written down",
        )
    })?;
    let mut f = open(folder, OpenOptions::new().append(true).create(true))?;
    if names(&f)? > 1 {
        return Err(not_ours());
    }
    let mut text = String::new();
    if f.metadata()?.len() == 0 {
        text.push_str(HEAD);
    }
    // A line cut off by a crash must not swallow this one: start on a new line. Empty lines
    // are skipped.
    text.push('\n');
    text.push_str(&serde_json::to_string(&line)?);
    text.push('\n');
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

/// Drops the lines of files that are not in `folder` (they were put back, or never moved). Without
/// any left, the record goes too.
///
/// A line that FootageFix cannot use here stays as it is: another system wrote it (`E:\…` read on a
/// Mac), or a later version, and there it still says where a file was.
pub fn tidy(folder: &Path) -> io::Result<()> {
    let path = folder.join(RECORD);
    let Ok(text) = text(folder) else {
        return Ok(());
    };
    let mut seen = HashSet::new();
    // The last line of a file is the one that counts.
    let mut keep: Vec<&str> = entries(&text)
        .rev()
        .filter(|l| match serde_json::from_str::<Line>(l) {
            Ok(line) => match below(folder, &line.file) {
                Some(file) => file.is_file() && seen.insert(key(&file)),
                None => true,
            },
            // Half a line: the computer stopped while it was written, before its file moved.
            Err(e) => !(l.starts_with('{') && e.is_eof()),
        })
        .collect();
    if keep.is_empty() {
        return std::fs::remove_file(&path);
    }
    if keep.len() == entries(&text).count() {
        return Ok(());
    }
    keep.reverse();
    let out = format!("{HEAD}{}\n", keep.join("\n"));
    // A crash leaves the old record or the new one, never half of one. What has the name of the new
    // one already is deleted, not written to: it can be a link.
    let tmp = folder.join(format!(".{RECORD}.tmp"));
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    {
        let mut f = File::create_new(&tmp)?;
        f.write_all(out.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &path)
}

/// The folder that holds the record of `path`, and its line, or `None` for a file FootageFix did
/// not move.
pub fn find(path: &Path) -> Option<(PathBuf, Moved)> {
    let wanted = key(path);
    path.ancestors().skip(1).take(MAX_UP).find_map(|dir| {
        let m = read(dir)
            .into_iter()
            .rev()
            .find(|m| key(&m.file) == wanted)?;
        Some((dir.to_path_buf(), m))
    })
}

/// Where `path` was before FootageFix moved it, or `None` when it did not.
pub fn origin(path: &Path) -> Option<PathBuf> {
    find(path).map(|(_, m)| m.from)
}

/// The folder whose neighbours can help `path`: the one FootageFix moved it from, while that
/// exists, else the one it is in.
pub fn home(path: &Path) -> PathBuf {
    origin(path)
        .map(|p| crate::volume::parent_dir(&p))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| crate::volume::parent_dir(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(file: PathBuf, from: PathBuf) -> Moved {
        Moved { file, from }
    }

    #[test]
    fn a_file_remembers_where_it_was_also_when_both_folders_move() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("disk");
        let (shoot, bad) = (root.join("Shoot"), root.join("Shoot_damaged"));
        std::fs::create_dir_all(shoot.join("a")).unwrap();
        std::fs::create_dir_all(bad.join("a")).unwrap();
        let (now, was) = (bad.join("a/X.MP4"), shoot.join("a/X.MP4"));
        note(&bad, &moved(now.clone(), was.clone())).unwrap();
        std::fs::write(&now, "x").unwrap();
        assert_eq!(origin(&now), Some(was));
        assert_eq!(home(&now), shoot.join("a"));
        // A file beside it that FootageFix did not move.
        assert_eq!(origin(&bad.join("a/Y.MP4")), None);
        assert_eq!(home(&bad.join("a/Y.MP4")), bad.join("a"));

        let other = t.path().join("other disk");
        std::fs::rename(&root, &other).unwrap();
        let now = other.join("Shoot_damaged/a/X.MP4");
        assert_eq!(home(&now), other.join("Shoot/a"));
        // The old folder is gone: the neighbours are the ones it has now.
        std::fs::remove_dir_all(other.join("Shoot")).unwrap();
        assert_eq!(home(&now), other.join("Shoot_damaged/a"));
    }

    #[test]
    fn a_place_elsewhere_is_kept_whole() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("one/Shoot"), t.path().join("two/Bad"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        note(&b, &moved(b.join("X.MP4"), a.join("X.MP4"))).unwrap();
        assert_eq!(read(&b), [moved(b.join("X.MP4"), a.join("X.MP4"))]);
    }

    #[test]
    fn both_spellings_of_an_accent_are_one_name() {
        let t = tempfile::tempdir().unwrap();
        let bad = t.path().join("Bad");
        std::fs::create_dir(&bad).unwrap();
        let (one, two) = ("Caf\u{e9}/\u{304c}.MP4", "Cafe\u{301}/\u{304b}\u{3099}.MP4");
        for (wrote, gives) in [(one, two), (two, one)] {
            let _ = std::fs::remove_file(bad.join(RECORD));
            let from = t.path().join("Shoot").join(wrote);
            note(&bad, &moved(bad.join(wrote), from.clone())).unwrap();
            assert_eq!(origin(&bad.join(gives)), Some(from));
            assert_eq!(origin(&bad.join("Cafe/A.MP4")), None);
        }
    }

    #[test]
    fn tidying_keeps_only_files_that_are_there() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("Bad");
        std::fs::create_dir(&dir).unwrap();
        for n in ["A.MP4", "B.MP4"] {
            note(&dir, &moved(dir.join(n), t.path().join("S").join(n))).unwrap();
        }
        std::fs::write(dir.join("B.MP4"), "b").unwrap();
        tidy(&dir).unwrap();
        assert_eq!(
            read(&dir),
            [moved(dir.join("B.MP4"), t.path().join("S/B.MP4"))]
        );
        std::fs::remove_file(dir.join("B.MP4")).unwrap();
        tidy(&dir).unwrap();
        assert!(!dir.join(RECORD).exists());
        tidy(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_share_elsewhere_is_never_looked_at() {
        let line = |from: &str| {
            format!(
                "{{\"file\":\"A.MP4\",\"from\":{}}}",
                serde_json::to_string(from).unwrap()
            )
        };
        let here = Path::new(r"D:\Bad");
        assert_eq!(parse(here, &line(r"\\evil\s\A.MP4")), []);
        assert_eq!(parse(here, &line(r"\\?\UNC\evil\s\A.MP4")), []);
        assert_eq!(parse(here, &line(r"C:\S\A.MP4")).len(), 1);
        let nas = Path::new(r"\\nas\work\Bad");
        assert_eq!(parse(nas, &line(r"\\NAS\work\x\A.MP4")).len(), 1);
    }

    /// `Shoot_damaged` can be a link to a folder on another drive. Opened there, it still knows.
    #[cfg(unix)]
    #[test]
    fn a_folder_behind_a_link_knows_the_old_place() {
        let tmp = tempfile::tempdir().unwrap();
        let (here, there) = (tmp.path().join("here"), tmp.path().join("there"));
        std::fs::create_dir_all(here.join("Shoot")).unwrap();
        std::fs::create_dir(&there).unwrap();
        let link = here.join("Shoot_damaged");
        std::os::unix::fs::symlink(&there, &link).unwrap();
        std::fs::write(there.join("A.MP4"), "a").unwrap();
        let from = here.join("Shoot/A.MP4");
        let m = Moved {
            file: link.join("A.MP4"),
            from: from.clone(),
        };
        note(&link, &m).unwrap();
        assert_eq!(origin(&link.join("A.MP4")), Some(from.clone()));
        assert_eq!(origin(&there.join("A.MP4")), Some(from));
    }

    /// A folder that somebody sent can hold a link with the record's name, or with the name of its
    /// new version. What it leads to can be an original: nothing is written there.
    #[test]
    fn a_link_in_the_place_of_the_record_changes_no_other_file() {
        type Make = fn(&Path, &Path) -> std::io::Result<()>;
        #[cfg(unix)]
        let soft: Make = |a, b| std::os::unix::fs::symlink(a, b);
        // Windows allows this only to some users.
        #[cfg(windows)]
        let soft: Make = |a, b| std::os::windows::fs::symlink_file(a, b);
        let hard: Make = |a, b| std::fs::hard_link(a, b);
        for (kind, make) in [("soft", soft), ("hard", hard)] {
            // Bytes of a video, and a text that could be a record.
            for bytes in [&[0u8, 0xff, 0xfe, 1][..], b"# a text\n"] {
                let t = tempfile::tempdir().unwrap();
                let dir = t.path().join("Bad");
                std::fs::create_dir(&dir).unwrap();
                let film = t.path().join("FILM.MP4");
                std::fs::write(&film, bytes).unwrap();
                let line = |n: &str| moved(dir.join(n), t.path().join("S").join(n));

                // The record itself: nothing can be noted, so nothing moves.
                if let Err(e) = make(&film, &dir.join(RECORD)) {
                    assert!(cfg!(windows) && kind == "soft", "{kind}: {e}");
                    eprintln!("skipped: this user may not make a link: {e}");
                    continue;
                }
                assert!(note(&dir, &line("A.MP4")).is_err(), "{kind}");
                tidy(&dir).unwrap();
                assert_eq!(std::fs::read(&film).unwrap(), bytes, "{kind}");
                let _ = std::fs::remove_file(dir.join(RECORD));

                // Its new version.
                make(&film, &dir.join(format!(".{RECORD}.tmp"))).unwrap();
                for n in ["A.MP4", "B.MP4"] {
                    note(&dir, &line(n)).unwrap();
                }
                std::fs::write(dir.join("A.MP4"), "a").unwrap();
                tidy(&dir).unwrap();
                assert_eq!(std::fs::read(&film).unwrap(), bytes, "{kind}");
                assert_eq!(read(&dir), [line("A.MP4")], "{kind}");
                let new = std::fs::symlink_metadata(dir.join(RECORD)).unwrap();
                assert!(new.is_file(), "{kind}");
            }
        }
    }

    /// A link that leads nowhere yet: no file is made at its other end.
    #[cfg(unix)]
    #[test]
    fn a_dead_link_in_the_place_of_the_record_makes_no_file() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("Bad");
        std::fs::create_dir(&dir).unwrap();
        let nowhere = t.path().join("new.txt");
        std::os::unix::fs::symlink(&nowhere, dir.join(RECORD)).unwrap();
        let line = moved(dir.join("A.MP4"), t.path().join("S/A.MP4"));
        assert!(note(&dir, &line).is_err());
        assert!(!nowhere.exists());
    }

    /// The record of a drive that was used on another system. Its old places mean nothing here, but
    /// they do there.
    #[test]
    fn tidying_keeps_the_lines_of_another_system() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("Bad");
        std::fs::create_dir(&dir).unwrap();
        let elsewhere = if cfg!(windows) {
            "/Volumes/Card/Shoot"
        } else {
            r"E:\\Shoot"
        };
        let foreign = |n: &str| format!(r#"{{"file":"{n}","from":"{elsewhere}/{n}"}}"#);
        let later = r#"{"version":9,"what":"a line of a later FootageFix"}"#;
        // `GONE.MP4` is not in the folder any more, so its line means nothing on any system.
        let text = [&foreign("W.MP4"), later, &foreign("GONE.MP4")].map(|l| format!("{l}\n"));
        std::fs::write(dir.join(RECORD), text.concat()).unwrap();
        std::fs::write(dir.join("W.MP4"), "w").unwrap();
        let mine = moved(dir.join("A.MP4"), t.path().join("S/A.MP4"));
        note(&dir, &mine).unwrap();
        std::fs::write(&mine.file, "a").unwrap();
        let lines = || -> Vec<String> {
            let text = std::fs::read_to_string(dir.join(RECORD)).unwrap();
            text.lines()
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from)
                .collect()
        };

        tidy(&dir).unwrap();
        assert_eq!(read(&dir), std::slice::from_ref(&mine));
        assert_eq!(lines()[..2], [foreign("W.MP4"), later.to_string()]);
        assert_eq!(lines().len(), 3);
        // The last file of this system went back.
        std::fs::remove_file(&mine.file).unwrap();
        tidy(&dir).unwrap();
        assert_eq!(lines(), [foreign("W.MP4"), later.to_string()]);
    }

    /// Half a line, from a crash before its file moved, does not keep the record for ever.
    #[test]
    fn tidying_drops_half_a_line() {
        let t = tempfile::tempdir().unwrap();
        let record = t.path().join(RECORD);
        std::fs::write(&record, format!("{HEAD}\n{{\"file\":\"C.MP4\",\"fr")).unwrap();
        tidy(t.path()).unwrap();
        assert!(!record.exists());
    }

    /// The record can come from anywhere (a folder somebody sent). A line must not name a file
    /// outside its folder, and a half line from a crash must not hide the next one.
    #[test]
    fn odd_lines_are_ignored() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("Bad");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join(RECORD),
            "# hello\n{\"file\":\"../out.MP4\",\"from\":\"../S/x\"}\n\
             {\"file\":\"/etc/x\",\"from\":\"../S/x\"}\n{\"file\":\"a.MP4\",\"from\":\"../../x\"}\n\
             {\"file\":\"b.MP4\",\"from\":\"S/b.MP4\"}\n{\"file\":\"C.MP4\",\"fr",
        )
        .unwrap();
        assert_eq!(read(&dir), []);
        let good = moved(dir.join("D.MP4"), t.path().join("S/D.MP4"));
        note(&dir, &good).unwrap();
        assert_eq!(read(&dir), [good]);
    }
}
