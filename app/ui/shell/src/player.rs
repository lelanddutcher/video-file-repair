//! The player: a repaired file's picture and sound, inside the app (`job/player.rs` in the
//! back-end).
//!
//! The web view plays the file itself when it can. When it cannot, or shows no picture, the
//! player takes **segments**: a few seconds of small frames and plain sound at a time, drawn on a
//! canvas and played with Web Audio. It then says "Preview, lower quality", so nobody judges
//! the repair by it. Both ways share one [`Transport`]: position, playing, waiting.
//!
//! Damaged places are marked on the time line, each with a button that jumps to just before it.
//! When other methods gave a result too, they can be played at the same moment and kept instead.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use job_protocol::i18n::{message, number, tr};
use job_protocol::{FileId, PlayResult, key, t, tf};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AudioBuffer, AudioBufferSourceNode, AudioContext, AudioContextState, ImageBitmap};

use crate::dialog;
use crate::icons::{self, icon};
use crate::model;
use crate::store::Store;
use crate::tauri;
use crate::thumbs;

/// Length of a segment, in seconds.
const SEGMENT: f64 = 4.0;
/// A jump starts this long before the damage, so the person sees it come.
const LEAD: f64 = 2.0;
/// Segments kept in memory, at most.
const KEEP: usize = 5;
/// The web view gets this long to show a picture, then segments take over.
const PATIENCE_MS: i32 = 5000;
/// Jump buttons, at most; the marks on the time line show the rest.
const MAX_JUMPS: usize = 6;

/// Opens the player on a file, if it has something to play.
pub fn open(store: Store, id: FileId) {
    if store
        .row(id)
        .is_some_and(|r| r.with_untracked(|r| thumbs::eligible(r.status)))
    {
        store.playing.set(Some(id));
    }
}

/// The button that opens the player.
#[component]
pub fn Button(id: FileId, #[prop(optional)] others: u32) -> impl IntoView {
    let store = expect_context::<Store>();
    let label = if others > 0 {
        t!("Play and compare")
    } else {
        t!("Play")
    };
    view! {
        <button class="btn play" on:click=move |_| open(store, id)>{icon(icons::PLAY, "")}{label}</button>
    }
}

/// Where the player is. Both ways of playing move these.
#[derive(Clone, Copy)]
struct Transport {
    pos: RwSignal<f64>,
    playing: RwSignal<bool>,
    waiting: RwSignal<bool>,
}

// ---------------------------------------------------------------------------------------------
// Segments
// ---------------------------------------------------------------------------------------------

struct Segment {
    fps: f64,
    frames: Vec<ImageBitmap>,
    sound: Option<AudioBuffer>,
}

impl Drop for Segment {
    fn drop(&mut self) {
        for f in &self.frames {
            f.close();
        }
    }
}

/// Plays segments. Lives as long as the player shows one result.
struct Reel {
    id: FileId,
    result: PlayResult,
    at: Transport,
    canvas: NodeRef<html::Canvas>,
    audio: Option<AudioContext>,
    segments: BTreeMap<u32, Segment>,
    asked: Option<u32>,
    /// Counts the requests, so an answer to an older one is dropped.
    ticket: u32,
    failed: RwSignal<Option<String>>,
    /// Sources that sound now or soon, by segment.
    sources: BTreeMap<u32, AudioBufferSourceNode>,
    /// While playing: the clock's time that matches position 0.
    zero: Option<f64>,
    /// The sound card's clock does not move (no sound device): the page's clock is used.
    deaf: bool,
    /// The page's and the sound card's time when playing began, to notice that.
    began: (f64, f64),
    /// Making segments takes longer than playing them.
    slow: bool,
    /// The frame on the canvas.
    drawn: Option<(u32, usize)>,
    closed: bool,
}

type Shared = Rc<RefCell<Reel>>;

#[derive(serde::Serialize)]
struct Ask {
    id: FileId,
    which: u32,
    part: Part,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    from: f64,
    seconds: f64,
    sound: bool,
    fast: bool,
}

fn page_seconds() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map_or(0.0, |p| p.now() / 1000.0)
}

