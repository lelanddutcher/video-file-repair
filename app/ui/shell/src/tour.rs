//! The walkthrough: four coach marks that point at the Strips, the List, the inspector and
//! the Repair button, one at a time, the first time a folder is loaded.
//!
//! Each mark dims the window around its target and shows a short note with Back, Next and
//! "Skip tour". Skipping or finishing it stores `tourDone` on this computer, so it is never
//! shown again by itself. Help → Walkthrough starts it again ([`start`]).

use job_protocol::Phase;
use job_protocol::i18n::tr;
use job_protocol::{key, t, tf};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::Derived;
use crate::store::{Store, View, save_flag, stored_flag};

const DONE_KEY: &str = "tourDone";

/// One coach mark: the element it points at (a CSS selector), a title and a note.
pub struct Mark {
    pub target: &'static str,
    pub title: &'static str,
    pub note: &'static str,
}

pub const MARKS: [Mark; 4] = [
    Mark {
        target: ".wallwrap",
        title: key!("Strips"),
        note: key!(
            "Each video is a strip of its frames. Orange hatching marks picture that could not be read. Grey hatching marks an end the camera never saved."
        ),
    },
    Mark {
        target: ".seg",
        title: key!("Strips and List"),
        note: key!(
            "The List shows the same files as a table. Sort by any column. Switch with ⌘1 and ⌘2 (Ctrl on Windows)."
        ),
    },
    Mark {
        target: ".insp",
        title: key!("Inspector"),
        note: key!(
            "Click a file to see what was found, what was lost and what the repair did. Esc closes it."
        ),
    },
    Mark {
        target: ".foot .btn.pri",
        title: key!("Repair"),
        note: key!(
            "This starts every file that is ready. Repaired copies are new files. Your originals are never changed."
        ),
    },
];

/// Starts the walkthrough from its first mark.
pub fn start(store: Store) {
    store.tour.set(Some(0));
}

/// Ends the walkthrough and remembers it, so it does not start by itself again.
pub fn end(store: Store) {
    store.tour.set(None);
    save_flag(DONE_KEY, true);
}

/// True when the walkthrough was finished or skipped on this computer.
pub fn done() -> bool {
    stored_flag(DONE_KEY, false)
}

/// Starts the walkthrough once, the first time a job is ready to look at.
pub fn offer(store: Store) {
    Effect::new(move |started: Option<bool>| {
        if started == Some(true) || done() || crate::dev::active() {
            return true;
        }
        let ready =
            matches!(store.phase(), Phase::Ready | Phase::Done) && store.ids.with(|i| i.len() > 1);
        if ready {
            start(store);
        }
        ready
    });
}

/// The rectangle of the mark's target, in CSS pixels: (left, top, width, height).
fn rect_of(selector: &str) -> Option<(f64, f64, f64, f64)> {
    let el = web_sys::window()?
        .document()?
        .query_selector(selector)
        .ok()??;
    let r = el.get_bounding_client_rect();
    (r.width() > 0.0).then(|| (r.left(), r.top(), r.width(), r.height()))
}

/// The note's width, in CSS pixels.
const NOTE_W: f64 = 300.0;

