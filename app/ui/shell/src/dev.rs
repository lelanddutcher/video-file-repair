//! Test hook: drives the real UI from a script.
//!
//! macOS web views cannot be clicked by test tools, so when `FOOTAGEFIX_DEV_AUTORUN` holds
//! `{"job": {…}}` the page runs the job by itself and prints each screen it reaches as
//! `FOOTAGEFIX_DEV_REPORT {"screen": …, "theme": …}` on the app's stdout. A script takes a
//! window screenshot when it reads that line. Keys of `job` (all optional):
//!
//! - `roots`: files and folders to add; `start`: press Repair once everything is read;
//! - `resume`: press Resume when a reopened job waits paused;
//! - `pauseMs`: how long each announced screen stays (default 2500);
//! - `themes`: `["light", "dark"]`: each screen is shown in each theme;
//! - `group`: `"camera"`, `"folder"` or `"flat"`;
//! - `exportCsv`, `exportJson`: paths for the reports at the end;
//! - `synthetic`: `{"n": 2000, "rate": 200}`: a made-up job of `n` files that finish at `rate`
//!   a second, then a scroll test that reports frame times, in the Strips view (full rows and
//!   barcode) and in the List;
//! - `m2`: after the job, show the M2 screens: Strips at full and barcode zoom, the detail band
//!   (a damaged file, then a cut-off one), and the List with the inspector. A job of one file
//!   shows the one-file hero instead.
//! - `m3`: the M3 screens too: the clip slots before the repair, then after it the Strips with
//!   preview frames, the barcode wall, the band with frames and the waveform, several files
//!   picked with the bulk bar, a scroll test with previews on, and the preview cost
//!   (`dev_preview_stats`);
//! - `m5`: the M5 screens (`m5_screens`); every run also reports the camera groups and their
//!   file counts at the end (`{"cameras": {…}}`);
//! - `useFound`: press "Use" on every clip the search found, before the repair.
//! - `scrollThumb`: the scrollbar thumb at rest, hovered and dragged.
//! - `previewProgress`: the progress bar while preview frames are made.
//! - `tour`: the walkthrough's marks, then the empty state of a filter that hides every file.
//! - `useAnyway`: after the repair, select the first file that offers "Use this clip anyway",
//!   show it (`use-anyway`), press the button, and show the file again when its repair ends
//!   (`use-anyway-done`).
//! - `moveDamaged`: "Move damaged files" after the job: the window before and after the move, the
//!   list with a moved file selected, then the files put back (`move-ask`, `move-done`,
//!   `move-strips`, `move-inspector`, `move-back`). It moves real files: use a copy.
//! - `previewSoak`: a long preview session over a large folder (see `preview_soak`).
//! - `players`: file names; each is selected in the List and shown with its inspector at the
//!   Players section (`players-1`, …).

use job_protocol::{ExportFormat, Phase, Status};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsCast;

use crate::model::{GroupBy, Layout, Zoom};
use crate::store::{Store, Theme, View};
use crate::tauri;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct JobRun {
    roots: Vec<String>,
    start: bool,
    resume: bool,
    pause_ms: Option<u32>,
    themes: Vec<String>,
    group: Option<String>,
    export_csv: Option<String>,
    export_json: Option<String>,
    synthetic: Option<Synthetic>,
    m2: bool,
    m3: bool,
    /// The M5 screens: strips at their own scale and to scale, the band, the wall (flat and by
    /// camera), the List with the inspector, the Settings sheet, keyboard focus.
    m5: bool,
    /// The scrollbar thumb half-way down the list, at rest, hovered and dragged
    /// (`thumb-rest`, `thumb-hover`, `thumb-drag`).
    scroll_thumb: bool,
    /// The progress bar while preview frames are made: scrolls to the middle of the list and
    /// shows `previews-building` as soon as frames are being made.
    preview_progress: bool,
    /// The walkthrough's four marks (`tour-1` … `tour-4`), then the list's empty state when a
    /// filter hides every file (`no-match`).
    tour: bool,
    use_found: bool,
    use_anyway: bool,
    move_damaged: bool,
    /// "Repair as files are found": screens while the scan and the repairs run together
    /// (`during-scan-1` …, each with its counts), then `during-scan-done`.
    during_scan: bool,
    /// File names to select one by one in the List, each shown with its inspector scrolled
    /// to Players (`players-1`, `players-2`, …).
    players: Vec<String>,
    /// A long preview session: scroll the Strips through every file, page by page, letting
    /// frames be made, then back to the top (`soak-top`). Reports image load errors.
    preview_soak: bool,
    /// Passes up and down the list in `previewSoak` (default 20).
    soak_passes: Option<u32>,
    /// Clips to give camera groups, in order, as a drop on the slot does (`job_use_clip`);
    /// each answer is reported and shown.
    use_clips: Vec<UseClip>,
}

#[derive(Deserialize, Serialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct UseClip {
    camera: String,
    path: String,
}

#[derive(Deserialize, Serialize, Default, Clone, Copy)]
struct Synthetic {
    n: u32,
    rate: u32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Autorun {
    job: Option<JobRun>,
}

#[derive(Serialize)]
struct Line {
    line: String,
}

pub async fn sleep(ms: u32) {
    let p = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms as i32);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(p).await;
}

async fn until(f: impl Fn() -> bool) {
    while !f() {
        sleep(150).await;
    }
}

fn report(v: serde_json::Value) {
    tauri::fire(
        "dev_report",
        Line {
            line: v.to_string(),
        },
    );
}

fn now() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map_or(0.0, |p| p.now())
}

