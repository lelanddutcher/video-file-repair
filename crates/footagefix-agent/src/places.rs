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

/// The mounted drives: where, and whether it is a drive of this computer.
#[cfg(unix)]
struct Drives(Vec<(PathBuf, bool)>);

#[cfg(unix)]
impl Drives {
    fn allow(&self, p: &Path, out: Option<&Path>) -> bool {
        let here = self.of(p);
        let same = || out.is_some_and(|o| self.of(o) == here);
        let system = ["/dev", "/proc", "/sys", "/net"];
        !system.iter().any(|s| p.starts_with(s)) && here.is_some_and(|n| self.0[n].1 || same())
    }

    /// The number of the drive that holds `p`.
    fn of(&self, p: &Path) -> Option<usize> {
        let holds = (0..self.0.len()).filter(|n| p.starts_with(&self.0[*n].0));
        // The last one of two at the same place covers the other.
        holds.max_by_key(|n| (self.0[*n].0.components().count(), *n))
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
                || (device.starts_with(b"/dev/") && !kind.starts_with(b"fuse."));
            Some((std::ffi::OsString::from_vec(at).into(), local))
        };
        Drives(text.split(|b| *b == b'\n').filter_map(one).collect())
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
        Drives(v.iter().map(one).collect())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn now() -> Drives {
        Drives(Vec::new())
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
            ("/auto/server", "/home/x/out", false),
            ("/net/server", "/home/x/out", false),
            ("/proc/1", "/home/x/out", false),
            ("/dev/shm", "/home/x/out", false),
        ] {
            let (p, out) = (Path::new(p), Path::new(out));
            assert_eq!(d.allow(p, Some(out)), good, "{p:?} {out:?}");
        }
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
