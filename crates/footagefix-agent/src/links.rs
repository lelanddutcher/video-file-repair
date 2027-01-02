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
//!   s                               the socket
//!   mark                            shows the session that this folder is its own
//!                                   Nothing else is in it. It stays until the session is deleted:
//!                                   nobody else can then listen there. The broker that uses the
//!                                   folder holds a lock on the folder itself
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
use crate::session::PathText;
use crate::session::Session;
#[cfg(unix)]
use crate::session::{Lock, is_locked, lock_soon, own_file, read_own, try_lock};
use crate::wire::{Id, IdKind};

/// Names the folder that holds these folders, instead of `/tmp`.
pub const BASE_ENV: &str = "FOOTAGEFIX_AGENT_TMP";

#[cfg(unix)]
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
#[cfg(unix)]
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

#[cfg(unix)]
fn is_socket(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    p.symlink_metadata()
        .is_ok_and(|m| m.file_type().is_socket())
}

/// This user's folder with a socket and a mark at most.
#[cfg(unix)]
fn is_socket_folder(dir: &Path) -> bool {
    let only_socket = |e: io::Result<std::fs::DirEntry>| {
        e.is_ok_and(|e| e.file_name() == MARK || (e.file_name() == "s" && is_socket(&e.path())))
    };
    is_mine(dir) && std::fs::read_dir(dir).is_ok_and(|mut l| l.all(only_socket))
}

/// The file in a folder that shows that the folder is this session's own. In a private folder it
/// holds the session's secret, and the broker that uses the folder holds a lock on it. In a
/// socket's folder it holds [`shown`].
#[cfg(unix)]
const MARK: &str = "mark";

/// What a socket's folder shows of the session's secret. A container gets that folder, and can learn
/// nothing from this.
#[cfg(unix)]
fn shown(mark: &str) -> String {
    use sha2::Digest;
    let sum = sha2::Sha256::digest(mark);
    sum.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// A socket's folder that a session names.
#[cfg(unix)]
enum Place {
    /// It is the session's own, and no broker uses it. This holds its lock.
    Free(Lock),
    /// It is the session's own, but another program holds its lock.
    Busy,
    /// It is not there, or nothing shows that it is the session's own.
    Other,
}

/// Takes the socket's folder `dir` for this program. The lock of a broker that crashed has ended
/// with it. This does not look who listens there: a broker always has the lock too.
#[cfg(unix)]
fn take_place(dir: &Path, mark: &str) -> Place {
    use std::os::unix::fs::OpenOptionsExt;
    let own = || is_mine(dir) && has_mark(dir, &shown(mark)).is_some();
    let open = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir);
    let Ok(f) = open else { return Place::Other };
    if !own() {
        return Place::Other;
    }
    if !lock_soon(&f) {
        return Place::Busy;
    }
    let lock = Lock(f);
    // Another program can have deleted the folder before the lock was taken.
    let same = match (lock.0.metadata(), dir.symlink_metadata()) {
        (Ok(a), Ok(b)) => same_file(&a, &b),
        _ => false,
    };
    if same && own() {
        Place::Free(lock)
    } else {
        Place::Other
    }
}

/// Deletes the session's own socket folder, with everything in it, when no program holds its lock.
/// False when it stays because one does.
#[cfg(unix)]
fn remove_place(dir: &Path, mark: &str) -> bool {
    match take_place(dir, mark) {
        Place::Free(_lock) => {
            if empty_folder(dir) {
                let _ = std::fs::remove_file(dir.join(MARK));
                let _ = std::fs::remove_dir(dir);
            }
            true
        }
        Place::Busy => false,
        Place::Other => true,
    }
}

/// Deletes a socket's folder that version 0.3.0 or older made. It has no mark, so it goes only when
/// it holds one socket and nothing else, and nobody listens there.
#[cfg(unix)]
fn remove_old_place(dir: &Path) {
    let one_socket = || {
        let list = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let names: Vec<_> = list.map(|e| e.file_name()).collect();
        is_mine(dir) && names == ["s"] && is_socket(&dir.join("s"))
    };
    if one_socket() && is_dead(&dir.join("s")) && one_socket() {
        let _ = std::fs::remove_file(dir.join("s"));
        let _ = std::fs::remove_dir(dir);
    }
}

