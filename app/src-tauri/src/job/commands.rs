//! The job commands the page calls (`invoke("job_start")` and so on). Each is a thin wrapper
//! around [`JobHandle`]. Native dialogs and "Show in Finder" also run here, in Rust, so the
//! page needs no plugin JavaScript.

use std::path::PathBuf;

use job_protocol::i18n::{self, message};
use job_protocol::{
    CacheInfo, ClipCheck, ExportFormat, FileDetail, FileId, JobEvent, MoveAsk, MovePlan,
    MoveReport, MovedFile, PlayResult, Preview, ProfileText, ReportText, Settings, ThumbEvent,
    Waveform,
};
use job_protocol::{t, tf};
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use super::JobHandle;
use super::media::Media;
use super::player::{Part, Player};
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
pub fn job_add_paths(app: AppHandle, job: State<'_, JobHandle>, paths: Vec<PathBuf>) {
    crate::menu::remember(&app, &paths);
    job.add_paths(paths);
}

/// Opens the system's "Choose folder" (`folders`) or "Choose files" dialog and adds the choice.
#[tauri::command]
pub async fn job_choose(
    app: AppHandle,
    job: State<'_, JobHandle>,
    folders: bool,
) -> Result<usize, String> {
    let a = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || crate::menu::choose(&a, folders))
        .await
        .map_err(err)?;
    let n = picked.len();
    crate::menu::remember(&app, &picked);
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

/// "Repair as files are found" for this job, and the default for new jobs.
#[tauri::command]
pub fn job_set_auto(job: State<'_, JobHandle>, on: bool) -> Result<(), String> {
    job.set_auto(on).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn job_stop(job: State<'_, JobHandle>) {
    job.stop();
}

#[tauri::command]
pub fn job_retry(job: State<'_, JobHandle>, ids: Vec<FileId>) -> usize {
    job.retry(&ids)
}

/// Runs an inspector action the back-end offered for a file ("Use this clip anyway").
#[tauri::command]
pub fn job_action(job: State<'_, JobHandle>, id: FileId, action: String) -> bool {
    job.action(id, &action)
}

/// Sets a camera group's healthy clip. `clip` null clears it.
#[tauri::command]
pub fn job_set_clip(job: State<'_, JobHandle>, camera: String, clip: Option<PathBuf>) {
    job.set_clip(&camera, clip);
}

fn pick_clip(app: &AppHandle, title: String) -> Option<PathBuf> {
    app.dialog()
        .file()
        .set_title(title)
        .add_filter(
            t!("Video"),
            &["mp4", "MP4", "mov", "MOV", "m4v", "insv", "lrv"],
        )
        .blocking_pick_file()
        .and_then(|p| p.into_path().ok())
}

/// Opens "Choose a healthy clip" for a camera group, checks the choice and uses it when it
/// fits. Null when the person cancelled.
#[tauri::command]
pub async fn job_choose_clip(
    app: AppHandle,
    job: State<'_, JobHandle>,
    camera: String,
) -> Result<Option<ClipCheck>, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let picked = pick_clip(
            &app,
            tf!(
                "Choose a healthy clip from {camera}",
                camera = message(&camera)
            ),
        )?;
        Some(job.use_clip(&camera, picked))
    })
    .await
    .map_err(err)
}

/// Checks a clip (dropped on a camera group's slot) and uses it when it fits.
#[tauri::command]
pub async fn job_use_clip(
    job: State<'_, JobHandle>,
    camera: String,
    path: PathBuf,
) -> Result<ClipCheck, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || job.use_clip(&camera, path))
        .await
        .map_err(err)
}

/// "Retry with a clip" for chosen files: asks for a clip, checks it against each of their
/// camera groups, and repairs the files again with it. Null when the person cancelled.
#[tauri::command]
pub async fn job_retry_with_clip(
    app: AppHandle,
    job: State<'_, JobHandle>,
    ids: Vec<FileId>,
) -> Result<Option<ClipCheck>, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let picked = pick_clip(
            &app,
            t!("Choose a healthy clip from the same camera").into(),
        )?;
        Some(job.retry_with_clip(&ids, picked))
    })
    .await
    .map_err(err)
}

/// What "Move damaged files" would do with these choices. Moves nothing.
#[tauri::command]
pub async fn job_move_plan(job: State<'_, JobHandle>, ask: MoveAsk) -> Result<MovePlan, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || job.move_plan(&ask))
        .await
        .map_err(err)
}

