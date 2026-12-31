//! The server as the app starts it: the same program as `footagefix agent start`, in a process of
//! its own.
//!
//! Why a process, and not a thread of the app: the server needs a temporary folder that only the
//! person can open, for the whole process, and must print no crash text. When it ends, every
//! connection, ffmpeg and the lock on the session end with it. A crash in the engine does not
//! close the app's window.
//!
//! ```text
//! app ── starts ──► app's program, `agent hidden`     folders in the environment, not in the
//!  │                    │                             arguments, as `agent start` does it
//!  │ ◄── standard output: one [`Line`] of JSON each ──┤
//!  └─── standard input: nothing; its end means stop ─►┘
//! ```
//!
//! The end of standard input also comes when the app crashes, so no server is left behind.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cli::{self, StartArgs};
use crate::session::OpenError;
use crate::tools::{Counts, counts};
use crate::{Broker, Contact, Rules};

/// How long the start waits for the first look into the folders.
const FIRST_LOOK: Duration = Duration::from_secs(3);

/// How long the running attempt may take to stop.
pub(crate) const STOP: Duration = Duration::from_secs(10);
/// How often the session is saved for the app while files are read.
const SAVE: Duration = Duration::from_secs(3);

/// What the person chose in the app.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub inputs: Vec<PathBuf>,
    pub healthy: Vec<PathBuf>,
    pub out: PathBuf,
    pub strict: bool,
    pub require_separate_user: bool,
}

/// What the server tells the app. It is for the person's screen, never for the agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Line {
    /// It listens.
    Ready {
        ticket: String,
        /// Other users cannot enter the folders.
        folders_closed: bool,
    },
    /// It did not start. A word from [`why`]: a system message could hold a path.
    Failed(String),
    /// A connection opened, ended or was refused.
    Connections {
        /// The weakest protection of all open connections, one of
        /// [`crate::protect::PROTECTION`]. `None` when none is open.
        weakest: Option<String>,
        /// The last one that came was refused.
        refused: bool,
    },
    Counts {
        counts: Counts,
        /// Tool calls since the start.
        requests: u64,
    },
}

/// The word for an error.
pub fn why(e: &OpenError) -> &'static str {
    match e {
        OpenError::Folders(_) => "folders_overlap",
        OpenError::OtherLevel(_) => "other_level",
        OpenError::OtherInputs => "other_inputs",
        OpenError::InUse => "in_use",
        OpenError::OtherVersion => "other_version",
        OpenError::Damaged => "damaged",
        OpenError::Io(_, e) => io_word(e),
    }
}

pub fn io_word(e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => "no_permission",
        io::ErrorKind::StorageFull => "disk_full",
        _ => "other",
    }
}

// ---- The server's side ------------------------------------------------------------------------

/// Writes one line. An error means that the app is gone; standard input then ends too.
fn say(l: &Line) {
    if let Ok(mut t) = serde_json::to_string(l) {
        t.push('\n');
        let mut o = io::stdout().lock();
        let _ = o.write_all(t.as_bytes()).and_then(|()| o.flush());
    }
}

/// Runs the server until standard input ends.
pub(crate) fn serve(a: &StartArgs) {
    if cli::no_names_on_stderr().is_err() {
        return say(&Line::Failed("other".into()));
    }
    let broker = match cli::open(a) {
        Ok(b) => b,
        Err(e) => return say(&Line::Failed(why(&e).into())),
    };
    #[cfg(unix)]
    {
        let b = broker.clone();
        let _ = crate::signals::before_the_end(move || {
            b.finish(STOP);
            std::mem::forget(b.state());
            end();
        });
    }
    let rules = Rules {
        require_separate_user: a.require_separate_user,
    };
    let b = broker.clone();
    let refused = Mutex::new(false);
    let news: crate::News = Arc::new(move |c| {
        // Read and sent under one lock: the last line is always true.
        let mut refused = refused.lock().unwrap_or_else(|e| e.into_inner());
        match c {
            Contact::Opened(_) => *refused = false,
            Contact::Refused(_) => *refused = true,
            Contact::Ended { .. } => {}
        }
        say(&Line::Connections {
            weakest: b.protection().map(str::to_string),
            refused: *refused,
        });
    });
    // Before the first connection.
    let requests = Arc::new(AtomicU64::new(0));
    let n = requests.clone();
    broker.on_audit(Box::new(move |e| {
        if !e.to_agent {
            n.fetch_add(1, Ordering::Relaxed);
        }
    }));
    // Before the first look no file is known, and the screen would show an empty list.
    if broker.found_files(FIRST_LOOK) {
        let _ = broker.state().save();
    }
    match cli::listen(&broker, a, rules, news) {
        Ok(ticket) => say(&Line::Ready {
            ticket: ticket.to_string(),
            folders_closed: broker.folders_closed(),
        }),
        Err(e) => {
            broker.finish(STOP);
            return say(&Line::Failed(io_word(&e).into()));
        }
    }
    let b = broker.clone();
    std::thread::spawn(move || tell_counts(&b, &requests));
    let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
    broker.finish(STOP);
    // A result that is being saved for a request is saved first; nothing starts after it.
    std::mem::forget(broker.state());
    end();
}

