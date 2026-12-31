//! Random damage never makes a container reader panic, hang or write outside its output. This
//! test does not look at how much comes back; the tests per format do. `FOOTAGEFIX_NOISE_ROUNDS`
//! sets how many damaged copies of each file are tried (default 20).

#[path = "common/streams.rs"]
mod streams;

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use footagefix_core::container::{self, ByRef, Job};
use footagefix_core::diagnose::{self, Container};
use streams::{Rng, make};

fn rounds() -> u32 {
    std::env::var("FOOTAGEFIX_NOISE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20)
}

/// One of several kinds of damage, each at several places.
fn damaged(whole: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut b = whole.to_vec();
    let mut below = |n: usize| (rng.next() % n.max(1) as u64) as usize;
    match below(6) {
        0 => {
            for _ in 0..1 + below(400) {
                let at = below(b.len());
                b[at] ^= 1 << below(8);
            }
        }
        // The first bytes hold most of the structure.
        1 => {
            for _ in 0..1 + below(40) {
                let at = below(4096);
                b[at] = below(256) as u8;
            }
        }
        2 => {
            for _ in 0..1 + below(10) {
                let (at, n) = (below(b.len()), below(3000));
                let to = (at + n).min(b.len());
                b.drain(at..to);
            }
        }
        3 => {
            for _ in 0..1 + below(10) {
                let (at, n) = (below(b.len()), below(3000));
                let from = below(b.len() - n);
                let piece = b[from..from + n].to_vec();
                b.splice(at..at, piece);
            }
        }
        4 => {
            for _ in 0..1 + below(10) {
                let (at, n) = (below(b.len()), below(5000));
                let fill = [0u8, 0xff][below(2)];
                let to = (at + n).min(b.len());
                b[at..to].fill(fill);
            }
        }
        _ => {
            let at = below(b.len());
            b.drain(..at);
        }
    }
    let end = b.len() - below(b.len() / 2);
    b.truncate(end);
    b
}

fn run(name: &str, c: Container, args: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let Some(original) = make(dir.path(), name, "160x120", "25", args) else {
        return;
    };
    let whole = std::fs::read(&original).unwrap();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut written = 0;
    for round in 0..rounds() {
        let bytes = damaged(&whole, &mut rng);
        let started = Instant::now();
        let src = ByRef(bytes.as_slice());
        container::find_inside(&src);
        container::writes_quicktime(&src, c);
        container::examine(&src, c);
        // The builder never writes over an existing file.
        let out = dir.path().join(format!("{round}.mov"));
        written += rebuild(&bytes, c, &out) as u32;
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{name}: round {round} took {:?}",
            started.elapsed()
        );
    }
    // Most damage leaves something to write.
    println!("{name}: {written} of {} gave a file", rounds());
    assert!(written > rounds() / 3, "{name}: {written}");
}

fn rebuild(bytes: &[u8], c: Container, out: &Path) -> bool {
    let r = container::rebuild(
        &bytes,
        c,
        out,
        &mut Job {
            clip: None,
            time: 0,
            check: false,
            progress: &mut |_, _, _| {},
            cancel: &AtomicBool::new(false),
        },
    );
    if let Err(e) = &r {
        println!("  {e}");
    } else {
        // The new file's index is whole and points inside it.
        let d = diagnose::diagnose_with(
            out,
            &diagnose::DiagnoseOptions {
                structure_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            matches!(d.container, Container::Mp4 | Container::Mov),
            "{:?}",
            d.verdict
        );
    }
    r.is_ok()
}

#[test]
fn transport_streams() {
    let x264 = ["-c:v", "libx264", "-g", "10", "-pix_fmt", "yuv420p"];
    let with = |more: &[&'static str]| [&x264[..], more].concat();
    run(
        "a.m2ts",
        Container::MpegTs,
        &with(&["-c:a", "ac3", "-mpegts_m2ts_mode", "1"]),
    );
    run("b.ts", Container::MpegTs, &with(&["-c:a", "aac"]));
    run(
        "c.m2ts",
        Container::MpegTs,
        &with(&["-c:a", "pcm_bluray", "-mpegts_m2ts_mode", "1"]),
    );
    run(
        "d.ts",
        Container::MpegTs,
        &["-c:v", "mpeg2video", "-c:a", "mp2"],
    );
    run(
        "e.ts",
        Container::MpegTs,
        &[
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error",
            "-c:a",
            "aac",
        ],
    );
}

#[test]
fn mxf() {
    let pcm = ["-c:a", "pcm_s24le"];
    let with = |more: &[&'static str]| [more, &pcm[..]].concat();
    run(
        "a.mxf",
        Container::Mxf,
        &with(&["-c:v", "mpeg2video", "-pix_fmt", "yuv422p", "-bf", "2"]),
    );
    run("b.mxf", Container::Mxf, &with(&["-c:v", "prores_ks"]));
    run(
        "c.mxf",
        Container::Mxf,
        &with(&["-c:v", "dnxhd", "-profile:v", "dnxhr_lb", "-s", "256x144"]),
    );
    run(
        "d.mxf",
        Container::Mxf,
        &[
            "-map",
            "0:v",
            "-c:v",
            "dnxhd",
            "-profile:v",
            "dnxhr_lb",
            "-s",
            "256x144",
            "-f",
            "mxf_opatom",
        ],
    );
}

#[test]
fn matroska() {
    let x264 = ["-c:v", "libx264", "-g", "10", "-pix_fmt", "yuv420p"];
    let with = |more: &[&'static str]| [&x264[..], more].concat();
    run("a.mkv", Container::Matroska, &with(&["-c:a", "aac"]));
    run("b.mkv", Container::Matroska, &with(&["-c:a", "flac"]));
    run(
        "c.mkv",
        Container::Matroska,
        &[
            "-c:v",
            "mpeg4",
            "-g",
            "10",
            "-bf",
            "2",
            "-c:a",
            "libmp3lame",
        ],
    );
    let realtime = ["-deadline", "realtime", "-cpu-used", "8", "-g", "10"];
    run(
        "d.webm",
        Container::WebM,
        &[&["-c:v", "libvpx-vp9"][..], &realtime, &["-c:a", "libopus"]].concat(),
    );
    run(
        "e.webm",
        Container::WebM,
        &[&["-c:v", "libvpx"][..], &realtime, &["-c:a", "libvorbis"]].concat(),
    );
    run(
        "f.mkv",
        Container::Matroska,
        &[
            "-c:v",
            "libsvtav1",
            "-preset",
            "10",
            "-g",
            "10",
            "-c:a",
            "ac3",
        ],
    );
}

#[test]
fn avi() {
    run(
        "a.avi",
        Container::Avi,
        &["-c:v", "mjpeg", "-c:a", "pcm_s16le"],
    );
    run(
        "b.avi",
        Container::Avi,
        &["-c:v", "libxvid", "-g", "10", "-bf", "2", "-c:a", "mp3"],
    );
    run(
        "c.avi",
        Container::Avi,
        &[
            "-c:v", "libx264", "-g", "10", "-pix_fmt", "yuv420p", "-c:a", "ac3",
        ],
    );
}
