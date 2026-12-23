//! The other containers: MPEG transport streams, MXF, MKV, WebM and AVI. Each input is examined
//! as the container the first byte names, and rebuilt into a new file. Input: one byte, then the
//! bytes of the file.
#![no_main]

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use footagefix_core::container::{self, Job};
use footagefix_core::diagnose::Container;
use libfuzzer_sys::fuzz_target;
use limits::Metered;

const KINDS: [Container; 5] = [
    Container::MpegTs,
    Container::Mxf,
    Container::Matroska,
    Container::WebM,
    Container::Avi,
];

fuzz_target!(|data: &[u8]| {
    limits::start();
    let Some((&k, file)) = data.split_first() else {
        return;
    };
    let kind = KINDS[k as usize % KINDS.len()];
    let dir = [PathBuf::from("/dev/shm"), std::env::temp_dir()]
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap();
    let out = dir.join(format!("footagefix-fuzz-{}.mp4", std::process::id()));
    limits::bounded(data.len(), || {
        let src = Metered::new(file);
        let _ = container::find_inside(&src);
        let _ = container::writes_quicktime(&src, kind);
        if let Some(f) = container::examine(&src, kind) {
            // Worst first, as the diagnosis shows them.
            assert!(f.problems.is_sorted_by_key(|p| p.0));
        }
        let mut job = Job {
            time: 3_900_000_000,
            check: false,
            progress: &mut |_, _, _| {},
            cancel: &AtomicBool::new(false),
        };
        if let Ok(r) = container::rebuild(&src, kind, &out, &mut job) {
            assert!(r.unread_bytes <= file.len() as u64);
            assert!(r.built.seconds.is_finite() && r.built.seconds >= 0.0);
            // A new file holds what was read, an index and silence for gaps in the sound. A
            // damaged time stamp must not make hours of it.
            let size = std::fs::metadata(&out).map_or(0, |m| m.len());
            assert!(
                size <= (64 << 20) + 16 * file.len() as u64,
                "wrote {size} bytes"
            );
        }
        src.check(256);
    });
    let _ = std::fs::remove_file(&out);
});
