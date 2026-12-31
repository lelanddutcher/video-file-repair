//! What the broker remembers: which id is which file, the facts, the attempts and the jobs.
//!
//! It is saved as `<out>/.footagefix-agent/session.json`, which only the person can read. The real
//! names are here and in the audit log's folder, and nowhere an answer is made.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use footagefix_core::pipeline;
use serde::{Deserialize, Serialize};

use crate::places::Places;
use crate::precision::Level;
use crate::schema;
use crate::wire::{Checked, Id, IdKind, KnownIds};

/// The session folder's name inside the output folder.
pub const FOLDER: &str = ".footagefix-agent";
const VERSION: u32 = 2;

/// A path that may not be valid Unicode: text when it can be, for a person who reads the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredPath {
    Text(String),
    Raw(OsString),
}

impl From<&Path> for StoredPath {
    fn from(p: &Path) -> Self {
        match p.to_str() {
            Some(s) => StoredPath::Text(s.into()),
            None => StoredPath::Raw(p.as_os_str().into()),
        }
    }
}

impl StoredPath {
    fn path(&self) -> &Path {
        match self {
            StoredPath::Text(s) => Path::new(s),
            StoredPath::Raw(s) => Path::new(s),
        }
    }
}

/// A folder (or one file) the person gave.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Root {
    path: StoredPath,
    /// Its files only lend their settings; they are not repaired.
    pub clips_only: bool,
}

impl Root {
    pub fn new(path: &Path, clips_only: bool) -> Self {
        Root {
            path: path.into(),
            clips_only,
        }
    }
    pub fn path(&self) -> &Path {
        self.path.path()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum Decision {
    #[default]
    Open,
    Accepted {
        attempt: Id,
        /// Relative to the output folder.
        output: PathText,
        /// Size and time of the file when it was accepted: a file that differs is the person's.
        #[serde(default)]
        stamp: Option<(u64, u64)>,
    },
    Rejected {
        reason: String,
    },
}

/// [`StoredPath`] for the public types.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PathText(StoredPath);

impl PathText {
    pub fn new(p: &Path) -> Self {
        PathText(p.into())
    }
    pub fn path(&self) -> &Path {
        self.0.path()
    }
    /// A path that stays in its folder: names only, no `..`, not from the top of a drive.
    fn stays_inside(&self) -> bool {
        self.path()
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    }
}

/// Which file is at a path: it is another one when any of this differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub size: u64,
    /// Modification time in nanoseconds.
    modified: u64,
    /// The drive and the file's number on it. 0 on Windows.
    place: (u64, u64),
    /// When the system last changed its record of the file; on Windows, when it was made.
    changed: u64,
}

impl Stamp {
    /// Of the file at `p`, or `None` when there is none.
    pub(crate) fn of(p: &Path) -> Option<Stamp> {
        Stamp::from(&std::fs::metadata(p).ok()?)
    }

    fn from(m: &std::fs::Metadata) -> Option<Stamp> {
        let (size, modified) = stamp(m);
        #[cfg(unix)]
        let (place, changed) = {
            use std::os::unix::fs::MetadataExt;
            let changed = m.ctime().wrapping_mul(1_000_000_000) + m.ctime_nsec();
            ((m.dev(), m.ino()), changed as u64)
        };
        #[cfg(not(unix))]
        let (place, changed) = {
            let t = m.created().ok();
            let t = t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            ((0, 0), t.map_or(0, |d| d.as_nanos() as u64))
        };
        m.is_file().then_some(Stamp {
            size,
            modified,
            place,
            changed,
        })
    }

    /// The same size and modification time. The rest also changes when somebody sets the file's
    /// permissions or gives it a tag, or when its drive is connected again.
    pub(crate) fn like(&self, other: &Stamp) -> bool {
        (self.size, self.modified) == (other.size, other.modified)
    }

    /// Whether the file was written to in the last half minute.
    pub(crate) fn is_fresh(&self) -> bool {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        now.is_ok_and(|n| (n.as_nanos() as u64).abs_diff(self.modified) < 30_000_000_000)
    }
}

/// What is at a file's path now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Now {
    Same,
    /// Another file, or other contents.
    Changed,
    /// Nothing, or a file that cannot be read: perhaps the drive is not connected.
    Missing,
}

/// Compares the file at `p` with the one that had this stamp and these samples. Without samples
/// every part of the stamp must be the same.
pub(crate) fn now_at(p: &Path, was: Stamp, print: Option<u64>) -> Now {
    let Ok(m) = std::fs::metadata(p) else {
        return Now::Missing;
    };
    match (Stamp::from(&m), print) {
        (Some(now), None) if now == was => Now::Same,
        (Some(now), Some(print)) if now.like(&was) => match fingerprint(p) {
            Ok(x) if x == print => Now::Same,
            Ok(_) => Now::Changed,
            Err(_) => Now::Missing,
        },
        _ => Now::Changed,
    }
}

