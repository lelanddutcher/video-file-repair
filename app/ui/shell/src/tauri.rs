//! The bridge to the Rust back-end, through Tauri's JavaScript API.
//!
//! With `app.withGlobalTauri` set in `tauri.conf.json`, Tauri puts its API on
//! `window.__TAURI__` before the page loads. `wasm-bindgen` declares the three JavaScript things
//! the page needs as Rust functions and types:
//!
//! - `__TAURI__.core.invoke(cmd, args)`: call a `#[tauri::command]`. Returns a Promise, which
//!   `wasm-bindgen-futures` turns into a Rust `Future`.
//! - `__TAURI__.core.Channel`: a stream from Rust to the page (the job events).
//! - `__TAURI__.event.listen(name, handler)`: window events (file drops).
//!
//! Values cross as JavaScript objects; `serde-wasm-bindgen` converts them to and from the
//! `job-protocol` types. No JavaScript file is written by hand.

use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = invoke, catch)]
    async fn tauri_invoke(cmd: &str, args: JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = convertFileSrc, catch)]
    fn convert_file_src(path: &str) -> Result<String, JsValue>;

    /// `invoke` without waiting: the message leaves at once (used from the panic hook).
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = invoke, catch)]
    fn tauri_invoke_now(cmd: &str, args: JsValue) -> Result<js_sys::Promise, JsValue>;

    /// `window.__TAURI__.core.Channel`.
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = Channel)]
    pub type Channel;

    #[wasm_bindgen(constructor, js_namespace = ["window", "__TAURI__", "core"], js_class = Channel)]
    fn new() -> Channel;

    #[wasm_bindgen(method, setter = onmessage)]
    fn set_onmessage(this: &Channel, f: &js_sys::Function);

    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "event"], js_name = listen, catch)]
    async fn tauri_listen(event: &str, handler: &js_sys::Function) -> Result<JsValue, JsValue>;
}

/// Rust values become plain JavaScript objects (maps as objects, not `Map`).
fn to_js<T: Serialize>(v: &T) -> JsValue {
    v.serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .unwrap_or(JsValue::UNDEFINED)
}

fn js_error(e: JsValue) -> String {
    e.as_string()
        .or_else(|| js_sys::JSON::stringify(&e).ok().map(String::from))
        .unwrap_or_else(|| "unknown error".into())
}

/// Calls a back-end command. `args` is a struct or `serde_json`-like map of camelCase names.
pub async fn invoke<A: Serialize, R: DeserializeOwned>(cmd: &str, args: &A) -> Result<R, String> {
    let v = tauri_invoke(cmd, to_js(args)).await.map_err(js_error)?;
    serde_wasm_bindgen::from_value(v).map_err(|e| e.to_string())
}

/// [`invoke`] for a command that answers with bytes.
pub async fn invoke_bytes<A: Serialize>(cmd: &str, args: &A) -> Result<Vec<u8>, String> {
    let v = tauri_invoke(cmd, to_js(args)).await.map_err(js_error)?;
    Ok(js_sys::Uint8Array::new(&v).to_vec())
}

/// The address the web view reads a file on disk from (the asset protocol). The back-end must
/// have allowed the file.
pub fn file_url(path: &str) -> String {
    convert_file_src(path).unwrap_or_default()
}

/// Calls a command and ignores its result; errors go to the console.
pub fn fire<A: Serialize + 'static>(cmd: &'static str, args: A) {
    leptos::task::spawn_local(async move {
        if let Err(e) = invoke::<A, serde::de::IgnoredAny>(cmd, &args).await {
            web_sys::console::error_1(&format!("{cmd}: {e}").into());
        }
    });
}

/// No arguments.
#[derive(Serialize)]
pub struct NoArgs {}

/// Subscribes to a channel command: creates a `Channel`, hands every message to `on_message`,
/// and calls `cmd` with the channel as the argument `arg`.
pub fn subscribe<T: DeserializeOwned + 'static>(
    cmd: &'static str,
    arg: &'static str,
    on_message: impl Fn(T) + 'static,
) {
    let ch = Channel::new();
    let cb =
        Closure::<dyn Fn(JsValue)>::new(move |v: JsValue| {
            match serde_wasm_bindgen::from_value::<T>(v) {
                Ok(m) => on_message(m),
                Err(e) => web_sys::console::error_1(&format!("{cmd}: bad message: {e}").into()),
            }
        });
    ch.set_onmessage(cb.as_ref().unchecked_ref());
    // The channel lives as long as the page: hand the closure to JavaScript for good.
    cb.forget();
    let args = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&args, &arg.into(), &ch);
    leptos::task::spawn_local(async move {
        if let Err(e) = tauri_invoke(cmd, args.into()).await {
            web_sys::console::error_1(&format!("{cmd}: {}", js_error(e)).into());
        }
    });
}

/// Listens to a window event; `on` receives the event's `payload`.
pub fn listen(event: &'static str, on: impl Fn(JsValue) + 'static) {
    let cb = Closure::<dyn Fn(JsValue)>::new(move |ev: JsValue| {
        let payload = js_sys::Reflect::get(&ev, &"payload".into()).unwrap_or(JsValue::NULL);
        on(payload);
    });
    let f: js_sys::Function = cb.as_ref().unchecked_ref::<js_sys::Function>().clone();
    cb.forget();
    leptos::task::spawn_local(async move {
        let _ = tauri_listen(event, &f).await;
    });
}

/// Where a drag is, in the page's CSS pixels (Tauri gives physical pixels).
fn drop_point(payload: &JsValue) -> Option<(f64, f64)> {
    let pos = js_sys::Reflect::get(payload, &"position".into()).ok()?;
    let x = js_sys::Reflect::get(&pos, &"x".into()).ok()?.as_f64()?;
    let y = js_sys::Reflect::get(&pos, &"y".into()).ok()?.as_f64()?;
    let dpr = web_sys::window()?.device_pixel_ratio().max(1.0);
    Some((x / dpr, y / dpr))
}

/// File drops on the window: `on_drop(paths, point)`, `on_hover(true/false)` while dragging,
/// and `on_move(point)` as the drag moves.
pub fn on_file_drop(
    on_drop: impl Fn(Vec<String>, Option<(f64, f64)>) + 'static,
    on_hover: impl Fn(bool) + Clone + 'static,
    on_move: impl Fn((f64, f64)) + 'static,
) {
    let h1 = on_hover.clone();
    listen("tauri://drag-enter", move |_| h1(true));
    let h2 = on_hover.clone();
    listen("tauri://drag-leave", move |_| h2(false));
    listen("tauri://drag-over", move |p| {
        if let Some(at) = drop_point(&p) {
            on_move(at);
        }
    });
    listen("tauri://drag-drop", move |p| {
        on_hover(false);
        let paths = js_sys::Reflect::get(&p, &"paths".into())
            .ok()
            .and_then(|v| serde_wasm_bindgen::from_value::<Vec<String>>(v).ok())
            .unwrap_or_default();
        if !paths.is_empty() {
            on_drop(paths, drop_point(&p));
        }
    });
}

/// True when the page runs inside Tauri (not in a plain browser).
pub fn available() -> bool {
    web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w, &"__TAURI__".into()).ok())
        .is_some_and(|v| !v.is_undefined())
}

/// Sends a line to the back-end's log (`dev_report`) without waiting. Works inside a panic
/// hook, where no future will run again.
pub fn report_now(line: &str) {
    let args = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&args, &"line".into(), &line.into());
    let _ = tauri_invoke_now("dev_report", args.into());
}
