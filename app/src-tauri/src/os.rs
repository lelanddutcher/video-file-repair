//! Operating system integration while a job runs.
//!
//! The job tells this module its state with every event it sends to the page ([`OsTick`]).
//! From that it:
//!
//! - shows the repair progress on the Dock icon (macOS) or the taskbar button (Windows);
//! - keeps the computer awake while repairs run, when the setting is on (macOS: a
//!   `caffeinate -i -w <our pid>` child; Windows: `SetThreadExecutionState` on a thread that
//!   lives as long as the hold), and lets it sleep again when the job ends or pauses;
//! - posts a notification when a job that ran for at least [`NOTIFY_AFTER`] finishes, when
//!   that setting is on.

use std::sync::Mutex;
use std::time::Duration;

use job_protocol::{Phase, t, tn};
use tauri::window::{ProgressBarState, ProgressBarStatus};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::job::{OsHook, OsTick};

/// A job shorter than this ends without a notification: the person is still looking.
pub const NOTIFY_AFTER: Duration = Duration::from_secs(30);

/// The hook to give [`crate::job::JobHandle::set_os_hook`].
pub fn hook(app: AppHandle) -> OsHook {
    let state = Mutex::new(State::default());
    Box::new(move |t| {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.apply(&app, t);
    })
}

#[derive(Default)]
struct State {
    /// The last progress shown: phase, percent, paused.
    shown: Option<(Phase, u32, bool)>,
    awake: Option<Awake>,
    last_phase: Option<Phase>,
}

/// What to do for one tick, worked out without touching the system (so it can be tested).
#[derive(Debug, PartialEq)]
struct Plan {
    /// `Some(None)`: clear the progress; `Some(Some((percent, paused)))`: show it.
    progress: Option<Option<(u32, bool)>>,
    keep_awake: bool,
    /// The notification's title and body.
    notify: Option<(String, String)>,
}

