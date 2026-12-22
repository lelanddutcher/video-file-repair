//! Two identical AAC frames in a row stay two samples when the generic scan rebuilds a clip.
//!
//! An iPhone starts its sound with two identical priming frames of about half the usual
//! frame size. The scanner used to keep the frame end closest to the reference's mean frame
//! size, so the pair became one sample. The decoder then made two frames from that one
//! packet, and `ffmpeg -v error -i out.mp4 -f null -` printed "non monotonically increasing
//! dts ... 1024 >= 1024".
//!
//! The fixture is made with ffmpeg at test time: Apple's AAC encoder (`aac_at`, macOS only)
//! at a constant 96 kb/s, whose priming frame is about half the mean, so the reference looks
//! rate-controlled. The broken copy has no index, and its first sound frame is written twice,
//! as an iPhone does. A second copy also has a block of zeros in the middle. Skipped when this
//! ffmpeg has no `aac_at` encoder. Uses the ffmpeg and ffprobe on the PATH, or
//! `FOOTAGEFIX_FFMPEG` and `FOOTAGEFIX_FFPROBE`.

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::mp4::atom;
use footagefix_core::pipeline::{self, FixOptions, FixResult, StrategyId};
use footagefix_core::repair::ReferenceSource;

fn ffmpeg() -> Option<PathBuf> {
    footagefix_core::ffmpeg::ffmpeg_path()
}

fn ffprobe() -> PathBuf {
    footagefix_core::ffmpeg::ffprobe_path().unwrap()
}

/// A MOV with H.264 and stereo AAC from Apple's encoder at 44.1 kHz, constant 96 kb/s.
fn encode(out: &Path, seconds: u32, picture: &str, tone: u32) -> bool {
    let Some(ff) = ffmpeg() else {
        return false;
    };
    Command::new(ff)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{picture}=size=640x360:rate=30"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency={tone}:sample_rate=44100"))
        .arg("-t")
        .arg(seconds.to_string())
        .args(["-c:v", "libx264", "-preset", "veryfast", "-g", "30"])
        .args(["-pix_fmt", "yuv420p"])
        .args([
            "-c:a",
            "aac_at",
            "-aac_at_mode",
            "cbr",
            "-b:a",
            "96k",
            "-ac",
            "2",
        ])
        .arg(out)
        .status()
        .is_ok_and(|s| s.success())
}

/// `pos,size` of each packet of the first stream of `kind` (`a` or `v`).
fn packets(path: &Path, kind: &str) -> Vec<(u64, u64)> {
    let o = Command::new(ffprobe())
        .args(["-v", "error", "-select_streams", &format!("{kind}:0")])
        .args(["-show_entries", "packet=pos,size", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.trim().trim_end_matches(',').split(',');
            let size = it.next()?.parse().ok()?;
            let pos = it.next()?.parse().ok()?;
            Some((pos, size))
        })
        .collect()
}

