//! The search for a recording behind a lost start runs on every file nothing else recognizes. Small
//! files made to trouble it must not stop the program, keep it busy for long, or pass for a recording.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use footagefix_core::container;
use footagefix_core::diagnose::{self, Diagnosis, VerdictKind};
use footagefix_core::read_at::ReadAt;

/// Megabytes of a pattern that is tried at every place.
const SCALE: usize = 32;

/// Far more than any of these files takes (well under a second each), also on a busy computer and in
/// a debug build. Before there were limits, each of the slow ones took minutes to hours.
const LIMIT: Duration = Duration::from_secs(30);

/// Diagnoses `bytes` on a thread of its own, so that a search without an end fails the test.
fn diagnosed(name: &str, bytes: Vec<u8>) -> Diagnosis {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{name}.bin"));
    std::fs::write(&path, bytes).unwrap();
    within(name, path)
}

fn within(name: &str, path: PathBuf) -> Diagnosis {
    let (send, done) = mpsc::channel();
    std::thread::spawn(move || drop(send.send(diagnose::diagnose(&path))));
    match done.recv_timeout(LIMIT) {
        Ok(d) => d.unwrap(),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("{name}: no end after {LIMIT:?}"),
        Err(_) => panic!("{name}: the program stopped"),
    }
}

fn is_no_recording(name: &str, d: &Diagnosis) {
    assert!(
        matches!(
            d.verdict.kind,
            VerdictKind::NotAVideo | VerdictKind::Unsupported
        ),
        "{name}: {:?} {:#?}",
        d.container,
        d.verdict
    );
}

fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// A cluster of unknown length that starts at time 0.
const CLUSTER: [u8; 8] = [0x1f, 0x43, 0xb6, 0x75, 0xff, 0xe7, 0x81, 0];

fn mkv(blocks: impl Iterator<Item = Vec<u8>>) -> Vec<u8> {
    let mut b = vec![0x55; 40];
    b.extend(CLUSTER);
    blocks.for_each(|x| b.extend(x));
    b
}

#[test]
fn blocks_shorter_than_their_header() {
    // A group whose block is one byte long, and a simple block that ends inside its header.
    let group = vec![0xa0, 0x88, 0xa1, 0x81, 0x81, 0, 0, 0, 0, 0];
    let d = diagnosed("group", mkv((0..12).map(|_| group.clone())));
    is_no_recording("group", &d);
    let simple = vec![0xa3, 0x84, 0x40, 0x01, 0, 0];
    let d = diagnosed(
        "simple",
        mkv((0..12).map(|_| simple.clone()).chain([vec![0]])),
    );
    is_no_recording("simple", &d);
}

#[test]
fn frame_sizes_that_add_up_to_more_than_a_number_holds() {
    // 200 frames in one block; each is far larger than the one before.
    let mut data = vec![0x81, 0, 0, 0x86, 199];
    for _ in 0..199 {
        data.extend([1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe]);
    }
    let n = data.len() as u32 | 0x1000_0000;
    let block: Vec<u8> = [&[0xa3][..], &n.to_be_bytes(), &data].concat();
    let d = diagnosed("laces", mkv((0..12).map(|_| block.clone())));
    is_no_recording("laces", &d);
}

#[test]
fn rows_that_prove_nothing_end() {
    // Lists that hold nothing but the next list.
    let d = diagnosed("lists", b"LIST\0\0\0\0movi".repeat(200_000));
    is_no_recording("lists", &d);
    // Many short rows of chunks.
    let row = [&b"00dc\x04\0\0\0abcd".repeat(4)[..], b"????????????"].concat();
    let d = diagnosed("rows", row.repeat(60_000));
    is_no_recording("rows", &d);
    // Info elements of 4 MB inside each other.
    let info = [0x15, 0x49, 0xa9, 0x66, 0x10, 0x40, 0, 0];
    let d = diagnosed("infos", info.repeat(1 << 20));
    is_no_recording("infos", &d);
    // Groups of blocks inside each other.
    let d = diagnosed("groups", [0xa0, 0x10, 0x20, 0, 0].repeat(1 << 20));
    is_no_recording("groups", &d);
    // Blocks that end behind the end of the file, after a proper start.
    let simple = |n: u32| {
        let mut b = vec![0xa3];
        b.extend((n | 0x1000_0000).to_be_bytes());
        b.extend([0x81, 0, 0, 0x80]);
        b
    };
    let good: Vec<u8> = [simple(14), vec![0x77; 10]].concat();
    let mut b = mkv((0..12).map(|_| good.clone()));
    for _ in 0..8000 {
        b.extend(simple(0x0f00_0000));
        b.extend([0x77; 1000]);
    }
    diagnosed("past the end", b);
}

#[test]
fn boxes_that_prove_nothing_end() {
    let mut b = b"????????????????".to_vec();
    for _ in 0..2000 {
        b.extend(24u32.to_be_bytes());
        b.extend(b"moof");
        b.extend(16u32.to_be_bytes());
        b.extend(b"mfhd\0\0\0\0\0\0\0\x01");
    }
    for _ in 0..400_000 {
        b.extend(8u32.to_be_bytes());
        b.extend(b"free");
    }
    let d = diagnosed("fragments", b);
    is_no_recording("fragments", &d);

    // 2000 indexes, each of which reaches to the end of the file.
    const N: usize = 16 << 20;
    let mut b = noise(N, 5);
    for i in 0..2000 {
        let at = 4096 + i * (N / 2001);
        b[at..at + 4].copy_from_slice(&((N - at) as u32).to_be_bytes());
        b[at + 4..at + 8].copy_from_slice(b"moov");
        b[at + 8..at + 12].copy_from_slice(&108u32.to_be_bytes());
        b[at + 12..at + 16].copy_from_slice(b"mvhd");
    }
    let d = diagnosed("indexes", b);
    is_no_recording("indexes", &d);
}

