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
        let mut c = Command::new(PROGRAM);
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
        self.listen_with(self.start(&[]))
    }

    #[cfg(unix)]
    fn listen_with(&self, mut c: Command) -> (Running, String, Receiver<String>) {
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
            "folder with ..",
            Box::new(|v| {
                let p = v["roots"][0]["path"].as_str().unwrap();
                v["roots"][0]["path"] = json!(format!("{p}/../Films"));
            }),
        ),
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

#[cfg(unix)]
impl Saved {
    fn connects(&self, ticket: &str) -> bool {
        let mut c = self.command(&["agent", "connect"]);
        c.env("FOOTAGEFIX_AGENT_TICKET", ticket);
        c.stdin(Stdio::null()).output().unwrap().status.success()
    }
}

/// The folder of the socket that a ticket names.
#[cfg(unix)]
fn place(ticket: &str) -> &Path {
    let socket = Path::new(ticket.split_once('@').unwrap().1);
    socket.parent().unwrap()
}

/// The place of a session stays, whatever another session does, while a broker runs and after it
/// was killed. The session's own `forget` frees it.
#[cfg(unix)]
#[test]
fn the_place_of_a_session_stays() {
    let s = saved();
    let (p, ticket, _) = s.listen();
    let mut p = Some(p);
    let other = s.tmp.path().join("other");
    for running in [true, false] {
        for start in [true, false] {
            // With another mark, none (as version 0.3.0), and a copy of the session's own.
            for mark in [
                json!("b".repeat(64)),
                Value::Null,
                s.json()["socket_mark"].clone(),
            ] {
                if !running && mark == s.json()["socket_mark"] {
                    continue;
                }
                let mut v = s.json();
                v["private_dir"] = Value::Null;
                v["private_mark"] = Value::Null;
                v["socket_mark"] = mark;
                let at = other.join(".footagefix-agent");
                let _ = fs::remove_dir_all(&other);
                fs::create_dir_all(&at).unwrap();
                fs::write(at.join("session.json"), v.to_string()).unwrap();
                let mut c = if start {
                    let mut c = s.command(&["agent", "start", "--stdio"]);
                    c.arg(&s.films).arg("--out");
                    c
                } else {
                    s.command(&["agent", "forget"])
                };
                let o = c.arg(&other).stdin(Stdio::null()).output().unwrap();
                assert!(o.status.success(), "{o:?}");
                assert!(
                    place(&ticket).is_dir(),
                    "running: {running}, start: {start}"
                );
                assert_eq!(s.connects(&ticket), running, "start: {start}");
            }
        }
        // Killed, so the socket's file is still there.
        drop(p.take());
        assert!(place(&ticket).join("s").symlink_metadata().is_ok());
    }
    let (p, again, _) = s.listen();
    drop(p);
    assert_eq!(again, ticket);
    assert!(s.forget());
    assert!(!place(&ticket).exists());
}

/// Another program holds the lock of the socket's folder. The person hears that the folder stays,
/// and the next `forget` deletes it when the lock is gone.
#[cfg(unix)]
#[test]
fn forget_says_what_stays_and_deletes_it_later() {
    let s = saved();
    let (p, first, _) = s.listen();
    drop(p);
    let held = fs::File::open(place(&first)).unwrap();
    held.try_lock().unwrap();
    // The start uses a new place and keeps the old one in mind.
    let (p, second, _) = s.listen();
    drop(p);
    assert_ne!(place(&first), place(&second));
    let forget = || {
        let mut c = s.command(&["agent", "forget"]);
        let o = c.arg(&s.out).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    };
    for _ in 0..2 {
        let said = forget();
        assert!(said.contains(place(&first).to_str().unwrap()), "{said}");
        assert!(said.contains("run this command again"), "{said}");
        assert!(place(&first).is_dir() && !place(&second).exists());
        // Nothing of the session is left but the note.
        let left = fs::read_dir(s.folder()).unwrap().flatten();
        let mut left: Vec<_> = left.map(|e| e.file_name()).collect();
        left.sort();
        assert_eq!(left, ["left.json", "lock"]);
    }
    drop(held);
    assert!(!forget().contains("still uses"));
    assert!(!s.folder().exists());
    assert_eq!(ours_in(s.tmp.path()), Vec::<PathBuf>::new());
}

