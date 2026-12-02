//! Low priority for the job's worker threads.
//!
//! Repairs read and write gigabytes and run ffmpeg. They must not make the computer (or the
//! app's own window) feel slow. Each worker thread lowers its own priority when it starts:
//!
//! - macOS: the "utility" quality-of-service class (`pthread_set_qos_class_self_np`). The
//!   system then gives the thread less CPU time and lower I/O priority, and runs it on the
//!   efficiency cores first.
//! - Windows: `THREAD_MODE_BACKGROUND_BEGIN`, which lowers CPU, I/O and memory priority.
//! - Elsewhere: nothing.

/// Lowers the calling thread's priority. Call it first thing in a worker thread.
pub fn lower_this_thread() {
    #[cfg(target_os = "macos")]
    // SAFETY: the call only changes the calling thread's scheduling class; it takes no
    // pointers. A failure (non-zero return) leaves the thread at its old priority.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(windows)]
    // SAFETY: `GetCurrentThread` returns a pseudo-handle that is always valid for the calling
    // thread; `SetThreadPriority` only changes its priority.
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}
