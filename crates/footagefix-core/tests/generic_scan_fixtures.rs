//! Generic scanner accuracy on synthetic recordings made with ffmpeg: H.264, HEVC, ProRes and
//! AV1 video; AAC, PCM, AC-3, E-AC-3 and Opus audio.
//!
//! Each fixture is encoded twice with the same settings: a 20 s "broken" clip and a 6 s
//! "reference" clip with different picture and sound. The broken clip loses its `moov`
//! (and, in a second variant, its last 27 %). The scanner then finds the samples using only
//! the reference, and the result is compared with the broken clip's original sample table.
//!
//! Skipped when `ffmpeg` is not installed. Files go to `FOOTAGEFIX_SCAN_OUT`, else a temporary
//! folder.
//!
//! ```sh
//! cargo test --release --test generic_scan_fixtures -- --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use footagefix_core::mp4::atom;
use footagefix_core::mp4::reference::Reference;
use footagefix_core::read_at::FileSource;
use footagefix_core::scan::eval::{self, TrackScore};
use footagefix_core::scan::{self, ScanInput, ScanOptions};

struct Fixture {
    name: &'static str,
    ext: &'static str,
    video: &'static [&'static str],
    audio: &'static [&'static str],
    /// The audio packets can be split without the index. When false (variable-rate Opus),
    /// the audio must be left out: no sample found, no byte given to another track.
    audio_split: bool,
    /// Samples per track that may be missing in the cut variant. AV1 + AAC: the AAC frames
    /// right before a cut AV1 unit that starts with a hidden frame cannot be confirmed (a
    /// hidden frame's header is too weak a sign of a cut frame).
    cut_slack: u64,
}

