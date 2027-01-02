//! Recordings whose first bytes are empty or overwritten, as a failed copy or a card fault leaves
//! them. Every container must be recognized from what is behind the damage and repaired, and the
//! result is compared with the healthy original picture by picture (`common/streams.rs`). Files that
//! only look alike must not be called recordings. The media is made with ffmpeg at test time;
//! without ffmpeg, or without an encoder, a test is skipped.

#[path = "common/streams.rs"]
mod streams;

use std::path::{Path, PathBuf};

use footagefix_core::diagnose::{self, VerdictKind};
use footagefix_core::pipeline::{self, FixOptions, FixReport, FixResult};
use footagefix_core::repair::ReferenceSource;
use streams::{Expect, Rng, check, copy, make, make_long};

/// Bytes lost at the start: a common size of a write to a card.
const LOST: usize = 64 << 10;

/// Which healthy file a repair may use.
#[derive(Clone, Copy, PartialEq)]
enum Clip {
    /// None: the file alone is enough.
    No,
    /// One from the same program. Without it the report must ask for one.
    Needed,
}

const X264: [&str; 9] = [
    "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-b:v", "4M", "-g",
];
const FRAGMENTS: [&str; 2] = ["-movflags", "frag_keyframe+empty_moov+default_base_moof"];

fn with<'a>(parts: &[&[&'a str]]) -> Vec<&'a str> {
    parts.concat()
}

