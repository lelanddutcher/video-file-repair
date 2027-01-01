//! The job model: one set of dropped files that are repaired together.
//!
//! The job lives here, in the back-end; the page keeps a copy built from events
//! (`docs/design/job-model.md`). The pieces:
//!
//! - [`Job`]: the files and their state, behind one `Mutex`. It is the source of truth.
//! - **Workers.** Folder walks run on their own threads ([`walk`]). A fixed set of diagnose
//!   workers reads each found file (about a second each). Up to [`MAX_REPAIRS`] repair workers
//!   take files from the queue; the setting "repairs at once" says how many may work. Every
//!   worker runs at low priority ([`priority`]). Workers wait on one `Condvar` and are woken
//!   when work arrives or a setting changes.
//! - **Events.** Nothing is sent from the workers. They mark rows dirty, and one emitter
//!   thread sends the dirty rows to the page at most 10 times a second (one
//!   `JobEvent::Changed`). 2,000 files finishing quickly still make 10 messages a second.
//! - **Persistence.** The same emitter thread writes the job file after a change, at most twice
//!   a second ([`persist`]). After a crash, files that were repairing go back to the queue and
//!   their partial outputs are deleted; the job opens paused.
//!
//! - **Moving.** "Move damaged files" ([`moving`]) changes where originals are, never what is in
//!   them, and only when the person asks.
//!
//! Like `engine`, this module never opens an input for writing. Repairs go through
//! `engine::general::fix_file`, outputs are planned by `engine::output`.

pub mod clips;
pub mod commands;
pub mod compare;
mod drive;
mod export;
pub mod fingerprint;
pub mod media;
mod moving;
mod persist;
pub mod player;
mod priority;
pub mod rates;
mod relocate;
mod report;
pub mod walk;

#[cfg(test)]
mod auto_tests;
#[cfg(test)]
mod move_tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use footagefix_core::pipeline::LossKind;
use footagefix_core::repair::ReferenceSource;
use job_protocol::i18n::{self, LangChoice};
use job_protocol::{
    Attempt, ClipCheck, ClipSlot, DetailAction, FileDetail, FileId, FileRow, JobEvent, JobView,
    Lost, MethodPlan, Outcome, OutputMode, Phase, PlayerMark, RepairView, ScanView, Settings, Span,
    Status, Track,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;

use crate::engine::general::{self, ClipNeed, FixOutcome, FixProgress, JobDiagnosis};
use crate::engine::{AppError, output};
pub use fingerprint::UNKNOWN_CAMERA;

/// Repair worker threads. The "repairs at once" setting (1 to this) says how many may work.
pub const MAX_REPAIRS: usize = 4;
/// How often the emitter thread looks for changes to send.
const EVENT_INTERVAL: Duration = Duration::from_millis(100);
/// The job file is written at most this often.
const SAVE_INTERVAL: Duration = Duration::from_millis(500);
/// A repairing row's progress is updated at most this often.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);
/// While a walk runs, a folder is settled only after no new file came from it for this long
/// ("Repair as files are found", [`Job::settled`]).
const SETTLE_QUIET: Duration = Duration::from_secs(2);
/// [`Job::auto_queue`] runs at most this often.
const AUTO_INTERVAL: Duration = Duration::from_millis(250);

// ---------------------------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------------------------

/// One file of the job: its row for the page plus what the back-end needs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRec {
    pub row: FileRow,
    pub path: PathBuf,
    /// The file was named in a drop (not found in a folder).
    #[serde(default)]
    pub dropped: bool,
    /// Nothing can be repaired without a healthy clip.
    #[serde(default)]
    pub needs_clip: bool,
    /// A healthy clip would help: the recording was cut off before its index was saved and
    /// no clip sits beside it, so the repair guesses the codec settings.
    #[serde(default)]
    pub clip_helps: bool,
    /// The repair methods the diagnosis planned to run (for the progress estimate).
    #[serde(default)]
    pub planned: u32,
    /// The output the repair writes or wrote.
    #[serde(default)]
    pub output: Option<PathBuf>,
    #[serde(default)]
    pub output_notice: Option<String>,
    /// The healthy clip the diagnosis or repair uses.
    #[serde(default)]
    pub clip: Option<PathBuf>,
    /// `clip` was found by the diagnosis in the file's folder, not chosen by the person.
    /// A found clip is a suggestion: the repair searches for a fitting clip and can fall
    /// back to the built-in profiles.
    #[serde(default)]
    pub clip_found: bool,
    /// The camera group from the file's own signals, before healthy files beside it were
    /// asked ([`fingerprint::adopt_from_siblings`]).
    #[serde(default)]
    pub own_camera: Option<String>,
    /// The recording mode ("H.264 1920 × 1080 25p").
    #[serde(default)]
    pub mode: Option<String>,
    /// The sound ("AAC 48 kHz stereo"), for checking a healthy clip.
    #[serde(default)]
    pub sound: Option<String>,
    /// For a file dropped alone: the camera the healthy files in its folder (not in the job)
    /// name ([`fingerprint::adopt_from_siblings`]).
    #[serde(default)]
    pub sibling_camera: Option<String>,
    /// The file type signature (`ftyp` brands and minor version) of a camera model.
    #[serde(default)]
    pub signature: Option<String>,
    /// The camera that named files elsewhere in the job with the same signature agree on
    /// ([`fingerprint::adopt_by_signature`]).
    #[serde(default)]
    pub job_camera: Option<String>,
    /// Clips the last repair turned away only by checks that can be wrong (frame rate,
    /// recording mode, padding). The inspector offers each with "Use this clip anyway".
    #[serde(default)]
    pub use_anyway: Vec<PathBuf>,
    /// The person pressed "Use this clip anyway": repairs use this clip with the override, as
    /// the CLI's `--use-anyway` does. Saved with the job, so a reopened job keeps it.
    #[serde(default)]
    pub forced_clip: Option<PathBuf>,
    /// The frame rate the person chose (`"30000/1001"`): repairs use it ([`rates`]).
    #[serde(default)]
    pub frame_rate: Option<String>,
    /// Results of other methods, to compare ([`compare`]).
    #[serde(default)]
    pub others: Vec<compare::Other>,
    /// Times a "Not read" file was read again by itself ([`JobHandle::reread_unread`]).
    #[serde(default)]
    pub read_tries: u8,
    /// The person moved the file out of the way ([`moving`]): where it was. `path` is where it is.
    #[serde(default)]
    pub moved_from: Option<moving::Place>,
}

impl FileRec {
    /// Where the camera (or the person) put the file: its name and folder say what it is and where
    /// its repaired copy belongs, also after it moved out of the way.
    fn first_path(&self) -> &Path {
        self.moved_from.as_ref().map_or(&self.path, |p| &p.from)
    }

    /// Sets the clip a repair uses: a clip the person chose to use anyway, else the camera
    /// group's clip, else the one the diagnosis found. Returns true when the repair must use
    /// it with the override ("Use this clip anyway").
    fn choose_repair_clip(&mut self, group_clip: Option<PathBuf>) -> bool {
        if let Some(c) = &self.forced_clip {
            self.clip = Some(c.clone());
            self.clip_found = false;
            return true;
        }
        if group_clip.is_some() {
            self.clip = group_clip;
            self.clip_found = false;
        }
        false
    }

    /// A clip is wanted for this file now: it cannot be repaired without one, or a clip would
    /// help and the file is not repaired yet, or its repair failed or came back in part.
    fn wants_clip(&self) -> bool {
        self.row.status == Status::NeedsClip
            || (self.needs_clip && self.row.status == Status::Ready)
            || (self.clip_helps
                && matches!(
                    self.row.status,
                    Status::Ready | Status::Failed | Status::Partly
                ))
    }
}

/// The repair queue's current run: from "Repair" until the queue is empty.
#[derive(Debug, Default)]
struct Run {
    total: u32,
    done: u32,
    total_bytes: u64,
    done_bytes: u64,
    /// When the queue last started or resumed; `None` while paused or idle.
    started: Option<Instant>,
    /// Time worked before the last pause.
    before: Duration,
}

impl Run {
    fn elapsed(&self) -> Duration {
        self.before + self.started.map_or(Duration::ZERO, |s| s.elapsed())
    }
}

/// The job notice when ffmpeg cannot be found.
pub const TOOLS_MISSING: &str = "The video checker (ffmpeg) is missing, so repaired files are not \
     checked and no preview frames are made. Repairs still work. Reinstall FootageFix to fix this.";

/// The job. Every field is guarded by [`Shared::job`].
#[derive(Default)]
pub struct Job {
    files: BTreeMap<FileId, FileRec>,
    by_path: HashSet<PathBuf>,
    next_id: FileId,
    roots: Vec<PathBuf>,
    /// A root is on a camera's memory card ([`output::card_root`]).
    on_card: bool,
    clips: BTreeMap<String, PathBuf>,
    settings: Settings,
    /// Folder walks still running.
    walkers: usize,
    /// Every walk finished.
    walked: bool,
    /// The folder the walk or the diagnosis is in, for the footer.
    current: String,
    diag_q: VecDeque<FileId>,
    repair_q: VecDeque<FileId>,
    paused: bool,
    run: Run,
    /// A repair has run in this job.
    ran: bool,
    notice: Option<String>,
    /// ffmpeg is not there: repairs are not decode-checked and no previews are made.
    tools_missing: bool,
    /// Rows to send in the next event.
    dirty: BTreeSet<FileId>,
    /// The job view changed.
    view_dirty: bool,
    /// The whole job must be sent (subscribe, files removed, new job).
    snapshot: bool,
    /// The job file must be written.
    save_dirty: bool,
    /// Cancel flags of files in work.
    cancels: BTreeMap<FileId, Arc<AtomicBool>>,
    /// Stops the folder walks.
    scan_cancel: Arc<AtomicBool>,
    /// Bumped by "new job"; a worker that started on the old job drops its result.
    generation: u64,
    /// A synthetic job for performance tests: never saved, never repaired.
    synthetic: bool,
    /// Healthy clips the search found, by camera group (suggested, not used until chosen).
    found: BTreeMap<String, clips::Found>,
    /// Clips the search looked at, by camera group.
    checked: BTreeMap<String, u32>,
    /// The group whose clip search is running.
    searching: Option<String>,
    /// Groups searched, with the number of files that needed a clip then. A group is searched
    /// again when more of its files need one.
    searched: BTreeMap<String, usize>,
    /// Why the last clip given for a group was refused.
    refused: BTreeMap<String, String>,
    /// Files read again because their group got a clip, to queue once they are Ready
    /// ("Retry with a clip").
    queue_when_read: BTreeSet<FileId>,
    /// Camera found from the healthy files in a folder, by folder (files dropped alone).
    folder_cameras: BTreeMap<PathBuf, Vec<(String, Option<String>)>>,
    /// This job repairs each file as soon as its diagnosis is settled, while the scan goes on
    /// ([`Job::auto_queue`]).
    auto_repair: bool,
    /// The scan (a walk, or a file being read) is running. Refreshed by the event thread, so
    /// workers can read it without walking every file.
    scan_busy: bool,
    /// When a walk last added a file to each folder (cleared when the walks end).
    folder_added: HashMap<String, Instant>,
    /// Something changed that can settle a file: [`Job::auto_queue`] runs on the next tick.
    auto_check: bool,
    /// Folders the walk could not open (their labels, at most [`walk::MAX_UNREADABLE`]), and
    /// how many in all.
    unreadable: Vec<String>,
    unreadable_count: u64,
    /// Damaged files are being moved: nothing is read or repaired until that is over.
    moving: Option<moving::Moving>,
    /// Files and folders dropped while files were moving. They are added when the move is over.
    dropped_while_moving: Vec<PathBuf>,
    /// Folders this job moved files to. Saved before the first file goes, so that a crash in the
    /// middle can be put right ([`moving::reconcile`]).
    move_folders: BTreeSet<PathBuf>,
    /// The move to end after a restart ([`JobHandle::finish_move`]).
    unfinished: Option<moving::InFlight>,
}

impl Job {
    fn touch(&mut self, id: FileId) {
        self.dirty.insert(id);
        self.save_dirty = true;
    }

    fn set_status(&mut self, id: FileId, status: Status) {
        if let Some(f) = self.files.get_mut(&id) {
            f.row.status = status;
            f.row.progress = 0.0;
        }
        self.touch(id);
    }

    /// Gives the files of `folder` with no camera of their own the camera of the healthy files
    /// beside them ([`fingerprint::adopt_from_siblings`]).
    fn adopt_cameras(&mut self, folder: &str) {
        let ids: Vec<FileId> = self
            .files
            .iter()
            .filter(|(_, f)| f.row.folder == folder && f.own_camera.is_some())
            .map(|(id, _)| *id)
            .collect();
        let members: Vec<fingerprint::Member<'_>> = ids
            .iter()
            .map(|id| {
                let f = &self.files[id];
                fingerprint::Member {
                    folder: &f.row.folder,
                    mode: f.mode.as_deref(),
                    // A model the job-wide signature gave counts as the file's own, so files
                    // beside it with no signature (a zeroed header) can take it.
                    own: f
                        .job_camera
                        .as_deref()
                        .or(f.own_camera.as_deref())
                        .unwrap_or(""),
                }
            })
            .collect();
        let got = fingerprint::adopt_from_siblings(&members);
        for (id, cam) in ids.into_iter().zip(got) {
            let f = self.files.get_mut(&id).expect("listed");
            let want = fingerprint::shown(
                &cam.or_else(|| f.sibling_camera.clone())
                    .or_else(|| f.job_camera.clone())
                    .unwrap_or_else(|| f.own_camera.clone().unwrap_or_default()),
                f.mode.as_deref(),
            );
            if f.row.camera != want {
                f.row.camera = want;
                self.touch(id);
            }
        }
    }

    /// Gives files with only a maker (or no camera) the camera model that named files with the
    /// same file type signature elsewhere in the job agree on ([`fingerprint::adopt_by_signature`]).
    fn adopt_by_signature(&mut self, signature: &str) {
        let ids: Vec<FileId> = self
            .files
            .iter()
            .filter(|(_, f)| f.signature.as_deref() == Some(signature) && f.own_camera.is_some())
            .map(|(id, _)| *id)
            .collect();
        let owns: Vec<&str> = ids
            .iter()
            .map(|id| self.files[id].own_camera.as_deref().unwrap_or(""))
            .collect();
        let got = fingerprint::adopt_by_signature(&owns);
        let mut folders = BTreeSet::new();
        for (id, cam) in ids.into_iter().zip(got) {
            let f = self.files.get_mut(&id).expect("listed");
            if f.job_camera != cam {
                f.job_camera = cam;
                folders.insert(f.row.folder.clone());
            }
        }
        for folder in folders {
            self.adopt_cameras(&folder);
        }
    }

    fn count(&self, s: Status) -> usize {
        self.files.values().filter(|f| f.row.status == s).count()
    }

    fn phase(&self) -> Phase {
        if self.files.is_empty() && self.walkers == 0 {
            return Phase::Empty;
        }
        let working = self
            .files
            .values()
            .any(|f| matches!(f.row.status, Status::Waiting | Status::Repairing));
        if working {
            return Phase::Repairing;
        }
        if self.walkers > 0 || self.files.values().any(|f| f.row.status == Status::Reading) {
            return Phase::Scanning;
        }
        if self.ran && self.count(Status::Ready) == 0 {
            Phase::Done
        } else {
            Phase::Ready
        }
    }

