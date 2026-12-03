//! End-to-end repairs of synthetic `.DAT` files against synthetic references.

mod common;

use std::path::Path;

use footagefix_core::Error;
use footagefix_core::mp4::reference::{Reference, TrackKind};
use footagefix_core::mp4::tables;
use footagefix_core::repair::{self, Event, ReferenceSource, RepairOptions};

fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
}

fn repair(
    dat: &Path,
    reference: &Path,
    out: &Path,
) -> footagefix_core::Result<repair::RepairReport> {
    let mut events = Vec::new();
    let r = repair::repair(
        dat,
        &ReferenceSource::File(reference.to_path_buf()),
        out,
        &RepairOptions::default(),
        &mut |e: &Event| events.push(serde_json::to_string(e).unwrap()),
    );
    // Every event must serialize to one JSON object with an "event" tag.
    assert!(events.iter().all(|e| e.starts_with("{\"event\":")));
    r
}

#[test]
fn repairs_truncated_long_gop_dat() {
    let dir = tempfile::tempdir().unwrap();
    let mut dat = common::dat(3, 2);
    let full_len = dat.len();
    // Cut the last video group after 4 complete frames plus a few bytes of the fifth.
    let last_vide = full_len - (100 + 107 + 114 + 121 + 128 + 135);
    dat.truncate(last_vide + 100 + 107 + 114 + 121 + 10);
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &dat);
    let ref_path = dir.path().join("ref.MP4");
    write(&ref_path, &common::reference(2, &common::dat(2, 2)[16..]));
    let out = dir.path().join("out.MP4");

    let report = repair(&dat_path, &ref_path, &out).unwrap();
    assert_eq!(report.video_frames, 16);
    assert!(report.reordered);
    assert_eq!(report.keyframes, 1);
    assert_eq!(report.truncation.as_ref().unwrap().dropped_samples, 2);
    // 16 frames at 25 fps = 0.64 s = 30720 audio frames per channel.
    let audio: Vec<_> = report
        .tracks
        .iter()
        .filter(|t| t.handler.0 == *b"soun")
        .collect();
    assert_eq!(audio.len(), 2);
    assert!(
        audio
            .iter()
            .all(|t| t.samples == 30720 && t.trimmed_samples == 34560 - 30720)
    );

    // The output parses as an MP4 and its tables point at the original sample bytes.
    let parsed = Reference::open(&out).unwrap();
    assert_eq!(parsed.tracks.len(), 4);
    let video = parsed.video_track().unwrap();
    assert_eq!(video.sample_count, 16);
    let out_bytes = std::fs::read(&out).unwrap();
    let locs = parsed.sample_locations(video).unwrap();
    for (i, (off, size)) in locs.iter().enumerate() {
        let expected = common::frame(0, 0, 100 + 7 * (i % 6)).len();
        assert_eq!(*size as usize, expected, "frame {i} size");
        // First 4 bytes are the NAL length prefix.
        let prefix = u32::from_be_bytes(
            out_bytes[*off as usize..*off as usize + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(prefix as usize, expected - 4);
    }
    // Composition offsets: decode POC order 0 3 1 2 5 4 needs a one-frame shift.
    let stbl = parsed
        .trak(video)
        .find(&[b"mdia", b"minf", b"stbl"])
        .unwrap();
    let ctts = tables::parse_ctts(stbl.child(b"ctts").unwrap().payload().unwrap()).unwrap();
    assert_eq!(&ctts[..6], &[1000, 3000, 0, 0, 2000, 0]);
    assert_eq!(video.edit_media_time, Some(1000));
    // The tmcd track carries the timecode samples from the .DAT.
    let tmcd = parsed
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Timecode)
        .unwrap();
    let tc = parsed.sample_locations(tmcd).unwrap();
    assert_eq!(tc.len(), 16);
    assert_eq!(
        &out_bytes[tc[7].0 as usize..tc[7].0 as usize + 4],
        &7u32.to_be_bytes()
    );
}

#[test]
fn hybrid_replaces_audio_tracks_that_do_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::dat(2, 4));
    // The clip has 2 PCM tracks; the .DAT has 4 PCM streams. The video fits.
    let ref_path = dir.path().join("ref.MP4");
    write(&ref_path, &common::reference(2, &common::dat(2, 2)[16..]));
    let out = dir.path().join("out.MP4");
    let report = repair(&dat_path, &ref_path, &out).unwrap();
    assert_eq!(report.reference_kind, repair::RefKind::Hybrid);
    assert!(
        report.synthesized.iter().any(|s| s.contains("4 x ipcm")),
        "{:?}",
        report.synthesized
    );
    let parsed = Reference::open(&out).unwrap();
    let pcm = parsed
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::PcmAudio)
        .count();
    assert_eq!(pcm, 4);
    assert!(
        report
            .tracks
            .iter()
            .all(|t| (t.duration_seconds - 0.48).abs() < 1e-9)
    );
}

