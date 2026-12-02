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

async fn sleep(ms: u32) {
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
        if select_first(store, layout, &[Status::NeedsClip, Status::Ready]) {
            show(store, &run, "ready-inspector").await;
            store.selected.set(None);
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
        if run.m2 {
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
        if run.m2 {
            m2_screens(store, layout, &run).await;
        } else {
            show(store, &run, "done").await;
            if select_first(store, layout, &[Status::Partly, Status::Recovered]) {
                sleep(2500).await; // preview frames
                show(store, &run, "done-inspector").await;
            }
        }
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
    report(serde_json::json!({ "final": counts }));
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

/// A made-up job of `n` files, then a scroll test while events stream: the Strips at full
/// rows, the Strips as a barcode, then the List.
async fn synthetic(store: Store, s: Synthetic) {
    tauri::fire("dev_synthetic", s);
    until(|| store.ids.with_untracked(|i| i.len() as u32 >= s.n)).await;
    sleep(800).await;
    let idle = idle_fps().await;
    for (label, view, zoom) in [
        ("strips-full", View::Strips, Zoom::MAX),
        ("strips-barcode", View::Strips, 0),
        ("list", View::List, Zoom::MAX),
    ] {
        store.view.set(view);
        store.zoom.set(zoom);
        sleep(900).await;
        scroll_test(store, label, idle).await;
    }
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
            "canvases": web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector_all("canvas.bar").ok()).map_or(0, |l| l.length()),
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
