//! Healthy files whose index says something twice and not in the same words: rounded lengths, edits
//! that play faster, pixels that are not square, room between the pieces. None of it is damage.
//!
//! The clips are made with ffmpeg at test time (skipped when it is missing).

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::diagnose;
use footagefix_core::ffmpeg::ffmpeg_path;
use footagefix_core::mp4::atom::scan_top_level;
use footagefix_core::mp4::mend;

fn make(dir: &Path, name: &str, options: &[&str]) -> Option<PathBuf> {
    let out = dir.join(name);
    let o = Command::new(ffmpeg_path()?)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=704x480:rate=25")
        .args(["-f", "lavfi", "-i", "sine=440:r=48000", "-t", "4"])
        .args(["-pix_fmt", "yuv420p", "-c:v", "libx264", "-g", "25"])
        .args(["-movie_timescale", "1000", "-c:a", "aac"])
        .args(options)
        .arg(&out)
        .output()
        .ok()?;
    if !o.status.success() {
        eprintln!("ffmpeg or an encoder is missing; skipped");
        return None;
    }
    Some(out)
}

fn find(b: &[u8], kind: &[u8; 4], nth: usize) -> usize {
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap();
    (moov..b.len() - 4)
        .filter(|&i| &b[i..i + 4] == kind)
        .nth(nth)
        .unwrap()
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

fn set(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
}

fn left_alone(dir: &Path, what: &str, b: &[u8]) {
    let boxes = scan_top_level(b).unwrap();
    let m = boxes.iter().find(|x| x.kind.0 == *b"moov").unwrap();
    let moov = &b[m.offset as usize..(m.offset + m.size) as usize];
    let fixes = mend::mend(moov, b, &mend::media_of(&boxes, b.len() as u64))
        .map_or(Vec::new(), |m| m.fixes);
    assert_eq!(fixes, [], "{what}");
    let file = dir.join("healthy.mp4");
    std::fs::write(&file, b).unwrap();
    let d = diagnose::diagnose(&file).unwrap();
    assert!(d.is_healthy(), "{what}: {:?}", d.verdict);
}

#[test]
fn rounded_lengths_are_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    for codec in ["ac3", "eac3", "aac", "libopus"] {
        let Some(f) = make(dir.path(), "a.mp4", &["-c:a", codec]) else {
            continue;
        };
        let mut b = std::fs::read(f).unwrap();
        left_alone(dir.path(), codec, &b);
        // Writers round up in one place and down in the other.
        for track in 0..2 {
            let (shown, edit) = (find(&b, b"tkhd", track) + 24, find(&b, b"elst", track) + 12);
            let v = be32(&b, shown) & !1;
            set(&mut b, shown, v + 1);
            set(&mut b, edit, v);
            left_alone(dir.path(), codec, &b);
            set(&mut b, shown, v);
            set(&mut b, edit, v + 1);
            left_alone(dir.path(), codec, &b);
        }
    }
}

#[test]
fn a_part_that_plays_faster_or_slower_is_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = make(dir.path(), "a.mp4", &[]) else {
        return;
    };
    let b = std::fs::read(f).unwrap();
    for (name, rate, speed) in [
        ("1.25", 0x1_4000u32, 1.25),
        ("1.5", 0x1_8000, 1.5),
        ("3", 0x3_0000, 3.0),
        ("5", 0x5_0000, 5.0),
        ("a still", 0, 1.0),
    ] {
        for lengths_follow in [true, false] {
            let mut b = b.clone();
            let (tk, el) = (find(&b, b"tkhd", 0), find(&b, b"elst", 0));
            set(&mut b, el + 20, rate);
            if lengths_follow {
                let v = (be32(&b, tk + 24) as f64 / speed).round() as u32;
                set(&mut b, tk + 24, v);
                set(&mut b, el + 12, v);
            }
            left_alone(dir.path(), name, &b);
        }
    }
    // An edit without a length: to the end.
    let mut c = b.clone();
    let (tk, el) = (find(&c, b"tkhd", 0), find(&c, b"elst", 0));
    set(&mut c, tk + 24, 4096);
    set(&mut c, el + 12, 0);
    left_alone(dir.path(), "no length", &c);
}

#[test]
fn pixels_that_are_not_square_are_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    for sar in ["45/44", "1/1"] {
        let Some(f) = make(dir.path(), "a.mp4", &["-vf", &format!("setsar={sar}")]) else {
            continue;
        };
        let mut b = std::fs::read(f).unwrap();
        // 704 and 720 differ by one bit. Old QuickTime writers state no shape of the pixels.
        let at = find(&b, b"tkhd", 0) + 4 + 76;
        assert!([704, 720].contains(&(be32(&b, at) >> 16)), "{sar}");
        set(&mut b, at, 720 << 16);
        left_alone(dir.path(), sar, &b);
        let shape = find(&b, b"pasp", 0);
        b[shape..shape + 4].copy_from_slice(b"free");
        left_alone(dir.path(), "no pasp", &b);
    }
}

#[test]
fn a_picture_that_is_moved_or_scaled_is_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = make(dir.path(), "a.mp4", &[]) else {
        return;
    };
    let b = std::fs::read(f).unwrap();
    let matrix = find(&b, b"tkhd", 0) + 4 + 40;
    for (what, i, v) in [
        ("across", 6, 1024 << 16),
        ("down", 7, 128 << 16),
        ("wider", 0, 0x1_8000),
        ("higher", 4, 0x3_0000),
    ] {
        let mut b = b.clone();
        set(&mut b, matrix + i * 4, v);
        left_alone(dir.path(), what, &b);
    }
}

/// A camera may put data of its own between two pieces.
#[test]
fn room_between_the_pieces_is_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec) in [
        ("h264.mp4", &["-c:v", "libx264"][..]),
        (
            "prores.mov",
            &["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"],
        ),
    ] {
        let Some(f) = make(dir.path(), name, codec) else {
            continue;
        };
        let b = std::fs::read(f).unwrap();
        let boxes = scan_top_level(&b).unwrap();
        let mdat = boxes.iter().find(|x| x.kind.0 == *b"mdat").unwrap();
        for (gap, piece) in [(16usize, 3), (64, 5), (512, 9), (4096, 12)] {
            let table = find(&b, b"stco", 0);
            let split = be32(&b, table + 12 + piece * 4);
            let mut c = b[..split as usize].to_vec();
            c.extend((0..gap).map(|i| (i * 31 + 7) as u8 | 1));
            c.extend(&b[split as usize..]);
            let size = (mdat.offset + mdat.header_len) as usize;
            let at = if mdat.header_len == 16 {
                size - 4
            } else {
                size - 8
            };
            let n = be32(&c, at) + gap as u32;
            set(&mut c, at, n);
            for nth in 0..2 {
                let t = find(&c, b"stco", nth);
                for k in 0..be32(&c, t + 8) as usize {
                    let v = be32(&c, t + 12 + k * 4);
                    if v >= split {
                        set(&mut c, t + 12 + k * 4, v + gap as u32);
                    }
                }
            }
            left_alone(dir.path(), &format!("{name}, {gap} bytes"), &c);
        }
    }
}
