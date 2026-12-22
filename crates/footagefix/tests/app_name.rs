//! The command-line tool runs the Canon engine it shares with DATfix. Nothing it prints may
//! name DATfix, and its temporary files are its own.

#[path = "../../footagefix-core/tests/common/mod.rs"]
mod common;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

fn run(dir: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_footagefix"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let low = text.to_lowercase();
    assert!(
        !low.contains("datfix") && !low.contains("dat-file-repair"),
        "footagefix {args:?} names DATfix:\n{text}"
    );
    text
}

#[test]
fn the_tool_never_calls_itself_datfix() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let write = |name: &str, bytes: &[u8]| std::fs::write(dir.join(name), bytes).unwrap();
    write("a.DAT", &common::aac_dat(40, 25, 1));
    write("junk.DAT", &[7; 4096]);
    write("empty.DAT", b"");
    let ntsc = common::aac_dat(4, 24_000, 1001);
    write(
        "ntsc.MP4",
        &common::reference_rate(0, &ntsc[16..], 24_000, 1001),
    );
    // One that a killed repair left behind an hour ago, and one of DATfix's.
    for name in [".old.MP4.footagefix-partial", ".old.MP4.datfix-partial"] {
        let f = std::fs::File::create(dir.join(name)).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
    }

    for json in [false, true] {
        for args in [
            &["repair", "a.DAT", "--reference", "ntsc.MP4"][..],
            &["repair", "a.DAT", "--builtin"],
            &["repair", "junk.DAT"],
            &["repair", "empty.DAT"],
            &["repair", "missing.DAT"],
            &["fix", "a.DAT", "--reference", "ntsc.MP4"],
            &["fix", "junk.DAT"],
            &["diagnose", "a.DAT"],
            &["diagnose", "a.DAT", "--private"],
            &["inspect", "a.DAT"],
            &["scan", "a.DAT"],
            &["profiles"],
        ] {
            let mut args = args.to_vec();
            if json {
                args.push("--json");
            }
            assert!(!run(dir, &args).is_empty(), "{args:?} printed nothing");
        }
    }
    let refused = run(dir, &["repair", "a.DAT", "--builtin"]);
    assert!(refused.contains("FootageFix"), "{refused}");
    let found = run(dir, &["clean"]);
    assert!(found.contains(".old.MP4.footagefix-partial"), "{found}");
}
