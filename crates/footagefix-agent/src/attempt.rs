//! One repair attempt: the engine's pipeline with an agent's settings, then the measures.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use footagefix_core::diagnose::Diagnosis;
use footagefix_core::ffmpeg::DecodeCoverage;
use footagefix_core::pipeline::score::{self, Score};
use footagefix_core::pipeline::{
    self, Applicability, AttemptState, Context, DecodeMode, FixOptions, FixReport, FixResult,
    Outcome, PipelineEvent, ScoreOptions, Strategy, StrategyId,
};
use footagefix_core::repair::{RecordingHint, ReferenceSource, RepairOptions, Rotation};
use footagefix_core::{Error, Result};

use crate::facts::{Fields, share};
use crate::precision::{Grid, Level};
use crate::quality::{self, Look, Looks};
use crate::session::{Check, Request};
use crate::vocab as v;
use crate::wire::Val;

/// What to run.
pub struct Attempt<'a> {
    pub input: &'a Path,
    pub output: &'a Path,
    pub reference: ReferenceSource,
    pub request: &'a Request,
    /// The original's name: some cameras write the recording time into it.
    pub name: Option<String>,
    pub level: Level,
    pub cancel: Arc<AtomicBool>,
    /// Gets 0 to 100.
    pub progress: &'a (dyn Fn(u32) + Sync),
    /// Called when a method has read the original to the end: is it still there?
    pub still: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// What came out.
pub struct Done {
    pub result: Val,
    pub score: u32,
    pub complete: bool,
    pub written: bool,
    /// The original was still there when the method that made the result had read it.
    pub whole: bool,
}

/// An engine strategy that scans only the window the agent chose and keeps the code of its error.
struct Tuned {
    inner: Box<dyn Strategy>,
    skip_start: u8,
    skip_end: u8,
    failure: Arc<Mutex<Option<&'static str>>>,
    still: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The methods that read the whole original.
    whole: Arc<Mutex<Vec<StrategyId>>>,
}

impl Tuned {
    /// The diagnosis with a smaller media range.
    fn windowed(&self, d: &Diagnosis) -> Diagnosis {
        let mut d = d.clone();
        if self.inner.id() != StrategyId::GenericScan || (self.skip_start, self.skip_end) == (0, 0)
        {
            return d;
        }
        let start = d.payload_offset.unwrap_or(0);
        let mdat = d.mp4.as_mut().and_then(|m| m.mdat.as_mut());
        let len = mdat
            .as_ref()
            .map_or(d.file_size.saturating_sub(start), |m| m.payload_in_file);
        let part = |p: u8| (len as u128 * p as u128 / 100) as u64;
        let (a, b) = (part(self.skip_start), part(self.skip_end));
        d.payload_offset = Some(start + a);
        match mdat {
            Some(m) => m.payload_in_file = len.saturating_sub(a + b),
            None => {
                d.tail_zero_bytes = d.tail_zero_bytes.max(b);
                // Without a lost header the scan would start at the first byte again.
                d.head_zero_bytes = d.head_zero_bytes.max(a);
            }
        }
        d
    }
}

impl Strategy for Tuned {
    fn id(&self) -> StrategyId {
        self.inner.id()
    }
    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability {
        self.inner.applies(d, ctx)
    }
    fn run(
        &self,
        d: &Diagnosis,
        ctx: &Context,
        out: &Path,
        events: &mut dyn FnMut(&PipelineEvent),
    ) -> Result<Outcome> {
        let r = self.inner.run(&self.windowed(d), ctx, out, events);
        match &r {
            Ok(_) if (self.still)() => {
                let mut w = self.whole.lock().unwrap_or_else(|e| e.into_inner());
                w.push(self.inner.id());
            }
            Ok(_) => {}
            Err(e) => *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(code(e)),
        }
        r
    }
}

fn code(e: &Error) -> &'static str {
    v::listed(v::FAILURES, e.user_message().kind)
}

pub(crate) fn failed(why: &'static str) -> Done {
    Done {
        result: Val::Obj(vec![
            ("outcome", Val::Word("failed")),
            ("failure", Val::Word(why)),
            ("complete", Val::Bool(false)),
            ("lost", Val::List(Vec::new())),
            ("decoded", Val::Word("not_checked")),
        ]),
        score: 0,
        complete: false,
        written: false,
        whole: false,
    }
}

/// Runs the attempt. `None` when it was cancelled.
pub fn run(a: &Attempt) -> Option<Done> {
    let r = catch_unwind(AssertUnwindSafe(|| run_inner(a)));
    if a.cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(a.output);
        return None;
    }
    // A crash inside the engine must not stop the broker, and its message stays here.
    r.unwrap_or_else(|_| {
        let _ = std::fs::remove_file(a.output);
        Some(failed("crashed"))
    })
}

