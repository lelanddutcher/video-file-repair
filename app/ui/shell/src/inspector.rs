//! The inspector: the selected file's outcome card, then Overview, Strategies and Log. The
//! score out of 1000 is internal (it ranks the methods tried) and is not shown here: the label,
//! the recovered and lost lengths and "What was checked" say what it means. The number stays in
//! the Log, "Copy details" and the JSON export.

use job_protocol::{FileDetail, FileId, Preview, Status};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::icons::{self, icon};
use crate::model;
use crate::store::Store;
use crate::tauri;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Strategies,
    Log,
}

#[derive(serde::Serialize)]
struct Id {
    id: FileId,
}

#[derive(serde::Serialize)]
struct Ids {
    ids: Vec<FileId>,
}

/// Arguments of `job_action`: a back-end action offered in [`FileDetail::actions`].
#[derive(serde::Serialize)]
struct Action {
    id: FileId,
    action: String,
}

#[component]
pub fn Inspector() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let tab = RwSignal::new(Tab::Overview);
    let detail: RwSignal<Option<FileDetail>> = RwSignal::new(None);
    let previews: RwSignal<Vec<Preview>> = RwSignal::new(Vec::new());

    // The selected row's status: a new status reloads the detail.
    let key = Memo::new(move |_| {
        let id = store.selected.get()?;
        let row = store.row(id)?;
        Some((id, row.with(|r| r.status)))
    });
    Effect::new(move |_| {
        let Some((id, status)) = key.get() else {
            return;
        };
        leptos::task::spawn_local(async move {
            let d: Option<FileDetail> = tauri::invoke("file_detail", &Id { id })
                .await
                .unwrap_or(None);
            if store.selected.get_untracked() == Some(id) {
                detail.set(d);
            }
        });
        previews.set(Vec::new());
        if status.is_outcome() && status != Status::Failed {
            leptos::task::spawn_local(async move {
                let p: Vec<Preview> = tauri::invoke("file_previews", &Id { id })
                    .await
                    .unwrap_or_default();
                if store.selected.get_untracked() == Some(id) {
                    previews.set(p);
                }
            });
        }
    });

    let row = move || {
        store
            .selected
            .get()
            .and_then(|id| store.row(id))
            .map(|r| r.get())
    };

    let head = move || {
        row().map(|r| {
            let folder = r.folder.clone();
            view! {
                <div class="ih"><div><div class="in">{r.name.clone()}</div><div class="ip">{folder}</div></div>
                    <button class="xb" title="Close (Esc)" aria-label="Close the details" on:click=move |_| store.selected.set(None)>{icon(icons::X, "")}</button>
                </div>
            }
        })
    };

    let card = move || {
        let r = row()?;
        let d = detail.get();
        let o = d.as_ref().and_then(|d| d.outcome.clone());
        let st = r.status;
        let title = match st {
            Status::Recovered if r.note.is_some() => "Recovered".to_string(),
            Status::Recovered => "Fully recovered".to_string(),
            Status::Partly => "Partly recovered".to_string(),
            Status::Repairing => format!("Repairing {}%", (r.progress * 100.0).round() as u32),
            s => s.label().to_string(),
        };
        let spin = if icons::spins(st) { "spin" } else { "" };
        let scored = o.as_ref().and_then(|o| o.score).filter(|_| st.is_outcome());
        let ends_early = o.as_ref().and_then(|o| o.ends_early);
        // What the checks of the repaired file looked at, so the reader can trust the label.
        let checked_why = scored.map(|_| {
            let mut s = "FootageFix checked what is in the repaired file: frames that decode, \
                         sound in step, keyframes in place."
                .to_string();
            if ends_early.is_some() {
                s.push_str(" Time that was never saved is not counted as damage.");
            }
            if st == Status::Partly {
                s.push_str(" The label says Partly because recorded data inside the file is lost.");
            }
            s
        });
        let explain = o.as_ref().map(|o| o.explain.clone()).unwrap_or_default();
        // The frame lengths are an estimate (no record of them survived): say so.
        let timing = o
            .as_ref()
            .and_then(|o| o.timing.clone())
            .filter(|_| st.is_outcome());
        let lost: Vec<_> = o.as_ref().map(|o| o.lost.clone()).unwrap_or_default();
        let range = o.as_ref().and_then(|o| {
            let rec = o.recovered_seconds?;
            // Time lost inside the file; a cut-off end is shown on its own line.
            let skipped: f64 = o
                .lost
                .iter()
                .filter(|l| l.kind != job_protocol::LossKind::Cutoff && !l.audio_only)
                .filter_map(|l| l.seconds)
                .sum();
            Some((rec, skipped))
        });
        Some(view! {
            <div class="res" style=format!("--oc:{}", icons::status_color(st))>
                <div class="rt">{icon(icons::status_icon(st), spin)}{title}</div>
                {checked_why.map(|w| view! {
                    <details class="why">
                        <summary>"What was checked"</summary>
                        <p>{w}</p>
                        {explain.into_iter().map(|l| view! { <p class="ex">{l}</p> }).collect_view()}
                    </details>
                })}
                {range.filter(|_| st.is_outcome()).map(|(rec, skipped)| view! {
                    <div class="rl">{format!("{rec:.2} s recovered")}
                        {(skipped > 0.0).then(|| view! { "\u{a0}\u{a0}"<em>{format!("{skipped:.1} s skipped")}</em> })}
                    </div>
                })}
                {timing.map(|t| view! { <p class="tnote">{t}</p> })}
                {lost.into_iter().filter(|l| l.from.is_some() && !l.audio_only).take(3).map(|l| {
                    let cut = l.kind == job_protocol::LossKind::Cutoff;
                    let what = if cut { "not saved" } else { "lost" };
                    view! {
                        <div class="rl">{format!("{:.2} – {:.2} s", l.from.unwrap_or(0.0), l.to.unwrap_or(0.0))}
                            "\u{a0}\u{a0}"<em class:cut=cut>{l.seconds.map(|s| format!("{s:.1} s {what}")).unwrap_or_default()}</em></div>
                    }
                }).collect_view()}
                {r.note.clone().map(|n| view! { <div class="rn">{icon(icons::INFO, "")}{n}</div> })}
                <div class="lead">{r.line.clone()}</div>
            </div>
        })
    };

    let tabs = move || {
        [(Tab::Overview, "Overview"), (Tab::Strategies, "Strategies"), (Tab::Log, "Log")]
            .into_iter()
            .map(|(t, l)| view! { <button class:on=move || tab.get() == t role="tab"
                aria-selected=move || (tab.get() == t).to_string() on:click=move |_| tab.set(t)>{l}</button> })
            .collect_view()
    };

    let reveal_label = cfg.reveal_label;
    let overview = move || {
        let r = row()?;
        let d = detail.get()?;
        let id = r.id;
        let tags = d
            .tags
            .iter()
            .map(|t| view! { <span>{t.clone()}</span> })
            .collect_view();
        let tracks = d
            .tracks
            .iter()
            .map(|t| {
                let (ic, name) = match t.kind.as_str() {
                    "video" => (icons::VIDEO, "Video"),
                    "left" => (icons::AUDIO, "Left out"),
                    _ => (icons::AUDIO, "Audio"),
                };
                let state = match t.state.as_str() {
                    "ok" => Some((icons::FULL, "var(--c-full)")),
                    "partly" => Some((icons::PARTLY, "var(--c-partly)")),
                    "lost" => Some((icons::FAILED, "var(--c-failed)")),
                    _ => None,
                };
                view! {
                    <div class="trk">{icon(ic, "")}<span class="tn">{name}</span><span class="tv">{t.text.clone()}</span>
                        {state.map(|(i, c)| view! { <span style=format!("color:{c};display:flex")>{icon(i, "")}</span> })}
                    </div>
                }
            })
            .collect_view();
        let pv = move || {
            let p = previews.get();
            (!p.is_empty()).then(|| {
                let figs = p
                    .into_iter()
                    .map(|p| {
                        let img = match p.image {
                            Some(src) => view! { <img src=src alt=p.label.clone()/> }.into_any(),
                            None => view! { <div class="nof">"NO FRAME"</div> }.into_any(),
                        };
                        view! { <figure>{img}<figcaption><span>{p.label.clone()}</span><span>{model::clock(p.at_seconds)}</span></figcaption></figure> }
                    })
                    .collect_view();
                view! { <div class="sl">"Preview"</div><div class="pv">{figs}</div> }
            })
        };
        let warnings = d
            .warnings
            .iter()
            .map(|w| view! { <div class="warn">{w.clone()}</div> })
            .collect_view();
        let error = d.outcome.as_ref().and_then(|o| o.error.clone());
        let retry = matches!(r.status, Status::Failed | Status::Partly);
        let extra = d
            .actions
            .iter()
            .map(|a| {
                let action = a.action.clone();
                view! {
                    <button class="btn" title=a.hint.clone() on:click=move |_| tauri::fire("job_action", Action { id, action: action.clone() })>{a.label.clone()}</button>
                }
            })
            .collect_view();
        let hints = d
            .actions
            .iter()
            .map(|a| view! { <div class="hint">{a.hint.clone()}</div> })
            .collect_view();
        // Each player family: a solid mark when measured on this computer, an outline when
        // only expected from a rule.
        let players = d
            .players
            .iter()
            .map(|p| {
                let color = match p.plays.as_str() {
                    "yes" => "var(--c-full)",
                    "issues" => "var(--c-partly)",
                    "no" => "var(--c-failed)",
                    _ => "var(--c-queued)",
                };
                let how = if p.measured {
                    "Checked on this computer"
                } else {
                    "Expected, from published support lists"
                };
                view! {
                    <div class="ply" class:rule=!p.measured title=how>
                        <span class="pm" style=format!("--pc:{color}")></span>
                        <span class="pt">{p.text.clone()}</span>
                    </div>
                }
            })
            .collect_view();
        let repair = d.repair.as_deref().and_then(|r| match r {
            "available" => Some("FootageFix can repair it."),
            "needsClip" => {
                Some("FootageFix can repair it with a healthy clip from the same camera.")
            }
            "notYet" => Some("FootageFix can't repair this kind of file yet."),
            _ => None,
        });
        // Before a repair: the clip it will use, or the one the diagnosis only suggests. After
        // a repair: the clip it actually used (it can search for another, or use a profile).
        let clip_line = match &d.outcome {
            Some(o) => o.clip_used.clone().map(|c| ("Healthy clip", c)),
            None => d.clip.clone().map(|c| {
                (
                    if d.clip_suggested {
                        "Suggested clip"
                    } else {
                        "Healthy clip"
                    },
                    c,
                )
            }),
        }
        .map(|(label, c)| view! { <dt>{label}</dt><dd>{c}</dd> });
        Some(view! {
            <div class="sl">"Diagnosis"</div>
            <div class="dx">{tags}</div>
            <div class="lead">{d.headline.clone()}" "{d.explanation.clone()}</div>
            {(!d.players.is_empty()).then(|| view! { <div class="sl">"Players"</div> })}
            {players}
            {repair.map(|r| view! { <div class="sl">"Repair"</div><div class="lead">{r}</div> })}
            {warnings}
            {error.map(|e| view! { <div class="sl">"Why it failed"</div><div class="err">{e}</div> })}
            {(!d.tracks.is_empty()).then(|| view! { <div class="sl">"Tracks"</div> })}
            {tracks}
            {pv}
            <div class="sl">"File"</div>
            <dl class="kv">
                <dt>"Camera"</dt><dd>{r.camera.clone()}</dd>
                <dt>"Format"</dt><dd>{if d.format.is_empty() { "—".to_string() } else { d.format.clone() }}</dd>
                <dt>"Size"</dt><dd>{model::size_text(r.size)}</dd>
                <dt>"Length"</dt><dd>{r.seconds.map(model::length_text).unwrap_or_else(|| "—".into())}</dd>
                <dt>"Original"</dt><dd>{d.path.clone()}</dd>
                {clip_line}
                {d.output.clone().map(|o| view! { <dt>"Output"</dt><dd>{o}</dd> })}
                {d.outcome.as_ref().map(|o| view! {
                    {o.settings.clone().map(|s| view! { <dt>"Settings from"</dt><dd>{s}</dd> })}
                    {o.unassigned_bytes.map(|b| view! { <dt>"Unassigned data"</dt><dd>{model::size_text(b)}</dd> })}
                })}
            </dl>
            {d.output_notice.clone().map(|n| view! { <div class="warn">{n}</div> })}
            <div class="acts">
                <button class="btn" on:click=move |_| tauri::fire("reveal", Id { id })>{icon(icons::REVEAL, "")}{reveal_label}</button>
                <button class="btn" on:click=move |_| tauri::fire("open_file", Id { id })>{icon(icons::PLAY, "")}"Open"</button>
                {retry.then(|| view! {
                    <button class="btn" on:click=move |_| tauri::fire("job_retry", Ids { ids: vec![id] })>{icon(icons::RETRY, "")}"Retry"</button>
                })}
                {extra}
            </div>
            {hints}
            <div class="safe">{icon(icons::LOCK, "")}"Original untouched · nothing uploaded"</div>
        })
    };

    let strategies = move || {
        let d = detail.get()?;
        let attempts = d
            .outcome
            .as_ref()
            .map(|o| o.attempts.clone())
            .unwrap_or_default();
        if !attempts.is_empty() {
            let rows = attempts
                .into_iter()
                .map(|a| {
                    let won = a.state == "won";
                    let state = match a.state.as_str() {
                        "won" | "scored" if a.note.starts_with("Rejected") => "Rejected",
                        "won" | "scored" => "Checked",
                        "failed" => "Failed",
                        _ => "Skipped",
                    };
                    view! {
                        <div class="stg" class:win=won>
                            <div class="sn">{a.label.clone()}{won.then(|| view! { <span class="w">"Used"</span> })}</div>
                            <div class="ss" style="font-size:11px">{state}</div>
                            <div class="why">{a.note.clone()}</div>
                        </div>
                    }
                })
                .collect_view();
            return Some(view! { <div class="sl">"Methods tried"</div>{rows} }.into_any());
        }
        let rows = d
            .methods
            .iter()
            .map(|m| {
                let state = match m.state.as_str() {
                    "ready" => "Will run",
                    "needsClip" => "Needs a clip",
                    _ => "Does not apply",
                };
                view! {
                    <div class="stg"><div class="sn">{m.label.clone()}</div><div class="ss" style="font-size:11px">{state}</div>
                        <div class="why">{m.why.clone()}</div></div>
                }
            })
            .collect_view();
        Some(view! { <div class="sl">"Planned methods"</div>{rows} }.into_any())
    };

    let log = move || {
        let d = detail.get()?;
        let text = d.log.join("\n");
        // The back-end's copy shortens folder paths: people paste it into public issues.
        let copy = d
            .copy_text
            .clone()
            .unwrap_or_else(|| format!("{}\n\n{}\n\n{}", d.path, text, d.technical));
        Some(view! {
            <div class="log">{if text.is_empty() { "Nothing yet.".to_string() } else { text }}</div>
            <div class="acts"><button class="btn" on:click=move |_| {
                if let Some(w) = web_sys::window() {
                    let _ = w.navigator().clipboard().write_text(&copy);
                }
            }>"Copy details"</button></div>
        })
    };

    view! {
        {head}
        {card}
        <div class="tabs" role="tablist" aria-label="Details">{tabs}</div>
        <div class="pane">
            {move || match tab.get() {
                Tab::Overview => overview().into_any(),
                Tab::Strategies => strategies().into_any(),
                Tab::Log => log().into_any(),
            }}
        </div>
    }
}
