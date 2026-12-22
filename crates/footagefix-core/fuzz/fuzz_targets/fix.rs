//! A whole repair without ffmpeg, from a file on disk to a file on disk: the diagnosis, every
//! strategy, the new index, the score. Input: the bytes of the damaged file, or `CLIP`, a length
//! and a healthy clip before it. Checks that the input file stays as it was and that no
//! temporary file is left.
#![no_main]

use std::fs;
use std::path::PathBuf;

use footagefix_core::pipeline::{self, DecodeMode, FixOptions, FixResult, ScoreOptions};
use footagefix_core::repair::ReferenceSource;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    limits::start();
    let (clip, broken) = match limits::split_clip(data) {
        Some((c, b)) => (Some(c), b),
        None => (None, data),
    };
    // One folder per process, in memory where the system has such a folder.
    let base = [PathBuf::from("/dev/shm"), std::env::temp_dir()]
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap();
    let dir = base.join(format!("footagefix-fuzz-{}", std::process::id()));
    let out = dir.join("out");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&out).unwrap();
    let input = dir.join("broken.MP4");
    fs::write(&input, broken).unwrap();
    let reference = match clip {
        Some(c) => {
            let p = dir.join("clip.MP4");
            fs::write(&p, c).unwrap();
            ReferenceSource::File(p)
        }
        None => ReferenceSource::Builtin,
    };
    let before = fs::metadata(&input).unwrap().modified().unwrap();
    limits::bounded(data.len(), || {
        let opts = FixOptions {
            out_dir: Some(out.clone()),
            reference: Some(reference.clone()),
            overwrite: true,
            score: ScoreOptions {
                decode: DecodeMode::Off,
            },
            ..Default::default()
        };
        if let Ok(r) = pipeline::fix(&input, &opts, &mut |_| {}) {
            let repaired = r.result == FixResult::Repaired;
            assert_eq!(repaired, r.output.as_ref().is_some_and(|o| o.is_file()));
        }
    });
    assert!(fs::read(&input).unwrap() == broken, "the input was changed");
    assert_eq!(
        fs::metadata(&input).unwrap().modified().unwrap(),
        before,
        "the input was written"
    );
    for e in fs::read_dir(&out).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        assert!(name.starts_with("broken_repaired"), "left behind: {name}");
    }
    let _ = fs::remove_dir_all(&dir);
});
