//! The menu bar's items on the page.
//!
//! The app builds the menu bar (`app/src-tauri/src/menu.rs`). Items that a button or key on
//! the page already does arrive here as a `menu` event with the item's id, and [`act`] does
//! the same thing. This module also tells the app what the job can do now, so items that
//! cannot act are greyed out ([`MenuState`]).
//!
//! When the app has a menu bar, it owns the ⌘ (Ctrl) shortcuts: the page's own key handler
//! leaves them alone ([`native`]), so one key press never runs twice.

use std::cell::Cell;

use job_protocol::{ExportFormat, FileDetail, FileId, MoveKind, Phase, Status};
use job_protocol::{t, tf};
use leptos::prelude::*;

use crate::header::export;
use crate::model::{self, Layout};
use crate::store::{Store, Theme, View, save_flag};
use crate::{Derived, save_theme, tauri, tour};

thread_local! {
    static NATIVE: Cell<bool> = const { Cell::new(false) };
}

/// True when the app has a menu bar (it answered the first [`MenuState`]).
pub fn native() -> bool {
    NATIVE.with(|n| n.get())
}

/// What the job can do now, for the app's menu bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuState {
    pub files: bool,
    pub ready: bool,
    pub repairing: bool,
    pub paused: bool,
    pub failed: bool,
    pub selected: bool,
    pub output: bool,
    /// Damaged files can be moved, or moved ones put back.
    pub movable: bool,
}

/// The menu state for a job: its phase, whether it is paused, its counts by status, and
/// whether a file is selected.
pub fn state_of(
    phase: Phase,
    paused: bool,
    count: impl Fn(Status) -> usize,
    files: usize,
    selected: bool,
) -> MenuState {
    MenuState {
        files: files > 0,
        ready: count(Status::Ready) > 0,
        repairing: phase == Phase::Repairing,
        paused: phase == Phase::Repairing && paused,
        failed: count(Status::Failed) + count(Status::Unread) > 0,
        selected,
        output: count(Status::Recovered) + count(Status::Partly) > 0,
        movable: matches!(phase, Phase::Ready | Phase::Done)
            && Status::ALL
                .into_iter()
                .any(|s| MoveKind::of(s).is_some() && count(s) > 0),
    }
}

/// Listens to the menu bar and keeps its state up to date. Called once at start.
pub fn watch(store: Store, layout: Memo<Layout>) {
    tauri::listen("menu", move |payload| {
        if let Some(id) = payload.as_string() {
            act(store, layout, &id);
        }
    });
    let d = expect_context::<Derived>();
    let state = Memo::new(move |_| {
        let (phase, paused) = store.job.with(|j| (j.phase, j.repair.paused));
        d.counts.with(|c| {
            state_of(
                phase,
                paused,
                |s| c.by_status.get(&s).copied().unwrap_or(0),
                c.all,
                store.selected.get().is_some(),
            )
        })
    });
    // The first answer tells whether the app has a menu bar; without one, stop sending.
    let tried = StoredValue::new(false);
    Effect::new(move |_| {
        let s = state.get();
        if tried.get_value() && !native() {
            return;
        }
        tried.set_value(true);
        #[derive(serde::Serialize)]
        struct A {
            state: MenuState,
        }
        leptos::task::spawn_local(async move {
            let ok = tauri::invoke::<_, ()>("menu_state", &A { state: s })
                .await
                .is_ok();
            NATIVE.with(|n| n.set(ok));
        });
    });
}

