//! The footer: what the person can do in each state. "Save to" opens the Settings sheet
//! (`settings.rs`).

use job_protocol::i18n::tr;
use job_protocol::{ExportFormat, OutputMode, Phase, Status};
use job_protocol::{t, tf, tn};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::header::export;
use crate::icons::{self, icon};
use crate::model::{self, thousands};
use crate::store::Store;
use crate::{Derived, tauri};

/// What happened to the originals: nothing, or (when the person asked) a new place.
#[component]
pub fn Safe() -> impl IntoView {
    let d = expect_context::<Derived>();
    let text = move || {
        if d.counts.with(|c| c.moved > 0) {
            t!("Originals moved, not changed")
        } else {
            t!("Originals untouched")
        }
    };
    view! { <div class="badge">{icon(icons::SHIELD, "")}{text}</div> }
}

#[component]
pub fn Footer() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let d = expect_context::<Derived>();
    let reveal_label = cfg.reveal_label;
    let fallback = cfg.fallback_label;

    let save_place = move || {
        store.job.with(|j| match j.settings.output {
            OutputMode::NextToOriginal => t!("Next to originals").to_string(),
            OutputMode::Folder => j
                .settings
                .folder
                .clone()
                .unwrap_or_else(|| fallback.to_string()),
        })
    };
    let count = move |s: Status| d.counts.with(|c| c.by_status.get(&s).copied().unwrap_or(0));
    // "Repair as files are found" for this job; shown while files are still being found.
    let auto_toggle = move || {
        let on = store.job.with(|j| j.auto_repair);
        view! {
            <label class="chk auto" title=t!("Repairs start while the folder is still being read")>
                <input type="checkbox" prop:checked=on on:change=move |ev| {
                    #[derive(serde::Serialize)]
                    struct A { on: bool }
                    let on = event_target_checked(&ev);
                    store.job.update(|j| { j.auto_repair = on; j.settings.repair_as_found = on; });
                    tauri::fire("job_set_auto", A { on });
                }/>
                <span>{t!("Repair as files are found")}</span>
            </label>
        }
    };

    let body = move || {
        let j = store.job.get();
        match j.phase {
            Phase::Empty => ().into_any(),
            Phase::Scanning => {
                // The phase, counts and file are on the progress bar below (`progress.rs`).
                let auto = j.auto_repair;
                let paused = j.repair.paused;
                view! {
                    {auto_toggle()}
                    <div class="sp"></div>
                    {(auto && paused).then(|| view! {
                        <button class="btn" on:click=move |_| tauri::fire("job_resume", tauri::NoArgs {})>{icon(icons::PLAY, "")}{t!("Resume repairs")}</button>
                    })}
                    <button class="btn" on:click=move |_| tauri::fire("job_cancel_scan", tauri::NoArgs {})>{t!("Cancel")}</button>
                    {(!auto).then(|| view! { <button class="btn pri lg" disabled=true>{t!("Repair all")}</button> })}
                }
                .into_any()
            }
            Phase::Ready => {
                let n = count(Status::Ready);
                let nc = count(Status::NeedsClip);
                view! {
                    <button class="save" title=t!("Where repaired files go") on:click=move |_| store.settings_open.update(|o| *o = !*o)>
                        <b>{t!("Save to")}</b><span>{save_place}</span></button>
                    <Safe/>
                    <div class="sp"></div>
                    {(nc > 0).then(|| view! { <span class="badge" style="color:var(--ac-tx)">{icon(icons::NEEDS, "")}{tn!(nc, "{n} waiting on a clip", "{n} waiting on a clip")}</span> })}
                    {(n == 0 && j.repair.total > 0).then(|| view! {
                        <button class="btn" on:click=move |_| export(ExportFormat::Csv)>{icon(icons::DOWN, "")}{t!("Report CSV")}</button>
                    })}
                    {(j.repair.total > 0).then(|| view! { <crate::moving::Button/> })}
                    <button class="btn" title=t!("Start a new, empty job") on:click=move |_| tauri::fire("job_clear", tauri::NoArgs {})>{t!("New job")}</button>
                    <button class="btn pri lg" disabled=n == 0 on:click=move |_| tauri::fire("job_start", tauri::NoArgs {})>
                        {tf!("Repair {n}", n = thousands(n))}</button>
                }
                .into_any()
            }
            Phase::Repairing => {
                // Files are still being found: the scan's own progress is on the bar below.
                let scanning = !j.scan.walked || j.scan.read < j.scan.found;
                let r = j.repair.clone();
                let pct = (r.fraction * 100.0).floor();
                let eta = if r.paused {
                    t!("paused").to_string()
                } else {
                    r.eta_seconds
                        .map(|s| tf!("~ {time} left", time = model::eta_text(s)))
                        .unwrap_or_default()
                };
                view! {
                    {scanning.then(auto_toggle)}
                    <div class="pc">{format!("{pct}%")}</div>
                    <div class="prog">
                        <div class="pb" role="progressbar" aria-label=t!("Repair progress") aria-valuemin="0" aria-valuemax="100"
                            aria-valuenow=pct.to_string()><i style=format!("width:{}%", r.fraction * 100.0)></i></div>
                        <span class="pn">{thousands(r.done as usize)}" "<span>{format!("/ {}", thousands(r.total as usize))}</span></span>
                        <span class="pn"><span>{eta}</span></span>
                    </div>
                    {if r.paused {
                        view! { <button class="btn" on:click=move |_| tauri::fire("job_resume", tauri::NoArgs {})>{icon(icons::PLAY, "")}{t!("Resume")}</button> }.into_any()
                    } else {
                        view! { <button class="btn" on:click=move |_| tauri::fire("job_pause", tauri::NoArgs {})>{icon(icons::PAUSE, "")}{t!("Pause")}</button> }.into_any()
                    }}
                    <button class="btn" on:click=move |_| tauri::fire("job_stop", tauri::NoArgs {})>{icon(icons::STOP, "")}{t!("Stop")}</button>
                    {scanning.then(|| view! {
                        <button class="btn" title=t!("Stop reading; files not read yet leave the job")
                            on:click=move |_| tauri::fire("job_cancel_scan", tauri::NoArgs {})>{t!("Cancel scan")}</button>
                    })}
                }
                .into_any()
            }
            Phase::Done => {
                let mut results = crate::results(count);
                if results.is_empty() {
                    // Every repair was stopped before a result.
                    let all = d.counts.with(|c| c.all);
                    results = tf!("{n} of {all} recovered", n = 0, all = thousands(all));
                }
                let took = model::clock(j.repair.elapsed_seconds as f64);
                let reveal = j.reveal.clone();
                view! {
                    <div class="sum">{icon(icons::FULL, "")}
                        <span>{results}</span>
                        {(j.repair.elapsed_seconds > 0).then(|| view! { <span style="color:var(--tx3)">{format!("· {took}")}</span> })}</div>
                    <Safe/>
                    <div class="sp"></div>
                    <crate::moving::Button/>
                    <button class="btn" title=t!("Start a new, empty job") on:click=move |_| tauri::fire("job_clear", tauri::NoArgs {})>{t!("New job")}</button>
                    <button class="btn" on:click=move |_| export(ExportFormat::Csv)>{icon(icons::DOWN, "")}{t!("Report CSV")}</button>
                    <button class="btn pri lg" on:click=move |_| {
                        #[derive(serde::Serialize)]
                        struct A { id: Option<u32>, path: Option<String> }
                        match store.selected.get_untracked() {
                            Some(id) => tauri::fire("reveal", A { id: Some(id), path: None }),
                            None => tauri::fire("reveal", A { id: None, path: reveal.clone() }),
                        }
                    }>{icon(icons::REVEAL, "")}{tr(reveal_label)}</button>
                }
                .into_any()
            }
        }
    };

    view! { {body} }
}
