//! A saved session is not trusted, and a file is known by more than its name. Each test fails on
//! version 0.2.1.

use std::fs;

use super::*;

/// A folder with one file that is no video, and a finished session on it.
struct Saved {
    tmp: tempfile::TempDir,
    films: PathBuf,
    out: PathBuf,
}

const ORIGINAL: &[u8] = b"original bytes, not a video";

fn saved() -> Saved {
    let tmp = tempfile::tempdir().unwrap();
    let films = tmp.path().join("Films");
    fs::create_dir(&films).unwrap();
    fs::write(films.join("a.mp4"), ORIGINAL).unwrap();
    let s = Saved {
        out: tmp.path().join("out"),
        films,
        tmp,
    };
    let mut c = s.client(&[]);
    c.wait_until_read();
    c.end();
    fs::write(s.out.join("a_repaired.mp4"), b"a result").unwrap();
    s
}

impl Saved {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_footagefix"));
        c.args(args)
            .env("FOOTAGEFIX_AGENT_TMP", self.tmp.path())
            .current_dir(self.tmp.path());
        c
    }

    fn start(&self, extra: &[&str]) -> Command {
        let mut c = self.command(&["agent", "start"]);
        c.arg(&self.films).arg("--out").arg(&self.out).args(extra);
        c
    }

    fn client(&self, extra: &[&str]) -> Client {
        let mut c = self.start(&["--stdio"]);
        c.args(extra);
        Client::new(c)
    }

    fn folder(&self) -> PathBuf {
        self.out.join(".footagefix-agent")
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&fs::read(self.folder().join("session.json")).unwrap()).unwrap()
    }

    fn edit(&self, f: impl FnOnce(&mut Value)) {
        let mut v = self.json();
        f(&mut v);
        fs::write(self.folder().join("session.json"), v.to_string()).unwrap();
    }

    /// Starts and stops at once. Returns whether it started, and what it said.
    fn try_start(&self) -> (bool, String) {
        let mut c = self.start(&["--stdio"]);
        let o = c.stdin(Stdio::null()).output().unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stderr).into(),
        )
    }

    /// Starts with a socket, and returns the ticket.
    #[cfg(unix)]
    fn listen(&self) -> (Running, String, Receiver<String>) {
        let mut c = self.start(&[]);
        let mut p = Running(c.stdout(Stdio::piped()).spawn().unwrap());
        let lines = keep(p.0.stdout.take().unwrap(), Arc::default());
        loop {
            let l = lines.recv_timeout(Duration::from_secs(30)).unwrap();
            if let Some(at) = l.find("ffa1-") {
                return (p, l[at..].trim_end_matches('\'').to_string(), lines);
            }
        }
    }

    fn forget(&self) -> bool {
        let mut c = self.command(&["agent", "forget"]);
        c.arg(&self.out).output().unwrap().status.success()
    }

    fn names(&self) -> String {
        let mut c = self.command(&["agent", "names"]);
        let o = c.arg(&self.out).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    }

    fn one_id(&self) -> Value {
        let mut c = self.client(&[]);
        c.wait_until_read();
        let v = c.files(json!({}));
        assert_eq!(v.len(), 1, "{v:?}");
        c.end();
        v[0]["file"].clone()
    }
}

type Change = Box<dyn Fn(&mut Value)>;

/// The only file of a session.
fn file(v: &mut Value) -> &mut Value {
    let files = v["files"].as_object_mut().unwrap();
    files.values_mut().next().unwrap()
}

