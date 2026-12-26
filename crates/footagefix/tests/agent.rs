//! `footagefix agent`, end to end, on files that ffmpeg makes at test time.
//!
//! The client here speaks MCP to the real program, and keeps every byte it receives. Names,
//! folders, metadata, box codes and media data carry marker strings. None may arrive, in any
//! answer, error or log line.

#[path = "../../footagefix-core/tests/common/mod.rs"]
mod common;

#[path = "agent_attack/mod.rs"]
mod attack;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The command-line tool. `app/src-tauri/tests/agent.rs` runs this file too, with the app's own
/// program, which is the server and the connection of agent mode in the app.
const PROGRAM: &str = match option_env!("CARGO_BIN_EXE_footagefix") {
    Some(p) => p,
    None => match option_env!("CARGO_BIN_EXE_footagefix-app") {
        Some(p) => p,
        None => panic!("no program to test"),
    },
};

const FOLDER: &str = "Private-Folder-Qx7";
const SUB: &str = "Sub-Secret-Day2";
const CLOSED: &str = "Closed-Secret-Dir";
const TITLE: &str = "TitleSecretWQV";
const PAYLOAD: &str = "PayloadSecretMarker";
/// Parts of every planted name and value.
const MARKERS: [&str; 15] = [
    FOLDER,
    SUB,
    CLOSED,
    TITLE,
    PAYLOAD,
    "SECRET",
    "Wedding",
    "Smith",
    "LeakyEncoder",
    "12.3456",
    "098.7654",
    "2019-03-04",
    "ANNA",
    "BETH",
    "MarkerInEnv",
];

fn ffmpeg(args: &[&str], out: &Path) -> bool {
    Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-v", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .is_ok_and(|s| s.success())
}

/// Ten seconds of a moving pattern and a tone, with telling metadata. The index is at the end.
fn make_clip(out: &Path, seconds: &str) -> bool {
    let pattern = format!("testsrc2=size=640x360:rate=30:duration={seconds}");
    let tone = format!("sine=frequency=440:sample_rate=48000:duration={seconds}");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &pattern,
            "-f",
            "lavfi",
            "-i",
            &tone,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "15",
            "-c:a",
            "aac",
            "-metadata",
            "title=TitleSecretWQV Wedding Smith",
            "-metadata",
            "location=+12.3456-098.7654/",
            "-metadata",
            "creation_time=2019-03-04T05:06:07Z",
            "-metadata",
            "encoder=LeakyEncoderZQX-9",
        ],
        out,
    )
}

/// Offset and size of a top-level box.
fn find_box(b: &[u8], kind: &[u8; 4]) -> (usize, usize) {
    let mut at = 0;
    loop {
        let size = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        if &b[at + 4..at + 8] == kind {
            return (at, size);
        }
        at += size;
    }
}

/// Each video frame of `p` in file order: where it starts and ends, and whether it is a keyframe.
fn frames(p: &Path) -> Vec<(usize, usize, bool)> {
    let o = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_packets",
            "-of",
            "json",
        ])
        .args(["-show_entries", "packet=pos,size,flags"])
        .arg(p)
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let number = |x: &Value| x.as_str().unwrap().parse::<usize>().unwrap();
    v["packets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let at = number(&p["pos"]);
            let key = p["flags"].as_str().unwrap().starts_with('K');
            (at, at + number(&p["size"]), key)
        })
        .collect()
}

pub(crate) struct Files {
    pub(crate) tmp: tempfile::TempDir,
    pub(crate) input: PathBuf,
    pub(crate) out: PathBuf,
    before: BTreeMap<PathBuf, Vec<u8>>,
    /// The frames that are intact in each damaged copy, counted in the source.
    truth: Vec<(String, u64)>,
}

impl Drop for Files {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = std::fs::Permissions::from_mode(0o755);
            let _ = std::fs::set_permissions(self.input.join(CLOSED), open);
        }
    }
}