/// A number made from the first megabyte and from small parts of the rest: it finds the same file
/// again after the drive was connected again, and tells two files with the same size and time
/// apart. The start says the most: a camera that makes the file in full size first writes there.
/// It is no secret and no proof; it never leaves the session.
pub(crate) fn fingerprint(p: &Path) -> io::Result<u64> {
    use std::io::{Seek, SeekFrom};
    const START: u64 = 1 << 20;
    const PARTS: u64 = 32;
    const PART: u64 = 4 << 10;
    let mut f = std::fs::File::open(p)?;
    let size = f.metadata()?.len();
    let mut b = Vec::new();
    if size <= START + PARTS * PART {
        f.read_to_end(&mut b)?;
    } else {
        Read::by_ref(&mut f).take(START).read_to_end(&mut b)?;
        // The last part ends at the end of the file.
        for n in 1..=PARTS {
            let at = START + (size - START - PART) * n / PARTS;
            f.seek(SeekFrom::Start(at))?;
            Read::by_ref(&mut f).take(PART).read_to_end(&mut b)?;
        }
    }
    // FNV-1a.
    Ok(b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, x| {
        (h ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3)
    }))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    pub root: usize,
    /// Relative to the root; empty when the root is the file.
    pub rel: PathText,
    pub stamp: Stamp,
    /// [`fingerprint`], once the file was read.
    pub(crate) print: Option<u64>,
    pub facts: Option<Checked>,
    pub map: Option<Checked>,
    pub clips: Option<Checked>,
    pub group: Option<Id>,
    /// Healthy, and usable as another file's healthy clip.
    pub lends: bool,
    pub decision: Decision,
    /// Attempts made.
    pub used: u32,
}

/// A file that is not there now. Its root may not be in use any more, so it has its whole path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Gone {
    pub path: PathText,
    pub file: File,
    /// Another file is at its path now.
    pub replaced: bool,
}

/// What an agent asked an attempt to do. Every field is a choice from a short list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// A repair method, or `None` for all that apply.
    pub method: Option<String>,
    pub settings: Settings,
    /// The healthy clip, with [`Settings::Clip`].
    pub clip: Option<Id>,
    pub use_anyway: bool,
    pub skip_start: u8,
    pub skip_end: u8,
    pub try_all: bool,
    pub rotate: u16,
    pub check: Check,
}

/// Where the codec settings may come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settings {
    /// Every healthy file of the session, the file itself and the built-in profiles.
    Auto,
    BuiltIn,
    Clip,
}

/// How much a result is tested.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    /// Decode everything and measure picture and sound.
    Full,
    /// Decode (files over 2 GB in samples).
    Quick,
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub file: Id,
    /// 1 for the first attempt of the session, for a stable order.
    pub number: u32,
    pub request: Request,
    pub result: Checked,
    /// The exact score, for ranks.
    pub score: u32,
    pub complete: bool,
    /// Its video is still in the session folder (or is the accepted output).
    pub kept: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Waiting,
    Running,
    Done,
    /// The file had no attempts left, was closed, or was gone.
    Skipped,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub file: Id,
    pub state: ItemState,
    pub attempt: Option<Id>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub number: u32,
    pub request: Request,
    pub items: Vec<Item>,
    /// Stopped by the agent, or because the broker stopped. `resume_job` clears it.
    pub stopped: bool,
}

