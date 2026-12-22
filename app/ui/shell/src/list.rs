//! The List view: a virtual table. Only the items on screen (plus a margin) exist in the
//! page; each is placed at its offset inside a spacer as tall as the whole list. Scrolling
//! changes one signal (`scroll_top`); the visible range follows by binary search.
//!
//! Each row reads its own row signal, so a progress update redraws that row only.
//! Beside the scrollbar, a canvas marks problem rows (Failed, Partly, Needs clip, Unsupported,
//! Repairing) along the whole list; a click or drag on it jumps there.

use job_protocol::i18n::{message, tr};
use job_protocol::{FileId, Status};
use job_protocol::{t, tf};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::clipslot::ClipWell;
use crate::icons::{self, icon};
use crate::model::{self, GroupHead, HEAD_H, Item, SortKey, cycle_sort};
use crate::store::Store;
use crate::{Derived, tauri};

const OVERSCAN: f64 = 8.0 * model::ROW_H;

#[component]
pub fn List() -> impl IntoView {
    let store = expect_context::<Store>();
    let d = expect_context::<Derived>();

    let measure = move || {
        if let Some(w) = store.wall.get_untracked() {
            store.viewport.set(w.client_height() as f64);
            store.wall_width.set(w.client_width() as f64);
            store.scroll_top.set(w.scroll_top() as f64);
        }
    };
    Effect::new(move |_| {
        if store.wall.get().is_some() {
            measure();
        }
    });
    let resize = window_event_listener(leptos::ev::resize, move |_| measure());
    on_cleanup(move || resize.remove());

    // When the filter or grouping changes, go back to the top.
    Effect::new(move |prev: Option<()>| {
        let _ = (
            store.status_filter.get(),
            store.query.get(),
            store.camera_filter.get(),
            store.folder_filter.get(),
            store.group.get(),
            store.sort.get(),
        );
        if prev.is_some()
            && let Some(w) = store.wall.get_untracked()
        {
            w.set_scroll_top(0);
        }
    });

    let visible = Memo::new(move |_| {
        let top = (store.scroll_top.get() - HEAD_H).max(0.0);
        let h = store.viewport.get();
        d.layout.with(|l| {
            let r = model::visible(l, top, h, OVERSCAN);
            r.map(|i| (i, l.offsets[i], l.heights[i], l.items[i].clone()))
                .collect::<Vec<_>>()
        })
    });

    let header = move || {
        SortKey::ALL
            .iter()
            .map(|&k| {
                let on = move || store.sort.get().is_some_and(|s| s.key == k);
                let dir = move || match store.sort.get() {
                    Some(s) if s.key == k => Some(if s.ascending { "sc up" } else { "sc dn" }),
                    _ => None,
                };
                let cls = format!("h-{}", k.label().to_lowercase());
                view! {
                    <div class=cls role="columnheader" aria-sort=move || match dir() {
                        Some("sc up") => "ascending",
                        Some(_) => "descending",
                        None => "none",
                    }><button class:r=k.right() class:on=on on:click=move |_| store.sort.update(|s| *s = cycle_sort(*s, k))>
                        {tr(k.label())}
                        {move || dir().map(|c| view! { <svg class=format!("i {c}") viewBox="0 0 16 16" aria-hidden="true" inner_html=icons::CHEV></svg> })}
                    </button></div>
                }
            })
            .collect_view()
    };

    view! {
        <div class="wall lv" tabindex="0" node_ref=store.wall
            role="grid" aria-label=t!("Files") aria-multiselectable="true"
            aria-rowcount=move || (d.layout.with(|l| l.items.len()) + 1).to_string()
            aria-activedescendant=move || store.selected.get().map(|id| format!("f{id}"))
            on:scroll=move |ev| {
                let el = event_target::<web_sys::HtmlElement>(&ev);
                store.scroll_top.set(el.scroll_top() as f64);
            }>
            <div class="lh" role="row" aria-rowindex="1">{header}</div>
            <div class="vs" style=move || format!("height:{}px", d.layout.with(|l| l.total))>
                <For
                    each=move || visible.get()
                    key=|(i, top, _, item)| (*i, *top as i64, item.key())
                    children=move |(i, top, h, item)| {
                        let style = format!("top:{top}px;height:{h}px");
                        match item {
                            Item::Row(id) => view! { <div class="vi" style=style><Row id=id at=i/></div> }.into_any(),
                            Item::Group(g) => view! { <div class="vi" style=style><Group head=g at=i/></div> }.into_any(),
                            Item::Band(_) | Item::Wall { .. } => ().into_any(),
                        }
                    }
                />
            </div>
        </div>
        <Minimap/>
    }
}

