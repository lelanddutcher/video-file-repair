//! The title bar and the job header: totals, view and group toggles, the text filter, the
//! status chips and the outcome bar.

use job_protocol::{ExportFormat, Phase};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::icons::{self, icon};
use crate::model::{self, GroupBy, Zoom, chip_order, thousands};
use crate::store::{Store, Theme, View};
use crate::{Derived, save_theme, tauri};

#[component]
pub fn TitleBar(mac: bool) -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let set_theme = move |t: Theme| {
        store.theme.set(t);
        save_theme(t);
    };
    view! {
        <div class="tb" class:mac=mac data-tauri-drag-region="">
            <div class="brand" data-tauri-drag-region=""><img src=cfg.icon alt=""/>{cfg.name}</div>
            <Show when=move || store.phase() != Phase::Empty>
                <div class="ctx" data-tauri-drag-region="">{move || store.job.with(|j| j.title.clone())}</div>
            </Show>
            <div class="sp" data-tauri-drag-region=""></div>
            <button class="gear" title=if mac { "Settings (⌘,)" } else { "Settings (Ctrl+,)" } aria-label="Settings"
                on:click=move |_| store.settings_open.update(|o| *o = !*o)>{icon(icons::GEAR, "")}</button>
            <div class="theme" role="group" aria-label="Theme">
                <button title="Light" aria-label="Light theme" aria-pressed=move || (store.theme.get() == Theme::Light).to_string()
                    class:on=move || store.theme.get() == Theme::Light
                    on:click=move |_| set_theme(Theme::Light)>{icon(icons::SUN, "")}</button>
                <button title="Dark" aria-label="Dark theme" aria-pressed=move || (store.theme.get() == Theme::Dark).to_string()
                    class:on=move || store.theme.get() == Theme::Dark
                    on:click=move |_| set_theme(Theme::Dark)>{icon(icons::MOON, "")}</button>
            </div>
        </div>
    }
}

#[derive(serde::Serialize)]
struct Fmt {
    format: ExportFormat,
}

/// Turns preview frames and waveforms on or off (remembered on this computer).
fn set_previews(store: Store, on: bool) {
    store.previews.set(on);
    if let Some(Ok(Some(s))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = s.set_item("previews", if on { "on" } else { "off" });
    }
}

pub fn export(format: ExportFormat) {
    tauri::fire("job_export", Fmt { format });
}