#[test]
fn refuses_reference_with_other_frame_rate() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::dat(2, 2));
    // Same streams, but the clip's video runs at 50 fps (the .DAT's audio says 25 fps).
    let ref_path = dir.path().join("ref.MP4");
    write(
        &ref_path,
        &common::reference_at(2, &common::dat(2, 2)[16..], 500),
    );
    let out = dir.path().join("out.MP4");
    match repair(&dat_path, &ref_path, &out) {
        Err(Error::Incompatible { reasons, .. }) => {
            assert!(
                reasons
                    .iter()
                    .any(|r| r.detail.contains("frame rate differs")),
                "{reasons:?}"
            );
        }
        other => panic!("expected Incompatible, got {other:?}"),
    }
    assert!(!out.exists());
}

#[test]
fn chooses_compatible_reference_from_folder_and_protects_output() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::dat(2, 2));
    let refs = dir.path().join("refs");
    std::fs::create_dir(&refs).unwrap();
    // The smaller file only fits as a hybrid (4 audio tracks); the bigger one fits exactly
    // and wins. A third clip runs at another frame rate and is rejected.
    write(&refs.join("a_small.MP4"), &common::reference(4, &[]));
    // The exact match sits in a subfolder: the search is recursive.
    let sub = refs.join("day2");
    std::fs::create_dir(&sub).unwrap();
    write(
        &sub.join("b_big.mp4"),
        &common::reference(2, &common::dat(4, 2)[16..]),
    );
    write(
        &refs.join("c_fast.MP4"),
        &common::reference_at(2, &common::dat(2, 2)[16..], 500),
    );
    write(&refs.join("notes.txt"), b"not a clip");
    let out = dir.path().join("out.MP4");

    let mut rejected = 0;
    let report = repair::repair(
        &dat_path,
        &ReferenceSource::Dir(refs.clone()),
        &out,
        &RepairOptions::default(),
        &mut |e: &Event| {
            if matches!(e, Event::ReferenceRejected { .. }) {
                rejected += 1;
            }
        },
    )
    .unwrap();
    assert_eq!(rejected, 1);
    assert!(report.reference.ends_with("b_big.mp4"));
    assert_eq!(report.reference_kind, repair::RefKind::User);

    // A second run must not overwrite without permission.
    let again = repair::repair(
        &dat_path,
        &ReferenceSource::Dir(refs.clone()),
        &out,
        &RepairOptions::default(),
        &mut |_| {},
    );
    assert!(matches!(again, Err(Error::OutputExists(_))));
    let forced = RepairOptions {
        overwrite: true,
        ..Default::default()
    };
    repair::repair(
        &dat_path,
        &ReferenceSource::Dir(refs),
        &out,
        &forced,
        &mut |_| {},
    )
    .unwrap();
    // Writing over the input is always refused.
    let onto_input = repair::repair(
        &dat_path,
        &ReferenceSource::File(dir.path().join("refs/day2/b_big.mp4")),
        &dat_path,
        &forced,
        &mut |_| {},
    );
    assert!(matches!(onto_input, Err(Error::OutputIsInput)));
    // No temporary files are left behind.
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("partial"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn rejects_file_without_index() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("random.DAT");
    write(&dat_path, &vec![7u8; 100_000]);
    let ref_path = dir.path().join("ref.MP4");
    write(&ref_path, &common::reference(2, &[]));
    let err = repair(&dat_path, &ref_path, &dir.path().join("o.MP4")).unwrap_err();
    assert!(matches!(err, Error::NotADat(_)));
}

#[test]
fn explains_inputs_that_are_not_repairable() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("o.MP4");
    let run = |name: &str, bytes: &[u8]| -> Error {
        let p = dir.path().join(name);
        write(&p, bytes);
        repair::repair(
            &p,
            &ReferenceSource::Builtin,
            &out,
            &RepairOptions::default(),
            &mut |_| {},
        )
        .unwrap_err()
    };

    // 0 bytes: the data never made it into the file.
    let e = run("empty.DAT", &[]);
    assert!(matches!(e, Error::EmptyDat { .. }), "{e}");
    let msg = e.to_string();
    assert!(
        msg.contains("the data isn't in this file")
            && msg.contains("footagefix scan")
            && msg.contains("PhotoRec"),
        "{msg}"
    );
    // Only zeros: same advice.
    let e = run("zeros.DAT", &vec![0u8; 4096]);
    assert!(matches!(e, Error::EmptyDat { .. }), "{e}");

    // Video CD .dat (RIFF/CDXA) and MPEG program streams are not Canon files.
    let mut vcd = b"RIFF\x00\x10\x00\x00CDXAfmt ".to_vec();
    vcd.resize(4096, 1);
    let e = run("AVSEQ01.DAT", &vcd);
    assert!(
        e.to_string().starts_with("this isn't a Canon camera file"),
        "{e}"
    );
    let mut ps = vec![0, 0, 1, 0xba];
    ps.resize(4096, 0x44);
    let e = run("MUSIC01.DAT", &ps);
    assert!(matches!(e, Error::NotCanon(_)), "{e}");

    // A Canon .DAT header without any repi index (EOS R, M50 Mark II).
    let mut eos_r = vec![
        0, 0, 0, 0, b'm', b'd', b'a', b't', 0, 0, 0, 8, b'w', b'i', b'd', b'e',
    ];
    eos_r.extend(std::iter::repeat_n(0x5a, 64 * 1024));
    let e = run("MVI_0001.DAT", &eos_r);
    assert!(matches!(e, Error::Unsupported(_)), "{e}");
    assert!(e.to_string().contains("EOS R"), "{e}");
    assert!(!out.exists());
}

