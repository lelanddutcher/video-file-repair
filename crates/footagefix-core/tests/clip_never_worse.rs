//! A healthy clip a person gives never makes a repair worse than no clip. The clips are made with
//! ffmpeg at test time; skipped when it is missing or lacks an encoder.
//!
//! The recordings here repeat their picture settings in the stream, so they can be repaired without
//! any clip. Each clip has other picture settings.

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::pipeline::report::{AttemptState, FixReport};
use footagefix_core::pipeline::settings::SettingsKind;
use footagefix_core::pipeline::{self, FixOptions, FixResult, StrategyId};
use footagefix_core::repair::ReferenceSource;

fn make(dir: &Path, name: &str, pattern: &str, codec: &[&str]) -> Option<PathBuf> {
    let out = dir.join(name);
    let ok = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{pattern}=size=640x360:rate=30:duration=4"))
        .args(["-vf", "noise=alls=10:allf=t", "-pix_fmt", "yuv420p"])
        .args(codec)
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or its encoder is missing; skipped");
    }
    ok.then_some(out)
}

/// The file without its index.
fn cut(whole: &Path) -> PathBuf {
    let mut b = std::fs::read(whole).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    b.truncate(moov);
    let p = whole.with_file_name("broken.mp4");
    std::fs::write(&p, b).unwrap();
    p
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

fn fix(broken: &Path, clip: &Path, name: &str) -> FixReport {
    pipeline::fix(
        broken,
        &FixOptions {
            output: Some(broken.with_file_name(name)),
            reference: Some(ReferenceSource::File(clip.to_path_buf())),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap()
}

/// (name, the recording's encoder, the clip's encoder)
const PAIRS: &[(&str, &[&str], &[&str])] = &[
    // Another way of coding the numbers: nothing of the recording can be read with the clip.
    (
        "h264 entropy coding",
        &[
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-x264-params",
            "repeat-headers=1",
        ],
        &[
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-x264-params",
            "cabac=0:8x8dct=0:ref=1:bframes=0",
        ],
    ),
    // The frames are found, and break when they are decoded.
    (
        "h264 references",
        &[
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-x264-params",
            "repeat-headers=1:ref=4:weightp=2",
        ],
        &[
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-x264-params",
            "ref=1:weightp=0:weightb=0:8x8dct=0",
        ],
    ),
    // `hev1`: ffmpeg takes the repeated settings out of an `hvc1` file.
    (
        "hevc tools",
        &[
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-tag:v",
            "hev1",
            "-x265-params",
            "log-level=error:keyint=30:open-gop=0:repeat-headers=1:sao=1:amp=1:rect=1",
        ],
        &[
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "log-level=error:keyint=30:open-gop=0:sao=0:signhide=0:ctu=16:max-tu-size=16",
        ],
    ),
];

#[test]
fn a_clip_that_does_not_fit_gives_no_fewer_pictures_than_no_clip() {
    for (name, codec, other) in PAIRS {
        let dir = tempfile::tempdir().unwrap();
        let Some(whole) = make(dir.path(), "whole.mp4", "testsrc2", codec) else {
            return;
        };
        let clip = make(dir.path(), "clip.mp4", "testsrc", other).unwrap();
        let broken = cut(&whole);
        let r = fix(&broken, &clip, "out.mp4");
        assert_eq!(r.result, FixResult::Repaired, "{name}: {:?}", r.summary);
        assert_eq!(r.winner, Some(StrategyId::BuiltinScan), "{name}");
        let source = r.settings_source.unwrap();
        assert_eq!(source.kind, SettingsKind::InBand, "{name}");
        assert!(
            source.description.contains("does not fit"),
            "{name}: {}",
            source.description
        );
        assert_eq!(pictures(&r.output.unwrap()), pictures(&whole), "{name}");
    }
}

#[test]
fn a_clip_that_fits_is_used_and_nothing_else_is_tried() {
    let dir = tempfile::tempdir().unwrap();
    let codec = PAIRS[0].1;
    let Some(whole) = make(dir.path(), "whole.mp4", "testsrc2", codec) else {
        return;
    };
    let clip = make(dir.path(), "clip.mp4", "testsrc", codec).unwrap();
    let r = fix(&cut(&whole), &clip, "out.mp4");
    assert_eq!(r.winner, Some(StrategyId::GenericScan), "{:?}", r.summary);
    assert_eq!(r.settings_source.unwrap().kind, SettingsKind::UserClip);
    let second = (r.attempts.iter())
        .find(|a| a.strategy == StrategyId::BuiltinScan)
        .unwrap();
    assert!(matches!(second.state, AttemptState::Skipped { .. }));
    assert_eq!(pictures(&r.output.unwrap()), pictures(&whole));
}