/// Whether nobody listens at the socket `p`. On Linux a connection waits while the listener has too
/// many others: then somebody does listen.
#[cfg(unix)]
fn is_dead(p: &Path) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let p = p.to_path_buf();
    std::thread::spawn(move || tx.send(std::os::unix::net::UnixStream::connect(p).err()));
    let answer = rx.recv_timeout(std::time::Duration::from_secs(1));
    answer.is_ok_and(|e| e.is_some_and(|e| e.kind() == io::ErrorKind::ConnectionRefused))
}

/// The file of the mark in `dir`, when it has this text.
#[cfg(unix)]
fn has_mark(dir: &Path, want: &str) -> Option<std::fs::File> {
    use std::io::Read;
    let f = own_file(&dir.join(MARK), std::fs::OpenOptions::new().read(true)).ok()?;
    let mut text = String::new();
    (&f).take(100).read_to_string(&mut text).ok()?;
    (text.len() == 64 && text == want).then_some(f)
}

/// The file of the mark, when `dir` is a private folder with this mark.
#[cfg(unix)]
fn marked(dir: &Path, mark: &str) -> Option<std::fs::File> {
    (is_private_temp(dir) && is_mine(dir)).then(|| has_mark(dir, mark))?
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

/// Deletes what is in a folder of the session, except the mark. False when something is still there.
#[cfg(unix)]
fn empty_folder(dir: &Path) -> bool {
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

/// Deletes a private folder that belongs to this session: it has the session's mark, wherever the
/// output folder is now, and no broker uses it. When this broker uses it, `held` is the lock of its
/// mark, and the mark in the folder must be the same file. For a session of version 1 see [`is_old_private`]. Any other folder stays, an empty one too:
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
    let there = marked(dir, mark)?;
    let mut lock = match held {
        Some(l) if same_file(&l.0.metadata().ok()?, &there.metadata().ok()?) => l,
        Some(_) => return None,
        // Not while another broker uses it: that one has a copy of this session.
        None => try_lock(&there).then(|| Lock(there))?,
    };
    for wait in [0, 10, 40, 150, 500] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        if !empty_folder(dir) {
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

/// The temporary folders of an earlier run. A saved session has these fields, and [`LEFT`] has a list
/// of them.
#[cfg(unix)]
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Left {
    /// The socket's folder.
    link_name: Option<String>,
    socket_mark: Option<String>,
    private_dir: Option<PathText>,
    private_mark: Option<String>,
    /// This program tried to delete the folders, and they are there.
    #[serde(skip)]
    seen: bool,
}

/// The file in the session folder with the temporary folders that could not be deleted yet, because
/// another program still used them. Each start and each `forget` tries again.
#[cfg(unix)]
const LEFT: &str = "left.json";

#[cfg(unix)]
impl Left {
    /// The socket's folder and its secret.
    fn place(&self) -> Option<(PathBuf, &str)> {
        let name = self.link_name.as_ref().filter(|n| is_socket_name(n))?;
        Some((above().join(name), self.socket_mark.as_deref()?))
    }

    fn private(&self) -> Option<(&Path, &str)> {
        Some((
            self.private_dir.as_ref()?.path(),
            self.private_mark.as_deref()?,
        ))
    }

    /// Whether a broker uses the private folder now. It has a copy of this session, and the socket's
    /// folder is its own too.
    fn in_use(&self) -> bool {
        let file = self.private().and_then(|(p, m)| marked(p, m));
        file.is_some_and(|f| is_locked(&f))
    }

    /// Without what does not have the form that this program writes. The file can come from another
    /// computer.
    fn checked(mut self) -> Left {
        let hex = |m: &Option<String>| m.as_deref().is_some_and(crate::session::is_hex);
        if !hex(&self.socket_mark) || !self.link_name.as_deref().is_some_and(is_socket_name) {
            (self.link_name, self.socket_mark) = (None, None);
        }
        let private = self.private_dir.as_ref();
        if !hex(&self.private_mark) || !private.is_some_and(|p| is_private_temp(p.path())) {
            (self.private_dir, self.private_mark) = (None, None);
        }
        self
    }

    /// Deletes the folders. Returns what is still there.
    fn clean(self, attempts: &Path) -> Option<Left> {
        if let Some(p) = &self.private_dir {
            remove_private(p.path(), self.private_mark.as_deref(), attempts, None);
        }
        let mut left = Left::default();
        if self.private().is_some_and(|(p, m)| marked(p, m).is_some()) {
            left.private_dir = self.private_dir.clone();
            left.private_mark = self.private_mark.clone();
        }
        if self.place().is_some_and(|(p, m)| !remove_place(&p, m)) {
            (left.link_name, left.socket_mark) = (self.link_name, self.socket_mark);
        }
        if left == Left::default() {
            return None;
        }
        left.seen = true;
        Some(left)
    }

    /// The folders, for the person: only ones that are there. Outside the usual folder it is the name
    /// alone, because the rest of the path is text from a file.
    pub(crate) fn folders(&self) -> Vec<PathBuf> {
        let private = self.private().and_then(|(p, _)| {
            let usual = above().join(p.file_name()?);
            Some(if usual == p {
                usual
            } else {
                p.file_name()?.into()
            })
        });
        let all = private.into_iter().chain(self.place().map(|x| x.0));
        all.filter(|_| self.seen).collect()
    }
}

/// Deletes the folders in [`LEFT`], and `last`. Returns the ones that are still there.
#[cfg(unix)]
fn clean_all(folder: &Path, last: Option<Left>) -> Vec<Left> {
    let text = read_own(folder, LEFT).unwrap_or_default();
    let before: Vec<Left> = serde_json::from_slice(&text).unwrap_or_default();
    let attempts = folder.join("attempts");
    if let Some(l) = last.as_ref().filter(|l| l.socket_mark.is_none()) {
        let name = l.link_name.as_ref();
        let name = name.filter(|n| is_socket_name(n) || is_old_socket_name(n));
        // Only for a session of this user.
        if let Some(name) = name.filter(|_| is_mine(folder)) {
            remove_old_place(&above().join(name));
        }
    }
    let before = before.into_iter().map(Left::checked);
    let mut left = Vec::new();
    for l in last.into_iter().chain(before) {
        // A folder that stays takes time: a long list must not hold up the start. The others are
        // looked at the next time.
        if left.len() < 20 {
            left.extend(l.clean(&attempts));
        } else if l != Left::default() {
            left.insert(0, l);
        }
    }
    left
}

/// Writes [`LEFT`].
#[cfg(unix)]
pub(crate) fn write_left(folder: &Path, left: &[Left]) -> io::Result<()> {
    use std::io::Write;
    if left.is_empty() {
        return match std::fs::remove_file(folder.join(LEFT)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let text = serde_json::to_vec(left).map_err(io::Error::other)?;
    crate::session::new_file(&folder.join(LEFT))?.write_all(&text)
}

/// Deletes the temporary folders of the session in `folder`, for `forget`, also when the session is
/// damaged or from another version. Returns the ones that another program still uses.
#[cfg(unix)]
pub(crate) fn clean_up(folder: &Path) -> Vec<Left> {
    let text = read_own(folder, "session.json").unwrap_or_default();
    let last: Option<Left> = serde_json::from_slice(&text).ok();
    clean_all(folder, last.filter(|l| !l.in_use()))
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
        let folder = s.folder().to_path_buf();
        let last = Left {
            // For a session of version 0.3.0 or older.
            link_name: s.socket_mark.is_none().then(|| s.link_name.clone()),
            private_dir: s.private_dir.clone(),
            private_mark: s.private_mark.clone(),
            ..Left::default()
        };
        let used = last.in_use();
        let mut left = clean_all(&folder, (!used).then_some(last));
        // Before the session gets a new mark.
        write_left(&folder, &left)?;
        // Used by a broker on another copy of the output folder: that one keeps its place. Without
        // a mark nothing shows that the place is this session's own.
        if used || s.socket_mark.is_none() {
            s.move_socket();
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
            let mark = s.socket_mark.clone().unwrap_or_default();
            if let Ok(lock) = Links::socket_folder(&dir, &mark, s.socket_made) {
                s.socket_made = true;
                (base, base_held) = (Some(dir), Some(lock));
                break;
            }
            if is_mine(&dir) && has_mark(&dir, &shown(&mark)).is_some() {
                left.push(Left {
                    link_name: Some(s.link_name.clone()),
                    socket_mark: Some(mark),
                    ..Left::default()
                });
                write_left(&folder, &left)?;
            }
            // Another program uses the folder, somebody else has the name, or the folder was
            // deleted, so that somebody else could have had it.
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
    fn socket_folder(dir: &Path, mark: &str, made_before: bool) -> io::Result<Lock> {
        use std::io::Write;
        use std::os::unix::fs::DirBuilderExt;
        if !made_before {
            std::fs::DirBuilder::new().mode(0o711).create(dir)?;
            crate::session::new_file(&dir.join(MARK))?.write_all(shown(mark).as_bytes())?;
        }
        let Place::Free(lock) = take_place(dir, mark) else {
            return Err(io::ErrorKind::NotFound.into());
        };
        // What a run that was killed left, and what somebody else put there.
        if !empty_folder(dir) {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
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
        const KEEP: [&str; 16] = [
            "dat", "mp4", "mov", "m4v", "rsv", "mdt", "insv", "lrf", "lrv", "3gp", "mts", "m2ts",
            "mxf", "avi", "mkv", "webm",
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

    /// Takes a healthy file away that is not there any more.
    pub fn remove_healthy(&self, id: &Id) {
        let Some(d) = self.healthy() else { return };
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().file_stem().is_some_and(|s| s == id.as_str()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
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

    /// A repair with automatic settings looks for healthy files by their extension, so a link keeps it.
    #[test]
    fn links_to_healthy_files_are_found_by_their_kind() {
        use footagefix_core::diagnose::Container;
        use footagefix_core::pipeline::settings::clips_like;
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(random_name() + "-p");
        std::fs::create_dir_all(p.join("in")).unwrap();
        let links = Links {
            base: None,
            base_held: None,
            held: Mutex::new(Some(write_mark(&p, &"a".repeat(64)).unwrap())),
            private: Some(p.clone()),
            mark: Some("a".repeat(64)),
            attempts: t.path().join("attempts"),
        };
        for (name, kind) in [
            ("a.MKV", Container::Matroska),
            ("b.webm", Container::WebM),
            ("c.avi", Container::Avi),
            ("d.mp4", Container::Mp4),
        ] {
            let real = t.path().join(name);
            std::fs::write(&real, b"x").unwrap();
            let link = links.input(&Id::random(IdKind::File), &real).unwrap();
            let found = clips_like(&p.join("in"), 1, Path::new("broken.bin"), Some(kind));
            assert!(found.contains(&link), "{name}: {}", link.display());
        }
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

    /// A socket's folder is deleted or taken over only by the session that has its mark, and only
    /// when no broker uses it.
    #[test]
    fn a_socket_folder_in_use_stays() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(random_name());
        let (mark, other) = ("a".repeat(64), "b".repeat(64));
        let there = || dir.join("s").symlink_metadata().is_ok();
        let lock = Links::socket_folder(&dir, &mark, false).unwrap();
        // The file stays when its listener ends, as after a crash.
        drop(std::os::unix::net::UnixListener::bind(dir.join("s")).unwrap());
        assert!(!remove_place(&dir, &mark) && there(), "in use");
        assert!(Links::socket_folder(&dir, &mark, true).is_err());
        drop(lock);
        // Neither another mark nor what the folder shows is the session's mark.
        let text = std::fs::read_to_string(dir.join(MARK)).unwrap();
        for wrong in [&other, &text] {
            remove_place(&dir, wrong);
            assert!(there() && Links::socket_folder(&dir, wrong, true).is_err());
        }
        // The next run takes the folder over.
        drop(Links::socket_folder(&dir, &mark, true).unwrap());
        assert!(dir.is_dir() && !there());
        assert!(remove_place(&dir, &mark) && !dir.exists());
    }

    /// Version 0.3.0 made a socket's folder without a mark. It goes when only a dead socket is in it.
    #[test]
    fn an_old_socket_folder_goes_when_nothing_uses_it() {
        use std::os::unix::net::UnixListener;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(random_name());
        let kept = |why: &str| {
            remove_old_place(&dir);
            assert!(dir.is_dir(), "{why}");
        };
        std::fs::create_dir(&dir).unwrap();
        kept("a broker that is just starting made it");
        let l = UnixListener::bind(dir.join("s")).unwrap();
        kept("somebody listens");
        // The connection of that look still waits: with this limit, the queue is full. (macOS refuses
        // the next one then, and Linux lets it wait.)
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: `l` is an open socket.
            assert_eq!(unsafe { libc::listen(l.as_raw_fd(), 0) }, 0);
        }
        kept("somebody listens and has too many connections");
        drop(l);
        for other in [MARK, "film.mp4"] {
            std::fs::write(dir.join(other), b"x").unwrap();
            kept(other);
            std::fs::remove_file(dir.join(other)).unwrap();
        }
        let link = t.path().join(random_name());
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        remove_old_place(&link);
        assert!(dir.join("s").symlink_metadata().is_ok(), "a link");
        remove_old_place(&dir);
        assert!(!dir.exists());
    }

    /// Something listens in the session's own folder and never answers. The start does not wait.
    #[test]
    fn a_listener_that_never_answers_does_not_hold_up_the_start() {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::{UnixListener, UnixStream};
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(random_name());
        let mark = "a".repeat(64);
        drop(Links::socket_folder(&dir, &mark, false).unwrap());
        let l = UnixListener::bind(dir.join("s")).unwrap();
        // SAFETY: `l` is an open socket. One connection fills its queue now.
        assert_eq!(unsafe { libc::listen(l.as_raw_fd(), 0) }, 0);
        let _first = UnixStream::connect(dir.join("s")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = Links::socket_folder(&dir, &mark, true);
            tx.send(lock.is_ok() && remove_place(&dir, &mark))
        });
        let wait = std::time::Duration::from_secs(10);
        assert_eq!(rx.recv_timeout(wait).ok(), Some(false), "it waits");
    }

    /// While a broker runs, another folder got the name of its private folder. It stays.
    #[test]
    fn a_folder_in_the_place_of_the_private_one_stays() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(random_name() + "-p");
        std::fs::create_dir(&p).unwrap();
        let mark = "a".repeat(64);
        // Also when it has a copy of the mark: the lock is of one file.
        for text in ["c".repeat(64), mark.clone()] {
            let held = write_mark(&p, &mark).unwrap();
            let aside = t.path().join("aside");
            std::fs::rename(&p, &aside).unwrap();
            std::fs::create_dir_all(p.join("deep")).unwrap();
            std::fs::write(p.join(MARK), text).unwrap();
            assert!(remove_private(&p, Some(&mark), t.path(), Some(held)).is_none());
            assert!(p.join("deep").is_dir());
            std::fs::remove_dir_all(&aside).unwrap();
        }
    }

    #[test]
    fn a_folder_with_other_files_stays() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(random_name());
        std::fs::create_dir_all(dir.join("deep")).unwrap();
        let mark = "a".repeat(64);
        remove_place(&dir, &mark);
        std::fs::write(dir.join(MARK), shown(&mark)).unwrap();
        // The session's own folder, and something that somebody else put there.
        assert!(remove_place(&dir, &mark) && !dir.exists());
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
        std::fs::write(real.join(MARK), shown(&mark)).unwrap();
        remove_place(&link, &mark);
        assert!(link.is_symlink() && real.is_dir());
        assert!(Links::socket_folder(&link, &mark, true).is_err());
    }
}
