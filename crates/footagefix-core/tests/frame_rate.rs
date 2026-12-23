//! The frame rate of a recording without an index is worked out from its sound, and rates that
//! stay possible are listed. Clips are made with ffmpeg at test time; skipped without it.

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::pipeline::generic::{FrameRate, FrameTiming};
use footagefix_core::pipeline::rate::RateBasis;
use footagefix_core::pipeline::{self, FixOptions, FixReport, FixResult};
use footagefix_core::repair::ReferenceSource;

fn make(dir: &Path, name: &str, rate: &str, sound: bool) -> Option<PathBuf> {
    let out = dir.join(name);
    let mut c = Command::new("ffmpeg");
    c.args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size=640x360:rate={rate}"));
    if sound {
        c.args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100"])
            .args(["-c:a", "aac", "-ac", "2"]);
    }
    c.args(["-t", "20", "-c:v", "libx264", "-preset", "veryfast"])
        .args(["-g", "30", "-pix_fmt", "yuv420p"]);
    let ok = c.arg(&out).status().is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or its encoder is missing; skipped");
    }
    ok.then_some(out)
}

fn without_index(clip: &Path, out: &Path) {
    let mut b = std::fs::read(clip).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    b.truncate(moov);
    std::fs::write(out, b).unwrap();
}

fn fix(broken: &Path, reference: ReferenceSource, out: &Path) -> FixReport {
    let r = pipeline::fix(
        broken,
        &FixOptions {
            output: Some(out.to_path_buf()),
            reference: Some(reference),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    r
}

fn fps(r: &FixReport) -> f64 {
    let Some(FrameTiming::Constant { fps, .. }) = r.frame_timing else {
        panic!("still an estimate, not {:?}", r.frame_timing);
    };
    fps
}

#[test]
fn a_clip_at_another_rate_does_not_change_the_speed() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "clip.mp4", "30", true) else {
        return;
    };
    for (rate, want) in [("25", 25.0), ("50", 50.0), ("30", 30.0)] {
        let whole = make(dir.path(), "whole.mp4", rate, true).unwrap();
        let broken = dir.path().join("broken.mp4");
        without_index(&whole, &broken);
        let out = dir.path().join(format!("fixed{rate}.mp4"));
        let r = fix(&broken, ReferenceSource::File(clip.clone()), &out);
        assert!((fps(&r) - want).abs() < 0.01, "{rate}: {:?}", r.notes);
        let first = r.likely_rates[0];
        assert!((first.rate.fps() - want).abs() < 0.01);
        let basis = if rate == "30" {
            RateBasis::Clip
        } else {
            RateBasis::Sound
        };
        assert_eq!(first.basis, basis, "{:?}", r.likely_rates);
        let seconds = r.recovered.as_ref().unwrap().seconds;
        assert!((seconds - 20.0).abs() < 0.2, "{rate}: {seconds}");
    }
}

#[test]
fn a_silent_recording_keeps_the_clips_rate_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "clip.mp4", "30", false) else {
        return;
    };
    let whole = make(dir.path(), "whole.mp4", "25", false).unwrap();
    let broken = dir.path().join("broken.mp4");
    without_index(&whole, &broken);
    let out = dir.path().join("fixed.mp4");
    let r = fix(&broken, ReferenceSource::File(clip), &out);
    assert!((fps(&r) - 30.0).abs() < 0.01);
    assert_eq!(r.likely_rates.len(), 1);
    assert_eq!(r.likely_rates[0].rate, FrameRate::new(30, 1).unwrap());
    assert_eq!(r.likely_rates[0].basis, RateBasis::Clip);
}