thread_local! {
    static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True while a scripted run drives the page (the walkthrough does not start by itself then).
pub fn active() -> bool {
    ACTIVE.with(|x| x.get())
}

/// Starts the autorun when the environment asks for one.
pub fn autorun(store: Store, layout: Memo<Layout>) {
    leptos::task::spawn_local(async move {
        let a: Option<Autorun> = tauri::invoke("dev_autorun", &tauri::NoArgs {})
            .await
            .ok()
            .flatten();
        let Some(run) = a.and_then(|a| a.job) else {
            return;
        };
        ACTIVE.with(|x| x.set(true));
        run_job(store, layout, run).await;
    });
}

async fn show(store: Store, run: &JobRun, screen: &str) {
    let pause = run.pause_ms.unwrap_or(2500);
    let themes: Vec<String> = if run.themes.is_empty() {
        vec![String::new()]
    } else {
        run.themes.clone()
    };
    for t in themes {
        match t.as_str() {
            "dark" => store.theme.set(Theme::Dark),
            "light" => store.theme.set(Theme::Light),
            _ => {}
        }
        sleep(1200).await;
        report(
            serde_json::json!({ "screen": screen, "theme": store.theme.get_untracked().name() }),
        );
        sleep(pause).await;
    }
}

fn select_first(store: Store, layout: Memo<Layout>, wanted: &[Status]) -> bool {
    for &s in wanted {
        let id = layout.with_untracked(|l| {
            l.rows.iter().copied().find(|&id| {
                store
                    .row(id)
                    .is_some_and(|r| r.with_untracked(|r| r.status == s))
            })
        });
        if let Some(id) = id {
            crate::select_and_show(store, layout, id);
            return true;
        }
    }
    false
}

async fn run_job(store: Store, layout: Memo<Layout>, run: JobRun) {
    until(|| store.loaded.get_untracked()).await;
    match run.group.as_deref() {
        Some("folder") => store.group.set(GroupBy::Folder),
        Some("flat") => store.group.set(GroupBy::Flat),
        _ => {}
    }
    if let Some(s) = run.synthetic {
        synthetic(store, s).await;
        return;
    }
    let phase = || store.job.with_untracked(|j| j.phase);

    if run.resume {
        until(|| phase() != Phase::Empty).await;
        report(
            serde_json::json!({ "reopened": store.job.with_untracked(|j| serde_json::json!({
            "phase": format!("{:?}", j.phase), "paused": j.repair.paused,
            "waiting": j.repair.total - j.repair.done, "notice": j.notice })) }),
        );
        if store.job.with_untracked(|j| j.repair.paused) {
            show(store, &run, "resumed-paused").await;
            tauri::fire("job_resume", tauri::NoArgs {});
        }
    } else if !run.roots.is_empty() {
        if phase() == Phase::Empty {
            show(store, &run, "empty").await;
        }
        #[derive(Serialize)]
        struct Paths {
            paths: Vec<String>,
        }
        let t0 = now();
        tauri::fire(
            "job_add_paths",
            Paths {
                paths: run.roots.clone(),
            },
        );
        // A small drop can be walked and read between two polls: wait for any phase but Empty.
        until(|| phase() != Phase::Empty).await;
        if run.during_scan {
            during_scan_screens(store, &run).await;
            return;
        }
        until(|| {
            store
                .job
                .with_untracked(|j| j.scan.walked && j.scan.found > 0)
                || phase() != Phase::Scanning
        })
        .await;
        report(
            serde_json::json!({ "walked": store.job.with_untracked(|j| j.scan.found), "ms": now() - t0 }),
        );
        if phase() == Phase::Scanning
            && store.job.with_untracked(|j| j.scan.found > j.scan.read + 5)
        {
            show(store, &run, "scanning").await;
        }
        until(|| phase() != Phase::Scanning).await;
        report(
            serde_json::json!({ "read": store.job.with_untracked(|j| j.scan.read), "ms": now() - t0 }),
        );
        show(store, &run, "ready").await;
        if select_first(
            store,
            layout,
            &[Status::Unread, Status::NeedsClip, Status::Ready],
        ) {
            show(store, &run, "ready-inspector").await;
            store.selected.set(None);
        }
        if run.m3 {
            clip_screens(store, &run).await;
        }
        if run.start {
            tauri::fire("job_start", tauri::NoArgs {});
        }
    }
    if run.roots.is_empty() && !run.start && !run.resume {
        // Only show the job as it is (for screenshots at another window size).
        until(|| phase() != Phase::Empty && phase() != Phase::Scanning).await;
        store.group.set(GroupBy::Flat);
        if !select_first(
            store,
            layout,
            &[Status::Partly, Status::Recovered, Status::Ready],
        ) {
            store.selected.set(None);
        }
        sleep(2000).await;
        for (i, u) in run.use_clips.iter().enumerate() {
            store.group.set(GroupBy::Camera);
            store.camera_filter.set(Some(u.camera.clone()));
            let r: Result<job_protocol::ClipCheck, String> = tauri::invoke("job_use_clip", u).await;
            report(
                serde_json::json!({ "useClip": u.path.rsplit('/').next(), "camera": u.camera,
                "answer": r.as_ref().ok(), "error": r.as_ref().err() }),
            );
            if let Ok(c) = &r {
                store.say(
                    if c.ok {
                        format!("Using it: {}", c.why)
                    } else {
                        format!("Does not fit: {}", c.why)
                    },
                    c.ok,
                );
            }
            sleep(1200).await;
            show(store, &run, &format!("use-clip-{i}")).await;
            if r.is_ok_and(|c| c.ok) {
                // "Retry with a clip": the group's files read again and repair.
                sleep(1500).await;
                until(|| phase() != Phase::Scanning && phase() != Phase::Repairing).await;
                show(store, &run, &format!("use-clip-{i}-done")).await;
            }
            store.camera_filter.set(None);
        }
        if run.m5 {
            m5_screens(store, layout, &run).await;
        } else if run.m3 {
            m3_screens(store, layout, &run).await;
        } else if run.m2 {
            m2_screens(store, layout, &run).await;
        } else {
            show(store, &run, "current").await;
        }
    }
    if run.start || run.resume {
        until(|| phase() == Phase::Repairing).await;
        until(|| {
            store
                .job
                .with_untracked(|j| j.repair.done >= 3 || j.phase != Phase::Repairing)
        })
        .await;
        if phase() == Phase::Repairing {
            report(
                serde_json::json!({ "repairing": store.job.with_untracked(|j| j.repair.clone().total) }),
            );
            show(store, &run, "repairing").await;
        }
        until(|| phase() == Phase::Done || phase() == Phase::Ready).await;
        report(
            serde_json::json!({ "done": store.job.with_untracked(|j| serde_json::json!({
            "seconds": j.repair.elapsed_seconds, "total": j.repair.total })) }),
        );
        store.group.set(GroupBy::Flat);
        if run.m5 {
            m5_screens(store, layout, &run).await;
        } else if run.m3 {
            m3_screens(store, layout, &run).await;
        } else if run.m2 {
            m2_screens(store, layout, &run).await;
        } else {
            show(store, &run, "done").await;
            if select_first(store, layout, &[Status::Partly, Status::Recovered]) {
                sleep(2500).await; // preview frames
                show(store, &run, "done-inspector").await;
            }
        }
    }
    if run.use_anyway {
        use_anyway_screens(store, layout, &run).await;
    }
    if run.move_damaged {
        move_screens(store, layout, &run).await;
    }
    if run.preview_progress {
        store.previews.set(true);
        // Each theme at a new place in the list, so frames are being made when it is shown.
        let themes = if run.themes.is_empty() {
            vec![String::new()]
        } else {
            run.themes.clone()
        };
        for (k, t) in themes.iter().enumerate() {
            match t.as_str() {
                "dark" => store.theme.set(Theme::Dark),
                "light" => store.theme.set(Theme::Light),
                _ => {}
            }
            if let Some(w) = store.wall.get_untracked() {
                let f = (k as f64 + 1.0) / (themes.len() as f64 + 1.0);
                w.set_scroll_top(((w.scroll_height() - w.client_height()) as f64 * f) as i32);
                store.scroll_top.set(w.scroll_top() as f64);
            }
            until(|| {
                store
                    .preview_work
                    .with_untracked(|w| w.is_some_and(|w| w.current.is_some() && w.done > 2))
            })
            .await;
            report(serde_json::json!({ "screen": "previews-building",
                "theme": store.theme.get_untracked().name() }));
            sleep(run.pause_ms.unwrap_or(2500)).await;
        }
    }
    if !run.players.is_empty() {
        store.view.set(View::List);
        store.group.set(GroupBy::Flat);
        sleep(800).await;
        for (i, name) in run.players.iter().enumerate() {
            let id = store.with_rows(|rows| {
                let mut found = None;
                for r in rows {
                    if &r.name == name {
                        found = Some(r.id);
                        break;
                    }
                }
                found
            });
            let Some(id) = id else {
                report(serde_json::json!({ "players": format!("no file {name}") }));
                continue;
            };
            crate::select_and_show(store, layout, id);
            sleep(1200).await;
            if let Some(el) = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.query_selector(".ply").ok().flatten())
            {
                el.scroll_into_view_with_bool(false);
            }
            show(store, &run, &format!("players-{}", i + 1)).await;
        }
    }
    if run.tour {
        crate::tour::start(store);
        for i in 0..crate::tour::MARKS.len() {
            store.tour.set(Some(i));
            show(store, &run, &format!("tour-{}", i + 1)).await;
        }
        crate::tour::end(store);
        store.selected.set(None);
        store.query.set("no file is called this".into());
        show(store, &run, "no-match").await;
        store.query.set(String::new());
    }
    if run.preview_soak {
        preview_soak(store, &run).await;
    }
    if run.scroll_thumb {
        if let Some(w) = store.wall.get_untracked() {
            w.set_scroll_top((w.scroll_height() - w.client_height()) / 2);
            store.scroll_top.set(w.scroll_top() as f64);
        }
        for (state, screen) in [
            (None, "thumb-rest"),
            (Some("hover"), "thumb-hover"),
            (Some("drag"), "thumb-drag"),
        ] {
            store.thumb_demo.set(state);
            show(store, &run, screen).await;
        }
        store.thumb_demo.set(None);
    }
    for (path, format) in [
        (&run.export_csv, ExportFormat::Csv),
        (&run.export_json, ExportFormat::Json),
    ] {
        if let Some(p) = path {
            #[derive(Serialize)]
            struct Exp {
                format: ExportFormat,
                path: String,
            }
            let r: Result<Option<String>, String> = tauri::invoke(
                "job_export_to",
                &Exp {
                    format,
                    path: p.clone(),
                },
            )
            .await;
            report(serde_json::json!({ "export": p, "ok": r.is_ok() }));
        }
    }
    let counts = store.with_rows(|rows| {
        let mut m = std::collections::BTreeMap::<String, usize>::new();
        for r in rows {
            *m.entry(r.status.label().to_string()).or_default() += 1;
        }
        m
    });
    let cameras = store.with_rows(|rows| {
        let mut m = std::collections::BTreeMap::<String, usize>::new();
        for r in rows {
            *m.entry(r.camera).or_default() += 1;
        }
        m
    });
    report(serde_json::json!({ "cameras": cameras }));
    report(serde_json::json!({ "final": counts }));
}

