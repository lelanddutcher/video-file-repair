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
        let m = std::fs::metadata(p).ok()?;
        let (size, modified) = stamp(&m);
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
}

/// A number made from parts of the contents: it finds the same file again after the drive was
/// connected again, and tells two files with the same size and time apart. It is no secret and no
/// proof; it never leaves the session.
pub(crate) fn fingerprint(p: &Path) -> io::Result<u64> {
    use std::io::{Seek, SeekFrom};
    const PARTS: u64 = 8;
    const PART: u64 = 16 << 10;
    let mut f = std::fs::File::open(p)?;
    let size = f.metadata()?.len();
    let (mut h, mut b) = (0xcbf2_9ce4_8422_2325u64, Vec::new());
    for n in 0..PARTS {
        if size > PARTS * PART {
            f.seek(SeekFrom::Start((size - PART) / (PARTS - 1) * n))?;
        }
        b.clear();
        Read::by_ref(&mut f).take(PART).read_to_end(&mut b)?;
        // FNV-1a.
        for x in &b {
            h = (h ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    if size > PARTS * PART {
        // The division above can leave out the last bytes.
        f.seek(SeekFrom::Start(size - PART))?;
        b.clear();
        f.take(PART).read_to_end(&mut b)?;
        for x in &b {
            h = (h ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    Ok(h)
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
    /// The key for 127.0.0.1, which goes with [`Session::port`].
    pub(crate) port_key: String,
    /// The private folder of the last run: links and scratch files.
    #[serde(default)]
    pub private_dir: Option<PathText>,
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
fn inside(p: &Path, folder: &Path) -> bool {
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
                port_key: random_hex(),
                private_dir: None,
                port: None,
                groups: BTreeMap::new(),
                files: BTreeMap::new(),
                gone: BTreeMap::new(),
                attempts: BTreeMap::new(),
                jobs: BTreeMap::new(),
                unreadable_folders: 0,
                folder,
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
        let text = read_own(&folder).map_err(|e| OpenError::Io("cannot read the session", e))?;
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
        let hex = |k: &str| {
            k.len() == 64
                && k.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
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
            && crate::links::is_socket_name(&self.link_name)
            && (1..=crate::MAX_ATTEMPTS).contains(&self.limit)
            && self.roots.iter().all(|r| r.path().is_absolute())
            && self.groups.values().all(|g| g.is(IdKind::Group))
            && self
                .files
                .iter()
                .all(|(id, f)| file(id, f) && f.root < self.roots.len())
            && self
                .gone
                .iter()
                .all(|(id, g)| file(id, &g.file) && g.path.path().is_absolute())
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
        self.files.contains_key(file) || self.gone.contains_key(file)
    }

    /// Marks every file as gone.
    fn put_away(&mut self) {
        for (id, file) in std::mem::take(&mut self.files) {
            let path = PathText::new(&self.path_of(&file));
            self.gone.insert(id, Gone { path, file });
        }
    }

    /// A new place for the socket, and a new key with it.
    #[cfg(unix)]
    pub(crate) fn move_socket(&mut self) {
        self.link_name = crate::links::random_name();
        self.key = random_hex();
        self.socket_made = false;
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

    /// Finds the files as they are now, for a person who looks at a session that is not open. It
    /// saves nothing. A saved session still tells of the card that was there at its last use.
    pub fn look_again(&mut self) {
        let (roots, known) = self.known();
        self.take(look(&roots, &known));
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
                    // A file that could not be read is tried again.
                    let unread = |c: &Checked| c.word("verdict") == Some("unreadable");
                    if f.facts.as_ref().is_some_and(unread) {
                        (f.facts, f.map, f.clips) = (None, None, None);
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
    let mut seen = Seen {
        files: Vec::new(),
        failed: 0,
    };
    let mut paths = BTreeSet::new();
    for (root, r) in roots.iter().enumerate() {
        let (found, failed) = videos_under(r.path());
        seen.failed += failed;
        for p in found {
            let Some(stamp) = Stamp::of(&p) else {
                continue;
            };
            if !paths.insert(p.clone()) {
                continue;
            }
            let was = known.get(&p).map_or(&[][..], |v| v);
            seen.files.push(SeenFile {
                root,
                rel: p.strip_prefix(r.path()).unwrap_or(Path::new("")).into(),
                stamp,
                same: same_file(was, stamp, || fingerprint(&p).ok()),
            });
        }
    }
    seen
}

/// Which of the earlier files at a path is there now. `print` reads samples of its contents.
///
/// The stamp alone does not tell: two cameras that were started together give their first files
/// the same name, size, time and place on the card, and the system can give the second card the
/// first one's number. A file that was read is the same one only with the same samples. The number
/// may differ, because a drive can get another one when it is connected again.
fn same_file(was: &[Was], now: Stamp, print: impl FnOnce() -> Option<u64>) -> Option<Id> {
    let like = |w: &&Was| (w.stamp.size, w.stamp.modified) == (now.size, now.modified);
    if was.iter().filter(like).any(|w| w.print.is_some())
        && let Some(print) = print()
        && let Some(w) = was.iter().filter(like).find(|w| w.print == Some(print))
    {
        return Some(w.id.clone());
    }
    // One that could not be read has no results and no decision that could be mixed up.
    let unread = was.iter().find(|w| w.print.is_none() && w.stamp == now);
    unread.map(|w| w.id.clone())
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

/// `session.json` in the session folder.
pub(crate) fn read_own(folder: &Path) -> io::Result<Vec<u8>> {
    if !folder.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("the session folder is a link"));
    }
    let mut text = Vec::new();
    own_file(
        &folder.join("session.json"),
        std::fs::OpenOptions::new().read(true),
    )?
    .read_to_end(&mut text)?;
    Ok(text)
}

fn random_hex() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("the system has a random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Every video under `root`, and how many folders could not be read. Hidden folders and links are
/// left out: a link can lead to a file in an open folder, which the check of the permissions
/// ([`crate::protect`]) does not see.
fn videos_under(root: &Path) -> (Vec<PathBuf>, usize) {
    if !root.is_dir() {
        // One file, or a drive that is not there now.
        return (vec![root.to_path_buf()], usize::from(!root.exists()));
    }
    let (mut out, mut failed) = (Vec::new(), 0);
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        match pipeline::video_files_in(&dir) {
            Ok(v) => out.extend(v.into_iter().filter(|p| !p.is_symlink())),
            Err(_) => {
                failed += 1;
                continue;
            }
        }
        let Ok(list) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in list.flatten() {
            let hidden = e.file_name().to_string_lossy().starts_with('.');
            if !hidden && e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(e.path());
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
        let id = Some(old[0].id.clone());
        assert_eq!(same_file(&old, stamp, || Some(11)), id);
        assert_eq!(same_file(&old, stamp, || Some(12)), None, "another card");
        assert_eq!(same_file(&old, stamp, || None), None, "it cannot be read");
        // The drive has another number now.
        let again = Stamp {
            place: (9, 9),
            ..stamp
        };
        assert_eq!(same_file(&old, again, || Some(11)), id);
        let longer = Stamp { size: 1, ..stamp };
        assert_eq!(same_file(&old, longer, || Some(11)), None);
        // Two cards were here before.
        let two = [was(stamp, Some(11)), was(stamp, Some(12))];
        let second = Some(two[1].id.clone());
        assert_eq!(same_file(&two, stamp, || Some(12)), second);
        let new = [was(stamp, None)];
        let id = Some(new[0].id.clone());
        assert_eq!(same_file(&new, stamp, || unreachable!()), id);
        assert_eq!(same_file(&new, again, || unreachable!()), None);
    }

    #[test]
    fn samples_see_the_start_the_middle_and_the_end() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a");
        for size in [0usize, 100, 200_000, 1_000_003] {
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
