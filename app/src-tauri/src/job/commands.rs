//! The job commands the page calls (`invoke("job_start")` and so on). Each is a thin wrapper
//! around [`JobHandle`]. Native dialogs and "Show in Finder" also run here, in Rust, so the
//! page needs no plugin JavaScript.

use std::path::PathBuf;

use job_protocol::{ExportFormat, FileDetail, FileId, JobEvent, Preview, Settings};
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use super::JobHandle;
use crate::engine::general;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Streams the job to the page: a snapshot now, then changes.
#[tauri::command]
pub fn job_subscribe(job: State<'_, JobHandle>, on_event: Channel<JobEvent>) {
    job.subscribe(on_event);
}

/// Adds dropped files and folders.
#[tauri::command]
pub fn job_add_paths(job: State<'_, JobHandle>, paths: Vec<PathBuf>) {
    job.add_paths(paths);
}

/// Opens the system's "Choose folder" (`folders`) or "Choose files" dialog and adds the choice.
#[tauri::command]
pub async fn job_choose(
    app: AppHandle,
    job: State<'_, JobHandle>,
    folders: bool,
) -> Result<usize, String> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let d = app.dialog().file();
        let got = if folders {
            d.set_title("Choose folders to repair")
                .blocking_pick_folders()
        } else {
            d.set_title("Choose videos to repair").blocking_pick_files()
        };
        got.unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.into_path().ok())
            .collect::<Vec<_>>()
    })
    .await
    .map_err(err)?;
    let n = picked.len();
    job.add_paths(picked);
    Ok(n)
}

#[tauri::command]
pub fn job_cancel_scan(job: State<'_, JobHandle>) {
    job.cancel_scan();
}

/// Queues every ready file. Returns how many.
#[tauri::command]
pub fn job_start(job: State<'_, JobHandle>) -> usize {
    job.start_repairs()
}

#[tauri::command]
pub fn job_pause(job: State<'_, JobHandle>) {
    job.pause();
}

#[tauri::command]
pub fn job_resume(job: State<'_, JobHandle>) {
    job.resume();
}

#[tauri::command]
pub fn job_stop(job: State<'_, JobHandle>) {
    job.stop();
}

#[tauri::command]
pub fn job_retry(job: State<'_, JobHandle>, ids: Vec<FileId>) -> usize {
    job.retry(&ids)
}

/// Sets a camera group's healthy clip. `clip` null clears it.
#[tauri::command]
pub fn job_set_clip(job: State<'_, JobHandle>, camera: String, clip: Option<PathBuf>) {
    job.set_clip(&camera, clip);
}

/// Opens "Choose a healthy clip" for a camera group and sets the choice.
#[tauri::command]
pub async fn job_choose_clip(
    app: AppHandle,
    job: State<'_, JobHandle>,
    camera: String,
) -> Result<bool, String> {
    let title = format!("Choose a healthy clip from {camera}");
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title(title)
            .blocking_pick_file()
            .and_then(|p| p.into_path().ok())
    })
    .await
    .map_err(err)?;
    match picked {
        Some(p) => {
            job.set_clip(&camera, Some(p));
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Starts a new, empty job. False while repairs run.
#[tauri::command]
pub fn job_clear(job: State<'_, JobHandle>) -> bool {
    job.clear()
}

/// Asks where to save the report, then writes it. Returns the path, or null when cancelled.
#[tauri::command]
pub async fn job_export(
    app: AppHandle,
    job: State<'_, JobHandle>,
    format: ExportFormat,
) -> Result<Option<String>, String> {
    let (ext, label) = match format {
        ExportFormat::Csv => ("csv", "CSV report"),
        ExportFormat::Json => ("json", "JSON report"),
    };
    let to = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("Save the report")
            .add_filter(label, &[ext])
            .set_file_name(format!("footagefix-report.{ext}"))
            .blocking_save_file()
            .and_then(|p| p.into_path().ok())
    })
    .await
    .map_err(err)?;
    let Some(to) = to else {
        return Ok(None);
    };
    export_to(&job, format, to)
}

/// Writes the report to a given path (the dev hook and tests use this).
#[tauri::command]
pub async fn job_export_to(
    job: State<'_, JobHandle>,
    format: ExportFormat,
    path: PathBuf,
) -> Result<Option<String>, String> {
    export_to(&job, format, path)
}

fn export_to(job: &JobHandle, format: ExportFormat, to: PathBuf) -> Result<Option<String>, String> {
    let job = job.clone();
    job.export(format, &to).map_err(err)?;
    Ok(Some(to.display().to_string()))
}

/// The inspector's detail for one file.
#[tauri::command]
pub fn file_detail(job: State<'_, JobHandle>, id: FileId) -> Option<FileDetail> {
    job.detail(id)
}

/// Two frames from a repaired file (middle and last GOP), made now with the bundled ffmpeg.
#[tauri::command]
pub async fn file_previews(job: State<'_, JobHandle>, id: FileId) -> Result<Vec<Preview>, String> {
    let Some((out, secs, frames)) = job.output_of(id) else {
        return Ok(Vec::new());
    };
    tauri::async_runtime::spawn_blocking(move || {
        general::previews(&out, secs, frames)
            .into_iter()
            .map(|p| Preview {
                label: if p.label == "End" {
                    "Last GOP"
                } else {
                    p.label
                }
                .to_string(),
                at_seconds: p.at_seconds,
                image: p.image,
            })
            .collect()
    })
    .await
    .map_err(err)
}

/// Shows a file (or folder) in Finder or Explorer. `id` picks a job file's output, or the
/// original when it has no output; `path` is used as given.
#[tauri::command]
pub fn reveal(
    app: AppHandle,
    job: State<'_, JobHandle>,
    id: Option<FileId>,
    path: Option<PathBuf>,
) -> Result<(), String> {
    let target = match (id, path) {
        (Some(id), _) => job
            .detail(id)
            .and_then(|d| d.output.map(PathBuf::from))
            .filter(|p| p.exists())
            .or_else(|| job.path_of(id)),
        (None, p) => p,
    };
    let Some(t) = target else {
        return Ok(());
    };
    app.opener().reveal_item_in_dir(t).map_err(err)
}

/// Opens a job file's output (or original) with the system's default app.
#[tauri::command]
pub fn open_file(app: AppHandle, job: State<'_, JobHandle>, id: FileId) -> Result<(), String> {
    let target = job
        .detail(id)
        .and_then(|d| d.output.map(PathBuf::from))
        .filter(|p| p.exists())
        .or_else(|| job.path_of(id));
    let Some(t) = target else {
        return Ok(());
    };
    app.opener()
        .open_path(t.display().to_string(), None::<&str>)
        .map_err(err)
}

#[tauri::command]
pub fn settings_get(job: State<'_, JobHandle>) -> Settings {
    job.settings()
}

#[tauri::command]
pub fn settings_set(job: State<'_, JobHandle>, settings: Settings) -> Result<(), String> {
    job.set_settings(settings).map_err(err)
}

/// Opens "Choose a folder for repaired files" and returns the choice.
#[tauri::command]
pub async fn settings_choose_folder(app: AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("Choose a folder for repaired files")
            .blocking_pick_folder()
            .and_then(|p| p.into_path().ok())
            .map(|p| p.display().to_string())
    })
    .await
    .map_err(err)
}

/// Test hook: a synthetic job of `n` files that change at `rate` files a second.
#[tauri::command]
pub fn dev_synthetic(job: State<'_, JobHandle>, n: u32, rate: u32) {
    if std::env::var_os("FOOTAGEFIX_DEV_AUTORUN").is_some() {
        job.synthetic(n, rate);
    }
}
