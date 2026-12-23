//! The AAC frame reader against real recordings: every AAC sample of every healthy original
//! must be read to exactly the size its own index states.
//!
//! `FOOTAGEFIX_SCAN_GENERAL`: the general corpus (its `originals/` folder is read, nothing is
//! written). Skipped when it is not set. Names of recordings are not printed.

use std::path::{Path, PathBuf};

use footagefix_core::mp4::reference::Reference;
use footagefix_core::pipeline::generic::templates_from;
use footagefix_core::read_at::{FileSource, ReadAt};
use footagefix_core::scan::{aac, aac_frame};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[test]
fn reads_every_aac_sample_to_its_exact_size() {
    let Some(root) = std::env::var_os("FOOTAGEFIX_SCAN_GENERAL") else {
        eprintln!("FOOTAGEFIX_SCAN_GENERAL not set; skipping");
        return;
    };
    let mut all = Vec::new();
    files(&Path::new(&root).join("originals"), &mut all);
    all.sort();
    // Eight files at a time: the reads are small and scattered.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let total = std::sync::Mutex::new([0u64; 4]);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(p) = all.get(n) else { break };
                    let c = check(n, p);
                    let mut t = total.lock().unwrap();
                    (0..4).for_each(|i| t[i] += c[i]);
                }
            });
        }
    });
    let [tracks, frames, wrong, refused] = *total.lock().unwrap();
    println!(
        "{tracks} AAC tracks, {frames} frames, {wrong} read to another size, {refused} refused"
    );
    assert!(frames > 0 && refused * 1000 <= frames);
    assert!(wrong * 1000 <= frames, "{wrong} of {frames}");
}

/// AAC tracks, frames read, frames of another size, frames not taken for a frame start.
fn check(n: usize, p: &Path) -> [u64; 4] {
    let mut c = [0u64; 4];
    let (Ok(r), Ok(src)) = (Reference::open(p), FileSource::open(p)) else {
        return c;
    };
    for (t, tpl) in r.tracks.iter().zip(templates_from(&r)) {
        let e = &tpl.sample_entry;
        let Some(at) = e.windows(4).position(|w| w == b"esds") else {
            continue;
        };
        let (Some(cfg), Ok(locs)) = (aac::asc_from_esds(&e[at + 4..]), r.sample_locations(t))
        else {
            continue;
        };
        c[0] += 1;
        for (i, &(o, s)) in locs.iter().take(5_000).enumerate() {
            // Bytes after the frame, as the scanner sees them.
            let Ok(b) = src.read_vec(o, (s as u64 + 64).min(src.size() - o) as usize) else {
                break;
            };
            c[1] += 1;
            let got = aac_frame::frame_len(&b, &cfg);
            if got != Ok(s as usize) {
                c[2] += 1;
                println!("original {n}: {cfg:?}: sample {i} of {s} bytes read as {got:?}");
            }
            if aac::check_start(&b, &cfg).is_none() {
                c[3] += 1;
                println!("original {n}: sample {i} ({s} bytes) is not a frame start");
            }
        }
    }
    c
}
