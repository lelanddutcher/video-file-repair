//! Generic scanner accuracy on the general corpus: real phone, drone, action-camera and
//! cinema-camera recordings with their index removed or damaged in controlled ways.
//!
//! The corpus (built by another job) has, per recording mode, a healthy original and
//! variants of it (`no_moov`, `mdat_only`, `truncated_37`, `zeroed_mid_no_moov`, ...) with a
//! `truth.json` that lists every sample of the original. Each variant is scanned with
//! templates from a healthy original of the same mode, and the result is compared with the
//! truth mapped into the variant's byte positions.
//!
//! Sample entries come from the original's `truth.json` (the same device and mode). Runs:
//! `templates` (sample entries only, no layout), `layout` (layout from a different clip of
//! the same mode, when the corpus has one that parses) and `self-layout` (layout from the
//! original's own sample table: optimistic, it describes this very clip).
//!
//! Gated on `FOOTAGEFIX_SCAN_GENERAL` (the corpus root). `FOOTAGEFIX_SCAN_VARIANTS` (comma list,
//! default `no_moov,truncated_37,zeroed_mid_no_moov`), `FOOTAGEFIX_SCAN_MAX_GB` (default 0.3)
//! and `FOOTAGEFIX_SCAN_ONLY` (substring of the case id) narrow the run. The report goes to
//! `general-report.tsv` in `FOOTAGEFIX_SCAN_OUT`, else in a temporary folder (never next to the
//! corpus).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use footagefix_core::fourcc::FourCC;
use footagefix_core::mp4::reference::Reference;
use footagefix_core::read_at::{FileSource, ReadAt};
use footagefix_core::scan::eval::{self, TrackScore, TruthTrack};
use footagefix_core::scan::{self, ScanInput, ScanOptions, TrackTemplate};
use serde_json::Value;

fn u64s(v: &Value) -> Vec<u64> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}

/// Maps an original offset into the variant through `segments` ([src_start, src_end,
/// dst_start]). `None` when the bytes were dropped.
fn map(segs: &[(u64, u64, u64)], o: u64, len: u64) -> Option<u64> {
    segs.iter()
        .find(|s| o >= s.0 && o + len <= s.1)
        .map(|s| o - s.0 + s.2)
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// A track template from a `truth.json` track: the first sample entry of its `stsd`.
fn template(t: &Value) -> TrackTemplate {
    let stsd = unhex(t["stsd_hex"].as_str().unwrap_or(""));
    // stsd box: size, type, version/flags, count, then the entries.
    let entry = stsd
        .get(16..20)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .and_then(|n| stsd.get(16..16 + n))
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let handler = t["handler"].as_str().unwrap_or("    ").as_bytes();
    let handler = FourCC::from_slice(&[handler[0], handler[1], handler[2], handler[3]]);
    let codec = scan::entry::entry_type(&entry);
    let pcm = (handler.0 == *b"soun" && codec.is_some_and(|c| c.0 != *b"mp4a"))
        .then(|| {
            codec
                .and_then(|c| scan::entry::pcm_frame_bytes(&entry, c))
                .or_else(|| {
                    let ch = t["channels"].as_u64()? as u32;
                    let bits = t["sample_bits"].as_u64()? as u32;
                    Some(ch * bits.div_ceil(8))
                })
        })
        .flatten();
    let durs = u64s(&t["durations"]);
    TrackTemplate {
        handler,
        sample_entry: entry,
        timescale: t["timescale"].as_u64().unwrap_or(0) as u32,
        sample_duration: durs.first().map(|&d| d as u32),
        pcm_frame_bytes: pcm,
    }
}

struct Case {
    id: String,
    mode: String,
    variant: String,
    path: PathBuf,
    truth: PathBuf,
    meta: PathBuf,
    original: PathBuf,
}

fn load_cases(root: &Path, variants: &[String]) -> Vec<Case> {
    let m: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("manifest.json")).unwrap())
            .unwrap();
    let mut out = Vec::new();
    for c in m["cases"].as_array().unwrap() {
        if c["class"] != "synthetic" {
            continue;
        }
        let variant = c["variant"].as_str().unwrap_or("").to_string();
        if !variants.contains(&variant) {
            continue;
        }
        let (Some(p), Some(t), Some(vm), Some(r)) = (
            c["path"].as_str(),
            c["truth"].as_str(),
            c["variant_meta"].as_str(),
            c["reference"].as_str(),
        ) else {
            continue;
        };
        out.push(Case {
            id: c["id"].as_str().unwrap_or("").to_string(),
            mode: format!(
                "{}/{}",
                c["make"].as_str().unwrap_or(""),
                c["mode"].as_str().unwrap_or("")
            ),
            variant,
            path: root.join(p),
            truth: root.join(t),
            meta: root.join(vm),
            original: root.join(r),
        });
    }
    out
}

/// A healthy clip of the same mode other than `original`, if the corpus has one.
fn other_original(original: &Path) -> Option<PathBuf> {
    let dir = original.parent()?;
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p != original && p.is_file())
        .collect();
    v.sort();
    v.into_iter().next()
}