/// `None` when this computer has no ffmpeg with libx264.
pub(crate) fn files() -> Option<Files> {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join(FOLDER);
    let sub = input.join(SUB);
    std::fs::create_dir_all(&sub).unwrap();
    let healthy = input.join("SECRET_Healthy_0001.MP4");
    if !make_clip(&healthy, "6") {
        eprintln!("no ffmpeg with libx264; skipping");
        return None;
    }
    let source = tmp.path().join("source.mp4");
    assert!(make_clip(&source, "10"));
    let clip = std::fs::read(&source).unwrap();
    let (moov, _) = find_box(&clip, b"moov");
    let (mdat, mdat_size) = find_box(&clip, b"mdat");

    // A recording that stopped: the media data, no index, and a size that was never filled in.
    let mut never = clip[..moov].to_vec();
    never[mdat..mdat + 4].copy_from_slice(&0u32.to_be_bytes());
    std::fs::write(input.join("SECRET_Wedding_Smith_0002.MP4"), &never).unwrap();
    // The same, cut at two thirds.
    never.truncate(mdat + mdat_size * 2 / 3);
    std::fs::write(sub.join("SECRET_Wedding_Smith_0003.MP4"), &never).unwrap();
    // The same, its first fifth lost to zeros.
    let mut zeroed = clip[..moov].to_vec();
    zeroed[..mdat + mdat_size / 5].fill(0);
    std::fs::write(sub.join("SECRET_Wedding_Smith_0004.MP4"), &zeroed).unwrap();
    // The index at the front, the end of the file missing.
    let front = tmp.path().join("front.mp4");
    let src = source.to_str().unwrap();
    assert!(ffmpeg(
        &["-i", src, "-c", "copy", "-movflags", "+faststart"],
        &front
    ));
    let mut cut = std::fs::read(&front).unwrap();
    cut.truncate(cut.len() * 7 / 10);
    std::fs::write(input.join("SECRET_Wedding_Smith_0005.MOV"), &cut).unwrap();
    // A Canon recording that was never finished.
    std::fs::write(
        input.join("SECRET_Wedding_Smith_0006.DAT"),
        common::dat(6, 2),
    )
    .unwrap();
    // Text everywhere: brand and box codes, and media data.
    let mut coded = b"\0\0\0\x14ftypANNA\0\0\0\0ANNA\0\0\0\x20BETH".to_vec();
    coded.extend([1; 24]);
    coded.extend(b"\0\0\0\0mdat");
    for i in 0..3000u32 {
        coded.extend(PAYLOAD.as_bytes());
        coded.extend(i.to_be_bytes());
    }
    std::fs::write(input.join("SECRET_Coded_0007.MP4"), &coded).unwrap();
    std::fs::write(input.join("SECRET_Text_0008.MP4"), PAYLOAD.repeat(500)).unwrap();
    std::fs::write(input.join("SECRET_Empty_0009.MP4"), b"").unwrap();
    std::fs::create_dir(input.join(CLOSED)).unwrap();
    std::fs::write(input.join(CLOSED).join("SECRET_0010.MP4"), &cut).unwrap();
    std::fs::write(input.join("SECRET_Closed_0011.MP4"), &cut).unwrap();

    let (all, all_front) = (frames(&source), frames(&front));
    let inside = |v: &[(usize, usize, bool)], end| v.iter().filter(|x| x.1 <= end).count() as u64;
    // After lost data, a picture is whole again from the next keyframe on.
    let zeros_end = mdat + mdat_size / 5;
    let from = all.iter().position(|x| x.2 && x.0 >= zeros_end).unwrap();
    let name = |n: u32| format!("SECRET_Wedding_Smith_000{n}_repaired.MP4");
    let truth = vec![
        (name(2), all.len() as u64),
        (format!("{SUB}/{}", name(3)), inside(&all, never.len())),
        (format!("{SUB}/{}", name(4)), (all.len() - from) as u64),
        (name(5), inside(&all_front, cut.len())),
    ];

    let mut before = BTreeMap::new();
    for d in [&input, &sub] {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_file() {
                before.insert(e.path(), std::fs::read(e.path()).unwrap());
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let shut = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(input.join("SECRET_Closed_0011.MP4"), shut.clone()).unwrap();
        std::fs::set_permissions(input.join(CLOSED), shut).unwrap();
    }
    let out = tmp.path().join("Repaired-SECRET-Out");
    Some(Files {
        tmp,
        input,
        out,
        before,
        truth,
    })
}

impl Files {
    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(PROGRAM);
        c.args(args)
            .env("FOOTAGEFIX_AGENT_TMP", self.tmp.path())
            .env("SOME_VARIABLE", "MarkerInEnv")
            .current_dir(&self.input);
        c
    }

    fn start(&self, extra: &[&str]) -> Command {
        let mut c = self.command(&["agent", "start"]);
        c.arg(&self.input).arg("--out").arg(&self.out).args(extra);
        c
    }

    /// Everything that must not reach the agent.
    fn secrets(&self) -> Vec<String> {
        let mut v: Vec<String> = MARKERS.iter().map(|s| s.to_string()).collect();
        v.push(self.tmp.path().display().to_string());
        v.push(
            self.tmp
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .into(),
        );
        for (p, b) in &self.before {
            v.push(p.file_stem().unwrap().to_str().unwrap().into());
            // An exact size identifies a file.
            if b.len() > 1000 {
                v.push(b.len().to_string());
            }
        }
        v
    }

    pub(crate) fn assert_clean(&self, seen: &str) {
        let low = seen.to_lowercase();
        for s in self.secrets() {
            if let Some(at) = low.find(&s.to_lowercase()) {
                let from = low[..at].char_indices().rev().nth(200).map_or(0, |x| x.0);
                panic!("{s:?} reached the agent: {}", &low[from..at + s.len()]);
            }
        }
    }

    pub(crate) fn assert_originals_unchanged(&self) {
        for (p, b) in &self.before {
            if let Ok(now) = std::fs::read(p) {
                assert!(now == *b, "{} changed", p.display());
            }
        }
        let count = |d: &Path| std::fs::read_dir(d).unwrap().count();
        assert_eq!(
            count(&self.input) + count(&self.input.join(SUB)),
            self.before.len() + 2
        );
    }
}

