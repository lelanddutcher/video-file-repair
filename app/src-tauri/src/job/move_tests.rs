//! Tests of "Move damaged files" ([`moving`]): on real files in temporary folders, and one whole job
//! with real threads on videos made with ffmpeg.

use std::process::Command;

use footagefix_core::moved::{self, RECORD};
use job_protocol::{MoveAsk, MoveKind};

use super::*;

const USUAL: [MoveKind; 4] = [
    MoveKind::Repaired,
    MoveKind::Partly,
    MoveKind::Failed,
    MoveKind::Empty,
];

fn ask(kinds: &[MoveKind]) -> MoveAsk {
    MoveAsk {
        kinds: kinds.to_vec(),
        ..MoveAsk::default()
    }
}

/// A job over files that are on disk, without worker threads.
struct Shoot {
    tmp: tempfile::TempDir,
    h: JobHandle,
}

impl Shoot {
    fn new() -> Shoot {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Shoot");
        std::fs::create_dir(&root).unwrap();
        let job = Job {
            walked: true,
            ran: true,
            roots: vec![root],
            ..Job::default()
        };
        let dir = tmp.path().join("app data");
        let h = JobHandle(Arc::new(Shared {
            job: Mutex::new(job),
            work: Condvar::new(),
            channel: Mutex::new(None),
            dir,
            settings_file: PathBuf::new(),
            fallback: PathBuf::new(),
            promised: Mutex::new(HashSet::new()),
            shutdown: AtomicBool::new(false),
            busy: AtomicUsize::new(0),
            os_hook: Mutex::new(None),
            diag_delay_ms: AtomicU64::new(0),
        }));
        Shoot { tmp, h }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    /// Adds `Shoot/<rel>` with some bytes and a status.
    fn add(&self, rel: &str, status: Status, bytes: &str) -> FileId {
        let path = self.at("Shoot").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let folder = walk::folder_label(&self.at("Shoot"), &path);
        let mut j = self.h.lock();
        let id = j.add_file(path, folder, false).unwrap();
        j.set_status(id, status);
        j.diag_q.clear();
        id
    }

    /// The same, with its repaired file beside it.
    fn repaired(&self, rel: &str, status: Status) -> FileId {
        let id = self.add(rel, status, &format!("broken {rel}"));
        let mut j = self.h.lock();
        let f = j.files.get_mut(&id).unwrap();
        let stem = f.path.file_stem().unwrap().to_string_lossy();
        let out = f.path.with_file_name(format!("{stem}_repaired.mp4"));
        std::fs::write(&out, "good again").unwrap();
        f.output = Some(out);
        id
    }

    /// Every file below the temporary folder with its bytes, except the job's own.
    fn tree(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut stack = vec![self.tmp.path().to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                let rel = p.strip_prefix(self.tmp.path()).unwrap();
                let rel = rel.to_string_lossy().replace('\\', "/");
                if rel == "app data" {
                    continue;
                }
                if p.is_dir() {
                    stack.push(p);
                    out.insert(format!("{rel}/"), String::new());
                } else {
                    out.insert(rel, std::fs::read_to_string(&p).unwrap());
                }
            }
        }
        out
    }

    fn path(&self, id: FileId) -> PathBuf {
        self.h.lock().files[&id].path.clone()
    }
}

#[test]
fn damaged_files_go_beside_the_folder_and_come_back_exactly() {
    let s = Shoot::new();
    let good = s.add("a/GOOD.MP4", Status::Healthy, "good");
    let full = s.repaired("a/R.MP4", Status::Recovered);
    let part = s.repaired("a/P.MP4", Status::Partly);
    let failed = s.add("b/F.MP4", Status::Failed, "lost");
    let empty = s.add("b/E.MP4", Status::Empty, "");
    let raw = s.add("b/U.BRAW", Status::Unsupported, "maybe fine");
    let open = s.add("b/O.MP4", Status::NeedsClip, "later");
    let unread = s.add("b/N.MP4", Status::Unread, "asleep");
    let image = s.add("card.img", Status::Unsupported, "a card");
    // Somebody has a file with that name there already.
    std::fs::create_dir_all(s.at("Shoot_damaged/b")).unwrap();
    std::fs::write(s.at("Shoot_damaged/b/F.MP4"), "another one").unwrap();
    let before = s.tree();

    let plan = s.h.move_plan(&ask(&USUAL));
    let groups: Vec<(MoveKind, u32)> = plan.groups.iter().map(|g| (g.kind, g.files)).collect();
    assert_eq!(
        groups,
        [
            (MoveKind::Repaired, 1),
            (MoveKind::Partly, 1),
            (MoveKind::Failed, 1),
            (MoveKind::Empty, 1),
            (MoveKind::Open, 1),
            (MoveKind::Unsupported, 1),
        ]
    );
    assert_eq!((plan.files, plan.copies, plan.problem), (4, 0, None));
    assert_eq!(plan.folders, [s.at("Shoot_damaged").display().to_string()]);
    assert_eq!(s.tree(), before, "a plan moves nothing");

    let r = s.h.move_files(&ask(&USUAL)).unwrap();
    assert_eq!((r.moved, r.stayed.len()), (4, 0), "{r:?}");
    let now = s.tree();
    let there = |rel: &str| now.get(rel).map(String::as_str);
    assert_eq!(there("Shoot_damaged/a/R.MP4"), Some("broken a/R.MP4"));
    assert_eq!(there("Shoot_damaged/a/P.MP4"), Some("broken a/P.MP4"));
    assert_eq!(there("Shoot_damaged/b/F.MP4"), Some("another one"));
    assert_eq!(there("Shoot_damaged/b/F-2.MP4"), Some("lost"));
    assert_eq!(there("Shoot_damaged/b/E.MP4"), Some(""));
    for stays in [
        "a/GOOD.MP4",
        "a/R_repaired.mp4",
        "b/U.BRAW",
        "b/O.MP4",
        "b/N.MP4",
        "card.img",
    ] {
        let k = format!("Shoot/{stays}");
        assert_eq!(now.get(&k), before.get(&k), "{stays}");
    }
    assert!(there("Shoot/a/R.MP4").is_none() && there("Shoot/b/F.MP4").is_none());
    // The job knows the new places, and says so.
    assert_eq!(s.path(failed), s.at("Shoot_damaged/b/F-2.MP4"));
    let d = s.h.detail(failed).unwrap();
    assert_eq!(d.path, s.path(failed).display().to_string());
    // As paths: on Windows `/` and `\` are the same.
    let from = d.moved_from.map(PathBuf::from);
    assert_eq!(from, Some(s.at("Shoot/b/F.MP4")));
    assert!(d.actions.iter().any(|a| a.action == moving::PUT_BACK));
    {
        let j = s.h.lock();
        assert_eq!(j.view().moved_to, plan.folders);
        for id in [full, part, failed, empty] {
            assert!(j.files[&id].row.moved);
        }
        for id in [good, raw, open, unread, image] {
            assert!(!j.files[&id].row.moved);
        }
    }
    assert_eq!(s.h.moved_files().len(), 4);
    // Nothing is left to move, and what moved does not move again.
    let again = s.h.move_plan(&ask(&USUAL));
    assert_eq!((again.files, again.moved), (0, 4));

    let r = s.h.put_back(None).unwrap();
    assert_eq!((r.moved, r.stayed.len()), (4, 0), "{r:?}");
    assert_eq!(
        s.tree(),
        before,
        "every file is back, and nothing else is there"
    );
    assert_eq!(s.path(failed), s.at("Shoot/b/F.MP4"));
    let j = s.h.lock();
    assert!(j.view().moved_to.is_empty());
    assert!(j.files.values().all(|f| !f.row.moved));
    assert_eq!(j.files[&failed].row.name, "F.MP4");
}

