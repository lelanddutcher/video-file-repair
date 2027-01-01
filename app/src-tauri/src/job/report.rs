//! "Report this": a text about one file that a person can post in a public issue.
//!
//! It is built from a list of what may go in, not by removing what may not:
//!
//! - the engine's private diagnosis ([`PrivateDiagnosis`]): sizes, boxes, codecs, counts;
//! - the methods that were tried, with their results and scores;
//! - the app's own sentences, with every value that is not a plain number taken out
//!   ([`i18n::scrub`]);
//! - the app's version and the system;
//! - the camera model, only while the person leaves that box ticked.
//!
//! File and folder names, paths, dates, places, serial numbers and owner names are in none of
//! these. The page shows the whole text before anything leaves the app, and nothing is sent: the
//! person posts it.

use std::fmt::Write;
use std::path::Path;

use footagefix_core::diagnose::private::{FileIds, PrivateDiagnosis};
use footagefix_core::diagnose::{Container, DiagnoseOptions, MoovState};
use footagefix_core::{pipeline, share};
use job_protocol::i18n::scrub;
use job_protocol::{FileDetail, FileRow, LossKind, ProfileText, ReportText, Status};
use serde::Serialize;

/// The issue forms of the public repository (`.github/ISSUE_TEMPLATE`).
const FORM_REPAIR: &str = "repair-report.yml";
const FORM_CANON: &str = "camera-report.yml";
const FORM_SAMPLE: &str = "broken-sample.yml";
const FORM_PROFILE: &str = "camera-profile.yml";

/// Boxes listed at most: a fragmented file has thousands.
const MAX_BOXES: usize = 16;

/// The address of an issue form. `None` for a name that is not one of ours.
pub fn form_url(form: &str) -> Option<String> {
    [FORM_REPAIR, FORM_CANON, FORM_SAMPLE, FORM_PROFILE]
        .contains(&form)
        .then(|| {
            format!(
                "{}/issues/new?template={form}",
                env!("CARGO_PKG_REPOSITORY")
            )
        })
}

/// Builds the report. Reads the original's structure again (never writes); slow drives make
/// this slow, so call it off the main thread.
pub fn build(path: &Path, row: &FileRow, detail: &FileDetail, camera: bool) -> ReportText {
    let opts = DiagnoseOptions {
        decode_check: false,
        data_check: true,
        structure_only: true,
    };
    let diagnosis = pipeline::diagnose_and_plan_with(path, None, &opts)
        .map(|d| PrivateDiagnosis::from_diagnosis(&d, FileIds::new().id(path)))
        .map_err(|e| e.user_message().kind);
    let form = match (&diagnosis, row.status) {
        (Ok(d), _) if d.container == Container::CanonDat => FORM_CANON,
        (_, Status::Unsupported | Status::Empty) => FORM_SAMPLE,
        _ => FORM_REPAIR,
    };
    ReportText {
        text: write(row, detail, &diagnosis, camera),
        form: form.to_string(),
    }
}

/// The camera profile of a healthy file ([`share`]). Reads the file's structure; call off the main
/// thread. An error is a sentence for the page.
pub fn profile(path: &Path) -> Result<ProfileText, String> {
    let p = share::export(path).map_err(|e| e.message().to_string())?;
    let known = share::to_bank(&p)
        .is_ok_and(|made| share::same_settings(&made, footagefix_core::bank::bank()).is_some());
    Ok(ProfileText {
        text: p.to_text(),
        form: FORM_PROFILE.to_string(),
        known,
        unnamed: [&p.make, &p.model].contains(&&share::UNKNOWN.to_string()),
        exported_with: p.exported_with,
    })
}

/// `writeln!` to a `String` cannot fail.
macro_rules! line {
    ($out:expr, $($a:tt)*) => { let _ = writeln!($out, $($a)*); };
}

