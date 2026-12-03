//! Does a file play, and in which players? One result per **player family**.
//!
//! A player family is a group of players that share one engine: QuickTime Player, Finder and
//! Photos all use AVFoundation; Windows Media Player, Photos and Films & TV use Media
//! Foundation; VLC and similar players bring their own decoders. Each [`FamilyResult`] says
//! whether the family plays the file ([`Plays`]) and how that is known ([`Source`]):
//!
//! - **measured**: the family's own engine ran on this computer (later pull requests add the
//!   probes);
//! - **rule**: a row of the rule table (`data/playability_rules.json`), from documentation or
//!   reports. A rule is never shown as a fact.
//!
//! [`Reason`] keeps damage apart from compatibility. A codec, container or sample label that a
//! player lacks is not damage: no repair can add a codec.
//!
//! See `docs/design/playability.md`.

pub mod apple;
pub mod decision;
pub mod media_foundation;
pub mod rules;
pub mod vlc;

use serde::{Deserialize, Serialize};

/// A group of players that share one engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerFamily {
    /// QuickTime Player, Finder, Photos (AVFoundation, plain).
    Apple,
    /// Final Cut Pro (AVFoundation with the professional format readers).
    ApplePro,
    /// Media Player, Photos, Films & TV (Media Foundation).
    WindowsMedia,
    /// VLC and other players with their own decoders (checked with ffmpeg).
    VlcClass,
    Chromium,
    Safari,
    Firefox,
    ResolveFree,
    ResolveStudio,
    Premiere,
    Ios,
    Android,
}

impl PlayerFamily {
    pub const ALL: [PlayerFamily; 12] = [
        PlayerFamily::Apple,
        PlayerFamily::ApplePro,
        PlayerFamily::WindowsMedia,
        PlayerFamily::VlcClass,
        PlayerFamily::Chromium,
        PlayerFamily::Safari,
        PlayerFamily::Firefox,
        PlayerFamily::ResolveFree,
        PlayerFamily::ResolveStudio,
        PlayerFamily::Premiere,
        PlayerFamily::Ios,
        PlayerFamily::Android,
    ];

    /// The players a person knows, for sentences: "QuickTime Player".
    pub fn players(self) -> &'static str {
        match self {
            PlayerFamily::Apple => "QuickTime Player",
            PlayerFamily::ApplePro => "Final Cut Pro",
            PlayerFamily::WindowsMedia => "Windows Media Player",
            PlayerFamily::VlcClass => "VLC",
            PlayerFamily::Chromium => "Chrome and Edge",
            PlayerFamily::Safari => "Safari",
            PlayerFamily::Firefox => "Firefox",
            PlayerFamily::ResolveFree => "DaVinci Resolve",
            PlayerFamily::ResolveStudio => "DaVinci Resolve Studio",
            PlayerFamily::Premiere => "Premiere Pro",
            PlayerFamily::Ios => "iPhone and iPad",
            PlayerFamily::Android => "Android phones",
        }
    }
}

/// Does the family play the file?
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Plays {
    Yes,
    WithIssues { issues: Vec<Issue> },
    No { reason: Reason },
    Unknown { why: WhyUnknown },
}

/// Something that goes wrong while the file still plays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Issue {
    NoPicture,
    NoSound,
    StopsEarly {
        at_seconds: f64,
        missing_seconds: f64,
    },
    Glitches {
        spans: Vec<(f64, f64)>,
    },
    SeekingUnreliable,
    /// Software decoding slower than real time.
    NotSmooth {
        measured_fps: Option<f64>,
    },
    /// The content is fine; its name hides its type ("rename it to .mp4").
    NeedsRename {
        to_extension: String,
    },
    /// Plays once a system extension is installed ("HEVC Video Extensions").
    NeedsExtension {
        name: String,
    },
}

/// Why a family does not play the file. Only [`Reason::Damage`] is about the file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Reason {
    /// The file is broken.
    Damage(String),
    /// The file is fine; this player lacks the codec.
    CodecNotSupported(String),
    /// The file is fine; this player cannot read the container.
    ContainerNotSupported(String),
    /// The file is fine; this player refuses its sample label (`hev1`).
    LabelNotAccepted(String),
    /// The recording was never finished: it has no index, so no player opens it
    /// ([`UNFINISHED`]). A repair fixes it, like damage.
    Unfinished(String),
}

