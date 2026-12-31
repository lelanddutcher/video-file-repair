//! Attacks on agent mode, on files that ffmpeg makes at test time.
//!
//! Each test tries one way to get more than the design allows, or to make the program harm the
//! person's files. The client and the marker files are in `agent.rs`.

// Some tests, and what only they use, are for macOS and Linux.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::*;

mod session;

/// One recording without an index, and the healthy clip that repairs it.
struct Small {
    tmp: tempfile::TempDir,
    input: PathBuf,
    out: PathBuf,
}

/// `None` when this computer has no ffmpeg with libx264.
fn small() -> Option<Small> {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join(FOLDER);
    std::fs::create_dir_all(&input).unwrap();
    let healthy = input.join("SECRET_Healthy.MP4");
    if !make_clip(&healthy, "4") {
        eprintln!("no ffmpeg with libx264; skipping");
        return None;
    }
    let b = std::fs::read(&healthy).unwrap();
    let (moov, _) = find_box(&b, b"moov");
    std::fs::write(input.join("SECRET_Wedding.MP4"), &b[..moov]).unwrap();
    let out = tmp.path().join("out");
    Some(Small { tmp, input, out })
}

impl Small {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(PROGRAM);
        c.args(args)
            .env("FOOTAGEFIX_AGENT_TMP", self.tmp.path())
            .current_dir(&self.input);
        c
    }

    fn start(&self) -> Command {
        let mut c = self.command(&["agent", "start", "--stdio"]);
        c.arg(&self.input).arg("--out").arg(&self.out);
        c
    }

    fn session(&self) -> PathBuf {
        self.out.join(".footagefix-agent")
    }
}

impl Client {
    /// The broken file and the healthy clip.
    fn pair(&mut self) -> (Value, Value) {
        self.wait_until_read();
        let one = |v: Vec<Value>| {
            assert_eq!(v.len(), 1, "{v:?}");
            v[0]["file"].clone()
        };
        (
            one(self.files(json!({ "verdict": "missing_index" }))),
            one(self.files(json!({ "can_lend_settings": true }))),
        )
    }

    /// Repairs the file and returns the attempt's id.
    fn repair(&mut self, args: Value) -> Value {
        let job = self.ok("try_repair", args)["job"].clone();
        self.wait_for_job(&job)["items"][0]["attempt"].clone()
    }
}

/// Another user of the computer watches the shared temporary folder while a repair runs. The
/// repair tests the sound from a scratch file: nobody else may open it.
#[cfg(unix)]
#[test]
fn scratch_files_are_closed_to_other_users() {
    use std::os::unix::fs::PermissionsExt;
    let Some(s) = small() else { return };
    let shared = s.tmp.path().join("shared-tmp");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = std::thread::spawn({
        let (stop, roots) = (stop.clone(), [shared.clone(), s.tmp.path().to_path_buf()]);
        let (private, out) = (s.input.clone(), s.out.clone());
        move || {
            let (mut open, mut seen) = (std::collections::BTreeSet::new(), 0);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let mut todo = roots.to_vec();
                while let Some(d) = todo.pop() {
                    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                        let p = e.path();
                        if p == private || p == out {
                            continue;
                        }
                        let Ok(m) = p.symlink_metadata() else {
                            continue;
                        };
                        let mode = m.permissions().mode();
                        seen += usize::from(m.is_file());
                        if m.is_dir() && mode & 0o011 != 0 {
                            todo.push(p);
                        } else if m.is_file() && mode & 0o044 != 0 {
                            open.insert(p);
                        }
                    }
                }
            }
            (open, seen)
        }
    });
    let mut cmd = s.start();
    cmd.env("TMPDIR", &shared);
    let mut c = Client::new(cmd);
    let (broken, clip) = c.pair();
    c.repair(json!({ "file": broken, "clip": clip }));
    c.end();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (open, _) = watcher.join().unwrap();
    assert!(open.is_empty(), "other users can read {open:?}");
}

