//! Preview frames on the page: asking for them, holding them, drawing them.
//!
//! The back-end makes frames from repaired outputs and healthy originals only
//! (`app/src-tauri/src/job/media.rs`) and serves them at `thumb://localhost/<key>/<i>`. This
//! module:
//!
//! - **asks for the rows on screen.** A strip row calls [`want`] when it appears and
//!   [`unwant`] when it scrolls away. Both are gathered for 60 ms and sent as one
//!   `thumbs_request` and one `thumbs_cancel`, so a fast scroll sends a few messages, not
//!   hundreds. The back-end drops work for rows that left.
//! - **holds the answers** in one [`ThumbSlot`] per file: its state (waiting, ready, none) and
//!   a counter of loaded images, which the row's drawing effect reads.
//! - **keeps decoded images** in a small least-recently-used cache ([`MAX_IMAGES`]), so memory
//!   stays bounded however far the person scrolls.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, VecDeque};

use job_protocol::{FileId, Status, ThumbEvent, ThumbSet};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::HtmlImageElement;

use crate::store::Store;
use crate::tauri;

/// Decoded frames kept at most: about 30 MB at 160 × 90.
const MAX_IMAGES: usize = 900;

/// A file's frames on the page.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Thumb {
    /// Not asked for, or asked and not here yet.
    #[default]
    Waiting,
    Ready(ThumbSet),
    /// Nothing came out; the row keeps its plain bar.
    None,
}

#[derive(Clone, Copy)]
pub struct ThumbSlot {
    pub state: RwSignal<Thumb>,
    /// Bumped each time one of the file's images finishes loading (the row redraws).
    pub loaded: RwSignal<u32>,
}

/// Statuses whose frames exist: a repaired output, or a healthy original.
pub fn eligible(s: Status) -> bool {
    matches!(s, Status::Recovered | Status::Partly | Status::Healthy)
}

/// The file's slot, made on first use.
pub fn slot(store: &Store, id: FileId) -> ThumbSlot {
    if let Some(s) = store.thumbs.with_value(|m| m.get(&id).copied()) {
        return s;
    }
    // Made under the shell's owner: a row that made it may be gone long before the slot.
    let make = || ThumbSlot {
        state: RwSignal::new(Thumb::Waiting),
        loaded: RwSignal::new(0),
    };
    let s = match store.owner.get_value() {
        Some(o) => o.with(make),
        None => make(),
    };
    store.thumbs.update_value(|m| {
        m.insert(id, s);
    });
    s
}

/// Forgets a file's frames (its result changed; the next request makes new ones).
pub fn forget(store: &Store, id: FileId) {
    if let Some(s) = store.thumbs.with_value(|m| m.get(&id).copied())
        && s.state.with_untracked(|t| *t != Thumb::Waiting)
    {
        if s.state.with_untracked(|t| matches!(t, Thumb::Ready(_))) {
            store.thumbs_ready.update(|n| *n = n.saturating_sub(1));
        }
        s.state.set(Thumb::Waiting);
    }
    PENDING.with(|p| p.borrow_mut().asked.remove(&id));
}

/// Forgets every file's frames (the cache was cleared); rows on screen ask again.
pub fn forget_all(store: &Store) {
    let ids: Vec<FileId> = store.thumbs.with_value(|m| m.keys().copied().collect());
    for id in ids {
        forget(store, id);
    }
    IMAGES.with(|i| {
        let mut i = i.borrow_mut();
        i.0.clear();
        i.1.clear();
    });
}

#[derive(Default)]
struct Pending {
    want: BTreeSet<FileId>,
    drop: BTreeSet<FileId>,
    /// Asked and not answered yet.
    asked: BTreeSet<FileId>,
    scheduled: bool,
}

thread_local! {
    static PENDING: RefCell<Pending> = RefCell::new(Pending::default());
    static IMAGES: RefCell<(HashMap<String, HtmlImageElement>, VecDeque<String>)> =
        RefCell::new((HashMap::new(), VecDeque::new()));
}

