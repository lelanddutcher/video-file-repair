//! Damage inside a recording without an index: every picture that can still be shown is kept, at
//! its own time, the decoder has nothing to report, and the sound stays in step.
//!
//! The clips are made with ffmpeg at test time (skipped when it is missing or lacks an encoder).
//! Every picture of a clip differs from the others, so a picture of the repaired file is found
//! in the whole clip by its checksum, and its time must be the same there. The sound beeps at
//! the start of every second.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::ffmpeg::{ffmpeg_path, ffprobe_path};
use footagefix_core::mp4::reference::Reference;
use footagefix_core::pipeline::{self, FixOptions, FixReport, FixResult, LossKind};
use footagefix_core::repair::ReferenceSource;

const FPS: f64 = 30.0;
const SECONDS: u32 = 10;

/// Regular groups, as cameras write them: no extra keyframe at a scene change.
const H264: &[&str] = &[
    "-c:v",
    "libx264",
    "-preset",
    "veryfast",
    "-g",
    "15",
    "-sc_threshold",
    "0",
];
/// Full pictures that no mark announces, between the keyframes: the scene changes too soon after a
/// keyframe for another one. GoPro HERO6 writes such a picture in the middle of every group.
/// As in a camera's file, a delimiter (`aud`) starts every picture and pictures lie in a row, not
/// one between two sound frames as ffmpeg writes them (so no sound here): the search behind the
/// damage needs both to trust a picture whose number does not follow the last one.
const UNMARKED: &[&str] = &[
    "-c:v",
    "libx264",
    "-preset",
    "veryfast",
    "-x264-params",
    "keyint=24:min-keyint=13:scenecut=80:bframes=0:ref=1:weightp=0:aud=1",
    "-vf",
    "noise=alls=6:allf=t,negate=enable='lt(mod(n,24),12)'",
    "-an",
];
/// Open groups: the pictures shown just before a keyframe also need the group before it.
const HEVC: &[&str] = &[
    "-c:v",
    "libx265",
    "-preset",
    "ultrafast",
    "-x265-params",
    "log-level=error:keyint=15:min-keyint=15:scenecut=0:open-gop=1:bframes=3",
    "-tag:v",
    "hvc1",
];

fn make(dir: &Path, name: &str, codec: &[&str], source: &str) -> Option<PathBuf> {
    let out = dir.join(name);
    let ok = Command::new(ffmpeg_path()?)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{source}=size=640x360:rate=30"))
        .args(["-f", "lavfi", "-i"])
        .arg("aevalsrc=0.5*sin(2*PI*880*t)*lt(mod(t\\,1)\\,0.1):s=48000")
        .args(["-t", &SECONDS.to_string()])
        .args(["-vf", "noise=alls=6:allf=t", "-pix_fmt", "yuv420p"])
        .args(codec)
        .args(["-c:a", "aac", "-ac", "2"])
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or its encoder is missing; skipped");
    }
    ok.then_some(out)
}

/// One coded picture of the whole clip, in decode order.
struct Packet {
    at: Range<u64>,
    key: bool,
    time: f64,
}

fn packets(clip: &Path) -> Vec<Packet> {
    let o = Command::new(ffprobe_path().unwrap())
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "packet=pts_time,size,pos,flags"])
        .args(["-of", "default=nw=1"])
        .arg(clip)
        .output()
        .unwrap();
    let mut out = Vec::new();
    let (mut time, mut size, mut pos) = (0.0, 0u64, 0u64);
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        match k {
            "pts_time" => time = v.parse().unwrap(),
            "size" => size = v.parse().unwrap(),
            "pos" => pos = v.parse().unwrap(),
            "flags" => out.push(Packet {
                at: pos..pos + size,
                key: v.starts_with('K'),
                time,
            }),
            _ => {}
        }
    }
    out
}

/// Checksum and time of every picture a player shows.
fn pictures(clip: &Path) -> Vec<(String, f64)> {
    let o = Command::new(ffmpeg_path().unwrap())
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(clip)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-enc_time_base", "1:30000", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            (f[5].to_string(), f[2].parse::<f64>().unwrap() / 30000.0)
        })
        .collect()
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

/// Start times of the beeps.
fn beeps(clip: &Path) -> Vec<f64> {
    let o = Command::new(ffmpeg_path().unwrap())
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(clip)
        .args(["-map", "0:a:0", "-ac", "1", "-ar", "48000"])
        .args(["-c:a", "pcm_s16le", "-f", "s16le", "-"])
        .output()
        .unwrap();
    // 5 ms steps.
    let loud: Vec<bool> = o
        .stdout
        .chunks_exact(480)
        .map(|c| {
            c.chunks_exact(2)
                .any(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs() > 4000)
        })
        .collect();
    (0..loud.len())
        .filter(|&i| loud[i] && !loud[i.saturating_sub(10)..i].contains(&true))
        .map(|i| i as f64 * 0.005)
        .collect()
}

