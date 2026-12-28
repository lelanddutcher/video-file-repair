//! Picture settings put together from clips that do not fit a recording as a whole. The clips
//! are made with ffmpeg at test time; skipped when it is missing or lacks an encoder.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use footagefix_core::mp4::reference::Reference;
use footagefix_core::pipeline::picture::{self, Frames, Picture, VideoEntry};
use footagefix_core::pipeline::{self, FixOptions, FixResult};
use footagefix_core::read_at::{FileSource, ReadAt};
use footagefix_core::repair::ReferenceSource;

fn make(dir: &Path, name: &str, codec: &[&str], size: &str, channels: &str) -> Option<PathBuf> {
    let out = dir.join(name);
    let ok = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size={size}:rate=30:duration=4"))
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=4"])
        .args(["-vf", "noise=alls=10:allf=t", "-pix_fmt", "yuv420p"])
        .args(codec)
        .args(["-c:a", "aac", "-ac", channels])
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or its encoder is missing; skipped");
    }
    ok.then_some(out)
}

const AVC: &[&str] = &["-c:v", "libx264", "-preset", "veryfast", "-g", "30"];
const HEVC: &[&str] = &[
    "-c:v",
    "libx265",
    "-preset",
    "ultrafast",
    "-x265-params",
    "log-level=error:keyint=30:open-gop=0",
    "-tag:v",
    "hvc1",
];

/// The first frames of a clip as a raw stream.
fn frames(clip: &Path) -> Frames {
    let r = Reference::open(clip).unwrap();
    let src = FileSource::open(clip).unwrap();
    let mut f = Frames::default();
    let v = r.video_track().unwrap();
    for (i, (o, s)) in r
        .sample_locations(v)
        .unwrap()
        .into_iter()
        .take(30)
        .enumerate()
    {
        let b = src.read_vec(o, s as usize).unwrap();
        let mut at = 0;
        while at + 4 < b.len() {
            let n = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            f.stream.extend([0, 0, 0, 1]);
            f.stream.extend(&b[at + 4..at + 4 + n]);
            at += 4 + n;
        }
        if i == 0 {
            f.key = f.stream.len();
        }
        if i < 6 {
            f.few = f.stream.len();
        }
    }
    f
}

fn settings(clip: &Path) -> Picture {
    let entry = Reference::open(clip).unwrap().video_entry().unwrap();
    Picture::from_entry(&entry).unwrap()
}

#[test]
fn a_picture_size_no_clip_has_is_worked_out_from_the_frames() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec, sizes) in [
        ("avc", AVC, &["1280x720", "1008x576", "624x1120"][..]),
        ("hevc", HEVC, &["1280x720", "848x480"]),
    ] {
        let other = make(dir.path(), &format!("{name}.mp4"), codec, "1920x1080", "2");
        let Some(other) = other else { return };
        for size in sizes {
            let clip = make(dir.path(), &format!("{name}{size}.mp4"), codec, size, "2").unwrap();
            let found = picture::search(
                &[settings(&other)],
                &frames(&clip),
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap_or_else(|| panic!("{name} {size}: nothing found"));
            let (w, h) = found.picture.size();
            assert!(found.resized);
            assert_eq!(format!("{w}x{h}"), *size, "{name}");
        }
    }
}

/// A person can stop a long search: it ends after the batch that is running.
#[test]
fn a_search_for_the_picture_size_stops_when_it_is_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let Some(other) = make(dir.path(), "other.mp4", HEVC, "1920x1080", "2") else {
        return;
    };
    let clip = make(dir.path(), "clip.mp4", HEVC, "848x480", "2").unwrap();
    let cancel = AtomicBool::new(false);
    let mut batches = 0;
    let started = std::time::Instant::now();
    let _ = picture::search(
        &[settings(&other)],
        &frames(&clip),
        &cancel,
        &mut |done, total| {
            assert!(done <= total);
            batches += 1;
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        },
    );
    assert_eq!(batches, 1);
    assert!(started.elapsed().as_secs() < 60);
}

/// The frames are tested without their times, and ffmpeg complains about that when there are many a
/// second. The right settings must not lose to others because of it.
#[test]
fn a_fast_recording_keeps_its_own_settings() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec) in [("h264", AVC), ("hevc", HEVC)] {
        for rate in ["120", "240"] {
            let codec = [codec, &["-r", rate]].concat();
            let Some(clip) = make(
                dir.path(),
                &format!("{name}-{rate}.mp4"),
                &codec,
                "640x360",
                "2",
            ) else {
                return;
            };
            let found = picture::search(
                &[settings(&clip)],
                &frames(&clip),
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap_or_else(|| panic!("{name} at {rate}: its own settings do not fit"));
            assert!(!found.resized, "{name} at {rate}");
        }
    }
}