#[test]
fn creation_time_comes_from_the_canon_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("A_0002D054H010203_040506C0_ABC04.DAT");
    write(&dat_path, &common::dat(2, 2));
    let ref_path = dir.path().join("ref.MP4");
    write(&ref_path, &common::reference(2, &common::dat(2, 2)[16..]));
    let out = dir.path().join("out.MP4");
    let report = repair(&dat_path, &ref_path, &out).unwrap();
    // 2001-02-03 04:05:06 local. The file's mtime is "now", so no time zone can be inferred
    // and the local time is written as is.
    assert_eq!(report.creation_time, Some(981_173_106));
    assert!(report.creation_time_source.contains("file name"));
    let parsed = Reference::open(&out).unwrap();
    let mvhd = parsed.moov.child(b"mvhd").unwrap().payload().unwrap();
    let h = tables::TimedHeader::parse(mvhd, 4).unwrap();
    assert_eq!(h.creation_time, 981_173_106 + tables::MP4_EPOCH_OFFSET);
}

#[test]
fn picks_a_harvested_profile_when_no_reference_is_given() {
    use footagefix_core::read_at::FileSource;
    use footagefix_core::{layout, profile, repi, select};

    let dir = tempfile::tempdir().unwrap();
    let ref_path = dir.path().join("ref.MP4");
    write(&ref_path, &common::reference(2, &common::dat(2, 2)[16..]));
    let p = profile::harvest(&ref_path).unwrap();
    assert_eq!(p.width, 64);
    // The profile holds settings only: no sample data from the clip's mdat.
    assert!(p.moov.len() / 2 < 4096);

    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::dat(3, 2));
    // No built-in profile runs at 25 fps: a clear refusal, not a guess.
    let e = repair::repair(
        &dat_path,
        &ReferenceSource::Builtin,
        &dir.path().join("o.MP4"),
        &RepairOptions::default(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(e, Error::NoProfile { .. }), "{e}");

    // With the harvested profile in the bank, it is chosen.
    let src = FileSource::open(&dat_path).unwrap();
    let index = repi::walk(&src, &mut |_| true).unwrap();
    let lay = layout::analyze(&src, &index, "clip.DAT");
    let bank = vec![p.clone()];
    let c = select::choose_profile_from(&src, &index, &lay, &bank, &mut |_| {}).unwrap();
    assert_eq!(c.kind, repair::RefKind::Profile);
    assert!(c.label.contains(&p.id));

    // A profile at another frame rate is not even tried.
    let mut other = p;
    other.timescale = 50_000;
    let Err(e) = select::choose_profile_from(&src, &index, &lay, &[other], &mut |_| {}) else {
        panic!("a profile at another frame rate was accepted");
    };
    assert!(e.to_string().contains("other frame rate"), "{e}");
}

#[test]
fn search_reports_a_verdict_for_every_clip() {
    use footagefix_core::read_at::FileSource;
    use footagefix_core::{layout, repi, select};

    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::dat(2, 2));
    let refs = dir.path().join("refs");
    std::fs::create_dir(&refs).unwrap();
    write(&refs.join("a_small.MP4"), &common::reference(4, &[]));
    write(
        &refs.join("c_fast.MP4"),
        &common::reference_at(2, &common::dat(2, 2)[16..], 500),
    );
    // Our own output is never a candidate.
    write(&refs.join("x_repaired.MP4"), &common::reference(2, &[]));

    let src = FileSource::open(&dat_path).unwrap();
    let index = repi::walk(&src, &mut |_| true).unwrap();
    let lay = layout::analyze(&src, &index, "clip.DAT");
    let found = select::search_references(
        &src,
        &index,
        &lay,
        &[refs],
        &select::SearchOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(found.found, 2);
    assert_eq!(found.checked(), 2);
    // The 4-track clip fits as a hybrid; its rebuilt sound is explained in plain words.
    let chosen = found.chosen.as_ref().expect("hybrid chosen");
    assert_eq!(chosen.kind, repair::RefKind::Hybrid);
    match &found.candidates[0].verdict {
        select::Verdict::VideoOnly { rebuilt } => {
            assert!(
                rebuilt
                    .iter()
                    .any(|r| r.starts_with("Sound settings were rebuilt")),
                "{rebuilt:?}"
            );
        }
        v => panic!("expected VideoOnly, got {v:?}"),
    }
    // The other clip runs at another frame rate: plain reason, technical detail kept.
    match &found.candidates[1].verdict {
        select::Verdict::Skipped { reason } => {
            assert!(reason.user.contains("frames per second"), "{reason:?}");
            assert!(!reason.user.contains("repi"), "{reason:?}");
            assert!(reason.detail.contains("frame rate differs"), "{reason:?}");
        }
        v => panic!("expected Skipped, got {v:?}"),
    }
}

