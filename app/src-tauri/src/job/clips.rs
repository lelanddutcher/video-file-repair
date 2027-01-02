//! Healthy clips for camera groups: the search ("auto-find") and the check of a clip.
//!
//! A **healthy clip** is an undamaged recording from the same camera and mode. A recording cut
//! off before its index was written often needs one: the clip gives the codec settings the
//! broken file lacks. The engine already looks next to each file when it reads it
//! (`settings::nearby_clips`). This module does the same for a whole **camera group** (all
//! files of the job from one camera), and looks further:
//!
//! 1. healthy files of the same group that are already in the job;
//! 2. the folder of each broken file, its sibling folders and the card root (the folder above
//!    `DCIM`, `PRIVATE`, …), as the engine does;
//! 3. the folders the person dropped, three levels deep.
//!
//! Camera originals are tried before copies an app exported, and nearer folders first.
//! FootageFix outputs (`_repaired`) are never used. Each candidate is checked ([`check`]):
//! it must be healthy, from the same camera, in the same recording mode and sound layout
//! when those are known, and the engine must read the broken file's first megabytes with its
//! settings (`settings::clip_fit`). The first that passes is **suggested**; the person uses it
//! with one click. A clip is never applied without that click (`SCOPE.md` §4, item 7).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use footagefix_core::diagnose::{self, Container, Diagnosis};
use footagefix_core::pipeline::settings;

use super::fingerprint;
use crate::engine::general::{self, ClipNeed};

/// Candidates checked at most in one search.
const MAX_CHECKS: usize = 24;

/// What a camera group needs a clip for.
#[derive(Clone, Debug, Default)]
pub struct Need {
    pub camera: String,
    /// Files of the group that need a clip (a few, from different folders first).
    pub broken: Vec<PathBuf>,
    /// The group's recording mode ("H.264 1920 × 1080 30p"), when its files know it.
    pub mode: Option<String>,
    /// The group's sound ("AAC 48 kHz stereo"), when its files know it.
    pub sound: Option<String>,
    /// Healthy files of the same group in the job.
    pub healthy: Vec<PathBuf>,
    /// The dropped files and folders.
    pub roots: Vec<PathBuf>,
    /// Job files that are not healthy: never candidates.
    pub skip: HashSet<PathBuf>,
}

/// A clip the search found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub path: PathBuf,
    pub why: String,
}

/// The result of a search.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Search {
    pub found: Option<Found>,
    pub checked: u32,
}

fn name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// The group's camera without the mode a maker-only name carries ("Sony camera · H.264 …").
fn camera_base(group: &str) -> &str {
    group.split(" · ").next().unwrap_or(group)
}

/// Every place to look, nearest first, without duplicates, outputs or broken job files.
pub fn candidates(need: &Need) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = need.healthy.clone();
    let mut folders = HashSet::new();
    for b in &need.broken {
        let dir = footagefix_core::volume::parent_dir(b);
        if folders.insert(dir) {
            out.extend(settings::nearby_clips(b, Path::new(".")));
        }
    }
    for r in &need.roots {
        if r.is_dir() {
            // The files of a group are of one kind, so the first says what a clip looks like.
            out.extend(match need.broken.first() {
                Some(b) => settings::clips_like(r, 3, b, None),
                None => settings::clips_in(r, 3),
            });
        }
    }
    let mut seen = HashSet::new();
    let mut v: Vec<PathBuf> = out
        .into_iter()
        .filter(|p| !settings::is_footagefix_output(p))
        .filter(|p| !need.skip.contains(p) && !need.broken.contains(p))
        .filter(|p| seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())))
        .collect();
    // Files named the way the group's maker names them first, then other camera originals
    // (named as a camera names its files), then the rest; the order above (job files, near
    // folders, dropped folders) is kept among equals.
    let maker = maker_of(&need.camera);
    v.sort_by_key(|p| match fingerprint::from_names(p) {
        Some(n) if maker.is_some_and(|m| n.starts_with(m)) => 0,
        Some(_) => 1,
        None => 2,
    });
    v
}

/// The maker a group names ("Canon" for "Canon EOS R5"), or `None` for an unknown group.
fn maker_of(group: &str) -> Option<&str> {
    let base = camera_base(group);
    if fingerprint::is_unknown(base) {
        return None;
    }
    base.split(' ').next().filter(|m| !m.is_empty())
}

