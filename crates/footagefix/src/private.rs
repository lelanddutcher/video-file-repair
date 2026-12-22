//! `footagefix diagnose --private`: the structure of a file or folder, safe to share.
//!
//! Files are named by a short hash. No path, name or metadata value is printed, and ffmpeg is
//! turned off for the whole run. Only the paths the user gave are read: never the current
//! folder, the folders next to the input or the card root. See
//! `footagefix_core::diagnose::private`.

use std::path::{Path, PathBuf};

use footagefix_core::diagnose::private::{CAMERA_BRAND, FileIds, PrivateDiagnosis, PrivateRepair};
use footagefix_core::diagnose::{DiagnoseOptions, MoovState};
use footagefix_core::pipeline::{self, DecodeMode, FixOptions, FixResult, ScoreOptions};
use footagefix_core::repair::ReferenceSource;
use serde::Serialize;

use crate::fix::DiagnoseArgs;
use crate::{emit_json, hms};

/// One input file in the report.
#[derive(Serialize)]
struct Entry {
    id: String,
    /// A stable error code when the file could not be read.
    error: Option<&'static str>,
    diagnosis: Option<PrivateDiagnosis>,
    repair: Option<PrivateRepair>,
}

/// Stops the two ways in which a name can get to standard error: a debug listing of the engine,
/// and the text of a crash.
pub fn no_names_on_stderr() -> Result<(), String> {
    if std::env::var_os("FOOTAGEFIX_SETTINGS_DEBUG").is_some() {
        return Err("unset FOOTAGEFIX_SETTINGS_DEBUG first: it prints file names".into());
    }
    std::panic::set_hook(Box::new(|_| {
        eprintln!("FootageFix: one step failed inside the program.");
    }));
    Ok(())
}

/// Runs the private diagnosis (and repair). Returns `false` when an input could not be read
/// or a repair failed.
pub fn run(args: &DiagnoseArgs, json: bool) -> bool {
    // First, before anything can look for ffmpeg.
    footagefix_core::ffmpeg::disable();
    if let Err(e) = no_names_on_stderr() {
        eprintln!("error: {e}");
        return false;
    }
    let ids = FileIds::new();
    let files = match inputs(&args.input) {
        Ok(f) => f,
        Err(code) => {
            report_error(code, json);
            return false;
        }
    };
    let reference = reference_for(&args.input);
    let opts = DiagnoseOptions {
        decode_check: false,
        data_check: true,
        structure_only: true,
    };
    let mut ok = true;
    let mut entries = Vec::new();
    for f in &files {
        let id = ids.id(f);
        let mut e = Entry {
            id: id.clone(),
            error: None,
            diagnosis: None,
            repair: None,
        };
        match pipeline::diagnose_and_plan_with(f, Some(reference.clone()), &opts) {
            Ok(d) => {
                let mut p = PrivateDiagnosis::from_diagnosis(&d, id.clone());
                if args.strict {
                    p.strict();
                }
                e.diagnosis = Some(p);
            }
            Err(err) => {
                ok = false;
                e.error = Some(err.user_message().kind);
            }
        }
        if args.repair && e.diagnosis.is_some() {
            let r = repair(f, id, &ids, &reference);
            ok &= r.result != FixResult::Failed;
            e.repair = Some(r);
        }
        if !json {
            print_entry(&e, args.repair);
        }
        entries.push(e);
    }
    if json {
        emit_json(&serde_json::json!({
            "event": "result",
            "private": { "files": entries, "repair": args.repair, "strict": args.strict },
        }));
    } else if files.is_empty() {
        println!("No video files found.");
    }
    ok
}

/// Where the repair methods may look for a healthy clip's settings: only inside the paths the
/// user gave. A folder lends its own clips; a single file uses its own data and the built-in
/// profiles. Never [`ReferenceSource::Auto`]: it reads the file's folder (the current folder
/// for a bare file name), the folders next to it and the card root.
fn reference_for(input: &Path) -> ReferenceSource {
    if input.is_dir() {
        ReferenceSource::Dir(input.to_path_buf())
    } else {
        ReferenceSource::Builtin
    }
}

/// The files to look at: the input, or the video files in the input folder.
fn inputs(input: &Path) -> Result<Vec<PathBuf>, &'static str> {
    if input.is_dir() {
        pipeline::video_files_in(input).map_err(|_| "folder_unreadable")
    } else if input.exists() {
        Ok(vec![input.to_path_buf()])
    } else {
        Err("not_found")
    }
}

fn report_error(code: &'static str, json: bool) {
    let message = match code {
        "folder_unreadable" => "The folder cannot be read.",
        _ => "The input does not exist or cannot be read.",
    };
    if json {
        emit_json(&serde_json::json!({ "event": "error", "kind": code, "message": message }));
    } else {
        eprintln!("error: {message}");
    }
}

