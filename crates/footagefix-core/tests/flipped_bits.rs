//! A few flipped bits in a file that is otherwise whole: in the pictures, and in the index. Every
//! picture they did not reach comes back at its own time, no broken one does, and the report says
//! what is missing.
//!
//! The clips are made with ffmpeg at test time (skipped when it is missing or lacks an encoder).
//! Every picture of a clip differs from the others, so a picture of the repaired file is found in
//! the whole clip by its checksum.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::ffmpeg::{ffmpeg_path, ffprobe_path};
use footagefix_core::mp4::atom::{parse_atoms, scan_top_level};
use footagefix_core::mp4::remux;
use footagefix_core::pipeline::{self, FixOptions, FixReport, FixResult, LossKind, StrategyId};

const FPS: f64 = 25.0;
const FRAMES: usize = 150;
const GROUP: usize = 25;

const H264: &[&str] = &[
    "-c:v",
    "libx264",
    "-preset",
    "veryfast",
    "-g",
    "25",
    "-sc_threshold",
    "0",
];
/// Open groups: the pictures shown just before a keyframe also need the group before it.
const HEVC: &[&str] = &[
    "-c:v",
    "libx265",
    "-preset",
    "ultrafast",
    "-x265-params",
    "log-level=error:keyint=25:min-keyint=25:scenecut=0:open-gop=1:bframes=3",
    "-tag:v",
    "hvc1",
];
const FRAGMENTS: &[&str] = &["-movflags", "frag_keyframe+empty_moov+default_base_moof"];

fn make(dir: &Path, name: &str, options: &[&[&str]]) -> Option<PathBuf> {
    let out = dir.join(name);
    let ok = Command::new(ffmpeg_path()?)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size=640x360:rate={FPS}"))
        .args(["-f", "lavfi", "-i", "sine=440:r=48000"])
        .args(["-t", &(FRAMES as f64 / FPS).to_string()])
        .args(["-vf", "noise=alls=6:allf=t", "-pix_fmt", "yuv420p"])
        .args(["-c:a", "aac", "-ac", "2"])
        .args(options.concat())
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or its encoder is missing; skipped");
    }
    ok.then_some(out)
}

/// One coded picture, in decode order: its first byte, its length, whether it is a keyframe, and when
/// it shows.
struct Packet {
    at: usize,
    len: usize,
    key: bool,
    time: f64,
}

fn packets(clip: &Path) -> Vec<Packet> {
    let o = Command::new(ffprobe_path().unwrap())
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "packet=pts_time,size,pos,flags"])
        .args(["-of", "default=nw=1:nk=0"])
        .arg(clip)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let all = |key: &str| -> Vec<String> {
        text.lines()
            .filter_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(str::to_string)
            .collect()
    };
    let (times, sizes, places, flags) = (all("pts_time"), all("size"), all("pos"), all("flags"));
    (0..times.len())
        .map(|i| Packet {
            at: places[i].parse().unwrap(),
            len: sizes[i].parse().unwrap(),
            key: flags[i].starts_with('K'),
            time: times[i].parse().unwrap(),
        })
        .collect()
}

