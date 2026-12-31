//! The page's copy of the job, and the UI state, as Leptos signals.
//!
//! A **signal** is a value that remembers who read it. When it changes, only the code that read
//! it runs again: one row's text, not the page. The store holds:
//!
//! - one `RwSignal<FileRow>` per file, so a progress update redraws one row;
//! - `epoch`, bumped when a change can move rows (a status, a camera, a new file). The list's
//!   layout (filter, sort, group) depends on `epoch`, not on every row, so progress ticks do not
//!   re-sort 2,000 rows;
//! - the job view and the UI choices (filter, sort, selection, theme).
//!
//! Every signal is a small `Copy` handle, so `Store` is `Copy` and goes into closures freely.

use std::collections::{BTreeSet, HashMap, HashSet};

use job_protocol::i18n::{self, Lang};
use job_protocol::{FileId, FileRow, JobEvent, JobView, Phase, Status};
use leptos::html;
use leptos::prelude::*;

use crate::model::{self, Filter, GroupBy, Metrics, Sort, Zoom};
use crate::thumbs::ThumbSlot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Strips,
    List,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
}

impl Theme {
    pub fn name(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Store {
    pub job: RwSignal<JobView>,
    /// The phase alone. The job view changes ten times a second while repairs run; code that
    /// only cares about the screen reads this, so it does not rerun on every progress tick.
    phase: Memo<Phase>,
    rows: StoredValue<HashMap<FileId, RwSignal<FileRow>>>,
    /// File ids in arrival order.
    pub ids: RwSignal<Vec<FileId>>,
    /// Bumped when rows may need to move (see the module notes).
    pub epoch: RwSignal<u64>,
    /// A snapshot arrived at least once.
    pub loaded: RwSignal<bool>,

    pub view: RwSignal<View>,
    /// The Strips view's zoom stop (0 = densest barcode, [`Zoom::MAX`] = full rows).
    pub zoom: RwSignal<u8>,
    /// The scrolling area's width, for redrawing strips on resize.
    pub wall_width: RwSignal<f64>,
    pub group: RwSignal<GroupBy>,
    pub sort: RwSignal<Option<Sort>>,
    pub status_filter: RwSignal<Option<Status>>,
    pub query: RwSignal<String>,
    pub camera_filter: RwSignal<Option<String>>,
    pub folder_filter: RwSignal<Option<String>>,
    pub collapsed: RwSignal<HashSet<String>>,
    pub closed_folders: RwSignal<HashSet<String>>,
    /// Camera groups closed in the rail (by group name).
    pub closed_cameras: RwSignal<HashSet<String>>,
    pub selected: RwSignal<Option<FileId>>,
    /// More files chosen with ⌘-click or ⇧-click, for the bulk actions. The inspector shows
    /// `selected`.
    pub picked: RwSignal<BTreeSet<FileId>>,
    /// Preview frames and waveforms are on.
    pub previews: RwSignal<bool>,
    /// Strips are drawn to one time scale across files (the longest fills the row). Off: each
    /// strip fills the row, scaled to its own length.
    pub to_scale: RwSignal<bool>,
    /// The text screen readers hear (an `aria-live` region).
    pub live: RwSignal<String>,
    /// Bumped when the web view may have dropped what its canvases showed (its GPU process
    /// restarted, the window came back from hiding or sleep). Every canvas redraws.
    pub repaint: RwSignal<u32>,
    /// Preview frames by file (made lazily for rows on screen).
    pub thumbs: StoredValue<HashMap<FileId, ThumbSlot>>,
    /// Files whose frames are ready, for the "Previews 19 / 1,284" counter.
    pub thumbs_ready: RwSignal<usize>,
    /// A short message at the bottom of the window ("Used for Canon EOS R5"), and whether it
    /// is good news.
    pub flash: RwSignal<Option<(String, bool)>>,
    /// The camera group whose clip slot a dragged file is over.
    pub drop_target: RwSignal<Option<String>>,
    /// The shell's owner: signals that outlive the component that made them (a row's preview
    /// slot) are made under it, so they are not disposed when the row scrolls away.
    pub owner: StoredValue<Option<Owner>, LocalStorage>,
    pub theme: RwSignal<Theme>,
    /// The language the page is drawn in. Change it with [`crate::set_language`].
    pub lang: RwSignal<Lang>,
    pub dragging: RwSignal<bool>,
    pub settings_open: RwSignal<bool>,
    /// The agent screen is open (`agent.rs`), and what the back-end says about agent mode.
    pub agent_open: RwSignal<bool>,
    pub agent: RwSignal<job_protocol::agent::AgentView>,
    /// The file in the player (`player.rs`).
    pub playing: RwSignal<Option<FileId>>,
    /// The file whose "Report this" window is open (`report.rs`).
    pub report: RwSignal<Option<FileId>>,
    /// The file whose "Share camera settings" window is open (`share.rs`).
    pub sharing: RwSignal<Option<FileId>>,
    /// "What to do right now" is open (`advice.rs`).
    pub advice_open: RwSignal<bool>,
    pub card_notice_hidden: RwSignal<bool>,
    /// "Move damaged files" is open (`moving.rs`).
    pub move_open: RwSignal<Option<crate::moving::Open>>,
    pub moved_notice_hidden: RwSignal<bool>,
    /// The scrollbar thumb's state for screenshots (dev runs only): "hover" or "drag".
    pub thumb_demo: RwSignal<Option<&'static str>>,
    /// Preview frames being made now (the progress bar).
    pub preview_work: RwSignal<Option<crate::thumbs::PreviewWork>>,
    /// The sidebar (cameras and folders) is hidden: View → Show or Hide Sidebar.
    pub rail_hidden: RwSignal<bool>,
    /// The walkthrough's current coach mark (`tour.rs`), or `None`.
    pub tour: RwSignal<Option<usize>>,
    pub notice_hidden: RwSignal<bool>,

    /// The list's scroll offset and viewport height, in CSS pixels.
    pub scroll_top: RwSignal<f64>,
    pub viewport: RwSignal<f64>,
    pub wall: NodeRef<html::Div>,
    pub filter_input: NodeRef<html::Input>,
}

/// The Strips' item heights: the wall at the smallest zoom (no band: the inspector shows the
/// file), sized to fill the area ([`model::wall_fit`]), else rows with the band under the
/// selected one.
fn strips_metrics(
    z: Zoom,
    selected: Option<FileId>,
    width: f64,
    height: f64,
    groups: impl FnOnce() -> (Vec<usize>, f64),
) -> Metrics {
    if z.wall() {
        let (sizes, header) = groups();
        let (pitch, cols) = model::wall_fit(&sizes, header, width, height);
        Metrics {
            row_h: pitch,
            band: None,
            cols,
        }
    } else {
        Metrics {
            row_h: z.row_h(),
            band: selected,
            cols: 1,
        }
    }
}

/// A remembered on/off choice of this computer.
pub fn stored_flag(key: &str, default: bool) -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(key).ok().flatten())
        .map_or(default, |v| v == "on")
}

