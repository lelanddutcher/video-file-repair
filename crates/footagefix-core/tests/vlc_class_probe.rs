//! The `vlc_class` check reads every container ffmpeg reads (playability design, PR 3).
//!
//! Each fixture is made with ffmpeg at test time (`common::fixtures`). A healthy file in a
//! container FootageFix cannot repair is healthy, and VLC-class players are measured to play
//! it. The same file cut at 70% is never healthy, and the check names a problem.
//!
//! Uses the ffmpeg and ffprobe on the PATH, or `FOOTAGEFIX_FFMPEG` and `FOOTAGEFIX_FFPROBE`.

mod common;

use common::fixtures;
use footagefix_core::diagnose::{self, VerdictKind as K};
use footagefix_core::playability::{PlayerFamily, Plays};

const PAIRS: &[(&str, &str)] = &[
    ("h264_aac.mkv", "cut_mkv_70pct.mkv"),
    ("vp9_opus.webm", "cut_webm_70pct.webm"),
    ("mpeg2_pcm.mxf", "cut_mxf_70pct.mxf"),
    ("mjpeg_pcm.avi", "cut_avi_70pct.avi"),
    ("h264_aac.ts", "cut_ts_70pct.ts"),
    ("h264_aac.flv", "cut_flv_70pct.flv"),
    ("wmv2_wma.wmv", "cut_wmv_70pct.wmv"),
];

#[test]
fn every_container_is_checked_by_decoding() {
    let mut ran = 0;
    for (good, cut) in PAIRS {
        let (Some(g), Some(c)) = (fixtures::make(good), fixtures::make(cut)) else {
            eprintln!("skipped {good}: this ffmpeg cannot make it");
            continue;
        };
        ran += 1;

        let d = diagnose::diagnose(&g).unwrap();
        let vlc = d.playability.get(PlayerFamily::VlcClass).cloned();
        let ctx = format!(
            "{good}: {:?}, {} / {vlc:?}",
            d.verdict.kind, d.verdict.message
        );
        assert_eq!(d.verdict.kind, K::Healthy, "{ctx}");
        let vlc = vlc.expect("a vlc_class result");
        assert_eq!(vlc.plays, Plays::Yes, "{ctx}");
        assert!(vlc.source.is_measured(), "{ctx}");

        let d = diagnose::diagnose(&c).unwrap();
        let vlc = d.playability.get(PlayerFamily::VlcClass).cloned();
        let ctx = format!(
            "{cut}: {:?}, {} / {vlc:?}",
            d.verdict.kind, d.verdict.message
        );
        assert!(
            !matches!(d.verdict.kind, K::Healthy | K::NotAVideo),
            "{ctx}"
        );
        let plays = vlc.expect("a vlc_class result").plays;
        assert!(
            matches!(plays, Plays::No { .. } | Plays::WithIssues { .. }),
            "{ctx}"
        );
    }
    if ran == 0 {
        eprintln!("skipped: no ffmpeg to make fixtures");
    }
}
