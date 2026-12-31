//! The menu bar: File, Edit, View, Job and Help (and the app menu on macOS).
//!
//! Each item has a stable id. A few items are handled here, because they need the system:
//! the open dialogs, Open Recent, page zoom, links and the update check. Every other item is
//! sent to the page as a `menu` event with its id, and the page does what its button or key
//! does (`app/ui/shell/src/menu.rs`). The page tells this module what the job can do now
//! ([`MenuState`]), so items that cannot act are greyed out and "Pause" reads "Resume" when
//! the repair is paused.
//!
//! Shortcuts follow each system: ⌘ on macOS and Ctrl on Windows (`CmdOrCtrl`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use job_protocol::{t, tf};
use serde::Deserialize;
use tauri::menu::{
    AboutMetadata, IsMenuItem, Menu, MenuItem, MenuItemBuilder, PredefinedMenuItem, Submenu,
    SubmenuBuilder,
};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, Wry};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::job::JobHandle;
use crate::updater;

/// The page event that carries a menu item's id.
pub const EVENT: &str = "menu";

/// Folders and files in File → Open Recent, at most.
const RECENT_MAX: usize = 10;

/// Page zoom steps for View → Zoom In and Zoom Out.
const ZOOMS: [f64; 9] = [0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75];

/// The user guide and the issue form, in the public repository.
const GUIDE_URL: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/blob/main/docs/user/guide.md"
);
const AGENT_URL: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/blob/main/docs/user/agent.md"
);
const ISSUE_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues/new/choose");

/// Opens a page of the user guide in the browser. The page names it; the address is made here.
#[tauri::command]
pub fn open_page(app: AppHandle, page: String) {
    let url = match page.as_str() {
        "rescue" => format!("{GUIDE_URL}#what-to-do-right-now"),
        "agent" => AGENT_URL.to_string(),
        "agent-boundary" => format!("{AGENT_URL}#keep-the-agent-away-from-the-files"),
        _ => GUIDE_URL.to_string(),
    };
    let _ = app.opener().open_url(url, None::<&str>);
}

/// What the job can do now, from the page.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MenuState {
    /// The job holds files.
    pub files: bool,
    /// Files are ready to repair.
    pub ready: bool,
    pub repairing: bool,
    pub paused: bool,
    /// Files failed or could not be read.
    pub failed: bool,
    /// A file is selected.
    pub selected: bool,
    /// Something was repaired (there is an output to show).
    pub output: bool,
    /// Damaged files can be moved, or moved ones put back.
    #[serde(default)]
    pub movable: bool,
}

impl MenuState {
    /// The items to grey out and the "Pause" item's text.
    fn enabled(&self) -> Vec<(&'static str, bool)> {
        vec![
            ("reveal-output", self.output || self.selected),
            ("export-csv", self.files),
            ("export-json", self.files),
            ("select-all", true),
            ("copy-details", self.selected),
            ("toggle-inspector", self.files),
            ("repair", self.ready && !self.repairing),
            ("pause-resume", self.repairing),
            ("stop", self.repairing),
            ("retry-failed", self.failed && !self.repairing),
            ("move-damaged", self.movable),
        ]
    }

    fn pause_text(&self) -> &'static str {
        if self.paused {
            t!("Resume")
        } else {
            t!("Pause")
        }
    }
}

/// The menu's live parts: items whose state changes, Open Recent, the page zoom.
pub struct Menus {
    items: Mutex<HashMap<&'static str, MenuItem<Wry>>>,
    recent_menu: Mutex<Option<Submenu<Wry>>>,
    recent: Mutex<Vec<PathBuf>>,
    recent_file: PathBuf,
    zoom: Mutex<f64>,
    /// The last state the page reported.
    state: Mutex<MenuState>,
}

impl Menus {
    pub fn new(config_dir: &Path) -> Menus {
        let recent_file = config_dir.join("recent.json");
        let recent = std::fs::read(&recent_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<PathBuf>>(&b).ok())
            .unwrap_or_default();
        Menus {
            items: Mutex::new(HashMap::new()),
            recent_menu: Mutex::new(None),
            recent: Mutex::new(recent),
            recent_file,
            zoom: Mutex::new(1.0),
            state: Mutex::new(MenuState::default()),
        }
    }
}

