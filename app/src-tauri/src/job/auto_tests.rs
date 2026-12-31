//! Tests of "Repair as files are found": the settle rule on the job record, and whole jobs on
//! synthetic Canon `.DAT` files with real threads (walk, diagnosis, repairs, crash and resume).

use super::*;

#[path = "../../../../crates/footagefix-core/tests/common/mod.rs"]
#[allow(unused_imports)]
mod common;

fn rec(id: FileId, folder: &str, status: Status) -> FileRec {
    FileRec {
        row: FileRow {
            id,
            name: format!("F{id}.MP4"),
            folder: folder.into(),
            camera: UNKNOWN_CAMERA.into(),
            size: 100,
            seconds: None,
            status,
            progress: 0.0,
            note: None,
            line: String::new(),
            recording: None,
            spans: Vec::new(),
            moved: false,
        },
        path: PathBuf::from(format!("/nowhere/{folder}/F{id}.MP4")),
        dropped: false,
        needs_clip: false,
        clip_helps: false,
        planned: 1,
        output: None,
        output_notice: None,
        clip: None,
        clip_found: false,
        own_camera: None,
        mode: None,
        sound: None,
        sibling_camera: None,
        signature: None,
        job_camera: None,
        use_anyway: Vec::new(),
        forced_clip: None,
        frame_rate: None,
        others: Vec::new(),
        read_tries: 0,
        moved_from: None,
    }
}

fn auto_job() -> Job {
    Job {
        auto_repair: true,
        walked: true,
        ..Job::default()
    }
}

fn status(j: &Job, id: FileId) -> Status {
    j.files[&id].row.status
}

#[test]
fn a_file_waits_while_a_file_of_its_folder_is_read() {
    let mut j = auto_job();
    j.files.insert(0, rec(0, "A", Status::Ready));
    j.files.insert(1, rec(1, "A", Status::Reading));
    j.files.insert(2, rec(2, "B", Status::Ready));
    let now = Instant::now();
    assert_eq!(j.auto_queue(now), 1, "only folder B is settled");
    assert_eq!(status(&j, 0), Status::Ready);
    assert_eq!(status(&j, 2), Status::Waiting);
    assert!(j.scan_busy);
    // The last file of A is read: A settles.
    j.files.get_mut(&1).unwrap().row.status = Status::Healthy;
    assert_eq!(j.auto_queue(now), 1);
    assert_eq!(status(&j, 0), Status::Waiting);
    assert!(!j.scan_busy);
}

#[test]
fn while_a_walk_runs_a_folder_settles_after_a_quiet_spell() {
    let mut j = auto_job();
    j.walkers = 1;
    let t0 = Instant::now();
    j.folder_added.insert("A".into(), t0);
    j.files.insert(0, rec(0, "A", Status::Ready));
    assert_eq!(j.auto_queue(t0 + Duration::from_millis(500)), 0);
    assert_eq!(j.auto_queue(t0 + SETTLE_QUIET), 1);
}

#[test]
fn a_chosen_clip_holds_every_file_until_the_scan_ends() {
    let mut j = auto_job();
    j.clips
        .insert("Canon EOS R5".into(), PathBuf::from("/x/C.MP4"));
    j.files.insert(0, rec(0, "A", Status::Ready));
    j.files.insert(1, rec(1, "B", Status::Reading));
    let now = Instant::now();
    assert_eq!(j.auto_queue(now), 0, "camera groups can still change");
    j.files.get_mut(&1).unwrap().row.status = Status::Healthy;
    assert_eq!(j.auto_queue(now), 1);
}

#[test]
fn a_file_a_clip_helps_waits_for_the_clip_search() {
    let mut j = auto_job();
    let mut f = rec(0, "A", Status::Ready);
    f.clip_helps = true;
    j.files.insert(0, f);
    let cam = UNKNOWN_CAMERA.to_string();
    let now = Instant::now();
    assert_eq!(j.auto_queue(now), 0, "not searched yet");
    j.searched.insert(cam.clone(), 1);
    j.searching = Some(cam.clone());
    assert_eq!(j.auto_queue(now), 0, "searching");
    j.searching = None;
    j.found.insert(
        cam.clone(),
        clips::Found {
            path: PathBuf::from("/x/GOOD.MP4"),
            why: String::new(),
        },
    );
    assert_eq!(j.auto_queue(now), 0, "a found clip is the person's to use");
    j.found.remove(&cam);
    assert_eq!(j.auto_queue(now), 1, "nothing found: repair without one");
}

