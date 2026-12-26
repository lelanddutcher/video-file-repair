//! Private agent mode in the app.
//!
//! `cli` is every test of `footagefix agent`, with the app's own program: leaks, attacks, the
//! process list, repairs. The tests below start the server as the app does, through
//! [`Agent`], and connect with the lines that the page shows.

#[path = "../../../crates/footagefix/tests/agent.rs"]
mod cli;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use footagefix_app_lib::agent::Agent;
use job_protocol::agent::{AgentPhase, AgentPlace, AgentView};
use serde_json::json;

const PROGRAM: &str = env!("CARGO_BIN_EXE_footagefix-app");

/// The app's state, and every view that the page got.
fn agent(fallback: &Path) -> (Agent, Arc<Mutex<Vec<AgentView>>>) {
    let a = Agent::new(PROGRAM.into(), fallback.into(), || false);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    a.subscribe(move |v| s.lock().unwrap().push(v.clone()));
    (a, seen)
}

fn until(a: &Agent, what: &str, ok: impl Fn(&AgentView) -> bool) -> AgentView {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let v = a.view();
        if ok(&v) {
            return v;
        }
        assert!(Instant::now() < end, "{what}: {v:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn start(a: &Agent) -> AgentView {
    a.start();
    let v = until(a, "start", |v| v.phase != AgentPhase::Starting);
    assert_eq!((v.phase, &v.failed), (AgentPhase::On, &None));
    v
}

/// What an MCP client would start, taken from the settings on the screen.
fn client(v: &AgentView) -> Command {
    let s: serde_json::Value = serde_json::from_str(&v.other_client).unwrap();
    let s = &s["mcpServers"]["footagefix"];
    let mut c = Command::new(s["command"].as_str().unwrap());
    c.args(
        s["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a.as_str()),
    );
    let ticket = s["env"]["FOOTAGEFIX_AGENT_TICKET"].as_str().unwrap();
    assert!(v.commands.contains(ticket));
    c.env("FOOTAGEFIX_AGENT_TICKET", ticket);
    c
}

fn folder(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// Start, connect, repair, look at the names and the log, stop, go on, forget.
#[test]
fn a_whole_session() {
    let Some(f) = cli::files() else { return };
    let (a, seen) = agent(f.tmp.path());
    // The page reads the list when it hears new counts: the list must be as new as the counts.
    let old = Arc::new(Mutex::new(Vec::new()));
    let (me, log, all) = (a.clone(), old.clone(), seen.clone());
    a.subscribe(move |v| {
        all.lock().unwrap().push(v.clone());
        let Some(n) = v.counts else { return };
        let files = me.files().unwrap_or_default();
        let is = |p| files.iter().filter(|x| x.place == p).count();
        if files.len() != n.files
            || (n.unread == 0 && is(AgentPlace::Unread) > 0)
            || is(AgentPlace::Repaired) < n.repaired
        {
            log.lock().unwrap().push(n);
        }
    });
    a.set_inputs(vec![f.input.clone()]);
    a.set_out(f.out.clone());
    assert!(!f.out.exists(), "a choice writes nothing");
    let v = start(&a);
    assert!(v.session);
    let mut c = cli::Client::new(client(&v));
    let info = c.wait_until_read();
    assert_eq!(info["level"], "standard");
    let v = until(&a, "a connection", |v| {
        v.connection.is_some() && v.counts.is_some_and(|c| c.unread == 0)
    });
    // The same user, or Windows: the screen must not say more than the system knows.
    let protection = v.connection.unwrap().protection;
    let honest = if cfg!(unix) { "none" } else { "not_checked" };
    assert_eq!(protection, honest);
    assert!(v.requests > 0);

    let healthy = c.files(json!({ "can_lend_settings": true }))[0]["file"].clone();
    let broken = c.files(json!({ "verdict": "missing_index" }));
    let j = c.ok(
        "batch_repair",
        json!({ "clip": healthy, "files": broken.iter().map(|x| &x["file"]).collect::<Vec<_>>() }),
    );
    c.wait_for_job(&j["job"]);
    c.ok("accept_best", json!({ "min_score": 700 }));
    let shut = c.files(json!({ "state": "open" }))[0]["file"].clone();
    c.ok("reject", json!({ "file": shut, "reason": "not_a_video" }));
    let v = until(&a, "the counts", |v| {
        v.counts
            .is_some_and(|c| c.repaired > 0 && c.closed == 1 && !c.working)
    });
    let n = v.counts.unwrap();
    // Each file is counted once.
    assert_eq!(
        n.files,
        n.unread + n.open + n.repaired + n.closed + n.healthy + n.other
    );

    assert_eq!(*old.lock().unwrap(), []);

    // The person sees real names; the same files, with the ids that the agent knows.
    let files = a.files().unwrap();
    assert_eq!(files.len(), n.files);
    let done: Vec<_> = files
        .iter()
        .filter(|x| x.place == AgentPlace::Repaired)
        .collect();
    assert_eq!(done.len(), n.repaired);
    for x in done {
        let p = a.result(Some(&x.id)).unwrap().canonicalize().unwrap();
        assert!(
            p.starts_with(f.out.canonicalize().unwrap()),
            "{}",
            p.display()
        );
        assert_eq!(p.file_name().unwrap().to_str(), x.output.as_deref());
        assert!(x.name.contains("SECRET") && cli::count_frames(&p) > 0);
    }
    let x = files
        .iter()
        .find(|x| x.place == AgentPlace::Closed)
        .unwrap();
    assert_eq!(
        (x.id.as_str(), x.reason.as_deref()),
        (shut.as_str().unwrap(), Some("not_a_video"))
    );
    // The page cannot ask for anything else.
    for bad in ["f_bcdfghjkmn", "../../etc", ""] {
        assert!(a.result(Some(bad)).is_err());
    }
    // It runs: nothing can be changed or forgotten.
    assert_eq!(a.forget(), Err("in_use"));
    a.set_inputs(vec![f.tmp.path().into()]);
    assert_eq!(a.view().inputs, v.inputs);

    // The log holds everything the agent got, and the pages of it fit together.
    let sent = c.end();
    f.assert_clean(&sent);
    let mut log = a.log(None).unwrap();
    while log.messages.last().unwrap().n > 1 {
        let more = a.log(Some(log.messages.last().unwrap().n)).unwrap();
        log.messages.extend(more.messages);
    }
    assert_eq!(log.messages.len(), log.total);
    for line in sent.lines() {
        assert!(
            log.messages.iter().any(|m| m.to_agent && m.text == line),
            "{line}"
        );
    }
    assert!(
        log.messages
            .iter()
            .any(|m| m.tool.as_deref() == Some("batch_repair"))
    );

    a.stop();
    let v = a.view();
    assert_eq!((v.phase, v.failed), (AgentPhase::Off, None));
    assert!(
        v.commands.is_empty() && v.other_client.is_empty(),
        "the ticket is still shown"
    );
    assert!(v.session);
    assert!(!a.files().unwrap().is_empty() && a.log(None).unwrap().total > 0);

    // Go on: the same ids, the same ticket.
    let ticket = |v: &AgentView| v.commands.lines().next().unwrap().to_string();
    let first = seen
        .lock()
        .unwrap()
        .iter()
        .find(|v| v.phase == AgentPhase::On)
        .map(ticket);
    assert_eq!(Some(ticket(&start(&a))), first);
    assert_eq!(a.files().unwrap().len(), files.len());
    a.stop();

    a.forget().unwrap();
    assert!(!a.view().session && a.files().is_err() && a.log(None).is_err());
    let left: Vec<_> = std::fs::read_dir(&f.out).unwrap().flatten().collect();
    assert!(left.iter().all(|e| e.file_name() != ".footagefix-agent"));
    assert!(!left.is_empty(), "the repaired files are gone");
    f.assert_originals_unchanged();
}

/// Two folders never share a session, from whichever side the mistake comes.
#[test]
fn two_folders_do_not_mix() {
    let t = tempfile::tempdir().unwrap();
    let films = folder(t.path().join("Films"));
    let other = folder(t.path().join("Other"));
    let (a, _) = agent(t.path());
    a.set_inputs(vec![films.clone()]);
    let out = PathBuf::from(a.view().out.unwrap());
    assert_eq!(out, t.path().join("Films repaired"));
    start(&a);
    // A second app, or the command-line tool, on the same results.
    let (b, _) = agent(t.path());
    b.set_out(out.clone());
    assert_eq!(
        b.view().inputs,
        [films
            .canonicalize()
            .unwrap()
            .display()
            .to_string()
            .trim_start_matches(r"\\?\")]
    );
    b.start();
    let v = until(&b, "refused", |v| {
        v.failed.is_some() && v.phase == AgentPhase::Off
    });
    assert_eq!(v.failed.as_deref(), Some("in_use"));
    a.stop();

    // Another input folder gets another output folder, also when the old one was chosen by hand.
    a.set_out(out.clone());
    a.set_inputs(vec![other.clone()]);
    assert_eq!(
        a.view().out.unwrap(),
        t.path().join("Other repaired").display().to_string()
    );
    // The first one again: its own session, with its own folder.
    a.set_inputs(vec![films.clone()]);
    let v = a.view();
    assert!(v.session);
    assert_eq!(v.out.unwrap(), out.display().to_string());

    // The server itself refuses, whatever the screen allowed.
    let choice = footagefix_agent::host::Choice {
        inputs: vec![other],
        out: out.clone(),
        ..Default::default()
    };
    let said = Arc::new(Mutex::new(Vec::new()));
    let s = said.clone();
    let _server = footagefix_agent::host::Server::start(Path::new(PROGRAM), &choice, move |l| {
        s.lock().unwrap().push(l)
    })
    .unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while !said.lock().unwrap().contains(&None) {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    }
    let failed = footagefix_agent::host::Line::Failed("other_inputs".into());
    assert_eq!(said.lock().unwrap().first(), Some(&Some(failed)));
    let session = std::fs::read_to_string(out.join(".footagefix-agent/session.json")).unwrap();
    assert!(!session.contains("Other"));
}

/// The results may not go into the originals, and an existing folder is never taken over.
#[test]
fn bad_folders_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let films = folder(t.path().join("Films"));
    folder(t.path().join("Films repaired"));
    let (a, _) = agent(t.path());
    a.set_inputs(vec![films.clone()]);
    assert_eq!(
        a.view().out.unwrap(),
        t.path().join("Films repaired 2").display().to_string()
    );
    a.set_out(films.join("out"));
    a.start();
    let v = until(&a, "refused", |v| {
        v.failed.is_some() && v.phase == AgentPhase::Off
    });
    assert_eq!(v.failed.as_deref(), Some("folders_overlap"));
    assert_eq!(std::fs::read_dir(&films).unwrap().count(), 0);
    // An error on the screen or in a log of the page is a word, not a path.
    assert!(!format!("{:?}", v.failed).contains("Films"));
}

/// When the app is killed, its server ends, and with it the lock and the private folders.
#[cfg(unix)]
#[test]
fn the_server_ends_with_the_app() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    let t = tempfile::tempdir().unwrap();
    let films = folder(t.path().join("SECRET-Films"));
    let out = t.path().join("out");
    let temp = footagefix_agent::private_temp().unwrap();
    let start = json!({ "Start": {
        "input": [films], "out": out, "healthy": [], "strict": false, "attempts": null,
        "require_separate_user": false, "tcp": null, "stdio": false, "app": true
    }});
    let mut p = Command::new(PROGRAM)
        .args(["agent", "hidden"])
        .env("FOOTAGEFIX_AGENT_START", start.to_string())
        .env("TMPDIR", &temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut from = BufReader::new(p.stdout.take().unwrap());
    from.read_line(&mut line).unwrap();
    assert!(line.starts_with("{\"ready\":"), "{line}");
    // A new output folder is closed to other users, and the process list shows no folder.
    assert_eq!(
        std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let ps = Command::new("ps")
        .args(["-axww", "-o", "command"])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&ps.stdout).contains("SECRET-Films"));
    drop(p.stdin.take());
    let end = Instant::now() + Duration::from_secs(20);
    while p.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "the server is still there");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!temp.exists(), "the private folder is still there");
    footagefix_agent::forget(&out).unwrap();
}
