//! The FootageFix desktop app.
//!
//! How the pieces fit:
//!
//! - `engine.rs` calls the repair engine (`footagefix-core`) and turns its results into plain-words
//!   types for the page. It and its child module `engine/card.rs` (card recovery) are the only
//!   files that use `footagefix-core`.
//! - `commands.rs` holds the functions the web page calls. Slow work runs on a background
//!   thread; progress goes back to the page through a Tauri `Channel`.
//! - `menu.rs` builds the menu bar and routes its items to the page or the system.
//! - `updater.rs` checks for new versions (Sparkle on macOS, WinSparkle on Windows).
//! - `job/` holds the job model behind the main screen: the files of one drop, the walk,
//!   diagnose and repair workers, the event stream and the saved job (`job/mod.rs`).
//! - `agent.rs` holds private agent mode: it starts the server in a process of its own and shows
//!   what it says (docs/design/agent-privacy.md).
//! - `run()` below builds the window and wires everything together.
//!
//! The app's name lives in one place: `productName` in `tauri.conf.json`. The window title and
//! the page heading are read from it at start-up.

// `AppError` carries several strings for the page, so clippy calls it "large". Errors are rare
// and end up as JSON for the UI; boxing them would only add noise.
#![allow(clippy::result_large_err)]

pub mod agent;
pub mod commands;
pub mod engine;
pub mod job;
pub mod menu;
pub mod os;
pub mod updater;

use std::time::{Duration, Instant};

use tauri::{Manager, RunEvent, WindowEvent};

use commands::AppState;
use job::JobHandle;
use job::media::Media;

