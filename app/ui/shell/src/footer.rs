//! The footer: what the person can do in each state. "Save to" opens the Settings sheet
//! (`settings.rs`).

use job_protocol::{ExportFormat, OutputMode, Phase, Status};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::header::export;
use crate::icons::{self, icon};
use crate::model::{self, thousands};
use crate::store::Store;
use crate::{Derived, tauri};

#[component]
pub fn Footer() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let d = expect_context::<Derived>();
    let reveal_label = cfg.reveal_label;
    let fallback = cfg.fallback_label;

    let save_place = move || {
        store.job.with(|j| match j.settings.output {
            OutputMode::NextToOriginal => "Next to originals".to_string(),
            OutputMode::Folder => j
                .settings
                .folder
                .clone()
                .unwrap_or_else(|| fallback.to_string()),
        })
    };
    let safe = || view! { <div class="badge">{icon(icons::SHIELD, "")}"Originals untouched"</div> };
    let count = move |s: Status| d.counts.with(|c| c.by_status.get(&s).copied().unwrap_or(0));

    let body = move || {
        let j = store.job.get();
        match j.phase {
            Phase::Empty => ().into_any(),
            Phase::Scanning => {
                let frac = if j.scan.found > 0 {
                    j.scan.read as f64 / j.scan.found as f64
                } else {
                    0.0
                };
                view! {
                    <div class="prog">
                        <span class="pn">{if j.scan.walked { "Reading" } else { "Scanning" }}</span>
                        <span class="pn" style="color:var(--tx3);min-width:170px;max-width:320px;overflow:hidden;text-overflow:ellipsis">{j.scan.current.clone()}</span>
                        <div class="pb" role="progressbar" aria-label="Reading files" aria-valuemin="0" aria-valuemax="100"
                            aria-valuenow=((frac * 100.0).floor()).to_string()><i style=format!("width:{}%", frac * 100.0)></i></div>
                        <span class="pn">{thousands(j.scan.read as usize)}" "<span>{format!("/ {}", thousands(j.scan.found as usize))}</span></span>
                    </div>
                    <button class="btn" on:click=move |_| tauri::fire("job_cancel_scan", tauri::NoArgs {})>"Cancel"</button>
                    <button class="btn pri lg" disabled=true>"Repair all"</button>
                }
                .into_any()
            }
            Phase::Ready => {
                let n = count(Status::Ready);
                let nc = count(Status::NeedsClip);
                view! {
                    <button class="save" title="Where repaired files go" on:click=move |_| store.settings_open.update(|o| *o = !*o)>
                        <b>"Save to"</b><span>{save_place}</span></button>
                    {safe()}
                    <div class="sp"></div>
                    {(nc > 0).then(|| view! { <span class="badge" style="color:var(--ac-tx)">{icon(icons::NEEDS, "")}{format!("{} waiting on a clip", thousands(nc))}</span> })}
                    {(n == 0 && j.repair.total > 0).then(|| view! {
                        <button class="btn" on:click=move |_| export(ExportFormat::Csv)>{icon(icons::DOWN, "")}"Report CSV"</button>
                    })}
                    <button class="btn" title="Start a new, empty job" on:click=move |_| tauri::fire("job_clear", tauri::NoArgs {})>"New job"</button>
                    <button class="btn pri lg" disabled=n == 0 on:click=move |_| tauri::fire("job_start", tauri::NoArgs {})>
                        {format!("Repair {}", thousands(n))}</button>
                }
                .into_any()
            }
            Phase::Repairing => {
                let r = j.repair.clone();
                let pct = (r.fraction * 100.0).floor();
                let eta = if r.paused {
                    "paused".to_string()
                } else {
                    r.eta_seconds
                        .map(|s| format!("~ {} left", model::eta_text(s)))
                        .unwrap_or_default()
                };
                view! {
                    <div class="pc">{format!("{pct}%")}</div>
                    <div class="prog">
                        <div class="pb" role="progressbar" aria-label="Repair progress" aria-valuemin="0" aria-valuemax="100"
                            aria-valuenow=pct.to_string()><i style=format!("width:{}%", r.fraction * 100.0)></i></div>
                        <span class="pn">{thousands(r.done as usize)}" "<span>{format!("/ {}", thousands(r.total as usize))}</span></span>
                        <span class="pn"><span>{eta}</span></span>
                    </div>
                    {if r.paused {
                        view! { <button class="btn" on:click=move |_| tauri::fire("job_resume", tauri::NoArgs {})>{icon(icons::PLAY, "")}"Resume"</button> }.into_any()
                    } else {
                        view! { <button class="btn" on:click=move |_| tauri::fire("job_pause", tauri::NoArgs {})>{icon(icons::PAUSE, "")}"Pause"</button> }.into_any()
                    }}
                    <button class="btn" on:click=move |_| tauri::fire("job_stop", tauri::NoArgs {})>{icon(icons::STOP, "")}"Stop"</button>
                }
                .into_any()
            }
            Phase::Done => {
                let ok = count(Status::Recovered) + count(Status::Partly);
                let all = d.counts.with(|c| c.all);
                let took = model::clock(j.repair.elapsed_seconds as f64);
                let reveal = j.reveal.clone();
                view! {
                    <div class="sum">{icon(icons::FULL, "")}
                        <span><b style="color:var(--tx)">{thousands(ok)}</b>{format!(" of {} recovered", thousands(all))}</span>
                        {(j.repair.elapsed_seconds > 0).then(|| view! { <span style="color:var(--tx3)">{format!("· {took}")}</span> })}</div>
                    {safe()}
                    <div class="sp"></div>
                    <button class="btn" title="Start a new, empty job" on:click=move |_| tauri::fire("job_clear", tauri::NoArgs {})>"New job"</button>
                    <button class="btn" on:click=move |_| export(ExportFormat::Csv)>{icon(icons::DOWN, "")}"Report CSV"</button>
                    <button class="btn pri lg" on:click=move |_| {
                        #[derive(serde::Serialize)]
                        struct A { id: Option<u32>, path: Option<String> }
                        match store.selected.get_untracked() {
                            Some(id) => tauri::fire("reveal", A { id: Some(id), path: None }),
                            None => tauri::fire("reveal", A { id: None, path: reveal.clone() }),
                        }
                    }>{icon(icons::REVEAL, "")}{reveal_label}</button>
                }
                .into_any()
            }
        }
    };

    view! { {body} }
}
