//! Neutral paths for the engine and ffmpeg, the scratch folder, and the folder of the socket.
//!
//! On macOS and Linux every user can read every process's arguments, so ffmpeg must not be
//! started with a real path. The broker makes a private folder of links named by id and works
//! through those. On Windows another user cannot read them, and links need a special right:
//! real paths are used there.
//!
//! The engine and ffmpeg also write scratch files, and those hold real sound and pictures. So
//! the temporary folder of the whole process must be private ([`private_temp`]).
//!
//! ```text
//! /tmp/footagefix-agent-1f2e3d/     others may pass through, not list. A container gets it.
//!   s                               the socket, and nothing else. It stays until the session is
//!                                   deleted: nobody else can then listen there. The broker that
//!                                   uses the folder holds a lock on the folder itself
//! /tmp/footagefix-agent-9c8b7a-p/   only this user; a new one at each start; TMPDIR
//!   mark                            tells the session that this folder is its own
//!   in/f_….mp4  -> the original
//!   healthy/f_….mp4 -> a healthy original
//!   out -> <out>/.footagefix-agent/attempts
//! ```

use std::io;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Mutex;

#[cfg(unix)]
use crate::session::{Lock, is_locked, lock_soon, own_file, try_lock};
use crate::session::{PathText, Session};
use crate::wire::{Id, IdKind};

/// Names the folder that holds these folders, instead of `/tmp`.
pub const BASE_ENV: &str = "FOOTAGEFIX_AGENT_TMP";

fn above() -> PathBuf {
    std::env::var_os(BASE_ENV).map_or_else(|| "/tmp".into(), PathBuf::from)
}

const NAME: &str = "footagefix-agent-";

/// A new name for the socket's folder.
pub(crate) fn random_name() -> String {
    format!("{NAME}{}", &Id::random(IdKind::Job).as_str()[2..])
}

/// Whether `s` has exactly the form of [`random_name`].
pub(crate) fn is_socket_name(s: &str) -> bool {
    s.strip_prefix(NAME)
        .is_some_and(|x| Id::parse(&format!("j_{x}")).is_some())
}

/// Whether version 1 made this name; `forget` still removes it.
fn is_old_socket_name(s: &str) -> bool {
    s.strip_prefix(NAME)
        .is_some_and(|x| x.len() == 10 && x.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A real folder, not a link, that belongs to this user.
#[cfg(unix)]
fn is_mine(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    dir.symlink_metadata()
        // SAFETY: no arguments, cannot fail.
        .is_ok_and(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() })
}

#[cfg(not(unix))]
fn is_mine(_: &Path) -> bool {
    false
}

#[cfg(unix)]
fn is_socket(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    p.symlink_metadata()
        .is_ok_and(|m| m.file_type().is_socket())
}

/// This user's folder with a socket at most.
#[cfg(unix)]
fn is_socket_folder(dir: &Path) -> bool {
    let only_socket = |e: io::Result<std::fs::DirEntry>| {
        e.is_ok_and(|e| e.file_name() == "s" && is_socket(&e.path()))
    };
    is_mine(dir) && std::fs::read_dir(dir).is_ok_and(|mut l| l.all(only_socket))
}

/// Takes a socket's folder for this program. `None` when it is another kind of folder, or when a
/// broker uses it: it holds the lock, or listens there (versions up to 0.3.0 take no lock). The
/// lock of a broker that crashed has ended with it.
#[cfg(unix)]
fn take_socket_folder(dir: &Path) -> Option<Lock> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .ok()?;
    let lock = lock_soon(&f).then(|| Lock(f))?;
    // Another program can have deleted the folder before the lock was taken.
    let (held, now) = (lock.0.metadata().ok()?, dir.symlink_metadata().ok()?);
    let free = (held.dev(), held.ino()) == (now.dev(), now.ino())
        && is_socket_folder(dir)
        && std::os::unix::net::UnixStream::connect(dir.join("s")).is_err();
    free.then_some(lock)
}

/// Deletes a socket's folder that no broker uses, and nothing else.
#[cfg(unix)]
fn remove_socket_folder(dir: &Path) {
    if let Some(_lock) = take_socket_folder(dir) {
        let _ = std::fs::remove_file(dir.join("s"));
        let _ = std::fs::remove_dir(dir);
    }
}

