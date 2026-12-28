//! Runner tests with fake strategies. No ffmpeg, no media.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::mp4::atom::Atom;
use crate::mp4::bytes::PutBe;
use crate::mp4::tables;

/// A full box payload: version/flags then `rest`.
fn full(rest: &[u8]) -> Vec<u8> {
    let mut p = vec![0, 0, 0, 0];
    p.extend_from_slice(rest);
    p
}

fn timed(timescale: u32, duration: u32, middle_is_tkhd: bool) -> Vec<u8> {
    let mut p = Vec::new();
    p.put_u32(0); // version 0, flags
    p.put_u32(0);
    p.put_u32(0);
    if middle_is_tkhd {
        p.put_u32(1); // track id
        p.put_u32(0);
    } else {
        p.put_u32(timescale);
    }
    p.put_u32(duration);
    p.extend_from_slice(&[0; 60]);
    p
}

/// A tiny MP4 with one video track of `frames` samples (10 bytes each, 30 fps).
fn tiny_mp4(frames: u32) -> Vec<u8> {
    let ftyp = Atom::leaf(b"ftyp", b"isom\0\0\x02\0isom".to_vec()).to_bytes();
    let mut hdlr = full(&[0, 0, 0, 0]);
    hdlr.extend_from_slice(b"vide");
    hdlr.extend_from_slice(&[0; 13]);
    let mut stsd = full(&[]);
    stsd.put_u32(1);
    stsd.put_u32(16);
    stsd.extend_from_slice(b"avc1");
    stsd.extend_from_slice(&[0; 8]);
    let build = |payload_at: u64| {
        let stbl = Atom::container(
            b"stbl",
            vec![
                Atom::leaf(b"stsd", stsd.clone()),
                tables::build_stts_constant(frames as u64, 1),
                tables::build_stsc(&[frames]),
                tables::build_stsz_fixed(10, frames),
                tables::build_co64(&[payload_at]),
            ],
        );
        let trak = Atom::container(
            b"trak",
            vec![
                Atom::leaf(b"tkhd", timed(0, frames, true)),
                Atom::container(
                    b"mdia",
                    vec![
                        Atom::leaf(b"mdhd", timed(30, frames, false)),
                        Atom::leaf(b"hdlr", hdlr.clone()),
                        Atom::container(b"minf", vec![stbl]),
                    ],
                ),
            ],
        );
        Atom::container(
            b"moov",
            vec![Atom::leaf(b"mvhd", timed(30, frames, false)), trak],
        )
        .to_bytes()
    };
    let probe = build(0);
    let payload_at = (ftyp.len() + probe.len() + 8) as u64;
    let mut out = ftyp;
    out.extend(build(payload_at));
    out.put_u32(8 + frames * 10);
    out.extend_from_slice(b"mdat");
    out.extend(vec![0x11u8; frames as usize * 10]);
    out
}

/// An MP4 with no index: needs a repair.
fn broken_input(dir: &Path) -> PathBuf {
    let mut f = Atom::leaf(b"ftyp", b"isom\0\0\x02\0isom".to_vec()).to_bytes();
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.extend_from_slice(b"mdat");
    f.extend(vec![0x42u8; 50_000]);
    let p = dir.join("broken.mp4");
    std::fs::write(&p, f).unwrap();
    p
}

#[derive(Clone)]
struct Fake {
    id: StrategyId,
    applicable: bool,
    /// Frames to write; `None` fails.
    frames: Option<u32>,
    expect: u64,
    /// Sets the cancel flag while running.
    cancel: bool,
    runs: Arc<std::sync::Mutex<Vec<StrategyId>>>,
}

