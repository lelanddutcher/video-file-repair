//! Private agent mode: choose the folders, start, connect an agent, see how far it is, and look
//! at the names and the log.
//!
//! The back-end holds everything (`app/src-tauri/src/agent.rs`); this screen draws its
//! [`AgentView`]. What is protected and what is not stands at the top, before the first choice.
//! The names on this screen stay on it: only the connect commands can be copied.

use std::collections::BTreeSet;

use job_protocol::agent::{
    AgentCounts, AgentFile, AgentFolder, AgentLog, AgentPhase, AgentPlace, AgentView,
};
use job_protocol::i18n::{count, tr};
use job_protocol::{t, tf, tn};
use leptos::prelude::*;

use crate::config::AppConfig;
use crate::dialog;
use crate::icons::{self, icon};
use crate::report::copy;
use crate::store::Store;
use crate::tauri::{self, NoArgs};

/// Rows of the file list drawn at first, and added by "Show more".
const ROWS: usize = 200;
/// The longest wait between two looks at the files while no server watches them.
const LOOK_MS: f64 = 4000.0;
/// How long the states of the files are shown after the start of the look that they come from.
const FRESH_MS: f64 = 10_000.0;

#[derive(serde::Serialize)]
struct What {
    what: AgentFolder,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    strict: bool,
    separate_user: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    go_on: bool,
}

#[derive(serde::Serialize)]
struct Before {
    before: Option<u64>,
}

#[derive(serde::Serialize)]
struct Which {
    id: Option<String>,
}

#[derive(serde::Serialize)]
struct Page {
    page: &'static str,
}

/// Opens the screen.
pub fn open(store: Store) {
    store.agent_open.set(true);
    dialog::focus_soon(".agent h1");
}

/// Listens to the back-end, and says out loud what a person who does not see the screen must know.
pub fn watch(store: Store) {
    tauri::subscribe::<AgentView>("agent_subscribe", "onEvent", move |v| store.agent.set(v));
    Effect::new(move |before: Option<(AgentPhase, Option<String>)>| {
        let now = store.agent.with(|v| {
            let title = (v.met || v.refused).then(|| connections(v)[0].0.to_string());
            (v.phase, title)
        });
        if let Some(b) = before {
            if b.0 != now.0 {
                match now.0 {
                    AgentPhase::On => store.live.set(t!("Agent mode is on").into()),
                    AgentPhase::Off => store.live.set(t!("Agent mode is off").into()),
                    _ => {}
                }
            } else if b.1 != now.1
                && let Some(t) = &now.1
            {
                store.live.set(t.clone());
            }
        }
        now
    });
    // New files for the ordinary list, for example from the menu: show them.
    Effect::new(move |before: Option<bool>| {
        let scanning = store.phase() == job_protocol::Phase::Scanning;
        if before == Some(false) && scanning {
            store.agent_open.set(false);
        }
        scanning
    });
}

/// The way in, on the first screen.
#[component]
pub fn Link() -> impl IntoView {
    let store = expect_context::<Store>();
    view! { <button class="advl" on:click=move |_| open(store)>{t!("Private agent mode")}</button> }
}

/// In the title bar while agent mode is on and another screen is open.
#[component]
pub fn Pill() -> impl IntoView {
    let store = expect_context::<Store>();
    let on = Memo::new(move |_| {
        store.agent.with(|v| v.phase != AgentPhase::Off) && !store.agent_open.get()
    });
    view! {
        <Show when=move || on.get()>
            <button class="apill" on:click=move |_| open(store)>{icon(icons::SHIELD, "")}{t!("Agent mode is on")}</button>
        </Show>
    }
}

/// What went wrong, in words. The back-end sends a word from a list.
fn problem(word: &str) -> &'static str {
    match word {
        "folders_overlap" => t!(
            "The folder for repaired files must not be inside the folder with the broken videos, or the other way round. Choose another one."
        ),
        "other_inputs" | "other_level" => t!(
            "This folder already has a session for other videos. Choose another folder for the repaired files."
        ),
        "in_use" => t!("Agent mode already runs on this folder, in another window or a terminal."),
        "still_used" => t!(
            "The session is deleted, but another program still uses one of its temporary folders. Agent mode deletes that folder when it starts again with the same folder for repaired files."
        ),
        "damaged" => t!(
            "The saved session in this folder cannot be read. Forget it, or choose another folder."
        ),
        "other_version" => t!(
            "The session in this folder was made by another version of FootageFix and cannot go on. The repaired files stay. Forget it, or choose another folder."
        ),
        "not_found" => t!("This file or folder is no longer there."),
        "no_permission" => {
            t!("FootageFix has no permission to open or write to one of the folders.")
        }
        "disk_full" => t!("The drive for the repaired files is full."),
        "ended" => t!("Agent mode stopped by itself. Start it again to go on."),
        _ => t!("Something went wrong. Try again, or choose another folder."),
    }
}