/// "Use this clip anyway": find a file that offers it, press it, and show the result.
/// Screens while files repair during the scan: every few seconds while files are still being
/// read and at least one has come back, then the finished job.
async fn during_scan_screens(store: Store, run: &JobRun) {
    let counts = move || {
        let recovered =
            store.with_rows(|rows| rows.filter(|r| r.status == Status::Recovered).count());
        let finished = store.with_rows(|rows| {
            rows.filter(|r| {
                matches!(
                    r.status,
                    Status::Recovered | Status::Partly | Status::Failed
                )
            })
            .count()
        });
        store.job.with_untracked(|j| {
            serde_json::json!({ "phase": format!("{:?}", j.phase), "found": j.scan.found,
                "read": j.scan.read, "walked": j.scan.walked, "recovered": recovered,
                "finished": finished, "queued": j.repair.total, "auto": j.auto_repair })
        })
    };
    let scanning = move || {
        store
            .job
            .with_untracked(|j| !j.scan.walked || j.scan.read < j.scan.found)
    };
    let mut n = 0;
    while scanning() && n < 4 {
        let any =
            store.with_rows(|rows| rows.filter(|r| r.status == Status::Recovered).count() > 0);
        if any {
            n += 1;
            report(serde_json::json!({ "duringScan": n, "counts": counts() }));
            show(store, run, &format!("during-scan-{n}")).await;
        } else {
            sleep(300).await;
        }
    }
    until(|| {
        store.job.with_untracked(|j| {
            j.scan.read == j.scan.found && matches!(j.phase, Phase::Done | Phase::Ready)
        })
    })
    .await;
    report(serde_json::json!({ "duringScanDone": counts() }));
    show(store, run, "during-scan-done").await;
}