/// The private links hold the real names. A container gets the socket's folder, and its
/// administrator can open everything in it: nothing but the socket may be there.
#[cfg(unix)]
#[test]
fn the_socket_folder_holds_only_the_socket() {
    let Some(s) = small() else { return };
    let mut cmd = s.command(&["agent", "start"]);
    cmd.arg(&s.input).arg("--out").arg(&s.out);
    let mut broker = Running(cmd.stdout(Stdio::piped()).spawn().unwrap());
    let lines = keep(broker.0.stdout.take().unwrap(), Arc::default());
    let ticket = loop {
        let l = lines.recv_timeout(Duration::from_secs(30)).unwrap();
        if let Some(at) = l.find("ffa1-") {
            break l[at..].trim_end_matches('\'').to_string();
        }
    };
    let socket = PathBuf::from(ticket.split_once('@').unwrap().1);
    let mut c = Client::new(s.command(&["agent", "connect", &ticket]));
    c.wait_until_read();
    let place = socket.parent().unwrap();
    let mut there: Vec<_> = std::fs::read_dir(place)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    there.sort();
    // The mark shows the session that the folder is its own. It is not the session's secret.
    let mark = place.join("mark");
    let text = std::fs::read_to_string(&mark).unwrap();
    assert_eq!(there, [mark, socket]);
    let session = std::fs::read_to_string(s.session().join("session.json")).unwrap();
    assert!(text.len() == 64 && !session.contains(&text));
}

/// When the neutral links cannot be made, ffmpeg must not get the real path instead: every
/// user can read it in the process list.
#[cfg(unix)]
#[test]
fn no_real_path_without_links() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    // A cleaner of temporary folders took the links away.
    for e in std::fs::read_dir(s.tmp.path()).unwrap().flatten() {
        if e.file_name()
            .to_string_lossy()
            .starts_with("footagefix-agent-")
        {
            std::fs::remove_dir_all(e.path()).unwrap();
        }
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = std::thread::spawn({
        let stop = stop.clone();
        let real = [&s.input, &s.session()].map(|p| p.to_str().unwrap().to_string());
        move || {
            let mut bad = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let o = Command::new("ps").args(["-axww", "-o", "command"]).output();
                let t = String::from_utf8_lossy(&o.unwrap().stdout).into_owned();
                bad.extend(
                    t.lines()
                        .filter(|l| real.iter().any(|r| l.contains(r)))
                        .map(str::to_string),
                );
            }
            bad
        }
    });
    c.repair(json!({ "file": broken, "clip": clip }));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let bad = watcher.join().unwrap();
    assert!(bad.is_empty(), "the process list shows {:?}", bad[0]);
}

/// A second program run by the person must not show the folder either.
#[cfg(unix)]
#[test]
fn a_running_command_hides_the_output_folder() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    c.pair();
    c.end();
    // The log is longer than a pipe holds, so the program waits for its reader.
    let line = r#"{"n":1,"time":"t","to_agent":true,"connection":1,"text":""#;
    let long = format!("{line}{}\"}}\n", "x".repeat(400_000));
    std::fs::write(s.session().join("audit.jsonl"), long).unwrap();
    let mut log = s
        .command(&["agent", "log"])
        .arg(&s.out)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let o = Command::new("ps")
        .args(["-ww", "-o", "command", "-p", &log.id().to_string()])
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&o.stdout).into_owned();
    let _ = log.kill();
    let _ = log.wait();
    assert!(shown.contains("footagefix"), "{shown}");
    assert!(!shown.contains(s.out.to_str().unwrap()), "{shown}");
}

