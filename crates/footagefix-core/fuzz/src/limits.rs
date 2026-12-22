//! What every target checks besides "no crash": memory, work and time stay in proportion to the
//! input. A damaged size field must never make the app ask for 4 GB or read a file a thousand
//! times over.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use footagefix_core::read_at::ReadAt;

/// The system allocator with a count of the bytes in use and their highest value.
pub struct Counting;

static USED: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);

fn grow(n: usize) {
    let now = USED.fetch_add(n as u64, Relaxed) + n as u64;
    PEAK.fetch_max(now, Relaxed);
}

// SAFETY: every call goes to `System` unchanged; only counters are added.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grow(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        grow(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        USED.fetch_sub(l.size() as u64, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        grow(new);
        USED.fetch_sub(l.size() as u64, Relaxed);
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The app's fixed read buffers (8 MiB scan windows, 4 MiB heads) and the most samples it accepts in
/// one fragment (4 million, `MAX_RUN` in canon-dat, about 200 MB while the list grows).
const MEMORY_BASE: u64 = 256 << 20;
/// A sample table entry takes 4 bytes in the file and about 100 as tables and a new index.
const MEMORY_PER_BYTE: u64 = 400;
/// Overflow checks are on and the machine is shared, so these are generous.
const TIME_BASE: Duration = Duration::from_secs(3);
const TIME_PER_KIB: Duration = Duration::from_millis(20);

/// Runs `f` on `len` bytes of input and fails when it used too much memory or time. A slow run
/// is repeated, because the machine may have been busy.
pub fn bounded<T>(len: usize, mut f: impl FnMut() -> T) -> T {
    let allowed = TIME_BASE + TIME_PER_KIB * (len / 1024) as u32;
    let mut quickest = Duration::MAX;
    for _ in 0..3 {
        let before = USED.load(Relaxed);
        PEAK.store(before, Relaxed);
        let t = Instant::now();
        let out = f();
        quickest = quickest.min(t.elapsed());
        let peak = PEAK.load(Relaxed).saturating_sub(before);
        let most = MEMORY_BASE + MEMORY_PER_BYTE * len as u64;
        assert!(
            peak <= most,
            "memory: {peak} bytes for {len} bytes of input"
        );
        if quickest <= allowed {
            return out;
        }
    }
    panic!("time: {quickest:?} for {len} bytes of input (limit {allowed:?})");
}

/// An input in memory that counts the bytes read from it.
pub struct Metered<'a> {
    data: &'a [u8],
    read: AtomicU64,
}

impl<'a> Metered<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Metered {
            data,
            read: AtomicU64::new(0),
        }
    }

    /// Fails when the input was read more than `times` times over (a small file may be read a
    /// few MiB in all).
    pub fn check(&self, times: u64) {
        let read = self.read.load(Relaxed);
        let most = (16 << 20) + times * self.data.len() as u64;
        assert!(
            read <= most,
            "work: read {read} bytes of a {} byte input",
            self.data.len()
        );
    }
}

impl ReadAt for Metered<'_> {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let n = self.data.read_at(buf, offset)?;
        self.read.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

/// Splits `CLIP` + u32 BE length + clip + rest, the form of inputs that carry a healthy clip.
pub fn split_clip(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let rest = data.strip_prefix(b"CLIP")?;
    let n = u32::from_be_bytes(rest.get(..4)?.try_into().unwrap()) as usize;
    rest.get(4..)?.split_at_checked(n)
}

/// Engine start-up that must not count against an input: the app's name, no ffmpeg, the
/// built-in profiles.
pub fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        footagefix_core::init();
        footagefix_core::ffmpeg::disable();
        assert!(!footagefix_core::bank::bank().is_empty());
        assert!(!footagefix_core::profile::bank().is_empty());
    });
}