/// The file with its start gone: once zeros, once other data.
fn damaged(whole: &[u8]) -> [(&'static str, Vec<u8>); 2] {
    let mut zeros = whole.to_vec();
    zeros[..LOST].fill(0);
    let mut other = whole.to_vec();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    other[..LOST].copy_from_slice(&rng.bytes(LOST));
    [("zeros", zeros), ("other_data", other)]
}

fn fix(dir: &Path, name: &str, bytes: &[u8], reference: ReferenceSource) -> FixReport {
    let work = dir.join(name.replace('.', "_"));
    std::fs::create_dir_all(&work).unwrap();
    let input = work.join(name);
    std::fs::write(&input, bytes).unwrap();
    let options = FixOptions {
        out_dir: Some(work),
        overwrite: true,
        reference: Some(reference),
        ..Default::default()
    };
    let r = pipeline::fix(&input, &options, &mut |_| {}).unwrap();
    assert_eq!(std::fs::read(&input).unwrap(), bytes, "the input changed");
    r
}

/// Makes `name`, removes its start and repairs it.
fn run(name: &str, args: &[&str], clip: Clip, least: f64) {
    let dir = tempfile::tempdir().unwrap();
    let Some(original) = make(dir.path(), name, "640x360", "30", args) else {
        return;
    };
    let healthy = make_long(
        dir.path(),
        &format!("clip-{name}"),
        "640x360",
        "30",
        args,
        3,
    )
    .unwrap();
    let expect = Expect {
        pictures: least,
        // Opus needs a few packets until it sounds as before.
        sound: if name.contains("opus") { 0.9 } else { 0.95 },
        slack: 60,
        ..Expect::default()
    };
    // The same recording with its start in place is healthy.
    let d = diagnose::diagnose(&original).unwrap();
    assert!(d.is_healthy(), "{name}: {:#?}", d.verdict);
    let index = d.mp4.as_ref().and_then(|m| m.data_check.as_ref());
    assert!(index.is_none_or(|c| !c.is_damaged()), "{name}: {index:#?}");
    run_on(&original, &original, &healthy, clip, expect);
}

/// Removes the start of `file`, repairs it and compares with `original`, which holds the same
/// streams. `expect.pictures` is the share that must come back: all but those that build on a lost one.
fn run_on(file: &Path, original: &Path, healthy: &Path, clip: Clip, expect: Expect) {
    let dir = file.parent().unwrap();
    let name = file.file_name().unwrap().to_str().unwrap();
    for (damage, bytes) in damaged(&std::fs::read(file).unwrap()) {
        let what = format!("{name}, {damage}");
        let input = format!("{damage}-{name}");
        if clip == Clip::Needed && damage == "zeros" {
            // Nothing in the file says how to decode it. It must say so, and write nothing wrong.
            let r = fix(dir, &input, &bytes, ReferenceSource::Builtin);
            assert_eq!(r.result, FixResult::Failed, "{what}: {:#?}", r.summary);
            let d = r.diagnosis.as_ref().unwrap();
            assert_eq!(d.verdict.kind, VerdictKind::MissingIndex, "{what}");
        }
        let reference = match clip {
            Clip::No => ReferenceSource::Builtin,
            Clip::Needed => ReferenceSource::File(healthy.to_path_buf()),
        };
        let r = fix(dir, &input, &bytes, reference);
        let share = check(&what, original, &r, expect);
        println!("{what}: {:.1} % of the pictures", share * 100.0);
        // The report says that the beginning is missing, and does not overstate it.
        let start: f64 = (r.lost.iter())
            .filter(|l| !l.audio_only)
            .filter_map(|l| l.seconds)
            .sum();
        let gone = (1.0 - share) * streams::SECONDS as f64;
        assert!(!r.lost.is_empty(), "{what}: nothing reported lost");
        assert!(
            (start - gone).abs() < 0.15,
            "{what}: {start} s reported, {gone} s missing: {:#?}",
            r.lost
        );
    }
}

/// A plain recording, and the same streams as a fragmented one.
fn fragmented(dir: &Path, name: &str, seconds: u32, b: &str) -> Option<(PathBuf, PathBuf)> {
    let a = with(&[&X264, &["30", "-bf", b, "-c:a", "aac"]]);
    let plain = make_long(dir, &format!("plain-{name}"), "640x360", "30", &a, seconds)?;
    let pieces = dir.join(name);
    assert!(copy(&plain, &pieces, &FRAGMENTS));
    Some((plain, pieces))
}

/// What a repaired fragmented recording must give back.
fn of_fragments(pictures: f64) -> Expect {
    Expect {
        pictures,
        sound: 0.95,
        slack: 60,
        ..Expect::default()
    }
}

#[test]
fn mov_with_prores() {
    let a = ["-c:v", "prores_ks", "-profile:v", "1", "-c:a", "pcm_s16le"];
    run("a.mov", &a, Clip::No, 0.98);
}

#[test]
fn mp4_with_av1() {
    let a = [
        "-c:v",
        "libsvtav1",
        "-preset",
        "10",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "3M",
        "-g",
        "30",
        "-c:a",
        "aac",
    ];
    run("a.mp4", &a, Clip::No, 0.82);
}

#[test]
fn mp4_with_vp9() {
    let a = [
        "-c:v",
        "libvpx-vp9",
        "-deadline",
        "realtime",
        "-cpu-used",
        "8",
        "-b:v",
        "3M",
        "-g",
        "30",
        "-c:a",
        "aac",
    ];
    run("v.mp4", &a, Clip::No, 0.82);
}

#[test]
fn fragmented_mp4() {
    let dir = tempfile::tempdir().unwrap();
    let Some((plain, pieces)) = fragmented(dir.path(), "f.mp4", streams::SECONDS, "2") else {
        return;
    };
    let clip = fragmented(dir.path(), "clip.mp4", 3, "2").unwrap().1;
    run_on(&pieces, &plain, &clip, Clip::Needed, of_fragments(0.82));
}

#[test]
fn mkv_with_h264() {
    let a = with(&[&X264, &["30", "-c:a", "aac"]]);
    run("a.mkv", &a, Clip::Needed, 0.82);
    let a = with(&[&X264, &["30", "-c:a", "pcm_s16le"]]);
    run("p.mkv", &a, Clip::Needed, 0.82);
}

#[test]
fn mkv_with_av1() {
    let a = [
        "-c:v",
        "libsvtav1",
        "-preset",
        "10",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "3M",
        "-g",
        "30",
        "-c:a",
        "libopus",
    ];
    run("opus.mkv", &a, Clip::No, 0.82);
}

#[test]
fn webm_with_vp9() {
    let a = [
        "-c:v",
        "libvpx-vp9",
        "-deadline",
        "realtime",
        "-cpu-used",
        "8",
        "-b:v",
        "3M",
        "-g",
        "30",
        "-c:a",
        "libopus",
    ];
    run("opus.webm", &a, Clip::No, 0.82);
}

#[test]
fn avi() {
    let a = with(&[&X264, &["30", "-bf", "0", "-c:a", "pcm_s16le"]]);
    run("h.avi", &a, Clip::No, 0.82);
    let a = [
        "-c:v",
        "mjpeg",
        "-pix_fmt",
        "yuvj420p",
        "-q:v",
        "4",
        "-c:a",
        "pcm_s16le",
    ];
    run("m.avi", &a, Clip::No, 0.98);
}

/// The index of a fragmented recording is spread over the file. Losing the first piece alone, with
/// every picture still there, is the same case. No B-frames: with them ffmpeg puts a pause behind the
/// first sound packet, and [`streams::sound`] does not see pauses.
#[test]
fn fragmented_mp4_without_its_first_index() {
    let dir = tempfile::tempdir().unwrap();
    let Some((_, pieces)) = fragmented(dir.path(), "f.mp4", streams::SECONDS, "0") else {
        return;
    };
    let clip = fragmented(dir.path(), "clip.mp4", 3, "0").unwrap().1;
    let mut bytes = std::fs::read(&pieces).unwrap();
    let moov = memchr::memmem::find(&bytes, b"moov").unwrap();
    bytes[moov..moov + 4].copy_from_slice(b"free");
    let r = fix(dir.path(), "x.mp4", &bytes, ReferenceSource::File(clip));
    check("no first index", &pieces, &r, of_fragments(0.999));
    // Settings of another program must not make a broken film out of it.
    let r = fix(dir.path(), "y.mp4", &bytes, ReferenceSource::Builtin);
    assert_eq!(r.result, FixResult::Failed, "{:#?}", r.summary);
}

/// Only the header is gone, and the first keyframe is stored before pictures that are shown before it.
/// Some cameras start like that. Nothing of the recording is lost, so nothing may be left out.
#[test]
fn a_lost_header_alone_costs_no_picture() {
    let dir = tempfile::tempdir().unwrap();
    let a = with(&[
        &X264,
        &[
            "30",
            "-bf",
            "2",
            "-x264-params",
            "open-gop=1:scenecut=0",
            "-an",
        ],
    ]);
    let Some(long) = make(dir.path(), "long.mov", "640x360", "30", &a) else {
        return;
    };
    // From the third keyframe on.
    let cut = dir.path().join("cut.mov");
    assert!(copy(&long, &cut, &["-ss", "1.5"]));
    let packets = |p: &Path| {
        let o = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-ignore_editlist", "1", "-of", "csv=p=0"])
            .args(["-select_streams", "v", "-show_entries", "packet=pts,size"])
            .arg(p)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        let number = |l: &str, i: usize| l.split(',').nth(i).and_then(|x| x.parse::<i64>().ok());
        text.lines()
            .filter_map(|l| Some((number(l, 0)?, number(l, 1)?)))
            .collect::<Vec<_>>()
    };
    let before = packets(&cut);
    assert!(
        before[1].0 < before[0].0,
        "no picture is shown before the first"
    );
    let mut bytes = std::fs::read(&cut).unwrap();
    let data = memchr::memmem::find(&bytes, b"mdat").unwrap() + 4;
    bytes[..data].fill(0);
    let r = fix(dir.path(), "x.mov", &bytes, ReferenceSource::Builtin);
    let after = packets(r.output.as_ref().unwrap());
    let sizes = |v: &[(i64, i64)]| v.iter().map(|p| p.1).collect::<Vec<_>>();
    assert_eq!(sizes(&before), sizes(&after), "{:#?}", r.summary);
}

/// Without an index only the pictures themselves say that some are missing before them.
#[test]
fn a_lost_start_without_an_index_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let a = [
        "-c:v",
        "libsvtav1",
        "-preset",
        "10",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "40M",
        "-g",
        "60",
        "-an",
    ];
    let Some(original) = make(dir.path(), "a.mp4", "1280x720", "30", &a) else {
        return;
    };
    let mut bytes = std::fs::read(&original).unwrap();
    bytes.truncate(memchr::memmem::rfind(&bytes, b"moov").unwrap() - 4);
    bytes[..LOST].fill(0);
    let r = fix(dir.path(), "x.mp4", &bytes, ReferenceSource::Builtin);
    let share = check(
        "no index",
        &original,
        &r,
        Expect {
            pictures: 0.6,
            ..Expect::default()
        },
    );
    let lost: f64 = r.lost.iter().filter_map(|l| l.seconds).sum();
    println!("{share} {lost} {} MB {:#?}", bytes.len() >> 20, r.lost);
    let gone = (1.0 - share) * streams::SECONDS as f64;
    assert!(
        share < 0.9 && (lost - gone).abs() < 1.0,
        "{lost} {gone} {:#?}",
        r.lost
    );
}

