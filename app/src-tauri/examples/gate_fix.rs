//! Repairs one file the way the app does and prints one JSON line. `scripts/quality-gate.py`
//! runs it, so the gate checks the label a person sees, not a copy of the rules behind it.
//!
//! ```sh
//! cargo build --release -p footagefix-app --example gate_fix
//! target/release/examples/gate_fix <input> <output> [auto | builtin | <healthy clip>]
//! ```
//!
//! `auto` (the default) also looks for a clip beside the input. `builtin` uses the built-in
//! settings and what the file itself holds. The input is only read. The line has no paths.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use footagefix_app_lib::engine::general;
use footagefix_core::pipeline;
use footagefix_core::pipeline::report::LossKind;
use footagefix_core::repair::ReferenceSource;
use serde_json::json;

fn main() -> ExitCode {
    footagefix_core::init();
    // This program also serves as the Apple check's helper (`playability::apple`).
    if footagefix_core::playability::apple::serve_if_asked() {
        return ExitCode::SUCCESS;
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output, rest @ ..] = args.as_slice() else {
        eprintln!("usage: gate_fix <input> <output> [auto | builtin | <healthy clip>]");
        return ExitCode::from(2);
    };
    let source = match rest.first() {
        None => ReferenceSource::Auto,
        Some(s) if s == "auto" => ReferenceSource::Auto,
        Some(s) if s == "builtin" => ReferenceSource::Builtin,
        Some(s) => ReferenceSource::File(PathBuf::from(s)),
    };
    let input = Path::new(input);
    let verdict = pipeline::diagnose_and_plan(input, Some(source.clone()))
        .ok()
        .map(|d| (d.container, d.verdict.kind));
    let fixed = general::fix_file_with_source(
        input,
        source,
        false,
        None, // the frame rate: no person to ask
        None, // losing results are not kept
        Path::new(output),
        Arc::default(),
        false,
        &mut |_| {},
    );
    let line = match fixed {
        Ok(o) => json!({
            "container": verdict.map(|v| v.0),
            "verdict": verdict.map(|v| v.1),
            "result": o.result,
            "level": o.quality.as_ref().map(|q| q.level),
            "label": o.quality.as_ref().map(|q| q.label.as_str()),
            "note": o.quality.as_ref().and_then(|q| q.note.as_deref()),
            "method": o.attempts.iter().find(|a| a.state == "won").map(|a| a.id),
            // The report says the tones are a guess.
            "tones": o.lost.iter().any(|l| l.kind == LossKind::Tones),
            "error": o.error.as_ref().map(|e| e.title.as_str()),
        }),
        Err(e) => json!({
            "container": verdict.map(|v| v.0),
            "verdict": verdict.map(|v| v.1),
            "result": "failed",
            "error": e.title,
        }),
    };
    println!("{line}");
    ExitCode::SUCCESS
}