fn run_inner(a: &Attempt) -> Option<Done> {
    let q = a.request;
    let failure = Arc::new(Mutex::new(None));
    let whole = Arc::new(Mutex::new(Vec::new()));
    let strategies: Vec<Box<dyn Strategy>> = pipeline::default_strategies()
        .into_iter()
        .filter(|s| match &q.method {
            Some(m) => s.id().name() == m,
            None => v::methods().contains(&s.id().name()),
        })
        .map(|inner| {
            Box::new(Tuned {
                inner,
                skip_start: q.skip_start,
                skip_end: q.skip_end,
                failure: failure.clone(),
                still: a.still.clone(),
                whole: whole.clone(),
            }) as Box<dyn Strategy>
        })
        .collect();
    let opts = FixOptions {
        output: Some(a.output.to_path_buf()),
        reference: Some(a.reference.clone()),
        try_all: q.try_all,
        cancel: Some(a.cancel.clone()),
        repair: RepairOptions {
            rotation: Rotation::from_degrees(q.rotate.into()).filter(|_| q.rotate != 0),
            force_reference: q.use_anyway,
            hint: a.name.clone().map(|name| RecordingHint {
                name: Some(name),
                ..Default::default()
            }),
            ..Default::default()
        },
        score: ScoreOptions {
            decode: match q.check {
                Check::Full => DecodeMode::Full,
                Check::Quick => DecodeMode::Auto,
                Check::None => DecodeMode::Off,
            },
        },
        ..Default::default()
    };
    let report = pipeline::fix_with(a.input, &opts, &strategies, &mut |e| {
        if let PipelineEvent::Progress { done, total, .. } = e {
            (a.progress)((share(*done as f64, *total as f64) * 0.6) as u32);
        }
    });
    let report = match report {
        Ok(r) => r,
        Err(e) => return Some(failed(code(&e))),
    };
    let score = report
        .attempts
        .iter()
        .find(|x| x.winner)
        .and_then(|x| match &x.state {
            AttemptState::Scored { score } => Some(score.as_ref()),
            _ => None,
        });
    let (Some(score), FixResult::Repaired) = (score, report.result) else {
        return Some(without_result(
            &report,
            *failure.lock().unwrap_or_else(|e| e.into_inner()),
        ));
    };
    (a.progress)(60);
    let looks = (q.check == Check::Full)
        .then(|| {
            quality::look(a.output, &a.cancel, &|s| {
                (a.progress)(60 + (share(s, score.video_seconds) * 0.35) as u32)
            })
        })
        .flatten();
    let silent = (q.check == Check::Full)
        .then(|| quality::silent_share(a.output, &a.cancel))
        .flatten();
    if a.cancel.load(Ordering::Relaxed) {
        return None;
    }
    Some(Done {
        result: result(a, &report, score, looks.as_ref(), silent),
        score: score.total,
        complete: score.complete,
        written: true,
        whole: report.winner.is_some_and(|w| {
            let whole = whole.lock().unwrap_or_else(|e| e.into_inner());
            whole.contains(&w)
        }),
    })
}

fn without_result(r: &FixReport, failure: Option<&'static str>) -> Done {
    let mut d = failed("other");
    let (outcome, why) = if r.result == FixResult::NothingToRepair {
        ("nothing_to_repair", None)
    } else if r
        .attempts
        .iter()
        .any(|x| matches!(x.state, AttemptState::Scored { .. }))
    {
        ("failed", Some("rejected_by_checks"))
    } else if let Some(f) = failure {
        ("failed", Some(f))
    } else {
        ("method_does_not_apply", None)
    };
    let mut f = Fields::default();
    f.put("outcome", Val::Word(outcome))
        .maybe("failure", why.map(Val::Word))
        .put("complete", Val::Bool(false))
        .put("lost", Val::List(Vec::new()))
        .put("decoded", Val::Word("not_checked"));
    d.result = f.done();
    d
}