impl Strategy for Fake {
    fn id(&self) -> StrategyId {
        self.id
    }
    fn applies(&self, _: &Diagnosis, _: &Context) -> Applicability {
        if self.applicable {
            Applicability::Applicable { why: "fake".into() }
        } else {
            Applicability::NotApplicable { why: "fake".into() }
        }
    }
    fn run(
        &self,
        _: &Diagnosis,
        ctx: &Context,
        out: &Path,
        _: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        self.runs.lock().unwrap().push(self.id);
        if self.cancel {
            ctx.cancel.store(true, Ordering::Relaxed);
            return Err(Error::Cancelled);
        }
        let Some(frames) = self.frames else {
            return Err(Error::Unsupported("fake failure".into()));
        };
        std::fs::write(out, tiny_mp4(frames)).unwrap();
        Ok(Outcome::Candidate(Candidate {
            strategy: self.id,
            path: out.to_path_buf(),
            expected: Expectation {
                frames: Some(self.expect),
                seconds: Some(self.expect as f64 / 30.0),
                basis: "fake".into(),
                ..Default::default()
            },
            losses: Vec::new(),
            dropped_bytes: 0,
            detail: None,
            notes: Vec::new(),
            settings: None,
            timing: None,
            likely_rates: Vec::new(),
        }))
    }
}

struct Setup {
    _tmp: tempfile::TempDir,
    input: PathBuf,
    out_dir: PathBuf,
    runs: Arc<std::sync::Mutex<Vec<StrategyId>>>,
}

fn setup() -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let input = broken_input(tmp.path());
    let out_dir = tmp.path().join("out");
    Setup {
        input,
        out_dir,
        runs: Default::default(),
        _tmp: tmp,
    }
}

fn fake(s: &Setup, id: StrategyId, applicable: bool, frames: Option<u32>, expect: u64) -> Fake {
    Fake {
        id,
        applicable,
        frames,
        expect,
        cancel: false,
        runs: s.runs.clone(),
    }
}

fn opts(s: &Setup) -> FixOptions {
    FixOptions {
        out_dir: Some(s.out_dir.clone()),
        score: ScoreOptions {
            decode: DecodeMode::Off,
        },
        ..Default::default()
    }
}

