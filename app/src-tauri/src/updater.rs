//! Update checks: Sparkle 2 on macOS, WinSparkle on Windows (`docs/dev/releasing.md`, "Updates").
//!
//! Both read the same kind of feed, an "appcast": an RSS file on the project's GitHub Pages site
//! that lists each version and a link to its installer on GitHub Releases. Each installer
//! carries an ed25519 signature; the updater refuses any file whose signature does not match
//! [`PUBLIC_KEY`]. The feed request is the only network call the app makes.
//!
//! The updater lives outside the Rust build: `Sparkle.framework` in the app bundle's
//! `Contents/Frameworks`, `WinSparkle.dll` next to the Windows `.exe`. Both are added by the
//! release scripts (`scripts/fetch-updater.sh`). A development build has neither; the updater is
//! then off and [`available`] says so.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::AppHandle;

/// The macOS feed. Also in `Info.plist` (`SUFeedURL`), which Sparkle reads.
pub const FEED_MACOS: &str = "https://lelanddutcher.github.io/video-file-repair/appcast.xml";
/// The Windows feed.
pub const FEED_WINDOWS: &str =
    "https://lelanddutcher.github.io/video-file-repair/appcast-windows.xml";
/// The ed25519 public key that signs every update. Also in `Info.plist` (`SUPublicEDKey`).
/// The private key stays in the maintainer's keychain.
pub const PUBLIC_KEY: &str = "sF/P4vq8kvjJhzQld7oCbIb89VSEI7q2YAloMNitckg=";
/// Seconds between automatic checks: once a day.
pub const INTERVAL_SECS: u32 = 86_400;

static STARTED: AtomicBool = AtomicBool::new(false);

/// True when the updater is in this build and started.
pub fn available() -> bool {
    STARTED.load(Ordering::SeqCst)
}

/// Starts the updater at launch. `auto` is the "Check for updates once a day" setting. Call
/// from the main thread (Tauri's `setup`).
pub fn start(app: &AppHandle, auto: bool) {
    let ok = imp::start(app, auto);
    STARTED.store(ok, Ordering::SeqCst);
}

/// "Check for Updates…": checks now and shows the result, also when there is no update.
pub fn check_now(app: &AppHandle) {
    if available() {
        imp::check_now(app);
    }
}

/// Turns the daily check on or off.
pub fn set_auto(app: &AppHandle, on: bool) {
    if available() {
        imp::set_auto(app, on);
    }
}

/// Stops the updater's threads before the app exits (WinSparkle needs this).
pub fn shutdown() {
    if available() {
        imp::shutdown();
    }
}

#[cfg(target_os = "macos")]
mod imp {
    //! Sparkle 2. `SPUStandardUpdaterController` brings Sparkle's own windows: "A new version
    //! is available", the download, and "Install and Relaunch". Sparkle reads the feed and
    //! the key from `Info.plist`. Every call runs on the main thread.