/// What a session names must have the form that the program itself writes.
#[test]
fn a_session_that_was_changed_is_refused() {
    let s = saved();
    let good = s.json();
    let elsewhere = s.tmp.path().join("elsewhere.mp4");
    fs::write(&elsewhere, b"outside").unwrap();
    let changes: Vec<(&str, Change)> = vec![
        ("quote", Box::new(|v| v["link_name"] = json!("x'; echo; '"))),
        (
            "path",
            Box::new(|v| v["link_name"] = json!("/footagefix-agent-bcdfghjkmn")),
        ),
        (
            "up",
            Box::new(|v| v["link_name"] = json!("../footagefix-agent-bcdfghjkmn")),
        ),
        ("key", Box::new(|v| v["key"] = json!("short"))),
        ("key text", Box::new(|v| v["key"] = json!("'".repeat(64)))),
        ("root", Box::new(|v| file(v)["root"] = json!(7))),
        (
            "outside",
            Box::new(move |v| file(v)["rel"] = json!(elsewhere)),
        ),
        ("above", Box::new(|v| file(v)["rel"] = json!("../a.mp4"))),
        (
            "result above",
            Box::new(|v| {
                file(v)["decision"] = json!({
                    "state": "accepted", "attempt": "a_bcdfghjkmn", "output": "../Films/a.mp4"
                })
            }),
        ),
        (
            "reason",
            Box::new(|v| file(v)["decision"] = json!({ "state": "rejected", "reason": "ANNA" })),
        ),
        ("limit", Box::new(|v| v["limit"] = json!(4_000_000_000u32))),
    ];
    for (name, change) in changes {
        s.edit(|v| {
            *v = good.clone();
            change(v);
        });
        let (started, said) = s.try_start();
        assert!(!started, "{name}: it started on a changed session");
        assert!(!said.contains("Films"), "{name}: {said}");
    }
    // The person sees why, and what to do.
    let o = s.start(&[]).output().unwrap();
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(said.contains("Your repaired files stay"), "{said}");
    assert!(o.stdout.is_empty(), "it printed commands");
    assert!(s.forget());
    assert_eq!(fs::read(s.films.join("a.mp4")).unwrap(), ORIGINAL);
    assert!(s.out.join("a_repaired.mp4").is_file());
}

/// Only a folder that this program made is deleted or gets other permissions.
#[cfg(unix)]
#[test]
fn a_folder_that_a_session_names_stays() {
    use std::os::unix::fs::PermissionsExt;
    let s = saved();
    // Also one whose name has the right form.
    for name in ["Victim", "footagefix-agent-bcdfghjkmn"] {
        for private in [false, true] {
            let name = if private {
                format!("{name}-p")
            } else {
                name.into()
            };
            let victim = s.tmp.path().join(name);
            fs::create_dir_all(victim.join("deep")).unwrap();
            fs::write(victim.join("deep/precious"), b"x").unwrap();
            fs::set_permissions(&victim, fs::Permissions::from_mode(0o700)).unwrap();
            let there = |when: &str| {
                assert!(victim.join("deep/precious").is_file(), "deleted {when}");
                let mode = fs::metadata(&victim).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700, "opened {when}");
            };
            let before = fs::read(s.folder().join("session.json")).unwrap();
            let name = victim.file_name().unwrap().to_str().unwrap();
            for value in [name, victim.to_str().unwrap()] {
                s.edit(|v| v[if private { "private_dir" } else { "link_name" }] = json!(value));
                let mut p = Running(s.start(&[]).stdout(Stdio::null()).spawn().unwrap());
                std::thread::sleep(Duration::from_millis(400));
                there("at start");
                let _ = p.0.kill();
                drop(p);
                s.try_start();
                there("at the end of start --stdio");
                assert!(s.forget());
                there("by forget");
                fs::create_dir(s.folder()).unwrap();
                fs::write(s.folder().join("session.json"), &before).unwrap();
            }
        }
    }
}

/// A link in the session folder leads to an original. Nothing is written through it.
#[cfg(unix)]
#[test]
fn links_in_the_session_folder_are_not_followed() {
    let original = |s: &Saved| s.films.join("a.mp4");
    for name in ["session.json.new", "audit.jsonl", "lock"] {
        for hard in [false, true] {
            let s = saved();
            let at = s.folder().join(name);
            let _ = fs::remove_file(&at);
            if hard {
                fs::hard_link(original(&s), &at).unwrap();
            } else {
                std::os::unix::fs::symlink(original(&s), &at).unwrap();
            }
            let (started, _) = s.try_start();
            let now = fs::read(original(&s)).unwrap();
            assert_eq!(now, ORIGINAL, "{name}, hard link: {hard}");
            // A left-over part of a save is only in the way; the others must be the program's own.
            assert_eq!(started, name == "session.json.new", "{name}");
        }
    }
    // The saved session itself.
    let s = saved();
    let real = s.tmp.path().join("real.json");
    fs::rename(s.folder().join("session.json"), &real).unwrap();
    std::os::unix::fs::symlink(&real, s.folder().join("session.json")).unwrap();
    assert!(!s.try_start().0);
}

