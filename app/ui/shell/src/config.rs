//! What differs between the apps that use this shell. FootageFix and DATfix each pass one
//! `AppConfig` to [`crate::mount`]; everything else is shared (SCOPE §3.4, option A).

/// One app's settings for the shell.
#[derive(Clone, Debug)]
pub struct AppConfig {
    /// The product name in the title bar.
    pub name: &'static str,
    /// The icon file next to `index.html`.
    pub icon: &'static str,
    /// What the files are called: "videos" (FootageFix), "recordings" (DATfix).
    pub noun: &'static str,
    /// The empty screen's heading and line.
    pub drop_title: &'static str,
    pub drop_line: &'static str,
    /// Show the camera list and camera groups (DATfix has one maker).
    pub cameras: bool,
    /// The fallback output folder, as the Settings pop-over names it.
    pub fallback_label: &'static str,
    /// What "Show in Finder" is called on this computer.
    pub reveal_label: &'static str,
}

impl AppConfig {
    /// FootageFix's configuration.
    pub fn footagefix() -> AppConfig {
        AppConfig {
            name: "FootageFix",
            icon: "icon.svg",
            noun: "videos",
            drop_title: "Drop videos or folders",
            drop_line: "Any camera. Folders are scanned inside out.",
            cameras: true,
            fallback_label: fallback_label(),
            reveal_label: reveal_label(),
        }
    }
}

/// The system's video folder as people know it: "Movies/FootageFix" on macOS,
/// "Videos\\FootageFix" on Windows (the back-end uses the same folder, `video_dir`).
pub fn fallback_label() -> &'static str {
    let ua = web_sys::window()
        .and_then(|w| w.navigator().user_agent().ok())
        .unwrap_or_default();
    if ua.contains("Windows") {
        "Videos\\FootageFix"
    } else {
        "Movies/FootageFix"
    }
}

/// "Show in Finder" on macOS, "Show in Explorer" on Windows.
pub fn reveal_label() -> &'static str {
    let ua = web_sys::window()
        .and_then(|w| w.navigator().user_agent().ok())
        .unwrap_or_default();
    if ua.contains("Windows") {
        "Show in Explorer"
    } else {
        "Show in Finder"
    }
}

/// True on macOS, where the title bar is drawn by the page (overlay style).
pub fn is_mac() -> bool {
    web_sys::window()
        .and_then(|w| w.navigator().user_agent().ok())
        .is_some_and(|ua| ua.contains("Mac OS X"))
}