/// Checksum and time of every picture a player shows. One thread: how a decoder hides damage then
/// does not depend on the computer.
fn pictures(clip: &Path) -> Vec<(String, f64)> {
    let o = Command::new(ffmpeg_path().unwrap())
        .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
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

/// Repairs `bytes` without a healthy clip.
fn repair(dir: &Path, clip: &Path, bytes: &[u8]) -> (FixReport, PathBuf) {
    let ext = clip.extension().unwrap().to_str().unwrap();
    let (input, out) = (
        dir.join(format!("broken.{ext}")),
        dir.join(format!("fixed.{ext}")),
    );
    std::fs::write(&input, bytes).unwrap();
    let _ = std::fs::remove_file(&out);
    let r = pipeline::fix(
        &input,
        &FixOptions {
            output: Some(out.clone()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::read(&input).unwrap(),
        bytes,
        "the input is only read"
    );
    (r, out)
}

/// Every picture of `out` is one of the recording, at its time. Returns the times of those there.
fn only_true_pictures(clip: &Path, out: &Path, what: &str) -> Vec<f64> {
    let whole: HashMap<String, f64> = pictures(clip).into_iter().collect();
    assert_eq!(whole.len(), FRAMES, "every picture differs");
    assert_eq!(decode_errors(out), "", "{what}");
    pictures(out)
        .iter()
        .map(|(sum, t)| {
            let own = whole
                .get(sum)
                .unwrap_or_else(|| panic!("{what}: the picture at {t:.3} is not in the recording"));
            assert!(
                (t - own).abs() < 0.5 / FPS,
                "{what}: {own:.3} shows at {t:.3}"
            );
            *own
        })
        .collect()
}

/// Pictures that need none of `hit`: those of a group before the first one hit, less the ones shown
/// before the keyframe when the group before is broken.
fn showable(p: &[Packet], hit: &[usize]) -> Vec<f64> {
    let mut out = Vec::new();
    let (mut broken, mut before, mut key) = (false, false, 0.0);
    for (i, x) in p.iter().enumerate() {
        if x.key {
            (before, broken, key) = (broken, false, x.time);
        }
        broken |= hit.contains(&i);
        if !broken && !(before && x.time < key) {
            out.push(x.time);
        }
    }
    out
}

fn warns_of_others(r: &FixReport) -> bool {
    (r.lost.iter()).any(|l| l.message.starts_with("Other pictures may be broken too"))
}

#[test]
fn flipped_bits_in_pictures_cost_only_what_builds_on_them() {
    let dir = tempfile::tempdir().unwrap();
    for (name, options) in [
        ("h264.mp4", vec![H264]),
        ("h264-fragments.mp4", vec![H264, FRAGMENTS]),
        ("hevc.mov", vec![HEVC]),
        ("hevc-fragments.mp4", vec![HEVC, FRAGMENTS]),
    ] {
        let Some(clip) = make(dir.path(), name, &options) else {
            continue;
        };
        let p = packets(&clip);
        let mut b = std::fs::read(&clip).unwrap();
        // The first group (its start is lost), the middle of the third, the end of the fifth.
        let hit = [3, 2 * GROUP + 12, 4 * GROUP + 20];
        for &i in &hit {
            // Three bits of one picture: a single one can leave a picture that looks right.
            for share in [4, 5, 6] {
                b[p[i].at + p[i].len * share / 10] ^= 0x10;
            }
        }
        let (r, out) = repair(dir.path(), &clip, &b);
        let what = format!("{name}: {:?} {:?}", r.summary, r.lost);
        assert_eq!(r.result, FixResult::Repaired, "{what}");
        assert_eq!(r.winner, Some(StrategyId::Salvage), "{what}");
        assert!(
            r.lost.iter().any(|l| l.kind == LossKind::Damaged && l.held),
            "{what}"
        );
        assert!(!r.lost.iter().any(|l| l.kind == LossKind::Cutoff), "{what}");
        assert!(!warns_of_others(&r), "{what}");
        let got = only_true_pictures(&clip, &out, &what);
        for t in showable(&p, &hit) {
            assert!(
                got.iter().any(|g| (g - t).abs() < 0.5 / FPS),
                "{what}: the picture at {t:.3} is missing"
            );
        }
    }
}

/// H.264 with variable-length codes. ffmpeg shows a half overwritten picture without a message, and a wrong
/// bit can leave a picture that nobody can tell from a whole one, so the report does not vouch for the rest.
#[test]
fn overwritten_pictures_are_found_with_variable_length_codes_too() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "cavlc.mp4", &[H264, &["-coder", "0"]]) else {
        return;
    };
    let p = packets(&clip);
    let mut b = std::fs::read(&clip).unwrap();
    let hit = [GROUP, 3 * GROUP + 5];
    for i in hit {
        b[p[i].at + p[i].len / 4..][..p[i].len / 2].fill(0xff);
    }
    let (r, out) = repair(dir.path(), &clip, &b);
    let what = format!("{:?} {:?}", r.summary, r.lost);
    assert_eq!(r.winner, Some(StrategyId::Salvage), "{what}");
    assert!(warns_of_others(&r), "{what}");
    let got = only_true_pictures(&clip, &out, &what);
    for t in showable(&p, &hit) {
        assert!(
            got.iter().any(|g| (g - t).abs() < 0.5 / FPS),
            "{what}: the picture at {t:.3} is missing"
        );
    }
}

/// The warning counts the pictures in the new file that nobody can vouch for, not those left out: here as many are
/// broken as are left.
#[test]
fn many_broken_pictures_do_not_silence_the_warning() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "cavlc.mp4", &[H264, &["-coder", "0"]]) else {
        return;
    };
    let p = packets(&clip);
    let mut b = std::fs::read(&clip).unwrap();
    let hit: Vec<usize> = (0..FRAMES).filter(|i| i / GROUP % 2 == 1).collect();
    for &i in &hit {
        b[p[i].at + p[i].len / 4..][..p[i].len / 2].fill(0xff);
    }
    let (r, out) = repair(dir.path(), &clip, &b);
    let what = format!("{:?} {:?}", r.summary, r.lost);
    assert_eq!(r.winner, Some(StrategyId::Salvage), "{what}");
    assert!(warns_of_others(&r), "{what}");
    assert_eq!(
        only_true_pictures(&clip, &out, &what).len(),
        showable(&p, &hit).len(),
        "{what}"
    );
}