const SVT: [&str; 10] = [
    "-c:v",
    "libsvtav1",
    "-preset",
    "10",
    "-pix_fmt",
    "yuv420p",
    "-b:v",
    "3M",
    "-g",
    "30",
];
const VP9: [&str; 9] = [
    "-c:v",
    "libvpx-vp9",
    "-deadline",
    "realtime",
    "-cpu-used",
    "8",
    "-b:v",
    "3M",
    "-g",
];

/// A file whose pieces have half a second of sound in a row, with one index at the end: 24 packets of
/// sound between the pictures. A packet of sound does not show whether it was overwritten.
#[test]
fn mp4_with_long_rows_of_sound() {
    use footagefix_core::mp4::flatten;
    let dir = tempfile::tempdir().unwrap();
    let a = with(&[
        &SVT,
        &["-c:a", "aac", "-movflags"],
        &["empty_moov+default_base_moof", "-frag_duration", "500000"],
    ]);
    let Some(pieces) = make(dir.path(), "pieces.mp4", "640x360", "30", &a) else {
        return;
    };
    let mut bytes = std::fs::read(&pieces).unwrap();
    let boxes = flatten::all_boxes(&bytes).unwrap();
    let at = boxes.iter().find(|b| b.kind.0 == *b"moov").unwrap();
    let (from, to) = (at.offset as usize, (at.offset + at.size) as usize);
    let moov = footagefix_core::mp4::atom::parse_atoms(&bytes[from..to]).unwrap();
    let index = flatten::flatten(&bytes, &moov[0], &boxes).unwrap().moov;
    // The pieces become one stretch of media.
    bytes[from..from + 4].copy_from_slice(&1u32.to_be_bytes());
    bytes[from + 4..from + 8].copy_from_slice(b"mdat");
    let rest = (bytes.len() - from) as u64;
    bytes[from + 8..from + 16].copy_from_slice(&rest.to_be_bytes());
    bytes.extend(index.to_bytes());
    let original = dir.path().join("rows.mp4");
    std::fs::write(&original, &bytes).unwrap();
    assert!(diagnose::diagnose(&original).unwrap().is_healthy());
    bytes[..180_000].copy_from_slice(&Rng(9).bytes(180_000));
    let r = fix(dir.path(), "x.mp4", &bytes, ReferenceSource::Builtin);
    // The first picture of the original lasts half a frame longer, and [`check`] counts whole ones.
    let e = Expect {
        slack: 600,
        ..of_fragments(0.8)
    };
    check("rows of sound", &original, &r, e);
}