/// Files as they are, read by the real diagnosis: only what is damaged for sure is chosen when the
/// window opens, and each file is in the window what its row says it is.
#[test]
fn a_file_of_unknown_state_is_never_chosen_at_the_start() {
    let start: Vec<MoveKind> = MoveKind::ALL.into_iter().filter(|k| k.usual()).collect();
    assert_eq!(start, USUAL);

    let ftyp = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41".to_vec();
    let zeros = vec![0u8; 2 << 20];
    let mut x = 1u64;
    let noise: Vec<u8> = (0..400_000)
        .map(|_| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (x >> 56) as u8
        })
        .collect();
    let s = Shoot::new();
    let files: Vec<(FileId, Status)> = [
        ("NONE.MP4", Vec::new(), Status::Empty),
        ("ZEROS.MP4", zeros.clone(), Status::Empty),
        ("HEADER.MP4", [&ftyp[..], &zeros].concat(), Status::Empty),
        // A header, and then data nobody knows. This was called "only zeros".
        (
            "NOISE.MP4",
            [&ftyp[..], b"\0\0\0\x08free", &noise].concat(),
            Status::Unsupported,
        ),
        // A box that an app may fill with anything, and zeros for the recording.
        (
            "NOTE.MP4",
            [
                &ftyp[..],
                b"\0\x06\x1a\x88uuid",
                &noise,
                b"\0\x20\0\x08mdat",
                &zeros,
            ]
            .concat(),
            Status::Unsupported,
        ),
        ("LATE.MP4", [zeros, noise].concat(), Status::Unsupported),
        ("WORDS.MP4", b"words ".repeat(900), Status::Unsupported),
        ("RAW.BRAW", b"words ".repeat(900), Status::Unsupported),
    ]
    .into_iter()
    .map(|(name, bytes, status)| {
        let id = s.add(name, Status::Reading, "");
        let path = s.path(id);
        std::fs::write(&path, bytes).unwrap();
        let d = crate::engine::general::diagnose_for_job(&path, None);
        let mut j = s.h.lock();
        let f = j.files.get_mut(&id).unwrap();
        let detail = apply_diagnosis(f, d.map_err(|e| panic!("{name}: {e:?}")));
        assert_eq!(f.row.status, status, "{name}: {}", detail.headline);
        assert_eq!(detail.nothing_recorded, status == Status::Empty, "{name}");
        (id, status)
    })
    .collect();
    let plan = s.h.move_plan(&ask(&start));
    let groups: Vec<(MoveKind, u32)> = plan.groups.iter().map(|g| (g.kind, g.files)).collect();
    assert_eq!(groups, [(MoveKind::Empty, 3), (MoveKind::Unsupported, 5)]);
    assert_eq!(plan.files, 3);
    assert_eq!(s.h.move_files(&ask(&start)).unwrap().moved, 3);
    for (id, status) in files {
        let row = s.h.lock().files[&id].row.clone();
        assert_eq!(row.moved, status == Status::Empty, "{}", row.name);
    }
}

/// A job of 0.3.0 called a file without a byte unsupported. One with bytes stays unknown.
#[test]
fn an_old_job_tells_empty_files_from_unknown_ones() {
    let s = Shoot::new();
    let empty = s.add("E.MP4", Status::Unsupported, "");
    let raw = s.add("U.BRAW", Status::Unsupported, "maybe fine");
    let saved = serde_json::from_slice(&save_bytes(&s.h.lock())).unwrap();
    let mut j = Job::default();
    restore(&mut j, saved);
    assert_eq!(j.files[&empty].row.status, Status::Empty);
    assert_eq!(j.files[&raw].row.status, Status::Unsupported);
}

/// The picked files only, to a folder the person chose.
#[test]
fn picked_files_go_to_the_chosen_folder() {
    let s = Shoot::new();
    let a = s.add("d/A.MP4", Status::Failed, "a");
    let b = s.add("d/B.MP4", Status::Failed, "b");
    std::fs::create_dir(s.at("Bin")).unwrap();
    let mut what = ask(&USUAL);
    what.ids = Some(vec![a]);
    what.folder = Some(s.at("Bin").display().to_string());
    assert_eq!(s.h.move_files(&what).unwrap().moved, 1);
    assert_eq!(s.path(a), s.at("Bin/Shoot_damaged/d/A.MP4"));
    assert_eq!(s.path(b), s.at("Shoot/d/B.MP4"));
    s.h.put_back(Some(&[a])).unwrap();
    assert_eq!(s.path(a), s.at("Shoot/d/A.MP4"));
    assert!(s.at("Bin").is_dir() && !s.at("Bin/Shoot_damaged").exists());
}