/// Remembers an on/off choice on this computer.
pub fn save_flag(key: &str, on: bool) {
    if let Some(Ok(Some(s))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = s.set_item(key, if on { "on" } else { "off" });
    }
}

fn stored_previews() -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item("previews").ok().flatten())
        .is_none_or(|v| v != "off")
}

impl Store {
    pub fn new(theme: Theme) -> Store {
        let job = RwSignal::new(JobView::default());
        Store {
            job,
            phase: Memo::new(move |_| job.with(|j| j.phase)),
            rows: StoredValue::new(HashMap::new()),
            ids: RwSignal::new(Vec::new()),
            epoch: RwSignal::new(0),
            loaded: RwSignal::new(false),
            view: RwSignal::new(View::Strips),
            zoom: RwSignal::new(Zoom::MAX),
            wall_width: RwSignal::new(800.0),
            group: RwSignal::new(GroupBy::Camera),
            sort: RwSignal::new(None),
            status_filter: RwSignal::new(None),
            query: RwSignal::new(String::new()),
            camera_filter: RwSignal::new(None),
            folder_filter: RwSignal::new(None),
            collapsed: RwSignal::new(HashSet::new()),
            closed_folders: RwSignal::new(HashSet::new()),
            closed_cameras: RwSignal::new(HashSet::new()),
            selected: RwSignal::new(None),
            picked: RwSignal::new(BTreeSet::new()),
            previews: RwSignal::new(stored_previews()),
            to_scale: RwSignal::new(stored_flag("toScale", false)),
            live: RwSignal::new(String::new()),
            repaint: RwSignal::new(0),
            thumbs: StoredValue::new(HashMap::new()),
            thumbs_ready: RwSignal::new(0),
            flash: RwSignal::new(None),
            drop_target: RwSignal::new(None),
            owner: StoredValue::new_local(Owner::current()),
            theme: RwSignal::new(theme),
            lang: RwSignal::new(i18n::current()),
            dragging: RwSignal::new(false),
            settings_open: RwSignal::new(false),
            agent_open: RwSignal::new(false),
            agent: RwSignal::new(Default::default()),
            playing: RwSignal::new(None),
            report: RwSignal::new(None),
            sharing: RwSignal::new(None),
            advice_open: RwSignal::new(false),
            card_notice_hidden: RwSignal::new(false),
            move_open: RwSignal::new(None),
            moved_notice_hidden: RwSignal::new(false),
            thumb_demo: RwSignal::new(None),
            preview_work: RwSignal::new(None),
            rail_hidden: RwSignal::new(stored_flag("railHidden", false)),
            tour: RwSignal::new(None),
            notice_hidden: RwSignal::new(false),
            scroll_top: RwSignal::new(0.0),
            viewport: RwSignal::new(600.0),
            wall: NodeRef::new(),
            filter_input: NodeRef::new(),
        }
    }

