//! The report never promises more than the output holds. A person who reads that everything came
//! back may delete the other copy.
//!
//! The clips are made with ffmpeg at test time (skipped when it is missing).

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::ffmpeg::ffmpeg_path;
use footagefix_core::pipeline::{self, FixOptions, FixReport, FixResult, LossKind, StrategyId};
use footagefix_core::repair::ReferenceSource;

const FRAMES: usize = 200;

/// Eight seconds of H.264 at 25 frames a second with sound, a keyframe every second.
fn make(dir: &Path, name: &str, seconds: u32, more: &[&str]) -> Option<PathBuf> {
    let out = dir.join(name);
    let ok = Command::new(ffmpeg_path()?)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=640x360:rate=25")
        .args(["-f", "lavfi", "-i", "sine=440:r=48000"])
        .args(["-t", &seconds.to_string(), "-pix_fmt", "yuv420p"])
        .args(["-vf", "noise=alls=6:allf=t", "-c:v", "libx264", "-g", "25"])
        .args(["-preset", "veryfast", "-sc_threshold", "0", "-ac", "2"])
        .args(more)
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or its encoder is missing; skipped");
    }
    ok.then_some(out)
}

fn repair(broken: &[u8], dir: &Path, healthy: &Path, ext: &str) -> (FixReport, PathBuf) {
    let input = dir.join(format!("broken.{ext}"));
    std::fs::write(&input, broken).unwrap();
    let out = dir.join("fixed.mp4");
    let _ = std::fs::remove_file(&out);
    let r = pipeline::fix(
        &input,
        &FixOptions {
            output: Some(out.clone()),
            reference: Some(ReferenceSource::File(healthy.to_path_buf())),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::read(&input).unwrap(),
        broken,
        "the input is only read"
    );
    (r, out)
}

fn decode_errors(clip: &Path) -> String {
    let o = Command::new(ffmpeg_path().unwrap())
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(clip)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stderr).trim().to_string()
}

fn find(b: &[u8], kind: &[u8; 4]) -> usize {
    b.windows(4).rposition(|w| w == kind).unwrap()
}

/// Bytes `from..to` (shares of the file) set to zeros.
fn zeroed(b: &[u8], from: f64, to: f64) -> Vec<u8> {
    let mut b = b.to_vec();
    let at = |s: f64| (b.len() as f64 * s) as usize;
    let span = at(from)..at(to);
    b[span].fill(0);
    b
}

#[test]
fn a_hole_in_a_fragmented_file_is_found_and_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let frag = [
        "-c:a",
        "aac",
        "-movflags",
        "frag_keyframe+empty_moov+default_base_moof",
    ];
    let Some(clip) = make(dir.path(), "clip.mp4", 8, &frag) else {
        return;
    };
    let b = std::fs::read(&clip).unwrap();
    // Inside the media of one fragment, clear of its header.
    let moofs: Vec<usize> = (0..b.len() - 4)
        .filter(|&i| &b[i..i + 4] == b"moof")
        .collect();
    assert!(moofs.len() >= 6, "{} fragments", moofs.len());
    let (a, z) = (moofs[3], moofs[4]);
    let mut broken = b.clone();
    broken[a + (z - a) / 2..z - 64].fill(0);
    let (r, out) = repair(&broken, dir.path(), &clip, "mp4");
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(decode_errors(&out), "");
    assert!(
        r.lost.iter().any(|l| l.kind == LossKind::Damaged && l.held),
        "{:?}",
        r.lost
    );
    let frames = r.recovered.as_ref().unwrap().video_frames as usize;
    assert!((FRAMES - 25..FRAMES).contains(&frames), "{frames} frames");
    // The header of a fragment is gone too: the ones behind it still come back.
    let mut broken = b.clone();
    broken[moofs[3] + (moofs[4] - moofs[3]) / 2..moofs[4] + 400].fill(0);
    let (r, out) = repair(&broken, dir.path(), &clip, "mp4");
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(decode_errors(&out), "");
    let frames = r.recovered.as_ref().unwrap().video_frames as usize;
    assert!(
        (FRAMES - 50..=FRAMES - 25).contains(&frames),
        "{frames} frames: {:?}",
        r.lost
    );
    let held: f64 = (r.lost.iter().filter(|l| l.held))
        .filter_map(|l| l.seconds)
        .sum();
    assert!((1.0..=2.1).contains(&held), "{:?}", r.lost);
    // A healthy one has nothing to repair.
    let (r, _) = repair(&b, dir.path(), &clip, "mp4");
    assert_eq!(r.result, FixResult::NothingToRepair, "{:?}", r.summary);
}

