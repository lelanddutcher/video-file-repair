//! Files made to hurt: boxes cut short, tables that promise four thousand million samples, pictures of
//! 32768 x 32768. The diagnosis must answer, in bounded time and memory. An allocation that fails ends the
//! whole program, and in agent mode that program is the broker (`docs/design/agent-privacy.md`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use footagefix_core::codec::strict;
use footagefix_core::mp4::{atom, mend, remux};

struct Counting;
/// Bytes asked for since the last [`measured`].
static ALL: AtomicUsize = AtomicUsize::new(0);
static NOW: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system's allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALL.fetch_add(l.size(), Ordering::Relaxed);
        let n = NOW.fetch_add(l.size(), Ordering::Relaxed) + l.size();
        MOST.fetch_max(n, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        ALL.fetch_add(l.size(), Ordering::Relaxed);
        let n = NOW.fetch_add(l.size(), Ordering::Relaxed) + l.size();
        MOST.fetch_max(n, Ordering::Relaxed);
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// One test at a time: they share the counters.
static ALONE: Mutex<()> = Mutex::new(());

/// The work this process did so far: a computer busy with other things does not count as slow code.
#[cfg(unix)]
fn work() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t) },
        0
    );
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

#[cfg(not(unix))]
fn work() -> Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}

/// Runs `f` and tells how much memory it took at most, in MiB, and how much time it needed.
fn measured(what: &str, mib: usize, limit: Duration, f: impl FnOnce()) {
    let before = NOW.load(Ordering::Relaxed);
    MOST.store(before, Ordering::Relaxed);
    ALL.store(0, Ordering::Relaxed);
    let start = work();
    f();
    let took = work() - start;
    let most = (MOST.load(Ordering::Relaxed) - before) >> 20;
    println!("{what}: {most} MiB, {took:.1?}");
    assert!(most <= mib, "{what}: {most} MiB");
    assert!(took < limit, "{what}: {took:.1?}");
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = (body.len() as u32 + 8).to_be_bytes().to_vec();
    b.extend(kind);
    b.extend(body);
    b
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_be_bytes()).collect()
}

struct Movie {
    entry: Vec<u8>,
    stts: Vec<u8>,
    ctts: Vec<u8>,
    stss: Vec<u8>,
    stsc: Vec<u8>,
    stsz: Vec<u8>,
    stco: Vec<u8>,
    data: Vec<u8>,
}

/// 40 pictures in pieces of 2.
fn plain() -> Movie {
    let table = |rows: &[u32], n: u32| [words(&[0, n]), words(rows)].concat();
    let mut entry = vec![0u8; 78];
    entry[7] = 1;
    entry[24..28].copy_from_slice(&words(&[(640 << 16) | 360]));
    Movie {
        entry: bx(b"avc1", &entry),
        stts: table(&[40, 1000], 1),
        ctts: table(&[1, 1000, 39, 2000], 2),
        stss: table(&[1, 11, 21, 31], 4),
        stsc: table(&[1, 2, 1], 1),
        stsz: [words(&[0, 0, 40]), words(&[100; 40])].concat(),
        stco: table(&(0..20).map(|i| 24 + i * 200).collect::<Vec<_>>(), 20),
        data: (0..4000u32).map(|i| (i * 7) as u8).collect(),
    }
}

