//! "Move damaged files": gets the damaged originals out of a folder, so it holds only good clips,
//! and puts them back when the person wants that.
//!
//! The rules (`docs/design/job-model.md`, "Moving damaged files"):
//!
//! - Only the person starts it, and only while nothing is read or repaired. New work waits until it
//!   is over ([`Job::moving`]).
//! - A file goes to `<folder>_damaged` **beside** the folder it was found in, into the same folders
//!   as before. That is the same drive, so it is only a rename. One file at a time goes through
//!   [`relocate`], which never writes over a file and leaves the original in place on every error.
//! - Nothing leaves a memory card, and nothing goes to one.
//! - The folder keeps a record of where each file was (`footagefix_core::moved`). It is written
//!   before the file moves. The engine uses it to find a healthy clip around the old place, and
//!   this module to put files back, also in a later job or after a crash.

use std::collections::HashMap;

use footagefix_core::{moved, volume};
use job_protocol::{
    MoveAsk, MoveGroup, MoveKind, MovePlan, MoveReport, MovedFile, MovingView, Stayed,
};

use super::relocate::{self, Stay, Way};
use super::*;

/// The inspector's button for one moved file.
pub(super) const PUT_BACK: &str = "put_back";

/// Folders of camera cards besides those [`output::card_root`] knows, at the top of a drive.
const MORE_CARD_FOLDERS: [&str; 4] = ["M4ROOT", "AVCHD", "XDROOT", "BPAV"];

/// Folder trees in which the camera keeps a list of its clips.
const LISTED: [&str; 6] = ["M4ROOT", "AVCHD", "BDMV", "XDROOT", "BPAV", "CONTENTS"];

const NOT_NOW: &str = "FootageFix is still reading or repairing. Move the files when it is done.";

/// Where a moved file was, and the folder that holds the record of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    pub from: PathBuf,
    pub folder: PathBuf,
}

/// The place of a file that FootageFix moved, from the record beside it. The record can come from
/// somebody else, so it may only name a video of the same type: "Put back" must not be a way to put
/// another kind of file into a folder of this computer.
pub(super) fn place_of(path: &Path) -> Option<Place> {
    let (folder, m) = moved::find(path)?;
    let kind = |p: &Path| p.extension().map(|e| e.to_ascii_lowercase());
    if kind(&m.from) != kind(path) || !walk::is_video_name(&file_name(&m.from)) {
        return None;
    }
    Some(Place {
        from: m.from,
        folder,
    })
}

/// A move at work ([`Job::moving`]).
#[derive(Debug, Default)]
pub(super) struct Moving {
    pub view: MovingView,
    pub cancel: Arc<AtomicBool>,
}

/// A file that can move.
struct Candidate {
    id: FileId,
    path: PathBuf,
    size: u64,
    kind: MoveKind,
    /// The repaired file, when there is one: the original leaves only while it is there.
    output: Option<PathBuf>,
}

/// Where a candidate goes.
struct Target {
    /// `Shoot_damaged`: holds the record.
    folder: PathBuf,
    /// The folder inside it, as the file had it before.
    dir: PathBuf,
    way: Way,
}

/// A file on its way to another drive. It is saved for as long as it is ([`persist::note_flight`]),
/// so after a crash it is known which file the person was moving. No other is ever finished.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InFlight {
    id: FileId,
    /// Where the job has the file: the original.
    old: PathBuf,
    /// The copy.
    new: PathBuf,
    /// The file's place after the move; none when it was on its way back.
    place: Option<Place>,
}

#[cfg(test)]
impl JobHandle {
    /// Carries a file as a move to another drive does. Gives what a crash would find in the middle.
    pub fn carry_away(&self, id: FileId, to: &Path) -> InFlight {
        let path = self.path_of(id).unwrap();
        let f = Candidate {
            id,
            size: std::fs::metadata(&path).unwrap().len(),
            path,
            kind: MoveKind::Open,
            output: None,
        };
        let place = Place {
            from: f.path.clone(),
            folder: volume::parent_dir(to),
        };
        let mut seen = None;
        let to = relocate::claim(to).unwrap();
        let go = AtomicBool::new(false);
        let mut look = |_| seen = persist::load_flight(&self.0.dir);
        self.carry(&f, to, Way::Copy, Some(&place), &go, &mut look)
            .unwrap();
        assert!(persist::load_flight(&self.0.dir).is_none());
        seen.unwrap()
    }
}

