//! A camera profile made from a healthy clip holds nothing personal, and lets the engine repair a
//! recording of that camera without a healthy clip. The clips are made at test time; skipped when
//! ffmpeg is missing or lacks x264 or x265.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use footagefix_core::bank::{GeneralBank, GeneralProfile};
use serde_json::Value;

/// What the clips hold about a person and a day. No piece of it may come out.
const SECRETS: [&str; 14] = [
    "Sam",
    "Smith",
    "wedding",
    "2026",
    "05-12",
    "14:32",
    "0123456789",
    "SN-77",
    "48.85",
    "002.29",
    "Films",
    "MVI_",
    "REEL",
    "x265",
];
/// 2026-05-12 14:32:07 UTC as MP4 files count time, from 1904.
const WHEN: u32 = 1_778_596_327 + 2_082_844_800;

struct Camera {
    name: &'static str,
    ext: &'static str,
    video: &'static [&'static str],
    sound: &'static [&'static str],
}

const CAMERAS: [Camera; 2] = [
    Camera {
        name: "TESTCAM-A1",
        ext: "mp4",
        video: &[
            "-c:v",
            "libx264",
            "-x264-params",
            "keyint=15:min-keyint=15:scenecut=0:cqm=jvt:bframes=2:ref=3",
        ],
        sound: &["-c:a", "aac", "-ar", "44100", "-ac", "1"],
    },
    Camera {
        name: "TESTCAM-B2",
        ext: "mov",
        video: &[
            "-c:v",
            "libx265",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "keyint=15:min-keyint=15:scenecut=0:ctu=32:bframes=0:log-level=error",
        ],
        sound: &["-c:a", "pcm_s16le", "-ar", "48000", "-ac", "2"],
    },
];

/// A clip as the camera writes it, with a person's data in every place ffmpeg can put it.
fn record(c: &Camera, path: &Path, picture: &str, tone: u32) -> bool {
    let ok = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{picture}=size=848x480:rate=25:duration=3"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency={tone}:duration=3"))
        .args(["-vf", "noise=alls=6:allf=t", "-pix_fmt", "yuv420p"])
        .args(c.video)
        .args(c.sound)
        .args(["-timecode", "14:32:07:00", "-movflags", "use_metadata_tags"])
        .args(["-metadata", "creation_time=2026-05-12T14:32:07Z"])
        .args(["-metadata", "location=+48.8584+002.2945/"])
        .args([
            "-metadata",
            "com.apple.quicktime.location.ISO6709=+48.8584+002.2945/",
        ])
        .args(["-metadata", "title=wedding of Sam Smith"])
        .args([
            "-metadata",
            "artist=Sam Smith",
            "-metadata",
            "comment=SN-77 0123456789",
        ])
        .args(["-metadata", "com.example.serial=0123456789"])
        .args(["-metadata:s:v", "handler_name=Sam Smith SN-77"])
        .args(["-metadata:s:a", "handler_name=Sam Smith sound"])
        .args(["-metadata:s:v", "reel_name=REEL_Sam"])
        .arg(path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg, x264 or x265 is missing; skipped");
        return false;
    }
    let mut b = std::fs::read(path).unwrap();
    // The compressor name in the picture's sample entry, which ffmpeg does not let us choose.
    let moov = index_at(&b);
    let entry = [&b"avc1"[..], b"hvc1"]
        .iter()
        .find_map(|k| {
            (moov..b.len() - 4).find(|&i| &b[i..i + 4] == *k && b[i + 4..i + 10] == [0; 6])
        })
        .expect("a sample entry")
        - 4;
    b[entry + 50..entry + 60].copy_from_slice(b"\x09Sam Smith");
    // Text behind the media data, as Sony cameras write it.
    let xml = format!(
        "<Device modelName=\"{}\" serialNo=\"0123456789\"/><CreationDate value=\"2026-05-12T14:32:07\"/>",
        c.name
    );
    b.extend((xml.len() as u32 + 8).to_be_bytes());
    b.extend(b"free");
    b.extend(xml.as_bytes());
    std::fs::write(path, b).unwrap();
    true
}