impl Movie {
    fn moov(&self) -> Vec<u8> {
        let mvhd = [words(&[0, 0, 0, 1000, 1600]), vec![0; 80]].concat();
        let matrix = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
        let tkhd = [
            words(&[0, 0, 0, 1, 0, 1600, 0, 0, 0, 0]),
            words(&matrix),
            words(&[640 << 16, 360 << 16]),
        ]
        .concat();
        let hdlr = [&words(&[0, 0])[..], b"vide", &[0; 13]].concat();
        let stbl = [
            bx(b"stsd", &[words(&[0, 1]), self.entry.clone()].concat()),
            bx(b"stts", &self.stts),
            bx(b"ctts", &self.ctts),
            bx(b"stss", &self.stss),
            bx(b"stsc", &self.stsc),
            bx(b"stsz", &self.stsz),
            bx(b"stco", &self.stco),
        ]
        .concat();
        let minf = [
            bx(b"vmhd", &[0; 12]),
            bx(b"dinf", &bx(b"dref", &words(&[0, 1, 12, 0x7572_6c20, 1]))),
            bx(b"stbl", &stbl),
        ]
        .concat();
        let mdia = [
            bx(b"mdhd", &words(&[0, 0, 0, 25_000, 40_000, 0x55c4_0000])),
            bx(b"hdlr", &hdlr),
            bx(b"minf", &minf),
        ]
        .concat();
        let edts = bx(b"elst", &words(&[0, 1, 1600, 0, 0x10000]));
        let trak = [bx(b"tkhd", &tkhd), bx(b"edts", &edts), bx(b"mdia", &mdia)].concat();
        bx(b"moov", &[bx(b"mvhd", &mvhd), bx(b"trak", &trak)].concat())
    }

    fn file(&self, moov: &[u8]) -> Vec<u8> {
        let mut f = bx(b"ftyp", b"isom\0\0\0\0");
        f.extend(bx(b"mdat", &self.data));
        f.extend(moov);
        f
    }
}

/// What a diagnosis does with an index before it asks a decoder.
fn answer(file: &[u8]) {
    let boxes = atom::scan_top_level(file).unwrap();
    let m = boxes.iter().find(|b| b.kind.0 == *b"moov").unwrap();
    let moov = &file[m.offset as usize..(m.offset + m.size) as usize];
    let m = mend::mend(moov, file, &mend::media_of(&boxes, file.len() as u64));
    let bytes = m.as_ref().map_or(moov, |m| &m.bytes);
    for a in atom::parse_atoms(bytes).unwrap_or_default() {
        let _ = remux::read_tracks(&a, file.len() as u64);
    }
}

/// Every box of the index, cut to every length it can have; an empty box fills the room.
#[test]
fn a_box_cut_short_is_no_panic() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let m = plain();
    let moov = m.moov();
    let mut boxes = Vec::new();
    let mut open = vec![(8usize, moov.len())];
    while let Some((mut a, end)) = open.pop() {
        while a + 8 <= end {
            let n = u32::from_be_bytes(moov[a..a + 4].try_into().unwrap()) as usize;
            if n < 8 || a + n > end {
                break;
            }
            boxes.push((a, n));
            let kind = &moov[a + 4..a + 8];
            if [&b"trak"[..], b"mdia", b"minf", b"stbl", b"edts", b"dinf"].contains(&kind) {
                open.push((a + 8, a + n));
            } else if kind == b"stsd" {
                open.push((a + 16, a + n));
            }
            a += n;
        }
    }
    assert!(boxes.len() > 15);
    let mut tried = 0;
    for &(at, n) in &boxes {
        for keep in 8..n.min(140) {
            let mut b = moov.clone();
            if n - keep < 8 {
                continue;
            }
            b[at..at + 4].copy_from_slice(&(keep as u32).to_be_bytes());
            b[at + keep..at + keep + 4].copy_from_slice(&((n - keep) as u32).to_be_bytes());
            b[at + keep + 4..at + keep + 8].copy_from_slice(b"free");
            let file = m.file(&b);
            let boxes = atom::scan_top_level(&file).unwrap();
            mend::mend(&b, &file, &mend::media_of(&boxes, file.len() as u64));
            tried += 1;
        }
        // And without the rest of the index: the cut box is the last one.
        for keep in 8..n.min(40) {
            let mut b = moov[..at + keep].to_vec();
            b[at..at + 4].copy_from_slice(&(keep as u32).to_be_bytes());
            // The boxes around it end there too.
            for &(p, l) in &boxes {
                if p < at && p + l >= at + n {
                    b[p..p + 4].copy_from_slice(&((at + keep - p) as u32).to_be_bytes());
                }
            }
            let len = b.len() as u32;
            b[..4].copy_from_slice(&len.to_be_bytes());
            let file = m.file(&b);
            let boxes = atom::scan_top_level(&file).unwrap();
            mend::mend(&b, &file, &mend::media_of(&boxes, file.len() as u64));
            tried += 1;
        }
    }
    println!("{tried} files");
}

