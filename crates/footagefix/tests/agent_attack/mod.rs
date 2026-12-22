//! Attacks on agent mode, on files that ffmpeg makes at test time.
//!
//! Each test tries one way to get more than the design allows, or to make the program harm the
//! person's files. The client and the marker files are in `agent.rs`.

// Some tests, and what only they use, are for macOS and Linux.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::*;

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
        let mut c = Command::new(env!("CARGO_BIN_EXE_footagefix"));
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
    let there: Vec<_> = std::fs::read_dir(socket.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(there, [socket]);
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