/// The file in a private folder with the random text that only its session has too. The broker
/// that uses the folder holds a lock on it.
#[cfg(unix)]
const MARK: &str = "mark";

/// The file of the mark, when `dir` is a private folder with this mark.
#[cfg(unix)]
fn marked(dir: &Path, mark: &str) -> Option<std::fs::File> {
    use std::io::Read;
    if !is_private_temp(dir) || !is_mine(dir) {
        return None;
    }
    let f = own_file(&dir.join(MARK), std::fs::OpenOptions::new().read(true)).ok()?;
    let mut text = String::new();
    (&f).take(100).read_to_string(&mut text).ok()?;
    (text.len() == 64 && text == mark).then_some(f)
}

/// Makes the file of the mark. It is locked before the text is in it.
#[cfg(unix)]
fn write_mark(dir: &Path, mark: &str) -> io::Result<Lock> {
    use std::io::Write;
    let mut f = crate::session::new_file(&dir.join(MARK))?;
    try_lock(&f);
    f.write_all(mark.as_bytes())?;
    Ok(Lock(f))
}

/// Whether version 1 made `dir` for this session. It has no mark, and its link leads to the real
/// folder of attempts of this session. The caller holds the session's lock, so that run has ended.
#[cfg(unix)]
fn is_old_private(dir: &Path, attempts: &Path) -> bool {
    let to = dir.join("out").canonicalize().ok();
    // After the link: a folder with a mark gets the mark first and loses it last.
    let no_mark =
        (dir.join(MARK).symlink_metadata()).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    no_mark
        && attempts.symlink_metadata().is_ok_and(|m| m.is_dir())
        && to.is_some()
        && to == attempts.canonicalize().ok()
}

/// Deletes what is in a private folder, except the mark. False when something is still there.
#[cfg(unix)]
fn empty_private(dir: &Path) -> bool {
    let others = || {
        let list = std::fs::read_dir(dir).into_iter().flatten().flatten();
        list.filter(|e| e.file_name() != MARK)
    };
    for e in others() {
        let _ = if e.file_type().is_ok_and(|t| t.is_dir()) {
            std::fs::remove_dir_all(e.path())
        } else {
            std::fs::remove_file(e.path())
        };
    }
    others().next().is_none()
}

/// Deletes a private folder that belongs to this session: this broker made it and holds its lock
/// (`held`), or it has the session's mark, wherever the output folder is now, and no broker uses
/// it. For a session of version 1 see [`is_old_private`]. Any other folder stays, an empty one too:
/// a broker that is just starting can have made it.
///
/// A program that is just ending can still make a file here. So this looks again for a moment, and
/// the mark goes last: a folder that stays can be found again. Its lock is returned then.
#[cfg(unix)]
fn remove_private(
    dir: &Path,
    mark: Option<&str>,
    attempts: &Path,
    held: Option<Lock>,
) -> Option<Lock> {
    if !is_private_temp(dir) || !is_mine(dir) {
        return None;
    }
    let Some(mark) = mark else {
        if is_old_private(dir, attempts) {
            let _ = std::fs::remove_dir_all(dir);
        }
        return None;
    };
    // Not while another broker uses it: that one has a copy of this session.
    let mut lock = held.or_else(|| marked(dir, mark).filter(try_lock).map(Lock))?;
    for wait in [0, 10, 40, 150, 500] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        if !empty_private(dir) {
            continue;
        }
        let _ = std::fs::remove_file(dir.join(MARK));
        match std::fs::remove_dir(dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {}
            _ => return None,
        }
        // A file came in between.
        if let Ok(l) = write_mark(dir, mark) {
            lock = l;
        }
    }
    Some(lock)
}

/// A new folder that only this user can open, for scratch files. The program that starts the
/// broker makes it and gives it to the broker's process as `TMPDIR`; the session deletes it.
#[cfg(unix)]
pub fn private_temp() -> io::Result<PathBuf> {
    private_in(&above())
}