/// The original is the only copy while its repaired file is missing.
#[test]
fn an_original_without_its_repaired_file_stays() {
    let s = Shoot::new();
    let id = s.repaired("R.MP4", Status::Recovered);
    let other = s.add("F.MP4", Status::Failed, "f");
    std::fs::remove_file(s.at("Shoot/R_repaired.mp4")).unwrap();
    let r = s.h.move_files(&ask(&USUAL)).unwrap();
    assert_eq!(r.moved, 1);
    assert_eq!(r.stayed[0].name, "R.MP4");
    assert_eq!(s.path(id), s.at("Shoot/R.MP4"));
    assert!(s.at("Shoot/R.MP4").is_file());
    assert_ne!(s.path(other), s.at("Shoot/F.MP4"));
}

/// A folder that does not let its file go: the file stays, the job still finds it, the others move,
/// and no trace is left.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_move_stays_and_nothing_is_left_behind() {
    use std::os::unix::fs::PermissionsExt;
    let s = Shoot::new();
    let locked = s.add("locked/A.MP4", Status::Failed, "a");
    let before = s.tree();
    let mode = |m| {
        std::fs::set_permissions(s.at("Shoot/locked"), std::fs::Permissions::from_mode(m)).unwrap()
    };
    mode(0o555);
    let r = s.h.move_files(&ask(&USUAL)).unwrap();
    assert_eq!((r.moved, r.stayed.len()), (0, 1));
    assert!(r.stayed[0].why.contains("locked"), "{r:?}");
    assert_eq!(s.tree(), before, "no folder, no record, no half file");
    assert_eq!(s.path(locked), s.at("Shoot/locked/A.MP4"));
    assert!(!s.h.lock().files[&locked].row.moved);

    let free = s.add("free/B.MP4", Status::Failed, "b");
    let r = s.h.move_files(&ask(&USUAL)).unwrap();
    mode(0o755);
    assert_eq!((r.moved, r.stayed.len()), (1, 1));
    assert_eq!(s.path(free), s.at("Shoot_damaged/free/B.MP4"));
    assert!(!s.at("Shoot_damaged/locked").exists());
    assert_eq!(moved::read(&s.at("Shoot_damaged")).len(), 1);
}

#[test]
fn putting_back_never_writes_over_a_file() {
    let s = Shoot::new();
    let id = s.add("A.MP4", Status::Failed, "old");
    s.h.move_files(&ask(&USUAL)).unwrap();
    std::fs::write(s.at("Shoot/A.MP4"), "new").unwrap();
    let r = s.h.put_back(None).unwrap();
    assert_eq!((r.moved, r.stayed.len()), (0, 1));
    assert_eq!(std::fs::read(s.at("Shoot/A.MP4")).unwrap(), b"new");
    assert_eq!(std::fs::read(s.path(id)).unwrap(), b"old");
    assert!(s.h.lock().files[&id].row.moved);
    // The place is free again: now it goes back.
    std::fs::remove_file(s.at("Shoot/A.MP4")).unwrap();
    assert_eq!(s.h.put_back(None).unwrap().moved, 1);
    assert!(!s.at("Shoot_damaged").exists());
}

#[test]
fn nothing_moves_while_files_are_read_or_repaired() {
    for busy in [Status::Reading, Status::Waiting, Status::Repairing] {
        let s = Shoot::new();
        let id = s.add("A.MP4", Status::Failed, "a");
        s.add("B.MP4", busy, "b");
        assert!(s.h.move_files(&ask(&USUAL)).is_err(), "{busy:?}");
        assert_eq!(s.path(id), s.at("Shoot/A.MP4"));
    }
    // And while files move there is no new job, and no second move.
    let s = Shoot::new();
    s.add("A.MP4", Status::Failed, "a");
    s.h.lock().moving = Some(Default::default());
    assert!(!s.h.clear());
    assert!(s.h.move_files(&ask(&USUAL)).is_err());
}

/// A folder from somebody else, with a record that wants a file at a place of its own choice.
#[test]
fn a_foreign_record_cannot_put_another_kind_of_file_back() {
    let t = tempfile::tempdir().unwrap();
    let folder = t.path().join("Sent_damaged");
    std::fs::create_dir(&folder).unwrap();
    let file = folder.join("A.MP4");
    for (from, ok) in [
        ("Start/run.plist", false),
        ("Start/.A.MP4", false),
        ("Start/A.MP4", true),
    ] {
        let from = t.path().join(from);
        let m = moved::Moved {
            file: file.clone(),
            from,
        };
        moved::note(&folder, &m).unwrap();
        assert_eq!(moving::place_of(&file).is_some(), ok, "{m:?}");
    }
}

/// A crash between the move and the saved job, and one before the file moved.
#[test]
fn after_a_crash_the_job_agrees_with_the_disk() {
    let s = Shoot::new();
    let gone = s.add("a/A.MP4", Status::Failed, "a");
    let not_yet = s.add("a/B.MP4", Status::Failed, "b");
    let folder = s.at("Shoot_damaged");
    std::fs::create_dir_all(folder.join("a")).unwrap();
    for n in ["A.MP4", "B.MP4"] {
        let m = moved::Moved {
            file: folder.join("a").join(n),
            from: s.at("Shoot/a").join(n),
        };
        moved::note(&folder, &m).unwrap();
    }
    std::fs::rename(s.at("Shoot/a/A.MP4"), folder.join("a/A.MP4")).unwrap();
    std::fs::write(folder.join("a/B.MP4"), "").unwrap();
    s.h.lock().move_folders.insert(folder.clone());

    let bytes = save_bytes(&s.h.lock());
    let mut j = Job::default();
    restore(&mut j, serde_json::from_slice(&bytes).unwrap());
    assert_eq!(j.files[&gone].path, folder.join("a/A.MP4"));
    assert!(j.files[&gone].row.moved);
    assert_eq!(j.files[&not_yet].path, s.at("Shoot/a/B.MP4"));
    assert!(!folder.join("a/B.MP4").exists(), "the empty file is gone");
    assert_eq!(moved::read(&folder).len(), 1);

    // The other way round: it was put back, but the saved job does not know.
    let bytes = save_bytes(&j);
    std::fs::rename(folder.join("a/A.MP4"), s.at("Shoot/a/A.MP4")).unwrap();
    let mut j = Job::default();
    restore(&mut j, serde_json::from_slice(&bytes).unwrap());
    assert_eq!(j.files[&gone].path, s.at("Shoot/a/A.MP4"));
    assert!(!j.files[&gone].row.moved && j.view().moved_to.is_empty());
}