/// Repairs `f` into `<name>_repaired.MP4` next to it. Never replaces a file; never decodes.
fn repair(f: &Path, id: String, ids: &FileIds, reference: &ReferenceSource) -> PrivateRepair {
    let opts = FixOptions {
        out_dir: Some(footagefix_core::volume::parent_dir(f)),
        reference: Some(reference.clone()),
        overwrite: false,
        score: ScoreOptions {
            decode: DecodeMode::Off,
        },
        ..Default::default()
    };
    match pipeline::fix(f, &opts, &mut |_| {}) {
        Ok(r) => PrivateRepair::from_report(&r, ids),
        Err(e) => PrivateRepair::failed(id, e.user_message().kind),
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn print_entry(e: &Entry, repairing: bool) {
    println!("file {}", e.id);
    if let Some(code) = e.error {
        println!("  error: the file cannot be read ({code})");
        println!();
        return;
    }
    let Some(d) = &e.diagnosis else {
        return;
    };
    print_diagnosis(d);
    if let Some(r) = &e.repair {
        print_repair(r, 1);
    } else if repairing {
        println!("  repair: not run");
    }
    println!();
}

fn print_diagnosis(d: &PrivateDiagnosis) {
    println!("  verdict: {}", ser_name(&d.verdict));
    println!("  cause: {}", d.cause);
    println!(
        "  container: {} ({}), {} bytes",
        ser_name(&d.container),
        d.container.describe(),
        d.file_size
    );
    println!(
        "  valid data: ends at byte {} ({:.1} % of the file): {}",
        d.valid_data.end,
        d.valid_data.fraction * 100.0,
        d.valid_data.basis
    );
    if d.head_zero_bytes > 0 {
        println!("  zeros at the start: {} bytes", d.head_zero_bytes);
    }
    if d.tail_zero_bytes > 0 {
        println!("  zeros at the end: {} bytes", d.tail_zero_bytes);
    }
    if let Some(o) = d.payload_offset {
        println!("  media data starts at byte {o}");
    }
    if !d.boxes.is_empty() {
        println!("  boxes ({} at the top level):", d.box_count);
        for b in &d.boxes {
            println!(
                "    {:<4}  offset {:>12}  size {:>12}{}",
                b.kind,
                b.offset,
                b.size,
                if b.complete { "" } else { "  (cut off)" }
            );
        }
        if d.box_count > d.boxes.len() as u64 {
            println!("    ... {} more", d.box_count - d.boxes.len() as u64);
        }
        if d.ends_inside_box {
            println!("  the file ends inside its last box");
        }
        if d.trailing_bytes > 0 {
            println!("  bytes after the last box: {}", d.trailing_bytes);
        }
    }
    if let Some(i) = &d.index {
        let moov = match i.moov {
            MoovState::Present => "present",
            MoovState::Absent => "missing",
            MoovState::Truncated => "cut off",
            MoovState::Damaged => "damaged",
        };
        println!(
            "  index (moov): {moov}{}{}",
            i.moov_offset
                .map_or(String::new(), |o| format!(", at byte {o}")),
            i.moov_size
                .map_or(String::new(), |s| format!(", {s} bytes"))
        );
        if let Some(err) = &i.moov_error {
            println!("  index error: {err}");
        }
        println!(
            "  needed boxes: present {}; missing {}",
            list(&i.present),
            list(&i.missing)
        );
        if let Some(b) = &i.major_brand {
            let compat: Vec<String> = i.compatible_brands.iter().map(|b| brand(b)).collect();
            println!("  brand: {} (compatible: {})", brand(b), compat.join(", "));
        }
        if let Some(m) = &i.mdat {
            println!(
                "  media data (mdat): at byte {}, header {} bytes, {} payload bytes in the file \
                 of {} declared{}",
                m.offset,
                m.header_len,
                m.payload_in_file,
                m.declared_payload,
                if m.size_field_zero {
                    ", size field is 0"
                } else if m.size_placeholder {
                    ", size field is a placeholder"
                } else {
                    ""
                }
            );
        }
        if i.moov != MoovState::Absent {
            println!("  index after media data: {}", yes_no(i.moov_after_mdat));
        }
        if i.fragmented {
            println!(
                "  fragments: {}, last one complete: {}",
                i.fragments,
                yes_no(i.last_fragment_complete)
            );
        }
        if let Some(c) = &i.chunk_offsets {
            println!(
                "  chunk offsets: {c}{}",
                if i.offsets_wrapped {
                    ", wrapped around 4 GiB"
                } else {
                    ""
                }
            );
        }
        if i.samples_past_end > 0 {
            println!("  samples past the end of the file: {}", i.samples_past_end);
        }
        if let Some(n) = i.damaged_samples {
            println!(
                "  damaged samples: {n}{}",
                i.first_damaged_offset
                    .map_or(String::new(), |o| format!(", the first at byte {o}"))
            );
        }
    }
    for t in &d.tracks {
        let sound = match (t.channels, t.sample_rate) {
            (Some(c), Some(r)) => format!(", {c} ch, {r} Hz"),
            _ => String::new(),
        };
        println!(
            "  track {} {} {}: {} samples ({} in the file), {} ({} in the file), timescale {}{}, \
             {}{sound}",
            t.track_id,
            t.handler,
            t.codec,
            t.samples,
            t.samples_in_file,
            hms(t.seconds),
            hms(t.seconds_in_file),
            t.timescale,
            t.sample_duration
                .map_or(String::new(), |s| format!(", sample duration {s}")),
            t.offset_box
        );
    }
    if let Some(v) = &d.video {
        let mut s = v.codec.clone();
        if let Some(p) = &v.profile {
            s.push_str(&format!(" {p}"));
        }
        if v.width > 0 {
            s.push_str(&format!(", {}x{}", v.width, v.height));
        }
        if let Some(c) = &v.chroma {
            s.push_str(&format!(" {c}"));
        }
        if let Some(b) = v.bit_depth {
            s.push_str(&format!(" {b}-bit"));
        }
        if let Some(f) = v.fps {
            s.push_str(&format!(", {f:.3} fps"));
        }
        if let Some(n) = v.nal_length_size {
            s.push_str(&format!(", {n}-byte NAL lengths"));
        }
        if let Some(b) = v.in_band_parameter_sets {
            s.push_str(if b {
                ", parameter sets in the stream"
            } else {
                ", parameter sets not in the stream"
            });
        }
        println!("  video: {s}");
    }
    if let Some(a) = &d.audio {
        println!("  audio: {a}");
    }
    if let Some(c) = &d.canon {
        let pattern: Vec<String> = c.pattern.iter().map(|k| k.to_string()).collect();
        println!(
            "  Canon recovery index (repi): from byte {}, {} groups sampled{}{}{}; first \
             interval: {}",
            c.payload_start,
            c.groups_sampled,
            if c.walked_to_end { " (to the end)" } else { "" },
            c.fps.map_or(String::new(), |f| format!(", {f:.3} fps")),
            c.byte_rate
                .map_or(String::new(), |r| format!(", {r:.0} bytes per second")),
            pattern.join(" ")
        );
    }
    if let Some(x) = &d.expected {
        println!(
            "  expected length: {}{}",
            hms(x.seconds),
            x.frames.map_or(String::new(), |f| format!(", {f} frames"))
        );
    }
    if !d.strategies.is_empty() {
        println!("  repair methods:");
        for s in &d.strategies {
            let mark = match s.state {
                "applicable" => "yes ",
                "needs_reference" => "ref?",
                _ => "no  ",
            };
            println!("    [{mark}] {:<16} {}", s.strategy.name(), s.method);
        }
    }
}

fn print_repair(r: &PrivateRepair, depth: usize) {
    let pad = "  ".repeat(depth);
    let outcome = match r.result {
        FixResult::Repaired => "repaired; the new file is next to the original",
        FixResult::NothingToRepair => "nothing to repair",
        FixResult::Failed => "not repaired",
        FixResult::Collection => "recordings found",
    };
    println!("{pad}repair: {outcome}");
    if let Some(code) = r.error {
        println!("{pad}  error: {code}");
    }
    if let Some(w) = r.winner {
        println!(
            "{pad}  method: {}{}{}",
            w.name(),
            r.score
                .map_or(String::new(), |s| format!(", score {s}/1000")),
            match r.complete {
                Some(true) => ", complete",
                Some(false) => ", incomplete",
                None => "",
            }
        );
    }
    if let (Some(f), Some(s)) = (r.video_frames, r.seconds) {
        println!(
            "{pad}  recovered: {f} video frames, {}, {} track(s)",
            hms(s),
            r.tracks.unwrap_or(0)
        );
    }
    for l in &r.lost {
        println!(
            "{pad}  lost: {}{}",
            ser_name(&l.kind),
            l.seconds.map_or(String::new(), |s| format!(", {s:.3} s"))
        );
    }
    for a in &r.attempts {
        println!(
            "{pad}  tried {}: {}{}",
            a.strategy.name(),
            a.state,
            a.score.map_or(String::new(), |s| format!(" ({s}/1000)"))
        );
    }
    for c in &r.children {
        println!("{pad}  recording {}", c.id);
        print_repair(c, depth + 2);
    }
}

/// A brand code in quotes (`'isom'`); the strict-mode label as it is.
fn brand(b: &str) -> String {
    if b == CAMERA_BRAND {
        b.to_string()
    } else {
        format!("'{b}'")
    }
}

fn list(v: &[&str]) -> String {
    if v.is_empty() {
        "none".into()
    } else {
        v.join(", ")
    }
}

/// The snake_case name serde gives a unit enum value.
fn ser_name(v: &impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}