#[test]
fn reuses_an_index_read_earlier() {
    use footagefix_core::inspect;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::dat(2, 2));
    let ref_path = dir.path().join("ref.MP4");
    write(&ref_path, &common::reference(2, &common::dat(2, 2)[16..]));

    let (summary, index) =
        inspect::inspect_with(&dat_path, &RepairOptions::default(), &mut |_| {}).unwrap();
    // The duration estimate is complete video frames divided by the frame rate.
    let fps = summary.estimated_fps.unwrap();
    let secs = summary.estimated_seconds.unwrap();
    assert!((secs - summary.video_frames as f64 / fps).abs() < 1e-9);

    let opts = RepairOptions {
        index: Some(Arc::new(index)),
        ..Default::default()
    };
    let mut indexing = 0;
    let report = repair::repair(
        &dat_path,
        &ReferenceSource::File(ref_path),
        &dir.path().join("out.MP4"),
        &opts,
        &mut |e: &Event| {
            if matches!(
                e,
                Event::Phase {
                    phase: repair::Phase::Indexing,
                    ..
                }
            ) {
                indexing += 1;
            }
        },
    )
    .unwrap();
    assert_eq!(indexing, 0, "the index was walked again");
    assert_eq!(report.video_frames, summary.video_frames);
    assert!(report.settings.contains("ref.MP4"), "{}", report.settings);
}

#[test]
fn auto_tries_clips_next_to_the_dat_first() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::dat(2, 2));
    write(
        &dir.path().join("next.MP4"),
        &common::reference(2, &common::dat(2, 2)[16..]),
    );
    let report = repair::repair(
        &dat_path,
        &ReferenceSource::Auto,
        &dir.path().join("out.MP4"),
        &RepairOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.reference.ends_with("next.MP4"));

    // Without a clip next to it, Auto falls back to the profiles (none fits 25 fps).
    let lone = tempfile::tempdir().unwrap();
    let dat2 = lone.path().join("clip.DAT");
    write(&dat2, &common::dat(2, 2));
    let e = repair::repair(
        &dat2,
        &ReferenceSource::Auto,
        &lone.path().join("out.MP4"),
        &RepairOptions::default(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(e, Error::NoProfile { .. }), "{e}");
    let m = e.user_message();
    assert_eq!(m.kind, "no_profile");
    assert!(m.next_step.contains("clip"), "{m:?}");
}

#[test]
fn user_messages_have_no_format_jargon() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.DAT");
    write(&empty, &[]);
    let e = repair::repair(
        &empty,
        &ReferenceSource::Builtin,
        &dir.path().join("o.MP4"),
        &RepairOptions::default(),
        &mut |_| {},
    )
    .unwrap_err();
    let m = e.user_message();
    assert_eq!(m.kind, "empty_dat");
    assert!(m.next_step.contains("PhotoRec"), "{m:?}");
    assert!(m.next_step.contains("Recover from a memory card"), "{m:?}");
    assert!(m.next_step.contains("footagefix scan"), "{m:?}");

    let mut eos_r = vec![
        0, 0, 0, 0, b'm', b'd', b'a', b't', 0, 0, 0, 8, b'w', b'i', b'd', b'e',
    ];
    eos_r.extend(std::iter::repeat_n(0x5a, 64 * 1024));
    let p = dir.path().join("MVI_0001.DAT");
    write(&p, &eos_r);
    let e = repair::repair(
        &p,
        &ReferenceSource::Builtin,
        &dir.path().join("o.MP4"),
        &RepairOptions::default(),
        &mut |_| {},
    )
    .unwrap_err();
    let m = e.user_message();
    assert_eq!(m.kind, "unsupported");
    assert!(m.next_step.contains("github.com"), "{m:?}");
    for text in [&m.title, &m.message, &m.next_step] {
        assert!(
            !text.contains("repi") || text.contains("recovery index"),
            "{text}"
        );
    }
}

#[test]
fn finds_and_removes_stale_partial_files() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let stale = dir.path().join(".clip_repaired.mp4.footagefix-partial");
    write(&stale, &[1u8; 1000]);
    write(&dir.path().join("keep.mp4"), b"x");
    write(&dir.path().join("footagefix-partial"), b"x");
    // A file written just now may belong to a running repair.
    assert!(repair::find_stale_partials(dir.path(), Duration::from_secs(60)).is_empty());
    let found = repair::find_stale_partials(dir.path(), Duration::ZERO);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, stale);
    assert_eq!(found[0].bytes, 1000);
    // Only temporary files can be deleted through this helper.
    assert!(repair::remove_partials(&[dir.path().join("keep.mp4")]).is_err());
    assert_eq!(
        repair::remove_partials(std::slice::from_ref(&stale)).unwrap(),
        1000
    );
    assert!(!stale.exists());
    assert!(dir.path().join("keep.mp4").exists());
}

