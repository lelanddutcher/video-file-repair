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
            "NO BOUNDARY: the agent runs as another user, but other users can open your folders. \
             Close them: chmod go-rwx <folder>. On an external or network drive that may not \
             help: such a drive can ignore permissions. Copy the files to the computer's own disk."
        }
        "separate_user" => {
            "BOUNDARY IN FORCE: the program that connected runs as another user, and the system \
             does not let other users into your folders. The agent itself must run as that user, \
             too."
        }
        _ => {
            "NOT CHECKED: FootageFix cannot see who is at the other end. The agent is kept from \
             your files only if you run it where it cannot reach them."
        }
    }
}

/// The weakest of `words`, for several connections at once.
pub fn weakest(words: impl IntoIterator<Item = &'static str>) -> Option<&'static str> {
    const ORDER: [&str; 4] = ["none", "folder_open", "not_checked", "separate_user"];
    let place = |w: &&str| ORDER.iter().position(|o| o == w);
    words.into_iter().min_by_key(place)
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
        Peer::User(u) if u == me() || is_admin(u) => "none",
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
/// is not `user`. Group rights count as open: the user may be in the group. A folder counts only
/// when its drive keeps to the permissions it shows.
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
        closed |= m.mode() & 0o011 == 0 && keeps_rights(a) && !has_acl(a);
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
    list_rules(p)
        .output()
        // An answer that cannot be read counts as "has one".
        .map_or(true, |o| !o.status.success() || lets_in(&o.stdout))
}

/// Every user can see a program's arguments, but not its working directory: the folder goes there.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn list_rules(p: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("/bin/ls");
    c.args(["-lde", "."]).current_dir(p);
    c
}

/// Whether `ls -lde` lists a rule that gives a right. The rules follow the first line. The `+`
/// in the first line is no sign: `@` takes its place when the folder has extended attributes.
/// Rules that only deny are common (each home folder has one) and let nobody in.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn lets_in(ls: &[u8]) -> bool {
    let text = String::from_utf8_lossy(ls);
    // A name with a line break in it can only add lines, never hide one.
    text.lines().skip(1).any(|l| l.contains(" allow "))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn has_acl(_: &Path) -> bool {
    false
}

#[cfg(unix)]
fn statfs(p: &Path) -> Option<libc::statfs> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: a zeroed statfs is valid, `p` ends with a zero byte, and the call fills the struct.
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        (libc::statfs(p.as_ptr(), &mut s) == 0).then_some(s)
    }
}

/// macOS ignores the owner of files on external drives and disk images by default. Each user
/// then sees himself as the owner of everything, and can open it. (Seen on APFS and exFAT with
/// macOS 26. HFS+ still kept other users out; it counts as open all the same.)
#[cfg(target_os = "macos")]
fn keeps_rights(p: &Path) -> bool {
    statfs(p).is_some_and(|s| s.f_flags & libc::MNT_IGNORE_OWNERSHIP as u32 == 0)
}

/// On FUSE and Windows network drives, and on folders from a virtual machine's host, a program or
/// another computer decides who may read. The permission bits need not say the truth.
#[cfg(all(unix, not(target_os = "macos")))]
fn keeps_rights(p: &Path) -> bool {
    const FUSE: u32 = 0x6573_5546;
    const SMB: [u32; 3] = [0x517b, 0xff53_4d42, 0xfe53_4d42];
    const PLAN9: u32 = 0x0102_1997;
    statfs(p).is_some_and(|s| {
        let kind = s.f_type as u32;
        kind != FUSE && kind != PLAN9 && !SMB.contains(&kind)
    })
}

/// Groups whose members can become the administrator, or open every file, on common systems.
#[cfg(unix)]
const ADMIN_GROUPS: [&str; 11] = [
    "root",
    "wheel",
    "admin",
    "sudo",
    "docker",
    "lxd",
    "incus",
    "incus-admin",
    "libvirt",
    "disk",
    "podman",
];