/// What the person sees about the agents that are connected.
fn connections(v: &AgentView) -> Vec<(&'static str, &'static str, bool)> {
    let refused = (
        t!("FootageFix refused a connection"),
        t!(
            "You allow only an agent that runs as another user and cannot open your folders. This one does not."
        ),
        false,
    );
    let now = match v.protection.as_deref() {
        Some(p) => connection(p),
        None if v.met => (t!("No agent is connected now"), "", false),
        None => (t!("No agent has connected yet"), "", false),
    };
    if v.refused {
        vec![refused, now]
    } else {
        vec![now]
    }
}

/// The words for the weakest protection of the connections: a title, what it means, and whether it
/// is good news.
fn connection(protection: &str) -> (&'static str, &'static str, bool) {
    match protection {
        "separate_user" => (
            t!("An agent is connected. The system keeps it out of your folders."),
            t!(
                "It connected as another user, who cannot enter your folders. Make sure that the agent itself runs as that user, too."
            ),
            true,
        ),
        "folder_open" => (
            t!("An agent is connected. Other users can open your folders."),
            t!(
                "It runs as another user, but the system does not keep that user out. The guide shows how to close the folders. Many external drives cannot be closed."
            ),
            false,
        ),
        "none" => (
            t!("An agent is connected. Only its own settings keep it out of your folders."),
            t!(
                "It runs as you, so the system lets it open your files. The commands on this screen start Claude Code without any tool that could. FootageFix cannot check that."
            ),
            false,
        ),
        _ => (
            t!("An agent is connected. FootageFix cannot check what it can open."),
            t!(
                "It is kept out of your files only if it has no tool that opens files. The commands on this screen start Claude Code without any."
            ),
            false,
        ),
    }
}

fn place(p: AgentPlace) -> &'static str {
    match p {
        AgentPlace::Unread => t!("Not read yet"),
        AgentPlace::Open => t!("Waiting for a repair"),
        AgentPlace::Repaired => t!("Repaired"),
        AgentPlace::Closed => t!("Closed without a result"),
        AgentPlace::Healthy => t!("Healthy"),
        AgentPlace::Other => t!("Empty, unreadable or not a video"),
        AgentPlace::LendsOnly => t!("Healthy video, only lends its settings"),
        AgentPlace::NotChecked => t!("Not checked. Start agent mode to look at this file."),
    }
}

/// Why the agent closed a file.
fn reason(word: &str) -> &'static str {
    match word {
        "not_repairable" => t!("Closed: it cannot be repaired"),
        "no_healthy_clip" => t!("Closed: a healthy video from the same camera is missing"),
        "result_too_damaged" => t!("Closed: the results were too damaged"),
        "already_healthy" => t!("Closed: it is healthy"),
        "not_a_video" => t!("Closed: it is not a video"),
        _ => t!("Closed without a result"),
    }
}

/// A line with a folder and its button.
#[component]
fn Folder(
    id: &'static str,
    label: &'static str,
    note: &'static str,
    what: AgentFolder,
    #[prop(into)] paths: Signal<Vec<String>>,
    children: Children,
) -> impl IntoView {
    let shown = move || {
        let v = paths.get();
        if v.is_empty() {
            view! { <span class="none">{t!("Not chosen")}</span> }.into_any()
        } else {
            v.into_iter()
                .map(|p| view! { <code>{p}</code> })
                .collect_view()
                .into_any()
        }
    };
    let button = move || {
        if paths.with(|p| p.is_empty()) {
            t!("Choose…")
        } else {
            t!("Change…")
        }
    };
    view! {
        <div class="afo" role="group" aria-labelledby=id>
            <div><b id=id>{label}</b><small>{note}</small><div class="apath">{shown}</div></div>
            <div class="abt">{children()}
                <button class="btn" aria-describedby=id on:click=move |_| tauri::fire("agent_choose", What { what })>{button}</button></div>
        </div>
    }
}

/// What is protected and what is not.
#[component]
fn Promise() -> impl IntoView {
    view! {
        <div class="apro">
            <section aria-labelledby="ag-yes">
                <h2 id="ag-yes">{icon(icons::SHIELD, "")}{t!("What FootageFix protects")}</h2>
                <p>{t!("The agent never gets a name, a folder, a date, a place, a picture or a sound from FootageFix. It gets random ids, fixed words and rounded numbers. You can read every message.")}</p>
            </section>
            <section class="no" aria-labelledby="ag-no">
                <h2 id="ag-no">{icon(icons::INFO, "")}{t!("What it cannot protect")}</h2>
                <p>{t!("FootageFix controls only what its own tools send. An agent that can run commands or open files could open your folder itself. So connect it with the commands that FootageFix shows you: they start an agent without such tools.")}</p>
            </section>
        </div>
    }
}