    use std::sync::atomic::{AtomicPtr, Ordering};

    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSBundle, NSString};
    use tauri::AppHandle;

    /// The `SPUStandardUpdaterController`, kept for the life of the app.
    static CONTROLLER: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());

    fn controller() -> Option<&'static AnyObject> {
        // SAFETY: set once in `start` from a `Retained` that is never released.
        unsafe { CONTROLLER.load(Ordering::SeqCst).as_ref() }
    }

    pub fn start(_app: &AppHandle, auto: bool) -> bool {
        let Some(fw) = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.parent()?.join("Frameworks/Sparkle.framework")))
        else {
            return false;
        };
        if !fw.is_dir() {
            return false;
        }
        let path = NSString::from_str(&fw.to_string_lossy());
        let Some(bundle) = NSBundle::bundleWithPath(&path) else {
            return false;
        };
        // SAFETY: loads the signed framework inside our own bundle.
        if !unsafe { bundle.load() } {
            return false;
        }
        let Some(cls) = AnyClass::get(c"SPUStandardUpdaterController") else {
            return false;
        };
        let nil: *mut AnyObject = std::ptr::null_mut();
        // SAFETY: the documented initialiser; nil delegates are allowed.
        let ctrl: Option<Retained<AnyObject>> = unsafe {
            let a: Allocated<AnyObject> = msg_send![cls, alloc];
            msg_send![a, initWithStartingUpdater: Bool::NO, updaterDelegate: nil, userDriverDelegate: nil]
        };
        let Some(ctrl) = ctrl else {
            return false;
        };
        CONTROLLER.store(Retained::into_raw(ctrl), Ordering::SeqCst);
        let Some(ctrl) = controller() else {
            return false;
        };
        // SAFETY: `updater` is a property of the controller; the setters are SPUUpdater API.
        unsafe {
            let updater: *mut AnyObject = msg_send![ctrl, updater];
            let Some(updater) = updater.as_ref() else {
                return false;
            };
            let _: () = msg_send![updater, setAutomaticallyChecksForUpdates: Bool::new(auto)];
            let _: () = msg_send![updater, setUpdateCheckInterval: super::INTERVAL_SECS as f64];
            let _: () = msg_send![ctrl, startUpdater];
        }
        true
    }

    pub fn check_now(app: &AppHandle) {
        let _ = app.run_on_main_thread(|| {
            if let Some(ctrl) = controller() {
                let nil: *mut AnyObject = std::ptr::null_mut();
                // SAFETY: an IBAction on the controller; the sender may be nil.
                unsafe {
                    let _: () = msg_send![ctrl, checkForUpdates: nil];
                }
            }
        });
    }

    pub fn set_auto(app: &AppHandle, on: bool) {
        let _ = app.run_on_main_thread(move || {
            if let Some(ctrl) = controller() {
                // SAFETY: as in `start`.
                unsafe {
                    let updater: *mut AnyObject = msg_send![ctrl, updater];
                    if let Some(updater) = updater.as_ref() {
                        let _: () =
                            msg_send![updater, setAutomaticallyChecksForUpdates: Bool::new(on)];
                    }
                }
            }
        });
    }

    pub fn shutdown() {}
}

#[cfg(windows)]
mod imp {
    //! WinSparkle, loaded at run time from `WinSparkle.dll` next to the `.exe`. WinSparkle runs
    //! its own thread and windows. To install, it asks the app to quit, then runs the new
    //! setup `.exe` with the arguments the feed gives (`/P /R /UPDATE`: passive, restart the
    //! app afterwards).

    use std::ffi::{CString, c_char, c_int};
    use std::sync::OnceLock;

    use tauri::{AppHandle, Manager};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    struct Api {
        check_with_ui: unsafe extern "C" fn(),
        check_and_install: unsafe extern "C" fn(),
        set_auto: unsafe extern "C" fn(c_int),
        cleanup: unsafe extern "C" fn(),
    }

    static API: OnceLock<Api> = OnceLock::new();
    static APP: OnceLock<AppHandle> = OnceLock::new();

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// WinSparkle asks before it closes the app for an install: not while repairs run.
    unsafe extern "C" fn can_shutdown() -> c_int {
        let Some(app) = APP.get() else { return 1 };
        let busy = app.state::<crate::commands::AppState>().running() > 0
            || app.state::<crate::job::JobHandle>().busy() > 0;
        if busy { 0 } else { 1 }
    }

    /// WinSparkle wants the app closed to run the installer. Closing the window runs the
    /// normal close path (`lib.rs`), which saves the job.
    unsafe extern "C" fn shutdown_request() {
        if let Some(app) = APP.get() {
            for w in app.webview_windows().values() {
                let _ = w.close();
            }
        }
    }