/// Takes the length of a sample out of every fragment, so that only the first index has it, as many
/// programs for streaming write it.
fn without_lengths(b: &[u8]) -> Vec<u8> {
    let be = |b: &[u8], i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap());
    // The boxes in `b`, headers included.
    let boxes = |b: &[u8]| {
        let (mut out, mut at) = (Vec::new(), 0);
        while at + 8 <= b.len() {
            let n = be(b, at) as usize;
            out.push(b[at..at + n].to_vec());
            at += n;
        }
        out
    };
    let sized = |mut b: Vec<u8>| {
        let n = b.len() as u32;
        b[..4].copy_from_slice(&n.to_be_bytes());
        b
    };
    let mut out = Vec::new();
    for moof in boxes(b) {
        if &moof[4..8] != b"moof" {
            out.extend(moof);
            continue;
        }
        let parts = boxes(&moof[8..]);
        let less = 4 * parts.iter().filter(|p| &p[4..8] == b"traf").count() as i32;
        let mut new = moof[..8].to_vec();
        for part in parts {
            if &part[4..8] != b"traf" {
                new.extend(part);
                continue;
            }
            let mut traf = part[..8].to_vec();
            for mut x in boxes(&part[8..]) {
                match &x[4..8] {
                    b"tfhd" => {
                        assert_eq!(x[11] & 0x0b, 8, "another layout");
                        x[11] &= !8;
                        x.drain(16..20);
                        x = sized(x);
                    }
                    b"trun" => {
                        assert_eq!(x[11] & 1, 1, "another layout");
                        // The media is that much closer.
                        let at = be(&x, 16) as i32 - less;
                        x[16..20].copy_from_slice(&at.to_be_bytes());
                    }
                    _ => {}
                }
                traf.extend(x);
            }
            new.extend(sized(traf));
        }
        out.extend(sized(new));
    }
    out
}