#[test]
fn all_intra_dat_with_long_gop_reference_keeps_every_frame() {
    use footagefix_core::mp4::atom::{self, Atom};

    // An All-Intra .DAT: every frame is an IDR picture, no reordering.
    let mut dat = vec![
        0, 0, 0, 0, b'm', b'd', b'a', b't', 0, 0, 0, 8, b'w', b'i', b'd', b'e',
    ];
    for i in 0..2u32 {
        let tc: Vec<Vec<u8>> = (0..6).map(|f| (i * 6 + f).to_be_bytes().to_vec()).collect();
        dat.extend(common::group(b"tmcd", 4, &tc));
        for c in 0..2u8 {
            let pcm: Vec<Vec<u8>> = (0..11520)
                .map(|k| vec![c, (k >> 8) as u8, k as u8])
                .collect();
            dat.extend(common::group(b"lpcm", 3, &pcm));
        }
        let frames: Vec<Vec<u8>> = (0..6).map(|k| common::frame(19, 0, 100 + 7 * k)).collect();
        dat.extend(common::group(b"vide", 0, &frames));
    }
    // A Long-GOP reference whose video edit list starts one frame in (like Canon's files).
    let bytes = common::reference(2, &[]);
    let mut atoms = atom::parse_atoms(&bytes).unwrap();
    let moov = atoms.iter_mut().find(|a| a.kind.0 == *b"moov").unwrap();
    let trak = moov
        .children_mut()
        .iter_mut()
        .find(|a| a.kind.0 == *b"trak")
        .unwrap();
    trak.children_mut().insert(
        1,
        Atom::container(b"edts", vec![tables::build_elst(0, 1000)]),
    );
    let reference: Vec<u8> = atoms.iter().flat_map(|a| a.to_bytes()).collect();

    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("intra.DAT");
    write(&dat_path, &dat);
    let ref_path = dir.path().join("ref.MP4");
    write(&ref_path, &reference);
    assert_eq!(
        Reference::open(&ref_path)
            .unwrap()
            .video_track()
            .unwrap()
            .edit_media_time,
        Some(1000)
    );
    let out = dir.path().join("out.MP4");
    let report = repair(&dat_path, &ref_path, &out).unwrap();
    assert!(!report.reordered);
    let parsed = Reference::open(&out).unwrap();
    let v = parsed.video_track().unwrap();
    assert_eq!(v.sample_count, 12);
    // No shift: the first frame plays at time zero and the last one is not cut off.
    assert_eq!(v.edit_media_time.unwrap_or(0), 0);
}

/// Writes fuzzing seeds (synthetic `.DAT` files and reference clips) into the folder named by
/// `FOOTAGEFIX_FUZZ_SEEDS`. Skipped when unset. See docs/testing/corpus-results.md.
#[test]
fn write_fuzz_seeds() {
    let Some(dir) = std::env::var_os("FOOTAGEFIX_FUZZ_SEEDS") else {
        return;
    };
    let dir = Path::new(&dir);
    for t in ["repi_walk", "repair_plan", "mp4_reference", "codec_headers"] {
        std::fs::create_dir_all(dir.join(t)).unwrap();
    }
    for (name, intervals, pcm) in [("v", 2, 0), ("a1", 2, 1), ("a2", 3, 2), ("a4", 2, 4)] {
        let dat = common::dat(intervals, pcm);
        let reference = common::reference(pcm, &common::dat(2, pcm)[16..]);
        write(&dir.join(format!("repi_walk/{name}.DAT")), &dat);
        write(&dir.join(format!("repair_plan/{name}.DAT")), &dat);
        let mut both = b"REF1".to_vec();
        both.extend((reference.len() as u32).to_be_bytes());
        both.extend(&reference);
        both.extend(&dat);
        write(&dir.join(format!("repair_plan/{name}_ref.bin")), &both);
        write(&dir.join(format!("mp4_reference/{name}.MP4")), &reference);
    }
    let mut hvcc = vec![0u8];
    hvcc.extend(common::hvcc());
    write(&dir.join("codec_headers/hvcc.bin"), &hvcc);
    for (i, (t, poc)) in common::GOP.iter().enumerate() {
        let mut f = vec![4u8];
        f.extend(common::frame(*t, *poc, 64));
        write(&dir.join(format!("codec_headers/frame{i}.bin")), &f);
    }
}

// Issue #7: an EOS R5 recording at 25p with AAC sound. Without PCM audio the old code guessed
// 23.976p from the 12 frames per group and turned the camera's own 25p clips away.

/// The `.DAT`'s layout, as the repair sees it.
fn aac_layout(dat: &[u8], dir: &Path) -> footagefix_core::layout::DatLayout {
    use footagefix_core::read_at::FileSource;
    use footagefix_core::{layout, repi};
    let path = dir.join("layout.DAT");
    write(&path, dat);
    let src = FileSource::open(&path).unwrap();
    let index = repi::walk(&src, &mut |_| true).unwrap();
    layout::analyze(&src, &index, "layout.DAT")
}

/// Checks the video and AAC tracks of a repaired file run at `timescale / delta`.
fn assert_runs_at(out: &Path, report: &repair::RepairReport, timescale: u32, delta: u32) {
    let parsed = Reference::open(out).unwrap();
    let video = parsed.video_track().unwrap();
    assert_eq!((video.timescale, video.sample_delta), (timescale, delta));
    assert_eq!(video.sample_count, report.video_frames);
    let fps = timescale as f64 / delta as f64;
    let video_seconds = report.video_frames as f64 / fps;
    let aac = report
        .tracks
        .iter()
        .find(|t| t.codec.0 == *b"mp4a")
        .expect("an AAC track");
    // AGENTS.md: audio duration equals video duration within one frame.
    assert!(
        (aac.duration_seconds - video_seconds).abs() <= 1.0 / fps,
        "audio {} s, video {video_seconds} s",
        aac.duration_seconds
    );
}