/// The app after a crash, over the job as it was saved. `on_its_way`: the file that was being moved.
fn crash(s: &Shoot, h: &JobHandle, on_its_way: Option<moving::InFlight>) -> JobHandle {
    let dir = s.tmp.path().join("app data");
    match on_its_way {
        Some(f) => persist::note_flight(&dir, &f),
        None => persist::clear_flight(&dir),
    }
    let saved = serde_json::from_slice(&save_bytes(&h.lock())).unwrap();
    let mut j = Job::default();
    restore(&mut j, saved);
    moving::find_cut_off(&mut j, &dir);
    let h = tests::handle(j, dir.clone());
    h.finish_move();
    assert!(persist::load_flight(&dir).is_none());
    h
}

/// The computer stopped in the middle of a copy, and one of the two drives is not there at the next
/// start. The empty file that holds the name is not the recording: the job must not point at it.
#[test]
fn a_restart_without_a_drive_never_takes_an_empty_name_for_the_file() {
    // On its way out, without the drive of the original.
    let s = Shoot::new();
    let id = s.add("a/A.MP4", Status::Failed, "the whole recording");
    let (old, bad) = (s.at("Shoot/a/A.MP4"), s.at("Shoot_damaged"));
    std::fs::create_dir_all(bad.join("a")).unwrap();
    let m = moved::Moved {
        file: bad.join("a/A.MP4"),
        from: old.clone(),
    };
    moved::note(&bad, &m).unwrap();
    std::fs::write(&m.file, "").unwrap();
    s.h.lock().move_folders.insert(bad.clone());
    std::fs::rename(s.at("Shoot"), s.at("unplugged")).unwrap();
    let h = crash(&s, &s.h, None);
    assert_eq!(h.path_of(id), Some(old.clone()));
    assert!(!h.lock().files[&id].row.moved);
    // The drive is back: the job is right, and what the copy left is gone.
    std::fs::rename(s.at("unplugged"), s.at("Shoot")).unwrap();
    let h = crash(&s, &h, None);
    assert_eq!(h.path_of(id), Some(old.clone()));
    assert!(!m.file.exists());

    // On its way back, without the drive of the damaged files.
    assert_eq!(h.move_files(&ask(&USUAL)).unwrap().moved, 1);
    assert_eq!(h.path_of(id), Some(m.file.clone()));
    std::fs::write(&old, "").unwrap();
    std::fs::rename(&bad, s.at("unplugged")).unwrap();
    let h = crash(&s, &h, None);
    assert_eq!(h.path_of(id), Some(m.file.clone()));
    assert!(h.lock().files[&id].row.moved, "the job knows where it is");
    std::fs::rename(s.at("unplugged"), &bad).unwrap();
    let h = crash(&s, &h, None);
    assert_eq!(h.path_of(id), Some(m.file));
    assert_eq!(h.put_back(None).unwrap().moved, 1);
    assert_eq!(std::fs::read(&old).unwrap(), b"the whole recording");
}

/// The same with a real second drive that is taken off, in both directions.
#[cfg(target_os = "macos")]
#[test]
fn a_copy_that_was_cut_off_waits_for_its_drive() {
    for kind in drive::testing::KINDS {
        let Some(image) = drive::testing::Image::new(kind) else {
            continue;
        };
        // The original is on the drive that goes.
        let s = Shoot::new();
        let old = image.top.join("Shoot/A.MP4");
        std::fs::create_dir(image.top.join("Shoot")).unwrap();
        std::fs::write(&old, "the whole recording").unwrap();
        let id = {
            let mut j = s.h.lock();
            j.roots = vec![image.top.join("Shoot")];
            let id = j.add_file(old.clone(), String::new(), false).unwrap();
            j.set_status(id, Status::Failed);
            j.diag_q.clear();
            id
        };
        let bad = s.at("Shoot_damaged");
        std::fs::create_dir(&bad).unwrap();
        let m = moved::Moved {
            file: bad.join("A.MP4"),
            from: old.clone(),
        };
        moved::note(&bad, &m).unwrap();
        std::fs::write(&m.file, "").unwrap();
        s.h.lock().move_folders.insert(bad.clone());
        image.unplug();
        let h = crash(&s, &s.h, None);
        assert_eq!(h.path_of(id), Some(old.clone()), "{kind}");
        image.plug();
        let h = crash(&s, &h, None);
        assert_eq!(h.path_of(id), Some(old.clone()), "{kind}");
        assert!(!m.file.exists(), "{kind}");

        // The damaged files are on it.
        let s = Shoot::new();
        let id = s.add("A.MP4", Status::Failed, "the whole recording");
        let mut what = ask(&USUAL);
        what.folder = Some(image.top.display().to_string());
        assert_eq!(s.h.move_files(&what).unwrap().moved, 1, "{kind}");
        let now = s.path(id);
        std::fs::write(s.at("Shoot/A.MP4"), "").unwrap();
        image.unplug();
        let h = crash(&s, &s.h, None);
        assert_eq!(h.path_of(id), Some(now.clone()), "{kind}");
        image.plug();
        let h = crash(&s, &h, None);
        assert_eq!(h.path_of(id), Some(now), "{kind}");
        assert_eq!(h.put_back(None).unwrap().moved, 1, "{kind}");
        let back = std::fs::read(s.at("Shoot/A.MP4")).unwrap();
        assert_eq!(back, b"the whole recording", "{kind}");
    }
}

