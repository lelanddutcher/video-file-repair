//! The rail: the camera list and the folder tree, with counts. A click filters the list; a
//! second click clears the filter.

use leptos::prelude::*;

use crate::Derived;
use crate::config::AppConfig;
use crate::icons::{self, icon};
use crate::model::{folder_tree, thousands};
use crate::store::Store;

#[component]
pub fn Rail() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let d = expect_context::<Derived>();

    let cameras = move || {
        d.counts
            .get()
            .cameras
            .into_iter()
            .map(|(name, n)| {
                let key = name.clone();
                let on = {
                    let key = key.clone();
                    move || store.camera_filter.get().as_deref() == Some(key.as_str())
                };
                view! {
                    <div class="ri" class:on=on on:click=move |_| {
                        store.camera_filter.update(|c| {
                            *c = if c.as_deref() == Some(key.as_str()) { None } else { Some(key.clone()) }
                        })
                    }>
                        {icon(icons::CAM, "f")}<span class="nm" title=name.clone()>{name.clone()}</span>
                        <span class="n">{thousands(n)}</span>
                    </div>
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
                let key = line.key.clone();
                let k2 = key.clone();
                let k3 = key.clone();
                let on = move || store.folder_filter.get().as_deref() == Some(k2.as_str());
                let open = move || !store.closed_folders.get().contains(&k3);
                let chevron = line.has_children.then(|| {
                    let k = key.clone();
                    view! {
                        <span on:click=move |ev| {
                            ev.stop_propagation();
                            store.closed_folders.update(|c| {
                                if !c.remove(&k) {
                                    c.insert(k.clone());
                                }
                            });
                        }>
                            <svg class="i chv" class:o=open viewBox="0 0 16 16" inner_html=icons::CHEV></svg>
                        </span>
                    }
                });
                let pad = format!("padding-left:{}px", 8 + line.depth * 13);
                view! {
                    <div class="ri" class:on=on style=pad on:click=move |_| {
                        store.folder_filter.update(|f| {
                            *f = if f.as_deref() == Some(key.as_str()) { None } else { Some(key.clone()) }
                        })
                    }>
                        {match chevron {
                            Some(c) => c.into_any(),
                            None => view! { <span style="width:12px;flex:none"></span> }.into_any(),
                        }}
                        {icon(icons::FOLDER, "f")}
                        <span class="nm" title=line.key.clone()>{line.label.clone()}</span>
                        <span class="n">{thousands(line.count)}</span>
                    </div>
                }
            })
            .collect_view()
    };

    view! {
        {cfg.cameras.then(|| view! {
            <div class="rlab">"Cameras"<em>{move || d.counts.get().cameras.len()}</em></div>
            {cameras}
        })}
        <div class="rlab" style="margin-top:6px">"Folders"<em>{move || thousands(d.counts.get().folders)}</em></div>
        {folders}
    }
}