fn write(
    row: &FileRow,
    detail: &FileDetail,
    diagnosis: &Result<PrivateDiagnosis, &'static str>,
    camera: bool,
) -> String {
    let mut o = String::new();
    line!(
        o,
        "FootageFix {}, {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    line!(o, "Result: {}", row.status.label());
    if camera && let Some(c) = camera_model(&row.camera) {
        line!(o, "Camera: {c}");
    }
    line!(o, "Diagnosis: {}", scrub(&detail.headline));
    if let Some(n) = &row.note {
        line!(o, "Note: {}", scrub(n));
    }
    if let Some(r) = &detail.outcome {
        line!(o, "\nRepair");
        if let Some(e) = &r.error {
            line!(o, "  {}", scrub(e).replace('\n', "\n  "));
        }
        for a in &r.attempts {
            let score = a
                .score
                .map(|s| format!(", {s} of 1000"))
                .unwrap_or_default();
            line!(o, "  {}: {}{score}", scrub(&a.label), word(&a.state));
            if !a.note.is_empty() {
                line!(o, "    {}", scrub(&a.note).replace('\n', "\n    "));
            }
        }
        if let Some(s) = r.picture_seconds() {
            line!(
                o,
                "  Recovered: {s:.2} s{}{}",
                r.expected_seconds
                    .map(|e| format!(" of about {e:.2} s"))
                    .unwrap_or_default(),
                r.video_frames
                    .map(|n| format!(", {n} frames"))
                    .unwrap_or_default()
            );
        }
        for l in &r.lost {
            let kind = match l.kind {
                LossKind::Cutoff => "not saved",
                _ if l.audio_only => "sound lost",
                _ => "lost",
            };
            let at = match (l.from, l.to) {
                (Some(a), Some(b)) => format!(" at {a:.2}–{b:.2} s"),
                _ => String::new(),
            };
            let len = l.seconds.map(|s| format!(" {s:.2} s")).unwrap_or_default();
            line!(o, "  {kind}:{len}{at}");
        }
        if let Some(b) = r.unassigned_bytes {
            line!(o, "  Data in no track: {b} bytes");
        }
        if let Some(t) = &r.timing {
            line!(o, "  {}", scrub(t));
        }
        line!(
            o,
            "  Healthy clip used: {}",
            if r.clip_used.is_some() { "yes" } else { "no" }
        );
    }
    for p in &detail.players {
        line!(
            o,
            "Player: {} ({})",
            scrub(&p.text),
            if p.measured { "checked" } else { "expected" }
        );
    }
    line!(o, "\nFile");
    match diagnosis {
        Ok(d) => structure(&mut o, d),
        Err(kind) => {
            line!(o, "  could not be read for this report: {kind}");
        }
    }
    o.trim_end().to_string()
}

/// How the file is built. Every value is a number or a word of the engine's own lists.
fn structure(o: &mut String, d: &PrivateDiagnosis) {
    line!(o, "  {} ({})", d.container.describe(), name(&d.container));
    line!(
        o,
        "  {} bytes; {}: {}",
        d.file_size,
        name(&d.verdict),
        d.cause
    );
    line!(
        o,
        "  usable data ends at byte {} ({:.1} %)",
        d.valid_data.end,
        d.valid_data.fraction * 100.0
    );
    if d.head_zero_bytes + d.tail_zero_bytes > 0 {
        line!(
            o,
            "  zeros: {} bytes at the start, {} at the end",
            d.head_zero_bytes,
            d.tail_zero_bytes
        );
    }
    for b in d.boxes.iter().take(MAX_BOXES) {
        let cut = if b.complete { "" } else { ", cut off" };
        line!(o, "  box {} at {}, {} bytes{cut}", b.kind, b.offset, b.size);
    }
    if d.box_count > MAX_BOXES as u64 {
        line!(o, "  … {} boxes in all", d.box_count);
    }
    if let Some(i) = &d.index {
        let state = match i.moov {
            MoovState::Present => "present",
            MoovState::Absent => "missing",
            MoovState::Truncated => "cut off",
            MoovState::Damaged => "damaged",
        };
        line!(o, "  index: {state}");
        if let Some(e) = &i.moov_error {
            line!(o, "  index error: {e}");
        }
        if let Some(b) = &i.major_brand {
            line!(o, "  brand: {b} ({})", i.compatible_brands.join(", "));
        }
        if i.fragmented {
            line!(o, "  fragments: {}", i.fragments);
        }
        if i.samples_past_end > 0 {
            line!(o, "  samples past the end: {}", i.samples_past_end);
        }
        if let Some(n) = i.damaged_samples {
            line!(o, "  damaged samples: {n}");
        }
    }
    for t in &d.tracks {
        let sound = match (t.channels, t.sample_rate) {
            (Some(c), Some(r)) => format!(", {c} ch, {r} Hz"),
            _ => String::new(),
        };
        line!(
            o,
            "  track {} {}: {} samples ({} in the file), {:.2} s, timescale {}{}{sound}",
            t.handler,
            t.codec,
            t.samples,
            t.samples_in_file,
            t.seconds,
            t.timescale,
            t.sample_duration
                .map(|s| format!(", {s} each"))
                .unwrap_or_default()
        );
    }
    if let Some(v) = &d.video {
        let mut s = format!("{} {}x{}", v.codec, v.width, v.height);
        for part in [
            v.profile.clone(),
            v.chroma.clone(),
            v.bit_depth.map(|b| format!("{b}-bit")),
            v.fps.map(|f| format!("{f:.3} fps")),
        ]
        .into_iter()
        .flatten()
        {
            s.push_str(", ");
            s.push_str(&part);
        }
        line!(o, "  video: {s}");
    }
    if let Some(a) = &d.audio {
        line!(o, "  sound: {a}");
    }
    if let Some(c) = &d.canon {
        let pattern: Vec<String> = c.pattern.iter().map(|k| k.to_string()).collect();
        line!(
            o,
            "  Canon recovery index: from byte {}, {} groups read, {}",
            c.payload_start,
            c.groups_sampled,
            pattern.join(" ")
        );
    }
    if let Some(e) = &d.expected {
        line!(o, "  expected length: {:.2} s", e.seconds);
    }
    let methods: Vec<String> = d
        .strategies
        .iter()
        .filter(|s| s.state != "not_applicable")
        .map(|s| match s.state {
            "needs_reference" => format!("{} (needs a clip)", s.strategy.name()),
            _ => s.strategy.name().to_string(),
        })
        .collect();
    line!(
        o,
        "  methods that apply: {}",
        if methods.is_empty() {
            "none".into()
        } else {
            methods.join(", ")
        }
    );
}

/// The name serde gives a unit enum value ("missing_index").
fn name(v: &impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// A state of an attempt; the back-end's own words only.
fn word(state: &str) -> &'static str {
    match state {
        "won" => "kept",
        "scored" => "tried",
        "skipped" => "skipped",
        _ => "failed",
    }
}

/// The camera's name when it looks like a model. It is text from the file, so anything that is
/// long, has odd characters or holds a long number (a serial number) is left out.
fn camera_model(c: &str) -> Option<&str> {
    let fine = c.len() <= 40
        && !c.starts_with("Unknown")
        && c.chars()
            .all(|x| x.is_alphanumeric() || matches!(x, ' ' | '-' | '+' | '(' | ')' | '.'))
        && !c
            .split(|x: char| !x.is_ascii_digit())
            .any(|digits| digits.len() > 4);
    fine.then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_camera_that_may_name_a_person_or_a_serial_stays_out() {
        assert_eq!(
            camera_model("Canon EOS R5 Mark II"),
            Some("Canon EOS R5 Mark II")
        );
        for bad in [
            "Unknown camera",
            "Camera 0123456789",
            "sam@example.com",
            "a camera with a very long name that says too much about it",
        ] {
            assert_eq!(camera_model(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_our_own_forms_open() {
        assert!(form_url(FORM_CANON).unwrap().ends_with("camera-report.yml"));
        assert!(form_url(FORM_PROFILE).is_some());
        assert_eq!(form_url("x&body=secret"), None);
    }

    /// Names, dates, places and serial numbers in every field the report reads, and in the
    /// file: none may come out.
    #[test]
    fn nothing_personal_gets_into_the_report() {
        const SECRETS: [&str; 9] = [
            "Sam",
            "Smith",
            "wedding",
            "2026-05-12",
            "14:32",
            "0123456789",
            "48.8584",
            "Films",
            "MVI_",
        ];
        let secret = "/Users/Sam Smith/Films/wedding 2026-05-12 14:32/MVI_0001 0123456789 +48.8584+002.2945/.MP4";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Sam Smith wedding MVI_0001.MP4");
        // `ftyp`, then a `udta` box with a place and a name, then data with no index.
        let mut bytes = Vec::new();
        let mut boxed = |kind: &[u8; 4], body: &[u8]| {
            bytes.extend((body.len() as u32 + 8).to_be_bytes());
            bytes.extend(kind);
            bytes.extend(body);
        };
        boxed(b"ftyp", b"mp42\0\0\0\0mp42isom");
        boxed(b"udta", format!("\u{a9}xyz{secret}").as_bytes());
        boxed(b"Sam ", secret.as_bytes());
        boxed(b"mdat", &[7; 4096]);
        std::fs::write(&path, bytes).unwrap();

        for status in [Status::Failed, Status::Partly, Status::Unsupported] {
            let row = FileRow {
                name: secret.into(),
                folder: secret.into(),
                camera: format!("Sam Smith {secret}"),
                status,
                note: Some(format!(
                    "Saved in {secret} because the original is on a memory card."
                )),
                line: secret.into(),
                id: 1,
                size: 5000,
                seconds: None,
                progress: 0.0,
                recording: None,
                spans: Vec::new(),
                moved: false,
            };
            let detail = FileDetail {
                path: secret.into(),
                headline: format!("Not read yet: {secret}"),
                explanation: secret.into(),
                technical: secret.into(),
                output: Some(secret.into()),
                clip: Some(secret.into()),
                log: vec![secret.into()],
                outcome: Some(job_protocol::Outcome {
                    label: secret.into(),
                    error: Some(format!("{secret}\nFile not found\n{secret} is a folder.")),
                    attempts: vec![job_protocol::Attempt {
                        label: secret.into(),
                        state: secret.into(),
                        score: Some(3),
                        note: format!("Using {secret} anyway, as asked"),
                    }],
                    timing: Some(secret.into()),
                    clip_used: Some(secret.into()),
                    settings: Some(secret.into()),
                    notes: vec![secret.into()],
                    ..job_protocol::Outcome::default()
                }),
                ..FileDetail::default()
            };
            let r = build(&path, &row, &detail, true);
            for s in SECRETS {
                assert!(!r.text.contains(s), "{s} is in the report:\n{}", r.text);
            }
            assert!(r.text.contains("File not found"), "{}", r.text);
            assert!(r.text.contains("box mdat"), "{}", r.text);
        }
    }
}