/// `forget` says only what it saw itself. The note of the folders that stay can come from another
/// computer, and its text is not shown.
#[cfg(unix)]
#[test]
fn forget_shows_no_text_of_a_saved_file() {
    let s = saved();
    let (mark, name) = ("b".repeat(64), "footagefix-agent-bcdfghjkmn");
    let folder = |dir: String| json!({ "private_dir": dir, "private_mark": mark });
    let mut all: Vec<_> = (0..30)
        .map(|n| folder(format!("/x/\u{1b}[31mANNA{n}\nerror: ANNA")))
        .collect();
    all.push(folder(format!("/ANNA/{name}-p")));
    all.push(json!({ "link_name": "ANNA", "socket_mark": mark }));
    // One that is there and in use, below a folder with a strange name.
    let there = s
        .tmp
        .path()
        .join("\u{1b}[31mANNA")
        .join(format!("{name}-p"));
    fs::create_dir_all(&there).unwrap();
    fs::write(there.join("mark"), &mark).unwrap();
    let held = fs::File::open(there.join("mark")).unwrap();
    held.try_lock().unwrap();
    all.push(folder(there.to_str().unwrap().into()));
    let forget = || {
        let mut c = s.command(&["agent", "forget"]);
        let o = c.arg(&s.out).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    };
    fs::write(s.folder().join("left.json"), json!(all).to_string()).unwrap();
    let said = forget();
    assert!(
        !said.contains("ANNA") && !said.contains('\u{1b}'),
        "{said:?}"
    );
    assert_eq!(said.matches(name).count(), 1, "{said}");
    drop(held);
    let said = forget();
    assert!(!said.contains(name) && !there.exists(), "{said}");
    assert!(!s.folder().exists());
}

/// Something else put a file into the socket's folder of a stopped session. That is not a program
/// that uses the folder.
#[cfg(unix)]
#[test]
fn a_stray_file_does_not_keep_the_socket_folder() {
    let s = saved();
    let (p, ticket, _) = s.listen();
    drop(p);
    let stray = place(&ticket).join("stray");
    fs::write(&stray, b"x").unwrap();
    let (p, again, _) = s.listen();
    drop(p);
    assert_eq!(again, ticket);
    assert!(!stray.exists());
    fs::write(&stray, b"x").unwrap();
    let mut c = s.command(&["agent", "forget"]);
    let o = c.arg(&s.out).output().unwrap();
    let said = String::from_utf8(o.stdout).unwrap();
    assert!(!said.contains("still uses"), "{said}");
    assert!(!place(&ticket).exists() && !s.folder().exists());
}

/// A session of version 0.3.0 gets a new place at its first start, or is deleted. Its old folder,
/// with the socket of a run that has ended, goes too.
#[cfg(unix)]
#[test]
fn the_old_place_of_an_earlier_version_goes() {
    for start in [true, false] {
        let s = saved();
        let (p, ticket, _) = s.listen();
        drop(p);
        // As version 0.3.0 leaves it.
        fs::remove_file(place(&ticket).join("mark")).unwrap();
        s.edit(|v| v["socket_mark"] = Value::Null);
        assert!(if start { s.try_start().0 } else { s.forget() });
        assert!(!place(&ticket).exists(), "start: {start}");
    }
}

/// The private folder of a killed run cannot be deleted at the next start. It is not lost: a later
/// one deletes it.
#[cfg(unix)]
#[test]
fn an_old_private_folder_is_not_lost() {
    use std::os::unix::fs::PermissionsExt;
    for by_start in [true, false] {
        let s = saved();
        let (p, _, _) = s.listen();
        let old = PathBuf::from(s.json()["private_dir"].as_str().unwrap());
        drop(p);
        let stuck = old.join("stuck");
        fs::create_dir(&stuck).unwrap();
        fs::write(stuck.join("sound"), b"x").unwrap();
        let mode = |m| fs::set_permissions(&stuck, fs::Permissions::from_mode(m)).unwrap();
        mode(0o500);
        assert!(s.try_start().0 && s.try_start().0);
        assert!(
            stuck.join("sound").is_file(),
            "this user can delete anything"
        );
        mode(0o700);
        assert!(if by_start {
            s.try_start().0
        } else {
            s.forget()
        });
        assert!(!old.exists(), "by a start: {by_start}");
    }
}