#[test]
fn picture_and_sound_settings_can_come_from_two_clips() {
    let dir = tempfile::tempdir().unwrap();
    let clips = dir.path().join("clips");
    std::fs::create_dir(&clips).unwrap();
    // One clip has the right picture and mono sound, the other the right sound at another size.
    if make(&clips, "a.mp4", AVC, "640x360", "1").is_none() {
        return;
    }
    make(&clips, "b.mp4", AVC, "1280x720", "2").unwrap();
    let whole = make(dir.path(), "whole.mp4", AVC, "640x360", "2").unwrap();
    let mut b = std::fs::read(&whole).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    b.truncate(moov);
    let broken = dir.path().join("broken.mp4");
    std::fs::write(&broken, b).unwrap();
    let out = dir.path().join("fixed.mp4");
    let r = pipeline::fix(
        &broken,
        &FixOptions {
            output: Some(out.clone()),
            reference: Some(ReferenceSource::Dir(clips)),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    let (a, b) = (
        Reference::open(&whole).unwrap(),
        Reference::open(&out).unwrap(),
    );
    let (v, w) = (a.video_track().unwrap(), b.video_track().unwrap());
    assert_eq!(v.sample_count, w.sample_count);
    let size = |t: &footagefix_core::mp4::reference::RefTrack| {
        t.video.as_ref().map(|f| (f.width, f.height))
    };
    assert_eq!(size(v), size(w));
    let sound = |r: &Reference| {
        r.tracks
            .iter()
            .find_map(|t| t.audio.as_ref().map(|a| (a.channels, t.sample_count)))
    };
    let (x, y) = (sound(&a).unwrap(), sound(&b).expect("no sound"));
    assert_eq!(x.0, y.0);
    assert!(x.1.abs_diff(y.1) <= 2, "{x:?} {y:?}");
    let log = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&out)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stderr), "");
}

/// The only clip that fits the picture has mono sound, or uncompressed sound. AAC is read to its
/// last bit, so it is found without a clip that has it.
#[test]
fn aac_sound_is_found_when_no_clip_has_it() {
    for (sound, channels) in [("aac", "1"), ("pcm_s16le", "2")] {
        let dir = tempfile::tempdir().unwrap();
        let clips = dir.path().join("clips");
        std::fs::create_dir(&clips).unwrap();
        let Some(clip) = make(&clips, "a.mov", AVC, "640x360", channels) else {
            return;
        };
        if sound != "aac" {
            let pcm = clips.join("b.mov");
            let ok = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&clip)
                .args(["-c:v", "copy", "-c:a", sound])
                .arg(&pcm)
                .status();
            assert!(ok.unwrap().success());
            std::fs::remove_file(&clip).unwrap();
        }
        let whole = make(dir.path(), "whole.mp4", AVC, "640x360", "2").unwrap();
        let mut b = std::fs::read(&whole).unwrap();
        let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
        b.truncate(moov);
        let broken = dir.path().join("broken.mp4");
        std::fs::write(&broken, b).unwrap();
        let out = dir.path().join("fixed.mp4");
        let options = FixOptions {
            output: Some(out.clone()),
            reference: Some(ReferenceSource::Dir(clips)),
            ..Default::default()
        };
        let r = pipeline::fix(&broken, &options, &mut |_| {}).unwrap();
        assert_eq!(r.result, FixResult::Repaired, "{sound}: {:?}", r.summary);
        let (a, b) = (
            Reference::open(&whole).unwrap(),
            Reference::open(&out).unwrap(),
        );
        let count = |r: &Reference| {
            let t = r.tracks.iter().find(|t| t.codec.0 == *b"mp4a");
            t.map(|t| (t.sample_count, t.audio.as_ref().map(|a| a.channels)))
        };
        let (n, m) = (count(&a).unwrap(), count(&b).expect("AAC sound"));
        assert!(n.0.abs_diff(m.0) <= 2, "{sound}: {n:?} {m:?}");
        assert_eq!(n.1, m.1, "{sound}");
        let frames = |r: &Reference| r.video_track().unwrap().sample_count;
        assert_eq!(frames(&a), frames(&b), "{sound}");
    }
}
