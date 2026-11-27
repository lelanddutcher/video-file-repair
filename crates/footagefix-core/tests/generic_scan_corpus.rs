//! Generic scanner accuracy on real Canon `.DAT` files.
//!
//! A Canon `.DAT` is the `mdat` of an unfinished MP4. Its `repi` index tells exactly where
//! every sample is, which makes it a perfect answer key. This test treats each `.DAT` as an
//! unindexed `mdat` and runs the generic scanner on it WITHOUT `repi`, using only the healthy
//! clip that the repair engine picks as reference (its sample entries and, when it is a real
//! clip, its layout). The result is compared with the samples the `repi` walk finds.
//!
//! Gated on `FOOTAGEFIX_SCAN_CORPUS` (a folder searched for `.DAT` files). Each file is scanned
//! up to `FOOTAGEFIX_SCAN_MAX_GB` (default 1.5) GB. The report goes to `FOOTAGEFIX_SCAN_OUT`, else
//! `corpus-report.tsv` in a temporary folder.
//!
//! ```sh
//! FOOTAGEFIX_SCAN_CORPUS=/path/to/dat-corpus \
//!   cargo test --release --test generic_scan_corpus -- --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use footagefix_core::read_at::{FileSource, ReadAt};
use footagefix_core::repair::{self, ReferenceSource, RepairOptions};
use footagefix_core::repi;
use footagefix_core::scan::eval::{self, TruthTrack};
use footagefix_core::scan::{self, ScanInput, ScanOptions};
use footagefix_core::select::RefKind;

fn find_dats(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if p.is_dir() {
            find_dats(&p, out);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dat")) {
            out.push(p);
        }
    }
}

#[test]
fn scanner_matches_repi_on_canon_corpus() {
    let Some(root) = std::env::var_os("FOOTAGEFIX_SCAN_CORPUS").map(PathBuf::from) else {
        eprintln!("FOOTAGEFIX_SCAN_CORPUS not set; skipping");
        return;
    };
    let max_bytes = std::env::var("FOOTAGEFIX_SCAN_MAX_GB")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .map_or(1.5e9 as u64, |g| (g * 1e9) as u64);
    let report_path = std::env::var_os("FOOTAGEFIX_SCAN_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("corpus-report.tsv"));
    let mut dats = Vec::new();
    find_dats(&root, &mut dats);
    dats.sort();
    let mut report = String::from(
        "dat\tfamily\treference\tlayout\ttrack\ttruth\texact\taccuracy\textra\tmisassigned\tkey_mismatch\tscanned_mb\tseconds\n",
    );
    for dat in &dats {
        let name = dat.file_name().unwrap().to_string_lossy().to_string();
        let src = FileSource::open(dat).unwrap();
        let Ok(index) = repi::walk(&src, &mut |_| true) else {
            eprintln!("{name}: repi walk failed; skipped");
            continue;
        };
        let shapes = index.shapes();
        let lpcm = shapes
            .iter()
            .find(|s| s.kind.0 == *b"lpcm")
            .map_or(0, |s| s.streams);
        let family = match lpcm {
            0 if shapes.iter().any(|s| s.kind.0 == *b"aac ") => "B'",
            0 => "A",
            1 => "B",
            _ => "C",
        };
        let plan = match repair::plan_repair(
            dat,
            &src,
            &index,
            &ReferenceSource::Dir(dat.parent().unwrap().to_path_buf()),
            None,
            None,
            &RepairOptions::default(),
            &mut |_| {},
        ) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{name}: no reference ({e}); skipped");
                continue;
            }
        };
        let reference = &plan.reference;
        let templates = scan::templates_from_reference(reference);
        let layout = (plan.kind == RefKind::User)
            .then(|| FileSource::open(&reference.path).ok())
            .flatten()
            .map(|rs| scan::learn_layout_from(reference, &rs));
        let end = src.size().min(16 + max_bytes);
        // Truth: the repi-derived plan, per reference track.
        let mut truth: Vec<TruthTrack> = templates
            .iter()
            .map(|t| TruthTrack {
                pcm: t.pcm_frame_bytes.is_some(),
                ..Default::default()
            })
            .collect();
        for p in &plan.plans {
            let t = &mut truth[p.ref_track];
            let mut locs: Vec<(u64, u64)> = p
                .sample_locations()
                .map(|(o, s)| (o, s as u64))
                .filter(|&(o, s)| o + s <= end)
                .collect();
            if t.pcm {
                locs = eval::merge_runs(locs);
            }
            t.samples
                .extend(locs.into_iter().map(|(o, s)| (o, s as u32)));
            t.samples.sort();
        }
        let input = ScanInput {
            src: &src,
            range: 16..end,
            tracks: &templates,
            nal_length_size: 0,
        };
        let opts = ScanOptions {
            layout: layout.as_ref(),
            ..Default::default()
        };
        let t0 = std::time::Instant::now();
        let out = match scan::scan_with(&input, &opts, &mut |_| {}, &AtomicBool::new(false)) {
            Ok(o) => o,
            Err(e) => panic!("{name}: scan failed: {e}"),
        };
        let secs = t0.elapsed().as_secs_f64();
        let scores = eval::evaluate(&out, &truth);
        if std::env::var_os("FOOTAGEFIX_SCAN_DEBUG").is_some() {
            for (ti, t) in truth.iter().enumerate() {
                let mine: Vec<(u64, u32)> = out
                    .samples
                    .iter()
                    .filter(|s| s.track == ti)
                    .map(|s| (s.offset, s.size))
                    .collect();
                let missed: Vec<_> = t
                    .samples
                    .iter()
                    .filter(|x| !mine.contains(x))
                    .take(8)
                    .collect();
                let extra: Vec<_> = mine
                    .iter()
                    .filter(|x| !t.samples.contains(x))
                    .take(8)
                    .collect();
                eprintln!("  track {ti} missed {missed:?}\n    extra {extra:?}");
            }
            eprintln!(
                "  unassigned {:?}",
                &out.unassigned[..out.unassigned.len().min(10)]
            );
        }
        let mut line = Vec::new();
        for s in &scores {
            let t = &reference.tracks[s.track];
            let label = format!("{}/{}", t.handler, t.codec);
            line.push(format!(
                "{label} {:.3}% ({}/{}) extra {} mis {}",
                s.accuracy() * 100.0,
                if s.pcm { s.bytes_found } else { s.exact },
                if s.pcm { s.bytes_truth } else { s.truth },
                s.extra,
                s.misassigned
            ));
            report.push_str(&format!(
                "{name}\t{family}\t{:?}\t{}\t{label}\t{}\t{}\t{:.5}\t{}\t{}\t{}\t{:.0}\t{secs:.1}\n",
                plan.kind,
                layout.is_some(),
                if s.pcm { s.bytes_truth } else { s.truth },
                if s.pcm { s.bytes_found } else { s.exact },
                s.accuracy(),
                s.extra,
                s.misassigned,
                s.keyframe_mismatch,
                (end - 16) as f64 / 1e6,
            ));
        }
        eprintln!(
            "{name} [{family}, {:?}{}] {:.0} MB in {secs:.1} s: {}",
            plan.kind,
            if layout.is_some() { ", layout" } else { "" },
            (end - 16) as f64 / 1e6,
            line.join("; ")
        );
    }
    std::fs::write(&report_path, report).unwrap();
    eprintln!("report: {}", report_path.display());
}
