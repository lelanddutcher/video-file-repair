//! The broker: owns the session, reads files and runs jobs on one worker thread, and does what
//! the tools ask.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use footagefix_core::container;
use footagefix_core::diagnose::{Container, DiagnoseOptions};
use footagefix_core::pipeline::{self, settings};
use footagefix_core::read_at::FileSource;
use footagefix_core::repair::ReferenceSource;

use crate::attempt;
use crate::audit::{Audit, Hook};
use crate::facts;
use crate::links::Links;
use crate::precision::{Grid, Level};
use crate::protect;
use crate::schema;
use crate::session::{
    Attempt, Decision, File, Item, ItemState, Job, Lock, Now, OpenError, PathText, Request, Root,
    Session, Settings, Stamp, drive_of, fingerprint, look, now_at, really_under, settle, stamp,
};
use crate::tools::{Place, Refusal, place};
use crate::wire::{Checked, Id, IdKind, Val};

/// Attempts whose video is kept for each file until one is accepted.
const KEEP: usize = 3;

/// What the person chose.
#[derive(Clone, Debug)]
pub struct Config {
    /// Folders of broken videos, or single files.
    pub inputs: Vec<PathBuf>,
    /// Folders of healthy videos from the same cameras. They only lend their settings.
    pub healthy: Vec<PathBuf>,
    /// Where the repaired files go.
    pub out: PathBuf,
    pub level: Level,
    /// Attempts per file, instead of the level's own limit.
    pub attempts: Option<u32>,
    /// Refuse an output folder whose session has other broken videos, instead of going on with
    /// these ones in it. Two folders then never share a session.
    pub same_inputs: bool,
}

/// How often the broker looks whether the files are still the same ones.
const LOOK: Duration = Duration::from_secs(5);

/// The largest `attempts`.
pub const MAX_ATTEMPTS: u32 = 200;

pub(crate) struct Inner {
    state: Mutex<Session>,
    /// Signalled when a job or the reading of files moves on.
    moved: Condvar,
    /// The running item's cancel flag and percent.
    cancel: Mutex<Option<Arc<AtomicBool>>>,
    percent: Mutex<Progress>,
    /// Files still to be read.
    reading: AtomicBool,
    /// The files of this start are known.
    found: AtomicBool,
    closing: AtomicBool,
    links: Links,
    pub(crate) audit: Audit,
    pub(crate) connections: AtomicU64,
    /// The protection of each open connection.
    pub(crate) open: Mutex<BTreeMap<u64, &'static str>>,
    /// A file is not the one that was read: look at the folders again.
    changed: AtomicBool,
    folders: Vec<PathBuf>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// After `links`: the session is free when its private folder is gone.
    _lock: Lock,
}

/// How far the running attempt is. An answer shows the value of the last full step of time
/// ([`Level::publish_tick_ms`]): how fast a file moves on says something about it.
struct Progress {
    start: Instant,
    tick: u128,
    step: u128,
    now: u32,
    shown: u32,
}

impl Progress {
    fn new(tick_ms: u64) -> Progress {
        Progress {
            start: Instant::now(),
            tick: tick_ms.into(),
            step: 0,
            now: 0,
            shown: 0,
        }
    }

    /// `at` is the time since the start.
    fn shown(&mut self, at: Duration) -> u32 {
        let step = at.as_millis() / self.tick;
        if step > self.step {
            (self.step, self.shown) = (step, self.now);
        }
        self.shown
    }

    fn set(&mut self, at: Duration, percent: u32) {
        // First what the last step showed, then the new value.
        self.shown(at);
        self.now = percent;
    }
}

/// Files that somebody still writes, for example while a card is copied: their size and time, and
/// since when. They are read when both are the same for [`LOOK`].
type Busy = BTreeMap<Id, (Stamp, Instant)>;

/// How an item of a job ended.
enum End {
    Done(Id, Attempt),
    /// The file has no attempts left, is closed, or is another one now.
    Skipped,
    /// The file or the healthy clip cannot be read now. The item waits until it can.
    Away,
    Cancelled,
}

/// A running broker. Clones share it.
#[derive(Clone)]
pub struct Broker(pub(crate) Arc<Inner>);

/// One file for the person's own screen.
#[derive(Clone, Debug)]
pub struct Named {
    pub id: Id,
    pub path: PathBuf,
    /// Inside the folder that the person gave; empty for a single file.
    pub inside: PathBuf,
    pub place: Place,
    /// Why the agent closed it: one of the words that `reject` takes.
    pub reason: Option<String>,
    /// The accepted result.
    pub output: Option<PathBuf>,
    pub rejected: bool,
    pub clip_only: bool,
    /// The file is not there any more, or another one is at its path.
    pub gone: bool,
    /// Nobody looked whether this file is still the same one ([`Session::look_again`]).
    pub unchecked: bool,
    /// The agent does not know this file yet; the id is not saved.
    pub new: bool,
}

/// Every file with its real path, first the ones that are there. For the person, never for an
/// answer.
pub fn names_of(s: &Session) -> Vec<Named> {
    let named = |id: &Id, f: &File, path: PathBuf, gone: bool| Named {
        id: id.clone(),
        path,
        inside: f.rel.path().to_path_buf(),
        place: match s.unchecked.contains(id) {
            true => Place::NotChecked,
            _ if gone => Place::Other,
            _ => place(s, f),
        },
        reason: match &f.decision {
            Decision::Rejected { reason } => Some(reason.clone()),
            _ => None,
        },
        output: match &f.decision {
            Decision::Accepted { output, .. } => Some(s.out().join(output.path())),
            _ => None,
        },
        rejected: matches!(f.decision, Decision::Rejected { .. }),
        clip_only: !gone && s.roots[f.root].clips_only,
        gone,
        unchecked: s.unchecked.contains(id),
        new: s.new.contains(id),
    };
    let here = s
        .files
        .iter()
        .map(|(id, f)| named(id, f, s.path_of(f), false));
    let gone = (s.gone.iter()).map(|(id, g)| named(id, &g.file, g.path.path().into(), true));
    let mut v: Vec<Named> = here.chain(gone).collect();
    v.sort_by(|a, b| (a.gone, &a.path).cmp(&(b.gone, &b.path)));
    v
}

