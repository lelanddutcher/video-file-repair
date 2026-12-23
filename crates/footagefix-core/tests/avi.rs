//! AVI recordings, unfinished or damaged, repaired and compared with the healthy original
//! picture by picture (`common/streams.rs`). The recordings are made with ffmpeg at test time;
//! without ffmpeg, or without an encoder, a test is skipped.

#[path = "common/streams.rs"]
mod streams;

use std::path::Path;
use std::process::Command;

use footagefix_core::diagnose::{self, Container, VerdictKind};
use footagefix_core::pipeline::StrategyId;
use streams::{Expect, Rng, check, fix, make, overwrite};

/// The same streams as a program writes them that never closed its file: the lengths in the
/// header are empty.
fn streamed(original: &Path) -> Vec<u8> {
    let o = Command::new(
        std::env::var_os("FOOTAGEFIX_FIXTURE_FFMPEG").unwrap_or_else(|| "ffmpeg".into()),
    )
    .args(["-nostdin", "-v", "error", "-i"])
    .arg(original)
    .args(["-map", "0", "-c", "copy", "-f", "avi", "-"])
    .output()
    .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

fn find(d: &[u8], what: &[u8]) -> Option<usize> {
    memchr::memmem::rfind(d, what)
}

/// Every damage type: its name, the damaged file, and what must come back.
fn damages(original: &Path, least: f64) -> Vec<(&'static str, Vec<u8>, Expect)> {
    let whole = std::fs::read(original).unwrap();
    let n = whole.len();
    let some = Expect {
        pictures: least,
        ..Expect::default()
    };
    let half = Expect {
        pictures: 0.5,
        ..Expect::default()
    };
    let all = Expect {
        pictures: 0.99,
        sound: 0.97,
        ..Expect::default()
    };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut v = Vec::new();
    // The camera lost power: nothing was closed, and the last chunk is cut.
    let mut open = streamed(original);
    open.truncate(open.len() * 9 / 10);
    v.push((
        "unfinished",
        open,
        Expect {
            pictures: 0.8,
            sound: 0.95,
            ..some
        },
    ));
    v.push(("cut", whole[..n * 6 / 10 + 77].to_vec(), half));
    let mut no_index = whole.clone();
    let index = find(&whole, b"idx1").unwrap();
    no_index[index..].fill(0);
    v.push(("no_index", no_index, all));
    v.push(("zeroed", overwrite(&whole, 0.45, 64 << 10, None), some));
    v.push((
        "noise",
        overwrite(&whole, 0.45, 60_000, Some(&mut rng)),
        some,
    ));
    // Bytes gone: everything after them has moved, the index too.
    let mut lost = whole.clone();
    lost.drain(n * 3 / 4..n * 3 / 4 + 3000);
    lost.drain(n / 3..n / 3 + 3000);
    v.push((
        "lost_bytes",
        lost,
        Expect {
            pictures: 0.4,
            ..some
        },
    ));
    // Damage and no index: the time that is lost is a guess.
    let mut both = overwrite(&whole, 0.45, 60_000, Some(&mut rng));
    both.truncate(index);
    v.push((
        "noise_no_index",
        both,
        Expect {
            in_place: false,
            ..some
        },
    ));
    // The first bytes, up to the first stream's header.
    let header = memchr::memmem::find(&whole, b"strh").unwrap();
    let mut start = whole.clone();
    start[..header].fill(0);
    v.push(("zeroed_start", start, all));
    v
}

fn run(name: &str, size: &str, rate: &str, args: &[&str], extension: &str, least: f64) {
    let dir = tempfile::tempdir().unwrap();
    let Some(original) = make(dir.path(), name, size, rate, args) else {
        return;
    };
    // A healthy file is left alone.
    let d = diagnose::diagnose(&original).unwrap();
    assert_eq!(d.container, Container::Avi);
    let facts = d.contents.as_ref().unwrap();
    assert!(facts.repairable, "{facts:#?}");
    assert!(facts.problems.is_empty(), "{:#?}", facts.problems);
    assert_ne!(d.verdict.kind, VerdictKind::DamagedData);

    for (damage, bytes, expect) in damages(&original, least) {
        let what = format!("{name}: {damage}");
        let expect = Expect {
            extra: name.starts_with("divx") as usize,
            ..expect
        };
        let r = fix(dir.path(), &format!("{damage}.{name}"), &bytes);
        let share = check(&what, &original, &r, expect);
        println!("{what}: {:.1} % of the pictures", share * 100.0);
        assert_eq!(r.winner, Some(StrategyId::Rewrap));
        assert_eq!(
            r.output.as_ref().unwrap().extension().unwrap(),
            extension,
            "{what}"
        );
        // Whatever is missing is in the report.
        if share < 0.99 && !matches!(damage, "cut" | "unfinished") {
            assert!(!r.lost.is_empty(), "{what}: nothing reported lost");
        }
    }
}

#[test]
fn xvid_with_mp3() {
    let a = [
        "-c:v",
        "libxvid",
        "-g",
        "25",
        "-bf",
        "2",
        "-b:v",
        "3M",
        "-c:a",
        "libmp3lame",
    ];
    run("divx-mp3.avi", "640x360", "25", &a, "MP4", 0.75);
}

/// DivX files put a B picture into the chunk of the picture before it.
#[test]
fn packed_mpeg4_with_ac3() {
    let a = [
        "-c:v", "libxvid", "-g", "25", "-bf", "1", "-b:v", "3M", "-vtag", "DX50", "-c:a", "ac3",
    ];
    run("divx.avi", "640x360", "30000/1001", &a, "MP4", 0.75);
}

#[test]
fn motion_jpeg_with_pcm() {
    let a = [
        "-c:v",
        "mjpeg",
        "-q:v",
        "5",
        "-pix_fmt",
        "yuvj422p",
        "-c:a",
        "pcm_s16le",
    ];
    run("camera.avi", "640x480", "30", &a, "MOV", 0.85);
}

#[test]
fn h264_with_pcm() {
    let a = [
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "3M",
        "-g",
        "25",
        "-bf",
        "2",
        "-c:a",
        "pcm_s16le",
    ];
    run("dashcam.avi", "640x360", "25", &a, "MOV", 0.75);
}

#[test]
fn dv_with_pcm() {
    let a = [
        "-c:v",
        "dvvideo",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "pcm_s16le",
    ];
    run("dv.avi", "720x576", "25", &a, "MOV", 0.95);
}