/// Numbers as large as they can be, in every table.
#[test]
fn tables_that_promise_too_much_cost_little() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let all = u32::MAX;
    let table = |rows: &[u32], n: u32| [words(&[0, n]), words(rows)].concat();
    type Change = Box<dyn Fn(&mut Movie)>;
    let cases: Vec<(&str, Change)> = vec![
        (
            "one size for 4294967295 samples",
            Box::new(move |m| {
                m.stsz = words(&[0, 1, all]);
                m.stts = table(&[all, 1], 1);
                m.stsc = table(&[1, all, 1], 1);
                m.stss = table(&[1, 11, 21, 33], 4);
            }),
        ),
        (
            "and display offsets",
            Box::new(move |m| {
                m.stsz = words(&[0, all, all]);
                m.stts = table(&[all, all, all, all], 2);
                m.ctts = table(&[all, all, all, 0x8000_0000], 2);
                m.stsc = table(&[1, all, 1, 2, all, 1], 2);
            }),
        ),
        (
            "offsets at the end of all numbers",
            Box::new(move |m| {
                m.stsz = [words(&[0, 0, 40]), words(&[all; 40])].concat();
                m.stco = table(&(0..20).map(|i| all - i).collect::<Vec<_>>(), 20);
            }),
        ),
        (
            "a million pictures out of order",
            Box::new(move |m| {
                let n = 1 << 20;
                m.stsz = [words(&[0, 0, n]), words(&vec![1; n as usize])].concat();
                m.stts = table(&[n - 7, 1000, 9, 1001], 2);
                let mut x = 1u32;
                let rows: Vec<u32> = (0..n)
                    .flat_map(|_| {
                        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                        [1, (x >> 16) % 40_000]
                    })
                    .collect();
                m.ctts = table(&rows, n);
                m.stss = table(&vec![all; n as usize], n);
                m.stsc = table(&[1, 1, 1], 1);
                m.stco = table(&(0..n).map(|i| 24 + i / 3 * 3).collect::<Vec<_>>(), n);
                m.data = vec![1; 1 << 20];
            }),
        ),
        (
            "a hundred thousand rows of pieces",
            Box::new(move |m| {
                let n = 100_000;
                m.stsz = [words(&[0, 0, n]), words(&vec![7; n as usize])].concat();
                m.stts = table(&[n, 1000], 1);
                m.stsc = table(
                    &(0..4000)
                        .flat_map(|i| [i * 20 + 1, 2, 1])
                        .collect::<Vec<_>>(),
                    4000,
                );
                m.stco = table(&(0..n).map(|i| 24 + i * 7).collect::<Vec<_>>(), n);
                m.data = vec![1; 700_000];
            }),
        ),
        (
            "one piece of two hundred thousand samples",
            Box::new(move |m| {
                let n = 200_000;
                m.stsz = [words(&[0, 0, n]), words(&vec![5; n as usize])].concat();
                m.stts = table(&[n, 1000], 1);
                m.stsc = table(&[1, n, 1], 1);
                m.stco = table(&[24, 24 + n * 5 + 8], 2);
                m.data = vec![1; 1 << 20];
            }),
        ),
        (
            "a piece in which every size can be the wrong one",
            Box::new(move |m| {
                let n = 1900;
                let parts = [0, 0, 0, 1, 9].repeat(64);
                m.stsz = [words(&[0, 0, 2 * n]), words(&vec![320; 2 * n as usize])].concat();
                m.stts = table(&[2 * n, 1000], 1);
                m.ctts = table(&[2 * n, 0], 1);
                m.stsc = table(&[1, n, 1], 1);
                m.stco = table(&[24, 24 + n * 320 + 128], 2);
                let all = (2 * n * 320 + 128) as usize;
                m.data = parts.iter().copied().cycle().take(all).collect();
            }),
        ),
    ];
    for (what, change) in cases {
        let mut m = plain();
        change(&mut m);
        let file = m.file(&m.moov());
        // Candidates are weighed together. One by one this took 12 s.
        let limit = if what.starts_with("a piece in which") {
            3
        } else {
            30
        };
        measured(what, 400, Duration::from_secs(limit), || answer(&file));
    }
    // Boxes in boxes side by side, more than a stack holds.
    let m = plain();
    let mut moov = m.moov();
    for _ in 0..300_000 {
        moov.extend(bx(b"free", &[]));
    }
    let n = moov.len() as u32;
    moov[..4].copy_from_slice(&n.to_be_bytes());
    let file = m.file(&moov);
    measured("300000 boxes", 400, Duration::from_secs(60), || {
        answer(&file)
    });
}

