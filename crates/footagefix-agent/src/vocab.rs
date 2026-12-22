//! Every word an answer may contain, and how engine values become words.
//!
//! A value that is in no list becomes `other`. So text from a file can at most say "other".

use std::sync::OnceLock;

use footagefix_core::diagnose::{Container, Diagnosis, MoovState, VerdictKind};
use footagefix_core::pipeline::{self, StrategyId};

use crate::precision::Level;

/// What a file is.
pub const KINDS: &[&str] = &[
    "mp4",
    "mov",
    "fragmented_mp4",
    "canon_dat",
    "mxf",
    "avi",
    "mpeg_ts",
    "mpeg_ps",
    "matroska",
    "web_m",
    "asf",
    "flv",
    "ogg",
    "r3d",
    "raw_h264",
    "raw_hevc",
    "headerless",
    "card_image",
    "image",
    "empty",
    "unknown",
    "other",
];

pub const VERDICTS: &[&str] = &[
    "healthy",
    "healthy_but_hard",
    "missing_index",
    "truncated",
    "minor_fault",
    "damaged_index",
    "damaged_data",
    "empty",
    "not_a_video",
    "card_image",
    "unsupported",
    "unreadable",
    "other",
];

pub const CAUSES: &[&str] = &[
    "nothing_wrong",
    "index_never_written",
    "index_cut_off",
    "header_and_index_missing",
    "fragment_header_missing",
    "last_fragment_cut_off",
    "end_cut_off",
    "end_barely_cut_off",
    "index_offsets_wrapped",
    "index_unreadable",
    "media_data_damaged",
    "no_data",
    "other",
];

pub const INDEX: &[&str] = &["present", "missing", "cut_off", "damaged", "not_used"];

pub const VIDEO: &[&str] = &[
    "h264", "hevc", "prores", "av1", "vp9", "vp8", "mpeg2", "mpeg4", "mjpeg", "other", "unknown",
];

pub const PICTURE: &[&str] = &[
    "sd",
    "720p",
    "1080p",
    "2.7k",
    "2160p",
    "5k_6k",
    "8k", // standard
    "hd",
    "uhd",
    "above_uhd", // strict (and "sd")
    "unknown",
];

const RATES: &[(f64, &str)] = &[
    (24000.0 / 1001.0, "23.976"),
    (24.0, "24"),
    (25.0, "25"),
    (30000.0 / 1001.0, "29.97"),
    (30.0, "30"),
    (48000.0 / 1001.0, "47.952"),
    (48.0, "48"),
    (50.0, "50"),
    (60000.0 / 1001.0, "59.94"),
    (60.0, "60"),
    (100.0, "100"),
    (120000.0 / 1001.0, "119.88"),
    (120.0, "120"),
    (200.0, "200"),
    (240000.0 / 1001.0, "239.76"),
    (240.0, "240"),
];

pub const FRAME_RATE: &[&str] = &[
    "23.976", "24", "25", "29.97", "30", "47.952", "48", "50", "59.94", "60", "100", "119.88",
    "120", "200", "239.76", "240", "other", // standard
    "up_to_30", "up_to_60", "above_60", // strict
    "unknown",
];

pub const DEPTH: &[&str] = &["8", "10", "12", "other"];
pub const CHROMA: &[&str] = &["4:0:0", "4:2:0", "4:2:2", "4:4:4", "other"];
pub const AUDIO: &[&str] = &[
    "aac", "pcm", "ac3", "eac3", "opus", "alac", "other", "none", "unknown",
];
pub const CHANNELS: &[&str] = &["mono", "stereo", "more"];

pub const MAKERS: &[&str] = &[
    "canon",
    "sony",
    "apple",
    "gopro",
    "dji",
    "insta360",
    "panasonic",
    "nikon",
    "fujifilm",
    "blackmagic",
    "red",
    "arri",
    "google",
    "samsung",
    "leica",
    "om_system",
    "ricoh",
    "other",
    "unknown",
];

/// Whether a repair method can work on a file.
pub const APPLIES: &[&str] = &["yes", "needs_healthy_clip", "no"];

/// What one band of a file holds.
pub const FILE_BANDS: &[&str] = &[
    "media",
    "index",
    "zeros",
    "part_zeros",
    "filler",
    "damaged",
    "unreadable",
];

/// The boxes named in a structure map.
pub const BOXES: &[&str] = &[
    "ftyp", "styp", "moov", "mdat", "moof", "mfra", "sidx", "free", "skip", "wide", "uuid", "meta",
    "other",
];

pub const FITS: &[&str] = &["good", "poor", "no", "not_tested"];

/// Where a repaired file's codec settings came from.
pub const SETTINGS: &[&str] = &[
    "own_index",
    "user_clip",
    "auto_clip",
    "in_file_header",
    "in_band",
    "builtin_profile",
    "other",
];

/// How an attempt ended.
pub const OUTCOMES: &[&str] = &[
    "repaired",
    "nothing_to_repair",
    "method_does_not_apply",
    "failed",
];

/// Why an attempt failed: the engine's stable error codes.
pub const FAILURES: &[&str] = &[
    "ambiguous_profile",
    "already_playable",
    "bad_reference",
    "disk_full",
    "drive_timeout",
    "empty_dat",
    "file_too_large_for_volume",
    "incompatible_reference",
    "input_unreadable",
    "io",
    "layout_not_supported",
    "no_frames",
    "no_profile",
    "no_reference_found",
    "not_a_clip",
    "not_a_dat",
    "not_canon",
    "not_found",
    "output_exists",
    "output_not_writable",
    "permission_denied",
    "read_error",
    "too_much_unreadable",
    "unsupported",
    // Not from the engine.
    "rejected_by_checks",
    "crashed",
    "other",
];