/// Where the note goes for a target rectangle (left, top, width, height) in a window of
/// `vw` × `vh`: beside a tall target when there is room (left first), inside a tall target
/// otherwise, below a short one, or above one near the bottom. Returns (left, top).
fn place((x, y, w, h): (f64, f64, f64, f64), vw: f64, vh: f64) -> (f64, f64) {
    let (pad, nw) = (6.0, NOTE_W);
    let centred = (x + w / 2.0 - nw / 2.0).clamp(12.0, (vw - nw - 12.0).max(12.0));
    if h > vh * 0.4 {
        if x - pad - 16.0 - nw >= 12.0 {
            (x - pad - 16.0 - nw, y + 24.0)
        } else if x + w + pad + 16.0 + nw <= vw - 12.0 {
            (x + w + pad + 16.0, y + 24.0)
        } else {
            (centred, y + 24.0)
        }
    } else if y + h + 170.0 < vh {
        (centred, y + h + pad + 12.0)
    } else {
        (centred, (y - pad - 170.0).max(12.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_sit_beside_tall_targets_and_below_short_ones() {
        // The inspector at the right: the note goes to its left, not over it.
        let (l, _) = place((964.0, 148.0, 316.0, 596.0), 1280.0, 800.0);
        assert!(l + NOTE_W <= 964.0, "{l}");
        // The list in the middle with no room beside it: inside, near its top.
        let (_, t) = place((216.0, 148.0, 1064.0, 596.0), 1280.0, 800.0);
        assert_eq!(t, 172.0);
        // The view switch near the top: below it.
        let (_, t) = place((328.0, 62.0, 130.0, 28.0), 1280.0, 800.0);
        assert!(t > 90.0);
        // The Repair button at the bottom right: above it, inside the window.
        let (l, t) = place((1174.0, 754.0, 90.0, 36.0), 1280.0, 800.0);
        assert!(t < 754.0 && l + NOTE_W <= 1268.0);
    }
}

#[component]
pub fn Tour() -> impl IntoView {
    let store = expect_context::<Store>();
    let d = expect_context::<Derived>();
    // Recomputed when the window changes size.
    let tick = RwSignal::new(0u32);
    let resize = window_event_listener(leptos::ev::resize, move |_| tick.update(|t| *t += 1));
    on_cleanup(move || resize.remove());

    // Each mark gets the window ready for its target: the Strips view, an open inspector.
    Effect::new(move |_| {
        let Some(i) = store.tour.get() else { return };
        match MARKS[i].title {
            "Strips" => store.view.set(View::Strips),
            "Inspector" => {
                if store.selected.get_untracked().is_none()
                    && let Some(&id) = d
                        .layout
                        .with_untracked(|l| l.rows.first().copied())
                        .as_ref()
                {
                    store.selected.set(Some(id));
                }
            }
            _ => {}
        }
        // Measure after the page has drawn the target.
        let cb = wasm_bindgen::closure::Closure::once_into_js(move || tick.update(|t| *t += 1));
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), 80);
        }
    });

    move || {
        let i = store.tour.get()?;
        let _ = tick.get();
        let m = &MARKS[i];
        let (vw, vh) = web_sys::window()
            .map(|w| {
                (
                    w.inner_width()
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1200.0),
                    w.inner_height()
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(800.0),
                )
            })
            .unwrap_or((1200.0, 800.0));
        let (x, y, w, h) = rect_of(m.target).unwrap_or((vw / 2.0 - 1.0, vh / 2.0 - 1.0, 2.0, 2.0));
        let pad = 6.0;
        let ring = format!(
            "left:{}px;top:{}px;width:{}px;height:{}px",
            x - pad,
            y - pad,
            w + 2.0 * pad,
            h + 2.0 * pad
        );
        let (left, top) = place((x, y, w, h), vw, vh);
        let note = format!("left:{left}px;top:{top}px;width:{NOTE_W}px");
        let last = i + 1 == MARKS.len();
        Some(view! {
            <div class="tour" role="dialog" aria-modal="false" aria-label=t!("Walkthrough")>
                <div class="tour-ring" style=ring></div>
                <div class="tour-note" style=note aria-live="polite">
                    <div class="tour-step">{tf!("{n} of {all}", n = i + 1, all = MARKS.len())}</div>
                    <b>{tr(m.title)}</b>
                    <p>{tr(m.note)}</p>
                    <div class="tour-btns">
                        <button class="btn" on:click=move |_| end(store)>{t!("Skip tour")}</button>
                        <div class="sp"></div>
                        {(i > 0).then(|| view! {
                            <button class="btn" on:click=move |_| store.tour.set(Some(i - 1))>{t!("Back")}</button>
                        })}
                        <button class="btn pri" on:click=move |_| {
                            if last { end(store) } else { store.tour.set(Some(i + 1)) }
                        }>{if last { t!("Done") } else { t!("Next") }}</button>
                    </div>
                </div>
            </div>
        })
    }
}