#[test]
fn aac_25p_is_measured_and_its_25p_clip_is_accepted() {
    use footagefix_core::layout::RateSource;
    let dir = tempfile::tempdir().unwrap();
    // 40 intervals of 12 frames at 25p: 480 frames, 900 AAC frames.
    let dat = common::aac_dat(40, 25, 1);
    let lay = aac_layout(&dat, dir.path());
    assert_eq!(lay.frames_per_group, 12);
    assert_eq!(lay.frame_rate_source, RateSource::AacCount);
    let r = lay.frame_rate.unwrap();
    assert_eq!((r.timescale, r.frame_duration), (25_000, 1000));
    assert!(lay.describe().contains("25.000p"), "{}", lay.describe());

    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &dat);
    let ref_path = dir.path().join("ref.MP4");
    write(
        &ref_path,
        &common::reference_rate(0, &common::aac_dat(4, 25, 1)[16..], 25_000, 1000),
    );
    let out = dir.path().join("out.MP4");
    let report = repair(&dat_path, &ref_path, &out).unwrap();
    assert_eq!(report.video_frames, 480);
    assert_runs_at(&out, &report, 25_000, 1000);
    assert!(
        report.notes.iter().any(|n| n.contains("AAC sound")),
        "{:?}",
        report.notes
    );

    // A measured 25p recording still turns a 23.976p clip away, with the measured rate.
    let ntsc = dir.path().join("ntsc.MP4");
    write(
        &ntsc,
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
    match repair(&dat_path, &ntsc, &dir.path().join("no.MP4")) {
        Err(Error::Incompatible { reasons, .. }) => {
            let r = &reasons[0];
            assert!(r.detail.contains("frame rate differs"), "{r:?}");
            assert!(r.detail.contains("AAC"), "{r:?}");
            assert!(r.user.contains("recorded at 25"), "{r:?}");
        }
        other => panic!("expected Incompatible, got {other:?}"),
    }
}

#[test]
fn aac_23_976p_still_works() {
    use footagefix_core::layout::RateSource;
    let dir = tempfile::tempdir().unwrap();
    let dat = common::aac_dat(40, 24_000, 1001);
    let lay = aac_layout(&dat, dir.path());
    assert_eq!(lay.frame_rate_source, RateSource::AacCount);
    let r = lay.frame_rate.unwrap();
    assert_eq!((r.timescale, r.frame_duration), (24_000, 1001));

    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &dat);
    let ref_path = dir.path().join("ref.MP4");
    write(
        &ref_path,
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
    let out = dir.path().join("out.MP4");
    let report = repair(&dat_path, &ref_path, &out).unwrap();
    assert_runs_at(&out, &report, 24_000, 1001);

    // The 25p clip is turned away: 23.976p was measured, not guessed.
    let pal = dir.path().join("pal.MP4");
    write(
        &pal,
        &common::reference_rate(0, &common::aac_dat(4, 25, 1)[16..], 25_000, 1000),
    );
    let e = repair(&dat_path, &pal, &dir.path().join("no.MP4")).unwrap_err();
    assert!(matches!(e, Error::Incompatible { .. }), "{e}");
}

#[test]
fn aac_too_short_to_measure_takes_the_clip_rate() {
    use footagefix_core::layout::RateSource;
    let dir = tempfile::tempdir().unwrap();
    // 6 intervals hold 135 AAC frames: too few to tell 25p from 23.976p.
    let dat = common::aac_dat(6, 25, 1);
    let lay = aac_layout(&dat, dir.path());
    assert_eq!(lay.frame_rate_source, RateSource::GroupSize);
    assert!(!lay.rate_known());
    assert_eq!(
        lay.rate_text().as_deref(),
        Some("23.98p, 24p or 25p (estimated)")
    );
    assert!(
        lay.describe_plain()
            .ends_with("at 23.98p, 24p or 25p (estimated)")
    );

    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &dat);
    // The camera's own 25p clip (same 12-frame groups) is accepted and sets the rate.
    let ref_path = dir.path().join("ref.MP4");
    write(
        &ref_path,
        &common::reference_rate(0, &common::aac_dat(4, 25, 1)[16..], 25_000, 1000),
    );
    let out = dir.path().join("out.MP4");
    let report = repair(&dat_path, &ref_path, &out).unwrap();
    assert_runs_at(&out, &report, 25_000, 1000);
    assert!(
        report.notes.iter().any(|n| n.contains("can measure")),
        "{:?}",
        report.notes
    );

    // A 50p clip cannot hold 12 frames per half second, and a clip stored in groups of 24
    // was recorded in another mode: both are still turned away.
    let fast = dir.path().join("fast.MP4");
    write(
        &fast,
        &common::reference_rate(0, &common::aac_dat(4, 25, 1)[16..], 50_000, 1000),
    );
    match repair(&dat_path, &fast, &dir.path().join("no.MP4")) {
        Err(Error::Incompatible { reasons, .. }) => {
            assert!(
                reasons[0].detail.contains("frame rate differs"),
                "{reasons:?}"
            );
            assert!(
                reasons[0].user.contains("23.98p, 24p or 25p"),
                "{reasons:?}"
            );
        }
        other => panic!("expected Incompatible, got {other:?}"),
    }
}