/// Adds paths to the front of Open Recent (newest first, no repeats).
pub fn push_recent(list: &mut Vec<PathBuf>, paths: &[PathBuf]) {
    for p in paths.iter().rev() {
        list.retain(|q| q != p);
        list.insert(0, p.clone());
    }
    list.truncate(RECENT_MAX);
}

/// How Open Recent names a path: "clips — rail-cams" (the name, then its folder).
pub fn recent_label(p: &Path) -> String {
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string());
    match p.parent().and_then(|d| d.file_name()) {
        Some(parent) => format!("{name} — {}", parent.to_string_lossy()),
        None => name,
    }
}

/// The next page zoom step up (`dir` 1) or down (-1) from `now`.
pub fn zoom_step(now: f64, dir: i32) -> f64 {
    let i = ZOOMS
        .iter()
        .position(|z| (z - now).abs() < 0.01)
        .unwrap_or(4) as i32;
    ZOOMS[(i + dir).clamp(0, ZOOMS.len() as i32 - 1) as usize]
}

/// Remembers paths the person opened, for File → Open Recent.
pub fn remember(app: &AppHandle, paths: &[PathBuf]) {
    let Some(m) = app.try_state::<Menus>() else {
        return;
    };
    let list = {
        let mut l = m.recent.lock().unwrap_or_else(|e| e.into_inner());
        push_recent(&mut l, paths);
        l.clone()
    };
    if let Ok(b) = serde_json::to_vec(&list) {
        let _ = std::fs::write(&m.recent_file, b);
    }
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(m) = app2.try_state::<Menus>() {
            let _ = fill_recent(&app2, &m);
        }
    });
}

fn item<R: Runtime>(
    app: &AppHandle<R>,
    id: &'static str,
    text: &str,
    keys: Option<&str>,
) -> tauri::Result<MenuItem<R>> {
    let mut b = MenuItemBuilder::with_id(id, text);
    if let Some(k) = keys {
        b = b.accelerator(k);
    }
    b.build(app)
}