/// Presses a button of the page as a person does.
fn press(selector: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(selector).ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        .map(|e| e.click())
        .is_some()
}

async fn move_screens(store: Store, layout: Memo<Layout>, run: &JobRun) {
    let moved = || store.job.with_untracked(|j| j.moved_to.clone());
    store.selected.set(None);
    store.group.set(GroupBy::Flat);
    press(".foot .away");
    until(|| {
        web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| {
                d.query_selector(".move .btn.pri:not([disabled])")
                    .ok()
                    .flatten()
            })
            .is_some()
    })
    .await;
    show(store, run, "move-ask").await;
    press(".move .btn.pri");
    until(|| !moved().is_empty() && store.job.with_untracked(|j| j.moving.is_none())).await;
    report(serde_json::json!({ "movedTo": moved() }));
    show(store, run, "move-done").await;
    store.move_open.set(None);
    show(store, run, "move-strips").await;
    let id = layout.with_untracked(|l| {
        l.rows
            .iter()
            .copied()
            .find(|&id| store.row(id).is_some_and(|r| r.with_untracked(|r| r.moved)))
    });
    if let Some(id) = id {
        store.view.set(View::List);
        crate::select_and_show(store, layout, id);
        sleep(1500).await;
        if let Some(e) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.query_selector(".insp .acts").ok().flatten())
        {
            e.scroll_into_view_with_bool(false);
        }
        show(store, run, "move-inspector").await;
        store.selected.set(None);
        store.view.set(View::Strips);
    }
    store.move_open.set(Some(crate::moving::Open::List));
    sleep(800).await;
    press(".move .btn.back");
    until(|| moved().is_empty() && store.job.with_untracked(|j| j.moving.is_none())).await;
    show(store, run, "move-back").await;
    store.move_open.set(None);
}

async fn use_anyway_screens(store: Store, layout: Memo<Layout>, run: &JobRun) {
    #[derive(Serialize)]
    struct Id {
        id: job_protocol::FileId,
    }
    #[derive(Serialize)]
    struct Action {
        id: job_protocol::FileId,
        action: String,
    }
    let phase = || store.job.with_untracked(|j| j.phase);
    store.group.set(GroupBy::Flat);
    let ids: Vec<job_protocol::FileId> = layout.with_untracked(|l| l.rows.clone());
    let mut found = None;
    for id in ids {
        let d: Option<job_protocol::FileDetail> = tauri::invoke("file_detail", &Id { id })
            .await
            .unwrap_or(None);
        if let Some(a) = d.and_then(|d| d.actions.into_iter().next()) {
            found = Some((id, a));
            break;
        }
    }
    let Some((id, a)) = found else {
        report(serde_json::json!({ "useAnyway": "no file offers it" }));
        return;
    };
    crate::select_and_show(store, layout, id);
    sleep(1500).await;
    // The button sits under the diagnosis: bring it into the inspector's view.
    if let Some(b) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".acts .btn[title]").ok().flatten())
    {
        b.scroll_into_view_with_bool(false);
    }
    report(serde_json::json!({ "useAnyway": { "label": a.label, "action": a.action } }));
    show(store, run, "use-anyway").await;
    let ok: Result<bool, String> = tauri::invoke(
        "job_action",
        &Action {
            id,
            action: a.action.clone(),
        },
    )
    .await;
    report(serde_json::json!({ "pressed": ok.as_ref().ok(), "error": ok.as_ref().err() }));
    until(|| phase() == Phase::Repairing).await;
    until(|| phase() != Phase::Repairing).await;
    crate::select_and_show(store, layout, id);
    sleep(2500).await;
    if let Some(b) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".acts").ok().flatten())
    {
        b.scroll_into_view_with_bool(false);
    }
    let d: Option<job_protocol::FileDetail> = tauri::invoke("file_detail", &Id { id })
        .await
        .unwrap_or(None);
    report(
        serde_json::json!({ "afterUseAnyway": d.map(|d| serde_json::json!({
        "clip": d.clip.map(|c| c.rsplit('/').next().unwrap_or_default().to_string()),
        "outcome": d.outcome.map(|o| o.label), "actions": d.actions.len(),
        "log": d.log.iter().rev().take(8).cloned().collect::<Vec<_>>() })) }),
    );
    show(store, run, "use-anyway-done").await;
}