#[test]
fn a_cut_index_does_not_hide_the_rest_of_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    for sound in ["pcm_s24le", "aac"] {
        let Some(clip) = make(dir.path(), "clip.mov", 5, &["-c:a", sound]) else {
            return;
        };
        let whole = make(dir.path(), "whole.mov", 8, &["-c:a", sound]).unwrap();
        let b = std::fs::read(&whole).unwrap();
        let moov = find(&b, b"moov") - 4;
        for share in [0.3, 0.5, 0.8] {
            let cut = moov + ((b.len() - moov) as f64 * share) as usize;
            let (r, _) = repair(&b[..cut], dir.path(), &clip, "mov");
            let what = format!("{sound}, {share} of the index: {:?}", r.summary);
            assert_eq!(r.result, FixResult::Repaired, "{what}");
            let got = r.recovered.as_ref().unwrap();
            let all = got.video_frames as usize >= FRAMES - 1 && got.tracks == 2;
            assert!(all || !r.lost.is_empty(), "{what}");
            assert!(all, "the scan gets everything: {what}");
        }
    }
}

#[test]
fn a_wrong_place_in_the_index_is_not_an_early_end() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "clip.mov", 8, &["-c:a", "aac"]) else {
        return;
    };
    let mut b = std::fs::read(&clip).unwrap();
    // A chunk of the picture and the sound around it lie far behind the end of the file: nothing in
    // the index says any more where each of them was.
    let tables: Vec<usize> = (0..b.len() - 4)
        .filter(|&i| &b[i..i + 4] == b"stco")
        .collect();
    for (stco, chunks) in tables.iter().zip([9..10, 7..12]) {
        for k in chunks {
            b[stco + 12 + k * 4..][..4].copy_from_slice(&[0x70, 0x5a, 0x3c, k as u8]);
        }
    }
    let (r, _) = repair(&b, dir.path(), &clip, "mov");
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.winner, Some(StrategyId::Remux));
    let frames = r.recovered.as_ref().unwrap().video_frames as usize;
    assert!((FRAMES - 50..FRAMES).contains(&frames), "{frames} frames");
    assert!(
        r.lost.iter().any(|l| l.kind == LossKind::Damaged),
        "{:?}",
        r.lost
    );
    assert!(!r.lost.iter().any(|l| l.kind == LossKind::Cutoff));
}

#[test]
fn damage_between_the_first_and_last_seconds_is_not_healthy() {
    let dir = tempfile::tempdir().unwrap();
    // Matroska: no index that FootageFix checks.
    let Some(clip) = make(dir.path(), "clip.mkv", 8, &["-c:a", "aac"]) else {
        return;
    };
    let b = std::fs::read(&clip).unwrap();
    let (r, _) = repair(&zeroed(&b, 0.45, 0.55), dir.path(), &clip, "mkv");
    assert_ne!(r.result, FixResult::NothingToRepair, "{:?}", r.summary);
    let (r, _) = repair(&b, dir.path(), &clip, "mkv");
    assert_eq!(r.result, FixResult::NothingToRepair, "{:?}", r.summary);

    // Flipped bits leave the structure of an MP4 whole.
    let clip = make(dir.path(), "clip.mp4", 8, &["-c:a", "aac"]).unwrap();
    let b = std::fs::read(&clip).unwrap();
    let mut flipped = b.clone();
    for k in 0..12 {
        flipped[b.len() * (40 + k) / 100] ^= 0x10;
    }
    let (r, _) = repair(&flipped, dir.path(), &clip, "mp4");
    assert_ne!(r.result, FixResult::NothingToRepair, "{:?}", r.summary);
    let whole = r
        .diagnosis
        .as_ref()
        .and_then(|d| d.decode.whole_file.as_ref())
        .expect("the file was played");
    assert!(!whole.damaged.is_empty());
    let (r, _) = repair(&b, dir.path(), &clip, "mp4");
    assert_eq!(r.result, FixResult::NothingToRepair, "{:?}", r.summary);
    assert!(
        r.diagnosis
            .unwrap()
            .decode
            .whole_file
            .unwrap()
            .proves_healthy()
    );
}

