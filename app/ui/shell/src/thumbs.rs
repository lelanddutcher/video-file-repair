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
//! - **asks again when frames are gone.** If an image fails to load (the back-end's cache
//!   dropped the set), the file's slot goes back to waiting, so the row asks for frames again
//!   and the back-end makes them anew. A file is asked again at most [`MAX_RETRIES`] times in a row.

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

/// Times a file's frames are asked for again after its images failed to load.
const MAX_RETRIES: u8 = 2;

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
    /// Images that failed to load (their frames were gone from the back-end's cache).
    static IMAGE_ERRORS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The shell's store, for the image error handler.
    static STORE: std::cell::Cell<Option<Store>> = const { std::cell::Cell::new(None) };
    /// Frame sets (by key) whose images failed, and retries per file.
    static FAILED: RefCell<Retries> = RefCell::new(Retries::default());
    static PENDING: RefCell<Pending> = RefCell::new(Pending::default());
    static IMAGES: RefCell<(HashMap<String, HtmlImageElement>, VecDeque<String>)> =
        RefCell::new((HashMap::new(), VecDeque::new()));
}

/// Starts the frame stream from the back-end.
pub fn subscribe(store: Store) {
    STORE.with(|s| s.set(Some(store)));
    tauri::subscribe::<ThumbEvent>("thumbs_subscribe", "onEvent", move |ev| match ev {
        ThumbEvent::Ready { set } => {
            let id = set.id;
            PENDING.with(|p| p.borrow_mut().asked.remove(&id));
            // A set made again may fail again later; each new answer can be retried.
            FAILED.with(|f| f.borrow_mut().answered(&set.key));
            let s = slot(&store, id);
            if !s.state.with_untracked(|t| matches!(t, Thumb::Ready(_))) {
                store.thumbs_ready.update(|n| *n += 1);
            }
            s.state.set(Thumb::Ready(set));
            answered(store, id);
        }
        ThumbEvent::None { id } => {
            PENDING.with(|p| p.borrow_mut().asked.remove(&id));
            slot(&store, id).state.set(Thumb::None);
            answered(store, id);
        }
        ThumbEvent::Working { id } => {
            store.preview_work.update(|w| {
                if let Some(w) = w {
                    w.current = Some(id);
                }
            });
        }
    });
}

/// Frames being made now, for the progress bar: files answered and asked in this burst, and
/// the file a worker is on. `None` when nothing is waiting.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PreviewWork {
    pub done: usize,
    pub total: usize,
    pub current: Option<FileId>,
}

impl PreviewWork {
    /// Files were asked for (`want`) and dropped (`drop`); `left` are asked and not answered.
    /// `None` once nothing is left: the burst is over.
    pub fn asked(w: Option<Self>, want: usize, drop: usize, left: usize) -> Option<Self> {
        if left == 0 {
            return None;
        }
        let mut x = w.unwrap_or_default();
        x.total = (x.total + want).saturating_sub(drop).max(x.done + left);
        Some(x)
    }

    /// File `id` was answered; `left` are still asked.
    pub fn answered(w: Option<Self>, id: FileId, left: usize) -> Option<Self> {
        let mut x = w?;
        if left == 0 {
            return None;
        }
        x.done = (x.done + 1).min(x.total);
        if x.current == Some(id) {
            x.current = None;
        }
        Some(x)
    }
}