impl Reason {
    pub fn is_damage(&self) -> bool {
        matches!(self, Reason::Damage(_) | Reason::Unfinished(_))
    }
}

/// The reason every player is given for an unfinished recording.
pub const UNFINISHED: &str = "unfinished recording: no index";

/// Marks an unfinished recording (a Canon `.DAT`, an MP4 or `.insv` whose index was never
/// written, data without a file header): no player opens it, so every family "won't play".
/// These are rule results, not measurements; a family measured on this computer keeps its
/// result, unless the measurement could not tell.
pub fn mark_unfinished(p: &mut Playability) {
    for family in PlayerFamily::ALL {
        let r = FamilyResult {
            family,
            plays: Plays::No {
                reason: Reason::Unfinished(UNFINISHED.into()),
            },
            source: Source::Rule {
                id: "unfinished.no_index".into(),
                confidence: Confidence::Documented,
                checked: "2026-12-03".into(),
            },
        };
        match p.results.iter_mut().find(|x| x.family == family) {
            Some(x) if x.source.is_measured() && !matches!(x.plays, Plays::Unknown { .. }) => {}
            Some(x) => *x = r,
            None => p.results.push(r),
        }
    }
}

/// Why the answer is not known.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum WhyUnknown {
    /// Nothing checked this family on this computer, and no rule covers the file.
    NotChecked,
    /// The checking tool cannot read this file (no decoder, no container reader).
    ToolCannotCheck(String),
    TimedOut,
    /// A rule row exists but its sources disagree or say nothing.
    Uncertain,
}

/// The engine that measured a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    AvFoundation,
    AvFoundationPro,
    MediaFoundation,
    Ffmpeg,
}

/// How much of the file a measurement decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    OpenOnly,
    FirstAndLast,
    Sampled,
    Full,
}

/// How sure a rule is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Uncertain,
    Reported,
    Documented,
}

/// How a result is known.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// The real engine ran on this computer.
    Measured {
        probe: Probe,
        coverage: Coverage,
        os: String,
        probe_version: u32,
    },
    /// From the rule table. Never shown as a fact: the interface says "expected".
    Rule {
        /// Rule ids joined with `+` when several rows decided together.
        id: String,
        confidence: Confidence,
        /// When the rule's source was last read.
        checked: String,
    },
}

impl Source {
    pub fn is_measured(&self) -> bool {
        matches!(self, Source::Measured { .. })
    }
}

/// One family's answer for one file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FamilyResult {
    pub family: PlayerFamily,
    pub plays: Plays,
    pub source: Source,
}

/// Every family's answer for one file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playability {
    pub results: Vec<FamilyResult>,
    /// The decision over the likely players (`decision::decide`). `None` for files that are
    /// not video.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub decision: Option<decision::Decision>,
}

impl Playability {
    pub fn get(&self, f: PlayerFamily) -> Option<&FamilyResult> {
        self.results.iter().find(|r| r.family == f)
    }

    /// Sets a family's result. A measurement replaces a rule; a rule never replaces a
    /// measurement. A measurement that could not tell ("unknown") does not replace a rule
    /// that knows: the rule stays, shown as "expected".
    pub fn set(&mut self, r: FamilyResult) {
        match self.results.iter_mut().find(|x| x.family == r.family) {
            Some(x) if x.source.is_measured() && !r.source.is_measured() => {}
            Some(x)
                if !x.source.is_measured()
                    && matches!(r.plays, Plays::Unknown { .. })
                    && !matches!(x.plays, Plays::Unknown { .. }) => {}
            Some(x) => *x = r,
            None => self.results.push(r),
        }
    }
}

/// The facts the rules read, taken from a diagnosis.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The container's snake_case name (`mp4`, `matroska`, `mpeg_ts`).
    pub container: String,
    /// The video codec, normalised (`h264`, `hevc`, `prores`, `dnxhd`); see [`video_codec`].
    pub video: Option<String>,
    /// The video sample label as written in the file (`hvc1`, `hev1`, `avc1`).
    pub label: Option<String>,
    /// `4:2:0`, `4:2:2`, `4:4:4`.
    pub chroma: Option<String>,
    pub bit_depth: Option<u32>,
    /// The sound sample labels (`mp4a`, `ac-3`, `ipcm`).
    pub audio: Vec<String>,
}