/// The times in the fragments of a camera's file can start anywhere; the index built from them starts at 0.
#[test]
fn fragments_that_start_late_lose_no_more_than_others() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "late.mp4", &[H264, FRAGMENTS]) else {
        return;
    };
    let p = packets(&clip);
    let mut b = std::fs::read(&clip).unwrap();
    let moov = at(&b, b"moov", 0);
    let clocks: Vec<u64> = (0..2)
        .map(|t| {
            let i = moov + at(&b[moov..], b"mdhd", t) + 12;
            u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as u64
        })
        .collect();
    let places: Vec<usize> = (0..b.len() - 4)
        .filter(|&i| &b[i..i + 4] == b"tfdt")
        .collect();
    assert!(places.len() >= 2 * FRAMES / GROUP);
    for i in places {
        // The track number stands in the `tfhd` box in front of it.
        let head = (0..i).rev().find(|&k| &b[k..k + 4] == b"tfhd").unwrap();
        let track = u32::from_be_bytes(b[head + 8..head + 12].try_into().unwrap()) as usize;
        assert_eq!(b[i + 4], 1, "64-bit times");
        let time = u64::from_be_bytes(b[i + 8..i + 16].try_into().unwrap());
        b[i + 8..i + 16].copy_from_slice(&(time + 10 * clocks[track - 1]).to_be_bytes());
    }
    let hit = [2 * GROUP + 20];
    for share in [4, 5, 6] {
        b[p[hit[0]].at + p[hit[0]].len * share / 10] ^= 0x10;
    }
    let (r, out) = repair(dir.path(), &clip, &b);
    let what = format!("{:?} {:?}", r.summary, r.lost);
    assert_eq!(r.winner, Some(StrategyId::Salvage), "{what}");
    let got = only_true_pictures(&clip, &out, &what);
    for t in showable(&p, &hit) {
        assert!(
            got.iter().any(|g| (g - t).abs() < 0.5 / FPS),
            "{what}: the picture at {t:.3} is missing"
        );
    }
}

