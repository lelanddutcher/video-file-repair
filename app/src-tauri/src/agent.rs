//! Private agent mode on the app's side (docs/design/agent-privacy.md, "The app").
//!
//! The server and all privacy rules are in the `footagefix-agent` crate. This module starts the
//! server in a process of its own ([`Server`]), keeps what it says for the page ([`AgentView`]),
//! and reads the names and the log from the session folder for the person's screen.
//!
//! Rules:
//!
//! - Nothing here is saved: no folder goes into Open Recent, the settings or the saved job.
//! - An error is a word from a list. A system message can hold a path, and the page writes errors
//!   to the web view's log.
//! - The page names a file by its id. It cannot ask for a path.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use footagefix_agent::audit::{Audit, Entry};
use footagefix_agent::host::{self, Choice, Line, Server};
use footagefix_agent::session::{Session, is_result};
use footagefix_agent::{Counts, Level, Named, Place, Ticket, cli, names_of};
use job_protocol::agent::{
    AgentCounts, AgentFile, AgentFolder, AgentFound, AgentLog, AgentMessage, AgentPhase,
    AgentPlace, AgentView,
};
use job_protocol::t;
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::engine::output;
use crate::os::Awake;

/// Messages in one part of the log.
const LOG_PAGE: usize = 100;

type Word = &'static str;
type Listener = Box<dyn Fn(&AgentView) + Send>;

/// Private agent mode. Clones share it.
#[derive(Clone)]
pub struct Agent(Arc<Shared>);

struct Shared {
    /// This app's own program.
    program: PathBuf,
    /// Where results go when they cannot go beside the input folder.
    fallback: PathBuf,
    keep_awake: Box<dyn Fn() -> bool + Send + Sync>,
    state: Mutex<Inner>,
    send: Mutex<Option<Listener>>,
}

#[derive(Default)]
struct Inner {
    choice: Choice,
    /// The person chose the output folder: do not suggest another.
    out_chosen: bool,
    /// A session in a folder that would take the results. It is used only when the person says so.
    found: Option<(PathBuf, Session)>,
    view: AgentView,
    server: Option<Server>,
    /// Counts the starts: a line of an earlier server is ignored.
    run: u64,
    awake: Option<Awake>,
}

fn shown(p: &Path) -> String {
    let s = visible(&p.display().to_string());
    if cfg!(windows) { without_prefix(&s) } else { s }
}

/// A session holds resolved paths. On Windows those start with `\\?\`, which nobody types.
fn without_prefix(s: &str) -> String {
    match s.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.into(),
        },
        None => s.into(),
    }
}

/// The app's own path for the commands, or `None` when it has a character that [`visible`] would
/// change: the commands would name another program.
fn typed(p: &Path) -> Option<String> {
    p.to_str().filter(|s| visible(s) == *s)?;
    Some(shown(p))
}

/// Whether `out` holds a session. A link in its place could lead to a server, so it is no session.
fn has_session(out: &Path) -> bool {
    let folder = Session::folder_in(out);
    let own = |p: &Path| p.symlink_metadata().ok();
    own(&folder).is_some_and(|m| m.is_dir())
        && own(&folder.join("session.json")).is_some_and(|m| m.is_file())
}

impl Inner {
    /// Brings the view in line with the choice.
    fn refresh(&mut self) {
        let c = &self.choice;
        let all = |v: &[PathBuf]| v.iter().map(|p| shown(p)).collect();
        let v = &mut self.view;
        (v.inputs, v.healthy) = (all(&c.inputs), all(&c.healthy));
        v.out = (!c.out.as_os_str().is_empty()).then(|| shown(&c.out));
        (v.strict, v.separate_user) = (c.strict, c.require_separate_user);
        v.can_check_user = cfg!(unix);
        v.session = v.out.is_some() && has_session(&c.out);
        v.found = self.found.as_ref().map(|(out, s)| {
            let roots = |lend: bool| {
                let v = s.roots.iter().filter(|r| r.clips_only == lend);
                v.map(|r| shown(r.path())).collect()
            };
            AgentFound {
                out: shown(out),
                inputs: roots(false),
                healthy: roots(true),
                strict: s.level == Level::Strict,
                counts: counts(&footagefix_agent::counts(s)),
            }
        });
    }