/// A session is already in a folder that would take the results. The person decides.
#[component]
fn Found() -> impl IntoView {
    let v = expect_context::<Store>().agent;
    let answer = |go_on: bool| tauri::fire("agent_answer", Answer { go_on });
    let list = |v: Vec<String>| {
        v.into_iter()
            .map(|p| view! { <code>{p}</code> })
            .collect_view()
    };
    let facts = move || {
        v.with(|v| v.found.clone()).map(|f| {
            let healthy = (!f.healthy.is_empty()).then(|| {
                view! { <dt>{t!("Healthy videos from the same cameras (optional)")}</dt><dd>{list(f.healthy)}</dd> }
            });
            view! {
                <dl class="apath">
                    <dt>{t!("Folder with the broken videos")}</dt><dd>{list(f.inputs)}</dd>
                    <dt>{t!("Folder for the repaired files")}</dt><dd><code>{f.out}</code></dd>
                    {healthy}
                    <dt>{t!("Tell the agent less")}</dt><dd>{if f.strict { t!("On in this session") } else { t!("Off in this session") }}</dd>
                </dl>
                <p>{t!("At its last use:")}" "<b>{tn!(f.counts.files, "{n} file", "{n} files")}</b></p>
            }
        })
    };
    view! {
        <section class="acard afound" aria-labelledby="ag-found">
            <h2 id="ag-found">{icon(icons::INFO, "")}{t!("There is already a session here")}</h2>
            {facts}
            <p>{t!("Go on only if you started this session yourself. If somebody else gave you the folder or the drive, start a new one.")}</p>
            <div class="aact"><span class="sp"></span>
                <button class="btn" on:click=move |_| answer(true)>{t!("Go on with this session")}</button>
                <button class="btn pri" on:click=move |_| answer(false)>{t!("Start a new one")}</button></div>
        </section>
    }
}

/// Results of files that are not there any more, for example of the card before this one.
fn earlier(n: usize) -> Option<impl IntoView> {
    (n > 0).then(|| {
        view! { <p class="anow">{tn!(n, "{n} repaired file is no longer in the folder. Its result stays.", "{n} repaired files are no longer in the folder. Their results stay.")}</p> }
    })
}

#[component]
fn Setup() -> impl IntoView {
    let store = expect_context::<Store>();
    let v = store.agent;
    let inputs = Signal::derive(move || v.with(|v| v.inputs.clone()));
    let healthy = Signal::derive(move || v.with(|v| v.healthy.clone()));
    let out = Signal::derive(move || v.with(|v| v.out.iter().cloned().collect::<Vec<_>>()));
    let ready = move || v.with(|v| !v.inputs.is_empty() && v.out.is_some());
    let options = move |strict: Option<bool>, user: Option<bool>| {
        let (s, u) = v.with_untracked(|v| (v.strict, v.separate_user));
        tauri::fire(
            "agent_options",
            Options {
                strict: strict.unwrap_or(s),
                separate_user: user.unwrap_or(u),
            },
        );
    };
    // Windows: a folder has the rights of the folder it is in.
    let closed_note = if v.with_untracked(|v| v.can_check_user) {
        t!("A new folder is closed to other users of this computer.")
    } else {
        t!("Keep it inside your user folder, which Windows closes to other users.")
    };
    // The level of a session cannot change.
    let session = move || v.with(|v| v.session);
    view! {
        <Promise/>
        <Show when=move || v.with(|v| v.found.is_some())><Found/></Show>
        <div class="acard">
            <Folder id="ag-in" label=t!("Folder with the broken videos") what=AgentFolder::Input paths=inputs
                note=t!("With its subfolders. FootageFix only reads it.")>""</Folder>
            <Folder id="ag-out" label=t!("Folder for the repaired files") what=AgentFolder::Out paths=out
                note=closed_note>""</Folder>
            <Folder id="ag-ok" label=t!("Healthy videos from the same cameras (optional)") what=AgentFolder::Healthy paths=healthy
                note=t!("Many repairs need one. They only lend their settings.")>
                <Show when=move || !healthy.with(|h| h.is_empty())>
                    <button class="btn" on:click=move |_| tauri::fire("agent_no_healthy", NoArgs {})>{t!("Remove")}</button>
                </Show>
            </Folder>
            <div class="aopt">
                <label class="chk"><input type="checkbox" prop:checked=move || v.with(|v| v.strict) disabled=session
                    on:change=move |ev| options(Some(event_target_checked(&ev)), None)/>
                    <span>{t!("Tell the agent less")}<small>{t!("Rougher numbers, no camera maker, and 8 attempts for each file instead of 24.")}</small></span></label>
                <Show when=move || v.with(|v| v.can_check_user)>
                    <label class="chk"><input type="checkbox" prop:checked=move || v.with(|v| v.separate_user)
                        on:change=move |ev| options(None, Some(event_target_checked(&ev)))/>
                        <span>{t!("Accept only an agent that the system keeps out")}<small>{t!("It must run as another user of this computer. The strongest protection, with more to set up: see the guide.")}</small></span></label>
                </Show>
            </div>
            <div class="aact">
                <button class="btn" on:click=move |_| tauri::fire("open_page", Page { page: "agent" })>{icon(icons::REVEAL, "")}{t!("Open the guide")}</button>
                <span class="sp"></span>
                <Show when=move || !session()>
                    <button class="btn" on:click=move |_| tauri::fire("agent_choose", What { what: AgentFolder::Out })>{t!("Earlier session…")}</button>
                </Show>
                <button class="btn pri" disabled=move || !ready() on:click=move |_| tauri::fire("agent_start", NoArgs {})>
                    {icon(icons::PLAY, "")}{move || if session() { t!("Go on") } else { t!("Start agent mode") }}</button>
            </div>
        </div>
    }
}

