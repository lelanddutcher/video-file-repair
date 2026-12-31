//! The one-file hero: what the app shows when the job holds a single file. A calm page with
//! the file's name and facts, its outcome, the detail band drawn large, the Recovered and Lost
//! tiles, two frames from the repaired file (middle and last GOP), and Show in Finder / Retry
//! with a clip.

use job_protocol::i18n::{message, number, tr};
use job_protocol::{FileDetail, FileId, Phase, Preview, Status};
use job_protocol::{t, tf};
use leptos::prelude::*;

use crate::band::{self, Band};
use crate::config::AppConfig;
use crate::footer::Footer;
use crate::icons::{self, icon};
use crate::inspector::advice;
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
                Status::Recovered if r.note.is_some() => t!("Recovered").to_string(),
                Status::Recovered => t!("Fully recovered").to_string(),
                Status::Partly => t!("Partly recovered").to_string(),
                Status::Repairing => tf!("Repairing {n}%", n = (r.progress * 100.0).round() as u32),
                s => tr(s.label()).to_string(),
            };
            let video = detail.with(|d| {
                d.as_ref()
                    .and_then(|d| d.tracks.iter().find(|t| t.kind == "video"))
                    .map(|t| t.text.clone())
            });
            let mut facts = vec![message(&r.camera)];
            facts.extend(video);
            if let Some(s) = r.bar_seconds() {
                facts.push(model::secs(s));
            }
            facts.push(model::size_text(r.size));
            let spin = if icons::spins(st) { "spin" } else { "" };
            view! {
                <div class="oh">
                    <div><h1 class="on">{r.name.clone()}</h1><div class="os">{facts.join(" · ")}</div></div>
                    <div class="op" style=format!("--oc:{}", icons::status_color(st))>{icon(icons::status_icon(st), spin)}{label}</div>
                </div>
                {r.note.clone().map(|n| view! { <div class="onote">{icon(icons::INFO, "")}{message(&n)}</div> })}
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
                .map(|s| format!("{}–{}", number(&format!("{:.2}", s.from)), number(&format!("{:.2} s", s.to))))
                .collect();
            let lost_tile = if t.damaged > 0.0 {
                view! {
                    <div class="ot lost"><span>{t!("Lost")}</span><b>{model::secs(t.damaged)}</b><em>{damaged.join(", ")}</em></div>
                }
                .into_any()
            } else if t.cutoff > 0.0 {
                view! {
                    <div class="ot cut"><span>{band::cut_words(r).1}</span><b>{model::secs(t.cutoff)}</b>
                        <em>{if band::copy_stopped(r) {
                            tf!("after {time} · the copy stopped", time = model::secs(t.length))
                        } else {
                            tf!("after {time} · the recording stopped", time = model::secs(t.length))
                        }}</em></div>
                }
                .into_any()
            } else if done {
                view! { <div class="ot"><span>{t!("Lost")}</span><b>"0\u{a0}s"</b><em class="ok">{t!("Nothing missing")}</em></div> }.into_any()
            } else {
                let line = message(&r.line);
                view! { <div class="ot"><span>{t!("Diagnosis")}</span><em class="dx">{line}</em></div> }.into_any()
            };
            let rec_tile = if done {
                view! { <div class="ot"><span>{t!("Recovered")}</span><b>{model::secs(t.recovered)}</b></div> }.into_any()
            } else {
                let len = r.seconds.map(model::secs).unwrap_or_else(|| "—".into());
                view! { <div class="ot"><span>{t!("Length")}</span><b>{len}</b></div> }.into_any()
            };
            view! { {rec_tile}{lost_tile} }
        })
    };

    let frames = move || {
        let p = previews.get();
        let done = status.get().is_outcome() && status.get() != Status::Failed;
        if p.is_empty() {
            let text = if done {
                t!("Loading frames…")
            } else {
                t!("Frames after the repair")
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
                    Some(src) => view! { <img src=src alt=message(&p.label)/> }.into_any(),
                    None => view! { <div class="nof">{t!("NO FRAME")}</div> }.into_any(),
                };
                view! {
                    <figure class="ot pvf">{img}<figcaption>{format!("{} · {}", message(&p.label), model::clock(p.at_seconds))}</figcaption></figure>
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
            <crate::footer::Safe/>
            <div class="sp"></div>
            <button class="btn" title=t!("Start a new, empty job") on:click=move |_| tauri::fire("job_clear", tauri::NoArgs {})>{t!("New job")}</button>
            {crate::thumbs::eligible(st).then(|| {
                let others = detail.with(|d| d.as_ref().map_or(0, |d| d.others));
                view! { <crate::player::Button id=id others=others/> }
            })}
            {crate::report::wanted(st).then(|| view! { <crate::report::Button id=id/> })}
            {retry.then(|| view! {
                <button class="btn" title=t!("Choose a healthy clip from the same camera, then repair again")
                    on:click=move |_| crate::clipslot::choose_clip(store, camera.clone())>
                    {icon(icons::RETRY, "")}{t!("Retry with a clip")}</button>
            })}
            <button class="btn pri lg" disabled=st == Status::Failed
                on:click=move |_| tauri::fire("reveal", Id { id })>{icon(icons::REVEAL, "")}{tr(reveal_label)}</button>
        }
        .into_any()
    };

    view! {
        <div class="one" role="main">
            <div class="ow">
                <crate::advice::CardNotice/>
                <crate::moving::Notice/>
                {head}
                {move || advice(status.get(), detail.with(|d| d.as_ref().is_some_and(|d| d.nothing_recorded)))}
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
                {move || {
                    let done = matches!(status.get(), Status::Recovered | Status::Partly);
                    let q = detail.with(|d| d.as_ref()?.outcome.as_ref()?.rate.clone());
                    q.filter(|_| done).map(|q| view! { <crate::rate::Ask id=id q=q/> })
                }}
                <div class="ofs">{tiles}{frames}</div>
                {move || detail.with(|d| d.as_ref().is_some_and(|d| d.can_share)).then(|| view! {
                    <div class="acts"><crate::share::Button id=id/></div>
                })}
            </div>
        </div>
        <footer class="foot">{foot}</footer>
    }
    .into_any()
}
