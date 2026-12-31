//! "Report this": shows a public report about one file, copies it, and opens the issue form.
//!
//! The back-end builds the text from a list of safe facts (`app/src-tauri/src/job/report.rs`).
//! This window shows all of it. Nothing is sent: the browser opens an empty form, and the person
//! pastes the text and posts it, or does not.

use job_protocol::i18n::message;
use job_protocol::{FileId, ReportText, Status, t};
use leptos::prelude::*;

use crate::dialog;
use crate::icons::{self, icon};
use crate::store::Store;
use crate::tauri;

#[derive(serde::Serialize)]
struct Ask {
    id: FileId,
    camera: bool,
}

#[derive(serde::Serialize)]
struct Form {
    form: String,
}

/// Results worth a report: a file that failed, came back only in part, or was turned down.
pub(crate) fn wanted(st: Status) -> bool {
    matches!(
        st,
        Status::Failed | Status::Partly | Status::Unsupported | Status::Empty
    )
}

/// The button that opens the window.
#[component]
pub fn Button(id: FileId) -> impl IntoView {
    let store = expect_context::<Store>();
    view! {
        <button class="btn rep" title=t!("Make a report without names, places or dates")
            on:click=move |_| store.report.set(Some(id))>{icon(icons::FLAG, "")}{t!("Report this…")}</button>
    }
}

pub(crate) async fn copy(text: String) -> bool {
    let Some(w) = web_sys::window() else {
        return false;
    };
    let done = w.navigator().clipboard().write_text(&text);
    wasm_bindgen_futures::JsFuture::from(done).await.is_ok()
}

#[component]
pub fn Sheet(id: FileId) -> impl IntoView {
    let store = expect_context::<Store>();
    let camera = RwSignal::new(true);
    let report: RwSignal<Option<Result<ReportText, String>>> = RwSignal::new(None);
    let copied: RwSignal<Option<bool>> = RwSignal::new(None);
    Effect::new(move |_| {
        let ask = Ask {
            id,
            camera: camera.get(),
        };
        copied.set(None);
        leptos::task::spawn_local(async move {
            let wants = ask.camera;
            let r = tauri::invoke::<_, ReportText>("file_report", &ask).await;
            // The window may be closed, or the box changed again, by now.
            if camera.try_get_untracked() == Some(wants) {
                report.set(Some(r));
            }
        });
    });
    let close = move || store.report.set(None);
    let text = move || match report.get() {
        None => t!("Looking at the file…").to_string(),
        Some(Ok(r)) => r.text,
        Some(Err(e)) => message(&e),
    };
    let ready = move || matches!(report.get(), Some(Ok(_)));
    let act = move |open: bool| {
        let Some(Ok(r)) = report.get_untracked() else {
            return;
        };
        leptos::task::spawn_local(async move {
            let ok = copy(r.text).await;
            if copied.try_set(Some(ok)).is_none() && open {
                tauri::fire("open_report_form", Form { form: r.form });
            }
        });
    };
    let news = move || match copied.get() {
        None => "",
        Some(true) => t!("Copied. Paste it into the form in your browser."),
        Some(false) => t!("Could not copy. Select the text and copy it yourself."),
    };
    view! {
        <dialog::Dialog title_id="report-title" class="sheet report" on_close=move |_| close()>
            <div class="shh">
                <h2 id="report-title">{t!("Report this")}</h2>
                <button class="xb" aria-label=t!("Close") title=t!("Close (Esc)")
                    on:click=move |_| close()>{icon(icons::X, "")}</button>
            </div>
            <p>{t!("Your report helps FootageFix repair more files. This is all of it, in English. FootageFix sends nothing: you paste the text into a public form on GitHub.")}</p>
            <p class="safe">{icon(icons::LOCK, "")}{t!("Left out: file and folder names, dates, places, serial numbers, picture and sound.")}</p>
            <pre tabindex="0" aria-label=t!("The report") aria-busy=move || (!ready()).to_string()>{text}</pre>
            <label class="chk"><input type="checkbox" prop:checked=move || camera.get()
                on:change=move |ev| camera.set(event_target_checked(&ev))/>
                <span>{t!("Say which camera made it")}</span></label>
            <div class="advb">
                <span class="news" role="status">{news}</span>
                <button class="btn" disabled=move || !ready() on:click=move |_| act(false)>{t!("Copy")}</button>
                <button class="btn pri" disabled=move || !ready() on:click=move |_| act(true)>{icon(icons::REVEAL, "")}{t!("Copy and open the form")}</button>
            </div>
        </dialog::Dialog>
    }
}
