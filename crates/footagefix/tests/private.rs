//! `footagefix diagnose --private`, end to end, on synthetic files only.
//!
//! The files carry distinctive names, a distinctive folder name, distinctive metadata
//! (encoder, title, location) and a distinctive string in the media data. None of them may
//! appear in the text or JSON output. A fake ffmpeg and ffprobe record every call, and the
//! private runs must not call them. The fakes are shell scripts on Unix and `.cmd` files on
//! Windows, so every test runs on both.

#[path = "../../footagefix-core/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use footagefix_core::diagnose::private::CAMERA_BRAND;
use footagefix_core::mp4::atom::{self, Atom};

const FOLDER: &str = "Private-Folder-Qx7";
const DAT: &str = "SECRET_Wedding_Smith_0001.DAT";
const CLIP: &str = "HealthySecretClip_0002.MP4";
const CUT: &str = "CutOffSecretClip_0003.MOV";
const ENCODER: &str = "LeakyEncoderZQX-9";
const TITLE: &str = "TitleSecretWQV";
const GPS: &str = "+12.3456-098.7654/";
const PAYLOAD: &str = "PayloadSecretMarker";
/// A brand code, a box code and an index box code that spell a name.
const CODES: [&str; 3] = ["ANNA", "BETH", "CARA"];
const CODED: &str = "CodedSecretClip_0004.MP4";

/// Every string that must never be printed (paths are added per test).
const SECRETS: [&str; 15] = [
    CODES[0],
    CODES[1],
    CODES[2],
    "CodedSecret",
    FOLDER,
    DAT,
    CLIP,
    CUT,
    "SECRET_Wedding",
    "HealthySecret",
    "CutOffSecret",
    ENCODER,
    TITLE,
    GPS,
    PAYLOAD,
];

/// A metadata item: `data` box with UTF-8 text.
fn item(kind: &[u8; 4], text: &str) -> Atom {
    let mut data = Vec::new();
    data.extend_from_slice(&(16 + text.len() as u32).to_be_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&1u32.to_be_bytes());
    data.extend_from_slice(&0u32.to_be_bytes());
    data.extend_from_slice(text.as_bytes());
    Atom::leaf(kind, data)
}

/// The synthetic healthy clip, with encoder, title and location metadata in `moov/udta`.
fn clip_with_metadata() -> Vec<u8> {
    let bytes = common::reference(2, &common::dat(2, 2)[16..]);
    let ftyp_len = u32::from_be_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let moov_len = u32::from_be_bytes(bytes[ftyp_len..ftyp_len + 4].try_into().unwrap()) as usize;
    let mut moov = atom::parse_atoms(&bytes[ftyp_len..ftyp_len + moov_len])
        .unwrap()
        .remove(0);
    moov.children_mut().push(Atom::container(
        b"udta",
        vec![
            item(b"\xa9too", ENCODER),
            item(b"\xa9nam", TITLE),
            item(b"\xa9xyz", GPS),
        ],
    ));
    let mut out = bytes[..ftyp_len].to_vec();
    out.extend(moov.to_bytes());
    out.extend_from_slice(&bytes[ftyp_len + moov_len..]);
    out
}

/// A QuickTime file cut off before its index: `ftyp`, then an `mdat` that runs to the end.
fn cut_off_mov() -> Vec<u8> {
    let mut f = Atom::leaf(b"ftyp", b"qt  \0\0\0\0qt  ".to_vec()).to_bytes();
    let mut payload = Vec::new();
    for i in 0..2000u32 {
        payload.extend_from_slice(PAYLOAD.as_bytes());
        payload.extend_from_slice(&i.to_be_bytes());
    }
    f.extend_from_slice(&(8 + payload.len() as u32 + 4096).to_be_bytes());
    f.extend_from_slice(b"mdat");
    f.extend(payload);
    f
}

