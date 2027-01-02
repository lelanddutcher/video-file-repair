//! Every text the back-end shows by itself (menus, dialogs, notifications) has a translation.

use std::path::Path;

use job_protocol::i18n;

fn sources(dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(std::fs::read_to_string(&p).unwrap());
        }
    }
}

#[test]
fn every_marked_text_has_a_translation() {
    let mut src = Vec::new();
    sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut src);
    let texts: Vec<String> = src.iter().flat_map(|s| i18n::marked_texts(s)).collect();
    assert!(texts.len() > 40, "the sources were not read");
    let bad = i18n::missing(texts);
    assert!(
        bad.is_empty(),
        "texts without a translation (app/protocol/locales/*.po):\n{}",
        bad.join("\n")
    );
}

/// Sentences the app's own back-end writes for the page (`engine/`, `job/`) all have an entry.
/// Written in English there and translated by the page (`i18n::message`).
#[test]
fn every_sentence_for_the_page_has_a_translation() {
    // Never shown on the job page: the log, technical details, the old single-file `.DAT` flow
    // (`engine.rs`, `engine/card.rs`), test data.
    const SKIP: &[&str] = &[
        "Synthetic",
        "System Volume",
        "of 1000",
        "Diagnosis:",
        "Repair started",
        "Did not work:",
        "Skipped:",
        "anyway, as asked",
        "[job]",
        "[clips]",
        "Moved to ",
        "Put back to ",
        "an unused name",
        "bad message",
        "cannot use",
        "Checking that",
        "Reading Canon",
        "Checking the healthy",
        "Reading the video",
        "Finding the video",
        "Writing the repaired",
        "Found 7 recording",
        "Found {inputs}",
        // Compared with, or put together into sentences that are checked below.
        "audio track could not be rebuilt",
        "video tracks",
        "(it is a picture)",
        "this file",
        "had no sound saved",
        " (an exported copy)",
        "The repair also found",
        " and was left out.",
        "of damaged video",
        "early: {what}",
        "last {} {what}",
        "never saved",
        "not in this file",
        "This is not a video file{}",
        "Repairing",
        "_repaired",
        "left out",
        "This is {} {fmt_name} file",
        "cut off before {what}",
        "the camera or app",
        "Exported with",
        // Format names.
        "(FLV)",
        "(.MPG / .VOB)",
        "Ogg video",
        "(WMV)",
        "raw video stream",
    ];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = Vec::new();
    for f in [
        "engine/general.rs",
        "engine/output.rs",
        "job/mod.rs",
        "job/clips.rs",
        "job/moving.rs",
        "job/relocate.rs",
    ] {
        let s = std::fs::read_to_string(src.join(f)).unwrap();
        bad.extend(
            i18n::uncovered(&s, SKIP)
                .into_iter()
                .map(|t| format!("{f}: {t}")),
        );
    }
    // Sentences put together from parts.
    for t in [
        "Recovered (ends 3.3 s early: never saved)",
        "ends early · last 1 min 5 s not in this file",
        "Partly recovered (2.3 s of damaged video skipped)",
        "Partly recovered (less than 0.1 s of damaged video left out)",
        "Partly recovered (less than 0.1 s of damaged video skipped)",
        "The first 0.96 s (24 frames) are lost: the start of the file is empty or overwritten. The new file starts at the first picture after it that can be shown.",
        "The first 0.04 s are lost: the start of the file is empty or overwritten.",
        "The first 11.9 MB of the file hold no readable data: about 2.38 s at the start, by the file's data rate, is missing.",
        "This is an MXF file, a format used by Sony, Canon and broadcast cameras. FootageFix can't repair MXF files yet.",
        "The repair also found damaged data inside the file: 2.0 s of video could not be read (0:12–0:14) and was left out.",
        "FootageFix closed before this job finished. 2 files will start again when you press Resume. 1 had started; its partial file was deleted.",
        "Plays in VLC (checked here: the first and last seconds decode).",
        "Plays in QuickTime Player, but the sound does not play; the picture may stutter (checked here).",
        "C0001.MP4 was not put back. Another file has its name there now.",
        "FootageFix could not finish moving C0001.MP4. The same file is in both folders, and both stay: FootageFix could not delete the one that should go.",
        "Same camera and mode (3840 × 2160, 25 fps); reads these files (an exported copy)",
    ] {
        if !i18n::message_in(i18n::Lang::De, t).1 {
            bad.push(t.to_string());
        }
    }
    assert!(
        bad.is_empty(),
        "sentences without a translation (app/protocol/locales/*.po; write {{name}} for a value):\n{}",
        bad.join("\n")
    );
}