impl Reel {
    fn new(
        id: FileId,
        result: PlayResult,
        at: Transport,
        canvas: NodeRef<html::Canvas>,
        failed: RwSignal<Option<String>>,
    ) -> Reel {
        Reel {
            id,
            audio: result.sound.then(|| AudioContext::new().ok()).flatten(),
            result,
            at,
            canvas,
            segments: BTreeMap::new(),
            asked: None,
            ticket: 0,
            failed,
            sources: BTreeMap::new(),
            zero: None,
            deaf: false,
            began: (0.0, 0.0),
            slow: false,
            drawn: None,
            closed: false,
        }
    }

    fn clock(&self) -> f64 {
        match &self.audio {
            Some(a) if !self.deaf => a.current_time(),
            _ => page_seconds(),
        }
    }

    fn last(&self) -> u32 {
        ((self.result.seconds - 0.01).max(0.0) / SEGMENT) as u32
    }

    /// Stops every sound; the position stays.
    fn hush(&mut self) {
        self.zero = None;
        for (_, s) in std::mem::take(&mut self.sources) {
            #[allow(deprecated)]
            let _ = s.stop();
        }
    }

    /// The sound of a loaded segment, at its place in time.
    fn schedule(&mut self, n: u32) {
        let (Some(zero), Some(ctx)) = (self.zero, self.audio.clone()) else {
            return;
        };
        if self.deaf || self.sources.contains_key(&n) {
            return;
        }
        let Some(sound) = self.segments.get(&n).and_then(|s| s.sound.clone()) else {
            return;
        };
        let Ok(node) = ctx.create_buffer_source() else {
            return;
        };
        node.set_buffer(Some(&sound));
        if node.connect_with_audio_node(&ctx.destination()).is_err() {
            return;
        }
        let start = zero + n as f64 * SEGMENT;
        let now = ctx.current_time();
        let _ = if start >= now {
            node.start_with_when(start)
        } else {
            node.start_with_when_and_grain_offset(now, now - start)
        };
        self.sources.insert(n, node);
    }

    fn draw(&mut self, n: u32, pos: f64) {
        let Some(seg) = self.segments.get(&n) else {
            return;
        };
        if seg.frames.is_empty() {
            return;
        }
        let i = (((pos - n as f64 * SEGMENT) * seg.fps) as usize).min(seg.frames.len() - 1);
        if self.drawn == Some((n, i)) {
            return;
        }
        let Some(canvas) = self.canvas.get_untracked() else {
            return;
        };
        let f = &seg.frames[i];
        let (w, h) = (f.width(), f.height());
        let (cw, ch) = if self.result.turn % 180 == 90 {
            (h, w)
        } else {
            (w, h)
        };
        if canvas.width() != cw || canvas.height() != ch {
            canvas.set_width(cw);
            canvas.set_height(ch);
        }
        let Some(g) = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|c| c.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
        else {
            return;
        };
        g.save();
        let _ = g.translate(cw as f64 / 2.0, ch as f64 / 2.0);
        let _ = g.rotate((self.result.turn as f64).to_radians());
        let _ = g.draw_image_with_image_bitmap(f, -(w as f64) / 2.0, -(h as f64) / 2.0);
        g.restore();
        self.drawn = Some((n, i));
    }
}

/// Moves the playhead, draws the frame, asks for what comes next. Called about 30 times a second.
fn tick(reel: &Shared) {
    let mut r = reel.borrow_mut();
    if r.closed {
        return;
    }
    let at = r.at;
    let playing = at.playing.get_untracked();
    let mut pos = at.pos.get_untracked();
    if playing && let Some(zero) = r.zero {
        // A sound card that is not there never moves its clock.
        if let (Some(a), false) = (&r.audio, r.deaf)
            && page_seconds() - r.began.0 > 0.6
            && a.current_time() - r.began.1 < 0.05
        {
            r.hush();
            r.deaf = true;
            return;
        }
        pos = (r.clock() - zero).clamp(0.0, r.result.seconds);
        if pos >= r.result.seconds - 0.01 {
            r.hush();
            at.playing.set(false);
        }
        at.pos.set(pos);
    }
    let n = ((pos / SEGMENT) as u32).min(r.last());
    if r.segments.contains_key(&n) {
        at.waiting.set(false);
        r.draw(n, pos);
        if playing && r.zero.is_none() {
            r.zero = Some(r.clock() - pos);
            r.began = (
                page_seconds(),
                r.audio.as_ref().map_or(0.0, |a| a.current_time()),
            );
        }
        if playing {
            r.schedule(n);
            r.schedule(n + 1);
        }
    } else {
        at.waiting.set(true);
        if r.zero.is_some() {
            r.hush();
        }
    }
    let next = [n, n + 1]
        .into_iter()
        .find(|m| *m <= r.last() && !r.segments.contains_key(m));
    if let Some(m) = next
        && r.failed.with_untracked(Option::is_none)
        // The one in work is not wanted any more after a jump: ask again, which stops it.
        && r.asked.is_none_or(|a| a != n && a != n + 1)
    {
        r.asked = Some(m);
        r.ticket += 1;
        let ticket = r.ticket;
        drop(r);
        load(reel.clone(), m, ticket);
    }
}