/// Writes an H.265 or H.264 parameter set bit by bit.
#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn u(&mut self, v: u64, n: u32) -> &mut Self {
        self.0.extend((0..n).rev().map(|i| v >> i & 1 == 1));
        self
    }
    fn ue(&mut self, v: u32) -> &mut Self {
        let n = 32 - (v + 1).leading_zeros();
        self.u(0, n - 1).u(v as u64 + 1, n)
    }
    fn nal(&self, head: &[u8]) -> Vec<u8> {
        let mut bits = self.0.clone();
        bits.push(true);
        bits.resize(bits.len().div_ceil(8) * 8, false);
        let mut out = head.to_vec();
        let mut zeros = 0;
        for c in bits.chunks(8) {
            let b = c.iter().fold(0u8, |a, &x| a << 1 | x as u8);
            if zeros >= 2 && b < 4 {
                out.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            out.push(b);
        }
        out
    }
}

fn hevc_entry(size: u32, more: bool) -> Vec<u8> {
    let mut s = Bits::default();
    s.u(0, 4).u(0, 3).u(1, 1); // one layer
    s.u(1, 8).u(0x6000_0000, 32).u(0, 48).u(186, 8);
    s.ue(0).ue(1).ue(size).ue(size).u(0, 1).ue(0).ue(0).ue(4);
    s.u(0, 1).ue(4).ue(0).ue(0);
    s.ue(0).ue(1).ue(0).ue(0).ue(0).ue(0); // blocks of 8 in blocks of 16
    s.u(0, 4).ue(0).u(0, 4).u(more as u64, 1);
    if more {
        // The range extension, with rice parameters that are never reset.
        s.u(0b1000_0000, 8).u(0b0_0000_0010, 9);
    }
    let mut p = Bits::default();
    p.ue(0)
        .ue(0)
        .u(0, 1)
        .u(0, 1)
        .u(0, 3)
        .u(0, 1)
        .u(0, 1)
        .ue(0)
        .ue(0)
        .ue(0);
    p.u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .ue(0)
        .ue(0)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1);
    p.u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .ue(0)
        .u(0, 1)
        .u(0, 1);
    let mut c = vec![0u8; 23];
    c[0] = 1;
    c[21] = 3;
    c[22] = 2;
    for (kind, nal) in [(33u8, s.nal(&[66, 1])), (34, p.nal(&[68, 1]))] {
        c.push(kind);
        c.extend([0, 1]);
        c.extend((nal.len() as u16).to_be_bytes());
        c.extend(nal);
    }
    bx(b"hvc1", &[vec![0; 78], bx(b"hvcC", &c)].concat())
}