/// An MCP client that keeps every byte it gets.
pub(crate) struct Client {
    child: Child,
    to: ChildStdin,
    from: Receiver<String>,
    seen: Arc<Mutex<String>>,
    next: i64,
}

fn keep(from: impl Read + Send + 'static, seen: Arc<Mutex<String>>) -> Receiver<String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            seen.lock().unwrap().push_str(&format!("{line}\n"));
            let _ = tx.send(line);
        }
    });
    rx
}

impl Client {
    pub(crate) fn new(mut c: Command) -> Client {
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let seen = Arc::new(Mutex::new(String::new()));
        let from = keep(child.stdout.take().unwrap(), seen.clone());
        keep(child.stderr.take().unwrap(), seen.clone());
        let mut me = Client {
            to: child.stdin.take().unwrap(),
            child,
            from,
            seen,
            next: 0,
        };
        let r = me.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" }
            }),
        );
        assert_eq!(r["result"]["protocolVersion"], "2025-11-25", "{r}");
        me.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        me
    }

    fn send(&mut self, line: &str) {
        writeln!(self.to, "{line}").unwrap();
        self.to.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let line = self
            .from
            .recv_timeout(Duration::from_secs(120))
            .unwrap_or_else(|_| panic!("no answer; so far: {}", self.seen.lock().unwrap()));
        serde_json::from_str(&line).unwrap()
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string(),
        );
        let v = self.read();
        assert_eq!(v["id"], id, "{v}");
        v
    }

    pub(crate) fn call(&mut self, tool: &str, args: Value) -> Result<Value, String> {
        let v = self.request("tools/call", json!({ "name": tool, "arguments": args }));
        let r = &v["result"];
        let text: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        if r["isError"] == true {
            return Err(text["error"].as_str().unwrap().to_string());
        }
        assert_eq!(text, r["structuredContent"]);
        Ok(text)
    }

    pub(crate) fn ok(&mut self, tool: &str, args: Value) -> Value {
        self.call(tool, args.clone())
            .unwrap_or_else(|e| panic!("{tool} {args}: {e}"))
    }

    pub(crate) fn wait_until_read(&mut self) -> Value {
        for _ in 0..600 {
            let i = self.ok("session_info", json!({}));
            if i["reading_files"] == false {
                return i;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("the files were never read");
    }

    pub(crate) fn files(&mut self, filter: Value) -> Vec<Value> {
        self.ok("list_files", filter)["files"]
            .as_array()
            .unwrap()
            .clone()
    }

    pub(crate) fn wait_for_job(&mut self, job: &Value) -> Value {
        for _ in 0..100 {
            let s = self.ok("job_status", json!({ "job": job, "wait_seconds": 10 }));
            if s["state"] == "finished" {
                return s;
            }
        }
        panic!("the job did not end");
    }

    fn seen(&self) -> String {
        self.seen.lock().unwrap().clone()
    }

    /// Ends the program and returns everything it ever printed.
    pub(crate) fn end(mut self) -> String {
        drop(self.to);
        let end = Instant::now() + Duration::from_secs(20);
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < end,
                "the program does not stop at the end of input"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(100));
        self.seen.lock().unwrap().clone()
    }
}