/// The original went, but the answer got lost, or an old answer still shows it. The report must not
/// cost the copy, and the next try or the next start puts the job right.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_lost_answer_of_a_drive_leaves_the_copy_there() {
    for kind in drive::testing::KINDS {
        let Some(image) = drive::testing::Image::new(kind) else {
            continue;
        };
        let s = Shoot::new();
        let id = s.add("A.MP4", Status::Failed, "lost");
        let old = s.at("Shoot/A.MP4");
        let there = image.top.join("Shoot_damaged/A.MP4");
        let mut what = ask(&USUAL);
        what.folder = Some(image.top.display().to_string());

        relocate::LOST_ANSWER.set(Some(false));
        let r = s.h.move_files(&what).unwrap();
        assert_eq!((r.moved, r.stayed.len()), (0, 1), "{kind}: {r:?}");
        assert!(r.stayed[0].why.contains("both stay"), "{kind}: {r:?}");
        assert!(old.exists() && there.exists(), "{kind}");
        // It was deleted after all: the next start finds the copy.
        std::fs::rename(&old, s.at("aside")).unwrap();
        let h = crash(&s, &s.h, None);
        assert_eq!(h.path_of(id), Some(there.clone()), "{kind}");
        assert!(h.lock().files[&id].row.moved);
        // It was not: the next try ends the move, without a second copy.
        std::fs::rename(s.at("aside"), &old).unwrap();
        assert_eq!(s.h.move_files(&what).unwrap().moved, 1, "{kind}");
        assert_eq!(s.path(id), there, "{kind}");
        assert!(!old.exists(), "{kind}");

        // The same on the way back.
        relocate::LOST_ANSWER.set(Some(false));
        let r = s.h.put_back(None).unwrap();
        assert_eq!((r.moved, r.stayed.len()), (0, 1), "{kind}: {r:?}");
        assert!(old.exists() && there.exists(), "{kind}");
        assert_eq!(s.h.put_back(None).unwrap().moved, 1, "{kind}");
        assert_eq!(std::fs::read(&old).unwrap(), b"lost", "{kind}");
        assert!(!there.exists(), "{kind}");
    }
}

/// A folder that was filled on Windows, used on a Mac (or the other way round). Putting back this
/// system's file must not forget where the others were.
#[test]
fn putting_back_keeps_the_old_places_of_another_system() {
    let s = Shoot::new();
    s.add("a/A.MP4", Status::Failed, "a");
    let bad = s.at("Shoot_damaged");
    std::fs::create_dir(&bad).unwrap();
    std::fs::write(bad.join("W.MP4"), "from elsewhere").unwrap();
    let from = if cfg!(windows) {
        "/Volumes/Card/W.MP4"
    } else {
        r"E:\\Shoot\\W.MP4"
    };
    let line = format!(r#"{{"file":"W.MP4","from":"{from}"}}"#);
    std::fs::write(bad.join(RECORD), format!("{line}\n")).unwrap();
    assert_eq!(s.h.move_files(&ask(&USUAL)).unwrap().moved, 1);
    assert_eq!(s.h.put_back(None).unwrap().moved, 1);
    let record = std::fs::read_to_string(bad.join(RECORD)).unwrap();
    assert!(record.contains(&line), "{record}");
}

/// A folder from a stranger, in which the record is a link to a video: nothing moves there, and the
/// video keeps its bytes.
#[cfg(unix)]
#[test]
fn a_record_that_is_a_link_keeps_the_files_where_they_are() {
    let s = Shoot::new();
    s.add("A.MP4", Status::Failed, "lost");
    std::fs::write(s.at("FILM.MP4"), "a film").unwrap();
    let bad = s.at("Shoot_damaged");
    std::fs::create_dir(&bad).unwrap();
    std::os::unix::fs::symlink(s.at("FILM.MP4"), bad.join(RECORD)).unwrap();
    let before = s.tree();
    let r = s.h.move_files(&ask(&USUAL)).unwrap();
    assert_eq!((r.moved, r.stayed.len()), (0, 1), "{r:?}");
    assert!(r.stayed[0].why.contains(RECORD), "{r:?}");
    assert_eq!(s.tree(), before);
}

/// The note of a real move names its file, and it is gone after the move. A crash just before the end is
/// made here by putting the original back.
#[test]
fn a_file_on_its_way_is_noted_until_it_is_there() {
    let s = Shoot::new();
    let id = s.add("A.MP4", Status::Failed, "lost");
    let to = s.at("Shoot_damaged/A.MP4");
    std::fs::create_dir(s.at("Shoot_damaged")).unwrap();
    let note = s.h.carry_away(id, &to);
    assert!(!s.at("Shoot/A.MP4").exists());
    std::fs::copy(&to, s.at("Shoot/A.MP4")).unwrap();
    let h = crash(&s, &s.h, Some(note));
    assert_eq!(h.path_of(id), Some(to));
    assert!(!s.at("Shoot/A.MP4").exists());
}

/// The computer stopped between the checked copy and the end of its move: both files are whole. The
/// move of that file is finished after the restart, without a second copy. No other pair is touched.
#[test]
fn a_move_stopped_just_before_its_end_is_finished() {
    let s = Shoot::new();
    let same = s.add("a/A.MP4", Status::Failed, "lost");
    let other = s.add("a/B.MP4", Status::Failed, "lost");
    let mine = s.add("a/C.MP4", Status::Failed, "lost");
    let folder = s.at("Shoot_damaged");
    std::fs::create_dir_all(folder.join("a")).unwrap();
    for (n, bytes) in [("A.MP4", "lost"), ("B.MP4", "LOST"), ("C.MP4", "lost")] {
        let m = moved::Moved {
            file: folder.join("a").join(n),
            from: s.at("Shoot/a").join(n),
        };
        moved::note(&folder, &m).unwrap();
        std::fs::write(&m.file, bytes).unwrap();
    }
    s.h.lock().move_folders.insert(folder.clone());
    let away = |id, n: &str| {
        let from = s.at("Shoot/a").join(n);
        let place = moving::Place {
            from: from.clone(),
            folder: folder.clone(),
        };
        Some(moving::InFlight::new(
            id,
            from,
            folder.join("a").join(n),
            Some(place),
        ))
    };
    // No move was running: then somebody made the second file, and nothing goes by itself.
    let before = s.tree();
    let h = crash(&s, &s.h, None);
    assert_eq!(h.path_of(same), Some(s.at("Shoot/a/A.MP4")));
    assert_eq!(s.tree(), before);
    // Another file with the name, of the same size: both stay.
    let h = crash(&s, &h, away(other, "B.MP4"));
    assert_eq!(h.path_of(other), Some(s.at("Shoot/a/B.MP4")));
    assert_eq!(s.tree(), before);

    // Only the file that was on its way: the person made the second `C.MP4`.
    let h = crash(&s, &h, away(same, "A.MP4"));
    assert_eq!(h.path_of(same), Some(folder.join("a/A.MP4")));
    assert!(h.lock().files[&same].row.moved && h.lock().notice.is_some());
    assert!(!s.at("Shoot/a/A.MP4").exists());
    assert_eq!(h.path_of(mine), Some(s.at("Shoot/a/C.MP4")));
    for p in [s.at("Shoot/a/C.MP4"), folder.join("a/C.MP4")] {
        assert_eq!(std::fs::read(p).unwrap(), b"lost");
    }

    // Stopped on the way back.
    std::fs::copy(folder.join("a/A.MP4"), s.at("Shoot/a/A.MP4")).unwrap();
    let h = crash(&s, &h, None);
    assert_eq!(h.path_of(same), Some(folder.join("a/A.MP4")));
    assert!(folder.join("a/A.MP4").exists());
    let back = moving::InFlight::new(same, folder.join("a/A.MP4"), s.at("Shoot/a/A.MP4"), None);
    // The original cannot go: both stay, and the app says so.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |m| {
            std::fs::set_permissions(folder.join("a"), std::fs::Permissions::from_mode(m)).unwrap()
        };
        mode(0o555);
        let h = crash(&s, &h, Some(back.clone()));
        mode(0o755);
        let notice = h.lock().notice.clone().unwrap();
        assert!(notice.contains("A.MP4") && notice.contains("both stay"));
        assert!(folder.join("a/A.MP4").exists() && s.at("Shoot/a/A.MP4").exists());
    }
    let h = crash(&s, &h, Some(back));
    assert_eq!(h.path_of(same), Some(s.at("Shoot/a/A.MP4")));
    assert!(!h.lock().files[&same].row.moved);
    assert!(!folder.join("a/A.MP4").exists());
}

