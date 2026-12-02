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

use std::collections::{HashMap, HashSet};

use job_protocol::{FileId, FileRow, JobEvent, JobView, Phase, Status};
use leptos::html;
use leptos::prelude::*;

use crate::model::{self, Filter, GroupBy, Metrics, Sort, Zoom};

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
    pub selected: RwSignal<Option<FileId>>,
    pub theme: RwSignal<Theme>,
    pub dragging: RwSignal<bool>,
    pub settings_open: RwSignal<bool>,
    pub notice_hidden: RwSignal<bool>,

    /// The list's scroll offset and viewport height, in CSS pixels.
    pub scroll_top: RwSignal<f64>,
    pub viewport: RwSignal<f64>,
    pub wall: NodeRef<html::Div>,
    pub filter_input: NodeRef<html::Input>,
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
            selected: RwSignal::new(None),
            theme: RwSignal::new(theme),
            dragging: RwSignal::new(false),
            settings_open: RwSignal::new(false),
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
                            if old.status != f.status
                                || old.camera != f.camera
                                || old.seconds != f.seconds
                                || old.folder != f.folder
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
            View::Strips => Metrics {
                row_h: Zoom(self.zoom.get()).row_h(),
                band: self.selected.get(),
            },
        }
    }

    /// Like [`Store::metrics`], without subscribing.
    pub fn metrics_untracked(&self) -> Metrics {
        match self.view.get_untracked() {
            View::List => Metrics::LIST,
            View::Strips => Metrics {
                row_h: Zoom(self.zoom.get_untracked()).row_h(),
                band: self.selected.get_untracked(),
            },
        }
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