fn plan(shown: Option<(Phase, u32, bool)>, last_phase: Option<Phase>, t: &OsTick) -> Plan {
    let running = t.phase == Phase::Repairing;
    let pct = (t.repair.fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
    let key = (t.phase, if running { pct } else { 0 }, t.repair.paused);
    let progress = (shown != Some(key)).then(|| running.then_some((pct, t.repair.paused)));
    let notify = (last_phase == Some(Phase::Repairing)
        && t.phase == Phase::Done
        && t.settings.notify
        && t.repair.elapsed_seconds >= NOTIFY_AFTER.as_secs())
    .then(|| finished_text(t));
    Plan {
        progress,
        keep_awake: running && !t.repair.paused && t.settings.keep_awake,
        notify,
    }
}

/// "Repairs finished" and "12 recovered, 2 partly recovered, 1 could not be repaired."
fn finished_text(t: &OsTick) -> (String, String) {
    let mut parts = Vec::new();
    if t.recovered > 0 {
        parts.push(tn!(t.recovered as usize, "{n} recovered", "{n} recovered"));
    }
    if t.partly > 0 {
        parts.push(tn!(
            t.partly as usize,
            "{n} partly recovered",
            "{n} partly recovered"
        ));
    }
    if t.failed > 0 {
        parts.push(tn!(
            t.failed as usize,
            "{n} could not be repaired",
            "{n} could not be repaired"
        ));
    }
    let body = if parts.is_empty() {
        t!("Nothing needed repairing.").to_string()
    } else {
        format!("{}.", parts.join(", "))
    };
    (t!("Repairs finished").to_string(), body)
}

impl State {
    fn apply(&mut self, app: &AppHandle, t: &OsTick) {
        let p = plan(self.shown, self.last_phase, t);
        self.last_phase = Some(t.phase);
        if let Some(progress) = p.progress {
            let running = t.phase == Phase::Repairing;
            self.shown = Some((
                t.phase,
                progress.map_or(0, |x| x.0),
                running && t.repair.paused,
            ));
            if let Some(w) = app.get_webview_window("main") {
                let state = match progress {
                    Some((pct, paused)) => ProgressBarState {
                        status: Some(if paused {
                            ProgressBarStatus::Paused
                        } else {
                            ProgressBarStatus::Normal
                        }),
                        progress: Some(pct as u64),
                    },
                    None => ProgressBarState {
                        status: Some(ProgressBarStatus::None),
                        progress: None,
                    },
                };
                let _ = w.set_progress_bar(state);
            }
        }
        match (p.keep_awake, self.awake.is_some()) {
            (true, false) => self.awake = Awake::hold(),
            (false, true) => self.awake = None,
            _ => {}
        }
        if let Some((title, body)) = p.notify {
            if let Err(e) = app.notification().builder().title(title).body(body).show() {
                eprintln!("[os] notification: {e}");
            }
        }
    }
}

/// Keeps the computer from idle sleep while it exists.
pub struct Awake {
    #[cfg(target_os = "macos")]
    child: std::process::Child,
    #[cfg(windows)]
    stop: std::sync::mpsc::Sender<()>,
}

impl Awake {
    #[cfg(target_os = "macos")]
    pub fn hold() -> Option<Awake> {
        // `-i`: no idle sleep; `-w`: ends by itself if the app is killed.
        std::process::Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()
            .map(|child| Awake { child })
    }

    #[cfg(windows)]
    pub fn hold() -> Option<Awake> {
        use windows_sys::Win32::System::Power::{
            ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
        };
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("keep-awake".into())
            .spawn(move || {
                // The request belongs to this thread; it ends when the thread clears it.
                unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
                let _ = rx.recv();
                unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            })
            .ok()?;
        Some(Awake { stop: tx })
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn hold() -> Option<Awake> {
        None
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        #[cfg(windows)]
        {
            let _ = self.stop.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use job_protocol::{RepairView, Settings};

    fn tick(phase: Phase, fraction: f64, elapsed: u64) -> OsTick {
        OsTick {
            phase,
            repair: RepairView {
                fraction,
                elapsed_seconds: elapsed,
                ..RepairView::default()
            },
            settings: Settings::default(),
            recovered: 3,
            partly: 1,
            failed: 0,
        }
    }

    #[test]
    fn progress_awake_and_the_notification_follow_the_job() {
        let t = tick(Phase::Repairing, 0.404, 10);
        let p = plan(None, Some(Phase::Ready), &t);
        assert_eq!(p.progress, Some(Some((40, false))));
        assert!(p.keep_awake);
        assert_eq!(p.notify, None);
        // The same percent again: nothing to redraw.
        let p = plan(
            Some((Phase::Repairing, 40, false)),
            Some(Phase::Repairing),
            &t,
        );
        assert_eq!(p.progress, None);
        // Paused: the bar says so and the computer may sleep.
        let mut paused = t.clone();
        paused.repair.paused = true;
        let p = plan(
            Some((Phase::Repairing, 40, false)),
            Some(Phase::Repairing),
            &paused,
        );
        assert_eq!(p.progress, Some(Some((40, true))));
        assert!(!p.keep_awake);
        // A long job ends: the bar clears and one notification says how it went.
        let done = tick(Phase::Done, 1.0, 95);
        let p = plan(
            Some((Phase::Repairing, 99, false)),
            Some(Phase::Repairing),
            &done,
        );
        assert_eq!(p.progress, Some(None));
        assert!(!p.keep_awake);
        assert_eq!(
            p.notify,
            Some((
                "Repairs finished".to_string(),
                "3 recovered, 1 partly recovered.".to_string()
            ))
        );
        // A short job, or notifications off: none.
        let quick = tick(Phase::Done, 1.0, 5);
        assert_eq!(plan(None, Some(Phase::Repairing), &quick).notify, None);
        let mut off = done.clone();
        off.settings.notify = false;
        assert_eq!(plan(None, Some(Phase::Repairing), &off).notify, None);
        // Keep awake off.
        let mut no = t.clone();
        no.settings.keep_awake = false;
        assert!(!plan(None, None, &no).keep_awake);
    }
}
