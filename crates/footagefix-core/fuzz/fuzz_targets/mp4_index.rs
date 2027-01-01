//! The MP4 box parsers, whole and cut short; the sample tables; the rewrite of a damaged index;
//! fragments. Input: the bytes of an MP4 or MOV.
#![no_main]

use std::path::Path;
use std::sync::atomic::AtomicBool;

use footagefix_core::codec::strict;
use footagefix_core::mp4::reference::Reference;
use footagefix_core::mp4::{atom, fragment, mend, remux};
use footagefix_core::scan;
use libfuzzer_sys::fuzz_target;
use limits::Metered;

fuzz_target!(|data: &[u8]| {
    limits::start();
    limits::bounded(data.len(), || {
        let src = Metered::new(data);
        let size = data.len() as u64;
        let _ = atom::parse_atoms(data);
        let boxes = atom::scan_top_level(&src).unwrap_or_default();
        let read = |at: u64, n: usize| {
            let at = usize::try_from(at).ok()?;
            data.get(at..at.checked_add(n)?).map(<[u8]>::to_vec)
        };
        let moov_box = boxes.iter().find(|b| b.kind.0 == *b"moov");
        let moov_bytes = moov_box.map(|b| {
            let end = b.offset.saturating_add(b.size).min(size);
            &data[b.offset as usize..end as usize]
        });
        // A corrected index is as long as before.
        if let Some(m) = moov_bytes {
            if let Some(new) = mend::mend(m, &src, &mend::media_of(&boxes, size)) {
                assert_eq!(new.bytes.len(), m.len());
            }
        }
        // The partial parser must accept anything, and find all that the strict one finds.
        let moov = moov_bytes.and_then(|m| {
            let partial = atom::parse_atoms_partial(m);
            if let Ok(whole) = atom::parse_atoms(m) {
                assert_eq!(whole.len(), partial.len());
            }
            partial.into_iter().find(|a| a.kind.0 == *b"moov")
        });
        if let Some(moov) = &moov {
            let _ = moov.to_bytes();
            for t in remux::read_tracks(moov, size).into_iter().flatten() {
                let _ = (
                    t.samples_within(size),
                    t.closed_prefix(t.len()),
                    t.seconds_of(t.len()),
                );
            }
            let tracks: Vec<_> = remux::read_tracks(moov, size)
                .into_iter()
                .flatten()
                .collect();
            for r in strict::read(&src, moov, &tracks, &AtomicBool::new(false), &mut |_, _| {}) {
                assert!(r.broken.len() <= r.known);
            }
            if let Ok(plan) = remux::plan_remux(&src, None, moov, size) {
                assert!(plan.copy_start <= plan.copy_end && plan.copy_end <= size);
                let _ = plan.output_size();
            }
        }
        // Fragments.
        let defaults = moov
            .as_ref()
            .map(fragment::trex_defaults)
            .unwrap_or_default();
        let mut read = read;
        if let Ok(plan) = fragment::plan_trim(
            &boxes,
            size,
            &defaults,
            Some((1, 90_000)),
            &[(1, 90_000)],
            &mut read,
        ) {
            assert!(plan.copy_end <= size, "the copy ends after the file");
        }
        let _ = fragment::count_track(&boxes, size, &defaults, 1, &mut read);
        fragment::for_each_sample(&boxes, &defaults, &mut read, &mut |_, _, _, _| {});
        if let Some(m) = moov_bytes {
            for (at, patch) in fragment::cap_durations(m, 1.5) {
                assert!(at + patch.len() <= m.len(), "a patch outside the index");
            }
        }
        // The same bytes as a healthy clip.
        if let Ok(r) = Reference::from_source(Path::new("clip.MP4"), &src) {
            let _ = scan::templates_from_reference(&r);
            let _ = scan::learn_layout_from(&r, &src);
        }
        src.check(64);
    });
});
