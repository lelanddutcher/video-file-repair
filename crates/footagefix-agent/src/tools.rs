//! The tools an agent can call: what each takes, what it returns, and what it does.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::broker::{Broker, is_away, open_for_repair, rank};
use crate::facts::Fields;
use crate::precision::{Grid, Level};
use crate::protect::PROTECTION;
use crate::schema;
use crate::session::{Check, Decision, File, ItemState, Job, Request, Session, Settings};
use crate::vocab as v;
use crate::wire::{Checked, Id, IdKind, Kind, KnownIds, MAX_EXACT, Max, Val, field, optional};

/// Why a request was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    UnknownTool,
    BadArgument,
    UnknownId,
    FileChanged,
    NotReadYet,
    CannotRead,
    NoAttemptsLeft,
    FileClosed,
    NotAClip,
    ClipOnly,
    WindowNeedsScan,
    WindowTooSmall,
    NothingToDo,
    NotKept,
    SaveFailed,
    Blocked,
    Crashed,
}

impl Refusal {
    /// The code, and what to do.
    pub fn text(self) -> (&'static str, &'static str) {
        match self {
            Refusal::UnknownTool => ("unknown_tool", "Use a tool from the tool list."),
            Refusal::BadArgument => (
                "bad_argument",
                "An argument is missing, unknown or not one of the allowed values. See the input schema.",
            ),
            Refusal::UnknownId => (
                "unknown_id",
                "Use an id from list_files, compare_attempts or session_info.",
            ),
            Refusal::FileChanged => (
                "file_changed",
                "Another file is at this place now. Use list_files again.",
            ),
            Refusal::NotReadYet => (
                "not_read_yet",
                "The files are still being read. Wait until session_info says reading_files is false.",
            ),
            Refusal::CannotRead => ("cannot_read", "The file cannot be read."),
            Refusal::NoAttemptsLeft => (
                "no_attempts_left",
                "This file has no attempts left. Accept or reject what there is. Only the person can raise the limit.",
            ),
            Refusal::FileClosed => (
                "file_closed",
                "The file was accepted or rejected. Call reopen first.",
            ),
            Refusal::NotAClip => (
                "not_a_healthy_clip",
                "Choose a file whose can_lend_settings is true.",
            ),
            Refusal::ClipOnly => ("clip_only", "This file is here only to lend its settings."),
            Refusal::WindowNeedsScan => (
                "window_needs_generic_scan",
                "skip_start_percent and skip_end_percent work only with method generic_scan.",
            ),
            Refusal::WindowTooSmall => {
                ("window_too_small", "Leave at least 10 percent of the file.")
            }
            Refusal::NothingToDo => ("nothing_to_do", "No file matches."),
            Refusal::NotKept => (
                "result_not_kept",
                "Only the best three results of a file are kept. Run the attempt again.",
            ),
            Refusal::SaveFailed => (
                "save_failed",
                "The computer could not write. Tell the person.",
            ),
            Refusal::Blocked => (
                "blocked",
                "The answer was held back by the privacy check. Tell the person.",
            ),
            Refusal::Crashed => (
                "internal_error",
                "Something went wrong inside FootageFix. Tell the person.",
            ),
        }
    }
}

/// What one argument may be.
#[derive(Clone, Copy)]
enum In {
    Bool,
    Word(&'static [&'static str]),
    Method,
    Id(IdKind),
    Files,
    Int {
        min: i64,
        max: i64,
    },
    /// A share of the file, in the level's window steps, up to 90.
    Window,
}

#[derive(Clone, Copy)]
struct Arg {
    name: &'static str,
    kind: In,
    required: bool,
    about: &'static str,
}

const fn need(name: &'static str, kind: In, about: &'static str) -> Arg {
    Arg {
        name,
        kind,
        required: true,
        about,
    }
}

const fn may(name: &'static str, kind: In, about: &'static str) -> Arg {
    Arg {
        name,
        kind,
        required: false,
        about,
    }
}

const FILE: In = In::Id(IdKind::File);
const JOB: In = In::Id(IdKind::Job);

