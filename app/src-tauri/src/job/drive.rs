//! Reading what a drive really holds.
//!
//! After a program writes a file, the computer still has the bytes in its memory, and a normal read
//! gives those back: it cannot show what the drive kept. Before "Move damaged files" deletes an
//! original, the copy must be read **from the drive**. Each system has one way that is sure:
//!
//! - **macOS and Linux:** the file's pages are dropped from memory (`msync` with `MS_INVALIDATE`,
//!   `posix_fadvise` with `POSIX_FADV_DONTNEED`), and `mincore` must say that none is left. What is
//!   read after that comes from the drive.
//! - **Windows:** the file is opened with `FILE_FLAG_NO_BUFFERING`. Reads go around the memory, or
//!   they fail.
//!
//! When that does not work on a drive, [`FromDrive::open`] fails, and nothing is moved to that drive.
//! For a network drive, "the drive" is the server: what its own memory does cannot be seen from here.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

pub const BLOCK: usize = 4 << 20;
/// Reads around the memory start and end at whole sectors, and so does the memory they go to.
const ALIGN: usize = 4096;

/// A file read in blocks, from the drive.
pub struct FromDrive<R = File> {
    file: R,
    buf: Vec<u8>,
    start: usize,
    /// The size of the file when it was opened. Only this many bytes are its end: a read that gives
    /// less than it was asked for is not.
    len: u64,
    pos: u64,
}

impl FromDrive {
    /// Fails when this computer cannot promise that the bytes come from the drive.
    pub fn open(path: &Path) -> io::Result<FromDrive> {
        #[cfg(unix)]
        let file = {
            let f = File::open(path)?;
            unix::forget(&f)?;
            f
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
            const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
            File::options()
                .read(true)
                .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN)
                .open(path)?
        };
        FromDrive::of(file)
    }

    /// From the drive when that is possible, else as every program reads. For an original: reading it
    /// again from its drive also finds a mistake of the first reading.
    pub fn open_or_plain(path: &Path) -> io::Result<FromDrive> {
        FromDrive::open(path).or_else(|_| File::open(path).and_then(FromDrive::of))
    }

    fn of(file: File) -> io::Result<FromDrive> {
        let len = file.metadata()?.len();
        Ok(FromDrive::new(file, len))
    }
}

impl<R: Read> FromDrive<R> {
    fn new(file: R, len: u64) -> FromDrive<R> {
        let buf = vec![0u8; BLOCK + ALIGN];
        let start = buf.as_ptr().align_offset(ALIGN);
        FromDrive {
            file,
            buf,
            start,
            len,
            pos: 0,
        }
    }