#[cfg(test)]
impl InFlight {
    pub fn new(id: FileId, old: PathBuf, new: PathBuf, place: Option<Place>) -> InFlight {
        InFlight {
            id,
            old,
            new,
            place,
        }
    }
}

/// What can move, and what cannot.
#[derive(Default)]
struct Found {
    files: Vec<Candidate>,
    on_card: u32,
    moved: u32,
}

/// True for a folder on a memory card, or on a card image that is open as a drive.
fn on_card(dir: &Path) -> bool {
    output::card_root(dir).is_some()
        || dir
            .ancestors()
            .find(|d| output::is_drive_root(d))
            .is_some_and(|top| {
                std::fs::read_dir(top).is_ok_and(|all| {
                    all.flatten().any(|e| {
                        MORE_CARD_FOLDERS.contains(&e.file_name().to_string_lossy().as_ref())
                            && e.file_type().is_ok_and(|t| t.is_dir())
                    })
                })
            })
}

/// True for a file in a camera's folder tree that has a list of its clips.
fn is_listed(path: &Path) -> bool {
    path.components().any(|c| {
        let c = c.as_os_str().to_string_lossy();
        LISTED.iter().any(|l| c.eq_ignore_ascii_case(l))
    })
}

/// The dropped folder a file was found in, or for a file dropped by itself, its own folder.
fn top_of(path: &Path, roots: &[PathBuf]) -> PathBuf {
    roots
        .iter()
        .filter(|r| path.starts_with(r) && r.as_path() != path)
        .max_by_key(|r| r.components().count())
        .cloned()
        .unwrap_or_else(|| volume::parent_dir(path))
}

/// `Shoot_damaged` for the folder `Shoot`: in `chosen`, else beside it. A folder with nothing
/// beside it (the top of a drive, or a parent that takes no files) gets it inside.
fn folder_for(top: &Path, chosen: Option<&Path>) -> PathBuf {
    // A link to a folder on another drive: beside the folder, not beside the link.
    let real = match std::fs::symlink_metadata(top) {
        Ok(m) if m.file_type().is_symlink() => top.canonicalize().unwrap_or_else(|_| top.into()),
        _ => top.to_path_buf(),
    };
    let mut name = real
        .file_name()
        .map_or_else(|| "videos".into(), |n| n.to_os_string());
    name.push("_damaged");
    if let Some(c) = chosen {
        return c.join(name);
    }
    match real.parent() {
        Some(p)
            if !output::is_drive_root(&real)
                && (real.with_file_name(&name).is_dir() || volume::check_writable(p).is_ok()) =>
        {
            p.join(name)
        }
        _ => real.join(name),
    }
}

/// Every candidate's target, in the same order.
fn targets(files: &[Candidate], roots: &[PathBuf], chosen: Option<&Path>) -> Vec<Target> {
    let mut folders: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut ways: HashMap<PathBuf, Way> = HashMap::new();
    files
        .iter()
        .map(|f| {
            let top = top_of(&f.path, roots);
            let folder = folders
                .entry(top.clone())
                .or_insert_with(|| folder_for(&top, chosen))
                .clone();
            let from = volume::parent_dir(&f.path);
            let way = *ways.entry(from.clone()).or_insert_with(|| {
                if relocate::same_drive(&from, &folder) {
                    Way::Rename
                } else {
                    Way::Copy
                }
            });
            let dir = match from.strip_prefix(&top) {
                Ok(rel) if !rel.as_os_str().is_empty() => folder.join(rel),
                _ => folder.clone(),
            };
            Target { folder, dir, way }
        })
        .collect()
}

