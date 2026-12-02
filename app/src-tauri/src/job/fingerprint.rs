//! The camera group of a file: which camera (or maker) recorded it.
//!
//! The list's camera column, the rail's camera list and the healthy-clip slots all use this one
//! name. It comes from, strongest first:
//!
//! 1. the engine's diagnosis ([`footagefix_core::diagnose::device`]): make and model tags,
//!    Apple's metadata keys, Sony's XML, GoPro firmware, Canon's recovery index, then maker
//!    signals (handler names, compressor names, brands, `gpmd`/`djmd` tracks) and encoder
//!    strings of editing apps;
//! 2. file and folder names: cameras name their files and folders in fixed patterns
//!    (`GX010042.MP4`, `DJI_0042.MP4`, `C0001.MP4`, `DCIM/100GOPRO`);
//! 3. healthy files beside it ([`adopt_from_siblings`]): a damaged file has often lost every tag,
//!    but the healthy clips in its folder, recorded in the same mode, name the camera;
//! 4. otherwise the recording mode: "Unknown · H.264 1920 × 1080 25p", so files from one
//!    unknown camera still group together.

use std::path::Path;

/// The group for files nothing identifies.
pub const UNKNOWN_CAMERA: &str = "Unknown camera";

/// The camera group for a file. `engine` is the diagnosis's camera, if it found one; `mode`
/// is the recording mode ("H.264 1920 × 1080 25p"), used to split the unknown files.
pub fn camera_group(engine: Option<&str>, path: &Path, mode: Option<&str>) -> String {
    if let Some(c) = engine.map(str::trim).filter(|c| !c.is_empty()) {
        return tidy(c);
    }
    if let Some(c) = from_names(path) {
        return c.to_string();
    }
    unknown(mode)
}

/// "Unknown · H.264 1920 × 1080 25p", or "Unknown camera".
pub fn unknown(mode: Option<&str>) -> String {
    match mode.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("Unknown · {m}"),
        None => UNKNOWN_CAMERA.to_string(),
    }
}

/// True for a group that names no camera.
pub fn is_unknown(group: &str) -> bool {
    group.starts_with("Unknown")
}

/// True for a group that names only a maker ("Sony camera", "Apple device"), which a sibling
/// that names the model can sharpen.
pub fn is_generic(group: &str) -> bool {
    is_unknown(group) || group.ends_with(" camera") || group == "Apple device"
}

/// The group shown: a maker-only name gets the recording mode, so one maker's cameras in
/// different modes do not share a healthy-clip slot ("Sony camera · H.264 3840 × 2160 25p").
pub fn shown(group: &str, mode: Option<&str>) -> String {
    match mode.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) if is_generic(group) && !is_unknown(group) => format!("{group} · {m}"),
        _ => group.to_string(),
    }
}

/// One file, for [`adopt_from_siblings`].
pub struct Member<'a> {
    pub folder: &'a str,
    pub mode: Option<&'a str>,
    /// The file's own group, from its own signals.
    pub own: &'a str,
}