/// Each fragment has a small index of its own. A wrong time there is contradicted by the next fragment, and the
/// samples of a header fill the media behind it, which shows the bit that is wrong.
#[test]
fn a_flipped_bit_in_the_index_of_a_fragment_costs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "h264-fragments.mp4", &[H264, FRAGMENTS]) else {
        return;
    };
    let p = packets(&clip);
    let b = std::fs::read(&clip).unwrap();
    // The boxes of the picture track in a fragment, which comes first there.
    let place = |fragment: usize, kind: &[u8; 4]| {
        let moof = at(&b, b"moof", fragment);
        moof + at(&b[moof..], kind, 0)
    };
    let last = FRAMES / GROUP - 1;
    for (case, flip, bit, kept) in [
        ("the time of the third", place(2, b"tfdt") + 6, 0x02, FRAMES),
        (
            "the time of the last",
            place(last, b"tfdt") + 6,
            0x02,
            FRAMES,
        ),
        ("the time of the first", place(0, b"tfdt") + 6, 0x02, FRAMES),
        ("a count", place(3, b"trun") + 6, 0x08, FRAMES),
        ("a length", place(3, b"traf") - 6, 0x01, FRAMES),
        (
            "a count in the last",
            place(last, b"trun") + 6,
            0x08,
            FRAMES,
        ),
        ("a length in the first", place(0, b"traf") - 6, 0x80, FRAMES),
        ("a name", place(2, b"trun") - 2, 0x04, FRAMES),
    ] {
        let mut c = b.clone();
        c[flip] ^= bit;
        // A broken picture as well, near the end of its group.
        let hit = GROUP + 20;
        for share in [4, 5, 6] {
            c[p[hit].at + p[hit].len * share / 10] ^= 0x10;
        }
        let (r, out) = repair(dir.path(), &clip, &c);
        let what = format!("{case}: {:?} {:?}", r.summary, r.lost);
        assert_eq!(r.winner, Some(StrategyId::Salvage), "{what}");
        let got = only_true_pictures(&clip, &out, &what).len();
        assert!(got + 5 >= kept, "{got} pictures, {what}");
    }
}

/// The length of a box leads to the next one. When it is wrong, the fragments behind it are still there.
#[test]
fn a_wrong_length_in_front_of_a_fragment_hides_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "h264-fragments.mp4", &[H264, FRAGMENTS]) else {
        return;
    };
    let b = std::fs::read(&clip).unwrap();
    for (case, kind, byte, bit) in [
        ("media past the end", b"mdat", 0, 0x01),
        ("a header past the end", b"moof", 0, 0x40),
        ("media over the next ones", b"mdat", 1, 0x04),
        ("media too short", b"mdat", 2, 0),
    ] {
        let mut c = b.clone();
        let place = at(&b, kind, 2) - 8 + byte;
        // The third byte loses its highest bit.
        c[place] ^= if bit == 0 {
            0x80 >> c[place].leading_zeros()
        } else {
            bit
        };
        let (r, out) = repair(dir.path(), &clip, &c);
        let what = format!("{case}: {:?} {:?}", r.summary, r.lost);
        assert_eq!(r.result, FixResult::Repaired, "{what}");
        assert!(r.lost.is_empty(), "{what}");
        assert_eq!(
            only_true_pictures(&clip, &out, &what).len(),
            FRAMES,
            "{what}"
        );
    }
}

/// A picture can claim that nothing builds on it (`nal_ref_idc` 0) because that very bit is flipped.
#[test]
fn a_broken_picture_is_not_believed_about_what_builds_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "h264.mp4", &[H264]) else {
        return;
    };
    let p = packets(&clip);
    let mut b = std::fs::read(&clip).unwrap();
    let i = (2 * GROUP + 5..3 * GROUP)
        .find(|&i| b[p[i].at + 4] == 0x41)
        .unwrap();
    b[p[i].at + 4] = 0x01;
    let (r, out) = repair(dir.path(), &clip, &b);
    let what = format!("{:?} {:?}", r.summary, r.lost);
    assert_eq!(r.winner, Some(StrategyId::Salvage), "{what}");
    let got = only_true_pictures(&clip, &out, &what);
    assert_eq!(got.len(), showable(&p, &[i]).len(), "{what}");
}