/// True when two recording modes agree on what both say: "HEVC 3840 × 2160" (a file whose
/// frame rate is unknown) matches "HEVC 3840 × 2160 59.94p".
pub fn modes_match(a: &str, b: &str) -> bool {
    let (wa, wb): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
    let n = wa.len().min(wb.len());
    n > 0 && wa[..n] == wb[..n]
}

/// The broken file the engine test runs on, read once per search.
pub struct Probe {
    broken: Option<(PathBuf, Option<Diagnosis>)>,
    /// The broken file has no index: its sound is only a guess from the bytes, so sounds are
    /// not compared (the engine's read test checks the sound track too).
    no_index: bool,
    cancel: Arc<AtomicBool>,
}

/// Media data with no index to read it by.
fn no_index(d: &Diagnosis) -> bool {
    d.payload_offset.is_some()
        && (d.container == Container::Headerless
            || d.mp4
                .as_ref()
                .is_some_and(|m| m.moov != footagefix_core::diagnose::MoovState::Present))
}

impl Probe {
    pub fn new(need: &Need, cancel: Arc<AtomicBool>) -> Probe {
        let broken = need
            .broken
            .first()
            .map(|b| (b.clone(), diagnose::diagnose(b).ok()));
        let no_index = broken
            .as_ref()
            .and_then(|(_, d)| d.as_ref())
            .is_some_and(no_index);
        Probe {
            broken,
            no_index,
            cancel,
        }
    }

    /// The engine's test: do the clip's settings read the broken file?
    fn reads(&self, clip: &Path) -> Result<(), String> {
        let Some((path, d)) = &self.broken else {
            return Ok(());
        };
        if let (true, Some(d)) = (self.no_index, d) {
            return settings::clip_fit(d, clip, &self.cancel)
                .map(|_| ())
                .map_err(|m| m.0);
        }
        // Other files (Canon .DAT): the diagnosis with the clip must find a repair.
        match general::diagnose_for_job(path, Some(clip)) {
            Ok(j) if j.view.can_repair && j.view.clip_need != ClipNeed::Needed => Ok(()),
            _ => Err("it does not fit these files".into()),
        }
    }
}

/// The first word of a sound description: its codec ("AAC", "PCM").
fn sound_codec(s: &str) -> String {
    s.split([' ', ','])
        .next()
        .unwrap_or("")
        .to_ascii_uppercase()
}

/// May `clip` serve the group? `Ok(why it fits)` or `Err(why not)`, a few plain words each.
/// `exports_ok`: a copy an app exported is accepted (a clip the person chose); the search
/// tries those last.
pub fn check(need: &Need, clip: &Path, probe: &Probe, exports_ok: bool) -> Result<String, String> {
    if settings::is_footagefix_output(clip) {
        return Err("it is a FootageFix output, not a camera original".into());
    }
    if !clip.is_file() {
        return Err("the file is not there".into());
    }
    let d = general::diagnose_for_job(clip, None)
        .map_err(|_| "it is not a video FootageFix can read".to_string())?;
    if d.view.status != "healthy" {
        return Err("it is damaged too".into());
    }
    let exported = d
        .camera
        .as_deref()
        .is_some_and(|c| c.starts_with("Exported with"));
    if exported && !exports_ok {
        return Err("an exported copy, not a camera original".into());
    }
    let cam = fingerprint::camera_group(d.camera.as_deref(), clip, d.mode.as_deref());
    let group = camera_base(&need.camera);
    let named = |c: &str| !fingerprint::is_generic(c) && !c.starts_with("Exported");
    if named(group) && named(&cam) && cam != group {
        return Err(format!("recorded with {cam}"));
    }
    if !named(group) && !fingerprint::is_unknown(group) && named(&cam) {
        // A maker-only group ("Sony camera") takes a clip from that maker only.
        let maker = group
            .trim_end_matches(" camera")
            .trim_end_matches(" device");
        if !(cam.starts_with(maker) || maker == "Apple" && cam.starts_with("iP")) {
            return Err(format!("recorded with {cam}"));
        }
    }
    if let (Some(want), Some(got)) = (&need.mode, &d.mode) {
        if !modes_match(want, got) {
            return Err(format!("{got}; these files are {want}"));
        }
    }
    if let (false, Some(want), Some(got)) = (probe.no_index, &need.sound, &d.view.sound) {
        if sound_codec(want) != sound_codec(got) {
            return Err(format!("its sound is {got}; these files have {want}"));
        }
    }
    probe.reads(clip)?;
    let mut why = match &d.mode {
        Some(m) => format!("Same camera and mode ({m})"),
        None => "Same camera".to_string(),
    };
    why.push_str("; reads these files");
    if exported {
        why.push_str(" (an exported copy)");
    }
    Ok(why)
}