    fn view(&self) -> JobView {
        let mut folders = HashSet::new();
        for f in self.files.values() {
            folders.insert(f.row.folder.as_str());
        }
        let read = self
            .files
            .values()
            .filter(|f| f.row.status != Status::Reading)
            .count();
        let in_work: f64 = self
            .files
            .values()
            .filter(|f| f.row.status == Status::Repairing)
            .map(|f| f.row.size as f64 * f.row.progress as f64)
            .sum();
        let fraction = if self.run.total_bytes > 0 {
            ((self.run.done_bytes as f64 + in_work) / self.run.total_bytes as f64).clamp(0.0, 1.0)
        } else if self.run.total > 0 {
            self.run.done as f64 / self.run.total as f64
        } else {
            0.0
        };
        let elapsed = self.run.elapsed();
        let eta_seconds = (fraction > 0.02 && elapsed > Duration::from_secs(5))
            .then(|| (elapsed.as_secs_f64() * (1.0 - fraction) / fraction).round() as u64);
        // Camera groups, largest first; each with its clip, or the clip the search found.
        let mut cams: BTreeMap<&str, usize> = BTreeMap::new();
        let mut helps: BTreeMap<&str, u32> = BTreeMap::new();
        for f in self.files.values() {
            *cams.entry(f.row.camera.as_str()).or_default() += 1;
            if f.wants_clip() && f.row.status != Status::NeedsClip {
                *helps.entry(f.row.camera.as_str()).or_default() += 1;
            }
        }
        let mut cams: Vec<_> = cams.into_iter().collect();
        cams.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let clips = cams
            .into_iter()
            .map(|(cam, _)| {
                let found = self.found.get(cam);
                ClipSlot {
                    camera: cam.to_string(),
                    clip: self.clips.get(cam).map(|p| p.display().to_string()),
                    suggested: found.map(|f| f.path.display().to_string()),
                    found_why: found.map(|f| f.why.clone()),
                    searching: self.searching.as_deref() == Some(cam),
                    checked: self.checked.get(cam).copied().unwrap_or(0),
                    refused: self.refused.get(cam).cloned(),
                    helps: helps.get(cam).copied().unwrap_or(0),
                }
            })
            .collect();
        let reveal = match self.settings.output {
            OutputMode::Folder => self.settings.folder.clone(),
            OutputMode::NextToOriginal => self.roots.first().map(|r| {
                if r.is_dir() {
                    r.display().to_string()
                } else {
                    footagefix_core::volume::parent_dir(r).display().to_string()
                }
            }),
        };
        JobView {
            phase: self.phase(),
            title: title(&self.roots),
            scan: ScanView {
                found: self.files.len() as u32,
                folders: folders.len() as u32,
                read: read as u32,
                walked: self.walkers == 0,
                current: self.current.clone(),
            },
            repair: RepairView {
                done: self.run.done,
                total: self.run.total,
                fraction,
                eta_seconds,
                elapsed_seconds: elapsed.as_secs(),
                paused: self.paused,
            },
            clips,
            notice: self
                .notice
                .clone()
                .or_else(|| self.tools_missing.then(|| TOOLS_MISSING.to_string()))
                .or_else(|| self.unreadable_note()),
            settings: self.settings.clone(),
            reveal,
            auto_repair: self.auto_repair,
            on_card: self.on_card,
            system_language: Some(LangChoice::System.resolve(system_languages())),
            moving: self.moving.as_ref().map(|m| m.view),
            moved_to: self.moved_folders(),
        }
    }

    fn rows(&self) -> Vec<FileRow> {
        self.files.values().map(|f| f.row.clone()).collect()
    }

    /// Adds a found or dropped file unless the job has it already. Returns its id.
    fn add_file(&mut self, path: PathBuf, folder: String, dropped: bool) -> Option<FileId> {
        if !self.by_path.insert(path.clone()) {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let camera = fingerprint::camera_group(None, &path, None);
        self.files.insert(
            id,
            FileRec {
                row: FileRow {
                    id,
                    name,
                    folder,
                    camera,
                    size,
                    seconds: None,
                    status: Status::Reading,
                    progress: 0.0,
                    note: None,
                    line: "Reading the file".into(),
                    recording: None,
                    spans: Vec::new(),
                    moved: false,
                },
                path,
                dropped,
                needs_clip: false,
                clip_helps: false,
                planned: 0,
                output: None,
                output_notice: None,
                clip: None,
                clip_found: false,
                own_camera: None,
                mode: None,
                sound: None,
                sibling_camera: None,
                signature: None,
                job_camera: None,
                use_anyway: Vec::new(),
                forced_clip: None,
                frame_rate: None,
                others: Vec::new(),
                read_tries: 0,
                moved_from: None,
            },
        );
        self.diag_q.push_back(id);
        self.touch(id);
        Some(id)
    }

    /// Puts files in the repair queue, in list order, and starts a run if none is going.
    fn enqueue(&mut self, ids: &[FileId]) -> usize {
        // While files repair as they are found, the queue empties and fills again many times
        // during the scan: that is one run, so its counts keep growing.
        let same_run = self.auto_repair && self.scan_busy;
        self.enqueue_in(ids, same_run)
    }

    /// [`Job::enqueue`]; with `same_run`, an empty queue does not start the counts again.
    fn enqueue_in(&mut self, ids: &[FileId], same_run: bool) -> usize {
        let idle = !self
            .files
            .values()
            .any(|f| matches!(f.row.status, Status::Waiting | Status::Repairing));
        if idle && !same_run {
            self.run = Run::default();
        }
        // A file already in the queue or in work is never queued twice.
        let mut ids: Vec<FileId> = ids
            .iter()
            .copied()
            .filter(|id| {
                self.files
                    .get(id)
                    .is_some_and(|f| !matches!(f.row.status, Status::Waiting | Status::Repairing))
            })
            .collect();
        ids.sort_by(|a, b| {
            let (fa, fb) = (&self.files[a].row, &self.files[b].row);
            (fa.folder.as_str(), fa.name.as_str()).cmp(&(fb.folder.as_str(), fb.name.as_str()))
        });
        for &id in &ids {
            let size = self.files[&id].row.size;
            self.set_status(id, Status::Waiting);
            if let Some(f) = self.files.get_mut(&id) {
                f.row.line = "Waiting to repair".into();
                // A retried file loses its old result's spans until the new one is in.
                f.row.spans.clear();
                f.row.recording = None;
                f.row.note = None;
            }
            self.repair_q.push_back(id);
            self.run.total += 1;
            self.run.total_bytes = self.run.total_bytes.saturating_add(size);
        }
        if !ids.is_empty() {
            self.ran = true;
            if !self.paused && self.run.started.is_none() {
                self.run.started = Some(Instant::now());
            }
            self.view_dirty = true;
        }
        ids.len()
    }

    /// Puts a "Not read" file back in the reading queue. `by_hand` ("Read again") starts its
    /// count of automatic re-reads over.
    fn read_again(&mut self, id: FileId, by_hand: bool) {
        let Some(f) = self.files.get_mut(&id) else {
            return;
        };
        if f.row.status != Status::Unread {
            return;
        }
        f.read_tries = if by_hand { 0 } else { f.read_tries + 1 };
        f.row.line = "Reading the file".into();
        f.row.note = None;
        self.set_status(id, Status::Reading);
        self.diag_q.push_back(id);
        self.view_dirty = true;
        self.save_dirty = true;
    }

    /// Finishes one file of the run. `counted` is false for a file taken out of the run.
    fn finish_in_run(&mut self, id: FileId, counted: bool) {
        let size = self.files.get(&id).map_or(0, |f| f.row.size);
        if counted {
            self.run.done += 1;
            self.run.done_bytes = self.run.done_bytes.saturating_add(size);
        } else {
            self.run.total = self.run.total.saturating_sub(1);
            self.run.total_bytes = self.run.total_bytes.saturating_sub(size);
        }
        let busy = self
            .files
            .values()
            .any(|f| matches!(f.row.status, Status::Waiting | Status::Repairing));
        if !busy {
            if let Some(s) = self.run.started.take() {
                self.run.before += s.elapsed();
            }
            // A pause holds while files are still being found: the next file found waits.
            if !(self.auto_repair && self.scan_busy) {
                self.paused = false;
            }
        }
        self.view_dirty = true;
    }
}

impl Job {
    /// A walk runs, or a file is being read.
    fn scanning(&self) -> bool {
        self.walkers > 0 || self.files.values().any(|f| f.row.status == Status::Reading)
    }

    /// "Repair as files are found": queues every Ready file that is settled. Returns how many.
    /// Also refreshes [`Job::scan_busy`].
    fn auto_queue(&mut self, now: Instant) -> usize {
        self.scan_busy = self.scanning();
        if !self.auto_repair || self.synthetic {
            return 0;
        }
        let reading: HashSet<&str> = self
            .files
            .values()
            .filter(|f| f.row.status == Status::Reading)
            .map(|f| f.row.folder.as_str())
            .collect();
        let ids: Vec<FileId> = self
            .files
            .iter()
            .filter(|(id, f)| {
                f.row.status == Status::Ready
                    && !self.queue_when_read.contains(id)
                    && self.settled(f, &reading, now)
            })
            .map(|(id, _)| *id)
            .collect();
        // The last files settle when the scan has just ended. They belong to the same run, even
        // when every earlier repair is done already.
        self.enqueue_in(&ids, true)
    }

    /// True when a Ready file's diagnosis is final, so it may repair while the scan goes on.
    /// The rule (`docs/design/job-model.md`, "Repair as files are found"):
    ///
    /// 1. No file of its folder is being read. A folder's camera step
    ///    ([`fingerprint::adopt_from_siblings`]) runs each time one of its files is read, so
    ///    the file's camera group is final for its folder only then.
    /// 2. While a walk runs, no file was added to its folder for [`SETTLE_QUIET`] (the walk
    ///    may still be listing that folder).
    /// 3. While the scan runs and any camera group has a clip, nothing settles: the job-wide
    ///    step ([`fingerprint::adopt_by_signature`]) can still move a file into a group whose
    ///    clip the repair would use.
    /// 4. A file a clip would help waits until the scan ends, its group's clip search has
    ///    run, and that search found nothing to suggest. A found clip is the person's to use;
    ///    the file stays Ready for "Use" or "Repair N". A group with a clip has nothing to wait
    ///    for.
    fn settled(&self, f: &FileRec, reading: &HashSet<&str>, now: Instant) -> bool {
        let folder = f.row.folder.as_str();
        if reading.contains(folder) {
            return false;
        }
        if self.walkers > 0
            && self
                .folder_added
                .get(folder)
                .is_some_and(|t| now.saturating_duration_since(*t) < SETTLE_QUIET)
        {
            return false;
        }
        if self.scan_busy && !self.clips.is_empty() {
            return false;
        }
        if f.wants_clip() {
            let cam = f.row.camera.as_str();
            if self.clips.contains_key(cam) {
                return true;
            }
            if self.scan_busy
                || self.searching.as_deref() == Some(cam)
                || !self.searched.contains_key(cam)
                || self.found.contains_key(cam)
            {
                return false;
            }
        }
        true
    }

    /// The job notice line for folders the walk could not open.
    fn unreadable_note(&self) -> Option<String> {
        if self.unreadable_count == 0 {
            return None;
        }
        let n = self.unreadable_count as usize;
        let mut names = self
            .unreadable
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if n > 3 {
            names.push_str(&format!(" and {} more", n - 3));
        }
        Some(if n == 1 {
            format!(
                "1 folder could not be opened (no permission, or the drive did not answer), so \
                 its files are not in this job: {names}."
            )
        } else {
            format!(
                "{n} folders could not be opened (no permission, or the drive did not answer), \
                 so their files are not in this job: {names}."
            )
        })
    }
}

/// The computer's languages, most wanted first. Read once: the system tells a running app of a
/// change only through a restart.
fn system_languages() -> &'static [String] {
    static LANGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LANGS.get_or_init(|| sys_locale::get_locales().collect())
}

/// Sets the program's language from the settings.
fn use_language(s: &Settings) {
    i18n::set(s.language.resolve(system_languages()));
}

/// "Shoot" or "Shoot · Card 2 · +3".
fn title(roots: &[PathBuf]) -> String {
    let names: Vec<String> = roots
        .iter()
        .map(|r| {
            r.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| r.display().to_string())
        })
        .collect();
    match names.len() {
        0 => String::new(),
        1..=2 => names.join(" · "),
        n => format!("{} · {} · +{}", names[0], names[1], n - 2),
    }
}

// ---------------------------------------------------------------------------------------------
// The shared handle
// ---------------------------------------------------------------------------------------------

struct Shared {
    job: Mutex<Job>,
    /// Wakes workers: new work, a setting change, resume, shutdown.
    work: Condvar,
    channel: Mutex<Option<Channel<JobEvent>>>,
    /// `<app data>/job`.
    dir: PathBuf,
    settings_file: PathBuf,
    /// `Movies/FootageFix`: where outputs go when the original's folder cannot take them.
    fallback: PathBuf,
    /// Outputs promised to files in work, so two repairs never pick the same name.
    promised: Mutex<HashSet<PathBuf>>,
    shutdown: AtomicBool,
    /// Repairs in work.
    busy: AtomicUsize,
    /// Told the job's state with every event: the Dock or taskbar progress, keeping the
    /// computer awake, the notification at the end (`os.rs`).
    os_hook: Mutex<Option<OsHook>>,
    /// Test hook: a pause before each diagnosis, in milliseconds (`FOOTAGEFIX_DEV_DIAG_MS`, else
    /// `FOOTAGEFIX_DEV_SLOW_MS`; and the job tests), so a scan lasts long enough to watch
    /// repairs run beside it.
    diag_delay_ms: AtomicU64,
}

/// Receives [`OsTick`]s ([`JobHandle::set_os_hook`]).
pub type OsHook = Box<dyn Fn(&OsTick) + Send + Sync>;

/// What the operating system integration needs to know about the job.
#[derive(Clone, Debug, PartialEq)]
pub struct OsTick {
    pub phase: Phase,
    pub repair: RepairView,
    pub settings: Settings,
    /// Recovered, partly recovered and failed files (counted when the phase is Done).
    pub recovered: usize,
    pub partly: usize,
    pub failed: usize,
}

/// The job and its threads. Cheap to clone; Tauri keeps one in its state.
#[derive(Clone)]
pub struct JobHandle(Arc<Shared>);