/// The recording `main`, and a small preview of it in a second track.
fn with_preview(dir: &Path, main: &Path, options: &[&str]) -> PathBuf {
    let both = dir.join("both.mp4");
    let made = Command::new(ffmpeg_path().unwrap())
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(main)
        .args(["-map", "0:v", "-map", "0:v", "-c:v:0", "copy"])
        .args(["-c:v:1", "libx264", "-s:v:1", "160x90", "-g:v:1", "25"])
        .args(["-pix_fmt", "yuv420p"])
        .args(options)
        .arg(&both)
        .status()
        .unwrap();
    assert!(made.success());
    both
}

/// A second video track (a camera's small preview) is whole. It says nothing about the first one, in which
/// one picture is none that a check can read.
#[test]
fn a_whole_preview_track_does_not_vouch_for_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let Some(main) = make(dir.path(), "main.mp4", &[HEVC, &["-an"]]) else {
        return;
    };
    let both = with_preview(dir.path(), &main, &["-tag:v:0", "hvc1"]);
    let mut b = std::fs::read(&both).unwrap();
    let whole = |b: &[u8]| {
        let (r, _) = repair(dir.path(), &both, b);
        assert_eq!(r.result, FixResult::NothingToRepair, "{:?}", r.summary);
        r.diagnosis.unwrap().decode.whole_file.unwrap()
    };
    let w = whole(&b);
    assert!(!w.hides_damage, "both were read: {w:?}");
    // A picture nobody refers to, under the name of something that is no picture: no check can judge it, and
    // the decoder passes over it.
    let p = packets(&both);
    let i = (GROUP..FRAMES).find(|&i| b[p[i].at + 4] == 0).unwrap();
    b[p[i].at + 4] = 62 << 1;
    let w = whole(&b);
    assert!(w.hides_damage, "{w:?}");
}

/// Which pictures go with a broken one: those that build on it, in every video track.
#[test]
fn what_builds_on_a_broken_picture_goes_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let Some(main) = make(dir.path(), "main.mp4", &[H264, &["-an"]]) else {
        return;
    };
    let both = with_preview(dir.path(), &main, &[]);
    let p = packets(&both);
    let mut b = std::fs::read(&both).unwrap();
    // How many pictures of each track go with picture `i` of track `track`.
    let lost = |b: &[u8], track: u32, i: usize| -> usize {
        let boxes = scan_top_level(b).unwrap();
        let m = boxes.iter().find(|x| x.kind.0 == *b"moov").unwrap();
        let moov = &b[m.offset as usize..(m.offset + m.size) as usize];
        let moov = parse_atoms(moov).unwrap().swap_remove(0);
        let plan =
            remux::plan_remux_dropping(b, None, &moov, b.len() as u64, &[(track, vec![i as u32])])
                .unwrap();
        let k = plan.kept.iter().find(|k| k.0 == track).unwrap();
        k.3 - k.2
    };
    let group = 2 * GROUP..3 * GROUP;
    let of = |b: &[u8], head: u8| group.clone().find(|&i| b[p[i].at + 4] == head).unwrap();
    // Nothing refers to this one: it goes alone.
    let between = of(&b, 0x01);
    assert_eq!(lost(&b, 1, between), 1);
    let i = of(&b, 0x41);
    let rest = 3 * GROUP - i;
    assert!(lost(&b, 1, i) >= rest);
    // It says that nothing refers to it, because that very bit is flipped.
    b[p[i].at + 4] = 0x01;
    assert!(lost(&b, 1, i) >= rest, "the flipped bit is believed");
    assert!(lost(&b, 2, 2 * GROUP + 1) >= GROUP - 1, "the preview");
}

fn at(b: &[u8], kind: &[u8; 4], nth: usize) -> usize {
    (0..b.len() - 4)
        .filter(|&i| &b[i..i + 4] == kind)
        .nth(nth)
        .unwrap()
        + 4
}

