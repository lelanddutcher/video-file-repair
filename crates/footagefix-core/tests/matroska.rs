//! MKV and WebM recordings, unfinished or damaged, repaired and compared with the healthy
//! original picture by picture (`common/streams.rs`). The recordings are made with ffmpeg at
//! test time; without ffmpeg, or without an encoder, a test is skipped.

#[path = "common/streams.rs"]
mod streams;

use std::path::Path;
use std::process::Command;

use footagefix_core::diagnose::{self, Container, VerdictKind};
use footagefix_core::pipeline::StrategyId;
use streams::{Expect, Rng, check, fix, make, overwrite};

const CLUSTER: [u8; 4] = [0x1f, 0x43, 0xb6, 0x75];
const CUES: [u8; 4] = [0x1c, 0x53, 0xbb, 0x6b];

fn find(d: &[u8], what: &[u8], from: usize) -> Option<usize> {
    memchr::memmem::find(&d[from..], what).map(|i| i + from)
}

/// The same streams as a program writes them that cannot go back to the start of its file:
/// no length, no seek table, clusters of unknown size.
fn streamed(original: &Path, kind: &str) -> Vec<u8> {
    let o = Command::new(
        std::env::var_os("FOOTAGEFIX_FIXTURE_FFMPEG").unwrap_or_else(|| "ffmpeg".into()),
    )
    .args(["-nostdin", "-v", "error", "-i"])
    .arg(original)
    .args(["-map", "0", "-c", "copy", "-f", kind, "-live", "1", "-"])
    .output()
    .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

/// The share of the pictures that lie whole in the first `cut` bytes of a file, less the two around the cut.
/// Encoders with several threads spread their bytes differently each time, so a fixed share fails now and then.
fn share_before(file: &Path, cut: usize) -> f64 {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["packet=size,pos", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let ends: Vec<usize> = (text.lines())
        .map(|l| l.split(',').filter_map(|n| n.parse::<usize>().ok()).sum())
        .collect();
    assert!(ends.len() > 20, "{text}");
    let whole = ends.iter().filter(|&&e| e <= cut).count();
    whole.saturating_sub(2) as f64 / ends.len() as f64
}

/// Every damage type: its name, the damaged file, and what must come back.
fn damages(original: &Path, least: f64) -> Vec<(&'static str, Vec<u8>, Expect)> {
    let whole = std::fs::read(original).unwrap();
    let webm = original.extension().unwrap() == "webm";
    let n = whole.len();
    let some = Expect {
        pictures: least,
        ..Expect::default()
    };
    let cut = n * 6 / 10 + 77;
    let before = share_before(original, cut);
    let half = Expect {
        pictures: before,
        ..Expect::default()
    };
    let all = Expect {
        pictures: 0.999,
        sound: 0.97,
        ..some
    };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut v = Vec::new();
    // The program crashed: nothing was closed, and the last block is cut.
    let mut live = streamed(original, if webm { "webm" } else { "matroska" });
    let most = live.len() * 9 / 10 + 5;
    let path = original.with_extension("live.mkv");
    std::fs::write(&path, &live).unwrap();
    let written = share_before(&path, most);
    std::fs::remove_file(&path).unwrap();
    live.truncate(most);
    v.push((
        "unfinished",
        live,
        Expect {
            pictures: written,
            sound: 0.95,
            ..some
        },
    ));
    v.push(("cut", whole[..cut].to_vec(), half));
    // The seek table is overwritten.
    let mut no_index = whole.clone();
    let cues = find(&whole, &CUES, n * 9 / 10)
        .or(find(&whole, &CUES, 200))
        .unwrap();
    no_index[cues..(cues + 40).min(n)].fill(0);
    v.push(("no_index", no_index, all));
    v.push(("zeroed", overwrite(&whole, 0.45, 64 << 10, None), some));
    v.push((
        "noise",
        overwrite(&whole, 0.45, 60_000, Some(&mut rng)),
        some,
    ));
    // Bytes gone: everything after them has moved.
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
    // The start of a cluster, and with it the time of its blocks.
    let second = find(&whole, &CLUSTER, n / 3).unwrap();
    let mut no_time = whole.clone();
    no_time[second..second + 18].fill(0xff);
    v.push(("cluster_start", no_time, some));
    // The file's first bytes, up to the tracks.
    let info = find(&whole, &[0x16, 0x54, 0xae, 0x6b], 0).unwrap();
    let mut start = whole.clone();
    start[..info].fill(0);
    v.push(("zeroed_start", start, all));
    // Two recordings in one file, the second one cut off.
    v.push((
        "joined_and_cut",
        [&whole[..], &whole[..cut]].concat(),
        Expect {
            pictures: 1.0 + before,
            in_place: false,
            ..all
        },
    ));
    v
}

fn run(name: &str, size: &str, rate: &str, args: &[&str], extension: &str, least: f64) {
    let dir = tempfile::tempdir().unwrap();
    let Some(original) = make(dir.path(), name, size, rate, args) else {
        return;
    };
    // A healthy file is left alone.
    let d = diagnose::diagnose(&original).unwrap();
    assert!(matches!(d.container, Container::Matroska | Container::WebM));
    let facts = d.contents.as_ref().unwrap();
    assert!(facts.repairable, "{facts:#?}");
    assert!(facts.problems.is_empty(), "{:#?}", facts.problems);
    assert_ne!(d.verdict.kind, VerdictKind::DamagedData);

    for (damage, bytes, expect) in damages(&original, least) {
        let what = format!("{name}: {damage}");
        let r = fix(dir.path(), &format!("{damage}.{name}"), &bytes);
        let expect = Expect {
            slack: 60,
            ..expect
        };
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

/// Damage inside one picture leaves every packet in order, and the start and the end decode.
#[test]
fn damage_inside_one_picture_is_not_called_healthy() {
    let dir = tempfile::tempdir().unwrap();
    let a = [
        "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-b:v", "6M", "-g", "30",
        "-c:a", "aac",
    ];
    let Some(original) = make(dir.path(), "inside.mkv", "640x360", "30", &a) else {
        return;
    };
    let mut bytes = std::fs::read(&original).unwrap();
    let (at, size) = largest_picture(&original, 2.0..4.0);
    // Never two zeros in a row: no start code by chance.
    bytes[at + size / 2..at + size / 2 + 400].fill(0x5a);
    let r = fix(dir.path(), "inside_damaged.mkv", &bytes);
    let d = r.diagnosis.as_ref().unwrap();
    assert_eq!(d.verdict.kind, VerdictKind::DamagedData, "{:?}", d.verdict);
    let e = Expect {
        slack: 60,
        ..Expect::default()
    };
    let share = check("inside", &original, &r, e);
    assert!(share < 1.0 && !r.lost.is_empty());
}

/// Where the largest picture in this part of the recording starts, and its size.
fn largest_picture(path: &Path, seconds: std::ops::Range<f64>) -> (usize, usize) {
    let o = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-of", "csv=p=0"])
        .args(["-show_entries", "packet=pts_time,size,pos"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let f: Vec<f64> = l.split(',').filter_map(|x| x.parse().ok()).collect();
            (f.len() == 3 && seconds.contains(&f[0])).then(|| (f[2] as usize, f[1] as usize))
        })
        .max_by_key(|p| p.1)
        .unwrap()
}

/// What OBS writes with its default settings.
#[test]
fn obs_h264_with_aac() {
    let a = [
        "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-b:v", "3M", "-g", "30",
        "-bf", "2", "-c:a", "aac",
    ];
    run("obs.mkv", "640x360", "60", &a, "MP4", 0.75);
}

#[test]
fn obs_hevc_with_opus() {
    let a = [
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-b:v",
        "3M",
        "-x265-params",
        "log-level=error:keyint=25",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "libopus",
    ];
    run("hevc.mkv", "640x360", "50", &a, "MP4", 0.75);
}

#[test]
fn obs_av1_with_aac() {
    let a = [
        "-c:v",
        "libsvtav1",
        "-preset",
        "10",
        "-g",
        "25",
        "-b:v",
        "3M",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
    ];
    run("av1.mkv", "640x360", "30", &a, "MP4", 0.7);
}

#[test]
fn webm_vp9_with_opus() {
    let a = [
        "-c:v",
        "libvpx-vp9",
        "-deadline",
        "realtime",
        "-cpu-used",
        "8",
        "-g",
        "20",
        "-b:v",
        "3M",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "libopus",
    ];
    run("browser.webm", "640x360", "30", &a, "MP4", 0.7);
}

#[test]
fn webm_vp8_with_vorbis() {
    let a = [
        "-c:v",
        "libvpx",
        "-deadline",
        "realtime",
        "-cpu-used",
        "8",
        "-g",
        "20",
        "-b:v",
        "3M",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "libvorbis",
    ];
    run("old.webm", "640x360", "25", &a, "MP4", 0.7);
}

#[test]
fn mpeg4_with_mp3() {
    let a = [
        "-c:v",
        "mpeg4",
        "-g",
        "25",
        "-bf",
        "2",
        "-b:v",
        "3M",
        "-c:a",
        "libmp3lame",
    ];
    run("xvid.mkv", "640x360", "25", &a, "MP4", 0.75);
}

#[test]
fn mpeg2_with_ac3() {
    let a = [
        "-c:v",
        "mpeg2video",
        "-g",
        "12",
        "-bf",
        "2",
        "-b:v",
        "4M",
        "-c:a",
        "ac3",
    ];
    run("dvd.mkv", "720x576", "25", &a, "MOV", 0.75);
}

#[test]
fn prores_with_pcm() {
    let a = ["-c:v", "prores_ks", "-profile:v", "1", "-c:a", "pcm_s24le"];
    run("prores.mkv", "320x240", "25", &a, "MOV", 0.85);
}

#[test]
fn motion_jpeg_with_flac() {
    let a = [
        "-c:v", "mjpeg", "-q:v", "5", "-pix_fmt", "yuvj420p", "-c:a", "flac",
    ];
    run("mjpeg.mkv", "320x240", "30", &a, "MOV", 0.85);
}