struct Fixture {
    _tmp: tempfile::TempDir,
    folder: PathBuf,
    bin: PathBuf,
    marker: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join(FOLDER);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(DAT), common::dat(3, 2)).unwrap();
        std::fs::write(folder.join(CLIP), clip_with_metadata()).unwrap();
        std::fs::write(folder.join(CUT), cut_off_mov()).unwrap();
        for name in [DAT, CLIP, CUT] {
            read_only(&folder.join(name));
        }
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let marker = tmp.path().join("ffmpeg-was-called");
        fake_tools(&bin, &marker);
        Fixture {
            _tmp: tmp,
            folder,
            bin,
            marker,
        }
    }

    /// Runs the CLI with the fake ffmpeg and ffprobe first on `PATH` and named by the
    /// `FOOTAGEFIX_*` variables (which win over `PATH`, so every lookup finds a fake).
    fn run(&self, args: &[&str]) -> Output {
        self.run_in(args, None)
    }

    /// [`Fixture::run`] with the current folder set to `cwd`.
    fn run_in(&self, args: &[&str], cwd: Option<&Path>) -> Output {
        let mut dirs = vec![self.bin.clone()];
        dirs.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let mut c = Command::new(env!("CARGO_BIN_EXE_footagefix"));
        c.args(args)
            .env("PATH", std::env::join_paths(dirs).unwrap())
            .env("FOOTAGEFIX_FFMPEG", fake_tool(&self.bin, "ffmpeg"))
            .env("FOOTAGEFIX_FFPROBE", fake_tool(&self.bin, "ffprobe"));
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        c.output().unwrap()
    }

    fn ffmpeg_called(&self) -> bool {
        self.marker.exists()
    }

    fn folder_arg(&self) -> &str {
        self.folder.to_str().unwrap()
    }

    /// Asserts that `out` holds no name, path or metadata value.
    fn assert_private(&self, out: &Output) {
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let parent = self.folder.parent().unwrap();
        let mut secrets: Vec<String> = SECRETS.iter().map(|s| s.to_string()).collect();
        secrets.push(self.folder.display().to_string());
        secrets.push(parent.display().to_string());
        secrets.push(parent.file_name().unwrap().to_string_lossy().into_owned());
        for s in &secrets {
            assert!(!text.contains(s.as_str()), "output leaks {s:?}:\n{text}");
        }
        assert!(!text.contains('/'), "output has a path separator:\n{text}");
        assert!(
            !text.contains(std::path::MAIN_SEPARATOR_STR),
            "output has a path separator:\n{text}"
        );
    }
}

fn read_only(p: &Path) {
    let mut perm = std::fs::metadata(p).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(p, perm).unwrap();
}

/// The fake `name` in `bin`: a shell script on Unix, a `.cmd` file on Windows.
fn fake_tool(bin: &Path, name: &str) -> PathBuf {
    if cfg!(windows) {
        bin.join(format!("{name}.cmd"))
    } else {
        bin.join(name)
    }
}

