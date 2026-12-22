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
//!   s                               the socket, and nothing else
//! /tmp/footagefix-agent-9c8b7a-p/   only this user; a new one at each start; TMPDIR
//!   in/f_….mp4  -> the original
//!   healthy/f_….mp4 -> a healthy original
//!   out -> <out>/.footagefix-agent/attempts
//! ```

use std::io;
use std::path::{Path, PathBuf};

use crate::session::Session;
use crate::wire::Id;

/// Names the folder that holds these folders, instead of `/tmp`.
pub const BASE_ENV: &str = "FOOTAGEFIX_AGENT_TMP";

fn above() -> PathBuf {
    std::env::var_os(BASE_ENV).map_or_else(|| "/tmp".into(), PathBuf::from)
}

#[cfg(unix)]
fn random_name() -> String {
    format!(
        "footagefix-agent-{}",
        &Id::random(crate::wire::IdKind::Job).as_str()[2..]
    )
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
fn is_private_temp(p: &Path) -> bool {
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    name.starts_with("footagefix-agent-") && name.ends_with("-p")
}

pub struct Links {
    /// The folder of the socket.
    base: Option<PathBuf>,
    /// The folder of the links. `None` on Windows.
    private: Option<PathBuf>,
}

impl Links {
    /// Makes the folders. On macOS and Linux there is no way to work without them.
    #[cfg(unix)]
    pub fn make(s: &mut Session) -> io::Result<Links> {
        use std::os::unix::fs::MetadataExt;
        // What a run that was killed left behind. The socket's folder stays: a container may
        // have it open.
        let old = Links::of(s);
        Links { base: None, ..old }.remove();
        let temp = std::env::temp_dir();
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
        s.private_dir = Some(crate::session::PathText::new(&private));
        Links::fill(&private, s)?;
        let mut base = None;
        for _ in 0..3 {
            let dir = above().join(&s.link_name);
            if Links::socket_folder(&dir).is_ok() {
                base = Some(dir);
                break;
            }
            // The name is taken, for example by another user: use a new one.
            s.link_name = random_name();
        }
        Ok(Links {
            base,
            private: Some(private),
        })
    }

    #[cfg(not(unix))]
    pub fn make(_: &mut Session) -> io::Result<Links> {
        Ok(Links {
            base: None,
            private: None,
        })
    }

    #[cfg(unix)]
    fn socket_folder(dir: &Path) -> io::Result<()> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        match std::fs::DirBuilder::new().mode(0o711).create(dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let m = std::fs::symlink_metadata(dir)?;
                // SAFETY: no arguments, cannot fail.
                if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } {
                    return Err(e);
                }
            }
            r => r?,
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

    /// Deletes both folders.
    pub fn remove(&self) {
        for d in [&self.base, &self.private].into_iter().flatten() {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// The folders a session used last, so that they can be deleted.
    pub fn of(s: &Session) -> Links {
        let mine = |d: &PathBuf| cfg!(unix) && d.is_dir();
        Links {
            base: Some(above().join(&s.link_name)).filter(mine),
            private: (s.private_dir.as_ref())
                .map(|p| p.path().to_path_buf())
                .filter(|p| is_private_temp(p) && mine(p) && *p != std::env::temp_dir()),
        }
    }
}