/// The file on its way and "its copy" are one file, because one folder is a link to the other. It was
/// deleted at the next start, without a click.
#[cfg(unix)]
#[test]
fn a_restart_never_deletes_the_only_copy() {
    let s = Shoot::new();
    let id = s.add("a/A.MP4", Status::Failed, "the only copy");
    let (old, folder) = (s.at("Shoot/a/A.MP4"), s.at("Shoot_damaged"));
    std::os::unix::fs::symlink(s.at("Shoot"), &folder).unwrap();
    let m = moved::Moved {
        file: folder.join("a/A.MP4"),
        from: old.clone(),
    };
    moved::note(&folder, &m).unwrap();
    s.h.lock().move_folders.insert(folder.clone());
    let place = moving::Place {
        from: old.clone(),
        folder,
    };
    let flight = moving::InFlight::new(id, old.clone(), m.file, Some(place));
    let h = crash(&s, &s.h, Some(flight));
    assert_eq!(h.path_of(id), Some(old.clone()));
    assert_eq!(std::fs::read(old).unwrap(), b"the only copy");
}

/// On exFAT, macOS keeps the tags of a file or folder in a `._` file beside it. When its file is gone it
/// must not hold the `_damaged` folder open. macOS sees to that itself, Windows and Linux do not.
#[test]
fn what_macos_keeps_beside_a_file_goes_with_it() {
    let s = Shoot::new();
    s.add("a/A.MP4", Status::Failed, "a");
    let mark = b"\0\x05\x16\x07 tags";
    let bad = s.at("Shoot_damaged");
    s.h.move_files(&ask(&USUAL)).unwrap();
    for own in ["a/._OLD.MP4", "._a", "../._Shoot_damaged"] {
        std::fs::write(bad.join(own), mark).unwrap();
    }
    assert_eq!(s.h.put_back(None).unwrap().moved, 1);
    assert!(!bad.exists() && !s.at("._Shoot_damaged").exists());

    // A file of somebody else with such a name stays, and so does its folder. (macOS deletes every such
    // file with its folder, whatever is in it.)
    if cfg!(not(target_os = "macos")) {
        s.h.move_files(&ask(&USUAL)).unwrap();
        std::fs::write(bad.join("a/._OLD.MP4"), "a note").unwrap();
        assert_eq!(s.h.put_back(None).unwrap().moved, 1);
        assert!(bad.join("a/._OLD.MP4").is_file());
    }
}

