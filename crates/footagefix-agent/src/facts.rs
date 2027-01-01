//! From the engine's diagnosis to an answer.
//!
//! The functions here read raw values and return only [`Val`]s. They must build every value
//! from [`crate::vocab`] or a [`Grid`]; the type leaves no other way.

use footagefix_core::diagnose::private::PrivateDiagnosis;
use footagefix_core::diagnose::{Container, Diagnosis};
use footagefix_core::pipeline::Applicability;
use footagefix_core::read_at::ReadAt;

use crate::precision::{Grid, Level};
use crate::vocab as v;
use crate::wire::Val;

/// Collects the fields of an object.
#[derive(Default)]
pub(crate) struct Fields(Vec<(&'static str, Val)>);

impl Fields {
    pub(crate) fn put(&mut self, name: &'static str, v: Val) -> &mut Self {
        self.0.push((name, v));
        self
    }
    pub(crate) fn maybe(&mut self, name: &'static str, v: Option<Val>) -> &mut Self {
        self.0.extend(v.map(|v| (name, v)));
        self
    }
    pub(crate) fn done(self) -> Val {
        Val::Obj(self.0)
    }
}

/// `part / whole` in percent.
pub(crate) fn share(part: f64, whole: f64) -> f64 {
    if whole > 0.0 {
        (part / whole * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// True for a healthy file whose settings a repair can use. One in Matroska, WebM or AVI helps files of its
/// own kind.
pub fn can_lend_settings(d: &Diagnosis) -> bool {
    d.is_healthy()
        && match d.container {
            Container::Mp4 | Container::Mov | Container::FragmentedMp4 => d.video_track().is_some(),
            Container::Matroska | Container::WebM | Container::Avi => d.video.is_some(),
            _ => false,
        }
}

/// Files with the same picture settings share this key. It stays with the broker, which gives
/// each key a random group id.
pub fn group_key(d: &Diagnosis) -> Option<String> {
    let x = d.video.as_ref().filter(|x| x.width > 0)?;
    Some(format!(
        "{} {}x{} {:?} {:?}",
        x.codec, x.width, x.height, x.chroma, x.bit_depth
    ))
}

/// [`crate::schema::FACTS`] of a diagnosed file.
pub fn facts(d: &Diagnosis, level: Level) -> Val {
    let size = d.file_size as f64;
    let m = d.mp4.as_ref();
    let x = d.video.clone().unwrap_or_default();
    let track = d.video_track();
    // The index does not always repeat the rate in the codec facts.
    let fps = x.fps.or_else(|| {
        track
            .filter(|t| t.seconds > 0.0)
            .map(|t| t.samples as f64 / t.seconds)
    });
    let standard = level == Level::Standard;
    let mut f = Fields::default();
    f.put("kind", Val::Word(v::enum_word(v::KINDS, &d.container)))
        .put(
            "verdict",
            Val::Word(v::enum_word(v::VERDICTS, &d.verdict.kind)),
        )
        .put("cause", Val::Word(v::cause(d)))
        .put("index", Val::Word(v::index(d)))
        .put("fragmented", Val::Bool(m.is_some_and(|m| m.fragmented)))
        .put("size_kb", Val::near(Grid::Digits, level, size / 1000.0))
        .maybe(
            "seconds",
            d.estimate
                .as_ref()
                .map(|e| Val::near(Grid::Seconds, level, e.seconds)),
        )
        .put("video", Val::Word(v::video(&x.codec)))
        .put("picture", Val::Word(v::picture(x.width, x.height, level)))
        .put("frame_rate", Val::Word(v::frame_rate(fps, level)));
    if standard {
        f.maybe(
            "bit_depth",
            x.bit_depth.map(|b| {
                Val::Word(match b {
                    8 => "8",
                    10 => "10",
                    12 => "12",
                    _ => "other",
                })
            }),
        )
        .maybe(
            "chroma",
            x.chroma
                .as_deref()
                .map(|c| Val::Word(v::listed(v::CHROMA, c))),
        );
    }
    let tracks_known = m.is_some_and(|m| !m.tracks.is_empty());
    f.put(
        "audio",
        Val::Word(v::audio(d.audio.as_deref(), tracks_known)),
    );
    if standard {
        let channels = m.and_then(|m| m.tracks.iter().find_map(|t| t.channels));
        f.maybe(
            "channels",
            channels.map(|c| {
                Val::Word(match c {
                    0 | 1 => "mono",
                    2 => "stereo",
                    _ => "more",
                })
            }),
        )
        .put("maker", Val::Word(v::maker(d)));
    }
    let usable = PrivateDiagnosis::from_diagnosis(d, String::new())
        .valid_data
        .fraction;
    f.put(
        "usable_percent",
        Val::down(Grid::Percent, level, usable * 100.0),
    )
    .maybe(
        "indexed_in_file_percent",
        track.map(|t| {
            Val::down(
                Grid::Percent,
                level,
                share(t.samples_in_file as f64, t.samples as f64),
            )
        }),
    )
    .maybe(
        "damaged_percent",
        m.and_then(|m| m.data_check.as_ref()).map(|c| {
            let s = share(c.damaged_samples as f64, c.samples_checked as f64);
            Val::up(Grid::Percent, level, s)
        }),
    )
    .put(
        "zero_start_percent",
        Val::up(Grid::Percent, level, share(d.head_zero_bytes as f64, size)),
    )
    .put(
        "zero_end_percent",
        Val::up(Grid::Percent, level, share(d.tail_zero_bytes as f64, size)),
    )
    .put("can_lend_settings", Val::Bool(can_lend_settings(d)));
    let methods = d
        .strategies
        .iter()
        .filter(|p| v::methods().contains(&p.strategy.name()))
        .map(|p| {
            Val::Obj(vec![
                ("method", Val::Word(p.strategy.name())),
                (
                    "applies",
                    Val::Word(match p.applicability {
                        Applicability::Applicable { .. } => "yes",
                        Applicability::NeedsReference { .. } => "needs_healthy_clip",
                        Applicability::NotApplicable { .. } => "no",
                    }),
                ),
            ])
        })
        .collect();
    f.put("methods", Val::List(methods));
    f.done()
}

/// The facts of a file that could not be read.
pub fn unreadable(size: u64, level: Level) -> Val {
    let mut f = Fields::default();
    f.put("kind", Val::Word("unknown"))
        .put("verdict", Val::Word("unreadable"))
        .put("cause", Val::Word("other"))
        .put("index", Val::Word("not_used"))
        .put("fragmented", Val::Bool(false))
        .put(
            "size_kb",
            Val::near(Grid::Digits, level, size as f64 / 1000.0),
        )
        .put("video", Val::Word("unknown"))
        .put("picture", Val::Word("unknown"))
        .put("frame_rate", Val::Word("unknown"))
        .put("audio", Val::Word("unknown"))
        .put("can_lend_settings", Val::Bool(false))
        .put("methods", Val::List(Vec::new()));
    f.done()
}

/// Blocks read in each band, and their size.
const SAMPLES: u64 = 8;
const BLOCK: u64 = 4096;

/// [`crate::schema::MAP`] of a diagnosed file: reads a few blocks in each band.
pub fn map<R: ReadAt + ?Sized>(d: &Diagnosis, src: &R, level: Level) -> Val {
    let size = src.size();
    let bands = level.bands() as u64;
    let m = d.mp4.as_ref();
    let boxes = m.map(|m| m.boxes.as_slice()).unwrap_or_default();
    // The share of `a..b` that `x..y` covers is at least a half.
    let covers = |x: u64, y: u64, a: u64, b: u64| y.min(b).saturating_sub(x.max(a)) * 2 >= b - a;
    let mut out = Vec::new();
    for i in 0..bands {
        let (a, b) = (
            (size as u128 * i as u128 / bands as u128) as u64,
            (size as u128 * (i as u128 + 1) / bands as u128) as u64,
        );
        if a >= b {
            break;
        }
        let damaged = m.and_then(|m| m.data_check.as_ref()).is_some_and(|c| {
            c.spans
                .iter()
                .any(|s| s.start_offset < b && s.end_offset > a)
        });
        let index = boxes.iter().any(|x| {
            x.kind.0 == *b"moov" && covers(x.offset, x.offset.saturating_add(x.size), a, b)
        });
        let (mut zeros, mut filler, mut failed, mut read) = (0, 0, 0, 0);
        for s in 0..SAMPLES {
            let at = a + (b - a) / SAMPLES * s;
            let n = BLOCK.min(b - at) as usize;
            read += 1;
            match src.read_vec(at, n) {
                Err(_) => failed += 1,
                Ok(v) => match v.first() {
                    Some(&f) if v.iter().all(|&x| x == f) => {
                        if f == 0 {
                            zeros += 1;
                        } else {
                            filler += 1;
                        }
                    }
                    _ => {}
                },
            }
        }
        out.push(Val::Word(if failed * 2 >= read {
            "unreadable"
        } else if zeros == read {
            "zeros"
        } else if damaged {
            "damaged"
        } else if index {
            "index"
        } else if zeros * 4 >= read {
            "part_zeros"
        } else if filler * 2 >= read {
            "filler"
        } else {
            "media"
        }));
    }
    let mut f = Fields::default();
    f.put("bands", Val::List(out));
    if level == Level::Standard {
        let whole = size as f64;
        let list = boxes
            .iter()
            .take(8)
            .map(|b| {
                let name = std::str::from_utf8(&b.kind.0).unwrap_or("other");
                Val::Obj(vec![
                    ("box", Val::Word(v::listed(v::BOXES, name))),
                    (
                        "at_percent",
                        Val::near(Grid::Percent, level, share(b.offset as f64, whole)),
                    ),
                    (
                        "share_percent",
                        Val::up(Grid::Percent, level, share(b.size as f64, whole)),
                    ),
                    ("complete", Val::Bool(b.complete)),
                ])
            })
            .collect();
        f.put("boxes", Val::List(list));
    }
    f.done()
}
