//! When nothing tells which tones are right, the settings of most cameras are taken. They must not bring
//! the speed of those cameras. The clips and the bank of built-in settings are made at test time; skipped
//! when ffmpeg is missing or lacks x264.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

/// Four seconds with one keyframe, so that the pictures cannot tell. `cqm`: x264's table for the
/// picture detail.
fn make(path: &Path, pattern: &str, cqm: &str, rate: u32) -> bool {
    let params = format!("cqm={cqm}:keyint=200:min-keyint=200:scenecut=0");
    let ok = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{pattern}=size=640x360:rate={rate}:duration=4"))
        .args(["-vf", "noise=alls=8:allf=t", "-pix_fmt", "yuv420p"])
        .args(["-c:v", "libx264", "-x264-params", &params])
        .arg(path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or x264 is missing; skipped");
    }
    ok
}

#[test]
fn guessed_tones_do_not_change_the_speed() {
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    let broken = at("broken.mp4");
    if !make(&broken, "testsrc2", "flat", 30) {
        return;
    }
    let mut b = std::fs::read(&broken).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    b.truncate(moov);
    std::fs::write(&broken, b).unwrap();
    // The camera of the recording, and two others with another table and speed.
    let mut list = Vec::new();
    for (model, pattern, cqm, rate) in [
        ("TESTCAM-100", "testsrc2", "flat", 30),
        ("TESTCAM-200", "testsrc", "jvt", 24),
        ("TESTCAM-300", "testsrc", "jvt", 24),
    ] {
        let p = at(&format!("{model}.mp4"));
        assert!(make(&p, pattern, cqm, rate));
        list.push(footagefix_core::bank::harvest(&p, "Test", model).unwrap());
    }
    let bank = at("bank.json");
    let known = footagefix_core::bank::GeneralBank {
        version: 1,
        profiles: list,
    };
    std::fs::write(&bank, serde_json::to_string(&json!(known)).unwrap()).unwrap();
    let out = at("out.mp4");
    let folder = at("result");
    std::fs::create_dir(&folder).unwrap();
    // Alone in a folder: the clips above must not be found nearby.
    let alone = folder.join("broken.mp4");
    std::fs::rename(&broken, &alone).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_footagefix"))
        .env("FOOTAGEFIX_PROFILE_BANK", &bank)
        .args(["fix", "--json"])
        .arg(&alone)
        .arg("-o")
        .arg(&out)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    let fix = (text.lines())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["event"] == "result")
        .unwrap_or_else(|| panic!("no result: {text}"))["fix"]
        .clone();
    assert_eq!(fix["result"], "repaired", "{}", fix["summary"]);
    let lost = fix["lost"].as_array().unwrap();
    assert!(lost.iter().any(|l| l["kind"] == "tones"), "{lost:?}");
    let source = fix["settings_source"]["detail"].as_str().unwrap();
    assert!(source.contains(" + picture of "), "{source}");
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=duration", "-of", "csv=p=0"])
        .arg(&out)
        .output()
        .unwrap();
    let seconds: f64 = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
    assert!((seconds - 4.0).abs() < 0.1, "{seconds} s, {source}");
}
