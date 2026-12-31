//! "Move damaged files": the window that asks which files go and where to, shows the move, and then
//! lists every file with both places and a button that puts them back.
//!
//! The back-end does the work (`app/src-tauri/src/job/moving.rs`). The window asks it for a plan
//! again after each choice, so the numbers and warnings are what will happen. It opens from the Job
//! menu, the footer, the bar for several files, and [`Notice`].

use job_protocol::i18n::{message, tr};
use job_protocol::{
    FileId, MoveAsk, MoveGroup, MoveKind, MovePlan, MoveReport, MovedFile, t, tf, tn,
};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::dialog;
use crate::icons::{self, icon};
use crate::model;
use crate::store::Store;
use crate::{Derived, tauri};

/// Files listed by name; the record in the folder has them all.
const LISTED: usize = 300;

/// What the window opens on.
#[derive(Clone, Debug, PartialEq)]
pub enum Open {
    /// The choice, for these files or for the whole job.
    Ask(Option<Vec<FileId>>),
    /// The files that were moved.
    List,
}

#[derive(serde::Serialize)]
struct Ask {
    ask: MoveAsk,
}

#[derive(serde::Serialize)]
struct Ids {
    ids: Option<Vec<FileId>>,
}

#[derive(serde::Serialize)]
struct Path {
    path: String,
}

fn title(k: MoveKind) -> (&'static str, &'static str) {
    match k {
        MoveKind::Repaired => (
            t!("Originals of recovered files"),
            t!("The repaired files stay in the folder."),
        ),
        MoveKind::Partly => (
            t!("Originals of partly recovered files"),
            t!("The repaired files stay in the folder."),
        ),
        MoveKind::Failed => (
            t!("Files that could not be repaired"),
            t!("FootageFix tried, and the repair failed."),
        ),
        MoveKind::Empty => (
            t!("Empty files"),
            t!("Nothing was recorded in them, so there is nothing to repair."),
        ),
        MoveKind::Open => (
            t!("Damaged files that are not repaired yet"),
            t!("You can still repair them after the move."),
        ),
        MoveKind::Unsupported => (
            t!("Files FootageFix does not support"),
            t!("FootageFix cannot tell whether these are damaged. Some may be fine."),
        ),
    }
}

/// The last name of a path.
fn last(p: &str) -> &str {
    p.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or(p)
}

/// The path without its last name.
fn above(p: &str) -> &str {
    p.rfind(['/', '\\']).map_or("", |i| &p[..i])
}

/// The button in the footer, while finished files can still go.
#[component]
pub fn Button() -> impl IntoView {
    let store = expect_context::<Store>();
    let d = expect_context::<Derived>();
    view! {
        <Show when=move || d.counts.with(|c| c.movable > 0)>
            <button class="btn away" title=t!("Move the damaged originals out of the folder, so it holds only good clips")
                on:click=move |_| store.move_open.set(Some(Open::Ask(None)))>{icon(icons::AWAY, "")}{t!("Move damaged…")}</button>
        </Show>
    }
}

/// One line over the job while some of its files are in another folder.
#[component]
pub fn Notice() -> impl IntoView {
    let store = expect_context::<Store>();
    let d = expect_context::<Derived>();
    let folders = Memo::new(move |_| store.job.with(|j| j.moved_to.clone()));
    let text = move || {
        let n = d.counts.with(|c| c.moved);
        folders.with(|f| match f.as_slice() {
            [one] => tn!(
                n,
                "{n} file was moved to “{folder}”.",
                "{n} files were moved to “{folder}”.",
                folder = last(one)
            ),
            many => tn!(
                many.len(),
                "Moved files are in {n} folder.",
                "Moved files are in {n} folders."
            ),
        })
    };
    view! {
        <Show when=move || !folders.with(|f| f.is_empty()) && !store.moved_notice_hidden.get()>
            <div class="notice" role="status">{icon(icons::AWAY, "")}<span>{text}</span>
                <button class="btn" on:click=move |_| store.move_open.set(Some(Open::List))>{t!("Show or put back…")}</button>
                <button class="x" title=t!("Hide") aria-label=t!("Hide this notice")
                    on:click=move |_| store.moved_notice_hidden.set(true)>{icon(icons::X, "")}</button>
            </div>
        </Show>
    }
}

/// The window's three faces.
#[derive(Clone, Copy, PartialEq)]
enum Face {
    Ask,
    Work,
    List,
}