/// Starts the app. Called from `main.rs`.
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .manage(AppState::default())
        .manage(job::player::Player::default())
        // Preview frames from the disk cache: `thumb://localhost/<key>/<i>` (macOS, Linux),
        // `http://thumb.localhost/<key>/<i>` (Windows). See `job/media.rs`.
        .register_asynchronous_uri_scheme_protocol("thumb", |ctx, request, responder| {
            let media = ctx.app_handle().state::<Media>().inner().clone();
            let path = request.uri().path().to_string();
            std::thread::spawn(move || {
                let res = match media.serve(&path) {
                    Some(jpeg) => tauri::http::Response::builder()
                        .header("Content-Type", "image/jpeg")
                        // The key changes when the file changes, so a frame never goes stale.
                        .header("Cache-Control", "max-age=31536000, immutable")
                        .header("Access-Control-Allow-Origin", "*")
                        .body(jpeg),
                    None => tauri::http::Response::builder()
                        .status(404)
                        .body(Vec::new()),
                };
                if let Ok(r) = res {
                    responder.respond(r);
                }
            });
        })
        .setup(|app| {
            // Decode checks use the ffmpeg that ships next to the app (docs/dev/ffmpeg-bundling.md).
            engine::use_bundled_tools();
            // The job: reopened from disk when the last one did not finish.
            let paths = app.path();
            let data = paths
                .app_data_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("FootageFix"));
            let config = paths.app_config_dir().unwrap_or_else(|_| data.clone());
            let fallback = paths
                .video_dir()
                .or_else(|_| paths.home_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .join(&app.package_info().name);
            // Test hook: FOOTAGEFIX_DEV_JOB_DIR keeps a scripted run's job apart from the real one.
            let job_dir = std::env::var_os("FOOTAGEFIX_DEV_JOB_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| data.join("job"));
            let agent_folder = fallback.clone();
            let job = JobHandle::start(job_dir, config.join("settings.json"), fallback);
            // Previews: in the cache folder; one worker only while repairs run.
            let cache = std::env::var_os("FOOTAGEFIX_DEV_CACHE_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    paths
                        .app_cache_dir()
                        .unwrap_or_else(|_| std::env::temp_dir().join("FootageFix"))
                        .join("previews")
                });
            let busy_job = job.clone();
            let media = Media::start(cache, Box::new(move || busy_job.busy() > 0));
            if std::env::var_os("FOOTAGEFIX_PREVIEW_CAP_MB").is_none() {
                let mb = job.settings().preview_cache_mb as u64;
                media.cache().set_cap(mb.clamp(50, 20_000) << 20);
            }
            app.manage(media);
            // Updates: Sparkle or WinSparkle, when this build carries one.
            updater::start(app.handle(), job.settings().check_updates);
            // The menu bar (after the updater, which decides whether "Check for Updates" works).
            app.manage(menu::Menus::new(&config));
            menu::install(app.handle())?;
            // Private agent mode. Nothing of it is saved in the app's own folders.
            let settings = job.clone();
            let program = std::env::current_exe().unwrap_or_default();
            app.manage(agent::Agent::new(program, agent_folder, move || {
                settings.settings().keep_awake
            }));
            // Dock or taskbar progress, keep awake, the notification at the end.
            job.set_os_hook(os::hook(app.handle().clone()));
            app.manage(job);
            let window = app
                .get_webview_window("main")
                .expect("tauri.conf.json defines a window labelled \"main\"");
            window.set_title(&app.package_info().name)?;
            // Test hook for screenshots: FOOTAGEFIX_DEV_THEME=dark or light forces the theme.
            match std::env::var("FOOTAGEFIX_DEV_THEME").as_deref() {
                Ok("dark") => window.set_theme(Some(tauri::Theme::Dark))?,
                Ok("light") => window.set_theme(Some(tauri::Theme::Light))?,
                _ => {}
            }
            // Test hook: keep a script-driven window in front, so the web view keeps drawing
            // (macOS stops painting hidden windows) and screenshots show the current screen.
            if std::env::var_os("FOOTAGEFIX_DEV_AUTORUN").is_some() {
                // Test hook: FOOTAGEFIX_DEV_WINDOW=1024x700 sets the window size (screenshots).
                if let Some((w, h)) = std::env::var("FOOTAGEFIX_DEV_WINDOW").ok().and_then(|v| {
                    let (w, h) = v.split_once('x')?;
                    Some((w.parse::<f64>().ok()?, h.parse::<f64>().ok()?))
                }) {
                    window.set_size(tauri::LogicalSize::new(w, h))?;
                }
                window.set_always_on_top(true)?;
                let _ = window.set_focus();
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window during a repair: stop the job first, so the engine can delete
            // its temporary file, then quit.
            // The job's repairs in work are cancelled too; they go back to the queue, and the
            // job reopens paused next time.
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                window.state::<Media>().shutdown();
                let job = window.state::<JobHandle>().inner().clone();
                window.state::<job::player::Player>().stop();
                let agent = window.state::<agent::Agent>().inner().clone();
                if state.running() == 0 && job.busy() == 0 && !agent.runs() {
                    job.shutdown(Duration::ZERO);
                    return;
                }
                api.prevent_close();
                state.cancel_all();
                let app = window.app_handle().clone();
                std::thread::spawn(move || {
                    let server = std::thread::spawn(move || agent.stop());
                    job.shutdown(Duration::from_secs(15));
                    let _ = server.join();
                    let state = app.state::<AppState>();
                    let deadline = Instant::now() + Duration::from_secs(15);
                    while state.running() > 0 && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    app.exit(0);
                });
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::third_party_notices,
            commands::sort_paths,
            commands::inspect_dat,
            commands::check_reference,
            commands::check_builtin,
            commands::find_reference,
            commands::suggest_output,
            commands::repair_dat,
            commands::find_partials,
            commands::remove_partials,
            commands::cancel_job,
            commands::expand_paths,
            commands::diagnose_file,
            commands::plan_output,
            commands::fix_file,
            commands::save_repaired_as,
            commands::list_cards,
            commands::image_card,
            commands::scan_card,
            commands::card_prepare_repair,
            commands::card_save,
            commands::dev_autorun,
            commands::dev_report,
            job::commands::job_subscribe,
            job::commands::job_add_paths,
            job::commands::job_choose,
            job::commands::job_cancel_scan,
            job::commands::job_start,
            job::commands::job_pause,
            job::commands::job_set_auto,
            job::commands::job_resume,
            job::commands::job_stop,
            job::commands::job_retry,
            job::commands::job_action,
            job::commands::job_set_clip,
            job::commands::job_choose_clip,
            job::commands::job_use_clip,
            job::commands::job_retry_with_clip,
            job::commands::thumbs_subscribe,
            job::commands::thumbs_request,
            job::commands::thumbs_cancel,
            job::commands::file_waveform,
            job::commands::reveal_many,
            job::commands::dev_preview_stats,
            job::commands::previews_cache_info,
            job::commands::previews_clear,
            job::commands::job_move_plan,
            job::commands::job_move,
            job::commands::job_put_back,
            job::commands::job_move_stop,
            job::commands::job_moved,
            job::commands::job_move_folder,
            job::commands::job_clear,
            job::commands::job_export,
            job::commands::job_export_to,
            job::commands::file_detail,
            job::commands::file_previews,
            job::commands::file_report,
            job::commands::file_profile,
            job::commands::player_open,
            job::commands::player_segment,
            job::commands::player_close,
            job::commands::player_keep,
            job::commands::open_report_form,
            job::commands::reveal,
            job::commands::open_file,
            menu::open_page,
            job::commands::settings_get,
            job::commands::settings_set,
            job::commands::settings_choose_folder,
            job::commands::dev_synthetic,
            commands::update_available,
            commands::update_check,
            menu::menu_state,
            agent::agent_subscribe,
            agent::agent_choose,
            agent::agent_drop,
            agent::agent_answer,
            agent::agent_no_healthy,
            agent::agent_options,
            agent::agent_start,
            agent::agent_stop,
            agent::agent_files,
            agent::agent_log,
            agent::agent_reveal,
            agent::agent_forget,
        ])
        .on_menu_event(|app, event| menu::handle(app, event.id().as_ref()))
        .build(tauri::generate_context!())
        .expect("error while building the FootageFix app")
        .run(|_app, event| {
            if let RunEvent::Exit = event {
                updater::shutdown();
            }
        });
}