type Run = fn(&Broker, &Args, &'static str) -> Result<Val, Refusal>;

pub(crate) struct Tool {
    pub name: &'static str,
    title: &'static str,
    about: &'static str,
    args: &'static [Arg],
    out: Kind,
    /// Changes nothing.
    reads: bool,
    run: Run,
}

/// Checked arguments. Every value came from the lists above.
struct Args(Map<String, Value>);

impl Args {
    fn id(&self, name: &str) -> Result<Id, Refusal> {
        self.id_opt(name).ok_or(Refusal::BadArgument)
    }
    fn id_opt(&self, name: &str) -> Option<Id> {
        self.0.get(name)?.as_str().and_then(Id::parse)
    }
    fn files(&self) -> Option<Vec<Id>> {
        let a = self.0.get("files")?.as_array()?;
        let mut v: Vec<Id> = Vec::new();
        for id in a.iter().filter_map(|x| Id::parse(x.as_str()?)) {
            if !v.contains(&id) {
                v.push(id);
            }
        }
        Some(v)
    }
    fn word(&self, name: &str) -> Option<&str> {
        self.0.get(name)?.as_str()
    }
    fn int(&self, name: &str) -> Option<i64> {
        self.0.get(name)?.as_i64()
    }
    fn yes(&self, name: &str) -> bool {
        self.0.get(name).and_then(Value::as_bool).unwrap_or(false)
    }
}

impl In {
    fn accepts(self, x: &Value, level: Level) -> bool {
        match self {
            In::Bool => x.is_boolean(),
            In::Word(w) => x.as_str().is_some_and(|s| w.contains(&s)),
            In::Method => x.as_str().is_some_and(|s| v::methods().contains(&s)),
            In::Id(k) => x.as_str().and_then(Id::parse).is_some_and(|i| i.is(k)),
            In::Files => x.as_array().is_some_and(|a| {
                (1..=MAX_FILES).contains(&a.len()) && a.iter().all(|x| FILE.accepts(x, level))
            }),
            In::Int { min, max } => x.as_i64().is_some_and(|n| (min..=max).contains(&n)),
            In::Window => x
                .as_i64()
                .is_some_and(|n| (0..=90).contains(&n) && n % level.window_step() == 0),
        }
    }

    fn json_schema(self, level: Level) -> Value {
        match self {
            In::Bool => json!({ "type": "boolean" }),
            In::Word(w) => json!({ "type": "string", "enum": w }),
            In::Method => json!({ "type": "string", "enum": v::methods() }),
            In::Id(k) => Kind::Id(k).json_schema(level),
            In::Files => json!({
                "type": "array", "minItems": 1, "maxItems": MAX_FILES,
                "items": Kind::Id(IdKind::File).json_schema(level)
            }),
            In::Int { min, max } => json!({ "type": "integer", "minimum": min, "maximum": max }),
            In::Window => json!({
                "type": "integer", "minimum": 0, "maximum": 90, "multipleOf": level.window_step()
            }),
        }
    }
}

/// Files in one request.
const MAX_FILES: usize = 1000;
/// Rows in one answer.
const PAGE: usize = 50;
/// Longest `wait_seconds`.
const MAX_WAIT: i64 = 25;

const COUNT: Kind = Kind::Num(Grid::Exact(MAX_EXACT));
const FILE_STATES: &[&str] = &["open", "accepted", "rejected", "clip_only"];
const JOB_STATES: &[&str] = &["waiting", "running", "finished", "stopped"];
const ITEM_STATES: &[&str] = &["waiting", "file_missing", "running", "done", "skipped"];
pub(crate) const REASONS: &[&str] = &[
    "not_repairable",
    "no_healthy_clip",
    "result_too_damaged",
    "already_healthy",
    "not_a_video",
];
const SOURCES: &[&str] = &["auto", "built_in", "clip"];
const CHECKS: &[&str] = &["full", "quick", "none"];

const REQUEST: Kind = Kind::Object(&[
    optional(
        "method",
        Kind::Method,
        "Missing: every method that applies.",
    ),
    field("settings", Kind::Word(SOURCES), ""),
    optional("clip", Kind::Id(IdKind::File), ""),
    field("use_anyway", Kind::Bool, ""),
    field("skip_start_percent", Kind::Num(Grid::Exact(90)), ""),
    field("skip_end_percent", Kind::Num(Grid::Exact(90)), ""),
    field("try_all", Kind::Bool, ""),
    field("rotate", Kind::Num(Grid::Exact(270)), ""),
    field("check", Kind::Word(CHECKS), ""),
]);

const DONE: Kind = Kind::Object(&[
    field("file", Kind::Id(IdKind::File), ""),
    field("state", Kind::Word(FILE_STATES), ""),
]);

const JOB_REF: Kind = Kind::Object(&[
    field("job", Kind::Id(IdKind::Job), ""),
    field("state", Kind::Word(JOB_STATES), ""),
    field("files", COUNT, "Files in the job."),
]);

/// The settings that `try_repair` and `batch_repair` share.
const TUNING: [Arg; 9] = [
    may(
        "method",
        In::Method,
        "One repair method. Default: every method that applies, least invasive first, until one recovers everything.",
    ),
    may(
        "settings",
        In::Word(SOURCES),
        "Where the codec settings may come from. auto (default): every healthy file, the file itself and built-in camera profiles, best fit first. built_in: no healthy files. clip: the file given in clip.",
    ),
    may("clip", FILE, "The healthy file to use, with settings=clip."),
    may(
        "use_anyway",
        In::Bool,
        "Canon: use the clip even when its frame rate or recording mode looks different.",
    ),
    may(
        "skip_start_percent",
        In::Window,
        "generic_scan only: leave out this much of the media data at the start, for example a damaged part.",
    ),
    may(
        "skip_end_percent",
        In::Window,
        "generic_scan only: the same at the end.",
    ),
    may(
        "try_all",
        In::Bool,
        "Run every method that applies, even after one recovered everything.",
    ),
    may(
        "rotate",
        In::Int { min: 0, max: 270 },
        "Turn the picture clockwise when it plays: 0, 90, 180 or 270.",
    ),
    may(
        "check",
        In::Word(CHECKS),
        "How the result is tested. full (default): decode all and measure frozen, flat, black and silent parts. quick: decode only. none: no decoding.",
    ),
];

const fn with_tuning<const N: usize>(first: [Arg; 2]) -> [Arg; N] {
    let mut out = [first[0]; N];
    out[1] = first[1];
    let extra = N - TUNING.len();
    let mut i = 0;
    while i < TUNING.len() {
        out[extra + i] = TUNING[i];
        i += 1;
    }
    out
}

const TRY_ARGS: [Arg; 10] = {
    let f = need("file", FILE, "");
    with_tuning([f, f])
};
const BATCH_ARGS: [Arg; 11] = with_tuning([
    may(
        "files",
        In::Files,
        "The files. Default: every open file that needs a repair and has no attempt yet.",
    ),
    may("group", In::Id(IdKind::Group), "Only files of this group."),
]);

pub(crate) const TOOLS: &[Tool] = &[
    Tool {
        name: "session_info",
        title: "Session",
        about: "Privacy level, protection in force, limits, counts and jobs. Call this first.",
        args: &[],
        out: Kind::Object(&[
            field(
                "level",
                Kind::Word(&["standard", "strict"]),
                "How coarse the numbers are.",
            ),
            field(
                "protection",
                Kind::Word(PROTECTION),
                "separate_user: the system keeps you from the files. Anything else: only your own restraint may do so. Do not look for the files.",
            ),
            field(
                "reading_files",
                Kind::Bool,
                "Files are still being read; lists are not complete.",
            ),
            field("files", COUNT, ""),
            field("files_read", COUNT, ""),
            field("healthy", COUNT, "Files that can lend their settings."),
            field(
                "open",
                COUNT,
                "Files that need a repair and have no decision.",
            ),
            field("accepted", COUNT, ""),
            field("rejected", COUNT, ""),
            field("unreadable_folders", COUNT, ""),
            field("attempts_per_file", COUNT, ""),
            field(
                "most_bytes_known_per_file",
                COUNT,
                "The most information these tools can give about one file.",
            ),
            field(
                "ffmpeg_found",
                Kind::Bool,
                "Without ffmpeg, results are not decoded.",
            ),
            field("jobs", Kind::List(&JOB_REF, Max::N(PAGE)), "Newest first."),
        ]),
        reads: true,
        run: session_info,
    },
    Tool {
        name: "list_files",
        title: "List files",
        about: "Files by random id, in id order. The order means nothing. Files of one group have the same picture settings; a healthy file of the group is the first choice as the clip.",
        args: &[
            may("state", In::Word(FILE_STATES), ""),
            may("verdict", In::Word(v::VERDICTS), ""),
            may("group", In::Id(IdKind::Group), ""),
            may(
                "can_lend_settings",
                In::Bool,
                "true: only healthy files that can serve as a clip.",
            ),
            may("after", FILE, "Continue after this file."),
            may(
                "limit",
                In::Int {
                    min: 1,
                    max: PAGE as i64,
                },
                "Default 50.",
            ),
        ],
        out: Kind::Object(&[
            field("matching", COUNT, "Files that match, on all pages."),
            field("more", Kind::Bool, "Call again with after = the last file."),
            field(
                "files",
                Kind::List(
                    &Kind::Object(&[
                        field("file", Kind::Id(IdKind::File), ""),
                        field("state", Kind::Word(FILE_STATES), ""),
                        optional(
                            "kind",
                            Kind::Word(v::KINDS),
                            "Missing while the file is not read yet.",
                        ),
                        optional("verdict", Kind::Word(v::VERDICTS), ""),
                        optional("group", Kind::Id(IdKind::Group), ""),
                        field("can_lend_settings", Kind::Bool, ""),
                        field("attempts", COUNT, ""),
                        optional("best_score", Kind::Num(Grid::Score), ""),
                    ]),
                    Max::N(PAGE),
                ),
                "",
            ),
        ]),
        reads: true,
        run: list_files,
    },
    Tool {
        name: "diagnose",
        title: "Diagnose a file",
        about: "What the file is, what is wrong with it, and which repair methods apply. Numbers are rounded, and the same every time.",
        args: &[need("file", FILE, "")],
        out: Kind::Object(&[
            field("file", Kind::Id(IdKind::File), ""),
            optional("group", Kind::Id(IdKind::Group), ""),
            field("state", Kind::Word(FILE_STATES), ""),
            field("attempts_left", COUNT, ""),
            field("facts", schema::FACTS, ""),
        ]),
        reads: true,
        run: diagnose,
    },
    Tool {
        name: "structure_map",
        title: "Structure map",
        about: "Where the media data, the index, zeros and damage are in the file, in equal parts.",
        args: &[need("file", FILE, "")],
        out: Kind::Object(&[
            field("file", Kind::Id(IdKind::File), ""),
            field("map", schema::MAP, ""),
        ]),
        reads: true,
        run: |b, a, _| {
            let id = a.id("file")?;
            let m = b.map(&id)?;
            Ok(Val::Obj(vec![
                ("file", Val::Id(id)),
                ("map", Val::Checked(m)),
            ]))
        },
    },
    Tool {
        name: "find_clips",
        title: "Find healthy clips",
        about: "Tests the settings of healthy files on a file without an index. Not needed for canon_dat, whose method picks a clip itself.",
        args: &[need("file", FILE, "")],
        out: Kind::Object(&[
            field("file", Kind::Id(IdKind::File), ""),
            field("result", schema::CLIPS, ""),
        ]),
        reads: true,
        run: |b, a, _| {
            let id = a.id("file")?;
            let c = b.clips(&id)?;
            Ok(Val::Obj(vec![
                ("file", Val::Id(id)),
                ("result", Val::Checked(c)),
            ]))
        },
    },
    Tool {
        name: "try_repair",
        title: "Try a repair",
        about: "Starts one repair attempt with these settings and returns a job. The original is only read. Each file has a limited number of attempts. Follow it with job_status, then compare_attempts.",
        args: &TRY_ARGS,
        out: JOB_REF,
        reads: false,
        run: |b, a, _| {
            let request = request(b, a)?;
            start(b, vec![a.id("file")?], request, true)
        },
    },
    Tool {
        name: "batch_repair",
        title: "Repair many files",
        about: "The same as try_repair for many files, one attempt each. Files that are closed or have no attempts left are left out.",
        args: &BATCH_ARGS,
        out: JOB_REF,
        reads: false,
        run: batch,
    },
    Tool {
        name: "job_status",
        title: "Job status",
        about: "How far a job is. With wait_seconds, returns as soon as another file is done. A file with the state file_missing cannot be read now, for example because its drive is not connected. It goes on by itself when it is back: tell the person, and do not wait for it.",
        args: &[
            need("job", JOB, ""),
            may(
                "wait_seconds",
                In::Int {
                    min: 0,
                    max: MAX_WAIT,
                },
                "Default 0.",
            ),
            may(
                "skip",
                In::Int {
                    min: 0,
                    max: MAX_FILES as i64,
                },
                "Leave out this many files at the start of the list.",
            ),
        ],
        out: Kind::Object(&[
            field("job", Kind::Id(IdKind::Job), ""),
            field("state", Kind::Word(JOB_STATES), ""),
            field("files", COUNT, ""),
            field("finished", COUNT, "Files done or skipped."),
            optional(
                "progress_percent",
                Kind::Num(Grid::Progress),
                "Of the file that is running.",
            ),
            field(
                "items",
                Kind::List(
                    &Kind::Object(&[
                        field("file", Kind::Id(IdKind::File), ""),
                        field("state", Kind::Word(ITEM_STATES), ""),
                        optional("attempt", Kind::Id(IdKind::Attempt), ""),
                        optional("outcome", Kind::Word(v::OUTCOMES), ""),
                        optional("score", Kind::Num(Grid::Score), ""),
                    ]),
                    Max::N(PAGE),
                ),
                "",
            ),
        ]),
        reads: true,
        run: job_status,
    },
    Tool {
        name: "cancel_job",
        title: "Stop a job",
        about: "Stops a job. The attempt that was running counts, and its result is lost. resume_job goes on with the files that are left.",
        args: &[need("job", JOB, "")],
        out: JOB_REF,
        reads: false,
        run: |b, a, _| {
            let id = a.id("job")?;
            b.stop_job(&id)?;
            job_ref(&b.state(), &id)
        },
    },
    Tool {
        name: "resume_job",
        title: "Resume a job",
        about: "Goes on with a job that was stopped, by cancel_job or because the program was closed.",
        args: &[need("job", JOB, "")],
        out: JOB_REF,
        reads: false,
        run: |b, a, _| {
            let id = a.id("job")?;
            b.resume_job(&id)?;
            job_ref(&b.state(), &id)
        },
    },
    Tool {
        name: "compare_attempts",
        title: "Compare attempts",
        about: "Every attempt on a file with its settings and measures, best first. The order uses exact scores.",
        args: &[
            need("file", FILE, ""),
            may(
                "skip",
                In::Int { min: 0, max: 200 },
                "Leave out this many of the best.",
            ),
        ],
        out: Kind::Object(&[
            field("file", Kind::Id(IdKind::File), ""),
            field("state", Kind::Word(FILE_STATES), ""),
            field("attempts_left", COUNT, ""),
            field(
                "attempts",
                Kind::List(
                    &Kind::Object(&[
                        field("attempt", Kind::Id(IdKind::Attempt), ""),
                        field("kept", Kind::Bool, "Its result can be accepted."),
                        field("accepted", Kind::Bool, ""),
                        field("settings", REQUEST, "What was asked."),
                        field("result", schema::RESULT, ""),
                    ]),
                    Max::N(PAGE),
                ),
                "",
            ),
        ]),
        reads: true,
        run: compare,
    },
    Tool {
        name: "accept",
        title: "Accept a result",
        about: "Gives the person this result as a new file under the real name, and closes the file. Results of other attempts on it are deleted.",
        args: &[need("attempt", In::Id(IdKind::Attempt), "")],
        out: DONE,
        reads: false,
        run: |b, a, _| {
            let file = b.accept(&a.id("attempt")?)?;
            done(b, file)
        },
    },
    Tool {
        name: "accept_best",
        title: "Accept the best results",
        about: "Accepts the best result of each open file that scores at least min_score.",
        args: &[
            need(
                "min_score",
                In::Int { min: 0, max: 1000 },
                "Compared with the rounded score.",
            ),
            may("files", In::Files, "Default: every open file."),
            may(
                "only_complete",
                In::Bool,
                "Only results from which nothing more can be recovered.",
            ),
        ],
        out: Kind::Object(&[
            field("accepted", COUNT, ""),
            field("left", COUNT, "Files left open."),
            field("failed", COUNT, "Results that could not be saved."),
        ]),
        reads: false,
        run: accept_best,
    },
    Tool {
        name: "reject",
        title: "Close without a result",
        about: "Closes a file that cannot be repaired well enough. The person sees the reason.",
        args: &[
            need("file", FILE, ""),
            need("reason", In::Word(REASONS), ""),
        ],
        out: DONE,
        reads: false,
        run: |b, a, _| {
            let file = a.id("file")?;
            let reason = a.word("reason").unwrap_or_default().to_string();
            b.decide(&file, Decision::Rejected { reason })?;
            done(b, file)
        },
    },
    Tool {
        name: "reopen",
        title: "Open a file again",
        about: "Undoes accept or reject.",
        args: &[need("file", FILE, "")],
        out: DONE,
        reads: false,
        run: |b, a, _| {
            let file = a.id("file")?;
            b.decide(&file, Decision::Open)?;
            done(b, file)
        },
    },
];

/// The tool list as MCP wants it.
pub(crate) fn list(level: Level) -> Value {
    TOOLS
        .iter()
        .map(|t| {
            let mut props = Map::new();
            for a in t.args {
                let mut s = a.kind.json_schema(level);
                if let (Value::Object(o), false) = (&mut s, a.about.is_empty()) {
                    o.insert("description".into(), a.about.into());
                }
                props.insert(a.name.into(), s);
            }
            let required: Vec<&str> = t
                .args
                .iter()
                .filter(|a| a.required)
                .map(|a| a.name)
                .collect();
            json!({
                "name": t.name,
                "title": t.title,
                "description": t.about,
                "inputSchema": {
                    "type": "object", "properties": props, "required": required,
                    "additionalProperties": false
                },
                "outputSchema": t.out.json_schema(level),
                "annotations": {
                    "readOnlyHint": t.reads, "destructiveHint": false, "openWorldHint": false
                }
            })
        })
        .collect()
}

/// Runs a tool and checks its answer against its schema.
pub(crate) fn call(
    b: &Broker,
    name: &str,
    args: &Value,
    protection: &'static str,
) -> Result<Checked, Refusal> {
    let t = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or(Refusal::UnknownTool)?;
    let level = b.state().level;
    let given = match args {
        Value::Null => Map::new(),
        Value::Object(o) => o.clone(),
        _ => return Err(Refusal::BadArgument),
    };
    let ok = given.iter().all(|(k, x)| {
        t.args
            .iter()
            .any(|a| a.name == k && a.kind.accepts(x, level))
    }) && t
        .args
        .iter()
        .all(|a| !a.required || given.contains_key(a.name));
    if !ok {
        return Err(Refusal::BadArgument);
    }
    let found = b.found_files(Duration::from_secs(5));
    let val = (t.run)(b, &Args(given), protection).map_err(|r| match r {
        // The id may be of a file that is not found yet.
        Refusal::UnknownId if !found => Refusal::NotReadYet,
        r => r,
    })?;
    let s = b.state();
    t.out.seal(val, level, &*s).map_err(|_| Refusal::Blocked)
}

// ---- The tools ------------------------------------------------------------------------------

fn file_state(s: &Session, f: &File) -> &'static str {
    match f.decision {
        _ if s.roots[f.root].clips_only => "clip_only",
        Decision::Open => "open",
        Decision::Accepted { .. } => "accepted",
        Decision::Rejected { .. } => "rejected",
    }
}