/// The M5 screens (see the module notes).
async fn m5_screens(store: Store, layout: Memo<Layout>, run: &JobRun) {
    use job_protocol::LossKind;
    let one = store.ids.with_untracked(|i| i.len() == 1);
    if one {
        sleep(3000).await;
        show(store, run, "hero").await;
        store.settings_open.set(true);
        sleep(600).await;
        show(store, run, "settings").await;
        store.settings_open.set(false);
        return;
    }
    store.group.set(GroupBy::Flat);
    store.selected.set(None);
    store.view.set(View::Strips);
    store.zoom.set(Zoom::MAX);
    store.to_scale.set(false);
    sleep(2500).await; // preview frames
    show(store, run, "strips-own").await;
    store.to_scale.set(true);
    sleep(800).await;
    show(store, run, "strips-to-scale").await;
    store.to_scale.set(false);
    if select_spans(store, layout, |r| {
        r.spans
            .iter()
            .any(|s| s.kind == LossKind::Damaged && !s.audio_only)
    }) {
        sleep(2000).await;
        show(store, run, "band").await;
    }
    if select_spans(store, layout, |r| {
        r.spans.iter().any(|s| s.kind == LossKind::Cutoff)
    }) {
        sleep(2000).await;
        show(store, run, "band-cutoff").await;
    }
    store.selected.set(None);
    store.zoom.set(0);
    sleep(900).await;
    show(store, run, "wall").await;
    select_first(store, layout, &[Status::Partly, Status::Failed]);
    if let Some(w) = store.wall.get_untracked() {
        let _ = w.focus();
    }
    sleep(900).await;
    show(store, run, "wall-picked").await;
    store.group.set(GroupBy::Camera);
    sleep(900).await;
    show(store, run, "wall-camera").await;
    store.group.set(GroupBy::Flat);
    store.zoom.set(2);
    store.selected.set(None);
    sleep(900).await;
    show(store, run, "strips-compact").await;
    store.zoom.set(Zoom::MAX);
    store.view.set(View::List);
    sleep(600).await;
    select_first(store, layout, &[Status::Partly, Status::Recovered]);
    if let Some(w) = store.wall.get_untracked() {
        let _ = w.focus();
    }
    sleep(2500).await;
    show(store, run, "list-inspector").await;
    store.view.set(View::Strips);
    store.settings_open.set(true);
    sleep(900).await;
    show(store, run, "settings").await;
    store.settings_open.set(false);
}

/// The first row (in display order) whose spans match `want`.
fn select_spans(
    store: Store,
    layout: Memo<Layout>,
    want: impl Fn(&job_protocol::FileRow) -> bool,
) -> bool {
    let id = layout.with_untracked(|l| {
        l.rows
            .iter()
            .copied()
            .find(|&id| store.row(id).is_some_and(|r| r.with_untracked(&want)))
    });
    if let Some(id) = id {
        crate::select_and_show(store, layout, id);
        true
    } else {
        false
    }
}

/// The M2 screens: Strips (full rows, barcode), the detail band, the List; or the hero.
async fn m2_screens(store: Store, layout: Memo<Layout>, run: &JobRun) {
    let one = store.ids.with_untracked(|i| i.len() == 1);
    if one {
        sleep(3000).await; // preview frames
        show(store, run, "hero").await;
        return;
    }
    store.selected.set(None);
    store.view.set(View::Strips);
    store.zoom.set(Zoom::MAX);
    sleep(800).await;
    show(store, run, "strips-full").await;
    store.zoom.set(2);
    sleep(500).await;
    show(store, run, "strips-compact").await;
    store.zoom.set(0);
    sleep(500).await;
    show(store, run, "strips-barcode").await;
    store.zoom.set(Zoom::MAX);
    sleep(500).await;
    use job_protocol::LossKind;
    if select_spans(store, layout, |r| {
        r.spans
            .iter()
            .any(|s| s.kind == LossKind::Damaged && !s.audio_only)
    }) {
        sleep(1500).await;
        show(store, run, "strips-band").await;
    }
    if select_spans(store, layout, |r| {
        r.status == Status::Recovered && r.spans.iter().any(|s| s.kind == LossKind::Cutoff)
    }) {
        sleep(1500).await;
        show(store, run, "strips-band-cutoff").await;
    }
    store.view.set(View::List);
    sleep(600).await;
    if select_spans(store, layout, |r| {
        r.status == Status::Recovered && r.spans.iter().any(|s| s.kind == LossKind::Cutoff)
    }) || select_first(store, layout, &[Status::Partly])
    {
        sleep(2500).await;
    }
    show(store, run, "list-inspector").await;
    store.view.set(View::Strips);
}

