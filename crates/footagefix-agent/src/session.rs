//! What the broker remembers: which id is which file, the facts, the attempts and the jobs.
//!
//! It is saved as `<out>/.footagefix-agent/session.json`, which only the person can read. The real
//! names are here and in the audit log's folder, and nowhere an answer is made.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use footagefix_core::pipeline;
use serde::{Deserialize, Serialize};

use crate::precision::Level;
use crate::wire::{Checked, Id, IdKind, KnownIds};

/// The session folder's name inside the output folder.
pub const FOLDER: &str = ".footagefix-agent";
const VERSION: u32 = 1;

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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    pub root: usize,
    /// Relative to the root; empty when the root is the file.
    pub rel: PathText,
    pub size: u64,
    /// Modification time in nanoseconds: with the size it shows that the file changed.
    pub modified: u64,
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
    pub roots: Vec<Root>,
    /// The connection key: 64 hex digits. Kept, so an agent's settings stay valid.
    pub key: String,
    /// The name of the folder that holds the socket and the neutral links.
    pub link_name: String,
    /// The private folder of the last run: links and scratch files.
    #[serde(default)]
    pub private_dir: Option<PathText>,
    /// Port of the TCP listener, once one was used.
    pub port: Option<u16>,
    /// The group id of each settings key ([`crate::facts::group_key`]).
    pub groups: BTreeMap<String, Id>,
    pub files: BTreeMap<Id, File>,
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
            OpenError::Damaged => f.write_str(
                "the saved session cannot be read. Delete it with `footagefix agent forget`",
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

/// Size and modification time in nanoseconds.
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

    /// Loads the session in `out`, or starts one. New roots are added to an old session.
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
                link_name: format!("footagefix-agent-{}", &random_hex()[..10]),
                private_dir: None,
                port: None,
                groups: BTreeMap::new(),
                files: BTreeMap::new(),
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
        let text = std::fs::read(folder.join("session.json"))
            .map_err(|e| OpenError::Io("cannot read the session", e))?;
        let mut s: Session = serde_json::from_slice(&text).map_err(|_| OpenError::Damaged)?;
        if s.version != VERSION {
            return Err(OpenError::Damaged);
        }
        s.folder = folder;
        Ok(s)
    }

    pub fn save(&self) -> io::Result<()> {
        let tmp = self.folder.join("session.json.new");
        let mut f = private_file(&tmp, false)?;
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

    /// Finds the files again. Known files keep their id; a changed file loses its facts.
    pub fn walk(&mut self) {
        let mut seen: BTreeMap<PathBuf, Id> = self
            .files
            .iter()
            .map(|(id, f)| (self.path_of(f), id.clone()))
            .collect();
        self.unreadable_folders = 0;
        for (n, root) in self.roots.clone().iter().enumerate() {
            let (found, failed) = videos_under(root.path());
            self.unreadable_folders += failed;
            for p in found {
                let Ok(meta) = std::fs::metadata(&p) else {
                    continue;
                };
                let (size, modified) = stamp(&meta);
                if let Some(id) = seen.get(&p) {
                    if let Some(f) = self.files.get_mut(id) {
                        // A file that could not be read is tried again.
                        let unread = |c: &Checked| c.word("verdict") == Some("unreadable");
                        if (f.size, f.modified) != (size, modified)
                            || f.facts.as_ref().is_some_and(unread)
                        {
                            (f.size, f.modified) = (size, modified);
                            (f.facts, f.map, f.clips) = (None, None, None);
                            f.lends = false;
                        }
                    }
                    continue;
                }
                let rel = p.strip_prefix(root.path()).unwrap_or(Path::new(""));
                let id = Id::random(IdKind::File);
                self.files.insert(
                    id.clone(),
                    File {
                        root: n,
                        rel: PathText::new(rel),
                        size,
                        modified,
                        facts: None,
                        map: None,
                        clips: None,
                        group: None,
                        lends: false,
                        decision: Decision::Open,
                        used: 0,
                    },
                );
                seen.insert(p, id);
            }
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

impl KnownIds for Session {
    fn knows(&self, kind: IdKind, id: &str) -> bool {
        let Some(id) = Id::parse(id) else {
            return false;
        };
        match kind {
            IdKind::File => self.files.contains_key(&id),
            IdKind::Attempt => self.attempts.contains_key(&id),
            IdKind::Job => self.jobs.contains_key(&id),
            IdKind::Group => self.groups.values().any(|g| *g == id),
        }
    }
}

/// Opens a file that only this user can read.
pub(crate) fn private_file(p: &Path, append: bool) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).write(true).append(append).truncate(!append);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p)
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
        return (vec![root.to_path_buf()], 0);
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