/// The clip without its index and with `zero` set to zeros.
fn damage(clip: &Path, zero: Range<u64>, out: &Path) {
    let mut b = std::fs::read(clip).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    b.truncate(moov);
    b[zero.start as usize..zero.end as usize].fill(0);
    std::fs::write(out, b).unwrap();
}

fn repair(broken: &Path, healthy: &Path, out: &Path) -> FixReport {
    let r = pipeline::fix(
        broken,
        &FixOptions {
            output: Some(out.to_path_buf()),
            reference: Some(ReferenceSource::File(healthy.to_path_buf())),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert!(r.result == FixResult::Repaired, "{:?}", r.summary);
    r
}

/// Pictures that need nothing lost: before the damage, and from the next keyframe on (those
/// shown before that keyframe may need the group before it).
fn showable(p: &[Packet], zero: &Range<u64>) -> Vec<bool> {
    let first_bad = p
        .iter()
        .position(|x| x.at.start < zero.end && x.at.end > zero.start)
        .unwrap();
    let last_bad = p
        .iter()
        .rposition(|x| x.at.start < zero.end && x.at.end > zero.start)
        .unwrap();
    let next = (last_bad + 1..p.len()).find(|&i| p[i].key);
    (0..p.len())
        .map(|i| i < first_bad || next.is_some_and(|n| i >= n && p[i].time >= p[n].time))
        .collect()
}

#[test]
fn a_zeroed_block_in_the_middle_costs_only_what_it_took() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec) in [("h264", H264), ("hevc", HEVC)] {
        let Some(clip) = make(dir.path(), &format!("{name}.mp4"), codec, "testsrc2") else {
            return;
        };
        let healthy = make(dir.path(), &format!("{name}-ok.mp4"), codec, "testsrc").unwrap();
        let p = packets(&clip);
        let whole: HashMap<String, f64> = pictures(&clip).into_iter().collect();
        assert_eq!(whole.len(), p.len(), "every picture differs");
        let mut by_time: Vec<(f64, String)> = whole.iter().map(|(m, &t)| (t, m.clone())).collect();
        by_time.sort_by(|a, b| a.0.total_cmp(&b.0));
        let len = p.last().unwrap().at.end - p[0].at.start;
        let at = |share: f64| p[0].at.start + (len as f64 * share) as u64;
        let key = p.iter().filter(|x| x.key).nth(9).unwrap().at.clone();
        for (case, zero) in [
            ("4 % at 30 %", at(0.30)..at(0.34)),
            ("4 % at 50 %", at(0.50)..at(0.54)),
            ("12 % at 65 %", at(0.65)..at(0.77)),
            ("a piece of a keyframe", key.start + 2000..key.start + 6000),
        ] {
            let broken = dir.path().join("broken.mp4");
            damage(&clip, zero.clone(), &broken);
            let out = dir.path().join("fixed.mp4");
            let _ = std::fs::remove_file(&out);
            let r = repair(&broken, &healthy, &out);
            let what = format!("{name}, {case}: {:?}", r.lost);
            assert_eq!(decode_errors(&out), "", "{what}");
            let got = pictures(&out);
            let (mut early, mut late) = (0.0f64, 0.0f64);
            for (m, t) in &got {
                let Some(true_time) = whole.get(m) else {
                    panic!("{what}: a picture at {t:.3} is not in the recording");
                };
                early = early.min(t - true_time);
                late = late.max(t - true_time);
            }
            assert!(
                early > -0.5 / FPS && late < 0.5 / FPS,
                "{what}: pictures are {early:.3} to {late:.3} s off"
            );
            let ok = showable(&p, &zero);
            for (x, _) in p.iter().zip(&ok).filter(|(_, ok)| **ok) {
                let i = by_time
                    .iter()
                    .position(|b| (b.0 - x.time).abs() < 0.5 / FPS)
                    .unwrap();
                assert!(
                    got.iter().any(|g| g.0 == by_time[i].1),
                    "{what}: the intact picture at {:.3} is missing",
                    x.time
                );
            }
            // The report tells where.
            let bad: Vec<f64> = p
                .iter()
                .zip(&ok)
                .filter(|(_, ok)| !**ok)
                .map(|(x, _)| x.time)
                .collect();
            let (from, to) = (
                bad.iter().copied().fold(f64::MAX, f64::min),
                bad.iter().copied().fold(0.0, f64::max),
            );
            let held: Vec<_> = r.lost.iter().filter(|l| l.held).collect();
            // Two when a picture between lost ones can be shown.
            assert!((1..=2).contains(&held.len()), "{what}");
            for span in held.iter().map(|l| l.span.unwrap()) {
                assert!(
                    span[0] >= from - 0.1 && span[1] <= to + 0.2,
                    "{what}: {span:?} is not in {from}..{to}"
                );
            }
            // Sound: each beep away from the damage at its own time.
            let heard = beeps(&out);
            for s in 0..SECONDS {
                let s = s as f64;
                if s > from - 0.6 && s < to + 0.6 {
                    continue;
                }
                assert!(
                    heard.iter().any(|b| (b - s).abs() < 0.07),
                    "{what}: no beep at {s} s in {heard:?}"
                );
            }
        }
    }
}

