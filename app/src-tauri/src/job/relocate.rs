//! Moving one file without ever losing it or writing over another.
//!
//! - **The new name is claimed first.** Renaming a file on macOS and Linux silently replaces a file
//!   that has the new name. So an empty file is created there with "only if there is none"
//!   ([`claim`]), and only that empty file is ever replaced.
//! - **On the same drive** the file is renamed: it changes its place, no byte is read or written.
//! - **To another drive** ([`Way::Copy`]) it must be copied. The copy is written under a hidden
//!   name, flushed to the drive, read back **from the drive** ([`FromDrive`]) and compared with the
//!   original byte by byte. Only then does it get its name and is the original deleted. Until that
//!   moment every error and every stop deletes the copy and leaves the original. A drive that the
//!   copy cannot be read back from gets nothing.
//!
//! The original is only ever opened for reading.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use footagefix_core::volume;

use super::drive::{BLOCK, FromDrive, flush};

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
    /// The original, or its folder, may not be changed. Known before anything is copied.
    Locked,
    /// The copy was not the same as the original.
    BadCopy,
    /// The copy cannot be read back from the drive itself, so nobody can say that it is good.
    NoCheck(io::Error),
    /// A hidden half copy of an earlier try is there and cannot be deleted.
    Leftover(String),
    /// The copy is good, but the original could not be deleted. The copy was deleted again.
    NotDeleted(io::Error),
    /// Two whole files. Either they are of an earlier move and the original cannot be deleted:
    /// FootageFix cannot know who made the other one. Or this move copied the file, and the drive did
    /// not say whether the original is deleted. FootageFix deletes neither.
    Both,
    Stopped,
    Io(io::Error),
}

const LOCKED: &str = "The folder or the file is locked, or FootageFix may not change it.";

impl Stay {
    /// One plain sentence for the page (English; the page translates it).
    pub fn why(&self) -> String {
        match self {
            Stay::Gone => "The file is not there any more.".into(),
            Stay::Link => "This is a link to a file in another place.".into(),
            Stay::Changed => "The file changed since FootageFix read it.".into(),
            Stay::Taken => "Another file has its name there now.".into(),
            Stay::OtherDrive => "The new folder is on another drive.".into(),
            Stay::Locked => LOCKED.into(),
            Stay::NoCheck(e) => format!(
                "FootageFix cannot check a copy on that drive, so it does not move files there: {e}"
            ),
            Stay::Leftover(name) => format!(
                "A hidden half copy from an earlier try is in the way there, and FootageFix cannot \
                 delete it: {name}"
            ),
            Stay::BadCopy => {
                "The copy was not the same as the original, so the copy was deleted.".into()
            }
            Stay::NotDeleted(e) => {
                format!("The original could not be deleted, so the copy was deleted: {e}")
            }
            Stay::Both => "The same file is in both folders, and both stay: FootageFix could not \
                           delete the one that should go."
                .into(),
            Stay::Stopped => "You pressed Stop.".into(),
            Stay::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => LOCKED.into(),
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
            let r = ask_drive(|| fs::rename(from, &to.path));
            // When nobody knows whether it was renamed, the file with the new name can be the moved
            // one: it is not deleted. The next start clears it when it is only the empty one.
            to.used = !r.as_ref().is_err_and(refused);
            if let Err(e) = r
                && !(to.used
                    && matches!(size_of(from), Err(Stay::Gone))
                    && is_whole(&to.path, size))
            {
                return Err(e.into());
            }
        }
        Way::Copy => copy_over(from, &mut to, size, cancel, on_bytes)?,
    }
    flush_dir(&to.path);
    flush_dir(from);
    Ok(to.path.clone())
}

/// A copy that is deleted when it goes out of scope, unless it was given its name.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = delete_copy(&self.0);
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

/// Says no before hours of copying when the original could not be deleted after it.
fn may_leave(from: &Path) -> Result<(), Stay> {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const LOCKS: u32 =
            libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND;
        if fs::symlink_metadata(from)?.st_flags() & LOCKS != 0 {
            return Err(Stay::Locked);
        }
    }
    volume::check_writable(&volume::parent_dir(from)).map_err(|_| Stay::Locked)
}

