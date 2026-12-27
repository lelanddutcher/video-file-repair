//! A healthy clip of another camera that decodes the recording without an error but gives wrong tones.
//! The clips and the bank of built-in settings are made at test time; skipped when ffmpeg is missing
//! or lacks x264.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const FLAT: &str = "TESTCAM-100";
const TABLE: &str = "TESTCAM-200";

/// Four seconds with a keyframe every `group` frames. `cqm`: x264's table for the picture detail.
fn make(path: &Path, pattern: &str, cqm: &str, group: u32) -> bool {
    make_with(path, pattern, cqm, group, "")
}

/// [`make`] with more of x264's settings.
fn make_with(path: &Path, pattern: &str, cqm: &str, group: u32, more: &str) -> bool {
    let params = format!("cqm={cqm}:keyint={group}:min-keyint={group}:scenecut=0{more}");
    let ok = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{pattern}=size=640x360:rate=30:duration=4"))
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

/// Adds the camera's name behind the media data, as Sony cameras do.
fn sign(path: &Path, model: &str) {
    let text = format!("<Device modelName=\"{model}\"/>");
    let mut b = std::fs::read(path).unwrap();
    b.extend((text.len() as u32 + 8).to_be_bytes());
    b.extend(b"free");
    b.extend(text.as_bytes());
    std::fs::write(path, b).unwrap();
}

fn cut(whole: &Path, to: &Path) {
    let mut b = std::fs::read(whole).unwrap();
    let moov = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    b.truncate(moov);
    std::fs::write(to, b).unwrap();
}

/// A checksum of each picture.
fn pictures(p: &Path) -> Vec<String> {
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "quiet", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-f", "framemd5", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| Some(l.rsplit(',').next()?.trim().to_string()))
        .collect()
}

struct Case {
    /// The recording's table, and the clip's.
    tables: [&'static str; 2],
    /// The names in the recording and in the clip.
    names: [Option<&'static str>; 2],
    group: u32,
    /// The recording repeats its settings in the stream.
    inband: bool,
}

/// The report of the repair, whether every picture is right, and the messages about tones.
fn repair(c: &Case) -> Option<(Value, bool, Vec<String>)> {
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| -> PathBuf { dir.path().join(n) };
    let (whole, clip) = (at("whole.mp4"), at("clip.mp4"));
    let more = if c.inband { ":repeat-headers=1" } else { "" };
    if !make_with(&whole, "testsrc2", c.tables[0], c.group, more)
        || !make(&clip, "testsrc", c.tables[1], c.group)
    {
        return None;
    }
    // Both cameras are known to the program.
    let mut list = Vec::new();
    for (cqm, model) in [("flat", FLAT), ("jvt", TABLE)] {
        let p = at(&format!("{cqm}.mp4"));
        assert!(make(&p, "testsrc", cqm, c.group));
        list.push(footagefix_core::bank::harvest(&p, "Test", model).unwrap());
    }
    let bank = at("bank.json");
    let known = footagefix_core::bank::GeneralBank {
        version: 1,
        profiles: list,
    };
    std::fs::write(&bank, serde_json::to_string(&json!(known)).unwrap()).unwrap();
    let broken = at("broken.mp4");
    cut(&whole, &broken);
    for (p, name) in [&broken, &clip].into_iter().zip(c.names) {
        if let Some(n) = name {
            sign(p, n);
        }
    }
    let out = at("out.mp4");
    let o = Command::new(env!("CARGO_BIN_EXE_footagefix"))
        .env("FOOTAGEFIX_PROFILE_BANK", &bank)
        .args(["fix", "--json"])
        .arg(&broken)
        .arg("--reference")
        .arg(&clip)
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
    let tones = (fix["lost"].as_array().unwrap().iter())
        .filter(|l| l["kind"] == "tones")
        .map(|l| l["message"].as_str().unwrap().to_string())
        .collect();
    Some((fix, pictures(&out) == pictures(&whole), tones))
}

#[test]
fn a_clip_with_other_tables_does_not_give_wrong_tones() {
    for tables in [["flat", "jvt"], ["jvt", "flat"]] {
        let case = Case {
            tables,
            names: [None, None],
            group: 30,
            inband: false,
        };
        let Some((fix, right, tones)) = repair(&case) else {
            return;
        };
        assert!(right, "{tables:?}: {}", fix["summary"]);
        assert_eq!(tones.len(), 1, "{tables:?}: {tones:?}");
        assert!(
            tones[0].contains("not those of this recording"),
            "{tones:?}"
        );
    }
}

#[test]
fn a_clip_of_the_same_camera_is_trusted() {
    // The pictures tell; and where they cannot, the names do.
    for (names, group) in [([None, None], 30), ([Some(TABLE), Some(TABLE)], 200)] {
        let case = Case {
            tables: ["jvt", "jvt"],
            names,
            group,
            inband: false,
        };
        let Some((fix, right, tones)) = repair(&case) else {
            return;
        };
        assert!(right, "{}", fix["summary"]);
        assert!(tones.is_empty(), "{group}: {tones:?}");
        assert_eq!(fix["settings_source"]["kind"], "user_clip");
    }
}

/// One keyframe in the whole recording: nothing can be measured.
#[test]
fn the_name_in_the_recording_decides_when_the_pictures_cannot() {
    let case = |names| Case {
        tables: ["flat", "jvt"],
        names,
        group: 200,
        inband: false,
    };
    let Some((fix, right, tones)) = repair(&case([Some(FLAT), Some(TABLE)])) else {
        return;
    };
    assert!(right, "{}", fix["summary"]);
    assert_eq!(tones.len(), 1, "{tones:?}");
    // Without a name the clip is used, and the report calls it a guess.
    let (_, _, tones) = repair(&case([None, None])).unwrap();
    assert_eq!(tones.len(), 1, "{tones:?}");
    assert!(tones[0].contains("several cameras"), "{tones:?}");
}

/// Tables that cannot be told apart, but the recording carries the clip's very settings: the clip is
/// proven right, and the label stays "Fully recovered".
#[test]
fn a_clip_with_the_recordings_own_settings_is_not_called_a_guess() {
    let case = Case {
        tables: ["jvt", "jvt"],
        names: [None, None],
        group: 200,
        inband: true,
    };
    let Some((fix, right, tones)) = repair(&case) else {
        return;
    };
    assert!(right, "{}", fix["summary"]);
    assert!(tones.is_empty(), "{tones:?}");
}