#[test]
fn fragments_that_do_not_say_how_long_a_sample_is() {
    let dir = tempfile::tempdir().unwrap();
    let Some((_, pieces)) = fragmented(dir.path(), "f.mp4", streams::SECONDS, "0") else {
        return;
    };
    // The clip has another clock than the recording.
    let clip = dir.path().join("clip.mp4");
    let other = with(&[&FRAGMENTS, &["-video_track_timescale", "30000"]]);
    assert!(copy(
        &fragmented(dir.path(), "c.mp4", 3, "0").unwrap().0,
        &clip,
        &other
    ));
    let mut bytes = without_lengths(&std::fs::read(&pieces).unwrap());
    let moof = memchr::memmem::find(&bytes, b"moof").unwrap() - 4;
    bytes[..moof].fill(0);
    let r = fix(dir.path(), "x.mp4", &bytes, ReferenceSource::File(clip));
    check("no lengths", &pieces, &r, of_fragments(0.999));
}

/// The first fragment is whole, and nothing in its codec shows whether it is.
#[test]
fn fragments_behind_a_lost_first_index_are_all_kept() {
    let dir = tempfile::tempdir().unwrap();
    let a = with(&[&VP9, &["30", "-c:a", "aac"], &FRAGMENTS]);
    let Some(pieces) = make(dir.path(), "v.mp4", "640x360", "30", &a) else {
        return;
    };
    let clip = make_long(dir.path(), "clip.mp4", "640x360", "30", &a, 3).unwrap();
    let whole = std::fs::read(&pieces).unwrap();
    let moof = memchr::memmem::find(&whole, b"moof").unwrap() - 4;
    for (name, lost) in [
        ("zeros.mp4", vec![0; moof]),
        ("other.mp4", Rng(3).bytes(moof)),
    ] {
        let bytes = [&lost[..], &whole[moof..]].concat();
        let r = fix(
            dir.path(),
            name,
            &bytes,
            ReferenceSource::File(clip.clone()),
        );
        check(name, &pieces, &r, of_fragments(0.999));
    }
}

