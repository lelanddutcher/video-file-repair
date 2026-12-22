//! A camera group's healthy-clip slot ("well"): in each group header of both views and in the
//! one-file hero.
//!
//! The slot shows, in turn: the search at work ("Looking for a healthy clip…"); the clip it
//! found, with **Use** (one click) and **Change…**; or how many files wait and **Choose…**. A
//! clip dropped on the slot is checked by the back-end (`job_use_clip`): it is used when it
//! fits, else the slot says why not in a few words. Once a clip is used, the group's files are
//! read again with it and, after a repair has run, repaired again ("Retry with a clip").

use job_protocol::i18n::message;
use job_protocol::{ClipCheck, ClipSlot, t, tf, tn};
use leptos::prelude::*;

use crate::icons::{self, icon};
use crate::store::Store;
use crate::tauri;

#[derive(serde::Serialize)]
struct CameraArg {
    camera: String,
}

#[derive(serde::Serialize)]
struct UseArg {
    camera: String,
    path: String,
}

fn file_name(p: &str) -> String {
    p.rsplit(['/', '\\']).next().unwrap_or(p).to_string()
}

/// The camera group of the clip slot under a point of the page, if any.
pub fn camera_at(at: Option<(f64, f64)>) -> Option<String> {
    let (x, y) = at?;
    let doc = web_sys::window()?.document()?;
    let el = doc.element_from_point(x as f32, y as f32)?;
    let well = el.closest("[data-camera]").ok()??;
    well.get_attribute("data-camera")
}

/// Checks a clip for a group and uses it when it fits; says the result.
pub fn use_clip(store: Store, camera: String, path: String) {
    let name = file_name(&path);
    store.say(tf!("Checking {name}…", name = name), true);
    leptos::task::spawn_local(async move {
        let r: Result<ClipCheck, String> =
            tauri::invoke("job_use_clip", &UseArg { camera, path }).await;
        match r {
            Ok(c) if c.ok => store.say(
                tf!("Using {name}: {why}", name = name, why = message(&c.why)),
                true,
            ),
            Ok(c) => store.say(
                tf!(
                    "{name} does not fit: {why}",
                    name = name,
                    why = message(&c.why)
                ),
                false,
            ),
            Err(e) => store.say(message(&e), false),
        }
    });
}

/// Opens "Choose a healthy clip" for a group; says the result of the check.
pub fn choose_clip(store: Store, camera: String) {
    leptos::task::spawn_local(async move {
        let r: Result<Option<ClipCheck>, String> =
            tauri::invoke("job_choose_clip", &CameraArg { camera }).await;
        match r {
            Ok(Some(c)) if c.ok => store.say(tf!("Clip used: {why}", why = message(&c.why)), true),
            Ok(Some(c)) => store.say(
                tf!("That clip does not fit: {why}", why = message(&c.why)),
                false,
            ),
            Ok(None) => {}
            Err(e) => store.say(message(&e), false),
        }
    });
}

/// The slot of one camera group. `waiting`: files of the group that need a clip.
#[component]
pub fn ClipWell(camera: String, waiting: usize) -> impl IntoView {
    let store = expect_context::<Store>();
    let key = camera.clone();
    let slot: Memo<Option<ClipSlot>> = Memo::new(move |_| {
        store
            .job
            .with(|j| j.clips.iter().find(|c| c.camera == key).cloned())
    });
    let cam = camera.clone();
    let hot = move || store.drop_target.get().as_deref() == Some(cam.as_str());
    let body = move || {
        let s = slot.get().unwrap_or_default();
        let camera = s.camera.clone();
        let choose = {
            let camera = camera.clone();
            move |ev: web_sys::MouseEvent| {
                ev.stop_propagation();
                choose_clip(store, camera.clone());
            }
        };
        let refused = s.refused.clone().map(|r| {
            view! { <div class="wr" title=r.clone()>{icon(icons::INFO, "")}{tf!("Not used: {why}", why = message(&r))}</div> }
        });
        if let Some(c) = s.clip.clone() {
            return view! {
                <div class="wl">{icon(icons::FULL, "")}{t!("Healthy clip")}</div>
                <span class="nm2" title=c.clone()>{file_name(&c)}</span>
                <button class="alt" on:click=choose>{t!("Change…")}</button>
                {refused}
            }
            .into_any();
        }
        if s.searching {
            return view! {
                <div class="wl">{icon(icons::ACTIVE, "spin")}{t!("Looking for a healthy clip…")}</div>
                <div class="slot">{t!("or drop one here")}</div>
                <button class="alt" on:click=choose>{t!("Choose…")}</button>
            }
            .into_any();
        }
        let head = match (waiting, s.helps) {
            (n, _) if n > 0 => tn!(n, "{n} needs a healthy clip", "{n} need a healthy clip"),
            (_, h) => tn!(
                h as usize,
                "{n} file: a healthy clip helps",
                "{n} files: a healthy clip helps"
            ),
        };
        match s.suggested.clone() {
            Some(path) => {
                let why = message(&s.found_why.clone().unwrap_or_default());
                let camera2 = camera.clone();
                let p2 = path.clone();
                view! {
                    <div class="wl">{icon(icons::NEEDS, "")}{head}</div>
                    <span class="found" title=format!("{path}\n{why}")>{t!("Found:")}" "<b>{file_name(&path)}</b></span>
                    <button class="go" title=why.clone()
                        on:click=move |ev| {
                            ev.stop_propagation();
                            #[derive(serde::Serialize)]
                            struct ClipArgs { camera: String, clip: Option<String> }
                            tauri::fire("job_set_clip", ClipArgs { camera: camera2.clone(), clip: Some(p2.clone()) });
                        }>
                        {icon(icons::PLUS, "")}{t!("Use")}</button>
                    <button class="alt" on:click=choose>{t!("Change…")}</button>
                    {refused}
                }
                .into_any()
            }
            None => {
                let checked = s.checked;
                let note = if checked > 0 {
                    tn!(
                        checked as usize,
                        "the {n} clip nearby does not fit · drop one here",
                        "none of {n} clips nearby fits · drop one here"
                    )
                } else {
                    t!("drop a clip from the same camera here").to_string()
                };
                view! {
                    <div class="wl">{icon(icons::NEEDS, "")}{head}</div>
                    <div class="slot">{note}</div>
                    <button class="alt" on:click=choose>{t!("Choose…")}</button>
                    {refused}
                }
                .into_any()
            }
        }
    };
    view! {
        <div class="well" class:ok=move || slot.with(|s| s.as_ref().is_some_and(|s| s.clip.is_some()))
            class:hot=hot attr:data-camera=camera.clone()
            on:click=|ev: web_sys::MouseEvent| ev.stop_propagation()>
            {body}
        </div>
    }
}