/// Ctrl-C, the end of the client or of the login session, and a closed terminal window.
#[cfg(unix)]
#[test]
fn a_signal_ends_the_program_as_usual() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    unsafe extern "C" {
        #[link_name = "signal"]
        fn signal_reaction(signal: i32, reaction: usize) -> usize;
    }
    let private = |t: &Path| {
        let all = ours_in(t).into_iter();
        all.filter(|p| p.to_string_lossy().ends_with("-p")).count()
    };
    let end = |p: &mut Child, signal: &str| {
        let id = p.id().to_string();
        let kill = Command::new("kill").args([signal, &id]).status();
        assert!(kill.unwrap().success());
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(x) = p.try_wait().unwrap() {
                return x.signal();
            }
            assert!(Instant::now() < end, "{signal}: it still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let s = saved();
    let mut tickets = std::collections::BTreeSet::new();
    for (signal, n) in [("-INT", 2), ("-TERM", 15), ("-HUP", 1)] {
        let mut start = s.start(&[]);
        // A script that runs these tests in the background makes them ignore Ctrl-C.
        // SAFETY: `signal` is safe between fork and exec. 0 is the usual reaction.
        unsafe {
            start.pre_exec(|| {
                signal_reaction(2, 0);
                Ok(())
            })
        };
        let (mut p, ticket, _) = s.listen_with(start);
        assert_eq!(private(s.tmp.path()), 1);
        assert_eq!(end(&mut p.0, signal), Some(n));
        assert_eq!(private(s.tmp.path()), 0, "{signal}");
        tickets.insert(ticket);
    }
    assert_eq!(tickets.len(), 1);

    // While a repair runs: the job can go on in the next run.
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    let args = json!({ "file": broken, "clip": clip });
    let job = c.ok("try_repair", args)["job"].clone();
    until(&mut c, "job_status", json!({ "job": job }), |v| {
        v["state"] == "running"
    });
    assert_eq!(end(&mut c.child, "-TERM"), Some(15));
    assert_eq!(private(s.tmp.path()), 0);
    let state = &s.json()["jobs"][job.as_str().unwrap()]["items"][0]["state"];
    assert_ne!(state, "running");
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

impl Small {
    /// More files without an index, with the same length.
    fn add_broken(&self, name: &str) {
        fs::copy(self.input.join("SECRET_Wedding.MP4"), self.input.join(name)).unwrap();
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&fs::read(self.session().join("session.json")).unwrap()).unwrap()
    }

    /// The folders in the temporary folder that belong to sessions.
    fn left(&self) -> Vec<PathBuf> {
        ours_in(self.tmp.path())
    }
}

fn ours_in(tmp: &Path) -> Vec<PathBuf> {
    let list = fs::read_dir(tmp).unwrap().flatten();
    list.filter(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("footagefix-agent-")
    })
    .map(|e| e.path())
    .collect()
}

/// Asks until `good` accepts the answer.
fn until(c: &mut Client, tool: &str, args: Value, good: impl Fn(&Value) -> bool) -> Value {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let v = c.ok(tool, args.clone());
        if good(&v) {
            return v;
        }
        assert!(Instant::now() < end, "{tool}: {v}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Somebody sets the permissions of the original again while it is repaired. That changes only
/// the system's record of the file, so the result is kept.
#[cfg(unix)]
#[test]
fn a_harmless_change_does_not_cost_a_result() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    let args = json!({ "file": broken, "clip": clip });
    let job = c.ok("try_repair", args)["job"].clone();
    until(&mut c, "job_status", json!({ "job": job }), |v| {
        v["state"] == "running"
    });
    let p = s.input.join("SECRET_Wedding.MP4");
    let before = stamp(&p);
    fs::set_permissions(&p, fs::metadata(&p).unwrap().permissions()).unwrap();
    assert_ne!(stamp(&p), before);
    let done = c.wait_for_job(&job);
    assert_eq!(done["items"][0]["state"], "done", "{done}");
    let a = done["items"][0]["attempt"].clone();
    c.ok("accept", json!({ "attempt": a }));
    c.end();
}

/// The drive is pulled out while a batch runs, and put in again. No attempt is lost, and the
/// batch goes on by itself.
#[cfg(unix)]
#[test]
fn a_batch_goes_on_when_the_drive_is_back() {
    let Some(s) = small() else { return };
    s.add_broken("SECRET_Second.MP4");
    let mut c = Client::new(s.start());
    c.wait_until_read();
    let job = c.ok("batch_repair", json!({}))["job"].clone();
    let status = json!({ "job": job });
    until(&mut c, "job_status", status.clone(), |v| {
        v["state"] == "running"
    });
    let away = s.tmp.path().join("away");
    fs::rename(&s.input, &away).unwrap();
    let all = |state: &'static str| {
        move |v: &Value| {
            let items = v["items"].as_array().unwrap();
            items.iter().all(|i| i["state"] == state)
        }
    };
    until(&mut c, "job_status", status.clone(), all("file_missing"));
    let start = Instant::now();
    let args = json!({ "job": job, "wait_seconds": 20 });
    assert_eq!(c.ok("job_status", args)["finished"], 0);
    assert!(start.elapsed() < Duration::from_secs(10), "it waited");
    assert_eq!(s.json()["attempts"], json!({}));

    fs::rename(&away, &s.input).unwrap();
    until(&mut c, "job_status", status, all("done"));
    for f in c.files(json!({ "verdict": "missing_index" })) {
        assert_eq!((&f["state"], &f["attempts"]), (&json!("open"), &json!(1)));
    }
    c.end();
}