#[test]
fn manual_mode_queues_nothing_and_stop_turns_auto_off() {
    let mut j = Job {
        walked: true,
        ..Job::default()
    };
    j.files.insert(0, rec(0, "A", Status::Ready));
    assert_eq!(j.auto_queue(Instant::now()), 0);
    let h = test_handle(auto_job());
    h.lock().files.insert(0, rec(0, "A", Status::Ready));
    h.lock().auto_queue(Instant::now());
    h.stop();
    let j = h.lock();
    assert!(!j.auto_repair);
    assert_eq!(status(&j, 0), Status::Ready);
}

#[test]
fn a_file_is_never_queued_twice() {
    let mut j = auto_job();
    j.files.insert(0, rec(0, "A", Status::Ready));
    assert_eq!(j.enqueue(&[0]), 1);
    assert_eq!(j.enqueue(&[0]), 0);
    assert_eq!(j.auto_queue(Instant::now()), 0);
    j.set_status(0, Status::Repairing);
    assert_eq!(j.enqueue(&[0]), 0);
    assert_eq!(j.repair_q.len(), 1);
    assert_eq!(j.run.total, 1);
}

#[test]
fn the_run_keeps_counting_while_the_scan_goes_on() {
    let mut j = auto_job();
    j.files.insert(0, rec(0, "A", Status::Ready));
    j.files.insert(1, rec(1, "B", Status::Reading));
    j.files.insert(2, rec(2, "C", Status::Reading));
    j.auto_queue(Instant::now());
    j.set_status(0, Status::Recovered);
    j.finish_in_run(0, true);
    j.paused = true;
    // B is read while C is still being read: the queue was empty, but this is the same run,
    // and the pause holds.
    j.files.get_mut(&1).unwrap().row.status = Status::Ready;
    j.auto_queue(Instant::now());
    assert_eq!((j.run.done, j.run.total), (1, 2));
    assert!(j.paused);
}

#[test]
fn a_saved_job_keeps_its_mode_and_an_old_one_is_manual() {
    let mut j = auto_job();
    j.files.insert(0, rec(0, "A", Status::Waiting));
    j.files.insert(1, rec(1, "B", Status::Reading));
    let bytes = save_bytes(&j);
    let saved: persist::Saved = serde_json::from_slice(&bytes).unwrap();
    let mut back = Job::default();
    restore(&mut back, saved);
    assert!(back.auto_repair);
    assert_eq!(back.repair_q.len(), 1, "the waiting file is queued once");
    assert!(back.paused);
    assert_eq!(back.diag_q.len(), 1);

    let mut old: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    old.as_object_mut().unwrap().remove("autoRepair");
    let saved: persist::Saved = serde_json::from_value(old).unwrap();
    let mut back = Job::default();
    restore(&mut back, saved);
    assert!(!back.auto_repair);
}

fn test_handle(j: Job) -> JobHandle {
    JobHandle(Arc::new(Shared {
        job: Mutex::new(j),
        work: Condvar::new(),
        channel: Mutex::new(None),
        dir: std::env::temp_dir().join("footagefix-auto-tests-unused"),
        settings_file: PathBuf::new(),
        fallback: PathBuf::new(),
        promised: Mutex::new(HashSet::new()),
        shutdown: AtomicBool::new(false),
        busy: AtomicUsize::new(0),
        os_hook: Mutex::new(None),
        diag_delay_ms: AtomicU64::new(0),
    }))
}

// ---- whole jobs on synthetic files -----------------------------------------------------------

const FOLDERS: usize = 8;
const PER_FOLDER: usize = 3;

