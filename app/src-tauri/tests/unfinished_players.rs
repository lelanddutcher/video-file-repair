//! The inspector's Players section for unfinished recordings (no index), at the app's engine
//! layer. Before the repair every player "won't play", as a rule with the reason "unfinished
//! recording: no index". After it, the players are those measured on the repaired file.
//!
//! The test files are made at test time (a synthetic Canon `.DAT`; an MP4 made with ffmpeg and
//! its index removed). The MP4 tests are skipped when no ffmpeg is found.

#[path = "../../../crates/footagefix-core/tests/common/mod.rs"]
#[allow(dead_code)]
mod common;

use std::path::Path;
use std::sync::Arc;

use common::fixtures::{self, Edit};
use footagefix_app_lib::engine::general::{self, PlayerLine};
use footagefix_core::playability::{PlayerFamily, UNFINISHED};

fn assert_none_play(players: &[PlayerLine], name: &str) {
    assert_eq!(
        players.len(),
        PlayerFamily::ALL.len(),
        "{name}: {players:?}"
    );
    for p in players {
        assert_eq!(p.plays, "no", "{name}: {p:?}");
        if !p.measured {
            assert!(
                p.text.starts_with("Won't play in ") && p.text.contains(UNFINISHED),
                "{name}: {p:?}"
            );
        }
    }
}

#[test]
fn a_dat_shows_every_player_as_wont_play_before_the_repair() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("R5II-01.DAT");
    std::fs::write(&p, common::aac_dat(20, 25, 1)).unwrap();
    let d = general::diagnose_for_job(&p, None).unwrap();
    assert_none_play(&d.view.players, "DAT");
    assert!(
        d.view.players.iter().all(|p| !p.measured),
        "rule-based, not measured"
    );
    // The likely players come first.
    let likely = footagefix_core::playability::decision::likely();
    assert_eq!(d.view.players[0].players, likely[0].players());
}

#[test]
fn an_mp4_without_its_index_wont_play_and_its_repair_is_measured() {
    let Some(healthy) = fixtures::make("h264_aac_faststart.mp4") else {
        eprintln!("skipped: no ffmpeg to make fixtures");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("CLIP-01.MP4");
    std::fs::copy(&healthy, &clip).unwrap();
    let input = dir.path().join("VID-01.MP4");
    let bytes = fixtures::apply(
        std::fs::read(&healthy).unwrap(),
        Edit::RenameBox(*b"moov", *b"free"),
    );
    std::fs::write(&input, bytes).unwrap();

    let d = general::diagnose_for_job(&input, Some(&clip)).unwrap();
    assert_none_play(&d.view.players, "MP4 without its index");

    let out = dir.path().join("VID-01_repaired.MP4");
    let o = general::fix_file(
        &input,
        Some(&clip),
        false,
        &out,
        Arc::default(),
        false,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(o.result, "repaired", "{}", o.details);
    assert!(Path::new(&out).exists());
    // The Players section now speaks of the repaired file: measured, and it plays.
    let vlc = o
        .players
        .iter()
        .find(|p| p.players == PlayerFamily::VlcClass.players())
        .expect("VLC measured on the repaired file");
    assert!(vlc.measured, "{vlc:?}");
    assert_eq!(vlc.plays, "yes", "{vlc:?}");
    assert!(
        o.players.iter().all(|p| !p.text.contains(UNFINISHED)),
        "{:?}",
        o.players
    );
}
