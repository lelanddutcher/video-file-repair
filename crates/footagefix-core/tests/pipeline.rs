//! The pipeline end to end: synthetic Canon `.DAT`s always; MP4s made with ffmpeg when it is
//! installed (those tests return early otherwise).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use footagefix_core::diagnose::{self, VerdictKind};
use footagefix_core::mp4::atom;
use footagefix_core::mp4::remux;
use footagefix_core::pipeline::generic::{
    ScanInput, ScanOutput, ScanProgress, ScannedSample, UnindexedScanner,
};
use footagefix_core::pipeline::{
    self, DecodeMode, FixOptions, FixResult, ScoreOptions, StrategyId,
};
use footagefix_core::read_at::{FileSource, ReadAt};
use footagefix_core::repair::ReferenceSource;

fn no_decode() -> ScoreOptions {
    ScoreOptions {
        decode: DecodeMode::Off,
    }
}

#[test]
fn canon_dat_goes_through_canon_repi() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("LAD00001.DAT");
    std::fs::write(&dat, common::dat(3, 2)).unwrap();
    let reference = dir.path().join("LAD00002.MP4");
    std::fs::write(&reference, common::reference(2, &common::dat(2, 2)[16..])).unwrap();
    let before = std::fs::read(&dat).unwrap();

    let d = pipeline::diagnose_and_plan(&dat, None).unwrap();
    assert_eq!(d.container, diagnose::Container::CanonDat);
    assert_eq!(d.verdict.kind, VerdictKind::MissingIndex);
    assert!(d.canon.is_some());

    let out = dir.path().join("out");
    let r = pipeline::fix(
        &dat,
        &FixOptions {
            out_dir: Some(out.clone()),
            score: no_decode(),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.winner, Some(StrategyId::CanonRepi));
    let rec = r.recovered.as_ref().unwrap();
    assert_eq!(rec.video_frames, 18);
    assert!(out.join("LAD00001_repaired.MP4").is_file());
    assert_eq!(std::fs::read(&dat).unwrap(), before);
    // The early stop skipped the built-in profile.
    assert!(r.repair.is_some());
}

// ---------------------------------------------------------------------------------------------
// ffmpeg-made files
// ---------------------------------------------------------------------------------------------

fn ffmpeg() -> Option<PathBuf> {
    footagefix_core::ffmpeg::ffmpeg_path()
}

/// 4 s of 640x360 H.264 (B-frames, 30 fps) + AAC. `faststart` puts the index first.
fn make_mp4(dir: &Path, name: &str, faststart: bool) -> Option<PathBuf> {
    let ff = ffmpeg()?;
    let out = dir.join(name);
    let mut c = Command::new(ff);
    c.args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=640x360:rate=30")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args([
            "-t", "4", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "30",
        ])
        .args(["-bf", "2", "-c:a", "aac", "-shortest"]);
    if faststart {
        c.args(["-movflags", "+faststart"]);
    }
    let ok = c.arg(&out).status().ok()?.success();
    ok.then_some(out)
}

fn decoded_frames(path: &Path) -> (u64, String) {
    let out = Command::new(ffmpeg().unwrap())
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-nostats",
            "-progress",
            "pipe:1",
            "-f",
            "null",
            "-",
        ])
        .output()
        .unwrap();
    let frames = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("frame="))
        .filter_map(|v| v.trim().parse().ok())
        .next_back()
        .unwrap_or(0);
    (frames, String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn diagnoses_healthy_truncated_stripped_empty_and_photo() {
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "good.mp4", true) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let bytes = std::fs::read(&good).unwrap();
    let d = diagnose::diagnose(&good).unwrap();
    assert_eq!(
        d.verdict.kind,
        VerdictKind::Healthy,
        "{}",
        d.verdict.message
    );
    assert_eq!(d.video.as_ref().unwrap().codec, "H.264");
    assert_eq!(d.estimate.as_ref().unwrap().frames, Some(120));

    let cut = dir.path().join("cut.mp4");
    std::fs::write(&cut, &bytes[..bytes.len() * 6 / 10]).unwrap();
    let d = diagnose::diagnose(&cut).unwrap();
    assert_eq!(
        d.verdict.kind,
        VerdictKind::Truncated,
        "{}",
        d.verdict.message
    );
    assert!(d.mp4.as_ref().unwrap().samples_past_end > 0);

    let stripped = dir.path().join("stripped.mp4");
    let mut b = bytes.clone();
    let at = b.windows(4).position(|w| w == b"moov").unwrap();
    b[at..at + 4].copy_from_slice(b"free");
    std::fs::write(&stripped, &b).unwrap();
    let d = diagnose::diagnose(&stripped).unwrap();
    assert_eq!(d.verdict.kind, VerdictKind::MissingIndex);

    let zero = dir.path().join("zero.mp4");
    std::fs::write(&zero, b"").unwrap();
    assert_eq!(
        diagnose::diagnose(&zero).unwrap().verdict.kind,
        VerdictKind::Empty
    );

    let jpg = dir.path().join("photo.jpg");
    let ok = Command::new(ffmpeg().unwrap())
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc",
            "-frames:v",
            "1",
        ])
        .arg(&jpg)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    assert_eq!(
        diagnose::diagnose(&jpg).unwrap().verdict.kind,
        VerdictKind::NotAVideo
    );
}

