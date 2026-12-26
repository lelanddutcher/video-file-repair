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
        v.protection.is_some() && v.counts.is_some_and(|c| c.unread == 0)
    });
    // The same user, or Windows: the screen must not say more than the system knows.
    let protection = v.protection.unwrap();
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
    let before = a.view().run;
    assert_eq!(Some(ticket(&start(&a))), first);
    assert_ne!(a.view().run, before, "each start has its own number");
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
    b.answer(true);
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
    assert!(!v.session && v.out.is_none());
    assert_eq!(v.found.unwrap().out, out.display().to_string());
    a.answer(true);
    let v = a.view();
    assert!(v.session);
    // Windows can write the same folder in a short form (`RUNNER~1`).
    assert_eq!(shown(Path::new(&v.out.unwrap())), shown(&out));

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

/// As the screen shows a folder that a session has.
fn shown(p: &Path) -> String {
    let p = p.canonicalize().unwrap().display().to_string();
    p.trim_start_matches(r"\\?\").to_string()
}

/// A folder "Films" with one file that is no video.
fn films(t: &Path) -> PathBuf {
    let films = folder(t.join("Films"));
    std::fs::write(films.join("a.mp4"), b"original bytes, not a video").unwrap();
    films
}

fn read(a: &Agent, files: usize) -> AgentView {
    until(a, "read", |v| {
        v.counts.is_some_and(|c| c.unread == 0 && c.files == files)
    })
}

/// Somebody else can have put a session beside the folder. It is shown, and used only after the
/// person said so.
#[test]
fn a_session_that_is_found_waits_for_an_answer() {
    let t = tempfile::tempdir().unwrap();
    let input = films(t.path());
    let healthy = folder(t.path().join("One"));
    let first = {
        let (a, _) = agent(t.path());
        a.set_inputs(vec![input.clone()]);
        a.set_healthy(Some(healthy.clone()));
        start(&a);
        read(&a, 1);
        a.stop();
        a.view().out.unwrap()
    };
    for by_hand in [false, true] {
        let (b, _) = agent(t.path());
        if by_hand {
            b.set_out(first.clone().into());
        } else {
            b.set_inputs(vec![input.clone()]);
        }
        let v = b.view();
        assert!(v.out.is_none() && !v.session, "{v:?}");
        let f = v.found.unwrap();
        assert_eq!(
            (f.inputs, f.healthy),
            (vec![shown(&input)], vec![shown(&healthy)])
        );
        assert_eq!((&f.out, f.counts.files), (&first, 1));
        assert!(!f.strict);
        // Nothing of it is used yet.
        b.start();
        assert_eq!(b.view().phase, AgentPhase::Off);
        assert!(b.files().is_err() && b.log(None).is_err() && b.forget().is_err());
        assert!(b.result(None).is_err());

        b.set_inputs(vec![input.clone()]);
        b.answer(false);
        let v = b.view();
        assert!(v.found.is_none() && !v.session);
        let new = v.out.unwrap();
        assert_eq!(new, format!("{first} 2"));
        assert!(!Path::new(&new).exists());
        assert!(v.healthy.is_empty(), "a folder of the old session is used");

        b.set_inputs(vec![input.clone()]);
        b.answer(true);
        let v = b.view();
        assert!(v.found.is_none() && v.session);
        assert_eq!(
            (v.out, v.healthy),
            (Some(first.clone()), vec![shown(&healthy)])
        );
    }
}

/// A session whose file was changed offers nothing, runs nothing and deletes nothing.
#[test]
fn a_changed_session_is_not_offered() {
    let t = tempfile::tempdir().unwrap();
    let input = films(t.path());
    let (a, _) = agent(t.path());
    a.set_inputs(vec![input.clone()]);
    let out = PathBuf::from(a.view().out.unwrap());
    start(&a);
    a.stop();
    let p = out.join(".footagefix-agent/session.json");
    let good: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    for name in ["x'; echo; '", input.to_str().unwrap()] {
        let mut v = good.clone();
        v["link_name"] = json!(name);
        std::fs::write(&p, v.to_string()).unwrap();
        let (b, _) = agent(t.path());
        b.set_inputs(vec![input.clone()]);
        let v = b.view();
        assert!(v.found.is_none() && v.out.unwrap().ends_with("Films repaired 2"));
        b.set_out(out.clone());
        assert_eq!(b.view().failed.as_deref(), Some("damaged"));
        b.start();
        let v = until(&b, "refused", |v| v.phase == AgentPhase::Off);
        assert!(v.commands.is_empty());
        assert_eq!(v.failed.as_deref(), Some("damaged"));
        b.forget().unwrap();
        assert!(input.join("a.mp4").is_file());
        std::fs::create_dir(p.parent().unwrap()).unwrap();
    }
}

/// The server uses the healthy folders on the screen, and no other.
#[test]
fn the_healthy_folders_are_the_ones_on_the_screen() {
    let t = tempfile::tempdir().unwrap();
    let input = films(t.path());
    let healthy = |n: &str| {
        let d = folder(t.path().join(n));
        std::fs::write(d.join(format!("{n}.mp4")), n).unwrap();
        d
    };
    let (one, two) = (healthy("One"), healthy("Two"));
    let (a, _) = agent(t.path());
    a.set_inputs(vec![input]);
    for (folder, name) in [
        (Some(one), Some("One")),
        (Some(two), Some("Two")),
        (None, None),
    ] {
        a.set_healthy(folder);
        let v = start(&a);
        assert_eq!(v.healthy.len(), usize::from(name.is_some()));
        read(&a, 1);
        let lend = until_files(&a, 1 + v.healthy.len());
        let lend: Vec<_> = lend
            .into_iter()
            .filter(|f| f.place == AgentPlace::LendsOnly)
            .map(|f| f.name)
            .collect();
        assert_eq!(
            lend,
            name.map(|n| format!("{n}.mp4"))
                .into_iter()
                .collect::<Vec<_>>()
        );
        a.stop();
    }
}

fn until_files(a: &Agent, n: usize) -> Vec<job_protocol::agent::AgentFile> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let f = a.files().unwrap();
        if f.len() == n && f.iter().all(|f| f.place != AgentPlace::Unread) {
            return f;
        }
        assert!(Instant::now() < end, "{f:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A second card at the same place, with the same names, has no result yet.
#[test]
fn a_second_card_is_not_shown_as_repaired() {
    let Some(f) = cli::files() else { return };
    let (a, _) = agent(f.tmp.path());
    let card = folder(f.tmp.path().join("Card"));
    let on_card = card.join("C0001.MP4");
    std::fs::copy(f.input.join("SECRET_Wedding_Smith_0002.MP4"), &on_card).unwrap();
    a.set_inputs(vec![card.clone()]);
    a.set_healthy(Some(f.input.clone()));
    let v = start(&a);
    let mut c = cli::Client::new(client(&v));
    c.wait_until_read();
    let j = c.ok("batch_repair", json!({ "check": "quick" }));
    c.wait_for_job(&j["job"]);
    c.ok("accept_best", json!({ "min_score": 100 }));
    until(&a, "repaired", |v| {
        v.counts.is_some_and(|c| c.repaired == 1)
    });
    assert_eq!(
        a.files().unwrap()[0].output.as_deref(),
        Some("C0001_repaired.MP4")
    );
    let old = a.files().unwrap()[0].id.clone();
    drop(c);
    a.stop();

    let first = std::fs::read(&on_card).unwrap();
    std::fs::write(&on_card, &first[..first.len() - 5000]).unwrap();
    let (b, _) = agent(f.tmp.path());
    b.set_inputs(vec![card]);
    b.answer(true);
    // Before the start, too, nobody is told that this file is repaired.
    let x = b.files().unwrap();
    let x = x.iter().find(|x| x.name == "C0001.MP4").unwrap();
    assert!(x.place != AgentPlace::Repaired && x.output.is_none() && x.id != old);
    start(&b);
    let n = read(&b, 1).counts.unwrap();
    assert_eq!((n.open, n.repaired, n.earlier), (1, 0, 1));
    let files = b.files().unwrap();
    let x = files.iter().find(|x| x.name == "C0001.MP4").unwrap();
    assert_eq!((x.place, &x.output), (AgentPlace::Open, &None));
    assert!(files.iter().all(|x| x.id != old) && b.result(Some(&old)).is_err());
    b.stop();
    let out = PathBuf::from(b.view().out.unwrap());
    assert!(out.join("C0001_repaired.MP4").is_file());
}

/// The screen shows the weakest protection of all connections, and when they end.
#[test]
fn the_screen_follows_the_connections() {
    let t = tempfile::tempdir().unwrap();
    let (a, _) = agent(t.path());
    a.set_inputs(vec![films(t.path())]);
    let v = start(&a);
    assert_eq!((&v.protection, v.met), (&None, false));
    let honest = Some(if cfg!(unix) { "none" } else { "not_checked" });
    let one = cli::Client::new(client(&v));
    let two = cli::Client::new(client(&v));
    until(&a, "connected", |v| {
        v.protection.as_deref() == honest && v.met
    });
    one.end();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(a.view().protection.as_deref(), honest);
    two.end();
    until(&a, "all gone", |v| v.protection.is_none() && v.met);
    a.stop();
}

/// Half a line in the log hides nothing else.
#[test]
fn a_cut_log_is_still_shown() {
    let t = tempfile::tempdir().unwrap();
    let (a, _) = agent(t.path());
    a.set_inputs(vec![films(t.path())]);
    let v = start(&a);
    cli::Client::new(client(&v)).end();
    a.stop();
    let p = Path::new(&a.view().out.unwrap()).join(".footagefix-agent/audit.jsonl");
    let mut text = std::fs::read(&p).unwrap();
    text.extend(b"{\"n\":1,\"time\":");
    std::fs::write(&p, text).unwrap();
    let v = start(&a);
    cli::Client::new(client(&v)).end();
    a.stop();
    let l = a.log(None).unwrap().messages;
    assert_eq!(l.iter().filter(|m| m.damaged).count(), 1);
    assert!(!l[0].damaged && !l[l.len() - 1].damaged && l.len() > 3);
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

/// The app does not open just any folder that a saved session names, and says nothing about the
/// files there. A new file has no id before the start.
#[cfg(unix)]
#[test]
fn a_file_that_nobody_looked_at_is_not_repaired() {
    let t = tempfile::tempdir().unwrap();
    let top = t.path().canonicalize().unwrap();
    let films = folder(top.join("Films"));
    std::fs::write(films.join("a.mp4"), b"no video").unwrap();
    let (a, _) = agent(&top);
    a.set_inputs(vec![films.clone()]);
    let v = start(&a);
    read(&a, 1);
    a.stop();
    let out = PathBuf::from(v.out.unwrap());
    let id = a.files().unwrap()[0].id.clone();
    std::fs::write(films.join("b.mp4"), b"new").unwrap();
    let files = a.files().unwrap();
    assert_eq!(
        (files[0].id.as_str(), files[1].id.as_str()),
        (id.as_str(), "")
    );

    let p = out.join(".footagefix-agent/session.json");
    let mut s: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    s["roots"][0]["path"] = json!("/");
    s["files"][&id]["decision"] = json!({ "state": "rejected", "reason": "not_repairable" });
    std::fs::write(&p, s.to_string()).unwrap();
    let files = a.files().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].place, AgentPlace::NotChecked);
    // The same while a server that has not looked yet holds the session.
    let lock = std::fs::File::open(out.join(".footagefix-agent/lock")).unwrap();
    fs4::FileExt::try_lock(&lock).unwrap();
    assert_eq!(a.files().unwrap()[0].place, AgentPlace::NotChecked);
    drop(lock);
    assert_eq!((&files[0].reason, &files[0].output), (&None, &None));
    assert!(a.result(Some(&id)).is_err());
}

/// On a drive that somebody else prepared, a link can lead to a server. The app does not look
/// where it goes: not beside the folder, and not in the place of a result.
#[cfg(unix)]
#[test]
fn links_beside_the_folder_and_in_a_result_are_not_followed() {
    let Some(f) = cli::files() else { return };
    let (a, _) = agent(f.tmp.path());
    a.set_inputs(vec![f.input.clone()]);
    let v = start(&a);
    let mut c = cli::Client::new(client(&v));
    c.wait_until_read();
    let j = c.ok("batch_repair", json!({ "check": "quick" }));
    c.wait_for_job(&j["job"]);
    c.ok("accept_best", json!({ "min_score": 100 }));
    c.end();
    a.stop();
    let has = |a: &Agent| {
        let mut all = a.files().unwrap().into_iter();
        all.find(|x| x.output.is_some())
    };
    let x = has(&a).unwrap();
    let p = a.result(Some(&x.id)).unwrap();
    let real = f.tmp.path().join("elsewhere.mp4");
    std::fs::rename(&p, &real).unwrap();
    std::os::unix::fs::symlink(&real, &p).unwrap();
    assert!(a.result(Some(&x.id)).is_err());
    let files = a.files().unwrap();
    let now = files.iter().find(|y| y.id == x.id).unwrap();
    assert_eq!(now.output, None);

    // The suggested folder is a link to the session.
    let out = PathBuf::from(v.out.unwrap());
    let moved = f.tmp.path().join("moved");
    std::fs::rename(&out, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &out).unwrap();
    let (b, _) = agent(f.tmp.path());
    b.set_inputs(vec![f.input.clone()]);
    let v = b.view();
    assert!(v.found.is_none(), "the link was followed");
    assert_eq!(v.out, Some(format!("{} 2", out.display())));
}

/// While agent mode starts, and after a start that fails, no server has looked at the files. A
/// card that was changed before is not shown as repaired.
#[cfg(unix)]
#[test]
fn another_card_while_it_starts() {
    use std::os::unix::fs::PermissionsExt;
    let Some(f) = cli::files() else { return };
    let card = folder(f.tmp.path().join("Card"));
    let on_card = card.join("C0001.MP4");
    std::fs::copy(f.input.join("SECRET_Wedding_Smith_0002.MP4"), &on_card).unwrap();
    let (a, _) = agent(f.tmp.path());
    a.set_inputs(vec![card.clone()]);
    a.set_healthy(Some(f.input.clone()));
    let v = start(&a);
    let mut c = cli::Client::new(client(&v));
    c.wait_until_read();
    let j = c.ok("batch_repair", json!({ "check": "quick" }));
    c.wait_for_job(&j["job"]);
    c.ok("accept_best", json!({ "min_score": 100 }));
    drop(c);
    a.stop();

    // A server that says nothing for a while, and then ends.
    let slow = f.tmp.path().join("slow");
    std::fs::write(&slow, "#!/bin/sh\nsleep 2\n").unwrap();
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
    let b = Agent::new(slow, f.tmp.path().into(), || false);
    b.set_inputs(vec![card]);
    b.answer(true);
    let repaired = || {
        let all = b.files().unwrap();
        let x = all.into_iter().find(|x| x.name == "C0001.MP4").unwrap();
        x.place == AgentPlace::Repaired || x.output.is_some()
    };
    assert!(repaired());
    let first = std::fs::read(&on_card).unwrap();
    std::fs::write(&on_card, &first[..first.len() - 5000]).unwrap();
    b.start();
    assert_eq!(b.view().phase, AgentPhase::Starting);
    assert!(!repaired(), "while it starts");
    assert_eq!(
        b.view().phase,
        AgentPhase::Starting,
        "the test was too slow"
    );
    until(&b, "the end", |v| v.phase == AgentPhase::Off);
    assert!(b.view().failed.is_some() && !repaired(), "after it failed");
}

/// A link in the place of a session can lead to a server. The app does not look where it goes.
#[cfg(unix)]
#[test]
fn a_link_is_no_session() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let (a, _) = agent(t.path());
    a.set_inputs(vec![films(t.path())]);
    let real = PathBuf::from(start(&a).out.unwrap()).join(".footagefix-agent");
    a.stop();
    let (one, two) = (folder(t.path().join("one")), t.path().join("two"));
    symlink(&real, one.join(".footagefix-agent")).unwrap();
    let inner = folder(two.join(".footagefix-agent"));
    symlink(real.join("session.json"), inner.join("session.json")).unwrap();
    for out in [one, two] {
        let (b, _) = agent(t.path());
        b.set_out(out);
        let v = b.view();
        assert!(
            !v.session && v.found.is_none() && v.failed.is_none(),
            "{v:?}"
        );
    }
}

/// The commands never name a program that is not there.
#[cfg(unix)]
#[test]
fn no_commands_for_a_path_that_nobody_can_copy() {
    let t = tempfile::tempdir().unwrap();
    let odd = folder(t.path().join("a\nb")).join("app");
    std::os::unix::fs::symlink(PROGRAM, &odd).unwrap();
    let a = Agent::new(odd, t.path().into(), || false);
    a.set_inputs(vec![films(t.path())]);
    let v = start(&a);
    assert!(v.odd_program && v.commands.is_empty() && v.other_client.is_empty());
    a.stop();
}
