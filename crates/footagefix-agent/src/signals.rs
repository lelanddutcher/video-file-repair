//! Ctrl-C, and the other signals that ask a program to end.

use std::io::{self, Read};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI32, Ordering};

use libc::c_int;

/// Ctrl-C, the end of the session or of the client, and a closed terminal window.
const ASKS: [c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

/// Where [`note`] writes.
static TO: AtomicI32 = AtomicI32::new(-1);

/// Runs inside a signal: it may only do what is safe there.
extern "C" fn note(signal: c_int) {
    let b = signal as u8;
    // SAFETY: `write` is safe in a signal, and the file is never closed.
    unsafe { libc::write(TO.load(Ordering::Relaxed), (&raw const b).cast(), 1) };
}

/// At the first of these signals, runs `end` on a thread of its own, and then ends the program as
/// the signal would have done. A second signal ends it at once. One that the program was started
/// to ignore (`nohup`) stays ignored. Programs that this one starts get the signals as usual.
pub(crate) fn before_the_end(end: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let (mut from, to) = UnixStream::pair()?;
    TO.store(to.into_raw_fd(), Ordering::Relaxed);
    // SAFETY: plain system calls with valid pointers; all zeros is a valid `sigaction`.
    let taken = unsafe {
        let mut taken = Vec::new();
        for n in ASKS {
            let mut a: libc::sigaction = std::mem::zeroed();
            libc::sigaction(n, std::ptr::null(), &mut a);
            if a.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            a = std::mem::zeroed();
            a.sa_sigaction = note as extern "C" fn(c_int) as usize;
            a.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut a.sa_mask);
            if libc::sigaction(n, &a, std::ptr::null_mut()) == 0 {
                taken.push(n);
            }
        }
        taken
    };
    std::thread::spawn(move || {
        let mut signal = [0u8];
        if from.read_exact(&mut signal).is_err() {
            return;
        }
        for n in taken {
            // SAFETY: the usual reaction to a signal again.
            unsafe { libc::signal(n, libc::SIG_DFL) };
        }
        end();
        // SAFETY: ends this program.
        unsafe { libc::raise(signal[0].into()) };
        std::process::exit(1);
    });
    Ok(())
}