/// The normalised video codec of a sample label.
pub fn video_codec(label: &str) -> Option<&'static str> {
    Some(match label {
        "avc1" | "avc3" => "h264",
        "hvc1" | "hev1" | "dvh1" | "dvhe" => "hevc",
        "apch" | "apcn" | "apcs" | "apco" | "ap4h" | "ap4x" => "prores",
        "aprn" | "aprh" => "prores_raw",
        "av01" => "av1",
        "vp09" => "vp9",
        "vp08" => "vp8",
        "mp4v" => "mpeg4",
        "mjpa" | "mjpb" | "jpeg" => "mjpeg",
        "AVdn" | "AVdh" => "dnxhd",
        "CFHD" => "cineform",
        "dvc " | "dvcp" | "dvpp" | "dv5n" | "dv5p" | "dvh2" | "dvh3" | "dvh5" | "dvh6" | "dvhp"
        | "dvhq" => "dv",
        "mp2v" | "m2v1" | "xdv1" | "xdv2" | "xdv3" | "xdv4" | "xdv5" | "xdv6" | "xdv7" | "xdv8"
        | "xdv9" | "xdva" | "xdvb" | "xdvc" | "xdvd" | "xdve" | "xdvf" | "xd5a" | "xd5b"
        | "xd5c" | "xd5d" | "xd5e" | "xd5f" | "xd59" | "xd54" | "xd55" | "hdv1" | "hdv2"
        | "hdv3" | "hdv5" | "hdv6" | "hdv7" | "hdv8" | "hdv9" => "mpeg2",
        "s263" | "h263" => "h263",
        "CRAW" | "craw" => "canon_raw",
        _ => return None,
    })
}

impl Facts {
    /// The facts of a diagnosis.
    pub fn of(d: &crate::diagnose::Diagnosis) -> Facts {
        let container = serde_json::to_value(d.container)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let label = d.video_track().map(|t| t.codec.to_string());
        let video = label.as_deref().and_then(video_codec).map(str::to_string);
        let audio: Vec<String> = d
            .mp4
            .as_ref()
            .map(|m| {
                m.tracks
                    .iter()
                    .filter(|t| t.handler.0 == *b"soun")
                    .map(|t| t.codec.to_string())
                    .collect()
            })
            .unwrap_or_default();
        let mut f = Facts {
            container,
            video,
            label,
            chroma: d.video.as_ref().and_then(|v| v.chroma.clone()),
            bit_depth: d.video.as_ref().and_then(|v| v.bit_depth),
            audio,
        };
        // A container FootageFix does not parse: what ffprobe found.
        if let Some(s) = &d.decode.streams {
            if f.video.is_none()
                && let Some(v) = &s.video
            {
                f.video = vlc::codec_of(&v.codec).map(str::to_string);
                f.label = f.label.or_else(|| v.tag.clone());
                f.chroma = f.chroma.or_else(|| v.chroma.clone());
                f.bit_depth = f.bit_depth.or(v.bit_depth);
            }
            if f.audio.is_empty() {
                f.audio = s.audio.iter().map(|a| audio_label(a).to_string()).collect();
            }
        }
        f
    }
}

/// The sample label the rules use for an ffmpeg sound codec name.
fn audio_label(codec: &str) -> &str {
    match codec {
        "aac" => "mp4a",
        "ac3" => "ac-3",
        "eac3" => "ec-3",
        "opus" => "Opus",
        "alac" => "alac",
        "flac" => "fLaC",
        "mp3" => ".mp3",
        c if c.starts_with("pcm_") => "lpcm",
        c => c,
    }
}

/// Measures the players this computer can check on a file (the VLC-class check, and the
/// Apple or Windows check): for a repaired file, where no diagnosis is made.
pub fn measure(path: &std::path::Path) -> Vec<FamilyResult> {
    let vlc = vlc::check(path).map(|c| c.result());
    let mut out: Vec<FamilyResult> = vlc.iter().cloned().collect();
    if let Some([a, b]) = apple::check(path, None, vlc.as_ref()) {
        out.extend([a, b]);
    }
    out.extend(media_foundation::check(path, vlc.as_ref()));
    out
}

/// The rule results for every family.
pub fn from_rules(f: &Facts) -> Playability {
    let table = rules::table();
    Playability {
        decision: None,
        results: PlayerFamily::ALL
            .iter()
            .map(|&fam| rules::evaluate(table, fam, f))
            .collect(),
    }
}
