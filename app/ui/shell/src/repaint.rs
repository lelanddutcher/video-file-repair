//! Redrawing every canvas when the web view may have dropped what they showed.
//!
//! The strips, the barcode wall, the waveforms and the minimap are drawn on `<canvas>`
//! elements. Their drawing effects run when the data they show changes. The web view keeps a
//! canvas's pixels in its GPU process, and when that process restarts (after sleep, a display
//! change, memory pressure, or a crash) every canvas comes back blank, while nothing in the
//! data changed. Without this module the rows then show their names over empty bars until each
//! one is scrolled away and back: the previews "disappear".
//!
//! This module bumps [`Store::repaint`], which every canvas drawing effect reads, when:
//!
//! - a canvas reports `contextrestored` (the browser says its pixels were lost and are back);
//! - the window is shown again (`visibilitychange`, `pageshow`) or gains focus;
//! - a small hidden sentinel canvas, filled once, reads back transparent. It is checked every
//!   [`CHECK_MS`] while the window is visible, and catches a GPU restart that sends no event.

use std::cell::{Cell, RefCell};

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement};

use crate::store::Store;

/// How often the sentinel is read back, in milliseconds.
const CHECK_MS: i32 = 2000;

thread_local! {
    static SENTINEL: RefCell<Option<(HtmlCanvasElement, CanvasRenderingContext2d)>> =
        const { RefCell::new(None) };
    /// Times the canvases were found blank or reported lost (for the measurements).
    static LOST: Cell<u32> = const { Cell::new(0) };
}

/// Times the canvases were found blank or reported lost since the page started.
pub fn lost() -> u32 {
    LOST.with(|n| n.get())
}

/// Redraws every canvas now.
pub fn bump(store: Store) {
    crate::strips::forget_patterns();
    store.repaint.update(|n| *n = n.wrapping_add(1));
}

/// Starts watching. Called once, when the shell mounts.
pub fn watch(store: Store) {
    let Some(win) = web_sys::window() else { return };
    let Some(doc) = win.document() else { return };

    let on = |target: &web_sys::EventTarget, name: &str, capture: bool, f: Box<dyn FnMut()>| {
        let cb = Closure::<dyn FnMut()>::new(f);
        let _ = target.add_event_listener_with_callback_and_bool(
            name,
            cb.as_ref().unchecked_ref(),
            capture,
        );
        cb.forget();
    };
    // `contextrestored` does not bubble: listen in the capture phase to hear every canvas.
    on(
        &win,
        "contextrestored",
        true,
        Box::new(move || {
            LOST.with(|n| n.set(n.get() + 1));
            bump(store);
        }),
    );
    for name in ["focus", "pageshow"] {
        on(&win, name, false, Box::new(move || bump(store)));
    }
    let d = doc.clone();
    on(
        &doc,
        "visibilitychange",
        false,
        Box::new(move || {
            if !d.hidden() {
                bump(store);
            }
        }),
    );

    // The sentinel: a canvas the page never shows, filled once and read back.
    let sentinel = doc
        .create_element("canvas")
        .ok()
        .and_then(|e| e.dyn_into::<HtmlCanvasElement>().ok())
        .and_then(|c| {
            c.set_width(64);
            c.set_height(64);
            let ctx = c
                .get_context("2d")
                .ok()
                .flatten()?
                .dyn_into::<CanvasRenderingContext2d>()
                .ok()?;
            fill(&ctx);
            Some((c, ctx))
        });
    SENTINEL.with(|s| *s.borrow_mut() = sentinel);
    let d = doc.clone();
    let check = Closure::<dyn FnMut()>::new(move || {
        if d.hidden() {
            return;
        }
        let blank = SENTINEL.with(|s| {
            let s = s.borrow();
            let Some((_, ctx)) = s.as_ref() else {
                return false;
            };
            let blank = ctx
                .get_image_data(1.0, 1.0, 1.0, 1.0)
                .map(|px| px.data().get(3).copied() == Some(0))
                .unwrap_or(false);
            if blank {
                fill(ctx);
            }
            blank
        });
        if blank {
            LOST.with(|n| n.set(n.get() + 1));
            bump(store);
        }
    });
    let _ = win.set_interval_with_callback_and_timeout_and_arguments_0(
        check.as_ref().unchecked_ref(),
        CHECK_MS,
    );
    check.forget();
}

fn fill(ctx: &CanvasRenderingContext2d) {
    ctx.set_fill_style_str("#7f7f7f");
    ctx.fill_rect(0.0, 0.0, 64.0, 64.0);
}