pub const LOSSES: &[&str] = &["cutoff", "damaged", "track", "other"];
pub const DECODED: &[&str] = &["all", "samples", "not_checked"];
/// What one band of a repaired file looks like.
pub const RESULT_BANDS: &[&str] = &["ok", "errors", "frozen", "flat", "black"];

/// The repair methods an agent may name, in the order they run. They are the engine's own
/// names, so a new strategy appears here by itself. Card images are not offered yet.
pub fn methods() -> &'static [&'static str] {
    static M: OnceLock<Vec<&'static str>> = OnceLock::new();
    M.get_or_init(|| {
        pipeline::default_strategies()
            .iter()
            .map(|s| s.id())
            .filter(|s| !matches!(s, StrategyId::CardCarve | StrategyId::Salvage))
            .map(StrategyId::name)
            .collect()
    })
}

/// `s` as one of `list`'s own words, or `other` (which every list used here has).
pub fn listed(list: &'static [&'static str], s: &str) -> &'static str {
    list.iter().find(|w| **w == s).copied().unwrap_or("other")
}

/// The `snake_case` name serde gives a unit enum value, as a listed word.
pub fn enum_word(list: &'static [&'static str], v: &impl serde::Serialize) -> &'static str {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => listed(list, &s),
        _ => "other",
    }
}

pub fn cause(d: &Diagnosis) -> &'static str {
    use VerdictKind as K;
    let m = d.mp4.as_ref();
    let fragmented = m.is_some_and(|m| m.fragmented);
    match d.verdict.kind {
        K::Healthy | K::HealthyButHard => "nothing_wrong",
        K::MissingIndex if d.container == Container::Headerless => "header_and_index_missing",
        K::MissingIndex if m.is_some_and(|m| m.moov == MoovState::Truncated) => "index_cut_off",
        K::MissingIndex if fragmented => "fragment_header_missing",
        K::MissingIndex => "index_never_written",
        K::Truncated if fragmented => "last_fragment_cut_off",
        K::Truncated => "end_cut_off",
        K::MinorFault => "end_barely_cut_off",
        K::DamagedIndex if m.is_some_and(|m| m.offsets_wrapped) => "index_offsets_wrapped",
        K::DamagedIndex => "index_unreadable",
        K::DamagedData => "media_data_damaged",
        K::Empty => "no_data",
        _ => "other",
    }
}

pub fn index(d: &Diagnosis) -> &'static str {
    match d.mp4.as_ref().map(|m| m.moov) {
        Some(MoovState::Present) => "present",
        Some(MoovState::Absent) => "missing",
        Some(MoovState::Truncated) => "cut_off",
        Some(MoovState::Damaged) => "damaged",
        None => "not_used",
    }
}

/// The engine's codec text ("HEVC", or a raw code) as a word.
pub fn video(codec: &str) -> &'static str {
    match codec {
        "H.264" => "h264",
        "HEVC" => "hevc",
        "Apple ProRes" => "prores",
        "AV1" => "av1",
        "VP9" => "vp9",
        "VP8" => "vp8",
        "MPEG-2" => "mpeg2",
        "MPEG-4 Part 2" => "mpeg4",
        "Motion JPEG" => "mjpeg",
        "" | "unknown" => "unknown",
        _ => "other",
    }
}

pub fn picture(w: u32, h: u32, level: Level) -> &'static str {
    match (w.min(h), level) {
        (0, _) => "unknown",
        (1..=600, _) => "sd",
        (601..=800, Level::Standard) => "720p",
        (801..=1200, Level::Standard) => "1080p",
        (1201..=1600, Level::Standard) => "2.7k",
        (1601..=2300, Level::Standard) => "2160p",
        (2301..=3500, Level::Standard) => "5k_6k",
        (_, Level::Standard) => "8k",
        (601..=1200, Level::Strict) => "hd",
        (1201..=2300, Level::Strict) => "uhd",
        (_, Level::Strict) => "above_uhd",
    }
}

pub fn frame_rate(fps: Option<f64>, level: Level) -> &'static str {
    let Some(f) = fps.filter(|f| f.is_finite() && *f > 0.0) else {
        return "unknown";
    };
    if level == Level::Strict {
        return if f < 31.0 {
            "up_to_30"
        } else if f < 61.0 {
            "up_to_60"
        } else {
            "above_60"
        };
    }
    RATES
        .iter()
        .map(|(r, w)| ((f - r).abs() / r, *w))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .filter(|(off, _)| *off < 0.01)
        .map_or("other", |(_, w)| w)
}

/// The engine's sound text ("24-bit PCM, 2 ch, 48000 Hz") as a word. `known` says whether the
/// file's index could list its tracks.
pub fn audio(text: Option<&str>, known: bool) -> &'static str {
    match text {
        None if known => "none",
        None => "unknown",
        Some(t) if t.contains("PCM") => "pcm",
        Some(t) if t.starts_with("AAC") => "aac",
        Some(t) if t.starts_with("E-AC-3") => "eac3",
        Some(t) if t.starts_with("AC-3") => "ac3",
        Some(t) if t.starts_with("Opus") => "opus",
        Some(t) if t.starts_with("ALAC") => "alac",
        Some(_) => "other",
    }
}

pub fn maker(d: &Diagnosis) -> &'static str {
    match d.device.make.as_deref() {
        Some(m) => listed(MAKERS, &m.to_ascii_lowercase().replace(' ', "_")),
        None if d.canon.is_some() => "canon",
        None => "unknown",
    }
}
