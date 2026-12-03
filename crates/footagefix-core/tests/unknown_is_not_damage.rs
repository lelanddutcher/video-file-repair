//! A file the tool cannot check is not a damaged file (playability design, PR 1).
//!
//! Each fixture is made with ffmpeg at test time (`common::fixtures`) and diagnosed twice:
//! with the full ffmpeg on the PATH, and with the app's reduced, decode-only ffmpeg when it is
//! present (`app/src-tauri/binaries`, or `FOOTAGEFIX_REDUCED_FFMPEG`). Only a decoder that
//! meets broken data may call a file damaged; a missing decoder or container reader may not.
//!
//! This is one test, in its own process, because it sets `FOOTAGEFIX_FFMPEG`.

mod common;

use std::path::{Path, PathBuf};

use common::fixtures;
use footagefix_core::diagnose::{self, Container, VerdictKind as K};

fn reduced() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FOOTAGEFIX_REDUCED_FFMPEG") {
        return Some(PathBuf::from(p));
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/src-tauri/binaries");
    let name = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "ffmpeg-aarch64-apple-darwin",
        ("macos", "x86_64") => "ffmpeg-x86_64-apple-darwin",
        ("windows", _) => "ffmpeg-x86_64-pc-windows-msvc.exe",
        _ => return None,
    };
    Some(dir.join(name)).filter(|p| p.exists())
}

fn check(name: &str, path: &Path, pass: &str) {
    let d = diagnose::diagnose(path).unwrap_or_else(|e| panic!("{name}: {e}"));
    let k = d.verdict.kind;
    let ctx = format!("{name} ({pass}): {k:?}, {}", d.verdict.message);
    match name {
        // Healthy files in codecs a reduced ffmpeg cannot decode, or whose frames hold zero
        // padding: never "damaged".
        "vp9_aac.mp4" | "dv_pcm.mov" | "dnxhr_hq_pcm.mov" => {
            assert_eq!(k, K::Healthy, "{ctx}");
            if d.decode.first_frame_decodes.is_none() {
                assert!(
                    d.decode.unchecked.is_some(),
                    "{ctx}: says why it was not checked"
                );
            }
        }
        // Containers FootageFix cannot repair: recognised as video, never "not a video". The
        // full ffmpeg reads them and finds them healthy; a reduced build without their reader
        // cannot check them, which is not damage.
        "wmv2_wma.wmv" | "h264_aac.flv" | "ts_starts_midpacket.ts" => {
            let want = match name {
                "wmv2_wma.wmv" => Container::Asf,
                "h264_aac.flv" => Container::Flv,
                _ => Container::MpegTs,
            };
            assert_eq!(d.container, want, "{ctx}");
            if pass == "full ffmpeg" {
                assert_eq!(k, K::Healthy, "{ctx}");
            } else {
                assert!(matches!(k, K::Healthy | K::Unsupported), "{ctx}");
            }
        }
        // Real damage stays damage.
        "damaged_zeroed_middle.mp4" => assert_eq!(k, K::DamagedData, "{ctx}"),
        _ => unreachable!(),
    }
}

#[test]
fn a_file_the_tool_cannot_check_is_not_damaged() {
    let names = [
        "vp9_aac.mp4",
        "dv_pcm.mov",
        "dnxhr_hq_pcm.mov",
        "wmv2_wma.wmv",
        "h264_aac.flv",
        "ts_starts_midpacket.ts",
        "damaged_zeroed_middle.mp4",
    ];
    let files: Vec<(&str, PathBuf)> = names
        .iter()
        .filter_map(|n| match fixtures::make(n) {
            Some(p) => Some((*n, p)),
            None => {
                eprintln!("skipped {n}: this ffmpeg cannot make it");
                None
            }
        })
        .collect();
    if files.is_empty() {
        eprintln!("skipped: no ffmpeg to make fixtures");
        return;
    }
    // SAFETY (edition 2024): the only test in this process; nothing reads the environment
    // on another thread.
    unsafe { std::env::remove_var("FOOTAGEFIX_FFMPEG") };
    for (n, p) in &files {
        check(n, p, "full ffmpeg");
    }
    match reduced() {
        Some(r) => {
            unsafe { std::env::set_var("FOOTAGEFIX_FFMPEG", &r) };
            for (n, p) in &files {
                check(n, p, "reduced ffmpeg");
            }
            unsafe { std::env::remove_var("FOOTAGEFIX_FFMPEG") };
        }
        None => eprintln!("reduced ffmpeg not found: only the full pass ran"),
    }
    // A HEIC photo is a photo, never "a video whose index was not written".
    if let Some(h) = fixtures::heic() {
        let d = diagnose::diagnose(&h).unwrap();
        assert_eq!(
            (d.verdict.kind, d.container),
            (K::NotAVideo, Container::Image),
            "{}",
            d.verdict.message
        );
    }
}