impl Broker {
    /// Opens (or resumes) the session in `config.out` and starts to read the files.
    pub fn open(config: Config) -> Result<Broker, OpenError> {
        let roots = (config.inputs.iter().map(|p| Root::new(p, false)))
            .chain(config.healthy.iter().map(|p| Root::new(p, true)))
            .collect();
        let (out, roots) = settle(&config.out, roots)?;
        // First the lock: a second broker would change the first one's jobs.
        crate::session::output_dir(&out)
            .map_err(|e| OpenError::Io("cannot make the output folder", e))?;
        let folder = Session::folder_in(&out);
        crate::session::private_dir(&folder)
            .map_err(|e| OpenError::Io("cannot make the session folder", e))?;
        let lock = lock(&folder.join("lock"))?;
        let limit = config.attempts.map(|n| n.clamp(1, MAX_ATTEMPTS));
        let mut s = Session::open(&out, roots, config.level, limit, config.same_inputs)?;
        let links = Links::make(&mut s)
            .map_err(|e| OpenError::Io("cannot make a private temporary folder", e))?;
        let io = |e| OpenError::Io("cannot save the session", e);
        s.save().map_err(io)?;
        let audit = Audit::open(s.folder()).map_err(|e| OpenError::Io("cannot open the log", e))?;
        let folders = (s.roots.iter().map(|r| r.path().to_path_buf()))
            .chain([s.out().to_path_buf()])
            .collect();
        let b = Broker(Arc::new(Inner {
            state: Mutex::new(s),
            moved: Condvar::new(),
            cancel: Mutex::new(None),
            percent: Mutex::new(Progress::new(1000)),
            reading: AtomicBool::new(true),
            found: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            links,
            audit,
            connections: AtomicU64::new(0),
            open: Mutex::new(BTreeMap::new()),
            changed: AtomicBool::new(false),
            folders,
            worker: Mutex::new(None),
            _lock: lock,
        }));
        let w = b.clone();
        let worker = std::thread::spawn(move || w.work());
        *b.0.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
        Ok(b)
    }

    /// Every file with its real path, for the person's own screen.
    pub fn names(&self) -> Vec<Named> {
        names_of(&self.state())
    }

    /// Calls `hook` with each message after it is logged.
    pub fn on_audit(&self, hook: Hook) {
        self.0.audit.on_entry(hook);
    }

    /// Whether other users are kept out of the input and output folders.
    pub fn folders_closed(&self) -> bool {
        protect::closed_to_others(&self.0.folders)
    }

    pub(crate) fn folders(&self) -> &[PathBuf] {
        &self.0.folders
    }