#[test]
fn aac_rate_without_a_reference() {
    use footagefix_core::read_at::FileSource;
    use footagefix_core::{inspect, profile, repi, select};
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::aac_dat(40, 25, 1));

    // Inspect reports the measured rate and the duration that follows from it.
    let report = inspect::inspect(&dat_path, &mut |_| {}).unwrap();
    assert_eq!(report.estimated_fps, Some(25.0));
    assert_eq!(report.estimated_seconds, Some(480.0 / 25.0));

    // The profile bank: a 25p profile fits, a 23.976p one is not even tried.
    let ref_path = dir.path().join("ref.MP4");
    write(
        &ref_path,
        &common::reference_rate(0, &common::aac_dat(4, 25, 1)[16..], 25_000, 1000),
    );
    let pal = profile::harvest(&ref_path).unwrap();
    let mut ntsc = pal.clone();
    ntsc.id = "ntsc".into();
    ntsc.timescale = 24_000;
    ntsc.frame_duration = 1001;

    let src = FileSource::open(&dat_path).unwrap();
    let index = repi::walk(&src, &mut |_| true).unwrap();
    let lay = footagefix_core::layout::analyze(&src, &index, "clip.DAT");
    let c = select::choose_profile_from(
        &src,
        &index,
        &lay,
        &[ntsc.clone(), pal.clone()],
        &mut |_| {},
    )
    .unwrap();
    assert!(c.label.contains(&pal.id), "{}", c.label);
    let Err(e) = select::choose_profile_from(&src, &index, &lay, &[ntsc.clone()], &mut |_| {})
    else {
        panic!("a 23.976p profile was accepted for a measured 25p recording");
    };
    assert!(e.to_string().contains("other frame rate"), "{e}");

    // A recording too short to measure accepts either profile, like a reference clip.
    let short = dir.path().join("short.DAT");
    write(&short, &common::aac_dat(6, 25, 1));
    let src = FileSource::open(&short).unwrap();
    let index = repi::walk(&src, &mut |_| true).unwrap();
    let lay = footagefix_core::layout::analyze(&src, &index, "short.DAT");
    select::choose_profile_from(&src, &index, &lay, &[pal], &mut |_| {}).unwrap();
}

/// Every Canon rate with AAC sound and with no sound, each repaired with a clip of its own
/// rate. With AAC the rate must be measured exactly; with no sound it is a guess that must
/// never turn the right clip away.
#[test]
fn rate_and_sound_matrix() {
    use footagefix_core::layout::RateSource;
    // (timescale, frame duration, frames per group)
    let rates: [(u32, u32, usize); 8] = [
        (24_000, 1001, 12),
        (24_000, 1000, 12),
        (25_000, 1000, 12),
        (30_000, 1001, 15),
        (50_000, 1000, 24),
        (60_000, 1001, 30),
        (100_000, 1000, 48),
        (120_000, 1001, 60),
    ];
    let dir = tempfile::tempdir().unwrap();
    for (ts, fd, f) in rates {
        for aac in [true, false] {
            let cell = format!("{ts}/{fd} {}", if aac { "AAC" } else { "no sound" });
            // 200 intervals: about 100 s, enough to tell 23.976 from 24 and 119.88 from 120.
            let dat = common::canon_dat(200, f, ts as u64, fd as u64, aac);
            let lay = aac_layout(&dat, dir.path());
            let want = footagefix_core::layout::FrameRate {
                timescale: ts,
                frame_duration: fd,
            };
            if aac {
                assert_eq!(lay.frame_rate_source, RateSource::AacCount, "{cell}");
                assert_eq!(lay.frame_rate, Some(want), "{cell}");
            } else {
                assert_eq!(lay.frame_rate_source, RateSource::GroupSize, "{cell}");
                assert!(lay.group_size_rates().contains(&want), "{cell}");
            }
            let dat_path = dir.path().join("matrix.DAT");
            write(&dat_path, &dat);
            let ref_path = dir.path().join("matrix.MP4");
            let payload = common::canon_dat(4, f, ts as u64, fd as u64, aac);
            write(
                &ref_path,
                &common::reference_rate(0, &payload[16..], ts, fd),
            );
            let out = dir.path().join("matrix_out.MP4");
            let _ = std::fs::remove_file(&out);
            let report =
                repair(&dat_path, &ref_path, &out).unwrap_or_else(|e| panic!("{cell}: {e}"));
            assert_eq!(report.video_frames, 200 * f as u64, "{cell}");
            let parsed = Reference::open(&out).unwrap();
            let v = parsed.video_track().unwrap();
            assert_eq!((v.timescale, v.sample_delta), (ts, fd), "{cell}");
            if aac {
                assert_runs_at(&out, &report, ts, fd);
            }
        }
    }
}

