//! A rebuilt AAC sample that holds two frames is split, so the sound never overlaps itself.
//!
//! The scanner finds AAC frame boundaries from clues. A tiny frame right after a real one,
//! at the end of a sound chunk, does not look like it continues the stream, so the scanner
//! kept the real frame and the tiny one as one sample. ffmpeg's decoder made two frames from
//! that packet, and the second one had no time of its own: `ffmpeg -v error -i out.mp4 -f
//! null -` printed "non monotonically increasing dts ... 238592 >= 238592". An iPhone clip
//! whose last frame is 4 bytes, and a cut-off ProRes clip with junk at the end of a chunk,
//! failed the same way.
//!
//! The fixture is made with ffmpeg at test time: H.264 and stereo AAC from ffmpeg's own
//! encoder. The broken copy has no index, and a silent AAC frame (9 bytes) is written after
//! three sound chunks. Skipped when this ffmpeg cannot encode H.264. Uses the ffmpeg and
//! ffprobe on the PATH, or `FOOTAGEFIX_FFMPEG` and `FOOTAGEFIX_FFPROBE`.

use std::path::{Path, PathBuf};
use std::process::Command;

use footagefix_core::mp4::atom;
use footagefix_core::pipeline::audiofit::silent_aac;
use footagefix_core::pipeline::{self, FixOptions, FixResult, StrategyId};
use footagefix_core::repair::ReferenceSource;

fn ffmpeg() -> Option<PathBuf> {
    footagefix_core::ffmpeg::ffmpeg_path()
}

fn ffprobe() -> PathBuf {
    footagefix_core::ffmpeg::ffprobe_path().unwrap()
}

/// A MOV with H.264 and stereo AAC (ffmpeg's encoder) at 48 kHz.
fn encode(out: &Path, seconds: u32, picture: &str, tone: u32) -> bool {
    let Some(ff) = ffmpeg() else {
        return false;
    };
    Command::new(ff)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{picture}=size=640x360:rate=30"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency={tone}:sample_rate=48000"))
        .arg("-t")
        .arg(seconds.to_string())
        .args(["-c:v", "libx264", "-preset", "veryfast", "-g", "30"])
        .args(["-pix_fmt", "yuv420p"])
        .args(["-c:a", "aac", "-b:a", "128k", "-ac", "2"])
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

/// Writes `src` without its `moov`, with `frame` written after the sound chunks that end at
/// 25 %, 50 % and 75 % of the chunks.
fn broken_copy(src: &Path, dst: &Path, frame: &[u8]) {
    let data = std::fs::read(src).unwrap();
    let boxes = atom::scan_top_level(&data).unwrap();
    let ftyp = boxes.iter().find(|b| b.kind.0 == *b"ftyp").unwrap();
    let mdat = boxes.iter().find(|b| b.kind.0 == *b"mdat").unwrap();
    assert_eq!(mdat.header_len, 8, "a 32-bit mdat");
    let audio = packets(src, "a");
    // Where a sound chunk ends: the next sound frame is not right after it.
    let ends: Vec<usize> = audio
        .windows(2)
        .filter(|w| w[1].0 != w[0].0 + w[0].1)
        .map(|w| (w[0].0 + w[0].1) as usize)
        .collect();
    assert!(ends.len() >= 8, "{} sound chunks", ends.len());
    let picks: Vec<usize> = (1..=3).map(|j| ends[ends.len() * j / 4]).collect();
    let payload = (mdat.offset + 8) as usize;
    let end = (mdat.offset + mdat.size) as usize;
    let mut body = Vec::new();
    let mut last = payload;
    for &e in &picks {
        body.extend_from_slice(&data[last..e]);
        body.extend_from_slice(frame);
        last = e;
    }
    body.extend_from_slice(&data[last..end]);
    let mut out = data[ftyp.offset as usize..(ftyp.offset + ftyp.size) as usize].to_vec();
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.extend_from_slice(&body);
    std::fs::write(dst, out).unwrap();
}

#[test]
fn a_tiny_frame_after_a_chunk_stays_its_own_sample() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.mov");
    let clip = dir.path().join("clip.mov");
    if !encode(&source, 20, "testsrc2", 440) || !encode(&clip, 6, "smptebars", 880) {
        eprintln!("skipped: this ffmpeg cannot encode H.264 and AAC");
        return;
    }
    let silent = silent_aac(2).unwrap();
    let n = silent.len() as u64;
    assert!(
        packets(&source, "a").iter().all(|p| p.1 != n),
        "the source has no frame of the silent frame's size"
    );
    let broken = dir.path().join("broken.mov");
    broken_copy(&source, &broken, silent);
    let out = dir.path().join("fixed.mp4");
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
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.winner, Some(StrategyId::GenericScan));

    let errors = decode_errors(&out);
    assert!(errors.is_empty(), "ffmpeg printed:\n{errors}");

    // Each silent frame is a sample of its own.
    let got = packets(&out, "a");
    let tiny = got.iter().filter(|p| p.1 == n).count();
    assert_eq!(tiny, 3, "silent frames as samples");

    let (a, v) = (duration(&out, "a"), duration(&out, "v"));
    assert!((a - v).abs() <= 1.0 / 30.0, "sound {a} s, picture {v} s");
}