    #[cfg(unix)]
    pub(crate) fn socket(&self) -> Option<PathBuf> {
        self.0.links.socket()
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, Session> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn reading(&self) -> bool {
        self.0.reading.load(Ordering::Relaxed)
    }

    /// Waits for the first look into the folders, for at most `most`. Before it, no file is known.
    pub(crate) fn found_files(&self, most: Duration) -> bool {
        let found = || self.0.found.load(Ordering::Relaxed);
        let end = Instant::now() + most;
        let mut s = self.state();
        while !found() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let r = self
                .0
                .moved
                .wait_timeout(s, left.min(Duration::from_millis(100)));
            s = r.unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }

    pub(crate) fn percent(&self) -> u32 {
        let mut p = self.progress();
        let at = p.start.elapsed();
        p.shown(at)
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.0.percent.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Like [`Broker::close`], but first lets the worker end, for at most `most`: ffmpeg and the
    /// scratch files of the running attempt are then gone too.
    pub fn finish(&self, most: Duration) {
        let end = Instant::now() + most;
        self.0.closing.store(true, Ordering::Relaxed);
        self.0.moved.notify_all();
        let ended = || {
            let w = self.0.worker.lock().unwrap_or_else(|e| e.into_inner());
            w.as_ref().is_none_or(|w| w.is_finished())
        };
        while !ended() && Instant::now() < end {
            // Again each time: the worker may have been between two attempts.
            self.stop_running();
            std::thread::sleep(Duration::from_millis(20));
        }
        self.close();
    }

    /// Stops the running attempt and the worker, and removes the links and the socket. Its folder
    /// stays ([`Links::close`]). Unfinished jobs can be resumed in the next run.
    ///
    /// It does not wait for the worker, which can still write a scratch file. Before the process
    /// ends, use [`Broker::finish`].
    pub fn close(&self) {
        self.0.closing.store(true, Ordering::Relaxed);
        self.stop_running();
        self.0.moved.notify_all();
        self.0.links.close();
    }

    fn stop_running(&self) {
        if let Some(c) = &*self.0.cancel.lock().unwrap_or_else(|e| e.into_inner()) {
            c.store(true, Ordering::Relaxed);
        }
    }

    // ---- The worker -------------------------------------------------------------------------

    fn work(&self) {
        let mut busy = Busy::new();
        let mut drives = self.drives();
        let mut unread = self.find_files(&mut busy);
        self.0.found.store(true, Ordering::Relaxed);
        self.0.moved.notify_all();
        let mut looked = Instant::now();
        let mut since_save = 0;
        // Which methods apply depends on whether there is a healthy file. Files that were read
        // before the first one was found are read again.
        let mut early: Vec<Id> = Vec::new();
        while !self.0.closing.load(Ordering::Relaxed) {
            if looked.elapsed() > LOOK {
                let start = Instant::now();
                // A card that was put in later can have any files.
                if self.drives() != drives || !self.all_the_same(&mut busy) {
                    self.0.changed.store(true, Ordering::Relaxed);
                }
                unread.extend(self.quiet(&mut busy));
                // A slow drive is not asked all the time.
                looked = Instant::now() + start.elapsed() * 20;
            }
            if self.0.changed.swap(false, Ordering::Relaxed) {
                self.0.reading.store(true, Ordering::Relaxed);
                drives = self.drives();
                unread = self.find_files(&mut busy);
                early.clear();
                let _ = self.state().save();
            }
            unread.retain(|i| !busy.contains_key(i));
            // Jobs first: an agent waits for them.
            if let Some((job, item)) = self.next_item() {
                self.run_item(&job, item);
            } else if let Some(id) = unread.pop() {
                self.0.reading.store(true, Ordering::Relaxed);
                self.read_file(&id, &mut busy);
                let s = self.state();
                if s.files.values().any(|f| f.lends) {
                    let poor = |i: &Id| s.files.get(i).is_some_and(|f| !f.lends);
                    unread.extend(early.drain(..).filter(|i| poor(i) && *i != id));
                } else {
                    early.push(id);
                }
                drop(s);
                since_save += 1;
                if since_save >= 25 || unread.is_empty() {
                    since_save = 0;
                    let _ = self.state().save();
                }
            } else {
                self.0.reading.store(false, Ordering::Relaxed);
                self.0.moved.notify_all();
                let s = self.state();
                let _ = self.0.moved.wait_timeout(s, Duration::from_millis(500));
            }
        }
    }

    /// The drive of each folder of this start, or `None` while it is not connected.
    fn drives(&self) -> Vec<Option<u64>> {
        let n = self.0.folders.len() - 1;
        self.0.folders[..n].iter().map(|p| drive_of(p)).collect()
    }

    /// Looks into the folders and returns the files that must be read.
    fn find_files(&self, busy: &mut Busy) -> Vec<Id> {
        let (roots, known) = self.state().known();
        let seen = look(&roots, &known);
        let mut s = self.state();
        let before: BTreeMap<Id, PathBuf> = (s.files.iter())
            .map(|(id, f)| (id.clone(), s.path_of(f)))
            .collect();
        s.take(seen);
        for id in before.keys().filter(|i| !s.files.contains_key(i)) {
            self.0.links.remove_healthy(id);
        }
        // A file that was read and then written to is perhaps still being copied.
        let paths: BTreeSet<&PathBuf> = before.values().collect();
        for (id, f) in &s.files {
            if !before.contains_key(id) && f.stamp.is_fresh() && paths.contains(&s.path_of(f)) {
                busy.insert(id.clone(), (f.stamp, Instant::now()));
            }
        }
        busy.retain(|id, _| s.files.contains_key(id));
        let mut unread = Vec::new();
        for (id, f) in &s.files {
            if f.facts.is_none() {
                unread.push(id.clone());
            } else if f.lends {
                self.0.links.add_healthy(id, &s.path_of(f));
            }
        }
        unread
    }

    /// Whether every file is still the one that was found, and none came back.
    fn all_the_same(&self, busy: &mut Busy) -> bool {
        let (here, away) = {
            let s = self.state();
            let here: Vec<_> = (s.files.iter())
                .filter(|(id, _)| !busy.contains_key(id))
                .map(|(id, f)| (id.clone(), s.path_of(f), f.stamp, f.print))
                .collect();
            let away: Vec<_> = (s.gone.values().filter(|g| !g.replaced))
                .map(|g| (g.path.path().to_path_buf(), g.file.stamp, g.file.print))
                .collect();
            (here, away)
        };
        for (id, p, was, print) in here {
            let now = Stamp::of(&p);
            if now == Some(was) {
                continue;
            }
            match (now, print) {
                (Some(now), None) => {
                    busy.insert(id, (now, Instant::now()));
                }
                // Only the system's record of the file is different.
                (Some(now), Some(_)) if now_at(&p, was, print) == Now::Same => {
                    if let Some(f) = self.state().files.get_mut(&id) {
                        f.stamp = now;
                    }
                }
                _ => return false,
            }
        }
        // Only in the folders of this start: the session can name any path.
        let roots = &self.0.folders[..self.0.folders.len() - 1];
        !away.iter().any(|(p, was, print)| {
            print.is_some()
                && roots.iter().any(|r| really_under(p, r))
                && now_at(p, *was, *print) == Now::Same
        })
    }

    /// Takes the files that nobody writes any more out of `busy`: they can be read.
    fn quiet(&self, busy: &mut Busy) -> Vec<Id> {
        let mut quiet = Vec::new();
        let ids: Vec<Id> = busy.keys().cloned().collect();
        for id in ids {
            let mut s = self.state();
            let path = s.files.get(&id).map(|f| s.path_of(f));
            let Some(now) = path.and_then(|p| Stamp::of(&p)) else {
                busy.remove(&id);
                self.0.changed.store(true, Ordering::Relaxed);
                continue;
            };
            let (was, since) = busy[&id];
            if now != was {
                busy.insert(id, (now, Instant::now()));
            } else if since.elapsed() >= LOOK {
                busy.remove(&id);
                if let Some(f) = s.files.get_mut(&id) {
                    (f.stamp, f.facts) = (now, None);
                }
                quiet.push(id);
            }
        }
        quiet
    }

    fn seen(&self, id: &Id) -> Now {
        let known = {
            let s = self.state();
            // Another file is at its path: it does not come back by waiting.
            if !s.files.contains_key(id) && !s.is_away(id) {
                return Now::Changed;
            }
            s.files.get(id).map(|f| (s.path_of(f), f.stamp, f.print))
        };
        known.map_or(Now::Missing, |(p, was, print)| now_at(&p, was, print))
    }

    /// Whether the file `id` is still the one that was found, by its size, its time and samples of
    /// its contents. When it is not, the worker looks into the folders again. Call it without the
    /// session's lock.
    pub(crate) fn now(&self, id: &Id) -> Now {
        let now = self.seen(id);
        if now != Now::Same {
            self.0.changed.store(true, Ordering::Relaxed);
            self.0.moved.notify_all();
        }
        now
    }

    fn read_file(&self, id: &Id, busy: &mut Busy) {
        let (real, size, level) = {
            let s = self.state();
            let Some(f) = s.files.get(id) else { return };
            (s.path_of(f), f.stamp.size, s.level)
        };
        let path = self.0.links.input(id, &real).ok();
        let healthy = self.settings_folder();
        let d = catch_unwind(AssertUnwindSafe(|| {
            pipeline::diagnose_and_plan_with(&path?, Some(healthy), &DiagnoseOptions::default())
                .ok()
        }))
        .unwrap_or(None);
        // Ctrl-C stops ffprobe too. The file is read again in the next run.
        if self.0.closing.load(Ordering::Relaxed) {
            return;
        }
        let val = match &d {
            Some(d) => facts::facts(d, level),
            None => facts::unreadable(size, level),
        };
        // A healthy file that FootageFix made is not a camera original.
        let lends = d.as_ref().is_some_and(facts::can_lend_settings)
            && !settings::is_footagefix_output(&real);
        let print = fingerprint(&real).ok();
        // The facts must be of this file, not of one that took its place in the meantime.
        let known = self.state().files.get(id).map(|f| f.print.is_some());
        let now = self.seen(id);
        if now != Now::Same {
            // One that was not read before, and that changes, is still being copied.
            match Stamp::of(&real).filter(|_| now == Now::Changed && known == Some(false)) {
                Some(stamp) => {
                    busy.insert(id.clone(), (stamp, Instant::now()));
                }
                None => self.0.changed.store(true, Ordering::Relaxed),
            }
            return;
        }
        let mut s = self.state();
        let checked = schema::FACTS.seal(val, level, &*s).ok();
        let group = d.as_ref().and_then(facts::group_key).map(|k| s.group_id(k));
        if let Some(f) = s.files.get_mut(id) {
            (f.facts, f.group, f.lends, f.print) = (checked, group, lends, print);
        }
        drop(s);
        if lends {
            self.0.links.add_healthy(id, &real);
        }
        self.0.moved.notify_all();
    }

    /// Every healthy file of the session, or the built-in settings when there is none.
    fn settings_folder(&self) -> ReferenceSource {
        let s = self.state();
        if !s.files.values().any(|f| f.lends) {
            return ReferenceSource::Builtin;
        }
        match self.0.links.healthy() {
            Some(d) => ReferenceSource::Dir(d),
            // Without links: the person's folder of healthy files, else the first folder.
            None => s
                .roots
                .iter()
                .filter(|r| r.path().is_dir())
                .max_by_key(|r| r.clips_only)
                .map_or(ReferenceSource::Builtin, |r| {
                    ReferenceSource::Dir(r.path().to_path_buf())
                }),
        }
    }

    /// The first item of the oldest job that is not stopped and can go on; marks it running.
    fn next_item(&self) -> Option<(Id, usize)> {
        let mut s = self.state();
        let ready = |j: &Job| {
            let ready = |i: &Item| i.state == ItemState::Waiting && !is_away(&s, j, i);
            j.items.iter().position(ready)
        };
        let (_, id, n) = (s.jobs.iter())
            .filter(|(_, j)| !j.stopped)
            .filter_map(|(id, j)| Some((j.number, id.clone(), ready(j)?)))
            .min_by_key(|(number, ..)| *number)?;
        s.jobs.get_mut(&id)?.items[n].state = ItemState::Running;
        Some((id, n))
    }

    fn run_item(&self, job: &Id, n: usize) {
        let started = Instant::now();
        let cancel = Arc::new(AtomicBool::new(false));
        *self.0.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());
        let tick = self.state().level.publish_tick_ms();
        *self.progress() = Progress::new(tick);
        let done = self.try_item(job, n, &cancel);
        // How long it took says something about the file: report only at the next full step. The
        // attempt goes into the session after that, so no other tool shows it early.
        if matches!(done, End::Done(..)) {
            let over = started.elapsed().as_millis() as u64 % tick;
            std::thread::sleep(Duration::from_millis(tick - over));
        }
        let mut s = self.state();
        let (attempt, state) = match done {
            End::Done(id, mut a) => {
                let file = a.file.clone();
                a.number = s
                    .attempts
                    .values()
                    .map(|a| a.number)
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1);
                s.attempts.insert(id.clone(), a);
                prune(&mut s, &file, KEEP);
                (Some(id), ItemState::Done)
            }
            End::Skipped => (None, ItemState::Skipped),
            // A cancelled one waits until the job is resumed.
            End::Away | End::Cancelled => (None, ItemState::Waiting),
        };
        if let Some(item) = s.jobs.get_mut(job).and_then(|j| j.items.get_mut(n)) {
            (item.attempt, item.state) = (attempt, state);
        }
        let _ = s.save();
        drop(s);
        *self.0.cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.0.moved.notify_all();
    }

