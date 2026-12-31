//! The bulk bar: actions on several files picked with ⌘-click or ⇧-click, in both views.
//! Retry, Retry with a clip, Show in Finder, Move damaged, Export selection, and Clear.

use job_protocol::i18n::{message, tr};
use job_protocol::{ClipCheck, ExportFormat, FileId, Phase};
use job_protocol::{t, tn};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::icons::{self, icon};
use crate::store::Store;
use crate::tauri;

#[derive(serde::Serialize)]
struct Ids {
    ids: Vec<FileId>,
}

#[derive(serde::Serialize)]
struct Export {
    format: ExportFormat,
    ids: Vec<FileId>,
}

#[component]
pub fn Bulk() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let n = Memo::new(move |_| store.picked.with(|p| p.len()));
    let retry = move |_| {
        let ids = store.chosen();
        leptos::task::spawn_local(async move {
            let r: Result<usize, String> = tauri::invoke("job_retry", &Ids { ids }).await;
            match r {
                Ok(0) => store.say(t!("Nothing to repair again in the selection"), false),
                Ok(k) => store.say(
                    tn!(k, "{n} file queued again", "{n} files queued again"),
                    true,
                ),
                Err(e) => store.say(message(&e), false),
            }
        });
    };
    let retry_clip = move |_| {
        let ids = store.chosen();
        leptos::task::spawn_local(async move {
            let r: Result<Option<ClipCheck>, String> =
                tauri::invoke("job_retry_with_clip", &Ids { ids }).await;
            match r {
                Ok(Some(c)) => store.say(message(&c.why), c.ok),
                Ok(None) => {}
                Err(e) => store.say(message(&e), false),
            }
        });
    };
    let reveal = move |_| {
        tauri::fire(
            "reveal_many",
            Ids {
                ids: store.chosen(),
            },
        )
    };
    let move_them = move |_| {
        store
            .move_open
            .set(Some(crate::moving::Open::Ask(Some(store.chosen()))))
    };
    let still = move || matches!(store.phase(), Phase::Ready | Phase::Done);
    let export = move |_| {
        tauri::fire(
            "job_export",
            Export {
                format: ExportFormat::Csv,
                ids: store.chosen(),
            },
        )
    };
    view! {
        <Show when=move || { n.get() > 1 }>
            <div class="bulk" role="toolbar" aria-label=t!("Selected files")>
                <b>{move || tn!(n.get(), "{n} selected", "{n} selected")}</b>
                <button class="btn" on:click=retry title=t!("Repair the selected files again")>
                    {icon(icons::RETRY, "")}{t!("Retry")}</button>
                <button class="btn" on:click=retry_clip
                    title=t!("Choose a healthy clip from the same camera and repair the selected files with it")>
                    {icon(icons::CAM, "")}{t!("Retry with a clip")}</button>
                <button class="btn" on:click=reveal>{icon(icons::REVEAL, "")}{tr(cfg.reveal_label)}</button>
                <button class="btn" on:click=move_them disabled=move || !still()
                    title=t!("Move the damaged ones of the selected files out of the folder")>
                    {icon(icons::AWAY, "")}{t!("Move damaged…")}</button>
                <button class="btn" on:click=export title=t!("Save a report of the selected files (CSV)")>
                    {icon(icons::DOWN, "")}{t!("Export selection")}</button>
                <button class="xb" title=t!("Clear the selection (Esc)") aria-label=t!("Clear the selection (Esc)")
                    on:click=move |_| store.picked.set(Default::default())>{icon(icons::X, "")}</button>
            </div>
        </Show>
    }
}
