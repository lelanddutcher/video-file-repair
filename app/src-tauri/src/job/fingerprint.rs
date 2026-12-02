//! The camera group of a file: which camera (or maker) recorded it.
//!
//! The list's camera column, the rail's camera list and the healthy-clip slots all use this one
//! name. The engine's diagnosis names the camera when the file says so (Canon records, maker
//! boxes, brands). A broken file often says nothing, so file and folder names fill in: cameras
//! name their files and folders in fixed patterns (`GX010042.MP4`, `DCIM/100GOPRO`).

use std::path::Path;

/// The group for files nothing identifies.
pub const UNKNOWN_CAMERA: &str = "Unknown camera";

/// The camera group for a file. `engine` is the diagnosis's camera, if it found one.
pub fn camera_group(engine: Option<&str>, path: &Path) -> String {
    if let Some(c) = engine.map(str::trim).filter(|c| !c.is_empty()) {
        return tidy(c);
    }
    from_names(path).unwrap_or(UNKNOWN_CAMERA).to_string()
}

/// Shortens the engine's longer names for a list column.
fn tidy(name: &str) -> String {
    if name.starts_with("Apple device") {
        return "Apple device".into();
    }
    name.to_string()
}

/// A camera maker from the file name or the folders above it.
fn from_names(path: &Path) -> Option<&'static str> {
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
    use super::*;

    fn group(p: &str) -> String {
        camera_group(None, Path::new(p))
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
        // `IMG_` stills from other makers are not videos; only `.MOV` says Apple.
        assert_eq!(group("/c/IMG_1473.MP4"), UNKNOWN_CAMERA);
    }

    #[test]
    fn the_engine_wins() {
        assert_eq!(
            camera_group(Some("Canon EOS R5"), Path::new("/c/GX010042.MP4")),
            "Canon EOS R5"
        );
        assert_eq!(
            camera_group(
                Some("Apple device (iPhone, iPad or Mac)"),
                Path::new("/c/x.mov")
            ),
            "Apple device"
        );
    }
}
