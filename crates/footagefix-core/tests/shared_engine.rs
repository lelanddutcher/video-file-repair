//! FootageFix on the shared Canon engine (`canon-dat`): the engine names FootageFix, never
//! DATfix, and its Canon fixes reach the pipeline. The engine's own tests are in its
//! repository.

mod common;

use std::path::{Path, PathBuf};

use footagefix_core::pipeline::{self, FixOptions, FixReport, report::AttemptState};
use footagefix_core::repair::{self, ReferenceSource, RepairOptions};
use footagefix_core::{Error, Reason, diagnose, profile};

fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
}

/// Fails when a text names the other app.
fn no_datfix(what: &str, text: &str) {
    let low = text.to_lowercase();
    assert!(
        !low.contains("datfix") && !low.contains("dat-file-repair"),
        "{what} names DATfix: {text}"
    );
}

fn fix(dat: &Path, clip: &Path, out: &Path, force: bool) -> FixReport {
    let opts = FixOptions {
        output: Some(out.to_path_buf()),
        reference: Some(ReferenceSource::File(clip.to_path_buf())),
        repair: RepairOptions {
            force_reference: force,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut events = String::new();
    let r = pipeline::fix(dat, &opts, &mut |e| {
        events += &serde_json::to_string(e).unwrap();
    })
    .unwrap();
    no_datfix("an event", &events);
    no_datfix("the report", &serde_json::to_string(&r).unwrap());
    r
}

/// Every error of the shared engine, in every wording a person can see.
#[test]
fn no_message_says_datfix() {
    footagefix_core::init();
    footagefix_core::init(); // again is fine
    let p = || PathBuf::from("a.DAT");
    let soft = || Reason::overridable("a", "b");
    let hard = || Reason::new("a", "b");
    let incompatible = |r| Error::Incompatible {
        path: p(),
        reasons: vec![r],
    };
    let none_fit = |r| Error::NoReference {
        dir: p(),
        tried: vec![(p(), r)],
    };
    use std::io::ErrorKind as K;
    let mut errors = vec![
        Error::NotADat("x".into()),
        incompatible(soft()),
        incompatible(hard()),
        none_fit(soft()),
        none_fit(hard()),
        Error::NoReference {
            dir: p(),
            tried: Vec::new(),
        },
        Error::EmptyDat {
            path: p(),
            detail: "0 bytes".into(),
        },
        Error::NotCanon("x".into()),
        Error::Unsupported("x".into()),
        Error::NoProfile {
            summary: "s".into(),
            camera: "c".into(),
            tried: Vec::new(),
        },
        Error::AmbiguousProfile {
            summary: "s".into(),
            camera: "c".into(),
            candidates: Vec::new(),
        },
        Error::OutputExists(p()),
        Error::NotAClip {
            path: p(),
            what: "a photo".into(),
        },
        Error::NoFrames {
            path: p(),
            detail: "x".into(),
        },
        Error::OutputNotWritable {
            dir: p(),
            source: K::NotFound.into(),
        },
        Error::LayoutNotSupported { detail: "x".into() },
        Error::Cancelled,
    ];
    for kind in [
        K::PermissionDenied,
        K::TimedOut,
        K::NotFound,
        K::StorageFull,
        K::Other,
    ] {
        for what in ["cannot open a.DAT", "cannot read a.DAT", "cannot write b"] {
            errors.push(Error::io(what, kind.into()));
        }
    }
    for e in &errors {
        for m in [e.user_message(), e.user_message_for(Some("MP4"))] {
            no_datfix(
                "an error",
                &format!("{e}\n{}\n{}\n{}", m.title, m.message, m.next_step),
            );
        }
    }

    let next = |e: Error| e.user_message().next_step;
    let not_canon = Error::NotCanon("x".into()).user_message();
    assert!(
        format!("{} {}", not_canon.message, not_canon.next_step).contains("FootageFix"),
        "{not_canon:?}"
    );
    // How to use a clip anyway is this app's own command, and links lead to this repository.
    assert!(next(incompatible(soft())).contains("footagefix fix --reference"));
    let form = next(Error::LayoutNotSupported { detail: "x".into() });
    assert!(form.contains("/video-file-repair/issues/new?template="));
    // Temporary files carry the name, so `footagefix clean` finds its own files only.
    assert!(repair::is_partial_name(".a.MP4.footagefix-partial"));
    assert!(!repair::is_partial_name(".a.MP4.datfix-partial"));
}

/// A program that forgets `init()` would call itself DATfix.
#[test]
fn both_programs_name_themselves_first() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for main in ["crates/footagefix/src/main.rs", "app/src-tauri/src/main.rs"] {
        let text = std::fs::read_to_string(root.join(main)).unwrap();
        let body = &text[text.find("fn main()").unwrap()..];
        let first = body
            .lines()
            .skip(1)
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("//"));
        assert_eq!(first, Some("footagefix_core::init();"), "{main}");
    }
}