/// Builds the menu bar and sets it on the app: at start, and again when the language changes.
pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let mac = cfg!(target_os = "macos");
    let mut live: HashMap<&'static str, MenuItem<Wry>> = HashMap::new();
    let mut keep = |i: MenuItem<Wry>, id: &'static str| {
        live.insert(id, i.clone());
        i
    };

    // File
    let recent = SubmenuBuilder::new(app, t!("Open Recent")).build()?;
    let reveal = if mac {
        t!("Show Output in Finder")
    } else {
        t!("Show Output in Explorer")
    };
    let file = SubmenuBuilder::new(app, t!("File"))
        .item(&item(
            app,
            "open-folder",
            t!("Open Folder…"),
            Some("CmdOrCtrl+O"),
        )?)
        .item(&recent)
        .item(&item(
            app,
            "add-files",
            t!("Add Files…"),
            Some("CmdOrCtrl+Shift+O"),
        )?)
        .separator()
        .item(&keep(
            item(app, "reveal-output", reveal, Some("Alt+CmdOrCtrl+R"))?,
            "reveal-output",
        ))
        .item(&keep(
            item(
                app,
                "export-csv",
                t!("Export Report as CSV…"),
                Some("CmdOrCtrl+E"),
            )?,
            "export-csv",
        ))
        .item(&keep(
            item(
                app,
                "export-json",
                t!("Export Report as JSON…"),
                Some("CmdOrCtrl+Shift+E"),
            )?,
            "export-json",
        ))
        .separator();
    // Settings live in the app menu on macOS, and in File on Windows.
    let file = if mac {
        file
    } else {
        file.item(&item(app, "settings", t!("Settings…"), Some("Ctrl+,"))?)
            .separator()
    };
    let file = file
        .item(&PredefinedMenuItem::close_window(
            app,
            Some(t!("Close Window")),
        )?)
        .build()?;

    // Edit: on macOS the text items must be in the menu for ⌘C and ⌘V to work in text fields;
    // on Windows the web view handles them itself.
    let mut edit = SubmenuBuilder::new(app, t!("Edit"));
    if mac {
        edit = edit
            .item(&PredefinedMenuItem::undo(app, Some(t!("Undo")))?)
            .item(&PredefinedMenuItem::redo(app, Some(t!("Redo")))?)
            .separator()
            .item(&PredefinedMenuItem::cut(app, Some(t!("Cut")))?)
            .item(&PredefinedMenuItem::copy(app, Some(t!("Copy")))?)
            .item(&PredefinedMenuItem::paste(app, Some(t!("Paste")))?)
            .separator();
    }
    let edit = edit
        .item(&keep(
            item(app, "select-all", t!("Select All"), Some("CmdOrCtrl+A"))?,
            "select-all",
        ))
        .item(&keep(
            item(
                app,
                "copy-details",
                t!("Copy Details"),
                Some("CmdOrCtrl+Shift+C"),
            )?,
            "copy-details",
        ))
        .separator()
        .item(&item(app, "find", t!("Find…"), Some("CmdOrCtrl+F"))?)
        .build()?;

    // View
    let theme = SubmenuBuilder::new(app, t!("Theme"))
        .item(&item(app, "theme-light", t!("Light"), None)?)
        .item(&item(app, "theme-dark", t!("Dark"), None)?)
        .build()?;
    let sidebar_keys = if mac { "Ctrl+Cmd+S" } else { "Ctrl+Alt+S" };
    let mut view = SubmenuBuilder::new(app, t!("View"))
        .item(&item(
            app,
            "view-strips",
            t!("Strips"),
            Some("CmdOrCtrl+1"),
        )?)
        .item(&item(app, "view-list", t!("List"), Some("CmdOrCtrl+2"))?)
        .separator()
        .item(&item(
            app,
            "density-up",
            t!("Denser Rows"),
            Some("Alt+CmdOrCtrl+="),
        )?)
        .item(&item(
            app,
            "density-down",
            t!("Roomier Rows"),
            Some("Alt+CmdOrCtrl+-"),
        )?)
        .item(&theme)
        .separator()
        .item(&item(
            app,
            "toggle-sidebar",
            t!("Show or Hide Sidebar"),
            Some(sidebar_keys),
        )?)
        .item(&keep(
            item(
                app,
                "toggle-inspector",
                t!("Show or Hide Inspector"),
                Some("Alt+CmdOrCtrl+I"),
            )?,
            "toggle-inspector",
        ))
        .separator()
        .item(&item(
            app,
            "zoom-reset",
            t!("Actual Size"),
            Some("CmdOrCtrl+0"),
        )?)
        .item(&item(app, "zoom-in", t!("Zoom In"), Some("CmdOrCtrl+="))?)
        .item(&item(app, "zoom-out", t!("Zoom Out"), Some("CmdOrCtrl+-"))?);
    if mac {
        view = view.separator().item(&PredefinedMenuItem::fullscreen(
            app,
            Some(t!("Toggle Full Screen")),
        )?);
    }
    let view = view.build()?;

    // Job
    let job = SubmenuBuilder::new(app, t!("Job"))
        .item(&keep(
            item(app, "repair", t!("Repair All"), Some("CmdOrCtrl+R"))?,
            "repair",
        ))
        .item(&keep(
            item(app, "pause-resume", t!("Pause"), Some("Alt+CmdOrCtrl+P"))?,
            "pause-resume",
        ))
        .item(&keep(
            item(app, "stop", t!("Stop"), Some("CmdOrCtrl+."))?,
            "stop",
        ))
        .separator()
        .item(&keep(
            item(
                app,
                "retry-failed",
                t!("Retry Failed"),
                Some("CmdOrCtrl+Shift+R"),
            )?,
            "retry-failed",
        ))
        .item(&keep(
            item(app, "move-damaged", t!("Move Damaged Files…"), None)?,
            "move-damaged",
        ))
        .separator()
        .item(&item(app, "agent", t!("Private Agent Mode…"), None)?)
        .build()?;

    // Help
    let guide_keys = if mac { "CmdOrCtrl+Shift+/" } else { "F1" };
    let mut help = SubmenuBuilder::new(app, t!("Help"))
        .item(&item(app, "walkthrough", t!("Show Walkthrough"), None)?)
        .item(&item(
            app,
            "user-guide",
            t!("FootageFix User Guide"),
            Some(guide_keys),
        )?)
        .item(&item(
            app,
            "advice",
            t!("What to Do with a Damaged Card…"),
            None,
        )?)
        .item(&item(app, "report-issue", t!("Report an Issue…"), None)?);
    let updates = MenuItemBuilder::with_id("check-updates", t!("Check for Updates…"))
        .enabled(updater::available())
        .build(app)?;
    if !mac {
        help = help.separator().item(&updates);
    }
    let help = help.build()?;

    let mut parts: Vec<Box<dyn IsMenuItem<Wry>>> = Vec::new();
    if mac {
        let name = app.package_info().name.clone();
        let about = AboutMetadata {
            name: Some(name.clone()),
            version: Some(app.package_info().version.to_string()),
            ..Default::default()
        };
        let app_menu = SubmenuBuilder::new(app, &name)
            .item(&PredefinedMenuItem::about(
                app,
                Some(&tf!("About {app}", app = name)),
                Some(about),
            )?)
            .item(&updates)
            .separator()
            .item(&item(
                app,
                "settings",
                t!("Settings…"),
                Some("CmdOrCtrl+,"),
            )?)
            .separator()
            .item(&PredefinedMenuItem::services(app, Some(t!("Services")))?)
            .separator()
            .item(&PredefinedMenuItem::hide(
                app,
                Some(&tf!("Hide {app}", app = name)),
            )?)
            .item(&PredefinedMenuItem::hide_others(
                app,
                Some(t!("Hide Others")),
            )?)
            .item(&PredefinedMenuItem::show_all(app, Some(t!("Show All")))?)
            .separator()
            .item(&PredefinedMenuItem::quit(
                app,
                Some(&tf!("Quit {app}", app = name)),
            )?)
            .build()?;
        parts.push(Box::new(app_menu));
    }
    parts.push(Box::new(file));
    parts.push(Box::new(edit));
    parts.push(Box::new(view));
    parts.push(Box::new(job));
    if mac {
        let window = SubmenuBuilder::new(app, t!("Window"))
            .item(&PredefinedMenuItem::minimize(app, Some(t!("Minimize")))?)
            .item(&PredefinedMenuItem::maximize(app, Some(t!("Zoom")))?)
            .build()?;
        parts.push(Box::new(window));
    }
    parts.push(Box::new(help));
    let refs: Vec<&dyn IsMenuItem<Wry>> = parts.iter().map(|p| p.as_ref()).collect();
    let menu = Menu::with_items(app, &refs)?;
    app.set_menu(menu)?;

    let m = app.state::<Menus>();
    *m.items.lock().unwrap_or_else(|e| e.into_inner()) = live;
    *m.recent_menu.lock().unwrap_or_else(|e| e.into_inner()) = Some(recent);
    fill_recent(app, &m)?;
    let state = *m.state.lock().unwrap_or_else(|e| e.into_inner());
    apply_state(&m, &state);
    Ok(())
}