/// Why a folder cannot take the files, in one sentence. `copies` is what must be written there.
fn problem(folder: &Path, copies: u64, largest: u64) -> Option<String> {
    let Some(there) = folder.ancestors().find(|d| d.is_dir()) else {
        // The drive is not there any more.
        return Some(format!(
            "FootageFix cannot save in {}. Choose another folder.",
            folder.display()
        ));
    };
    if on_card(there) {
        return Some(
            "That folder is on a memory card. Choose a folder on your computer's drive.".into(),
        );
    }
    let facts = output::dir_facts(there);
    if !facts.writable {
        return Some(format!(
            "FootageFix cannot save in {}. Choose another folder.",
            there.display()
        ));
    }
    if copies == 0 {
        return None;
    }
    if facts.volume.max_file_size.is_some_and(|m| largest > m) {
        return Some("That drive cannot hold files of 4 GB or more. Choose another folder.".into());
    }
    let free = facts.volume.free_bytes?;
    (free < copies.saturating_add(volume::SPACE_HEADROOM)).then(|| {
        format!(
            "There is not enough room: the files need {}, and {} is free. Choose another folder.",
            crate::engine::gb(copies),
            crate::engine::gb(free)
        )
    })
}

/// Deletes the empty folders from `dir` up to `folder`. A folder with anything in it stays.
fn prune(dir: &Path, folder: &Path) {
    for d in dir.ancestors().take_while(|d| d.starts_with(folder)) {
        let names: Vec<String> = std::fs::read_dir(d)
            .map(|all| {
                all.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        // What macOS keeps about files that are not there any more, and about the folder's window.
        for own in names.iter().filter_map(|n| n.strip_prefix("._")) {
            relocate::drop_companion(&d.join(own));
        }
        if names
            .iter()
            .all(|n| n == ".DS_Store" || n.starts_with("._"))
        {
            let _ = std::fs::remove_file(d.join(".DS_Store"));
        }
        if std::fs::remove_dir(d).is_err() {
            break;
        }
        relocate::drop_companion(d);
    }
}

/// The repaired file is there and is another file than the original.
fn has_repair(f: &Candidate) -> bool {
    match f.kind {
        MoveKind::Repaired | MoveKind::Partly => f.output.as_ref().is_some_and(|o| {
            *o != f.path && std::fs::metadata(o).is_ok_and(|m| m.is_file() && m.len() > 0)
        }),
        _ => true,
    }
}

impl Job {
    /// Nothing is read or repaired, so files may change their place.
    fn may_move(&self) -> bool {
        self.moving.is_none()
            && !self.synthetic
            && matches!(self.phase(), Phase::Ready | Phase::Done)
            && !self.scanning()
    }

    pub(super) fn moved_folders(&self) -> Vec<String> {
        let all: BTreeSet<&Path> = self
            .files
            .values()
            .filter_map(|f| f.moved_from.as_ref())
            .map(|p| p.folder.as_path())
            .collect();
        all.into_iter().map(|p| p.display().to_string()).collect()
    }

    /// Gives a file its new place in the job.
    fn relabel(&mut self, id: FileId, now: PathBuf, place: Option<Place>) {
        let roots = self.roots.clone();
        let Some(f) = self.files.get_mut(&id) else {
            return;
        };
        self.by_path.remove(&f.path);
        self.by_path.insert(now.clone());
        f.row.name = file_name(&now);
        f.row.moved = place.is_some();
        if place.is_none() {
            // Back from a folder that was dropped by itself, it can be in another one now.
            let top = top_of(&now, &roots);
            f.row.folder = walk::folder_label(&top, &now);
        }
        // The results of other methods, which can still be kept instead, show the same place.
        for o in &mut f.others {
            o.row.name.clone_from(&f.row.name);
            o.row.moved = f.row.moved;
            o.row.folder.clone_from(&f.row.folder);
        }
        f.path = now;
        f.moved_from = place;
        self.touch(id);
        self.view_dirty = true;
    }
}

/// After a restart: makes the job agree with the disk. A crash can come between a move and the
/// saved job, or in the middle of a copy. Two whole files both stay here: the person may have made the
/// second one ([`find_cut_off`] knows the one file that was on its way).
///
/// One of the two drives can be away. Then the file at the other place may be only the empty one that
/// held the name for a copy, so a file counts as moved only when it has its size.
pub(super) fn reconcile(job: &mut Job) {
    let at: HashMap<PathBuf, FileId> = job
        .files
        .iter()
        .map(|(id, f)| (moved::key(&f.path), *id))
        .collect();
    for folder in &job.move_folders.clone() {
        for m in moved::read(folder) {
            // A file the job knows to be there is no leftover, also when it is empty.
            if !at.contains_key(&moved::key(&m.file)) {
                relocate::clear_leftovers(&m.from, &m.file);
            }
            let Some(&id) = at.get(&moved::key(&m.from)) else {
                continue;
            };
            if relocate::is_whole(&m.file, job.files[&id].row.size) && !m.from.exists() {
                let place = Place {
                    from: m.from,
                    folder: folder.clone(),
                };
                job.relabel(id, m.file, Some(place));
            }
        }
    }
    let away: Vec<(FileId, PathBuf, PathBuf, u64)> = job
        .files
        .iter()
        .filter_map(|(id, f)| {
            let from = f.moved_from.as_ref()?.from.clone();
            Some((*id, f.path.clone(), from, f.row.size))
        })
        .collect();
    for (id, now, from, size) in away {
        relocate::clear_leftovers(&now, &from);
        if !now.exists() && relocate::is_whole(&from, size) {
            job.relabel(id, from, None);
        }
    }
    for folder in &job.move_folders {
        let _ = moved::tidy(folder);
    }
}

/// Finds the file whose move a crash or a power cut stopped after the copy was complete and before the
/// original was deleted: both are whole. Call it after [`reconcile`].
pub(super) fn find_cut_off(job: &mut Job, dir: &Path) {
    let Some(f) = persist::load_flight(dir) else {
        return;
    };
    let its = job.files.get(&f.id).is_some_and(|r| r.path == f.old);
    if its && !job.by_path.contains(&f.new) && relocate::is_twin(&f.old, &f.new) {
        job.unfinished = Some(f);
    } else {
        persist::clear_flight(dir);
    }
}

/// Ends a move when it goes out of scope: workers may go on.
struct Hold<'a> {
    h: &'a JobHandle,
    cancel: Arc<AtomicBool>,
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        let dropped = {
            let mut j = self.h.lock();
            j.moving = None;
            j.view_dirty = true;
            j.save_dirty = true;
            std::mem::take(&mut j.dropped_while_moving)
        };
        self.h.0.busy.fetch_sub(1, Ordering::SeqCst);
        self.h.0.work.notify_all();
        if !dropped.is_empty() {
            self.h.add_paths(dropped);
        }
    }
}