    /// The signal of one row.
    pub fn row(&self, id: FileId) -> Option<RwSignal<FileRow>> {
        self.rows.with_value(|m| m.get(&id).copied())
    }

    /// Runs `f` over every row without subscribing to them (callers depend on `epoch`).
    pub fn with_rows<T>(&self, f: impl FnOnce(&mut dyn Iterator<Item = FileRow>) -> T) -> T {
        let ids = self.ids.get_untracked();
        self.rows.with_value(|m| {
            let mut it = ids
                .iter()
                .filter_map(|id| m.get(id))
                .map(|s| s.get_untracked());
            f(&mut it)
        })
    }

    /// Applies one event from the back-end.
    pub fn apply(&self, ev: JobEvent) {
        match ev {
            JobEvent::Snapshot { job, files } => {
                let mut map = HashMap::with_capacity(files.len());
                let ids: Vec<FileId> = files.iter().map(|f| f.id).collect();
                // Reuse the signals of rows the page already has.
                let old = self.rows.with_value(|m| m.clone());
                for f in files {
                    match old.get(&f.id) {
                        Some(s) => {
                            if s.get_untracked() != f {
                                s.set(f.clone());
                            }
                            map.insert(f.id, *s);
                        }
                        None => {
                            map.insert(f.id, RwSignal::new(f));
                        }
                    }
                }
                self.rows.set_value(map);
                if let Some(sel) = self.selected.get_untracked()
                    && !ids.contains(&sel)
                {
                    self.selected.set(None);
                }
                self.ids.set(ids);
                self.job.set(job);
                self.epoch.update(|e| *e += 1);
                self.loaded.set(true);
            }
            JobEvent::Changed { job, files } => {
                let mut moved = false;
                let mut added = Vec::new();
                for f in files {
                    match self.row(f.id) {
                        Some(s) => {
                            let old = s.get_untracked();
                            if old.status != f.status {
                                // A new result makes new frames (a new output file).
                                crate::thumbs::forget(self, f.id);
                            }
                            if old.status != f.status
                                || old.camera != f.camera
                                || old.seconds != f.seconds
                                || old.folder != f.folder
                                || old.moved != f.moved
                            {
                                moved = true;
                            }
                            if old != f {
                                s.set(f);
                            }
                        }
                        None => {
                            added.push(f.id);
                            let id = f.id;
                            let sig = RwSignal::new(f);
                            self.rows.update_value(|m| {
                                m.insert(id, sig);
                            });
                        }
                    }
                }
                if !added.is_empty() {
                    self.ids.update(|ids| ids.extend(added));
                    moved = true;
                }
                if self.job.with_untracked(|j| *j != job) {
                    self.job.set(job);
                }
                if moved {
                    self.epoch.update(|e| *e += 1);
                }
            }
        }
    }

