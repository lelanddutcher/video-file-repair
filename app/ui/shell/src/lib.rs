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
//! | [`moving`] | "Move damaged files" and the way back |
//! | [`agent`] | Private agent mode, in place of the job |
//!
//! [`model`] holds the logic with no web code (filter, sort, layout, formats); [`store`] holds
//! the signals; [`tauri`] is the bridge to Rust commands.

pub(crate) mod advice;
pub(crate) mod agent;
mod band;
mod bulk;
mod clipslot;
pub mod config;
pub(crate) mod dev;
pub(crate) mod dialog;
mod empty;
mod footer;
mod header;
mod hero;
pub mod icons;
mod inspector;
mod list;
pub mod menu;
pub mod model;
pub(crate) mod moving;
pub(crate) mod player;
mod progress;
mod rail;
pub(crate) mod rate;
mod repaint;
pub(crate) mod report;
mod settings;
mod share;
pub mod store;
mod strips;
pub mod tauri;
pub mod thumbs;
pub mod tour;

use std::collections::{BTreeMap, BTreeSet};

use job_protocol::i18n::{self, Lang, LangChoice};
use job_protocol::{FileId, JobEvent, Phase, Status};
use job_protocol::{t, tf, tn};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

pub use config::AppConfig;
use model::{Layout, build_layout_with};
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
    /// Files that can show preview frames (repaired, or healthy).
    pub previewable: usize,
    /// Files FootageFix is done with whose damaged originals are still in the folder.
    pub movable: usize,
    /// Files moved out of the way.
    pub moved: usize,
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

/// The languages the web view reports, most wanted first.
fn system_languages() -> Vec<String> {
    web_sys::window()
        .map(|w| w.navigator().languages())
        .map(|l| l.iter().filter_map(|v| v.as_string()).collect())
        .unwrap_or_default()
}

/// Draws the page in another language. The choice is kept so that the first frame of the next
/// start, before the back-end answers, is already in it.
pub fn set_language(store: Store, l: Lang) {
    use_language(l);
    store.lang.set(l);
}

fn use_language(l: Lang) {
    i18n::set(l);
    let Some(w) = web_sys::window() else { return };
    if let Some(el) = w.document().and_then(|d| d.document_element()) {
        let _ = el.set_attribute("lang", l.code());
    }
    if let Ok(Some(s)) = w.local_storage() {
        let _ = s.set_item("lang", l.code());
    }
}