/// The time a repair took says something about the file. No tool may show the result before
/// the next full step.
#[test]
fn no_tool_shows_a_result_early() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    for _ in 0..3 {
        let args =
            json!({ "file": broken, "clip": clip, "check": "none", "method": "generic_scan" });
        let before = c.ok("compare_attempts", json!({ "file": broken }));
        let before = before["attempts"].as_array().unwrap().len();
        let job = c.ok("try_repair", args)["job"].clone();
        loop {
            // First the attempts, then the job: a result may not be there while it runs.
            let shown = c.ok("compare_attempts", json!({ "file": broken }));
            let state = c.ok("job_status", json!({ "job": job }));
            let shown = shown["attempts"].as_array().unwrap().len();
            if state["state"] == "finished" {
                break;
            }
            assert_eq!(
                shown, before,
                "a result was shown while its job runs: {state}"
            );
        }
    }
}

/// Small windows must not turn "in which twentieth" into a finer scale.
#[test]
fn a_window_does_not_sharpen_the_bands() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    c.repair(json!({
        "file": broken, "clip": clip, "method": "generic_scan", "check": "full",
        "skip_start_percent": 40, "skip_end_percent": 40
    }));
    let a = c.ok("compare_attempts", json!({ "file": broken }));
    let r = &a["attempts"][0]["result"];
    assert_eq!(r["outcome"], "repaired", "{r}");
    // A fifth of the file: 4 of 20 parts.
    let bands = r["bands"].as_array().unwrap().len();
    assert!(bands <= 4, "{bands} parts for a fifth of the file");
}

/// The person put another file in the place of an accepted result. The agent takes the result
/// back: the person's file stays.
#[test]
fn a_file_of_the_person_is_never_deleted() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    let a = c.repair(json!({ "file": broken, "clip": clip }));
    c.ok("accept", json!({ "attempt": a }));
    let result = s.out.join("SECRET_Wedding_repaired.MP4");
    assert!(result.is_file());
    std::fs::write(&result, b"edited by the person").unwrap();
    c.ok(
        "reject",
        json!({ "file": broken, "reason": "not_repairable" }),
    );
    assert_eq!(std::fs::read(&result).unwrap(), b"edited by the person");
}

/// A link in the output folder leads into the originals: nothing is written there.
#[cfg(unix)]
#[test]
fn a_link_in_the_output_folder_is_not_followed() {
    let Some(s) = small() else { return };
    let day = s.input.join("day1");
    std::fs::create_dir(&day).unwrap();
    std::fs::rename(s.input.join("SECRET_Wedding.MP4"), day.join("w.MP4")).unwrap();
    std::fs::create_dir(&s.out).unwrap();
    std::os::unix::fs::symlink(&day, s.out.join("day1")).unwrap();
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    let a = c.repair(json!({ "file": broken, "clip": clip }));
    let _ = c.call("accept", json!({ "attempt": a }));
    assert_eq!(std::fs::read_dir(&day).unwrap().count(), 1);
}

/// `forget` while the program runs would leave it working without a log.
#[test]
fn forget_waits_for_the_program_to_stop() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    c.pair();
    let forget = || {
        let o = s.command(&["agent", "forget"]).arg(&s.out).output();
        o.unwrap().status.success()
    };
    assert!(
        !forget(),
        "the session was deleted under the running program"
    );
    c.ok("session_info", json!({}));
    c.end();
    assert!(forget());
    assert!(!s.session().exists());
}

/// Without a log nothing is sent.
#[cfg(unix)]
#[test]
fn nothing_is_sent_without_a_log() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    c.pair();
    std::fs::remove_file(s.session().join("audit.jsonl")).unwrap();
    let before = c.seen();
    let _ = writeln!(c.to, r#"{{"jsonrpc":"2.0","id":99,"method":"ping"}}"#);
    std::thread::sleep(Duration::from_millis(500));
    let after = c.seen();
    assert!(
        !after[before.len()..].contains("\"id\":99"),
        "sent without a log"
    );
}