    pub fn filter(&self) -> Filter {
        Filter {
            status: self.status_filter.get(),
            query: self.query.get().trim().to_lowercase(),
            camera: self.camera_filter.get(),
            folder: self.folder_filter.get(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase.get()
    }

    /// Item heights of the current view: List rows, or Strips rows at the zoom with the detail
    /// band under the selected row.
    pub fn metrics(&self) -> Metrics {
        match self.view.get() {
            View::List => Metrics::LIST,
            View::Strips => strips_metrics(
                Zoom(self.zoom.get()),
                self.selected.get(),
                self.wall_width.get(),
                self.viewport.get(),
                || {
                    self.epoch.track();
                    let (f, g, c) = (self.filter(), self.group.get(), self.collapsed.get());
                    self.wall_groups(&f, g, &c)
                },
            ),
        }
    }

    /// The group sizes and the height of their headers, for the wall.
    fn wall_groups(
        &self,
        f: &Filter,
        g: GroupBy,
        collapsed: &HashSet<String>,
    ) -> (Vec<usize>, f64) {
        let sizes = self.with_rows(|rows| {
            let v: Vec<FileRow> = rows.collect();
            model::group_sizes(v.iter(), f, g, collapsed)
        });
        let header = if g == GroupBy::Flat {
            0.0
        } else {
            sizes.len() as f64 * model::GROUP_H
        };
        (sizes, header)
    }

    /// Like [`Store::metrics`], without subscribing.
    pub fn metrics_untracked(&self) -> Metrics {
        match self.view.get_untracked() {
            View::List => Metrics::LIST,
            View::Strips => strips_metrics(
                Zoom(self.zoom.get_untracked()),
                self.selected.get_untracked(),
                self.wall_width.get_untracked(),
                self.viewport.get_untracked(),
                || {
                    let f = Filter {
                        status: self.status_filter.get_untracked(),
                        query: self.query.get_untracked().trim().to_lowercase(),
                        camera: self.camera_filter.get_untracked(),
                        folder: self.folder_filter.get_untracked(),
                    };
                    let (g, c) = (self.group.get_untracked(), self.collapsed.get_untracked());
                    self.wall_groups(&f, g, &c)
                },
            ),
        }
    }

    /// The files the bulk actions act on: the picked ones, else the selected one.
    pub fn chosen(&self) -> Vec<FileId> {
        let p = self.picked.get_untracked();
        if p.is_empty() {
            self.selected.get_untracked().into_iter().collect()
        } else {
            p.into_iter().collect()
        }
    }

    /// A message at the bottom of the window for a few seconds.
    pub fn say(&self, text: impl Into<String>, ok: bool) {
        let text = text.into();
        self.live.set(text.clone());
        self.flash.set(Some((text.clone(), ok)));
        let flash = self.flash;
        leptos::task::spawn_local(async move {
            crate::dev::sleep(6000).await;
            if flash.with_untracked(|f| f.as_ref().is_some_and(|f| f.0 == text)) {
                flash.set(None);
            }
        });
    }

    /// The sticky header above the items: the List's column header; the Strips have none.
    pub fn head_h(&self) -> f64 {
        match self.view.get() {
            View::List => model::HEAD_H,
            View::Strips => 0.0,
        }
    }

    pub fn head_h_untracked(&self) -> f64 {
        match self.view.get_untracked() {
            View::List => model::HEAD_H,
            View::Strips => 0.0,
        }
    }
}