/// "Use this clip anyway": a clip turned away only by the rate check can be forced. The repair
/// then runs at the clip's rate and says so.
#[test]
fn a_clip_turned_away_on_the_rate_can_be_used_anyway() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::aac_dat(40, 25, 1));
    let ntsc = dir.path().join("ntsc.MP4");
    write(
        &ntsc,
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
    // Without the override: turned away, and the message offers the override.
    let e = repair(&dat_path, &ntsc, &dir.path().join("no.MP4")).unwrap_err();
    let Error::Incompatible { reasons, .. } = &e else {
        panic!("{e}");
    };
    assert!(reasons.iter().all(|r| r.overridable), "{reasons:?}");
    assert!(e.user_message().next_step.contains("use it anyway"));

    // With it: repaired at the clip's rate, with a note and a raw-length warning.
    let out = dir.path().join("forced.MP4");
    let opts = RepairOptions {
        force_reference: true,
        ..Default::default()
    };
    let r = repair::repair(
        &dat_path,
        &ReferenceSource::File(ntsc.clone()),
        &out,
        &opts,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        Reference::open(&out)
            .unwrap()
            .video_track()
            .unwrap()
            .timescale,
        24_000
    );
    assert!(
        r.notes.iter().any(|n| n.contains("used anyway")),
        "{:?}",
        r.notes
    );
    assert!(!r.raw_lengths.clone().unwrap().agree());
    assert!(r.notes.iter().any(|n| n.contains("frame rate uncertain")));
}

/// Clips next to the .DAT that were all turned away: the error says so, instead of asking for
/// a healthy clip the person already has (issue #7).
#[test]
fn rejected_neighbours_are_named_in_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::aac_dat(40, 25, 1));
    write(
        &dir.path().join("ntsc.MP4"),
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
    let e = repair::repair(
        &dat_path,
        &ReferenceSource::Auto,
        &dir.path().join("out.MP4"),
        &RepairOptions::default(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(e, Error::NoReference { .. }), "{e}");
    let m = e.user_message();
    assert_eq!(m.title, "None of your clips passed FootageFix's check");
    assert!(m.next_step.contains("use it anyway"), "{}", m.next_step);
}

/// The pipeline (the app's path) records clips turned away only by the rate check on the
/// failed attempt, so the app can offer "Use this clip anyway"; with the override the same
/// path repairs with the clip and offers nothing.
#[test]
fn the_pipeline_reports_clips_it_may_use_anyway() {
    use footagefix_core::pipeline::{self, FixOptions};
    let dir = tempfile::tempdir().unwrap();
    let dat_path = dir.path().join("clip.DAT");
    write(&dat_path, &common::aac_dat(40, 25, 1));
    let ntsc = dir.path().join("ntsc.MP4");
    write(
        &ntsc,
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
    let run = |force: bool, out: &str| {
        let opts = FixOptions {
            output: Some(dir.path().join(out)),
            reference: Some(ReferenceSource::File(ntsc.clone())),
            repair: RepairOptions {
                force_reference: force,
                ..Default::default()
            },
            ..Default::default()
        };
        pipeline::fix(&dat_path, &opts, &mut |_| {}).unwrap()
    };
    let r = run(false, "plain.MP4");
    assert_eq!(
        r.use_anyway_clips(),
        std::slice::from_ref(&ntsc),
        "{:?}",
        r.attempts
    );
    let r = run(true, "forced.MP4");
    assert!(r.use_anyway_clips().is_empty(), "{:?}", r.attempts);
    assert!(
        r.attempts.iter().any(|a| matches!(
            a.state,
            footagefix_core::pipeline::report::AttemptState::Scored { .. }
        )),
        "{:?}",
        r.attempts
    );
}

/// A codec mismatch is never overridable: nothing is offered.
#[test]
fn only_soft_checks_offer_a_clip() {
    use footagefix_core::error::Reason;
    let p = std::path::PathBuf::from("a.MP4");
    let soft = Error::Incompatible {
        path: p.clone(),
        reasons: vec![Reason::overridable("25", "rate")],
    };
    assert_eq!(soft.use_anyway_clips(), std::slice::from_ref(&p));
    let hard = Error::Incompatible {
        path: p.clone(),
        reasons: vec![
            Reason::overridable("25", "rate"),
            Reason::new("H.264", "codec differs"),
        ],
    };
    assert!(hard.use_anyway_clips().is_empty());
    let none = Error::NoReference {
        dir: ".".into(),
        tried: vec![
            (p.clone(), Reason::overridable("25", "rate")),
            ("b.MP4".into(), Reason::new("H.264", "codec")),
        ],
    };
    assert_eq!(none.use_anyway_clips(), [p]);
}

/// Writes the "Use this clip anyway" sample into the folder `FOOTAGEFIX_WRITE_USE_ANYWAY`: a
/// synthetic 25p `.DAT` with AAC sound and, beside it, a 23.976p clip that the frame-rate check
/// turns away. For a scripted app run (`FOOTAGEFIX_DEV_AUTORUN` with `useAnyway`). Run with
/// `--ignored`.
#[test]
#[ignore]
fn write_use_anyway_sample() {
    let Some(dir) = std::env::var_os("FOOTAGEFIX_WRITE_USE_ANYWAY") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    write(&dir.join("A001.DAT"), &common::aac_dat(40, 25, 1));
    write(
        &dir.join("A002.MP4"),
        &common::reference_rate(0, &common::aac_dat(4, 24_000, 1001)[16..], 24_000, 1001),
    );
}