fn avc_entry(size: u32) -> Vec<u8> {
    let mut s = Bits::default();
    s.u(77, 8)
        .u(0, 8)
        .u(51, 8)
        .ue(0)
        .ue(0)
        .ue(0)
        .ue(0)
        .ue(1)
        .u(0, 1);
    s.ue(size - 1).ue(size - 1).u(1, 1).u(1, 1).u(0, 1).u(0, 1);
    let mut p = Bits::default();
    p.ue(0)
        .ue(0)
        .u(1, 1)
        .u(0, 1)
        .ue(0)
        .ue(0)
        .ue(0)
        .u(0, 1)
        .u(0, 2);
    p.ue(0).ue(0).ue(0).u(0, 1).u(0, 1).u(0, 1);
    let (s, p) = (s.nal(&[0x67]), p.nal(&[0x68]));
    let mut c = vec![1, 77, 0, 51, 0xff, 0xe1];
    c.extend((s.len() as u16).to_be_bytes());
    c.extend(s);
    c.push(1);
    c.extend((p.len() as u16).to_be_bytes());
    c.extend(p);
    bx(b"avc1", &[vec![0; 78], bx(b"avcC", &c)].concat())
}

/// A tiny file whose settings promise a picture no camera takes, read by several threads.
#[test]
fn a_giant_picture_costs_little_memory() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    for (what, entry, head) in [
        ("hevc 32768", hevc_entry(32768, false), [38u8, 1, 0xac]),
        ("hevc 8192", hevc_entry(8192, false), [38, 1, 0xac]),
        ("avc 16384", avc_entry(1024), [0x65, 0xb8, 0x40]),
        ("avc 8192", avc_entry(512), [0x65, 0xb8, 0x40]),
    ] {
        let mut m = plain();
        m.entry = entry;
        for s in m.data.chunks_mut(100) {
            s[..4].copy_from_slice(&96u32.to_be_bytes());
            s[4..7].copy_from_slice(&head);
        }
        let moov = m.moov();
        let file = m.file(&moov);
        let atom = atom::parse_atoms(&moov).unwrap().remove(0);
        let tracks: Vec<_> = (remux::read_tracks(&atom, file.len() as u64).into_iter())
            .collect::<Result<_, _>>()
            .unwrap();
        measured(what, 400, Duration::from_secs(30), || {
            let r = strict::read(&file, &atom, &tracks, &Default::default(), &mut |_, _| {});
            println!("{r:?}");
            assert_eq!(r.len(), 1, "{what}: the settings are read");
        });
        // Each sample asks for that picture again. Clearing it for a million of them would take an hour.
        let all = ALL.load(Ordering::Relaxed) >> 20;
        println!("{what}: {all} MiB in all");
        assert!(all < 200, "{what}: {all} MiB in all");
    }
}

/// Random slices behind settings with every tool that keeps a count.
#[test]
fn random_coefficients_are_no_panic() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let n = 256u32;
    let table = |rows: &[u32], n: u32| [words(&[0, n]), words(rows)].concat();
    let mut x = 7u64;
    let mut known = 0;
    for _ in 0..80 {
        let mut m = plain();
        m.entry = hevc_entry(64, true);
        m.stsz = [words(&[0, 0, n]), words(&vec![400; n as usize])].concat();
        m.stts = table(&[n, 1], 1);
        m.ctts = table(&[n, 0], 1);
        m.stsc = table(&[1, n, 1], 1);
        m.stco = table(&[24], 1);
        m.data = (0..n * 400)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        for s in m.data.chunks_mut(400) {
            s[..4].copy_from_slice(&396u32.to_be_bytes());
            s[4..7].copy_from_slice(&[38, 1, 0xac]);
        }
        let moov = m.moov();
        let file = m.file(&moov);
        let atom = atom::parse_atoms(&moov).unwrap().remove(0);
        let tracks: Vec<_> = (remux::read_tracks(&atom, file.len() as u64).into_iter())
            .collect::<Result<_, _>>()
            .unwrap();
        known += strict::read(&file, &atom, &tracks, &Default::default(), &mut |_, _| {})[0].known;
    }
    println!("{known} judged");
    assert!(known > 10_000);
}