/// A link in the output folder leads to the originals, and a session says that one of them is an
/// accepted result. Taking it back must not move the original.
#[cfg(unix)]
#[test]
fn an_original_is_never_taken_back() {
    use std::os::unix::fs::MetadataExt;
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    let a = c.repair(json!({ "file": broken, "clip": clip }));
    c.ok("accept", json!({ "attempt": a }));
    c.end();
    let films = s.input.canonicalize().unwrap();
    std::os::unix::fs::symlink(&films, s.out.join("day")).unwrap();
    let original = films.join("SECRET_Wedding.MP4");
    let m = fs::metadata(&original).unwrap();
    let time = m.mtime() * 1_000_000_000 + m.mtime_nsec();
    let p = s.session().join("session.json");
    let mut v: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    for f in v["files"].as_object_mut().unwrap().values_mut() {
        if f["decision"]["state"] == "accepted" {
            f["decision"]["output"] = json!("day/SECRET_Wedding.MP4");
            f["decision"]["stamp"] = json!([m.len(), time]);
        }
    }
    fs::write(&p, v.to_string()).unwrap();
    let mut c = Client::new(s.start());
    c.wait_until_read();
    c.ok("reopen", json!({ "file": broken }));
    c.end();
    assert!(original.is_file(), "the original was moved");

    // A result outside the output folder.
    c = Client::new(s.start());
    c.wait_until_read();
    let a = c.repair(json!({ "file": broken, "clip": clip }));
    c.ok("accept", json!({ "attempt": a }));
    c.end();
    let text = fs::read_to_string(&p).unwrap();
    let up = text.replace("\"SECRET_Wedding_repaired_2.MP4\"", "\"../x.MP4\"");
    assert!(up != text);
    fs::write(&p, up).unwrap();
    let o = s.start().stdin(Stdio::null()).output().unwrap();
    assert!(!o.status.success(), "it started");
}

