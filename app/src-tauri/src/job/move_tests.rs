//! Tests of "Move damaged files" ([`moving`]): on real files in temporary folders, and one whole job
//! with real threads on videos made with ffmpeg.

use std::process::Command;

use footagefix_core::moved::{self, RECORD};
use job_protocol::{MoveAsk, MoveKind};

use super::*;

const USUAL: [MoveKind; 3] = [MoveKind::Repaired, MoveKind::Partly, MoveKind::Failed];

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
    let empty = s.add("b/E.MP4", Status::Unsupported, "");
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
            (MoveKind::Failed, 2),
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