#[component]
pub fn Sheet(open: Open) -> impl IntoView {
    let store = expect_context::<Store>();
    let ids = StoredValue::new(match &open {
        Open::Ask(ids) => ids.clone(),
        Open::List => None,
    });
    let list = RwSignal::new(open == Open::List);
    let working = Memo::new(move |_| store.job.with(|j| j.moving.is_some()));
    // Asked to move, and the back-end has not said yet that it does.
    let sent = RwSignal::new(false);
    let face = Memo::new(move |_| {
        if working.get() || sent.get() {
            Face::Work
        } else if list.get() {
            Face::List
        } else {
            Face::Ask
        }
    });
    // What the last move did: into the folder, or back.
    let report: RwSignal<Option<(bool, MoveReport)>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let close = move || store.move_open.set(None);

    // Runs a move. The window can be closed meanwhile: then a line at the bottom says how it ended.
    let run = move |back: bool, ask: Option<MoveAsk>| {
        sent.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            let r: Result<MoveReport, String> = match ask {
                Some(ask) => tauri::invoke("job_move", &Ask { ask }).await,
                None => tauri::invoke("job_put_back", &Ids { ids: None }).await,
            };
            if let Ok(r) = &r {
                store.moved_notice_hidden.set(false);
                store.picked.set(Default::default());
                let text = said(back, r.moved as usize);
                if sent.is_disposed() {
                    store.say(text, r.stayed.is_empty());
                } else {
                    store.live.set(text);
                }
            }
            if sent.is_disposed() {
                return;
            }
            match r {
                Ok(r) => {
                    report.set(Some((back, r)));
                    list.set(true);
                }
                Err(e) => error.set(Some(message(&e))),
            }
            sent.set(false);
        });
    };

    let heading = move || match face.get() {
        Face::Work if store.job.with(|j| j.moving.is_some_and(|m| m.back)) => {
            t!("Putting files back")
        }
        Face::Work => t!("Moving files"),
        Face::List => t!("Moved files"),
        Face::Ask => t!("Move damaged files"),
    };
    view! {
        <dialog::Dialog title_id="move-title" class="sheet move" on_close=move |_| close()>
            <div class="shh">
                <h2 id="move-title">{heading}</h2>
                <button class="xb" aria-label=t!("Close") title=t!("Close (Esc)")
                    on:click=move |_| close()>{icon(icons::X, "")}</button>
            </div>
            {move || error.get().map(|e| view! { <p class="err" role="alert">{e}</p> })}
            {move || match face.get() {
                Face::Ask => view! { <Choose ids=ids.get_value() list=list run=move |a| run(false, Some(a))/> }.into_any(),
                Face::Work => view! { <Work/> }.into_any(),
                Face::List => view! { <List report=report back=move || run(true, None)/> }.into_any(),
            }}
        </dialog::Dialog>
    }
}

/// "12 files moved." or "12 files are back where they were."
fn said(back: bool, n: usize) -> String {
    if back {
        tn!(
            n,
            "{n} file is back where it was.",
            "{n} files are back where they were."
        )
    } else {
        tn!(n, "{n} file moved.", "{n} files moved.")
    }
}

#[component]
fn Work() -> impl IntoView {
    let store = expect_context::<Store>();
    let at = move || store.job.with(|j| j.moving.unwrap_or_default());
    let pct = move || (at().fraction * 100.0).floor().to_string();
    let stopping = RwSignal::new(false);
    view! {
        <div class="prog">
            <div class="pb" role="progressbar" aria-labelledby="move-title" aria-valuemin="0" aria-valuemax="100"
                aria-valuenow=pct><i style=move || format!("width:{}%", at().fraction * 100.0)></i></div>
            <span class="pn">{move || at().done}" "<span>{move || format!("/ {}", at().total)}</span></span>
        </div>
        <p>{t!("You can close this window. The files that have not moved yet stay where they are when you press Stop.")}</p>
        <div class="advb">
            <button class="btn" disabled=move || stopping.get() on:click=move |_| {
                stopping.set(true);
                tauri::fire("job_move_stop", tauri::NoArgs {});
            }>{icon(icons::STOP, "")}{t!("Stop")}</button>
        </div>
    }
}