/// Broken, and no decision yet.
fn needs_repair(s: &Session, f: &File) -> bool {
    file_state(s, f) == "open"
        && f.facts.as_ref().is_some_and(|x| {
            !matches!(
                x.word("verdict"),
                Some("healthy" | "healthy_but_hard" | "not_a_video" | "empty" | "unreadable")
            )
        })
}

fn job_state(j: &Job) -> &'static str {
    if !j.unfinished() {
        "finished"
    } else if j.stopped {
        "stopped"
    } else if j.items.iter().any(|i| i.state != ItemState::Waiting) {
        "running"
    } else {
        "waiting"
    }
}

fn job_ref(s: &Session, id: &Id) -> Result<Val, Refusal> {
    let j = s.jobs.get(id).ok_or(Refusal::UnknownId)?;
    Ok(Val::Obj(vec![
        ("job", Val::Id(id.clone())),
        ("state", Val::Word(job_state(j))),
        ("files", Val::exact(j.items.len())),
    ]))
}

fn done(b: &Broker, file: Id) -> Result<Val, Refusal> {
    let s = b.state();
    let state = file_state(&s, s.files.get(&file).ok_or(Refusal::UnknownId)?);
    Ok(Val::Obj(vec![
        ("file", Val::Id(file)),
        ("state", Val::Word(state)),
    ]))
}