/// Makes the hidden file for a copy. Its name belongs to the claimed name, so one that is there
/// already is what a crash left of an earlier try.
fn new_temp(to: &Path) -> Result<(File, Temp), Stay> {
    let temp = partial_of(to);
    let make = || File::options().write(true).create_new(true).open(&temp);
    let file = match make() {
        // Asked this way because Windows can say "access denied" for a name that is taken.
        Err(_) if fs::symlink_metadata(&temp).is_ok() => {
            let left = |_| Stay::Leftover(temp.display().to_string());
            delete_copy(&temp).map_err(left)?;
            make().map_err(left)?
        }
        r => r?,
    };
    Ok((file, Temp(temp)))
}

fn copy_over(
    from: &Path,
    to: &mut Claim,
    size: u64,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<(), Stay> {
    may_leave(from)?;
    let before = size_of(from)?;
    let (mut out, temp) = new_temp(&to.path)?;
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
        if done == 0 {
            // Can this drive be asked at all? Better to know now than after the last byte.
            flush(&out)?;
            FromDrive::open(&temp.0)
                .and_then(|mut r| r.block().map(|_| ()))
                .map_err(Stay::NoCheck)?;
        }
        done += n as u64;
        on_bytes(done / 2);
    }
    // Windows sets the times through a handle that may write.
    keep_facts(from, &temp.0, &before, &out);
    flush(&out)?;
    drop(out);
    on_bytes(size / 2);

    let mut told = |n| on_bytes(size / 2 + n / 2);
    if done != size || !same_bytes(from, &temp.0, size, cancel, &mut told)? {
        return Err(Stay::BadCopy);
    }
    unchanged(from, &before)?;
    let _ = fs::set_permissions(&temp.0, before.permissions());
    // The copy takes the claimed name (it replaces the empty file), and is on the drive for sure
    // before the original goes.
    fs::rename(&temp.0, &to.path)?;
    to.used = true;
    flush_dir(&to.path);
    let_go(from, &to.path, size)
}

fn unchanged(from: &Path, before: &fs::Metadata) -> Result<(), Stay> {
    let after = size_of(from)?;
    if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
        return Err(Stay::Changed);
    }
    Ok(())
}

/// Does what changes the original for good. The tests make its answer get lost here, as a network
/// drive can.
fn ask_drive(what: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    #[cfg(test)]
    if let Some(done) = LOST_ANSWER.take() {
        if done {
            what()?;
        }
        return Err(io::ErrorKind::TimedOut.into());
    }
    what()
}