fn load(reel: Shared, n: u32, ticket: u32) {
    leptos::task::spawn_local(async move {
        let (ask, audio) = {
            let r = reel.borrow();
            let from = n as f64 * SEGMENT;
            (
                Ask {
                    id: r.id,
                    which: r.result.which,
                    part: Part {
                        from,
                        seconds: SEGMENT.min((r.result.seconds - from).max(0.1)),
                        sound: r.result.sound,
                        fast: r.slow,
                    },
                },
                r.audio.clone(),
            )
        };
        let got = match tauri::invoke_bytes("player_segment", &ask).await {
            Ok(b) => read_segment(&b, audio.as_ref()).await,
            Err(e) => Err(e),
        };
        let mut r = reel.borrow_mut();
        if r.ticket != ticket || r.closed {
            return; // a jump asked for another part
        }
        r.asked = None;
        match got {
            Ok((seg, work)) => {
                r.slow |= work > SEGMENT * 0.8;
                r.segments.insert(n, seg);
                r.drawn = None;
                while r.segments.len() > KEEP {
                    let (a, b) = (
                        *r.segments.keys().next().expect("not empty"),
                        *r.segments.keys().next_back().expect("not empty"),
                    );
                    let far = if n.abs_diff(a) >= n.abs_diff(b) { a } else { b };
                    r.segments.remove(&far);
                }
            }
            Err(e) => {
                web_sys::console::warn_1(&format!("player: {e}").into());
                r.hush();
                r.at.playing.set(false);
                r.at.waiting.set(false);
                r.failed.set(Some(e));
            }
        }
    });
}

/// Unpacks what `player::pack` in the back-end packed. Returns the seconds of work it took.
async fn read_segment(b: &[u8], audio: Option<&AudioContext>) -> Result<(Segment, f64), String> {
    let bad = || "the preview data is cut short".to_string();
    let int = |at: usize| -> Result<u32, String> {
        let four = b.get(at..at + 4).ok_or_else(bad)?;
        Ok(u32::from_le_bytes(four.try_into().expect("four bytes")))
    };
    let (fps, rate, work, count) = (int(0)?, int(4)?, int(8)?, int(12)?);
    let window = web_sys::window().ok_or_else(bad)?;
    let mut at = 16;
    let mut pictures = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let len = int(at)? as usize;
        let jpeg = b.get(at + 4..at + 4 + len).ok_or_else(bad)?;
        at += 4 + len;
        let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(jpeg));
        let kind = web_sys::BlobPropertyBag::new();
        kind.set_type("image/jpeg");
        let picture = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &kind)
            .and_then(|blob| window.create_image_bitmap_with_blob(&blob))
            .map_err(|_| bad())?;
        pictures.push(picture);
    }
    let mut frames = Vec::with_capacity(pictures.len());
    for picture in pictures {
        // A frame the browser cannot read is left out; the one before it stays on screen.
        if let Ok(p) = JsFuture::from(picture).await
            && let Ok(p) = p.dyn_into::<ImageBitmap>()
        {
            frames.push(p);
        }
    }
    let samples: Vec<i16> = b[at..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes([s[0], s[1]]))
        .collect();
    let sound = audio.filter(|_| samples.len() >= 2).and_then(|a| {
        let n = samples.len() / 2;
        let buffer = a.create_buffer(2, n as u32, rate as f32).ok()?;
        for ch in 0..2 {
            let one: Vec<f32> = samples
                .iter()
                .skip(ch)
                .step_by(2)
                .take(n)
                .map(|s| *s as f32 / 32768.0)
                .collect();
            buffer.copy_to_channel(&one, ch as i32).ok()?;
        }
        Some(buffer)
    });
    Ok((
        Segment {
            fps: fps.max(1) as f64,
            frames,
            sound,
        },
        work as f64 / 1000.0,
    ))
}