#[test]
fn remux_rebuilds_a_cut_mp4_that_decodes_completely() {
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "good.mp4", true) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let bytes = std::fs::read(&good).unwrap();
    let cut = dir.path().join("cut.mp4");
    std::fs::write(&cut, &bytes[..bytes.len() * 7 / 10]).unwrap();
    let out = dir.path().join("out");
    let r = pipeline::fix(
        &cut,
        &FixOptions {
            out_dir: Some(out.clone()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.winner, Some(StrategyId::Remux));
    let frames = r.recovered.as_ref().unwrap().video_frames;
    assert!(frames > 30 && frames < 120, "{frames}");
    assert!(!r.lost.is_empty(), "the cut-off part is reported");
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, frames, "every frame in the index decodes");
    assert!(errors.trim().is_empty(), "{errors}");
}

/// A scanner that knows the answer: the sample positions from the original index.
struct Oracle(Vec<ScannedSample>);

impl UnindexedScanner for Oracle {
    fn name(&self) -> &'static str {
        "oracle"
    }
    fn scan(
        &self,
        input: &ScanInput,
        events: &mut dyn FnMut(ScanProgress),
        _: &AtomicBool,
    ) -> footagefix_core::Result<ScanOutput> {
        assert_eq!(input.tracks.len(), 2);
        assert_eq!(input.nal_length_size, 4);
        events(ScanProgress {
            done: input.range.end - input.range.start,
            total: input.range.end - input.range.start,
        });
        Ok(ScanOutput {
            samples: self.0.clone(),
            unassigned: Vec::new(),
            notes: vec!["oracle scan".into()],
        })
    }
}

#[test]
fn generic_scan_builds_an_index_from_scanner_output() {
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "good.mp4", false) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    // The true sample positions, in file order.
    let src = FileSource::open(&good).unwrap();
    let boxes = atom::scan_top_level(&src).unwrap();
    let moov = boxes.iter().find(|b| b.kind.0 == *b"moov").unwrap();
    let tree = atom::parse_atoms(&src.read_vec(moov.offset, moov.size as usize).unwrap())
        .unwrap()
        .remove(0);
    let mut samples = Vec::new();
    for (ti, t) in remux::read_tracks(&tree, src.size())
        .into_iter()
        .enumerate()
    {
        let t = t.unwrap();
        for i in 0..t.len() {
            samples.push(ScannedSample {
                track: ti,
                offset: t.offsets[i],
                size: t.sizes[i],
                keyframe: false,
                time_hint: None,
            });
        }
    }
    samples.sort_by_key(|s| s.offset);
    let video_frames = samples.iter().filter(|s| s.track == 0).count() as u64;

    // The broken file: same bytes, index renamed away.
    let mut b = std::fs::read(&good).unwrap();
    let at = moov.offset as usize + 4;
    b[at..at + 4].copy_from_slice(b"free");
    let broken = dir.path().join("broken.mp4");
    std::fs::write(&broken, &b).unwrap();

    let out = dir.path().join("out");
    let without = pipeline::fix(
        &broken,
        &FixOptions {
            out_dir: Some(out.clone()),
            reference: Some(ReferenceSource::File(good.clone())),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    // Until the scanner lands, the strategy says so and nothing is written.
    if pipeline::default_scanner().is_none() {
        assert_eq!(without.result, FixResult::Failed);
    }

    let r = pipeline::fix(
        &broken,
        &FixOptions {
            out_dir: Some(out.clone()),
            reference: Some(ReferenceSource::File(good.clone())),
            scanner: Some(Arc::new(Oracle(samples))),
            overwrite: true,
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.winner, Some(StrategyId::GenericScan));
    assert_eq!(r.recovered.as_ref().unwrap().video_frames, video_frames);
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, video_frames);
    assert!(errors.trim().is_empty(), "{errors}");
}