/// A text to copy, all of it on the screen.
#[component]
fn Copy(#[prop(into)] text: Signal<String>, label: &'static str) -> impl IntoView {
    let done: RwSignal<Option<bool>> = RwSignal::new(None);
    let act = move |_| {
        let t = text.get_untracked();
        leptos::task::spawn_local(async move {
            let ok = copy(t).await;
            let _ = done.try_set(Some(ok));
        });
    };
    let news = move || match done.get() {
        None => "",
        Some(true) => t!("Copied."),
        Some(false) => t!("Could not copy. Select the text and copy it yourself."),
    };
    view! {
        <pre class="acmd" tabindex="0" aria-label=label>{move || text.get()}</pre>
        <div class="acopy"><button class="btn pri" on:click=act>{t!("Copy")}</button><span role="status">{news}</span></div>
    }
}

#[component]
fn Connect() -> impl IntoView {
    let store = expect_context::<Store>();
    let v = store.agent;
    let commands = Signal::derive(move || v.with(|v| v.commands.clone()));
    let other = Signal::derive(move || v.with(|v| v.other_client.clone()));
    let check = v.with_untracked(|v| v.can_check_user);
    let terminal = if check {
        t!("Open a terminal window, not one inside an editor.")
    } else {
        t!("Open PowerShell, not a terminal inside an editor.")
    };
    let closed = move || match (check, v.with(|v| v.folders_closed)) {
        (false, _) => t!("On Windows, FootageFix cannot check who can open your folders."),
        (_, true) => t!("Other users of this computer cannot enter your folders now."),
        (_, false) => t!(
            "Other users of this computer can enter your folders now. The guide shows how to close them."
        ),
    };
    if v.with_untracked(|v| v.odd_program) {
        return view! {
            <section class="acard" aria-labelledby="ag-con">
                <h2 id="ag-con">{t!("Connect Claude Code, with no other tools")}</h2>
                <p class="awarn" role="alert">{icon(icons::INFO, "")}<span>{t!("FootageFix cannot show the commands: the folder that the app is in has a hidden character or a line break in its name. Stop agent mode, move the app to another folder, and start it from there.")}</span></p>
            </section>
        }
        .into_any();
    }
    view! {
        <section class="acard" aria-labelledby="ag-con">
            <h2 id="ag-con">{t!("Connect Claude Code, with no other tools")}</h2>
            <ol class="asteps">
                <li>{terminal}</li>
                <li>{t!("Copy these commands, all of them, and run them there. Claude Code must be installed.")}
                    <Copy text=commands label=t!("Commands for Claude Code")/>
                    <small>{t!("The first line holds the key to this session. Give it to nobody else.")}</small></li>
                <li>{t!("Ask, for example:")}<q>{t!("Repair the broken videos in this FootageFix session. Accept the good results and tell me what is left.")}</q></li>
            </ol>
            <p class="awarn">{icon(icons::INFO, "")}<span>{t!("What you type there goes to the agent. Do not name or describe the videos, do not paste or drop files, and do not type ! or @.")}</span></p>
            <details>
                <summary>{t!("Stronger: let the system keep the agent out")}</summary>
                <p>{t!("Run the agent as another user of this computer, in a container or on another computer. Then it cannot open your folders, even if it can run commands.")}</p>
                <p>{closed}</p>
                <button class="btn" on:click=move |_| tauri::fire("open_page", Page { page: "agent-boundary" })>{icon(icons::REVEAL, "")}{t!("Open the guide")}</button>
            </details>
            <details>
                <summary>{t!("Another agent program")}</summary>
                <p>{t!("Any program that speaks MCP can connect with these settings. First turn off its commands, its file tools and its other servers. FootageFix cannot check that.")}</p>
                <Copy text=other label=t!("Settings for another agent program")/>
            </details>
        </section>
    }
    .into_any()
}