impl JobHandle {
    /// Ends the move that a crash or a power cut stopped after the copy was complete ([`find_cut_off`]
    /// found it). The person had pressed Move or Put back for this file. The copy is compared again, on
    /// its drive, before the original goes; two different files both stay.
    pub(super) fn finish_move(&self) {
        let (hold, u) = loop {
            let Some(u) = self.lock().unfinished.clone() else {
                return;
            };
            if self.0.shutdown.load(Ordering::Relaxed) {
                return;
            }
            match self.hold(u.place.is_none()) {
                Ok(h) => break (h, u),
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        };
        self.lock().unfinished = None;
        let files = [Candidate {
            id: u.id,
            path: u.old.clone(),
            size: std::fs::metadata(&u.old).map_or(0, |m| m.len()),
            kind: MoveKind::Open,
            output: None,
        }];
        let targets = [Target {
            folder: PathBuf::new(),
            dir: PathBuf::new(),
            way: Way::Copy,
        }];
        let mut run = Progress::new(self, &files, &targets);
        // The person can have moved it in the meantime.
        if self.path_of(u.id).as_ref() == Some(&u.old) {
            let r = relocate::finish(&u.old, &u.new, files[0].size, &hold.cancel, &mut |n| {
                run.bytes(n)
            });
            let notice = match r {
                Ok(true) => {
                    relocate::drop_companion(&u.old);
                    self.placed(u.id, u.new, u.place);
                    for folder in &self.lock().move_folders {
                        let _ = moved::tidy(folder);
                    }
                    Some("FootageFix finished a move that was interrupted.".into())
                }
                // The app closes: the next start goes on.
                Err(Stay::Stopped) if self.0.shutdown.load(Ordering::Relaxed) => return,
                Ok(false) | Err(Stay::Stopped) => None,
                Err(e) => Some(format!(
                    "FootageFix could not finish moving {}. {}",
                    file_name(&u.old),
                    e.why()
                )),
            };
            if notice.is_some() {
                self.lock().notice = notice;
            }
        }
        persist::clear_flight(&self.0.dir);
        drop(hold);
        self.flush();
    }

    fn hold(&self, back: bool) -> Result<Hold<'_>, String> {
        let cancel = {
            let mut j = self.lock();
            if !j.may_move() {
                return Err(NOT_NOW.into());
            }
            let m = Moving {
                view: MovingView {
                    back,
                    ..MovingView::default()
                },
                ..Moving::default()
            };
            let cancel = m.cancel.clone();
            j.moving = Some(m);
            j.view_dirty = true;
            cancel
        };
        self.0.busy.fetch_add(1, Ordering::SeqCst);
        let hold = Hold { h: self, cancel };
        // The clip search reads the damaged files where they are. No new search starts now.
        while self.lock().searching.is_some() && !hold.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(hold)
    }