/// Nothing of the recording is lost with the description alone, and the report must not say so.
#[test]
fn a_lost_description_alone_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let a = with(&[&VP9, &["30", "-c:a", "libopus"]]);
    let Some(original) = make(dir.path(), "a.mkv", "640x360", "30", &a) else {
        return;
    };
    let mut bytes = std::fs::read(&original).unwrap();
    let cluster = memchr::memmem::find(&bytes, &[0x1f, 0x43, 0xb6, 0x75]).unwrap();
    bytes[..cluster].fill(0);
    let r = fix(dir.path(), "x.mkv", &bytes, ReferenceSource::Builtin);
    let all = Expect {
        sound: 0.9,
        ..of_fragments(0.999)
    };
    check("description", &original, &r, all);
    assert!(r.lost.is_empty(), "{:#?}", r.lost);
}

/// The first keyframe behind the lost start is a thousand packets away.
#[test]
fn a_keyframe_far_behind_the_lost_start() {
    let dir = tempfile::tempdir().unwrap();
    let far = |name: &str, a: &[&str], codec: &str| {
        let Some(original) = make_long(dir.path(), name, "320x180", "50", a, 14) else {
            return;
        };
        let mut bytes = std::fs::read(&original).unwrap();
        bytes[..LOST].fill(0);
        let r = fix(
            dir.path(),
            &format!("x-{name}"),
            &bytes,
            ReferenceSource::Builtin,
        );
        let found = r.diagnosis.as_ref().unwrap().video.as_ref();
        assert_eq!(found.map(|v| v.codec.as_str()), Some(codec), "{name}");
        // Two of the fourteen seconds lie behind it, and Opus needs a moment until it sounds as before.
        let least = Expect {
            sound: 0.8,
            ..of_fragments(0.13)
        };
        check(name, &original, &r, least);
    };
    let long = ["600", "-keyint_min", "600", "-c:a", "libopus"];
    far("far.mkv", &with(&[&VP9, &long]), "VP9");
    let long = ["600", "-keyint_min", "600", "-x264-params", "scenecut=0"];
    let sound = ["-bf", "0", "-c:a", "pcm_s16le"];
    far("far.avi", &with(&[&X264, &long, &sound]), "H.264");
}

/// Sound in a format that only the lost header named. What stands there must not become noise.
#[test]
fn avi_with_sound_nobody_can_name() {
    let dir = tempfile::tempdir().unwrap();
    for sound in [
        "adpcm_ms",
        "adpcm_ima_wav",
        "pcm_s24le",
        "pcm_mulaw",
        "pcm_u8",
    ] {
        let a = ["-c:v", "mjpeg", "-pix_fmt", "yuvj420p", "-q:v", "4"];
        let a = with(&[&a, &["-c:a", sound]]);
        let name = format!("{sound}.avi");
        let Some(original) = make(dir.path(), &name, "640x360", "30", &a) else {
            return;
        };
        let mut bytes = std::fs::read(&original).unwrap();
        bytes[..LOST].fill(0);
        let r = fix(
            dir.path(),
            &format!("x-{name}"),
            &bytes,
            ReferenceSource::Builtin,
        );
        assert_eq!(r.result, FixResult::Repaired, "{name}: {:#?}", r.summary);
        let out = diagnose::diagnose(r.output.as_ref().unwrap()).unwrap();
        let tracks = &out.mp4.as_ref().unwrap().tracks;
        assert!(
            tracks.iter().all(|t| t.handler.0 != *b"soun"),
            "{name}: {tracks:#?}"
        );
        // And it is said.
        assert!(
            (r.lost.iter()).any(|l| l.kind == footagefix_core::pipeline::LossKind::Track),
            "{name}: {:#?}",
            r.lost
        );
    }
}

