//! The generic scanner: finds H.264, HEVC, ProRes, AV1, AAC, AC-3, Opus and PCM samples in media
//! data without an index. Input: `CLIP`, a length, the header of a healthy clip (`ftyp` and
//! `moov`), then the damaged media. The fuzzer changes both.
#![no_main]

use std::path::Path;
use std::sync::atomic::AtomicBool;

use footagefix_core::mp4::reference::Reference;
use footagefix_core::scan::{self, ScanInput, ScanOptions};
use libfuzzer_sys::fuzz_target;
use limits::Metered;

fuzz_target!(|data: &[u8]| {
    limits::start();
    let Some((clip, media)) = limits::split_clip(data) else {
        return;
    };
    limits::bounded(data.len(), || {
        let Ok(r) = Reference::from_source(Path::new("clip.MP4"), clip) else {
            return;
        };
        let tracks = scan::templates_from_reference(&r);
        let layout = scan::learn_layout(&r);
        // With and without the layout; without a length size it comes from the settings.
        for layout in [Some(&layout), None] {
            let src = Metered::new(media);
            let size = media.len() as u64;
            let input = ScanInput {
                src: &src,
                range: 0..size,
                tracks: &tracks,
                nal_length_size: 0,
            };
            let opts = ScanOptions {
                layout,
                buffer_size: 1 << 20,
                ..Default::default()
            };
            let Ok(out) = scan::scan_with(&input, &opts, &mut |_| {}, &AtomicBool::new(false))
            else {
                continue;
            };
            src.check(4096);
            // Samples are in file order, inside the data, and no byte belongs to two of them.
            let mut end = 0;
            for s in &out.samples {
                assert!(s.track < tracks.len());
                assert!(s.offset >= end, "samples overlap at {}", s.offset);
                end = s.offset + s.size as u64;
                assert!(end <= size, "a sample ends after the data");
            }
            for u in &out.unassigned {
                assert!(u.start <= u.end && u.end <= size);
            }
        }
    });
});
