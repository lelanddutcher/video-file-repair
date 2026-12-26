//! Which of the folders that a saved session names may be opened, when the person did not type
//! them. The session can come from another computer. To open a folder on a server makes the
//! system connect to it, and Windows can send it a proof of the person's password.
//!
//! The answer comes from the path and the list of mounted drives, before anything is opened.

use std::path::{Component, Path, PathBuf};

pub(crate) struct Places {
    /// The output folder. The person typed that one.
    out: Option<PathBuf>,
    drives: Drives,
}

impl Places {
    pub fn new(out: &Path) -> Places {
        Places {
            out: out.canonicalize().ok(),
            drives: Drives::now(),
        }
    }

    /// Whether `p` is on a drive of this computer, or on the same drive or share as the output
    /// folder. It opens nothing.
    pub fn allows(&self, p: &Path) -> bool {
        self.drives.allow(p, self.out.as_deref())
    }

    /// Whether this folder of a session may be searched. A camera card is often a whole drive, so
    /// that is good, but not the drive that the system is on.
    pub fn root(&self, p: &Path) -> bool {
        let named = |c: Component| matches!(c, Component::Normal(_));
        p.is_absolute()
            && self.allows(p)
            && (p.components().any(named) || !is_system_drive(p))
            // A session has full paths without links. A link could lead to a server, so this goes
            // from the top down.
            && !(p.ancestors().collect::<Vec<_>>().iter().rev()).any(|a| a.is_symlink())
            // No session can be of a folder that holds its own output folder. `/` always does.
            && (self.out.as_deref()).is_some_and(|o| !crate::session::inside(o, p))
    }
}

/// Unix: `/`. Windows: the top of the drive that Windows is on.
fn is_system_drive(p: &Path) -> bool {
    let system = std::env::var("SystemDrive").unwrap_or_default();
    let text = p.to_string_lossy().to_uppercase();
    cfg!(unix) || system.is_empty() || text.contains(&system.to_uppercase())
}

/// The mounted drives.
#[cfg(unix)]
struct Drives {
    all: Vec<Drive>,
    /// macOS: the system can find a folder also under a name in other letters. How it compares
    /// letters outside ASCII is not known here, so those are always in doubt.
    fold: bool,
}

#[cfg(unix)]
struct Drive {
    at: PathBuf,
    /// A drive of this computer.
    local: bool,
}

/// How sure it is that a path is on a drive.
#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    Doubt,
    Fold,
    Exact,
}

#[cfg(unix)]
impl Drives {
    fn new(all: impl Iterator<Item = (PathBuf, bool)>) -> Drives {
        Drives {
            all: all.map(|(at, local)| Drive { at, local }).collect(),
            fold: cfg!(target_os = "macos"),
        }
    }