/// A new file with PCM sound is a MOV, also when only a healthy clip makes it possible. A file whose
/// name says nothing finds the healthy one beside it.
#[test]
fn the_name_says_what_the_new_file_is() {
    let dir = tempfile::tempdir().unwrap();
    let a = with(&[&X264, &["30", "-c:a", "pcm_s16le"]]);
    let Some(original) = make(dir.path(), "a.mkv", "640x360", "30", &a) else {
        return;
    };
    let mut bytes = std::fs::read(&original).unwrap();
    bytes[..LOST].fill(0);
    let input = dir.path().join("found.dat");
    std::fs::write(&input, bytes).unwrap();
    let options = FixOptions {
        out_dir: Some(dir.path().join("out")),
        reference: Some(ReferenceSource::Auto),
        ..Default::default()
    };
    let r = pipeline::fix(&input, &options, &mut |_| {}).unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:#?}", r.summary);
    let out = r.output.unwrap();
    assert_eq!(out.extension().unwrap().to_ascii_uppercase(), "MOV");
}

/// Data that is not a recording, or only holds one somewhere inside.
#[test]
fn other_files_are_not_called_recordings() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng(77);
    let noise = rng.bytes(3 << 20);
    let mut late = noise.clone();
    late[..LOST].fill(0);
    let mut files = vec![
        ("noise".to_string(), noise.clone()),
        ("late".to_string(), late),
    ];
    let h264 = with(&[&X264, &["30", "-c:a", "aac"]]);
    let recordings: [(&str, Vec<&str>); 7] = [
        ("in.mp4", h264.clone()),
        ("frag.mp4", with(&[&h264, &FRAGMENTS])),
        ("in.mkv", h264.clone()),
        ("in.avi", with(&[&h264, &["-bf", "0"]])),
        ("av1.mp4", with(&[&SVT, &["-c:a", "aac"]])),
        ("av1.mkv", with(&[&SVT, &["-c:a", "aac"]])),
        (
            "prores.mov",
            vec!["-c:v", "prores_ks", "-profile:v", "1", "-c:a", "pcm_s16le"],
        ),
    ];
    for (name, args) in &recordings {
        let Some(whole) = make(dir.path(), name, "320x180", "30", args) else {
            return;
        };
        let inside = std::fs::read(whole).unwrap();
        // A whole recording behind other data.
        let wrapped = [&noise[..200_001], &inside[..], &noise[..9000]].concat();
        files.push((name.to_string(), wrapped));
        for (kind, bytes) in archives(name, &inside, &noise) {
            files.push((format!("{name}-{kind}"), bytes));
        }
    }
    for (what, bytes) in &files {
        // The name must not matter.
        for extension in ["bin", "mov", "mkv"] {
            let path = dir.path().join(format!("{what}.{extension}"));
            std::fs::write(&path, bytes).unwrap();
            let d = diagnose::diagnose(&path).unwrap();
            let mp4 = d.mp4.as_ref().is_some_and(|m| m.lost_start.is_some());
            let packets = d.contents.as_ref().is_some_and(|c| c.lost_settings);
            println!("{what}.{extension}: {:?} {:?}", d.container, d.verdict.kind);
            assert!(!mp4 && !packets, "{what}.{extension}: {:#?}", d.verdict);
            // H.264 and whole packets behind data of no known kind were always offered for a repair, and
            // all their pictures come back.
            let bare = ["in.mp4", "frag.mp4", "in.mkv", "in.avi", "av1.mkv"].contains(&&what[..]);
            assert!(
                bare || matches!(
                    d.verdict.kind,
                    VerdictKind::NotAVideo | VerdictKind::Unsupported
                ),
                "{what}.{extension}: {:?} {:#?}",
                d.container,
                d.verdict
            );
        }
    }
    // Another file's data over the start of a recording does not turn it into an archive.
    let bytes = std::fs::read(dir.path().join("prores.mov")).unwrap();
    for (kind, other) in archives("x", &noise[..300_000], &noise) {
        let mut b = bytes.clone();
        b[..LOST].copy_from_slice(&other[..LOST]);
        let path = dir.path().join("start.mov");
        std::fs::write(&path, b).unwrap();
        let d = diagnose::diagnose(&path).unwrap();
        assert_eq!(d.verdict.kind, VerdictKind::DamagedData, "{kind}");
    }
    // Nor does the start of an older recording there, also without an index.
    let mut b = bytes.clone();
    b.truncate(memchr::memmem::rfind(&b, b"moov").unwrap() - 4);
    b[..LOST].copy_from_slice(&noise[..LOST]);
    let n = LOST - 20_000;
    b[20_000..LOST].copy_from_slice(&std::fs::read(dir.path().join("av1.mp4")).unwrap()[..n]);
    let path = dir.path().join("older.mov");
    std::fs::write(&path, b).unwrap();
    let d = diagnose::diagnose(&path).unwrap();
    assert_eq!(d.verdict.kind, VerdictKind::MissingIndex, "an older start");
}