    /// Counts one attempt and runs it.
    fn try_item(&self, job: &Id, n: usize, cancel: &Arc<AtomicBool>) -> End {
        let file = {
            let mut s = self.state();
            let limit = s.limit;
            let Some(j) = s.jobs.get(job) else {
                return End::Skipped;
            };
            let file = j.items[n].file.clone();
            let Some(f) = s.files.get_mut(&file) else {
                return End::Skipped;
            };
            // Without samples nobody could tell later whether a result is of this file.
            if f.used >= limit || f.decision != Decision::Open || f.print.is_none() {
                return End::Skipped;
            }
            f.used += 1;
            // Saved before the work, so a crash cannot give attempts back.
            if s.save().is_err() {
                return End::Skipped;
            }
            file
        };
        let end = self.run_attempt(job, n, cancel);
        // Without a result nothing was shown, and the agent did not cause it. A cancelled attempt
        // counts: its progress was shown.
        if matches!(end, End::Skipped | End::Away)
            && let Some(f) = self.state().files.get_mut(&file)
        {
            f.used = f.used.saturating_sub(1);
        }
        end
    }

    fn run_attempt(&self, job: &Id, n: usize, cancel: &Arc<AtomicBool>) -> End {
        let id = Id::random(IdKind::Attempt);
        let (file, request, real, out, level, clip) = {
            let s = self.state();
            let Some(j) = s.jobs.get(job) else {
                return End::Skipped;
            };
            let (file, request) = (j.items[n].file.clone(), j.request.clone());
            let Some(f) = s.files.get(&file) else {
                return End::Skipped;
            };
            let clip = request
                .clip
                .as_ref()
                .and_then(|c| s.files.get(c).map(|f| (c.clone(), s.path_of(f))));
            let real = s.path_of(f);
            (file, request, real, s.attempt_path(&id), s.level, clip)
        };
        // The worst of the file and the healthy clip.
        let now = {
            let (b, ids) = (self.clone(), (file.clone(), request.clip.clone()));
            move || {
                let clip = ids.1.as_ref().map_or(Now::Same, |c| b.now(c));
                match b.now(&ids.0) {
                    Now::Same => clip,
                    x => x,
                }
            }
        };
        let ended = |now| match now {
            Now::Changed => End::Skipped,
            _ => End::Away,
        };
        match now() {
            Now::Same => {}
            x => return ended(x),
        }
        let Ok(input) = self.0.links.input(&file, &real) else {
            return End::Skipped;
        };
        let reference = match (request.settings, clip) {
            (Settings::Clip, Some((c, p))) => match self.0.links.input(&c, &p) {
                Ok(p) => ReferenceSource::File(p),
                Err(_) => return End::Skipped,
            },
            (Settings::Clip, None) => return End::Skipped,
            (Settings::BuiltIn, _) => ReferenceSource::Builtin,
            (Settings::Auto, _) => self.settings_folder(),
        };
        let output = self.0.links.attempt(&id, &out);
        let done = attempt::run(&attempt::Attempt {
            input: &input,
            output: &output,
            reference,
            request: &request,
            name: real.file_name().map(|n| n.to_string_lossy().into_owned()),
            level,
            cancel: cancel.clone(),
            progress: &|p| {
                let mut g = self.progress();
                let at = g.start.elapsed();
                g.set(at, p.min(99));
            },
            still: Arc::new({
                let now = now.clone();
                move || now() == Now::Same
            }),
        });
        let Some(done) = done else {
            return End::Cancelled;
        };
        // A result is of this file when the file was still there after the method had read it. What
        // happened later, while the result was tested, does not matter.
        if !(done.written && done.whole) {
            let now = now();
            if done.written || now != Now::Same {
                let _ = std::fs::remove_file(&out);
                return ended(now);
            }
        }
        let s = self.state();
        let blocked = || schema::RESULT.seal(attempt::failed("other").result, level, &*s);
        let result = schema::RESULT
            .seal(done.result, level, &*s)
            .or_else(|_| blocked())
            .expect("the fixed result matches its schema");
        let attempt = Attempt {
            file,
            number: 0,
            request,
            result,
            score: done.score,
            complete: done.complete,
            kept: done.written,
        };
        End::Done(id, attempt)
    }