/// Writes a fake ffmpeg and ffprobe that append their name to `marker` and fail.
fn fake_tools(bin: &Path, marker: &Path) {
    for name in ["ffmpeg", "ffprobe"] {
        let p = fake_tool(bin, name);
        #[cfg(windows)]
        std::fs::write(
            &p,
            format!(
                "@echo off\r\necho {name}>>\"{}\"\r\nexit /b 1\r\n",
                marker.display()
            ),
        )
        .unwrap();
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(
                &p,
                format!("#!/bin/sh\necho {name} >> '{}'\nexit 1\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

fn json_of(out: &Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().last().expect("a JSON line");
    serde_json::from_str(line).unwrap()
}

fn is_id(s: &str) -> bool {
    s.len() == 8 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// The fixture is real: a normal diagnosis reads the metadata (so a leak would show) and
/// calls the fake ffmpeg (so a call would be seen).
#[test]
fn fixture_metadata_and_fake_ffmpeg_are_seen_without_private() {
    let f = Fixture::new();
    let clip = f.folder.join(CLIP);
    let out = f.run(&["--json", "diagnose", clip.to_str().unwrap()]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(ENCODER), "{text}");
    assert!(text.contains(CLIP), "{text}");
    assert!(
        f.ffmpeg_called(),
        "the normal diagnosis did not call ffmpeg: {text}"
    );
}

#[test]
fn private_text_names_nothing() {
    let f = Fixture::new();
    let out = f.run(&["diagnose", "--private", f.folder_arg()]);
    assert!(out.status.success(), "{out:?}");
    f.assert_private(&out);
    assert!(!f.ffmpeg_called());
    let text = String::from_utf8_lossy(&out.stdout);
    let ids: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("file "))
        .collect();
    assert_eq!(ids.len(), 3, "{text}");
    assert!(ids.iter().all(|i| is_id(i)), "{ids:?}");
    // The structure is there.
    assert!(text.contains("verdict: missing_index"), "{text}");
    assert!(text.contains("container: canon_dat"), "{text}");
    assert!(text.contains("index (moov): missing"), "{text}");
    assert!(text.contains("valid data: ends at byte"), "{text}");
    assert!(text.contains("track 1 vide hvc1"), "{text}");
    assert!(text.contains("[yes ] canon_repi"), "{text}");
}

#[test]
fn private_json_names_nothing() {
    let f = Fixture::new();
    let out = f.run(&["--json", "diagnose", "--private", f.folder_arg()]);
    assert!(out.status.success(), "{out:?}");
    f.assert_private(&out);
    assert!(!f.ffmpeg_called());
    let v = json_of(&out);
    assert_eq!(v["event"], "result");
    let files = v["private"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    for e in files {
        assert!(is_id(e["id"].as_str().unwrap()), "{e}");
        assert_eq!(e["diagnosis"]["id"], e["id"]);
    }
    let dat = files
        .iter()
        .find(|e| e["diagnosis"]["container"] == "canon_dat")
        .expect("the .DAT");
    assert_eq!(dat["diagnosis"]["verdict"], "missing_index");
    assert!(dat["diagnosis"]["canon"]["pattern"].is_array());
    let cut = files
        .iter()
        .find(|e| e["diagnosis"]["container"] == "mov")
        .expect("the cut-off MOV");
    let d = &cut["diagnosis"];
    assert_eq!(d["index"]["moov"], "absent");
    assert_eq!(d["index"]["missing"][0], "moov");
    let size = d["file_size"].as_u64().unwrap();
    assert_eq!(d["valid_data"]["end"].as_u64().unwrap(), size);
    assert!(d["index"]["mdat"]["declared_payload"].as_u64().unwrap() > size);
}

#[test]
fn private_single_file_and_missing_input() {
    let f = Fixture::new();
    let dat = f.folder.join(DAT);
    let out = f.run(&["diagnose", "--private", dat.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    f.assert_private(&out);
    let missing = f.folder.join("NoSuchSecretFile.MP4");
    let out = f.run(&["--json", "diagnose", "--private", missing.to_str().unwrap()]);
    assert!(!out.status.success());
    f.assert_private(&out);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("NoSuchSecret"));
    assert_eq!(json_of(&out)["kind"], "not_found");
    assert!(!f.ffmpeg_called());
}

#[test]
fn private_repair_writes_a_new_file_and_never_replaces_one() {
    let f = Fixture::new();
    let dat = f.folder.join(DAT);
    let before = std::fs::read(&dat).unwrap();
    let out = f.run(&[
        "--json",
        "diagnose",
        "--private",
        "--repair",
        f.folder_arg(),
    ]);
    f.assert_private(&out);
    assert!(!f.ffmpeg_called());
    let v = json_of(&out);
    let files = v["private"]["files"].as_array().unwrap();
    let dat_entry = files
        .iter()
        .find(|e| e["diagnosis"]["container"] == "canon_dat")
        .unwrap();
    let r = &dat_entry["repair"];
    assert_eq!(r["id"], dat_entry["id"]);
    assert_eq!(r["result"], "repaired", "{r}");
    assert_eq!(r["written"], true);
    assert_eq!(r["winner"], "canon_repi");
    assert_eq!(r["video_frames"], 18);
    // Every file has a repair entry named by the same id as its diagnosis.
    for e in files {
        assert_eq!(e["repair"]["id"], e["id"], "{e}");
    }

    let output = f.folder.join("SECRET_Wedding_Smith_0001_repaired.MP4");
    assert!(output.is_file());
    assert_eq!(std::fs::read(&dat).unwrap(), before);
    let written = std::fs::read(&output).unwrap();

    // A second run finds the output in place and does not replace it.
    let out = f.run(&["diagnose", "--private", "--repair", f.folder_arg()]);
    f.assert_private(&out);
    assert!(!out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("error: output_exists"), "{text}");
    assert_eq!(std::fs::read(&output).unwrap(), written);
    assert_eq!(std::fs::read(&dat).unwrap(), before);
    assert!(!f.ffmpeg_called());
}

#[test]
fn repair_needs_private() {
    let f = Fixture::new();
    let out = f.run(&["diagnose", "--repair", f.folder_arg()]);
    assert!(!out.status.success());
    assert!(
        !f.folder
            .join("SECRET_Wedding_Smith_0001_repaired.MP4")
            .exists()
    );
}

/// The state of `strategy` in the private JSON of the first file.
fn strategy_state(out: &Output, strategy: &str) -> String {
    let v = json_of(out);
    let file = &v["private"]["files"][0];
    file["diagnosis"]["strategies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["strategy"] == strategy)
        .unwrap_or_else(|| panic!("no {strategy} in {file}"))["state"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Private mode reads only the paths it was given. A `.DAT` given alone, by a bare name, from
/// the folder that holds it next to a healthy clip: the clip in that (current) folder must not
/// lend its settings, so the Canon method that needs a clip does not run. Given the folder
/// itself, the clip is used (`private_repair_writes_a_new_file_and_never_replaces_one`).
#[test]
fn private_reads_only_the_given_paths_never_the_current_folder() {
    let f = Fixture::new();
    let cwd = f.folder.parent().unwrap().join("cwd-only");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::write(cwd.join(DAT), common::dat(3, 2)).unwrap();
    std::fs::write(cwd.join(CLIP), clip_with_metadata()).unwrap();

    let out = f.run_in(
        &["--json", "diagnose", "--private", "--repair", DAT],
        Some(&cwd),
    );
    f.assert_private(&out);
    assert_eq!(
        strategy_state(&out, "canon_repi"),
        "not_applicable",
        "the clip in the current folder was offered"
    );
    let v = json_of(&out);
    let r = &v["private"]["files"][0]["repair"];
    assert_ne!(
        r["winner"], "canon_repi",
        "the clip in the current folder was read: {r}"
    );
    assert!(!f.ffmpeg_called());
}

/// `--strict` replaces a camera maker's brand code with a family label and keeps the
/// standard codes; without it, the code is shown because it chooses the repair method.
#[test]
fn strict_hides_camera_brand_codes() {
    let f = Fixture::new();
    let clip = f.folder.join(CLIP);
    let plain = f.run(&["--json", "diagnose", "--private", clip.to_str().unwrap()]);
    assert!(plain.status.success(), "{plain:?}");
    let v = json_of(&plain);
    let major = v["private"]["files"][0]["diagnosis"]["index"]["major_brand"].clone();
    // The synthetic clip's brands: XFVC (a maker's code), then the standard mp42 and iso2.
    assert_eq!(major, "XFVC");
    assert_eq!(v["private"]["strict"], false);

    let strict = f.run(&[
        "--json",
        "diagnose",
        "--private",
        "--strict",
        clip.to_str().unwrap(),
    ]);
    assert!(strict.status.success(), "{strict:?}");
    f.assert_private(&strict);
    assert!(!String::from_utf8_lossy(&strict.stdout).contains("XFVC"));
    let v = json_of(&strict);
    assert_eq!(v["private"]["strict"], true);
    let i = &v["private"]["files"][0]["diagnosis"]["index"];
    assert_eq!(i["major_brand"], CAMERA_BRAND, "{i}");
    assert_eq!(
        i["compatible_brands"],
        serde_json::json!([CAMERA_BRAND, "mp42", "iso2"]),
        "{i}"
    );

    let text = f.run(&["diagnose", "--private", "--strict", clip.to_str().unwrap()]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("brand: camera brand code present (compatible: camera brand code present, 'mp42', 'iso2')"),
        "{text}"
    );
    assert!(!text.contains("XFVC"), "{text}");
    assert!(!f.ffmpeg_called());
}

#[test]
fn strict_needs_private() {
    let f = Fixture::new();
    let out = f.run(&["diagnose", "--strict", f.folder_arg()]);
    assert!(!out.status.success());
}

/// Four-character codes from a file are text too: a brand, a box and a damaged index that spell
/// names must not come through, in any mode.
#[test]
fn codes_that_spell_a_name_are_hidden() {
    let f = Fixture::new();
    let mut b = Atom::leaf(b"ftyp", b"ANNA\0\0\0\0ANNAmp42".to_vec()).to_bytes();
    b.extend(Atom::leaf(b"BETH", vec![1; 40]).to_bytes());
    b.extend(Atom::leaf(b"mdat", vec![7; 4000]).to_bytes());
    // An index whose only box claims more bytes than there are: the parser's error quotes it.
    let mut moov = Vec::new();
    moov.extend_from_slice(&900u32.to_be_bytes());
    moov.extend_from_slice(b"CARA");
    moov.extend_from_slice(&[0; 16]);
    b.extend_from_slice(&(8 + moov.len() as u32).to_be_bytes());
    b.extend_from_slice(b"moov");
    b.extend(moov);
    let p = f.folder.join(CODED);
    std::fs::write(&p, b).unwrap();
    // The codes are really in the normal report.
    let open = f.run(&["--json", "diagnose", p.to_str().unwrap()]);
    let open = String::from_utf8_lossy(&open.stdout).into_owned();
    assert!(CODES.iter().all(|c| open.contains(c)), "{open}");
    for extra in [&[][..], &["--strict"][..]] {
        for json in [&[][..], &["--json"][..]] {
            let mut args = json.to_vec();
            args.extend(["diagnose", "--private", p.to_str().unwrap()]);
            args.extend(extra);
            let out = f.run(&args);
            assert!(out.status.success(), "{out:?}");
            f.assert_private(&out);
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                text.contains("????") && text.contains("does not fit"),
                "{text}"
            );
        }
    }
}

/// A debug listing of the engine prints file names: the private report does not start with it.
#[test]
fn private_refuses_a_listing_of_names() {
    let f = Fixture::new();
    let out = Command::new(env!("CARGO_BIN_EXE_footagefix"))
        .args(["diagnose", "--private", f.folder_arg()])
        .env("FOOTAGEFIX_SETTINGS_DEBUG", "1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    f.assert_private(&out);
}