fn result(
    a: &Attempt,
    r: &FixReport,
    s: &Score,
    looks: Option<&Looks>,
    silent: Option<f64>,
) -> Val {
    let level = a.level;
    let up = |x: f64| Val::up(Grid::Percent, level, x);
    let down = |x: f64| Val::down(Grid::Percent, level, x);
    let seconds = |x: f64| Val::near(Grid::Seconds, level, x);
    let tracks = score::measure(
        a.output,
        &ScoreOptions {
            decode: DecodeMode::Off,
        },
    )
    .tracks;
    let picture = tracks.iter().find(|t| t.handler.0 == *b"vide");
    let sync = tracks
        .iter()
        .filter(|t| t.handler.0 == *b"soun")
        .filter_map(|t| Some(t.seconds - picture?.seconds))
        .max_by(|x, y| x.abs().total_cmp(&y.abs()));
    let size = r.diagnosis.as_ref().map_or(0, |d| d.file_size);
    let mut f = Fields::default();
    f.put("outcome", Val::Word("repaired"))
        .maybe("method_used", r.winner.map(|w| Val::Word(w.name())))
        .maybe(
            "settings_used",
            r.settings_source
                .as_ref()
                .map(|x| Val::Word(v::enum_word(v::SETTINGS, &x.kind))),
        )
        .put("score", Val::down(Grid::Score, level, s.total as f64))
        .put("complete", Val::Bool(s.complete))
        .put("seconds", seconds(s.video_seconds))
        .put(
            "frames",
            Val::near(Grid::Digits, level, s.video_frames as f64),
        )
        .put("has_audio", Val::Bool(sync.is_some()))
        .maybe(
            "recovered_percent",
            s.expected_seconds.map(|e| down(share(s.video_seconds, e))),
        )
        .put(
            "unplaced_percent",
            up(share(r.dropped_bytes as f64, size as f64)),
        )
        .maybe(
            "frame_times_estimated",
            r.frame_timing.as_ref().map(|t| Val::Bool(t.estimated())),
        );
    let lost = r.lost.iter().take(4).map(|l| {
        let mut x = Fields::default();
        x.put("what", Val::Word(v::enum_word(v::LOSSES, &l.kind)))
            .maybe("seconds", l.seconds.map(seconds));
        x.done()
    });
    f.put("lost", Val::List(lost.collect()));
    let decode = s.decode.as_ref().filter(|d| !d.open_failed);
    f.put(
        "decoded",
        Val::Word(match decode.map(|d| d.coverage) {
            Some(DecodeCoverage::Full) => "all",
            Some(_) => "samples",
            None => "not_checked",
        }),
    );
    let spans = decode.map(|d| d.spans.as_slice()).unwrap_or_default();
    if let Some(d) = decode {
        let bad: f64 = spans.iter().map(|(x, y)| y.min(s.video_seconds) - x).sum();
        f.put(
            "decode_errors",
            Val::near(Grid::Digits, level, d.damage as f64),
        )
        .maybe(
            "frames_decoded_percent",
            d.frames
                .map(|n| down(share(n as f64, s.video_frames as f64))),
        )
        .put("error_percent", up(share(bad.max(0.0), s.video_seconds)));
    }
    if let Some(l) = looks {
        f.put("frozen_percent", up(l.share(Look::Frozen) * 100.0))
            .put(
                "longest_freeze_seconds",
                seconds(l.longest_freeze_seconds()),
            )
            .put("flat_percent", up(l.share(Look::Flat) * 100.0))
            .put("black_percent", up(l.share(Look::Black) * 100.0));
    }
    f.maybe("silent_percent", silent.map(|x| up(x * 100.0)))
        .maybe(
            "sync_ms",
            sync.map(|x| Val::near(Grid::SyncMs, level, x * 1000.0)),
        );
    if decode.is_some() || looks.is_some() {
        // A scan of a part of the file gets that part of the bands. Otherwise small windows
        // would show the file on a finer scale.
        let left = 100 - u32::from(a.request.skip_start) - u32::from(a.request.skip_end);
        let n = (level.bands() * left as usize / 100).max(1);
        f.put("bands", bands(n, s.video_seconds, spans, looks));
    }
    f.done()
}

/// The worst thing in each part of the result.
fn bands(n: usize, seconds: f64, errors: &[(f64, f64)], looks: Option<&Looks>) -> Val {
    let list = (0..n).map(|i| {
        let (a, b) = (
            seconds * i as f64 / n as f64,
            seconds * (i + 1) as f64 / n as f64,
        );
        if errors.iter().any(|(x, y)| *x < b && *y > a) {
            return Val::Word("errors");
        }
        let Some(Looks(l)) = looks else {
            return Val::Word("ok");
        };
        let at = |k: usize| l.len() * k / n;
        let part = &l[at(i)..at(i + 1)];
        // A look that fills a quarter of the part names it.
        let has = |x: Look| part.iter().filter(|y| **y == x).count() * 4 >= part.len().max(1);
        Val::Word(if has(Look::Frozen) {
            "frozen"
        } else if has(Look::Flat) {
            "flat"
        } else if has(Look::Black) {
            "black"
        } else {
            "ok"
        })
    });
    Val::List(list.collect())
}