// ---------------------------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------------------------

/// Places of a result worth a look: (time in the file, words).
fn places(r: &PlayResult) -> Vec<(f64, String)> {
    r.spans
        .iter()
        .filter(|s| s.kind != job_protocol::LossKind::Cutoff)
        .filter_map(|s| {
            // Lost time is not in the file: the cut is where the time before it ends.
            let at = model::out_time(&r.spans, (s.from - 0.001).max(0.0))?;
            let long = number(&format!("{:.1} s", s.to - s.from));
            let words = if s.audio_only {
                tf!("{time}: sound missing", time = long)
            } else if s.held {
                tf!("{time}: picture stands still", time = long)
            } else {
                tf!("{time} cut out", time = long)
            };
            Some((at, words))
        })
        .collect()
}

#[component]
pub fn Sheet(id: FileId) -> impl IntoView {
    let store = expect_context::<Store>();
    let results: RwSignal<Option<Vec<PlayResult>>> = RwSignal::new(None);
    let which = RwSignal::new(0u32);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    // Where the playhead goes when another result opens.
    let start = RwSignal::new(0.0f64);
    let read = move || {
        leptos::task::spawn_local(async move {
            #[derive(serde::Serialize)]
            struct Id {
                id: FileId,
            }
            match tauri::invoke::<_, Vec<PlayResult>>("player_open", &Id { id }).await {
                Ok(r) if !r.is_empty() => {
                    results.try_set(Some(r));
                }
                Ok(_) => {
                    error.try_set(Some(t!("There is nothing to play.").to_string()));
                }
                Err(e) => {
                    error.try_set(Some(message(&e)));
                }
            }
        });
    };
    read();
    let name = store
        .row(id)
        .map(|r| r.with_untracked(|r| r.name.clone()))
        .unwrap_or_default();
    let close = move || {
        tauri::fire("player_close", tauri::NoArgs {});
        store.playing.set(None);
    };
    let keep = move |n: u32| {
        // The web view lets go of the file first (Windows cannot rename a file in use).
        let all = results.get_untracked();
        results.set(None);
        leptos::task::spawn_local(async move {
            #[derive(serde::Serialize)]
            struct Keep {
                id: FileId,
                which: u32,
            }
            match tauri::invoke::<_, serde::de::IgnoredAny>("player_keep", &Keep { id, which: n })
                .await
            {
                Ok(_) => {
                    thumbs::forget(&store, id);
                    which.try_set(0);
                    store.say(t!("This result is kept now."), true);
                    read();
                }
                Err(e) => {
                    results.try_set(all);
                    store.say(message(&e), false);
                }
            }
        });
    };
    let compare = move || {
        let all = results.get().filter(|r| r.len() > 1)?;
        let rows = all
            .iter()
            .map(|r| {
                let n = r.which;
                let on = move || which.get() == n;
                let lost: f64 = r
                    .spans
                    .iter()
                    .filter(|s| s.kind != job_protocol::LossKind::Cutoff)
                    .map(|s| s.to - s.from)
                    .sum();
                let facts = if lost > 0.0 {
                    format!(
                        "{} · {}",
                        model::secs(r.seconds),
                        tf!("{time} lost", time = model::secs(lost))
                    )
                } else {
                    model::secs(r.seconds)
                };
                view! {
                    <button role="radio" class="cmp" class:on=on aria-checked=move || on().to_string()
                        tabindex=move || dialog::roving(on()) on:click=move |_| which.set(n)>
                        <b>{message(&r.method)}</b><span>{facts}</span>
                        {(n == 0).then(|| view! { <em>{t!("Kept")}</em> })}
                    </button>
                }
            })
            .collect_view();
        Some(view! {
            <div class="cmps">
                <div role="radiogroup" aria-label=t!("Compare results") on:keydown=dialog::arrows>{rows}</div>
                <button class="btn" disabled=move || which.get() == 0
                    title=t!("Save this result as the repaired file. You can change it back until you close the app.")
                    on:click=move |_| keep(which.get_untracked())>{t!("Keep this one")}</button>
            </div>
        })
    };
    let screen = move || {
        if let Some(e) = error.get() {
            return view! { <div class="stage"><p>{e}</p></div> }.into_any();
        }
        let n = which.get();
        match results
            .get()
            .and_then(|r| r.into_iter().find(|r| r.which == n))
        {
            Some(r) => view! { <Screen id=id result=r start=start/> }.into_any(),
            None => view! { <div class="stage"><p>{t!("Opening…")}</p></div> }.into_any(),
        }
    };
    view! {
        <dialog::Dialog title_id="player-title" class="sheet player" on_close=move |_| close()>
            <div class="shh">
                <h2 id="player-title">{name}</h2>
                <button class="xb" aria-label=t!("Close") title=t!("Close (Esc)")
                    on:click=move |_| close()>{icon(icons::X, "")}</button>
            </div>
            {compare}
            {screen}
        </dialog::Dialog>
    }
}