/// Searches for a healthy clip for the group. Stops at the first that passes [`check`].
pub fn search(need: &Need, cancel: Arc<AtomicBool>) -> Search {
    let probe = Probe::new(need, cancel.clone());
    let mut checked = 0;
    let cands = candidates(need);
    // Originals first; exported copies only when no original fits.
    for exports in [false, true] {
        for c in cands.iter() {
            if checked as usize >= MAX_CHECKS || cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Search {
                    found: None,
                    checked,
                };
            }
            match check(need, c, &probe, exports) {
                Ok(why) => {
                    return Search {
                        found: Some(Found {
                            path: c.clone(),
                            why,
                        }),
                        checked: checked + 1,
                    };
                }
                Err(e) if !exports && e.starts_with("an exported copy") => {}
                Err(e) => {
                    checked += 1;
                    eprintln!("[clips] {}: {} not used: {e}", need.camera, name(c));
                }
            }
        }
    }
    Search {
        found: None,
        checked,
    }
}

/// "MVI_0110.MP4: recorded with Sony FX3", for the slot.
pub fn refused(clip: &Path, why: &str) -> String {
    format!("{}: {why}", name(clip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_skip_outputs_and_broken_files_and_put_originals_first() {
        let t = tempfile::tempdir().unwrap();
        let card = t.path().join("Card");
        let dcim = card.join("DCIM").join("100CANON");
        let other = t.path().join("Card").join("Backup");
        std::fs::create_dir_all(&dcim).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let broken = dcim.join("MVI_0001.MP4");
        let original = other.join("MVI_0002.MP4");
        let export = other.join("holiday edit.mp4");
        let output = dcim.join("MVI_0001_repaired.MP4");
        let broken2 = dcim.join("MVI_0003.MP4");
        for p in [&broken, &original, &export, &output, &broken2] {
            std::fs::write(p, b"x").unwrap();
        }
        let need = Need {
            camera: "Canon camera".into(),
            broken: vec![broken.clone()],
            roots: vec![card.clone()],
            skip: [broken2.clone()].into_iter().collect(),
            ..Need::default()
        };
        let c = candidates(&need);
        assert!(!c.contains(&output), "{c:?}");
        assert!(!c.contains(&broken), "{c:?}");
        assert!(!c.contains(&broken2), "{c:?}");
        assert_eq!(c.first(), Some(&original), "{c:?}");
        assert!(c.contains(&export), "{c:?}");
    }

    #[test]
    fn outputs_and_missing_files_are_refused_with_a_reason() {
        let t = tempfile::tempdir().unwrap();
        let need = Need::default();
        let probe = Probe::new(&need, Arc::new(AtomicBool::new(false)));
        let out = t.path().join("A_repaired.MP4");
        std::fs::write(&out, b"x").unwrap();
        let e = check(&need, &out, &probe, true).unwrap_err();
        assert!(e.contains("FootageFix output"), "{e}");
        let e = check(&need, &t.path().join("none.mp4"), &probe, true).unwrap_err();
        assert!(e.contains("not there"), "{e}");
        let junk = t.path().join("junk.mp4");
        std::fs::write(&junk, b"not a video at all").unwrap();
        assert!(check(&need, &junk, &probe, true).is_err());
    }

    #[test]
    fn modes_match_on_what_both_know() {
        assert!(modes_match("HEVC 3840 × 2160", "HEVC 3840 × 2160 59.94p"));
        assert!(modes_match(
            "H.264 1920 × 1080 25p",
            "H.264 1920 × 1080 25p"
        ));
        assert!(!modes_match(
            "H.264 1920 × 1080 25p",
            "H.264 1920 × 1080 50p"
        ));
        assert!(!modes_match("HEVC 3840 × 2160", "H.264 3840 × 2160 25p"));
        assert_eq!(maker_of("GoPro camera · HEVC 3840 × 2160"), Some("GoPro"));
        assert_eq!(maker_of("Unknown · H.264 1920 × 1080 25p"), None);
    }

    #[test]
    fn group_names_lose_their_mode() {
        assert_eq!(
            camera_base("Sony camera · H.264 3840 × 2160 25p"),
            "Sony camera"
        );
        assert_eq!(camera_base("Canon EOS R5"), "Canon EOS R5");
    }
}