/// Counts an answer for the progress bar.
fn answered(store: Store, id: FileId) {
    let left = PENDING.with(|p| p.borrow().asked.len());
    store
        .preview_work
        .update(|w| *w = PreviewWork::answered(*w, id, left));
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
        let left = PENDING.with(|p| p.borrow().asked.len());
        if let Some(store) = STORE.with(|s| s.get()) {
            store
                .preview_work
                .update(|w| *w = PreviewWork::asked(*w, want.len(), drop.len(), left));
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
pub fn image(id: FileId, key: &str, i: usize, loaded: RwSignal<u32>) -> Option<HtmlImageElement> {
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
            // Frames that load show the set is whole again: its retries start over.
            FAILED.with(|f| f.borrow_mut().loaded(id));
            loaded.try_update(|n| *n += 1);
        });
        img.set_onload(Some(done.unchecked_ref()));
        let (k, url) = (key.to_string(), u.clone());
        let failed = Closure::once_into_js(move || {
            IMAGE_ERRORS.with(|e| e.set(e.get() + 1));
            IMAGES.with(|c| {
                let mut c = c.borrow_mut();
                c.0.remove(&url);
                c.1.retain(|x| *x != url);
            });
            if let Some(store) = STORE.with(|s| s.get()) {
                image_failed(store, id, k);
            }
        });
        img.set_onerror(Some(failed.unchecked_ref()));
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

/// One of a file's images failed to load: its frames are gone from the back-end's cache.
/// The file's slot goes back to waiting (the row on screen asks again), once per set, and at
/// most [`MAX_RETRIES`] times per file; after that the row keeps its plain bar.
pub fn image_failed(store: Store, id: FileId, key: String) {
    match FAILED.with(|f| f.borrow_mut().failed(id, key)) {
        Some(true) => forget(&store, id),
        Some(false) => {
            forget(&store, id);
            slot(&store, id).state.set(Thumb::None);
        }
        None => {}
    }
}

/// When to ask again for a file whose images failed to load.
#[derive(Default)]
struct Retries {
    /// Sets (by key) that failed and were not answered again yet.
    failed: std::collections::HashSet<String>,
    /// Failures in a row per file.
    tries: HashMap<FileId, u8>,
}

impl Retries {
    /// An image of set `key` failed. `None`: this set's failure was handled already (its other
    /// images fail too). `Some(true)`: ask again. `Some(false)`: give up on the file.
    fn failed(&mut self, id: FileId, key: String) -> Option<bool> {
        if !self.failed.insert(key) {
            return None;
        }
        let n = self.tries.entry(id).or_insert(0);
        *n += 1;
        Some(*n <= MAX_RETRIES)
    }

    /// The back-end answered with set `key` again: a later failure of it counts anew.
    fn answered(&mut self, key: &str) {
        self.failed.remove(key);
    }

    /// One of the file's images loaded: its failures in a row start over.
    fn loaded(&mut self, id: FileId) {
        self.tries.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_progress_counts_a_burst_and_ends_with_it() {
        let w = PreviewWork::asked(None, 10, 0, 10);
        assert_eq!(w.map(|w| (w.done, w.total)), Some((0, 10)));
        let mut w = w.map(|w| PreviewWork {
            current: Some(3),
            ..w
        });
        w = PreviewWork::answered(w, 3, 9);
        assert_eq!(
            w,
            Some(PreviewWork {
                done: 1,
                total: 10,
                current: None
            })
        );
        // Rows scrolled away are dropped; new rows add to the total.
        w = PreviewWork::asked(w, 4, 5, 8);
        assert_eq!(w.map(|w| (w.done, w.total)), Some((1, 9)));
        assert_eq!(
            PreviewWork::answered(w, 5, 0),
            None,
            "the last answer hides the bar"
        );
    }

    #[test]
    fn a_failed_set_is_asked_again_then_given_up() {
        let mut r = Retries::default();
        let id: FileId = 7;
        assert_eq!(r.failed(id, "a".into()), Some(true));
        // The set's other frames fail too: handled once.
        assert_eq!(r.failed(id, "a".into()), None);
        r.answered("a");
        assert_eq!(r.failed(id, "a".into()), Some(true));
        r.answered("a");
        assert_eq!(
            r.failed(id, "a".into()),
            Some(false),
            "a file that keeps failing stops"
        );
        // Frames that load reset the count: a later eviction is retried again.
        r.loaded(id);
        r.answered("a");
        assert_eq!(r.failed(id, "a".into()), Some(true));
    }
}

/// Images decoded now (for the measurements).
pub fn images_held() -> usize {
    IMAGES.with(|c| c.borrow().0.len())
}

/// Images that failed to load since the page started (for the measurements).
pub fn image_errors() -> u32 {
    IMAGE_ERRORS.with(|e| e.get())
}