/// To another drive and back, on the file systems people have there.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn another_drive_and_back_leaves_nothing_there() {
    for kind in drive::testing::KINDS {
        let Some(image) = drive::testing::Image::new(kind) else {
            continue;
        };
        let s = Shoot::new();
        let a = s.add("a/A.MP4", Status::Failed, "a");
        let b = s.add("b/B.MP4", Status::Empty, "");
        // A tag: macOS keeps it in a file of its own on exFAT.
        #[cfg(target_os = "macos")]
        assert!(
            Command::new("xattr")
                .args(["-w", "com.example.note", "hello"])
                .arg(s.path(a))
                .status()
                .unwrap()
                .success()
        );
        let before = s.tree();
        let mut what = ask(&USUAL);
        what.folder = Some(image.top.display().to_string());
        let plan = s.h.move_plan(&what);
        assert_eq!((plan.copies, plan.problem), (2, None), "{kind}");
        let r = s.h.move_files(&what).unwrap();
        assert_eq!((r.moved, r.stayed.len()), (2, 0), "{kind}: {r:?}");
        let there = image.top.join("Shoot_damaged");
        assert_eq!(s.path(a), there.join("a/A.MP4"));
        assert_eq!(s.path(b), there.join("b/B.MP4"));
        // Both files whole, as after a power cut: the next Put back needs no second name.
        std::fs::write(s.at("Shoot/a/A.MP4"), "a").unwrap();
        let r = s.h.put_back(None).unwrap();
        assert_eq!((r.moved, r.stayed.len()), (2, 0), "{kind}: {r:?}");
        assert_eq!(s.tree(), before, "{kind}");
        let left: Vec<PathBuf> = std::fs::read_dir(&image.top)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains("damaged"))
            .collect();
        assert!(left.is_empty(), "{kind}: {left:?}");
    }
}

/// Another drive and a memory card. Linux has a second drive everywhere (`/dev/shm`); one test, so
/// that the made-up card and the drive are not there at once.
#[cfg(target_os = "linux")]
#[test]
fn another_drive_gets_checked_copies_and_a_card_nothing() {
    let shm = Path::new("/dev/shm");
    let s = Shoot::new();
    if !shm.is_dir() || relocate::same_drive(shm, s.tmp.path()) || shm.join("DCIM").exists() {
        eprintln!("skipped: no second drive");
        return;
    }
    let id = s.add("a/A.MP4", Status::Failed, "a");
    let other = tempfile::tempdir_in(shm).unwrap();
    let mut what = ask(&USUAL);
    what.folder = Some(other.path().display().to_string());
    let plan = s.h.move_plan(&what);
    assert_eq!((plan.copies, plan.copy_bytes, plan.problem), (1, 1, None));
    assert_eq!(s.h.move_files(&what).unwrap().moved, 1);
    assert_eq!(s.path(id), other.path().join("Shoot_damaged/a/A.MP4"));
    assert!(!s.at("Shoot/a/A.MP4").exists());
    assert_eq!(s.h.put_back(None).unwrap().moved, 1);
    assert_eq!(std::fs::read(s.at("Shoot/a/A.MP4")).unwrap(), b"a");
    drop(other);

    // The drive is a card now: nothing goes there, and nothing leaves it.
    let dcim = shm.join("DCIM");
    std::fs::create_dir(&dcim).unwrap();
    std::fs::write(dcim.join("B.MP4"), "b").unwrap();
    {
        let mut j = s.h.lock();
        let on = j.add_file(dcim.join("B.MP4"), "DCIM".into(), true).unwrap();
        j.set_status(on, Status::Failed);
        j.diag_q.clear();
    }
    let plan = s.h.move_plan(&ask(&USUAL));
    what.folder = Some(shm.display().to_string());
    let to_card = s.h.move_plan(&what);
    let r = s.h.move_files(&ask(&USUAL));
    let kept = dcim.join("B.MP4").is_file();
    std::fs::remove_dir_all(&dcim).unwrap();
    assert_eq!((plan.files, plan.on_card), (1, 1));
    assert!(to_card.problem.is_some());
    assert!(kept && r.unwrap().moved == 1);
}

// ---- a whole job on real video ---------------------------------------------------------------