    /// Asks the person about the session in `out`. Nothing can start before the answer.
    fn ask(&mut self, out: PathBuf, s: Session) {
        self.choice.out = PathBuf::new();
        self.found = Some((out, s));
    }

    /// Goes on with the session in `out`: its folders and its level.
    fn adopt(&mut self, out: PathBuf, s: &Session) {
        let roots = |lend: bool| {
            let v = s.roots.iter().filter(|r| r.clips_only == lend);
            v.map(|r| r.path().to_path_buf()).collect()
        };
        (self.choice.inputs, self.choice.healthy) = (roots(false), roots(true));
        self.choice.strict = s.level == Level::Strict;
        self.choice.out = out;
    }

    /// Forgets what an earlier run showed.
    fn clear_run(&mut self) {
        self.view = AgentView {
            phase: self.view.phase,
            run: self.view.run,
            ..AgentView::default()
        };
    }
}

/// `…/Films` gives `…/Films repaired`: beside the input folder, or in `fallback` when that is a
/// card, the top of a drive, or a place that takes no files. The folder is not made here: the
/// server makes it, closed to other users. With `old`, a folder that has this input's session is
/// found too.
fn suggest(inputs: &[PathBuf], fallback: &Path, old: bool) -> Option<(PathBuf, Option<Session>)> {
    let first = inputs.first()?;
    let folder = match inputs {
        [one] if one.is_dir() => one.as_path(),
        _ => first.parent()?,
    };
    let beside = folder.parent().filter(|p| {
        !output::is_drive_root(folder)
            && output::card_root(folder).is_none()
            && output::dir_facts(p).writable
    });
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    let name = if name.is_empty() { "Videos" } else { &*name };
    let base = beside.unwrap_or(fallback);
    (1..1000).find_map(|n| {
        let more = if n == 1 {
            String::new()
        } else {
            format!(" {n}")
        };
        let out = base.join(format!("{name} repaired{more}"));
        if out.symlink_metadata().is_err() {
            return Some((out, None));
        }
        // A link could lead to a server, so nothing looks where it goes.
        if !old || out.is_symlink() {
            return None;
        }
        let s = Session::load(&out).ok()?;
        let same = {
            let roots = s.roots.iter().filter(|r| !r.clips_only);
            let real = |p: &PathBuf| p.canonicalize().ok();
            let mut a: Vec<_> = roots.map(|r| Some(r.path().to_path_buf())).collect();
            let mut b: Vec<_> = inputs.iter().map(real).collect();
            a.sort();
            b.sort();
            a == b
        };
        same.then_some((out, Some(s)))
    })
}

fn counts(c: &Counts) -> AgentCounts {
    AgentCounts {
        files: c.files,
        unread: c.unread,
        open: c.open,
        repaired: c.repaired,
        closed: c.closed,
        healthy: c.healthy,
        other: c.other,
        unreadable_folders: c.unreadable_folders,
        earlier: c.earlier,
        working: c.working,
    }
}

