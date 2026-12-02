//! `settings::clip_fit`: a healthy clip from the same mode reads a file with no index; a clip
//! of another codec, or a FootageFix output, does not.
//!
//! The clips are made with `ffmpeg` (libx264, libx265); the test is skipped without it. Files
//! go to `FOOTAGEFIX_SCAN_OUT`, else a temporary folder.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use footagefix_core::diagnose;
use footagefix_core::mp4::atom;
use footagefix_core::pipeline::settings::clip_fit;

fn out_dir() -> PathBuf {
    let d = std::env::var_os("FOOTAGEFIX_SCAN_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("footagefix-clip-fit"));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn encode(out: &Path, codec: &str, seconds: u32, picture: &str) -> bool {
    if out.exists() {
        return true;
    }
    Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{picture}=size=640x360:rate=30"))
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .arg("-t")
        .arg(seconds.to_string())
        .args(["-c:v", codec, "-pix_fmt", "yuv420p", "-g", "30"])
        .args(["-c:a", "aac", "-b:a", "128k"])
        .arg(out)
        .status()
        .is_ok_and(|s| s.success())
}

/// `ftyp` + `mdat` of `src`: the index removed, as a recording cut off before saving.
fn strip_index(src: &Path, dst: &Path) {
    let data = std::fs::read(src).unwrap();
    let boxes = atom::scan_top_level(&data).unwrap();
    let ftyp = boxes.iter().find(|b| b.kind.0 == *b"ftyp").unwrap();
    let mdat = boxes.iter().find(|b| b.kind.0 == *b"mdat").unwrap();
    let mut out = data[ftyp.offset as usize..(ftyp.offset + ftyp.size) as usize].to_vec();
    out.extend_from_slice(&data[mdat.offset as usize..(mdat.offset + mdat.size) as usize]);
    std::fs::write(dst, &out).unwrap();
}

#[test]
fn a_clip_of_the_same_mode_fits_and_another_codec_does_not() {
    let ok = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipped: ffmpeg is not installed");
        return;
    }
    let dir = out_dir();
    let (long, clip, hevc) = (
        dir.join("long.mp4"),
        dir.join("clip.mp4"),
        dir.join("hevc.mp4"),
    );
    if !(encode(&long, "libx264", 12, "testsrc2")
        && encode(&clip, "libx264", 3, "smptebars")
        && encode(&hevc, "libx265", 3, "smptebars"))
    {
        eprintln!("skipped: ffmpeg could not encode the clips (libx264, libx265)");
        return;
    }
    let broken = dir.join("broken.mp4");
    strip_index(&long, &broken);
    let d = diagnose::diagnose(&broken).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));

    let fit = clip_fit(&d, &clip, &cancel).expect("the same mode fits");
    assert!(fit.frames >= 3, "{fit:?}");
    assert!(fit.share > 0.5, "{fit:?}");

    // Refused by the codec family when the payload's first frames name it, else by the probe.
    let e = clip_fit(&d, &hevc, &cancel).unwrap_err();
    assert!(
        e.0.contains("HEVC") || e.0.contains("another mode"),
        "{e:?}"
    );

    let output = dir.join("clip_repaired.mp4");
    std::fs::copy(&clip, &output).unwrap();
    let e = clip_fit(&d, &output, &cancel).unwrap_err();
    assert!(e.0.contains("FootageFix output"), "{e:?}");
}