/// Moves the damaged files the person chose. Answers when it is done.
#[tauri::command]
pub async fn job_move(job: State<'_, JobHandle>, ask: MoveAsk) -> Result<MoveReport, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || job.move_files(&ask))
        .await
        .map_err(err)?
}

/// Puts moved files back: these, or all of them.
#[tauri::command]
pub async fn job_put_back(
    job: State<'_, JobHandle>,
    ids: Option<Vec<FileId>>,
) -> Result<MoveReport, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || job.put_back(ids.as_deref()))
        .await
        .map_err(err)?
}

#[tauri::command]
pub fn job_move_stop(job: State<'_, JobHandle>) {
    job.stop_moving();
}

/// The files that were moved, with both places.
#[tauri::command]
pub fn job_moved(job: State<'_, JobHandle>) -> Vec<MovedFile> {
    job.moved_files()
}

/// Opens "Choose a folder for the damaged files" and returns the choice.
#[tauri::command]
pub async fn job_move_folder(app: AppHandle) -> Result<Option<String>, String> {
    pick_folder(app, t!("Choose a folder for the damaged files")).await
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
    ids: Option<Vec<FileId>>,
) -> Result<Option<String>, String> {
    let (ext, label) = match format {
        ExportFormat::Csv => ("csv", t!("CSV report")),
        ExportFormat::Json => ("json", t!("JSON report")),
    };
    let to = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title(t!("Save the report"))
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
    export_to(&job, format, to, ids)
}

/// Writes the report to a given path (the dev hook and tests use this).
#[tauri::command]
pub async fn job_export_to(
    job: State<'_, JobHandle>,
    format: ExportFormat,
    path: PathBuf,
    ids: Option<Vec<FileId>>,
) -> Result<Option<String>, String> {
    export_to(&job, format, path, ids)
}

fn export_to(
    job: &JobHandle,
    format: ExportFormat,
    to: PathBuf,
    ids: Option<Vec<FileId>>,
) -> Result<Option<String>, String> {
    let job = job.clone();
    job.export(format, &to, ids.as_deref()).map_err(err)?;
    Ok(Some(to.display().to_string()))
}

/// The inspector's detail for one file.
#[tauri::command]
pub fn file_detail(job: State<'_, JobHandle>, id: FileId) -> Option<FileDetail> {
    job.detail(id)
}

/// Opens the player on a file: what it can show. The web view may read these files, and no
/// others, from now on.
#[tauri::command]
pub async fn player_open(
    app: AppHandle,
    job: State<'_, JobHandle>,
    id: FileId,
) -> Result<Vec<PlayResult>, String> {
    let job = job.inner().clone();
    let all = tauri::async_runtime::spawn_blocking(move || job.play_results(id))
        .await
        .map_err(err)?;
    for r in all.iter().filter(|r| r.native) {
        app.asset_protocol_scope()
            .allow_file(&r.path)
            .map_err(err)?;
    }
    Ok(all)
}

/// A few seconds of a result as small frames and plain sound ([`Player::segment`]).
#[tauri::command]
pub async fn player_segment(
    job: State<'_, JobHandle>,
    player: State<'_, Player>,
    id: FileId,
    which: u32,
    part: Part,
) -> Result<tauri::ipc::Response, String> {
    let path = job
        .result_path(id, which)
        .ok_or("This result is no longer there.")?;
    let player = player.inner().clone();
    tauri::async_runtime::spawn_blocking(move || player.segment(&path, &part))
        .await
        .map_err(err)?
        .map(tauri::ipc::Response::new)
}

/// The player closed: the segment in work is stopped.
#[tauri::command]
pub fn player_close(player: State<'_, Player>) {
    player.stop();
}

/// Keeps another method's result.
#[tauri::command]
pub async fn player_keep(
    job: State<'_, JobHandle>,
    player: State<'_, Player>,
    id: FileId,
    which: u32,
) -> Result<(), String> {
    player.stop();
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || job.keep_other(id, which))
        .await
        .map_err(err)?
}

/// The text of "Report this" for one file.
#[tauri::command]
pub async fn file_report(
    job: State<'_, JobHandle>,
    id: FileId,
    camera: bool,
) -> Result<ReportText, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || job.report(id, camera))
        .await
        .map_err(err)?
        .ok_or_else(|| "This file is no longer in the list.".to_string())
}