/// The numbers, as (label, count). Lines with nothing are left out, except the first two.
fn tiles(c: &AgentCounts) -> Vec<(&'static str, usize, &'static str)> {
    let all = [
        (t!("Repaired"), c.repaired, "good"),
        (t!("Waiting for a repair"), c.open, ""),
        (t!("Closed without a result"), c.closed, ""),
        (t!("Healthy"), c.healthy, ""),
        (t!("Empty, unreadable or not a video"), c.other, ""),
        (t!("Not read yet"), c.unread, ""),
    ];
    let mut v: Vec<_> = all.into_iter().collect();
    v.retain(|x| x.1 > 0 || x.2 == "good" || x.0 == t!("Waiting for a repair"));
    v
}

/// Only while agent mode is on. A saved number can be of another card, and somebody could erase a
/// card because "Repaired" stands here.
#[component]
fn Progress() -> impl IntoView {
    let store = expect_context::<Store>();
    let v = store.agent;
    let news = move || {
        v.with(connections)
            .into_iter()
            .map(|(title, text, good)| {
                let wait = text.is_empty();
                let ic = match (good, wait) {
                    (true, _) => icons::SHIELD,
                    (_, true) => icons::QUEUED,
                    _ => icons::INFO,
                };
                view! {
                    <p class="aconn" class:good=good class:wait=wait>{icon(ic, "")}<span><b>{title}</b>{text}</span></p>
                }
            })
            .collect_view()
    };
    let counts = move || {
        v.with(|v| v.counts).map(|c| {
            let list = tiles(&c)
                .into_iter()
                .map(|(l, n, k)| view! { <div class=k><dt>{l}</dt><dd>{count(n)}</dd></div> })
                .collect_view();
            let now = if c.unread > 0 {
                t!("Reading the files…").to_string()
            } else if c.working {
                t!("A repair runs now.").to_string()
            } else {
                t!("No repair runs now.").to_string()
            };
            let asked = v.with(|v| v.requests as usize);
            view! {
                <h3>{tn!(c.files, "{n} file", "{n} files")}</h3>
                <dl class="atiles">{list}</dl>
                <p class="anow">{now}" "{tn!(asked, "{n} message from the agent.", "{n} messages from the agent.")}
                    {(c.unreadable_folders > 0).then(|| view! { " "{tn!(c.unreadable_folders, "{n} folder could not be opened.", "{n} folders could not be opened.")} })}</p>
                {earlier(c.earlier)}
            }
        })
    };
    view! {
        <section class="acard" aria-labelledby="ag-pro">
            <h2 id="ag-pro">{t!("Progress")}</h2>
            {news}
            {counts}
        </section>
    }
}

/// Milliseconds by the clock. Not `performance.now()`: that one can stand still while the computer
/// sleeps.
fn now() -> f64 {
    js_sys::Date::now()
}

