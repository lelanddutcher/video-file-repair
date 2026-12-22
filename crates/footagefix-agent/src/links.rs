//! Neutral paths for the engine and ffmpeg, and the folder that holds the socket.
//!
//! On macOS and Linux every user can read every process's arguments, so ffmpeg must not be
//! started with a real path. The broker makes a private folder of links named by id and works
//! through those. On Windows another user cannot read them, and links need a special right:
//! real paths are used there.
//!
//! ```text
//! /tmp/footagefix-agent-1f2e3d/     others may pass through, not list
//!   s                               the socket
//!   p/                              only this user
//!     in/f_….mp4  -> the original
//!     healthy/f_….mp4 -> a healthy original
//!     out -> <out>/.footagefix-agent/attempts
//! ```

use std::io;
use std::path::{Path, PathBuf};

use crate::session::Session;
use crate::wire::Id;

/// Names the folder that holds the link folder, instead of `/tmp`.
pub const BASE_ENV: &str = "FOOTAGEFIX_AGENT_TMP";

pub struct Links {
    base: Option<PathBuf>,
}

impl Links {
    /// Makes the folders. Without them (Windows, no `/tmp`) the real paths are used.
    pub fn make(s: &mut Session) -> Links {
        let mut base = None;
        if cfg!(unix) {
            let above = std::env::var_os(BASE_ENV).map_or_else(|| "/tmp".into(), PathBuf::from);
            for _ in 0..3 {
                let dir = above.join(&s.link_name);
                if Links::fill(&dir, s).is_ok() {
                    base = Some(dir);
                    break;
                }
                // The name is taken, for example by another user: use a new one.
                s.link_name = format!(
                    "footagefix-agent-{}",
                    &Id::random(crate::wire::IdKind::Job).as_str()[2..]
                );
            }
        }
        Links { base }
    }

    #[cfg(unix)]
    fn fill(dir: &Path, s: &Session) -> io::Result<()> {
        use crate::session::set_mode;
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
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
        set_mode(dir, 0o711)?;
        let p = dir.join("p");
        if p.symlink_metadata().is_ok() {
            std::fs::remove_dir_all(&p)?;
        }
        std::fs::DirBuilder::new().mode(0o700).create(&p)?;
        std::fs::create_dir(p.join("in"))?;
        std::fs::create_dir(p.join("healthy"))?;
        symlink(s.folder().join("attempts"), p.join("out"))
    }

    #[cfg(not(unix))]
    fn fill(_: &Path, _: &Session) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Where the socket goes.
    #[cfg(unix)]
    pub fn socket(&self) -> Option<PathBuf> {
        self.base.as_ref().map(|b| b.join("s"))
    }

    fn link(&self, folder: &str, id: &Id, real: &Path) -> PathBuf {
        let Some(base) = &self.base else {
            return real.to_path_buf();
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
        let at = base.join("p").join(folder).join(format!("{id}.{ext}"));
        #[cfg(unix)]
        if at.symlink_metadata().is_err() && std::os::unix::fs::symlink(real, &at).is_err() {
            return real.to_path_buf();
        }
        at
    }

    /// A neutral path to an original.
    pub fn input(&self, id: &Id, real: &Path) -> PathBuf {
        self.link("in", id, real)
    }

    /// Offers a healthy original as a source of settings.
    pub fn add_healthy(&self, id: &Id, real: &Path) {
        if self.base.is_some() {
            self.link("healthy", id, real);
        }
    }

    /// The folder of healthy files, or `None` when there are no links.
    pub fn healthy(&self) -> Option<PathBuf> {
        self.base.as_ref().map(|b| b.join("p/healthy"))
    }

    /// A neutral path to an attempt's file.
    pub fn attempt(&self, id: &Id, real: &Path) -> PathBuf {
        match &self.base {
            Some(b) => b.join("p/out").join(format!("{id}.mp4")),
            None => real.to_path_buf(),
        }
    }

    /// Deletes the link folder.
    pub fn remove(&self) {
        if let Some(b) = &self.base {
            let _ = std::fs::remove_dir_all(b);
        }
    }

    /// The link folder a session used, so that it can be deleted.
    pub fn of(s: &Session) -> Links {
        let above = std::env::var_os(BASE_ENV).map_or_else(|| "/tmp".into(), PathBuf::from);
        Links {
            base: Some(above.join(&s.link_name)).filter(|b| cfg!(unix) && b.is_dir()),
        }
    }
}