#[component]
fn Row(id: FileId, at: usize) -> impl IntoView {
    let store = expect_context::<Store>();
    let Some(row) = store.row(id) else {
        return ().into_any();
    };
    let d = expect_context::<Derived>();
    let sel = move || crate::is_chosen(store, id);
    view! {
        <div class="lr" class:sel=sel id=format!("f{id}") role="row" aria-rowindex=(at + 2).to_string()
            aria-selected=move || sel().to_string()
            aria-label=move || row.with(model::spoken)
            style=move || format!("--oc:{}", icons::status_color(row.with(|r| r.status)))
            on:click=move |ev| {
                // In the List a plain click always selects (the inspector stays open).
                if ev.shift_key() || ev.meta_key() || ev.ctrl_key() || store.picked.with_untracked(|p| !p.is_empty()) {
                    crate::click_row(store, d.layout, id, &ev);
                } else {
                    store.selected.set(Some(id));
                }
            }
            on:dblclick=move |_| {
                #[derive(serde::Serialize)]
                struct A { id: FileId }
                tauri::fire("open_file", A { id });
            }>
            {move || row.with(|r| {
                let (stem, ext) = model::split_name(&r.name);
                let st = r.status;
                let label = if st == Status::Repairing {
                    tf!("Repairing {n}%", n = (r.progress * 100.0).round() as u32)
                } else {
                    tr(st.label()).to_string()
                };
                let spin = if icons::spins(st) { "spin" } else { "" };
                let len = r.seconds.map(model::length_text).unwrap_or_else(|| "—".into());
                let note = r.note.as_deref().map(message);
                view! {
                    <span class="c-name" role="gridcell"><b>{stem.to_string()}</b><i>{ext.to_string()}</i></span>
                    <span class="c-fold" role="gridcell" title=r.folder.clone()>{model::folder_tail(&r.folder).to_string()}</span>
                    <span class="c-cam" role="gridcell">{message(&r.camera)}</span>
                    <span class="c-size" role="gridcell">{model::size_text(r.size)}</span>
                    <span class="c-len" role="gridcell">{len}</span>
                    <span class="c-st" role="gridcell" title=message(&r.line)>
                        {icon(icons::status_icon(st), spin)}<em class="pct">{label}</em>
                        {note.map(|n| view! { <span title=n>{icon(icons::INFO, "nt")}</span> })}
                    </span>
                }
            })}
        </div>
    }
    .into_any()
}

#[component]
pub(crate) fn Group(head: GroupHead, at: usize) -> impl IntoView {
    let store = expect_context::<Store>();
    let key = head.key.clone();
    let mix = head
        .mix
        .iter()
        .map(|(s, n)| view! { <i style=format!("flex:{n};background:{}", icons::status_color(*s))></i> })
        .collect_view();
    let k = key.clone();
    let toggle = move |_| {
        store.collapsed.update(|c| {
            if !c.remove(&k) {
                c.insert(k.clone());
            }
        })
    };
    let well = head
        .well
        .then(|| view! { <ClipWell camera=key.clone() waiting=head.needs_clip/> });
    view! {
        <div class="gh v" role="row" aria-rowindex=(at + 2).to_string() style=format!("height:{}px", if head.well { model::GROUP_H + model::WELL_H } else { model::GROUP_H })>
            <div role="gridcell"><button class="gt" aria-expanded=(!head.collapsed).to_string() on:click=toggle>
                <svg class="i chv" class:o=!head.collapsed viewBox="0 0 16 16" aria-hidden="true" inner_html=icons::CHEV></svg>
                <b>{message(&head.key)}</b><span class="c">{model::thousands(head.count)}</span>
                <span class="mb" aria-hidden="true">{mix}</span>
            </button>
            {well}</div>
        </div>
    }
}