fn first_language() -> Lang {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item("lang").ok().flatten())
        .and_then(|c| Lang::from_locale(&c))
        .unwrap_or_else(|| LangChoice::System.resolve(system_languages()))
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
    use_language(first_language());
    let store = Store::new(stored_theme().unwrap_or_else(system_theme));
    provide_context(store);
    provide_context(config.clone());
    Effect::new(move |_| apply_theme(store.theme.get()));
    // The language: the person's choice, else the computer's, as the back-end sees it (a web
    // view inside an app may report the app's language instead).
    Effect::new(move |_| {
        if !store.loaded.get() {
            return;
        }
        let (choice, system) = store.job.with(|j| (j.settings.language, j.system_language));
        let l = match (choice, system) {
            (LangChoice::System, Some(l)) => l,
            _ => choice.resolve(system_languages()),
        };
        if l != store.lang.get_untracked() {
            set_language(store, l);
        }
    });

    // Camera groups whose clip slot shows although no file strictly needs a clip: a clip would
    // help and the search found one, is looking, or one is in use.
    let clip_groups = Memo::new(move |_| {
        store.job.with(|j| {
            j.clips
                .iter()
                .filter(|c| {
                    c.helps > 0 && (c.suggested.is_some() || c.searching || c.clip.is_some())
                })
                .map(|c| c.camera.clone())
                .collect::<BTreeSet<String>>()
        })
    });
    let layout = Memo::new(move |_| {
        store.epoch.track();
        let clip_groups = clip_groups.get();
        let filter = store.filter();
        let sort = store.sort.get();
        let group = store.group.get();
        let collapsed = store.collapsed.get();
        let phase = store.phase();
        // A group's clip slot shows whenever files of it wait on a clip, also after repairs
        // ("Retry with a clip").
        let wells = phase != Phase::Repairing;
        let m = store.metrics();
        store.with_rows(|rows| {
            let v: Vec<_> = rows.collect();
            build_layout_with(
                v.iter(),
                &filter,
                sort,
                group,
                &collapsed,
                phase,
                wells,
                m,
                &clip_groups,
            )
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
                if thumbs::eligible(r.status) {
                    c.previewable += 1;
                }
                if r.moved {
                    c.moved += 1;
                } else if job_protocol::MoveKind::of(r.status).is_some_and(|k| k.usual()) {
                    c.movable += 1;
                }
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
        thumbs::subscribe(store);
        repaint::watch(store);
        tauri::on_file_drop(
            move |paths, at| {
                store.drop_target.set(None);
                #[derive(serde::Serialize)]
                struct A {
                    paths: Vec<String>,
                }
                // Never into the ordinary list: it makes previews and remembers the folder.
                if store.agent_open.get_untracked() {
                    tauri::fire("agent_drop", A { paths });
                    return;
                }
                // One file dropped on a camera group's clip slot: check it and use it.
                if let (Some(camera), [path]) = (clipslot::camera_at(at), paths.as_slice()) {
                    clipslot::use_clip(store, camera, path.clone());
                    return;
                }
                tauri::fire("job_add_paths", A { paths });
            },
            move |on| {
                store.dragging.set(on);
                if !on {
                    store.drop_target.set(None);
                }
            },
            move |at| store.drop_target.set(clipslot::camera_at(Some(at))),
        );
        agent::watch(store);
        dev::autorun(store, layout);
    }

    // Keep the selection on a visible row; close the inspector when the row leaves the list.
    // Picked rows that left the list are dropped too.
    Effect::new(move |_| {
        let l = layout.get();
        if let Some(sel) = store.selected.get_untracked()
            && !l.rows.contains(&sel)
        {
            store.selected.set(None);
        }
        if store.picked.with_untracked(|p| !p.is_empty()) {
            let shown: BTreeSet<FileId> = l.rows.iter().copied().collect();
            let keep: BTreeSet<FileId> = store
                .picked
                .get_untracked()
                .intersection(&shown)
                .copied()
                .collect();
            if store.picked.with_untracked(|p| *p != keep) {
                store.picked.set(keep);
            }
        }
    });

    keyboard(store, layout);
    tour::offer(store);
    if tauri::available() {
        menu::watch(store, layout);
    }
    announce(store);

    let mac = config::is_mac();
    // Rebuild the main view only when the job becomes empty, or holds one file, or more.
    let empty = Memo::new(move |_| store.phase() == Phase::Empty);
    let single =
        Memo::new(move |_| store.ids.with(|i| i.len() == 1) && store.phase() != Phase::Scanning);
    // A new language draws the whole page again: every text is looked up as it is drawn.
    let page = move || {
        store.lang.track();
        view! {
        <div class="app" class:dropzone-on=move || store.dragging.get() && store.drop_target.get().is_none()>
            <header::TitleBar mac=mac/>
            {move || {
                if store.agent_open.get() {
                    view! { <agent::Screen/> }.into_any()
                } else if empty.get() {
                    view! { <empty::Empty/> }.into_any()
                } else if single.get() {
                    view! { <hero::Hero/> }.into_any()
                } else {
                    view! {
                        <section class="hdr"><header::Header/></section>
                        <main class="main">
                            <Show when=move || !store.rail_hidden.get()>
                                <aside class="rail" aria-label=t!("Cameras and folders")><rail::Rail/></aside>
                            </Show>
                            <div class="wallwrap">
                                <Show
                                    when=move || store.view.get() == View::List
                                    fallback=|| view! { <strips::Strips/> }
                                >
                                    <list::List/>
                                </Show>
                                <empty::NoMatch/>
                                <bulk::Bulk/>
                            </div>
                            <Show when=move || store.selected.get().is_some()>
                                <aside class="insp" aria-label=t!("File details")><inspector::Inspector/></aside>
                            </Show>
                        </main>
                        <footer class="foot"><footer::Footer/></footer>
                    }.into_any()
                }
            }}
            <progress::Bar/>
            {move || store.flash.get().map(|(text, ok)| view! {
                // Spoken through the live region below: one that is there before its text.
                <div class="toast" class:bad=!ok aria-hidden="true">{text}</div>
            })}
            <tour::Tour/>
            <Show when=move || store.settings_open.get()>
                <settings::Sheet/>
            </Show>
            {move || store.playing.get().map(|id| view! { <player::Sheet id=id/> })}
            {move || store.report.get().map(|id| view! { <report::Sheet id=id/> })}
            {move || store.sharing.get().map(|id| view! { <share::Sheet id=id/> })}
            <Show when=move || store.advice_open.get()>
                <advice::Sheet/>
            </Show>
            {move || store.move_open.get().map(|open| view! { <moving::Sheet open=open/> })}
            // What screen readers hear: the selected file, and the job's milestones.
            <div class="sr-only" aria-live="polite" aria-atomic="true">{move || store.live.get()}</div>
        </div>
        }
    };
    view! { {page} }
}

/// A click on a row: plain selects one file (a second click closes it); ⌘-click (Ctrl-click)
/// adds or removes a file; ⇧-click picks every row from the selected one to this one.
pub fn click_row(store: Store, layout: Memo<Layout>, id: FileId, ev: &web_sys::MouseEvent) {
    let add = ev.meta_key() || ev.ctrl_key();
    if ev.shift_key()
        && let Some(anchor) = store.selected.get_untracked()
    {
        let range: BTreeSet<FileId> = layout.with_untracked(|l| {
            let a = l.rows.iter().position(|&r| r == anchor);
            let b = l.rows.iter().position(|&r| r == id);
            match (a, b) {
                (Some(a), Some(b)) => l.rows[a.min(b)..=a.max(b)].iter().copied().collect(),
                _ => [anchor, id].into_iter().collect(),
            }
        });
        store.picked.update(|p| {
            if !add {
                p.clear();
            }
            p.extend(range);
        });
        return;
    }
    if add {
        store.picked.update(|p| {
            if p.is_empty()
                && let Some(sel) = store.selected.get_untracked()
            {
                p.insert(sel);
            }
            if !p.remove(&id) {
                p.insert(id);
            }
        });
        if store.picked.with_untracked(|p| p.contains(&id)) {
            store.selected.set(Some(id));
        }
        return;
    }
    if store.picked.with_untracked(|p| !p.is_empty()) {
        store.picked.set(BTreeSet::new());
        store.selected.set(Some(id));
        return;
    }
    store
        .selected
        .update(|s| *s = if *s == Some(id) { None } else { Some(id) });
}

/// True when the row is selected or picked.
pub fn is_chosen(store: Store, id: FileId) -> bool {
    store.selected.get() == Some(id) || store.picked.with(|p| p.contains(&id))
}

/// "Unknown camera" and "Unknown · H.264 1920 × 1080 25p" go last in camera lists.
pub fn is_unknown(camera: &str) -> bool {
    camera.starts_with("Unknown")
}

/// The keyboard: ↑/↓ move the selection (on the wall ←/→ too), Page Up/Down and Home/End
/// jump, Esc closes the settings, then the picks, then the inspector, Space plays the selected
/// file. With ⌘ (Ctrl on Windows): F filter, 1 Strips, 2 List, R repair, . stop, A pick all,
/// + and − zoom, , settings.
fn keyboard(store: Store, layout: Memo<Layout>) {
    let handle = window_event_listener(leptos::ev::keydown, move |ev| {
        // An open window has the keyboard for itself (`dialog.rs`).
        if dialog::open() {
            return;
        }
        let key = ev.key();
        let on = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok());
        let on_tag = on.as_ref().map(|e| e.tag_name()).unwrap_or_default();
        let typing = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
            .is_some();
        let cmd = ev.meta_key() || ev.ctrl_key();
        // The app's menu bar owns the ⌘ (Ctrl) shortcuts when there is one (`menu.rs`).
        if cmd && menu::native() {
            return;
        }
        if cmd && key == "f" {
            ev.prevent_default();
            if let Some(i) = store.filter_input.get_untracked() {
                let _ = i.focus();
                i.select();
            }
            return;
        }
        if cmd && !ev.alt_key() {
            let phase = store.job.with_untracked(|j| j.phase);
            let done = match key.as_str() {
                "1" => {
                    store.view.set(View::Strips);
                    true
                }
                "2" => {
                    store.view.set(View::List);
                    true
                }
                "," => {
                    store.settings_open.update(|o| *o = !*o);
                    true
                }
                "r" if phase == Phase::Ready => {
                    tauri::fire("job_start", tauri::NoArgs {});
                    true
                }
                "." if phase == Phase::Repairing => {
                    tauri::fire("job_stop", tauri::NoArgs {});
                    true
                }
                "a" if !typing => {
                    let rows = layout.with_untracked(|l| l.rows.clone());
                    store.picked.set(rows.into_iter().collect());
                    true
                }
                "=" | "+" if store.view.get_untracked() == View::Strips => {
                    store.zoom.update(|z| *z = (*z + 1).min(model::Zoom::MAX));
                    true
                }
                "-" if store.view.get_untracked() == View::Strips => {
                    store.zoom.update(|z| *z = z.saturating_sub(1));
                    true
                }
                _ => false,
            };
            if done {
                ev.prevent_default();
            }
            return;
        }
        // The files are not on the screen: no key may act on them.
        if store.agent_open.get_untracked() {
            return;
        }
        if key == "Escape" {
            if store.tour.get_untracked().is_some() {
                tour::end(store);
            } else if typing {
                if let Some(i) = store.filter_input.get_untracked() {
                    let _ = i.blur();
                }
            } else if store.settings_open.get_untracked() {
                store.settings_open.set(false);
            } else if store.picked.with_untracked(|p| !p.is_empty()) {
                store.picked.set(BTreeSet::new());
            } else {
                close_details(store);
            }
            return;
        }
        // A list or a slider uses the arrow keys itself; a button, a tab or a link uses Space and
        // Enter, and the details scroll with the arrow keys.
        let press = matches!(key.as_str(), " " | "Enter");
        if typing
            || on_tag == "SELECT"
            || (press && matches!(on_tag.as_str(), "BUTTON" | "SUMMARY" | "A"))
            || on
                .as_ref()
                .is_some_and(|e| e.closest(".insp").ok().flatten().is_some())
        {
            return;
        }
        if key == "Enter" {
            // From the files to the selected file's details.
            if store.selected.get_untracked().is_some() {
                ev.prevent_default();
                dialog::focus_soon(".insp [role=tab][aria-selected=true]");
            }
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
        let m = store.metrics_untracked();
        let page = (store.viewport.get_untracked() / m.row_h).floor().max(1.0) as usize;
        // On the wall ←/→ move one file and ↑/↓ one line of the wall.
        let step = if m.cols > 1 { m.cols } else { 1 };
        if key == " " {
            // Space: play the selected file (a repaired or healthy one).
            if let Some(id) = store.selected.get_untracked() {
                ev.prevent_default();
                player::open(store, id);
            }
            return;
        }
        let next = match key.as_str() {
            "ArrowDown" => cur.map_or(0, |i| (i + step).min(rows.len() - 1)),
            "ArrowUp" => cur.map_or(0, |i| i.saturating_sub(step)),
            "ArrowRight" if m.cols > 1 => cur.map_or(0, |i| (i + 1).min(rows.len() - 1)),
            "ArrowLeft" if m.cols > 1 => cur.map_or(0, |i| i.saturating_sub(1)),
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

/// Closes the details; the keyboard goes back to the files.
pub(crate) fn close_details(store: Store) {
    let inside = web_sys::window()
        .and_then(|w| w.document()?.active_element())
        .is_some_and(|e| e.closest(".insp,.band").ok().flatten().is_some());
    store.selected.set(None);
    if inside && let Some(w) = store.wall.get_untracked() {
        let _ = w.focus();
    }
}

/// Tells screen readers what changed: the selected file, and the job when it starts, pauses
/// and ends.
fn announce(store: Store) {
    Effect::new(move |_| {
        let Some(id) = store.selected.get() else {
            return;
        };
        if let Some(r) = store.row(id) {
            store.live.set(r.with_untracked(model::spoken));
        }
    });
    Effect::new(move |prev: Option<(Phase, bool)>| {
        let now = store.job.with(|j| (j.phase, j.repair.paused));
        if prev.is_some_and(|p| p != now) {
            let text = match now {
                (Phase::Repairing, true) => t!("Repairs paused").to_string(),
                (Phase::Repairing, false) => t!("Repairing").to_string(),
                (Phase::Done, _) => finished(store),
                (Phase::Ready, _) => t!("Ready to repair").to_string(),
                _ => String::new(),
            };
            if !text.is_empty() {
                store.live.set(text);
            }
        }
        now
    });
    // Progress, at each tenth: often enough to know it goes on, seldom enough to work beside it.
    let tenth = Memo::new(move |_| {
        store.job.with(|j| {
            (j.phase == Phase::Repairing && !j.repair.paused)
                .then(|| (j.repair.fraction * 10.0).floor() as u32)
        })
    });
    Effect::new(move |prev: Option<Option<u32>>| {
        let now = tenth.get();
        if let (Some(Some(a)), Some(b)) = (prev, now)
            && b > a
            && b < 10
        {
            let (done, total) = store
                .job
                .with_untracked(|j| (j.repair.done, j.repair.total));
            store.live.set(tf!(
                "Repairing, {n} percent, {done} of {total} files",
                n = b * 10,
                done = done,
                total = total
            ));
        }
        now
    });
}

/// "Repairs finished: 3 recovered, 1 partly recovered, 1 could not be repaired". A job of one file
/// says that file's result.
fn finished(store: Store) -> String {
    let rows: Vec<_> = store.with_rows(|rows| rows.collect());
    if let [one] = rows.as_slice() {
        return model::spoken(one);
    }
    let count = |s: Status| rows.iter().filter(|r| r.status == s).count();
    tf!("Repairs finished: {results}", results = results(count))
}

/// "3 recovered, 1 partly recovered, 1 could not be repaired": the same groups as the filters show.
pub fn results(count: impl Fn(Status) -> usize) -> String {
    let mut parts = Vec::new();
    let n = count(Status::Recovered);
    if n > 0 {
        parts.push(tn!(n, "{n} recovered", "{n} recovered"));
    }
    let n = count(Status::Partly);
    if n > 0 {
        parts.push(tn!(n, "{n} partly recovered", "{n} partly recovered"));
    }
    let n = count(Status::Failed);
    if n > 0 {
        parts.push(tn!(
            n,
            "{n} could not be repaired",
            "{n} could not be repaired"
        ));
    }
    parts.join(", ")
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The bottom bar counts like the filters: a partly recovered file is not a recovered one.
    #[test]
    fn results_keep_partly_apart() {
        let text = results(|s| match s {
            Status::Recovered => 4,
            Status::Partly => 1,
            _ => 0,
        });
        assert_eq!(text, "4 recovered, 1 partly recovered");
        assert_eq!(results(|_| 0), "");
    }
}