/// Loads the files again when a number changes, and every few seconds while no server runs.
#[component]
fn Files() -> impl IntoView {
    let store = expect_context::<Store>();
    let cfg = expect_context::<AppConfig>();
    let v = store.agent;
    let list: RwSignal<Option<Result<Vec<AgentFile>, String>>> = RwSignal::new(None);
    let most = RwSignal::new(ROWS);
    let key = Memo::new(move |_| {
        v.with(|v| {
            let c = v.counts.unwrap_or_default();
            (
                (v.phase, v.run),
                v.out.clone(),
                c.files,
                c.unread,
                c.repaired,
                c.closed,
            )
        })
    });
    // Without a server nobody watches the files, so the card can be another one at any time.
    // This is the number of the server that does.
    let watched = move || {
        v.with_untracked(|v| {
            matches!(v.phase, AgentPhase::On | AgentPhase::Stopping).then_some(v.run)
        })
    };
    // The look that the list comes from: when it started, and which server ran then. The states of
    // the files are shown only while they can be true: a later server says nothing about them.
    let from = StoredValue::new((0.0, None));
    let fresh = RwSignal::new(false);
    let check = move || {
        let (start, by_server) = from.get_value();
        let age = now() - start;
        let ok = (by_server.is_some() && by_server == watched()) || (0.0..FRESH_MS).contains(&age);
        if fresh.get_untracked() != ok {
            fresh.set(ok);
        }
    };
    // One look at a time. A request during a look starts one more after it.
    let (busy, again) = (StoredValue::new(false), StoredValue::new(false));
    let next = StoredValue::new(0.0);
    let load = move || {
        if busy.get_value() {
            return again.set_value(true);
        }
        busy.set_value(true);
        leptos::task::spawn_local(async move {
            loop {
                again.set_value(false);
                let (start, by_server) = (now(), watched());
                let r = tauri::invoke::<_, Vec<AgentFile>>("agent_files", &NoArgs {}).await;
                // The screen can be closed by now.
                let Some(more) = again.try_get_value() else {
                    return;
                };
                // Soon enough that the next look ends while this one still counts, if it can.
                let took = now() - start;
                next.set_value(now() + (FRESH_MS - 1000.0 - 2.0 * took).clamp(1000.0, LOOK_MS));
                from.set_value((start, by_server));
                // The same list is not drawn again: that would take the focus away.
                if list.with_untracked(|l| l.as_ref() != Some(&r)) {
                    // Never the new states with the old answer about their age, or the other way round.
                    fresh.set(false);
                    list.set(Some(r));
                }
                check();
                if !more {
                    busy.set_value(false);
                    return;
                }
            }
        });
    };
    let tick = set_interval_with_handle(
        move || {
            check();
            // A hidden window lets a drive sleep. When the clock was set back, `next` is far away.
            let wait = next.get_value() - now();
            let due = !(0.0..=LOOK_MS).contains(&wait);
            if watched().is_none() && !document().hidden() && !busy.get_value() && due {
                load();
            }
        },
        std::time::Duration::from_millis(500),
    );
    let focus = window_event_listener(leptos::ev::focus, move |_| {
        check();
        if watched().is_none() {
            load();
        }
    });
    let shown = window_event_listener(leptos::ev::visibilitychange, move |_| {
        check();
        if watched().is_none() && !document().hidden() {
            load();
        }
    });
    on_cleanup(move || {
        if let Ok(t) = tick {
            t.clear();
        }
        focus.remove();
        shown.remove();
    });
    Effect::new(move |_| {
        // `get`, not `track`: a memo that nobody has read yet does not listen to anything.
        key.get();
        check();
        load();
    });
    let reveal = move |id: Option<String>| {
        leptos::task::spawn_local(async move {
            let r = tauri::invoke::<_, serde::de::IgnoredAny>("agent_reveal", &Which { id }).await;
            if let Err(e) = r {
                store.say(problem(&word(&e)), false);
            }
        });
    };
    let label = tr(cfg.reveal_label);
    let rows = move || match list.get() {
        None => view! { <p>{t!("Reading the list…")}</p> }.into_any(),
        Some(Err(e)) => view! { <p role="alert">{problem(&word(&e))}</p> }.into_any(),
        Some(Ok(all)) => {
            let left = all.len().saturating_sub(most.get());
            // The names stay on the screen; what they stand for has to be looked up again.
            let fresh = fresh.get();
            let rows = all
                .into_iter()
                .take(most.get())
                .map(|f| {
                    if !fresh {
                        return view! {
                            <tr><td><b>{f.name}</b><small>{f.folder}</small></td>
                                <td class="wait">{t!("Reading the list…")}</td><td></td><td></td></tr>
                        }
                        .into_any();
                    }
                    let state = match &f.reason {
                        Some(r) => reason(r),
                        None => place(f.place),
                    };
                    let gone = f.place == AgentPlace::Repaired && f.output.is_none();
                    let id = if f.id.is_empty() {
                        view! { <small>{t!("New, no id yet")}</small> }.into_any()
                    } else {
                        view! { <code>{f.id.clone()}</code> }.into_any()
                    };
                    let button = f.output.clone().map(|o| {
                        let id = f.id.clone();
                        view! {
                            <small>{o}</small>
                            <button class="btn" aria-label=format!("{label}: {}", f.name) on:click=move |_| reveal(Some(id.clone()))>{label}</button>
                        }
                    });
                    view! {
                        <tr><td><b>{f.name}</b><small>{f.folder}</small></td>
                            <td class:good=f.place == AgentPlace::Repaired>{state}{gone.then(|| view! { <small>{t!("You moved or renamed the repaired file.")}</small> })}</td>
                            <td>{id}</td><td class="ares">{button}</td></tr>
                    }
                    .into_any()
                })
                .collect_view();
            view! {
                <table class="afiles">
                    <thead><tr><th scope="col">{t!("Real name")}</th><th scope="col">{t!("State")}</th><th scope="col">{t!("Id for the agent")}</th><th scope="col">{t!("Repaired file")}</th></tr></thead>
                    <tbody>{rows}</tbody>
                </table>
                {(left > 0).then(|| view! {
                    <button class="btn" on:click=move |_| most.update(|m| *m += ROWS)>{tf!("Show more ({n} left)", n = count(left))}</button>
                })}
            }
            .into_any()
        }
    };
    view! {
        <div class="abar"><p>{icon(icons::LOCK, "")}{t!("Only you see this list. Do not paste it to the agent.")}</p>
            <Show when=move || v.with(|v| v.phase == AgentPhase::Off)>
                <button class="btn" on:click=move |_| load()>{icon(icons::RETRY, "")}{t!("Refresh")}</button></Show>
            <button class="btn" on:click=move |_| reveal(None)>{icon(icons::FOLDER, "")}{t!("Show the folder")}</button></div>
        {rows}
        <Show when=move || v.with(|v| v.phase == AgentPhase::On)>
            <p class="anow">{t!("Wait until the agent is finished before you use a repaired file: it can take a result back and try again.")}</p>
        </Show>
    }
}