    fn allow(&self, p: &Path, out: Option<&Path>) -> bool {
        // Devices, and folders that connect to a server when somebody opens them.
        let mut system = vec!["/dev", "/proc", "/sys", "/net"];
        if self.fold {
            // Other ways to the same files, also to those on a server. No session has them.
            system.push("/System/Volumes");
            let first = p.components().nth(1);
            if first.is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
                return false;
            }
        }
        if system.iter().any(|s| self.holds(Path::new(s), p).is_some()) {
            return false;
        }
        let Some((n, sure)) = self.of(p) else {
            return false;
        };
        let same = || out.and_then(|o| self.of(o)).is_some_and(|(o, _)| o == n);
        self.all[n].local || (sure != Match::Doubt && same())
    }

    /// The number of the drive that holds `p`: the deepest one, and in doubt one that is not local.
    fn of(&self, p: &Path) -> Option<(usize, Match)> {
        let all = self.all.iter().enumerate();
        all.filter_map(|(n, d)| Some((n, d, self.holds(&d.at, p)?)))
            .filter(|(_, d, sure)| !d.local || *sure != Match::Doubt)
            // The last one of two at the same place covers the other.
            .max_by_key(|(n, d, sure)| (d.at.components().count(), *sure, !d.local, *n))
            .map(|(n, _, sure)| (n, sure))
    }

    /// Whether `p` is `folder` or lies in it, from the names alone.
    fn holds(&self, folder: &Path, p: &Path) -> Option<Match> {
        if p.starts_with(folder) {
            return Some(Match::Exact);
        }
        let mut rest = p.components();
        let mut sure = Match::Fold;
        for a in folder.components() {
            let (a, b) = (a.as_os_str(), rest.next()?);
            let b = b.as_os_str();
            let lower = |s: &std::ffi::OsStr| s.to_string_lossy().to_lowercase();
            if a == b || (self.fold && a.is_ascii() && b.is_ascii() && lower(a) == lower(b)) {
                continue;
            }
            if !self.fold || (a.is_ascii() && b.is_ascii()) {
                return None;
            }
            sure = Match::Doubt;
        }
        Some(sure)
    }

    #[cfg(target_os = "linux")]
    fn now() -> Drives {
        Drives::from_mountinfo(&std::fs::read("/proc/self/mountinfo").unwrap_or_default())
    }

    /// Lines like `36 35 98:0 /top /mnt/a\040b rw - ext4 /dev/sda1 rw`. Local are drives with a device
    /// and the kinds that need none; a kind that is not known is not local.
    #[cfg(target_os = "linux")]
    fn from_mountinfo(text: &[u8]) -> Drives {
        use std::os::unix::ffi::OsStringExt;
        const LOCAL: [&[u8]; 4] = [b"tmpfs", b"overlay", b"zfs", b"ramfs"];
        let one = |line: &[u8]| {
            let mut words = line.split(|b| *b == b' ');
            let at = unescaped(words.nth(4)?);
            let mut words = words.skip_while(|w| *w != b"-").skip(1);
            let (kind, device) = (words.next()?, words.next()?);
            let local = LOCAL.contains(&kind)
                || (device.starts_with(b"/dev/") && kind != b"fuse" && !kind.starts_with(b"fuse."));
            Some((std::ffi::OsString::from_vec(at).into(), local))
        };
        Drives::new(text.split(|b| *b == b'\n').filter_map(one))
    }

    #[cfg(target_os = "macos")]
    fn now() -> Drives {
        use std::ffi::{CStr, OsStr};
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: with no buffer it only counts.
        let n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        // Some more, for drives that are connected in the meantime.
        let mut v: Vec<libc::statfs> = Vec::with_capacity(n.max(0) as usize + 8);
        let bytes = v.capacity() * size_of::<libc::statfs>();
        // SAFETY: the buffer has this size, and the call says how many entries it wrote.
        unsafe {
            let n = libc::getfsstat(v.as_mut_ptr(), bytes as i32, libc::MNT_NOWAIT);
            v.set_len((n.max(0) as usize).min(v.capacity()));
        }
        let one = |m: &libc::statfs| {
            // SAFETY: the system ends both texts with a zero.
            let (at, kind) = unsafe {
                (
                    CStr::from_ptr(m.f_mntonname.as_ptr()),
                    CStr::from_ptr(m.f_fstypename.as_ptr()),
                )
            };
            // `autofs` connects to a server when somebody opens it.
            let local = m.f_flags & libc::MNT_LOCAL as u32 != 0 && kind != c"autofs";
            (PathBuf::from(OsStr::from_bytes(at.to_bytes())), local)
        };
        Drives::new(v.iter().map(one))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn now() -> Drives {
        Drives::new(std::iter::empty())
    }
}

/// `\040` is a space: the system writes such bytes as three octal digits.
#[cfg(target_os = "linux")]
fn unescaped(w: &[u8]) -> Vec<u8> {
    let (mut out, mut n) = (Vec::new(), 0);
    while n < w.len() {
        let digits = w.get(n + 1..n + 4).filter(|_| w[n] == b'\\');
        let digits = digits.and_then(|d| std::str::from_utf8(d).ok());
        if let Some(b) = digits.and_then(|d| u8::from_str_radix(d, 8).ok()) {
            out.push(b);
            n += 4;
        } else {
            out.push(w[n]);
            n += 1;
        }
    }
    out
}

/// A session has only full paths as the system gives them: `\\?\C:\…` for a drive with a letter,
/// `\\?\UNC\server\share\…` for a share, also when it has a letter.
#[cfg(not(unix))]
struct Drives;

#[cfg(not(unix))]
impl Drives {
    fn now() -> Drives {
        Drives
    }

    fn allow(&self, p: &Path, out: Option<&Path>) -> bool {
        use std::path::Prefix;
        let prefix = |p: &Path| match p.components().next() {
            Some(Component::Prefix(x)) => Some(x.as_os_str().to_ascii_lowercase()),
            _ => None,
        };
        let Some(Component::Prefix(x)) = p.components().next() else {
            return false;
        };
        let same = out.is_some_and(|o| prefix(o) == prefix(p));
        match x.kind() {
            Prefix::VerbatimDisk(letter) => same || !is_share(letter),
            Prefix::VerbatimUNC(..) => same,
            _ => false,
        }
    }
}