    /// The next [`BLOCK`] bytes, fewer at the end of the file, none after it. An error when the file
    /// ends before its size, or a read goes past it. (Growth after the last read is for the caller.)
    pub fn block(&mut self) -> io::Result<&[u8]> {
        let buf = &mut self.buf[self.start..self.start + BLOCK];
        let mut n = 0;
        while n < BLOCK && self.pos < self.len {
            // After a part of a sector in the middle of a file, Windows refuses the next read. That
            // is an error like any other here, never the end.
            match self.file.read(&mut buf[n..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(k) => {
                    n += k;
                    self.pos += k as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if self.pos > self.len {
            return Err(io::Error::other("the file became longer while it was read"));
        }
        Ok(&buf[..n])
    }
}

/// Waits until the drive has the file.
pub fn flush(f: &File) -> io::Result<()> {
    let r = f.sync_all();
    // Some network drives do not know the strong flush that `sync_all` asks for on macOS.
    #[cfg(target_os = "macos")]
    if let Err(e) = &r
        && matches!(
            e.raw_os_error(),
            Some(libc::ENOTSUP | libc::ENOTTY | libc::EINVAL)
        )
    {
        use std::os::fd::AsRawFd;
        // SAFETY: a valid descriptor.
        return match unsafe { libc::fsync(f.as_raw_fd()) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        };
    }
    r
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    /// Mapped at once, to keep the address space small. A multiple of every page size.
    const WINDOW: u64 = 1 << 30;

    /// Drops the file's pages from the computer's memory, and makes sure that they are gone.
    pub fn forget(f: &File) -> io::Result<()> {
        let len = f.metadata()?.len();
        if lives_in_memory(f) {
            return Ok(());
        }
        // Another program can read the file at the same moment. Then a second try helps.
        for _ in 0..5 {
            let mut left = 0;
            let mut at = 0;
            while at < len {
                left += drop_window(f, at, (len - at).min(WINDOW) as usize)?;
                at += WINDOW;
            }
            if left == 0 {
                #[cfg(target_os = "macos")]
                // SAFETY: a valid descriptor. The check itself should not fill the memory.
                unsafe {
                    libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1)
                };
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(io::Error::other(
            "the file stays in the computer's memory, so it cannot be read back from the drive",
        ))
    }

    /// Drops one part of the file from memory. The number of its pages that are still there.
    fn drop_window(f: &File, at: u64, len: usize) -> io::Result<usize> {
        // SAFETY: a new mapping of a valid descriptor, unmapped below. It is never read through, so
        // a file that gets shorter meanwhile does no harm.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                f.as_raw_fd(),
                at as libc::off_t,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let r = forget_mapped(f, at, map, len);
        // SAFETY: the mapping made above.
        unsafe { libc::munmap(map, len) };
        r
    }

    fn forget_mapped(f: &File, at: u64, map: *mut libc::c_void, len: usize) -> io::Result<usize> {
        #[cfg(target_os = "macos")]
        {
            let _ = (f, at);
            // SAFETY: the whole of a valid mapping.
            if unsafe { libc::msync(map, len, libc::MS_INVALIDATE) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            // SAFETY: a valid descriptor; the call only gives advice about its pages.
            let e = unsafe {
                libc::posix_fadvise(
                    f.as_raw_fd(),
                    at as libc::off_t,
                    len as libc::off_t,
                    libc::POSIX_FADV_DONTNEED,
                )
            };
            if e != 0 {
                return Err(io::Error::from_raw_os_error(e));
            }
        }
        // SAFETY: asks for a constant.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize;
        let mut pages = vec![0u8; len.div_ceil(page)];
        // SAFETY: the whole of a valid mapping, and one byte for each of its pages.
        if unsafe { libc::mincore(map, len, pages.as_mut_ptr().cast()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pages.iter().filter(|p| **p & 1 != 0).count())
    }

    /// A "drive" that is the computer's memory (`/dev/shm`): there is nothing behind it.
    fn lives_in_memory(f: &File) -> bool {
        #[cfg(target_os = "linux")]
        {
            const TMPFS: i64 = 0x0102_1994;
            const RAMFS: i64 = 0x8584_58f6;
            // SAFETY: a zeroed `statfs` is valid, and the call fills it.
            let mut s: libc::statfs = unsafe { std::mem::zeroed() };
            let ok = unsafe { libc::fstatfs(f.as_raw_fd(), &mut s) } == 0;
            #[allow(clippy::unnecessary_cast)] // another type on other computers
            let kind = s.f_type as i64;
            ok && (kind == TMPFS || kind == RAMFS)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = f;
            false
        }
    }
}

/// Made-up drives for tests: images whose bytes can be changed behind the system's back.
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
pub mod testing {
    use std::os::unix::fs::FileExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    pub struct Image {
        _dir: tempfile::TempDir,
        file: PathBuf,
        /// Where it is mounted.
        pub top: PathBuf,
    }

    fn run(cmd: &str, args: &[&str]) -> bool {
        let s = Command::new(cmd)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        s.is_ok_and(|s| s.success())
    }

    impl Image {
        /// A new drive (160 MB: FootageFix keeps 64 MB free) with the file system `kind`. `None` where the test may not make one: never on
        /// GitHub's machines, where that would hide a missing test.
        pub fn new(kind: &str) -> Option<Image> {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("drive.dmg");
            let top = dir.path().join("mnt");
            std::fs::create_dir(&top).unwrap();
            let (f, t) = (file.display().to_string(), top.display().to_string());
            // Making and mounting an image fails now and then on a busy machine.
            let ok = (0..5).any(|n| {
                std::thread::sleep(std::time::Duration::from_secs(n));
                let _ = std::fs::remove_file(&file);
                Image::make(kind, &f, &t)
            });
            if !ok {
                assert!(
                    std::env::var_os("GITHUB_ACTIONS").is_none(),
                    "no {kind} image on a machine that must have one"
                );
                eprintln!("skipped: this computer cannot make a {kind} image");
                return None;
            }
            Some(Image {
                _dir: dir,
                file,
                top,
            })
        }

        #[cfg(target_os = "macos")]
        fn make(kind: &str, file: &str, top: &str) -> bool {
            let new = ["create", "-size", "160m", "-volname", "FFTEST", "-fs"];
            run("hdiutil", &[&new[..], &[kind, file]].concat())
                && run(
                    "hdiutil",
                    &["attach", "-nobrowse", "-mountpoint", top, file],
                )
        }

        #[cfg(target_os = "linux")]
        fn make(kind: &str, file: &str, top: &str) -> bool {
            // SAFETY: these calls only ask who runs the test.
            let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
            let own = format!("root_owner={uid}:{gid}");
            let mine = format!("loop,uid={uid},gid={gid}");
            std::fs::File::create(file)
                .and_then(|f| f.set_len(160 << 20))
                .is_ok()
                && match kind {
                    "ext4" => {
                        run("mkfs.ext4", &["-q", "-F", "-E", &own, file])
                            && run("sudo", &["-n", "mount", "-o", "loop", file, top])
                    }
                    _ => {
                        run(&format!("mkfs.{kind}"), &[file])
                            && run("sudo", &["-n", "mount", "-o", &mine, file, top])
                    }
                }
        }

        /// Takes the drive off the computer. [`Image::plug`] brings it back.
        #[cfg(target_os = "macos")]
        pub fn unplug(&self) {
            let top = self.top.display().to_string();
            let gone = (0..5).any(|n| {
                std::thread::sleep(std::time::Duration::from_secs(n));
                run("hdiutil", &["detach", "-force", &top])
            });
            assert!(gone, "the image stays mounted");
        }

        #[cfg(target_os = "macos")]
        pub fn plug(&self) {
            // `hdiutil detach` can take the folder of the mount with it.
            std::fs::create_dir_all(&self.top).unwrap();
            let (file, top) = (
                self.file.display().to_string(),
                self.top.display().to_string(),
            );
            let args = ["attach", "-nobrowse", "-mountpoint", &top, &file];
            let back = (0..5).any(|n| {
                std::thread::sleep(std::time::Duration::from_secs(n));
                run("hdiutil", &args)
            });
            assert!(back, "the image cannot be mounted again");
        }

        /// Changes every 4 KB of `bytes` on the drive, below its file system. The number of changes.
        pub fn spoil(&self, bytes: &[u8]) -> usize {
            let disk = std::fs::read(&self.file).unwrap();
            let f = std::fs::File::options()
                .write(true)
                .open(&self.file)
                .unwrap();
            let known: std::collections::HashMap<&[u8], &[u8]> = bytes
                .chunks(4096)
                .filter(|b| b.len() == 4096)
                .map(|b| (&b[..16], b))
                .collect();
            let mut n = 0;
            for at in (0..disk.len() - 4096).step_by(512) {
                if known.get(&disk[at..at + 16]) == Some(&&disk[at..at + 4096]) {
                    f.write_all_at(&[!disk[at + 99]], at as u64 + 99).unwrap();
                    n += 1;
                }
            }
            f.sync_all().unwrap();
            n
        }
    }

    impl Drop for Image {
        fn drop(&mut self) {
            let top = self.top.display().to_string();
            for n in 0..5 {
                std::thread::sleep(std::time::Duration::from_secs(n));
                let gone = if cfg!(target_os = "macos") {
                    run("hdiutil", &["detach", "-force", &top])
                } else {
                    run("sudo", &["-n", "umount", &top])
                };
                if gone {
                    break;
                }
            }
        }
    }

    /// The file systems to test: the usual one of the system, and one of cards and shared drives.
    pub const KINDS: [&str; 2] = if cfg!(target_os = "macos") {
        ["APFS", "ExFAT"]
    } else {
        ["ext4", "vfat"]
    };

    /// `n` bytes in which every 4 KB is different.
    pub fn film(n: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        (0..n.div_ceil(8))
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()
            })
            .take(n)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all<R: Read>(mut r: FromDrive<R>) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let b = r.block()?;
            if b.is_empty() {
                return Ok(out);
            }
            out.extend_from_slice(b);
        }
    }

    fn all(r: FromDrive) -> Vec<u8> {
        read_all(r).unwrap()
    }

    /// A drive that gives `part` bytes at a time, and after `stop` bytes nothing, or an error.
    struct Slow<'a> {
        bytes: &'a [u8],
        part: usize,
        stop: usize,
        refuses: bool,
        at: usize,
    }

    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.at == self.stop && self.refuses {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let n = self.part.min(buf.len()).min(self.stop - self.at);
            buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    /// A drive may give less than it is asked for, also a part of a sector. That was taken for the end
    /// of the file on Windows, so the rest was never compared.
    #[test]
    fn a_short_read_is_not_the_end() {
        let bytes: Vec<u8> = (0..BLOCK + 70_001).map(|i| (i * 7 / 3) as u8).collect();
        let len = bytes.len();
        let read = |part, stop, refuses, len: usize| {
            let slow = Slow {
                bytes: &bytes,
                part,
                stop,
                refuses,
                at: 0,
            };
            read_all(FromDrive::new(slow, len as u64))
        };
        for part in [1000, 4096, 5000, BLOCK - 1, BLOCK] {
            assert!(read(part, len, false, len).unwrap() == bytes, "{part}");
            // It gives nothing more, or refuses to go on (Windows), before the end.
            for stop in [5000, BLOCK, len - 1] {
                assert!(read(part, stop, false, len).is_err(), "{part} {stop}");
                assert!(read(part, stop, true, len).is_err(), "{part} {stop}");
            }
            // It got longer: never more than its size.
            let r = read(part, len, false, len - 1);
            assert!(r.is_err() || r.unwrap() == bytes[..len - 1], "{part}");
        }
    }

    #[test]
    fn every_byte_comes_in_order_for_every_length() {
        let t = tempfile::tempdir().unwrap();
        for n in [0, 1, 4095, 4096, 4097, BLOCK, BLOCK + 1, 2 * BLOCK + 70_000] {
            let bytes: Vec<u8> = (0..n).map(|i| (i * 7 / 3) as u8).collect();
            let p = t.path().join(format!("{n}.MP4"));
            std::fs::write(&p, &bytes).unwrap();
            File::options()
                .write(true)
                .open(&p)
                .and_then(|f| flush(&f))
                .unwrap();
            assert!(all(FromDrive::open(&p).unwrap()) == bytes, "{n}");
            assert!(all(FromDrive::open_or_plain(&p).unwrap()) == bytes, "{n}");
        }
    }

    /// The drive holds other bytes than were written. A normal read does not see it: the computer
    /// still has the right bytes in memory. [`FromDrive`] must see every change.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_change_on_the_drive_is_seen() {
        for kind in testing::KINDS {
            let Some(image) = testing::Image::new(kind) else {
                continue;
            };
            let bytes = testing::film(9 << 20);
            let p = image.top.join("X.MP4");
            std::fs::write(&p, &bytes).unwrap();
            flush(&File::options().write(true).open(&p).unwrap()).unwrap();
            assert_eq!(image.spoil(&bytes), bytes.len() / 4096, "{kind}");
            assert!(
                std::fs::read(&p).unwrap() == bytes,
                "{kind}: a normal read gives what is in memory"
            );
            let now = all(FromDrive::open(&p).unwrap());
            let seen = now
                .chunks(4096)
                .zip(bytes.chunks(4096))
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(seen, bytes.len() / 4096, "{kind}");
        }
    }

    /// Windows lets nobody change a drive below its file system while it is in use. So this asks the
    /// drive's own counter: [`FromDrive`] makes the drive read the whole file, and a normal read of the
    /// same file right after it was written does not.
    #[cfg(windows)]
    #[test]
    fn the_drive_itself_reads_the_file() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn DeviceIoControl(
                device: *mut std::ffi::c_void,
                code: u32,
                input: *const std::ffi::c_void,
                input_size: u32,
                output: *mut std::ffi::c_void,
                output_size: u32,
                returned: *mut u32,
                overlapped: *mut std::ffi::c_void,
            ) -> i32;
        }
        const IOCTL_DISK_PERFORMANCE: u32 = 0x0007_0020;

        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("X.MP4");
        let size = 64usize << 20;
        let drive = p.to_string_lossy().chars().next().unwrap();
        // The bytes the drive has read since the computer started.
        let read = || {
            let d = File::options()
                .access_mode(0)
                .share_mode(3)
                .open(format!(r"\\.\{drive}:"))
                .unwrap();
            let (mut out, mut n) = ([0i64; 16], 0u32);
            // SAFETY: a valid handle, and a buffer larger than `DISK_PERFORMANCE`, which starts with
            // the bytes read.
            let ok = unsafe {
                DeviceIoControl(
                    d.as_raw_handle(),
                    IOCTL_DISK_PERFORMANCE,
                    std::ptr::null(),
                    0,
                    out.as_mut_ptr().cast(),
                    size_of_val(&out) as u32,
                    &mut n,
                    std::ptr::null_mut(),
                )
            };
            assert!(ok != 0, "{}", io::Error::last_os_error());
            out[0] as usize
        };
        let bytes: Vec<u8> = (0..size).map(|i| (i * 7 / 3) as u8).collect();
        std::fs::write(&p, &bytes).unwrap();
        flush(&File::options().write(true).open(&p).unwrap()).unwrap();
        // Other programs read from the drive too, so the normal read may need a second try.
        let plain = (0..5)
            .map(|_| {
                let before = read();
                assert!(std::fs::read(&p).unwrap() == bytes);
                read() - before
            })
            .min()
            .unwrap();
        assert!(plain < size / 2, "a normal read asked the drive: {plain}");
        let before = read();
        assert!(all(FromDrive::open(&p).unwrap()) == bytes);
        let asked = read() - before;
        assert!(asked >= size, "the drive read only {asked} of {size} bytes");
    }
}