/// The word of an error. Tauri gives it as JSON or as plain text.
fn word(e: &str) -> String {
    e.trim_matches('"').to_string()
}

#[component]
fn Log() -> impl IntoView {
    let log: RwSignal<Option<Result<AgentLog, String>>> = RwSignal::new(None);
    let open: RwSignal<BTreeSet<u64>> = RwSignal::new(BTreeSet::new());
    let load = move |before: Option<u64>| {
        leptos::task::spawn_local(async move {
            let r = tauri::invoke::<_, AgentLog>("agent_log", &Before { before }).await;
            let _ = log.try_update(|l| match (l, r) {
                (Some(Ok(old)), Ok(new)) if before.is_some() => old.messages.extend(new.messages),
                (l, r) => *l = Some(r),
            });
        });
    };
    load(None);
    let rows = move || match log.get() {
        None => view! { <p>{t!("Reading the log…")}</p> }.into_any(),
        Some(Err(e)) => view! { <p role="alert">{problem(&word(&e))}</p> }.into_any(),
        Some(Ok(l)) if l.messages.is_empty() => view! { <p>{t!("No message yet.")}</p> }.into_any(),
        Some(Ok(l)) => {
            let last = l.messages.last().map_or(1, |m| m.n);
            let rows = l
                .messages
                .into_iter()
                .map(|m| {
                    let n = m.n;
                    if m.damaged {
                        return view! { <li class="bad"><p>{t!("This line of the log is damaged.")}</p></li> }
                            .into_any();
                    }
                    let is_open = move || open.with(|o| o.contains(&n));
                    let turn = move |_| {
                        open.update(|o| {
                            if !o.remove(&n) {
                                o.insert(n);
                            }
                        })
                    };
                    let way = if m.to_agent {
                        t!("Sent to the agent")
                    } else {
                        t!("From the agent")
                    };
                    let text = StoredValue::new(m.text);
                    view! {
                        <li class:to=m.to_agent>
                            <button aria-expanded=move || is_open().to_string() on:click=turn>
                                {icon(icons::CHEV, "")}<b>{way}</b><code>{m.tool}</code><time>{m.time.replace('T', " ").replace('Z', " UTC")}</time>
                            </button>
                            <Show when=is_open><pre tabindex="0" aria-label=way>{text.get_value()}</pre></Show>
                        </li>
                    }
                    .into_any()
                })
                .collect_view();
            view! {
                <ol class="alog">{rows}</ol>
                {(last > 1).then(|| view! { <button class="btn" on:click=move |_| load(Some(last))>{t!("Show older messages")}</button> })}
            }
            .into_any()
        }
    };
    view! {
        <div class="abar"><p>{icon(icons::LOCK, "")}{t!("Every message, exactly as it was sent, newest first.")}</p>
            <button class="btn" on:click=move |_| load(None)>{icon(icons::RETRY, "")}{t!("Refresh")}</button></div>
        {rows}
    }
}

#[component]
fn Session() -> impl IntoView {
    let log = RwSignal::new(false);
    let tab = move |is_log: bool, label: &'static str| {
        let on = move || log.get() == is_log;
        view! {
            <button class:on=on role="tab" tabindex=move || dialog::roving(on()) aria-controls="ag-pane"
                aria-selected=move || on().to_string() on:click=move |_| log.set(is_log)>{label}</button>
        }
    };
    view! {
        <section class="acard" aria-label=t!("Files and log")>
            <div class="tabs" role="tablist" aria-label=t!("Files and log") on:keydown=dialog::arrows>
                {tab(false, t!("Files and results"))}{tab(true, t!("What the agent was told"))}</div>
            <div id="ag-pane" role="tabpanel" tabindex="0" aria-label=t!("Files and log")>
                {move || if log.get() { view! { <Log/> }.into_any() } else { view! { <Files/> }.into_any() }}
            </div>
        </section>
    }
}

