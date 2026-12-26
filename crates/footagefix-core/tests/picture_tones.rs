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
    let params = format!("cqm={table}:keyint={group}:min-keyint={group}:scenecut=0");
    ["-c:v", "libx264", "-x264-params", &params]
        .map(String::from)
        .to_vec()
}

fn hevc(table: &str, group: u32) -> Vec<String> {
    let params = format!(
        "log-level=error:scaling-list={table}:keyint={group}:min-keyint={group}:scenecut=0:open-gop=0"
    );
    [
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
    let clips = dir.join("clips");
    std::fs::create_dir(&clips).unwrap();
    let whole = dir.join("whole.mp4");
    if !make(&whole, "testsrc2", own)
        || !make(&clips.join("a.mp4"), "testsrc", other)
        || !make(&clips.join("b.mp4"), "testsrc", own)
    {
        return None;
    }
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
