//! The pipeline end to end: synthetic Canon `.DAT`s always; MP4s made with ffmpeg when it is
//! installed (those tests return early otherwise).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use footagefix_core::diagnose::{self, MoovState, VerdictKind};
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
    let dat = dir.path().join("ABC00001.DAT");
    std::fs::write(&dat, common::dat(3, 2)).unwrap();
    let reference = dir.path().join("ABC00002.MP4");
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
    assert!(out.join("ABC00001_repaired.MP4").is_file());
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
fn remux_uses_a_truncated_index_at_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "good.mp4", false) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let bytes = std::fs::read(&good).unwrap();
    // ffmpeg without faststart writes the index after the media data. Cut inside it.
    let cut = dir.path().join("cut-index.mp4");
    std::fs::write(&cut, &bytes[..bytes.len() - 80]).unwrap();
    let d = diagnose::diagnose(&cut).unwrap();
    assert_eq!(
        d.mp4.as_ref().unwrap().moov,
        MoovState::Truncated,
        "{}",
        d.verdict.message
    );
    assert!(d.moov.is_some(), "the readable part of the index is kept");
    assert!(d.video_track().is_some());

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
    assert!(frames > 0);
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, frames, "every frame in the index decodes");
    assert!(errors.trim().is_empty(), "{errors}");
}

/// Position of the first `kind` box inside the `moov` of `bytes` (ffmpeg writes the video
/// track first).
fn box_in_moov(bytes: &[u8], kind: &[u8; 4]) -> usize {
    let moov = bytes.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    moov + bytes[moov..].windows(4).position(|w| w == kind).unwrap() - 4
}

/// Cuts a non-faststart file inside the video track's table `kind`, after `entries` complete
/// entries plus half of the next one, and runs the pipeline on it.
fn fix_cut_in_table(kind: &[u8; 4], entry: usize, header: usize, entries: usize) {
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "good.mp4", false) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let bytes = std::fs::read(&good).unwrap();
    let at = box_in_moov(&bytes, kind) + 8 + header + entries * entry + entry / 2;
    let cut = dir.path().join("cut-table.mp4");
    std::fs::write(&cut, &bytes[..at]).unwrap();
    let d = diagnose::diagnose(&cut).unwrap();
    assert_eq!(d.mp4.as_ref().unwrap().moov, MoovState::Truncated);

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
    let frames = r.recovered.as_ref().unwrap().video_frames;
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, frames, "every frame written decodes");
    assert!(errors.trim().is_empty(), "{errors}");
    // Without chunk offsets the index places no sample, so the scan rebuilds the clip.
    assert_eq!(
        r.winner,
        Some(StrategyId::GenericScan),
        "{}",
        String::from_utf8_lossy(kind)
    );
    assert!(frames > 0);
}

#[test]
fn a_cut_inside_the_video_chunk_offsets_does_not_lose_the_chunks_behind_it() {
    // stco: version/flags and count (8 bytes), then 4 bytes per chunk. Cut after 3 chunks.
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "good.mp4", false) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let bytes = std::fs::read(&good).unwrap();
    let at = box_in_moov(&bytes, b"stco") + 8 + 8 + 3 * 4 + 2;
    let cut = dir.path().join("cut-stco.mp4");
    std::fs::write(&cut, &bytes[..at]).unwrap();
    let d = diagnose::diagnose(&cut).unwrap();
    let m = d.mp4.as_ref().unwrap();
    assert_eq!(m.moov, MoovState::Truncated);
    let v = d.video_track().expect("the video track is kept");
    assert!(v.samples > 0, "the complete chunks give samples");

    let r = pipeline::fix(
        &cut,
        &FixOptions {
            out_dir: Some(dir.path().join("out")),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    // The chunks whose place is lost are still in the file, and the healthy clip beside it lets the
    // scan find them.
    assert_eq!(r.winner, Some(StrategyId::GenericScan));
    let frames = r.recovered.as_ref().unwrap().video_frames;
    let whole = diagnose::diagnose(&good).unwrap();
    assert_eq!(frames, whole.video_track().unwrap().samples);
    assert!(frames > v.samples);
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, frames);
    assert!(errors.trim().is_empty(), "{errors}");
}

#[test]
fn a_cut_inside_the_video_sample_sizes_is_still_repaired() {
    // stsz: version/flags, fixed size, count (12 bytes), then 4 bytes per sample. The chunk
    // offsets come after it and are gone, so the index cannot place any sample; another
    // strategy must take over.
    fix_cut_in_table(b"stsz", 4, 12, 40);
}

