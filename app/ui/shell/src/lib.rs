//! The job list shell, in Rust with Leptos, for FootageFix and (later) DATfix.
//!
//! [`mount`] starts the page: it applies the theme, subscribes to the back-end's job events
//! and draws the shell. The shell's parts:
//!
//! | Module | Draws |
//! |---|---|
//! | [`header`] | Title bar, totals, view and group toggles, filter, status chips, outcome bar |
//! | [`rail`] | Camera list and folder tree, with counts |
//! | [`list`] | The virtual list (only visible rows exist), group headers with clip wells, the problem-marker strip |
//! | [`inspector`] | Overview, Strategies and Log of the selected file |
//! | [`footer`] | The state's actions: save place, progress, Pause, Stop, reports |
//! | [`empty`] | The drop card |
//!
//! [`model`] holds the logic with no web code (filter, sort, layout, formats); [`store`] holds
//! the signals; [`tauri`] is the bridge to Rust commands.

mod band;
pub mod config;
mod dev;
mod empty;
mod footer;
mod header;
mod hero;
pub mod icons;
mod inspector;
mod list;
pub mod model;
mod rail;
pub mod store;
mod strips;
pub mod tauri;

use std::collections::BTreeMap;

use job_protocol::{FileId, JobEvent, Phase, Status};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

pub use config::AppConfig;
use model::{Layout, build_layout};
use store::{Store, Theme, View};

pub use model::Metrics;

/// Totals over all files, recomputed when rows move.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counts {
    pub all: usize,
    /// Per status, under the current filters except the status chip.
    pub by_status: BTreeMap<Status, usize>,
    pub filtered: usize,
    pub cameras: Vec<(String, usize)>,
    pub folders: usize,
    pub bytes: u64,
    pub seconds: f64,
}

/// Values derived from the store, shared by the components.
#[derive(Clone, Copy)]
pub struct Derived {
    pub layout: Memo<Layout>,
    pub counts: Memo<Counts>,
}