/// For each file, the group a healthy file beside it gives it, if any.
///
/// A file with no camera of its own (or only a maker) takes the camera of the files in its
/// folder that have one, when they agree: the files in the same recording mode first, then
/// all of them. Two cameras in the folder in the same mode leave the file as it is.
pub fn adopt_from_siblings(members: &[Member<'_>]) -> Vec<Option<String>> {
    use std::collections::{BTreeSet, HashMap};
    let mut by_folder: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, m) in members.iter().enumerate() {
        by_folder.entry(m.folder).or_default().push(i);
    }
    let mut out = vec![None; members.len()];
    for ids in by_folder.values() {
        for &i in ids {
            let me = &members[i];
            if !is_generic(me.own) {
                continue;
            }
            let named = |same_mode: bool| -> BTreeSet<&str> {
                ids.iter()
                    .map(|&j| &members[j])
                    .filter(|o| !is_generic(o.own))
                    .filter(|o| !same_mode || (me.mode.is_some() && o.mode == me.mode))
                    .map(|o| o.own)
                    .collect()
            };
            let mut pick = named(true);
            if pick.is_empty() {
                pick = named(false);
            }
            // A file with no camera at all takes even a maker-only name from beside it, and a
            // maker-only file whose mode is unknown (its index is gone) takes the same maker's
            // group with the mode, so one camera's files stay in one group.
            let maker = me
                .own
                .trim_end_matches(" camera")
                .trim_end_matches(" device");
            if pick.is_empty() && (is_unknown(me.own) || me.mode.is_none()) {
                // With the sibling's mode, as its own group shows it.
                let shown_names: BTreeSet<String> = ids
                    .iter()
                    .filter(|&&j| j != i)
                    .map(|&j| &members[j])
                    .filter(|o| !is_unknown(o.own))
                    .filter(|o| {
                        is_unknown(me.own) || (o.own.starts_with(maker) && o.mode.is_some())
                    })
                    .map(|o| shown(o.own, o.mode))
                    .collect();
                if shown_names.len() == 1 {
                    out[i] = shown_names.into_iter().next();
                }
                continue;
            }
            if pick.len() == 1 {
                let cam = *pick.iter().next().expect("one");
                // A maker-only name may only be sharpened by the same maker.
                let maker = me
                    .own
                    .trim_end_matches(" camera")
                    .trim_end_matches(" device");
                if is_unknown(me.own)
                    || cam.starts_with(maker)
                    || maker == "Apple" && cam.starts_with("iP")
                {
                    out[i] = Some(cam.to_string());
                }
            }
        }
    }
    out
}

/// For files that share one file type signature anywhere in the job, the camera each file
/// with only a maker (or none) takes: the one model the named files agree on.
///
/// `owns` are the files' own groups. A named file ("Canon EOS 70D") lends its name to a
/// maker-only file of the same maker ("Canon camera") or to an unknown one; two different
/// models with the signature leave every file as it is.
pub fn adopt_by_signature(owns: &[&str]) -> Vec<Option<String>> {
    use std::collections::BTreeSet;
    let named: BTreeSet<&str> = owns
        .iter()
        .copied()
        .filter(|o| !is_generic(o) && !o.starts_with("Exported"))
        .collect();
    let one = (named.len() == 1).then(|| *named.iter().next().expect("one"));
    owns.iter()
        .map(|own| {
            let cam = one?;
            if !is_generic(own) {
                return None;
            }
            let maker = own.trim_end_matches(" camera").trim_end_matches(" device");
            let fits = is_unknown(own)
                || cam.starts_with(maker)
                || maker == "Apple" && cam.starts_with("iP");
            fits.then(|| cam.to_string())
        })
        .collect()
}

/// Shortens the engine's longer names for a list column.
fn tidy(name: &str) -> String {
    if name.starts_with("Apple device") {
        return "Apple device".into();
    }
    // Canon's recovery index says "R5m2"; the body says "R5 Mark II".
    for (short, long) in [("m2", " Mark II"), ("m3", " Mark III"), ("m4", " Mark IV")] {
        if name.starts_with("Canon EOS ") && name.ends_with(short) {
            return format!("{}{long}", &name[..name.len() - short.len()]);
        }
    }
    name.to_string()
}