#[test]
fn frame_lengths_nobody_knows_are_a_loss() {
    use footagefix_core::pipeline::generic::FrameTiming;
    let dir = tempfile::tempdir().unwrap();
    let timing_open = |r: &FixReport| r.lost.iter().any(|l| l.kind == LossKind::Timing);
    let uneven = [
        "-filter:v",
        "noise=alls=6:allf=t,select='not(between(mod(n,60),30,50))'",
        "-fps_mode",
        "vfr",
        "-c:a",
        "aac",
    ];
    // Sound between the frames gives their times.
    let Some(clip) = make(dir.path(), "clip.mp4", 8, &uneven) else {
        return;
    };
    let cut = |clip: &Path| {
        let mut b = std::fs::read(clip).unwrap();
        let moov = find(&b, b"moov") - 4;
        b.truncate(moov);
        b
    };
    let (r, out) = repair(&cut(&clip), dir.path(), &clip, "mp4");
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.frame_timing, Some(FrameTiming::Sound));
    assert!(!timing_open(&r), "{:?}", r.lost);
    let (was, now) = (frame_times(&clip), frame_times(&out));
    assert_eq!(was.len(), now.len());
    for (a, b) in was.iter().zip(&now) {
        assert!((a - b).abs() < 0.1, "a picture at {b} belongs at {a}");
    }
    // A second of sound at a time, as phones write it, does not.
    let chunky: Vec<&str> = uneven
        .into_iter()
        .chain(["-chunk_duration", "1000000"])
        .collect();
    let clip = make(dir.path(), "chunky.mp4", 8, &chunky).unwrap();
    let (r, _) = repair(&cut(&clip), dir.path(), &clip, "mp4");
    assert!(timing_open(&r), "{:?} {:?}", r.frame_timing, r.lost);
    // Even frames, and sound that agrees with the clip's rate: nothing is open.
    let clip = make(dir.path(), "even.mp4", 8, &["-c:a", "aac"]).unwrap();
    let (r, _) = repair(&cut(&clip), dir.path(), &clip, "mp4");
    assert!(r.lost.is_empty(), "{:?}", r.lost);
}

/// Two sound tracks with the same settings (a screen recorder's voice and game sound) look the same
/// in the data. The healthy clip shows how they take turns.
#[test]
fn two_sound_tracks_with_the_same_settings_stay_apart() {
    let dir = tempfile::tempdir().unwrap();
    let two = [
        "-filter_complex",
        "[1:a]asplit=2[a][x];[x]tremolo=f=3:d=0.9[b]",
        "-map",
        "0:v",
        "-map",
        "[a]",
        "-map",
        "[b]",
        "-c:a",
        "aac",
    ];
    // Frame by frame, and half a second of each at a time.
    for more in [&[][..], &["-chunk_duration", "500000"]] {
        let args: Vec<&str> = two.iter().chain(more).copied().collect();
        let Some(clip) = make(dir.path(), "clip.mp4", 8, &args) else {
            return;
        };
        let mut b = std::fs::read(&clip).unwrap();
        b.truncate(find(&b, b"moov") - 4);
        let (r, out) = repair(&b, dir.path(), &clip, "mp4");
        assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
        assert!(r.lost.is_empty(), "{more:?}: {:?}", r.lost);
        for stream in ["v:0", "a:0", "a:1"] {
            let sizes = |p: &Path| places(p, stream).iter().map(|x| x.1).collect::<Vec<_>>();
            let (was, now) = (sizes(&clip), sizes(&out));
            // The last frame of sound can lie behind the last picture.
            assert!(
                was.len() - now.len() <= 1,
                "{more:?} {stream}: {} of {}",
                now.len(),
                was.len()
            );
            // A turn that is one frame longer than the other cannot be told: one frame each.
            let same = was.iter().zip(&now).filter(|(a, b)| a == b).count();
            assert!(same * 10 >= was.len() * 9, "{more:?} {stream}: {same}");
        }
    }
}

