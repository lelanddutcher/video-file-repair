//! A damaged file that FootageFix moved out of the way still repairs: the engine looks for a
//! healthy clip where the file came from (`moved.rs`). Synthetic files only.

mod common;

use std::path::{Path, PathBuf};

use footagefix_core::moved::{self, Moved};
use footagefix_core::pipeline::settings::nearby_clips;
use footagefix_core::pipeline::{self, DecodeMode, FixOptions, FixResult, ScoreOptions};

/// `Shoot/DCIM/100CANON` with a healthy clip, and a damaged file at `name` beside it that then
/// moves to `Shoot_damaged/DCIM/100CANON/<now>`. Returns the clip and the moved file.
fn moved_away(root: &Path, name: &str, now: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
    let home = root.join("Shoot/DCIM/100CANON");
    let bad = root.join("Shoot_damaged");
    let dir = bad.join("DCIM/100CANON");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let clip = home.join("ABC00002.MP4");
    std::fs::write(&clip, common::reference(2, &common::dat(2, 2)[16..])).unwrap();
    let (from, file) = (home.join(name), dir.join(now));
    std::fs::write(&from, bytes).unwrap();
    let m = Moved {
        file: file.clone(),
        from: from.clone(),
    };
    moved::note(&bad, &m).unwrap();
    std::fs::rename(&from, &file).unwrap();
    (clip, file)
}

fn fix(file: &Path, out: &Path) -> pipeline::FixReport {
    let opts = FixOptions {
        out_dir: Some(out.to_path_buf()),
        score: ScoreOptions {
            decode: DecodeMode::Off,
        },
        ..Default::default()
    };
    pipeline::fix(file, &opts, &mut |_| {}).unwrap()
}

#[test]
fn a_moved_canon_dat_finds_the_clip_it_left_behind() {
    let t = tempfile::tempdir().unwrap();
    let (clip, dat) = moved_away(t.path(), "ABC00001.DAT", "ABC00001.DAT", &common::dat(3, 2));
    let r = fix(&dat, &t.path().join("out"));
    assert_eq!(r.result, FixResult::Repaired, "{:?}", r.summary);
    let used = format!("{:?}", r.repair.expect("the Canon engine ran"));
    assert!(used.contains("ABC00002.MP4"), "{used}");

    // Without the record the same file has no clip.
    std::fs::remove_file(t.path().join("Shoot_damaged").join(moved::RECORD)).unwrap();
    assert!(!nearby_clips(&dat, t.path()).contains(&clip));
}

#[test]
fn a_moved_file_searches_around_its_old_place() {
    let t = tempfile::tempdir().unwrap();
    let (clip, file) = moved_away(t.path(), "X.MP4", "X-2.MP4", b"x");
    let sibling = t.path().join("Shoot/DCIM/101CANON/ABC00101.MP4");
    std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
    std::fs::write(&sibling, "x").unwrap();
    // A clip that a person put beside the moved file counts too.
    let here = file.with_file_name("GOOD.MP4");
    std::fs::write(&here, "x").unwrap();
    let found = nearby_clips(&file, t.path());
    assert_eq!(found[0], clip, "{found:?}");
    assert!(
        found.contains(&sibling) && found.contains(&here),
        "{found:?}"
    );
    assert!(!found.contains(&file));
}