#[test]
fn a_huge_moov_size_in_a_faststart_file_is_called_damaged_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "fast.mp4", true) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let mut bytes = std::fs::read(&good).unwrap();
    let moov = bytes.windows(4).position(|w| w == b"moov").unwrap() - 4;
    // One damaged byte: the index now claims about 4 GB, more than the file has.
    bytes[moov] = 0xff;
    let bad = dir.path().join("huge-moov.mp4");
    std::fs::write(&bad, &bytes).unwrap();
    let t0 = std::time::Instant::now();
    let d = diagnose::diagnose(&bad).unwrap();
    assert_eq!(d.mp4.as_ref().unwrap().moov, MoovState::Damaged);
    assert!(d.moov.is_none());
    assert_eq!(d.verdict.kind, VerdictKind::DamagedIndex);
    assert!(t0.elapsed().as_secs() < 20, "{:?}", t0.elapsed());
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
            lost_pictures: None,
            layout_fits: false,
            samples: self.0.clone(),
            unassigned: Vec::new(),
            notes: vec!["oracle scan".into()],
            ..Default::default()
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

/// A block of zeros in the middle of the media data, under an intact index: the diagnosis
/// finds it, and remux leaves out the damaged frames and the rest of their GOP.
#[test]
fn zeroed_block_under_an_intact_index_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let Some(good) = make_mp4(dir.path(), "good.mp4", true) else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let mut bytes = std::fs::read(&good).unwrap();
    let mid = bytes.len() * 55 / 100;
    bytes[mid..mid + 16 * 1024].fill(0);
    let damaged = dir.path().join("damaged.mp4");
    std::fs::write(&damaged, &bytes).unwrap();
    let d = diagnose::diagnose(&damaged).unwrap();
    assert_eq!(
        d.verdict.kind,
        VerdictKind::DamagedData,
        "{}",
        d.verdict.message
    );
    let check = d.mp4.as_ref().unwrap().data_check.as_ref().unwrap();
    assert!(check.damaged_samples > 0 && check.complete);

    let out = dir.path().join("out");
    let r = pipeline::fix(
        &damaged,
        &FixOptions {
            out_dir: Some(out.clone()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.winner, Some(StrategyId::Remux));
    let rec = r.recovered.as_ref().unwrap();
    assert!(
        rec.video_frames >= 60 && rec.video_frames < 120,
        "{}",
        rec.video_frames
    );
    // The picture holds still over the gap: the length stays 4 s, in sync with the sound.
    assert!((rec.seconds - 4.0).abs() < 0.1, "{}", rec.seconds);
    assert!(r.lost.iter().any(|l| l.message.contains("damaged")));
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, rec.video_frames);
    assert!(errors.trim().is_empty(), "{errors}");
}

/// A fragmented MP4 cut inside its last fragment keeps every complete fragment and the
/// samples of the last one that are in the file.
#[test]
fn fragmented_mp4_cut_in_its_last_fragment_is_trimmed() {
    let dir = tempfile::tempdir().unwrap();
    let Some(ff) = ffmpeg() else {
        eprintln!("ffmpeg not installed; skipped");
        return;
    };
    let frag = dir.path().join("frag.mp4");
    let ok = Command::new(ff)
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=640x360:rate=30")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args([
            "-t", "4", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "30",
        ])
        .args(["-c:a", "aac", "-shortest"])
        .args(["-movflags", "+frag_keyframe+empty_moov+default_base_moof"])
        .arg(&frag)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    // The healthy fragmented file works as a reference (durations from its fragments).
    let reference = footagefix_core::mp4::reference::Reference::open(&frag).unwrap();
    assert!(reference.video_track().unwrap().sample_delta > 0);

    let bytes = std::fs::read(&frag).unwrap();
    let cut = dir.path().join("cut.mp4");
    std::fs::write(&cut, &bytes[..bytes.len() - 20_000]).unwrap();
    let d = diagnose::diagnose(&cut).unwrap();
    assert_eq!(
        d.verdict.kind,
        VerdictKind::Truncated,
        "{}",
        d.verdict.message
    );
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
    assert!(frames > 60 && frames < 120, "{frames}");
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, frames);
    assert!(errors.trim().is_empty(), "{errors}");
}