#[test]
fn flipped_bits_in_the_index_are_corrected() {
    let dir = tempfile::tempdir().unwrap();
    for (name, options) in [("h264.mov", H264), ("hevc.mp4", HEVC)] {
        let Some(clip) = make(dir.path(), name, &[options]) else {
            continue;
        };
        let b = std::fs::read(&clip).unwrap();
        // The index lies behind the media, which can hold any four bytes.
        let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
        let place = |kind: &[u8; 4], nth, more: usize| moov + at(&b[moov..], kind, nth) + more;
        let settings: &[u8; 4] = if name.starts_with("h264") {
            b"avcC"
        } else {
            b"hvcC"
        };
        let cases: [(&str, Vec<(usize, u8)>); 7] = [
            (
                "a place in the file",
                vec![(place(b"stco", 0, 8 + 4 * 11 + 2), 0x20)],
            ),
            (
                "the size of a picture",
                vec![(place(b"stsz", 0, 12 + 4 * 11 + 2), 0x08)],
            ),
            (
                "the length of a box",
                vec![(place(b"stts", 0, 0) - 5, 0x40)],
            ),
            ("the name of a box", vec![(place(b"stsc", 0, 0) - 2, 0x04)]),
            (
                "the movie's rotation",
                vec![(place(b"mvhd", 0, 36 + 13), 0x10)],
            ),
            (
                "the decoder settings",
                vec![(
                    place(settings, 0, if name.starts_with("h264") { 15 } else { 60 }),
                    0x08,
                )],
            ),
            (
                "three at once",
                vec![
                    (place(b"stco", 0, 8 + 4 * 40 + 1), 0x02),
                    (place(b"stsz", 1, 12 + 4 * 60 + 3), 0x10),
                    (place(b"mdhd", 0, 14), 0x01),
                ],
            ),
        ];
        for (case, flips) in cases {
            let mut broken = b.clone();
            for (i, bit) in flips {
                broken[i] ^= bit;
            }
            let (r, out) = repair(dir.path(), &clip, &broken);
            let what = format!("{name}, {case}: {:?} {:?}", r.summary, r.lost);
            assert_eq!(r.result, FixResult::Repaired, "{what}");
            assert!(r.lost.is_empty(), "{what}");
            assert_eq!(
                only_true_pictures(&clip, &out, &what).len(),
                FRAMES,
                "{what}"
            );
        }
    }
}

/// A short clip has one keyframe. When it does not decode, it can be broken itself; the pictures behind it tell.
#[test]
fn a_clip_with_one_keyframe_gets_its_settings_back() {
    let dir = tempfile::tempdir().unwrap();
    let long = ["-g", "600", "-x265-params", "log-level=error:keyint=600"];
    for (name, options, settings, byte) in [
        ("h264.mp4", H264, b"avcC", 15),
        ("hevc.mp4", HEVC, b"hvcC", 60),
    ] {
        let Some(clip) = make(dir.path(), name, &[options, &long]) else {
            continue;
        };
        let mut b = std::fs::read(&clip).unwrap();
        assert_eq!(packets(&clip).iter().filter(|p| p.key).count(), 1);
        let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
        let i = moov + at(&b[moov..], settings, 0) + byte;
        b[i] ^= 0x08;
        let (r, out) = repair(dir.path(), &clip, &b);
        let what = format!("{name}: {:?} {:?}", r.summary, r.lost);
        assert_eq!(r.result, FixResult::Repaired, "{what}");
        assert_eq!(
            only_true_pictures(&clip, &out, &what).len(),
            FRAMES,
            "{what}"
        );
    }
}