/// The header of a ProRes picture of its own size.
fn prores(size: u32, width: u16, height: u16) -> Vec<u8> {
    let mut f = vec![0x5a; 200];
    f[..4].copy_from_slice(&size.to_be_bytes());
    f[4..8].copy_from_slice(b"icpf");
    f[8..10].copy_from_slice(&148u16.to_be_bytes());
    f[10..12].copy_from_slice(&0u16.to_be_bytes());
    f[12..16].copy_from_slice(b"apl0");
    f[16..18].copy_from_slice(&width.to_be_bytes());
    f[18..20].copy_from_slice(&height.to_be_bytes());
    (f[20], f[21], f[25], f[27]) = (0x80, 0, 0, 3);
    f[156] = 8 << 3;
    f[157..161].copy_from_slice(&(size - 156).to_be_bytes());
    f
}

#[test]
fn pictures_without_a_second_one_end() {
    let mut b = Vec::new();
    for i in 0..40_000u32 {
        b.extend(prores(
            200,
            16 + 2 * (i % 200) as u16,
            16 + 2 * (i / 200) as u16,
        ));
        b.extend([0x33; 9]);
    }
    let d = diagnosed("pictures", b);
    is_no_recording("pictures", &d);
}

/// A file that only says how long it is, and counts what is read of it.
struct Zeros(u64, AtomicU64);

impl ReadAt for Zeros {
    fn size(&self) -> u64 {
        self.0
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let n = (self.0.saturating_sub(offset)).min(buf.len() as u64) as usize;
        buf[..n].fill(0);
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// An empty start and then one piece again and again. Counts what is read of it.
struct Repeated {
    start: u64,
    piece: Vec<u8>,
    size: u64,
    read: AtomicU64,
}

impl ReadAt for Repeated {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let n = (self.size.saturating_sub(offset)).min(buf.len() as u64) as usize;
        let mut done = 0;
        while done < n {
            let at = offset + done as u64;
            let left = &mut buf[done..n];
            done += match at.checked_sub(self.start) {
                None => {
                    let k = left.len().min((self.start - at) as usize);
                    left[..k].fill(0);
                    k
                }
                Some(at) => {
                    let from = &self.piece[(at % self.piece.len() as u64) as usize..];
                    let k = left.len().min(from.len());
                    left[..k].copy_from_slice(&from[..k]);
                    k
                }
            };
        }
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Pictures that follow each other to the end of the file, as in an export without sound, are found from
/// the first few. The searches read a part of the file that does not grow with it.
#[test]
fn a_long_row_of_pictures_is_not_read_whole() {
    let mut piece = prores(200_000, 1920, 1080);
    piece.resize(200_000, 0x5a);
    let src = Repeated {
        start: 64 << 10,
        size: (64 << 10) + 20_000 * piece.len() as u64,
        piece,
        read: AtomicU64::new(0),
    };
    let options = diagnose::DiagnoseOptions {
        structure_only: true,
        decode_check: false,
        data_check: false,
    };
    let d = diagnose::diagnose_source(std::path::Path::new("a.mov"), &src, &options).unwrap();
    assert_eq!(d.container, diagnose::Container::Headerless);
    let (read, size) = (src.read.into_inner() >> 20, src.size >> 20);
    println!("{read} of {size} MB");
    assert!(read < 800, "{read} of {size} MB");
}

/// Each of millions of places looks like a block whose next one is some kilobytes further on, and is not.
#[test]
fn blocks_that_lead_nowhere_end() {
    let good: Vec<u8> = [&[0xa3, 0x8e, 0x81, 0, 0, 0x80][..], &[0x77; 10]].concat();
    let mut b = mkv((0..12).map(|_| good.clone()));
    b.extend([0xa3, 0x20, 0x40, 0, 0x81, 0, 0, 0x80].repeat(SCALE << 17));
    diagnosed("blocks", b);
    // Chunks of an AVI.
    let mut b = [&b"00dc\x04\0\0\0"[..], &[0, 0, 1, 9]].concat().repeat(14);
    b.extend(b"00dc\x02\x40\0\0".repeat(SCALE << 17));
    diagnosed("chunks", b);
}

/// The search looks at a part of a large file of zeros only.
#[test]
fn an_empty_file_is_not_read_whole() {
    let src = Zeros(1 << 40, AtomicU64::new(0));
    assert_eq!(container::find_inside(&src), None);
    let read = src.1.into_inner() >> 20;
    println!("{read} MB");
    assert!(read < 1000, "{read} MB were read");
}

#[test]
fn elements_without_a_picture_are_no_recording() {
    let b = [&CLUSTER[..], &[0xec, 0x80].repeat(12)].concat();
    is_no_recording("void", &diagnosed("void", b));
    is_no_recording("dc", &diagnosed("dc", b"00dc\0\0\0\0".repeat(12)));
    // With something in them, but nothing that is a picture.
    let b = (0..40).flat_map(|i| [&b"00dc\x10\0\0\0"[..], &noise(16, i + 1)].concat());
    is_no_recording("dc noise", &diagnosed("dc noise", b.collect()));
    let blocks = (0..40).map(|i| [&[0xa3, 0x94, 0x81, 0, 0, 0x80][..], &noise(16, i + 1)].concat());
    is_no_recording("blocks", &diagnosed("blocks", mkv(blocks)));
}