/// Asks before the session is deleted.
#[component]
fn Forget(ask: RwSignal<bool>) -> impl IntoView {
    let store = expect_context::<Store>();
    let act = move |_| {
        ask.set(false);
        leptos::task::spawn_local(async move {
            let r = tauri::invoke::<_, serde::de::IgnoredAny>("agent_forget", &NoArgs {}).await;
            match r {
                Ok(_) => store.say(t!("The session is deleted."), true),
                Err(e) => store.say(problem(&word(&e)), false),
            }
        });
    };
    view! {
        <dialog::Dialog title_id="forget-title" class="sheet advice" on_close=move |_| ask.set(false)>
            <h2 id="forget-title">{t!("Forget this session?")}</h2>
            <p>{t!("This deletes the list of names and ids, the log, and every result that the agent did not accept. It cannot be undone.")}</p>
            <p>{t!("The accepted repaired files and your originals stay.")}</p>
            <div class="advb">
                <button class="btn" on:click=move |_| ask.set(false)>{t!("Cancel")}</button>
                <button class="btn pri" on:click=act>{t!("Forget the session")}</button>
            </div>
        </dialog::Dialog>
    }
}

#[component]
pub fn Screen() -> impl IntoView {
    let store = expect_context::<Store>();
    let v = store.agent;
    let ask = RwSignal::new(false);
    let phase = Memo::new(move |_| v.with(|v| v.phase));
    let session = Memo::new(move |_| v.with(|v| v.session));
    let off = move || phase.get() == AgentPhase::Off;
    // A folder with a session: the lists start again when it changes.
    let out = Memo::new(move |_| v.with(|v| v.out.clone()));
    let connected =
        Memo::new(move |_| v.with(|v| v.phase == AgentPhase::On && (v.met || v.refused)));
    let state = move || match phase.get() {
        AgentPhase::Off => "",
        AgentPhase::Starting => t!("Starting…"),
        AgentPhase::On => t!("On. Keep FootageFix open while the agent works."),
        AgentPhase::Stopping => t!("Stopping…"),
    };
    view! {
        <main class="agent">
            <div class="acol">
                <div class="ahead">
                    <button class="btn" on:click=move |_| store.agent_open.set(false)>{t!("Back")}</button>
                    <h1 tabindex="-1">{t!("Private agent mode")}</h1>
                    <span class="ast">{state}</span>
                    <Show when=move || !off()>
                        <button class="btn" disabled=move || phase.get() == AgentPhase::Stopping
                            on:click=move |_| tauri::fire("agent_stop", NoArgs {})>{icon(icons::STOP, "")}{t!("Stop")}</button>
                    </Show>
                </div>
                <Show when=off>
                    <p class="alead">{t!("An AI agent repairs your videos through FootageFix, which never shows them to it. You get the repaired files under their real names.")}</p>
                </Show>
                {move || v.with(|v| v.failed.clone()).map(|w| view! {
                    <p class="aerr" role="alert">{icon(icons::FAILED, "")}{problem(&w)}</p>
                })}
                <Show when=move || off() && session.get()>
                    <div class="aearly"><p>{icon(icons::INFO, "")}<span>{t!("This folder holds an earlier session. You can go on with it, look at it below, or forget it.")}</span></p>
                        <button class="btn" on:click=move |_| ask.set(true)>{t!("Forget the session…")}</button></div>
                </Show>
                <Show when=off><Setup/></Show>
                // Once an agent is there, its progress comes first.
                <Show when=move || connected.get()><Progress/></Show>
                <Show when=move || phase.get() == AgentPhase::On><Connect/></Show>
                <Show when=move || !connected.get() && phase.get() == AgentPhase::On><Progress/></Show>
                {move || (session.get()).then(|| { out.get(); view! { <Session/> } })}
            </div>
            <Show when=move || ask.get()><Forget ask=ask/></Show>
        </main>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every word that the server can say has its own text on the screen.
    #[test]
    fn every_word_has_a_text() {
        let words = [
            "folders_overlap",
            "other_inputs",
            "in_use",
            "still_used",
            "damaged",
            "not_found",
            "no_permission",
            "disk_full",
            "ended",
        ];
        let texts: BTreeSet<_> = words.iter().map(|w| problem(w)).collect();
        assert_eq!(texts.len(), words.len());
        assert!(!texts.contains(problem("other")));
        // A text never repeats a word that it does not know.
        assert!(!problem("/home/x/SECRET").contains("SECRET"));
        assert_eq!(word("\"in_use\""), "in_use");
    }

    /// Only a checked boundary is good news.
    #[test]
    fn the_screen_does_not_promise_too_much() {
        for p in ["none", "folder_open", "not_checked", "something new"] {
            assert!(!connection(p).2, "{p}");
        }
        assert!(connection("separate_user").2);
    }

    #[test]
    fn numbers_without_files_are_left_out() {
        let c = AgentCounts {
            files: 3,
            open: 3,
            ..AgentCounts::default()
        };
        let t: Vec<_> = tiles(&c).into_iter().map(|t| (t.0, t.1)).collect();
        assert_eq!(t, [("Repaired", 0), ("Waiting for a repair", 3)]);
    }
}
