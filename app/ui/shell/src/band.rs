//! The detail band: one file's recording as a timeline. A ruler with timecodes, a video lane
//! and an audio lane, each lost span hatched at its place with markers at its start and end, a
//! lane for each track the repair left out, and the Recovered / Lost totals.
//!
//! The Strips view opens it under the selected row; the one-file hero shows it large (`big`).
//! It is plain HTML and CSS: one band exists at a time. After the repair (and for a healthy
//! file) the video lane shows preview frames and the sound lane the waveform; before, the
//! lanes are tinted by outcome (no previews of broken files).
//!
//! A label too wide for its span (a short cut-off end) sits above the lane, its right edge on
//! the span's end, instead of being clipped by the lane's edge.

use job_protocol::i18n::{message, number, tr};
use job_protocol::{FileDetail, FileId, FileRow, LossKind, Span, Status, Waveform};
use job_protocol::{t, tf};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::icons::{self, icon};
use crate::list::css_var;
use crate::model;
use crate::store::Store;
use crate::tauri;
use crate::thumbs::{self, Thumb};

/// A span narrower than this share of the lane puts its label above the lane.
const NARROW: f64 = 0.16;
/// A damaged span narrower than this share gets one marker for both ends ("0.33 s–0.46 s").
const MERGE: f64 = 0.14;

#[derive(serde::Serialize)]
struct Id {
    id: FileId,
}

/// Loads a file's detail whenever its status changes.
pub fn detail_of(id: FileId) -> RwSignal<Option<FileDetail>> {
    let store = expect_context::<Store>();
    let detail: RwSignal<Option<FileDetail>> = RwSignal::new(None);
    let status = Memo::new(move |_| store.row(id).map(|r| r.with(|r| r.status)));
    Effect::new(move |_| {
        let _ = status.get();
        leptos::task::spawn_local(async move {
            let d: Option<FileDetail> = tauri::invoke("file_detail", &Id { id })
                .await
                .unwrap_or(None);
            detail.set(d);
        });
    });
    detail
}

/// Where a share of the timeline sits, as a CSS percentage.
fn pct(x: f64) -> String {
    format!("{:.4}%", (x * 100.0).clamp(0.0, 100.0))
}

/// "9.01 s", "1:04.2".
fn mark(t: f64) -> String {
    if t < 60.0 {
        number(&format!("{t:.2} s"))
    } else {
        let m = (t / 60.0).floor();
        format!("{}:{:04.1}", m as u64, t - m * 60.0)
    }
}

/// The frame rate, from the video track's text ("HEVC 3840 × 2160, 59.94 fps").
fn fps_of(d: Option<&FileDetail>) -> f64 {
    d.and_then(|d| d.tracks.iter().find(|t| t.kind == "video"))
        .and_then(|t| {
            let i = t.text.find(" fps")?;
            let head = &t.text[..i];
            head.rsplit([' ', ','])
                .next()
                .and_then(|n| n.parse::<f64>().ok())
        })
        .unwrap_or(0.0)
}

/// The recorded time a band shows: recovered, lost inside the file, never saved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub recovered: f64,
    /// The length of the repaired file.
    pub length: f64,
    pub damaged: f64,
    pub cutoff: f64,
}

/// The end is missing because a copy or download stopped, not the recording.
pub fn copy_stopped(r: &FileRow) -> bool {
    r.note
        .as_deref()
        .is_some_and(|n| n.contains("not in this file"))
}

/// How a cut-off end is named: "never saved" (the recording stopped), or "not in this file"
/// (a copy or download stopped; the back-end says so in the row's note).
pub fn cut_words(r: &FileRow) -> (&'static str, &'static str) {
    if copy_stopped(r) {
        (t!("not in this file"), t!("Not in this file"))
    } else {
        (t!("never saved"), t!("Never saved"))
    }
}

pub fn totals(r: &FileRow) -> Totals {
    let sum = |cut: bool| -> f64 {
        r.spans
            .iter()
            .filter(|s| !s.audio_only && (s.kind == LossKind::Cutoff) == cut)
            .map(|s| s.to - s.from)
            .sum()
    };
    Totals {
        recovered: r.recovered_seconds().unwrap_or(0.0),
        length: r.seconds.unwrap_or(0.0),
        damaged: sum(false),
        cutoff: sum(true),
    }
}