/// A camera maker from the file name or the folders above it.
pub(crate) fn from_names(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_string_lossy().to_ascii_uppercase();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s, e),
        None => (name.as_str(), ""),
    };
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let after = |prefix: &str, n: usize| stem.strip_prefix(prefix).is_some_and(|r| digits(r, n));

    if ["GX", "GH", "GL", "GP", "GS"].iter().any(|p| after(p, 6)) || after("GOPR", 4) {
        return Some("GoPro camera");
    }
    if stem.starts_with("DJI_") {
        return Some("DJI camera");
    }
    if stem.ends_with("_CANON") {
        return Some("Canon camera");
    }
    if after("MVI_", 4) || ext == "DAT" || ext == "CRM" {
        return Some("Canon camera");
    }
    if after("C", 4) && ext == "MP4" {
        return Some("Sony camera");
    }
    if stem.starts_with("PXL_") {
        return Some("Google Pixel");
    }
    if after("IMG_", 4) && ext == "MOV" {
        return Some("Apple device");
    }
    if after("DSC_", 4) && ext == "MOV" {
        return Some("Nikon camera");
    }
    if ext == "INSV" || ext == "INSP" {
        return Some("Insta360 camera");
    }
    for dir in path.ancestors().skip(1).take(4) {
        let d = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_uppercase())
            .unwrap_or_default();
        if d.ends_with("GOPRO") {
            return Some("GoPro camera");
        }
        if d.ends_with("CANON") || d == "EOS_DIGITAL" || d == "XFVC" {
            return Some("Canon camera");
        }
        if d == "M4ROOT" {
            return Some("Sony camera");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_maker_only_file_with_no_mode_joins_its_makers_group_beside_it() {
        let m = |own, mode| Member {
            folder: "F",
            mode,
            own,
        };
        let got = adopt_from_siblings(&[
            m("Insta360 camera", Some("H.264 2880 × 2880 29.97p")),
            m("Insta360 camera", None),
            m("Insta360 camera", None),
        ]);
        assert_eq!(
            got[1].as_deref(),
            Some("Insta360 camera · H.264 2880 × 2880 29.97p")
        );
    }

    #[test]
    fn one_model_with_the_signature_names_the_maker_only_files() {
        let got = adopt_by_signature(&["Canon EOS 70D", "Canon camera", "Unknown camera"]);
        assert_eq!(
            got,
            vec![
                None,
                Some("Canon EOS 70D".to_string()),
                Some("Canon EOS 70D".to_string())
            ]
        );
        // Another maker's generic name is not overruled.
        assert_eq!(adopt_by_signature(&["DJI FC330", "Nikon camera"])[1], None);
        // Two models with one signature: nothing changes.
        assert_eq!(
            adopt_by_signature(&["GoPro HERO5 Black", "GoPro HERO6 Black", "GoPro camera"]),
            vec![None, None, None]
        );
    }

    use super::*;

    fn group(p: &str) -> String {
        camera_group(None, Path::new(p), None)
    }

    #[test]
    fn names_and_folders_give_the_maker() {
        assert_eq!(group("/c/DCIM/100GOPRO/GX010042.MP4"), "GoPro camera");
        assert_eq!(group("/c/GOPR1234.MP4"), "GoPro camera");
        assert_eq!(group("/c/DJI_20240512_0092_D.MP4"), "DJI camera");
        assert_eq!(group("/c/MVI_4729.MP4"), "Canon camera");
        assert_eq!(group("/c/A001.DAT"), "Canon camera");
        assert_eq!(group("/c/C0042.MP4"), "Sony camera");
        assert_eq!(group("/c/IMG_1473.MOV"), "Apple device");
        assert_eq!(group("/c/VID_X.insv"), "Insta360 camera");
        assert_eq!(group("/c/DCIM/101CANON/clip.mp4"), "Canon camera");
        assert_eq!(group("/c/PRIVATE/M4ROOT/CLIP/x.mp4"), "Sony camera");
        assert_eq!(group("/c/render.mp4"), UNKNOWN_CAMERA);
        assert_eq!(
            camera_group(
                None,
                Path::new("/c/render.mp4"),
                Some("H.264 1920 × 1080 25p")
            ),
            "Unknown · H.264 1920 × 1080 25p"
        );
        assert_eq!(group("/c/A008C100_2605084L_CANON.MXF"), "Canon camera");
        // `IMG_` stills from other makers are not videos; only `.MOV` says Apple.
        assert_eq!(group("/c/IMG_1473.MP4"), UNKNOWN_CAMERA);
    }

    #[test]
    fn the_engine_wins() {
        assert_eq!(
            camera_group(Some("Canon EOS R5"), Path::new("/c/GX010042.MP4"), None),
            "Canon EOS R5"
        );
        assert_eq!(
            camera_group(
                Some("Apple device (iPhone, iPad or Mac)"),
                Path::new("/c/x.mov"),
                None
            ),
            "Apple device"
        );
    }

    #[test]
    fn damaged_files_take_the_camera_of_healthy_files_beside_them() {
        let m = |folder, mode, own| Member { folder, mode, own };
        let v = [
            m("A", Some("H.264 1080 30p"), "iPhone 7"),
            m("A", Some("H.264 1080 30p"), "Unknown · H.264 1080 30p"),
            m("A", None, "Unknown camera"),
            m("A", None, "Apple device"),
            // Two cameras in one mode: no guess.
            m("B", Some("HEVC 4K"), "Sony ILCE-7M4"),
            m("B", Some("HEVC 4K"), "Sony ILCE-7C"),
            m("B", Some("HEVC 4K"), "Unknown camera"),
            // A maker-only name is not replaced by another maker.
            m("C", Some("x"), "Canon EOS R5"),
            m("C", Some("y"), "Sony camera"),
        ];
        let got = adopt_from_siblings(&v);
        assert_eq!(got[0], None);
        assert_eq!(got[1].as_deref(), Some("iPhone 7"));
        assert_eq!(got[2].as_deref(), Some("iPhone 7"));
        assert_eq!(got[3].as_deref(), Some("iPhone 7"));
        assert_eq!(got[6], None);
        assert_eq!(got[8], None);
        let v = [m("D", None, "Apple device"), m("D", None, "Unknown camera")];
        assert_eq!(adopt_from_siblings(&v)[1].as_deref(), Some("Apple device"));
        assert_eq!(tidy("Canon EOS R5m2"), "Canon EOS R5 Mark II");
    }

    /// Camera groups of every video in `FOOTAGEFIX_FP_DIR`, as the job would show them after
    /// reading the folder. Prints the groups and the files still unknown.
    ///
    /// `FOOTAGEFIX_FP_DIR=… cargo test --release -p footagefix-app --lib -- --ignored
    /// --nocapture corpus_camera_groups`
    #[test]
    #[ignore = "needs FOOTAGEFIX_FP_DIR"]
    fn corpus_camera_groups() {
        let Some(dir) = std::env::var_os("FOOTAGEFIX_FP_DIR") else {
            eprintln!("skipped: set FOOTAGEFIX_FP_DIR");
            return;
        };
        fn videos(d: &Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(d) else { return };
            let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            v.sort();
            for p in v {
                if p.is_dir() {
                    videos(&p, out);
                } else if p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.') && crate::job::walk::is_video_name(n))
                {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        videos(Path::new(&dir), &mut files);
        let rows: Vec<(String, Option<String>, String)> = files
            .iter()
            .map(|p| {
                let d = crate::engine::general::diagnose_for_job(p, None).ok();
                let mode = d.as_ref().and_then(|d| d.mode.clone());
                let own = camera_group(
                    d.as_ref().and_then(|d| d.camera.as_deref()),
                    p,
                    mode.as_deref(),
                );
                (p.parent().unwrap().display().to_string(), mode, own)
            })
            .collect();
        let members: Vec<Member<'_>> = rows
            .iter()
            .map(|(f, m, o)| Member {
                folder: f,
                mode: m.as_deref(),
                own: o,
            })
            .collect();
        let adopted = adopt_from_siblings(&members);
        let mut groups: std::collections::BTreeMap<String, usize> = Default::default();
        let (mut unknown, mut own_unknown) = (0, 0);
        for (i, (_, _, own)) in rows.iter().enumerate() {
            let g = shown(
                &adopted[i].clone().unwrap_or_else(|| own.clone()),
                rows[i].1.as_deref(),
            );
            if is_unknown(own) {
                own_unknown += 1;
            }
            if is_unknown(&g) {
                unknown += 1;
                println!("UNKNOWN {}", files[i].display());
                if std::env::var_os("FOOTAGEFIX_FP_DEBUG").is_some() {
                    for (j, r) in rows.iter().enumerate() {
                        if r.0 == rows[i].0 {
                            println!("    {:?} | {} | {:?}", files[j].file_name(), r.2, r.1);
                        }
                    }
                }
            }
            *groups.entry(g).or_default() += 1;
        }
        for (g, n) in &groups {
            println!("{n:5}  {g}");
        }
        println!(
            "files {}  groups {}  unknown {} (before siblings {})",
            files.len(),
            groups.len(),
            unknown,
            own_unknown
        );
    }
}
