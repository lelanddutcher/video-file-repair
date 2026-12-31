//! `footagefix diagnose` and `footagefix fix`: the general pipeline (any video, folder or card image).

use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use clap::Args;
use footagefix_core::diagnose::{Diagnosis, MoovState};
use footagefix_core::pipeline::{
    self, Applicability, AttemptState, DecodeMode, FixOptions, FixReport, FixResult, PipelineEvent,
    ScoreOptions,
};
use footagefix_core::repair::{ReferenceSource, RepairOptions, Rotation};

use crate::{clear_progress_line, emit_json, hms, parse_rotation};

#[derive(Args)]
pub struct DiagnoseArgs {
    /// The file, card image or device (with --private, also a folder). It is only read.
    pub input: PathBuf,
    /// Report the structure only, safe to share: files are named by a short hash, and no
    /// names, paths or metadata values (camera, serial, dates, location, encoder) are printed.
    /// Nothing is decoded and ffmpeg is never run. Accepts a folder of videos.
    #[arg(long)]
    pub private: bool,
    /// With --private: also repair each file into a new file next to it
    /// (<name>_repaired.MP4). The original is only read, and an existing file is never
    /// replaced. The report gives only the hash, the outcome and the numbers.
    #[arg(long, requires = "private")]
    pub repair: bool,
    /// With --private: also hide the camera maker. Brand codes that name a maker (for
    /// example CAEP or XAVC) are shown as "camera brand code present"; standard codes such
    /// as isom or mp42 stay. Helpers may then need to ask which camera made the file.
    #[arg(long, requires = "private")]
    pub strict: bool,
}

#[derive(Args)]
pub struct FixArgs {
    /// A video file, a folder of videos, or a card image. It is only read, never changed.
    pub input: PathBuf,
    /// Output file (single input only). Default: <name>_repaired.MP4 in --out-dir.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Folder for the results. Default: the current folder.
    #[arg(long)]
    pub out_dir: Option<PathBuf>,
    /// A healthy clip recorded on the same camera with the same settings.
    #[arg(long, conflicts_with_all = ["reference_dir", "builtin"])]
    pub reference: Option<PathBuf>,
    /// A folder searched for a healthy clip from the same camera.
    #[arg(long, conflicts_with = "builtin")]
    pub reference_dir: Option<PathBuf>,
    /// Canon only: use the built-in settings, not clips next to the file.
    #[arg(long)]
    pub builtin: bool,
    /// Canon: use the --reference clip even when the frame-rate or recording-mode check
    /// turns it away. Use it when you know the clip was recorded in the same mode. Every
    /// frame is still checked, and the score drops if sound and picture lengths disagree.
    #[arg(long, requires = "reference")]
    pub use_anyway: bool,
    /// Keep every candidate, not only the best, as <name>_repaired.<method>.MP4.
    #[arg(long)]
    pub keep_candidates: bool,
    /// Run every method that applies, even after one recovered everything.
    #[arg(long)]
    pub try_all: bool,
    /// Replace the output if it already exists.
    #[arg(long)]
    pub force: bool,
    /// Decode every candidate completely with ffmpeg (default: files over 2 GB are sampled).
    /// ffmpeg is the file named by FOOTAGEFIX_FFMPEG, else the first one on PATH.
    #[arg(long, conflicts_with = "no_decode")]
    pub full_decode: bool,
    /// Do not decode candidates with ffmpeg.
    #[arg(long)]
    pub no_decode: bool,
    /// Canon: stop at the first read error instead of skipping unreadable card sectors.
    #[arg(long)]
    pub stop_on_read_error: bool,
    /// Turn the picture clockwise for display: 0, 90, 180 or 270 degrees.
    #[arg(long, value_name = "DEGREES", value_parser = parse_rotation)]
    pub rotate: Option<Rotation>,
}

pub fn run_diagnose(args: &DiagnoseArgs, json: bool) -> footagefix_core::Result<()> {
    let d = pipeline::diagnose_and_plan(&args.input, None)?;
    if json {
        emit_json(&serde_json::json!({ "event": "result", "diagnosis": d }));
    } else {
        print_diagnosis(&d);
    }
    Ok(())
}

