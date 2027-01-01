//! "Share camera settings": shows the camera profile of a healthy file, copies it, and opens the
//! issue form.
//!
//! The back-end builds the text from a list of settings (`footagefix_core::share`). This window
//! shows all of it. Nothing is sent: the browser opens an empty form, and the person pastes the text
//! and posts it, or does not.

use job_protocol::i18n::message;
use job_protocol::{FileId, ProfileText, t, tf};
use leptos::prelude::*;

use crate::dialog;
use crate::icons::{self, icon};
use crate::report::copy;
use crate::store::Store;
use crate::tauri;

#[derive(serde::Serialize)]
struct Ask {
    id: FileId,
}

#[derive(serde::Serialize)]
struct Form {
    form: String,
}

/// The button that opens the window.
#[component]
pub fn Button(id: FileId) -> impl IntoView {
    let store = expect_context::<Store>();
    view! {
        <button class="btn shr" title=t!("Help FootageFix repair files from this camera, without sending your video")
            on:click=move |_| store.sharing.set(Some(id))>{icon(icons::CAM, "")}{t!("Share camera settings…")}</button>
    }
}

#[component]
pub fn Sheet(id: FileId) -> impl IntoView {
    let store = expect_context::<Store>();
    let profile: RwSignal<Option<Result<ProfileText, String>>> = RwSignal::new(None);
    let copied: RwSignal<Option<bool>> = RwSignal::new(None);
    leptos::task::spawn_local(async move {
        let r = tauri::invoke::<_, ProfileText>("file_profile", &Ask { id }).await;
        // The window may be closed by now.
        let _ = profile.try_set(Some(r));
    });
    let close = move || store.sharing.set(None);
    let text = move || match profile.get() {
        None => t!("Looking at the file…").to_string(),
        Some(Ok(p)) => p.text,
        Some(Err(e)) => message(&e),
    };
    let ready = move || matches!(profile.get(), Some(Ok(_)));
    // What the person should know before sending it, the most important first.
    let hint = move || {
        let p = profile.get()?.ok()?;
        if p.known {
            Some(t!("FootageFix already has these settings, so there is no need to send them. Thank you!").to_string())
        } else if let Some(app) = p.exported_with {
            Some(tf!(
                "{app} seems to have written this file. Please use a file straight from the camera.",
                app = message(&app)
            ))
        } else if p.unnamed {
            Some(
                t!("The file does not name its camera. Write the camera's name in the form.")
                    .to_string(),
            )
        } else {
            None
        }
    };
    let act = move |open: bool| {
        let Some(Ok(p)) = profile.get_untracked() else {
            return;
        };
        leptos::task::spawn_local(async move {
            let ok = copy(p.text).await;
            if copied.try_set(Some(ok)).is_none() && open {
                tauri::fire("open_report_form", Form { form: p.form });
            }
        });
    };
    let news = move || match copied.get() {
        None => "",
        Some(true) => t!("Copied. Paste it into the form in your browser."),
        Some(false) => t!("Could not copy. Select the text and copy it yourself."),
    };
    view! {
        <dialog::Dialog title_id="share-title" class="sheet report" on_close=move |_| close()>
            <div class="shh">
                <h2 id="share-title">{t!("Share camera settings")}</h2>
                <button class="xb" aria-label=t!("Close") title=t!("Close (Esc)")
                    on:click=move |_| close()>{icon(icons::X, "")}</button>
            </div>
            <p>{t!("With these settings, FootageFix can repair broken files from this camera when no healthy clip is left. This is all of it, in English. FootageFix sends nothing: you paste the text into a public form on GitHub.")}</p>
            <p class="safe">{icon(icons::LOCK, "")}{t!("Left out: file and folder names, dates, places, serial numbers, picture and sound.")}</p>
            <p class="safe">{icon(icons::INFO, "")}{t!("Check the lines “make” and “model”. They come from the file. If they say more than the camera's name, change them after you paste.")}</p>
            <div role="status">{move || hint().map(|h| view! { <p class="safe">{icon(icons::INFO, "")}{h}</p> })}</div>
            <pre tabindex="0" aria-label=t!("The camera settings") aria-busy=move || (!ready()).to_string()>{text}</pre>
            <div class="advb">
                <span class="news" role="status">{news}</span>
                <button class="btn" disabled=move || !ready() on:click=move |_| act(false)>{t!("Copy")}</button>
                <button class="btn pri" disabled=move || !ready() on:click=move |_| act(true)>{icon(icons::REVEAL, "")}{t!("Copy and open the form")}</button>
            </div>
        </dialog::Dialog>
    }
}