impl Job {
    pub fn unfinished(&self) -> bool {
        self.items
            .iter()
            .any(|i| matches!(i.state, ItemState::Waiting | ItemState::Running))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Session {
    version: u32,
    pub level: Level,
    /// Attempts allowed per file.
    pub limit: u32,
    /// Exactly what the person gave at the last start.
    pub roots: Vec<Root>,
    /// The key for the socket: 64 hex digits. Kept as long as the socket's folder is, so an
    /// agent's settings stay valid. At a new place there is a new key: somebody else may have
    /// listened at the old one.
    pub key: String,
    /// The name of the folder that holds the socket.
    pub link_name: String,
    /// That folder was made. When it is gone, its name is not used again.
    pub(crate) socket_made: bool,
    /// Shows that the folder is this session's own: a file in it is made from this secret. A
    /// session of version 0.3.0 or older has none.
    pub(crate) socket_mark: Option<String>,
    /// The key for 127.0.0.1, which goes with [`Session::port`].
    pub(crate) port_key: String,
    /// The private folder of the last run: links and scratch files.
    #[serde(default)]
    pub private_dir: Option<PathText>,
    /// What is written in a file of that folder, so that the session knows it again.
    pub(crate) private_mark: Option<String>,
    /// Port of the TCP listener, once one was used.
    pub port: Option<u16>,
    /// The group id of each settings key ([`crate::facts::group_key`]).
    pub groups: BTreeMap<String, Id>,
    /// The files that are in the folders now.
    pub files: BTreeMap<Id, File>,
    /// Files that were there before: removed, changed, or on another card with the same name.
    /// Only the person sees them.
    pub(crate) gone: BTreeMap<Id, Gone>,
    pub attempts: BTreeMap<Id, Attempt>,
    pub jobs: BTreeMap<Id, Job>,
    /// Folders that could not be read.
    pub unreadable_folders: usize,
    #[serde(skip)]
    folder: PathBuf,
    /// Set by [`Session::look_again`]: files that it did not look at.
    #[serde(skip)]
    pub(crate) unchecked: BTreeSet<Id>,
    /// Set by [`Session::look_again`]: files whose id nobody has seen, because it is not saved.
    #[serde(skip)]
    pub(crate) new: BTreeSet<Id>,
}

/// Why a session cannot be opened. For the person, never for the agent.
#[derive(Debug)]
pub enum OpenError {
    Io(&'static str, io::Error),
    /// The input or output folders do not fit together.
    Folders(&'static str),
    /// A session with another level is already in this output folder.
    OtherLevel(Level),
    /// The session in this output folder is for other broken videos.
    OtherInputs,
    /// Another broker runs on this output folder.
    InUse,
    /// The session was made by another version of FootageFix.
    OtherVersion,
    Damaged,
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Io(what, e) => write!(f, "{what}: {e}"),
            OpenError::Folders(m) => f.write_str(m),
            OpenError::OtherLevel(l) => write!(
                f,
                "this output folder already has a session at the {} level. Use another output \
                 folder, or delete the old session with `footagefix agent forget`",
                l.word()
            ),
            OpenError::OtherInputs => f.write_str(
                "this output folder already has a session for other videos. Use another output folder",
            ),
            OpenError::InUse => f.write_str("agent mode already runs on this output folder"),
            OpenError::OtherVersion => f.write_str(
                "the session in this output folder was made by another version of FootageFix and \
                 cannot go on. Your repaired files stay. Use another output folder, or delete the \
                 old session with `footagefix agent forget`",
            ),
            OpenError::Damaged => f.write_str(
                "the saved session is damaged or was changed. Your repaired files stay. Use \
                 another output folder, or delete the session with `footagefix agent forget`",
            ),
        }
    }
}

impl std::error::Error for OpenError {}

/// The full paths of the folders. Refuses an output folder that contains an input, or lies in
/// one. Writes nothing: the output folder may not exist yet.
pub(crate) fn settle(out: &Path, roots: Vec<Root>) -> Result<(PathBuf, Vec<Root>), OpenError> {
    let absolute =
        std::path::absolute(out).map_err(|e| OpenError::Io("cannot find the output folder", e))?;
    // The part that exists, without links, and the rest as it is.
    let mut full = absolute.clone();
    for a in absolute.ancestors() {
        if let Ok(real) = a.canonicalize() {
            full = match absolute.strip_prefix(a) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
            break;
        }
    }
    let mut inputs = Vec::new();
    for r in roots {
        let p = r
            .path()
            .canonicalize()
            .map_err(|e| OpenError::Io("cannot open the input folder", e))?;
        if inside(&p, &full) || (p.is_dir() && inside(&full, &p)) {
            return Err(OpenError::Folders(
                "the output folder and the input folder must not contain each other",
            ));
        }
        inputs.push(Root::new(&p, r.clips_only));
    }
    Ok((full, inputs))
}

/// Whether `p` is `folder` or lies in it, also when one folder has two paths (a second mount, or
/// `/System/Volumes/Data` on macOS). The end of `p` may not exist yet.
pub(crate) fn inside(p: &Path, folder: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
        let f = id(folder);
        if f.is_some() && p.ancestors().any(|a| id(a) == f) {
            return true;
        }
    }
    p.starts_with(folder)
}

/// Size and modification time in nanoseconds, to know a file that FootageFix made.
pub(crate) fn stamp(m: &std::fs::Metadata) -> (u64, u64) {
    let t = m.modified().ok();
    let t = t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    (m.len(), t.map_or(0, |d| d.as_nanos() as u64))
}

/// Makes the output folder if it is not there. A new one is closed to other users; an old one
/// keeps its permissions.
pub(crate) fn output_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    dir.parent().map_or(Ok(()), std::fs::create_dir_all)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// Makes `dir` so that only this user can enter it.
pub(crate) fn private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_symlink() {
        return Err(io::Error::other("it is a link to another place"));
    }
    std::fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)
}

#[cfg(unix)]
pub(crate) fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
}

/// Windows folders inherit the permissions of the folder above; the user's own folders are
/// closed to other users.
#[cfg(not(unix))]
pub(crate) fn set_mode(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}

impl Session {
    pub fn folder_in(out: &Path) -> PathBuf {
        out.join(FOLDER)
    }

    /// Loads the session in `out`, or starts one. Only the files in `roots` take part; an old
    /// session keeps what it knows about others.
    pub fn open(
        out: &Path,
        roots: Vec<Root>,
        level: Level,
        limit: Option<u32>,
        same_inputs: bool,
    ) -> Result<Session, OpenError> {
        let io = |what| move |e| OpenError::Io(what, e);
        let (out, full) = settle(out, roots)?;
        output_dir(&out).map_err(io("cannot make the output folder"))?;
        let folder = Session::folder_in(&out);
        private_dir(&folder).map_err(io("cannot make the session folder"))?;
        private_dir(&folder.join("attempts")).map_err(io("cannot make the session folder"))?;
        let mut s = match Session::load(&out) {
            Ok(s) if s.level != level => return Err(OpenError::OtherLevel(s.level)),
            Ok(s) if same_inputs && !s.has_inputs(&full) => return Err(OpenError::OtherInputs),
            Ok(s) => s,
            Err(OpenError::Io(_, e)) if e.kind() == io::ErrorKind::NotFound => Session {
                version: VERSION,
                level,
                limit: level.attempts(),
                roots: Vec::new(),
                key: random_hex(),
                link_name: crate::links::random_name(),
                socket_made: false,
                socket_mark: Some(random_hex()),
                port_key: random_hex(),
                private_dir: None,
                private_mark: None,
                port: None,
                groups: BTreeMap::new(),
                files: BTreeMap::new(),
                gone: BTreeMap::new(),
                attempts: BTreeMap::new(),
                jobs: BTreeMap::new(),
                unreadable_folders: 0,
                folder,
                unchecked: BTreeSet::new(),
                new: BTreeSet::new(),
            },
            Err(e) => return Err(e),
        };
        if let Some(l) = limit {
            s.limit = l;
        }
        // Nothing is there until `walk` finds it in the folders of this start. A folder that only
        // the saved session names is not opened.
        s.put_away();
        s.roots.clear();
        for r in full {
            if !s.roots.iter().any(|x| x.path == r.path) {
                s.roots.push(r);
            }
        }
        // Whatever ran when the broker stopped starts again only when the agent asks.
        for j in s.jobs.values_mut().filter(|j| j.unfinished()) {
            j.stopped = true;
            for i in &mut j.items {
                if i.state == ItemState::Running {
                    i.state = ItemState::Waiting;
                }
            }
        }
        s.save().map_err(io("cannot save the session"))?;
        s.sweep();
        Ok(s)
    }

