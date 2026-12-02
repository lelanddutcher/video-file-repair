//! The one-file hero: what the app shows when the job holds a single file. A calm page with
//! the file's name and facts, its outcome, the detail band drawn large, the Recovered and Lost
//! tiles, two frames from the repaired file (middle and last GOP), and Show in Finder / Retry
//! with a clip.

use job_protocol::{FileDetail, FileId, Phase, Preview, Status};
use leptos::prelude::*;

use crate::band::{self, Band};
use crate::config::AppConfig;
use crate::footer::Footer;
use crate::icons::{self, icon};
use crate::model;
use crate::store::Store;
use crate::tauri;

#[derive(serde::Serialize)]
struct Id {
    id: FileId,
}

#[component]
pub fn Hero() -> impl IntoView {
    let store = expect_context::<Store>();
    let id = Memo::new(move |_| store.ids.with(|i| i.first().copied()));
    move || {
        id.get()
            .map(|id| view! { <HeroFor id=id/> }.into_any())
            .unwrap_or_else(|| ().into_any())
    }
}

#[component]
fn HeroFor(id: FileId) -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let Some(row) = store.row(id) else {
        return ().into_any();
    };
    let detail: RwSignal<Option<FileDetail>> = band::detail_of(id);
    let previews: RwSignal<Vec<Preview>> = RwSignal::new(Vec::new());
    let status = Memo::new(move |_| row.with(|r| r.status));
    Effect::new(move |_| {
        let st = status.get();
        previews.set(Vec::new());
        if st.is_outcome() && st != Status::Failed {
            leptos::task::spawn_local(async move {
                let p: Vec<Preview> = tauri::invoke("file_previews", &Id { id })
                    .await
                    .unwrap_or_default();
                previews.set(p);
            });
        }
    });

    let head = move || {
        row.with(|r| {
            let st = r.status;
            let label = match st {
                Status::Recovered if r.note.is_some() => "Recovered".to_string(),
                Status::Recovered => "Fully recovered".to_string(),
                Status::Partly => "Partly recovered".to_string(),
                Status::Repairing => format!("Repairing {}%", (r.progress * 100.0).round() as u32),
                s => s.label().to_string(),
            };
            let video = detail.with(|d| {
                d.as_ref()
                    .and_then(|d| d.tracks.iter().find(|t| t.kind == "video"))
                    .map(|t| t.text.clone())
            });
            let mut facts = vec![r.camera.clone()];
            facts.extend(video);
            if let Some(s) = r.bar_seconds() {
                facts.push(model::secs(s));
            }
            facts.push(model::size_text(r.size));
            let spin = if icons::spins(st) { "spin" } else { "" };
            view! {
                <div class="oh">
                    <div><div class="on">{r.name.clone()}</div><div class="os">{facts.join(" · ")}</div></div>
                    <div class="op" style=format!("--oc:{}", icons::status_color(st))>{icon(icons::status_icon(st), spin)}{label}</div>
                </div>
                {r.note.clone().map(|n| view! { <div class="onote">{icon(icons::INFO, "")}{n}</div> })}
            }
        })
    };

    let tiles = move || {
        row.with(|r| {
            let t = band::totals(r);
            let st = r.status;
            let done = st.is_outcome() && st != Status::Failed;
            let damaged: Vec<String> = r
                .spans
                .iter()
                .filter(|s| !s.audio_only && s.kind != job_protocol::LossKind::Cutoff)
                .take(2)
                .map(|s| format!("{:.2}–{:.2} s", s.from, s.to))
                .collect();
            let lost_tile = if t.damaged > 0.0 {
                view! {
                    <div class="ot lost"><span>"Lost"</span><b>{model::secs(t.damaged)}</b><em>{damaged.join(", ")}</em></div>
                }
                .into_any()
            } else if t.cutoff > 0.0 {
                view! {
                    <div class="ot cut"><span>{band::cut_words(r).1}</span><b>{model::secs(t.cutoff)}</b>
                        <em>{format!("after {} · {}", model::secs(t.recovered),
                            if band::cut_words(r).0 == "never saved" { "the recording stopped" } else { "the copy stopped" })}</em></div>
                }
                .into_any()
            } else if done {
                view! { <div class="ot"><span>"Lost"</span><b>"0 s"</b><em class="ok">"Nothing missing"</em></div> }.into_any()
            } else {
                let line = r.line.clone();
                view! { <div class="ot"><span>"Diagnosis"</span><em class="dx">{line}</em></div> }.into_any()
            };
            let rec_tile = if done {
                view! { <div class="ot"><span>"Recovered"</span><b>{model::secs(t.recovered)}</b></div> }.into_any()
            } else {
                let len = r.seconds.map(model::secs).unwrap_or_else(|| "—".into());
                view! { <div class="ot"><span>"Length"</span><b>{len}</b></div> }.into_any()
            };
            view! { {rec_tile}{lost_tile} }
        })
    };

    let frames = move || {
        let p = previews.get();
        let done = status.get().is_outcome() && status.get() != Status::Failed;
        if p.is_empty() {
            let text = if done {
                "Loading frames…"
            } else {
                "Frames after the repair"
            };
            return view! {
                <div class="ot pvf empty"><span>{text}</span></div>
                <div class="ot pvf empty"><span>{text}</span></div>
            }
            .into_any();
        }
        p.into_iter()
            .map(|p| {
                let img = match p.image {
                    Some(src) => view! { <img src=src alt=p.label.clone()/> }.into_any(),
                    None => view! { <div class="nof">"NO FRAME"</div> }.into_any(),
                };
                view! {
                    <figure class="ot pvf">{img}<figcaption>{format!("{} · {}", p.label, model::clock(p.at_seconds))}</figcaption></figure>
                }
            })
            .collect_view()
            .into_any()
    };

    let reveal_label = cfg.reveal_label;
    let foot = move || {
        if store.phase() != Phase::Done {
            return view! { <Footer/> }.into_any();
        }
        let st = status.get();
        let camera = row.with(|r| r.camera.clone());
        let retry = matches!(st, Status::Partly | Status::Failed);
        view! {
            <div class="badge">{icon(icons::SHIELD, "")}"Originals untouched"</div>
            <div class="sp"></div>
            <button class="btn" title="Start a new, empty job" on:click=move |_| tauri::fire("job_clear", tauri::NoArgs {})>"New job"</button>
            {retry.then(|| view! {
                <button class="btn" title="Choose a healthy clip from the same camera, then repair again"
                    on:click=move |_| crate::clipslot::choose_clip(store, camera.clone())>
                    {icon(icons::RETRY, "")}"Retry with a clip"</button>
            })}
            <button class="btn pri lg" disabled=st == Status::Failed
                on:click=move |_| tauri::fire("reveal", Id { id })>{icon(icons::REVEAL, "")}{reveal_label}</button>
        }
        .into_any()
    };

    view! {
        <div class="one">
            <div class="ow">
                {head}
                {move || {
                    let camera = row.with(|r| r.camera.clone());
                    let needs = status.get() == Status::NeedsClip;
                    let helps = store.job.with(|j| j.clips.iter().any(|c| {
                        c.camera == camera && c.helps > 0
                            && (c.suggested.is_some() || c.searching || c.clip.is_some())
                    }));
                    (needs || helps).then(|| view! {
                        <div class="owell"><crate::clipslot::ClipWell camera=camera waiting=usize::from(needs)/></div>
                    })
                }}
                <Band id=id big=true/>
                <div class="ofs">{tiles}{frames}</div>
            </div>
        </div>
        <footer class="foot">{foot}</footer>
    }
    .into_any()
}