/// The drive is pulled out while the finished video is tested. The original was read to the end
/// before that, so the result is kept.
#[cfg(unix)]
#[test]
fn a_finished_video_stays_when_the_drive_goes() {
    let Some(s) = small() else { return };
    let long = s.tmp.path().join("long.mp4");
    // Minutes of video, so that the test of the result lasts longer than a step of the progress.
    let clip = s.input.join("SECRET_Healthy.MP4");
    let clip = clip.to_str().unwrap();
    let args = ["-stream_loop", "99", "-i", clip, "-map", "0", "-c", "copy"];
    assert!(ffmpeg(&args, &long));
    let b = fs::read(&long).unwrap();
    let card = s.input.join("SECRET_Wedding.MP4");
    fs::write(&card, &b[..find_box(&b, b"moov").0]).unwrap();
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    let args = json!({ "file": broken, "clip": clip });
    let job = c.ok("try_repair", args)["job"].clone();
    // 60 percent is shown a moment before the method has finished. Above it, the video is tested.
    let v = until(&mut c, "job_status", json!({ "job": job }), |v| {
        v["state"] == "finished" || v["progress_percent"].as_u64().is_some_and(|p| p > 60)
    });
    assert_eq!(v["state"], "running", "this computer is too fast: {v}");
    let away = s.tmp.path().join("away");
    fs::rename(&s.input, &away).unwrap();
    let done = c.wait_for_job(&job);
    let item = &done["items"][0];
    assert_eq!(
        (&item["state"], &item["outcome"]),
        (&json!("done"), &json!("repaired"))
    );
    let video = s.session().join("attempts");
    let video = video.join(format!("{}.mp4", item["attempt"].as_str().unwrap()));
    assert!(video.is_file());

    fs::rename(&away, &s.input).unwrap();
    until(&mut c, "session_info", json!({}), |v| v["files"] == 2);
    c.ok("accept", json!({ "attempt": item["attempt"] }));
    c.end();
}

/// The client goes away while a repair runs. The program lets the repair stop before it ends, so its
/// scratch files are gone and the job can go on in the next run.
#[test]
fn the_end_of_input_waits_for_the_running_repair() {
    let Some(s) = small() else { return };
    let mut c = Client::new(s.start());
    let (broken, clip) = c.pair();
    let args = json!({ "file": broken, "clip": clip });
    let job = c.ok("try_repair", args)["job"].clone();
    until(&mut c, "job_status", json!({ "job": job }), |v| {
        v["state"] == "running"
    });
    c.end();
    let state = &s.json()["jobs"][job.as_str().unwrap()]["items"][0]["state"];
    assert_ne!(state, "running", "the program ended first");
    let private = |p: &PathBuf| p.to_string_lossy().ends_with("-p");
    assert!(!s.left().iter().any(private), "{:?}", s.left());
}