/// Archives and documents that store a file as it is, each with something else in front of it.
fn archives(name: &str, inside: &[u8], noise: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let zip = |body: &[u8]| {
        let mut b = b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        b.extend((body.len() as u32).to_le_bytes());
        b.extend((body.len() as u32).to_le_bytes());
        b.extend((name.len() as u16).to_le_bytes());
        b.extend([0, 0]);
        b.extend(name.as_bytes());
        b.extend(body);
        b
    };
    let mut whole_zip = [zip(&noise[..200_000]), zip(inside)].concat();
    whole_zip.extend(b"PK\x01\x02");
    whole_zip.extend(&noise[..60]);
    whole_zip.extend(b"PK\x05\x06");
    whole_zip.extend([0; 18]);
    let tar = |body: &[u8]| {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
        h[148..156].fill(b' ');
        h[257..262].copy_from_slice(b"ustar");
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        h.extend(body);
        h.resize(h.len().next_multiple_of(512), 0);
        h
    };
    let whole_tar = [tar(&noise[..200_000]), tar(inside), vec![0; 1024]].concat();
    let stream = |b: &[u8]| {
        let head = format!("\n1 0 obj <</Length {}>> stream\n", b.len());
        [head.as_bytes(), b, b"\nendstream endobj\n"].concat()
    };
    let whole_pdf = [
        b"%PDF-1.7\n".to_vec(),
        stream(&noise[..200_000]),
        stream(inside),
        b"trailer <<>>\nstartxref\n9\n%%EOF\n".to_vec(),
    ]
    .concat();
    let mut wave =
        b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xbb\0\0\0\xee\x02\0\x04\0\x10\0data"
            .to_vec();
    wave.extend((200_000 + inside.len() as u32).to_le_bytes());
    wave.extend(&noise[..200_000]);
    wave.extend(inside);
    let n = (wave.len() - 8) as u32;
    wave[4..8].copy_from_slice(&n.to_le_bytes());
    let mut base = b"SQLite format 3\0\x10\0\x01\x01\0\x40\x20\x20\0\0\0\x01".to_vec();
    let pages = (4096 + 200_000 + inside.len()).div_ceil(4096);
    base.extend((pages as u32).to_be_bytes());
    base.resize(4096, 0);
    base.extend(&noise[..200_000]);
    base.extend(inside);
    base.resize(pages * 4096, 0);
    vec![
        // One whose end is gone too, as a download that broke off.
        ("cut-zip", [zip(&noise[..200_000]), zip(inside)].concat()),
        ("zip", whole_zip),
        ("tar", whole_tar),
        ("pdf", whole_pdf),
        ("wav", wave),
        ("sqlite", base),
    ]
}