/// After a lost picture the recording goes on at the next full picture, marked or not, when the
/// pictures after it need no older one.
#[test]
fn the_recording_goes_on_at_a_full_picture_without_a_mark() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "a.mp4", UNMARKED, "testsrc2") else {
        return;
    };
    let healthy = make(dir.path(), "ok.mp4", UNMARKED, "testsrc").unwrap();
    let p = packets(&clip);
    let whole = pictures(&clip);
    assert_eq!(whole.len(), p.len());
    // The decoder says which full pictures have a mark. (The MP4 lists all of them as keyframes.)
    let flag = |entry: &str, value: &str| -> Vec<bool> {
        let o = Command::new(ffprobe_path().unwrap())
            .args(["-v", "error", "-select_streams", "v:0"])
            .args(["-show_entries", entry, "-of", "csv=p=0"])
            .arg(&clip)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.starts_with(value))
            .collect()
    };
    let (full, marked) = (flag("frame=pict_type", "I"), flag("frame=key_frame", "1"));
    assert_eq!((full.len(), marked.len()), (p.len(), p.len()));
    // No B pictures: decode order is display order. Three pictures before it are of its group.
    let places: Vec<usize> = (20..p.len() - 4)
        .filter(|&i| full[i] && !marked[i] && !full[i - 3..i].contains(&true))
        .take(3)
        .collect();
    assert!(!places.is_empty(), "the encoder wrote no such picture");
    for i in places {
        let broken = dir.path().join("broken.mp4");
        damage(&clip, p[i - 3].at.clone(), &broken);
        let out = dir.path().join("fixed.mp4");
        let _ = std::fs::remove_file(&out);
        let r = repair(&broken, &healthy, &out);
        let what = format!("picture {} lost: {:?}", i - 3, r.lost);
        assert_eq!(decode_errors(&out), "", "{what}");
        let got = pictures(&out);
        for (k, (m, time)) in whole.iter().enumerate() {
            let here = got.iter().find(|g| g.0 == *m);
            if (i - 3..i).contains(&k) {
                assert!(here.is_none(), "{what}: picture {k} needs the lost one");
                continue;
            }
            let Some((_, t)) = here else {
                panic!("{what}: the intact picture {k} is missing");
            };
            assert!(
                (t - time).abs() < 0.5 / FPS,
                "{what}: {k} is at {t:.3}, not {time:.3}"
            );
        }
    }
}

#[test]
fn after_a_zeroed_start_every_group_that_is_left_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec) in [("h264", H264), ("hevc", HEVC)] {
        let Some(clip) = make(dir.path(), &format!("{name}.mp4"), codec, "testsrc2") else {
            return;
        };
        let healthy = make(dir.path(), &format!("{name}-ok.mp4"), codec, "testsrc").unwrap();
        let p = packets(&clip);
        let whole: HashMap<String, f64> = pictures(&clip).into_iter().collect();
        let size = p.last().unwrap().at.end;
        for percent in [1, 2, 5, 10, 21] {
            let end = size * percent / 100;
            let broken = dir.path().join("broken.mp4");
            damage(&clip, 0..end, &broken);
            let out = dir.path().join("fixed.mp4");
            let _ = std::fs::remove_file(&out);
            let r = repair(&broken, &healthy, &out);
            let what = format!("{name}, {percent} % zeros: {:?}", r.lost);
            assert_eq!(decode_errors(&out), "", "{what}");
            let first = p.iter().position(|x| x.key && x.at.start >= end).unwrap();
            let want = p[first..]
                .iter()
                .filter(|x| x.time >= p[first].time)
                .count();
            let got = pictures(&out)
                .iter()
                .filter(|g| whole.contains_key(&g.0))
                .count();
            assert!(got >= want, "{what}: {got} of {want} pictures");
        }
    }
}

/// A healthy recording that only lost its index loses no frame to the search for damage.
#[test]
fn without_damage_nothing_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec) in [("h264", H264), ("hevc", HEVC)] {
        let Some(clip) = make(dir.path(), &format!("{name}.mp4"), codec, "testsrc2") else {
            return;
        };
        let healthy = make(dir.path(), &format!("{name}-ok.mp4"), codec, "testsrc").unwrap();
        let broken = dir.path().join("broken.mp4");
        damage(&clip, 0..0, &broken);
        let out = dir.path().join("fixed.mp4");
        let _ = std::fs::remove_file(&out);
        let r = repair(&broken, &healthy, &out);
        assert!(
            !r.lost.iter().any(|l| l.held || l.kind == LossKind::Damaged),
            "{name}: {:?}",
            r.lost
        );
        let count = |p: &Path| {
            Reference::open(p)
                .unwrap()
                .video_track()
                .unwrap()
                .sample_count
        };
        assert_eq!(count(&out), count(&clip), "{name}");
    }
}
