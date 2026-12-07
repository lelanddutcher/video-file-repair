//! The Settings sheet: where repaired files go, how many repairs run at once, keeping the
//! computer awake and the notification while a job runs, and the preview cache (its size limit,
//! what it holds now, and a button that empties it), and updates (the daily check and "Check for
//! updates…").
//!
//! It opens from the gear in the title bar, from "Save to" in the footer, and with ⌘, (Ctrl+,
//! on Windows). Esc or a click outside closes it. Every change is saved at once
//! (`settings_set`); the back-end keeps the settings between runs.

use job_protocol::{CacheInfo, OutputMode, Settings};
use leptos::prelude::*;

use crate::config::{self, AppConfig};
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
            store.say("Preview cache cleared", true);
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
            <button class:on=on role="radio" aria-checked=move || on().to_string()
                aria-label=format!("{n} at once")
                on:click=move |_| update(&|s| s.repairs_at_once = n)>{n}</button>
        }
    };
    let computer = if config::is_mac() { "Mac" } else { "computer" };
    let used = move || {
        cache
            .get()
            .map(|c| {
                format!(
                    "{} in {} files",
                    model::size_text(c.bytes),
                    model::thousands(c.files as usize)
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
        <div class="scrim" on:click=move |_| close()>
            <div class="sheet" role="dialog" aria-modal="true" aria-labelledby="settings-title"
                on:click=|ev| ev.stop_propagation()>
                <div class="shh">
                    <h2 id="settings-title">"Settings"</h2>
                    <button class="xb" aria-label="Close settings" title="Close (Esc)"
                        on:click=move |_| close()>{icon(icons::X, "")}</button>
                </div>
                <section aria-labelledby="set-save">
                    <h3 id="set-save">"Save repaired files"</h3>
                    <div role="radiogroup" aria-labelledby="set-save">
                        <button class="opt" class:on=move || is_mode(OutputMode::NextToOriginal) role="radio"
                            aria-checked=move || is_mode(OutputMode::NextToOriginal).to_string()
                            on:click=move |_| update(&|s| s.output = OutputMode::NextToOriginal)>
                            <i></i><div>"Next to each original"
                                <small>"As name_repaired.mp4. If that folder is read-only, on a memory card, FAT32 for a file of 4 GB or more, or full, the file goes to the folder below."</small></div>
                        </button>
                        <button class="opt" class:on=move || is_mode(OutputMode::Folder) role="radio"
                            aria-checked=move || is_mode(OutputMode::Folder).to_string()
                            on:click=move |_| update(&|s| s.output = OutputMode::Folder)>
                            <i></i><div>"All in one folder"<small><code>{folder}</code></small></div>
                        </button>
                    </div>
                    <div class="row2"><button class="btn" on:click=choose>"Choose folder…"</button></div>
                </section>
                <section aria-labelledby="set-found">
                    <h3 id="set-found">"New jobs"</h3>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().repair_as_found
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.repair_as_found = on);
                            }/>
                        <span>"Repair as files are found"
                            <small>"Repairs start while the folder is still being read. Off: press Repair when reading ends."</small></span>
                    </label>
                </section>
                <section aria-labelledby="set-once">
                    <h3 id="set-once">"Repairs at once"</h3>
                    <div class="row2">
                        <div class="seg" role="radiogroup" aria-labelledby="set-once">
                            {at_once(1)}{at_once(2)}{at_once(3)}{at_once(4)}
                        </div>
                        <small>"More is faster on fast drives. While files are still being read, half as many run."</small>
                    </div>
                </section>
                <section aria-labelledby="set-job">
                    <h3 id="set-job">"While repairs run"</h3>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().keep_awake
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.keep_awake = on);
                            }/>
                        <span>{format!("Keep the {computer} awake")}
                            <small>"Your display may still turn off."</small></span>
                    </label>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().notify
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.notify = on);
                            }/>
                        <span>"Notify me when a long job finishes"
                            <small>"For jobs that run 30 seconds or more."</small></span>
                    </label>
                </section>
                <section aria-labelledby="set-upd">
                    <h3 id="set-upd">"Updates"</h3>
                    <label class="chk">
                        <input type="checkbox" prop:checked=move || settings().check_updates
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                update(&|s| s.check_updates = on);
                            }/>
                        <span>"Check for updates once a day"
                            <small>"FootageFix asks GitHub for the list of versions. Nothing about you or your files is sent."</small></span>
                    </label>
                    <div class="row2">
                        <button class="btn" disabled=move || !can_update.get() on:click=check_now>"Check for updates…"</button>
                        <Show when=move || !can_update.get()>
                            <small>"Updates work in the installed app."</small>
                        </Show>
                    </div>
                </section>
                <section aria-labelledby="set-cache">
                    <h3 id="set-cache">"Preview cache"</h3>
                    <div class="row2">
                        <label class="sel">"Keep up to"
                            <select aria-label="Preview cache size"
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
                        <small aria-live="polite">{move || format!("Now: {}", used())}</small>
                        <button class="btn" on:click=clear>"Clear cache"</button>
                    </div>
                    <small class="note">"Frames and sound of repaired files, made for the rows on screen. The oldest go first when the cache is full."</small>
                </section>
            </div>
        </div>
    }
}