    /// The files of the job that can move.
    fn movable(&self, ids: Option<&[FileId]>) -> Found {
        let ids: Option<HashSet<FileId>> = ids.map(|i| i.iter().copied().collect());
        let mut found = Found::default();
        {
            let j = self.lock();
            let clips: HashSet<&PathBuf> = j.clips.values().collect();
            for (&id, f) in &j.files {
                if ids.as_ref().is_some_and(|i| !i.contains(&id)) {
                    continue;
                }
                if f.moved_from.is_some() {
                    found.moved += 1;
                    continue;
                }
                let Some(kind) = MoveKind::of(f.row.status) else {
                    continue;
                };
                if clips.contains(&f.path) {
                    continue;
                }
                // Not a video by its name: dropped by mistake, or the image of a card.
                if matches!(kind, MoveKind::Unsupported | MoveKind::Empty)
                    && !walk::is_video_name(&file_name(&f.path))
                {
                    continue;
                }
                found.files.push(Candidate {
                    id,
                    path: f.path.clone(),
                    size: f.row.size,
                    kind,
                    output: f.output.clone(),
                });
            }
        }
        let mut cards: HashMap<PathBuf, bool> = HashMap::new();
        found.files.retain(|c| {
            let dir = volume::parent_dir(&c.path);
            let card = *cards.entry(dir.clone()).or_insert_with(|| on_card(&dir));
            found.on_card += card as u32;
            !card
        });
        found
    }

    /// What a move would do. Reads the disk, so call it off the main thread.
    pub fn move_plan(&self, ask: &MoveAsk) -> MovePlan {
        let found = self.movable(ask.ids.as_deref());
        let (groups, on_card, moved) = (groups(&found.files), found.on_card, found.moved);
        let (files, targets) = self.chosen(found, ask);
        let mut plan = plan_of(&files, &targets);
        (plan.groups, plan.on_card, plan.moved) = (groups, on_card, moved);
        plan
    }

    fn chosen(&self, found: Found, ask: &MoveAsk) -> (Vec<Candidate>, Vec<Target>) {
        let mut files = found.files;
        files.retain(|f| ask.kinds.contains(&f.kind));
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let roots = self.lock().roots.clone();
        let targets = targets(&files, &roots, ask.folder.as_deref().map(Path::new));
        (files, targets)
    }