/// Where one file is, for the person's screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Not read yet.
    Unread,
    /// Broken, and no decision yet.
    Open,
    /// The person has a repaired file.
    Repaired,
    /// Closed by the agent without a result.
    Closed,
    Healthy,
    /// Empty, not a video, or not readable.
    Other,
    /// From a folder of healthy videos.
    LendsOnly,
    /// Nobody looked whether it is still the same file.
    NotChecked,
}

pub(crate) fn place(s: &Session, f: &File) -> Place {
    let verdict = f.facts.as_ref().map(|x| x.word("verdict"));
    match (&f.decision, verdict) {
        _ if s.roots[f.root].clips_only => Place::LendsOnly,
        (Decision::Accepted { .. }, _) => Place::Repaired,
        (Decision::Rejected { .. }, _) => Place::Closed,
        (_, None) => Place::Unread,
        _ if needs_repair(s, f) => Place::Open,
        (_, Some(Some("healthy" | "healthy_but_hard"))) => Place::Healthy,
        _ => Place::Other,
    }
}

/// How many files are where, for the person's screen. Each file counts once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Counts {
    /// All files to repair (not the healthy ones that only lend their settings).
    pub files: usize,
    /// Not read yet.
    pub unread: usize,
    /// Broken, and no decision yet.
    pub open: usize,
    /// The person has a repaired file.
    pub repaired: usize,
    /// Closed by the agent without a result.
    pub closed: usize,
    pub healthy: usize,
    /// Empty, not a video, or not readable.
    pub other: usize,
    pub lend_only: usize,
    /// Repaired files that are not there any more. Their results stay.
    pub earlier: usize,
    pub unreadable_folders: usize,
    /// An attempt runs now.
    pub working: bool,
}