const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "h264_bframes_aac",
        ext: "mp4",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "3", "-g", "30",
        ],
        audio: &["-c:a", "aac", "-b:a", "128k", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_nob_aac_mov",
        ext: "mov",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "0", "-g", "60",
        ],
        audio: &["-c:a", "aac", "-b:a", "160k", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_baseline_aac_mono",
        ext: "mp4",
        video: &["-c:v", "libx264", "-profile:v", "baseline", "-g", "30"],
        audio: &["-c:a", "aac", "-b:a", "64k", "-ac", "1"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "hevc_bframes_aac",
        ext: "mp4",
        video: &[
            "-c:v",
            "libx265",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "bframes=4:keyint=30:log-level=error",
        ],
        audio: &["-c:a", "aac", "-b:a", "128k", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "hevc_nob_aac",
        ext: "mp4",
        video: &[
            "-c:v",
            "libx265",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "bframes=0:keyint=60:log-level=error",
        ],
        audio: &["-c:a", "aac", "-b:a", "96k", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_pcm16_mov",
        ext: "mov",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-g", "30",
        ],
        audio: &["-c:a", "pcm_s16le", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_pcm24_mov",
        ext: "mov",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "0", "-g", "30",
        ],
        audio: &["-c:a", "pcm_s24le", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "hevc10_422_pcm24_mov",
        ext: "mov",
        video: &[
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv422p10le",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "bframes=3:keyint=24:log-level=error",
        ],
        audio: &["-c:a", "pcm_s24le", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_inband_params_aac",
        ext: "mp4",
        video: &[
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-bf",
            "2",
            "-g",
            "30",
            "-x264-params",
            "repeat-headers=1",
        ],
        audio: &["-c:a", "aac", "-b:a", "128k", "-ac", "2"],
        audio_split: true,
        // The last whole sound frame before the cut has no next frame to confirm its end.
        cut_slack: 1,
    },
    Fixture {
        name: "prores_pcm16_mov",
        ext: "mov",
        video: &["-c:v", "prores_ks", "-profile:v", "2"],
        audio: &["-c:a", "pcm_s16le", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "prores4444_pcm24_mov",
        ext: "mov",
        video: &[
            "-c:v",
            "prores_ks",
            "-profile:v",
            "4",
            "-pix_fmt",
            "yuva444p10le",
        ],
        audio: &["-c:a", "pcm_s24le", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "av1_aac",
        ext: "mp4",
        video: &["-c:v", "libsvtav1", "-preset", "10", "-g", "30"],
        audio: &["-c:a", "aac", "-b:a", "128k", "-ac", "2"],
        audio_split: true,
        cut_slack: 2,
    },
    Fixture {
        name: "h264_ac3",
        ext: "mp4",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-g", "30",
        ],
        audio: &["-c:a", "ac3", "-b:a", "192k", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_eac3",
        ext: "mp4",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-g", "30",
        ],
        audio: &["-c:a", "eac3", "-b:a", "192k", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_opus_cbr",
        ext: "mp4",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-g", "30",
        ],
        audio: &["-c:a", "libopus", "-b:a", "128k", "-vbr", "off", "-ac", "2"],
        audio_split: true,
        cut_slack: 0,
    },
    Fixture {
        name: "h264_opus_vbr",
        ext: "mp4",
        video: &[
            "-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-g", "30",
        ],
        audio: &["-c:a", "libopus", "-b:a", "128k", "-ac", "2"],
        audio_split: false,
        cut_slack: 0,
    },
];

fn out_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("FOOTAGEFIX_SCAN_OUT") {
        return PathBuf::from(d);
    }
    std::env::temp_dir().join("footagefix-scan-fixtures")
}

fn encode(f: &Fixture, out: &Path, seconds: u32, picture: &str, tone: u32) -> bool {
    if out.exists() {
        return true;
    }
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("{picture}=size=640x360:rate=30"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency={tone}:sample_rate=48000"))
        .arg("-t")
        .arg(seconds.to_string())
        .args(f.video)
        .args(
            if f.video[1] == "libx264" && !f.video.contains(&"-pix_fmt") {
                &["-pix_fmt", "yuv420p"][..]
            } else {
                &[][..]
            },
        )
        .args(f.audio)
        .arg(out)
        .status();
    status.is_ok_and(|s| s.success())
}

/// Writes `ftyp` + `mdat` of `src` (the `moov` removed) to `dst`, cut to `keep` of the
/// payload. Returns the payload range in `dst` and the shift of offsets from `src` to `dst`.
fn strip(src: &Path, dst: &Path, keep: f64) -> (std::ops::Range<u64>, i64) {
    let data = std::fs::read(src).unwrap();
    let boxes = atom::scan_top_level(&data).unwrap();
    let ftyp = boxes.iter().find(|b| b.kind.0 == *b"ftyp").unwrap();
    let mdat = boxes.iter().find(|b| b.kind.0 == *b"mdat").unwrap();
    let mut out = data[ftyp.offset as usize..(ftyp.offset + ftyp.size) as usize].to_vec();
    let shift = out.len() as i64 - mdat.offset as i64;
    let payload = mdat.offset + mdat.header_len;
    let end = mdat.offset + mdat.size;
    let cut = payload + ((end - payload) as f64 * keep) as u64;
    out.extend_from_slice(&data[mdat.offset as usize..cut as usize]);
    std::fs::write(dst, &out).unwrap();
    let start = (payload as i64 + shift) as u64;
    (start..out.len() as u64, shift)
}

fn summarize(scores: &[TrackScore], handlers: &[String]) -> String {
    scores
        .iter()
        .map(|s| {
            format!(
                "{}: {}/{} exact ({:.3}%), extra {}, misassigned {}{}{}",
                handlers[s.track],
                if s.pcm { s.bytes_found } else { s.exact },
                if s.pcm { s.bytes_truth } else { s.truth },
                s.accuracy() * 100.0,
                s.extra,
                s.misassigned,
                if s.keyframe_mismatch > 0 {
                    format!(", key mismatch {}", s.keyframe_mismatch)
                } else {
                    String::new()
                },
                if s.order_mismatch > 0 {
                    format!(", order mismatch {}", s.order_mismatch)
                } else {
                    String::new()
                },
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[test]
fn scanner_recovers_ffmpeg_fixtures() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("ffmpeg not found; skipping");
        return;
    }
    let dir = out_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let only = std::env::var("FOOTAGEFIX_SCAN_ONLY").ok();
    let mut failures = Vec::new();
    let mut report = String::from(
        "fixture\tvariant\tmode\ttrack\ttruth\texact\taccuracy\textra\tmisassigned\tkey_mismatch\torder_mismatch\n",
    );
    for f in FIXTURES {
        if only.as_deref().is_some_and(|o| !f.name.contains(o)) {
            continue;
        }
        let broken = dir.join(format!("{}.{}", f.name, f.ext));
        let refp = dir.join(format!("{}_ref.{}", f.name, f.ext));
        if !encode(f, &broken, 20, "testsrc2", 440) || !encode(f, &refp, 6, "testsrc", 1000) {
            eprintln!("{}: encoder not available; skipped", f.name);
            continue;
        }
        let original = Reference::open(&broken).unwrap();
        let reference = Reference::open(&refp).unwrap();
        let mut templates = scan::templates_from_reference(&reference);
        if f.name.contains("inband") {
            // No reference parameter sets: drop the avcC box from the video entry.
            for t in &mut templates {
                if t.handler.0 == *b"vide" {
                    t.sample_entry.truncate(86);
                    let n = t.sample_entry.len() as u32;
                    t.sample_entry[..4].copy_from_slice(&n.to_be_bytes());
                }
            }
        }
        let ref_src = FileSource::open(&refp).unwrap();
        let layout = scan::learn_layout_from(&reference, &ref_src);
        let handlers: Vec<String> = original
            .tracks
            .iter()
            .map(|t| format!("{}/{}", t.handler, t.codec))
            .collect();
        for (variant, keep) in [("nomoov", 1.0), ("truncated", 0.73)] {
            let dst = dir.join(format!("{}_{variant}.bin", f.name));
            let (range, shift) = strip(&broken, &dst, keep);
            let src = FileSource::open(&dst).unwrap();
            let mut truth = eval::truth_from_reference(&original).unwrap();
            eval::adjust_truth(&mut truth, shift, range.clone());
            for (mode, use_layout) in [("layout", true), ("templates", false)] {
                let input = ScanInput {
                    src: &src,
                    range: range.clone(),
                    tracks: &templates,
                    nal_length_size: 0,
                };
                let opts = ScanOptions {
                    layout: use_layout.then_some(&layout),
                    ..Default::default()
                };
                let t0 = std::time::Instant::now();
                let out =
                    scan::scan_with(&input, &opts, &mut |_| {}, &AtomicBool::new(false)).unwrap();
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
                            .take(12)
                            .collect();
                        let extra: Vec<_> = mine
                            .iter()
                            .filter(|x| !t.samples.contains(x))
                            .take(12)
                            .collect();
                        eprintln!("  track {ti} missed {missed:?}\n  extra {extra:?}");
                    }
                    for w in out.samples.windows(2) {
                        if w[1].offset < w[0].offset + w[0].size as u64 {
                            eprintln!("  overlap/out of order {:?} {:?}", w[0], w[1]);
                        }
                    }
                    eprintln!(
                        "  unassigned {:?}",
                        &out.unassigned[..out.unassigned.len().min(12)]
                    );
                    eprintln!("  notes {:?}", out.notes);
                }
                eprintln!(
                    "{:<24} {:<9} {:<9} {:>5} ms  {}",
                    f.name,
                    variant,
                    mode,
                    t0.elapsed().as_millis(),
                    summarize(&scores, &handlers)
                );
                for s in &scores {
                    report.push_str(&format!(
                        "{}\t{variant}\t{mode}\t{}\t{}\t{}\t{:.5}\t{}\t{}\t{}\t{}\n",
                        f.name,
                        handlers[s.track],
                        if s.pcm { s.bytes_truth } else { s.truth },
                        if s.pcm { s.bytes_found } else { s.exact },
                        s.accuracy(),
                        s.extra,
                        s.misassigned,
                        s.keyframe_mismatch,
                        s.order_mismatch
                    ));
                    // With the reference layout the bar is the brief's: 99.9 % exact and no
                    // byte of one track given to another. Audio that cannot be split must be
                    // left out entirely.
                    let unsplit = !f.audio_split && handlers[s.track].starts_with("soun");
                    if unsplit && (s.found > 0 || s.misassigned > 0) {
                        failures.push(format!(
                            "{} {variant} {} not left out",
                            f.name, handlers[s.track]
                        ));
                    } else if !unsplit
                        && mode == "layout"
                        && s.misassigned == 0
                        && variant == "truncated"
                        && s.exact + f.cut_slack >= s.truth
                        && f.cut_slack > 0
                    {
                        // Within the allowance for samples right before the cut.
                    } else if !unsplit
                        && mode == "layout"
                        && (s.accuracy() < 0.999 || s.misassigned > 0)
                    {
                        failures.push(format!("{} {variant} {}", f.name, handlers[s.track]));
                    }
                }
            }
        }
    }
    std::fs::write(dir.join("report.tsv"), report).unwrap();
    assert!(failures.is_empty(), "below 99.9 %: {failures:?}");
}