/// Does what menu item `id` asks.
pub fn act(store: Store, layout: Memo<Layout>, id: &str) {
    let phase = store.phase();
    match id {
        "settings" => store.settings_open.update(|o| *o = !*o),
        "export-csv" => export(ExportFormat::Csv),
        "export-json" => export(ExportFormat::Json),
        "reveal-output" => reveal(store),
        "select-all" => select_all(store, layout),
        "copy-details" => copy_details(store),
        "find" => {
            if let Some(i) = store.filter_input.get_untracked() {
                let _ = i.focus();
                i.select();
            }
        }
        "view-strips" => store.view.set(View::Strips),
        "view-list" => store.view.set(View::List),
        "density-up" | "density-down" => {
            store.view.set(View::Strips);
            store.zoom.update(|z| {
                *z = if id == "density-up" {
                    (*z + 1).min(model::Zoom::MAX)
                } else {
                    z.saturating_sub(1)
                }
            });
        }
        "theme-light" | "theme-dark" => {
            let t = if id == "theme-dark" {
                Theme::Dark
            } else {
                Theme::Light
            };
            store.theme.set(t);
            save_theme(t);
        }
        "toggle-sidebar" => {
            store.rail_hidden.update(|h| *h = !*h);
            save_flag("railHidden", store.rail_hidden.get_untracked());
        }
        "toggle-inspector" => {
            if store.selected.get_untracked().is_some() {
                store.selected.set(None);
            } else if let Some(id) = layout.with_untracked(|l| l.rows.first().copied()) {
                store.selected.set(Some(id));
            }
        }
        "repair" if phase == Phase::Ready => tauri::fire("job_start", tauri::NoArgs {}),
        "pause-resume" if phase == Phase::Repairing => {
            if store.job.with_untracked(|j| j.repair.paused) {
                tauri::fire("job_resume", tauri::NoArgs {});
            } else {
                tauri::fire("job_pause", tauri::NoArgs {});
            }
        }
        "stop" if phase == Phase::Repairing => tauri::fire("job_stop", tauri::NoArgs {}),
        "retry-failed" => tauri::fire("job_retry", tauri::NoArgs {}),
        "walkthrough" => {
            if store.ids.with_untracked(|i| i.len() > 1) {
                tour::start(store);
            } else {
                store.say(
                    t!("Open a folder first. The walkthrough points at its files."),
                    true,
                );
            }
        }
        "move-damaged" if matches!(phase, Phase::Ready | Phase::Done) => {
            store.move_open.set(Some(crate::moving::Open::Ask(None)))
        }
        "agent" => crate::agent::open(store),
        "advice" => store.advice_open.set(true),
        "recent-missing" => store.say(t!("That folder or file is no longer there."), false),
        _ => {}
    }
}

/// File → Show Output: the selected file's output (or the file), else the job's output folder.
fn reveal(store: Store) {
    #[derive(serde::Serialize)]
    struct A {
        id: Option<FileId>,
        path: Option<String>,
    }
    match store.selected.get_untracked() {
        Some(id) => tauri::fire(
            "reveal",
            A {
                id: Some(id),
                path: None,
            },
        ),
        None => match store.job.with_untracked(|j| j.reveal.clone()) {
            Some(p) => tauri::fire(
                "reveal",
                A {
                    id: None,
                    path: Some(p),
                },
            ),
            None => store.say(t!("Nothing has been repaired yet."), true),
        },
    }
}

/// Edit → Select All: the text in a focused field, else every file in the list.
fn select_all(store: Store, layout: Memo<Layout>) {
    let field = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .and_then(|e| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(e).ok());
    if let Some(i) = field {
        i.select();
        return;
    }
    let rows = layout.with_untracked(|l| l.rows.clone());
    store.picked.set(rows.into_iter().collect());
}

/// Edit → Copy Details: the selected file's details, as the inspector's "Copy details".
fn copy_details(store: Store) {
    let Some(id) = store.selected.get_untracked() else {
        store.say(t!("Select a file first."), true);
        return;
    };
    #[derive(serde::Serialize)]
    struct Id {
        id: FileId,
    }
    leptos::task::spawn_local(async move {
        let d: Option<FileDetail> = tauri::invoke("file_detail", &Id { id })
            .await
            .unwrap_or(None);
        let Some(d) = d else { return };
        let text = d
            .copy_text
            .clone()
            .unwrap_or_else(|| format!("{}\n\n{}\n\n{}", d.path, d.log.join("\n"), d.technical));
        if let Some(w) = web_sys::window() {
            let _ = w.navigator().clipboard().write_text(&text);
        }
        let name = store
            .row(id)
            .map(|r| r.with_untracked(|r| r.name.clone()))
            .unwrap_or_default();
        store.say(tf!("Copied the details of {name}", name = name), true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn the_menu_state_follows_the_job() {
        let counts: HashMap<Status, usize> = [(Status::Ready, 3), (Status::Failed, 1)]
            .into_iter()
            .collect();
        let c = |s: Status| counts.get(&s).copied().unwrap_or(0);
        let s = state_of(Phase::Ready, false, c, 4, false);
        assert!(s.files && s.ready && s.failed && !s.repairing && !s.output && !s.selected);
        assert!(s.movable);
        let s = state_of(Phase::Repairing, true, c, 4, true);
        assert!(s.repairing && s.paused && s.selected && !s.movable);
        let healthy = |s: Status| usize::from(s == Status::Healthy);
        assert!(!state_of(Phase::Ready, false, healthy, 1, false).movable);
        // "Paused" means nothing outside a repair.
        assert!(!state_of(Phase::Done, true, c, 4, false).paused);
        assert_eq!(
            state_of(Phase::Empty, false, |_| 0, 0, false),
            MenuState::default()
        );
    }
}