/// Counts the files of a session, also one that no server has open.
pub fn counts(s: &Session) -> Counts {
    let mut c = Counts {
        unreadable_folders: s.unreadable_folders,
        earlier: (s.gone.values())
            .filter(|g| matches!(g.file.decision, Decision::Accepted { .. }))
            .count(),
        working: (s.jobs.values()).any(|j| j.items.iter().any(|i| i.state == ItemState::Running)),
        ..Counts::default()
    };
    for f in s.files.values() {
        *match place(s, f) {
            Place::LendsOnly => {
                c.lend_only += 1;
                continue;
            }
            Place::Unread | Place::NotChecked => &mut c.unread,
            Place::Open => &mut c.open,
            Place::Repaired => &mut c.repaired,
            Place::Closed => &mut c.closed,
            Place::Healthy => &mut c.healthy,
            Place::Other => &mut c.other,
        } += 1;
        c.files += 1;
    }
    c
}

fn session_info(b: &Broker, _: &Args, protection: &'static str) -> Result<Val, Refusal> {
    let s = b.state();
    let count = |f: &dyn Fn(&File) -> bool| Val::exact(s.files.values().filter(|x| f(x)).count());
    let mut jobs: Vec<(&Id, &Job)> = s.jobs.iter().collect();
    jobs.sort_by_key(|(_, j)| std::cmp::Reverse(j.number));
    let jobs = jobs
        .into_iter()
        .take(PAGE)
        .map(|(id, _)| job_ref(&s, id))
        .collect::<Result<Vec<_>, _>>()?;
    let bytes = (schema::ceiling_bits(s.level, s.limit) / 8.0).ceil() as usize;
    Ok(Val::Obj(vec![
        ("level", Val::Word(s.level.word())),
        ("protection", Val::Word(protection)),
        ("reading_files", Val::Bool(b.reading())),
        ("files", count(&|_| true)),
        ("files_read", count(&|f| f.facts.is_some())),
        ("healthy", count(&|f| f.lends)),
        ("open", count(&|f| needs_repair(&s, f))),
        (
            "accepted",
            count(&|f| matches!(f.decision, Decision::Accepted { .. })),
        ),
        (
            "rejected",
            count(&|f| matches!(f.decision, Decision::Rejected { .. })),
        ),
        ("unreadable_folders", Val::exact(s.unreadable_folders)),
        ("attempts_per_file", Val::exact(s.limit as usize)),
        ("most_bytes_known_per_file", Val::exact(bytes)),
        (
            "ffmpeg_found",
            Val::Bool(footagefix_core::ffmpeg::ffmpeg_path().is_some()),
        ),
        ("jobs", Val::List(jobs)),
    ]))
}