impl JobHandle {
    /// Loads the saved job (if any) and starts the worker and emitter threads.
    pub fn start(dir: PathBuf, settings_file: PathBuf, fallback: PathBuf) -> JobHandle {
        let settings = persist::load_settings(&settings_file);
        use_language(&settings);
        let mut job = Job {
            auto_repair: settings.repair_as_found,
            settings,
            tools_missing: !crate::engine::checker().found,
            walked: true,
            ..Job::default()
        };
        let mut rewalk = Vec::new();
        if let Some(saved) = persist::load(&dir) {
            rewalk = restore(&mut job, saved);
        }
        moving::find_cut_off(&mut job, &dir);
        let h = JobHandle(Arc::new(Shared {
            job: Mutex::new(job),
            work: Condvar::new(),
            channel: Mutex::new(None),
            dir,
            settings_file,
            fallback,
            promised: Mutex::new(HashSet::new()),
            shutdown: AtomicBool::new(false),
            busy: AtomicUsize::new(0),
            os_hook: Mutex::new(None),
            diag_delay_ms: AtomicU64::new(
                ["FOOTAGEFIX_DEV_DIAG_MS", "FOOTAGEFIX_DEV_SLOW_MS"]
                    .iter()
                    .find_map(|k| std::env::var(k).ok().and_then(|v| v.parse().ok()))
                    .unwrap_or(0),
            ),
        }));
        let diag = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(1, 4))
            .unwrap_or(2);
        for i in 0..diag {
            let h = h.clone();
            std::thread::Builder::new()
                .name(format!("job-diagnose-{i}"))
                .spawn(move || h.diagnose_worker())
                .expect("spawn a diagnose worker");
        }
        for i in 0..MAX_REPAIRS {
            let h = h.clone();
            std::thread::Builder::new()
                .name(format!("job-repair-{i}"))
                .spawn(move || h.repair_worker(i))
                .expect("spawn a repair worker");
        }
        let c = h.clone();
        std::thread::Builder::new()
            .name("job-clips".into())
            .spawn(move || c.clip_worker())
            .expect("spawn the clip search");
        let e = h.clone();
        std::thread::Builder::new()
            .name("job-events".into())
            .spawn(move || e.emitter())
            .expect("spawn the event thread");
        let r = h.clone();
        std::thread::Builder::new()
            .name("job-reread".into())
            .spawn(move || {
                priority::lower_this_thread();
                while !r.0.shutdown.load(Ordering::Relaxed) {
                    std::thread::sleep(REREAD_INTERVAL);
                    r.reread_unread();
                }
            })
            .expect("spawn the re-read thread");
        if !rewalk.is_empty() {
            h.walk_roots(rewalk);
        }
        if h.lock().unfinished.is_some() {
            let m = h.clone();
            std::thread::Builder::new()
                .name("job-finish-move".into())
                .spawn(move || m.finish_move())
                .expect("spawn the thread that ends a move");
        }
        h
    }

    fn lock(&self) -> MutexGuard<'_, Job> {
        self.0.job.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sends a snapshot now and every change from then on through `ch`.
    pub fn subscribe(&self, ch: Channel<JobEvent>) {
        *self.0.channel.lock().unwrap_or_else(|e| e.into_inner()) = Some(ch);
        self.lock().snapshot = true;
    }

    // ---- ingest ------------------------------------------------------------------------------

    /// Adds dropped or chosen files and folders. Folders are walked on a new thread.
    pub fn add_paths(&self, paths: Vec<PathBuf>) {
        let mut dirs = Vec::new();
        let on_card = paths.iter().any(|p| output::card_root(p).is_some());
        {
            let mut j = self.lock();
            if j.synthetic {
                return;
            }
            if j.moving.is_some() {
                // A walk now could meet the files on their way, under two names.
                j.dropped_while_moving.extend(paths);
                return;
            }
            j.on_card |= on_card;
            for p in paths {
                if !j.roots.contains(&p) {
                    j.roots.push(p.clone());
                }
                if p.is_dir() {
                    dirs.push(p);
                } else if p.is_file() {
                    let folder = p
                        .parent()
                        .and_then(Path::file_name)
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    j.add_file(p, folder, true);
                }
            }
            j.view_dirty = true;
        }
        self.0.work.notify_all();
        if !dirs.is_empty() {
            self.walk_roots(dirs);
        }
    }

    fn walk_roots(&self, dirs: Vec<PathBuf>) {
        let cancel = {
            let mut j = self.lock();
            j.walkers += 1;
            j.walked = false;
            j.view_dirty = true;
            j.save_dirty = true;
            if j.walkers == 1 {
                j.scan_cancel = Arc::new(AtomicBool::new(false));
            }
            j.scan_cancel.clone()
        };
        let h = self.clone();
        std::thread::Builder::new()
            .name("job-walk".into())
            .spawn(move || {
                priority::lower_this_thread();
                for root in dirs {
                    let stats = walk::walk(&root, &cancel, &mut |batch, current| {
                        let mut j = h.lock();
                        let now = Instant::now();
                        for f in batch {
                            let folder = f.folder.clone();
                            if j.add_file(f.path, f.folder, false).is_some() {
                                j.folder_added.insert(folder, now);
                            }
                        }
                        j.current = current.to_string();
                        j.view_dirty = true;
                        drop(j);
                        h.0.work.notify_all();
                    });
                    eprintln!(
                        "[job] walked {}: {} entries, {} videos, {:.2} s",
                        root.display(),
                        stats.entries,
                        stats.videos,
                        stats.elapsed.as_secs_f64()
                    );
                    if stats.unreadable_count > 0 {
                        let mut j = h.lock();
                        j.unreadable_count += stats.unreadable_count;
                        for d in &stats.unreadable {
                            if j.unreadable.len() < walk::MAX_UNREADABLE {
                                // The label of the folder itself, as its files would show it.
                                let label = walk::folder_label(&root, &d.join("x"));
                                j.unreadable.push(label);
                            }
                        }
                        j.view_dirty = true;
                    }
                }
                let mut j = h.lock();
                j.walkers -= 1;
                if j.walkers == 0 {
                    j.walked = true;
                    j.folder_added.clear();
                }
                j.auto_check = true;
                j.view_dirty = true;
                j.save_dirty = true;
            })
            .expect("spawn a walk");
    }

    /// Stops the scan. Files not read yet leave the job.
    pub fn cancel_scan(&self) {
        let mut j = self.lock();
        j.scan_cancel.store(true, Ordering::Relaxed);
        let unread: Vec<FileId> = j
            .files
            .iter()
            .filter(|(_, f)| f.row.status == Status::Reading)
            .map(|(id, _)| *id)
            .collect();
        for id in unread {
            if let Some(f) = j.files.remove(&id) {
                j.by_path.remove(&f.path);
            }
        }
        j.diag_q.clear();
        j.auto_check = true;
        j.snapshot = true;
        j.save_dirty = true;
    }

    // ---- diagnosis ---------------------------------------------------------------------------

    fn diagnose_worker(&self) {
        priority::lower_this_thread();
        loop {
            let (id, path, place, clip, dropped, started_gen) = {
                let mut j = self.lock();
                loop {
                    if self.0.shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                    let next = match j.moving {
                        None => j.diag_q.pop_front(),
                        Some(_) => None,
                    };
                    if let Some(id) = next {
                        if let Some(f) = j.files.get(&id) {
                            let clip = j.clips.get(&f.row.camera).cloned();
                            let place = f.moved_from.clone();
                            let r = (id, f.path.clone(), place, clip, f.dropped, j.generation);
                            j.current = f.row.name.clone();
                            break r;
                        }
                        continue;
                    }
                    j = self.0.work.wait(j).unwrap_or_else(|e| e.into_inner());
                }
            };
            let delay = self.0.diag_delay_ms.load(Ordering::Relaxed);
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            // A file moved out of the way, maybe in an earlier job: its old name and folder say
            // which camera made it.
            let place = place.or_else(|| moving::place_of(&path));
            let first = place.as_ref().map_or(path.clone(), |p| p.from.clone());
            let mut result = general::diagnose_for_job(&path, clip.as_deref());
            // The camera is known only now. If its group has a clip and the file needs one,
            // diagnose again with the clip.
            let cam = match &result {
                Ok(d) if clip.is_none() && d.view.clip_need != ClipNeed::No => Some(
                    fingerprint::camera_group(d.camera.as_deref(), &first, d.mode.as_deref()),
                ),
                _ => None,
            };
            if let Some(cam) = cam {
                let group_clip = self.lock().clips.get(&cam).cloned();
                if let Some(c) = group_clip {
                    result = general::diagnose_for_job(&path, Some(&c));
                }
            }
            // A file dropped alone with no camera of its own: ask the healthy files in its
            // folder (they are not in the job).
            let sibling = match &result {
                Ok(d) if dropped => {
                    let own =
                        fingerprint::camera_group(d.camera.as_deref(), &first, d.mode.as_deref());
                    fingerprint::is_generic(&own)
                        .then(|| self.sibling_camera(&first, &own, d.mode.as_deref()))
                        .flatten()
                }
                _ => None,
            };
            let mut j = self.lock();
            if j.generation != started_gen {
                continue;
            }
            let Some(f) = j.files.get_mut(&id) else {
                continue;
            };
            f.row.moved = place.is_some();
            f.moved_from = place;
            let detail = apply_diagnosis(f, result);
            if let Some(cam) = sibling {
                f.row.camera = fingerprint::shown(&cam, f.mode.as_deref());
                f.sibling_camera = Some(cam);
            }
            let folder = f.row.folder.clone();
            let signature = f.signature.clone();
            let ready = f.row.status == Status::Ready;
            j.touch(id);
            j.adopt_cameras(&folder);
            if let Some(sig) = signature {
                j.adopt_by_signature(&sig);
            }
            // "Retry with a clip": a file read again with its group's new clip repairs now.
            let mut queued = false;
            if j.queue_when_read.remove(&id) && ready {
                j.enqueue(&[id]);
                queued = true;
            }
            j.view_dirty = true;
            j.auto_check = true;
            let idle = j.diag_q.is_empty();
            drop(j);
            persist::save_detail(&self.0.dir, &detail);
            if queued || idle {
                // Repair workers (a queued file) and the clip search (reading finished).
                self.0.work.notify_all();
            }
        }
    }

    /// The camera that healthy files beside `path` name, for a file dropped alone whose own
    /// group is `own` (only a maker, or unknown). Reads up to 6 files of the folder once per
    /// folder; never the file itself, files of the job, or FootageFix outputs.
    fn sibling_camera(&self, path: &Path, own: &str, mode: Option<&str>) -> Option<String> {
        let dir = footagefix_core::volume::parent_dir(path);
        let cached = self.lock().folder_cameras.get(&dir).cloned();
        let found = match cached {
            Some(v) => v,
            None => {
                let in_job: HashSet<PathBuf> = self.lock().by_path.clone();
                let mut names = footagefix_core::pipeline::settings::clips_in(&dir, 0);
                names.retain(|p| {
                    p != path
                        && !in_job.contains(p)
                        && !footagefix_core::pipeline::settings::is_footagefix_output(p)
                });
                // Files of the same kind first (a camera writes one kind).
                let ext = path.extension().map(|e| e.to_ascii_lowercase());
                names.sort_by_key(|p| p.extension().map(|e| e.to_ascii_lowercase()) != ext);
                let mut v = Vec::new();
                for p in names.into_iter().take(6) {
                    if let Ok(d) = general::diagnose_for_job(&p, None) {
                        if d.view.status == "healthy" {
                            let g = fingerprint::camera_group(
                                d.camera.as_deref(),
                                &p,
                                d.mode.as_deref(),
                            );
                            v.push((g, d.mode.clone()));
                        }
                    }
                }
                self.lock().folder_cameras.insert(dir, v.clone());
                v
            }
        };
        if found.is_empty() {
            return None;
        }
        let mut members = vec![fingerprint::Member {
            folder: "",
            mode,
            own,
        }];
        members.extend(found.iter().map(|(g, m)| fingerprint::Member {
            folder: "",
            mode: m.as_deref(),
            own: g.as_str(),
        }));
        fingerprint::adopt_from_siblings(&members)
            .into_iter()
            .next()
            .flatten()
    }

    // ---- healthy-clip search -----------------------------------------------------------------

    /// What a camera group needs a clip for, from the job's files.
    fn need_of(j: &Job, camera: &str) -> clips::Need {
        let mut need = clips::Need {
            camera: camera.to_string(),
            roots: j.roots.clone(),
            ..clips::Need::default()
        };
        let mut folders = HashSet::new();
        let mut later = Vec::new();
        for f in j.files.values() {
            if f.row.status != Status::Healthy {
                need.skip.insert(f.path.clone());
            }
            if f.row.camera != camera {
                continue;
            }
            match f.row.status {
                Status::Healthy => {
                    need.healthy.push(f.path.clone());
                    continue;
                }
                _ if f.wants_clip() => {
                    // One file per folder first, so the search looks beside each.
                    if folders.insert(f.row.folder.clone()) {
                        need.broken.push(f.path.clone());
                    } else {
                        later.push(f.path.clone());
                    }
                }
                _ => continue,
            }
            // The mode and sound of the files that want the clip (an unknown group can mix
            // cameras; a healthy file of it says nothing about the broken ones).
            if need.mode.is_none() {
                need.mode = f.mode.clone();
            }
            if need.sound.is_none() {
                need.sound = f.sound.clone();
            }
        }
        need.broken.extend(later);
        need.broken.truncate(8);
        need
    }

    /// The clip search thread: after reading finishes, searches once for each camera group
    /// that has files needing a clip and no clip yet.
    fn clip_worker(&self) {
        priority::lower_this_thread();
        loop {
            let (camera, need, gen_) = {
                let mut j = self.lock();
                loop {
                    if self.0.shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                    let reading =
                        j.walkers > 0 || j.files.values().any(|f| f.row.status == Status::Reading);
                    let next = if reading || j.synthetic || j.moving.is_some() {
                        None
                    } else {
                        let mut want: BTreeMap<&str, usize> = BTreeMap::new();
                        for f in j.files.values() {
                            if f.wants_clip() {
                                *want.entry(f.row.camera.as_str()).or_default() += 1;
                            }
                        }
                        want.into_iter()
                            .find(|(cam, n)| {
                                !j.clips.contains_key(*cam)
                                    && j.searched.get(*cam).is_none_or(|s| s < n)
                            })
                            .map(|(cam, n)| (cam.to_string(), n))
                    };
                    if let Some((cam, n)) = next {
                        j.searched.insert(cam.clone(), n);
                        j.searching = Some(cam.clone());
                        j.view_dirty = true;
                        let need = Self::need_of(&j, &cam);
                        break (cam, need, j.generation);
                    }
                    j = self.0.work.wait(j).unwrap_or_else(|e| e.into_inner());
                }
            };
            let t0 = Instant::now();
            let cancel = self.lock().scan_cancel.clone();
            let found = clips::search(&need, cancel);
            eprintln!(
                "[clips] {camera}: {} after {} checked, {:.1} s",
                found
                    .found
                    .as_ref()
                    .map_or("none".to_string(), |f| f.path.display().to_string()),
                found.checked,
                t0.elapsed().as_secs_f64()
            );
            let mut j = self.lock();
            if j.generation != gen_ {
                continue;
            }
            j.searching = None;
            j.checked.insert(camera.clone(), found.checked);
            match found.found {
                Some(f) => {
                    j.found.insert(camera, f);
                }
                None => {
                    j.found.remove(&camera);
                }
            }
            j.auto_check = true;
            j.view_dirty = true;
        }
    }

    /// Checks a clip for a camera group and uses it when it fits. Otherwise the slot shows
    /// why not.
    pub fn use_clip(&self, camera: &str, clip: PathBuf) -> ClipCheck {
        let need = Self::need_of(&self.lock(), camera);
        let probe = clips::Probe::new(&need, Arc::new(AtomicBool::new(false)));
        match clips::check(&need, &clip, &probe, true) {
            Ok(why) => {
                self.set_clip(camera, Some(clip));
                ClipCheck { ok: true, why }
            }
            Err(why) => {
                let mut j = self.lock();
                j.refused
                    .insert(camera.to_string(), clips::refused(&clip, &why));
                j.view_dirty = true;
                ClipCheck { ok: false, why }
            }
        }
    }

    /// "Retry with a clip" for chosen files: checks the clip for each of their camera groups,
    /// uses it where it fits, and repairs the files again.
    pub fn retry_with_clip(&self, ids: &[FileId], clip: PathBuf) -> ClipCheck {
        let cams: BTreeSet<String> = {
            let j = self.lock();
            ids.iter()
                .filter_map(|id| j.files.get(id).map(|f| f.row.camera.clone()))
                .collect()
        };
        let mut fits = Vec::new();
        let mut misfits = Vec::new();
        for cam in &cams {
            let c = self.use_clip(cam, clip.clone());
            if c.ok {
                fits.push(cam.clone());
            } else {
                misfits.push(format!("{cam}: {}", c.why));
            }
        }
        // Files already repaired in the groups that took the clip go again (set_clip queued
        // the files that waited on a clip).
        let again: Vec<FileId> = {
            let j = self.lock();
            ids.iter()
                .copied()
                .filter(|id| {
                    j.files.get(id).is_some_and(|f| {
                        fits.contains(&f.row.camera)
                            && matches!(f.row.status, Status::Failed | Status::Partly)
                    })
                })
                .collect()
        };
        self.retry(&again);
        ClipCheck {
            ok: !fits.is_empty(),
            why: if misfits.is_empty() {
                format!("Used for {}", fits.join(", "))
            } else {
                misfits.join("; ")
            },
        }
    }

    // ---- repair queue ------------------------------------------------------------------------

    /// Queues every ready file. Returns how many.
    pub fn start_repairs(&self) -> usize {
        let n = {
            let mut j = self.lock();
            if j.synthetic {
                return 0;
            }
            let ids: Vec<FileId> = j
                .files
                .iter()
                .filter(|(_, f)| f.row.status == Status::Ready)
                .map(|(id, _)| *id)
                .collect();
            j.paused = false;
            j.enqueue(&ids)
        };
        self.0.work.notify_all();
        n
    }

    /// Queues the given files again (failed, partly recovered, or any finished file). Files
    /// that were not read are read again instead.
    pub fn retry(&self, ids: &[FileId]) -> usize {
        let n = {
            let mut j = self.lock();
            let unread: Vec<FileId> = ids
                .iter()
                .copied()
                .filter(|id| {
                    j.files
                        .get(id)
                        .is_some_and(|f| f.row.status == Status::Unread)
                })
                .collect();
            for &id in &unread {
                j.read_again(id, true);
            }
            let ids: Vec<FileId> = ids
                .iter()
                .copied()
                .filter(|id| {
                    j.files.get(id).is_some_and(|f| {
                        matches!(
                            f.row.status,
                            Status::Failed | Status::Partly | Status::Ready | Status::Recovered
                        )
                    })
                })
                .collect();
            j.enqueue(&ids) + unread.len()
        };
        self.0.work.notify_all();
        n
    }

    /// Reads "Not read" files again whose file can be reached now, each at most
    /// [`AUTO_REREADS`] times by itself. Called every [`REREAD_INTERVAL`].
    pub fn reread_unread(&self) -> usize {
        let candidates: Vec<(FileId, PathBuf)> = {
            let j = self.lock();
            j.files
                .iter()
                .filter(|(_, f)| f.row.status == Status::Unread && f.read_tries < AUTO_REREADS)
                .map(|(id, f)| (*id, f.path.clone()))
                .collect()
        };
        // Outside the lock: a sleeping share can take seconds to answer.
        let back: Vec<FileId> = candidates
            .into_iter()
            .filter(|(_, p)| p.is_file())
            .map(|(id, _)| id)
            .collect();
        if back.is_empty() {
            return 0;
        }
        {
            let mut j = self.lock();
            for &id in &back {
                j.read_again(id, false);
            }
        }
        self.0.work.notify_all();
        back.len()
    }

    pub fn pause(&self) {
        let mut j = self.lock();
        j.paused = true;
        if let Some(s) = j.run.started.take() {
            j.run.before += s.elapsed();
        }
        j.view_dirty = true;
    }

    pub fn resume(&self) {
        {
            let mut j = self.lock();
            j.paused = false;
            if j.run.started.is_none() && !j.repair_q.is_empty() {
                j.run.started = Some(Instant::now());
            }
            j.notice = None;
            j.view_dirty = true;
        }
        self.0.work.notify_all();
    }

    /// Stops the queue: waiting files go back to Ready, repairs in work are cancelled.
    pub fn stop(&self) {
        let mut j = self.lock();
        let waiting: Vec<FileId> = j.repair_q.drain(..).collect();
        for id in waiting {
            if j.files
                .get(&id)
                .is_some_and(|f| f.row.status == Status::Waiting)
            {
                j.set_status(id, Status::Ready);
                if let Some(f) = j.files.get_mut(&id) {
                    f.row.line = "Ready to repair".into();
                }
                j.finish_in_run(id, false);
            }
        }
        for flag in j.cancels.values() {
            flag.store(true, Ordering::Relaxed);
        }
        j.paused = false;
        j.notice = None;
        // Stop means stop: files found from now on wait for "Repair N".
        j.auto_repair = false;
        j.view_dirty = true;
        j.save_dirty = true;
    }

    /// "Repair as files are found" for this job (the footer's toggle). Also the default for
    /// new jobs. Turning it on queues the files that are settled already.
    pub fn set_auto(&self, on: bool) -> std::io::Result<()> {
        let settings = {
            let mut j = self.lock();
            j.auto_repair = on;
            j.settings.repair_as_found = on;
            j.auto_check = true;
            j.view_dirty = true;
            j.save_dirty = true;
            j.settings.clone()
        };
        self.0.work.notify_all();
        persist::save_settings(&self.0.settings_file, &settings)
    }

    fn repair_worker(&self, index: usize) {
        priority::lower_this_thread();
        loop {
            let (id, input, clip, clip_found, force, size, planned, cancel, started_gen) = {
                let mut j = self.lock();
                loop {
                    if self.0.shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                    let slots = j.settings.repairs_at_once.clamp(1, MAX_REPAIRS as u8) as usize;
                    // While the scan runs, repairs take half the slots (at least one), so the
                    // readers keep their share of the processor and the disk.
                    let slots = if j.scan_busy {
                        (slots / 2).max(1)
                    } else {
                        slots
                    };
                    let allowed = index < slots;
                    let next = if allowed && !j.paused && j.moving.is_none() {
                        j.repair_q.pop_front()
                    } else {
                        None
                    };
                    if let Some(id) = next {
                        {
                            let ok = j
                                .files
                                .get(&id)
                                .is_some_and(|f| f.row.status == Status::Waiting);
                            if !ok {
                                continue;
                            }
                            let cancel = Arc::new(AtomicBool::new(false));
                            j.cancels.insert(id, cancel.clone());
                            j.set_status(id, Status::Repairing);
                            let cam_clip = {
                                let f = &j.files[&id];
                                j.clips.get(&f.row.camera).cloned()
                            };
                            let f = j.files.get_mut(&id).expect("checked above");
                            f.row.line = "Repairing".into();
                            let force = f.choose_repair_clip(cam_clip);
                            j.view_dirty = true;
                            let f = &j.files[&id];
                            break (
                                id,
                                f.path.clone(),
                                f.clip.clone(),
                                f.clip_found,
                                force,
                                f.row.size,
                                f.planned.max(1),
                                cancel,
                                j.generation,
                            );
                        }
                    }
                    j = self.0.work.wait(j).unwrap_or_else(|e| e.into_inner());
                }
            };
            self.0.busy.fetch_add(1, Ordering::SeqCst);
            self.repair_one(
                id,
                &input,
                clip,
                clip_found,
                force,
                size,
                planned,
                cancel,
                started_gen,
            );
            self.0.busy.fetch_sub(1, Ordering::SeqCst);
            self.0.work.notify_all();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repair_one(
        &self,
        id: FileId,
        input: &Path,
        clip: Option<PathBuf>,
        clip_found: bool,
        force: bool,
        size: u64,
        planned: u32,
        cancel: Arc<AtomicBool>,
        started_gen: u64,
    ) {
        let t0 = Instant::now();
        let mut log = vec![format!("{}  Repair started", stamp(t0))];
        if let (true, Some(c)) = (force, clip.clone()) {
            log.push(format!(
                "{}  Using {} anyway, as asked",
                stamp(t0),
                file_name(&c)
            ));
        }
        let (settings, frame_rate, first) = {
            let j = self.lock();
            let rate = j.files.get(&id).and_then(|f| f.frame_rate.as_deref());
            let rate = rate.and_then(|r| rates::parse(&format!("{}:{r}", rates::ACTION)));
            let first = j.files.get(&id).map(|f| f.first_path().to_path_buf());
            (j.settings.clone(), rate, first)
        };
        // The repaired file of an original that moved out of the way belongs where the original
        // was, with its name.
        let first = first
            .filter(|p| footagefix_core::volume::parent_dir(p).is_dir())
            .unwrap_or_else(|| input.to_path_buf());
        self.drop_others(Some(id));
        if let Some(r) = frame_rate {
            log.push(format!("{}  At {:.3} fps, as asked", stamp(t0), r.fps()));
        }
        let plan = {
            let promised = self.0.promised.lock().unwrap_or_else(|e| e.into_inner());
            output::plan_output(&first, size, &settings, &self.0.fallback, &|p| {
                promised.contains(p)
            })
        };
        let plan = match plan {
            Ok(p) => p,
            Err(e) => {
                log.push(format!("{}  {}", stamp(t0), e.title));
                self.finish(id, started_gen, Err(e), &log);
                return;
            }
        };
        self.0
            .promised
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(plan.path.clone());
        {
            let mut j = self.lock();
            if let Some(f) = j.files.get_mut(&id) {
                f.output = Some(plan.path.clone());
                f.output_notice = plan.notice.clone();
            }
            if let Some(n) = &plan.notice {
                j.notice = Some(n.clone());
            }
            j.touch(id);
            // Written soon: a crash from now on must find the output to clean up.
            j.save_dirty = true;
        }
        if let Some(n) = &plan.notice {
            log.push(format!("{}  {n}", stamp(t0)));
        }
        // Test hook: FOOTAGEFIX_DEV_SLOW_MS pauses after each progress step (screenshots).
        let slow = std::env::var("FOOTAGEFIX_DEV_SLOW_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_millis);
        let mut started = 0u32;
        let mut last = Instant::now() - PROGRESS_INTERVAL;
        let mut shown = 0.0f32;
        let reference = match clip {
            Some(c) if !clip_found => ReferenceSource::File(c.clone()),
            _ => ReferenceSource::Auto,
        };
        let result = general::fix_file_with_source(
            input,
            reference,
            force,
            frame_rate,
            compare::dir_for(&plan.path, size),
            &plan.path,
            cancel,
            false,
            &mut |p| {
                let mut frac = None;
                match &p {
                    FixProgress::MethodStarted { label, .. } => {
                        started += 1;
                        log.push(format!("{}  {label}", stamp(t0)));
                        frac = Some((started - 1) as f32 / planned as f32);
                    }
                    FixProgress::Step { done, total, .. } if *total > 0 => {
                        let stage = (*done as f32 / *total as f32).clamp(0.0, 1.0);
                        frac = Some(
                            (started.max(1) - 1) as f32 / planned as f32 + stage / planned as f32,
                        );
                    }
                    FixProgress::Scored { score, .. } => {
                        log.push(format!("{}  Checked: {score} of 1000", stamp(t0)));
                    }
                    FixProgress::MethodFailed { reason, .. } => {
                        log.push(format!("{}  Did not work: {reason}", stamp(t0)));
                    }
                    FixProgress::MethodSkipped { reason, .. } => {
                        log.push(format!("{}  Skipped: {reason}", stamp(t0)));
                    }
                    _ => {}
                }
                if let Some(f) = frac {
                    let f = f.clamp(shown, 0.99);
                    if f > shown && last.elapsed() >= PROGRESS_INTERVAL {
                        shown = f;
                        last = Instant::now();
                        let mut j = self.lock();
                        if let Some(rec) = j.files.get_mut(&id) {
                            rec.row.progress = f;
                        }
                        j.dirty.insert(id);
                        j.view_dirty = true;
                    }
                }
                if let Some(d) = slow.filter(|_| matches!(p, FixProgress::Step { .. })) {
                    std::thread::sleep(d);
                }
            },
        );
        self.0
            .promised
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&plan.path);
        self.finish(id, started_gen, result, &log);
    }

    /// Records a repair's result.
    fn finish(
        &self,
        id: FileId,
        started_gen: u64,
        result: Result<FixOutcome, AppError>,
        log: &[String],
    ) {
        let shutdown = self.0.shutdown.load(Ordering::Relaxed);
        let mut j = self.lock();
        j.cancels.remove(&id);
        if j.generation != started_gen || !j.files.contains_key(&id) {
            return;
        }
        let mut detail =
            persist::load_detail(&self.0.dir, id).unwrap_or_else(|| blank_detail(&j.files[&id]));
        match result {
            Err(e) if e.is_cancelled() => {
                let f = j.files.get_mut(&id).expect("checked");
                f.output = None;
                f.output_notice = None;
                if shutdown {
                    // Closing the app: the file starts again when the job is reopened.
                    f.row.status = Status::Waiting;
                    f.row.progress = 0.0;
                    f.row.line = "Waiting to repair".into();
                    j.touch(id);
                    return;
                }
                f.row.status = Status::Ready;
                f.row.progress = 0.0;
                f.row.line = "Stopped. Ready to repair".into();
                j.touch(id);
                j.finish_in_run(id, false);
                return;
            }
            Err(e) => {
                let f = j.files.get_mut(&id).expect("checked");
                f.row.status = Status::Failed;
                f.row.progress = 0.0;
                f.row.line = e.title.clone();
                f.use_anyway.clear();
                f.row.note = None;
                f.output = None;
                detail.outcome = Some(Outcome {
                    label: "Could not repair".into(),
                    score: None,
                    recovered_seconds: None,
                    expected_seconds: None,
                    video_frames: None,
                    lost: Vec::new(),
                    left_out: Vec::new(),
                    ends_early: None,
                    explain: Vec::new(),
                    attempts: Vec::new(),
                    summary: Vec::new(),
                    error: Some(format!("{}\n{}\n{}", e.title, e.message, e.next_step)),
                    timing: None,
                    rate: None,
                    complete: None,
                    settings: None,
                    unassigned_bytes: None,
                    clip_used: None,
                    notes: Vec::new(),
                });
            }
            Ok(o) => {
                let f = j.files.get_mut(&id).expect("checked");
                let others: Vec<compare::Other> = o
                    .alternatives
                    .iter()
                    .filter_map(|a| {
                        let (mut f, mut detail) = (f.clone(), detail.clone());
                        apply_outcome(&mut f, a, &mut detail);
                        Some(compare::Other {
                            path: a.output.clone()?,
                            row: f.row,
                            detail,
                        })
                    })
                    .collect();
                apply_outcome(f, &o, &mut detail);
                f.others = others;
            }
        }
        let f = &j.files[&id];
        detail.output = f.output.as_ref().map(|p| p.display().to_string());
        detail.output_notice = f.output_notice.clone();
        detail.clip = f.clip.as_ref().map(|p| p.display().to_string());
        detail.clip_suggested = f.clip_found;
        let mut lines = log.to_vec();
        lines.push(format!("{}  {}", stamp_end(log), f.row.line));
        detail.log.extend(lines);
        j.touch(id);
        j.finish_in_run(id, true);
        drop(j);
        persist::save_detail(&self.0.dir, &detail);
    }

    // ---- clips, settings, new job ------------------------------------------------------------

    /// Sets (or with `None`, clears) the healthy clip of a camera group, then reads the files
    /// of that group that need or want one again. Failed files, and files a clip helps that
    /// came back in part, repair again with it ("Retry with a clip").
    pub fn set_clip(&self, camera: &str, clip: Option<PathBuf>) {
        {
            let mut j = self.lock();
            let adding = clip.is_some();
            match clip {
                Some(c) => {
                    j.clips.insert(camera.to_string(), c);
                }
                None => {
                    j.clips.remove(camera);
                }
            }
            j.refused.remove(camera);
            // Files waiting on a clip are read again with it. Once a repair has run in this
            // job, they (and the group's failed files) repair as soon as they are read:
            // "Retry with a clip".
            let ran = j.ran;
            let again: Vec<(FileId, bool)> = j
                .files
                .iter()
                .filter(|(_, f)| f.row.camera == camera)
                .filter_map(|(id, f)| {
                    let waiting = f.row.status == Status::NeedsClip
                        || (f.needs_clip && f.row.status == Status::Ready)
                        || (adding && f.clip_helps && f.row.status == Status::Ready);
                    let again = adding
                        && (f.row.status == Status::Failed
                            || (f.clip_helps && f.row.status == Status::Partly));
                    (waiting || again).then_some((*id, again || ran))
                })
                .collect();
            for (id, queue) in again {
                j.set_status(id, Status::Reading);
                if let Some(f) = j.files.get_mut(&id) {
                    f.row.line = "Reading the file with the clip".into();
                    // The group's new clip replaces one used anyway.
                    f.forced_clip = None;
                    f.use_anyway.clear();
                }
                if queue && adding {
                    j.queue_when_read.insert(id);
                }
                j.diag_q.push_back(id);
            }
            j.view_dirty = true;
            j.save_dirty = true;
        }
        self.0.work.notify_all();
    }

    pub fn settings(&self) -> Settings {
        self.lock().settings.clone()
    }

    pub fn set_settings(&self, s: Settings) -> std::io::Result<()> {
        let s = Settings {
            repairs_at_once: s.repairs_at_once.clamp(1, MAX_REPAIRS as u8),
            ..s
        };
        {
            let mut j = self.lock();
            j.settings = s.clone();
            j.view_dirty = true;
        }
        use_language(&s);
        self.0.work.notify_all();
        persist::save_settings(&self.0.settings_file, &s)
    }

    /// Starts a new, empty job. Refused while repairs run.
    pub fn clear(&self) -> bool {
        let mut j = self.lock();
        let working = j
            .files
            .values()
            .any(|f| matches!(f.row.status, Status::Waiting | Status::Repairing));
        if working || j.moving.is_some() {
            return false;
        }
        for o in j.files.values().flat_map(|f| &f.others) {
            compare::delete(&o.path);
        }
        j.scan_cancel.store(true, Ordering::Relaxed);
        let settings = j.settings.clone();
        let generation = j.generation + 1;
        let tools_missing = j.tools_missing;
        // Ids keep counting: a detail an old job's worker saves late can never match a new
        // job's file.
        let next_id = j.next_id;
        *j = Job {
            auto_repair: settings.repair_as_found,
            settings,
            next_id,
            tools_missing,
            generation,
            walked: true,
            snapshot: true,
            ..Job::default()
        };
        drop(j);
        persist::clear(&self.0.dir);
        true
    }

    // ---- inspector, export -------------------------------------------------------------------

    pub fn detail(&self, id: FileId) -> Option<FileDetail> {
        let j = self.lock();
        let f = j.files.get(&id)?;
        // A file being read has no verdict yet: never show one saved before (an earlier read,
        // or another file that had this id).
        let mut d = if f.row.status == Status::Reading {
            blank_detail(f)
        } else {
            persist::load_detail(&self.0.dir, id).unwrap_or_else(|| blank_detail(f))
        };
        d.path = f.path.display().to_string();
        d.moved_from = f.moved_from.as_ref().map(|p| p.from.display().to_string());
        d.output = f.output.as_ref().map(|p| p.display().to_string());
        d.output_notice = f.output_notice.clone();
        d.others = f.others.len() as u32;
        d.can_share = f.row.status == Status::Healthy
            && (d.format.contains("MP4") || d.format.contains("MOV"));
        d.actions = use_anyway_actions(f);
        if f.moved_from.is_some() {
            d.actions.push(DetailAction {
                action: moving::PUT_BACK.into(),
                label: "Put back".into(),
                hint: "Move the original back to the folder it was in.".into(),
            });
        }
        if f.row.status == Status::Unread {
            d.actions.push(DetailAction {
                action: READ_AGAIN.into(),
                label: "Read again".into(),
                hint: "Read the file again, once its drive is connected and awake.".into(),
            });
        }
        d.copy_text = Some(copy_text(&d));
        Some(d)
    }

    /// Deletes the other results of one file, or of every file.
    fn drop_others(&self, id: Option<FileId>) {
        let mut j = self.lock();
        let mut gone = Vec::new();
        for f in j.files.values_mut() {
            if id.is_none_or(|id| id == f.row.id) {
                gone.append(&mut f.others);
            }
        }
        if !gone.is_empty() {
            j.save_dirty = true;
        }
        drop(j);
        for o in gone {
            compare::delete(&o.path);
        }
    }

    /// The files the player can show for one file, the kept result first.
    pub fn play_results(&self, id: FileId) -> Vec<job_protocol::PlayResult> {
        let Some(src) = self.preview_source(id) else {
            return Vec::new();
        };
        let (row, others) = {
            let j = self.lock();
            let Some(f) = j.files.get(&id) else {
                return Vec::new();
            };
            (f.row.clone(), f.others.clone())
        };
        let method = |d: &FileDetail| {
            d.outcome
                .as_ref()
                .and_then(|o| o.attempts.iter().find(|a| a.state == "won"))
                .map(|a| a.label.clone())
                .unwrap_or_default()
        };
        let detail = persist::load_detail(&self.0.dir, id);
        let first = (
            src.path,
            row,
            detail.as_ref().map(method).unwrap_or_default(),
        );
        std::iter::once(first)
            .chain(
                others
                    .into_iter()
                    .filter(|o| o.path.is_file())
                    .map(|o| (o.path, o.row, method(&o.detail))),
            )
            .enumerate()
            .map(|(which, (path, row, method))| {
                let p = player::probe(&path);
                job_protocol::PlayResult {
                    which: which as u32,
                    method,
                    status: row.status,
                    note: row.note,
                    seconds: row.seconds.unwrap_or(0.0),
                    spans: row.spans,
                    path: path.display().to_string(),
                    native: p.native,
                    turn: p.turn,
                    sound: p.sound,
                }
            })
            .collect()
    }

    /// The file of one result ([`JobHandle::play_results`]).
    pub fn result_path(&self, id: FileId, which: u32) -> Option<PathBuf> {
        match which.checked_sub(1) {
            None => self.preview_source(id).map(|s| s.path),
            Some(n) => self
                .lock()
                .files
                .get(&id)?
                .others
                .get(n as usize)
                .map(|o| o.path.clone()),
        }
    }

    /// Keeps another method's result in place of the one kept now, which can still be compared.
    pub fn keep_other(&self, id: FileId, which: u32) -> Result<(), String> {
        let gone = "This result is no longer there.";
        let mut j = self.lock();
        let f = j.files.get_mut(&id).ok_or(gone)?;
        let out = f
            .output
            .clone()
            .filter(|_| f.row.status.is_outcome())
            .ok_or(gone)?;
        let other = (which as usize)
            .checked_sub(1)
            .and_then(|n| f.others.get_mut(n))
            .ok_or(gone)?;
        let detail = persist::load_detail(&self.0.dir, id).ok_or(gone)?;
        compare::swap(&out, &other.path).map_err(|e| {
            eprintln!("[job] keep another result: {e}");
            "The files could not be exchanged. Nothing was changed.".to_string()
        })?;
        let mut kept = std::mem::replace(&mut other.detail, detail);
        std::mem::swap(&mut f.row, &mut other.row);
        kept.log.push(format!("Kept by hand: {}", f.row.line));
        persist::save_detail(&self.0.dir, &kept);
        j.touch(id);
        Ok(())
    }

    /// "Report this" for one file ([`report`]). Reads the file; call off the main thread.
    pub fn report(&self, id: FileId, camera: bool) -> Option<job_protocol::ReportText> {
        let (path, row) = {
            let j = self.lock();
            let f = j.files.get(&id)?;
            (f.path.clone(), f.row.clone())
        };
        let detail = self.detail(id)?;
        Some(report::build(&path, &row, &detail, camera))
    }

    /// "Share camera settings" for one healthy file ([`report::profile`]). Reads the file; call off
    /// the main thread.
    pub fn camera_profile(&self, id: FileId) -> Result<job_protocol::ProfileText, String> {
        let path = {
            let j = self.lock();
            let f = j
                .files
                .get(&id)
                .ok_or("This file is no longer in the list.")?;
            f.path.clone()
        };
        report::profile(&path)
    }

    /// Runs a back-end action from the inspector ([`FileDetail::actions`]). Returns false
    /// when the action does not apply to the file (any more).
    ///
    /// `use_clip_anyway:<n>` repairs the file again with the `n`th clip of
    /// [`FileRec::use_anyway`], with the override the CLI's `--use-anyway` sets. The choice is
    /// saved with the job ([`FileRec::forced_clip`]).
    pub fn action(&self, id: FileId, action: &str) -> bool {
        let ok = {
            let mut j = self.lock();
            if j.synthetic {
                return false;
            }
            let Some(f) = j.files.get_mut(&id) else {
                return false;
            };
            if action == moving::PUT_BACK {
                let away = f.moved_from.is_some();
                drop(j);
                if away {
                    self.put_back_soon(id);
                }
                return away;
            }
            if action == READ_AGAIN {
                let unread = f.row.status == Status::Unread;
                if unread {
                    j.read_again(id, true);
                }
                drop(j);
                if unread {
                    self.0.work.notify_all();
                }
                return unread;
            }
            let clip = action
                .strip_prefix(USE_CLIP_ANYWAY)
                .and_then(|n| n.strip_prefix(':'))
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| f.use_anyway.get(n).cloned());
            let finished = matches!(
                f.row.status,
                Status::Failed | Status::Partly | Status::Recovered | Status::NeedsClip
            );
            if let Some(rate) = rates::parse(action) {
                if !matches!(f.row.status, Status::Partly | Status::Recovered) {
                    return false;
                }
                // The file made before stays: the new one gets the next free name.
                f.frame_rate = Some(format!("{}/{}", rate.num, rate.den));
                j.paused = false;
                j.enqueue(&[id]);
                if let Some(f) = j.files.get_mut(&id) {
                    f.row.line = "Waiting to repair at the frame rate you chose".into();
                }
                j.touch(id);
                j.save_dirty = true;
                drop(j);
                self.0.work.notify_all();
                return true;
            }
            match clip {
                Some(c) if finished => {
                    f.forced_clip = Some(c.clone());
                    f.clip = Some(c);
                    f.use_anyway.clear();
                    j.paused = false;
                    j.enqueue(&[id]);
                    if let Some(f) = j.files.get_mut(&id) {
                        f.row.line = "Waiting to repair with the clip, as asked".into();
                    }
                    j.touch(id);
                    j.save_dirty = true;
                    true
                }
                _ => false,
            }
        };
        if ok {
            self.0.work.notify_all();
        }
        ok
    }

    /// The repaired file and its length, for preview frames.
    pub fn output_of(&self, id: FileId) -> Option<(PathBuf, f64, Option<u64>)> {
        let j = self.lock();
        let f = j.files.get(&id)?;
        if !f.row.status.is_outcome() {
            return None;
        }
        let out = f.output.clone()?;
        let d = persist::load_detail(&self.0.dir, id)?;
        let o = d.outcome?;
        Some((out, o.recovered_seconds?, o.video_frames))
    }

    pub fn path_of(&self, id: FileId) -> Option<PathBuf> {
        self.lock().files.get(&id).map(|f| f.path.clone())
    }

    /// Where a file's previews come from: its repaired output, or the file itself when it is
    /// healthy. `None` for a file not repaired yet (no previews of broken files).
    pub fn preview_source(&self, id: FileId) -> Option<media::Source> {
        let j = self.lock();
        let f = j.files.get(&id)?;
        let seconds = f.row.seconds.filter(|s| *s > 0.0)?;
        let path = match f.row.status {
            Status::Healthy => f.path.clone(),
            Status::Recovered | Status::Partly => f.output.clone().filter(|p| p.is_file())?,
            _ => return None,
        };
        Some(media::Source { id, path, seconds })
    }

    /// Writes a report of every file, or of the chosen ones (`ids`).
    pub fn export(
        &self,
        format: job_protocol::ExportFormat,
        to: &Path,
        ids: Option<&[FileId]>,
    ) -> std::io::Result<()> {
        let files: Vec<FileRec> = {
            let j = self.lock();
            match ids {
                Some(ids) => ids
                    .iter()
                    .filter_map(|id| j.files.get(id).cloned())
                    .collect(),
                None => j.files.values().cloned().collect(),
            }
        };
        let bytes = match format {
            job_protocol::ExportFormat::Csv => export::csv(&files),
            job_protocol::ExportFormat::Json => {
                export::json(&files, &|id| persist::load_detail(&self.0.dir, id))
            }
        };
        persist::write_atomic(to, &bytes)
    }

    // ---- events and saving -------------------------------------------------------------------

    fn emitter(&self) {
        let mut last_save = Instant::now() - SAVE_INTERVAL;
        let mut last_auto = Instant::now() - AUTO_INTERVAL;
        loop {
            std::thread::sleep(EVENT_INTERVAL);
            let (event, save, tick, wake) = {
                let mut j = self.lock();
                // "Repair as files are found": queue the files that settled since the last
                // look. While a walk runs, folders settle with time alone (SETTLE_QUIET).
                let was = j.scan_busy;
                let now = Instant::now();
                let mut wake = false;
                if now.saturating_duration_since(last_auto) >= AUTO_INTERVAL {
                    j.scan_busy = j.scanning();
                    if j.auto_check || j.walkers > 0 || was != j.scan_busy {
                        last_auto = now;
                        j.auto_check = false;
                        wake = j.auto_queue(now) > 0;
                    }
                    // The scan ended: repairs may take every slot now.
                    wake |= was && !j.scan_busy;
                }
                let event = if j.snapshot {
                    j.snapshot = false;
                    j.dirty.clear();
                    j.view_dirty = false;
                    Some(JobEvent::Snapshot {
                        job: j.view(),
                        files: j.rows(),
                    })
                } else if !j.dirty.is_empty() || j.view_dirty {
                    let ids = std::mem::take(&mut j.dirty);
                    j.view_dirty = false;
                    let files = ids
                        .iter()
                        .filter_map(|id| j.files.get(id).map(|f| f.row.clone()))
                        .collect();
                    Some(JobEvent::Changed {
                        job: j.view(),
                        files,
                    })
                } else {
                    None
                };
                let save = if j.save_dirty && !j.synthetic && last_save.elapsed() >= SAVE_INTERVAL {
                    j.save_dirty = false;
                    Some(save_bytes(&j))
                } else {
                    None
                };
                let tick = event.as_ref().map(|ev| {
                    let job = match ev {
                        JobEvent::Snapshot { job, .. } | JobEvent::Changed { job, .. } => job,
                    };
                    let done = job.phase == Phase::Done;
                    OsTick {
                        phase: job.phase,
                        repair: job.repair.clone(),
                        settings: job.settings.clone(),
                        recovered: if done { j.count(Status::Recovered) } else { 0 },
                        partly: if done { j.count(Status::Partly) } else { 0 },
                        failed: if done { j.count(Status::Failed) } else { 0 },
                    }
                });
                (event, save, tick, wake)
            };
            if wake {
                self.0.work.notify_all();
            }
            if let Some(t) = tick {
                if let Some(h) = self
                    .0
                    .os_hook
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    h(&t);
                }
            }
            if let Some(ev) = event {
                let ch = self.0.channel.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(ch) = ch.as_ref() {
                    let _ = ch.send(ev);
                }
            }
            if let Some(bytes) = save {
                last_save = Instant::now();
                if let Err(e) = persist::write_atomic(&persist::job_file(&self.0.dir), &bytes) {
                    eprintln!("[job] cannot save the job: {e}");
                }
            }
            if self.0.shutdown.load(Ordering::Relaxed) && self.0.busy.load(Ordering::SeqCst) == 0 {
                return;
            }
        }
    }

    /// Sets the receiver of the job's state for the operating system integration.
    pub fn set_os_hook(&self, hook: OsHook) {
        *self.0.os_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Writes the job file now.
    pub fn flush(&self) {
        let j = self.lock();
        if j.synthetic {
            return;
        }
        let bytes = save_bytes(&j);
        drop(j);
        let _ = persist::write_atomic(&persist::job_file(&self.0.dir), &bytes);
    }

    /// Repairs in work.
    pub fn busy(&self) -> usize {
        self.0.busy.load(Ordering::SeqCst)
    }

    /// Closing the app: cancels repairs in work (they go back to the queue), stops the
    /// workers and waits up to `wait` for them, then writes the job file.
    pub fn shutdown(&self, wait: Duration) {
        self.0.shutdown.store(true, Ordering::SeqCst);
        {
            let j = self.lock();
            j.scan_cancel.store(true, Ordering::Relaxed);
            for flag in j.cancels.values() {
                flag.store(true, Ordering::Relaxed);
            }
            if let Some(m) = &j.moving {
                m.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.0.work.notify_all();
        let deadline = Instant::now() + wait;
        while self.busy() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.drop_others(None);
        self.flush();
    }

    // ---- performance test hook ---------------------------------------------------------------

    /// Test hook: replaces the job with `n` made-up files and changes them as a repair would,
    /// for measuring the page with thousands of rows. Nothing is read or written on disk.
    pub fn synthetic(&self, n: u32, rate_per_second: u32) {
        let cams = [
            "Canon EOS R5",
            "GoPro camera",
            "DJI camera",
            "Apple device",
            "Sony camera",
            UNKNOWN_CAMERA,
        ];
        {
            let mut j = self.lock();
            let generation = j.generation + 1;
            let settings = j.settings.clone();
            *j = Job {
                settings,
                generation,
                synthetic: true,
                walked: true,
                snapshot: true,
                ran: true,
                ..Job::default()
            };
            j.roots = vec![PathBuf::from("Synthetic shoot")];
            for i in 0..n {
                let cam = cams[(i as usize * 7 / 3) % cams.len()];
                let rec = FileRec {
                    row: FileRow {
                        id: i,
                        name: format!("CLIP_{i:05}.MP4"),
                        folder: format!(
                            "Synthetic shoot/card-{}/DCIM/{:03}MEDIA",
                            i % 5,
                            100 + i % 37
                        ),
                        camera: cam.to_string(),
                        size: 20_000_000 + (i as u64 * 7_919_993) % 2_000_000_000,
                        seconds: Some(5.0 + (i % 300) as f64),
                        status: Status::Waiting,
                        progress: 0.0,
                        note: None,
                        line: "Waiting to repair".into(),
                        recording: None,
                        spans: Vec::new(),
                        moved: false,
                    },
                    path: PathBuf::from(format!("/synthetic/{i}.MP4")),
                    dropped: false,
                    needs_clip: false,
                    clip_helps: false,
                    planned: 1,
                    output: None,
                    output_notice: None,
                    clip: None,
                    clip_found: false,
                    own_camera: None,
                    mode: None,
                    sound: None,
                    sibling_camera: None,
                    signature: None,
                    job_camera: None,
                    use_anyway: Vec::new(),
                    forced_clip: None,
                    frame_rate: None,
                    others: Vec::new(),
                    read_tries: 0,
                    moved_from: None,
                };
                j.files.insert(i, rec);
            }
            j.next_id = n;
            j.run = Run {
                total: n,
                total_bytes: j.files.values().map(|f| f.row.size).sum(),
                started: Some(Instant::now()),
                ..Run::default()
            };
        }
        let h = self.clone();
        std::thread::spawn(move || {
            let step = Duration::from_secs_f64(1.0 / rate_per_second.max(1) as f64);
            for i in 0..n {
                for p in [0.3f32, 0.7] {
                    let mut j = h.lock();
                    if !j.synthetic {
                        return;
                    }
                    if let Some(f) = j.files.get_mut(&i) {
                        f.row.status = Status::Repairing;
                        f.row.progress = p;
                        f.row.line = "Repairing".into();
                    }
                    j.dirty.insert(i);
                    j.view_dirty = true;
                    drop(j);
                    std::thread::sleep(step / 3);
                }
                let mut j = h.lock();
                if !j.synthetic {
                    return;
                }
                let status = match i % 23 {
                    0 => Status::Failed,
                    1..=3 => Status::Partly,
                    4 => Status::Unsupported,
                    _ => Status::Recovered,
                };
                if let Some(f) = j.files.get_mut(&i) {
                    f.row.status = status;
                    f.row.progress = 0.0;
                    f.row.line = status.label().into();
                    // Lost spans to draw: damage inside Partly files, a cut-off end on some
                    // Recovered ones.
                    let len = f.row.seconds.unwrap_or(10.0);
                    let at = 0.15 + (i % 11) as f64 * 0.06;
                    if status == Status::Partly {
                        let lost = len * (0.03 + (i % 7) as f64 * 0.02);
                        f.row.spans = vec![Span {
                            from: len * at,
                            to: len * at + lost,
                            kind: job_protocol::LossKind::Damaged,
                            audio_only: false,
                            held: false,
                        }];
                        f.row.seconds = Some(len - lost);
                        f.row.recording = Some(len);
                    } else if status == Status::Recovered && i % 5 == 0 {
                        let cut = 1.0 + (i % 4) as f64;
                        f.row.spans = vec![Span {
                            from: len,
                            to: len + cut,
                            kind: job_protocol::LossKind::Cutoff,
                            audio_only: false,
                            held: false,
                        }];
                        f.row.recording = Some(len + cut);
                        f.row.note = Some(format!("ends early · last {cut:.1} s never saved"));
                    }
                }
                j.dirty.insert(i);
                j.finish_in_run(i, true);
                drop(j);
                std::thread::sleep(step / 3);
            }
        });
    }
}

/// `+12.3 s` since `t0`.
fn stamp(t0: Instant) -> String {
    format!("+{:>6.1} s", t0.elapsed().as_secs_f64())
}

/// The stamp of the result line: the last log line's stamp.
fn stamp_end(log: &[String]) -> String {
    log.last()
        .and_then(|l| l.split("  ").next())
        .unwrap_or("")
        .to_string()
}

fn save_bytes(j: &Job) -> Vec<u8> {
    serde_json::to_vec(&persist::SavedRef {
        version: persist::VERSION,
        roots: &j.roots,
        walked: j.walked && j.walkers == 0,
        clips: &j.clips,
        ran: j.ran,
        next_id: j.next_id,
        files: j.files.values().collect(),
        auto_repair: j.auto_repair,
        on_card: j.on_card,
        move_folders: &j.move_folders,
    })
    .unwrap_or_default()
}

/// Puts a saved job back. Files cut off by a crash go back to the queue; the job opens paused.
/// Returns the folders to walk again when a walk was cut off.
fn restore(job: &mut Job, saved: persist::Saved) -> Vec<PathBuf> {
    job.roots = saved.roots;
    job.clips = saved.clips;
    job.ran = saved.ran;
    job.next_id = saved.next_id;
    job.auto_repair = saved.auto_repair;
    job.on_card = saved.on_card;
    job.move_folders = saved.move_folders;
    job.auto_check = true;
    let mut again = Vec::new();
    let mut interrupted = 0;
    for mut f in saved.files {
        let id = f.row.id;
        f.row.progress = 0.0;
        // Left by a crash: closing the app deletes them.
        for o in f.others.drain(..) {
            compare::delete(&o.path);
        }
        match f.row.status {
            // Up to 0.3.0 a file without a byte was called unsupported.
            Status::Unsupported if f.row.size == 0 && walk::is_video_name(&f.row.name) => {
                f.row.status = Status::Empty;
            }
            Status::Reading => job.diag_q.push_back(id),
            Status::Repairing | Status::Waiting => {
                if f.row.status == Status::Repairing {
                    interrupted += 1;
                    if let Some(o) = f.output.take() {
                        remove_partial_output(&o);
                    }
                    f.output_notice = None;
                }
                // Ready here; `enqueue` below makes it Waiting (it never queues a file that is
                // Waiting already).
                f.row.status = Status::Ready;
                again.push(id);
            }
            _ => {}
        }
        job.by_path.insert(f.path.clone());
        job.files.insert(id, f);
    }
    moving::reconcile(job);
    if !again.is_empty() {
        job.paused = true;
        job.enqueue(&again);
        // Whole sentences, one message each, so each has one translation.
        let mut notice = String::from("FootageFix closed before this job finished. ");
        notice.push_str(&match again.len() {
            1 => "1 file will start again when you press Resume.".to_string(),
            n => format!("{n} files will start again when you press Resume."),
        });
        match interrupted {
            0 => {}
            1 => notice.push_str(" 1 had started; its partial file was deleted."),
            n => notice.push_str(&format!(
                " {n} had started; their partial files were deleted."
            )),
        }
        job.notice = Some(notice);
    }
    job.snapshot = true;
    if saved.walked {
        Vec::new()
    } else {
        job.roots.iter().filter(|r| r.is_dir()).cloned().collect()
    }
}

/// Deletes what an interrupted repair left: its output (written by this job, never an
/// original) and its hidden work folder or temporary file next to it.
fn remove_partial_output(output: &Path) {
    let Some(name) = output.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    if !walk::is_our_output(&name) {
        return;
    }
    let _ = std::fs::remove_file(output);
    let dir = footagefix_core::volume::parent_dir(output);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let prefix = format!(".{}", name.chars().take(180).collect::<String>());
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if !n.starts_with(&prefix) {
            continue;
        }
        if n.ends_with(footagefix_core::pipeline::WORK_SUFFIX) {
            let _ = std::fs::remove_dir_all(e.path());
        } else if n.ends_with(&footagefix_core::repair::partial_suffix()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The text of "Copy details", with the home folder and all but the last folder of every path
/// left out: people paste it into public issues.
fn copy_text(d: &FileDetail) -> String {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    let mut raw = format!("{}\n\n{}\n\n{}", d.path, d.log.join("\n"), d.technical);
    // The internal score is not shown in the inspector; it is here, for bug reports.
    if let Some(o) = &d.outcome
        && let Some(s) = o.score
    {
        raw.push_str(&format!(
            "\n\nRepair score: {s} of 1000 (internal: ranks the methods tried)"
        ));
        for a in o.attempts.iter().filter(|a| a.score.is_some()) {
            raw.push_str(&format!(
                "\n  {}: {} of 1000 ({})",
                a.label,
                a.score.unwrap_or(0),
                a.state
            ));
        }
    }
    job_protocol::redact_paths(&raw, home.as_deref())
}

/// The detail of a file whose diagnosis has not been saved.
fn blank_detail(f: &FileRec) -> FileDetail {
    FileDetail {
        id: f.row.id,
        path: f.path.display().to_string(),
        headline: f.row.line.clone(),
        explanation: String::new(),
        format: String::new(),
        tags: Vec::new(),
        tracks: Vec::new(),
        warnings: Vec::new(),
        methods: Vec::new(),
        clip: None,
        clip_suggested: false,
        output: None,
        output_notice: None,
        outcome: None,
        log: Vec::new(),
        technical: String::new(),
        actions: Vec::new(),
        copy_text: None,
        players: Vec::new(),
        repair: None,
        nothing_recorded: false,
        others: 0,
        can_share: false,
        moved_from: None,
    }
}

/// True for errors that mean the file was not read at all: the disk, card or share did not
/// give its bytes. They say nothing about the file.
fn not_read(kind: &str) -> bool {
    matches!(
        kind,
        "not_found"
            | "drive_timeout"
            | "io"
            | "read_error"
            | "permission_denied"
            | "input_unreadable"
    )
}

/// Sets a file's row from its diagnosis. Returns the detail to save.
fn apply_diagnosis(f: &mut FileRec, result: Result<JobDiagnosis, AppError>) -> FileDetail {
    let mut detail = blank_detail(f);
    let d = match result {
        Ok(d) => d,
        // The file could not be read (a drive that went to sleep, an unmounted share): no
        // verdict, only "Not read". It is read again when it can be reached.
        Err(e) if not_read(e.kind) => {
            f.row.status = Status::Unread;
            f.row.line = format!("Not read yet: {}", e.title);
            f.row.note = Some(e.message.clone());
            detail.headline = f.row.line.clone();
            detail.explanation = format!(
                "{} FootageFix has not looked inside this file yet, so it says nothing about \
                 it. {}",
                e.message, e.next_step
            );
            detail.technical = e.details;
            detail.log.push(format!("Diagnosis: {}", detail.headline));
            return detail;
        }
        Err(e) => {
            f.row.status = Status::Unsupported;
            f.row.line = e.title.clone();
            f.row.note = Some(e.message.clone());
            detail.headline = e.title;
            detail.explanation = format!("{} {}", e.message, e.next_step);
            detail.technical = e.details;
            detail.log.push(format!("Diagnosis: {}", detail.headline));
            return detail;
        }
    };
    let v = &d.view;
    f.row.camera =
        fingerprint::camera_group(d.camera.as_deref(), f.first_path(), d.mode.as_deref());
    f.own_camera = Some(f.row.camera.clone());
    f.mode = d.mode.clone();
    f.signature = d.signature.clone();
    f.sound = v.sound.clone();
    f.row.seconds = v.expected_seconds;
    f.row.size = v.size_bytes;
    f.row.note = None;
    f.needs_clip = v.clip_need == ClipNeed::Needed;
    // The frame scan rebuilds the file with guessed codec settings when no clip sits beside
    // it; a clip from the same camera is the surer source. (Canon's recovery index, or an
    // index to rewrite, needs none.)
    let scans = v
        .methods
        .iter()
        .any(|m| m.id == "generic_scan" && m.state == "ready");
    f.clip_helps = v.clip.is_none() && (v.clip_need != ClipNeed::No || scans);
    f.planned = v.methods.iter().filter(|m| m.state == "ready").count() as u32;
    f.clip = v.clip.clone();
    f.clip_found = v.clip_found;
    f.row.status = match v.status {
        "healthy" => Status::Healthy,
        "broken" if v.can_repair => Status::Ready,
        "broken" if v.clip_need == ClipNeed::Needed => Status::NeedsClip,
        _ if d.nothing_recorded => Status::Empty,
        _ => Status::Unsupported,
    };
    f.row.line = match f.row.status {
        // With a decision, the headline already says why and names the players.
        Status::Unsupported if v.decision.is_none() => v
            .unsupported
            .as_ref()
            .map(|u| u.message.clone())
            .unwrap_or_else(|| v.headline.clone()),
        _ => v.headline.clone(),
    };
    detail.players = player_marks(&v.players);
    detail.repair = Some(v.repair.to_string());
    detail.nothing_recorded = d.nothing_recorded;
    detail.headline = v.headline.clone();
    detail.explanation = v.explanation.clone();
    detail.format = v.format.clone();
    detail.tags = d.tags.clone();
    if let Some(cam) = &v.camera {
        detail.tags.retain(|t| t != cam);
    }
    if let Some(p) = d.video.clone().or_else(|| v.picture.clone()) {
        detail.tracks.push(Track {
            kind: "video".into(),
            text: p,
            state: String::new(),
        });
    }
    if let Some(s) = &v.sound {
        detail.tracks.push(Track {
            kind: "audio".into(),
            text: s.clone(),
            state: String::new(),
        });
    }
    detail.warnings = v.warnings.clone();
    detail.methods = v
        .methods
        .iter()
        .map(|m| MethodPlan {
            label: m.label.to_string(),
            state: m.state.to_string(),
            why: m.why.clone(),
        })
        .collect();
    detail.clip = v.clip.as_ref().map(|p| p.display().to_string());
    detail.clip_suggested = v.clip_found;
    detail.technical = v.technical.clone();
    detail.log.push(format!("Diagnosis: {}", v.headline));
    detail
}

/// The inspector's player lines.
fn player_marks(lines: &[crate::engine::general::PlayerLine]) -> Vec<PlayerMark> {
    lines
        .iter()
        .map(|p| PlayerMark {
            players: p.players.to_string(),
            plays: p.plays.to_string(),
            measured: p.measured,
            text: p.text.clone(),
        })
        .collect()
}

/// Sets a file's row from a finished repair, and the outcome part of its detail.
///
/// The row's status follows one rule: **Partly** only when recorded data inside the file is
/// lost (a damaged stretch, a track left out). A recording that stopped before it was saved, with
/// everything the file holds recovered, is **Recovered** with a note ("ends early · last 3.3 s
/// never saved"). So the label agrees with the score, which measures what is in the file.
fn apply_outcome(f: &mut FileRec, o: &FixOutcome, detail: &mut FileDetail) {
    f.row.progress = 0.0;
    f.row.note = None;
    f.row.recording = None;
    f.row.spans = Vec::new();
    let winner = o.attempts.iter().find(|a| a.state == "won");
    let score = winner.and_then(|a| a.score);
    let mut ends_early = None;
    match o.result {
        "repaired" => {
            let q = o.quality.as_ref();
            let level = q.map_or("partly", |q| q.level);
            let label = q.map_or_else(|| "Partly recovered".to_string(), |q| q.label.clone());
            f.row.status = if level == "partly" {
                Status::Partly
            } else {
                Status::Recovered
            };
            f.row.note = q.and_then(|q| q.note.clone());
            f.row.line = label;
            if o.recovered_seconds.is_some() {
                f.row.seconds = o.recovered_seconds;
            }
            f.row.spans = spans(o);
            let cut: f64 = o
                .lost
                .iter()
                .filter(|l| l.kind == LossKind::Cutoff && !l.audio_only)
                .filter_map(|l| l.seconds)
                .sum();
            ends_early = (cut > 0.0).then_some(cut);
            let end = f
                .row
                .spans
                .iter()
                .map(|s| s.to)
                .fold(o.expected_seconds.unwrap_or(0.0), f64::max);
            if !f.row.spans.is_empty() && end > f.row.seconds.unwrap_or(0.0) + 1e-3 {
                f.row.recording = Some(end);
            }
            f.output = o.output.clone().or(f.output.take());
        }
        "healthy" => {
            f.row.status = Status::Healthy;
            f.row.line = match &o.quality {
                // The check leaves something open.
                Some(q) => format!("Nothing to repair: {}", q.label),
                None => "Nothing to repair: the file is healthy".into(),
            };
            f.output = None;
        }
        _ => {
            f.row.status = Status::Failed;
            f.row.line = o
                .error
                .as_ref()
                .map(|e| e.title.clone())
                .unwrap_or_else(|| "Could not repair".into());
            f.output = None;
        }
    }
    let state = match f.row.status {
        Status::Recovered => "ok",
        Status::Partly => "partly",
        Status::Failed => "lost",
        _ => "",
    };
    let video_damaged = o
        .lost
        .iter()
        .any(|l| l.kind == LossKind::Damaged && !l.audio_only);
    let audio_damaged = o
        .lost
        .iter()
        .any(|l| l.kind == LossKind::Damaged && l.audio_only);
    for t in &mut detail.tracks {
        t.state = state.to_string();
        if state == "partly" {
            // Only the track that lost something is "partly".
            let hit = if t.kind == "video" {
                video_damaged
            } else {
                audio_damaged || video_damaged
            };
            if !hit {
                t.state = "ok".into();
            }
        }
    }
    detail.tracks.retain(|t| t.kind != "left");
    for l in &o.left_out {
        detail.tracks.push(Track {
            kind: "left".into(),
            text: l.clone(),
            state: "lost".into(),
        });
    }
    detail.outcome = Some(Outcome {
        label: if f.row.status == Status::Failed {
            "Could not repair".into()
        } else {
            f.row.line.clone()
        },
        score,
        recovered_seconds: o.recovered_seconds,
        expected_seconds: o.expected_seconds,
        video_frames: o.video_frames,
        lost: o
            .lost
            .iter()
            .map(|l| Lost {
                message: l.message.clone(),
                seconds: l.seconds,
                from: l.from,
                to: l.to,
                held: l.held,
                kind: protocol_kind(l.kind),
                audio_only: l.audio_only,
            })
            .collect(),
        left_out: o.left_out.clone(),
        ends_early,
        explain: winner.map(|a| a.explain.clone()).unwrap_or_default(),
        attempts: o
            .attempts
            .iter()
            .map(|a| Attempt {
                label: a.label.to_string(),
                state: a.state.to_string(),
                score: a.score,
                note: a.note.clone(),
            })
            .collect(),
        summary: o.summary.clone(),
        error: o
            .error
            .as_ref()
            .map(|e| format!("{}\n{}\n{}", e.title, e.message, e.next_step)),
        timing: o.timing_note.clone(),
        rate: o.rate.clone(),
        complete: o.complete,
        settings: o.settings.clone(),
        unassigned_bytes: o.unassigned_bytes,
        clip_used: o.clip_used.clone(),
        notes: o.notes.clone(),
    });
    detail.technical = o.details.clone();
    // The Players section now speaks of the repaired file, measured on this computer.
    if o.result == "repaired" && !o.players.is_empty() {
        detail.players = player_marks(&o.players);
    }
    reconcile_diagnosis(o, detail);
    // Offer clips a check that can be wrong turned away, only when the result is not whole,
    // and never the clip already used anyway.
    f.use_anyway = if matches!(f.row.status, Status::Failed | Status::Partly) {
        o.use_anyway
            .iter()
            .filter(|c| f.forced_clip.as_ref() != Some(*c))
            .take(MAX_USE_ANYWAY)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
}

/// The inspector action that repairs with a clip a check turned away; the clip's index in
/// [`FileRec::use_anyway`] follows a colon.
const USE_CLIP_ANYWAY: &str = "use_clip_anyway";
/// The inspector action that reads a "Not read" file again.
const READ_AGAIN: &str = "read_again";
/// Times a "Not read" file is read again by itself when it can be reached.
const AUTO_REREADS: u8 = 3;
/// How often "Not read" files are looked at.
const REREAD_INTERVAL: Duration = Duration::from_secs(30);
/// At most this many clips are offered.
const MAX_USE_ANYWAY: usize = 3;

/// "Use this clip anyway" buttons for a file, one per clip a check that can be wrong turned
/// away ([`FileRec::use_anyway`]).
fn use_anyway_actions(f: &FileRec) -> Vec<DetailAction> {
    let one = f.use_anyway.len() == 1;
    f.use_anyway
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let name = file_name(c);
            DetailAction {
                action: format!("{USE_CLIP_ANYWAY}:{n}"),
                label: if one {
                    "Use this clip anyway".into()
                } else {
                    format!("Use {name} anyway")
                },
                hint: format!(
                    "FootageFix turned {name} away on its frame rate or recording mode, and that \
                     check can be wrong. Use it only if you know it was recorded on the same \
                     camera in the same mode. Every frame is still checked against it, and the \
                     result says if the sound and picture lengths disagree."
                ),
            }
        })
        .collect()
}

/// A file's name for the screen, without its folders.
fn file_name(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
}

/// Damage the quick read cannot see. The diagnosis reads the file's structure in about a
/// second; it does not read the media data. A file whose index is missing can also hold a
/// stretch of zeros or noise in the middle, which only the repair finds. After a repair, the
/// tags and the explanation say what the repair found, so they agree with the lost spans, the
/// label and the score.
fn reconcile_diagnosis(o: &FixOutcome, detail: &mut FileDetail) {
    if o.result != "repaired" {
        return;
    }
    const DAMAGE: &str = "Damage mid-file";
    const ENDS: &str = "Ends early";
    let damaged: Vec<&crate::engine::general::LostView> = o
        .lost
        .iter()
        .filter(|l| l.kind == LossKind::Damaged)
        .collect();
    let has = |d: &FileDetail, t: &str| d.tags.iter().any(|x| x == t);
    if !damaged.is_empty() && !has(detail, DAMAGE) {
        detail
            .tags
            .insert(1.min(detail.tags.len()), DAMAGE.to_string());
        let secs: f64 = damaged.iter().filter_map(|l| l.seconds).sum();
        let at = damaged
            .iter()
            .filter_map(|l| Some((l.from?, l.to?)))
            .map(|(a, b)| format!("{}–{}", clock(a), clock(b)))
            .collect::<Vec<_>>();
        let what = if damaged.iter().all(|l| l.audio_only) {
            "sound"
        } else {
            "video"
        };
        let mut line = format!(
            "The repair also found damaged data inside the file: {} of {what} could not be read",
            seconds_text(secs)
        );
        if !at.is_empty() {
            line.push_str(&format!(" ({})", at.join(", ")));
        }
        line.push_str(" and was left out.");
        if !detail.explanation.contains(&line) {
            if !detail.explanation.is_empty() {
                detail.explanation.push(' ');
            }
            detail.explanation.push_str(&line);
        }
    }
    let cut = o
        .lost
        .iter()
        .any(|l| l.kind == LossKind::Cutoff && !l.audio_only);
    let cut_tag = detail
        .tags
        .iter()
        .any(|t| t == "Cut off before saving" || t == "Incomplete copy" || t == ENDS);
    if cut && !cut_tag {
        detail
            .tags
            .insert(1.min(detail.tags.len()), ENDS.to_string());
    }
}

/// "0:07", "1:02:03", or "0.33 s" below ten seconds.
fn clock(s: f64) -> String {
    if s < 10.0 {
        return format!("{s:.2} s");
    }
    let t = s.round() as u64;
    let (h, m, sec) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

/// "0.1 s", "4 s", "2 min 5 s".
fn seconds_text(s: f64) -> String {
    if s < 10.0 {
        format!("{:.1} s", s.max(0.1))
    } else if s < 60.0 {
        format!("{} s", s.round())
    } else {
        let t = s.round() as u64;
        format!("{} min {} s", t / 60, t % 60)
    }
}

fn protocol_kind(k: LossKind) -> job_protocol::LossKind {
    match k {
        LossKind::Cutoff => job_protocol::LossKind::Cutoff,
        LossKind::Damaged => job_protocol::LossKind::Damaged,
        LossKind::Track => job_protocol::LossKind::Track,
        LossKind::Timing | LossKind::Tones | LossKind::Other => job_protocol::LossKind::Other,
    }
}

/// The placed losses of a repair, in recording order, for the strips.
fn spans(o: &FixOutcome) -> Vec<Span> {
    let mut v: Vec<Span> = o
        .lost
        .iter()
        .filter_map(|l| {
            let (from, to) = (l.from?, l.to?);
            (to > from).then_some(Span {
                from,
                to,
                kind: protocol_kind(l.kind),
                audio_only: l.audio_only,
                held: l.held,
            })
        })
        .collect();
    v.sort_by(|a, b| a.from.total_cmp(&b.from));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_found_damage_is_added_to_the_diagnosis() {
        // A GoPro file with no index and 1 MiB of zeros in the middle: the quick read says
        // "Cut off before saving", the repair loses 0.33–0.46 s.
        let o = FixOutcome {
            result: "repaired",
            output: None,
            quality: None,
            headline: String::new(),
            recovered_seconds: Some(0.63),
            expected_seconds: Some(0.75),
            video_frames: Some(38),
            lost: vec![crate::engine::general::LostView {
                message: "damaged".into(),
                seconds: Some(0.117),
                from: Some(0.334),
                to: Some(0.451),
                held: false,
                kind: LossKind::Damaged,
                audio_only: false,
            }],
            left_out: Vec::new(),
            decode_errors: None,
            previews: Vec::new(),
            attempts: Vec::new(),
            summary: Vec::new(),
            complete: None,
            settings: None,
            unassigned_bytes: None,
            clip_used: None,
            notes: Vec::new(),
            error: None,
            details: String::new(),
            use_anyway: Vec::new(),
            timing_note: None,
            rate: None,
            alternatives: Vec::new(),
            players: Vec::new(),
        };
        let mut d = blank_detail(&rec(1, Status::Partly));
        d.tags = vec!["Cut off before saving".into(), "A clip helps".into()];
        d.explanation = "This recording was cut off before the camera finished saving it.".into();
        reconcile_diagnosis(&o, &mut d);
        reconcile_diagnosis(&o, &mut d);
        assert_eq!(
            d.tags,
            vec!["Cut off before saving", "Damage mid-file", "A clip helps"]
        );
        assert!(d.explanation.ends_with(
            "The repair also found damaged data inside the file: 0.1 s of video could not be \
             read (0.33 s–0.45 s) and was left out."
        ));
        assert_eq!(d.explanation.matches("The repair also").count(), 1);
    }

    fn rec(id: FileId, status: Status) -> FileRec {
        FileRec {
            row: FileRow {
                id,
                name: format!("F{id}.MP4"),
                folder: "S".into(),
                camera: UNKNOWN_CAMERA.into(),
                size: 100,
                seconds: None,
                status,
                progress: 0.5,
                note: None,
                line: String::new(),
                recording: None,
                spans: Vec::new(),
                moved: false,
            },
            path: PathBuf::from(format!("/nowhere/F{id}.MP4")),
            dropped: false,
            needs_clip: false,
            clip_helps: false,
            planned: 1,
            output: None,
            output_notice: None,
            clip: None,
            clip_found: false,
            own_camera: None,
            mode: None,
            sound: None,
            sibling_camera: None,
            signature: None,
            job_camera: None,
            use_anyway: Vec::new(),
            forced_clip: None,
            frame_rate: None,
            others: Vec::new(),
            read_tries: 0,
            moved_from: None,
        }
    }

    #[test]
    fn phases_follow_the_files() {
        let mut j = Job::default();
        assert_eq!(j.phase(), Phase::Empty);
        j.files.insert(0, rec(0, Status::Reading));
        assert_eq!(j.phase(), Phase::Scanning);
        j.files.insert(0, rec(0, Status::Ready));
        assert_eq!(j.phase(), Phase::Ready);
        j.enqueue(&[0]);
        assert_eq!(j.phase(), Phase::Repairing);
        assert_eq!((j.run.total, j.run.total_bytes), (1, 100));
        j.set_status(0, Status::Recovered);
        j.finish_in_run(0, true);
        assert_eq!(j.phase(), Phase::Done);
        assert_eq!(j.view().repair.fraction, 1.0);
    }

    #[test]
    fn a_crash_puts_cut_off_repairs_back_in_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        // The output an interrupted repair left, its work folder, and an unrelated file.
        let out = dir.path().join("F1_repaired.mp4");
        std::fs::write(&out, b"half").unwrap();
        let work = dir.path().join(".F1_repaired.mp4.footagefix-work");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("generic_scan.mp4"), b"x").unwrap();
        let keep = dir.path().join("F1.MP4");
        std::fs::write(&keep, b"original").unwrap();

        let mut cut = rec(1, Status::Repairing);
        cut.output = Some(out.clone());
        let saved = persist::Saved {
            version: persist::VERSION,
            roots: vec![dir.path().to_path_buf()],
            walked: true,
            clips: BTreeMap::new(),
            ran: true,
            next_id: 4,
            files: vec![
                rec(0, Status::Recovered),
                cut,
                rec(2, Status::Waiting),
                rec(3, Status::Reading),
            ],
            auto_repair: false,
            on_card: false,
            move_folders: BTreeSet::new(),
        };
        let mut j = Job::default();
        let rewalk = restore(&mut j, saved);
        assert!(rewalk.is_empty());
        assert_eq!(j.files[&1].row.status, Status::Waiting);
        assert_eq!(j.files[&1].row.progress, 0.0);
        assert_eq!(j.files[&2].row.status, Status::Waiting);
        assert_eq!(j.files[&0].row.status, Status::Recovered);
        assert_eq!(j.repair_q.iter().copied().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(j.diag_q.iter().copied().collect::<Vec<_>>(), [3]);
        assert!(j.paused);
        assert_eq!(j.phase(), Phase::Repairing);
        assert!(
            j.notice
                .as_deref()
                .unwrap()
                .contains("2 files will start again")
        );
        assert!(!out.exists(), "the partial output is deleted");
        assert!(!work.exists(), "the work folder is deleted");
        assert!(keep.exists(), "the original stays");
        assert_eq!(j.next_id, 4);
    }

    pub(super) fn handle(j: Job, dir: PathBuf) -> JobHandle {
        JobHandle(Arc::new(Shared {
            job: Mutex::new(j),
            work: Condvar::new(),
            channel: Mutex::new(None),
            dir,
            settings_file: PathBuf::new(),
            fallback: PathBuf::new(),
            promised: Mutex::new(HashSet::new()),
            shutdown: AtomicBool::new(false),
            busy: AtomicUsize::new(0),
            os_hook: Mutex::new(None),
            diag_delay_ms: AtomicU64::new(0),
        }))
    }

    fn failed_outcome(use_anyway: Vec<PathBuf>) -> FixOutcome {
        FixOutcome {
            result: "failed",
            output: None,
            quality: None,
            headline: String::new(),
            recovered_seconds: None,
            expected_seconds: None,
            video_frames: None,
            lost: Vec::new(),
            left_out: Vec::new(),
            decode_errors: None,
            previews: Vec::new(),
            attempts: Vec::new(),
            summary: Vec::new(),
            complete: None,
            settings: None,
            unassigned_bytes: None,
            clip_used: None,
            notes: Vec::new(),
            error: None,
            details: String::new(),
            use_anyway,
            timing_note: None,
            rate: None,
            alternatives: Vec::new(),
            players: Vec::new(),
        }
    }

    /// An unfinished recording (a `.DAT`) shows every player as "won't play" (a rule) before
    /// its repair; after it, the Players section shows the repaired file's measured players.
    /// A failed repair keeps the diagnosis's players.
    #[test]
    fn players_follow_the_repaired_file() {
        use crate::engine::general::PlayerLine;
        let mut f = rec(0, Status::Repairing);
        let mut d = blank_detail(&f);
        d.players = player_marks(&[PlayerLine {
            players: "QuickTime Player",
            plays: "no",
            measured: false,
            text: "Won't play in QuickTime Player: unfinished recording: no index (expected)."
                .into(),
        }]);
        let before = d.players.clone();
        let mut o = failed_outcome(Vec::new());
        o.players = vec![PlayerLine {
            players: "QuickTime Player",
            plays: "yes",
            measured: true,
            text: "Plays in QuickTime Player (checked here: the first and last seconds decode)."
                .into(),
        }];
        apply_outcome(&mut f, &o, &mut d);
        assert_eq!(d.players, before, "a failed repair keeps the diagnosis");

        o.result = "repaired";
        o.quality = Some(crate::engine::general::Quality {
            level: "full",
            label: "Fully recovered".into(),
            note: None,
        });
        apply_outcome(&mut f, &o, &mut d);
        assert_eq!(d.players.len(), 1);
        assert_eq!(d.players[0].plays, "yes");
        assert!(d.players[0].measured);
        // The protocol carries them to the inspector.
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["players"][0]["plays"], "yes");
        assert_eq!(v["players"][0]["measured"], true);
        let back: FileDetail = serde_json::from_value(v).unwrap();
        assert_eq!(back.players, d.players);
    }

    /// An estimated frame timing reaches the inspector as one sentence; a measured one does
    /// not.
    #[test]
    fn estimated_timing_reaches_the_inspector() {
        let mut f = rec(0, Status::Repairing);
        let mut d = blank_detail(&f);
        let mut o = failed_outcome(Vec::new());
        o.result = "repaired";
        o.quality = Some(crate::engine::general::Quality {
            level: "full",
            label: "Fully recovered".into(),
            note: None,
        });
        o.timing_note = Some("Frame timing is estimated: …".into());
        apply_outcome(&mut f, &o, &mut d);
        let out = d.outcome.as_ref().unwrap();
        assert_eq!(out.timing.as_deref(), Some("Frame timing is estimated: …"));
        o.timing_note = None;
        apply_outcome(&mut f, &o, &mut d);
        assert_eq!(d.outcome.unwrap().timing, None);
    }

    /// A clip the diagnosis found beside the file is not forced as a reference: the repair
    /// may search for a fitting clip and fall back to the built-in profiles.
    #[test]
    fn an_auto_found_clip_is_not_forced() {
        let mut f = rec(0, Status::Ready);
        f.clip = Some(PathBuf::from("/x/FOUND.MP4"));
        f.clip_found = true;
        assert!(!f.choose_repair_clip(None));
        assert!(f.clip_found);
        assert!(!f.choose_repair_clip(Some(PathBuf::from("/x/GROUP.MP4"))));
        assert!(!f.clip_found);
    }

    /// The internal score is not in the inspector, so "Copy details" carries it.
    #[test]
    fn copy_details_carry_the_internal_score() {
        let mut d = blank_detail(&rec(1, Status::Recovered));
        d.outcome = Some(Outcome {
            label: "Recovered".into(),
            score: Some(999),
            recovered_seconds: None,
            expected_seconds: None,
            video_frames: None,
            lost: Vec::new(),
            left_out: Vec::new(),
            ends_early: None,
            explain: Vec::new(),
            attempts: vec![job_protocol::Attempt {
                label: "Rebuild the index".into(),
                state: "won".into(),
                score: Some(999),
                note: "Passed the checks of the repaired file".into(),
            }],
            summary: Vec::new(),
            error: None,
            timing: None,
            rate: None,
            complete: Some(true),
            settings: None,
            unassigned_bytes: None,
            clip_used: None,
            notes: Vec::new(),
        });
        let text = copy_text(&d);
        assert!(text.contains("Repair score: 999 of 1000"), "{text}");
        assert!(
            text.contains("Rebuild the index: 999 of 1000 (won)"),
            "{text}"
        );
    }

    /// A repair that failed because the frame-rate check turned clips away offers them; a
    /// clip already used anyway is not offered again, and a whole result offers nothing.
    #[test]
    fn a_failed_repair_offers_the_clips_a_soft_check_turned_away() {
        let (a, b) = (PathBuf::from("/x/A001.MP4"), PathBuf::from("/x/A002.MP4"));
        let mut f = rec(0, Status::Repairing);
        let mut d = blank_detail(&f);
        apply_outcome(&mut f, &failed_outcome(vec![a.clone(), b.clone()]), &mut d);
        assert_eq!(f.row.status, Status::Failed);
        assert_eq!(f.use_anyway, [a.clone(), b.clone()]);
        let acts = use_anyway_actions(&f);
        assert_eq!(acts.len(), 2);
        assert_eq!(acts[1].action, "use_clip_anyway:1");
        assert_eq!(acts[1].label, "Use A002.MP4 anyway");
        assert!(!acts[0].hint.contains("/x/"), "{}", acts[0].hint);

        f.forced_clip = Some(a.clone());
        apply_outcome(&mut f, &failed_outcome(vec![a.clone(), b.clone()]), &mut d);
        assert_eq!(f.use_anyway, std::slice::from_ref(&b));
        assert_eq!(use_anyway_actions(&f)[0].label, "Use this clip anyway");

        let mut o = failed_outcome(vec![b]);
        o.result = "repaired";
        o.quality = Some(crate::engine::general::Quality {
            level: "full",
            label: "Fully recovered".into(),
            note: None,
        });
        apply_outcome(&mut f, &o, &mut d);
        assert_eq!(f.row.status, Status::Recovered);
        assert!(f.use_anyway.is_empty());
    }

    /// Another method's result can take the place of the kept one: files, row and inspector change
    /// places, and it can be changed back. The files are gone after the app closes.
    #[test]
    fn another_result_can_be_kept_and_is_deleted_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("shoot");
        let hidden = media.join(compare::DIR);
        std::fs::create_dir_all(&hidden).unwrap();
        let (out, alt) = (
            media.join("A_repaired.mp4"),
            hidden.join("A_repaired.remux.mp4"),
        );
        std::fs::write(&out, "first").unwrap();
        std::fs::write(&alt, "second").unwrap();
        let store = dir.path().join("job");
        let mut f = rec(0, Status::Partly);
        f.output = Some(out.clone());
        f.row.seconds = Some(20.0);
        let mut other = rec(0, Status::Recovered);
        other.row.seconds = Some(21.0);
        other.row.line = "Fully recovered".into();
        let mut d = blank_detail(&f);
        d.headline = "kept first".into();
        persist::save_detail(&store, &d);
        d.headline = "the other".into();
        f.others = vec![compare::Other {
            path: alt.clone(),
            row: other.row,
            detail: d,
        }];
        let mut j = Job::default();
        j.files.insert(0, f);
        let h = handle(j, store.clone());
        assert_eq!(h.detail(0).unwrap().others, 1);
        assert_eq!(h.result_path(0, 1), Some(alt.clone()));

        assert!(h.keep_other(0, 2).is_err());
        h.keep_other(0, 1).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"second");
        let d = h.detail(0).unwrap();
        assert_eq!((d.headline.as_str(), d.others), ("the other", 1));
        assert_eq!(h.lock().files[&0].row.status, Status::Recovered);
        assert_eq!(h.lock().files[&0].row.seconds, Some(21.0));
        // And back.
        h.keep_other(0, 1).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"first");
        assert_eq!(h.detail(0).unwrap().headline, "kept first");

        h.shutdown(Duration::ZERO);
        assert!(!hidden.exists());
        assert!(out.exists());
    }

    /// A chosen frame rate queues a repaired file again, is saved with the job, and is refused
    /// for a file with no result.
    #[test]
    fn a_chosen_frame_rate_queues_the_file_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Job::default();
        j.files.insert(0, rec(0, Status::Recovered));
        j.files.insert(1, rec(1, Status::Failed));
        let h = handle(j, dir.path().to_path_buf());
        assert!(!h.action(1, "frame_rate:25/1"));
        assert!(!h.action(0, "frame_rate:0/1"));
        assert!(h.action(0, "frame_rate:30000/1001"));
        let j = h.lock();
        assert_eq!(j.files[&0].row.status, Status::Waiting);
        assert_eq!(j.files[&0].frame_rate.as_deref(), Some("30000/1001"));
        let saved: persist::Saved = serde_json::from_slice(&save_bytes(&j)).unwrap();
        assert_eq!(saved.files[0].frame_rate.as_deref(), Some("30000/1001"));
    }

    /// Pressing "Use this clip anyway" queues the file with the override; the choice is saved
    /// with the job, so after a crash the repair still uses that clip with the override, even
    /// when its camera group has another clip.
    #[test]
    fn use_clip_anyway_queues_the_file_and_survives_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let clip = PathBuf::from("/x/A002.MP4");
        let mut j = Job::default();
        let mut f = rec(0, Status::Failed);
        f.use_anyway = vec![PathBuf::from("/x/A001.MP4"), clip.clone()];
        j.files.insert(0, f);
        j.files.insert(1, rec(1, Status::Recovered));
        let h = handle(j, dir.path().to_path_buf());

        let d = h.detail(0).unwrap();
        assert_eq!(d.actions.len(), 2);
        assert!(h.detail(1).unwrap().actions.is_empty());
        assert!(!h.action(0, "use_clip_anyway:7"));
        assert!(!h.action(0, "retry"));
        assert!(!h.action(1, "use_clip_anyway:0"));
        assert!(h.action(0, "use_clip_anyway:1"));
        assert!(!h.action(0, "use_clip_anyway:1"), "offered once");
        {
            let j = h.lock();
            let f = &j.files[&0];
            assert_eq!(f.row.status, Status::Waiting);
            assert_eq!(f.forced_clip.as_ref(), Some(&clip));
            assert!(f.use_anyway.is_empty());
            assert_eq!(j.repair_q.iter().copied().collect::<Vec<_>>(), [0]);
        }
        assert!(h.detail(0).unwrap().actions.is_empty());

        // The app dies before the repair starts; the job file is read back.
        let bytes = save_bytes(&h.lock());
        let saved: persist::Saved = serde_json::from_slice(&bytes).unwrap();
        let mut j = Job::default();
        restore(&mut j, saved);
        assert_eq!(j.repair_q.iter().copied().collect::<Vec<_>>(), [0]);
        let f = j.files.get_mut(&0).unwrap();
        assert_eq!(f.forced_clip.as_ref(), Some(&clip));
        assert!(f.choose_repair_clip(Some(PathBuf::from("/x/GROUP.MP4"))));
        assert_eq!(f.clip.as_ref(), Some(&clip));

        // Without the override the group's clip is used, without force.
        let mut g = rec(2, Status::Waiting);
        assert!(!g.choose_repair_clip(Some(PathBuf::from("/x/GROUP.MP4"))));
        assert_eq!(g.clip, Some(PathBuf::from("/x/GROUP.MP4")));
    }

    /// A file that is still being read shows no verdict, even when a detail with that id was
    /// saved before (an earlier job's file); a new job never reuses an id.
    #[test]
    fn an_unread_file_shows_no_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = blank_detail(&rec(0, Status::Unsupported));
        old.headline = "This is not a video file FootageFix recognizes.".into();
        old.tags = vec!["Format not supported".into()];
        persist::save_detail(dir.path(), &old);
        let mut j = Job::default();
        j.files.insert(0, rec(0, Status::Reading));
        j.next_id = 1;
        let h = handle(j, dir.path().to_path_buf());
        let d = h.detail(0).unwrap();
        assert!(d.tags.is_empty(), "{:?}", d.tags);
        assert!(!d.headline.contains("not a video"), "{}", d.headline);
        // Once read, the saved detail is the file's own.
        h.lock().files.get_mut(&0).unwrap().row.status = Status::Unsupported;
        assert_eq!(h.detail(0).unwrap().tags, ["Format not supported"]);
        assert!(h.clear());
        assert_eq!(h.lock().next_id, 1, "ids keep counting after New job");
    }

    /// A file the drive did not give (a sleeping share, an unmounted volume) is "Not read",
    /// never a verdict; "Read again" and the automatic re-read put it back in the queue.
    #[test]
    fn a_file_that_could_not_be_read_is_not_read_not_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path().join("A001.MP4");
        std::fs::write(&there, b"x").unwrap();
        let mut j = Job::default();
        for (id, kind) in [(0, "drive_timeout"), (1, "not_found"), (2, "not_a_file")] {
            let mut f = rec(id, Status::Reading);
            f.path = if id == 0 {
                there.clone()
            } else {
                dir.path().join("gone.MP4")
            };
            let e = AppError::new(
                kind,
                "The drive did not answer",
                "It slept.".into(),
                "Wake it.",
            );
            let d = apply_diagnosis(&mut f, Err(e));
            if id < 2 {
                assert_eq!(f.row.status, Status::Unread, "{kind}");
                assert!(d.headline.starts_with("Not read yet"), "{}", d.headline);
            } else {
                assert_eq!(f.row.status, Status::Unsupported, "{kind}");
            }
            j.files.insert(id, f);
        }
        assert_eq!(
            j.phase(),
            Phase::Ready,
            "a file not read does not hold the job in reading"
        );
        let h = handle(j, dir.path().to_path_buf());
        assert_eq!(h.detail(0).unwrap().actions[0].action, "read_again");
        // The automatic re-read takes the file that can be reached, not the missing one.
        assert_eq!(h.reread_unread(), 1);
        {
            let mut j = h.lock();
            assert_eq!(j.files[&0].row.status, Status::Reading);
            assert_eq!(j.files[&1].row.status, Status::Unread);
            assert_eq!(j.diag_q.iter().copied().collect::<Vec<_>>(), [0]);
            j.diag_q.clear();
            // After AUTO_REREADS tries it waits for "Read again".
            let f = j.files.get_mut(&0).unwrap();
            f.row.status = Status::Unread;
            f.read_tries = AUTO_REREADS;
        }
        assert_eq!(h.reread_unread(), 0);
        assert!(h.action(0, "read_again"));
        assert_eq!(h.lock().files[&0].read_tries, 0);
        assert_eq!(h.retry(&[1]), 1, "Retry reads a file that was not read");
        assert_eq!(h.lock().files[&1].row.status, Status::Reading);
    }

    #[test]
    fn stop_returns_waiting_files_to_ready() {
        let mut j = Job::default();
        for id in 0..3 {
            j.files.insert(id, rec(id, Status::Ready));
        }
        j.enqueue(&[0, 1, 2]);
        let h = JobHandle(Arc::new(Shared {
            job: Mutex::new(j),
            work: Condvar::new(),
            channel: Mutex::new(None),
            dir: PathBuf::new(),
            settings_file: PathBuf::new(),
            fallback: PathBuf::new(),
            promised: Mutex::new(HashSet::new()),
            shutdown: AtomicBool::new(false),
            busy: AtomicUsize::new(0),
            os_hook: Mutex::new(None),
            diag_delay_ms: AtomicU64::new(0),
        }));
        h.stop();
        let j = h.lock();
        assert!(j.files.values().all(|f| f.row.status == Status::Ready));
        assert!(j.repair_q.is_empty());
        assert_eq!(j.run.total, 0);
        assert_eq!(j.phase(), Phase::Ready);
    }
}