fn print_diagnosis(d: &Diagnosis) {
    println!("{}", d.path.display());
    println!("  {}", d.verdict.message);
    println!();
    println!(
        "  file: {} ({:.2} GB), {}",
        d.container.describe(),
        d.file_size as f64 / 1e9,
        match &d.extension {
            Some(e) => format!(".{e}"),
            None => "no extension".into(),
        }
    );
    if let Some(c) = &d.camera {
        println!("  camera: {c}");
    }
    if let Some(v) = &d.video {
        let ps = match v.in_band_parameter_sets {
            Some(true) => ", settings repeated in the stream",
            Some(false) => ", settings not in the stream",
            None => "",
        };
        println!("  video: {}{ps}", v.describe());
    }
    if let Some(a) = &d.audio {
        println!("  audio: {a}");
    }
    if let Some(m) = &d.mp4 {
        let brands: Vec<String> = m.compatible_brands.iter().map(|b| b.to_string()).collect();
        if let Some(b) = m.major_brand {
            println!("  brand: '{b}' (compatible: {})", brands.join(", "));
        }
        let moov = match m.moov {
            MoovState::Present => "present",
            MoovState::Absent => "missing",
            MoovState::Truncated => "cut off",
            MoovState::Damaged => "damaged",
        };
        let order: Vec<String> = m
            .boxes
            .iter()
            .take(8)
            .map(|b| {
                if b.complete {
                    b.kind.to_string()
                } else {
                    format!("{}(cut)", b.kind)
                }
            })
            .collect();
        println!(
            "  boxes: {}{}",
            order.join(" "),
            if m.box_count > 8 {
                format!(" ... ({} in all)", m.box_count)
            } else {
                String::new()
            }
        );
        println!(
            "  index (moov): {moov}{}{}",
            m.moov_error
                .as_ref()
                .map_or(String::new(), |e| format!(" ({e})")),
            m.chunk_offsets
                .as_ref()
                .map_or(String::new(), |c| format!(", offsets in {c}"))
        );
        if let Some(md) = &m.mdat {
            println!(
                "  media data (mdat): {:.2} GB in the file{}",
                md.payload_in_file as f64 / 1e9,
                if md.size_field_zero {
                    ", size never filled in"
                } else {
                    ""
                }
            );
        }
        if m.fragmented {
            println!(
                "  fragments: {}{}",
                m.fragments,
                if m.last_fragment_complete {
                    ""
                } else {
                    ", the last one is cut off"
                }
            );
        }
        for t in &m.tracks {
            println!(
                "  track {} {} {}: {} samples, {}{}",
                t.track_id,
                t.handler,
                t.codec,
                t.samples,
                hms(t.seconds),
                if t.samples_in_file < t.samples {
                    format!(
                        ", {} past the end of the file",
                        t.samples - t.samples_in_file
                    )
                } else {
                    String::new()
                }
            );
        }
        if let Some(w) = &m.writer {
            println!("  written by: {w}");
        }
    }
    if let Some(c) = &d.canon {
        let pattern: Vec<String> = c.pattern.iter().map(|k| k.to_string()).collect();
        println!(
            "  Canon recovery index: yes ({} groups sampled; first interval: {})",
            c.groups_sampled,
            pattern.join(" ")
        );
        if let Some(r) = &c.recording {
            println!("  recording: {r}");
        }
    }
    for v in &d.vendors {
        println!("  signature: {} — {}", v.vendor, v.evidence);
    }
    if let Some(e) = &d.estimate {
        println!(
            "  expected length: {}{} (from {})",
            hms(e.seconds),
            e.frames.map_or(String::new(), |f| format!(", {f} frames")),
            e.basis
        );
    }
    if d.tail_zero_bytes > 0 {
        println!(
            "  empty end: the last {:.1} MB are zeros",
            d.tail_zero_bytes as f64 / 1e6
        );
    }
    let dec = &d.decode;
    match (dec.ffmpeg_found, dec.first_frame_decodes) {
        (false, _) => {
            println!("  decode check: skipped (no ffmpeg on PATH or in FOOTAGEFIX_FFMPEG)")
        }
        (true, Some(true)) => println!("  decode check: the first frame decodes with ffmpeg"),
        (true, Some(false)) => println!(
            "  decode check: the first frame does not decode ({})",
            dec.decode_error.as_deref().unwrap_or("")
        ),
        (true, None) => {}
    }
    if let Some(n) = &dec.hardware_note {
        println!("  hardware: {n}");
    }
    if let Some(dc) = &d.playability.decision {
        println!("  decision: {}", dc.line);
    }
    // Measured players first; a rule's sentence says "expected".
    let mut players: Vec<_> = d
        .playability
        .results
        .iter()
        .filter(|r| {
            r.source.is_measured()
                || !matches!(r.plays, footagefix_core::playability::Plays::Unknown { .. })
        })
        .collect();
    players.sort_by_key(|r| !r.source.is_measured());
    for r in players {
        println!(
            "  player: {}",
            footagefix_core::playability::decision::sentence_in(r, d.playability.decision.as_ref())
        );
    }
    if !d.advice.is_empty() {
        println!();
        for a in &d.advice {
            let warn = if a.before_offload {
                "Before you copy anything off the card: "
            } else {
                ""
            };
            println!("  {}: {warn}{}", a.vendor, a.message);
        }
    }
    if !d.strategies.is_empty() {
        println!();
        println!("  repair methods:");
        for p in &d.strategies {
            let mark = match p.applicability {
                Applicability::Applicable { .. } => "yes ",
                Applicability::NeedsReference { .. } => "ref?",
                Applicability::NotApplicable { .. } => "no  ",
            };
            println!(
                "    [{mark}] {:<16} {}",
                p.strategy.name(),
                p.applicability.why()
            );
        }
    }
    for n in &d.notes {
        println!("  note: {n}");
    }
    println!("  ({} ms)", d.elapsed_ms);
}