/// Duration in seconds of the first stream of `kind`.
fn duration(path: &Path, kind: &str) -> f64 {
    let o = Command::new(ffprobe())
        .args(["-v", "error", "-select_streams", &format!("{kind}:0")])
        .args(["-show_entries", "stream=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().parse().unwrap()
}

/// What `ffmpeg -v error -i <path> -f null -` prints.
fn decode_errors(path: &Path) -> String {
    let o = Command::new(ffmpeg().unwrap())
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Writes `src` without its `moov`, with the first sound frame written twice and, when
/// `zero` is set, 64 KiB of zeros at 60 % of the media data. Returns the first frame's size.
fn broken_copy(src: &Path, dst: &Path, zero: bool) -> u64 {
    let data = std::fs::read(src).unwrap();
    let boxes = atom::scan_top_level(&data).unwrap();
    let ftyp = boxes.iter().find(|b| b.kind.0 == *b"ftyp").unwrap();
    let mdat = boxes.iter().find(|b| b.kind.0 == *b"mdat").unwrap();
    assert_eq!(mdat.header_len, 8, "a 32-bit mdat");
    let (pos, size) = packets(src, "a")[0];
    let payload = (mdat.offset + 8) as usize;
    let end = (mdat.offset + mdat.size) as usize;
    let (pos, size) = (pos as usize, size as usize);
    assert!(pos >= payload && pos + size <= end);

    let mut body = data[payload..pos + size].to_vec();
    body.extend_from_slice(&data[pos..pos + size]);
    body.extend_from_slice(&data[pos + size..end]);
    if zero {
        let at = body.len() * 3 / 5;
        body[at..at + 65536].fill(0);
    }
    let mut out = data[ftyp.offset as usize..(ftyp.offset + ftyp.size) as usize].to_vec();
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.extend_from_slice(&body);
    std::fs::write(dst, out).unwrap();
    size as u64
}

#[test]
fn identical_priming_frames_stay_two_samples() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.mov");
    let clip = dir.path().join("clip.mov");
    if !encode(&source, 20, "testsrc2", 440) || !encode(&clip, 6, "smptebars", 880) {
        eprintln!("skipped: this ffmpeg cannot encode with aac_at");
        return;
    }
    // The fixture must look like the iPhone case: a rate-controlled reference (its smallest
    // frame at least half the mean) and a priming frame closer to half the mean than to it.
    let sizes: Vec<u64> = packets(&clip, "a").iter().map(|p| p.1).collect();
    let mean = sizes.iter().sum::<u64>() as f64 / sizes.len() as f64;
    let min = *sizes.iter().min().unwrap() as f64;
    let first = packets(&source, "a")[0].1 as f64;
    assert!(min >= mean / 2.0, "min {min}, mean {mean}");
    assert!(
        first < mean * 2.0 / 3.0 && first > mean / 2.0,
        "first {first}, mean {mean}"
    );
    let source_sizes: Vec<u64> = packets(&source, "a").iter().map(|p| p.1).collect();

    for zero in [false, true] {
        let name = if zero { "zeroed" } else { "noindex" };
        let broken = dir.path().join(format!("{name}.mov"));
        let dup = broken_copy(&source, &broken, zero);
        let out = dir.path().join(format!("{name}_fixed.mp4"));
        let r = pipeline::fix(
            &broken,
            &FixOptions {
                output: Some(out.clone()),
                reference: Some(ReferenceSource::File(clip.clone())),
                ..Default::default()
            },
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(r.result, FixResult::Repaired, "{name}: {:?}", r.summary);
        assert_eq!(r.winner, Some(StrategyId::GenericScan), "{name}");

        let errors = decode_errors(&out);
        // The zeros also destroy frames that later ones refer to. Whether ffmpeg complains about
        // the picture (or a sound frame cut in two) after them depends on where the encoder put
        // its frames, so that copy is only checked for what this test is about: sound times.
        let errors: String = errors
            .lines()
            .filter(|l| !zero || l.contains("monoton"))
            .collect();
        assert!(errors.is_empty(), "{name}: ffmpeg printed:\n{errors}");

        let got: Vec<u64> = packets(&out, "a").iter().map(|p| p.1).collect();
        assert_eq!(got[0], dup, "{name}: first frame");
        assert_eq!(got[1], dup, "{name}: its copy");
        if !zero {
            // Frame for frame the source's sound, with the copy. Frames past the end of the
            // picture may be left out.
            let mut want = vec![dup];
            want.extend(&source_sizes);
            assert!(got.len() + 8 >= want.len(), "{name}: {} frames", got.len());
            assert_eq!(got[..], want[..got.len()], "{name}: sound frame sizes");
        }

        let (a, v) = (duration(&out, "a"), duration(&out, "v"));
        assert!(
            (a - v).abs() <= 1.0 / 30.0,
            "{name}: sound {a} s, picture {v} s"
        );
    }
}