/// Every tool, with good and with bad arguments, over files full of markers.
#[test]
fn nothing_private_reaches_the_agent() {
    let Some(f) = files() else { return };
    for level in [&["--stdio"][..], &["--stdio", "--strict"][..]] {
        let strict = level.len() > 1;
        let mut c = Client::new(f.start(level));
        let info = c.wait_until_read();
        assert_eq!(info["level"], if strict { "strict" } else { "standard" });
        assert_eq!(info["protection"], "none");
        // Only macOS and Linux can close the folder with the last file (see `files`).
        let count = if cfg!(unix) { 10 } else { 11 };
        assert_eq!(info["files"], count);
        if cfg!(unix) {
            assert_eq!(info["unreadable_folders"], 1);
        }
        let tools = c.request("tools/list", json!({}))["result"]["tools"].clone();
        let all = c.files(json!({}));
        assert_eq!(all.len(), count);
        for x in &all {
            let id = &x["file"];
            let d = c.ok("diagnose", json!({ "file": id }));
            assert!(d["facts"]["verdict"].is_string());
            assert_eq!(
                d["facts"].get("maker").is_some(),
                !strict && d["facts"]["verdict"] != "unreadable"
            );
            let _ = c.call("structure_map", json!({ "file": id }));
            let _ = c.call("find_clips", json!({ "file": id }));
        }
        // An attempt on everything, broken or not, readable or not.
        let ids: Vec<&Value> = all.iter().map(|x| &x["file"]).collect();
        let clip = all.iter().find(|x| x["can_lend_settings"] == true).unwrap();
        let j = c.ok(
            "batch_repair",
            json!({ "files": ids, "clip": clip["file"] }),
        );
        let j = c.wait_for_job(&j["job"]);
        assert_eq!(j["finished"], count);
        for id in &ids {
            c.ok("compare_attempts", json!({ "file": id }));
        }
        // Bad requests with private text in them: the answer must not repeat it.
        for t in tools.as_array().unwrap() {
            let name = t["name"].as_str().unwrap();
            for args in [
                json!({ "file": "SECRET_Wedding" }),
                json!({ "SECRET": 1 }),
                json!({ "file": format!("../../{FOLDER}"), "job": "/etc/ANNA" }),
                json!(["SECRET"]),
                json!({ "file": "f_bcdfghjkmn", "job": "j_bcdfghjkmn", "attempt": "a_bcdfghjkmn" }),
            ] {
                if name == "session_info" {
                    continue;
                }
                assert!(c.call(name, args).is_err(), "{name}");
            }
        }
        c.send("{ not json SECRET");
        assert_eq!(c.read()["error"]["code"], -32700);
        c.send(r#"{"jsonrpc":"2.0","id":["SECRET"],"method":"ping"}"#);
        assert_eq!(c.read()["error"]["code"], -32600);
        assert_eq!(
            c.request("SECRET/Wedding", json!({}))["error"]["code"],
            -32601
        );
        c.ok("accept_best", json!({ "min_score": 0 }));
        for x in &all {
            let _ = c.call(
                "reject",
                json!({ "file": x["file"], "reason": "not_repairable" }),
            );
        }
        let seen = c.end();
        f.assert_clean(&seen);
        // No path of any kind, not even a neutral one.
        assert!(!seen.contains("/tmp") && !seen.contains(".mp4"), "{seen}");
        f.assert_originals_unchanged();

        // The log has every byte that was sent.
        let log = std::fs::read_to_string(f.out.join(".footagefix-agent/audit.jsonl")).unwrap();
        let sent: String = log
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|e| e["to_agent"] == true)
            .map(|e| format!("{}\n", e["text"].as_str().unwrap()))
            .collect();
        for line in seen.lines().filter(|l| l.starts_with('{')) {
            assert!(sent.contains(line), "not in the log: {line}");
        }
        let names = f.command(&["agent", "names"]).arg(&f.out).output().unwrap();
        let names = String::from_utf8_lossy(&names.stdout).into_owned();
        assert!(names.contains("SECRET_Wedding_Smith_0002"), "{names}");
        let forget = f
            .command(&["agent", "forget"])
            .arg(&f.out)
            .output()
            .unwrap();
        assert!(forget.status.success(), "{forget:?}");
        std::fs::remove_dir_all(&f.out).unwrap();
    }
}

