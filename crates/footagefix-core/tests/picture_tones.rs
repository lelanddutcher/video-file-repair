//! Settings that decode a recording without an error can still be wrong: a decoder does not notice a
//! wrong table for the picture detail (scaling list). The clips are made with ffmpeg at test time;
//! skipped when it is missing or lacks an encoder.

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::pipeline::report::{FixReport, LossKind};
use footagefix_core::pipeline::{self, FixOptions, FixResult};
use footagefix_core::repair::ReferenceSource;

/// Four seconds of `pattern`, with a keyframe every `group` frames.
fn make(path: &Path, pattern: &str, codec: &[String]) -> bool {
    let ok = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{pattern}=size=640x360:rate=30:duration=4"))
        .args(["-vf", "noise=alls=8:allf=t", "-pix_fmt", "yuv420p"])
        .args(codec)
        .arg(path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or its encoder is missing; skipped");
    }
    ok
}

fn avc(table: &str, group: u32) -> Vec<String> {
    avc_with(table, group, "")
}

/// [`avc`] with more of x264's settings.
fn avc_with(table: &str, group: u32, more: &str) -> Vec<String> {
    let params = format!("cqm={table}:keyint={group}:min-keyint={group}:scenecut=0{more}");
    ["-c:v", "libx264", "-x264-params", &params]
        .map(String::from)
        .to_vec()
}

fn hevc(table: &str, group: u32) -> Vec<String> {
    hevc_with(table, group, "open-gop=0", "yuv420p")
}

/// [`hevc`] with more of x265's settings, and a pixel format.
fn hevc_with(table: &str, group: u32, more: &str, pixels: &str) -> Vec<String> {
    let params = format!(
        "log-level=error:scaling-list={table}:keyint={group}:min-keyint={group}:scenecut=0:{more}"
    );
    [
        "-pix_fmt",
        pixels,
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        // Strong compression, as in a small file: the two tables then differ clearly.
        "-crf",
        "36",
        "-tag:v",
        "hvc1",
        "-x265-params",
        &params,
    ]
    .map(String::from)
    .to_vec()
}

/// Cuts the index off a recording made with `own` and repairs it with a folder of two clips: one with
/// other tables, first in the folder, and one with the same.
fn repair(dir: &Path, own: &[String], other: &[String]) -> Option<(FixReport, PathBuf)> {
    repair_with(dir, own, other, |_| {})
}