/// Rebuilds File → Open Recent from the saved list.
fn fill_recent(app: &AppHandle, m: &Menus) -> tauri::Result<()> {
    let Some(sub) = m
        .recent_menu
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    else {
        return Ok(());
    };
    for old in sub.items()? {
        sub.remove(&old)?;
    }
    let list = m.recent.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if list.is_empty() {
        let none = MenuItemBuilder::with_id("recent-none", t!("No Recent Folders"))
            .enabled(false)
            .build(app)?;
        sub.append(&none)?;
        return Ok(());
    }
    for (i, p) in list.iter().enumerate() {
        let it = MenuItemBuilder::with_id(format!("recent:{i}"), recent_label(p)).build(app)?;
        sub.append(&it)?;
    }
    sub.append(&PredefinedMenuItem::separator(app)?)?;
    sub.append(&MenuItemBuilder::with_id("recent-clear", t!("Clear Menu")).build(app)?)?;
    Ok(())
}

fn apply_state(m: &Menus, s: &MenuState) {
    let items = m.items.lock().unwrap_or_else(|e| e.into_inner());
    for (id, on) in s.enabled() {
        if let Some(i) = items.get(id) {
            let _ = i.set_enabled(on);
        }
    }
    if let Some(i) = items.get("pause-resume") {
        let _ = i.set_text(s.pause_text());
    }
}

/// The page reports what the job can do now.
#[tauri::command]
pub fn menu_state(app: AppHandle, menus: State<'_, Menus>, state: MenuState) {
    let _ = &menus;
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(m) = app2.try_state::<Menus>() {
            *m.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
            apply_state(&m, &state);
        }
    });
}