    /// Whether the broken videos of this session are the ones in `roots`. (Healthy videos may be
    /// added at any time.)
    fn has_inputs(&self, roots: &[Root]) -> bool {
        let inputs = |v: &[Root]| {
            let v = v.iter().filter(|r| !r.clips_only);
            v.map(|r| r.path().to_path_buf())
                .collect::<std::collections::BTreeSet<_>>()
        };
        inputs(&self.roots) == inputs(roots)
    }

    /// Deletes what an attempt that was cut short left behind.
    fn sweep(&self) {
        let Ok(list) = std::fs::read_dir(self.folder.join("attempts")) else {
            return;
        };
        for e in list.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".mp4").and_then(Id::parse);
            if id.is_some_and(|i| self.attempts.get(&i).is_some_and(|a| a.kept)) {
                continue;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                let _ = std::fs::remove_dir_all(e.path());
            } else {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// Reads the session in `out`.
    pub fn load(out: &Path) -> Result<Session, OpenError> {
        let folder = Session::folder_in(out);
        let text = read_own(&folder, "session.json")
            .map_err(|e| OpenError::Io("cannot read the session", e))?;
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        match serde_json::from_slice(&text) {
            Ok(Version { version: VERSION }) => {}
            Ok(_) => return Err(OpenError::OtherVersion),
            Err(_) => return Err(OpenError::Damaged),
        }
        let mut s: Session = serde_json::from_slice(&text).map_err(|_| OpenError::Damaged)?;
        s.folder = folder;
        s.check().ok_or(OpenError::Damaged)?;
        Ok(s)
    }

    /// Tests everything in a saved session that a later step relies on. The folder may come from
    /// another computer, so the file can say anything.
    fn check(&mut self) -> Option<()> {
        let hex = is_hex;
        let request = |q: &Request| {
            let method = q.method.as_deref();
            method.is_none_or(|m| crate::vocab::methods().contains(&m))
                && q.skip_start
                    .checked_add(q.skip_end)
                    .is_some_and(|n| n <= 90)
                && matches!(q.rotate, 0 | 90 | 180 | 270)
                && q.clip.as_ref().is_none_or(|c| self.has(c))
        };
        let file = |id: &Id, f: &File| {
            id.is(IdKind::File)
                && f.rel.stays_inside()
                && f.group
                    .as_ref()
                    .is_none_or(|g| self.knows(IdKind::Group, g.as_str()))
                && match &f.decision {
                    Decision::Open => true,
                    Decision::Accepted {
                        attempt, output, ..
                    } => {
                        output.stays_inside()
                            && !output.path().as_os_str().is_empty()
                            && self.attempts.get(attempt).is_some_and(|a| a.file == *id)
                    }
                    Decision::Rejected { reason } => {
                        crate::tools::REASONS.contains(&reason.as_str())
                    }
                }
        };
        let good = hex(&self.key)
            && hex(&self.port_key)
            && self.private_mark.as_deref().is_none_or(hex)
            && self.socket_mark.as_deref().is_none_or(hex)
            && crate::links::is_socket_name(&self.link_name)
            && (1..=crate::MAX_ATTEMPTS).contains(&self.limit)
            && self.roots.iter().all(|r| is_full(r.path()))
            && self.groups.values().all(|g| g.is(IdKind::Group))
            && self
                .files
                .iter()
                .all(|(id, f)| file(id, f) && f.root < self.roots.len())
            && self
                .gone
                .iter()
                .all(|(id, g)| file(id, &g.file) && is_full(g.path.path()))
            && self.files.keys().all(|i| !self.gone.contains_key(i))
            && self.attempts.iter().all(|(id, a)| {
                id.is(IdKind::Attempt)
                    && self.has(&a.file)
                    && request(&a.request)
                    && schema::RESULT
                        .check(a.result.json(), self.level, self)
                        .is_ok()
            })
            && self.jobs.iter().all(|(id, j)| {
                id.is(IdKind::Job)
                    && request(&j.request)
                    && j.items.iter().all(|i| {
                        self.has(&i.file)
                            && i.attempt
                                .as_ref()
                                .is_none_or(|a| self.attempts.contains_key(a))
                    })
            });
        // Facts can be read again.
        let ids: BTreeSet<Id> = self.files.keys().chain(self.gone.keys()).cloned().collect();
        let groups: BTreeSet<Id> = self.groups.values().cloned().collect();
        let known = |kind: IdKind, id: &str| match kind {
            IdKind::File => Id::parse(id).is_some_and(|i| ids.contains(&i)),
            IdKind::Group => Id::parse(id).is_some_and(|i| groups.contains(&i)),
            _ => false,
        };
        let gone = self.gone.values_mut().map(|g| &mut g.file);
        for f in self.files.values_mut().chain(gone) {
            for (stored, kind) in [
                (&mut f.facts, &schema::FACTS),
                (&mut f.map, &schema::MAP),
                (&mut f.clips, &schema::CLIPS),
            ] {
                let bad = |c: &Checked| kind.check(c.json(), self.level, &known).is_err();
                if stored.as_ref().is_some_and(bad) {
                    *stored = None;
                }
            }
        }
        good.then_some(())
    }

    /// Whether the session ever gave out this file's id.
    fn has(&self, file: &Id) -> bool {
        self.file(file).is_some()
    }

    /// A file, also one that is gone.
    pub(crate) fn file(&self, id: &Id) -> Option<&File> {
        let gone = || self.gone.get(id).map(|g| &g.file);
        self.files.get(id).or_else(gone)
    }

    /// The file is not there, and it can come back: no other one took its place, and its folder is
    /// one of this start.
    pub(crate) fn is_away(&self, id: &Id) -> bool {
        self.gone.get(id).is_some_and(|g| {
            let p = g.path.path();
            !g.replaced && self.roots.iter().any(|r| p.starts_with(r.path()))
        })
    }

    /// Marks every file as gone.
    fn put_away(&mut self) {
        for (id, file) in std::mem::take(&mut self.files) {
            let path = PathText::new(&self.path_of(&file));
            let replaced = false;
            self.gone.insert(
                id,
                Gone {
                    path,
                    file,
                    replaced,
                },
            );
        }
    }

    /// A new place for the socket, and a new key with it.
    #[cfg(unix)]
    pub(crate) fn move_socket(&mut self) {
        self.link_name = crate::links::random_name();
        self.key = random_hex();
        self.socket_made = false;
        self.socket_mark = Some(random_hex());
    }

    /// A new port gets a new key.
    pub(crate) fn set_port(&mut self, port: u16) {
        if self.port.is_some_and(|p| p != port) {
            self.port_key = random_hex();
        }
        self.port = Some(port);
    }

    pub fn save(&self) -> io::Result<()> {
        let tmp = self.folder.join("session.json.new");
        let mut f = new_file(&tmp)?;
        f.write_all(&serde_json::to_vec(self).map_err(io::Error::other)?)?;
        f.sync_all()?;
        drop(f);
        let to = self.folder.join("session.json");
        // On some Windows drives this fails while the app reads the file: a moment later it works.
        #[cfg(windows)]
        for _ in 0..10 {
            match std::fs::rename(&tmp, &to) {
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                r => return r,
            }
        }
        std::fs::rename(tmp, to)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The output folder.
    pub fn out(&self) -> &Path {
        self.folder.parent().unwrap_or(&self.folder)
    }

    pub fn path_of(&self, f: &File) -> PathBuf {
        let root = self.roots[f.root].path();
        if f.rel.path().as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(f.rel.path())
        }
    }

    pub fn attempt_path(&self, a: &Id) -> PathBuf {
        self.folder.join("attempts").join(format!("{a}.mp4"))
    }

    /// What [`look`] needs to find the files again.
    pub(crate) fn known(&self) -> (Vec<Root>, Known) {
        let mut known = Known::new();
        let mut add = |path: PathBuf, id: &Id, f: &File| {
            // Without samples a decision could be of another file.
            if f.print.is_none() && f.decision != Decision::Open {
                return;
            }
            let was = Was {
                id: id.clone(),
                stamp: f.stamp,
                print: f.print,
            };
            known.entry(path).or_default().push(was);
        };
        for (id, f) in &self.files {
            add(self.path_of(f), id, f);
        }
        for (id, g) in &self.gone {
            add(g.path.path().into(), id, &g.file);
        }
        (self.roots.clone(), known)
    }

    /// Whether a broker runs on the session in `out`. Ask before the session is loaded: a broker that
    /// started later has not looked at the files that the loaded session tells of.
    pub fn is_watched(out: &Path) -> bool {
        is_running(&Session::folder_in(out))
    }

    /// Finds the files as they are now, for a person who looks at a session that is not open. It
    /// saves nothing. A saved session still tells of the card that was there at its last use.
    ///
    /// The session can come from another computer and name any folder, and nobody typed these. So
    /// it does not look at network drives and whole system drives ([`Places`]); those files are
    /// `unchecked`. With `watched`, a broker looked at them itself: it ran before this session was
    /// loaded ([`Session::is_watched`]).
    pub fn look_again(&mut self, watched: bool) {
        let places = Places::new(self.out());
        let roots: Vec<bool> = self.roots.iter().map(|r| places.root(r.path())).collect();
        let (all, known) = self.known();
        let seen = look_at(&all, &known, &|n| roots[n], &|p| places.allows(p));
        let before: BTreeSet<Id> = self.files.keys().chain(self.gone.keys()).cloned().collect();
        let files = std::mem::take(&mut self.files);
        let (here, left): (BTreeMap<_, _>, BTreeMap<_, _>) = files
            .into_iter()
            .partition(|(_, f)| roots[f.root] && places.allows(&self.path_of(f)));
        self.files = here;
        self.take(seen);
        self.new = (self.files.keys().filter(|i| !before.contains(i)))
            .cloned()
            .collect();
        if !watched {
            self.unchecked = left.keys().cloned().collect();
        }
        self.files.extend(left);
    }

    /// Takes over what [`look`] found. A file keeps its id, its facts and its results only while it
    /// is the same file. Another file at the same path is a new one, and the earlier one is gone.
    pub(crate) fn take(&mut self, seen: Seen) {
        self.put_away();
        self.unreadable_folders = seen.failed;
        for x in seen.files {
            let rel = PathText::new(&x.rel);
            let same = x.same.and_then(|id| self.gone.remove_entry(&id));
            let (id, f) = match same {
                Some((id, Gone { file: mut f, .. })) => {
                    // A file that could not be read is tried again, and so is one that changed
                    // before it was read.
                    let unread = |c: &Checked| c.word("verdict") == Some("unreadable");
                    if f.facts.as_ref().is_some_and(unread)
                        || (f.print.is_none() && f.stamp != x.stamp)
                    {
                        (f.facts, f.map, f.clips) = (None, None, None);
                        (f.group, f.lends) = (None, false);
                    }
                    (f.root, f.rel, f.stamp) = (x.root, rel, x.stamp);
                    (id, f)
                }
                None => (
                    Id::random(IdKind::File),
                    File {
                        root: x.root,
                        rel,
                        stamp: x.stamp,
                        print: None,
                        facts: None,
                        map: None,
                        clips: None,
                        group: None,
                        lends: false,
                        decision: Decision::Open,
                        used: 0,
                    },
                ),
            };
            self.files.insert(id, f);
        }
        // A file that was never read, and that nothing refers to, is not worth remembering.
        let mut named: BTreeSet<&Id> = self.attempts.values().map(|a| &a.file).collect();
        for j in self.jobs.values() {
            named.extend(j.items.iter().map(|i| &i.file).chain(&j.request.clip));
        }
        self.gone.retain(|id, g| {
            let f = &g.file;
            f.print.is_some() || f.used > 0 || f.decision != Decision::Open || named.contains(id)
        });
        let paths: BTreeSet<PathBuf> = self.files.values().map(|f| self.path_of(f)).collect();
        for g in self.gone.values_mut() {
            g.replaced = paths.contains(g.path.path());
        }
    }

    pub fn group_id(&mut self, key: String) -> Id {
        self.groups
            .entry(key)
            .or_insert_with(|| Id::random(IdKind::Group))
            .clone()
    }

    /// A free name for the repaired file, under the original's own name and subfolder.
    pub fn output_for(&self, f: &File) -> PathBuf {
        let real = self.path_of(f);
        let name = pipeline::default_output_name(&real);
        let sub = f.rel.path().parent().unwrap_or(Path::new(""));
        let first = sub.join(&name);
        let (stem, ext) = (
            name.file_stem().unwrap_or_default().to_os_string(),
            name.extension().unwrap_or_default().to_os_string(),
        );
        let mut n = 1;
        let mut rel = first;
        while self.out().join(&rel).symlink_metadata().is_ok() {
            n += 1;
            let mut s = stem.clone();
            s.push(format!("_{n}."));
            s.push(&ext);
            rel = sub.join(s);
        }
        rel
    }
}

/// A file that was at a path before.
pub(crate) struct Was {
    id: Id,
    stamp: Stamp,
    print: Option<u64>,
}

pub(crate) type Known = BTreeMap<PathBuf, Vec<Was>>;

/// What is in the folders now.
pub(crate) struct Seen {
    files: Vec<SeenFile>,
    /// Folders that could not be read.
    failed: usize,
}

struct SeenFile {
    root: usize,
    rel: PathBuf,
    stamp: Stamp,
    /// The earlier file that this one is.
    same: Option<Id>,
}

/// Looks into the folders. It reads samples of the files that were read before, which can take
/// long on a slow drive: call it without the session's lock.
pub(crate) fn look(roots: &[Root], known: &Known) -> Seen {
    look_at(roots, known, &|_| true, &|_| true)
}

/// [`look`] in the roots with these numbers, and in the subfolders, that may be opened.
fn look_at(
    roots: &[Root],
    known: &Known,
    root_ok: &dyn Fn(usize) -> bool,
    folder_ok: &dyn Fn(&Path) -> bool,
) -> Seen {
    let mut seen = Seen {
        files: Vec::new(),
        failed: 0,
    };
    let mut paths = BTreeSet::new();
    for (root, r) in roots.iter().enumerate().filter(|(n, _)| root_ok(*n)) {
        let (found, failed) = videos_under(r.path(), folder_ok);
        seen.failed += failed;
        for p in found {
            let Some(stamp) = Stamp::of(&p) else {
                continue;
            };
            if !paths.insert(p.clone()) {
                continue;
            }
            let was = known.get(&p).map_or(&[][..], |v| v);
            // One that was read before and cannot be read now is away, as with a drive that is
            // not connected.
            let Ok(same) = same_file(was, stamp, || fingerprint(&p).ok()) else {
                continue;
            };
            seen.files.push(SeenFile {
                root,
                rel: p.strip_prefix(r.path()).unwrap_or(Path::new("")).into(),
                stamp,
                same,
            });
        }
    }
    seen
}

/// Which of the earlier files at a path is there now. `print` reads samples of its contents.
/// `Err` when it could be one of them but cannot be read.
///
/// The stamp alone does not tell: two cameras that were started together give their first files
/// the same name, size, time and place on the card, and the system can give the second card the
/// first one's number. A file that was read is the same one only with the same samples. The number
/// may differ, because a drive can get another one when it is connected again.
fn same_file(
    was: &[Was],
    now: Stamp,
    print: impl FnOnce() -> Option<u64>,
) -> Result<Option<Id>, ()> {
    let mut like = was
        .iter()
        .filter(|w| w.print.is_some() && w.stamp.like(&now))
        .peekable();
    if like.peek().is_some() {
        let print = print().ok_or(())?;
        if let Some(w) = like.find(|w| w.print == Some(print)) {
            return Ok(Some(w.id.clone()));
        }
    }
    // One that was not read yet has no results and no decision that could be mixed up: its id is
    // for whatever is at this path.
    let unread = was.iter().find(|w| w.print.is_none());
    Ok(unread.map(|w| w.id.clone()))
}

/// A path from the top of a drive, without `..`.
fn is_full(p: &Path) -> bool {
    // In a path like `\\?\C:\Films/../x`, Windows takes `/` as a letter of a name.
    let hidden = cfg!(windows) && p.to_string_lossy().split(['/', '\\']).any(|n| n == "..");
    p.is_absolute() && !hidden && !p.components().any(|c| c == Component::ParentDir)
}

/// Whether the result `p` is a file that is really in the output folder. A link in its place, or
/// on the way to it, is not followed.
pub fn is_result(out: &Path, p: &Path) -> bool {
    really_under(p, out) && p.symlink_metadata().is_ok_and(|m| m.is_file())
}

/// Whether `p` lies in `root` without a link on the way.
pub(crate) fn really_under(p: &Path, root: &Path) -> bool {
    let Ok(rest) = p.strip_prefix(root) else {
        return false;
    };
    let mut at = root.to_path_buf();
    rest.components().all(|c| {
        at.push(c);
        matches!(c, Component::Normal(_)) && !at.is_symlink()
    })
}

/// The drive that `p` is on, or `None` when `p` is not there.
pub(crate) fn drive_of(p: &Path) -> Option<u64> {
    let m = std::fs::metadata(p).ok()?;
    #[cfg(unix)]
    return Some(std::os::unix::fs::MetadataExt::dev(&m));
    #[cfg(not(unix))]
    Some(stamp(&m).0)
}

/// Whether a broker runs on the session in `folder`.
fn is_running(folder: &Path) -> bool {
    // A link in its place could lead to a server.
    if !folder.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let p = folder.join("lock");
    match own_file(&p, std::fs::OpenOptions::new().read(true)) {
        Ok(f) => is_locked(&f),
        // Windows: the broker shares it with nobody.
        Err(_) => cfg!(windows) && p.exists(),
    }
}

/// Releases the lock of `f`. Closing the file is not enough: a process that another thread is just
/// starting has a copy of it for a moment, and the lock would last as long as that copy.
#[cfg(unix)]
pub(crate) fn unlock(f: &std::fs::File) {
    use std::os::fd::AsRawFd;
    // SAFETY: `f` is an open file.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
}

/// A file whose lock this program holds. The lock ends with this value ([`unlock`]). On Windows the
/// open file is the lock.
pub(crate) struct Lock(#[cfg_attr(not(unix), allow(dead_code))] pub(crate) std::fs::File);

#[cfg(unix)]
impl Drop for Lock {
    fn drop(&mut self) {
        unlock(&self.0);
    }
}

/// Whether another holds the lock of `f`. Leaves no lock behind.
#[cfg(unix)]
pub(crate) fn is_locked(f: &std::fs::File) -> bool {
    let free = try_lock(f);
    if free {
        unlock(f);
    }
    !free
}

/// On Windows an open file is the lock.
#[cfg(not(unix))]
fn is_locked(_: &std::fs::File) -> bool {
    false
}

/// Takes the file's lock without waiting. It lasts until [`unlock`], or until the file and every
/// copy of it are closed.
#[cfg(unix)]
pub(crate) fn try_lock(f: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: `f` is an open file.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// [`try_lock`] for a moment: a broker that is just ending, or `names`, can still hold it.
#[cfg(unix)]
pub(crate) fn lock_soon(f: &std::fs::File) -> bool {
    (0..5u64).any(|n| {
        std::thread::sleep(std::time::Duration::from_millis(20 * n.min(1)));
        try_lock(f)
    })
}

impl KnownIds for Session {
    fn knows(&self, kind: IdKind, id: &str) -> bool {
        let Some(id) = Id::parse(id) else {
            return false;
        };
        match kind {
            IdKind::File => self.has(&id),
            IdKind::Attempt => self.attempts.contains_key(&id),
            IdKind::Job => self.jobs.contains_key(&id),
            IdKind::Group => self.groups.values().any(|g| *g == id),
        }
    }
}

/// Opens a file of the session folder. A link is refused: it could lead to an original.
pub(crate) fn own_file(p: &Path, o: &mut std::fs::OpenOptions) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        {
            std::os::unix::fs::OpenOptionsExt::mode(o, 0o600);
            o
        },
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    // FILE_FLAG_OPEN_REPARSE_POINT: opens a link itself.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(o, 0x0020_0000);
    let f = o.open(p)?;
    let m = f.metadata()?;
    // A second name for an original (a hard link) is as bad.
    #[cfg(unix)]
    let one = std::os::unix::fs::MetadataExt::nlink(&m) <= 1;
    #[cfg(not(unix))]
    let one = true;
    if m.is_file() && one {
        Ok(f)
    } else {
        Err(io::Error::other("a file of the session is a link"))
    }
}

/// Makes a new file that only this user can read. What had this name before is unlinked, not
/// written to.
pub(crate) fn new_file(p: &Path) -> io::Result<std::fs::File> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    own_file(p, std::fs::OpenOptions::new().write(true).create_new(true))
}

/// A file of the session folder.
pub(crate) fn read_own(folder: &Path, name: &str) -> io::Result<Vec<u8>> {
    if !folder.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("the session folder is a link"));
    }
    let mut text = Vec::new();
    own_file(&folder.join(name), std::fs::OpenOptions::new().read(true))?.read_to_end(&mut text)?;
    Ok(text)
}