    pub fn start(app: &AppHandle, auto: bool) -> bool {
        let Some(dll) = std::env::current_exe()
            .ok()
            .and_then(|e| Some(e.parent()?.join("WinSparkle.dll")))
            .filter(|p| p.is_file())
        else {
            return false;
        };
        let _ = APP.set(app.clone());
        // SAFETY: WinSparkle's documented C API (winsparkle.h, 0.9); every symbol is checked.
        unsafe {
            let h = LoadLibraryW(wide(&dll.to_string_lossy()).as_ptr());
            if h.is_null() {
                return false;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {
                    match GetProcAddress(h, concat!($name, "\0").as_ptr()) {
                        Some(f) => {
                            std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f)
                        }
                        None => return false,
                    }
                };
            }
            let set_url = sym!(
                "win_sparkle_set_appcast_url",
                unsafe extern "C" fn(*const c_char)
            );
            let set_key = sym!(
                "win_sparkle_set_eddsa_public_key",
                unsafe extern "C" fn(*const c_char) -> c_int
            );
            let set_details = sym!(
                "win_sparkle_set_app_details",
                unsafe extern "C" fn(*const u16, *const u16, *const u16)
            );
            let set_interval = sym!(
                "win_sparkle_set_update_check_interval",
                unsafe extern "C" fn(c_int)
            );
            let set_can = sym!(
                "win_sparkle_set_can_shutdown_callback",
                unsafe extern "C" fn(unsafe extern "C" fn() -> c_int)
            );
            let set_req = sym!(
                "win_sparkle_set_shutdown_request_callback",
                unsafe extern "C" fn(unsafe extern "C" fn())
            );
            let init = sym!("win_sparkle_init", unsafe extern "C" fn());
            let api = Api {
                check_with_ui: sym!("win_sparkle_check_update_with_ui", unsafe extern "C" fn()),
                check_and_install: sym!(
                    "win_sparkle_check_update_with_ui_and_install",
                    unsafe extern "C" fn()
                ),
                set_auto: sym!(
                    "win_sparkle_set_automatic_check_for_updates",
                    unsafe extern "C" fn(c_int)
                ),
                cleanup: sym!("win_sparkle_cleanup", unsafe extern "C" fn()),
            };
            // Test hook: FOOTAGEFIX_UPDATE_FEED points the app at another feed
            // (docs/dev/releasing.md, "Testing an update").
            let feed = std::env::var("FOOTAGEFIX_UPDATE_FEED")
                .unwrap_or_else(|_| super::FEED_WINDOWS.to_string());
            let Ok(feed) = CString::new(feed) else {
                return false;
            };
            let Ok(key) = CString::new(super::PUBLIC_KEY) else {
                return false;
            };
            set_url(feed.as_ptr());
            if set_key(key.as_ptr()) != 1 {
                return false;
            }
            let info = app.package_info();
            let name = wide(&info.name);
            set_details(
                name.as_ptr(),
                name.as_ptr(),
                wide(&info.version.to_string()).as_ptr(),
            );
            set_interval(super::INTERVAL_SECS as c_int);
            set_can(can_shutdown);
            set_req(shutdown_request);
            (api.set_auto)(auto as c_int);
            init();
            let install = std::env::var("FOOTAGEFIX_DEV_UPDATE").as_deref() == Ok("install");
            let check_and_install = api.check_and_install;
            let _ = API.set(api);
            // Test hook: FOOTAGEFIX_DEV_UPDATE=install checks at once and installs an update
            // without asking (docs/dev/releasing.md).
            if install {
                check_and_install();
            }
        }
        true
    }

    pub fn check_now(_app: &AppHandle) {
        if let Some(api) = API.get() {
            // SAFETY: WinSparkle is initialised; the call is thread-safe.
            unsafe { (api.check_with_ui)() }
        }
    }

    pub fn set_auto(_app: &AppHandle, on: bool) {
        if let Some(api) = API.get() {
            // SAFETY: as above.
            unsafe { (api.set_auto)(on as c_int) }
        }
    }

    pub fn shutdown() {
        if let Some(api) = API.get() {
            // SAFETY: as above; called once, at exit.
            unsafe { (api.cleanup)() }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use tauri::AppHandle;
    pub fn start(_app: &AppHandle, _auto: bool) -> bool {
        false
    }
    pub fn check_now(_app: &AppHandle) {}
    pub fn set_auto(_app: &AppHandle, _on: bool) {}
    pub fn shutdown() {}
}