/// The clip slots before the repair: waits for the search, shows the groups that need a clip,
/// reports what was found, and with `useFound` uses each found clip (one click each).
async fn clip_screens(store: Store, run: &JobRun) {
    // Groups that need a clip, or that a clip would help (cut off with none beside them).
    let wanted = || {
        let mut cams: std::collections::BTreeSet<String> = store.with_rows(|rows| {
            rows.filter(|r| r.status == Status::NeedsClip)
                .map(|r| r.camera)
                .collect()
        });
        store.job.with_untracked(|j| {
            cams.extend(
                j.clips
                    .iter()
                    .filter(|s| s.helps > 0)
                    .map(|s| s.camera.clone()),
            )
        });
        cams
    };
    let t0 = now();
    // The search starts once reading is done; give it a moment to mark its first group.
    sleep(1500).await;
    let mut cams = wanted();
    if cams.is_empty() {
        report(serde_json::json!({ "clips": "no group needs or wants a clip" }));
        return;
    }
    let answered = |cams: &std::collections::BTreeSet<String>| {
        store.job.with_untracked(|j| {
            cams.iter().all(|c| {
                j.clips.iter().any(|s| {
                    s.camera == *c && !s.searching && (s.checked > 0 || s.suggested.is_some())
                })
            })
        })
    };
    while !answered(&cams) && now() - t0 < 180_000.0 {
        sleep(500).await;
        cams = wanted();
    }
    let slots: Vec<serde_json::Value> = store.job.with_untracked(|j| {
        j.clips
            .iter()
            .filter(|s| cams.contains(&s.camera))
            .map(|s| {
                serde_json::json!({ "camera": s.camera, "found": s.suggested.as_deref().map(|p| p.rsplit('/').next().unwrap_or(p).to_string()),
                    "why": s.found_why, "checked": s.checked, "helps": s.helps })
            })
            .collect()
    });
    let needs = store.with_rows(|rows| rows.filter(|r| r.status == Status::NeedsClip).count());
    let found = slots.iter().filter(|s| !s["found"].is_null()).count();
    report(
        serde_json::json!({ "clipSearch": { "groups": cams.len(), "found": found,
        "needClipFiles": needs, "ms": now() - t0, "slots": slots } }),
    );
    store.group.set(GroupBy::Camera);
    let first_found = store.job.with_untracked(|j| {
        j.clips
            .iter()
            .find(|s| cams.contains(&s.camera) && s.suggested.is_some())
            .map(|s| s.camera.clone())
    });
    store
        .camera_filter
        .set(first_found.or_else(|| cams.iter().next().cloned()));
    sleep(900).await;
    show(store, run, "ready-clips").await;
    store.view.set(View::List);
    sleep(600).await;
    show(store, run, "ready-clips-list").await;
    store.view.set(View::Strips);
    store.camera_filter.set(None);
    if run.use_found {
        let found: Vec<(String, String)> = store.job.with_untracked(|j| {
            j.clips
                .iter()
                .filter(|s| cams.contains(&s.camera) && s.clip.is_none())
                .filter_map(|s| s.suggested.clone().map(|p| (s.camera.clone(), p)))
                .collect()
        });
        #[derive(Serialize)]
        struct ClipArgs {
            camera: String,
            clip: Option<String>,
        }
        let used = found.len();
        for (camera, clip) in found {
            tauri::fire(
                "job_set_clip",
                ClipArgs {
                    camera,
                    clip: Some(clip),
                },
            );
        }
        sleep(1500).await;
        until(|| store.job.with_untracked(|j| j.phase) != Phase::Scanning).await;
        let left = store.with_rows(|rows| rows.filter(|r| r.status == Status::NeedsClip).count());
        report(
            serde_json::json!({ "afterUse": { "clipsUsed": used, "stillNeedClip": left, "neededBefore": needs } }),
        );
        store.camera_filter.set(first_found_clip(store, &cams));
        sleep(900).await;
        show(store, run, "clips-used").await;
        store.camera_filter.set(None);
    }
    store.group.set(GroupBy::Flat);
}

fn first_found_clip(store: Store, cams: &std::collections::BTreeSet<String>) -> Option<String> {
    store.job.with_untracked(|j| {
        j.clips
            .iter()
            .find(|s| cams.contains(&s.camera) && s.clip.is_some())
            .map(|s| s.camera.clone())
    })
}

/// Waits until preview frames stop arriving (at most `max_ms`).
async fn wait_thumbs(store: Store, max_ms: f64) -> usize {
    let t0 = now();
    let mut last = store.thumbs_ready.get_untracked();
    let mut since = now();
    while now() - t0 < max_ms {
        sleep(400).await;
        let n = store.thumbs_ready.get_untracked();
        if n != last {
            last = n;
            since = now();
        } else if now() - since > 3000.0 {
            break;
        }
    }
    last
}

async fn preview_stats(label: &str) {
    let s: Result<serde_json::Value, String> =
        tauri::invoke("dev_preview_stats", &tauri::NoArgs {}).await;
    report(
        serde_json::json!({ "previews": label, "stats": s.unwrap_or_default(),
        "imagesHeld": crate::thumbs::images_held() }),
    );
}