/// Sentences of the engine that the page shows. A new one fails here: add it to the `.po` files
/// (a machine translation will do), or, when it is technical detail, add it to
/// `texts_in_english.txt` next to this test.
#[test]
fn the_engines_sentences_have_a_translation() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/footagefix-core/src");
    let english = include_str!("texts_in_english.txt");
    let known: std::collections::HashSet<&str> = english.lines().collect();
    let mut bad = Vec::new();
    for f in [
        "playability/decision.rs",
        "pipeline/strategies.rs",
        "pipeline/score.rs",
        "pipeline/generic.rs",
        "pipeline/rate.rs",
        "pipeline/settings.rs",
        "diagnose/mod.rs",
        "diagnose/unfinished.rs",
    ] {
        let s = std::fs::read_to_string(core.join(f)).unwrap();
        bad.extend(i18n::uncovered(&s, &[]));
    }
    for e in engine_errors() {
        for m in [e.user_message(), e.user_message_for(Some("MP4"))] {
            for t in [m.title, m.message, m.next_step] {
                if !i18n::message_in(i18n::Lang::De, &t).1 {
                    bad.push(t);
                }
            }
        }
    }
    bad.sort();
    bad.dedup();
    bad.retain(|t| !known.contains(t.replace('\n', "\\n").as_str()));
    if let Ok(p) = std::env::var("FOOTAGEFIX_WRITE_ENGLISH_TEXTS") {
        let lines: Vec<String> = bad.iter().map(|t| t.replace('\n', "\\n")).collect();
        std::fs::write(p, lines.join("\n") + "\n").unwrap();
    }
    assert!(
        bad.is_empty(),
        "engine texts without a translation. Add them to app/protocol/locales/*.po (write \
         {{name}} for a value), or to app/src-tauri/tests/texts_in_english.txt when only \
         technical details show them:\n{}",
        bad.join("\n")
    );
}

/// One of each error of the shared Canon engine, in every wording a person can see. (Its texts are
/// in the `canon-dat` crate and name the app at run time, so no source file can be read here. The
/// same list is in `crates/footagefix-core/tests/shared_engine.rs`.)
fn engine_errors() -> Vec<footagefix_core::Error> {
    use footagefix_core::{Error, Reason};
    use std::io::ErrorKind as K;
    footagefix_core::init();
    let p = || std::path::PathBuf::from("a.DAT");
    let reasons = || [Reason::overridable("7", "7"), Reason::new("7", "7")];
    let mut errors = vec![
        Error::NotADat("7".into()),
        Error::NoReference {
            dir: p(),
            tried: Vec::new(),
        },
        Error::EmptyDat {
            path: p(),
            detail: "0 bytes".into(),
        },
        Error::NotCanon("7".into()),
        Error::Unsupported("7".into()),
        Error::NoProfile {
            summary: "7".into(),
            camera: "7".into(),
            tried: Vec::new(),
        },
        Error::AmbiguousProfile {
            summary: "7".into(),
            camera: "7".into(),
            candidates: Vec::new(),
        },
        Error::OutputExists(p()),
        Error::NotAClip {
            path: p(),
            what: "a photo".into(),
        },
        Error::NoFrames {
            path: p(),
            detail: "7".into(),
        },
        Error::OutputNotWritable {
            dir: p(),
            source: K::NotFound.into(),
        },
        Error::LayoutNotSupported { detail: "7".into() },
        Error::Cancelled,
    ];
    for r in reasons() {
        errors.push(Error::Incompatible {
            path: p(),
            reasons: vec![r],
        });
    }
    for r in reasons() {
        errors.push(Error::NoReference {
            dir: p(),
            tried: vec![(p(), r)],
        });
    }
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
    errors
}