/// A link in the input folder can lead to a file in an open folder, which the check of the
/// folder's permissions does not see. Links are left out.
#[cfg(unix)]
#[test]
fn links_in_the_input_folder_are_left_out() {
    let Some(s) = small() else { return };
    let elsewhere = s.tmp.path().join("elsewhere.mp4");
    std::fs::copy(s.input.join("SECRET_Healthy.MP4"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, s.input.join("linked.MP4")).unwrap();
    let mut c = Client::new(s.start());
    assert_eq!(c.wait_until_read()["files"], 2);
}

/// The output folder is new: nobody else may look at the results in it.
#[cfg(unix)]
#[test]
fn a_new_output_folder_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let Some(s) = small() else { return };
    let c = Client::new(s.start());
    let mode = std::fs::metadata(&s.out).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    c.end();
}

/// Only tools: no resources, prompts, logging, completion or requests from the server.
#[test]
fn the_protocol_offers_only_tools() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let r = c.request(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25", "clientInfo": { "name": "t", "version": "1" },
            "capabilities": { "roots": { "listChanged": true }, "sampling": {}, "elicitation": {} }
        }),
    );
    assert_eq!(r["result"]["capabilities"], json!({ "tools": {} }));
    for m in [
        "resources/list",
        "resources/templates/list",
        "resources/read",
        "resources/subscribe",
        "prompts/list",
        "prompts/get",
        "completion/complete",
        "logging/setLevel",
        "tasks/list",
    ] {
        let r = c.request(
            m,
            json!({ "uri": "file:///", "name": "x", "level": "debug" }),
        );
        assert_eq!(r["error"]["code"], -32601, "{m}");
    }
    c.wait_until_read();
    // Everything that arrived is an answer.
    for l in c.end().lines().filter(|l| l.starts_with('{')) {
        let v: Value = serde_json::from_str(l).unwrap();
        assert!(v.get("method").is_none() && v.get("id").is_some(), "{l}");
    }
}

/// A link in the place of the session folder would send the names somewhere else.
#[cfg(unix)]
#[test]
fn a_session_folder_that_is_a_link_is_refused() {
    let Some(s) = small() else { return };
    let other = s.tmp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::create_dir(&s.out).unwrap();
    std::os::unix::fs::symlink(&other, s.session()).unwrap();
    let o = s.start().stdin(Stdio::null()).output().unwrap();
    assert!(!o.status.success());
    assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);
}

/// A file that could not be read is read at the next start, when the person has opened it.
#[cfg(unix)]
#[test]
fn an_unreadable_file_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let Some(s) = small() else { return };
    let mode = |m| {
        let p = s.input.join("SECRET_Wedding.MP4");
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    };
    mode(0o000);
    let mut c = Client::new(s.start());
    c.wait_until_read();
    assert_eq!(c.files(json!({ "verdict": "unreadable" })).len(), 1);
    c.end();
    mode(0o600);
    let mut c = Client::new(s.start());
    c.pair();
}

/// A program that was killed in the middle of an attempt does not give the attempt back, and
/// tells the same facts again. Reopening a file does not reset the count either.
#[test]
fn a_restart_gives_no_attempts_back() {
    let Some(s) = small() else { return };
    let start = || {
        let mut c = s.start();
        c.args(["--attempts", "2"]);
        c
    };
    let mut c = Client::new(start());
    let (broken, _) = c.pair();
    let first = c.ok("diagnose", json!({ "file": broken }));
    assert_eq!(first["attempts_left"], 2);
    let job = c.ok("try_repair", json!({ "file": broken }))["job"].clone();
    while c.ok("job_status", json!({ "job": job }))["state"] == "waiting" {}
    c.child.kill().unwrap();
    c.child.wait().unwrap();

    let mut c = Client::new(start());
    c.wait_until_read();
    let second = c.ok("diagnose", json!({ "file": broken }));
    assert_eq!(second["attempts_left"], 1);
    assert_eq!(second["facts"], first["facts"]);
    c.ok("resume_job", json!({ "job": job }));
    c.wait_for_job(&job);
    c.ok(
        "reject",
        json!({ "file": broken, "reason": "not_repairable" }),
    );
    c.ok("reopen", json!({ "file": broken }));
    assert_eq!(
        c.call("try_repair", json!({ "file": broken })),
        Err("no_attempts_left".into())
    );
}
