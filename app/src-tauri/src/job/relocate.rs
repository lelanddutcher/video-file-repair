//! Moving one file without ever losing it or writing over another.
//!
//! - **The new name is claimed first.** Renaming a file on macOS and Linux silently replaces a file
//!   that has the new name. So an empty file is created there with "only if there is none"
//!   ([`claim`]), and only that empty file is ever replaced.
//! - **On the same drive** the file is renamed: it changes its place, no byte is read or written.
//! - **To another drive** ([`Way::Copy`]) it must be copied. The copy is written under a hidden
//!   name, flushed to the drive, read back and compared with the original byte by byte. Only then
//!   does it get its name and is the original deleted. Until that moment every error and every stop
//!   deletes the copy and leaves the original.
//!
//! The original is only ever opened for reading.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use footagefix_core::volume;

const BLOCK: usize = 4 << 20;

/// How a file gets to its new place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// A new name on the same drive.
    Rename,
    /// A copy that is checked, then the original is deleted.
    Copy,
}

/// Why a file stayed where it was.
#[derive(Debug)]
pub enum Stay {
    /// The file is not at its place, or is not an ordinary file.
    Gone,
    /// It is a link to a file somewhere else.
    Link,
    /// It is not the file that was looked at: its size is another one, or it changed during a copy.
    Changed,
    /// Another file has the name.
    Taken,
    /// The new place turned out to be on another drive, and only a rename was agreed.
    OtherDrive,
    /// The copy was not the same as the original.
    BadCopy,
    /// The copy is good, but the original could not be deleted. The copy was deleted again.
    NotDeleted(io::Error),
    Stopped,
    Io(io::Error),
}

impl Stay {
    /// One plain sentence for the page (English; the page translates it).
    pub fn why(&self) -> String {
        match self {
            Stay::Gone => "The file is not there any more.".into(),
            Stay::Link => "This is a link to a file in another place.".into(),
            Stay::Changed => "The file changed since FootageFix read it.".into(),
            Stay::Taken => "Another file has its name there now.".into(),
            Stay::OtherDrive => "The new folder is on another drive.".into(),
            Stay::BadCopy => {
                "The copy was not the same as the original, so the copy was deleted.".into()
            }
            Stay::NotDeleted(e) => {
                format!("The original could not be deleted, so the copy was deleted: {e}")
            }
            Stay::Stopped => "You pressed Stop.".into(),
            Stay::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                "The folder or the file is locked, or FootageFix may not change it.".into()
            }
            Stay::Io(e) if e.kind() == io::ErrorKind::StorageFull => {
                "The drive it should go to is full.".into()
            }
            Stay::Io(e) => format!("The computer could not move it: {e}"),
        }
    }
}

impl From<io::Error> for Stay {
    fn from(e: io::Error) -> Stay {
        match e.kind() {
            io::ErrorKind::CrossesDevices => Stay::OtherDrive,
            io::ErrorKind::AlreadyExists => Stay::Taken,
            _ => Stay::Io(e),
        }
    }
}

/// An empty file that holds a name until the real one takes its place. Dropping it gives the name
/// back.
pub struct Claim {
    path: PathBuf,
    used: bool,
}

impl Claim {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // Only the empty file made here, never something that took its place.
        if !self.used && fs::metadata(&self.path).is_ok_and(|m| m.is_file() && m.len() == 0) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Claims exactly this name. [`Stay::Taken`] when something has it.
pub fn claim(path: &Path) -> Result<Claim, Stay> {
    File::options().write(true).create_new(true).open(path)?;
    Ok(Claim {
        path: path.to_path_buf(),
        used: false,
    })
}

/// Claims `name` in `dir`, or the first free one of `<stem>-2.<ext>`, `<stem>-3.<ext>`, ….
pub fn claim_free(dir: &Path, name: &Path) -> Result<Claim, Stay> {
    let mut n = 1;
    loop {
        let try_name = if n == 1 {
            name.as_os_str().to_os_string()
        } else {
            let mut s = name.file_stem().unwrap_or_default().to_os_string();
            s.push(format!("-{n}"));
            if let Some(e) = name.extension() {
                s.push(".");
                s.push(e);
            }
            s
        };
        match claim(&dir.join(try_name)) {
            Err(Stay::Taken) => n += 1,
            other => return other,
        }
    }
}

/// The size of an ordinary file.
fn size_of(path: &Path) -> Result<fs::Metadata, Stay> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(m),
        Ok(m) if m.file_type().is_symlink() => Err(Stay::Link),
        Ok(_) => Err(Stay::Gone),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Stay::Gone),
        Err(e) => Err(e.into()),
    }
}