/// iPhones write a provisional index (`hoov`) into the media about 10 s into a recording. A short
/// recording that was cut off holds it in its last 8 MiB, where the search once read past the end
/// of the file and gave up: the repair then guessed the settings and no picture was right.
#[test]
fn a_provisional_header_near_the_end_of_the_file_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let Some(whole) = make_mp4(dir.path(), "a.mp4", false) else {
        eprintln!("no ffmpeg with libx264; skipping");
        return;
    };
    let b = std::fs::read(&whole).unwrap();
    let boxes = atom::scan_top_level(&b).unwrap();
    let at = |kind: &[u8; 4]| {
        let x = boxes.iter().find(|x| x.kind.0 == *kind).unwrap();
        (x.offset as usize, (x.offset + x.size) as usize)
    };
    let (moov, mdat) = (at(b"moov"), at(b"mdat"));
    let mut hoov = b[moov.0..moov.1].to_vec();
    hoov[4..8].copy_from_slice(b"hoov");
    // The whole recording, then the header, as if the camera stopped right after writing it.
    let mut broken = b[..mdat.1].to_vec();
    broken.extend(hoov);
    let input = dir.path().join("broken").join("cut.mp4");
    std::fs::create_dir(input.parent().unwrap()).unwrap();
    // The media box must hold the header: a size of 0 means "to the end of the file".
    broken[mdat.0..mdat.0 + 4].copy_from_slice(&[0; 4]);
    std::fs::write(&input, &broken).unwrap();

    // The header describes this very recording, so a clip a person gives does not replace it.
    for (name, reference) in [
        ("alone", ReferenceSource::Builtin),
        ("clip", ReferenceSource::File(whole.clone())),
    ] {
        let r = pipeline::fix(
            &input,
            &FixOptions {
                out_dir: Some(dir.path().join(name)),
                reference: Some(reference),
                ..Default::default()
            },
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(r.result, FixResult::Repaired, "{name}: {:?}", r.summary);
        let kind = serde_json::to_value(r.settings_source.unwrap()).unwrap()["kind"].clone();
        assert_eq!(kind, "in_file_header", "{name}");
    }
}

/// The media data can hold the index of another video. Its settings must not beat the right clip.
#[test]
fn the_header_of_another_video_does_not_beat_the_right_clip() {
    let dir = tempfile::tempdir().unwrap();
    let Some(whole) = make_mp4(dir.path(), "a.mp4", false) else {
        eprintln!("no ffmpeg with libx264; skipping");
        return;
    };
    // Another video: another size and another way of coding the numbers.
    let other = dir.path().join("other.mp4");
    let made = Command::new(ffmpeg().unwrap())
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=1280x720:rate=30")
        .args(["-t", "1", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .args(["-x264-params", "cabac=0:8x8dct=0"])
        .arg(&other)
        .status()
        .unwrap();
    assert!(made.success());
    let b = std::fs::read(&whole).unwrap();
    let o = std::fs::read(&other).unwrap();
    let span = |b: &[u8], kind: &[u8; 4]| {
        let boxes = atom::scan_top_level(b).unwrap();
        let x = boxes.iter().find(|x| x.kind.0 == *kind).unwrap();
        (x.offset as usize, (x.offset + x.size) as usize)
    };
    let (mdat, moov) = (span(&b, b"mdat"), span(&o, b"moov"));
    let mut hoov = o[moov.0..moov.1].to_vec();
    hoov[4..8].copy_from_slice(b"hoov");
    let mut broken = b[..mdat.1].to_vec();
    broken.extend(hoov);
    broken[mdat.0..mdat.0 + 4].copy_from_slice(&[0; 4]);
    let input = dir.path().join("broken").join("cut.mp4");
    std::fs::create_dir(input.parent().unwrap()).unwrap();
    std::fs::write(&input, &broken).unwrap();
    let r = pipeline::fix(
        &input,
        &FixOptions {
            out_dir: Some(dir.path().join("out")),
            reference: Some(ReferenceSource::File(whole.clone())),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    let kind = serde_json::to_value(r.settings_source.unwrap()).unwrap()["kind"].clone();
    assert_eq!(kind, "user_clip", "{:?}", r.summary);
    let (decoded, errors) = decoded_frames(r.output.as_ref().unwrap());
    assert_eq!(decoded, 120);
    assert!(errors.trim().is_empty(), "{errors}");
}

/// Uncompressed sound has one table entry per sample point: 30 s are 1.4 million samples of one
/// size. The check of the finished file must not take that for a damaged count.
#[test]
fn a_repair_with_a_long_uncompressed_sound_track_is_accepted() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let whole = dir.path().join("whole.mov");
    let made = Command::new(ff)
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x180:rate=25,noise=alls=12:allf=t")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args(["-t", "30", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .args(["-g", "25", "-c:a", "pcm_s16le"])
        .arg(&whole)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        return;
    }
    let bytes = std::fs::read(&whole).unwrap();
    let moov = box_in_moov(&bytes, b"moov");
    let cut = dir.path().join("cut.mov");
    std::fs::write(&cut, &bytes[..moov]).unwrap();
    let r = pipeline::fix(
        &cut,
        &FixOptions {
            out_dir: Some(dir.path().join("out")),
            reference: Some(ReferenceSource::File(whole)),
            score: no_decode(),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    assert_eq!(r.recovered.as_ref().unwrap().video_frames, 750);
}