/// `forget` knows the private folder also after the output folder got another name.
#[cfg(unix)]
#[test]
fn forget_after_the_output_folder_was_renamed() {
    let Some(mut s) = small() else { return };
    let mut start = s.command(&["agent", "start"]);
    start.arg(&s.input).arg("--out").arg(&s.out);
    let mut p = Running(start.stdout(Stdio::piped()).spawn().unwrap());
    let lines = keep(p.0.stdout.take().unwrap(), Arc::default());
    while !lines
        .recv_timeout(Duration::from_secs(30))
        .unwrap()
        .contains("ffa1-")
    {}
    assert_eq!(s.left().len(), 2);

    // A copy of the output folder is another session: to delete it takes nothing from this one.
    let copy = s.tmp.path().join("copy");
    fs::create_dir_all(copy.join(".footagefix-agent")).unwrap();
    for f in ["session.json", "lock"] {
        fs::copy(s.session().join(f), copy.join(".footagefix-agent").join(f)).unwrap();
    }
    let forget = |s: &Small, out: &Path| {
        let mut c = s.command(&["agent", "forget"]);
        c.arg(out).output().unwrap().status.success()
    };
    let before = s.left();
    assert!(forget(&s, &copy));
    assert_eq!(s.left(), before);
    assert!(before.iter().all(|d| fs::read_dir(d).unwrap().count() > 0));

    // Killed, so nothing was tidied up.
    p.0.kill().unwrap();
    p.0.wait().unwrap();
    let new = s.tmp.path().join("renamed");
    fs::rename(&s.out, &new).unwrap();
    s.out = new;
    assert!(forget(&s, &s.out));
    assert_eq!(s.left(), Vec::<PathBuf>::new());
}

/// A session can come from another computer. `names` does not open just any folder that it names,
/// and does not say that a file is repaired when it did not look.
#[cfg(unix)]
#[test]
fn names_does_not_open_any_folder() {
    let s = saved();
    s.edit(|v| file(v)["decision"] = json!({ "state": "rejected", "reason": "not_repairable" }));
    let there = s.tmp.path().canonicalize().unwrap();
    let films = there.join("Films");
    std::os::unix::fs::symlink(&films, there.join("link")).unwrap();
    fs::write(films.join("other.mp4"), b"another file").unwrap();
    assert!(s.names().contains("other.mp4"));
    let before = fs::read(s.folder().join("session.json")).unwrap();
    for root in [
        Path::new("/"),
        &there,
        &there.join("link"),
        Path::new("/dev"),
    ] {
        s.edit(|v| v["roots"][0]["path"] = json!(root));
        let start = Instant::now();
        let names = s.names();
        assert!(names.contains("not checked"), "{root:?}: {names}");
        assert!(
            !names.contains("closed") && !names.contains("other.mp4"),
            "{names}"
        );
        assert!(start.elapsed() < Duration::from_secs(10));
        fs::write(s.folder().join("session.json"), &before).unwrap();
    }
}

/// `names` saves nothing, so an id that it made up means nothing to the agent.
#[test]
fn names_shows_no_id_that_nobody_knows() {
    let s = saved();
    fs::write(s.films.join("b.mp4"), b"a new file").unwrap();
    let names = s.names();
    let line = names.lines().find(|l| l.contains("b.mp4")).unwrap();
    assert!(line.starts_with("new, no id yet"), "{names}");
    assert_eq!(names, s.names());
    let known = names.lines().find(|l| l.contains("a.mp4")).unwrap();
    assert!(known.starts_with("f_"), "{names}");
}

/// A file is copied into the folder. It does not hold up the others, leaves no trace of its
/// unfinished states, and is read when it is complete.
#[test]
fn a_file_that_is_being_copied_can_wait() {
    let s = saved();
    let mut g = fs::File::create(s.films.join("grow.mp4")).unwrap();
    let mut write = move || {
        g.write_all(&[7; 1 << 16]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    };
    write();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let copy = std::thread::spawn({
        let stop = stop.clone();
        move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                write();
            }
        }
    });
    let mut c = s.client(&[]);
    c.wait_until_read();
    // More than one look into the folders.
    let end = Instant::now() + Duration::from_secs(12);
    let (mut quiet, mut all) = (0, 0);
    while Instant::now() < end {
        all += 1;
        quiet += u32::from(c.ok("session_info", json!({}))["reading_files"] == false);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        quiet * 2 > all,
        "reading_files was false {quiet} of {all} times"
    );
    let gone = s.json()["gone"].as_object().unwrap().len();
    assert!(gone <= 1, "{gone} earlier files");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    copy.join().unwrap();
    until(&mut c, "session_info", json!({}), |v| v["files_read"] == 2);
    c.end();
}