#[cfg(test)]
thread_local! {
    /// The next [`ask_drive`] on this thread gives an error, after it did its work (`true`) or
    /// without it. `false` also stands for a drive whose old answer still shows the file.
    pub(super) static LOST_ANSWER: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// The drive said no, so it changed nothing. Any other error leaves that open: on a network drive the
/// work can be done and only the answer lost.
fn refused(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    // Another program has the file open. Rust has no kind for these two.
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    matches!(
        e.kind(),
        PermissionDenied | ReadOnlyFilesystem | ResourceBusy | CrossesDevices
    ) || cfg!(windows)
        && matches!(
            e.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        )
}

/// An ordinary file of this size, and not only the empty one that holds a name.
pub fn is_whole(path: &Path, size: u64) -> bool {
    size_of(path).is_ok_and(|m| m.len() == size)
}

/// Deletes the original, now that `copy`, which this move made, was checked. When the original cannot
/// go, the copy goes. When nobody knows whether it went, both stay.
fn let_go(from: &Path, copy: &Path, size: u64) -> Result<(), Stay> {
    let Err(e) = ask_drive(|| delete(from)) else {
        return Ok(());
    };
    // A network drive can report an error for a file that it did delete, and its old answer can still
    // show the file. Then the copy is the only one. So seeing the original is not enough to delete it.
    match size_of(from) {
        Err(Stay::Gone) => Ok(()),
        Ok(m) if refused(&e) && m.len() == size => {
            let _ = delete_copy(copy);
            Err(Stay::NotDeleted(e))
        }
        _ => Err(Stay::Both),
    }
}

/// Two whole files where a move should leave one: the computer stopped after the copy got its name
/// and before the original was deleted. One file with two paths (a linked folder, a folder that got
/// another name, a hard link) is no such pair: deleting "the original" would delete the only copy.
pub fn is_twin(from: &Path, copy: &Path) -> bool {
    matches!((size_of(from), size_of(copy)), (Ok(a), Ok(b)) if a.len() == b.len() && a.len() > 0)
        && two_files(from, copy)
}

/// True when the paths are two files for sure: another drive or another number on it.
fn two_files(a: &Path, b: &Path) -> bool {
    same_file::is_same_file(a, b).is_ok_and(|same| !same)
}

/// Ends such a move: when `copy` has every byte of the original on its drive, the original goes.
/// `false`, and nothing is changed, when it is another file, or the same one by another path.
/// `copy` is never changed: somebody else may have made it.
pub fn finish(
    from: &Path,
    copy: &Path,
    size: u64,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<bool, Stay> {
    let before = size_of(from)?;
    if before.len() != size || !is_twin(from, copy) {
        return Ok(false);
    }
    if !same_bytes(from, copy, size, cancel, on_bytes)? {
        return Ok(false);
    }
    may_leave(from).map_err(|_| Stay::Both)?;
    unchanged(from, &before)?;
    // Asked again: comparing a long recording takes minutes.
    if !is_twin(from, copy) {
        return Ok(false);
    }
    // A network drive can report an error for a file that it did delete.
    if delete(from).is_err() && !matches!(size_of(from), Err(Stay::Gone)) {
        return Err(Stay::Both);
    }
    flush_dir(from);
    Ok(true)
}

/// Deletes a copy that FootageFix made, also when it is locked, with what macOS keeps beside it.
fn delete_copy(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
            // SAFETY: a valid C string. It clears "Locked" on a file that is about to go.
            unsafe { libc::lchflags(c.as_ptr(), 0) };
        }
    }
    let r = delete(path);
    drop_companion(path);
    r
}

/// On drives without tags (exFAT, FAT), macOS keeps the tags of `X.MP4` in `._X.MP4`. Deletes that
/// file once `X.MP4` is gone. (`X.MP4` can be a folder too.)
pub fn drop_companion(path: &Path) {
    let Some(name) = path.file_name() else {
        return;
    };
    let mut own = std::ffi::OsString::from("._");
    own.push(name);
    let own = path.with_file_name(own);
    // The mark of an AppleDouble file, so that nothing else with such a name goes.
    let mut mark = [0u8; 4];
    let is_one = File::open(&own).is_ok_and(|mut f| f.read_exact(&mut mark).is_ok())
        && mark == [0x00, 0x05, 0x16, 0x07];
    if is_one && fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        let _ = fs::remove_file(own);
    }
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

/// Gives a copy the dates of the original and, where the system has them, its tags and comments. Its
/// permissions follow once it is checked. Not its "Locked" mark or its access rules: they could
/// keep FootageFix from naming or deleting its own copy. What cannot be kept (a drive without tags) is no
/// reason to stop.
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
                    libc::COPYFILE_XATTR,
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

