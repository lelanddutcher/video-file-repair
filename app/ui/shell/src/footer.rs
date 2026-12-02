//! The footer: what the person can do in each state, and the Settings pop-over behind
//! "Save to".

use job_protocol::{ExportFormat, OutputMode, Phase, Settings, Status};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::header::export;
use crate::icons::{self, icon};
use crate::model::{self, thousands};
use crate::store::Store;
use crate::{Derived, tauri};

#[derive(serde::Serialize)]
struct SettingsArg {
    settings: Settings,
}

fn save_settings(s: Settings) {
    tauri::fire("settings_set", SettingsArg { settings: s });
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
                        <div class="pb"><i style=format!("width:{}%", frac * 100.0)></i></div>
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
                        <div class="pb"><i style=format!("width:{}%", r.fraction * 100.0)></i></div>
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

    view! {
        {body}
        <Show when=move || store.settings_open.get()>
            <SettingsPop/>
        </Show>
    }
}

#[component]
fn SettingsPop() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let settings = move || store.job.with(|j| j.settings.clone());
    let set_mode = move |m: OutputMode| {
        let mut s = settings();
        s.output = m;
        save_settings(s);
    };
    let choose = move |_| {
        leptos::task::spawn_local(async move {
            let picked: Option<String> = tauri::invoke("settings_choose_folder", &tauri::NoArgs {})
                .await
                .unwrap_or(None);
            if let Some(f) = picked {
                let mut s = store.job.with_untracked(|j| j.settings.clone());
                s.folder = Some(f);
                save_settings(s);
            }
        });
    };
    let fallback = cfg.fallback_label;
    let folder = move || settings().folder.unwrap_or_else(|| fallback.to_string());
    let at_once = move |n: u8| {
        view! {
            <button class:on=move || settings().repairs_at_once == n on:click=move |_| {
                let mut s = settings();
                s.repairs_at_once = n;
                save_settings(s);
            }>{n}</button>
        }
    };
    view! {
        <div class="pop">
            <h3>"Save repaired files"</h3>
            <div class="opt" class:on=move || settings().output == OutputMode::NextToOriginal
                on:click=move |_| set_mode(OutputMode::NextToOriginal)>
                <i></i><div>"Next to each original"
                    <small>"As name_repaired.mp4. If that folder is read-only, on a memory card, FAT32 for a file of 4 GB or more, or full, the file goes to the folder below instead."</small></div>
            </div>
            <div class="opt" class:on=move || settings().output == OutputMode::Folder
                on:click=move |_| set_mode(OutputMode::Folder)>
                <i></i><div>"All in one folder"<small><code>{folder}</code></small></div>
            </div>
            <div class="row2"><button class="btn" on:click=choose>"Choose folder…"</button></div>
            <div class="sec">
                <h3>"Repairs at once"</h3>
                <div class="row2"><div class="seg">{at_once(1)}{at_once(2)}{at_once(3)}{at_once(4)}</div>
                    <small style="color:var(--tx3)">"More is faster on fast drives."</small></div>
            </div>
        </div>
    }
}