#[component]
fn Choose(
    ids: Option<Vec<FileId>>,
    list: RwSignal<bool>,
    #[prop(into)] run: Callback<MoveAsk>,
) -> impl IntoView {
    let store = expect_context::<Store>();
    // Files a person picked one by one are wanted, whether they were repaired or not. A file nobody
    // can judge still needs its own yes.
    let picked = ids.is_some();
    let usual: Vec<MoveKind> = MoveKind::ALL
        .into_iter()
        .filter(|k| k.usual() || (picked && *k == MoveKind::Open))
        .collect();
    let ask = RwSignal::new(MoveAsk {
        kinds: usual,
        ids,
        folder: None,
    });
    let plan: RwSignal<Option<MovePlan>> = RwSignal::new(None);
    // The plan belongs to the choices on the page.
    let fresh = RwSignal::new(false);
    Effect::new(move |_| {
        let a = ask.get();
        fresh.set(false);
        leptos::task::spawn_local(async move {
            let p: Result<MovePlan, String> =
                tauri::invoke("job_move_plan", &Ask { ask: a.clone() }).await;
            if ask.try_with_untracked(|now| *now == a) == Some(true) {
                plan.set(Some(p.unwrap_or_else(|e| MovePlan {
                    problem: Some(e),
                    ..MovePlan::default()
                })));
                fresh.set(true);
            }
        });
    });
    let choose = move |_| {
        leptos::task::spawn_local(async move {
            let f: Option<String> = tauri::invoke("job_move_folder", &tauri::NoArgs {})
                .await
                .unwrap_or(None);
            if f.is_some() {
                let _ = ask.try_update(|a| a.folder = f);
            }
        });
    };
    let row = move |g: MoveGroup| {
        let (name, hint) = title(g.kind);
        let on = move || ask.with(|a| a.kinds.contains(&g.kind));
        view! {
            <label class="chk"><input type="checkbox" prop:checked=on on:change=move |ev| {
                let yes = event_target_checked(&ev);
                ask.update(|a| {
                    a.kinds.retain(|k| *k != g.kind);
                    if yes {
                        a.kinds.push(g.kind);
                    }
                });
            }/>
            <span class="mkind">{name}<small>{hint}</small></span>
            <span class="mn">{model::thousands(g.files as usize)}<small>{model::size_text(g.bytes)}</small></span></label>
        }
    };
    let groups = Memo::new(move |_| plan.with(|p| p.as_ref().map(|p| p.groups.clone())));
    let kinds = move || match groups.get() {
        None => view! { <p>{t!("Looking at the files…")}</p> }.into_any(),
        Some(g) if g.is_empty() => {
            view! { <p>{t!("There are no damaged files to move here.")}</p> }.into_any()
        }
        Some(g) => g.into_iter().map(row).collect_view().into_any(),
    };
    let some = move || groups.with(|g| g.as_ref().is_some_and(|g| !g.is_empty()));
    let place = move || {
        let folders = plan.with(|p| p.as_ref().map(|p| p.folders.clone()).unwrap_or_default());
        let many = folders.len();
        folders
            .into_iter()
            .take(3)
            .map(|f| view! { <code>{f}</code> })
            .chain((many > 3).then(|| view! { <code>{format!("+ {}", many - 3)}</code> }))
            .collect_view()
    };
    let notes = move || {
        plan.with(|p| {
            let p = p.as_ref()?;
            let n = |ic, text: String| view! { <li>{icon(ic, "")}<span>{text}</span></li> };
            let mut all = Vec::new();
            if p.copies > 0 {
                all.push(n(
                    icons::BANG,
                    tn!(
                        p.copies as usize,
                        "{n} file goes to another drive ({size}). FootageFix copies it, compares the copy with the original byte by byte, and only then deletes the original. This takes time.",
                        "{n} files go to another drive ({size}). FootageFix copies each one, compares the copy with the original byte by byte, and only then deletes the original. This takes time.",
                        size = model::size_text(p.copy_bytes)
                    ),
                ));
            } else if p.files > 0 {
                all.push(n(
                    icons::CHECK,
                    t!("Same drive: the files only change their place. Nothing is copied or deleted.").into(),
                ));
            }
            if p.on_card > 0 {
                all.push(n(
                    icons::LOCK,
                    tn!(
                        p.on_card as usize,
                        "{n} damaged file is on a memory card and stays there. FootageFix changes nothing on a card.",
                        "{n} damaged files are on a memory card and stay there. FootageFix changes nothing on a card."
                    ),
                ));
            }
            if p.listed > 0 {
                all.push(n(
                    icons::INFO,
                    tn!(
                        p.listed as usize,
                        "{n} file is in a camera's own folders. The camera's list of clips will still name it, so an editing app that reads the list may miss it.",
                        "{n} files are in a camera's own folders. The camera's list of clips will still name them, so an editing app that reads the list may miss them."
                    ),
                ));
            }
            Some(view! { <ul class="mnotes">{all}</ul> })
        })
    };
    let problem = move || plan.with(|p| p.as_ref().and_then(|p| p.problem.clone()));
    let count = move || plan.with(|p| p.as_ref().map_or(0, |p| p.files as usize));
    let ready = move || fresh.get() && count() > 0 && problem().is_none();
    let before = move || plan.with(|p| p.as_ref().map_or(0, |p| p.moved as usize));
    view! {
        <p>{t!("Moves damaged originals out of the folder, so it holds only good clips. The files themselves are not changed, and you can put them back.")}</p>
        <section aria-labelledby="move-which">
            <h3 id="move-which">{t!("Which files")}</h3>
            {kinds}
        </section>
        <Show when=some>
            <section aria-labelledby="move-where">
                <h3 id="move-where">{t!("Where to")}</h3>
                <div class="mplace">
                    <div>{place}<small>{t!("Each file keeps its folders inside it.")}</small></div>
                    <button class="btn" on:click=choose>{t!("Change…")}</button>
                </div>
            </section>
        </Show>
        {notes}
        {move || problem().map(|p| view! { <p class="err" role="alert">{message(&p)}</p> })}
        <div class="advb">
            {move || (before() > 0).then(|| view! {
                <button class="btn mlist" on:click=move |_| list.set(true)>{tn!(before(), "{n} moved before…", "{n} moved before…")}</button>
            })}
            <button class="btn" on:click=move |_| store.move_open.set(None)>{t!("Cancel")}</button>
            <button class="btn pri" disabled=move || !ready() on:click=move |_| run.run(ask.get_untracked())>
                {move || tn!(count(), "Move {n} file", "Move {n} files")}</button>
        </div>
    }
}