    /// Moves the files the person asked for. Blocks until it is done. `Err` when nothing could
    /// start; a file that stayed is in the report.
    pub fn move_files(&self, ask: &MoveAsk) -> Result<MoveReport, String> {
        let hold = self.hold(false)?;
        self.flush();
        let (files, targets) = self.chosen(self.movable(ask.ids.as_deref()), ask);
        if let Some(p) = plan_of(&files, &targets).problem {
            return Err(p);
        }
        let mut run = Progress::new(self, &files, &targets);
        let mut report = MoveReport::default();
        let mut dirs = BTreeSet::new();
        for (f, t) in files.iter().zip(&targets) {
            if hold.cancel.load(Ordering::Relaxed) {
                report.stayed.push(stayed(&f.path, &Stay::Stopped));
                continue;
            }
            dirs.insert((t.folder.clone(), t.dir.clone()));
            match self.move_one(f, t, &hold.cancel, &mut run) {
                Ok(()) => report.moved += 1,
                Err(why) => report.stayed.push(Stayed {
                    name: file_name(&f.path),
                    why,
                }),
            }
            run.next();
        }
        // Files that stayed leave no line and no empty folder behind.
        for (folder, dir) in dirs.iter().rev() {
            let _ = moved::tidy(folder);
            prune(dir, folder);
        }
        drop(hold);
        self.flush();
        Ok(report)
    }

    fn move_one(
        &self,
        f: &Candidate,
        t: &Target,
        cancel: &AtomicBool,
        run: &mut Progress<'_>,
    ) -> Result<(), String> {
        if !has_repair(f) {
            return Err(
                "Its repaired file is not where FootageFix saved it, so the original stays.".into(),
            );
        }
        let why = |e: Stay| e.why();
        std::fs::create_dir_all(&t.dir).map_err(|e| why(e.into()))?;
        let new = self.lock().move_folders.insert(t.folder.clone());
        if new {
            // A crash from now on finds the folder, and its record, again.
            self.flush();
        }
        // The copy of an earlier try that was stopped just before its end: no second one beside it.
        if t.way == Way::Copy {
            let old = moved::key(&f.path);
            let copy = moved::read(&t.folder)
                .into_iter()
                .rev()
                .find(|m| moved::key(&m.from) == old && relocate::is_twin(&f.path, &m.file));
            if let Some(m) = copy
                && !self.lock().by_path.contains(&m.file)
                && relocate::finish(&f.path, &m.file, f.size, cancel, &mut |n| run.bytes(n))
                    .map_err(why)?
            {
                let place = Place {
                    from: f.path.clone(),
                    folder: t.folder.clone(),
                };
                self.placed(f.id, m.file, Some(place));
                return Ok(());
            }
        }
        let name = f.path.file_name().ok_or_else(|| why(Stay::Gone))?;
        let to = relocate::claim_free(&t.dir, Path::new(name)).map_err(why)?;
        let line = moved::Moved {
            file: to.path().to_path_buf(),
            from: f.path.clone(),
        };
        moved::note(&t.folder, &line).map_err(|e| why(Stay::Io(e)))?;
        let place = Place {
            from: f.path.clone(),
            folder: t.folder.clone(),
        };
        let mut told = |n| run.bytes(n);
        let now = self
            .carry(f, to, t.way, Some(&place), cancel, &mut told)
            .map_err(why)?;
        self.placed(f.id, now, Some(place));
        Ok(())
    }

