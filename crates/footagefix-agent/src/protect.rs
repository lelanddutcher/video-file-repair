//! Which protection is really in force (`docs/design/agent-privacy.md` §8).

use std::path::{Path, PathBuf};

/// The words of `protection`, and what each means for the person.
pub const PROTECTION: &[&str] = &["none", "folder_open", "separate_user", "not_checked"];

/// One plain sentence for the person.
pub fn sentence(word: &str) -> &'static str {
    match word {
        "none" => {
            "NO BOUNDARY: the agent runs as you or as an administrator, so it can open your files \
             itself if it has a shell or file tools. FootageFix limits only what these tools send."
        }
        "folder_open" => {
            "NO BOUNDARY: the agent runs as another user, but the folder permissions let other \
             users in. Close the folder: chmod go-rwx <folder>"
        }
        "separate_user" => {
            "BOUNDARY IN FORCE: the agent runs as another user, and the system does not let other \
             users into your folders."
        }
        _ => {
            "NOT CHECKED: FootageFix cannot see who is at the other end. The agent is kept from \
             your files only if you run it where it cannot reach them."
        }
    }
}

/// The user at the other end of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peer {
    User(u32),
    Unknown,
}

/// Judges a connection. `folders` are the inputs and the output.
pub fn judge(peer: Peer, folders: &[PathBuf]) -> &'static str {
    match peer {
        Peer::Unknown => "not_checked",
        Peer::User(0) => "none",
        Peer::User(u) if u == me() => "none",
        Peer::User(u) => {
            if folders.iter().all(|f| closed_to(f, u)) {
                "separate_user"
            } else {
                "folder_open"
            }
        }
    }
}

/// True when other users cannot enter every one of `folders`.
pub fn closed_to_others(folders: &[PathBuf]) -> bool {
    folders.iter().all(|f| closed_to(f, u32::MAX))
}

#[cfg(unix)]
fn me() -> u32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn me() -> u32 {
    u32::MAX
}

/// True when one folder on the way to `p` (or `p` itself) lets only its owner in, and the owner
/// is not `user`. Group rights count as open: the user may be in the group.
#[cfg(unix)]
fn closed_to(p: &Path, user: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(full) = p.canonicalize() else {
        return false;
    };
    let mut ancestors = full.ancestors();
    if !full.is_dir() {
        // A single file: its own rights count too, but reading it needs only its folder.
        ancestors.next();
    }
    let mut closed = false;
    for a in ancestors {
        let Ok(m) = std::fs::metadata(a) else {
            return false;
        };
        // The owner can open the folder again.
        if m.uid() == user {
            return false;
        }
        closed |= m.mode() & 0o011 == 0 && !has_acl(a);
    }
    closed
}

/// Windows keeps rights in access lists; they are not read here.
#[cfg(not(unix))]
fn closed_to(_: &Path, _: u32) -> bool {
    false
}

/// macOS access lists are apart from the mode bits and can let others in. (On Linux the group
/// bits already show the widest right an access list gives.)
#[cfg(target_os = "macos")]
fn has_acl(p: &Path) -> bool {
    std::process::Command::new("/bin/ls")
        .arg("-lde")
        .arg(p)
        .output()
        .map_or(true, |o| {
            let first = o.stdout.split(|b| *b == b' ').next().unwrap_or_default();
            // An unreadable answer counts as "has one".
            first.len() < 10 || first.last() == Some(&b'+')
        })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn has_acl(_: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::session::set_mode;

    #[test]
    fn who_can_get_in() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("clips/day1");
        std::fs::create_dir_all(&dir).unwrap();
        let folders = [dir.clone()];
        let other = Peer::User(me() + 1);
        assert_eq!(judge(Peer::User(me()), &folders), "none");
        assert_eq!(judge(Peer::User(0), &folders), "none");
        assert_eq!(judge(Peer::Unknown, &folders), "not_checked");
        // Closed from above.
        set_mode(t.path(), 0o700).unwrap();
        assert_eq!(judge(other, &folders), "separate_user");
        set_mode(t.path(), 0o755).unwrap();
        // Only when no folder above the test folder is closed already.
        if !closed_to_others(&[t.path().to_path_buf()]) {
            assert_eq!(judge(other, &folders), "folder_open");
            set_mode(&t.path().join("clips"), 0o750).unwrap();
            assert_eq!(judge(other, &folders), "folder_open", "a group may get in");
            set_mode(&t.path().join("clips"), 0o700).unwrap();
            assert_eq!(judge(other, &folders), "separate_user");
        }
    }
}
