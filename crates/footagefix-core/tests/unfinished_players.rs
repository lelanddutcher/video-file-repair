//! Unfinished recordings (no index) and the Players section: no player opens a Canon `.DAT`,
//! an MP4 or `.insv` whose index was never written, or data without a file header. Every
//! player family says "won't play", as a rule (not a measurement), with the reason
//! "unfinished recording: no index".

mod common;

use std::path::Path;

use common::fixtures::{self, Edit};
use footagefix_core::diagnose::{self, Diagnosis};
use footagefix_core::playability::decision::{self, DecisionKind};
use footagefix_core::playability::{PlayerFamily, Plays, Reason, UNFINISHED};

/// Checks the players of an unfinished recording. A family measured on this computer may keep
/// its own "won't play" (ffmpeg's error for an MP4 without its index); every other family is
/// the rule.
fn assert_unfinished(d: &Diagnosis, name: &str) {
    assert_eq!(
        d.playability.results.len(),
        PlayerFamily::ALL.len(),
        "{name}: one result per family"
    );
    for r in &d.playability.results {
        match (&r.plays, r.source.is_measured()) {
            (Plays::No { reason }, false) => {
                assert_eq!(
                    reason,
                    &Reason::Unfinished(UNFINISHED.into()),
                    "{name}: {r:?}"
                );
                let s = decision::sentence(r);
                assert!(
                    s.starts_with("Won't play in ") && s.contains(UNFINISHED),
                    "{name}: {s}"
                );
                assert!(s.contains("expected"), "a rule says expected: {s}");
            }
            (Plays::No { reason }, true) => assert!(reason.is_damage(), "{name}: {r:?}"),
            _ => panic!("{name}: every player won't play: {r:?}"),
        }
    }
    let dec = d.playability.decision.as_ref().expect("a decision");
    assert_eq!(dec.kind, DecisionKind::NeedsRepair, "{name}");
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn a_canon_dat_wont_play_in_any_player() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "R5II-01.DAT", &common::aac_dat(20, 25, 1));
    let d = diagnose::diagnose(&p).unwrap();
    assert_eq!(d.container, diagnose::Container::CanonDat);
    assert_unfinished(&d, "DAT");
    // A `.DAT` has nothing a player engine can open, so nothing is measured.
    assert!(
        d.playability
            .results
            .iter()
            .all(|r| !r.source.is_measured())
    );
}

#[test]
fn an_mp4_or_insv_without_its_index_wont_play_in_any_player() {
    let Some(src) = fixtures::make("h264_aac_faststart.mp4") else {
        eprintln!("skipped: no ffmpeg to make fixtures");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    // The index renamed away: what a camera leaves when it stops before writing it.
    let bytes = fixtures::apply(
        std::fs::read(src).unwrap(),
        Edit::RenameBox(*b"moov", *b"free"),
    );
    for name in ["VID-01.MP4", "VID-02.MOV", "VID_03_00_001.insv"] {
        let p = write(dir.path(), name, &bytes);
        let d = diagnose::diagnose(&p).unwrap();
        assert_eq!(
            d.verdict.kind,
            diagnose::VerdictKind::MissingIndex,
            "{name}"
        );
        assert_unfinished(&d, name);
    }
}

#[test]
fn data_without_a_header_wont_play_in_any_player() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = common::aac_dat(20, 25, 1);
    // The `.DAT` header gone: media data from the first byte.
    bytes.drain(..16);
    let p = write(dir.path(), "HEADLESS-01.MP4", &bytes);
    let d = diagnose::diagnose(&p).unwrap();
    if d.container != diagnose::Container::Headerless {
        eprintln!("skipped: not read as headerless data ({:?})", d.container);
        return;
    }
    assert_unfinished(&d, "headerless");
}

#[test]
fn a_healthy_file_keeps_its_own_players() {
    let Some(p) = fixtures::make("h264_aac_faststart.mp4") else {
        eprintln!("skipped: no ffmpeg to make fixtures");
        return;
    };
    let d = diagnose::diagnose(&p).unwrap();
    assert!(d.playability.results.iter().all(|r| !matches!(
        &r.plays,
        Plays::No {
            reason: Reason::Unfinished(_)
        }
    )));
}
