//! The empty state: the drop card, with "Choose folder" and "Choose files".

use leptos::prelude::*;

use crate::config::AppConfig;
use crate::icons::{self, icon};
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
        <div class="empty">
            <div class="ghost">{ghosts}</div>
            <div class="dz">
                <img class="mark" src=cfg.icon alt=""/>
                <h1>{cfg.drop_title}</h1>
                <div class="tg2">{cfg.drop_line}</div>
                <div class="film"><div class="tr a"></div><div class="ctr">{icon(icons::DOWN, "")}"Drop here"</div><div class="tr b"></div></div>
                <div class="btns">
                    <button class="btn pri lg" on:click=move |_| tauri::fire("job_choose", Choose { folders: true })>"Choose folder"</button>
                    <button class="btn lg" on:click=move |_| tauri::fire("job_choose", Choose { folders: false })>"Choose files"</button>
                </div>
                <div class="bad">
                    <span>{icon(icons::SHIELD, "")}"Originals untouched"</span>
                    <span>{icon(icons::LOCK, "")}"Nothing uploaded"</span>
                </div>
            </div>
        </div>
    }
}