/// True when two folders are on the same drive, so a file goes from one to the other by a rename.
/// `to` need not exist yet.
pub fn same_drive(from: &Path, to: &Path) -> bool {
    let there = |p: &Path| p.ancestors().find(|d| d.is_dir()).map(Path::to_path_buf);
    let (Some(a), Some(b)) = (there(from), there(to)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((fs::metadata(&a), fs::metadata(&b)), (Ok(a), Ok(b)) if a.dev() == b.dev())
    }
    #[cfg(not(unix))]
    {
        let drive = |p: PathBuf| {
            p.canonicalize()
                .ok()
                .and_then(|p| p.components().next().map(|c| c.as_os_str().to_os_string()))
        };
        drive(a).is_some_and(|d| Some(d) == drive(b))
    }
}

/// Moves `from` to the claimed name. `size` is the size the file had when it was read. On an error
/// the file is where it was, and nothing is left at the new place. `on_bytes` is told how much of a
/// copy is done, with writing and comparing as one half each.
pub fn relocate(
    from: &Path,
    mut to: Claim,
    size: u64,
    way: Way,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<PathBuf, Stay> {
    if size_of(from)?.len() != size {
        return Err(Stay::Changed);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Stay::Stopped);
    }
    match way {
        Way::Rename => {
            fs::rename(from, &to.path)?;
            to.used = true;
        }
        Way::Copy => copy_over(from, &mut to, size, cancel, on_bytes)?,
    }
    flush_dir(&to.path);
    flush_dir(from);
    Ok(to.path.clone())
}

/// A file that is deleted when it goes out of scope, unless it was given its name.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = delete(&self.0);
    }
}

/// The hidden name a copy has until it is checked.
fn partial_of(to: &Path) -> PathBuf {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let short: String = name.chars().take(180).collect();
    to.with_file_name(format!(
        ".{short}{}",
        footagefix_core::repair::partial_suffix()
    ))
}

fn copy_over(
    from: &Path,
    to: &mut Claim,
    size: u64,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<(), Stay> {
    let before = size_of(from)?;
    let temp = partial_of(&to.path);
    let mut out = File::options().write(true).create_new(true).open(&temp)?;
    let temp = Temp(temp);
    let mut input = File::open(from)?;
    let mut buf = vec![0u8; BLOCK];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stay::Stopped);
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        on_bytes(done / 2);
    }
    // Windows sets the times through a handle that may write.
    keep_facts(from, &temp.0, &before, &out);
    out.sync_all()?;
    drop(out);

    if done != size || !same_bytes(from, &temp.0, cancel, &mut |n| on_bytes(size / 2 + n / 2))? {
        return Err(Stay::BadCopy);
    }
    let after = size_of(from)?;
    if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
        return Err(Stay::Changed);
    }
    let _ = fs::set_permissions(&temp.0, before.permissions());
    // The copy takes the claimed name (it replaces the empty file), and is on the drive for sure
    // before the original goes.
    fs::rename(&temp.0, &to.path)?;
    to.used = true;
    flush_dir(&to.path);
    if let Err(e) = delete(from) {
        // A network drive can report an error for a file that it did delete. Then the copy is the
        // only one, so it goes only when the original is there for sure.
        if size_of(from).is_ok_and(|m| m.len() == size) {
            let _ = delete(&to.path);
            return Err(Stay::NotDeleted(e));
        }
    }
    Ok(())
}

/// Deletes a file. Windows refuses while it is read-only (a copy of a locked card often is).
fn delete(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        #[cfg(windows)]
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let old = fs::metadata(path)?.permissions();
            if !old.readonly() {
                return Err(e);
            }
            let mut open = old.clone();
            #[allow(clippy::permissions_set_readonly_false)]
            open.set_readonly(false);
            fs::set_permissions(path, open)?;
            fs::remove_file(path).inspect_err(|_| {
                let _ = fs::set_permissions(path, old);
            })
        }
        r => r,
    }
}

