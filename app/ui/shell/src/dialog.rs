//! Windows inside the page (Settings and others), and the arrow keys inside tabs and choices.
//!
//! [`Dialog`] does what a real window does for people who use the keyboard or a screen reader:
//! the focus moves in when it opens, stays in while it is open, and goes back to where it was
//! when it closes. Esc and a click outside close it. While one is open the page's own shortcuts
//! are off ([`open`]).

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement};

const FOCUSABLE: &str = "button:not([disabled]):not([tabindex='-1']),a[href],input:not([disabled]),\
     select:not([disabled]),textarea,summary,[tabindex='0']";

fn document() -> Option<web_sys::Document> {
    web_sys::window()?.document()
}

/// True while a window is open over the page.
pub fn open() -> bool {
    document()
        .and_then(|d| d.query_selector("[aria-modal=true]").ok().flatten())
        .is_some()
}

/// The visible controls inside an element, in Tab order.
fn controls(root: &Element) -> Vec<HtmlElement> {
    let Ok(all) = root.query_selector_all(FOCUSABLE) else {
        return Vec::new();
    };
    (0..all.length())
        .filter_map(|i| all.item(i)?.dyn_into::<HtmlElement>().ok())
        .filter(|e| e.offset_width() > 0)
        .collect()
}

/// Moves the focus to the first element that matches, after the page has drawn.
pub fn focus_soon(selector: &'static str) {
    leptos::task::spawn_local(async move {
        crate::dev::sleep(0).await;
        if let Some(e) = document()
            .and_then(|d| d.query_selector(selector).ok().flatten())
            .and_then(|e| e.dyn_into::<HtmlElement>().ok())
        {
            let _ = e.focus();
        }
    });
}

/// A window over the page. `title_id` is the id of its heading.
#[component]
pub fn Dialog(
    title_id: &'static str,
    class: &'static str,
    #[prop(into)] on_close: Callback<()>,
    children: Children,
) -> impl IntoView {
    let root: NodeRef<leptos::html::Div> = NodeRef::new();
    // Where the focus was: it goes back there.
    let before = StoredValue::new_local(
        document()
            .and_then(|d| d.active_element())
            .and_then(|e| e.dyn_into::<HtmlElement>().ok()),
    );
    Effect::new(move |_| {
        if let Some(r) = root.get() {
            let _ = r.focus();
        }
    });
    let keys = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.key() == "Escape" {
            ev.prevent_default();
            on_close.run(());
            return;
        }
        if ev.key() != "Tab" {
            return;
        }
        let Some(r) = root.get_untracked() else {
            return;
        };
        let list = controls(&r);
        let (Some(first), Some(last)) = (list.first(), list.last()) else {
            ev.prevent_default();
            return;
        };
        let at = document().and_then(|d| d.active_element());
        let inside = at.as_ref().is_some_and(|a| r.contains(Some(a)));
        let is = |e: &HtmlElement| at.as_deref() == Some(e.as_ref());
        let on_root = at.as_ref().is_some_and(|a| a.is_same_node(Some(&r)));
        let to = if ev.shift_key() && (!inside || on_root || is(first)) {
            last
        } else if !ev.shift_key() && (!inside || is(last)) {
            first
        } else {
            return;
        };
        ev.prevent_default();
        let _ = to.focus();
    });
    on_cleanup(move || {
        keys.remove();
        if let Some(e) = before.try_with_value(|b| b.clone()).flatten()
            && e.is_connected()
        {
            let _ = e.focus();
        }
    });
    view! {
        <div class="scrim" on:click=move |_| on_close.run(())>
            <div class=class role="dialog" aria-modal="true" aria-labelledby=title_id tabindex="-1" node_ref=root
                on:click=|ev| ev.stop_propagation()>
                {children()}
            </div>
        </div>
    }
}

/// The arrow keys, Home and End in a row of tabs or choices (`role="tablist"`, `"radiogroup"`):
/// they move to the next one and choose it. Tab goes past the whole row.
pub fn arrows(ev: web_sys::KeyboardEvent) {
    let step = match ev.key().as_str() {
        "ArrowRight" | "ArrowDown" => 1,
        "ArrowLeft" | "ArrowUp" => -1,
        "Home" => i32::MIN,
        "End" => i32::MAX,
        _ => return,
    };
    let Some(row) = ev
        .current_target()
        .and_then(|t| t.dyn_into::<Element>().ok())
    else {
        return;
    };
    let Ok(all) = row.query_selector_all("[role=tab],[role=radio]") else {
        return;
    };
    let items: Vec<HtmlElement> = (0..all.length())
        .filter_map(|i| all.item(i)?.dyn_into().ok())
        .collect();
    let Some(now) = document()
        .and_then(|d| d.active_element())
        .and_then(|a| items.iter().position(|i| i.is_same_node(Some(&a))))
    else {
        return;
    };
    let n = items.len() as i32;
    let to = match step {
        i32::MIN => 0,
        i32::MAX => n - 1,
        s => (now as i32 + s).rem_euclid(n),
    };
    ev.prevent_default();
    ev.stop_propagation();
    let _ = items[to as usize].focus();
    items[to as usize].click();
}

/// `tabindex` of one tab or choice: only the chosen one is in the Tab order.
pub fn roving(on: bool) -> &'static str {
    if on { "0" } else { "-1" }
}