/// The ids of [`ADMIN_GROUPS`] on this computer.
#[cfg(unix)]
fn admin_groups() -> Vec<libc::gid_t> {
    ADMIN_GROUPS
        .iter()
        .filter_map(|n| {
            let name = std::ffi::CString::new(*n).ok()?;
            let mut buf = vec![0 as libc::c_char; 64 << 10];
            // SAFETY: a zeroed group is valid; the pointers and the length belong to `buf`, which
            // lives longer than `g`.
            unsafe {
                let mut g: libc::group = std::mem::zeroed();
                let mut found = std::ptr::null_mut();
                let r = libc::getgrnam_r(
                    name.as_ptr(),
                    &mut g,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut found,
                );
                (r == 0 && !found.is_null()).then_some(g.gr_gid)
            }
        })
        .collect()
}

/// Every group of `user` in the system's list of users. Empty for a user without an account, such
/// as a container's.
#[cfg(unix)]
fn groups_of(user: u32) -> Vec<libc::gid_t> {
    let mut buf = vec![0 as libc::c_char; 64 << 10];
    // SAFETY: a zeroed passwd is valid; its pointers lead into `buf`, which lives longer. `ids`
    // has room for `n` entries, and the call says how many it wrote.
    unsafe {
        let mut p: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        let r = libc::getpwuid_r(user, &mut p, buf.as_mut_ptr(), buf.len(), &mut found);
        if r != 0 || found.is_null() {
            return Vec::new();
        }
        const MOST: usize = 4096;
        let mut n = MOST as libc::c_int;
        #[cfg(target_os = "macos")]
        let ids = {
            let mut ids = vec![0 as libc::c_int; MOST];
            libc::getgrouplist(p.pw_name, p.pw_gid as libc::c_int, ids.as_mut_ptr(), &mut n);
            ids.into_iter().map(|g| g as libc::gid_t)
        };
        #[cfg(not(target_os = "macos"))]
        let ids = {
            let mut ids = vec![0 as libc::gid_t; MOST];
            libc::getgrouplist(p.pw_name, p.pw_gid, ids.as_mut_ptr(), &mut n);
            ids.into_iter()
        };
        ids.take(n.clamp(0, MOST as libc::c_int) as usize).collect()
    }
}

/// Whether `user` can become the administrator through a group.
#[cfg(unix)]
fn is_admin(user: u32) -> bool {
    let admin = admin_groups();
    groups_of(user).iter().any(|g| admin.contains(g))
}

#[cfg(not(unix))]
fn is_admin(_: u32) -> bool {
    true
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
        // A user who can become the administrator.
        for (name, root) in [("root", true), ("nobody", false)] {
            let c = std::ffi::CString::new(name).unwrap();
            // SAFETY: the name ends with a zero byte; the answer is read at once.
            let id = unsafe {
                let p = libc::getpwnam(c.as_ptr());
                (!p.is_null()).then(|| (*p).pw_uid)
            };
            assert_eq!(id.map(is_admin), Some(root), "{name}");
        }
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
    #[test]
    fn the_weakest_connection_counts() {
        assert_eq!(weakest([]), None);
        assert_eq!(weakest(["separate_user", "none"]), Some("none"));
        assert_eq!(
            weakest(["separate_user", "not_checked"]),
            Some("not_checked")
        );
        for w in PROTECTION {
            assert_eq!(weakest([*w]), Some(*w));
            assert_eq!(weakest([*w, "none"]), Some("none"));
        }
    }

    /// The process list must not show the folder.
    #[test]
    fn the_question_for_rules_names_no_folder() {
        let c = list_rules(Path::new("/Users/anna/Films"));
        let shown = [c.get_program()]
            .into_iter()
            .chain(c.get_args())
            .collect::<Vec<_>>();
        assert!(shown.iter().all(|a| !a.to_string_lossy().contains("Films")));
        assert_eq!(c.get_current_dir(), Some(Path::new("/Users/anna/Films")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_rule_is_found() {
        let t = tempfile::tempdir().unwrap();
        assert!(!has_acl(t.path()));
        let ok = std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow list"])
            .arg(t.path())
            .status();
        assert!(ok.unwrap().success());
        assert!(has_acl(t.path()));
    }

    #[test]
    fn access_lists_of_macos() {
        let first = "drwx------@ 3 anna  staff  96 Dec 22 10:00 clips\n";
        assert!(!lets_in(first.as_bytes()));
        let deny = format!("{first} 0: group:everyone deny delete\n");
        assert!(!lets_in(deny.as_bytes()));
        let allow = format!("{deny} 1: user:agent allow list,search\n");
        assert!(lets_in(allow.as_bytes()));
    }
}