/// Compares a copy, as it is on its drive, with the original. True only when all `size` bytes of both
/// were read and are the same.
fn same_bytes(
    from: &Path,
    copy: &Path,
    size: u64,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<bool, Stay> {
    let mut a = FromDrive::open_or_plain(from)?;
    let mut b = FromDrive::open(copy).map_err(Stay::NoCheck)?;
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stay::Stopped);
        }
        let x = a.block()?;
        if x != b.block().map_err(Stay::NoCheck)? {
            return Ok(false);
        }
        if x.is_empty() {
            return Ok(done == size);
        }
        done += x.len() as u64;
        on_bytes(done);
    }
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
    let _ = delete_copy(&partial_of(to));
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

    /// The folder does not let the file go: nothing changes, the claimed name is free again, and it is
    /// known before a byte is copied.
    #[cfg(unix)]
    #[test]
    fn a_locked_folder_keeps_its_file() {
        for way in [Way::Rename, Way::Copy] {
            let (d, x, bytes) = dirs();
            mode(&d.a, 0o555);
            let to = claim(&d.b.join("X.MP4")).unwrap();
            let r = relocate(&x, to, bytes.len() as u64, way, &GO, &mut |n| {
                panic!("copied {n} bytes for nothing")
            });
            mode(&d.a, 0o755);
            assert_eq!(r.unwrap_err().why(), LOCKED);
            assert_eq!(fs::read(&x).unwrap(), bytes);
            assert_eq!(names(&d.b), [""; 0]);
        }
    }

    /// The folder is locked while its file is copied: the checked copy goes, the original stays.
    #[cfg(unix)]
    #[test]
    fn an_original_that_cannot_be_deleted_is_the_only_one() {
        let (d, x, bytes) = dirs();
        let to = claim(&d.b.join("X.MP4")).unwrap();
        let r = relocate(&x, to, bytes.len() as u64, Way::Copy, &GO, &mut |_| {
            mode(&d.a, 0o555)
        });
        mode(&d.a, 0o755);
        assert!(matches!(r, Err(Stay::NotDeleted(_))), "{r:?}");
        assert_eq!(fs::read(&x).unwrap(), bytes);
        assert_eq!(names(&d.b), [""; 0]);
    }

    /// The answer of a network drive got lost: nobody knows whether the original is deleted, and a
    /// look at it can give an old answer. So the checked copy, maybe the only one, stays.
    #[test]
    fn a_lost_answer_to_the_delete_never_costs_the_copy() {
        for deleted in [false, true] {
            let (d, x, bytes) = dirs();
            let size = bytes.len() as u64;
            let copy = d.b.join("X.MP4");
            LOST_ANSWER.set(Some(deleted));
            let to = claim(&copy).unwrap();
            let r = relocate(&x, to, size, Way::Copy, &GO, &mut |_| {});
            assert_eq!(LOST_ANSWER.take(), None);
            assert!(copy.exists(), "{r:?}: the copy is gone");
            assert!(fs::read(&copy).unwrap() == bytes);
            if deleted {
                assert_eq!(r.unwrap(), copy);
            } else {
                assert!(matches!(r, Err(Stay::Both)), "{r:?}");
                assert!(fs::read(&x).unwrap() == bytes);
                // The next try ends the move.
                assert!(finish(&x, &copy, size, &GO, &mut |_| {}).unwrap());
            }
            assert!(!x.exists());
            assert_eq!(names(&d.b), ["X.MP4"]);
        }
    }

    /// The same for a rename. The empty file with the new name may be the moved file by now, so it is
    /// not deleted.
    #[test]
    fn a_lost_answer_to_the_rename_never_costs_the_file() {
        for renamed in [false, true] {
            let (d, x, bytes) = dirs();
            let new = d.b.join("X.MP4");
            LOST_ANSWER.set(Some(renamed));
            let to = claim(&new).unwrap();
            let r = relocate(&x, to, bytes.len() as u64, Way::Rename, &GO, &mut |_| {});
            assert_eq!(LOST_ANSWER.take(), None);
            assert!(new.exists(), "{r:?}: the new name was deleted");
            if renamed {
                assert_eq!(r.unwrap(), new);
                assert!(!x.exists() && fs::read(&new).unwrap() == bytes);
            } else {
                assert!(matches!(r, Err(Stay::Io(_))), "{r:?}");
                assert!(fs::read(&x).unwrap() == bytes);
                // The next start sees what is true, and clears the name.
                clear_leftovers(&x, &new);
                assert_eq!(names(&d.b), [""; 0]);
            }
        }
    }

    #[cfg(unix)]
    fn mode(p: &Path, m: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap()
    }

    #[cfg(target_os = "macos")]
    fn lock(p: &Path, on: bool) {
        let flag = if on { "uchg" } else { "nouchg" };
        let mut c = std::process::Command::new("chflags");
        assert!(c.arg(flag).arg(p).status().unwrap().success());
    }

    /// "Locked" in the Finder. The lock went to the hidden copy too, which then could be neither named
    /// nor deleted, and every later try said that the name is taken.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_locked_file_stays_and_leaves_no_copy() {
        for way in [Way::Rename, Way::Copy] {
            let (d, x, bytes) = dirs();
            lock(&x, true);
            for _ in 0..2 {
                let to = claim(&d.b.join("X.MP4")).unwrap();
                let r = relocate(&x, to, bytes.len() as u64, way, &GO, &mut |_| {});
                assert_eq!(r.unwrap_err().why(), LOCKED);
                assert_eq!(names(&d.b), [""; 0]);
            }
            lock(&x, false);
            let to = claim(&d.b.join("X.MP4")).unwrap();
            relocate(&x, to, bytes.len() as u64, way, &GO, &mut |_| {}).unwrap();
            assert_eq!(names(&d.b), ["X.MP4"]);
        }
    }

    /// A half copy that a crash left goes, also a locked one. What cannot go is named.
    #[test]
    fn an_old_half_copy_is_no_reason_to_stop() {
        let (d, x, bytes) = dirs();
        let part = partial_of(&d.b.join("X.MP4"));
        fs::create_dir(&part).unwrap();
        fs::write(part.join("in the way"), "").unwrap();
        let go = || {
            let to = claim(&d.b.join("X.MP4")).unwrap();
            relocate(&x, to, bytes.len() as u64, Way::Copy, &GO, &mut |_| {})
        };
        let why = go().unwrap_err().why();
        assert!(
            why.contains("hidden half copy") && why.contains(".X.MP4"),
            "{why}"
        );
        assert_eq!(names(&d.b).len(), 1);
        fs::remove_dir_all(&part).unwrap();

        fs::write(&part, "half").unwrap();
        let mut p = fs::metadata(&part).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&part, p).unwrap();
        #[cfg(target_os = "macos")]
        lock(&part, true);
        go().unwrap();
        assert_eq!(names(&d.b), ["X.MP4"]);
        assert_eq!(fs::read(d.b.join("X.MP4")).unwrap(), bytes);
    }

    /// The drive keeps other bytes than it was given, after they were flushed. Only a read from the
    /// drive itself shows that: the computer's memory still has the right ones.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_copy_that_went_bad_on_the_drive_keeps_the_original() {
        use super::super::drive::testing::{Image, KINDS, film};
        for kind in KINDS {
            let Some(image) = Image::new(kind) else {
                continue;
            };
            let (d, x, _) = dirs();
            let bytes = film(9 << 20);
            fs::write(&x, &bytes).unwrap();
            let half = bytes.len() as u64 / 2;
            let (mut at_half, mut changed) = (0, 0);
            let to = claim(&image.top.join("X.MP4")).unwrap();
            let r = relocate(&x, to, bytes.len() as u64, Way::Copy, &GO, &mut |n| {
                at_half += (n == half) as u32;
                // The second time, the copy is whole and on the drive.
                if n == half && at_half == 2 {
                    changed = image.spoil(&bytes[8 << 20..(8 << 20) + 4096]);
                }
            });
            assert_eq!(changed, 1, "{kind}");
            assert!(matches!(r, Err(Stay::BadCopy)), "{kind}: {r:?}");
            assert_eq!(fs::read(&x).unwrap(), bytes);
            let left: Vec<String> = names(&image.top)
                .into_iter()
                .filter(|n| n.contains("X.MP4"))
                .collect();
            assert_eq!(left, [""; 0], "{kind}");
            // Without the damage it goes there, and back.
            let there = image.top.join("X.MP4");
            relocate(
                &x,
                claim(&there).unwrap(),
                bytes.len() as u64,
                Way::Copy,
                &GO,
                &mut |_| {},
            )
            .unwrap();
            assert_eq!(names(&d.a), [""; 0]);
            assert!(fs::read(&there).unwrap() == bytes, "{kind}");
        }
    }

    #[test]
    fn two_whole_files_become_one_only_when_they_are_the_same() {
        let (d, x, bytes) = dirs();
        let size = bytes.len() as u64;
        let copy = d.b.join("X.MP4");
        let mut other = bytes.clone();
        *other.last_mut().unwrap() ^= 1;
        fs::write(&copy, &other).unwrap();
        assert!(is_twin(&x, &copy));
        assert!(!finish(&x, &copy, size, &GO, &mut |_| {}).unwrap());
        assert!(x.is_file() && copy.is_file());
        fs::write(&copy, &bytes).unwrap();
        assert!(finish(&x, &copy, size, &GO, &mut |_| {}).unwrap());
        assert!(!x.exists());
        assert!(fs::read(&copy).unwrap() == bytes);
    }

    /// The reviewer's case: the second path led to the same file, so the only copy was deleted.
    #[test]
    fn one_file_with_two_paths_is_never_deleted() {
        let (d, x, bytes) = dirs();
        let size = bytes.len() as u64;
        let hard = d.b.join("X.MP4");
        fs::hard_link(&x, &hard).unwrap();
        let mut others = vec![hard, x.clone(), d.b.join("../a/X.MP4")];
        #[cfg(unix)]
        {
            let link = d.b.join("link");
            std::os::unix::fs::symlink(&d.a, &link).unwrap();
            others.push(link.join("X.MP4"));
        }
        // A drive that takes capital and small letters as one.
        let caps = d.a.join("x.mp4");
        if caps.exists() {
            others.push(caps);
        }
        for other in others {
            assert!(!is_twin(&x, &other), "{other:?}");
            for (from, to) in [(&x, &other), (&other, &x)] {
                let r = finish(from, to, size, &GO, &mut |_| {});
                assert!(matches!(r, Ok(false)), "{other:?}: {r:?}");
            }
            assert!(fs::read(&x).unwrap() == bytes, "{other:?}");
            assert!(fs::read(&other).unwrap() == bytes, "{other:?}");
        }
    }

    /// The second file may be one that the person made: it stays, whatever happens to the first.
    #[cfg(unix)]
    #[test]
    fn when_the_original_cannot_go_both_files_stay() {
        let (d, x, bytes) = dirs();
        let size = bytes.len() as u64;
        let copy = d.b.join("X.MP4");
        fs::write(&copy, &bytes).unwrap();
        let both = |r: Result<bool, Stay>| {
            assert!(matches!(r, Err(Stay::Both)), "{r:?}");
            assert!(fs::read(&x).unwrap() == bytes && fs::read(&copy).unwrap() == bytes);
        };
        // Locked before, and locked while the files are compared.
        mode(&d.a, 0o555);
        both(finish(&x, &copy, size, &GO, &mut |_| {}));
        mode(&d.a, 0o755);
        both(finish(&x, &copy, size, &GO, &mut |_| mode(&d.a, 0o555)));
        mode(&d.a, 0o755);
        #[cfg(target_os = "macos")]
        for locked in [&x, &copy] {
            lock(locked, true);
            let r = finish(&x, &copy, size, &GO, &mut |_| {});
            lock(locked, false);
            if locked == &x {
                both(r);
            } else {
                assert!(r.unwrap() && !x.exists());
            }
        }
        assert!(fs::read(&copy).unwrap() == bytes);
    }

    #[test]
    fn only_every_byte_makes_two_files_the_same() {
        let (d, x, bytes) = dirs();
        let copy = d.b.join("X.MP4");
        fs::write(&copy, &bytes).unwrap();
        let size = bytes.len() as u64;
        let same = |size| same_bytes(&x, &copy, size, &GO, &mut |_| {}).unwrap();
        assert!(same(size));
        assert!(!same(size + 1) && !same(size - 1));
        fs::write(&copy, &bytes[..bytes.len() - 1]).unwrap();
        assert!(!same(size) && !same(size - 1));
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
