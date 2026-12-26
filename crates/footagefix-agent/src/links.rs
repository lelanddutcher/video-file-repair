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
//!                                   deleted: nobody else can then listen there
//! /tmp/footagefix-agent-9c8b7a-p/   only this user; a new one at each start; TMPDIR
//!   in/f_….mp4  -> the original
//!   healthy/f_….mp4 -> a healthy original
//!   out -> <out>/.footagefix-agent/attempts
//! ```

use std::io;
use std::path::{Path, PathBuf};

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

/// Deletes a socket's folder, and nothing else.
#[cfg(unix)]
fn remove_socket_folder(dir: &Path) {
    if is_socket_folder(dir) {
        let _ = std::fs::remove_file(dir.join("s"));
        let _ = std::fs::remove_dir(dir);
    }
}

/// Deletes a private folder that belongs to the session with this folder of attempts. The link
/// in it says so. An empty one is deleted too: a start that was cut short.
#[cfg(unix)]
fn remove_private(dir: &Path, attempts: &Path) {
    if !is_private_temp(dir) || !is_mine(dir) {
        return;
    }
    let real = |p: &Path| p.canonicalize().ok();
    let ours = std::fs::read_link(dir.join("out"))
        .is_ok_and(|to| to == attempts || (real(&to).is_some() && real(&to) == real(attempts)));
    let _ = if ours {
        std::fs::remove_dir_all(dir)
    } else {
        std::fs::remove_dir(dir)
    };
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
    /// The folder of the links. `None` on Windows.
    private: Option<PathBuf>,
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
        Links::left_by(s.folder(), &s.link_name, s.private_dir.as_ref()).close();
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
        Links::fill(&private, s)?;
        let mut base = None;
        for _ in 0..3 {
            let dir = std::path::absolute(above())?.join(&s.link_name);
            if Links::socket_folder(&dir, s.socket_made).is_ok() {
                s.socket_made = true;
                base = Some(dir);
                break;
            }
            // The name is taken, for example by another user, or the folder was deleted, so that
            // somebody else could have had it.
            s.move_socket();
        }
        Ok(Links {
            base,
            private: Some(private),
            attempts: s.folder().join("attempts"),
        })
    }

    #[cfg(not(unix))]
    pub fn make(s: &mut Session) -> io::Result<Links> {
        Ok(Links {
            base: None,
            private: None,
            attempts: s.folder().join("attempts"),
        })
    }

    #[cfg(unix)]
    fn socket_folder(dir: &Path, made_before: bool) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        if made_before {
            if !is_socket_folder(dir) {
                return Err(io::ErrorKind::NotFound.into());
            }
        } else {
            std::fs::DirBuilder::new().mode(0o711).create(dir)?;
        }
        crate::session::set_mode(dir, 0o711)
    }

    #[cfg(unix)]
    fn fill(p: &Path, s: &Session) -> io::Result<()> {
        std::fs::create_dir(p.join("in"))?;
        std::fs::create_dir(p.join("healthy"))?;
        std::os::unix::fs::symlink(s.folder().join("attempts"), p.join("out"))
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
                remove_private(p, &self.attempts);
            }
            if let Some(b) = self.base.as_ref().filter(|b| is_socket_folder(b)) {
                let _ = std::fs::remove_file(b.join("s"));
            }
        }
    }

    /// Deletes both folders.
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

    /// The folders that the session in `folder` used last.
    fn left_by(folder: &Path, link_name: &str, private: Option<&PathText>) -> Links {
        let named = is_socket_name(link_name) || is_old_socket_name(link_name);
        Links {
            base: Some(above().join(link_name)).filter(|b| named && is_mine(b)),
            private: private
                .map(|p| p.path().to_path_buf())
                .filter(|p| *p != std::env::temp_dir()),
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
        }
        let l: Left = serde_json::from_slice(&crate::session::read_own(folder).ok()?).ok()?;
        Some(Links::left_by(folder, &l.link_name, l.private_dir.as_ref()))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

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
        remove_private(&p, t.path());
        assert!(p.join("deep").is_dir());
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