/// The M3 screens: previews in the Strips, the wall, the band with frames and sound, the
/// bulk bar; a scroll test with previews on; the preview cost. A one-file job shows the hero.
async fn m3_screens(store: Store, layout: Memo<Layout>, run: &JobRun) {
    store.previews.set(true);
    let one = store.ids.with_untracked(|i| i.len() == 1);
    if one {
        sleep(3000).await;
        wait_thumbs(store, 30_000.0).await;
        sleep(1500).await; // the waveform
        show(store, run, "hero").await;
        preview_stats("hero").await;
        return;
    }
    store.selected.set(None);
    store.view.set(View::Strips);
    store.zoom.set(Zoom::MAX);
    let t0 = now();
    sleep(800).await;
    let n = wait_thumbs(store, 60_000.0).await;
    report(serde_json::json!({ "firstScreenThumbs": n, "ms": now() - t0 }));
    preview_stats("first screen").await;
    show(store, run, "strips-full").await;
    store.zoom.set(2);
    sleep(600).await;
    wait_thumbs(store, 20_000.0).await;
    show(store, run, "strips-compact").await;
    store.zoom.set(0);
    sleep(700).await;
    show(store, run, "strips-wall").await;
    store.zoom.set(Zoom::MAX);
    sleep(500).await;
    use job_protocol::LossKind;
    if select_spans(store, layout, |r| {
        r.status == Status::Partly
            && r.spans
                .iter()
                .any(|s| s.kind == LossKind::Damaged && !s.audio_only)
    }) {
        sleep(1500).await;
        wait_thumbs(store, 20_000.0).await;
        sleep(1500).await;
        show(store, run, "strips-band").await;
    }
    if select_spans(store, layout, |r| {
        r.status == Status::Recovered && r.spans.iter().any(|s| s.kind == LossKind::Cutoff)
    }) {
        sleep(1500).await;
        wait_thumbs(store, 20_000.0).await;
        sleep(1500).await;
        show(store, run, "strips-band-cutoff").await;
    }
    // Several files picked: the bulk bar.
    let pick: Vec<_> = layout.with_untracked(|l| l.rows.iter().copied().take(5).collect());
    if pick.len() > 1 {
        store.selected.set(pick.first().copied());
        store.picked.set(pick.into_iter().collect());
        crate::select_and_show(store, layout, store.selected.get_untracked().unwrap_or(0));
        sleep(1200).await;
        show(store, run, "strips-picked").await;
        store.view.set(View::List);
        sleep(800).await;
        show(store, run, "list-picked").await;
        store.picked.set(Default::default());
        store.view.set(View::Strips);
    }
    store.view.set(View::List);
    sleep(600).await;
    if select_spans(store, layout, |r| {
        r.status == Status::Recovered && r.spans.iter().any(|s| s.kind == LossKind::Cutoff)
    }) || select_first(store, layout, &[Status::Partly])
    {
        sleep(2500).await;
    }
    show(store, run, "list-inspector").await;
    store.selected.set(None);
    store.view.set(View::Strips);
    store.zoom.set(Zoom::MAX);
    sleep(800).await;
    // Scrolling with previews on: frames are asked for and dropped as rows pass.
    let idle = idle_fps().await;
    scroll_test(store, "strips-full-previews", idle).await;
    wait_thumbs(store, 120_000.0).await;
    preview_stats("after scroll").await;
    scroll_test(store, "strips-full-previews-cached", idle).await;
    store.zoom.set(0);
    sleep(700).await;
    scroll_test(store, "strips-wall", idle).await;
    store.zoom.set(Zoom::MAX);
}

/// A made-up job of `n` files, then a scroll test while events stream: the Strips at full
/// rows, the Strips as a barcode, then the List.
async fn synthetic(store: Store, s: Synthetic) {
    tauri::fire("dev_synthetic", s);
    until(|| store.ids.with_untracked(|i| i.len() as u32 >= s.n)).await;
    sleep(800).await;
    let idle = idle_fps().await;
    for (label, view, zoom) in [
        ("strips-full", View::Strips, Zoom::MAX),
        ("strips-barcode", View::Strips, 1),
        ("strips-wall", View::Strips, 0),
        ("list", View::List, Zoom::MAX),
    ] {
        store.view.set(view);
        store.zoom.set(zoom);
        sleep(900).await;
        scroll_test(store, label, idle).await;
    }
    // The wall: how much of the job fits on one screen.
    store.view.set(View::Strips);
    store.zoom.set(0);
    sleep(1200).await;
    if let Some(w) = store.wall.get_untracked() {
        report(serde_json::json!({ "wall": {
            "files": store.ids.with_untracked(|i| i.len()),
            "columns": store.metrics_untracked().cols, "pitch": store.metrics_untracked().row_h,
            "height": w.scroll_height(), "screen": w.client_height(),
            "screens": w.scroll_height() as f64 / w.client_height().max(1) as f64 } }));
    }
    let run = JobRun {
        themes: vec!["light".into(), "dark".into()],
        pause_ms: Some(1500),
        ..JobRun::default()
    };
    show(store, &run, "synthetic-wall").await;
}