#[test]
fn scanner_on_general_corpus() {
    let Some(root) = std::env::var_os("FOOTAGEFIX_SCAN_GENERAL").map(PathBuf::from) else {
        eprintln!("FOOTAGEFIX_SCAN_GENERAL not set; skipping");
        return;
    };
    let variants: Vec<String> = std::env::var("FOOTAGEFIX_SCAN_VARIANTS")
        .unwrap_or_else(|_| "no_moov,truncated_37,zeroed_mid_no_moov".into())
        .split(',')
        .map(str::to_string)
        .collect();
    let max_bytes = std::env::var("FOOTAGEFIX_SCAN_MAX_GB")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .map_or(0.3e9 as u64, |g| (g * 1e9) as u64);
    let only = std::env::var("FOOTAGEFIX_SCAN_ONLY").ok();
    let report_path = std::env::var_os("FOOTAGEFIX_SCAN_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("general-report.tsv");
    let _ = std::fs::create_dir_all(report_path.parent().unwrap());
    let mut report = String::from(
        "case\tvariant\tgroup\tscan_mode\ttrack\ttruth\texact\taccuracy\textra\tmisassigned\tkey_mismatch\torder_mismatch\n",
    );
    let mut summary: HashMap<(String, String), (u64, u64, u64)> = HashMap::new();
    let mut ref_cache: HashMap<PathBuf, Option<Reference>> = HashMap::new();
    for case in load_cases(&root, &variants) {
        if only.as_deref().is_some_and(|o| !case.id.contains(o)) {
            continue;
        }
        let truth_json: Value =
            serde_json::from_str(&std::fs::read_to_string(&case.truth).unwrap()).unwrap();
        let meta: Value =
            serde_json::from_str(&std::fs::read_to_string(&case.meta).unwrap()).unwrap();
        if truth_json["fragmented"].as_bool() == Some(true) {
            continue;
        }
        let segs: Vec<(u64, u64, u64)> = meta["segments"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|s| {
                        let v = u64s(s);
                        (v[0], v[1], v[2])
                    })
                    .collect()
            })
            .unwrap_or_default();
        let zeroed: Vec<(u64, u64)> = meta["zeroed"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|s| {
                        let v = u64s(s);
                        (v[0], v[1])
                    })
                    .collect()
            })
            .unwrap_or_default();
        // The scan range: the original's largest mdat payload, mapped into the variant.
        let Some(mdat) = truth_json["top_level"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "mdat")
            .max_by_key(|b| b["size"].as_u64().unwrap_or(0))
        else {
            continue;
        };
        let (mo, ms, mh) = (
            mdat["offset"].as_u64().unwrap(),
            mdat["size"].as_u64().unwrap(),
            mdat["header"].as_u64().unwrap(),
        );
        let src = FileSource::open(&case.path).unwrap();
        let Some(start) = segs
            .iter()
            .find(|s| mo + mh >= s.0 && mo + mh < s.1)
            .map(|s| mo + mh - s.0 + s.2)
        else {
            continue;
        };
        let end = src.size().min(start + (ms - mh)).min(start + max_bytes);
        let tracks_json = truth_json["tracks"].as_array().unwrap();
        let templates: Vec<TrackTemplate> = tracks_json.iter().map(template).collect();
        let handlers: Vec<String> = tracks_json
            .iter()
            .map(|t| {
                format!(
                    "{}/{}",
                    t["handler"].as_str().unwrap_or("?"),
                    t["sample_entry"].as_str().unwrap_or("?")
                )
            })
            .collect();
        // Truth in variant positions; samples touching zeroed bytes are damaged and left
        // out of the count.
        let mut orig_samples: Vec<Vec<(u64, u32)>> = Vec::new();
        let truth: Vec<TruthTrack> = tracks_json
            .iter()
            .zip(&templates)
            .map(|(t, tpl)| {
                let offs = u64s(&t["offsets"]);
                let sizes = u64s(&t["sizes"]);
                orig_samples.push(
                    offs.iter()
                        .zip(&sizes)
                        .map(|(&o, &s)| (o, s as u32))
                        .collect(),
                );
                let syncs = t["sync_samples"]
                    .as_array()
                    .map(|_| u64s(&t["sync_samples"]));
                let durs = u64s(&t["durations"]);
                let cts: Vec<i64> = t["cts_offsets"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_i64).collect())
                    .unwrap_or_default();
                let mut dts = 0i64;
                let display: Vec<i64> = (0..offs.len())
                    .map(|i| {
                        let d = dts + cts.get(i).copied().unwrap_or(0);
                        dts += durs.get(i).copied().unwrap_or(1) as i64;
                        d
                    })
                    .collect();
                let mut keep = Vec::new();
                for (i, (&o, &s)) in offs.iter().zip(&sizes).enumerate() {
                    let Some(v) = map(&segs, o, s) else { continue };
                    if v < start || v + s > end {
                        continue;
                    }
                    if zeroed.iter().any(|z| v < z.1 && z.0 < v + s) {
                        continue;
                    }
                    keep.push((i, v, s));
                }
                let pcm = tpl.pcm_frame_bytes.is_some();
                let samples: Vec<(u64, u32)> = if pcm {
                    eval::merge_runs(keep.iter().map(|k| (k.1, k.2)))
                        .into_iter()
                        .map(|(o, s)| (o, s as u32))
                        .collect()
                } else {
                    keep.iter().map(|k| (k.1, k.2 as u32)).collect()
                };
                let keyframes = if pcm {
                    None
                } else {
                    syncs.map(|s| keep.iter().map(|k| s.contains(&(k.0 as u64 + 1))).collect())
                };
                TruthTrack {
                    samples,
                    pcm,
                    keyframes,
                    display: (!pcm).then(|| keep.iter().map(|k| display[k.0]).collect()),
                }
            })
            .collect();
        let mut modes: Vec<(&str, Option<scan::LayoutModel>)> = vec![("templates", None)];
        if let Some(other) = other_original(&case.original) {
            let r = ref_cache
                .entry(other.clone())
                .or_insert_with(|| Reference::open(&other).ok())
                .clone();
            if let Some(r) = r.filter(|r| r.tracks.len() == templates.len()) {
                let rs = FileSource::open(&other).unwrap();
                modes.push(("layout", Some(scan::learn_layout_from(&r, &rs))));
            }
        }
        let mut own = scan::layout_from_samples(&orig_samples, Some(mo + mh));
        // Tracks recognized by their chunks' first bytes (APAC, Opus) need the media.
        if let Ok(os) = FileSource::open(&case.original) {
            for (i, t) in templates.iter().enumerate() {
                let codec = scan::entry::entry_type(&t.sample_entry).map(|c| c.0);
                if matches!(codec.as_ref(), Some(b"apac" | b"Opus")) {
                    if let (Some(tl), Some((c, f))) = (
                        own.tracks.get_mut(i),
                        scan::lead_bytes(&orig_samples[i], &os),
                    ) {
                        tl.chunk_lead = c;
                        tl.sample_lead = f;
                    }
                }
            }
        }
        modes.push(("self-layout", Some(own)));
        for (mode, layout) in &modes {
            let input = ScanInput {
                src: &src,
                range: start..end,
                tracks: &templates,
                nal_length_size: 0,
            };
            let opts = ScanOptions {
                layout: layout.as_ref(),
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            let out = scan::scan_with(&input, &opts, &mut |_| {}, &AtomicBool::new(false))
                .unwrap_or_else(|e| panic!("{}: {e}", case.id));
            let scores: Vec<TrackScore> = eval::evaluate(&out, &truth);
            if std::env::var_os("FOOTAGEFIX_SCAN_DEBUG").is_some() {
                eprintln!("== {} {mode}", case.id);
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
                    &out.unassigned[..out.unassigned.len().min(12)]
                );
                eprintln!("  notes {:?}", out.notes);
            }
            let mut parts = Vec::new();
            for s in &scores {
                let label = handlers[s.track].clone();
                parts.push(format!(
                    "{label} {:.2}%{}",
                    s.accuracy() * 100.0,
                    if s.misassigned > 0 {
                        format!(" MIS {}", s.misassigned)
                    } else {
                        String::new()
                    }
                ));
                report.push_str(&format!(
                    "{}\t{}\t{}\t{mode}\t{label}\t{}\t{}\t{:.5}\t{}\t{}\t{}\t{}\n",
                    case.id,
                    case.variant,
                    case.mode,
                    if s.pcm { s.bytes_truth } else { s.truth },
                    if s.pcm { s.bytes_found } else { s.exact },
                    s.accuracy(),
                    s.extra,
                    s.misassigned,
                    s.keyframe_mismatch,
                    s.order_mismatch,
                ));
                let kind = if label.starts_with("vide") {
                    "video"
                } else if label.starts_with("soun") {
                    "audio"
                } else {
                    "other"
                };
                let e = summary
                    .entry((mode.to_string(), kind.to_string()))
                    .or_default();
                if s.pcm {
                    e.0 += s.bytes_truth;
                    e.1 += s.bytes_found.min(s.bytes_truth);
                } else {
                    e.0 += s.truth;
                    e.1 += s.exact;
                }
                e.2 += s.misassigned;
            }
            eprintln!(
                "{:<70} {:<20} {:<11} {:>5} ms  {}",
                case.id.chars().take(70).collect::<String>(),
                case.variant,
                mode,
                t0.elapsed().as_millis(),
                parts.join("; ")
            );
        }
    }
    let mut keys: Vec<_> = summary.keys().cloned().collect();
    keys.sort();
    for k in keys {
        let (t, x, m) = summary[&k];
        eprintln!(
            "TOTAL {:<12} {:<6} {:.3}% of {t} (misassigned {m})",
            k.0,
            k.1,
            if t == 0 {
                100.0
            } else {
                x as f64 * 100.0 / t as f64
            }
        );
    }
    std::fs::write(&report_path, report).unwrap();
    eprintln!("report: {}", report_path.display());
}