/// Gives a copy the dates of the original and, where the system has them, its permissions, tags and
/// comments (its permissions elsewhere follow once it is checked). What cannot be kept (a drive
/// without tags) is no reason to stop.
fn keep_facts(from: &Path, to: &Path, meta: &fs::Metadata, out: &File) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).ok();
        if let (Some(a), Some(b)) = (c(from), c(to)) {
            // SAFETY: both are valid C strings that live through the call; a null state is allowed.
            unsafe {
                libc::copyfile(
                    a.as_ptr(),
                    b.as_ptr(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_ACL | libc::COPYFILE_STAT | libc::COPYFILE_XATTR,
                );
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (from, to);
    let mut times = fs::FileTimes::new();
    if let Ok(t) = meta.modified() {
        times = times.set_modified(t);
    }
    #[cfg(target_os = "macos")]
    if let Ok(t) = meta.created() {
        use std::os::macos::fs::FileTimesExt;
        times = times.set_created(t);
    }
    #[cfg(windows)]
    if let Ok(t) = meta.created() {
        use std::os::windows::fs::FileTimesExt;
        times = times.set_created(t);
    }
    let _ = out.set_times(times);
}

/// Opens a file so that reading it asks the drive, not the computer's memory, where the system
/// can do that.
fn open_uncached(path: &Path) -> io::Result<File> {
    let f = File::open(path)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: a valid descriptor; the call only changes how this descriptor caches.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) };
    }
    Ok(f)
}

fn same_bytes(
    a: &Path,
    b: &Path,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<bool, Stay> {
    let (mut a, mut b) = (File::open(a)?, open_uncached(b)?);
    let (mut x, mut y) = (vec![0u8; BLOCK], vec![0u8; BLOCK]);
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stay::Stopped);
        }
        let (n, m) = (fill(&mut a, &mut x)?, fill(&mut b, &mut y)?);
        if x[..n] != y[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
        done += n as u64;
        on_bytes(done);
    }
}