    /// [`relocate::relocate`], with a note of the file for as long as it is on its way to another drive.
    fn carry(
        &self,
        f: &Candidate,
        to: relocate::Claim,
        way: Way,
        place: Option<&Place>,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<PathBuf, Stay> {
        if way == Way::Copy {
            let flight = InFlight {
                id: f.id,
                old: f.path.clone(),
                new: to.path().to_path_buf(),
                place: place.cloned(),
            };
            persist::note_flight(&self.0.dir, &flight);
        }
        let r = relocate::relocate(&f.path, to, f.size, way, cancel, on_bytes);
        if way == Way::Copy {
            persist::clear_flight(&self.0.dir);
        }
        r
    }

    /// Records a file's new place in the job and in its log.
    fn placed(&self, id: FileId, now: PathBuf, place: Option<Place>) {
        let line = match &place {
            Some(_) => format!("Moved to {}", now.display()),
            None => format!("Put back to {}", now.display()),
        };
        self.lock().relabel(id, now, place);
        if let Some(mut d) = persist::load_detail(&self.0.dir, id) {
            d.log.push(line);
            persist::save_detail(&self.0.dir, &d);
        }
    }

    /// Puts moved files back where they were: these, or all. A file whose old place is taken or
    /// gone stays, with the reason in the report.
    pub fn put_back(&self, ids: Option<&[FileId]>) -> Result<MoveReport, String> {
        let hold = self.hold(true)?;
        self.flush();
        let mut files = Vec::new();
        let mut targets = Vec::new();
        for (&id, f) in &self.lock().files {
            let Some(p) = &f.moved_from else { continue };
            if ids.is_some_and(|i| !i.contains(&id)) {
                continue;
            }
            let dir = volume::parent_dir(&p.from);
            targets.push(Target {
                folder: p.folder.clone(),
                way: Way::Rename,
                dir,
            });
            files.push((
                Candidate {
                    id,
                    path: f.path.clone(),
                    size: f.row.size,
                    kind: MoveKind::Open,
                    output: None,
                },
                p.from.clone(),
            ));
        }
        for ((f, _), t) in files.iter().zip(&mut targets) {
            if !relocate::same_drive(&volume::parent_dir(&f.path), &t.dir) {
                t.way = Way::Copy;
            }
        }
        let (files, from): (Vec<Candidate>, Vec<PathBuf>) = files.into_iter().unzip();
        let mut run = Progress::new(self, &files, &targets);
        let mut report = MoveReport::default();
        for ((f, from), t) in files.iter().zip(&from).zip(&targets) {
            let r = if hold.cancel.load(Ordering::Relaxed) {
                Err(Stay::Stopped.why())
            } else if !t.dir.is_dir() {
                Err("The folder it was in is not there any more.".into())
            } else if on_card(&t.dir) {
                Err("The folder it was in is on a memory card.".into())
            } else {
                let mut told = |n| run.bytes(n);
                match relocate::claim(from) {
                    // Its own copy, from a try that was stopped just before its end.
                    Err(Stay::Taken)
                        if t.way == Way::Copy && !self.lock().by_path.contains(from) =>
                    {
                        relocate::finish(&f.path, from, f.size, &hold.cancel, &mut told)
                            .and_then(|same| same.then(|| from.clone()).ok_or(Stay::Taken))
                    }
                    Err(e) => Err(e),
                    Ok(to) => self.carry(f, to, t.way, None, &hold.cancel, &mut told),
                }
                .map_err(|e| e.why())
            };
            match r {
                Ok(now) => {
                    relocate::drop_companion(&f.path);
                    self.placed(f.id, now, None);
                    report.moved += 1;
                }
                Err(why) => report.stayed.push(Stayed {
                    name: file_name(&f.path),
                    why,
                }),
            }
            run.next();
        }
        let dirs: BTreeSet<(PathBuf, PathBuf)> = files
            .iter()
            .zip(&targets)
            .map(|(f, t)| (t.folder.clone(), volume::parent_dir(&f.path)))
            .collect();
        for (folder, dir) in dirs.iter().rev() {
            let _ = moved::tidy(folder);
            prune(dir, folder);
        }
        drop(hold);
        self.flush();
        Ok(report)
    }

    /// The inspector's "Put back" for one file. What went wrong shows in the job's notice line.
    pub(super) fn put_back_soon(&self, id: FileId) {
        let h = self.clone();
        std::thread::spawn(move || {
            let why = match h.put_back(Some(&[id])) {
                Ok(r) => r
                    .stayed
                    .first()
                    .map(|s| format!("{} was not put back. {}", s.name, s.why)),
                Err(e) => Some(e),
            };
            if why.is_some() {
                let mut j = h.lock();
                j.notice = why;
                j.view_dirty = true;
            }
        });
    }

    /// Stops a move after the file in work. A copy in work is stopped at once.
    pub fn stop_moving(&self) {
        if let Some(m) = &self.lock().moving {
            m.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Every file of the job that is not where it was found.
    pub fn moved_files(&self) -> Vec<MovedFile> {
        self.lock()
            .files
            .iter()
            .filter_map(|(&id, f)| {
                Some(MovedFile {
                    id,
                    now: f.path.display().to_string(),
                    before: f.moved_from.as_ref()?.from.display().to_string(),
                })
            })
            .collect()
    }
}

fn stayed(path: &Path, why: &Stay) -> Stayed {
    Stayed {
        name: file_name(path),
        why: why.why(),
    }
}

fn groups(files: &[Candidate]) -> Vec<MoveGroup> {
    MoveKind::ALL
        .into_iter()
        .filter_map(|kind| {
            let of: Vec<u64> = files
                .iter()
                .filter(|f| f.kind == kind)
                .map(|f| f.size)
                .collect();
            (!of.is_empty()).then(|| MoveGroup {
                kind,
                files: of.len() as u32,
                bytes: of.iter().sum(),
            })
        })
        .collect()
}

fn plan_of(files: &[Candidate], targets: &[Target]) -> MovePlan {
    let folders: BTreeSet<&PathBuf> = targets.iter().map(|t| &t.folder).collect();
    let copied = || {
        files
            .iter()
            .zip(targets)
            .filter(|(_, t)| t.way == Way::Copy)
    };
    let copy_bytes = copied().map(|(f, _)| f.size).sum();
    let largest = copied().map(|(f, _)| f.size).max().unwrap_or(0);
    MovePlan {
        files: files.len() as u32,
        problem: folders.iter().find_map(|f| problem(f, copy_bytes, largest)),
        folders: folders.iter().map(|p| p.display().to_string()).collect(),
        copies: copied().count() as u32,
        copy_bytes,
        listed: files.iter().filter(|f| is_listed(&f.path)).count() as u32,
        ..MovePlan::default()
    }
}

/// Tells the page how far a move is, at most a few times a second.
struct Progress<'a> {
    h: &'a JobHandle,
    /// The bytes each file copies; a rename counts as nothing.
    bytes: std::vec::IntoIter<u64>,
    now: u64,
    before: u64,
    all: u64,
    done: u32,
    total: u32,
    told: Instant,
}

impl<'a> Progress<'a> {
    fn new(h: &'a JobHandle, files: &[Candidate], targets: &[Target]) -> Progress<'a> {
        let copied: Vec<u64> = files
            .iter()
            .zip(targets)
            .map(|(f, t)| if t.way == Way::Copy { f.size } else { 0 })
            .collect();
        let all = copied.iter().sum();
        let mut bytes = copied.into_iter();
        let mut p = Progress {
            h,
            now: bytes.next().unwrap_or(0),
            bytes,
            before: 0,
            all,
            done: 0,
            total: files.len() as u32,
            told: Instant::now(),
        };
        p.tell(0);
        p
    }

    fn tell(&mut self, part: u64) {
        self.told = Instant::now();
        let mut j = self.h.lock();
        if let Some(m) = &mut j.moving {
            m.view.done = self.done;
            m.view.total = self.total;
            m.view.fraction = if self.all > 0 {
                (self.before + part) as f64 / self.all as f64
            } else {
                self.done as f64 / self.total.max(1) as f64
            };
        }
        j.view_dirty = true;
    }

    fn bytes(&mut self, part: u64) {
        if self.told.elapsed() >= PROGRESS_INTERVAL {
            self.tell(part);
        }
    }

    fn next(&mut self) {
        self.before += self.now;
        self.now = self.bytes.next().unwrap_or(0);
        self.done += 1;
        self.tell(0);
    }
}
