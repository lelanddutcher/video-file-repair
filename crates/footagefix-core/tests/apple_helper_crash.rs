//! A helper that dies gives "unknown", never "won't play" (playability design, PR 5 and 7).
//!
//! This test points the system check at a program that exits at once, as a crashed helper
//! does. It is its own test binary because the helper setting is process-wide.

#![cfg(any(target_os = "macos", windows))]

mod common;

use footagefix_core::playability::{PlayerFamily, Plays, WhyUnknown, apple};

#[cfg(windows)]
#[test]
fn a_media_foundation_helper_that_dies_gives_unknown() {
    let Some(path) = common::fixtures::make("h264_aac_faststart.mp4") else {
        eprintln!("skipped: no ffmpeg to make fixtures");
        return;
    };
    // `where.exe` exits at once on the helper's arguments.
    apple::set_helper(r"C:\Windows\System32\where.exe".into());
    let r = footagefix_core::playability::media_foundation::check(&path, None)
        .expect("a result on Windows");
    assert_eq!(r.family, PlayerFamily::WindowsMedia);
    assert!(
        matches!(
            r.plays,
            Plays::Unknown {
                why: WhyUnknown::ToolCannotCheck(_)
            }
        ),
        "{r:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_helper_that_dies_gives_unknown() {
    let Some(path) = common::fixtures::make("h264_aac_faststart.mp4") else {
        eprintln!("skipped: no ffmpeg to make fixtures");
        return;
    };
    apple::set_helper("/usr/bin/false".into());
    let [plain, pro] = apple::check(&path, None, None).expect("a result on macOS");
    for (r, f) in [(plain, PlayerFamily::Apple), (pro, PlayerFamily::ApplePro)] {
        assert_eq!(r.family, f);
        assert!(
            matches!(
                r.plays,
                Plays::Unknown {
                    why: WhyUnknown::ToolCannotCheck(_)
                }
            ),
            "{r:?}"
        );
        assert!(r.source.is_measured());
    }
}