/// The problem-marker strip beside the scrollbar.
#[component]
pub(crate) fn Minimap() -> impl IntoView {
    let store = expect_context::<Store>();
    let d = expect_context::<Derived>();
    let canvas: NodeRef<html::Canvas> = NodeRef::new();

    Effect::new(move |_| {
        let _ = store.theme.get();
        let _ = store.viewport.get();
        let _ = store.repaint.get();
        let head = store.head_h();
        let row_h = store.metrics().row_h;
        let Some(c) = canvas.get() else { return };
        d.layout.with(|l| draw(&c, l, head, row_h));
    });

    let total = move || d.layout.with(|l| l.total) + store.head_h();
    let shown = move || total() > store.viewport.get() + 2.0;
    let vp_style = move || {
        let t = total().max(1.0);
        let h = store.viewport.get() - 16.0;
        let top = store.scroll_top.get() / t * h;
        let len = (store.viewport.get() / t * h).clamp(14.0, h);
        format!("top:{top}px;height:{len}px")
    };
    // Dragging the thumb: `Some(offset)` is where in the thumb (in pixels from its top) the
    // pointer took it, so the thumb does not jump under the pointer. A press outside the thumb
    // centres it there first. The window follows the pointer, so the drag goes on outside the
    // strip.
    let drag: RwSignal<Option<f64>> = RwSignal::new(None);
    let thumb = move || {
        let t = total().max(1.0);
        let h = store.viewport.get_untracked() - 16.0;
        let top = store.scroll_top.get_untracked() / t * h;
        let len = (store.viewport.get_untracked() / t * h).clamp(14.0, h);
        (top, len)
    };
    let scroll_to = move |client_y: f64, grab: f64| {
        let Some(c) = canvas.get_untracked() else {
            return;
        };
        let r = c.get_bounding_client_rect();
        let frac = ((client_y - grab - r.top()) / r.height()).clamp(0.0, 1.0);
        if let Some(w) = store.wall.get_untracked() {
            w.set_scroll_top((frac * total()).max(0.0) as i32);
        }
    };
    let press = move |ev: web_sys::MouseEvent| {
        if ev.button() != 0 {
            return;
        }
        ev.prevent_default();
        let Some(c) = canvas.get_untracked() else {
            return;
        };
        let y = ev.client_y() as f64 - c.get_bounding_client_rect().top();
        let (top, len) = thumb();
        let grab = if y >= top && y <= top + len {
            y - top
        } else {
            len / 2.0
        };
        drag.set(Some(grab));
        scroll_to(ev.client_y() as f64, grab);
    };
    let moved = window_event_listener(leptos::ev::mousemove, move |ev| {
        if let Some(grab) = drag.get_untracked() {
            if ev.buttons() & 1 == 0 {
                drag.set(None);
            } else {
                scroll_to(ev.client_y() as f64, grab);
            }
        }
    });
    let up = window_event_listener(leptos::ev::mouseup, move |_| drag.set(None));
    on_cleanup(move || {
        moved.remove();
        up.remove();
    });
    view! {
        // The arrow keys, Page Up and Page Down do the same from the keyboard.
        <div class="mm" aria-hidden="true"
            class:drag=move || drag.get().is_some() || store.thumb_demo.get() == Some("drag")
            class:hover=move || store.thumb_demo.get() == Some("hover")
            style=move || if shown() { "" } else { "display:none" }
            on:mousedown=press>
            <canvas node_ref=canvas></canvas>
            <div class="vp" style=vp_style></div>
        </div>
    }
}

pub(crate) fn css_var(name: &str) -> String {
    web_sys::window()
        .and_then(|w| {
            let el = w.document()?.document_element()?;
            w.get_computed_style(&el).ok().flatten()
        })
        .and_then(|s| s.get_property_value(name).ok())
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

fn draw(c: &web_sys::HtmlCanvasElement, l: &model::Layout, head: f64, row_h: f64) {
    let (w, h) = (
        c.client_width().max(1) as f64,
        c.client_height().max(1) as f64,
    );
    c.set_width((w * 2.0) as u32);
    c.set_height((h * 2.0) as u32);
    let Some(ctx) = c
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|x| x.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return;
    };
    let _ = ctx.scale(2.0, 2.0);
    ctx.set_fill_style_str(&css_var("--well-deep"));
    ctx.fill_rect(0.0, 0.0, w, h);
    let total = l.total + head;
    let mark = (row_h / total * h).max(1.6);
    let mut last: Option<Status> = None;
    for &(y, s) in &l.marks {
        if last != Some(s) {
            ctx.set_fill_style_str(&css_var(icons::status_color_var(s)));
            last = Some(s);
        }
        ctx.fill_rect(0.0, (y + head) / total * h, w, mark);
    }
}