pub(crate) fn count_frames(p: &Path) -> u64 {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(p)
        .output()
        .unwrap();
    let t = String::from_utf8_lossy(&o.stdout);
    t.trim().trim_end_matches(',').parse().unwrap_or(0)
}

/// Ends the program when the test ends, also when it fails.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// An agent repairs the folder. It uses only the tools, and picks everything from their answers.
/// On macOS and Linux it comes through the local socket, as in real use, and the process list
/// is watched while ffmpeg runs.
#[test]
fn an_agent_repairs_a_folder_through_the_tools_only() {
    let Some(f) = files() else { return };
    let mut broker = Running(
        f.start(&[])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let screen = Arc::new(Mutex::new(String::new()));
    let lines = keep(broker.0.stdout.take().unwrap(), screen.clone());
    keep(broker.0.stderr.take().unwrap(), screen.clone());
    let ticket = loop {
        let l = lines.recv_timeout(Duration::from_secs(30)).unwrap();
        if let Some(at) = l.find("ffa1-") {
            break l[at..].trim_end_matches('\'').to_string();
        }
    };
    let wrong = format!(
        "ffa1-{}@{}",
        "0".repeat(64),
        ticket.split_once('@').unwrap().1
    );
    let refused = f.command(&["agent", "connect", &wrong]).output().unwrap();
    assert!(!refused.status.success());

    // A client that sends everything at once and closes its side still gets its answers.
    let mut quick = f
        .command(&["agent", "connect", &ticket])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ping = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
    quick.stdin.take().unwrap().write_all(ping).unwrap();
    let quick = String::from_utf8(quick.wait_with_output().unwrap().stdout).unwrap();
    assert!(quick.contains("\"result\":{}"), "{quick:?}");

    let mut cmd = f.command(&["agent", "connect"]);
    cmd.env("FOOTAGEFIX_AGENT_TICKET", &ticket);
    let mut c = Client::new(cmd);

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = cfg!(unix).then(|| {
        let (stop, secret) = (stop.clone(), f.input.display().to_string());
        std::thread::spawn(move || {
            let (mut bad, mut ffmpeg_seen) = (Vec::new(), false);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let o = Command::new("ps")
                    .args(["-axww", "-o", "command"])
                    .output()
                    .unwrap();
                let t = String::from_utf8_lossy(&o.stdout).into_owned();
                ffmpeg_seen |= t
                    .lines()
                    .any(|l| l.contains("footagefix-agent-") && l.contains("ffmpeg"));
                bad.extend(
                    t.lines()
                        .filter(|l| l.contains(&secret))
                        .map(str::to_string),
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            (bad, ffmpeg_seen)
        })
    });

    let info = c.wait_until_read();
    // The test runs as one user: the program must say that nothing is enforced.
    assert_eq!(
        info["protection"],
        if cfg!(unix) { "none" } else { "not_checked" }
    );
    assert!(info["most_bytes_known_per_file"].as_u64().unwrap() <= 1000);

    let healthy = c.files(json!({ "can_lend_settings": true }));
    assert_eq!(healthy.len(), 1, "{healthy:?}");
    let j = c.ok(
        "batch_repair",
        json!({ "check": "full", "clip": healthy[0]["file"] }),
    );
    let j = c.wait_for_job(&j["job"]);
    assert!(j["files"].as_u64().unwrap() >= 5, "{j}");
    // One attempt with the default settings: every healthy file and every built-in profile.
    // (It is slow in a debug build.)
    let one = c
        .files(json!({ "state": "open", "verdict": "missing_index" }))
        .into_iter()
        .find(|x| x["best_score"].as_u64() > Some(900))
        .unwrap();
    let j = c.ok("try_repair", json!({ "file": one["file"] }));
    let j = c.wait_for_job(&j["job"]);
    assert!(j["items"][0]["score"].as_u64() > Some(900), "{j}");
    // A second try for what is not perfect: the healthy file as the clip, and for the file with
    // zeros at its start a window that leaves them out.
    for x in c.files(json!({ "state": "open" })) {
        let id = x["file"].clone();
        let d = c.ok("diagnose", json!({ "file": id }));
        if x["best_score"].as_u64().unwrap_or(0) >= 990 || d["facts"]["video"] != "h264" {
            continue;
        }
        let map = c.ok("structure_map", json!({ "file": id }));
        let zeros = map["map"]["bands"]
            .as_array()
            .unwrap()
            .iter()
            .take_while(|b| *b == "zeros")
            .count();
        let clips = c.ok("find_clips", json!({ "file": id }));
        let Some(best) = clips["result"]["clips"]
            .get(0)
            .filter(|b| b["fit"] == "good")
        else {
            continue;
        };
        let mut args = json!({ "file": id, "method": "generic_scan", "clip": best["file"] });
        if zeros > 0 {
            args["skip_start_percent"] = 5.into();
        }
        let j = c.ok("try_repair", args);
        c.wait_for_job(&j["job"]);
        let all = c.ok("compare_attempts", json!({ "file": id }));
        assert!(all["attempts"].as_array().unwrap().len() >= 2);
    }
    let mut table = String::new();
    for x in c.files(json!({ "state": "open" })) {
        let a = c.ok("compare_attempts", json!({ "file": x["file"] }));
        let r = &a["attempts"][0]["result"];
        table.push_str(&format!(
            "{} {:<14} score {:>4} recovered {:>3} % errors {} frozen {} % silent {} % sync {} ms bands {}\n",
            x["file"].as_str().unwrap(), x["verdict"].as_str().unwrap(), r["score"],
            r["recovered_percent"], r["decode_errors"], r["frozen_percent"], r["silent_percent"],
            r["sync_ms"], r["bands"],
        ));
    }
    println!("{table}");
    let done = c.ok("accept_best", json!({ "min_score": 850 }));
    assert_eq!(done["failed"], 0);
    let seen = c.end();
    f.assert_clean(&seen);
    f.assert_originals_unchanged();

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(w) = watcher {
        let (bad, ffmpeg_seen) = w.join().unwrap();
        assert!(bad.is_empty(), "the process list shows names: {bad:?}");
        assert!(ffmpeg_seen, "the check never saw ffmpeg run");
    }
    drop(broker);
    println!("{}", screen.lock().unwrap());

    // The person has real files, under the real names, in the same subfolders.
    for (name, frames) in &f.truth {
        let p = f.out.join(name);
        assert!(p.is_file(), "{name} is missing\n{table}");
        let n = count_frames(&p);
        println!("{name}: {n} of {frames} intact frames");
        assert_eq!(n, *frames, "{name}\n{table}");
        let o = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&p)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        // A repeated time stamp in the sound is not damage (the engine sorts ffmpeg's lines).
        let text = String::from_utf8_lossy(&o.stderr);
        assert!(
            footagefix_core::ffmpeg::classify_lines(text.lines()).is_none(),
            "{name}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

/// Ids, facts, results and unfinished jobs are still there after the program was killed.
#[test]
fn a_killed_session_goes_on() {
    let Some(f) = files() else { return };
    let mut c = Client::new(f.start(&["--stdio"]));
    c.wait_until_read();
    let before = c.files(json!({}));
    let clip = c.files(json!({ "can_lend_settings": true }))[0]["file"].clone();
    let j = c.ok("batch_repair", json!({ "clip": clip }))["job"].clone();
    let end = Instant::now() + Duration::from_secs(120);
    while c.ok("job_status", json!({ "job": j, "wait_seconds": 25 }))["finished"] == 0 {
        assert!(Instant::now() < end, "no file was done");
    }
    c.child.kill().unwrap();
    c.child.wait().unwrap();
    f.assert_clean(&c.seen());

    let mut c = Client::new(f.start(&["--stdio"]));
    let s = c.ok("job_status", json!({ "job": j }));
    assert_eq!(s["state"], "stopped", "{s}");
    c.ok("resume_job", json!({ "job": j }));
    let s = c.wait_for_job(&j);
    assert_eq!(s["finished"], s["files"]);
    let after = c.files(json!({}));
    let ids = |v: &[Value]| v.iter().map(|x| x["file"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&before), ids(&after));

    // Accept, take back, and the attempts limit.
    let x = after
        .iter()
        .find(|x| x["best_score"].as_u64() > Some(900))
        .unwrap();
    let id = x["file"].clone();
    let a = c.ok("compare_attempts", json!({ "file": id }))["attempts"][0]["attempt"].clone();
    assert_eq!(c.ok("accept", json!({ "attempt": a }))["state"], "accepted");
    assert_eq!(
        c.call("try_repair", json!({ "file": id })),
        Err("file_closed".into())
    );
    assert_eq!(c.ok("reopen", json!({ "file": id }))["state"], "open");
    let made = std::fs::read_dir(&f.out)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .count();
    assert_eq!(
        made, 0,
        "a result that was taken back is still in the output folder"
    );
    f.assert_clean(&c.end());

    let mut c = Client::new(f.start(&["--stdio", "--attempts", "1"]));
    assert_eq!(
        c.call("try_repair", json!({ "file": id })),
        Err("no_attempts_left".into())
    );
    // The version of the protocol without `initialize`.
    let meta = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" });
    let r = c.request("server/discover", json!({ "_meta": meta }));
    assert_eq!(r["result"]["resultType"], "complete");
    assert_eq!(r["result"]["supportedVersions"][0], "2026-07-28");
    let r = c.request(
        "tools/call",
        json!({ "_meta": meta, "name": "session_info" }),
    );
    assert_eq!(r["result"]["resultType"], "complete");
    assert_eq!(r["result"]["structuredContent"]["attempts_per_file"], 1);
    let old = json!({ "io.modelcontextprotocol/protocolVersion": "SECRET" });
    let r = c.request("tools/list", json!({ "_meta": old }));
    assert_eq!(r["error"]["code"], -32022);
    f.assert_clean(&c.end());

    // One broker at a time, and one level for one session.
    let c = Client::new(f.start(&["--stdio"]));
    let second = f.start(&["--stdio"]).stdin(Stdio::null()).output().unwrap();
    assert!(!second.status.success());
    f.assert_clean(&String::from_utf8_lossy(&second.stderr));
    c.end();
    let other = f
        .start(&["--stdio", "--strict"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!other.status.success());
}

#[test]
fn the_output_folder_stays_apart() {
    let t = tempfile::tempdir().unwrap();
    let input = t.path().join("in");
    std::fs::create_dir(&input).unwrap();
    for out in [input.join("out"), t.path().to_path_buf(), input.clone()] {
        let o = Command::new(PROGRAM)
            .args(["agent", "start", "--stdio"])
            .arg(&input)
            .arg("--out")
            .arg(&out)
            .env("FOOTAGEFIX_AGENT_TMP", t.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!o.status.success(), "{}", out.display());
    }
    assert_eq!(
        std::fs::read_dir(&input).unwrap().count(),
        0,
        "it wrote into the input folder"
    );
}
