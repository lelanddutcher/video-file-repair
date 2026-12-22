//! The first thing that reads a stranger's file: format sniffing, the box tree, the index, the
//! data check, the device and the plan. Input: the bytes of the file. The last byte picks the
//! file name's extension.
#![no_main]

use std::path::Path;

use footagefix_core::diagnose::private::PrivateDiagnosis;
use footagefix_core::diagnose::{self, DiagnoseOptions};
use footagefix_core::pipeline;
use libfuzzer_sys::fuzz_target;
use limits::Metered;

const NAMES: [&str; 12] = [
    "a.MP4",
    "a.MOV",
    "a.DAT",
    "a.mxf",
    "a.mkv",
    "a.avi",
    "a.ts",
    "a.m2ts",
    "a.mp4.part",
    "a.img",
    "a.lrv",
    "a",
];

fuzz_target!(|data: &[u8]| {
    limits::start();
    let name = NAMES[data.last().copied().unwrap_or(0) as usize % NAMES.len()];
    limits::bounded(data.len(), || {
        let src = Metered::new(data);
        let opts = DiagnoseOptions {
            decode_check: false,
            data_check: true,
            structure_only: false,
        };
        let Ok(d) = diagnose::diagnose_source(Path::new(name), &src, &opts) else {
            return;
        };
        src.check(64);
        assert_eq!(d.file_size, data.len() as u64);
        if let Some(at) = d.payload_offset {
            assert!(
                at <= d.file_size,
                "the media starts after the end of the file"
            );
        }
        let ctx = pipeline::planning_context(None);
        let _ = pipeline::plan(&d, &ctx, &pipeline::default_strategies());
        // The private report leaves the computer: it must never carry the name.
        let mut p = PrivateDiagnosis::from_diagnosis(&d, "id".into());
        p.strict();
        let text = serde_json::to_string(&p).unwrap();
        assert!(!text.contains("a.MP4") && !text.contains("a.mp4"));
    });
});