fn list_files(b: &Broker, a: &Args, _: &'static str) -> Result<Val, Refusal> {
    let s = b.state();
    let word = |f: &File, k: &str| f.facts.as_ref().and_then(|x| x.word(k)).map(str::to_string);
    let matching: Vec<(&Id, &File)> = s
        .files
        .iter()
        .filter(|(_, f)| a.word("state").is_none_or(|w| w == file_state(&s, f)))
        .filter(|(_, f)| {
            a.word("verdict")
                .is_none_or(|w| word(f, "verdict").as_deref() == Some(w))
        })
        .filter(|(_, f)| {
            a.id_opt("group")
                .is_none_or(|g| f.group.as_ref() == Some(&g))
        })
        .filter(|(_, f)| a.0.get("can_lend_settings").is_none_or(|w| *w == f.lends))
        .collect();
    let after = a.id_opt("after");
    let rest: Vec<_> = matching
        .iter()
        .filter(|(id, _)| after.as_ref().is_none_or(|x| *id > x))
        .collect();
    let limit = a.int("limit").unwrap_or(PAGE as i64) as usize;
    let rows = rest.iter().take(limit).map(|(id, f)| {
        let best = rank(&s, id)
            .first()
            .and_then(|i| s.attempts[i].result.num("score"));
        let mut r = Fields::default();
        r.put("file", Val::Id((*id).clone()))
            .put("state", Val::Word(file_state(&s, f)))
            .maybe(
                "kind",
                word(f, "kind").map(|w| Val::Word(v::listed(v::KINDS, &w))),
            )
            .maybe(
                "verdict",
                word(f, "verdict").map(|w| Val::Word(v::listed(v::VERDICTS, &w))),
            )
            .maybe("group", f.group.clone().map(Val::Id))
            .put("can_lend_settings", Val::Bool(f.lends))
            .put("attempts", Val::exact(f.used as usize))
            .maybe(
                "best_score",
                best.map(|n| Val::down(Grid::Score, s.level, n as f64)),
            );
        r.done()
    });
    Ok(Val::Obj(vec![
        ("matching", Val::exact(matching.len())),
        ("more", Val::Bool(rest.len() > limit)),
        ("files", Val::List(rows.collect())),
    ]))
}

