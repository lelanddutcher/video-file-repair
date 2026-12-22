//! Entry point of the desktop app. All the code lives in the library (`lib.rs`).

// On Windows, do not open a console window next to the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // First: the shared engine names this app in messages and temporary files.
    footagefix_core::init();
    // The app starts itself again as the Apple check's helper (`playability::apple`).
    if footagefix_core::playability::apple::serve_if_asked() {
        return;
    }
    footagefix_app_lib::run();
}