fn index_at(b: &[u8]) -> usize {
    b.windows(4).rposition(|w| w == b"moov").unwrap() - 4
}

fn footagefix(args: &[&str], paths: &[&Path], bank: Option<&Path>) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_footagefix"));
    if let Some(b) = bank {
        c.env("FOOTAGEFIX_PROFILE_BANK", b);
    }
    c.args(args).args(paths).output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// A checksum of each picture.
fn pictures(p: &Path) -> Vec<String> {
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "quiet", "-i"])
        .arg(p)
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ])
        .output()
        .unwrap();
    text(&o.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| Some(l.rsplit(',').next()?.trim().to_string()))
        .collect()
}

fn sounds(p: &Path) -> usize {
    let o = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(p)
        .output()
        .unwrap();
    text(&o.stdout).lines().count()
}

/// The repair with the bank `bank` and no healthy clip: how many of the first pictures are right.
fn repair(broken: &Path, out: &Path, bank: &Path, whole: &[String]) -> (usize, Value) {
    let o = footagefix(
        &["fix", "--json", "-o", out.to_str().unwrap()],
        &[broken],
        Some(bank),
    );
    let result = text(&o.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["event"] == "result")
        .map_or(Value::Null, |v| v["fix"].clone());
    let right = if out.exists() {
        (pictures(out).iter().zip(whole))
            .take_while(|(a, b)| a == b)
            .count()
    } else {
        0
    };
    (right, result)
}