/// Returns `false` when the input could not be repaired (the report says why).
pub fn run_fix(args: &FixArgs, json: bool) -> footagefix_core::Result<bool> {
    let reference = match (&args.reference, &args.reference_dir) {
        (Some(r), _) => Some(ReferenceSource::File(r.clone())),
        (None, Some(d)) => Some(ReferenceSource::Dir(d.clone())),
        (None, None) if args.builtin => Some(ReferenceSource::Builtin),
        _ => None,
    };
    let opts = FixOptions {
        output: args.output.clone(),
        out_dir: args.out_dir.clone(),
        reference,
        keep_candidates: args.keep_candidates,
        try_all: args.try_all,
        overwrite: args.force,
        repair: RepairOptions {
            stop_on_read_error: args.stop_on_read_error,
            force_reference: args.use_anyway,
            rotation: args.rotate,
            ..Default::default()
        },
        score: ScoreOptions {
            decode: if args.no_decode {
                DecodeMode::Off
            } else if args.full_decode {
                DecodeMode::Full
            } else {
                DecodeMode::Auto
            },
        },
        ..Default::default()
    };
    let report = pipeline::fix(&args.input, &opts, &mut printer(json))?;
    if json {
        emit_json(&serde_json::json!({ "event": "result", "fix": report }));
    } else {
        clear_progress_line();
        print_report(&report, 0);
    }
    let failed = |r: &FixReport| r.result == FixResult::Failed;
    Ok(!failed(&report) && !report.children.iter().any(failed))
}

pub fn printer(json: bool) -> impl FnMut(&PipelineEvent) {
    let tty = std::io::stderr().is_terminal();
    move |ev: &PipelineEvent| {
        if json {
            emit_json(ev);
            return;
        }
        match ev {
            PipelineEvent::Input { path } => {
                clear_progress_line();
                eprintln!("== {}", path.display());
            }
            PipelineEvent::Diagnosed { diagnosis } => {
                clear_progress_line();
                eprintln!("{}", diagnosis.verdict.message);
            }
            PipelineEvent::StrategySkipped { .. } => {}
            PipelineEvent::StrategyStarted { message, .. } => {
                clear_progress_line();
                eprintln!("{message}...");
            }
            PipelineEvent::Phase { message, .. } => {
                clear_progress_line();
                eprintln!("  {message}...");
            }
            PipelineEvent::Progress {
                stage, done, total, ..
            } if tty && *total > 0 => {
                let pct = *done as f64 * 100.0 / *total as f64;
                let unit = if stage == "analyzing_video" {
                    format!("{done}/{total} frames")
                } else if stage == "picture_size" {
                    format!("{done}/{total} tries")
                } else {
                    format!("{:.1}/{:.1} GB", *done as f64 / 1e9, *total as f64 / 1e9)
                };
                eprint!("\r    {pct:5.1}%  {unit}   ");
                let _ = std::io::stderr().flush();
            }
            PipelineEvent::Progress { .. } => {}
            PipelineEvent::Note { .. } => {}
            PipelineEvent::StrategyFailed { strategy, reason } => {
                clear_progress_line();
                eprintln!("  {strategy} failed: {reason}");
            }
            PipelineEvent::Scored { strategy, score } => {
                clear_progress_line();
                eprintln!(
                    "  {strategy}: score {}/1000{}",
                    score.total,
                    if score.complete { ", complete" } else { "" }
                );
            }
            PipelineEvent::Chosen { .. } => {}
        }
    }
}

pub fn print_report(r: &FixReport, depth: usize) {
    let pad = "  ".repeat(depth);
    if depth > 0 || r.result == FixResult::Collection {
        println!("{pad}{}", r.input.display());
    }
    match r.result {
        FixResult::Repaired => {
            if let Some(o) = &r.output {
                println!("{pad}Repaired: {}", o.display());
                // The repaired file, checked in the players this computer can measure.
                for p in footagefix_core::playability::measure(o) {
                    println!(
                        "{pad}  player: {}",
                        footagefix_core::playability::decision::sentence(&p)
                    );
                }
            }
        }
        FixResult::NothingToRepair => println!("{pad}Nothing to repair."),
        FixResult::Failed => println!("{pad}Not repaired."),
        FixResult::Collection => {}
    }
    for s in &r.summary {
        println!("{pad}  {s}");
    }
    if r.result == FixResult::Repaired {
        for line in &r.explain {
            println!("{pad}  score: {line}");
        }
        for n in &r.notes {
            println!("{pad}  note: {n}");
        }
        for a in &r.attempts {
            if let AttemptState::Skipped { reason } = &a.state {
                println!("{pad}  not tried: {} ({reason})", a.strategy);
            }
        }
    }
    for c in &r.children {
        println!();
        print_report(c, depth + 1);
    }
}
