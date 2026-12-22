//! The rail: the camera list and the folder tree, with counts. A click filters the list; a
//! second click clears the filter.

use job_protocol::i18n::message;
use job_protocol::t;
use leptos::prelude::*;

use crate::Derived;
use crate::config::AppConfig;
use crate::icons;
use crate::model::{CAMERA_GROUP, TreeLine, camera_tree, folder_tree, thousands};
use crate::store::Store;

#[component]
pub fn Rail() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let d = expect_context::<Derived>();

    let cameras = move || {
        let closed = store.closed_cameras.get();
        d.counts
            .with(|c| camera_tree(&c.cameras, &closed))
            .into_iter()
            .map(|line| {
                let group = line.key.strip_prefix(CAMERA_GROUP).map(str::to_string);
                let open = {
                    let g = group.clone();
                    move || {
                        g.as_ref()
                            .is_none_or(|g| !store.closed_cameras.get().contains(g))
                    }
                };
                view! {
                    <Line line=line icon=icons::CAM open=open toggle=group.map(|g| move || {
                        store.closed_cameras.update(|c| {
                            if !c.remove(&g) {
                                c.insert(g.clone());
                            }
                        })
                    }) filter=store.camera_filter/>
                }
            })
            .collect_view()
    };

    let tree = Memo::new(move |_| {
        store.epoch.track();
        let closed = store.closed_folders.get();
        store.with_rows(|rows| {
            let folders: Vec<String> = rows.map(|r| r.folder).collect();
            folder_tree(folders.iter().map(String::as_str), &closed)
        })
    });

    let folders = move || {
        tree.get()
            .into_iter()
            .map(|line| {
                let k = line.key.clone();
                let open = {
                    let k = k.clone();
                    move || !store.closed_folders.get().contains(&k)
                };
                let toggle = line.has_children.then_some(move || {
                    store.closed_folders.update(|c| {
                        if !c.remove(&k) {
                            c.insert(k.clone());
                        }
                    })
                });
                view! { <Line line=line icon=icons::FOLDER open=open toggle=toggle filter=store.folder_filter/> }
            })
            .collect_view()
    };

    view! {
        {cfg.cameras.then(|| view! {
            <div class="rlab">{t!("Cameras")}<em>{move || d.counts.with(|c| c.cameras.len())}</em></div>
            {cameras}
        })}
        <div class="rlab" style="margin-top:6px">{t!("Folders")}<em>{move || thousands(d.counts.get().folders)}</em></div>
        {folders}
    }
}

/// One line of the rail: a camera, a camera group or a folder. A click filters the list on
/// its key (a second click clears it); a line with children has an arrow that opens and
/// closes them.
#[component]
fn Line<O, T>(
    line: TreeLine,
    icon: &'static str,
    open: O,
    toggle: Option<T>,
    filter: RwSignal<Option<String>>,
) -> impl IntoView
where
    O: Fn() -> bool + Clone + Send + Sync + 'static,
    T: Fn() + Send + Sync + 'static,
{
    let key = line.key.clone();
    let k2 = key.clone();
    let on = move || filter.get().as_deref() == Some(k2.as_str());
    let on = Memo::new(move |_| on());
    let open2 = open.clone();
    let chevron = match toggle {
        Some(t) => view! {
            <button class="tw" aria-label=t!("Show or hide")
                aria-expanded=move || open2().to_string() on:click=move |_| t()>
                <svg class="i chv" class:o=open viewBox="0 0 16 16" aria-hidden="true" inner_html=icons::CHEV></svg>
            </button>
        }
        .into_any(),
        None => view! { <span style="width:12px;flex:none"></span> }.into_any(),
    };
    let pad = format!("padding-left:{}px", 8 + line.depth * 13);
    let title = message(line.key.trim_start_matches(CAMERA_GROUP));
    view! {
        <div class="ri" class:on=on style=pad>
            {chevron}
            <button class="rb" aria-pressed=move || on.get().to_string() on:click=move |_| {
                filter.update(|f| {
                    *f = if f.as_deref() == Some(key.as_str()) { None } else { Some(key.clone()) }
                })
            }>
            {icons::icon(icon, "f")}
            <span class="nm" title=title>{message(&line.label)}</span>
            <span class="n">{thousands(line.count)}</span>
            </button>
        </div>
    }
}