#[component]
pub fn Header() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let d = expect_context::<Derived>();
    let noun = cfg.noun;
    let cameras = cfg.cameras;

    let totals = move || {
        let c = d.counts.get();
        let j = store.job.get();
        if j.phase == Phase::Scanning && !j.scan.walked {
            view! {
                <div class="tot"><span class="dim">"Found"</span><b>{thousands(c.all)}</b>
                    <span class="u">{format!("{noun} in")}</span><b>{thousands(c.folders)}</b>
                    <span class="u">"folders"</span></div>
            }
            .into_any()
        } else {
            let mut meta = format!("{} folders", thousands(c.folders));
            if cameras {
                meta.push_str(&format!(" · {} cameras", c.cameras.len()));
            }
            meta.push_str(&format!(" · {}", model::size_text(c.bytes)));
            if c.seconds > 0.0 {
                meta.push_str(&format!(" · {}", model::clock(c.seconds)));
            }
            view! {
                <div class="tot"><b>{thousands(c.all)}</b><span class="u">{noun}</span>
                    <span class="mt">{meta}</span></div>
            }
            .into_any()
        }
    };

    let seg_view = move |v: View, label: &'static str, ic: &'static str| {
        let key = if v == View::Strips { "1" } else { "2" };
        view! {
            <button class:on=move || store.view.get() == v on:click=move |_| store.view.set(v)
                aria-pressed=move || (store.view.get() == v).to_string()
                title=format!("{label} ({}{key})", if crate::config::is_mac() { "⌘" } else { "Ctrl+" })>
                {icon(ic, "")}{label}
            </button>
        }
    };
    let seg_group = move |g: GroupBy, label: &'static str| {
        view! {
            <button class:on=move || store.group.get() == g on:click=move |_| store.group.set(g)
                aria-pressed=move || (store.group.get() == g).to_string()>{label}</button>
        }
    };

    let chips = move || {
        let c = d.counts.get();
        let phase = store.phase();
        let on = store.status_filter.get();
        let mut out = vec![view! {
            <button class="chip all" class:on=on.is_none() aria-pressed=on.is_none().to_string()
                aria-label=format!("All files, {}", c.filtered) on:click=move |_| store.status_filter.set(None)>
                {icon(icons::ALL, "")}"All"<em>{thousands(c.filtered)}</em>
            </button>
        }
        .into_any()];
        for &s in chip_order(phase) {
            let n = c.by_status.get(&s).copied().unwrap_or(0);
            if n == 0 && on != Some(s) {
                continue;
            }
            let spin = if icons::spins(s) { "spin" } else { "" };
            out.push(
                view! {
                    <button class="chip" class:on=on == Some(s) style=format!("--oc:{}", icons::status_color(s))
                        aria-pressed=(on == Some(s)).to_string() aria-label=format!("{}, {n} files", s.label())
                        on:click=move |_| store.status_filter.update(|f| *f = if *f == Some(s) { None } else { Some(s) })>
                        {icon(icons::status_icon(s), spin)}{s.label()}<em>{thousands(n)}</em>
                    </button>
                }
                .into_any(),
            );
        }
        out
    };

    let bar = move || {
        let c = d.counts.get();
        let phase = store.phase();
        let on = store.status_filter.get();
        chip_order(phase)
            .iter()
            .filter_map(|&s| {
                let n = c.by_status.get(&s).copied().unwrap_or(0);
                (n > 0).then(|| {
                    view! {
                        <i class:on=on == Some(s) title=format!("{} {}", s.label(), n)
                            style=format!("flex:{n};background:{}", icons::status_color(s))
                            on:click=move |_| store.status_filter.set(Some(s))></i>
                    }
                })
            })
            .collect_view()
    };

    let notice = move || {
        let n = store.job.with(|j| j.notice.clone());
        let paused = store.job.with(|j| j.repair.paused);
        n.filter(|_| !store.notice_hidden.get()).map(|text| {
            let tip = text.clone();
            view! {
                <div class="notice" role="status">{icon(icons::INFO, "")}<span title=tip>{text}</span>
                    <Show when=move || paused>
                        <button class="btn" on:click=move |_| tauri::fire("job_resume", tauri::NoArgs {})>
                            {icon(icons::PLAY, "")}"Resume"</button>
                    </Show>
                    <button class="x" title="Hide" aria-label="Hide this notice" on:click=move |_| store.notice_hidden.set(true)>{icon(icons::X, "")}</button>
                </div>
            }
        })
    };

    view! {
        <div class="h1">
            {totals}
            <div class="sp"></div>
            <div class="tools">
                <div class="seg">{seg_view(View::Strips, "Strips", icons::FILM)}{seg_view(View::List, "List", icons::LIST)}</div>
                <Show when=move || store.view.get() == View::Strips>
                    <div class="zoom" title="Zoom: full rows to a dense barcode">
                        {icon(icons::BARCODE, "")}
                        <input type="range" min="0" max=crate::model::Zoom::MAX step="1" aria-label="Zoom"
                            prop:value=move || store.zoom.get().to_string()
                            on:input=move |ev| {
                                if let Ok(z) = event_target_value(&ev).parse::<u8>() {
                                    store.zoom.set(z.min(crate::model::Zoom::MAX));
                                }
                            }/>
                        {icon(icons::ROWS, "")}
                    </div>
                    <Show when=move || !Zoom(store.zoom.get()).wall()>
                        <button class="tgl" class:on=move || store.to_scale.get()
                            aria-pressed=move || store.to_scale.get().to_string()
                            title="Draw every strip on one time scale (the longest file fills the row). Off: each strip fills the row at its own length."
                            on:click=move |_| {
                                let on = !store.to_scale.get_untracked();
                                store.to_scale.set(on);
                                crate::store::save_flag("toScale", on);
                            }>{icon(icons::SCALE, "")}"To scale"</button>
                    </Show>
                    <button class="tgl pvt" class:on=move || store.previews.get()
                        aria-pressed=move || store.previews.get().to_string()
                        title="Preview frames and sound of repaired and healthy files (made for the rows on screen)"
                        on:click=move |_| set_previews(store, !store.previews.get_untracked())>
                        {icon(icons::FILM, "")}"Previews"
                        <em>{move || {
                            let n = d.counts.with(|c| c.previewable);
                            if store.previews.get() {
                                format!("{} / {}", thousands(store.thumbs_ready.get().min(n)), thousands(n))
                            } else {
                                "off".to_string()
                            }
                        }}</em>
                    </button>
                </Show>
                <div class="search">{icon(icons::SEARCH, "")}
                    <input placeholder="Filter" aria-label="Filter by name, folder or camera" node_ref=store.filter_input
                        prop:value=move || store.query.get()
                        on:input=move |ev| store.query.set(event_target_value(&ev))/>
                </div>
                <div class="seg">
                    {cameras.then(|| seg_group(GroupBy::Camera, "Camera"))}
                    {seg_group(GroupBy::Folder, "Folder")}
                    {seg_group(GroupBy::Flat, "Flat")}
                </div>
                <button class="tgl" title="Save a report of every file (CSV)" on:click=move |_| export(ExportFormat::Csv)>
                    {icon(icons::DOWN, "")}"CSV"</button>
                <button class="tgl" title="Save a report of every file (JSON)" on:click=move |_| export(ExportFormat::Json)>
                    {icon(icons::DOWN, "")}"JSON"</button>
            </div>
        </div>
        {notice}
        <div class="chips">{chips}</div>
        <div class="ovw" aria-hidden="true"><div class="ov" class:dim=move || store.status_filter.get().is_some()>{bar}</div></div>
    }
}