#[cfg(windows)]
fn is_share(letter: u8) -> bool {
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOTE: u32 = 4;
    let root = [letter.into(), b':'.into(), b'\\'.into(), 0u16];
    // SAFETY: the text ends with a zero.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

#[cfg(not(any(unix, windows)))]
fn is_share(_: u8) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn only_drives_of_this_computer() {
        let d = Drives::from_mountinfo(
            b"1 0 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
              2 1 8:2 / /media/CARD\\0401 rw - exfat /dev/sdb1 rw\n\
              3 1 0:9 / /mnt/nas rw shared:2 master:1 - nfs4 server:/films rw\n\
              4 1 0:9 / /mnt/smb rw - cifs //server/films rw\n\
              5 1 0:9 / /mnt/ssh rw - fuse.sshfs /dev/fake rw\n\
              8 1 0:9 / /mnt/own rw - fuse /dev/fuse rw\n\
              9 1 8:3 / /media/ntfs rw - fuseblk /dev/sdc1 rw\n\
              6 1 0:9 / /auto rw - autofs auto_net rw\n\
              7 1 0:9 / /run rw - tmpfs tmpfs rw\n",
        );
        for (p, out, good) in [
            ("/home/x/Films", "/home/x/out", true),
            ("/media/CARD 1", "/home/x/out", true),
            ("/run/x", "/home/x/out", true),
            ("/mnt/nas/a", "/home/x/out", false),
            ("/mnt/nas/a", "/mnt/nas/out", true),
            ("/mnt/smb/a", "/mnt/nas/out", false),
            ("/mnt/ssh", "/home/x/out", false),
            ("/mnt/own/x", "/home/x/out", false),
            ("/media/ntfs/x", "/home/x/out", true),
            ("/auto/server", "/home/x/out", false),
            ("/net/server", "/home/x/out", false),
            ("/proc/1", "/home/x/out", false),
            ("/dev/shm", "/home/x/out", false),
        ] {
            let (p, out) = (Path::new(p), Path::new(out));
            assert_eq!(d.allow(p, Some(out)), good, "{p:?} {out:?}");
        }
    }

    /// As on macOS.
    #[cfg(unix)]
    #[test]
    fn other_letters_for_the_same_folder() {
        let all = [
            ("/", true),
            ("/System/Volumes/Data", true),
            ("/Volumes/NAS", false),
            ("/Volumes/Caf\u{e9}", false),
            ("/Volumes/CARD", true),
            ("/Volumes/\u{c9}t\u{e9}", true),
        ];
        let mut d = Drives::new(all.into_iter().map(|(p, l)| (p.into(), l)));
        d.fold = true;
        let home = "/Users/x/out";
        for (p, out, good) in [
            ("/Users/x/Films", home, true),
            ("/Volumes/CARD", home, true),
            ("/volumes/card/DCIM", home, true),
            ("/Volumes/\u{c9}t\u{e9}/DCIM", home, true),
            ("/Users/x/\u{c9}t\u{e9}", home, true),
            ("/Volumes/NAS/x", home, false),
            ("/volumes/nas/x", home, false),
            ("/volumes/nas/x", "/Volumes/NAS/out", true),
            // Two forms of the same letter, and a letter that folds to an ASCII one.
            ("/Volumes/Cafe\u{301}/x", home, false),
            ("/Volumes/CAF\u{c9}/x", home, false),
            ("/Volumes/NA\u{17f}/x", home, false),
            ("/Volumes/NA\u{17f}/x", "/Volumes/NAS/out", false),
            ("/System/Volumes/Data/Volumes/NAS/x", home, false),
            ("/system/volumes/data/Users/x", home, false),
            ("/NET/server", home, false),
            ("/Dev/fd", home, false),
            ("/.vol/1/2", home, false),
            ("/.nofollow/Volumes/NAS", home, false),
        ] {
            let (p, out) = (Path::new(p), Path::new(out));
            assert_eq!(d.allow(p, Some(out)), good, "{p:?} {out:?}");
        }
        d.fold = false;
        assert!(d.allow(Path::new("/volumes/nas/x"), None));
    }

    #[cfg(windows)]
    #[test]
    fn only_drives_of_this_computer() {
        let out = Path::new(r"\\?\UNC\nas\films\out");
        for (p, good) in [
            (r"\\?\C:\Films", true),
            (r"\\?\UNC\NAS\Films\a", true),
            (r"\\?\UNC\other\films\a", false),
            (r"\\other\films\a", false),
            (r"\\.\C:\Films", false),
            (r"\\?\GLOBALROOT\Device\Mup\other\films", false),
            (r"C:\Films\CON", false),
        ] {
            assert_eq!(Drives.allow(Path::new(p), Some(out)), good, "{p}");
        }
        assert!(
            is_system_drive(Path::new(r"\\?\C:\")) || std::env::var("SystemDrive").unwrap() != "C:"
        );
        assert!(!is_system_drive(Path::new(r"\\?\Q:\")));
    }

    #[cfg(unix)]
    #[test]
    fn folders_that_no_session_has() {
        let t = tempfile::tempdir().unwrap();
        let t = t.path().canonicalize().unwrap();
        let (films, out) = (t.join("Films"), t.join("out"));
        std::fs::create_dir(&films).unwrap();
        std::fs::create_dir(&out).unwrap();
        std::os::unix::fs::symlink(&films, t.join("link")).unwrap();
        let places = Places::new(&out);
        assert!(places.root(&films));
        assert!(places.root(&t.join("Card that is not connected")));
        for bad in [
            Path::new("/"),
            &t,
            &out,
            &t.join("link"),
            Path::new("Films"),
        ] {
            assert!(!places.root(bad), "{bad:?}");
        }
    }
}
