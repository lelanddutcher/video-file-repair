//! Variable frame rate: a recording whose frames do not all last the same time (phones in low
//! light, screen recorders). Made with ffmpeg when it is installed (the tests return early
//! otherwise).
//!
//! The broken file copies how an iPhone writes: the media data holds fragment headers
//! (`moof`) every second, and the index (`moov`) was never written. The generic scan then
//! takes each frame's length from those headers. Without them the rebuild gives every frame
//! the same length and says the timing is estimated.

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::mp4::atom;
use footagefix_core::pipeline::generic::{FrameRate, FrameTiming};
use footagefix_core::pipeline::{self, FixOptions, FixResult, StrategyId};
use footagefix_core::read_at::{FileSource, ReadAt};
use footagefix_core::repair::ReferenceSource;

fn ffmpeg() -> Option<PathBuf> {
    footagefix_core::ffmpeg::ffmpeg_path()
}

/// 60 frames at 30 fps, 60 at 15 fps, 60 at 30 fps (8 s), H.264 with B-frames, AAC sound,
/// timescale 600, as fragments of one second. Returns the fragmented file.
fn make_vfr(dir: &Path) -> Option<PathBuf> {
    let ff = ffmpeg()?;
    let out = dir.join("vfr_frag.mp4");
    let ok = Command::new(ff)
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=30")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args([
            "-vf",
            "setpts='if(lt(N,60),N/30,if(lt(N,120),2+(N-60)/15,6+(N-120)/30))/TB'",
            "-frames:v",
            "180",
            "-fps_mode",
            "passthrough",
            "-video_track_timescale",
            "600",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "30",
            "-bf",
            "2",
            "-c:a",
            "aac",
            "-t",
            "8",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
        ])
        .arg(&out)
        .status()
        .ok()?
        .success();
    ok.then_some(out)
}

/// The same recording as a normal file: the healthy clip.
fn remux(src: &Path, out: &Path) -> bool {
    Command::new(ffmpeg().unwrap())
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(src)
        .args(["-c", "copy", "-video_track_timescale", "600"])
        .arg(out)
        .status()
        .is_ok_and(|s| s.success())
}

/// A phone's cut-off recording: `ftyp`, then one media data box that holds every fragment
/// header and fragment of `frag`, and no index. With `keep_headers` false the fragment headers
/// are blanked to `free` boxes (no timing survives).
fn phone_cut(frag: &Path, out: &Path, keep_headers: bool) {
    let src = FileSource::open(frag).unwrap();
    let boxes = atom::scan_top_level(&src).unwrap();
    let ftyp = boxes.iter().find(|b| b.kind.0 == *b"ftyp").unwrap();
    let first = boxes.iter().find(|b| b.kind.0 == *b"moof").unwrap();
    let mut bytes = src
        .read_vec(ftyp.offset, ftyp.size as usize)
        .unwrap()
        .to_vec();
    let body = src
        .read_vec(first.offset, (src.size() - first.offset) as usize)
        .unwrap();
    let mut body = body.to_vec();
    if !keep_headers {
        for b in boxes.iter().filter(|b| b.kind.0 == *b"moof") {
            let at = (b.offset - first.offset) as usize + 4;
            body[at..at + 4].copy_from_slice(b"free");
        }
    }
    bytes.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    bytes.extend_from_slice(b"mdat");
    bytes.extend_from_slice(&body);
    std::fs::write(out, bytes).unwrap();
}

/// Video frame lengths in seconds, in decode order, as the file stores them: the steps between
/// decode times. (ffprobe 9.1's `duration` follows the display order instead.) The last frame
/// has no step, so ffprobe's own value stands.
fn durations(path: &Path) -> Vec<f64> {
    let probe = footagefix_core::ffmpeg::ffprobe_path().unwrap();
    let o = Command::new(probe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=dts_time,duration_time",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    let rows: Vec<(f64, f64)> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.trim().split(',');
            Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
        })
        .collect();
    (0..rows.len())
        .map(|i| match rows.get(i + 1) {
            Some(next) => next.0 - rows[i].0,
            None => rows[i].1,
        })
        .collect()
}