/// Starts the frame stream from the back-end.
pub fn subscribe(store: Store) {
    tauri::subscribe::<ThumbEvent>("thumbs_subscribe", "onEvent", move |ev| match ev {
        ThumbEvent::Ready { set } => {
            let id = set.id;
            PENDING.with(|p| p.borrow_mut().asked.remove(&id));
            let s = slot(&store, id);
            if !s.state.with_untracked(|t| matches!(t, Thumb::Ready(_))) {
                store.thumbs_ready.update(|n| *n += 1);
            }
            s.state.set(Thumb::Ready(set));
        }
        ThumbEvent::None { id } => {
            PENDING.with(|p| p.borrow_mut().asked.remove(&id));
            slot(&store, id).state.set(Thumb::None);
        }
    });
}

/// A row with frames to show is on screen.
pub fn want(store: Store, id: FileId) {
    let s = slot(&store, id);
    if s.state.with_untracked(|t| *t != Thumb::Waiting) {
        return;
    }
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        p.drop.remove(&id);
        if !p.asked.contains(&id) {
            p.want.insert(id);
        }
    });
    schedule();
}

/// A row left the screen.
pub fn unwant(id: FileId) {
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if !p.want.remove(&id) && p.asked.contains(&id) {
            p.drop.insert(id);
        }
    });
    schedule();
}

fn schedule() {
    let go = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        let go = !p.scheduled;
        p.scheduled = true;
        go
    });
    if !go {
        return;
    }
    leptos::task::spawn_local(async {
        crate::dev::sleep(60).await;
        let (want, drop) = PENDING.with(|p| {
            let mut p = p.borrow_mut();
            p.scheduled = false;
            let want: Vec<FileId> = std::mem::take(&mut p.want).into_iter().collect();
            let drop: Vec<FileId> = std::mem::take(&mut p.drop).into_iter().collect();
            for id in &want {
                p.asked.insert(*id);
            }
            for id in &drop {
                p.asked.remove(id);
            }
            (want, drop)
        });
        #[derive(serde::Serialize)]
        struct Ids {
            ids: Vec<FileId>,
        }
        if !drop.is_empty() {
            tauri::fire("thumbs_cancel", Ids { ids: drop });
        }
        if !want.is_empty() {
            tauri::fire("thumbs_request", Ids { ids: want });
        }
    });
}

/// The URL of frame `i` of a set. Windows serves custom schemes as `http://<scheme>.localhost`.
pub fn url(key: &str, i: usize) -> String {
    let windows = web_sys::window()
        .and_then(|w| w.navigator().user_agent().ok())
        .is_some_and(|ua| ua.contains("Windows"));
    if windows {
        format!("http://thumb.localhost/{key}/{i}")
    } else {
        format!("thumb://localhost/{key}/{i}")
    }
}

/// The decoded image of frame `i`, made (and loading) on first use. `loaded` is bumped when it
/// finishes loading.
pub fn image(key: &str, i: usize, loaded: RwSignal<u32>) -> Option<HtmlImageElement> {
    let u = url(key, i);
    IMAGES.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(img) = c.0.get(&u).cloned() {
            // Most recently used goes to the back.
            if let Some(pos) = c.1.iter().position(|k| *k == u) {
                c.1.remove(pos);
            }
            c.1.push_back(u);
            return Some(img);
        }
        let img = HtmlImageElement::new().ok()?;
        let done = Closure::once_into_js(move || {
            loaded.try_update(|n| *n += 1);
        });
        img.set_onload(Some(done.unchecked_ref()));
        img.set_src(&u);
        c.0.insert(u.clone(), img.clone());
        c.1.push_back(u);
        while c.1.len() > MAX_IMAGES {
            if let Some(old) = c.1.pop_front() {
                c.0.remove(&old);
            }
        }
        Some(img)
    })
}

/// Images decoded now (for the measurements).
pub fn images_held() -> usize {
    IMAGES.with(|c| c.borrow().0.len())
}
