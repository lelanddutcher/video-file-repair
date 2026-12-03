//! The scorer counts damage, not lines, and says where it is (playability design, PR 8).
//!
//! Fixtures are made with ffmpeg at test time (`common::fixtures`) and decoded in full with
//! the ffmpeg on the PATH (or `FOOTAGEFIX_FFMPEG`).

mod common;

use common::fixtures;
use footagefix_core::pipeline::Expectation;
use footagefix_core::pipeline::score::{self, DecodeMode, ScoreOptions};

fn scored(name: &str) -> Option<score::Score> {
    let p = fixtures::make(name)?;
    let m = score::measure(
        &p,
        &ScoreOptions {
            decode: DecodeMode::Full,
        },
    );
    m.decode.as_ref()?;
    let e = Expectation {
        frames: Some(60),
        seconds: Some(2.0),
        basis: "the recipe".into(),
        ..Default::default()
    };
    Some(score::score(&m, &e, None))
}

fn decode_points(s: &score::Score) -> u32 {
    s.parts
        .iter()
        .find(|p| p.name == "decode")
        .map_or(0, |p| p.points)
}

#[test]
fn a_missing_last_sound_packet_is_not_damage() {
    let Some(s) = scored("short_sound.mp4") else {
        eprintln!("skipped: no ffmpeg");
        return;
    };
    assert_eq!(decode_points(&s), 250, "{:?}", s.explain);
    assert!(s.complete, "{:?}", s.explain);
}

#[test]
fn damage_in_the_middle_counts_and_has_a_place() {
    let Some(s) = scored("damaged_zeroed_middle.mp4") else {
        eprintln!("skipped: no ffmpeg");
        return;
    };
    assert!(decode_points(&s) < 250, "{:?}", s.explain);
    assert!(!s.complete);
    let d = s.decode.as_ref().unwrap();
    assert!(d.damage > 0);
    assert!(!d.spans.is_empty(), "{d:?}");
    assert!(
        d.spans.iter().all(|(a, b)| a < b && *b <= 3.0),
        "{:?}",
        d.spans
    );
}