/// Another video takes the place of the healthy clip of a job. The job ends, and the next one
/// starts.
#[test]
fn a_job_ends_when_its_healthy_clip_is_replaced() {
    let Some(s) = small() else { return };
    s.add_broken("SECRET_Second.MP4");
    let other = s.tmp.path().join("other.mp4");
    assert!(make_clip(&other, "3"));
    let mut c = Client::new(s.start());
    c.wait_until_read();
    let clip = c.files(json!({ "can_lend_settings": true }))[0]["file"].clone();
    let args = json!({ "settings": "clip", "clip": clip });
    let job = c.ok("batch_repair", args)["job"].clone();
    until(&mut c, "job_status", json!({ "job": job }), |v| {
        v["state"] == "running"
    });
    fs::copy(&other, s.input.join("SECRET_Healthy.MP4")).unwrap();
    let v = until(&mut c, "job_status", json!({ "job": job }), |v| {
        v["state"] == "finished"
    });
    assert_eq!(v["items"][1]["state"], "skipped", "{v}");
    let next = c.ok("batch_repair", json!({ "settings": "built_in" }))["job"].clone();
    c.wait_for_job(&next);
    c.end();
}

/// A link in the folder can lead to a server. `names` does not follow it, not even to see what is
/// there. Whoever follows a link changes the time of its last use.
#[cfg(unix)]
#[test]
fn names_follows_no_link_to_a_file() {
    use std::os::unix::fs::MetadataExt;
    let s = saved();
    let target = s.tmp.path().join("target.mp4");
    fs::write(&target, b"x").unwrap();
    let link = |p: PathBuf| {
        std::os::unix::fs::symlink(&target, &p).unwrap();
        p
    };
    let used = |p: &Path| {
        let m = fs::symlink_metadata(p).unwrap();
        (m.atime(), m.atime_nsec())
    };
    let (control, planted) = (
        link(s.tmp.path().join("control.mp4")),
        link(s.films.join("clip.mp4")),
    );
    let before = (used(&control), used(&planted));
    std::thread::sleep(Duration::from_millis(50));
    assert!(control.is_file());
    if used(&control) == before.0 {
        eprintln!("this drive does not note the last use of a link; skipping");
        return;
    }
    let names = s.names();
    assert!(
        names.contains("a.mp4") && !names.contains("clip.mp4"),
        "{names}"
    );
    assert_eq!(used(&planted), before.1, "the link was followed");
}

/// A job names a healthy clip in a folder that the next start does not have. That file cannot
/// come back by itself, so the job ends.
#[test]
fn a_job_ends_without_the_folder_of_its_clip() {
    let Some(s) = small() else { return };
    let folder = s.tmp.path().join("Healthy");
    fs::create_dir(&folder).unwrap();
    let clip = folder.join("clip.mp4");
    fs::rename(s.input.join("SECRET_Healthy.MP4"), clip).unwrap();
    s.add_broken("SECRET_Second.MP4");
    let mut start = s.start();
    let mut c = Client::new({
        start.arg("--healthy").arg(&folder);
        start
    });
    c.wait_until_read();
    let clip = c.files(json!({ "can_lend_settings": true }))[0]["file"].clone();
    let args = json!({ "settings": "clip", "clip": clip });
    let job = c.ok("batch_repair", args)["job"].clone();
    c.ok("cancel_job", json!({ "job": job }));
    c.end();
    let mut c = Client::new(s.start());
    c.wait_until_read();
    c.ok("resume_job", json!({ "job": job }));
    let v = c.wait_for_job(&job);
    assert_eq!(v["items"][1]["state"], "skipped", "{v}");
    c.end();
}

/// The session folder is a link. `names` says so, and does not look where it goes.
#[cfg(unix)]
#[test]
fn names_follows_no_link_to_a_session() {
    use std::os::unix::fs::MetadataExt;
    let s = saved();
    let real = s.tmp.path().join("real");
    fs::rename(s.folder(), &real).unwrap();
    let control = s.tmp.path().join("control");
    for p in [&control, &s.folder()] {
        std::os::unix::fs::symlink(&real, p).unwrap();
    }
    let used = |p: &Path| {
        let m = fs::symlink_metadata(p).unwrap();
        (m.atime(), m.atime_nsec())
    };
    let before = (used(&control), used(&s.folder()));
    std::thread::sleep(Duration::from_millis(50));
    assert!(control.is_dir());
    let notes = used(&control) != before.0;
    let mut c = s.command(&["agent", "names"]);
    assert!(!c.arg(&s.out).output().unwrap().status.success());
    // Some drives do not note the last use of a link.
    assert!(
        !notes || used(&s.folder()) == before.1,
        "the link was followed"
    );
}