/// Tells the counts when they change, at most twice a second.
///
/// The app reads the names from the saved session when it hears new counts, so the session is
/// saved first. While a large folder is read, that happens every few seconds only.
fn tell_counts(b: &Broker, requests: &AtomicU64) {
    while !b.found_files(Duration::from_secs(60)) {}
    let mut last: Option<(Counts, u64)> = None;
    let mut saved = Instant::now();
    loop {
        let now = {
            let s = b.state();
            let now = (counts(&s), requests.load(Ordering::Relaxed));
            let new = last.is_none_or(|l| l.0 != now.0);
            let more = last.is_none_or(|l| l.0.files != now.0.files);
            if new && (more || now.0.unread == 0 || saved.elapsed() > SAVE) {
                let _ = s.save();
                saved = Instant::now();
            }
            now
        };
        if last != Some(now) {
            last = Some(now);
            say(&Line::Counts {
                counts: now.0,
                requests: now.1,
            });
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Ends this process and every program it started that still runs.
fn end() {
    #[cfg(unix)]
    // SAFETY: no memory is involved. The signal goes to a group that holds only this process and
    // its children: `Server::start` made it.
    unsafe {
        if libc::getpgrp() == libc::getpid() {
            libc::kill(0, libc::SIGKILL);
        }
    }
}

// ---- The app's side ---------------------------------------------------------------------------

/// A running server. It stops when this is dropped.
pub struct Server {
    child: Child,
    /// Closed to stop the server.
    alive: Option<ChildStdin>,
}

impl Server {
    /// Starts the server in `program`, which must run [`crate::cli::run_if_asked`]. `on` gets each
    /// line on a thread of its own, and `None` when the server has ended. The error is a word, as
    /// in [`Line::Failed`].
    pub fn start(
        program: &Path,
        choice: &Choice,
        on: impl Fn(Option<Line>) + Send + 'static,
    ) -> Result<Server, &'static str> {
        let mut c = cli::start_command(
            program,
            StartArgs {
                input: choice.inputs.clone(),
                healthy: choice.healthy.clone(),
                out: choice.out.clone(),
                strict: choice.strict,
                require_separate_user: choice.require_separate_user,
                app: true,
                ..StartArgs::default()
            },
        )
        .map_err(|_| "other")?;
        // The app's own error stream can end up in the system's log.
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
        // The program has no window; without this, ffmpeg would open a console on Windows.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        let mut child = c.spawn().map_err(|_| "other")?;
        let alive = child.stdin.take();
        if let Some(out) = child.stdout.take() {
            std::thread::spawn(move || {
                // No line is long; a broken server must not fill the memory.
                let mut out = BufReader::new(out);
                loop {
                    let mut line = String::new();
                    match (&mut out).take(1 << 20).read_line(&mut line) {
                        Ok(n) if n > 0 => {}
                        _ => break,
                    }
                    if let Ok(l) = serde_json::from_str(&line) {
                        on(Some(l));
                    }
                }
                on(None);
            });
        }
        Ok(Server { child, alive })
    }

    /// Stops the server and waits until it has ended. What was not finished can go on after the
    /// next start.
    pub fn stop(&mut self) {
        self.alive = None;
        let end = Instant::now() + STOP + Duration::from_secs(5);
        while Instant::now() < end {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        #[cfg(unix)]
        // SAFETY: no memory is involved. The child was not waited for, so its number is still its
        // own, and it leads its group.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}
