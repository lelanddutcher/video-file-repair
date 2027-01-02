//! The search for a wrong bit in the decoder settings has a fixed budget, runs once for each file, and gives the same
//! answer on a slow computer.
//!
//! This is one test, in its own process, because it sets `FOOTAGEFIX_FFMPEG`: a script that counts how often
//! ffmpeg is started, and can hold each start.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

use footagefix_core::ffmpeg::{FFMPEG_ENV, FFPROBE_ENV, ffmpeg_path, ffprobe_path};
use footagefix_core::pipeline::{self, FixOptions, FixResult};

#[test]
fn settings_with_two_wrong_bits_are_given_up_in_time() {
    let dir = tempfile::tempdir().unwrap();
    let (Some(ffmpeg), Some(probe)) = (ffmpeg_path(), ffprobe_path()) else {
        eprintln!("ffmpeg is missing; skipped");
        return;
    };
    let clip = dir.path().join("hevc.mp4");
    let made = Command::new(&ffmpeg)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .args(["testsrc2=size=640x360:rate=25", "-t", "4"])
        .args(["-pix_fmt", "yuv420p", "-c:v", "libx265", "-preset"])
        .args(["ultrafast", "-x265-params", "log-level=error:keyint=25"])
        .args(["-tag:v", "hvc1"])
        .arg(&clip)
        .status()
        .is_ok_and(|s| s.success());
    if !made {
        eprintln!("the encoder is missing; skipped");
        return;
    }
    let (starts, script) = (dir.path().join("starts"), dir.path().join("ffmpeg"));
    let hold = dir.path().join("hold");
    let text = format!(
        "#!/bin/sh\necho >> '{}'\ncase \"$*\" in *pipe:0*) sleep $(cat '{}');; esac\nexec '{}' \"$@\"\n",
        starts.display(),
        hold.display(),
        ffmpeg.display()
    );
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: this process runs one test, and no thread reads the environment now.
    unsafe {
        std::env::set_var(FFMPEG_ENV, &script);
        std::env::set_var(FFPROBE_ENV, &probe);
    }

    let whole = std::fs::read(&clip).unwrap();
    let c = whole.windows(4).rposition(|w| w == b"hvcC").unwrap() + 4;
    // The first sequence parameter set, behind its two bytes of header.
    let sps = c + whole[c..]
        .windows(2)
        .position(|w| w == [0x42, 0x01])
        .unwrap();
    for (what, bits, slow) in [
        ("one bit", vec![(20, 0x08)], "0"),
        ("two bits", vec![(20, 0x08), (23, 0x10)], "0"),
        ("two other bits", vec![(17, 0x02), (26, 0x04)], "0"),
        ("one bit on a busy computer", vec![(20, 0x08)], "4"),
    ] {
        std::fs::write(&hold, slow).unwrap();
        let mut b = whole.clone();
        for &(i, bit) in &bits {
            b[sps + i] ^= bit;
        }
        let input = dir.path().join("broken.mp4");
        std::fs::write(&input, &b).unwrap();
        std::fs::write(&starts, "").unwrap();
        let out = dir.path().join(format!("{what}.mp4"));
        let t = Instant::now();
        let r = pipeline::fix(
            &input,
            &FixOptions {
                output: Some(out),
                ..Default::default()
            },
            &mut |_| {},
        )
        .unwrap();
        let (time, n) = (t.elapsed(), std::fs::read(&starts).unwrap().len());
        eprintln!("{what}: {:?}, {n} starts, {time:.1?}", r.result);
        if bits.len() == 1 {
            assert_eq!(r.result, FixResult::Repaired, "{what}: {:?}", r.summary);
        }
        // The search takes some hundred starts at most, whatever the file holds.
        assert!(
            slow != "0" || time < Duration::from_secs(75),
            "{what}: {time:?}"
        );
        assert!(n < 400, "{what}: ffmpeg was started {n} times");
    }
}
