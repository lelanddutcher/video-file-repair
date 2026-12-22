//! "What to do right now": calm first aid for a recording that is lost or damaged.
//!
//! The person can make things worse in the first minutes: by recording on the card, formatting
//! it, or letting a camera "repair" it. The advice stands where it matters and nowhere else:
//!
//! - [`Link`] on the first screen;
//! - [`CardNotice`] over a job whose files are on a memory card (it can be hidden);
//! - [`Block`] at a file that could not be repaired, or that holds no recording;
//! - [`Sheet`], the whole list, behind each of them and in the Help menu.
//!
//! The user guide has the same steps with more detail (`docs/user/guide.md`).

use job_protocol::t;
use leptos::prelude::*;

use crate::dialog;
use crate::icons::{self, icon};
use crate::store::Store;
use crate::tauri;

/// A page of the user guide that the back-end can open in the browser.
#[derive(serde::Serialize)]
struct Page {
    page: &'static str,
}

/// The button that opens the whole list.
#[component]
pub fn Link() -> impl IntoView {
    let store = expect_context::<Store>();
    view! {
        <button class="advl" on:click=move |_| store.advice_open.set(true)>{t!("What to do right now")}</button>
    }
}

/// One line over a job on a memory card, until it is hidden or the repairs are done (then the
/// line that says where the files went stands there).
#[component]
pub fn CardNotice() -> impl IntoView {
    let store = expect_context::<Store>();
    let shown = move || {
        store.job.with(|j| j.on_card)
            && store.phase() != job_protocol::Phase::Done
            && !store.card_notice_hidden.get()
    };
    view! {
        <Show when=shown>
            <div class="notice card" role="status">{icon(icons::INFO, "")}
                <span>{t!("These files are on a memory card. Copy it first, and don't record on it or format it.")}</span>
                <Link/>
                <button class="x" title=t!("Hide") aria-label=t!("Hide this notice")
                    on:click=move |_| store.card_notice_hidden.set(true)>{icon(icons::X, "")}</button>
            </div>
        </Show>
    }
}

/// The advice at one file: `empty` when the file holds no recording, else it failed.
#[component]
pub fn Block(empty: bool) -> impl IntoView {
    let text = if empty {
        t!(
            "This file holds no video, but the recording may still be on the card. Don't record on the card or format it."
        )
    } else {
        t!(
            "Keep the original file. If it came from a memory card, don't record on the card or format it yet."
        )
    };
    view! {
        <div class="adv">{icon(icons::SHIELD, "")}<div><p>{text}</p><Link/></div></div>
    }
}

/// The whole list, in a window over the page.
#[component]
pub fn Sheet() -> impl IntoView {
    let store = expect_context::<Store>();
    let close = move || store.advice_open.set(false);
    view! {
        <dialog::Dialog title_id="advice-title" class="sheet advice" on_close=move |_| close()>
            <div class="shh">
                <h2 id="advice-title">{t!("What to do right now")}</h2>
                <button class="xb" aria-label=t!("Close") title=t!("Close (Esc)")
                    on:click=move |_| close()>{icon(icons::X, "")}</button>
            </div>
            <ol>
                <li><b>{t!("Stop using the card")}</b>
                    <span>{t!("Don't record on it. A new video can take the place of the lost one.")}</span></li>
                <li><b>{t!("Don't format it or “repair” it")}</b>
                    <span>{t!("If the camera or the computer offers that, say no.")}</span></li>
                <li><b>{t!("Copy the whole card")}</b>
                    <span>{t!("Copy it to your computer and repair the copy. Keep the card as it is until you have your video.")}</span></li>
            </ol>
            <section aria-labelledby="advice-zero">
                <h3 id="advice-zero">{t!("If a file shows 0 bytes")}</h3>
                <p>{t!("The file is empty, so there is nothing in it to repair. The video may still exist:")}</p>
                <ul>
                    <li>{t!("On your computer, a copy may have failed. Look for the original on the card or the phone and copy it again.")}</li>
                    <li>{t!("On the card, the video can be there without its file. A normal copy leaves it out. Make an image of the card (a copy of every part of it) and search the image. The guide shows how.")}</li>
                </ul>
            </section>
            <p class="note">{t!("If you can never film it again, ask a data recovery company before you try more tools.")}</p>
            <div class="advb">
                <button class="btn" on:click=move |_| tauri::fire("open_page", Page { page: "rescue" })>{icon(icons::REVEAL, "")}{t!("Open the guide")}</button>
                <button class="btn pri" on:click=move |_| close()>{t!("Done")}</button>
            </div>
        </dialog::Dialog>
    }
}