#[component]
pub fn Band(id: FileId, big: bool) -> impl IntoView {
    let store = expect_context::<Store>();
    let Some(row) = store.row(id) else {
        return ().into_any();
    };
    let detail = detail_of(id);

    // Frames and sound, once the file is repaired (or healthy) and previews are on.
    let slot = thumbs::slot(&store, id);
    let ready =
        Memo::new(move |_| store.previews.get() && row.with(|r| thumbs::eligible(r.status)));
    Effect::new(move |_| {
        if ready.get() && slot.state.with(|t| *t == Thumb::Waiting) {
            thumbs::want(store, id);
        }
    });
    let wave: RwSignal<Option<Waveform>> = RwSignal::new(None);
    Effect::new(move |_| {
        wave.set(None);
        if !ready.get() {
            return;
        }
        // The status is read so a new result loads its own sound.
        let _ = row.with(|r| r.status);
        leptos::task::spawn_local(async move {
            let w: Option<Waveform> = tauri::invoke("file_waveform", &Id { id })
                .await
                .unwrap_or(None);
            wave.try_set(w);
        });
    });
    let wave_canvas: NodeRef<html::Canvas> = NodeRef::new();
    Effect::new(move |_| {
        let _ = store.wall_width.get();
        let _ = store.theme.get();
        let _ = store.repaint.get();
        let Some(c) = wave_canvas.get() else { return };
        wave.with(|w| {
            row.with(|r| {
                if let Some(w) = w {
                    draw_wave(&c, r, w);
                }
            })
        });
    });
    // The lane's width, for how many frames fit.
    let lane_w = move || {
        if big {
            860.0
        } else {
            (store.wall_width.get() - 60.0).max(200.0)
        }
    };
    let lane_h = if big { 96.0 } else { 58.0 };
    let frames = move || {
        let on = ready.get();
        slot.state.with(|t| match t {
            Thumb::Ready(set) if on => row.with(|r| {
                let tiles = model::frame_tiles(r, &set.times, set.aspect as f64, lane_w(), lane_h);
                let key = set.key.clone();
                Some(
                    tiles
                        .into_iter()
                        .map(|(a, w, f)| {
                            let style = format!("left:{};width:{}", pct(a), pct(w));
                            match f {
                                Some(i) => {
                                    view! { <img src=thumbs::url(&key, i) style=style alt=""/> }
                                        .into_any()
                                }
                                None => view! { <i style=style></i> }.into_any(),
                            }
                        })
                        .collect_view(),
                )
            }),
            _ => None,
        })
    };

    let head = move || {
        row.with(|r| {
            let st = r.status;
            let label = match st {
                Status::Recovered if r.note.is_some() => t!("Recovered").to_string(),
                Status::Recovered => t!("Fully recovered").to_string(),
                Status::Partly => t!("Partly recovered").to_string(),
                s => tr(s.label()).to_string(),
            };
            let total = r.bar_seconds().unwrap_or(0.0);
            let fps = fps_of(detail.get().as_ref());
            view! {
                <div class="bh">
                    <span class="tg">{icon(icons::status_icon(st), if icons::spins(st) { "spin" } else { "" })}{label}</span>
                    <b>{r.name.clone()}</b>
                    <span class="sub">{message(&r.camera)}</span>
                    {r.note.clone().map(|n| view! { <span class="note">{message(&n)}</span> })}
                    <span class="sp"></span>
                    <span class="tc">{model::timecode(total, fps)}</span>
                    <button class="xb" title=t!("Close (Esc)") aria-label=t!("Close the details") on:click=move |ev| {
                        ev.stop_propagation();
                        store.selected.set(None);
                    }>{icon(icons::X, "")}</button>
                </div>
            }
        })
    };

    let timeline = move || {
        row.with(|r| {
            let total = r.bar_seconds().unwrap_or(0.0);
            let st = r.status;
            let unplaced = total <= 0.0 || matches!(st, Status::Failed | Status::Unsupported | Status::Empty);
            let ruler = model::ruler_ticks(total)
                .into_iter()
                .map(|(t, major)| {
                    let left = pct(t / total);
                    // A label near the right edge ends at its tick, so it stays in the lane.
                    let end = t / total > 0.92;
                    view! {
                        <i class:M=major class:end=end style=format!("left:{left}")>
                            {major.then(|| view! { <span>{model::tick_label(t)}</span> })}
                        </i>
                    }
                })
                .collect_view();
            let spans: Vec<Span> = r.spans.clone();
            let (cut_word, _) = cut_words(r);
            // Markers: the start and end of each lost span (up to 3 spans). Each stays inside the
            // lane: one near the right edge ends at its place, one near the left edge starts
            // there, and a narrow span gets one marker for both ends.
            let markers = spans
                .iter()
                .filter(|s| !s.audio_only)
                .take(3)
                .flat_map(|s| {
                    let cut = s.kind == LossKind::Cutoff;
                    let (a, b) = (s.from / total, s.to / total);
                    if !cut && b - a < MERGE {
                        let right = a > 0.75;
                        let style = if right {
                            format!("left:{}", pct(b))
                        } else {
                            format!("left:{}", pct(a))
                        };
                        let both = view! {
                            <div class="mk" class:r=right style=style>{format!("{}–{}", mark(s.from), mark(s.to))}</div>
                        };
                        return [both.into_any(), ().into_any()];
                    }
                    let (near_end, near_start) = (a > 0.82, b < 0.18);
                    let start = view! {
                        <div class="mk" class:cut=cut class:r=near_end style=format!("left:{}", pct(a))>{mark(s.from)}</div>
                    };
                    // A cut-off runs to the end: one marker.
                    let end = (!cut).then(|| view! {
                        <div class="mk" class:r=!near_start class:l=near_start style=format!("left:{}", pct(b))>{mark(s.to)}</div>
                    });
                    [start.into_any(), end.into_any()]
                })
                .collect_view();
            let label = |s: &Span| {
                let w = (s.to - s.from).max(0.0);
                if s.kind == LossKind::Cutoff {
                    format!("{cut_word} · \u{2212}{}", model::secs(w))
                } else if s.held {
                    tf!("\u{2212}{time} · held", time = model::secs(w))
                } else {
                    format!("\u{2212}{}", model::secs(w))
                }
            };
            let narrow = |s: &Span| (s.to - s.from).max(0.0) / total < NARROW;
            let video_spans = spans
                .iter()
                .filter(|s| !s.audio_only)
                .map(|s| {
                    let cut = s.kind == LossKind::Cutoff;
                    let w = (s.to - s.from).max(0.0);
                    let text = (!narrow(s)).then(|| view! { <em>{label(s)}</em> });
                    view! {
                        <div class="sp" class:cut=cut
                            style=format!("left:{};width:{}", pct(s.from / total), pct(w / total))>
                            {text}
                        </div>
                    }
                })
                .collect_view();
            // Labels of narrow spans, above the lane: a cut-off end's label ends at the end;
            // another's starts at its span (or ends there, near the right edge).
            let outside: Vec<_> = spans
                .iter()
                .filter(|s| !s.audio_only && narrow(s))
                .take(3)
                .map(|s| {
                    let cut = s.kind == LossKind::Cutoff;
                    let style = if cut || s.from / total > 0.7 {
                        format!("right:{}", pct(1.0 - s.to / total))
                    } else {
                        format!("left:{}", pct(s.from / total))
                    };
                    view! { <em class:cut=cut style=style>{label(s)}</em> }
                })
                .collect();
            // The row is always there in the band under a strip, so the band keeps one height.
            let outside = (!outside.is_empty() || !big)
                .then(|| view! { <div class="spl">{outside.into_iter().collect_view()}</div> });
            // The sound is gone wherever the picture is gone (unless the picture only holds
            // still), and over sound-only losses.
            let audio_spans = spans
                .iter()
                .filter(|s| s.audio_only || !s.held)
                .map(|s| {
                    let cut = s.kind == LossKind::Cutoff;
                    view! {
                        <div class="sp" class:cut=cut
                            style=format!("left:{};width:{}", pct(s.from / total), pct((s.to - s.from).max(0.0) / total))></div>
                    }
                })
                .collect_view();
            // The recovered parts, for the outcome line.
            let mut ok = Vec::new();
            let mut at = 0.0;
            for s in spans.iter().filter(|s| !s.audio_only) {
                if s.from > at {
                    ok.push((at, s.from));
                }
                at = at.max(s.to);
            }
            if at < total {
                ok.push((at, total));
            }
            let okline = ok
                .into_iter()
                .map(|(a, b)| view! { <i style=format!("left:{};width:{}", pct(a / total), pct((b - a) / total))></i> })
                .collect_view();
            let pending = matches!(
                st,
                Status::Ready | Status::Reading | Status::Unread | Status::Waiting | Status::NeedsClip
            );
            let progress = (st == Status::Repairing).then(|| {
                let p = (r.progress as f64).clamp(0.0, 1.0);
                view! { <div class="po" style=format!("left:{}", pct(p))></div> }
            });
            let has_audio = detail.with(|d| {
                d.as_ref()
                    .is_none_or(|d| d.tracks.iter().any(|t| t.kind == "audio"))
            });
            let left_out = detail.with(|d| {
                d.as_ref()
                    .map(|d| {
                        d.tracks
                            .iter()
                            .filter(|t| t.kind == "left")
                            .map(|t| t.text.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            });
            let left_lanes = left_out
                .into_iter()
                .map(|t| view! { <div class="tk x"><span>{icon(icons::AUDIO, "")}{message(&t)}</span></div> })
                .collect_view();
            if unplaced {
                let why = message(&r.line);
                return view! {
                    <div class="tl">
                        <div class="tracks"><div class="tk v none"><div class="sp all"><em>{why}</em></div></div></div>
                    </div>
                }
                .into_any();
            }
            view! {
                <div class="tl">
                    <div class="ruler">{ruler}{markers}</div>
                    {outside}
                    <div class="tracks" class:pend=pending>
                        <div class="tk v"><div class="fill"></div><div class="thf">{frames}</div>{video_spans}</div>
                        {has_audio.then(|| view! { <div class="tk a"><div class="fill"></div><canvas class="wave" node_ref=wave_canvas></canvas>{audio_spans}</div> })}
                        {left_lanes}
                        <div class="okline">{okline}</div>
                        {progress}
                    </div>
                </div>
            }
            .into_any()
        })
    };

    let legend = move || {
        row.with(|r| {
            let t = totals(r);
            let (_, cut_label) = cut_words(r);
            let size = model::size_text(r.size);
            let video = detail.with(|d| {
                d.as_ref()
                    .and_then(|d| d.tracks.iter().find(|t| t.kind == "video"))
                    .map(|t| t.text.clone())
            });
            let meta = match video {
                Some(v) => format!("{v} · {size}"),
                None => size,
            };
            let outcome = r.status.is_outcome() && r.status != Status::Failed;
            view! {
                <div class="legend">
                    {outcome.then(|| view! { <span><i class="o"></i>{tf!("Recovered {time}", time = model::secs(t.recovered))}</span> })}
                    {(t.damaged > 0.0).then(|| view! { <span><i class="l"></i>{tf!("Lost {time}", time = model::secs(t.damaged))}</span> })}
                    {(t.cutoff > 0.0).then(|| view! { <span><i class="c"></i>{format!("{cut_label} {}", model::secs(t.cutoff))}</span> })}
                    {(!outcome).then(|| view! { <span class="m">{message(&r.line)}</span> })}
                    <span class="sp2"></span>
                    <span class="m">{meta}</span>
                </div>
            }
        })
    };

    view! {
        <div class="band" class:big=big
            style=move || format!("--oc:{}", icons::status_color(row.with(|r| r.status)))
            on:click=|ev| ev.stop_propagation()>
            {(!big).then_some(head)}
            {timeline}
            {legend}
        </div>
    }
    .into_any()
}

/// Draws the sound's peaks across the audio lane, in recording time: nothing where the time
/// is not in the repaired file.
fn draw_wave(c: &web_sys::HtmlCanvasElement, r: &FileRow, w: &Waveform) {
    let (cw, ch) = (c.client_width() as f64, c.client_height() as f64);
    if cw < 2.0 || ch < 2.0 || w.peaks.is_empty() || w.seconds <= 0.0 {
        return;
    }
    let dpr = web_sys::window()
        .map_or(1.0, |w| w.device_pixel_ratio())
        .max(1.0);
    c.set_width((cw * dpr) as u32);
    c.set_height((ch * dpr) as u32);
    let Some(ctx) = c
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|x| x.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return;
    };
    let _ = ctx.set_transform(dpr, 0.0, 0.0, dpr, 0.0, 0.0);
    let total = r.bar_seconds().unwrap_or(w.seconds).max(0.001);
    ctx.set_fill_style_str(&css_var("--tx2"));
    ctx.set_global_alpha(0.75);
    let mid = ch / 2.0;
    let n = w.peaks.len() as f64;
    let mut x = 0.0;
    while x < cw {
        let t = (x + 0.75) / cw * total;
        if let Some(o) = model::out_time(&r.spans, t)
            && o <= w.seconds
        {
            let i = ((o / w.seconds) * n).floor().clamp(0.0, n - 1.0) as usize;
            let a = (w.peaks[i] as f64 / 255.0 * (mid - 1.0)).max(0.5);
            ctx.fill_rect(x, mid - a, 1.5, a * 2.0);
        }
        x += 2.0;
    }
    ctx.set_global_alpha(1.0);
}