/// `Shoot/day<k>/ABC0000<n>.DAT`, each folder with a healthy reference clip beside the files.
fn make_shoot(root: &Path) -> Vec<PathBuf> {
    let mut dats = Vec::new();
    for k in 0..FOLDERS {
        let d = root.join(format!("day{k}/DCIM/100CANON"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("ABC00099.MP4"),
            common::reference(2, &common::dat(2, 2)[16..]),
        )
        .unwrap();
        for n in 0..PER_FOLDER {
            let p = d.join(format!("ABC0000{n}.DAT"));
            std::fs::write(&p, common::dat(3, 2)).unwrap();
            dats.push(p);
        }
    }
    dats
}

/// Repairs a job ran on a file: "Repair started" lines in its saved log. (The synthetic
/// video does not decode, so with ffmpeg installed the repairs end Failed; a failed repair is
/// still one repair.)
fn repairs_of(job_dir: &Path, id: FileId) -> usize {
    persist::load_detail(job_dir, id).map_or(0, |d| {
        d.log
            .iter()
            .filter(|l| l.contains("Repair started"))
            .count()
    })
}

/// No output was written twice (`_repaired-2`).
fn no_second_outputs(root: &Path) {
    for e in walkdir(root) {
        let n = e.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!n.contains("_repaired-2"), "{n}");
    }
}

fn walkdir(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out
}

fn finished(s: Status) -> bool {
    matches!(s, Status::Recovered | Status::Partly | Status::Failed)
}