fn fix(broken: &Path, clip: &Path, out: &Path) -> pipeline::report::FixReport {
    pipeline::fix(
        broken,
        &FixOptions {
            output: Some(out.to_path_buf()),
            reference: Some(ReferenceSource::File(clip.to_path_buf())),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap()
}

#[test]
fn fragment_headers_give_each_frame_its_own_length() {
    let dir = tempfile::tempdir().unwrap();
    let Some(frag) = make_vfr(dir.path()) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let clip = dir.path().join("clip.mp4");
    assert!(remux(&frag, &clip));
    let truth = durations(&clip);
    assert_eq!(truth.len(), 180);
    if (truth.iter().sum::<f64>() - 8.0).abs() > 0.05 {
        // ffmpeg 6 writes one tick for every frame in this mode.
        eprintln!("skipped: this ffmpeg cannot write the frames' own lengths");
        return;
    }
    assert!(
        truth.iter().any(|&d| (d - 1.0 / 15.0).abs() < 1e-3),
        "{truth:?}"
    );

    let broken = dir.path().join("cut.MOV");
    phone_cut(&frag, &broken, true);
    let out = dir.path().join("fixed.mp4");
    let r = fix(&broken, &clip, &out);
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.winner, Some(StrategyId::GenericScan), "{:?}", r.summary);
    assert_eq!(
        r.frame_timing,
        Some(FrameTiming::Headers {
            frames: 180,
            of: 180
        }),
        "{:?}",
        r.summary
    );
    assert!(!r.summary.iter().any(|s| s.contains("estimated")));
    let got = durations(&out);
    assert_eq!(got.len(), truth.len());
    for (i, (g, t)) in got.iter().zip(&truth).enumerate() {
        assert!((g - t).abs() < 1e-5, "frame {i}: {g} vs {t}");
    }
    // 8 s of picture, not the 6 s that one mean frame length per frame would give... and the
    // sound ends with it.
    let total: f64 = got.iter().sum();
    assert!((total - 8.0).abs() < 0.05, "{total}");
}

#[test]
fn without_fragment_headers_the_timing_is_marked_estimated() {
    let dir = tempfile::tempdir().unwrap();
    let Some(frag) = make_vfr(dir.path()) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let clip = dir.path().join("clip.mp4");
    assert!(remux(&frag, &clip));
    let broken = dir.path().join("cut.MOV");
    phone_cut(&frag, &broken, false);
    let out = dir.path().join("fixed.mp4");
    let r = fix(&broken, &clip, &out);
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    let Some(FrameTiming::Constant { clip_varies, .. }) = r.frame_timing else {
        panic!("{:?}", r.frame_timing);
    };
    assert!(clip_varies, "the clip's own frames vary in length");
    assert!(
        r.summary
            .iter()
            .any(|s| s.starts_with("Frame timing is estimated")),
        "{:?}",
        r.summary
    );
    // Every frame got the same length. The last one has no step to measure, and ffprobe 6 reports
    // one tick for it.
    let mut got = durations(&out);
    got.pop();
    assert!(
        got.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-5),
        "{got:?}"
    );
}

#[test]
fn a_chosen_rate_replaces_the_estimate_but_not_the_recordings_own_timing() {
    let dir = tempfile::tempdir().unwrap();
    let Some(frag) = make_vfr(dir.path()) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let clip = dir.path().join("clip.mp4");
    assert!(remux(&frag, &clip));
    for headers in [false, true] {
        let broken = dir.path().join(format!("cut{headers}.MOV"));
        phone_cut(&frag, &broken, headers);
        let out = dir.path().join(format!("fixed{headers}.mp4"));
        let r = pipeline::fix(
            &broken,
            &FixOptions {
                output: Some(out.clone()),
                reference: Some(ReferenceSource::File(clip.clone())),
                frame_rate: FrameRate::new(24000, 1001),
                ..Default::default()
            },
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
        if headers {
            assert!(
                matches!(r.frame_timing, Some(FrameTiming::Headers { .. })),
                "{:?}",
                r.frame_timing
            );
            continue;
        }
        assert!(
            matches!(r.frame_timing, Some(FrameTiming::Chosen { .. })),
            "{:?}",
            r.frame_timing
        );
        let mut got = durations(&out);
        got.pop();
        assert!(got.len() > 100);
        assert!(
            got.iter().all(|d| (d - 1001.0 / 24000.0).abs() < 1e-4),
            "{got:?}"
        );
    }
}