impl Agent {
    pub fn new(
        program: PathBuf,
        fallback: PathBuf,
        keep_awake: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Agent {
        let mut inner = Inner::default();
        inner.refresh();
        Agent(Arc::new(Shared {
            program,
            fallback,
            keep_awake: Box::new(keep_awake),
            state: Mutex::new(inner),
            send: Mutex::new(None),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> AgentView {
        self.lock().view.clone()
    }

    /// A server runs, starts or stops.
    pub fn runs(&self) -> bool {
        self.view().phase != AgentPhase::Off
    }

    pub fn subscribe(&self, send: impl Fn(&AgentView) + Send + 'static) {
        *self.0.send.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(send));
        self.push();
    }

    /// Sends the view to the page. The view is read while `send` is held, so the page never gets
    /// an old one after a new one.
    fn push(&self) {
        let s = self.0.send.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = &*s {
            f(&self.view());
        }
    }

    /// Changes the choice. Only while nothing runs.
    fn change(&self, f: impl FnOnce(&mut Inner)) {
        {
            let mut g = self.lock();
            if g.view.phase != AgentPhase::Off {
                return;
            }
            g.clear_run();
            f(&mut g);
            g.refresh();
        }
        self.push();
    }

    pub fn set_inputs(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let fallback = self.0.fallback.clone();
        self.change(|g| {
            // A session belongs to its own videos: other videos get another folder.
            let keep = g.out_chosen && g.found.is_none() && !has_session(&g.choice.out);
            g.found = None;
            if has_session(&g.choice.out) {
                g.choice.healthy.clear();
            }
            g.choice.inputs = paths;
            if keep {
                return;
            }
            g.out_chosen = false;
            match suggest(&g.choice.inputs, &fallback, true) {
                Some((out, Some(s))) => g.ask(out, s),
                Some((out, None)) => g.choice.out = out,
                None => g.choice.out = PathBuf::new(),
            }
        });
    }

    pub fn set_healthy(&self, path: Option<PathBuf>) {
        self.change(|g| g.choice.healthy = path.into_iter().collect());
    }

    /// The answer to a found session: go on with it and its folders, or leave it alone and take a
    /// new folder.
    pub fn answer(&self, go_on: bool) {
        let fallback = self.0.fallback.clone();
        self.change(|g| {
            let Some((out, s)) = g.found.take() else {
                return;
            };
            if go_on {
                g.out_chosen = true;
                g.adopt(out, &s);
            } else {
                g.out_chosen = false;
                let new = suggest(&g.choice.inputs, &fallback, false);
                g.choice.out = new.map(|x| x.0).unwrap_or_default();
            }
        });
    }

    /// Sets the output folder. When it holds a session, the person is asked first.
    pub fn set_out(&self, out: PathBuf) {
        self.change(|g| {
            g.out_chosen = true;
            g.found = None;
            if !has_session(&out) {
                g.choice.out = out;
                return;
            }
            match Session::load(&out) {
                Ok(s) => g.ask(out, s),
                Err(e) => {
                    g.choice.out = out;
                    g.view.failed = Some(host::why(&e).into());
                }
            }
        });
    }

    pub fn set_options(&self, strict: bool, separate_user: bool) {
        self.change(|g| {
            g.choice.strict = strict;
            g.choice.require_separate_user = separate_user && cfg!(unix);
        });
    }

    /// Starts the server on the chosen folders.
    pub fn start(&self) {
        {
            let mut g = self.lock();
            if g.view.phase != AgentPhase::Off
                || g.choice.inputs.is_empty()
                || g.choice.out.as_os_str().is_empty()
            {
                return;
            }
            g.clear_run();
            g.refresh();
            g.run += 1;
            g.view.run = g.run;
            let (run, me) = (g.run, self.clone());
            match Server::start(&self.0.program, &g.choice, move |l| me.heard(run, l)) {
                Ok(s) => {
                    g.server = Some(s);
                    g.view.phase = AgentPhase::Starting;
                }
                Err(w) => g.view.failed = Some(w.into()),
            }
        }
        self.push();
    }

    /// One line from the server of run `run`, or its end.
    fn heard(&self, run: u64, l: Option<Line>) {
        let mut ended = None;
        {
            let mut g = self.lock();
            if g.run != run {
                return;
            }
            match l {
                Some(Line::Ready {
                    ticket,
                    folders_closed,
                }) => {
                    if let (Some(t), AgentPhase::Starting) = (Ticket::parse(&ticket), g.view.phase)
                    {
                        if let Some(program) = typed(&self.0.program) {
                            g.view.commands = cli::claude_code(&t, &program).join("\n");
                            g.view.other_client = cli::other_client(&t, &program);
                        }
                        g.view.odd_program = g.view.commands.is_empty();
                        g.view.phase = AgentPhase::On;
                    }
                    g.view.folders_closed = folders_closed;
                    g.view.session = true;
                }
                Some(Line::Failed(w)) => g.view.failed = Some(w),
                Some(Line::Connections { weakest, refused }) => {
                    g.view.met |= weakest.is_some();
                    (g.view.protection, g.view.refused) = (weakest, refused);
                }
                Some(Line::Counts {
                    counts: c,
                    requests,
                }) => {
                    g.view.counts = Some(counts(&c));
                    g.view.requests = requests;
                    let hold = c.working && (self.0.keep_awake)();
                    match (hold, g.awake.is_some()) {
                        (true, false) => g.awake = Awake::hold(),
                        (false, true) => g.awake = None,
                        _ => {}
                    }
                }
                None if g.view.phase == AgentPhase::Stopping => return,
                None => {
                    if g.view.failed.is_none() {
                        g.view.failed = Some("ended".into());
                    }
                    ended = g.server.take();
                    g.off();
                }
            }
        }
        // Waits for the process, so not while the state is held.
        drop(ended);
        self.push();
    }

    /// Stops the server and waits until it has ended.
    pub fn stop(&self) {
        let server = {
            let mut g = self.lock();
            let s = g.server.take();
            if s.is_some() {
                g.view.phase = AgentPhase::Stopping;
            }
            s
        };
        let Some(mut server) = server else { return };
        self.push();
        server.stop();
        {
            let mut g = self.lock();
            // The end of its output may still be on the way: it is no news.
            g.run += 1;
            g.off();
        }
        self.push();
    }

    fn out(&self) -> Result<PathBuf, Word> {
        let g = self.lock();
        if g.view.session {
            Ok(g.choice.out.clone())
        } else {
            Err("not_found")
        }
    }

    fn named(&self) -> Result<Vec<Named>, Word> {
        // The phase first: a session that was loaded before the server looked is an old one.
        let phase = self.view().phase;
        let mut s = Session::load(&self.out()?).map_err(|e| host::why(&e))?;
        // Unless a server watches the files, another card can be there since.
        if !matches!(phase, AgentPhase::On | AgentPhase::Stopping) {
            s.look_again(false);
        }
        Ok(names_of(&s))
    }

    /// Every file under its real name.
    pub fn files(&self) -> Result<Vec<AgentFile>, Word> {
        let name = |p: &Path| visible(&p.file_name().unwrap_or_default().to_string_lossy());
        // A file that is gone is not in the list, so its result cannot be taken for the result of
        // the file that has its name now.
        let here = self.named()?.into_iter().filter(|n| !n.gone);
        let out = self.out()?;
        let v = here.map(|n| AgentFile {
            name: name(&n.path),
            folder: n.inside.parent().map(shown).unwrap_or_default(),
            place: match n.place {
                Place::Unread => AgentPlace::Unread,
                Place::Open => AgentPlace::Open,
                Place::Repaired => AgentPlace::Repaired,
                Place::Closed => AgentPlace::Closed,
                Place::Healthy => AgentPlace::Healthy,
                Place::Other => AgentPlace::Other,
                Place::LendsOnly => AgentPlace::LendsOnly,
                Place::NotChecked => AgentPlace::NotChecked,
            },
            reason: n.reason.filter(|_| !n.unchecked),
            output: (n.output.filter(|p| !n.unchecked && is_result(&out, p))).map(|p| name(&p)),
            id: if n.new {
                String::new()
            } else {
                n.id.to_string()
            },
        });
        Ok(v.collect())
    }

    /// What to show in Finder or Explorer: the repaired file of `id`, or the output folder.
    pub fn result(&self, id: Option<&str>) -> Result<PathBuf, Word> {
        let out = self.out()?;
        let p = match id {
            None => out,
            Some(id) => {
                let mut all = self.named()?.into_iter();
                all.find(|n| !n.gone && !n.unchecked && n.id.as_str() == id)
                    .and_then(|n| n.output)
                    .filter(|p| is_result(&out, p))
                    .ok_or("not_found")?
            }
        };
        if p.exists() { Ok(p) } else { Err("not_found") }
    }

    /// The messages before number `before` (the newest ones without it), newest first.
    pub fn log(&self, before: Option<u64>) -> Result<AgentLog, Word> {
        let folder = Session::folder_in(&self.out()?);
        // The server may be writing the last line right now.
        let mut all = Audit::read(&folder);
        for _ in 0..5 {
            let whole = |v: &Vec<Entry>| v.last().is_none_or(|e| !e.damaged);
            if all.as_ref().is_ok_and(whole) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            all = Audit::read(&folder);
        }
        let all = all.map_err(|e| host::io_word(&e))?;
        Ok(AgentLog {
            total: all.len(),
            messages: (all.iter().rev())
                .filter(|e| before.is_none_or(|b| e.n < b))
                .take(LOG_PAGE)
                .map(|e| AgentMessage {
                    n: e.n,
                    time: e.time.clone(),
                    to_agent: e.to_agent,
                    tool: tool(&e.text).filter(|_| !e.to_agent),
                    text: visible(&e.text),
                    damaged: e.damaged,
                })
                .collect(),
        })
    }

    /// Deletes the names, the log and the results that were not accepted.
    pub fn forget(&self) -> Result<(), Word> {
        let out = self.out()?;
        if self.runs() {
            return Err("in_use");
        }
        let r = footagefix_agent::forget(&out).map_err(|e| match e.kind() {
            std::io::ErrorKind::Other => "in_use",
            _ => host::io_word(&e),
        });
        self.change(|_| {});
        if r?.is_empty() {
            Ok(())
        } else {
            Err("still_used")
        }
    }
}

impl Inner {
    /// The server has ended.
    fn off(&mut self) {
        self.awake = None;
        self.view.phase = AgentPhase::Off;
        (self.view.protection, self.view.refused) = (None, false);
        // A ticket opens nothing now.
        self.view.commands.clear();
        self.view.other_client.clear();
        if let Some(c) = &mut self.view.counts {
            c.working = false;
        }
        self.refresh();
    }
}

/// The tool that a message asks for. The agent chooses this text.
fn tool(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let name = v["params"]["name"].as_str().or(v["method"].as_str())?;
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-');
    (name.len() <= 40 && name.chars().all(ok)).then(|| name.to_string())
}

/// The blocks of the pictures that have a text form too.
fn is_emoji(c: char) -> bool {
    matches!(c, '©' | '®' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2194}'..='\u{21aa}' | '\u{231a}'..='\u{23ff}' | '\u{24c2}'
        | '\u{25aa}'..='\u{25fe}' | '\u{2600}'..='\u{27bf}' | '\u{2934}' | '\u{2935}'
        | '\u{2b05}'..='\u{2b55}' | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}'
        | '\u{1f000}'..='\u{1faff}')
}

/// The characters of Chinese and Japanese names.
fn is_ideograph(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{3ffff}')
}

/// The exact text, with characters that would hide or reorder it written as codes.
fn visible(s: &str) -> String {
    let hides = |c: char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
                | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
    };
    // These choose the form of the character before them. They hide only after another one.
    let belongs = |before: char, c: char| match c {
        '\u{fe0e}' | '\u{fe0f}' => is_emoji(before),
        '\u{e0100}'..='\u{e01ef}' => is_ideograph(before),
        _ => false,
    };
    let mut out = String::with_capacity(s.len());
    let mut before = ' ';
    for c in s.chars() {
        if hides(c) && !belongs(before, c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
        before = c;
    }
    out
}

// ---- The commands the page calls ----------------------------------------------------------------

/// Runs work that waits on a thread of its own.
async fn wait<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, Word> + Send + 'static,
) -> Result<T, Word> {
    let r = tauri::async_runtime::spawn_blocking(f).await;
    r.unwrap_or(Err("other"))
}

#[tauri::command]
pub fn agent_subscribe(agent: State<'_, Agent>, on_event: Channel<AgentView>) {
    agent.subscribe(move |v| {
        let _ = on_event.send(v.clone());
    });
}

/// Opens the system's folder window. The choice does not go into File → Open Recent.
#[tauri::command]
pub async fn agent_choose(
    app: AppHandle,
    agent: State<'_, Agent>,
    what: AgentFolder,
) -> Result<(), Word> {
    let agent = agent.inner().clone();
    wait(move || {
        let title = match what {
            AgentFolder::Input => t!("Choose the folder with the broken videos"),
            AgentFolder::Healthy => t!("Choose a folder with healthy videos from the same cameras"),
            AgentFolder::Out => t!("Choose a folder for repaired files"),
        };
        let picked = app.dialog().file().set_title(title).blocking_pick_folder();
        if let Some(p) = picked.and_then(|p| p.into_path().ok()) {
            match what {
                AgentFolder::Input => agent.set_inputs(vec![p]),
                AgentFolder::Healthy => agent.set_healthy(Some(p)),
                AgentFolder::Out => agent.set_out(p),
            }
        }
        Ok(())
    })
    .await
}

/// Folders or files dropped on the agent screen: the videos to repair.
#[tauri::command]
pub async fn agent_drop(agent: State<'_, Agent>, paths: Vec<PathBuf>) -> Result<(), Word> {
    let agent = agent.inner().clone();
    wait(move || {
        agent.set_inputs(paths);
        Ok(())
    })
    .await
}

/// Whether to go on with the session that was found.
#[tauri::command]
pub async fn agent_answer(agent: State<'_, Agent>, go_on: bool) -> Result<(), Word> {
    let agent = agent.inner().clone();
    wait(move || {
        agent.answer(go_on);
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn agent_no_healthy(agent: State<'_, Agent>) {
    agent.set_healthy(None);
}

#[tauri::command]
pub fn agent_options(agent: State<'_, Agent>, strict: bool, separate_user: bool) {
    agent.set_options(strict, separate_user);
}

#[tauri::command]
pub async fn agent_start(agent: State<'_, Agent>) -> Result<(), Word> {
    let agent = agent.inner().clone();
    wait(move || {
        agent.start();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn agent_stop(agent: State<'_, Agent>) -> Result<(), Word> {
    let agent = agent.inner().clone();
    wait(move || {
        agent.stop();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn agent_files(agent: State<'_, Agent>) -> Result<Vec<AgentFile>, Word> {
    let agent = agent.inner().clone();
    wait(move || agent.files()).await
}

#[tauri::command]
pub async fn agent_log(agent: State<'_, Agent>, before: Option<u64>) -> Result<AgentLog, Word> {
    let agent = agent.inner().clone();
    wait(move || agent.log(before)).await
}

/// Shows a repaired file, or the output folder, in Finder or Explorer. There is no "open": macOS
/// starts a program for that, with the file's name in the process list, where the agent's user
/// could read it.
#[tauri::command]
pub async fn agent_reveal(
    app: AppHandle,
    agent: State<'_, Agent>,
    id: Option<String>,
) -> Result<(), Word> {
    let agent = agent.inner().clone();
    wait(move || {
        let p = agent.result(id.as_deref())?;
        app.opener().reveal_item_in_dir(p).map_err(|_| "other")
    })
    .await
}

#[tauri::command]
pub async fn agent_forget(agent: State<'_, Agent>) -> Result<(), Word> {
    let agent = agent.inner().clone();
    wait(move || agent.forget()).await
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{typed, visible, without_prefix};

    #[test]
    fn nothing_in_a_name_is_hidden() {
        let plain = "Été 東京 (2) 'a'.MP4";
        assert_eq!(visible(plain), plain);
        // An emoji and a rare form of a letter, as people type them.
        for name in ["\u{2764}\u{fe0f} 1.MP4", "\u{845b}\u{e0100}\u{98fe}.MP4"] {
            assert_eq!(visible(name), name);
        }
        for odd in [
            "a\u{fe0f}",
            "1\u{fe0f}",
            "a\u{e0100}",
            "\u{2764}\u{fe0f}\u{fe0f}",
            "\u{2764}\u{e0100}",
        ] {
            assert!(visible(odd).contains("\\u{"), "{odd:?}");
        }
        for c in [
            '\n',
            '\u{ad}',
            '\u{61c}',
            '\u{202e}',
            '\u{2066}',
            '\u{3164}',
            '\u{e0041}',
        ] {
            let v = visible(&format!("a{c}b"));
            assert!(v.starts_with("a\\u{") && !v.contains(c), "{v}");
            assert_eq!(typed(Path::new(&format!("/x/a{c}/app"))), None);
        }
        assert_eq!(
            typed(Path::new("/x/It's/app")).as_deref(),
            Some("/x/It's/app")
        );
    }

    #[test]
    fn windows_paths_look_as_people_know_them() {
        assert_eq!(without_prefix(r"\\?\C:\Films"), r"C:\Films");
        assert_eq!(without_prefix(r"\\?\UNC\nas\Films"), r"\\nas\Films");
        assert_eq!(without_prefix(r"C:\Films"), r"C:\Films");
    }
}