/// Waits until the job is idle: nothing being read, queued or repaired.
fn wait_idle(h: &JobHandle, limit: Duration) {
    let t0 = Instant::now();
    loop {
        {
            let j = h.lock();
            let busy = j.walkers > 0
                || j.files.values().any(|f| {
                    matches!(
                        f.row.status,
                        Status::Reading | Status::Waiting | Status::Repairing
                    )
                });
            if !busy && h.busy() == 0 {
                return;
            }
        }
        assert!(t0.elapsed() < limit, "the job did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn start(base: &Path, job_dir: &Path) -> JobHandle {
    let h = JobHandle::start(
        job_dir.to_path_buf(),
        base.join("settings.json"),
        base.join("fallback"),
    );
    h.0.diag_delay_ms.store(60, Ordering::Relaxed);
    h
}

#[test]
fn files_repair_while_the_scan_goes_on_and_each_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Shoot");
    let dats = make_shoot(&root);
    let job_dir = tmp.path().join("job");
    let h = start(tmp.path(), &job_dir);
    assert!(h.lock().auto_repair, "on by default for a new job");
    h.add_paths(vec![root.clone()]);

    let t0 = Instant::now();
    let mut found_during_scan = false;
    let mut repaired_during_scan = 0;
    loop {
        {
            let j = h.lock();
            let scanning = j.scanning();
            let done = j.files.values().filter(|f| finished(f.row.status)).count();
            if scanning {
                found_during_scan |= !j.files.is_empty();
                repaired_during_scan = repaired_during_scan.max(done);
            } else if j.walked && !j.files.is_empty() {
                break;
            }
        }
        assert!(
            t0.elapsed() < Duration::from_secs(120),
            "the scan did not end"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(found_during_scan);
    assert!(
        repaired_during_scan > 0,
        "repairs finished before the scan ended"
    );
    wait_idle(&h, Duration::from_secs(120));
    std::thread::sleep(Duration::from_millis(700));
    h.flush();
    {
        let j = h.lock();
        let mut repaired = 0;
        for (id, f) in &j.files {
            if f.path.extension().is_some_and(|e| e == "DAT") {
                assert!(finished(f.row.status), "{}: {:?}", f.row.name, f.row.status);
            }
            if finished(f.row.status) {
                repaired += 1;
                assert_eq!(
                    repairs_of(&job_dir, *id),
                    1,
                    "{} {}",
                    f.row.folder,
                    f.row.name
                );
            }
        }
        assert!(repaired >= dats.len());
        assert_eq!(
            j.run.done as usize, repaired,
            "one run, one repair per file"
        );
    }
    no_second_outputs(&root);
    h.shutdown(Duration::from_secs(5));
}

#[test]
fn a_crash_in_the_middle_of_the_scan_resumes_without_repeats() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Shoot");
    let dats = make_shoot(&root);
    let job_dir = tmp.path().join("job");
    let h = start(tmp.path(), &job_dir);
    h.add_paths(vec![root.clone()]);
    // Wait for a repair to finish while files are still being read.
    let t0 = Instant::now();
    loop {
        {
            let j = h.lock();
            let done = j.files.values().any(|f| finished(f.row.status));
            if done && j.scanning() {
                break;
            }
            assert!(
                j.scanning() || j.files.is_empty(),
                "the scan ended before a repair finished"
            );
        }
        assert!(t0.elapsed() < Duration::from_secs(120));
        std::thread::sleep(Duration::from_millis(5));
    }
    // The crash: the job file as it is now, then the old threads go away.
    h.flush();
    let before: BTreeSet<FileId> = h
        .lock()
        .files
        .iter()
        .filter(|(_, f)| finished(f.row.status))
        .map(|(id, _)| *id)
        .collect();
    let crashed = tmp.path().join("crashed");
    std::fs::create_dir_all(&crashed).unwrap();
    std::fs::copy(persist::job_file(&job_dir), persist::job_file(&crashed)).unwrap();
    h.shutdown(Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(300));

    let h2 = start(tmp.path(), &crashed);
    {
        let j = h2.lock();
        assert!(j.auto_repair);
        assert!(
            j.files.values().any(|f| f.row.status == Status::Reading),
            "the crash came while files were still being read"
        );
    }
    h2.resume();
    wait_idle(&h2, Duration::from_secs(120));
    // The resumed job may finish later than the poll above; let a last auto-queue run.
    std::thread::sleep(Duration::from_millis(600));
    h2.resume();
    wait_idle(&h2, Duration::from_secs(120));
    h2.flush();
    {
        let j = h2.lock();
        assert_eq!(
            j.files
                .values()
                .filter(|f| f.path.extension().is_some_and(|e| e == "DAT"))
                .count(),
            dats.len(),
            "the walk again adds no file twice"
        );
        for (id, f) in &j.files {
            if f.path.extension().is_some_and(|e| e == "DAT") {
                assert!(finished(f.row.status), "{}: {:?}", f.row.name, f.row.status);
            }
            // A file finished before the crash is not repaired again; any other is repaired
            // once by the resumed job.
            let want = if before.contains(id) {
                0
            } else if finished(f.row.status) {
                1
            } else {
                0
            };
            assert_eq!(
                repairs_of(&crashed, *id),
                want,
                "{} {}",
                f.row.folder,
                f.row.name
            );
        }
    }
    h2.shutdown(Duration::from_secs(5));
}

/// A job file changed at random must be refused or restored, never stop the app: it would then
/// stop at every start. The cargo-fuzz targets cannot reach it (docs/testing/fuzzing.md).
#[test]
fn a_damaged_job_file_never_stops_the_app() {
    let mut j = auto_job();
    for (id, status) in [
        (0, Status::Waiting),
        (1, Status::Reading),
        (2, Status::Repairing),
        (3, Status::Recovered),
    ] {
        j.files.insert(id, rec(id, "A", status));
    }
    let whole = save_bytes(&j);
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n.max(1) as u64) as usize
    };
    let numbers = [
        "-1",
        "18446744073709551615",
        "4294967295",
        "1e308",
        "null",
        "\"\"",
    ];
    let digits: Vec<usize> = (0..whole.len())
        .filter(|&i| whole[i].is_ascii_digit() && matches!(whole[i - 1], b':' | b'['))
        .collect();
    let mut restored = 0;
    for _ in 0..20_000 {
        let mut d = whole.clone();
        for _ in 0..1 + random(3) {
            let at = random(d.len());
            match random(5) {
                0 => d[at] ^= 1 << random(8),
                1 => d.truncate(at.max(1)),
                2 => {
                    let end = (at + random(200)).min(d.len());
                    let block = d[at..end].to_vec();
                    d.splice(at..at, block);
                }
                // Another number where a number was: the file stays valid JSON.
                _ => {
                    let at = digits[random(digits.len())];
                    if d.get(at).is_some_and(u8::is_ascii_digit) {
                        let end = d[at..].iter().take_while(|b| b.is_ascii_digit()).count() + at;
                        d.splice(at..end, numbers[random(numbers.len())].bytes());
                    }
                }
            }
        }
        let Ok(saved) = serde_json::from_slice::<persist::Saved>(&d) else {
            continue;
        };
        restored += 1;
        let mut back = Job::default();
        restore(&mut back, saved);
        back.auto_queue(Instant::now());
        let _ = (back.view(), back.rows());
        assert!(back.repair_q.iter().all(|id| back.files.contains_key(id)));
        assert!(!save_bytes(&back).is_empty());
    }
    assert!(
        restored > 1000,
        "only {restored} damaged files were still a job"
    );
}
