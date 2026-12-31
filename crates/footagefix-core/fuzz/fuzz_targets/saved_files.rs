//! A camera profile from a public issue (`share::parse`), its decoder settings, and the JSON files the
//! app reads back from disk: the profile bank (`FOOTAGEFIX_PROFILE_BANK`), the
//! settings and the detail of one file of a job. The job file itself has its test in
//! `app/src-tauri/src/job/persist.rs`, where its types are. The first byte picks the file.
#![no_main]

use footagefix_core::bank::GeneralBank;
use footagefix_core::profile::Bank;
use footagefix_core::{scan, share};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    limits::start();
    let Some((&mode, text)) = data.split_first() else {
        return;
    };
    limits::bounded(data.len(), || match mode % 6 {
        0 => {
            if let Ok(b) = serde_json::from_slice::<GeneralBank>(text) {
                for p in &b.profiles {
                    let _ = p.plain();
                    if let Ok(r) = p.to_reference() {
                        let _ = scan::templates_from_reference(&r);
                        let _ = scan::learn_layout(&r);
                    }
                }
            }
        }
        1 => {
            if let Ok(b) = serde_json::from_slice::<Bank>(text) {
                for p in &b.profiles {
                    let _ = (p.describe(), p.plain(), p.frame_rate().fps(), p.video_key());
                    let _ = p.to_reference();
                }
            }
        }
        2 => {
            let _ = serde_json::from_slice::<job_protocol::Settings>(text);
        }
        4 => {
            if let Ok(t) = std::str::from_utf8(text) {
                let _ = share::parse(t);
            }
        }
        5 => {
            if let Some((kind, body)) = text.split_first_chunk::<4>() {
                // What is written once must be read the same again.
                if let Some(clean) = share::clean_box(kind, body) {
                    assert_eq!(share::clean_box(kind, &clean), Some(clean));
                }
            }
        }
        _ => {
            let _ = serde_json::from_slice::<job_protocol::FileDetail>(text);
        }
    });
});
