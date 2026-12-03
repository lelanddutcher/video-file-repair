//! The Windows check through the real helper (playability design, PR 7). Windows only.
//!
//! The CLI serves as the helper (`footagefix __footagefix_avprobe mf`). Fixtures are made with
//! ffmpeg at test time; the test is skipped without ffmpeg.

#![cfg(windows)]

#[path = "../../footagefix-core/tests/common/fixtures.rs"]
mod fixtures;

use std::process::Command;

/// The `windows_media` result of a file, from `footagefix --json diagnose`, as
/// `kind[:detail]`.
fn windows_media(name: &str) -> Option<String> {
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
    let p = &d["decode"]["windows_media"]["plays"];
    let detail = p["reason"]["kind"]
        .as_str()
        .or(p["why"]["kind"].as_str())
        .or(p["issues"][0]["kind"].as_str());
    Some(match detail {
        Some(x) => format!("{}:{x}", p["kind"].as_str().unwrap_or("none")),
        None => p["kind"].as_str().unwrap_or("none").to_string(),
    })
}

#[test]
fn media_foundation_answers_for_each_kind_of_file() {
    // (file, the answers this host may give). HEVC needs a Store extension: with it the file
    // plays; without it the answer names the extension.
    let want: [(&str, &[&str]); 6] = [
        ("h264_aac_faststart.mp4", &["yes"]),
        ("hevc_hev1.mp4", &["yes", "with_issues:needs_extension"]),
        ("h264_aac.mkv", &["yes"]),
        ("wmv2_wma.wmv", &["yes"]),
        ("mpeg2_pcm.mxf", &["no:container_not_supported"]),
        ("dnxhr_hq_pcm.mov", &["no:codec_not_supported"]),
    ];
    let mut ran = 0;
    for (name, ok) in want {
        let Some(got) = windows_media(name) else {
            eprintln!("skipped {name}: this ffmpeg cannot make it");
            continue;
        };
        ran += 1;
        eprintln!("{name}: {got}");
        assert!(
            ok.contains(&got.as_str()),
            "{name}: {got}, want one of {ok:?}"
        );
    }
    if ran == 0 {
        eprintln!("skipped: no ffmpeg to make fixtures");
    }
}
