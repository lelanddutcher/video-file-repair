//! What the tests of lost recordings on cards share: how recordings are made, cut off and repaired.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use footagefix_core::mp4::reference::Reference;
use footagefix_core::mp4::remux;
use footagefix_core::pipeline::{self, FixOptions, FixReport, FixResult};
use footagefix_core::repair::ReferenceSource;

use crate::streams::{Expect, make_long};

pub const KB: usize = 1 << 10;
pub const MB: usize = 1 << 20;

pub const H264: [&str; 12] = [
    "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-b:v", "3M", "-bf", "0",
    "-g", "15",
];
pub const HEVC: [&str; 12] = [
    "-c:v",
    "libx265",
    "-preset",
    "ultrafast",
    "-pix_fmt",
    "yuv420p",
    "-b:v",
    "3M",
    "-tag:v",
    "hvc1",
    "-x265-params",
    "log-level=error:keyint=15:bframes=0",
];
pub const AAC: [&str; 4] = ["-c:a", "aac", "-b:a", "128k"];
/// Another scene: no picture of it is a picture of the lost recording.
pub const OTHER: [&str; 2] = ["-vf", "hue=h=90"];

pub struct Bench {
    pub dir: tempfile::TempDir,
}

impl Bench {
    pub fn new() -> Bench {
        Bench {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn make(&self, name: &str, size: &str, seconds: u32, args: &[&[&str]]) -> Option<PathBuf> {
        make_long(self.dir.path(), name, size, "30", &args.concat(), seconds)
    }

    /// Repairs the card. Its image must stay as it is.
    pub fn fix(&self, image: &[u8]) -> FixReport {
        self.fix_with(image, None)
    }

    pub fn fix_with(&self, image: &[u8], reference: Option<&Path>) -> FixReport {
        let path = self.dir.path().join("card.img");
        std::fs::write(&path, image).unwrap();
        let r = pipeline::fix(
            &path,
            &FixOptions {
                out_dir: Some(self.dir.path().join("out")),
                reference: reference.map(|p| ReferenceSource::File(p.to_path_buf())),
                ..Default::default()
            },
            &mut |_| {},
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap() == image, "the card changed");
        assert_eq!(r.result, FixResult::Collection, "{:#?}", r.summary);
        r
    }
}

pub fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}

/// The recording as the camera leaves it when the power fails: no index, no length, and the last
/// `lost` bytes never written.
pub fn unfinished(p: &Path, lost: usize) -> Vec<u8> {
    let mut b = read(p);
    let at = |b: &[u8], k: &[u8]| memchr::memmem::find(b, k).unwrap();
    b.truncate(memchr::memmem::rfind(&b, b"moov").unwrap() - 4 - lost);
    let mdat = at(&b, b"mdat");
    b[mdat - 4..mdat].fill(0);
    b
}

pub fn names(r: &FixReport) -> Vec<String> {
    r.children
        .iter()
        .map(|c| c.input.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

pub fn child<'r>(r: &'r FixReport, name: &str) -> &'r FixReport {
    r.children
        .iter()
        .find(|c| c.input.ends_with(name))
        .unwrap_or_else(|| {
            panic!(
                "no {name} in {:?}: {:#?} {:#?}",
                names(r),
                r.summary,
                r.notes
            )
        })
}

pub fn says(r: &FixReport, what: &str) -> bool {
    r.summary.iter().any(|s| s.contains(what))
}

/// A cut-off recording keeps all but its last moment.
pub fn most() -> Expect {
    Expect {
        pictures: 0.93,
        sound: 0.95,
        ..Expect::default()
    }
}

/// One picture or frame of sound in a finished file.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub at: usize,
    pub end: usize,
    pub video: bool,
}

/// All of them, in the order of the file.
pub fn samples(p: &Path) -> Vec<Sample> {
    let b = read(p);
    let r = Reference::from_source(p, &b).unwrap();
    let mut out = Vec::new();
    for t in remux::read_tracks(&r.moov, b.len() as u64) {
        let t = t.unwrap();
        out.extend(t.offsets.iter().zip(&t.sizes).map(|(&o, &n)| Sample {
            at: o as usize,
            end: o as usize + n as usize,
            video: t.handler.0 == *b"vide",
        }));
    }
    out.sort_by_key(|s| s.at);
    out
}