    // ---- What the tools do ------------------------------------------------------------------

    /// An id that the session gave out, but whose file is another one now, is refused.
    fn must_be_same(&self, id: &Id) -> Result<(), Refusal> {
        if !self.state().files.contains_key(id) {
            return Err(Refusal::UnknownId);
        }
        match self.now(id) {
            Now::Same => Ok(()),
            Now::Changed => Err(Refusal::FileChanged),
            Now::Missing => Err(Refusal::CannotRead),
        }
    }

    /// The structure map, made at the first request.
    pub(crate) fn map(&self, id: &Id) -> Result<Checked, Refusal> {
        self.must_be_same(id)?;
        let (path, level) = {
            let s = self.state();
            let f = s.files.get(id).ok_or(Refusal::UnknownId)?;
            if let Some(m) = &f.map {
                return Ok(m.clone());
            }
            f.facts.as_ref().ok_or(Refusal::NotReadYet)?;
            let path = self.0.links.input(id, &s.path_of(f));
            (path.map_err(|_| Refusal::CannotRead)?, s.level)
        };
        let val = catch_unwind(AssertUnwindSafe(|| {
            let opts = DiagnoseOptions {
                decode_check: false,
                data_check: true,
                structure_only: true,
            };
            let d = pipeline::diagnose_and_plan_with(&path, Some(ReferenceSource::Builtin), &opts);
            Some(facts::map(&d.ok()?, &FileSource::open(&path).ok()?, level))
        }))
        .unwrap_or(None)
        .ok_or(Refusal::CannotRead)?;
        self.must_be_same(id)?;
        let mut s = self.state();
        let m = schema::MAP
            .seal(val, level, &*s)
            .map_err(|_| Refusal::Blocked)?;
        if let Some(f) = s.files.get_mut(id) {
            f.map = Some(m.clone());
        }
        Ok(m)
    }