/// Starts the page with an app's configuration.
pub fn mount(config: AppConfig) {
    // A panic in WebAssembly stops the page. Log it to the web console and, in a scripted
    // run, to the app's stdout, where it can be read without the web inspector.
    std::panic::set_hook(Box::new(|info| {
        console_error_panic_hook::hook(info);
        if tauri::available() {
            tauri::report_now(&format!("{{\"panic\":{:?}}}", info.to_string()));
        }
    }));
    if tauri::available() {
        tauri::report_now(r#"{"started":true}"#);
    }
    leptos::mount::mount_to_body(move || view! { <Shell config=config.clone()/> });
}

fn stored_theme() -> Option<Theme> {
    let s = web_sys::window()?.local_storage().ok()??;
    match s.get_item("theme").ok()??.as_str() {
        "dark" => Some(Theme::Dark),
        "light" => Some(Theme::Light),
        _ => None,
    }
}

fn system_theme() -> Theme {
    let dark = web_sys::window()
        .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
        .is_some_and(|m| m.matches());
    if dark { Theme::Dark } else { Theme::Light }
}

/// Sets `data-theme` on `<html>`; the CSS tokens follow it.
pub fn apply_theme(t: Theme) {
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    {
        let _ = el.set_attribute("data-theme", t.name());
    }
}

pub fn save_theme(t: Theme) {
    if let Some(Ok(Some(s))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = s.set_item("theme", t.name());
    }
}

#[component]
fn Shell(config: AppConfig) -> impl IntoView {
    let store = Store::new(stored_theme().unwrap_or_else(system_theme));
    provide_context(store);
    provide_context(config.clone());
    Effect::new(move |_| apply_theme(store.theme.get()));

    let layout = Memo::new(move |_| {
        store.epoch.track();
        let filter = store.filter();
        let sort = store.sort.get();
        let group = store.group.get();
        let collapsed = store.collapsed.get();
        let phase = store.phase();
        let wells = matches!(phase, Phase::Ready | Phase::Scanning);
        let m = store.metrics();
        store.with_rows(|rows| {
            let v: Vec<_> = rows.collect();
            build_layout(v.iter(), &filter, sort, group, &collapsed, phase, wells, m)
        })
    });
    let counts = Memo::new(move |_| {
        store.epoch.track();
        let f = store.filter().without_status();
        store.with_rows(|rows| {
            let mut c = Counts::default();
            let mut cams: BTreeMap<String, usize> = BTreeMap::new();
            let mut folders = std::collections::HashSet::new();
            for r in rows {
                c.all += 1;
                c.bytes += r.size;
                c.seconds += r.seconds.unwrap_or(0.0);
                *cams.entry(r.camera.clone()).or_default() += 1;
                folders.insert(r.folder.clone());
                if f.matches(&r) {
                    c.filtered += 1;
                    *c.by_status.entry(r.status).or_default() += 1;
                }
            }
            let mut cams: Vec<(String, usize)> = cams.into_iter().collect();
            cams.sort_by(|a, b| {
                is_unknown(&a.0)
                    .cmp(&is_unknown(&b.0))
                    .then(b.1.cmp(&a.1))
                    .then(a.0.cmp(&b.0))
            });
            c.cameras = cams;
            c.folders = folders.len();
            c
        })
    });
    provide_context(Derived { layout, counts });

    // The job stream.
    if tauri::available() {
        tauri::subscribe::<JobEvent>("job_subscribe", "onEvent", move |ev| store.apply(ev));
        tauri::on_file_drop(
            move |paths| {
                #[derive(serde::Serialize)]
                struct A {
                    paths: Vec<String>,
                }
                tauri::fire("job_add_paths", A { paths });
            },
            move |on| store.dragging.set(on),
        );
        dev::autorun(store, layout);
    }

    // Keep the selection on a visible row; close the inspector when the row leaves the list.
    Effect::new(move |_| {
        let l = layout.get();
        if let Some(sel) = store.selected.get_untracked()
            && !l.rows.contains(&sel)
        {
            store.selected.set(None);
        }
    });

    keyboard(store, layout);

    let mac = config::is_mac();
    // Rebuild the main view only when the job becomes empty, or holds one file, or more.
    let empty = Memo::new(move |_| store.phase() == Phase::Empty);
    let single =
        Memo::new(move |_| store.ids.with(|i| i.len() == 1) && store.phase() != Phase::Scanning);
    view! {
        <div class="app" class:dropzone-on=move || store.dragging.get()>
            <header::TitleBar mac=mac/>
            {move || {
                if empty.get() {
                    view! { <empty::Empty/> }.into_any()
                } else if single.get() {
                    view! { <hero::Hero/> }.into_any()
                } else {
                    view! {
                        <section class="hdr"><header::Header/></section>
                        <div class="main">
                            <aside class="rail"><rail::Rail/></aside>
                            <div class="wallwrap">
                                <Show
                                    when=move || store.view.get() == View::List
                                    fallback=|| view! { <strips::Strips/> }
                                >
                                    <list::List/>
                                </Show>
                            </div>
                            <Show when=move || store.selected.get().is_some()>
                                <aside class="insp"><inspector::Inspector/></aside>
                            </Show>
                        </div>
                        <footer class="foot"><footer::Footer/></footer>
                    }.into_any()
                }
            }}
        </div>
    }
}

/// "Unknown camera" and "Unknown · H.264 1920 × 1080 25p" go last in camera lists.
pub fn is_unknown(camera: &str) -> bool {
    camera.starts_with("Unknown")
}

/// ↑/↓ move the selection, Home/End jump, Esc closes the inspector, ⌘F / Ctrl+F filters.
fn keyboard(store: Store, layout: Memo<Layout>) {
    let handle = window_event_listener(leptos::ev::keydown, move |ev| {
        let key = ev.key();
        let typing = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
            .is_some();
        if (ev.meta_key() || ev.ctrl_key()) && key == "f" {
            ev.prevent_default();
            if let Some(i) = store.filter_input.get_untracked() {
                let _ = i.focus();
                i.select();
            }
            return;
        }
        if key == "Escape" {
            if typing {
                if let Some(i) = store.filter_input.get_untracked() {
                    let _ = i.blur();
                }
            } else if store.settings_open.get_untracked() {
                store.settings_open.set(false);
            } else {
                store.selected.set(None);
            }
            return;
        }
        if typing {
            return;
        }
        let rows = layout.with_untracked(|l| l.rows.clone());
        if rows.is_empty() {
            return;
        }
        let cur = store
            .selected
            .get_untracked()
            .and_then(|s| rows.iter().position(|&r| r == s));
        let page = (store.viewport.get_untracked() / store.metrics_untracked().row_h)
            .floor()
            .max(1.0) as usize;
        let next = match key.as_str() {
            "ArrowDown" => cur.map_or(0, |i| (i + 1).min(rows.len() - 1)),
            "ArrowUp" => cur.map_or(0, |i| i.saturating_sub(1)),
            "PageDown" => cur.map_or(0, |i| (i + page).min(rows.len() - 1)),
            "PageUp" => cur.map_or(0, |i| i.saturating_sub(page)),
            "Home" => 0,
            "End" => rows.len() - 1,
            _ => return,
        };
        ev.prevent_default();
        select_and_show(store, layout, rows[next]);
    });
    // The listener lives as long as the page.
    std::mem::forget(handle);
}

/// Selects a row and scrolls it into view.
pub fn select_and_show(store: Store, layout: Memo<Layout>, id: FileId) {
    store.selected.set(Some(id));
    let pos = layout.with_untracked(|l| {
        l.items
            .iter()
            .position(|it| *it == model::Item::Row(id))
            .map(|i| l.offsets[i])
    });
    let (Some(y), Some(wall)) = (pos, store.wall.get_untracked()) else {
        return;
    };
    let head = store.head_h_untracked();
    let m = store.metrics_untracked();
    // The row, and in the Strips its detail band.
    let below = if m.band == Some(id) {
        model::BAND_H
    } else {
        0.0
    };
    let top = wall.scroll_top() as f64;
    let h = store.viewport.get_untracked();
    let row_top = y + head;
    if row_top < top + head {
        wall.set_scroll_top((row_top - head) as i32);
    } else if row_top + m.row_h + below > top + h {
        let want = row_top + m.row_h + below - h;
        // Never push the row itself above the top.
        wall.set_scroll_top(want.min(row_top - head) as i32);
    }
}
