//! Report export: one line per file, as CSV or JSON.
//!
//! The back-end writes the report, so 10,000 rows never cross to the page and back. CSV
//! follows RFC 4180: fields with a comma, a quote or a line break are quoted, and quotes are
//! doubled. JSON adds each file's result from its saved detail (score, recovered and expected
//! seconds, lost spans).

use job_protocol::{FileDetail, FileId};
use serde::Serialize;

use super::FileRec;

const CSV_HEADER: [&str; 12] = [
    "name",
    "folder",
    "path",
    "camera",
    "size_bytes",
    "length_s",
    "status",
    "note",
    "detail",
    "output",
    "output_notice",
    "moved_from",
];

fn field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Where a file was before it was moved out of the way.
fn moved_from(f: &FileRec) -> Option<String> {
    f.moved_from.as_ref().map(|p| p.from.display().to_string())
}

/// The CSV report.
pub fn csv(files: &[FileRec]) -> Vec<u8> {
    let mut out = CSV_HEADER.join(",");
    out.push_str("\r\n");
    for f in files {
        let r = &f.row;
        let cells = [
            r.name.clone(),
            r.folder.clone(),
            f.path.display().to_string(),
            r.camera.clone(),
            r.size.to_string(),
            r.seconds.map(|s| format!("{s:.3}")).unwrap_or_default(),
            r.status.label().to_string(),
            r.note.clone().unwrap_or_default(),
            r.line.clone(),
            f.output
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            f.output_notice.clone().unwrap_or_default(),
            moved_from(f).unwrap_or_default(),
        ];
        let line: Vec<String> = cells.iter().map(|c| field(c)).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out.into_bytes()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonFile<'a> {
    name: &'a str,
    folder: &'a str,
    path: String,
    camera: &'a str,
    size_bytes: u64,
    length_seconds: Option<f64>,
    status: &'static str,
    note: Option<&'a str>,
    detail: &'a str,
    output: Option<String>,
    output_notice: Option<&'a str>,
    moved_from: Option<String>,
    score: Option<u32>,
    recovered_seconds: Option<f64>,
    expected_seconds: Option<f64>,
    lost: Vec<job_protocol::Lost>,
    /// The engine's attempts: skipped, failed, scored or won.
    attempts: Vec<job_protocol::Attempt>,
    /// Tracks not in the output.
    left_out: Vec<String>,
    /// The winner passed every gate and recovered everything the file holds.
    complete: Option<bool>,
    /// Where the codec settings came from.
    settings: Option<String>,
    /// Input bytes the winner did not place in any track.
    unassigned_bytes: Option<u64>,
    /// The engine's notes (resyncs, unassigned ranges, left-out boxes).
    notes: Vec<String>,
    diagnosis: Vec<String>,
}

/// The JSON report. `detail` reads a file's saved detail.
pub fn json(files: &[FileRec], detail: &dyn Fn(FileId) -> Option<FileDetail>) -> Vec<u8> {
    let rows: Vec<JsonFile> = files
        .iter()
        .map(|f| {
            let d = detail(f.row.id);
            let o = d.as_ref().and_then(|d| d.outcome.clone());
            JsonFile {
                name: &f.row.name,
                folder: &f.row.folder,
                path: f.path.display().to_string(),
                camera: &f.row.camera,
                size_bytes: f.row.size,
                length_seconds: f.row.seconds,
                status: f.row.status.label(),
                note: f.row.note.as_deref(),
                detail: &f.row.line,
                output: f.output.as_ref().map(|p| p.display().to_string()),
                output_notice: f.output_notice.as_deref(),
                moved_from: moved_from(f),
                score: o.as_ref().and_then(|o| o.score),
                recovered_seconds: o.as_ref().and_then(|o| o.picture_seconds()),
                expected_seconds: o.as_ref().and_then(|o| o.expected_seconds),
                lost: o.as_ref().map(|o| o.lost.clone()).unwrap_or_default(),
                attempts: o.as_ref().map(|o| o.attempts.clone()).unwrap_or_default(),
                left_out: o.as_ref().map(|o| o.left_out.clone()).unwrap_or_default(),
                complete: o.as_ref().and_then(|o| o.complete),
                settings: o.as_ref().and_then(|o| o.settings.clone()),
                unassigned_bytes: o.as_ref().and_then(|o| o.unassigned_bytes),
                notes: o.as_ref().map(|o| o.notes.clone()).unwrap_or_default(),
                diagnosis: d.map(|d| d.tags).unwrap_or_default(),
            }
        })
        .collect();
    serde_json::to_vec_pretty(&serde_json::json!({ "files": rows })).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use job_protocol::{FileRow, Status};
    use std::path::PathBuf;

    fn rec(name: &str, note: Option<&str>) -> FileRec {
        FileRec {
            row: FileRow {
                id: 0,
                name: name.into(),
                folder: "Shoot/DCIM".into(),
                camera: "GoPro camera".into(),
                size: 1234,
                seconds: Some(12.5),
                status: Status::Recovered,
                progress: 0.0,
                note: note.map(String::from),
                line: "Mostly recovered".into(),
                recording: None,
                spans: Vec::new(),
                moved: false,
            },
            path: PathBuf::from("/x").join(name),
            dropped: false,
            needs_clip: false,
            clip_helps: false,
            planned: 1,
            output: Some(PathBuf::from("/x/out.mp4")),
            output_notice: None,
            clip: None,
            clip_found: false,
            own_camera: None,
            mode: None,
            sound: None,
            sibling_camera: None,
            signature: None,
            job_camera: None,
            use_anyway: Vec::new(),
            forced_clip: None,
            frame_rate: None,
            others: Vec::new(),
            read_tries: 0,
            moved_from: None,
        }
    }

    #[test]
    fn csv_quotes_what_needs_quoting() {
        let out = String::from_utf8(csv(&[rec("a,b.MP4", Some("the \"last\" 2 s"))])).unwrap();
        let mut lines = out.split("\r\n");
        assert_eq!(lines.next().unwrap(), CSV_HEADER.join(","));
        let row = lines.next().unwrap();
        assert!(row.starts_with("\"a,b.MP4\",Shoot/DCIM,"), "{row}");
        assert!(
            row.contains(",1234,12.500,Recovered,\"the \"\"last\"\" 2 s\","),
            "{row}"
        );
    }

    #[test]
    fn json_has_one_entry_per_file() {
        let out = json(&[rec("A.MP4", None), rec("B.MP4", None)], &|_| None);
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["files"].as_array().unwrap().len(), 2);
        assert_eq!(v["files"][0]["status"], "Recovered");
        assert_eq!(v["files"][1]["sizeBytes"], 1234);
    }
}