fn boxed(f: Vec<Fake>) -> Vec<Box<dyn Strategy>> {
    f.into_iter()
        .map(|f| Box::new(f) as Box<dyn Strategy>)
        .collect()
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|r| {
            r.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn stops_after_a_complete_candidate_and_cleans_up() {
    let s = setup();
    let before = std::fs::read(&s.input).unwrap();
    let strategies = boxed(vec![
        fake(&s, StrategyId::Remux, false, Some(5), 5),
        fake(&s, StrategyId::CanonRepi, true, Some(30), 30),
        fake(&s, StrategyId::BuiltinProfile, true, Some(30), 30),
    ]);
    let mut events = Vec::new();
    let r = fix_with(&s.input, &opts(&s), &strategies, &mut |e| {
        events.push(e.clone())
    })
    .unwrap();
    assert_eq!(r.result, FixResult::Repaired);
    assert_eq!(r.winner, Some(StrategyId::CanonRepi));
    assert_eq!(*s.runs.lock().unwrap(), vec![StrategyId::CanonRepi]);
    assert_eq!(files_in(&s.out_dir), vec!["broken_repaired.MP4"]);
    assert_eq!(std::fs::read(&s.input).unwrap(), before, "input untouched");
    let states: Vec<&str> = r
        .attempts
        .iter()
        .map(|a| match &a.state {
            AttemptState::Skipped { .. } => "skipped",
            AttemptState::Scored { .. } => "scored",
            AttemptState::Failed { .. } => "failed",
            AttemptState::Expanded { .. } => "expanded",
        })
        .collect();
    assert_eq!(states, vec!["skipped", "scored", "skipped"]);
    assert!(events.iter().any(|e| matches!(
        e,
        PipelineEvent::Chosen {
            strategy: StrategyId::CanonRepi,
            ..
        }
    )));
    let json = serde_json::to_string(&r).unwrap();
    assert!(json.contains("\"winner\":\"canon_repi\""));
}

#[test]
fn picks_the_best_incomplete_candidate_and_keeps_alternatives() {
    let s = setup();
    let strategies = boxed(vec![
        fake(&s, StrategyId::CanonRepi, true, Some(20), 30),
        fake(&s, StrategyId::BuiltinProfile, true, Some(25), 30),
        fake(&s, StrategyId::GenericScan, true, None, 30),
    ]);
    let o = FixOptions {
        keep_candidates: true,
        ..opts(&s)
    };
    let r = fix_with(&s.input, &o, &strategies, &mut |_| {}).unwrap();
    assert_eq!(r.winner, Some(StrategyId::BuiltinProfile));
    assert_eq!(s.runs.lock().unwrap().len(), 3);
    assert_eq!(
        files_in(&s.out_dir),
        vec!["broken_repaired.MP4", "broken_repaired.canon_repi.MP4"]
    );
    assert!(matches!(r.attempts[2].state, AttemptState::Failed { .. }));
    assert_eq!(r.recovered.as_ref().unwrap().video_frames, 25);
    // Without --keep-candidates only the winner remains.
    let s2 = setup();
    let strategies = boxed(vec![
        fake(&s2, StrategyId::CanonRepi, true, Some(20), 30),
        fake(&s2, StrategyId::BuiltinProfile, true, Some(25), 30),
    ]);
    fix_with(&s2.input, &opts(&s2), &strategies, &mut |_| {}).unwrap();
    assert_eq!(files_in(&s2.out_dir), vec!["broken_repaired.MP4"]);
}

/// Losers that passed the gates go to the folder the caller names, each with a report of its
/// own; nothing else is left next to the output.
#[test]
fn losing_results_can_be_kept_apart_to_compare() {
    let s = setup();
    let strategies = boxed(vec![
        fake(&s, StrategyId::CanonRepi, true, Some(20), 30),
        fake(&s, StrategyId::BuiltinProfile, true, Some(25), 30),
        fake(&s, StrategyId::GenericScan, true, None, 30),
    ]);
    let dir = s.out_dir.join(".compare");
    let o = FixOptions {
        keep_dir: Some(dir.clone()),
        ..opts(&s)
    };
    let r = fix_with(&s.input, &o, &strategies, &mut |_| {}).unwrap();
    assert_eq!(r.winner, Some(StrategyId::BuiltinProfile));
    assert_eq!(files_in(&dir), vec!["broken_repaired.canon_repi.MP4"]);
    assert_eq!(r.alternatives.len(), 1);
    let a = &r.alternatives[0];
    assert_eq!(a.winner, Some(StrategyId::CanonRepi));
    assert_eq!(a.recovered.as_ref().unwrap().video_frames, 20);
    assert_eq!(a.output, Some(dir.join("broken_repaired.canon_repi.MP4")));
    let won: Vec<_> = a.attempts.iter().filter(|a| a.winner).collect();
    assert_eq!(won.len(), 1);
    assert_eq!(won[0].strategy, StrategyId::CanonRepi);
}

#[test]
fn ties_go_to_the_earlier_strategy() {
    let s = setup();
    let strategies = boxed(vec![
        fake(&s, StrategyId::CanonRepi, true, Some(20), 30),
        fake(&s, StrategyId::BuiltinProfile, true, Some(20), 30),
    ]);
    let r = fix_with(&s.input, &opts(&s), &strategies, &mut |_| {}).unwrap();
    assert_eq!(r.winner, Some(StrategyId::CanonRepi));
}

#[test]
fn try_all_runs_everything() {
    let s = setup();
    let strategies = boxed(vec![
        fake(&s, StrategyId::CanonRepi, true, Some(30), 30),
        fake(&s, StrategyId::BuiltinProfile, true, Some(30), 30),
    ]);
    let o = FixOptions {
        try_all: true,
        ..opts(&s)
    };
    let r = fix_with(&s.input, &o, &strategies, &mut |_| {}).unwrap();
    assert_eq!(s.runs.lock().unwrap().len(), 2);
    assert_eq!(r.winner, Some(StrategyId::CanonRepi));
}

#[test]
fn nothing_applies_or_everything_fails() {
    let s = setup();
    let strategies = boxed(vec![fake(&s, StrategyId::CanonRepi, false, Some(30), 30)]);
    let r = fix_with(&s.input, &opts(&s), &strategies, &mut |_| {}).unwrap();
    assert_eq!(r.result, FixResult::Failed);
    assert!(r.output.is_none());
    assert!(files_in(&s.out_dir).is_empty());

    let s = setup();
    let strategies = boxed(vec![fake(&s, StrategyId::CanonRepi, true, None, 30)]);
    let r = fix_with(&s.input, &opts(&s), &strategies, &mut |_| {}).unwrap();
    assert_eq!(r.result, FixResult::Failed);
    assert!(files_in(&s.out_dir).is_empty(), "work folder removed");
}

#[test]
fn refuses_to_overwrite_and_honours_cancel() {
    let s = setup();
    std::fs::create_dir_all(&s.out_dir).unwrap();
    std::fs::write(s.out_dir.join("broken_repaired.MP4"), b"keep").unwrap();
    let strategies = boxed(vec![fake(&s, StrategyId::CanonRepi, true, Some(30), 30)]);
    let Err(e) = fix_with(&s.input, &opts(&s), &strategies, &mut |_| {}) else {
        panic!("expected an error");
    };
    assert!(matches!(e, Error::OutputExists(_)));
    assert!(s.runs.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read(s.out_dir.join("broken_repaired.MP4")).unwrap(),
        b"keep"
    );

    let s = setup();
    let mut first = fake(&s, StrategyId::CanonRepi, true, Some(30), 30);
    first.frames = Some(10);
    let mut second = fake(&s, StrategyId::BuiltinProfile, true, Some(30), 30);
    second.cancel = true;
    let strategies = boxed(vec![first, second]);
    let cancel = Arc::new(AtomicBool::new(false));
    let o = FixOptions {
        cancel: Some(cancel),
        ..opts(&s)
    };
    let Err(e) = fix_with(&s.input, &o, &strategies, &mut |_| {}) else {
        panic!("expected cancel");
    };
    assert!(matches!(e, Error::Cancelled));
    assert!(
        files_in(&s.out_dir).is_empty(),
        "{:?}",
        files_in(&s.out_dir)
    );
}

#[test]
fn healthy_input_is_left_alone() {
    let s = setup();
    let healthy = s.out_dir.parent().unwrap().join("ok.mp4");
    std::fs::write(&healthy, tiny_mp4(30)).unwrap();
    let strategies = boxed(vec![fake(&s, StrategyId::CanonRepi, true, Some(30), 30)]);
    let mut o = opts(&s);
    o.out_dir = Some(s.out_dir.clone());
    let r = fix_with(&healthy, &o, &strategies, &mut |_| {}).unwrap();
    assert_eq!(r.result, FixResult::NothingToRepair, "{:?}", r.summary);
    assert!(s.runs.lock().unwrap().is_empty());
}

#[test]
fn tiny_mp4_measures_cleanly() {
    let m = score::measure_source(tiny_mp4(30).as_slice());
    assert!(m.open_error.is_none(), "{:?}", m.open_error);
    assert_eq!(m.video().unwrap().samples, 30);
    let s = score::score(
        &m,
        &Expectation {
            frames: Some(30),
            seconds: Some(1.0),
            basis: String::new(),
            ..Default::default()
        },
        None,
    );
    assert!(s.complete, "{:?}", s.explain);
}

/// The same input as [`broken_input`], with one group of Canon's recovery index in it.
fn canon_input(dir: &Path) -> PathBuf {
    let mut f = Atom::leaf(b"ftyp", b"isom\0\0\x02\0isom".to_vec()).to_bytes();
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.extend_from_slice(b"mdat");
    f.extend_from_slice(b"repi");
    f.extend_from_slice(&[20, 0, 0, 0x83]);
    f.extend_from_slice(b"vide");
    f.extend_from_slice(&500u32.to_le_bytes());
    f.extend_from_slice(&100u32.to_le_bytes());
    f.extend(vec![0x42u8; 50_000]);
    let p = dir.join("canon.mp4");
    std::fs::write(&p, f).unwrap();
    p
}

#[test]
fn the_scan_helps_when_canons_index_has_no_settings() {
    let mut s = setup();
    s.input = canon_input(s._tmp.path());
    // The Canon engine knows no settings for this camera: the scan runs and wins.
    let st = boxed(vec![
        fake(&s, StrategyId::BuiltinProfile, true, None, 100),
        fake(&s, StrategyId::GenericScan, true, Some(100), 100),
    ]);
    let r = fix_with(&s.input, &opts(&s), &st, &mut |_| {}).unwrap();
    assert!(r.diagnosis.as_ref().unwrap().canon.is_some());
    assert_eq!(r.winner, Some(StrategyId::GenericScan));

    // It gave a result, if not a whole one: its index is exact, so the scan has nothing to add.
    let mut s = setup();
    s.input = canon_input(s._tmp.path());
    let st = boxed(vec![
        fake(&s, StrategyId::BuiltinProfile, true, Some(60), 100),
        fake(&s, StrategyId::GenericScan, true, Some(100), 100),
    ]);
    let r = fix_with(&s.input, &opts(&s), &st, &mut |_| {}).unwrap();
    assert_eq!(r.winner, Some(StrategyId::BuiltinProfile));
    assert_eq!(*s.runs.lock().unwrap(), vec![StrategyId::BuiltinProfile]);
}

#[test]
fn the_scan_does_not_overrule_the_canon_engine_on_a_chosen_clip() {
    let s = setup();
    let input = canon_input(s._tmp.path());
    let planned = |reference: ReferenceSource| {
        let o = FixOptions {
            reference: Some(reference),
            ..opts(&s)
        };
        let r = fix_with(&input, &o, &default_strategies(), &mut |_| {});
        let d = match r {
            Ok(r) => r.diagnosis.unwrap(),
            Err(e) => panic!("{e}"),
        };
        let p = d
            .strategies
            .iter()
            .find(|p| p.strategy == StrategyId::GenericScan)
            .unwrap();
        p.applicability.is_applicable()
    };
    assert!(planned(ReferenceSource::Builtin));
    assert!(!planned(ReferenceSource::File(input.clone())));
}

/// The scan without the clip a person chose runs only when the clip is in doubt, and takes its place
/// only when it shows more pictures.
#[test]
fn a_chosen_clip_stays_unless_the_settings_inside_show_more() {
    let run = |with: Option<u32>, without: Option<u32>, try_all: bool| {
        let s = setup();
        let st = boxed(vec![
            fake(&s, StrategyId::GenericScan, true, with, 100),
            fake(&s, StrategyId::BuiltinScan, true, without, 100),
        ]);
        let o = FixOptions {
            try_all,
            ..opts(&s)
        };
        let r = fix_with(&s.input, &o, &st, &mut |_| {}).unwrap();
        let ran = s.runs.lock().unwrap().len();
        (r.winner, ran)
    };
    let (clip, inside) = (Some(StrategyId::GenericScan), Some(StrategyId::BuiltinScan));
    // The clip gives a result that nothing speaks against.
    assert_eq!(run(Some(90), Some(100), false), (clip, 1));
    // It gives none.
    assert_eq!(run(None, Some(50), false), (inside, 2));
    // Both were asked for: about the same pictures, then clearly more.
    assert_eq!(run(Some(90), Some(91), true), (clip, 2));
    assert_eq!(run(Some(50), Some(90), true), (inside, 2));
}

/// "Use this clip anyway": the second search runs only when the clip gives no file at all.
#[test]
fn a_clip_used_anyway_is_replaced_only_when_it_gives_nothing() {
    let run = |with: Option<u32>, without: Option<u32>| {
        let s = setup();
        let st = boxed(vec![
            fake(&s, StrategyId::GenericScan, true, with, 100),
            fake(&s, StrategyId::BuiltinScan, true, without, 100),
        ]);
        let mut o = FixOptions {
            try_all: true,
            ..opts(&s)
        };
        o.repair.force_reference = true;
        let r = fix_with(&s.input, &o, &st, &mut |_| {}).unwrap();
        let ran = s.runs.lock().unwrap().len();
        (r.winner, ran)
    };
    let (clip, inside) = (Some(StrategyId::GenericScan), Some(StrategyId::BuiltinScan));
    assert_eq!(run(Some(50), Some(90)), (clip, 1));
    assert_eq!(run(None, Some(90)), (inside, 2));
}

/// A result that keeps less of the sound needs clearly more pictures.
#[test]
fn a_result_without_the_sound_needs_many_more_pictures() {
    let sc = |frames: u64, audio_seconds: f64| Score {
        total: 900,
        passed_gates: true,
        gate_failures: Vec::new(),
        parts: Vec::new(),
        complete: false,
        video_seconds: 10.0,
        video_frames: frames,
        audio_seconds,
        tracks: 2,
        decode: None,
        expected_seconds: None,
        expected_basis: None,
        explain: Vec::new(),
    };
    assert!(beats_the_clip(&sc(110, 10.0), &sc(100, 10.0)));
    assert!(!beats_the_clip(&sc(110, 0.0), &sc(100, 10.0)));
    assert!(beats_the_clip(&sc(130, 0.0), &sc(100, 10.0)));
}
