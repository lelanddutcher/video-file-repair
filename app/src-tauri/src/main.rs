//! Entry point of the desktop app. All the code lives in the library (`lib.rs`).

// On Windows, do not open a console window next to the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    // First: the shared engine names this app in messages and temporary files.
    footagefix_core::init();
    // The app starts itself again as the Apple check's helper (`playability::apple`).
    if footagefix_core::playability::apple::serve_if_asked() {
        return ExitCode::SUCCESS;
    }
    // The app starts itself again as the server of private agent mode, and an agent's program
    // starts it as `agent connect` (agent.rs). Neither opens a window.
    footagefix_app_lib::engine::use_bundled_tools();
    if let Some(code) = footagefix_agent::cli::run_if_asked() {
        return code;
    }
    footagefix_app_lib::run();
    ExitCode::SUCCESS
}