/// A clip from another mode (50p for a 25p recording) that is used anyway is named as the
/// cause. Before, the person was told that FootageFix could not read the recording yet.
#[test]
fn a_clip_used_anyway_that_does_not_fit_is_named_as_the_cause() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("clip.DAT");
    write(&dat, &common::aac_dat(40, 25, 1));
    let fifty = dir.path().join("fifty.MP4");
    let payload = common::canon_dat(4, 24, 50, 1, true);
    write(
        &fifty,
        &common::reference_rate(0, &payload[16..], 50_000, 1000),
    );
    let r = fix(&dat, &fifty, &dir.path().join("out.MP4"), true);
    let text = serde_json::to_string(&r.attempts).unwrap();
    assert!(text.contains("Even used anyway"), "{text}");
    assert!(!text.contains("can't read this recording yet"), "{text}");
}

/// A short 29.97p recording with AAC sound cannot be told from 30p by counting: the diagnosis
/// says both, and states neither as the video's rate. A long one is told apart.
#[test]
fn a_short_aac_recording_is_29_97p_or_30p() {
    let dir = tempfile::tempdir().unwrap();
    let rate = |intervals: usize| {
        let dat = dir.path().join("clip.DAT");
        write(&dat, &common::canon_dat(intervals, 15, 30_000, 1001, true));
        let d = diagnose::diagnose(&dat).unwrap();
        no_datfix("the diagnosis", &serde_json::to_string(&d).unwrap());
        let recording = d.canon.unwrap().recording.unwrap();
        (recording, d.video.unwrap().fps)
    };
    let (text, fps) = rate(20);
    assert!(text.contains("29.97p or 30p"), "{text}");
    assert_eq!(fps, None);
}

/// The EOS R5 settings that only DATfix had.
#[test]
fn the_added_eos_r5_settings_are_built_in() {
    let ids: Vec<&str> = profile::bank().iter().map(|p| p.id.as_str()).collect();
    for id in [
        "R5-hevc-1920x1088-25.00p-422-10bit-alli-mp4a",
        "R5-hevc-1920x1088-50.00p-422-10bit-alli-mp4a",
        "R5-hevc-4096x2160-50.00p-422-10bit-alli-mp4a",
    ] {
        assert!(ids.contains(&id), "{id} is missing from {ids:?}");
    }
}

/// The pipeline (the app's path) records clips turned away only by the rate check on the
/// failed attempt, so the app can offer "Use this clip anyway"; with the override the same
/// path repairs with the clip and offers nothing.
#[test]
fn the_pipeline_reports_clips_it_may_use_anyway() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("clip.DAT");
    write(&dat, &common::aac_dat(40, 25, 1));
    let ntsc = dir.path().join("ntsc.MP4");
    write(
        &ntsc,
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
    let r = fix(&dat, &ntsc, &dir.path().join("plain.MP4"), false);
    assert_eq!(
        r.use_anyway_clips(),
        std::slice::from_ref(&ntsc),
        "{:?}",
        r.attempts
    );
    let r = fix(&dat, &ntsc, &dir.path().join("forced.MP4"), true);
    assert!(r.use_anyway_clips().is_empty(), "{:?}", r.attempts);
    assert!(
        r.attempts
            .iter()
            .any(|a| matches!(a.state, AttemptState::Scored { .. })),
        "{:?}",
        r.attempts
    );
}

/// Writes the "Use this clip anyway" sample into the folder `FOOTAGEFIX_WRITE_USE_ANYWAY`: a
/// synthetic 25p `.DAT` with AAC sound and, beside it, a 23.976p clip that the frame-rate check
/// turns away. For a scripted app run (`FOOTAGEFIX_DEV_AUTORUN` with `useAnyway`). Run with
/// `--ignored`.
#[test]
#[ignore]
fn write_use_anyway_sample() {
    let Some(dir) = std::env::var_os("FOOTAGEFIX_WRITE_USE_ANYWAY") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    write(&dir.join("A001.DAT"), &common::aac_dat(40, 25, 1));
    write(
        &dir.join("A002.MP4"),
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
}