    /// Tests healthy files' settings on a file, once.
    pub(crate) fn clips(&self, id: &Id) -> Result<Checked, Refusal> {
        self.must_be_same(id)?;
        let (path, level, tests) = {
            let s = self.state();
            let f = s.files.get(id).ok_or(Refusal::UnknownId)?;
            if let Some(c) = &f.clips {
                return Ok(c.clone());
            }
            // The answer is kept, so wait until every healthy file is known.
            if f.facts.is_none() || self.reading() {
                return Err(Refusal::NotReadYet);
            }
            // The same group first, then one file of each other group.
            let mut seen = BTreeSet::new();
            let (same, other): (Vec<_>, Vec<_>) = s
                .files
                .iter()
                .filter(|(i, x)| x.lends && *i != id)
                .partition(|(_, x)| x.group.is_some() && x.group == f.group);
            let tests: Vec<(Id, PathBuf)> = same
                .into_iter()
                .take(schema::MAX_CLIPS / 2)
                .chain(
                    other
                        .into_iter()
                        .filter(|(_, x)| seen.insert(x.group.clone())),
                )
                .take(schema::MAX_CLIPS)
                .filter_map(|(i, x)| Some((i.clone(), self.0.links.input(i, &s.path_of(x)).ok()?)))
                .collect();
            let path = self.0.links.input(id, &s.path_of(f));
            (path.map_err(|_| Refusal::CannotRead)?, s.level, tests)
        };
        let fits = catch_unwind(AssertUnwindSafe(|| fits(&path, &tests))).unwrap_or_default();
        let mut rows: Vec<(Id, &'static str, Option<f64>)> = tests
            .into_iter()
            .zip(
                fits.into_iter()
                    .chain(std::iter::repeat(("not_tested", None))),
            )
            .map(|((i, _), (w, s))| (i, w, s))
            .collect();
        let rank = |r: &(Id, &str, Option<f64>)| (r.1 == "good", r.2.unwrap_or(-1.0));
        rows.sort_by(|a, b| {
            let (a, b) = (rank(a), rank(b));
            b.0.cmp(&a.0).then(b.1.total_cmp(&a.1))
        });
        let list = rows.into_iter().map(|(i, w, share)| {
            let mut f = facts::Fields::default();
            f.put("file", Val::Id(i)).put("fit", Val::Word(w)).maybe(
                "read_percent",
                share.map(|x| Val::down(Grid::Percent, level, x * 100.0)),
            );
            f.done()
        });
        let val = Val::Obj(vec![("clips", Val::List(list.collect()))]);
        self.must_be_same(id)?;
        let mut s = self.state();
        let c = schema::CLIPS
            .seal(val, level, &*s)
            .map_err(|_| Refusal::Blocked)?;
        if let Some(f) = s.files.get_mut(id) {
            f.clips = Some(c.clone());
        }
        Ok(c)
    }

    pub(crate) fn add_job(&self, files: Vec<Id>, request: Request) -> Result<Id, Refusal> {
        let mut s = self.state();
        let id = Id::random(IdKind::Job);
        let number = s
            .jobs
            .values()
            .map(|j| j.number)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let items = files
            .into_iter()
            .map(|file| Item {
                file,
                state: ItemState::Waiting,
                attempt: None,
            })
            .collect();
        s.jobs.insert(
            id.clone(),
            Job {
                number,
                request,
                items,
                stopped: false,
            },
        );
        s.save().map_err(|_| Refusal::SaveFailed)?;
        drop(s);
        self.0.moved.notify_all();
        Ok(id)
    }

    /// Waits until `job` moves on or `most` has passed.
    pub(crate) fn wait_for(&self, job: &Id, most: Duration) {
        let end = Instant::now() + most;
        let mut s = self.state();
        let moved = |s: &Session| {
            s.jobs.get(job).map(|j| {
                let open = |i: &&Item| {
                    i.state == ItemState::Running
                        || (i.state == ItemState::Waiting && !is_away(s, j, i))
                };
                (j.stopped, j.items.iter().filter(open).count())
            })
        };
        let before = moved(&s);
        while before.is_some_and(|(stopped, open)| !stopped && open > 0) && moved(&s) == before {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self
                .0
                .moved
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub(crate) fn stop_job(&self, job: &Id) -> Result<(), Refusal> {
        let mut s = self.state();
        let j = s.jobs.get_mut(job).ok_or(Refusal::UnknownId)?;
        j.stopped = j.unfinished();
        let running = j.items.iter().any(|i| i.state == ItemState::Running);
        s.save().map_err(|_| Refusal::SaveFailed)?;
        drop(s);
        if running {
            self.stop_running();
        }
        self.0.moved.notify_all();
        Ok(())
    }

    pub(crate) fn resume_job(&self, job: &Id) -> Result<(), Refusal> {
        let mut s = self.state();
        let j = s.jobs.get_mut(job).ok_or(Refusal::UnknownId)?;
        j.stopped = false;
        s.save().map_err(|_| Refusal::SaveFailed)?;
        drop(s);
        self.0.moved.notify_all();
        Ok(())
    }

    /// Moves the attempt's video to the output folder under the real name.
    pub(crate) fn accept(&self, attempt: &Id) -> Result<Id, Refusal> {
        let file = self.state().attempts.get(attempt).map(|a| a.file.clone());
        self.must_be_same(&file.ok_or(Refusal::UnknownId)?)?;
        let mut s = self.state();
        let a = s.attempts.get(attempt).ok_or(Refusal::UnknownId)?;
        let file = a.file.clone();
        if !a.kept {
            return Err(Refusal::NotKept);
        }
        let f = s.files.get(&file).ok_or(Refusal::UnknownId)?;
        if matches!(&f.decision, Decision::Accepted { attempt: x, .. } if x == attempt) {
            return Ok(file);
        }
        take_back(&mut s, &file)?;
        let f = &s.files[&file];
        let (rel, stamp) = give(&s, f, attempt).map_err(|_| Refusal::SaveFailed)?;
        if let Some(f) = s.files.get_mut(&file) {
            f.decision = Decision::Accepted {
                attempt: attempt.clone(),
                output: PathText::new(&rel),
                stamp: Some(stamp),
            };
        }
        prune(&mut s, &file, 0);
        s.save().map_err(|_| Refusal::SaveFailed)?;
        Ok(file)
    }

    /// Closes or opens a file without a result.
    pub(crate) fn decide(&self, file: &Id, d: Decision) -> Result<(), Refusal> {
        let mut s = self.state();
        if !s.files.contains_key(file) {
            return Err(Refusal::UnknownId);
        }
        take_back(&mut s, file)?;
        let rejected = matches!(d, Decision::Rejected { .. });
        if let Some(f) = s.files.get_mut(file) {
            f.decision = d;
        }
        if rejected {
            prune(&mut s, file, 0);
        }
        s.save().map_err(|_| Refusal::SaveFailed)
    }
}

/// Whether an item cannot go on now, because its file or the healthy clip is not there.
pub(crate) fn is_away(s: &Session, j: &Job, i: &Item) -> bool {
    s.is_away(&i.file) || j.request.clip.as_ref().is_some_and(|c| s.is_away(c))
}

/// Tests each clip's settings on the start of the media data.
fn fits(path: &Path, clips: &[(Id, PathBuf)]) -> Vec<(&'static str, Option<f64>)> {
    let opts = DiagnoseOptions {
        decode_check: false,
        data_check: false,
        structure_only: true,
    };
    let d = pipeline::diagnose_and_plan_with(path, Some(ReferenceSource::Builtin), &opts);
    let d = d.ok();
    // Without its description, a file in packets says only whether the clip describes it.
    if let Some(d) = d
        .as_ref()
        .filter(|d| d.contents.as_ref().is_some_and(|f| f.lost_settings))
    {
        let Ok(src) = FileSource::open(path) else {
            return Vec::new();
        };
        return (clips.iter())
            .map(|(_, p)| match container::clip_fits(&src, d.container, p) {
                true => ("good", None),
                false => ("no", None),
            })
            .collect();
    }
    // Canon's own recovery index needs no scan; its method picks the clip itself.
    let Some(d) = d.filter(|d| d.payload_offset.is_some() && d.container != Container::CanonDat)
    else {
        return Vec::new();
    };
    let cancel = Arc::new(AtomicBool::new(false));
    clips
        .iter()
        .map(|(_, p)| match settings::clip_fit(&d, p, &cancel) {
            Ok(f) if f.share >= 0.9 => ("good", Some(f.share)),
            Ok(f) => ("poor", Some(f.share)),
            Err(_) => ("no", None),
        })
        .collect()
}

/// Moves an attempt's video to a free name in the output folder. Returns that name and the
/// file's stamp.
fn give(s: &Session, f: &File, attempt: &Id) -> std::io::Result<(PathBuf, (u64, u64))> {
    loop {
        let rel = s.output_for(f);
        let to = s.out().join(&rel);
        let dir = to.parent().unwrap_or(s.out());
        // A link in the output folder could lead into the originals.
        if !in_output(s, dir) || !is_own_video(&s.attempt_path(attempt)) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        std::fs::create_dir_all(dir)?;
        // Takes the name first: a file that appears there in the meantime is not replaced.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&to)
        {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            r => drop(r?),
        }
        if let Err(e) = std::fs::rename(s.attempt_path(attempt), &to) {
            let _ = std::fs::remove_file(&to);
            return Err(e);
        }
        return Ok((rel, stamp(&std::fs::metadata(&to)?)));
    }
}

/// Whether the part of `dir` that exists is really in the output folder.
fn in_output(s: &Session, dir: &Path) -> bool {
    let real = dir.ancestors().find_map(|a| a.canonicalize().ok());
    real.is_some_and(|r| r.starts_with(s.out()))
}

/// A file of its own, not another name for an original.
fn is_own_video(p: &Path) -> bool {
    let Ok(m) = p.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    let one = std::os::unix::fs::MetadataExt::nlink(&m) <= 1;
    #[cfg(not(unix))]
    let one = true;
    m.is_file() && one
}

/// Moves an accepted result back into the session folder.
fn take_back(s: &mut Session, file: &Id) -> Result<(), Refusal> {
    let Some(f) = s.files.get(file) else {
        return Ok(());
    };
    let Decision::Accepted {
        attempt,
        output,
        stamp: ours,
    } = f.decision.clone()
    else {
        return Ok(());
    };
    let from = s.out().join(output.path());
    // The person may have moved it already, or put another file there: then it is theirs.
    let kept = in_output(s, from.parent().unwrap_or(s.out()))
        && is_own_video(&from)
        && from
            .symlink_metadata()
            .is_ok_and(|m| Some(stamp(&m)) == ours);
    if kept {
        std::fs::rename(from, s.attempt_path(&attempt)).map_err(|_| Refusal::SaveFailed)?;
    }
    if let Some(a) = s.attempts.get_mut(&attempt) {
        a.kept = kept;
    }
    if let Some(f) = s.files.get_mut(file) {
        f.decision = Decision::Open;
    }
    Ok(())
}

/// Deletes the videos of all but the best `keep` attempts, except the accepted one.
fn prune(s: &mut Session, file: &Id, keep: usize) {
    let accepted = match s.file(file).map(|f| &f.decision) {
        Some(Decision::Accepted { attempt, .. }) => Some(attempt.clone()),
        _ => None,
    };
    let ranked = rank(s, file);
    let kept = ranked
        .into_iter()
        .filter(|i| s.attempts[i].kept && Some(i) != accepted.as_ref());
    for id in kept.skip(keep).collect::<Vec<_>>() {
        let _ = std::fs::remove_file(s.attempt_path(&id));
        if let Some(a) = s.attempts.get_mut(&id) {
            a.kept = false;
        }
    }
}

/// A file's attempts, best first: exact score, then the earlier one.
pub(crate) fn rank(s: &Session, file: &Id) -> Vec<Id> {
    let mut v: Vec<(&Id, &Attempt)> = s.attempts.iter().filter(|(_, a)| a.file == *file).collect();
    v.sort_by_key(|(_, a)| (std::cmp::Reverse((a.score, a.complete)), a.number));
    v.into_iter().map(|(i, _)| i.clone()).collect()
}

/// Whether an agent may still work on a file.
pub(crate) fn open_for_repair(s: &Session, f: &File) -> bool {
    f.decision == Decision::Open && f.used < s.limit && !s.roots[f.root].clips_only
}

/// Holds `p` as long as the returned value lives, against a second broker.
pub(crate) fn lock(p: &Path) -> Result<Lock, OpenError> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).write(true).truncate(false);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 0);
    let f = match crate::session::own_file(p, &mut o) {
        Ok(f) => f,
        Err(_) if cfg!(windows) && p.exists() => return Err(OpenError::InUse),
        Err(e) => return Err(OpenError::Io("cannot open the session folder", e)),
    };
    #[cfg(unix)]
    if !crate::session::lock_soon(&f) {
        return Err(OpenError::InUse);
    }
    Ok(Lock(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that another thread is starting has a copy of every open file for a moment.
    #[cfg(unix)]
    #[test]
    fn a_session_is_free_at_once_while_a_copy_of_its_lock_is_open() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("lock");
        let held = lock(&p).unwrap();
        let copy = held.0.try_clone().unwrap();
        assert!(matches!(lock(&p), Err(OpenError::InUse)));
        drop(held);
        assert!(lock(&p).is_ok());
        drop(copy);
    }

    /// A Matroska file without its start needs a healthy one of its own kind.
    #[test]
    fn a_healthy_file_in_packets_helps_one_like_it() {
        let t = tempfile::tempdir().unwrap();
        let make = |name: &str, size: &str| {
            let out = t.path().join(name);
            let made = std::process::Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
                .arg(format!("testsrc2=s={size}:r=25:d=4"))
                .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
                .arg(&out)
                .status();
            made.is_ok_and(|s| s.success()).then_some(out)
        };
        let (Some(whole), Some(like), Some(mp4)) = (
            make("a.mkv", "320x240"),
            make("b.mkv", "320x240"),
            make("c.mp4", "320x240"),
        ) else {
            return;
        };
        let mut b = std::fs::read(&whole).unwrap();
        b[..8192].fill(0);
        let broken = t.path().join("broken.mkv");
        std::fs::write(&broken, b).unwrap();
        let clips: Vec<(Id, PathBuf)> = [&like, &mp4]
            .map(|p| (Id::random(IdKind::File), p.clone()))
            .to_vec();
        for (_, p) in &clips {
            let d = footagefix_core::diagnose::diagnose(p).unwrap();
            assert!(facts::can_lend_settings(&d), "{}", p.display());
        }
        assert_eq!(fits(&broken, &clips), [("good", None), ("no", None)]);
        let d = footagefix_core::diagnose::diagnose(&broken).unwrap();
        assert!(!facts::can_lend_settings(&d));
    }

    #[test]
    fn progress_shows_only_full_steps() {
        let mut p = Progress::new(1000);
        let at = Duration::from_millis;
        p.set(at(300), 20);
        assert_eq!(p.shown(at(999)), 0);
        assert_eq!(p.shown(at(1000)), 20);
        p.set(at(1400), 35);
        assert_eq!(p.shown(at(1999)), 20);
        // Set after the step: the answer shows the value at the step.
        p.set(at(2100), 60);
        assert_eq!(p.shown(at(2900)), 35);
        assert_eq!(p.shown(at(9000)), 60);
    }

    /// The card was changed for one whose file has the same name, size, time and number. A result
    /// of the first one is not given to the second one.
    #[test]
    fn a_result_is_not_given_to_a_file_with_the_same_stamp() {
        let t = tempfile::tempdir().unwrap();
        let film = t.path().join("Films/a.mp4");
        std::fs::create_dir(t.path().join("Films")).unwrap();
        std::fs::write(&film, b"the first card").unwrap();
        let b = Broker::open(Config {
            inputs: vec![t.path().join("Films")],
            healthy: Vec::new(),
            out: t.path().join("out"),
            level: Level::Standard,
            attempts: None,
            same_inputs: false,
        })
        .unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while b.reading() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        let (file, attempt) = (b.names()[0].id.clone(), Id::random(IdKind::Attempt));
        let add = || {
            let mut s = b.state();
            std::fs::write(s.attempt_path(&attempt), b"a result").unwrap();
            let request = Request {
                method: None,
                settings: Settings::Auto,
                clip: None,
                use_anyway: false,
                skip_start: 0,
                skip_end: 0,
                try_all: false,
                rotate: 0,
                check: crate::session::Check::None,
            };
            let result = attempt::failed("other").result;
            let a = Attempt {
                file: file.clone(),
                number: 1,
                request,
                result: schema::RESULT.seal(result, Level::Standard, &*s).unwrap(),
                score: 1,
                complete: false,
                kept: true,
            };
            s.attempts.insert(attempt.clone(), a);
        };
        add();
        assert_eq!(b.accept(&attempt), Ok(file.clone()));
        b.decide(&file, Decision::Open).unwrap();
        {
            // Under the lock, so that the worker does not see the new stamp first.
            let mut s = b.state();
            std::fs::write(&film, b"the other card").unwrap();
            let f = s.files.get_mut(&file).unwrap();
            f.stamp = Stamp::of(&film).unwrap();
        }
        assert_eq!(b.accept(&attempt), Err(Refusal::FileChanged));
        while b.names().iter().all(|n| !n.gone) {
            assert!(Instant::now() < end, "the new file was not found");
            std::thread::sleep(Duration::from_millis(10));
        }
        let now = b.names();
        assert!(now.len() == 2 && now[0].id != file && !now[0].gone);
        assert_eq!(b.accept(&attempt), Err(Refusal::UnknownId));
        b.close();
        drop(b);
        // The worker ends a moment later.
        while crate::forget(&t.path().join("out")).is_err() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