/// A test picture as H.264, `seconds` long. False without ffmpeg or x264.
fn film(seconds: &str, out: &Path) -> bool {
    let args = "-nostdin -v error -f lavfi -i testsrc=size=640x360:rate=25 -c:v libx264 \
                -pix_fmt yuv420p -g 25 -bf 0 -t";
    footagefix_core::ffmpeg::ffmpeg_path().is_some_and(|ff| {
        Command::new(ff)
            .args(args.split_whitespace())
            .arg(seconds)
            .arg(out)
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// A real index whose video is in another file. Its samples end after this file, so it looked cut off,
/// and a repair that has to fail would have made it a file to move.
#[test]
fn a_reference_movie_is_neither_empty_nor_damaged() {
    use footagefix_core::mp4::atom::{Atom, parse_atoms};
    let s = Shoot::new();
    let id = s.add("REF.MP4", Status::Reading, "");
    let path = s.path(id);
    if !film("2", &s.at("A002.MP4")) {
        eprintln!("skipped: no ffmpeg with x264");
        return;
    }
    let mut boxes = parse_atoms(&std::fs::read(s.at("A002.MP4")).unwrap()).unwrap();
    boxes.retain(|b| [*b"ftyp", *b"moov"].contains(&b.kind.0));
    let moov = boxes.last_mut().unwrap();
    let dref = moov
        .find_mut(&[b"trak", b"mdia", b"minf", b"dinf", b"dref"])
        .unwrap();
    let own = Atom::leaf(b"url ", b"\0\0\0\0A002.MP4\0".to_vec()).to_bytes();
    *dref = Atom::leaf(b"dref", [&[0, 0, 0, 0, 0, 0, 0, 1], &own[..]].concat());
    let bytes: Vec<u8> = boxes.iter().flat_map(Atom::to_bytes).collect();
    std::fs::write(&path, bytes).unwrap();

    let d = crate::engine::general::diagnose_for_job(&path, None).unwrap();
    let mut j = s.h.lock();
    let f = j.files.get_mut(&id).unwrap();
    let detail = apply_diagnosis(f, Ok(d));
    assert_eq!(f.row.status, Status::Unsupported, "{}", detail.headline);
    assert!(
        detail.headline.contains("in another file"),
        "{}",
        detail.headline
    );
}

fn wait(h: &JobHandle, what: &str, ok: impl Fn(&Job) -> bool) {
    let t0 = Instant::now();
    while !ok(&h.lock()) || h.busy() > 0 {
        assert!(t0.elapsed() < Duration::from_secs(120), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn read_all(j: &Job) -> bool {
    !j.scanning() && !j.files.is_empty() && j.searching.is_none()
}

/// The point of the record: a file that moved away repairs with the healthy clip it left behind, its
/// repaired file goes where the original was, and a later job still knows where that is.
#[test]
fn a_moved_file_repairs_with_the_clip_it_left_behind() {
    footagefix_core::init();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("Shoot/DCIM/100MEDIA");
    std::fs::create_dir_all(&home).unwrap();
    if !film("2", &home.join("GOOD.MP4")) || !film("4", &home.join("CUT.MP4")) {
        eprintln!("skipped: no ffmpeg with x264");
        return;
    }
    // Cut off before the index was written.
    let whole = std::fs::read(home.join("CUT.MP4")).unwrap();
    std::fs::write(home.join("CUT.MP4"), &whole[..whole.len() * 3 / 4]).unwrap();

    let start = |name: &str, folder: &str| {
        let h = JobHandle::start(
            tmp.path().join(name),
            tmp.path().join("settings.json"),
            tmp.path().join("fallback"),
        );
        h.lock().auto_repair = false;
        h.add_paths(vec![tmp.path().join(folder)]);
        wait(&h, "the job was not read", read_all);
        h
    };
    let h = start("job", "Shoot");
    let cut = |h: &JobHandle| {
        let j = h.lock();
        *j.files
            .iter()
            .find(|(_, f)| f.row.name == "CUT.MP4")
            .unwrap()
            .0
    };
    let id = cut(&h);
    let r = h.move_files(&ask(&[MoveKind::Open])).unwrap();
    assert_eq!((r.moved, r.stayed.len()), (1, 0), "{r:?}");
    let away = tmp.path().join("Shoot_damaged/DCIM/100MEDIA/CUT.MP4");
    assert_eq!(h.path_of(id), Some(away));

    let repair = |h: &JobHandle, id: FileId, out: &str| {
        h.retry(&[id]);
        wait(h, "the moved file was not repaired", |j| {
            j.files[&id].row.status.is_outcome()
        });
        let d = h.detail(id).unwrap();
        let o = d.outcome.unwrap();
        assert!(
            matches!(
                h.lock().files[&id].row.status,
                Status::Recovered | Status::Partly
            ),
            "{o:?}"
        );
        let clip = format!("{:?} {:?}", o.clip_used, o.settings);
        assert!(clip.contains("GOOD.MP4"), "{clip}");
        assert_eq!(d.output.map(PathBuf::from), Some(home.join(out)));
        assert!(home.join(out).is_file());
    };
    repair(&h, id, "CUT_repaired.mp4");
    h.shutdown(Duration::from_secs(5));

    // Another day: the person opens the folder of damaged files.
    let h = start("later job", "Shoot_damaged");
    let id = cut(&h);
    assert_eq!(h.lock().files.len(), 1);
    assert!(h.lock().files[&id].row.moved);
    repair(&h, id, "CUT_repaired-2.mp4");
    let r = h.put_back(None).unwrap();
    assert_eq!((r.moved, r.stayed.len()), (1, 0), "{r:?}");
    assert_eq!(h.path_of(id), Some(home.join("CUT.MP4")));
    assert!(!tmp.path().join("Shoot_damaged").join(RECORD).exists());
    h.shutdown(Duration::from_secs(5));
}

#[test]
fn other_results_of_a_moved_file_show_where_it_is() {
    let s = Shoot::new();
    let id = s.repaired("A.MP4", Status::Recovered);
    std::fs::create_dir_all(s.at("Shoot_damaged")).unwrap();
    std::fs::write(s.at("Shoot_damaged/A.MP4"), "another one").unwrap();
    {
        let mut j = s.h.lock();
        let f = j.files.get_mut(&id).unwrap();
        let other = compare::Other {
            path: s.at("Shoot/other.mp4"),
            row: f.row.clone(),
            detail: FileDetail::default(),
        };
        f.others.push(other);
    }
    assert_eq!(s.h.move_files(&ask(&USUAL)).unwrap().moved, 1);
    let row = |j: &Job| {
        let o = &j.files[&id].others[0].row;
        (o.name.clone(), o.moved)
    };
    // "Keep this result" swaps the rows: the other one must know the move too.
    assert_eq!(row(&s.h.lock()), ("A-2.MP4".to_string(), true));
    assert_eq!(s.h.put_back(None).unwrap().moved, 1);
    assert_eq!(row(&s.h.lock()), ("A.MP4".to_string(), false));
}

#[test]
fn files_dropped_during_a_move_are_added_after_it() {
    let s = Shoot::new();
    s.add("A.MP4", Status::Failed, "lost");
    let late = s.at("Shoot/B.MP4");
    std::fs::write(&late, "late").unwrap();
    s.h.lock().moving = Some(moving::Moving::default());
    s.h.add_paths(vec![late.clone()]);
    assert!(!s.h.lock().by_path.contains(&late), "not while files move");
    s.h.lock().moving = None;
    assert_eq!(s.h.move_files(&ask(&USUAL)).unwrap().moved, 1);
    assert!(
        s.h.lock().by_path.contains(&late),
        "added when the move is over"
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn putting_back_never_takes_the_place_of_another_file_of_the_job() {
    for kind in drive::testing::KINDS {
        let Some(image) = drive::testing::Image::new(kind) else {
            continue;
        };
        let s = Shoot::new();
        let a = s.add("A.MP4", Status::Failed, "same");
        let mut what = ask(&USUAL);
        what.folder = Some(image.top.display().to_string());
        assert_eq!(s.h.move_files(&what).unwrap().moved, 1, "{kind}");
        let moved = s.path(a);
        // An equal file at the old place, which the job has too.
        s.add("A.MP4", Status::Failed, "same");
        let r = s.h.put_back(None).unwrap();
        assert_eq!((r.moved, r.stayed.len()), (0, 1), "{kind}: {r:?}");
        assert!(moved.exists(), "{kind}: the moved file stays");
        assert_eq!(s.path(a), moved, "{kind}");
    }
}