fn diagnose(b: &Broker, a: &Args, _: &'static str) -> Result<Val, Refusal> {
    let id = a.id("file")?;
    let s = b.state();
    let f = s.files.get(&id).ok_or(Refusal::UnknownId)?;
    let facts = f.facts.clone().ok_or(Refusal::NotReadYet)?;
    let mut r = Fields::default();
    r.maybe("group", f.group.clone().map(Val::Id))
        .put("state", Val::Word(file_state(&s, f)))
        .put(
            "attempts_left",
            Val::exact(s.limit.saturating_sub(f.used) as usize),
        )
        .put("facts", Val::Checked(facts))
        .put("file", Val::Id(id));
    Ok(r.done())
}

/// Reads the tuning arguments.
fn request(b: &Broker, a: &Args) -> Result<Request, Refusal> {
    let s = b.state();
    let clip = a.id_opt("clip");
    let settings = match (a.word("settings"), &clip) {
        (Some("clip") | None, Some(c)) => {
            let f = s.files.get(c).ok_or(Refusal::UnknownId)?;
            if !f.lends {
                return Err(Refusal::NotAClip);
            }
            Settings::Clip
        }
        (Some("clip"), None) | (Some(_), Some(_)) => return Err(Refusal::BadArgument),
        (Some("built_in"), None) => Settings::BuiltIn,
        _ => Settings::Auto,
    };
    let window = |k| a.int(k).unwrap_or(0) as u8;
    let (skip_start, skip_end) = (window("skip_start_percent"), window("skip_end_percent"));
    if (skip_start, skip_end) != (0, 0) && a.word("method") != Some("generic_scan") {
        return Err(Refusal::WindowNeedsScan);
    }
    if skip_start + skip_end > 90 {
        return Err(Refusal::WindowTooSmall);
    }
    let rotate = a.int("rotate").unwrap_or(0) as u16;
    if rotate % 90 != 0 {
        return Err(Refusal::BadArgument);
    }
    Ok(Request {
        method: a.word("method").map(str::to_string),
        settings,
        clip,
        use_anyway: a.yes("use_anyway"),
        skip_start,
        skip_end,
        try_all: a.yes("try_all"),
        rotate,
        check: match a.word("check") {
            Some("quick") => Check::Quick,
            Some("none") => Check::None,
            _ => Check::Full,
        },
    })
}

/// `one`: a refusal for the one file is an error, not a skipped file.
fn start(b: &Broker, files: Vec<Id>, request: Request, one: bool) -> Result<Val, Refusal> {
    let files = {
        let s = b.state();
        let mut ok = Vec::new();
        for id in files {
            let f = s.files.get(&id).ok_or(Refusal::UnknownId)?;
            let refusal = if s.roots[f.root].clips_only {
                Refusal::ClipOnly
            } else if f.decision != Decision::Open {
                Refusal::FileClosed
            } else if f.used >= s.limit {
                Refusal::NoAttemptsLeft
            } else if f.facts.is_none() {
                Refusal::NotReadYet
            } else {
                ok.push(id);
                continue;
            };
            if one {
                return Err(refusal);
            }
        }
        ok
    };
    if files.is_empty() {
        return Err(Refusal::NothingToDo);
    }
    let id = b.add_job(files, request)?;
    job_ref(&b.state(), &id)
}

fn batch(b: &Broker, a: &Args, _: &'static str) -> Result<Val, Refusal> {
    let request = request(b, a)?;
    let group = a.id_opt("group");
    let files = {
        let s = b.state();
        let list = a.files().unwrap_or_else(|| {
            s.files
                .iter()
                .filter(|(_, f)| needs_repair(&s, f) && open_for_repair(&s, f) && f.used == 0)
                .map(|(id, _)| id.clone())
                .collect()
        });
        if !list.iter().all(|id| s.files.contains_key(id)) {
            return Err(Refusal::UnknownId);
        }
        list.into_iter()
            .filter(|id| group.is_none() || s.files[id].group == group)
            .collect()
    };
    start(b, files, request, false)
}

fn job_status(b: &Broker, a: &Args, _: &'static str) -> Result<Val, Refusal> {
    let id = a.id("job")?;
    if !b.state().knows(IdKind::Job, id.as_str()) {
        return Err(Refusal::UnknownId);
    }
    let wait = a.int("wait_seconds").unwrap_or(0) as u64;
    b.wait_for(&id, Duration::from_secs(wait));
    let s = b.state();
    let j = s.jobs.get(&id).ok_or(Refusal::UnknownId)?;
    let finished = |i: ItemState| matches!(i, ItemState::Done | ItemState::Skipped);
    let running = j.items.iter().any(|i| i.state == ItemState::Running);
    let skip = a.int("skip").unwrap_or(0) as usize;
    let items = j.items.iter().skip(skip).take(PAGE).map(|i| {
        let result = i
            .attempt
            .as_ref()
            .and_then(|x| s.attempts.get(x))
            .map(|x| &x.result);
        let mut r = Fields::default();
        r.put("file", Val::Id(i.file.clone()))
            .put(
                "state",
                Val::Word(match i.state {
                    ItemState::Waiting if is_away(&s, j, i) => "file_missing",
                    ItemState::Waiting => "waiting",
                    ItemState::Running => "running",
                    ItemState::Done => "done",
                    ItemState::Skipped => "skipped",
                }),
            )
            .maybe("attempt", i.attempt.clone().map(Val::Id))
            .maybe(
                "outcome",
                result
                    .and_then(|r| r.word("outcome"))
                    .and_then(|w| v::OUTCOMES.iter().find(|o| **o == w))
                    .map(|w| Val::Word(w)),
            )
            .maybe(
                "score",
                result
                    .and_then(|r| r.num("score"))
                    .map(|n| Val::down(Grid::Score, s.level, n as f64)),
            );
        r.done()
    });
    let items = Val::List(items.collect());
    let mut r = Fields::default();
    r.put("job", Val::Id(id.clone()))
        .put("state", Val::Word(job_state(j)))
        .put("files", Val::exact(j.items.len()))
        .put(
            "finished",
            Val::exact(j.items.iter().filter(|i| finished(i.state)).count()),
        )
        .maybe(
            "progress_percent",
            running.then(|| Val::down(Grid::Progress, s.level, b.percent() as f64)),
        )
        .put("items", items);
    Ok(r.done())
}