/// Reads until the buffer is full or the file ends.
fn fill(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Asks the drive to keep the change of names in a file's folder. Windows has no such call.
fn flush_dir(file: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(volume::parent_dir(file)) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = volume::parent_dir(file);
}

/// Clears what a crash can leave of a move from `from` to `to`: the empty file that held the name
/// and a copy that was not checked. Only when the original is still at its place.
pub fn clear_leftovers(from: &Path, to: &Path) {
    if !from.is_file() {
        return;
    }
    let _ = fs::remove_file(partial_of(to));
    let empty = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() == 0);
    if empty(to) && !empty(from) {
        let _ = fs::remove_file(to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static GO: AtomicBool = AtomicBool::new(false);

    struct Dirs {
        _t: tempfile::TempDir,
        a: PathBuf,
        b: PathBuf,
    }

    /// Two folders; `a` holds `X.MP4` with 9 MB of numbers (more than one block).
    fn dirs() -> (Dirs, PathBuf, Vec<u8>) {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        let bytes: Vec<u8> = (0..9_000_000u32).map(|i| (i * 7 / 3) as u8).collect();
        let x = a.join("X.MP4");
        fs::write(&x, &bytes).unwrap();
        (Dirs { _t: t, a, b }, x, bytes)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_name_that_is_taken_is_never_written_over() {
        for way in [Way::Rename, Way::Copy] {
            let (d, x, bytes) = dirs();
            fs::write(d.b.join("X.MP4"), "other").unwrap();
            fs::write(d.b.join("X-2.MP4"), "").unwrap();
            let to = claim_free(&d.b, Path::new("X.MP4")).unwrap();
            let now = relocate(&x, to, bytes.len() as u64, way, &GO, &mut |_| {}).unwrap();
            assert_eq!(now, d.b.join("X-3.MP4"));
            assert_eq!(fs::read(&now).unwrap(), bytes);
            assert_eq!(fs::read(d.b.join("X.MP4")).unwrap(), b"other");
            assert_eq!(fs::read(d.b.join("X-2.MP4")).unwrap(), b"");
            assert_eq!(names(&d.a), [""; 0]);
            assert_eq!(names(&d.b), ["X-2.MP4", "X-3.MP4", "X.MP4"]);
            assert!(matches!(claim(&now), Err(Stay::Taken)));
        }
    }

    #[test]
    fn a_copy_keeps_the_date_and_tells_how_far_it_is() {
        let (d, x, bytes) = dirs();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        File::options()
            .write(true)
            .open(&x)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut last = 0;
        let to = claim(&d.b.join("X.MP4")).unwrap();
        let size = bytes.len() as u64;
        let now = relocate(&x, to, size, Way::Copy, &GO, &mut |n| {
            assert!(n >= last && n <= size, "{last} then {n}");
            last = n;
        })
        .unwrap();
        assert_eq!(last, size);
        assert_eq!(fs::metadata(&now).unwrap().modified().unwrap(), old);
    }

    /// A drive that keeps something else than was written: the original must stay, and the bad copy
    /// must go.
    #[test]
    fn a_copy_that_differs_is_deleted_and_the_original_stays() {
        let (d, x, bytes) = dirs();
        let to = claim(&d.b.join("X.MP4")).unwrap();
        let part = partial_of(to.path());
        let half = bytes.len() as u64 / 2;
        let mut spoiled = false;
        let r = relocate(&x, to, bytes.len() as u64, Way::Copy, &GO, &mut |n| {
            if n == half && !spoiled {
                use std::io::{Seek, SeekFrom};
                let mut f = File::options().write(true).open(&part).unwrap();
                f.seek(SeekFrom::Start(8_500_000)).unwrap();
                f.write_all(b"!!!!").unwrap();
                spoiled = true;
            }
        });
        assert!(spoiled && matches!(r, Err(Stay::BadCopy)), "{r:?}");
        assert_eq!(fs::read(&x).unwrap(), bytes);
        assert_eq!(names(&d.b), [""; 0]);
    }

    #[test]
    fn a_stop_in_the_middle_leaves_the_original_and_nothing_else() {
        let (d, x, bytes) = dirs();
        let stop = AtomicBool::new(false);
        let to = claim(&d.b.join("X.MP4")).unwrap();
        let r = relocate(&x, to, bytes.len() as u64, Way::Copy, &stop, &mut |_| {
            stop.store(true, Ordering::Relaxed)
        });
        assert!(matches!(r, Err(Stay::Stopped)), "{r:?}");
        assert_eq!(fs::read(&x).unwrap(), bytes);
        assert_eq!(names(&d.b), [""; 0]);
    }

    #[test]
    fn a_file_that_is_gone_or_changed_is_left_alone() {
        let (d, x, bytes) = dirs();
        let go = |from: &Path, size| {
            relocate(
                from,
                claim(&d.b.join("X.MP4")).unwrap(),
                size,
                Way::Rename,
                &GO,
                &mut |_| {},
            )
        };
        assert!(matches!(go(&x, 5), Err(Stay::Changed)));
        assert!(matches!(go(&d.a.join("Y.MP4"), 5), Err(Stay::Gone)));
        assert_eq!(fs::read(&x).unwrap(), bytes);
        assert_eq!(names(&d.b), [""; 0]);
    }

    /// The folder does not let the file go: nothing changes, and the claimed name is free again.
    #[cfg(unix)]
    #[test]
    fn a_locked_folder_keeps_its_file() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        for way in [Way::Rename, Way::Copy] {
            let (d, x, bytes) = dirs();
            mode(&d.a, 0o555);
            let to = claim(&d.b.join("X.MP4")).unwrap();
            let r = relocate(&x, to, bytes.len() as u64, way, &GO, &mut |_| {});
            mode(&d.a, 0o755);
            match way {
                Way::Rename => assert!(matches!(r, Err(Stay::Io(_))), "{r:?}"),
                Way::Copy => assert!(matches!(r, Err(Stay::NotDeleted(_))), "{r:?}"),
            }
            assert_eq!(fs::read(&x).unwrap(), bytes);
            assert_eq!(names(&d.b), [""; 0]);
        }
    }

    #[test]
    fn leftovers_of_a_crash_go_only_while_the_original_is_there() {
        let (d, x, _) = dirs();
        let to = d.b.join("X.MP4");
        fs::write(&to, "").unwrap();
        fs::write(partial_of(&to), "half").unwrap();
        clear_leftovers(&d.a.join("gone.MP4"), &to);
        assert_eq!(names(&d.b).len(), 2);
        clear_leftovers(&x, &to);
        assert_eq!(names(&d.b), [""; 0]);
        // A real file at the new place is never touched.
        fs::write(&to, "real").unwrap();
        clear_leftovers(&x, &to);
        assert_eq!(names(&d.b), ["X.MP4"]);
    }
}
