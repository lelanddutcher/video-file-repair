//! A file that plays to its end is not "incomplete" (playability design, PR 4).
//!
//! Each fixture is made with ffmpeg at test time (`common::fixtures`). Uses the ffmpeg and
//! ffprobe on the PATH, or `FOOTAGEFIX_FFMPEG` and `FOOTAGEFIX_FFPROBE`.

mod common;

use common::fixtures;
use footagefix_core::diagnose::{self, VerdictKind as K};

fn verdict(name: &str) -> Option<(K, String, diagnose::Diagnosis)> {
    let Some(p) = fixtures::make(name) else {
        eprintln!("skipped {name}: this ffmpeg cannot make it");
        return None;
    };
    let d = diagnose::diagnose(&p).unwrap();
    Some((d.verdict.kind, d.verdict.message.clone(), d))
}

#[test]
fn a_few_missing_bytes_at_the_end_are_a_minor_fault() {
    // The last 600 bytes hold one sound packet: the file plays to its end.
    if let Some((k, m, _)) = verdict("cut_faststart_last600B.mp4") {
        assert_eq!(k, K::MinorFault, "{m}");
        assert!(m.contains("plays to its end"), "{m}");
    }
    // 40% missing is still an incomplete file.
    if let Some((k, m, _)) = verdict("cut_faststart_60pct.mp4") {
        assert_eq!(k, K::Truncated, "{m}");
    }
}

#[test]
fn a_download_name_hides_the_real_extension() {
    if let Some((k, m, d)) = verdict("complete.mp4.part") {
        assert_eq!(k, K::Healthy, "{m}");
        assert_eq!(d.extension.as_deref(), Some("mp4"));
        assert_eq!(d.download_suffix.as_deref(), Some("part"));
        assert!(m.contains("download"), "{m}");
    }
    if let Some((k, m, d)) = verdict("cut_faststart_60pct.mp4.part") {
        assert_eq!(k, K::Truncated, "{m}");
        assert_eq!(d.download_suffix.as_deref(), Some("part"));
    }
}

#[test]
fn an_unreadable_sound_track_does_not_damage_the_index() {
    // The sound track has no sample-size table: players skip that track.
    if let Some((k, m, d)) = verdict("unreadable_sound_track.mp4") {
        assert!(d.is_healthy(), "{k:?}: {m}");
        let skipped = &d.mp4.as_ref().unwrap().skipped_tracks;
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!(skipped[0].starts_with("soun"), "{skipped:?}");
    }
}