/// [`repair`], with a change to the first clip.
fn repair_with(
    dir: &Path,
    own: &[String],
    other: &[String],
    change: impl Fn(&Path),
) -> Option<(FixReport, PathBuf)> {
    let clips = dir.join("clips");
    std::fs::create_dir(&clips).unwrap();
    let whole = dir.join("whole.mp4");
    if !make(&whole, "testsrc2", own)
        || !make(&clips.join("a.mp4"), "testsrc", other)
        || !make(&clips.join("b.mp4"), "testsrc", own)
    {
        return None;
    }
    change(&clips.join("a.mp4"));
    let mut b = std::fs::read(&whole).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    b.truncate(moov);
    let broken = dir.join("broken.mp4");
    std::fs::write(&broken, b).unwrap();
    let r = pipeline::fix(
        &broken,
        &FixOptions {
            output: Some(dir.join("out.mp4")),
            reference: Some(ReferenceSource::Dir(clips)),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    Some((r, whole))
}

/// A checksum of each picture.
fn pictures(p: &Path) -> Vec<String> {
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "quiet", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-f", "framemd5", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| Some(l.rsplit(',').next()?.trim().to_string()))
        .collect()
}

fn unsure(r: &FixReport) -> bool {
    r.lost.iter().any(|l| l.kind == LossKind::Tones)
}

#[test]
fn the_right_table_is_chosen_among_settings_that_all_decode() {
    for (name, own, other) in [
        ("h264 flat", avc("flat", 30), avc("jvt", 30)),
        ("h264 table", avc("jvt", 30), avc("flat", 30)),
        ("hevc flat", hevc("off", 30), hevc("default", 30)),
        ("hevc table", hevc("default", 30), hevc("off", 30)),
        (
            "hevc 10 bit",
            hevc_with("default", 30, "open-gop=0", "yuv420p10le"),
            hevc_with("off", 30, "open-gop=0", "yuv420p10le"),
        ),
        (
            "hevc open gop",
            hevc_with("default", 30, "open-gop=1", "yuv420p"),
            hevc_with("off", 30, "open-gop=1", "yuv420p"),
        ),
        (
            "h264 interlaced",
            avc_with("jvt", 30, ":interlaced=1:tff=1"),
            avc_with("flat", 30, ":interlaced=1:tff=1"),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let Some((r, whole)) = repair(dir.path(), &own, &other) else {
            return;
        };
        let source = r.settings_source.as_ref().unwrap().detail.clone();
        assert!(source.contains("b.mp4"), "{name}: {source}");
        assert!(!unsure(&r), "{name}: {:?}", r.summary);
        assert_eq!(
            pictures(r.output.as_ref().unwrap()),
            pictures(&whole),
            "{name}"
        );
    }
}

/// With one keyframe in the whole recording there is nothing to measure: the report says so.
#[test]
fn a_guess_between_tables_is_called_one() {
    let dir = tempfile::tempdir().unwrap();
    let Some((r, _)) = repair(dir.path(), &avc("jvt", 200), &avc("flat", 200)) else {
        return;
    };
    assert!(unsure(&r), "{:?}", r.summary);
    assert!(
        r.summary.iter().any(|l| l.contains("different tones")),
        "{:?}",
        r.summary
    );
}

/// Bits of a parameter set, for [`fewer_references`].
struct Bits(Vec<bool>, usize);

impl Bits {
    fn ue(&mut self) -> u32 {
        let zeros = self.0[self.1..].iter().take_while(|&&b| !b).count();
        self.1 += zeros;
        let v = (0..=zeros).fold(0, |v, i| v << 1 | self.0[self.1 + i] as u32);
        self.1 += zeros + 1;
        v - 1
    }
}

/// Lets the pictures of an x264 clip (High profile, no tables) build on two others at most, and takes the
/// optional part of its settings away, which would give the change away.
fn fewer_references(clip: &Path) {
    let mut file = std::fs::read(clip).unwrap();
    let avcc = file.windows(4).rposition(|w| w == b"avcC").unwrap() + 4;
    let len = u16::from_be_bytes([file[avcc + 6], file[avcc + 7]]) as usize;
    let sps = &mut file[avcc + 8..avcc + 8 + len];
    let bits = (sps.iter()).flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1));
    let mut r = Bits(bits.collect(), 32);
    for _ in 0..4 {
        r.ue(); // number, chroma, two bit depths
    }
    r.1 += 2; // no bypass, no tables
    for _ in 0..3 {
        r.ue(); // log2_max_frame_num, pic_order_cnt_type 0, its length
    }
    let from = r.1;
    assert_eq!(r.ue(), 4, "references of the clip");
    let to = r.1;
    r.1 += 1;
    r.ue();
    r.ue();
    r.1 += 2;
    assert!(r.0[r.1], "cropped");
    r.1 += 1;
    for _ in 0..4 {
        r.ue();
    }
    // Two references: 011. Then no optional part, and the end mark.
    let mut out = r.0[..from].to_vec();
    out.extend([false, true, true]);
    out.extend(&r.0[to..r.1]);
    out.extend([false, true]);
    out.resize(len * 8, false);
    for (b, eight) in sps.iter_mut().zip(out.chunks(8)) {
        *b = eight.iter().fold(0, |v, &x| v << 1 | x as u8);
    }
    std::fs::write(clip, file).unwrap();
}

/// A decoder with room for too few references takes the wrong ones and gives no error.
#[test]
fn settings_with_room_for_too_few_references_are_not_taken() {
    let dir = tempfile::tempdir().unwrap();
    let params = "ref=1:bframes=3:b-pyramid=normal:b-adapt=0:keyint=30:min-keyint=30:scenecut=0";
    let own = ["-c:v", "libx264", "-x264-params", params].map(String::from);
    let Some((r, whole)) = repair_with(dir.path(), &own, &own, fewer_references) else {
        return;
    };
    let source = r.settings_source.as_ref().unwrap().detail.clone();
    assert!(source.contains("b.mp4"), "{source}");
    assert!(!unsure(&r), "{:?}", r.summary);
    assert_eq!(pictures(r.output.as_ref().unwrap()), pictures(&whole));
}

/// Two clips give the same pictures, but one says that black is 0 and the other that it is 16.
#[test]
fn a_guess_between_two_ways_to_show_a_picture_is_called_one() {
    let dir = tempfile::tempdir().unwrap();
    let full = |v: &str| {
        let params = format!("fullrange={v}:keyint=30:min-keyint=30:scenecut=0");
        ["-c:v", "libx264", "-x264-params", &params].map(String::from)
    };
    let Some((r, _)) = repair(dir.path(), &full("off"), &full("on")) else {
        return;
    };
    assert!(unsure(&r), "{:?}", r.summary);
}