fn no_secret(what: &str, bytes: &[u8]) {
    for s in SECRETS {
        let digits = s.bytes().all(|b| b.is_ascii_digit());
        let there = (0..bytes.len()).any(|i| {
            // A year inside a longer number is a size or a place.
            let number = |at: Option<usize>| {
                at.and_then(|a| bytes.get(a))
                    .is_some_and(u8::is_ascii_digit)
            };
            bytes[i..].starts_with(s.as_bytes())
                && !(digits && (number(i.checked_sub(1)) || number(Some(i + s.len()))))
        });
        assert!(!there, "{s} is in {what}");
    }
    // The time itself, in the two lengths a file can hold it, and as Unix time.
    for t in [WHEN, WHEN - 2_082_844_800] {
        assert!(
            !bytes.windows(4).any(|w| w == t.to_be_bytes()),
            "the date is in {what}"
        );
    }
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn a_posted_profile_is_private_and_repairs_that_camera() {
    // The two cameras at the same time.
    std::thread::scope(|s| {
        for c in &CAMERAS {
            s.spawn(move || one_camera(c));
        }
    });
}

fn one_camera(c: &Camera) {
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| -> PathBuf { dir.path().join(n) };
    let clip = at(&format!("Sam Smith wedding MVI_0001.{}", c.ext));
    // Another picture and sound: the profile's own clip is not the recording to repair.
    let whole = at(&format!("whole.{}", c.ext));
    if !record(c, &clip, "testsrc", 440) || !record(c, &whole, "testsrc2", 880) {
        return;
    }
    let source = std::fs::read(&clip).unwrap();
    for s in SECRETS {
        // In the file's name, or only in MOV and HEVC files.
        if ["Films", "MVI_"].contains(&s) || (c.ext == "mp4" && ["REEL", "x265"].contains(&s)) {
            continue;
        }
        assert!(
            source.windows(s.len()).any(|w| w == s.as_bytes()),
            "{}: the clip does not hold {s}, so the test proves nothing",
            c.name
        );
    }
    assert!(source.windows(4).any(|w| w == WHEN.to_be_bytes()));

    // 1. The profile.
    let o = footagefix(&["profiles", "export"], &[&clip], None);
    let (profile, said) = (text(&o.stdout), text(&o.stderr));
    assert!(o.status.success(), "{}: {said}", c.name);
    no_secret("the profile", profile.as_bytes());
    no_secret("the messages", said.as_bytes());
    assert!(profile.contains(c.name), "{profile}");
    assert!(said.contains("camera-profile.yml"), "{said}");
    assert!(profile.len() < 12_000, "{} bytes", profile.len());
    assert_eq!(std::fs::read(&clip).unwrap(), source, "the clip changed");

    // 2. The recording, cut off before its index, cannot be repaired with the built-in bank.
    let mut b = std::fs::read(&whole).unwrap();
    b.truncate(index_at(&b) * 4 / 5);
    let broken = at(&format!("broken.{}", c.ext));
    std::fs::write(&broken, b).unwrap();
    // Alone in its folder, so that no clip nearby is found.
    let alone = at("card");
    std::fs::create_dir(&alone).unwrap();
    let broken = {
        let to = alone.join(broken.file_name().unwrap());
        std::fs::rename(&broken, &to).unwrap();
        to
    };
    for p in [&clip, &whole] {
        let hidden = tempfile::tempdir()
            .unwrap()
            .keep()
            .join(p.file_name().unwrap());
        std::fs::rename(p, &hidden).unwrap();
        if p == &whole {
            check_repair(c, dir.path(), &broken, &hidden, &profile);
        }
        std::fs::remove_dir_all(hidden.parent().unwrap()).unwrap();
    }
}

fn check_repair(c: &Camera, dir: &Path, broken: &Path, whole: &Path, profile: &str) {
    let right = pictures(whole);
    assert_eq!(right.len(), 75);
    let bank = dir.join("bank.json");
    // Git on Windows may check the file out with other line ends than the program writes.
    let built_in =
        include_str!("../../footagefix-core/profiles/general.json").replace("\r\n", "\n");
    std::fs::write(&bank, &built_in).unwrap();
    let (n, before) = repair(broken, &dir.join("before.mp4"), &bank, &right);
    assert!(
        n < 5,
        "{}: {n} pictures are right without the profile: {}",
        c.name,
        before["summary"]
    );

    // 3. A maintainer takes it from the issue.
    let issue = dir.join("issue.md");
    std::fs::write(
        &issue,
        format!("### Profile\n\n```json\n{profile}\n```\n\n### Notes\n\nnone\n"),
    )
    .unwrap();
    let o = footagefix(&["profiles", "check"], &[&issue], None);
    assert!(
        text(&o.stdout).contains("new to the built-in bank"),
        "{}",
        text(&o.stderr)
    );
    let add = || {
        footagefix(
            &[
                "profiles",
                "add",
                "--make",
                "Test",
                "--bank",
                bank.to_str().unwrap(),
            ],
            &[&issue],
            None,
        )
    };
    let o = add();
    assert!(o.status.success(), "{}", text(&o.stderr));
    let after = std::fs::read_to_string(&bank).unwrap();
    // Only one profile more at the end: a small change to review.
    let same = built_in.trim_end().trim_end_matches(['}', ']', '\n', ' ']);
    assert!(after.starts_with(same));
    let all: GeneralBank = serde_json::from_str(&after).unwrap();
    let new: &GeneralProfile = all.profiles.last().unwrap();
    assert_eq!(new.model, c.name);
    no_secret("the bank's index", &hex(&new.moov));
    no_secret("the bank's file type", &hex(&new.ftyp));
    assert!(!add().status.success(), "the same profile went in twice");

    // 4. Now the recording can be repaired, without a healthy clip.
    let out = dir.join("after.mp4");
    let (n, fix) = repair(broken, &out, &bank, &right);
    assert_eq!(
        fix["settings_source"]["kind"], "builtin_profile",
        "{}",
        fix["summary"]
    );
    assert!(
        n >= 50 && n == pictures(&out).len(),
        "{}: {n} right pictures of {}: {}",
        c.name,
        pictures(&out).len(),
        fix["summary"]
    );
    assert_eq!(sounds(&out), 1, "{}: {}", c.name, fix["summary"]);
}

#[test]
fn a_changed_profile_and_a_broken_file_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    let c = &CAMERAS[0];
    let clip = at("clip.mp4");
    if !record(c, &clip, "testsrc", 440) {
        return;
    }
    let out = at("profile.json");
    let to = ["profiles", "export", "-o", out.to_str().unwrap()];
    assert!(footagefix(&to, &[&clip], None).status.success());
    // Never over a file that is there.
    assert!(!footagefix(&to, &[&clip], None).status.success());
    let changed = std::fs::read_to_string(&out).unwrap().replace(
        "\"kind\": \"vide\"",
        "\"owner\": \"Sam\",\n \"kind\": \"vide\"",
    );
    std::fs::write(&out, changed).unwrap();
    assert!(
        !footagefix(&["profiles", "check"], &[&out], None)
            .status
            .success()
    );

    let mut b = std::fs::read(&clip).unwrap();
    b.truncate(index_at(&b));
    let broken = at("broken.mp4");
    std::fs::write(&broken, b).unwrap();
    let o = footagefix(&["profiles", "export"], &[&broken], None);
    assert!(!o.status.success() && o.stdout.is_empty());
    assert!(
        text(&o.stderr).contains("healthy file"),
        "{}",
        text(&o.stderr)
    );
}