/// Where the packets of a stream (`v:0`, `a:0`) lie, as (offset, size).
fn places(clip: &Path, stream: &str) -> Vec<(usize, usize)> {
    let o = Command::new(footagefix_core::ffmpeg::ffprobe_path().unwrap())
        .args(["-v", "error", "-select_streams", stream])
        .args(["-show_entries", "packet=pos,size", "-of", "csv=p=0"])
        .arg(clip)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split(',').filter_map(|x| x.parse().ok());
            let (size, pos) = (f.next()?, f.next()?);
            Some((pos, size))
        })
        .collect()
}

/// Sixteen-bit sound can hold bytes that read as the start of a frame, with a length that leads
/// to another frame's start far behind.
#[test]
fn the_start_of_a_frame_inside_the_sound_does_not_swallow_the_frames_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    let pcm = ["-c:a", "pcm_s16le", "-bf", "0"];
    let Some(clip) = make(dir.path(), "clip.mov", 8, &pcm) else {
        return;
    };
    let mut b = std::fs::read(&clip).unwrap();
    let moov = find(&b, b"moov") - 4;
    let (video, sound) = (places(&clip, "v:0"), places(&clip, "a:0"));
    let (frame, far) = (video[60].0, video[120].0);
    let chunk = sound.iter().rfind(|s| s.0 < frame).unwrap().0;
    let at = chunk + 1601;
    let head = b[frame + 4..frame + 44].to_vec();
    b[at..at + 4].copy_from_slice(&((far - at - 4) as u32).to_be_bytes());
    b[at + 4..at + 44].copy_from_slice(&head);
    b.truncate(moov);
    let (r, out) = repair(&b, dir.path(), &clip, "mov");
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    let got = places(&out, "v:0");
    let sizes = |p: &[(usize, usize)]| p.iter().map(|x| x.1).collect::<Vec<_>>();
    assert_eq!(sizes(&got), sizes(&video));
    assert!(r.lost.is_empty(), "{:?}", r.lost);
}

/// When each picture is shown, in order.
fn frame_times(clip: &Path) -> Vec<f64> {
    let o = Command::new(footagefix_core::ffmpeg::ffprobe_path().unwrap())
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "packet=pts_time", "-of", "csv=p=0"])
        .arg(clip)
        .output()
        .unwrap();
    let mut t: Vec<f64> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| l.trim_end_matches(',').parse().ok())
        .collect();
    t.sort_by(f64::total_cmp);
    t
}

/// AAC at 48 and 44.1 kHz reads the same and only plays at another speed: the settings can be
/// changed from one to the other and back.
#[test]
fn the_rate_of_aac_settings_can_be_changed() {
    use footagefix_core::mp4::reference::Reference;
    use footagefix_core::pipeline::settings::{plain_aac_rate, with_plain_aac_rate};
    let dir = tempfile::tempdir().unwrap();
    for ext in ["mp4", "mov"] {
        let Some(clip) = make(
            dir.path(),
            &format!("clip.{ext}"),
            1,
            &["-c:a", "aac", "-ar", "48000"],
        ) else {
            return;
        };
        let r = Reference::open(&clip).unwrap();
        assert_eq!(plain_aac_rate(&r), Some(48_000));
        let other = with_plain_aac_rate(&r, 44_100).unwrap();
        assert_eq!(plain_aac_rate(&other), Some(44_100));
        let sound = |r: &Reference| {
            r.tracks
                .iter()
                .find(|t| t.codec.0 == *b"mp4a")
                .map(|t| t.timescale)
        };
        assert_eq!(sound(&other), Some(44_100));
        let back = with_plain_aac_rate(&other, 48_000).unwrap();
        assert_eq!(back.moov.to_bytes(), r.moov.to_bytes());
    }
}