/// Settings with more than one wrong bit are not found. The pictures can be whole, and the report must not say that
/// they are damaged.
#[test]
fn settings_nobody_can_correct_are_named() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "h264.mp4", &[H264]) else {
        return;
    };
    let mut b = std::fs::read(&clip).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    let i = moov + at(&b[moov..], b"avcC", 0) + 15;
    b[i] ^= 0x08;
    b[i + 1] ^= 0x42;
    b[i + 2] ^= 0x24;
    let (r, _) = repair(dir.path(), &clip, &b);
    let text = format!("{:?}", r.summary);
    assert_eq!(r.result, FixResult::Failed, "{text}");
    assert!(!text.contains("every video frame"), "{text}");
    assert!(text.contains("the decoder settings in its index"), "{text}");
}

/// Of a file above 2 GB only parts are decoded, and the report says so.
#[cfg(unix)]
#[test]
fn a_large_file_is_not_called_fully_checked() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "h264.mp4", &[H264, &["-af", "atrim=0:5"]]) else {
        return;
    };
    let mut b = std::fs::read(&clip).unwrap();
    // The sound ends before the picture, so the new file is not called complete and a second look would be next.
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    let size = moov + at(&b[moov..], b"stsz", 0) + 12 + 4 * 70 + 2;
    b[size] ^= 0x08;
    let room = 2_100_000_000u32;
    b.extend(room.to_be_bytes());
    b.extend(b"free");
    let size = b.len() as u64 - 8 + room as u64;
    let input = dir.path().join("large.mp4");
    std::fs::write(&input, &b).unwrap();
    // A hole: it takes no room on the disk.
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&input)
        .unwrap();
    f.set_len(size).unwrap();
    let r = pipeline::fix(
        &input,
        &FixOptions {
            output: Some(dir.path().join("fixed.mp4")),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.winner, Some(StrategyId::Remux), "{:?}", r.summary);
    let why = (r.attempts.iter())
        .find(|a| a.strategy == StrategyId::Salvage)
        .map(|a| format!("{:?}", a.state))
        .unwrap();
    assert!(why.contains("only parts of it were decoded"), "{why}");
}

/// The index hides that a picture is broken too: the file with the corrected index alone would show it,
/// and no decoder says a word.
#[test]
fn damage_in_the_index_does_not_hide_damage_in_a_picture() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make(dir.path(), "h264.mov", &[H264]) else {
        return;
    };
    let p = packets(&clip);
    let mut b = std::fs::read(&clip).unwrap();
    // The smallest picture: one shown between two others, which nothing builds on.
    let small = (0..p.len()).min_by_key(|&i| p[i].len).unwrap();
    b[p[small].at + p[small].len / 2] ^= 0x10;
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    let size = moov + at(&b[moov..], b"stsz", 0) + 12 + 4 * 70 + 2;
    b[size] ^= 0x08;
    let (r, out) = repair(dir.path(), &clip, &b);
    let what = format!("{:?} {:?}", r.summary, r.lost);
    assert_eq!(r.winner, Some(StrategyId::Salvage), "{what}");
    assert!(
        r.lost.iter().any(|l| l.kind == LossKind::Damaged && l.held),
        "{what}"
    );
    let got = only_true_pictures(&clip, &out, &what);
    assert!(!got.iter().any(|t| (t - p[small].time).abs() < 0.5 / FPS));
    assert!(
        got.len() >= FRAMES - GROUP,
        "{} pictures, {what}",
        got.len()
    );
}

#[test]
fn a_whole_file_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    for (name, options) in [
        ("h264.mp4", vec![H264]),
        ("hevc.mov", vec![HEVC]),
        ("hevc-fragments.mp4", vec![HEVC, FRAGMENTS]),
    ] {
        let Some(clip) = make(dir.path(), name, &options) else {
            continue;
        };
        let (r, _) = repair(dir.path(), &clip, &std::fs::read(&clip).unwrap());
        assert_eq!(
            r.result,
            FixResult::NothingToRepair,
            "{name}: {:?}",
            r.summary
        );
        let whole = r.diagnosis.unwrap().decode.whole_file.unwrap();
        assert!(whole.proves_healthy(), "{name}: {whole:?}");
    }
}