/// A small clip with these tags.
fn tagged(path: &Path, tags: &[&str]) -> bool {
    let mut c = Command::new("ffmpeg");
    c.args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=25:duration=1")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
        .args(["-pix_fmt", "yuv420p", "-c:v", "libx264", "-c:a", "aac"]);
    for t in tags {
        c.args(["-metadata", t]);
    }
    let ok = c.arg(path).status().is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or x264 is missing; skipped");
    }
    ok
}

fn exported(clip: &Path) -> Value {
    let o = footagefix(&["profiles", "export"], &[clip], None);
    assert!(o.status.success(), "{}", text(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

/// Found in review: a title that names a camera went into the model with all its words, and so did a
/// model tag with a place, a serial number or a date in it.
#[test]
fn free_text_does_not_become_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mov");
    for (tag, model) in [
        ("title=Canon EOS R5 - Sam Smith", "Canon EOS R5"),
        ("comment=NIKON D850 of Sam 2026", "NIKON D850"),
        ("title=Canon EOS R5-Smith", "Canon EOS R5"),
        ("comment=ILCE-Sam1990 holiday", "unknown"),
        ("model=+48.8584,+2.2945", "unknown"),
        ("model=SN-12345-67890", "unknown"),
        ("model=Trip 12-05-2026", "unknown"),
        ("model=X-T5", "X-T5"),
    ] {
        if !tagged(&clip, &[tag]) {
            return;
        }
        assert_eq!(exported(&clip)["model"], model, "{tag}");
    }
}

/// Found in review: the code of an unknown sound format was in the summary, and FootageFix then refused
/// its own profile.
#[test]
fn an_unknown_code_stays_out_and_the_profile_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mov");
    if !tagged(&clip, &[]) {
        return;
    }
    let mut b = std::fs::read(&clip).unwrap();
    let moov = index_at(&b);
    let at = (moov..b.len())
        .find(|&i| b[i..].starts_with(b"mp4a"))
        .unwrap();
    b[at..at + 4].copy_from_slice(b"Sam!");
    std::fs::write(&clip, b).unwrap();
    let p = exported(&clip);
    assert!(!p.to_string().contains("Sam"), "{p}");
    let post = dir.path().join("post.json");
    std::fs::write(&post, p.to_string()).unwrap();
    let o = footagefix(&["profiles", "check"], &[&post], None);
    assert!(o.status.success(), "{}", text(&o.stderr));
}

/// Found in review: profiles from strangers that stopped the program, or were called FootageFix's own.
#[test]
fn a_crafted_profile_does_no_harm() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mov");
    if !tagged(&clip, &[]) {
        return;
    }
    let good = exported(&clip);
    let post = dir.path().join("post.json");
    let check = |name: &str, value: &str| {
        let mut p = good.clone();
        p["tracks"][0]["settings"][name] = value.into();
        std::fs::write(&post, p.to_string()).unwrap();
        footagefix(&["profiles", "check"], &[&post], None)
    };
    // The start of an `esds` box in a shorter one.
    let o = check("pasp", "0000000003000000");
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert!(!text(&o.stdout).contains("nobody changed"));
    let own = good["tracks"][0]["settings"]["avcC"].as_str().unwrap();
    let sps = usize::from_str_radix(&own[12..16], 16).unwrap() * 2;
    let words: String = b"\x67HELLO_ARBITRARY_PAYLOAD_https://evil.example"
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let stuffed = format!(
        "{}{:04x}{words}{}",
        &own[..12],
        words.len() / 2,
        &own[16 + sps..]
    );
    assert_eq!(check("avcC", &stuffed).status.code(), Some(1));
    // An `hvcC` box without any set.
    assert_eq!(
        check("hvcC", &("01".repeat(22) + "00")).status.code(),
        Some(1)
    );
}