/// A menu item was chosen.
pub fn handle(app: &AppHandle, id: &str) {
    match id {
        "open-folder" | "add-files" => {
            let folders = id == "open-folder";
            let app = app.clone();
            std::thread::spawn(move || {
                let picked = choose(&app, folders);
                if !picked.is_empty() {
                    remember(&app, &picked);
                    app.state::<JobHandle>().add_paths(picked);
                }
            });
        }
        "recent-clear" => {
            if let Some(m) = app.try_state::<Menus>() {
                m.recent.lock().unwrap_or_else(|e| e.into_inner()).clear();
                let _ = std::fs::write(&m.recent_file, b"[]");
                let _ = fill_recent(app, &m);
            }
        }
        _ if id.starts_with("recent:") => {
            let Some(m) = app.try_state::<Menus>() else {
                return;
            };
            let path = id[7..].parse::<usize>().ok().and_then(|i| {
                m.recent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(i)
                    .cloned()
            });
            if let Some(p) = path {
                if p.exists() {
                    remember(app, std::slice::from_ref(&p));
                    app.state::<JobHandle>().add_paths(vec![p]);
                } else {
                    let _ = app.emit(EVENT, "recent-missing");
                }
            }
        }
        "zoom-in" | "zoom-out" | "zoom-reset" => {
            let Some(m) = app.try_state::<Menus>() else {
                return;
            };
            let mut z = m.zoom.lock().unwrap_or_else(|e| e.into_inner());
            *z = match id {
                "zoom-in" => zoom_step(*z, 1),
                "zoom-out" => zoom_step(*z, -1),
                _ => 1.0,
            };
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_zoom(*z);
            }
        }
        "user-guide" => {
            let _ = app.opener().open_url(GUIDE_URL, None::<&str>);
        }
        "report-issue" => {
            let _ = app.opener().open_url(ISSUE_URL, None::<&str>);
        }
        "check-updates" => updater::check_now(app),
        // Everything else is what a button or key on the page does.
        _ => {
            let _ = app.emit(EVENT, id);
        }
    }
}

/// The system's "Choose folders" or "Choose files" dialog. Blocks; call off the main thread.
pub fn choose<R: Runtime>(app: &AppHandle<R>, folders: bool) -> Vec<PathBuf> {
    let d = app.dialog().file();
    let got = if folders {
        d.set_title(t!("Choose folders to repair"))
            .blocking_pick_folders()
    } else {
        d.set_title(t!("Choose videos to repair"))
            .blocking_pick_files()
    };
    got.unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_keeps_the_newest_first_without_repeats() {
        let mut l: Vec<PathBuf> = (0..12).map(|i| PathBuf::from(format!("/m/f{i}"))).collect();
        l.truncate(RECENT_MAX);
        push_recent(&mut l, &[PathBuf::from("/m/f3"), PathBuf::from("/m/new")]);
        assert_eq!(l[0], PathBuf::from("/m/f3"));
        assert_eq!(l[1], PathBuf::from("/m/new"));
        assert_eq!(l.len(), RECENT_MAX);
        assert_eq!(
            l.iter()
                .filter(|p| p.as_path() == Path::new("/m/f3"))
                .count(),
            1
        );
        assert_eq!(recent_label(Path::new("/m/card/clips")), "clips — card");
    }

    #[test]
    fn items_are_greyed_out_when_they_cannot_act() {
        let idle = MenuState::default();
        let off: Vec<&str> = idle
            .enabled()
            .into_iter()
            .filter(|(_, on)| !on)
            .map(|(i, _)| i)
            .collect();
        assert!(
            off.contains(&"repair") && off.contains(&"pause-resume") && off.contains(&"export-csv")
        );
        assert!(off.contains(&"move-damaged"));
        let running = MenuState {
            files: true,
            repairing: true,
            paused: true,
            ..MenuState::default()
        };
        let on: HashMap<_, _> = running.enabled().into_iter().collect();
        assert!(on["pause-resume"] && on["stop"] && !on["repair"]);
        assert_eq!(running.pause_text(), "Resume");
    }

    #[test]
    fn zoom_steps_stop_at_the_ends() {
        assert_eq!(zoom_step(1.0, 1), 1.1);
        assert_eq!(zoom_step(1.0, -1), 0.9);
        assert_eq!(zoom_step(1.75, 1), 1.75);
        assert_eq!(zoom_step(0.67, -1), 0.67);
    }
}