#[cfg(unix)]
fn private_in(above: &Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = std::path::absolute(above)?.join(random_name() + "-p");
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// True for a folder that [`private_temp`] made.
#[cfg(unix)]
fn is_private_temp(p: &Path) -> bool {
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    p.is_absolute() && name.strip_suffix("-p").is_some_and(is_socket_name)
}

pub struct Links {
    /// The folder of the socket.
    #[cfg_attr(not(unix), allow(dead_code))]
    base: Option<PathBuf>,
    /// The lock of that folder, while this broker uses it.
    #[cfg(unix)]
    base_held: Option<Lock>,
    /// The folder of the links. `None` on Windows.
    private: Option<PathBuf>,
    #[cfg_attr(not(unix), allow(dead_code))]
    mark: Option<String>,
    /// The file of the mark, locked while the folder is in use.
    #[cfg(unix)]
    held: Mutex<Option<Lock>>,
    #[cfg_attr(not(unix), allow(dead_code))]
    attempts: PathBuf,
}

impl Links {
    /// Makes the folders. On macOS and Linux there is no way to work without them.
    #[cfg(unix)]
    pub fn make(s: &mut Session) -> io::Result<Links> {
        use std::os::unix::fs::MetadataExt;
        // What a run that was killed left behind. The socket's folder stays: a container may
        // have it open.
        let left = Links::left_by(
            s.folder(),
            &s.link_name,
            s.private_dir.as_ref(),
            s.private_mark.clone(),
        );
        if left.in_use() {
            // By a broker on another copy of the output folder. That one keeps its place.
            s.move_socket();
        } else {
            left.close();
        }
        let temp = std::env::temp_dir();
        // The tests of this crate run in one process, without the program that sets the folder.
        #[cfg(test)]
        let temp = {
            let t = temp.join(format!("footagefix-test-{}", std::process::id()));
            crate::session::private_dir(&t)?;
            t
        };
        let m = std::fs::metadata(&temp)?;
        // SAFETY: no arguments, cannot fail.
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "other users can open the temporary folder (TMPDIR)",
            ));
        }
        let private = if is_private_temp(&temp) {
            temp
        } else {
            private_in(&temp)?
        };
        s.private_dir = Some(PathText::new(&private));
        let mark = crate::session::random_hex();
        s.private_mark = Some(mark.clone());
        // First saved, so that `forget` finds the folder after a crash too.
        s.save()?;
        let held = Links::fill(&private, s, &mark)?;
        let (mut base, mut base_held) = (None, None);
        for _ in 0..3 {
            let dir = std::path::absolute(above())?.join(&s.link_name);
            if let Ok(lock) = Links::socket_folder(&dir, s.socket_made) {
                s.socket_made = true;
                (base, base_held) = (Some(dir), Some(lock));
                break;
            }
            // The name is taken, by another user or a running broker, or the folder was deleted, so
            // that somebody else could have had it.
            s.move_socket();
        }
        Ok(Links {
            base,
            base_held,
            private: Some(private),
            mark: Some(mark),
            held: Mutex::new(Some(held)),
            attempts: s.folder().join("attempts"),
        })
    }

    #[cfg(not(unix))]
    pub fn make(s: &mut Session) -> io::Result<Links> {
        Ok(Links {
            base: None,
            private: None,
            mark: None,
            attempts: s.folder().join("attempts"),
        })
    }

    #[cfg(unix)]
    fn socket_folder(dir: &Path, made_before: bool) -> io::Result<Lock> {
        use std::os::unix::fs::DirBuilderExt;
        if !made_before {
            std::fs::DirBuilder::new().mode(0o711).create(dir)?;
        }
        let lock = take_socket_folder(dir).ok_or(io::ErrorKind::NotFound)?;
        // Of a run that was killed.
        let _ = std::fs::remove_file(dir.join("s"));
        crate::session::set_mode(dir, 0o711)?;
        Ok(lock)
    }

    #[cfg(unix)]
    fn fill(p: &Path, s: &Session, mark: &str) -> io::Result<Lock> {
        let held = write_mark(p, mark)?;
        std::fs::create_dir(p.join("in"))?;
        std::fs::create_dir(p.join("healthy"))?;
        std::os::unix::fs::symlink(s.folder().join("attempts"), p.join("out"))?;
        Ok(held)
    }

    /// Where the socket goes.
    #[cfg(unix)]
    pub fn socket(&self) -> Option<PathBuf> {
        self.base.as_ref().map(|b| b.join("s"))
    }

    /// Fails when the link cannot be made: the real path is never used instead.
    fn link(&self, folder: &str, id: &Id, real: &Path) -> io::Result<PathBuf> {
        let Some(private) = &self.private else {
            return Ok(real.to_path_buf());
        };
        const KEEP: [&str; 14] = [
            "dat", "mp4", "mov", "m4v", "rsv", "mdt", "insv", "lrf", "lrv", "3gp", "mts", "m2ts",
            "mxf", "avi",
        ];
        let ext = real
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .and_then(|e| KEEP.into_iter().find(|k| *k == e))
            .unwrap_or("bin");
        let at = private.join(folder).join(format!("{id}.{ext}"));
        #[cfg(unix)]
        if at.symlink_metadata().is_err() {
            std::os::unix::fs::symlink(real, &at)?;
        }
        Ok(at)
    }

    /// A neutral path to an original.
    pub fn input(&self, id: &Id, real: &Path) -> io::Result<PathBuf> {
        self.link("in", id, real)
    }

    /// Offers a healthy original as a source of settings.
    pub fn add_healthy(&self, id: &Id, real: &Path) {
        if self.private.is_some() {
            let _ = self.link("healthy", id, real);
        }
    }

    /// The folder of healthy files, or `None` when there are no links.
    pub fn healthy(&self) -> Option<PathBuf> {
        self.private.as_ref().map(|b| b.join("healthy"))
    }

    /// A neutral path to an attempt's file.
    pub fn attempt(&self, id: &Id, real: &Path) -> PathBuf {
        match &self.private {
            Some(b) => b.join("out").join(format!("{id}.mp4")),
            None => real.to_path_buf(),
        }
    }

    /// Deletes the links, the scratch files and the socket. The socket's folder stays, so that
    /// nobody else can listen at the address that agents have.
    pub fn close(&self) {
        #[cfg(unix)]
        {
            if let Some(p) = &self.private {
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                *held = remove_private(p, self.mark.as_deref(), &self.attempts, held.take());
            }
            let base = self.base.as_ref().filter(|_| self.base_held.is_some());
            if let Some(b) = base.filter(|b| is_socket_folder(b)) {
                let _ = std::fs::remove_file(b.join("s"));
            }
        }
    }

    /// Deletes both folders, for `forget`. One that a broker uses stays.
    pub fn remove(&self) {
        self.close();
        #[cfg(unix)]
        if let Some(b) = &self.base {
            remove_socket_folder(b);
        }
    }

    /// Takes a healthy file away that is not there any more.
    pub fn remove_healthy(&self, id: &Id) {
        let Some(d) = self.healthy() else { return };
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().file_stem().is_some_and(|s| s == id.as_str()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// Whether a broker uses the private folder now.
    #[cfg(unix)]
    fn in_use(&self) -> bool {
        let file = (self.private.as_ref()).and_then(|p| marked(p, self.mark.as_ref()?));
        file.is_some_and(|f| is_locked(&f))
    }

    /// The folders that the session in `folder` used last.
    fn left_by(
        folder: &Path,
        link_name: &str,
        private: Option<&PathText>,
        mark: Option<String>,
    ) -> Links {
        let named = is_socket_name(link_name) || is_old_socket_name(link_name);
        Links {
            base: Some(above().join(link_name)).filter(|b| named && is_mine(b)),
            #[cfg(unix)]
            base_held: None,
            private: private
                .map(|p| p.path().to_path_buf())
                .filter(|p| *p != std::env::temp_dir()),
            mark,
            #[cfg(unix)]
            held: Mutex::new(None),
            attempts: folder.join("attempts"),
        }
    }

    /// The same for `forget`, also when the session is damaged or from another version: what
    /// its file says is only used when it names folders of this kind.
    pub fn of(folder: &Path) -> Option<Links> {
        #[derive(serde::Deserialize)]
        struct Left {
            link_name: String,
            private_dir: Option<PathText>,
            private_mark: Option<String>,
        }
        let l: Left = serde_json::from_slice(&crate::session::read_own(folder).ok()?).ok()?;
        let links = Links::left_by(folder, &l.link_name, l.private_dir.as_ref(), l.private_mark);
        #[cfg(unix)]
        if links.in_use() {
            return None;
        }
        Some(links)
    }
}

/// The broker and its worker have ended, so nobody writes to the private folder any more. Deletes it
/// when [`Links::close`] could not, or was not called.
#[cfg(unix)]
impl Drop for Links {
    fn drop(&mut self) {
        let held = self.held.get_mut().unwrap_or_else(|e| e.into_inner());
        if held.is_some() {
            self.close();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::session::unlock;

    #[test]
    fn only_names_of_the_right_form() {
        assert!(is_socket_name(&random_name()));
        for bad in [
            "",
            "footagefix-agent-",
            "footagefix-agent-..",
            "footagefix-agent-bcdfghjkm",
            "footagefix-agent-bcdfghjkm'",
            "footagefix-agent-bcdfghj/kmn",
            "/footagefix-agent-bcdfghjkmn",
            "footagefix-agent-bcdfghjkmn-p",
        ] {
            assert!(!is_socket_name(bad), "{bad}");
        }
        assert!(is_private_temp(&Path::new("/x").join(random_name() + "-p")));
        assert!(!is_private_temp(Path::new("/x/footagefix-agent-Films-p")));
    }

    /// A process that another thread is starting has a copy of every open file for a moment.
    #[test]
    fn closing_deletes_the_links_while_a_copy_of_the_mark_is_open() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(random_name() + "-p");
        std::fs::create_dir_all(p.join("in")).unwrap();
        let mark = "a".repeat(64);
        std::fs::write(p.join(MARK), &mark).unwrap();
        let held = std::fs::File::open(p.join(MARK)).unwrap();
        assert!(try_lock(&held));
        let copy = held.try_clone().unwrap();
        let links = Links {
            base: None,
            base_held: None,
            private: Some(p.clone()),
            mark: Some(mark),
            held: Mutex::new(Some(Lock(held))),
            attempts: t.path().join("attempts"),
        };
        links.close();
        assert!(!p.exists());
        drop(copy);
    }

    /// A folder with a mark belongs to the session that has the mark, and to no other.
    #[test]
    fn a_marked_folder_is_not_taken_for_an_old_one() {
        let t = tempfile::tempdir().unwrap();
        let attempts = t.path().join("attempts");
        std::fs::create_dir(&attempts).unwrap();
        let p = t.path().join(random_name() + "-p");
        std::fs::create_dir_all(p.join("in")).unwrap();
        std::os::unix::fs::symlink(&attempts, p.join("out")).unwrap();
        let lock = write_mark(&p, &"a".repeat(64)).unwrap();
        remove_private(&p, None, &attempts, None);
        assert!(p.join("in").is_dir(), "in use");
        drop(lock);
        remove_private(&p, None, &attempts, None);
        assert!(p.join("in").is_dir(), "not in use");
        // One of version 1. Links in the session folder are not followed.
        std::fs::remove_file(p.join(MARK)).unwrap();
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&attempts, &link).unwrap();
        remove_private(&p, None, &link, None);
        assert!(p.join("in").is_dir(), "a link");
        remove_private(&p, None, &attempts, None);
        assert!(!p.exists() && attempts.is_dir());
        // An empty one can be of a broker that is just starting.
        std::fs::create_dir(&p).unwrap();
        remove_private(&p, None, &attempts, None);
        remove_private(&p, Some(&"a".repeat(64)), &attempts, None);
        assert!(p.is_dir());
    }

    /// Something still writes scratch files while the folder is deleted. The folder goes, or it
    /// keeps its mark and goes when that has ended.
    #[test]
    fn a_folder_that_is_written_to_is_not_lost() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for _ in 0..4 {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(random_name() + "-p");
            std::fs::create_dir_all(p.join("in")).unwrap();
            let mark = "a".repeat(64);
            let links = Links {
                base: None,
                base_held: None,
                private: Some(p.clone()),
                held: Mutex::new(Some(write_mark(&p, &mark).unwrap())),
                mark: Some(mark.clone()),
                attempts: t.path().join("attempts"),
            };
            let stop = AtomicBool::new(false);
            std::thread::scope(|s| {
                s.spawn(|| {
                    for n in (0..100).cycle() {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let _ = std::fs::write(p.join(n.to_string()), b"sound");
                    }
                });
                std::thread::sleep(std::time::Duration::from_millis(5));
                links.close();
                let known = marked(&p, &mark).is_some();
                stop.store(true, Ordering::Relaxed);
                assert!(known || !p.exists(), "nothing can find the folder again");
            });
            drop(links);
            assert!(!p.exists());
        }
    }

    /// A socket's folder is deleted or taken over only when no broker uses it.
    #[test]
    fn a_socket_folder_in_use_stays() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(random_name());
        let there = || dir.join("s").symlink_metadata().is_ok();
        let lock = Links::socket_folder(&dir, false).unwrap();
        // The file stays when its listener ends, as after a crash.
        drop(std::os::unix::net::UnixListener::bind(dir.join("s")).unwrap());
        remove_socket_folder(&dir);
        assert!(there() && Links::socket_folder(&dir, true).is_err(), "lock");
        drop(lock);
        // The next run takes the folder over.
        drop(Links::socket_folder(&dir, true).unwrap());
        assert!(dir.is_dir() && !there());
        // One that listens and has no lock.
        let listener = std::os::unix::net::UnixListener::bind(dir.join("s")).unwrap();
        remove_socket_folder(&dir);
        assert!(
            there() && Links::socket_folder(&dir, true).is_err(),
            "listens"
        );
        drop(listener);
        remove_socket_folder(&dir);
        assert!(!dir.exists());
    }

    #[test]
    fn a_folder_with_other_files_stays() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(random_name());
        std::fs::create_dir_all(dir.join("deep")).unwrap();
        remove_socket_folder(&dir);
        assert!(dir.join("deep").is_dir());
        // A private folder that is not of this session.
        let p = t.path().join(random_name() + "-p");
        std::fs::create_dir_all(p.join("deep")).unwrap();
        let mark = "a".repeat(64);
        remove_private(&p, None, t.path(), None);
        remove_private(&p, Some(&mark), t.path(), None);
        for other in ["".into(), "b".repeat(64), "a".repeat(65)] {
            std::fs::write(p.join(MARK), &other).unwrap();
            remove_private(&p, Some(&mark), t.path(), None);
            assert!(p.join("deep").is_dir(), "{other}");
        }
        // The right mark, but in a link, in use, or in a folder with another name.
        let elsewhere = t.path().join("mark");
        std::fs::write(&elsewhere, &mark).unwrap();
        std::fs::remove_file(p.join(MARK)).ok();
        std::os::unix::fs::symlink(&elsewhere, p.join(MARK)).unwrap();
        remove_private(&p, Some(&mark), t.path(), None);
        assert!(p.join("deep").is_dir());
        std::fs::remove_file(p.join(MARK)).unwrap();
        std::fs::write(p.join(MARK), &mark).unwrap();
        let held = std::fs::File::open(p.join(MARK)).unwrap();
        assert!(try_lock(&held));
        remove_private(&p, Some(&mark), t.path(), None);
        assert!(p.join("deep").is_dir());
        unlock(&held);
        let films = t.path().join("Films-p");
        std::fs::rename(&p, &films).unwrap();
        remove_private(&films, Some(&mark), t.path(), None);
        assert!(films.join("deep").is_dir());
        std::fs::rename(&films, &p).unwrap();
        remove_private(&p, Some(&mark), t.path(), None);
        assert!(!p.exists());
        // A link to a folder.
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = t.path().join(random_name());
        std::os::unix::fs::symlink(&real, &link).unwrap();
        remove_socket_folder(&link);
        assert!(link.is_symlink() && real.is_dir());
        assert!(Links::socket_folder(&link, true).is_err());
    }
}