/// A session of version 0.2.1 can call a changed file repaired, so it does not go on. What it
/// made stays, and it can be deleted.
#[test]
fn a_session_of_an_earlier_version_is_refused() {
    let s = saved();
    s.edit(|v| v["version"] = json!(1));
    let (started, _) = s.try_start();
    assert!(!started);
    let o = s.start(&[]).output().unwrap();
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(said.contains("another version"), "{said}");
    assert!(s.forget());
    assert!(!s.folder().exists() && s.out.join("a_repaired.mp4").is_file());
    let left = fs::read_dir(s.tmp.path()).unwrap().flatten();
    let left: Vec<_> = left
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| n.starts_with("footagefix-agent-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Two camera cards, one after the other, with the same folder and the same names.
#[test]
fn a_second_card_is_not_the_first() {
    let Some(s) = small() else { return };
    let card = s.input.join("SECRET_Wedding.MP4");
    let mut c = Client::new(s.start());
    let (first, clip) = c.pair();
    let args = json!({ "file": first, "clip": clip });
    let a = c.repair(args.clone());
    let kept = c.repair(args);
    c.ok("accept", json!({ "attempt": a }));
    c.end();
    let result = s.out.join("SECRET_Wedding_repaired.MP4");
    let repaired = fs::read(&result).unwrap();

    // Another recording, also without an index.
    let first_card = s.tmp.path().join("first");
    fs::rename(&card, &first_card).unwrap();
    let source = s.tmp.path().join("second.mp4");
    assert!(make_clip(&source, "5"));
    let b = fs::read(&source).unwrap();
    fs::write(&card, &b[..find_box(&b, b"moov").0]).unwrap();
    // Before the next start, too, nobody is told that this file is repaired.
    let names = || {
        let o = s.command(&["agent", "names"]).arg(&s.out).output().unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    let (now, before) = {
        let n = names();
        let (a, b) = n.split_once("No longer in the folders").unwrap();
        (a.to_string(), b.to_string())
    };
    assert!(now.contains("SECRET_Wedding.MP4") && !now.contains("repaired"));
    assert!(before.contains("the earlier file was repaired"));
    let mut c = Client::new(s.start());
    let (second, clip) = c.pair();
    assert_ne!(first, second);
    let info = c.ok("session_info", json!({}));
    assert_eq!(
        (&info["files"], &info["open"], &info["accepted"]),
        (&json!(2), &json!(1), &json!(0)),
        "{info}"
    );
    let d = c.ok("compare_attempts", json!({ "file": second }));
    assert_eq!(d["attempts"], json!([]));
    // Nothing of the first card can be given to the second one, and nothing can be taken back.
    for (tool, args) in [
        ("accept", json!({ "attempt": kept })),
        ("accept", json!({ "attempt": a })),
        ("diagnose", json!({ "file": first })),
        ("reopen", json!({ "file": first })),
        ("try_repair", json!({ "file": first })),
    ] {
        assert_eq!(c.call(tool, args), Err("unknown_id".into()), "{tool}");
    }
    let done = c.ok("accept_best", json!({ "min_score": 0 }));
    assert_eq!(done["accepted"], 0);
    // The second card gets its own result, beside the first one.
    let a2 = c.repair(json!({ "file": second, "clip": clip }));
    c.ok("accept", json!({ "attempt": a2 }));
    c.end();
    assert_eq!(fs::read(&result).unwrap(), repaired);
    assert!(s.out.join("SECRET_Wedding_repaired_2.MP4").is_file());

    // The person sees which result is of the file that is there now.
    let names = names();
    let (now, before) = names.split_once("No longer in the folders").unwrap();
    assert!(now.contains("repaired: ") && now.contains("_repaired_2.MP4"));
    assert!(!now.contains("_repaired.MP4"), "{names}");
    assert!(before.contains("the earlier file was repaired"), "{names}");

    // The first card again: its own id and its own result.
    fs::rename(&first_card, &card).unwrap();
    let mut c = Client::new(s.start());
    c.wait_until_read();
    let f = c.files(json!({ "verdict": "missing_index" }));
    assert_eq!((f.len(), &f[0]["file"]), (1, &first));
    assert_eq!(f[0]["state"], "accepted");
    c.end();
}

/// The card is changed while the program runs.
#[test]
fn a_card_changed_under_a_running_session() {
    let Some(s) = small() else { return };
    let card = s.input.join("SECRET_Wedding.MP4");
    let mut c = Client::new(s.start());
    let (first, clip) = c.pair();
    let a = c.repair(json!({ "file": first, "clip": clip }));
    let mut b = fs::read(&card).unwrap();
    let end = b.len() - 1000;
    b.truncate(end);
    fs::remove_file(&card).unwrap();
    fs::write(&card, b).unwrap();
    let r = c.call("accept", json!({ "attempt": a }));
    let refused = [Err("file_changed".into()), Err("unknown_id".into())];
    assert!(refused.contains(&r), "{r:?}");
    let end = Instant::now() + Duration::from_secs(30);
    let second = loop {
        let f = c.files(json!({ "verdict": "missing_index" }));
        if let Some(f) = f.iter().find(|f| f["file"] != first) {
            break f.clone();
        }
        assert!(Instant::now() < end, "the new file is not found: {f:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(
        (&second["state"], &second["attempts"]),
        (&json!("open"), &json!(0))
    );
    assert!(!s.out.join("SECRET_Wedding_repaired.MP4").exists());
    c.end();
}

/// The same name, size and time, but other contents; and the same file on a drive that was
/// connected again, which gives it another number.
#[test]
fn the_contents_tell_two_files_apart() {
    let s = saved();
    let first = s.one_id();
    let p = s.films.join("a.mp4");
    let time = fs::metadata(&p).unwrap().modified().unwrap();
    let put = |b: &[u8]| {
        let new = s.tmp.path().join("new");
        fs::write(&new, b).unwrap();
        let f = fs::File::options().write(true).open(&new).unwrap();
        f.set_modified(time).unwrap();
        drop(f);
        fs::rename(&new, &p).unwrap();
    };
    put(ORIGINAL);
    assert_eq!(s.one_id(), first, "the same file");
    let mut other = ORIGINAL.to_vec();
    other[3] ^= 1;
    put(&other);
    assert_ne!(s.one_id(), first, "another file");
}

/// Two cards of cameras that were started together: the same name, size, time and number on the
/// drive, but other contents.
#[test]
fn a_twin_on_another_card_is_a_new_file() {
    let Some(s) = small() else { return };
    let card = s.input.join("SECRET_Wedding.MP4");
    let mut c = Client::new(s.start());
    let (first, clip) = c.pair();
    let a = c.repair(json!({ "file": first, "clip": clip }));
    c.ok("accept", json!({ "attempt": a }));
    c.end();
    let mut b = fs::read(&card).unwrap();
    let middle = b.len() / 2;
    b[middle..].reverse();
    fs::write(&card, b).unwrap();
    // No file system here gives two files the same number, so the session gets the new one's.
    let p = s.session().join("session.json");
    let mut v: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    v["files"][first.as_str().unwrap()]["stamp"] = stamp(&card);
    fs::write(&p, v.to_string()).unwrap();
    let mut c = Client::new(s.start());
    c.wait_until_read();
    let info = c.ok("session_info", json!({}));
    assert_eq!((&info["files"], &info["accepted"]), (&json!(2), &json!(0)));
    assert!(c.files(json!({})).iter().all(|f| f["file"] != first));
    c.end();
    assert!(s.out.join("SECRET_Wedding_repaired.MP4").is_file());
}

/// How a session stores what the system says about a file.
fn stamp(p: &Path) -> Value {
    let m = fs::metadata(p).unwrap();
    let since = |t: std::time::SystemTime| {
        let d = t.duration_since(std::time::UNIX_EPOCH).unwrap();
        d.as_nanos() as u64
    };
    let modified = since(m.modified().unwrap());
    #[cfg(unix)]
    let (place, changed) = {
        use std::os::unix::fs::MetadataExt;
        let changed = m.ctime() * 1_000_000_000 + m.ctime_nsec();
        ((m.dev(), m.ino()), changed as u64)
    };
    #[cfg(not(unix))]
    let (place, changed) = ((0, 0), since(m.created().unwrap()));
    json!({ "size": m.len(), "modified": modified, "place": place, "changed": changed })
}

#[test]
fn a_file_that_is_gone_is_not_listed() {
    let s = saved();
    let first = s.one_id();
    fs::remove_file(s.films.join("a.mp4")).unwrap();
    fs::write(s.films.join("b.mp4"), b"the second card").unwrap();
    assert_ne!(s.one_id(), first);
    let names = s.names();
    let (now, before) = names.split_once("No longer in the folders").unwrap();
    assert!(now.contains("b.mp4") && !now.contains("a.mp4"), "{names}");
    assert!(before.contains("a.mp4"), "{names}");
}

/// Only the folders of this start take part, whatever an earlier start had.
#[test]
fn only_the_folders_of_this_start_are_used() {
    let s = saved();
    let healthy = |n: &str| {
        let d = s.tmp.path().join(n);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(format!("{n}.mp4")), n).unwrap();
        d.to_str().unwrap().to_string()
    };
    let (one, two) = (healthy("One"), healthy("Two"));
    for (extra, files, there) in [
        (vec!["--healthy", &one], 2, vec!["Films", "One"]),
        (vec!["--healthy", &two], 2, vec!["Films", "Two"]),
        (vec![], 1, vec!["Films"]),
    ] {
        let mut c = s.client(&extra);
        assert_eq!(c.wait_until_read()["files"], files, "{there:?}");
        assert_eq!(c.files(json!({})).len(), files);
        c.end();
        let v = s.json();
        let used = v["roots"].as_array().unwrap().iter();
        let used: Vec<_> = used
            .map(|r| Path::new(r["path"].as_str().unwrap()).file_name().unwrap())
            .collect();
        assert_eq!(used, there);
    }
}

/// An old ticket must not give a key that still opens something to whoever listens there now.
#[cfg(unix)]
#[test]
fn the_key_does_not_go_to_a_new_place() {
    let s = saved();
    let part = |t: &str| {
        let (key, path) = t.split_once('@').unwrap();
        (key[5..69].to_string(), PathBuf::from(path))
    };
    let (p, first, _) = s.listen();
    drop(p);
    let (key, socket) = part(&first);
    let folder = socket.parent().unwrap().to_path_buf();
    assert!(folder.is_dir());
    // The end of a session keeps the place taken, so an agent's settings stay valid.
    assert!(s.try_start().0);
    assert!(folder.is_dir(), "the end of start --stdio freed the place");
    let (p, again, _) = s.listen();
    drop(p);
    assert_eq!(again, first);

    // The system cleaned the temporary folder; then the place is free, or somebody has it.
    for taken in [false, true] {
        let (_, socket) = part(&{
            let (p, t, _) = s.listen();
            drop(p);
            t
        });
        let folder = socket.parent().unwrap();
        fs::remove_dir_all(folder).unwrap();
        if taken {
            fs::write(folder, b"").unwrap();
        }
        let (p, new, _) = s.listen();
        let (new_key, new_socket) = part(&new);
        assert_ne!(new_socket, socket);
        assert_ne!(new_key, key, "the old key opens the new place");
        // The new ticket works, and the old key does not.
        let connect = |t: &str| {
            let mut c = s.command(&["agent", "connect"]);
            c.env("FOOTAGEFIX_AGENT_TICKET", t).stdin(Stdio::null());
            c.output().unwrap().status.success()
        };
        assert!(connect(&new));
        assert!(!connect(&new.replace(&new_key, &key)));
        drop(p);
    }
    let last = part(&{
        let (p, t, _) = s.listen();
        drop(p);
        t
    });
    assert!(s.forget());
    assert!(!last.1.parent().unwrap().exists(), "forget leaves nothing");
}

/// The person sees when an agent is gone, and how the others are protected.
#[cfg(unix)]
#[test]
fn the_end_of_a_connection_is_shown() {
    let s = saved();
    let (_p, ticket, lines) = s.listen();
    let connect = || {
        let mut c = s.command(&["agent", "connect"]);
        c.env("FOOTAGEFIX_AGENT_TICKET", &ticket);
        Client::new(c)
    };
    let (a, b) = (connect(), connect());
    let wait_for = |what: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if let Ok(l) = lines.recv_timeout(Duration::from_millis(200))
                && l.contains(what)
            {
                return;
            }
        }
        panic!("not shown: {what}");
    };
    a.end();
    wait_for("still connected");
    wait_for("NO BOUNDARY");
    b.end();
    wait_for("No agent is connected now");
}

/// A crash or a full disk left half a line in the log.
#[test]
fn half_a_line_hides_nothing_in_the_log() {
    let s = saved();
    let p = s.folder().join("audit.jsonl");
    let mut text = fs::read(&p).unwrap();
    let before = text.iter().filter(|b| **b == b'\n').count();
    text.extend(b"{\"n\":1,\"time\":\"\xff");
    fs::write(&p, text).unwrap();
    let mut c = s.client(&[]);
    c.wait_until_read();
    c.end();
    let o = s.command(&["agent", "log"]).arg(&s.out).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    let shown = String::from_utf8(o.stdout).unwrap();
    let mark = format!("{}  this line of the log is damaged", before + 1);
    assert!(shown.contains(&mark), "{shown}");
    let after = shown.split_once(&mark).unwrap().1;
    assert!(after.contains("session_info"), "{after}");
}