/// One result: the picture, the time line and the buttons.
#[component]
fn Screen(id: FileId, result: PlayResult, start: RwSignal<f64>) -> impl IntoView {
    let seconds = result.seconds.max(0.1);
    let at = Transport {
        pos: RwSignal::new(start.get_untracked().clamp(0.0, seconds)),
        playing: RwSignal::new(false),
        waiting: RwSignal::new(true),
    };
    let native = RwSignal::new(result.native);
    let failed: RwSignal<Option<String>> = RwSignal::new(None);
    let video: NodeRef<html::Video> = NodeRef::new();
    let canvas: NodeRef<html::Canvas> = NodeRef::new();
    let reel: StoredValue<Option<Shared>, LocalStorage> = StoredValue::new_local(None);

    // Segments take over from the web view's own player.
    let r2 = result.clone();
    Effect::new(move |_| {
        if native.get() || reel.with_value(Option::is_some) {
            return;
        }
        at.playing.set(false);
        reel.set_value(Some(Rc::new(RefCell::new(Reel::new(
            id,
            r2.clone(),
            at,
            canvas,
            failed,
        )))));
    });
    let beat = set_interval_with_handle(
        move || {
            if let Some(Some(r)) = reel.try_with_value(|r| r.clone()) {
                tick(&r);
            }
        },
        std::time::Duration::from_millis(33),
    );
    on_cleanup(move || {
        if let Ok(b) = beat {
            b.clear();
        }
        start.try_set(at.pos.get_untracked());
        if let Some(Some(r)) = reel.try_with_value(|r| r.clone()) {
            let mut r = r.borrow_mut();
            r.closed = true;
            r.hush();
            r.segments.clear();
            if let Some(a) = &r.audio {
                let _ = a.close();
            }
        }
    });
    // No picture after a while: the web view does not know the codec, whatever it says.
    let fall_back = move || {
        if native.try_get_untracked() == Some(true) {
            native.set(false);
        }
    };
    if result.native {
        set_timeout(
            move || {
                let seen = video
                    .try_get_untracked()
                    .flatten()
                    .is_some_and(|v| v.ready_state() >= 2 && v.video_width() > 0);
                if !seen {
                    fall_back();
                }
            },
            std::time::Duration::from_millis(PATIENCE_MS as u64),
        );
    }

    let play = move |on: bool| {
        if on && at.pos.get_untracked() >= seconds - 0.05 {
            at.pos.set(0.0);
            if let Some(v) = video.get_untracked() {
                v.set_current_time(0.0);
            }
        }
        if native.get_untracked() {
            if let Some(v) = video.get_untracked() {
                if on {
                    let _ = v.play();
                } else {
                    let _ = v.pause();
                }
            }
            return;
        }
        at.playing.set(on);
        reel.with_value(|r| {
            if let Some(r) = r {
                let mut r = r.borrow_mut();
                if on {
                    if let Some(a) = &r.audio
                        && a.state() == AudioContextState::Suspended
                    {
                        let _ = a.resume();
                    }
                } else {
                    r.hush();
                }
            }
        });
    };
    let seek = move |to: f64| {
        let to = to.clamp(0.0, seconds);
        at.pos.set(to);
        failed.set(None);
        if let Some(v) = video.get_untracked().filter(|_| native.get_untracked()) {
            v.set_current_time(to);
        }
        reel.with_value(|r| {
            if let Some(r) = r {
                r.borrow_mut().hush();
            }
        });
    };
    let toggle = move || play(!at.playing.get_untracked());

    // Space plays and pauses wherever the focus is, but not on a button (that presses it).
    let keys = window_event_listener(leptos::ev::keydown, move |ev| {
        let tag = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .map(|e| e.tag_name())
            .unwrap_or_default();
        if ev.key() == " " && tag != "BUTTON" {
            ev.prevent_default();
            toggle();
        }
    });
    on_cleanup(move || keys.remove());

    let slide = move |ev: web_sys::Event| {
        if let Ok(v) = event_target_value(&ev).parse::<f64>() {
            seek(v);
        }
    };
    let src = tauri::file_url(&result.path);
    let marks = places(&result);
    let ticks = marks
        .iter()
        .map(|(t, _)| view! { <i style=format!("left:{:.3}%", t / seconds * 100.0)></i> })
        .collect_view();
    let jumps = marks
        .into_iter()
        .take(MAX_JUMPS)
        .map(|(t, words)| {
            let clock = model::clock(t);
            view! {
                <button class="btn jump" title=t!("Play from just before this place") on:click=move |_| {
                    seek(t - LEAD);
                    play(true);
                }>{icon(icons::PARTLY, "")}<b>{clock}</b>{words}</button>
            }
        })
        .collect::<Vec<_>>();
    let any = !jumps.is_empty();
    let label = move || {
        if at.playing.get() {
            tr(key!("Pause"))
        } else {
            tr(key!("Play"))
        }
    };
    view! {
        <div class="stage" on:click=move |_| toggle()>
            {move || if native.get() {
                view! {
                    <video node_ref=video src=src.clone() preload="auto" playsinline=true
                        on:loadedmetadata=move |_| if let Some(v) = video.get_untracked() {
                            if v.video_width() == 0 {
                                fall_back();
                            } else {
                                v.set_current_time(at.pos.get_untracked());
                            }
                        }
                        on:canplay=move |_| at.waiting.set(false)
                        on:waiting=move |_| at.waiting.set(true)
                        on:playing=move |_| at.waiting.set(false)
                        on:play=move |_| at.playing.set(true)
                        on:pause=move |_| at.playing.set(false)
                        on:timeupdate=move |_| if let Some(v) = video.get_untracked() {
                            at.pos.set(v.current_time());
                        }
                        on:error=move |_| fall_back()></video>
                }.into_any()
            } else {
                view! { <canvas node_ref=canvas width="640" height="360"></canvas> }.into_any()
            }}
            {move || failed.get().map(|e| view! { <p>{message(&e)}</p> })}
            <Show when=move || at.waiting.get() && failed.with(Option::is_none)>
                <span class="wait">{icon(icons::ACTIVE, "spin")}{t!("Loading the preview…")}</span>
            </Show>
            <Show when=move || !native.get()>
                <span class="low" title=t!("This computer's built-in player cannot show this format, so you see a small copy. The repaired file has the full quality.")>
                    {t!("Preview, lower quality")}</span>
            </Show>
        </div>
        <div class="scrub">
            <input type="range" min="0" max=seconds.to_string() step="0.1" aria-label=t!("Position")
                prop:value=move || at.pos.get().to_string()
                aria-valuetext=move || model::clock(at.pos.get())
                on:input=slide/>
            <div class="marks" aria-hidden="true">{ticks}</div>
        </div>
        <div class="pbar">
            <button class="btn pri pp" aria-label=label title=t!("Play or pause (Space)") on:click=move |_| toggle()>
                {move || icon(if at.playing.get() { icons::PAUSE } else { icons::PLAY }, "")}</button>
            <span class="time">{move || model::clock(at.pos.get())}" / "{model::clock(seconds)}</span>
            {(!result.sound).then(|| view! { <span class="time">{t!("No sound in this file")}</span> })}
            <span class="sp"></span>
            <Show when=move || native.get()>
                <button class="advl" on:click=move |_| fall_back()>{t!("Not playing properly?")}</button>
            </Show>
        </div>
        {any.then(|| view! { <div class="jumps" role="group" aria-label=t!("Go to a damaged place")>{jumps}</div> })}
    }
}