fn request_val(q: &Request) -> Val {
    let mut r = Fields::default();
    let method = q.method.as_deref();
    r.maybe(
        "method",
        v::methods()
            .iter()
            .find(|m| Some(**m) == method)
            .map(|m| Val::Word(m)),
    )
    .put(
        "settings",
        Val::Word(match q.settings {
            Settings::Auto => "auto",
            Settings::BuiltIn => "built_in",
            Settings::Clip => "clip",
        }),
    )
    .maybe("clip", q.clip.clone().map(Val::Id))
    .put("use_anyway", Val::Bool(q.use_anyway))
    .put("skip_start_percent", Val::exact(q.skip_start.into()))
    .put("skip_end_percent", Val::exact(q.skip_end.into()))
    .put("try_all", Val::Bool(q.try_all))
    .put("rotate", Val::exact(q.rotate.into()))
    .put(
        "check",
        Val::Word(match q.check {
            Check::Full => "full",
            Check::Quick => "quick",
            Check::None => "none",
        }),
    );
    r.done()
}

fn compare(b: &Broker, a: &Args, _: &'static str) -> Result<Val, Refusal> {
    let id = a.id("file")?;
    let s = b.state();
    let f = s.files.get(&id).ok_or(Refusal::UnknownId)?;
    let accepted = match &f.decision {
        Decision::Accepted { attempt, .. } => Some(attempt),
        _ => None,
    };
    let skip = a.int("skip").unwrap_or(0) as usize;
    let rows = rank(&s, &id).into_iter().skip(skip).take(PAGE).map(|i| {
        let x = &s.attempts[&i];
        Val::Obj(vec![
            ("kept", Val::Bool(x.kept)),
            ("accepted", Val::Bool(accepted == Some(&i))),
            ("settings", request_val(&x.request)),
            ("result", Val::Checked(x.result.clone())),
            ("attempt", Val::Id(i)),
        ])
    });
    let rows = Val::List(rows.collect());
    Ok(Val::Obj(vec![
        ("state", Val::Word(file_state(&s, f))),
        (
            "attempts_left",
            Val::exact(s.limit.saturating_sub(f.used) as usize),
        ),
        ("attempts", rows),
        ("file", Val::Id(id)),
    ]))
}

fn accept_best(b: &Broker, a: &Args, _: &'static str) -> Result<Val, Refusal> {
    let min = a.int("min_score").unwrap_or(1000);
    let (best, open) = {
        let s = b.state();
        let list = a
            .files()
            .unwrap_or_else(|| s.files.keys().cloned().collect());
        if !list.iter().all(|id| s.files.contains_key(id)) {
            return Err(Refusal::UnknownId);
        }
        let open: Vec<Id> = list
            .into_iter()
            .filter(|id| needs_repair(&s, &s.files[id]))
            .collect();
        let good = |i: &Id| {
            let x = &s.attempts[i];
            x.kept
                && x.result.num("score").is_some_and(|n| n >= min)
                && (x.complete || !a.yes("only_complete"))
        };
        let best: Vec<Id> = open
            .iter()
            .filter_map(|f| rank(&s, f).into_iter().find(|i| good(i)))
            .collect();
        (best, open.len())
    };
    let tried = best.len();
    let accepted = best.iter().filter(|i| b.accept(i).is_ok()).count();
    Ok(Val::Obj(vec![
        ("accepted", Val::exact(accepted)),
        ("left", Val::exact(open - accepted)),
        ("failed", Val::exact(tried - accepted)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codes are unique, and the published list is well formed.
    #[test]
    fn the_tool_list_is_complete() {
        for level in [Level::Standard, Level::Strict] {
            let l = list(level);
            assert_eq!(l.as_array().unwrap().len(), TOOLS.len());
            for (t, j) in TOOLS.iter().zip(l.as_array().unwrap()) {
                assert_eq!(
                    j["inputSchema"]["properties"].as_object().unwrap().len(),
                    t.args.len(),
                    "{}",
                    t.name
                );
                assert_eq!(j["outputSchema"]["type"], "object");
                assert!(!t.about.is_empty());
            }
        }
        // rotate: 45 is a whole number in range, but not a quarter turn.
        assert!(In::Int { min: 0, max: 270 }.accepts(&json!(45), Level::Standard));
        assert!(!In::Window.accepts(&json!(7), Level::Standard));
        assert!(!In::Window.accepts(&json!(5), Level::Strict));
    }
}
