//! The detail band: one file's recording as a timeline. A ruler with timecodes, a video lane
//! and an audio lane, each lost span hatched at its place with markers at its start and end, a
//! lane for each track the repair left out, and the Recovered / Lost totals.
//!
//! The Strips view opens it under the selected row; the one-file hero shows it large (`big`).
//! It is plain HTML and CSS: one band exists at a time. Thumbnails and the waveform come in M3;
//! until then the lanes are tinted by outcome.

use job_protocol::{FileDetail, FileId, FileRow, LossKind, Span, Status};
use leptos::prelude::*;

use crate::icons::{self, icon};
use crate::model;
use crate::store::Store;
use crate::tauri;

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
        format!("{t:.2} s")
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
    pub damaged: f64,
    pub cutoff: f64,
}

/// How a cut-off end is named: "never saved" (the recording stopped), or "not in this file"
/// (a copy or download stopped; the back-end says so in the row's note).
pub fn cut_words(r: &FileRow) -> (&'static str, &'static str) {
    if r.note
        .as_deref()
        .is_some_and(|n| n.contains("not in this file"))
    {
        ("not in this file", "Not in this file")
    } else {
        ("never saved", "Never saved")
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
        recovered: r.seconds.unwrap_or(0.0),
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

    let head = move || {
        row.with(|r| {
            let st = r.status;
            let label = match st {
                Status::Recovered if r.note.is_some() => "Recovered".to_string(),
                Status::Recovered => "Fully recovered".to_string(),
                Status::Partly => "Partly recovered".to_string(),
                s => s.label().to_string(),
            };
            let total = r.bar_seconds().unwrap_or(0.0);
            let fps = fps_of(detail.get().as_ref());
            view! {
                <div class="bh">
                    <span class="tg">{icon(icons::status_icon(st), if icons::spins(st) { "spin" } else { "" })}{label}</span>
                    <b>{r.name.clone()}</b>
                    <span class="sub">{r.camera.clone()}</span>
                    {r.note.clone().map(|n| view! { <span class="note">{n}</span> })}
                    <span class="sp"></span>
                    <span class="tc">{model::timecode(total, fps)}</span>
                    <button class="xb" title="Close (Esc)" on:click=move |ev| {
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
            let unplaced = total <= 0.0 || matches!(st, Status::Failed | Status::Unsupported);
            let ruler = model::ruler_ticks(total)
                .into_iter()
                .map(|(t, major)| {
                    let left = pct(t / total);
                    view! {
                        <i class:M=major style=format!("left:{left}")>
                            {major.then(|| view! { <span>{model::tick_label(t)}</span> })}
                        </i>
                    }
                })
                .collect_view();
            let spans: Vec<Span> = r.spans.clone();
            let (cut_word, _) = cut_words(r);
            // Markers: the start and end of each lost span (up to 3 spans).
            let markers = spans
                .iter()
                .filter(|s| !s.audio_only)
                .take(3)
                .flat_map(|s| {
                    let cut = s.kind == LossKind::Cutoff;
                    let start = view! {
                        <div class="mk" class:cut=cut style=format!("left:{}", pct(s.from / total))>{mark(s.from)}</div>
                    };
                    // A cut-off runs to the end: one marker.
                    let end = (!cut).then(|| view! {
                        <div class="mk r" style=format!("left:{}", pct(s.to / total))>{mark(s.to)}</div>
                    });
                    [start.into_any(), end.into_any()]
                })
                .collect_view();
            let video_spans = spans
                .iter()
                .filter(|s| !s.audio_only)
                .map(|s| {
                    let cut = s.kind == LossKind::Cutoff;
                    let w = (s.to - s.from).max(0.0);
                    let text = if cut {
                        format!("{cut_word} · \u{2212}{}", model::secs(w))
                    } else if s.held {
                        format!("\u{2212}{} · held", model::secs(w))
                    } else {
                        format!("\u{2212}{}", model::secs(w))
                    };
                    view! {
                        <div class="sp" class:cut=cut
                            style=format!("left:{};width:{}", pct(s.from / total), pct(w / total))>
                            <em>{text}</em>
                        </div>
                    }
                })
                .collect_view();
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
                Status::Ready | Status::Reading | Status::Waiting | Status::NeedsClip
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
                .map(|t| view! { <div class="tk x"><span>{icon(icons::AUDIO, "")}{t}</span></div> })
                .collect_view();
            if unplaced {
                let why = r.line.clone();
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
                    <div class="tracks" class:pend=pending>
                        <div class="tk v"><div class="fill"></div>{video_spans}</div>
                        {has_audio.then(|| view! { <div class="tk a"><div class="fill"></div>{audio_spans}</div> })}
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
                    {outcome.then(|| view! { <span><i class="o"></i>{format!("Recovered {}", model::secs(t.recovered))}</span> })}
                    {(t.damaged > 0.0).then(|| view! { <span><i class="l"></i>{format!("Lost {}", model::secs(t.damaged))}</span> })}
                    {(t.cutoff > 0.0).then(|| view! { <span><i class="c"></i>{format!("{cut_label} {}", model::secs(t.cutoff))}</span> })}
                    {(!outcome).then(|| view! { <span class="m">{r.line.clone()}</span> })}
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
