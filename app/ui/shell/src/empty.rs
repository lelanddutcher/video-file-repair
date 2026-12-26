//! The empty states: the first screen (the drop card, with "Choose folder…" and "Choose
//! files…", and three steps that say how it works), and [`NoMatch`], shown in the list when
//! a filter hides every file.

use job_protocol::i18n::tr;
use job_protocol::t;
use leptos::prelude::*;

use crate::Derived;
use crate::config::AppConfig;
use crate::icons::{self, icon};
use crate::store::Store;
use crate::tauri;

#[derive(serde::Serialize)]
struct Choose {
    folders: bool,
}

#[component]
pub fn Empty() -> impl IntoView {
    let cfg = expect_context::<AppConfig>();
    // The faint strips behind the card: (left margin %, width %).
    let ghosts = [
        (10, 70),
        (18, 90),
        (6, 56),
        (24, 80),
        (12, 74),
        (30, 60),
        (8, 66),
    ]
    .into_iter()
    .map(|(ml, w)| view! { <div style=format!("--ml:{ml}%;--w:{w}%")></div> })
    .collect_view();
    view! {
        <div class="empty" role="main">
            <div class="ghost">{ghosts}</div>
            <div class="dz">
                <img class="mark" src=cfg.icon alt=""/>
                <h1>{tr(cfg.drop_title)}</h1>
                <div class="tg2">{tr(cfg.drop_line)}</div>
                <div class="film"><div class="tr a"></div><div class="ctr">{icon(icons::DOWN, "")}{t!("Drop here")}</div><div class="tr b"></div></div>
                <div class="btns">
                    <button class="btn pri lg" on:click=move |_| tauri::fire("job_choose", Choose { folders: true })>{t!("Choose folder…")}</button>
                    <button class="btn lg" on:click=move |_| tauri::fire("job_choose", Choose { folders: false })>{t!("Choose files…")}</button>
                </div>
                <div class="bad">
                    <span>{icon(icons::SHIELD, "")}{t!("Originals untouched")}</span>
                    <span>{icon(icons::LOCK, "")}{t!("Nothing uploaded")}</span>
                </div>
                <p class="advp">{t!("Lost or damaged a recording?")}" "<crate::advice::Link/></p>
                <p class="advp">{t!("Videos that nobody may see?")}" "<crate::agent::Link/></p>
            </div>
            <ol class="how" aria-label=t!("How it works")>
                <li><b>{t!("Drop the folder")}</b><span>{t!("A card, a folder or single files. Nothing is changed and nothing leaves this computer.")}</span></li>
                <li><b>{t!("Repair")}</b><span>{t!("Every method that applies is tried. The best result is kept as a new file.")}</span></li>
                <li><b>{t!("See what was lost")}</b><span>{t!("Each file shows what came back and marks what could not be read.")}</span></li>
            </ol>
        </div>
    }
}

/// Shown over the list when the job has files but the filters hide all of them.
#[component]
pub fn NoMatch() -> impl IntoView {
    let store = expect_context::<Store>();
    let d = expect_context::<Derived>();
    let none = move || d.layout.with(|l| l.rows.is_empty()) && d.counts.with(|c| c.all > 0);
    let clear = move |_| {
        store.status_filter.set(None);
        store.query.set(String::new());
        store.camera_filter.set(None);
        store.folder_filter.set(None);
    };
    move || {
        none().then(|| {
            view! {
                <div class="nomatch" role="status">
                    {icon(icons::LIST, "")}
                    <b>{t!("No files match")}</b>
                    <span>{t!("The filters hide every file in this job.")}</span>
                    <button class="btn" on:click=clear>{t!("Clear filters")}</button>
                </div>
            }
        })
    }
}
