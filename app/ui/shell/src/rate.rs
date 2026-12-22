//! "Which frame rate did you film at?" (`job/rates.rs` in the back-end): a question in place of
//! a silent guess, at a repaired file whose frame lengths did not survive.

use job_protocol::i18n::{message, number, tr};
use job_protocol::{FileId, RateQuestion, key, t, tf};
use leptos::prelude::*;

use crate::tauri;

#[derive(serde::Serialize)]
struct Action {
    id: FileId,
    action: String,
}

/// "29.97", "25", in the current language.
fn fps_text(fps: f64) -> String {
    let s = format!("{fps:.2}");
    number(s.trim_end_matches('0').trim_end_matches('.'))
}

#[component]
pub fn Ask(id: FileId, q: RateQuestion) -> impl IntoView {
    let title = if q.chosen {
        key!("You chose the frame rate. Is the sound in step now?")
    } else {
        key!("Which frame rate did you film at?")
    };
    let hint = if q.chosen {
        t!("Another rate makes another new file. The files you have stay.")
    } else {
        t!(
            "If the sound drifts away from the picture, choose the rate. FootageFix makes a new file with it and keeps this one."
        )
    };
    let reasons = q
        .choices
        .iter()
        .filter_map(|c| {
            let why = message(c.why.as_ref()?);
            Some(view! { <li><b>{fps_text(c.fps)}</b>" "{why}</li> })
        })
        .collect_view();
    let any = q.choices.iter().any(|c| c.why.is_some());
    let buttons = q
        .choices
        .into_iter()
        .map(|c| {
            let fps = fps_text(c.fps);
            let label = if c.now {
                tf!("{fps} frames per second, used now", fps = fps)
            } else {
                tf!("Repair again at {fps} frames per second", fps = fps)
            };
            let action = c.action;
            view! {
                <button class="rate" class:now=c.now class:likely=c.why.is_some() disabled=c.now
                    title=label.clone() aria-label=label
                    on:click=move |_| tauri::fire("job_action", Action { id, action: action.clone() })>
                    {fps}{c.now.then(|| view! { <small>{t!("now")}</small> })}</button>
            }
        })
        .collect_view();
    view! {
        <div class="rates" role="group" aria-label=tr(title)>
            <b>{tr(title)}</b>
            {any.then(|| view! { <ul>{reasons}</ul> })}
            <div class="rbs">{buttons}<span>{t!("frames per second")}</span></div>
            <p>{hint}</p>
        </div>
    }
}