/// Found in review: the reader's message repeated a word of the text, with codes that a terminal obeys.
#[test]
fn a_posted_text_cannot_write_to_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let post = dir.path().join("post.json");
    let word = "\\u001b[2K\\r\\u009b8mTest Camera\\n  The form is right\\u202e";
    std::fs::write(
        &post,
        format!("{{\"footagefix_camera_profile\": 1, \"{word}\": 1}}"),
    )
    .unwrap();
    for c in ["check", "add"] {
        let o = footagefix(&["profiles", c], &[&post], None);
        assert_eq!(o.status.code(), Some(1));
        let said = text(&o.stderr);
        assert!(said.contains("cannot be read"), "{said:?}");
        assert!(
            said.trim_end()
                .chars()
                .all(|c| c == ' ' || c.is_ascii_graphic()),
            "{said:?}"
        );
    }
}

/// Found in review: two clips of one camera differed in the length of the timecode sample and the
/// measured rate of the sound, and both told how long the clip is.
#[test]
fn clips_of_other_lengths_give_the_same_settings() {
    let dir = tempfile::tempdir().unwrap();
    let of = |seconds: &str| {
        let clip = dir.path().join(format!("{seconds}.mov"));
        let mut c = Command::new("ffmpeg");
        c.args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc=size=320x240:rate=25")
            .args(["-f", "lavfi", "-i", "sine=frequency=440"])
            .args(["-t", seconds, "-timecode", "01:00:00:00"])
            .args(["-pix_fmt", "yuv420p", "-c:v", "libx264", "-c:a", "aac"])
            .arg(&clip);
        c.status()
            .is_ok_and(|s| s.success())
            .then(|| exported(&clip))
    };
    let (Some(a), Some(b)) = (of("6"), of("7")) else {
        eprintln!("ffmpeg or x264 is missing; skipped");
        return;
    };
    assert_eq!(a["tracks"].as_array().unwrap().len(), 3);
    for i in 0..3 {
        for k in ["settings", "sample_ticks", "timecode"] {
            assert_eq!(a["tracks"][i][k], b["tracks"][i][k], "track {i}: {k}");
        }
    }
}

/// Found in review: `--anyway` with a profile that is there named the last one of the bank.
#[test]
fn the_same_profile_added_again_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mov");
    if !tagged(&clip, &[]) {
        return;
    }
    let bank = dir.path().join("bank.json");
    std::fs::write(&bank, "{\"version\": 1, \"profiles\": []}").unwrap();
    let post = dir.path().join("post.json");
    std::fs::write(&post, exported(&clip).to_string()).unwrap();
    let add = |model: &str| {
        let o = footagefix(
            &[
                "profiles",
                "add",
                "--anyway",
                "--make",
                "Test",
                "--model",
                model,
                "--bank",
                bank.to_str().unwrap(),
            ],
            &[&post],
            None,
        );
        assert!(o.status.success(), "{}", text(&o.stderr));
        text(&o.stdout)
    };
    let first = add("Camera A");
    let mut all: GeneralBank = serde_json::from_slice(&std::fs::read(&bank).unwrap()).unwrap();
    let mut other = all.profiles[0].clone();
    other.id = "another".into();
    other.moov.clear();
    all.profiles.push(other);
    std::fs::write(&bank, serde_json::to_string(&all).unwrap()).unwrap();
    assert!(first.contains("cameraa"), "{first}");
    let again = add("Camera A");
    assert!(
        again.contains("cameraa") && !again.contains("another"),
        "{again}"
    );
}