#[component]
fn List(
    report: RwSignal<Option<(bool, MoveReport)>>,
    #[prop(into)] back: Callback<()>,
) -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let files: RwSignal<Option<Vec<MovedFile>>> = RwSignal::new(None);
    let folders = Memo::new(move |_| store.job.with(|j| j.moved_to.clone()));
    Effect::new(move |_| {
        folders.track();
        leptos::task::spawn_local(async move {
            let v: Vec<MovedFile> = tauri::invoke("job_moved", &tauri::NoArgs {})
                .await
                .unwrap_or_default();
            let _ = files.try_set(Some(v));
        });
    });
    let result = move || {
        report.get().map(|(back, r)| {
            let rows = r
                .stayed
                .iter()
                .take(LISTED)
                .map(|s| view! { <li><b>{s.name.clone()}</b><span>{message(&s.why)}</span></li> })
                .collect_view();
            view! {
                <p class="mdone">{icon(icons::FULL, "")}{said(back, r.moved as usize)}</p>
                {(!r.stayed.is_empty()).then(|| view! {
                    <section aria-labelledby="move-stayed">
                        <h3 id="move-stayed">{tn!(r.stayed.len(), "{n} file stayed where it is", "{n} files stayed where they are")}</h3>
                        <ul class="mlst" tabindex="0" aria-labelledby="move-stayed">{rows}</ul>
                    </section>
                })}
            }
        })
    };
    let any = move || files.with(|f| f.as_ref().is_some_and(|f| !f.is_empty()));
    let rows = move || {
        let f = files.get().unwrap_or_default();
        let more = f.len().saturating_sub(LISTED);
        view! {
            {f.into_iter().take(LISTED).map(|f| view! {
                <li><b>{last(&f.now).to_string()}</b>
                    <span>{tf!("now in {folder}", folder = above(&f.now))}</span>
                    <span>{tf!("was in {folder}", folder = above(&f.before))}</span></li>
            }).collect_view()}
            {(more > 0).then(|| view! { <li>{tn!(more, "and {n} more", "and {n} more")}</li> })}
        }
    };
    let reveal = move |_| {
        if let Some(path) = folders.with_untracked(|f| f.first().cloned()) {
            tauri::fire("reveal", Path { path });
        }
    };
    view! {
        {result}
        <Show when=any>
            <section aria-labelledby="move-away">
                <h3 id="move-away">{move || {
                    let n = files.with(|f| f.as_ref().map_or(0, |f| f.len()));
                    tn!(n, "{n} file is in another folder", "{n} files are in another folder")
                }}</h3>
                <ul class="mlst" tabindex="0" aria-labelledby="move-away">{rows}</ul>
            </section>
            <p>{t!("“Put back” returns every file to the folder it was in. A file is never written over.")}</p>
        </Show>
        <div class="advb">
            <Show when=any>
                <button class="btn back" on:click=move |_| back.run(())>{icon(icons::RETRY, "")}{t!("Put back")}</button>
                <button class="btn" on:click=reveal>{icon(icons::REVEAL, "")}{tr(cfg.reveal_label)}</button>
            </Show>
            <button class="btn pri" on:click=move |_| store.move_open.set(None)>{t!("Done")}</button>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_split_on_both_systems() {
        assert_eq!(last("/Volumes/Work/Shoot_damaged"), "Shoot_damaged");
        assert_eq!(last(r"D:\Work\Shoot_damaged\"), "Shoot_damaged");
        assert_eq!(above(r"D:\Work\A.MP4"), r"D:\Work");
        assert_eq!(above("/a/b.MP4"), "/a");
    }
}
