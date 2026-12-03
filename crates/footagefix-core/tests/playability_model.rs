//! The playability model in a diagnosis (playability design, PR 2): every family has a
//! result, and every result says how it is known.

mod common;

use common::fixtures;
use footagefix_core::diagnose;
use footagefix_core::playability::{PlayerFamily, Plays, Reason};

#[test]
fn every_result_in_a_serialized_diagnosis_has_a_source() {
    let Some(path) = fixtures::make("h264_aac_faststart.mp4") else {
        eprintln!("skipped: no ffmpeg to make fixtures");
        return;
    };
    let d = diagnose::diagnose(&path).unwrap();
    assert_eq!(d.playability.results.len(), PlayerFamily::ALL.len());
    let v = serde_json::to_value(&d).unwrap();
    let results = v["playability"]["results"].as_array().unwrap();
    for r in results {
        assert!(r["plays"]["kind"].is_string(), "{r}");
        let kind = r["source"]["kind"].as_str().unwrap_or_default();
        assert!(kind == "rule" || kind == "measured", "{r}");
    }
    // A plain H.264 + AAC MP4: every documented player family is expected to play it.
    let chrome = d.playability.get(PlayerFamily::Chromium).unwrap();
    assert_eq!(chrome.plays, Plays::Yes);
    assert!(
        !chrome.source.is_measured(),
        "a rule is never a measurement"
    );
    // The VLC-class result is measured with ffmpeg when there is one.
    let vlc = d.playability.get(PlayerFamily::VlcClass).unwrap();
    assert_eq!(vlc.plays, Plays::Yes);
}

#[test]
fn a_rule_never_calls_a_file_damaged() {
    for name in ["vp9_aac.mp4", "wmv2_wma.wmv", "dnxhr_hq_pcm.mov"] {
        let Some(path) = fixtures::make(name) else {
            continue;
        };
        let d = diagnose::diagnose(&path).unwrap();
        for r in &d.playability.results {
            assert!(
                !matches!(
                    &r.plays,
                    Plays::No {
                        reason: Reason::Damage(_)
                    }
                ),
                "{name}: {r:?}"
            );
        }
    }
}
