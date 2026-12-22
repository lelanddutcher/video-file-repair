//! The Settings sheet: where repaired files go, how many repairs run at once, keeping the
//! computer awake and the notification while a job runs, and the preview cache (its size limit,
//! what it holds now, and a button that empties it), and updates (the daily check and "Check for
//! updates…").
//!
//! It opens from the gear in the title bar, from "Save to" in the footer, and with ⌘, (Ctrl+,
//! on Windows). Esc or a click outside closes it. Every change is saved at once
//! (`settings_set`); the back-end keeps the settings between runs.

use job_protocol::i18n::{Lang, LangChoice};
use job_protocol::{CacheInfo, OutputMode, Settings, t, tf, tn};
use leptos::prelude::*;

use crate::config::{self, AppConfig};
use crate::dialog;
use crate::icons::{self, icon};
use crate::model;
use crate::store::Store;
use crate::tauri;

#[derive(serde::Serialize)]
struct SettingsArg {
    settings: Settings,
}

pub fn save_settings(s: Settings) {
    tauri::fire("settings_set", SettingsArg { settings: s });
}

/// Preview cache limits offered, in megabytes.
const CACHE_SIZES: [u32; 5] = [100, 250, 500, 1000, 2000];

#[component]
pub fn Sheet() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let settings = move || store.job.with(|j| j.settings.clone());
    let update = move |f: &dyn Fn(&mut Settings)| {
        let mut s = store.job.with_untracked(|j| j.settings.clone());
        f(&mut s);
        // Shown at once; the back-end confirms with the next job event.
        store.job.update(|j| j.settings = s.clone());
        save_settings(s);
    };
    let cache: RwSignal<Option<CacheInfo>> = RwSignal::new(None);
    let load_cache = move || {
        leptos::task::spawn_local(async move {
            let c: Option<CacheInfo> = tauri::invoke("previews_cache_info", &tauri::NoArgs {})
                .await
                .ok();
            cache.set(c);
        });
    };
    load_cache();
    let clear = move |_| {
        leptos::task::spawn_local(async move {
            let c: Option<CacheInfo> = tauri::invoke("previews_clear", &tauri::NoArgs {})
                .await
                .ok();
            cache.set(c);
            crate::thumbs::forget_all(&store);
            store.say(t!("Preview cache cleared"), true);
        });
    };
    let choose = move |_| {
        leptos::task::spawn_local(async move {
            let picked: Option<String> = tauri::invoke("settings_choose_folder", &tauri::NoArgs {})
                .await
                .unwrap_or(None);
            if let Some(f) = picked {
                update(&|s| s.folder = Some(f.clone()));
            }
        });
    };
    let fallback = cfg.fallback_label;
    let folder = move || settings().folder.unwrap_or_else(|| fallback.to_string());
    let is_mode = move |m: OutputMode| settings().output == m;
    let at_once = move |n: u8| {
        let on = move || settings().repairs_at_once == n;
        view! {
            <button class:on=on role="radio" tabindex=move || dialog::roving(on()) aria-checked=move || on().to_string()
                aria-label=tn!(n as usize, "{n} at once", "{n} at once")
                on:click=move |_| update(&|s| s.repairs_at_once = n)>{n}</button>
        }
    };
    let awake = if config::is_mac() {
        t!("Keep the Mac awake")
    } else {
        t!("Keep the computer awake")
    };
    let used = move || {
        cache
            .get()
            .map(|c| {
                tn!(
                    c.files as usize,
                    "{size} in {n} file",
                    "{size} in {n} files",
                    size = model::size_text(c.bytes)
                )
            })
            .unwrap_or_else(|| "…".into())
    };
    // The updater is only in release builds (Sparkle, WinSparkle; `updater.rs`).
    let can_update: RwSignal<bool> = RwSignal::new(false);
    leptos::task::spawn_local(async move {
        let ok: bool = tauri::invoke("update_available", &tauri::NoArgs {})
            .await
            .unwrap_or(false);
        can_update.set(ok);
    });
    let check_now = move |_| tauri::fire("update_check", tauri::NoArgs {});
    let close = move || store.settings_open.set(false);
    view! {
        <dialog::Dialog title_id="settings-title" class="sheet" on_close=move |_| close()>
                <div class="shh">
                    <h2 id="settings-title">{t!("Settings")}</h2>
                    <button class="xb" aria-label=t!("Close settings") title=t!("Close (Esc)")
                        on:click=move |_| close()>{icon(icons::X, "")}</button>
                </div>
                <section aria-labelledby="set-lang">
                    <h3 id="set-lang">{t!("Language")}</h3>
                    <div class="row2">
                        <select aria-labelledby="set-lang"
                            on:change=move |ev| {
                                let v = event_target_value(&ev);
                                let choice = Lang::from_locale(&v).map_or(LangChoice::System, LangChoice::of);
                                update(&|s| s.language = choice);
                            }>
                            <option value="system" selected=move || settings().language == LangChoice::System>{t!("Same as the computer")}</option>
                            {Lang::ALL.into_iter().map(|l| view! {
                                <option value=l.code() lang=l.code() selected=move || settings().language == LangChoice::of(l)>{l.name()}</option>
                            }).collect_view()}
                        </select>
                        <small>{t!("Spanish, German and Japanese are machine translations. Corrections are welcome on GitHub.")}</small>
                    </div>
                </section>
                <section aria-labelledby="set-save">
                    <h3 id="set-save">{t!("Save repaired files")}</h3>
                    <div role="radiogroup" aria-labelledby="set-save" on:keydown=dialog::arrows>
                        <button class="opt" class:on=move || is_mode(OutputMode::NextToOriginal) role="radio"
                            tabindex=move || dialog::roving(is_mode(OutputMode::NextToOriginal))
                            aria-checked=move || is_mode(OutputMode::NextToOriginal).to_string()
                            on:click=move |_| update(&|s| s.output = OutputMode::NextToOriginal)>
                            <i></i><div>{t!("Next to each original")}
                                <small>{t!("As name_repaired.mp4. If that folder is read-only, on a memory card, FAT32 for a file of 4 GB or more, or full, the file goes to the folder below.")}</small></div>
                        </button>
                        <button class="opt" class:on=move || is_mode(OutputMode::Folder) role="radio"
                            tabindex=move || dialog::roving(is_mode(OutputMode::Folder))
                            aria-checked=move || is_mode(OutputMode::Folder).to_string()
                            on:click=move |_| update(&|s| s.output = OutputMode::Folder)>
                            <i></i><div>{t!("All in one folder")}<small><code>{folder}</code></small></div>
                        </button>
                    </div>
                    <div class="row2"><button class="btn" on:click=choose>{t!("Choose folder…")}</button></div>
                </section>
                <section aria-labelledby="set-found">
                    <h3 id="set-found">{t!("New jobs")}</h3>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().repair_as_found
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.repair_as_found = on);
                            }/>
                        <span>{t!("Repair as files are found")}
                            <small>{t!("Repairs start while the folder is still being read. Off: press Repair when reading ends.")}</small></span>
                    </label>
                </section>
                <section aria-labelledby="set-once">
                    <h3 id="set-once">{t!("Repairs at once")}</h3>
                    <div class="row2">
                        <div class="seg" role="radiogroup" aria-labelledby="set-once" on:keydown=dialog::arrows>
                            {at_once(1)}{at_once(2)}{at_once(3)}{at_once(4)}
                        </div>
                        <small>{t!("More is faster on fast drives. While files are still being read, half as many run.")}</small>
                    </div>
                </section>
                <section aria-labelledby="set-job">
                    <h3 id="set-job">{t!("While repairs run")}</h3>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().keep_awake
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.keep_awake = on);
                            }/>
                        <span>{awake}
                            <small>{t!("Your display may still turn off.")}</small></span>
                    </label>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().notify
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.notify = on);
                            }/>
                        <span>{t!("Notify me when a long job finishes")}
                            <small>{t!("For jobs that run 30 seconds or more.")}</small></span>
                    </label>
                </section>
                <section aria-labelledby="set-upd">
                    <h3 id="set-upd">{t!("Updates")}</h3>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().check_updates
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.check_updates = on);
                            }/>
                        <span>{t!("Check for updates once a day")}
                            <small>{t!("FootageFix asks GitHub for the list of versions. Nothing about you or your files is sent.")}</small></span>
                    </label>
                    <div class="row2">
                        <button class="btn" disabled=move || !can_update.get() on:click=check_now>{t!("Check for updates…")}</button>
                        <Show when=move || !can_update.get()>
                            <small>{t!("Updates work in the installed app.")}</small>
                        </Show>
                    </div>
                </section>
                <section aria-labelledby="set-cache">
                    <h3 id="set-cache">{t!("Preview cache")}</h3>
                    <div class="row2">
                        <label class="sel">{t!("Keep up to")}
                            <select aria-label=t!("Preview cache size")
                                on:change=move |ev| {
                                    if let Ok(mb) = event_target_value(&ev).parse::<u32>() {
                                        update(&|s| s.preview_cache_mb = mb);
                                        load_cache();
                                    }
                                }>
                                {CACHE_SIZES.iter().map(|&mb| {
                                    let text = if mb >= 1000 { format!("{} GB", mb / 1000) } else { format!("{mb} MB") };
                                    view! { <option value=mb.to_string() selected=move || settings().preview_cache_mb == mb>{text}</option> }
                                }).collect_view()}
                            </select>
                        </label>
                        <small aria-live="polite">{move || tf!("Now: {used}", used = used())}</small>
                        <button class="btn" on:click=clear>{t!("Clear cache")}</button>
                    </div>
                    <small class="note">{t!("Frames and sound of repaired files, made for the rows on screen. The oldest go first when the cache is full.")}</small>
                </section>
        </dialog::Dialog>
    }
}