/// Whether `k` has the form of [`random_hex`].
pub(crate) fn is_hex(k: &str) -> bool {
    let digit = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    k.len() == 64 && k.bytes().all(digit)
}

pub(crate) fn random_hex() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("the system has a random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Every video under `root`, and how many folders could not be read. Hidden folders and links are
/// left out: a link can lead to a file in an open folder, which the check of the permissions
/// ([`crate::protect`]) does not see.
fn videos_under(root: &Path, may: &dyn Fn(&Path) -> bool) -> (Vec<PathBuf>, usize) {
    if !root.is_dir() {
        // One file, or a drive that is not there now.
        return (vec![root.to_path_buf()], usize::from(!root.exists()));
    }
    let (mut out, mut failed) = (Vec::new(), 0);
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(list) = std::fs::read_dir(&dir) else {
            failed += 1;
            continue;
        };
        for e in list.flatten() {
            let p = e.path();
            // The entry's own type: nothing here may follow a link, not even to look where it goes.
            // On Windows, that would connect to the server of a link to a share.
            let Ok(kind) = e.file_type() else { continue };
            if e.file_name().to_string_lossy().starts_with('.') || kind.is_symlink() {
                continue;
            }
            if kind.is_dir() && may(&p) {
                todo.push(p);
            } else if kind.is_file() && pipeline::has_video_name(&p) {
                out.push(p);
            }
        }
    }
    (out, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn was(stamp: Stamp, print: Option<u64>) -> Was {
        Was {
            id: Id::random(IdKind::File),
            stamp,
            print,
        }
    }

    #[test]
    fn the_same_stamp_is_not_enough() {
        let stamp = Stamp {
            size: 4_000_000_000,
            modified: 7,
            place: (1, 2),
            changed: 7,
        };
        let old = [was(stamp, Some(11))];
        let id = Ok(Some(old[0].id.clone()));
        assert_eq!(same_file(&old, stamp, || Some(11)), id);
        let other = same_file(&old, stamp, || Some(12));
        assert_eq!(other, Ok(None), "another card");
        assert_eq!(same_file(&old, stamp, || None), Err(()), "cannot be read");
        // The drive has another number now.
        let again = Stamp {
            place: (9, 9),
            ..stamp
        };
        assert_eq!(same_file(&old, again, || Some(11)), id);
        let longer = Stamp { size: 1, ..stamp };
        assert_eq!(same_file(&old, longer, || unreachable!()), Ok(None));
        // Two cards were here before.
        let two = [was(stamp, Some(11)), was(stamp, Some(12))];
        let second = Ok(Some(two[1].id.clone()));
        assert_eq!(same_file(&two, stamp, || Some(12)), second);
        // A file that grows before it was read keeps its id.
        let new = [was(stamp, None)];
        let id = Ok(Some(new[0].id.clone()));
        assert_eq!(same_file(&new, stamp, || unreachable!()), id);
        assert_eq!(same_file(&new, longer, || unreachable!()), id);
    }

    /// A camera can make a file in its full size first. The recording is at its start.
    #[test]
    fn samples_see_every_byte_of_the_first_megabyte() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a");
        let size = 24 << 20;
        let print = |at: Option<usize>| {
            let mut b = vec![0u8; size];
            if let Some(at) = at {
                b[at] = 1;
            }
            std::fs::write(&p, b).unwrap();
            fingerprint(&p).unwrap()
        };
        let empty = print(None);
        for at in [100_000, 700_001, (1 << 20) - 1, size - 1] {
            assert_ne!(print(Some(at)), empty, "{at}");
        }
        // A block of 1 MB has a sample everywhere.
        for at in (1 << 20..size - (1 << 20)).step_by(3 << 20) {
            let mut b = vec![0u8; size];
            b[at..at + (1 << 20)].fill(1);
            std::fs::write(&p, b).unwrap();
            assert_ne!(fingerprint(&p).unwrap(), empty, "{at}");
        }
    }

    #[test]
    fn samples_see_the_start_the_middle_and_the_end() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a");
        for size in [0usize, 100, 1_000_003, 1_300_007] {
            let b = vec![7u8; size];
            std::fs::write(&p, &b).unwrap();
            let first = fingerprint(&p).unwrap();
            for at in [0, size.saturating_sub(1)]
                .into_iter()
                .filter(|a| *a < size)
            {
                let mut c = b.clone();
                c[at] = 8;
                std::fs::write(&p, c).unwrap();
                assert_ne!(fingerprint(&p).unwrap(), first, "{at} of {size}");
            }
        }
    }
}