/// See [`JobRun::preview_soak`].
async fn preview_soak(store: Store, run: &JobRun) {
    let phase = || store.job.with_untracked(|j| j.phase);
    until(|| phase() != Phase::Empty && phase() != Phase::Scanning).await;
    store.group.set(GroupBy::Flat);
    store.previews.set(true);
    sleep(1500).await;
    let Some(wall) = store.wall.get_untracked() else {
        report(serde_json::json!({ "soak": "no list" }));
        return;
    };
    let t0 = now();
    wait_thumbs(store, 30_000.0).await;
    show(store, run, "soak-start").await;
    let page = wall.client_height().max(200);
    let mut y = 0;
    while y < wall.scroll_height() - wall.client_height() {
        y += page;
        wall.set_scroll_top(y);
        store.scroll_top.set(wall.scroll_top() as f64);
        wait_thumbs(store, 30_000.0).await;
    }
    // A long session: many passes up and down, as a person browsing a big folder does.
    let passes = run.soak_passes.unwrap_or(20);
    for pass in 0..passes {
        let total = (wall.scroll_height() - wall.client_height()).max(1);
        for k in 0..=60 {
            let p = k as f64 / 60.0;
            let y = if pass % 2 == 0 { 1.0 - p } else { p } * total as f64;
            wall.set_scroll_top(y as i32);
            store.scroll_top.set(wall.scroll_top() as f64);
            sleep(60).await;
        }
        if pass % 5 == 4 {
            report(serde_json::json!({ "soakPass": pass + 1,
                "image_errors": crate::thumbs::image_errors(),
                "no_context": crate::strips::no_context(),
                "images_held": crate::thumbs::images_held() }));
        }
    }
    report(serde_json::json!({ "soakBottom": {
        "ms": now() - t0, "thumbs_ready": store.thumbs_ready.get_untracked(),
        "images_held": crate::thumbs::images_held(), "image_errors": crate::thumbs::image_errors() } }));
    wall.set_scroll_top(0);
    store.scroll_top.set(0.0);
    wait_thumbs(store, 30_000.0).await;
    sleep(2000).await;
    preview_stats("soak").await;
    report(serde_json::json!({ "soakTop": {
        "thumbs_ready": store.thumbs_ready.get_untracked(),
        "images_held": crate::thumbs::images_held(), "image_errors": crate::thumbs::image_errors(),
        "no_context": crate::strips::no_context() } }));
    show(store, run, "soak-top").await;
    // The driving script restarts the web view's GPU process when it reads this line
    // (canvases can lose their pixels then); the page is shown again after.
    report(serde_json::json!({ "killGpu": true }));
    sleep(10_000).await;
    report(
        serde_json::json!({ "afterGpu": { "no_context": crate::strips::no_context(),
        "lost": crate::repaint::lost(), "image_errors": crate::thumbs::image_errors() } }),
    );
    show(store, run, "after-gpu").await;
}

/// Scrolls the current view top to bottom and back, timing each step.
async fn scroll_test(store: Store, label: &str, idle: f64) {
    let Some(wall) = store.wall.get_untracked() else {
        report(serde_json::json!({ "scroll": "no list", "view": label }));
        return;
    };
    // Scroll through the whole list in 240 steps (down, then up). For each step, time the
    // page's own work: the scroll signal, the visible-range memo, the row updates and the
    // browser's style and layout (forced by reading the list's size). The web view's frame
    // rate is not used: macOS throttles it for a window that is not frontmost on a screen.
    let total = (wall.scroll_height() - wall.client_height()).max(1) as f64;
    let mut costs = Vec::new();
    let steps = 240;
    for k in 0..=steps {
        let p = k as f64 / steps as f64;
        let y = if p < 0.5 { p * 2.0 } else { (1.0 - p) * 2.0 } * total;
        let t = now();
        wall.set_scroll_top(y as i32);
        store.scroll_top.set(wall.scroll_top() as f64);
        for _ in 0..4 {
            yield_now().await;
        }
        let _ = wall.get_bounding_client_rect();
        let _ = wall.scroll_height();
        costs.push(now() - t);
        sleep(20).await;
    }
    costs.sort_by(f64::total_cmp);
    let pct = |q: f64| {
        costs
            .get(((costs.len() as f64 - 1.0) * q) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let over = costs.iter().filter(|&&c| c > 16.7).count();
    report(serde_json::json!({
        "scroll": {
            "view": label,
            "rows": store.ids.with_untracked(|i| i.len()),
            "idle_fps": idle,
            "steps": costs.len(),
            "step_p50_ms": pct(0.5), "step_p95_ms": pct(0.95), "step_max_ms": pct(1.0),
            "steps_over_16ms": over,
            "dom_rows": web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector_all(".lr, .sr").ok()).map_or(0, |l| l.length()),
            "canvases": web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector_all("canvas.bar, canvas.wallc").ok()).map_or(0, |l| l.length()),
            "thumbs_ready": store.thumbs_ready.get_untracked(),
            "images_held": crate::thumbs::images_held(),
            "done_during_test": store.job.with_untracked(|j| j.repair.done),
        }
    }));
}

/// Lets queued microtasks (Leptos effects) run.
async fn yield_now() {
    let _ = wasm_bindgen_futures::JsFuture::from(js_sys::Promise::resolve(
        &wasm_bindgen::JsValue::NULL,
    ))
    .await;
}

/// Frames a second with nothing to do, over 2 s: what the web view itself allows.
async fn idle_fps() -> f64 {
    let n = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let cb = std::rc::Rc::new(std::cell::RefCell::new(
        None::<wasm_bindgen::closure::Closure<dyn FnMut()>>,
    ));
    let (n2, cb2) = (n.clone(), cb.clone());
    let t0 = now();
    *cb.borrow_mut() = Some(wasm_bindgen::closure::Closure::new(move || {
        n2.set(n2.get() + 1);
        if now() - t0 < 2000.0
            && let Some(w) = web_sys::window()
            && let Some(c) = cb2.borrow().as_ref()
        {
            let _ = w.request_animation_frame(c.as_ref().unchecked_ref());
        }
    }));
    if let (Some(w), Some(c)) = (web_sys::window(), cb.borrow().as_ref()) {
        let _ = w.request_animation_frame(c.as_ref().unchecked_ref());
    }
    sleep(2600).await;
    // A throttled web view may still hold one frame request; keep the closure alive for it.
    std::mem::forget(cb);
    n.get() as f64 / 2.0
}