/// The text of "Share camera settings" for one healthy file.
#[tauri::command]
pub async fn file_profile(job: State<'_, JobHandle>, id: FileId) -> Result<ProfileText, String> {
    let job = job.inner().clone();
    tauri::async_runtime::spawn_blocking(move || job.camera_profile(id))
        .await
        .map_err(err)?
}

/// Opens an empty issue form in the browser.
#[tauri::command]
pub fn open_report_form(app: AppHandle, form: String) -> Result<(), String> {
    let url = super::report::form_url(&form).ok_or("unknown form")?;
    app.opener().open_url(url, None::<&str>).map_err(err)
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

/// Shows several files in one Finder or Explorer window: each output, or the original when it
/// has none.
#[tauri::command]
pub fn reveal_many(
    app: AppHandle,
    job: State<'_, JobHandle>,
    ids: Vec<FileId>,
) -> Result<(), String> {
    let targets: Vec<PathBuf> = ids
        .iter()
        .filter_map(|&id| {
            job.detail(id)
                .and_then(|d| d.output.map(PathBuf::from))
                .filter(|p| p.exists())
                .or_else(|| job.path_of(id))
        })
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    app.opener().reveal_items_in_dir(targets).map_err(err)
}

// ---- previews ------------------------------------------------------------------------------

/// Streams preview frames to the page as they are made.
#[tauri::command]
pub fn thumbs_subscribe(media: State<'_, Media>, on_event: Channel<ThumbEvent>) {
    media.subscribe(on_event);
}

/// Asks for the preview frames of rows on screen. Files with nothing to show yet (not
/// repaired) get a `none` event at once.
#[tauri::command]
pub fn thumbs_request(job: State<'_, JobHandle>, media: State<'_, Media>, ids: Vec<FileId>) {
    let mut sources = Vec::new();
    for id in ids {
        match job.preview_source(id) {
            Some(s) => sources.push(s),
            None => media.none(id),
        }
    }
    media.request(sources);
}

/// Drops the requests of rows that left the screen.
#[tauri::command]
pub fn thumbs_cancel(media: State<'_, Media>, ids: Vec<FileId>) {
    media.cancel(&ids);
}

/// The sound's waveform of a repaired or healthy file, for the detail band and the hero.
#[tauri::command]
pub async fn file_waveform(
    job: State<'_, JobHandle>,
    media: State<'_, Media>,
    id: FileId,
) -> Result<Option<Waveform>, String> {
    let Some(src) = job.preview_source(id) else {
        return Ok(None);
    };
    let media = media.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        media.waveform(&src.path, &cancel)
    })
    .await
    .map_err(err)
}

/// Test hook: preview frame sets made, their mean time, and the cache's size.
#[tauri::command]
pub fn dev_preview_stats(media: State<'_, Media>) -> serde_json::Value {
    let (made, mean_ms, bytes, files) = media.stats();
    serde_json::json!({ "made": made, "meanMs": mean_ms, "cacheBytes": bytes, "cacheFiles": files })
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
pub fn settings_set(
    app: AppHandle,
    job: State<'_, JobHandle>,
    media: State<'_, Media>,
    settings: Settings,
) -> Result<(), String> {
    if std::env::var_os("FOOTAGEFIX_PREVIEW_CAP_MB").is_none() {
        media
            .cache()
            .set_cap((settings.preview_cache_mb as u64).clamp(50, 20_000) << 20);
    }
    if settings.check_updates != job.settings().check_updates {
        crate::updater::set_auto(&app, settings.check_updates);
    }
    let old = i18n::current();
    job.set_settings(settings).map_err(err)?;
    if i18n::current() != old {
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            let _ = crate::menu::install(&a);
        });
    }
    Ok(())
}

/// What the preview cache holds.
#[tauri::command]
pub fn previews_cache_info(media: State<'_, Media>) -> CacheInfo {
    CacheInfo {
        bytes: media.cache().total(),
        files: media.cache().count() as u32,
    }
}

/// Deletes every cached preview frame and waveform. The page asks again for the rows on screen.
#[tauri::command]
pub fn previews_clear(media: State<'_, Media>) -> CacheInfo {
    media.cache().clear();
    CacheInfo {
        bytes: media.cache().total(),
        files: media.cache().count() as u32,
    }
}

/// Opens "Choose a folder for repaired files" and returns the choice.
#[tauri::command]
pub async fn settings_choose_folder(app: AppHandle) -> Result<Option<String>, String> {
    pick_folder(app, t!("Choose a folder for repaired files")).await
}

async fn pick_folder(app: AppHandle, title: &'static str) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title(title)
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
