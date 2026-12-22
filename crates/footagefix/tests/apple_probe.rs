//! The Apple check through the real helper (playability design, PR 5). macOS only.
//!
//! The CLI serves as the helper (`footagefix __footagefix_avprobe plain|pro`). Fixtures are made
//! with ffmpeg at test time; the test is skipped without ffmpeg. Uses the ffmpeg and ffprobe on
//! the PATH, or `FOOTAGEFIX_FFMPEG` and `FOOTAGEFIX_FFPROBE`.

#![cfg(target_os = "macos")]

#[path = "../../footagefix-core/tests/common/fixtures.rs"]
mod fixtures;

use std::process::Command;

/// The Apple results of a file, from `footagefix --json diagnose`: (plain, pro) as
/// `kind[:detail]`.
fn apple(name: &str) -> Option<(String, String)> {
    let path = fixtures::make(name)?;
    let out = Command::new(env!("CARGO_BIN_EXE_footagefix"))
        .args(["--json", "diagnose"])
        .arg(&path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let d = text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|v| v.get("diagnosis").cloned())
        .unwrap_or_else(|| panic!("{name}: no diagnosis in {text}"));
    let get = |k: &str| {
        let p = &d["decode"][k]["plays"];
        let detail = p["reason"]["kind"]
            .as_str()
            .or(p["why"]["kind"].as_str())
            .or(p["issues"][0]["kind"].as_str());
        match detail {
            Some(x) => format!("{}:{x}", p["kind"].as_str().unwrap_or("none")),
            None => p["kind"].as_str().unwrap_or("none").to_string(),
        }
    };
    Some((get("apple"), get("apple_pro")))
}

#[test]
fn avfoundation_answers_for_each_kind_of_file() {
    // (file, plain, pro)
    let want = [
        ("h264_aac_faststart.mp4", "yes", "yes"),
        // ffmpeg's default HEVC label: QuickTime refuses the label, not the file.
        (
            "hevc_hev1.mp4",
            "no:label_not_accepted",
            "no:label_not_accepted",
        ),
        // VP9 needs the supplemental decoder, which only the pro mode registers.
        ("vp9_aac.mp4", "no:codec_not_supported", "yes"),
        // MXF needs the professional format readers.
        ("mpeg2_pcm.mxf", "no:container_not_supported", "yes"),
        (
            "h264_aac.mkv",
            "no:container_not_supported",
            "no:container_not_supported",
        ),
        // Damage in the first second that ffmpeg also sees.
        ("damaged_zeroed_middle.mp4", "no:damage", "no:damage"),
        // A complete file with a download name plays once renamed.
        (
            "complete.mp4.part",
            "with_issues:needs_rename",
            "with_issues:needs_rename",
        ),
    ];
    let mut ran = 0;
    for (name, plain, pro) in want {
        let Some(got) = apple(name) else {
            eprintln!("skipped {name}: this ffmpeg cannot make it");
            continue;
        };
        ran += 1;
        // The MXF reader comes with Apple's Pro Video Formats (or Final Cut Pro). A Mac without
        // it rightly says no in both modes.
        if name.ends_with(".mxf") && got.0 == plain && got.1 == plain {
            eprintln!("{name}: this Mac has no professional format readers");
            continue;
        }
        assert_eq!(got, (plain.to_string(), pro.to_string()), "{name}");
    }
    if ran == 0 {
        eprintln!("skipped: no ffmpeg to make fixtures");
    }
}
