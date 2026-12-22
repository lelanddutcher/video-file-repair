//! What each answer about a file or an attempt looks like. This is the complete list of what
//! can leave about a file's content; everything else an agent sees is about the session.

use crate::precision::{Grid, Level};
use crate::vocab as v;
use crate::wire::{Field, IdKind, Kind, Max, field, optional};

const fn percent(name: &'static str, about: &'static str) -> Field {
    optional(name, Kind::Num(Grid::Percent), about)
}

/// The facts of one file. They are made once and never change while the file does not.
pub const FACTS: Kind = Kind::Object(&[
    field(
        "kind",
        Kind::Word(v::KINDS),
        "What the file is, from its structure.",
    ),
    field("verdict", Kind::Word(v::VERDICTS), "What is wrong with it."),
    field("cause", Kind::Word(v::CAUSES), "The likely cause."),
    field(
        "index",
        Kind::Word(v::INDEX),
        "State of the index (moov) that players need.",
    ),
    field(
        "fragmented",
        Kind::Bool,
        "The file is made of fragments (moof).",
    ),
    field(
        "size_kb",
        Kind::Num(Grid::Digits),
        "Size in units of 1000 bytes, rounded.",
    ),
    optional(
        "seconds",
        Kind::Num(Grid::Seconds),
        "Length that a full repair should have, rounded.",
    ),
    field("video", Kind::Word(v::VIDEO), "Video codec."),
    field(
        "picture",
        Kind::Word(v::PICTURE),
        "Class of the picture size.",
    ),
    field(
        "frame_rate",
        Kind::Word(v::FRAME_RATE),
        "Nominal frame rate.",
    ),
    optional("bit_depth", Kind::Word(v::DEPTH), ""),
    optional("chroma", Kind::Word(v::CHROMA), "Colour sampling."),
    field(
        "audio",
        Kind::Word(v::AUDIO),
        "Sound codec; unknown when no index lists it.",
    ),
    optional("channels", Kind::Word(v::CHANNELS), ""),
    optional(
        "maker",
        Kind::Word(v::MAKERS),
        "Camera maker, never the model.",
    ),
    percent(
        "usable_percent",
        "Where the usable data stops, as a share of the file.",
    ),
    percent(
        "indexed_in_file_percent",
        "Share of the indexed frames whose bytes are in the file.",
    ),
    percent(
        "damaged_percent",
        "Share of the checked frames whose bytes are damaged (0 = none).",
    ),
    percent(
        "zero_start_percent",
        "Zeros at the start, as a share of the file.",
    ),
    percent(
        "zero_end_percent",
        "Zeros at the end, as a share of the file.",
    ),
    field(
        "can_lend_settings",
        Kind::Bool,
        "Healthy: can serve as the healthy clip of a repair.",
    ),
    field(
        "methods",
        Kind::List(
            &Kind::Object(&[
                field("method", Kind::Method, ""),
                field("applies", Kind::Word(v::APPLIES), ""),
            ]),
            Max::N(8),
        ),
        "The repair methods, least invasive first.",
    ),
]);

/// Where things are in one file.
pub const MAP: Kind = Kind::Object(&[
    field(
        "bands",
        Kind::List(&Kind::Word(v::FILE_BANDS), Max::Bands),
        "The file cut into equal parts, first to last, and what each part mostly holds.",
    ),
    optional(
        "boxes",
        Kind::List(
            &Kind::Object(&[
                field("box", Kind::Word(v::BOXES), ""),
                field("at_percent", Kind::Num(Grid::Percent), ""),
                field("share_percent", Kind::Num(Grid::Percent), ""),
                field("complete", Kind::Bool, "The box ends inside the file."),
            ]),
            Max::N(8),
        ),
        "The first top-level boxes. Not at the strict level.",
    ),
]);

/// How many healthy clips are tested against one file.
pub const MAX_CLIPS: usize = 8;

/// Which healthy files' settings read this file.
pub const CLIPS: Kind = Kind::Object(&[field(
    "clips",
    Kind::List(
        &Kind::Object(&[
            field("file", Kind::Id(IdKind::File), "A healthy file."),
            field("fit", Kind::Word(v::FITS), ""),
            percent(
                "read_percent",
                "Share of the first data that the clip's settings can read.",
            ),
        ]),
        Max::N(MAX_CLIPS),
    ),
    "Best first.",
)]);

/// The measures of one repair attempt.
pub const RESULT: Kind = Kind::Object(&[
    field("outcome", Kind::Word(v::OUTCOMES), ""),
    optional("failure", Kind::Word(v::FAILURES), "Why it failed."),
    optional(
        "method_used",
        Kind::Method,
        "The method that made the result.",
    ),
    optional(
        "settings_used",
        Kind::Word(v::SETTINGS),
        "Where the codec settings came from.",
    ),
    optional("score", Kind::Num(Grid::Score), "0 to 1000; rounded down."),
    field("complete", Kind::Bool, "Nothing more can be recovered."),
    optional("seconds", Kind::Num(Grid::Seconds), "Length of the result."),
    optional(
        "frames",
        Kind::Num(Grid::Digits),
        "Video frames in the result.",
    ),
    optional("has_audio", Kind::Bool, ""),
    percent(
        "recovered_percent",
        "Length recovered, of the length expected.",
    ),
    percent(
        "unplaced_percent",
        "Bytes of the original that are in no track of the result.",
    ),
    optional("frame_times_estimated", Kind::Bool, ""),
    field(
        "lost",
        Kind::List(
            &Kind::Object(&[
                field("what", Kind::Word(v::LOSSES), ""),
                optional("seconds", Kind::Num(Grid::Seconds), ""),
            ]),
            Max::N(4),
        ),
        "What is missing. cutoff: never recorded or copied. damaged: left out.",
    ),
    field(
        "decoded",
        Kind::Word(v::DECODED),
        "How much of the result was decoded to test it.",
    ),
    optional("decode_errors", Kind::Num(Grid::Digits), ""),
    percent(
        "frames_decoded_percent",
        "Frames that decoded, of the frames in the result.",
    ),
    percent("error_percent", "Share of the time with decode errors."),
    percent(
        "frozen_percent",
        "Share of the time the picture does not change at all.",
    ),
    optional("longest_freeze_seconds", Kind::Num(Grid::Seconds), ""),
    percent(
        "flat_percent",
        "Share of the time the picture is one flat colour, not black.",
    ),
    percent("black_percent", ""),
    percent("silent_percent", ""),
    optional(
        "sync_ms",
        Kind::Num(Grid::SyncMs),
        "Sound length minus picture length.",
    ),
    optional(
        "bands",
        Kind::List(&Kind::Word(v::RESULT_BANDS), Max::Bands),
        "The result cut into equal lengths of time, and the worst thing in each. With a window, fewer parts.",
    ),
]);

/// The most an agent can learn about one file's content, in bits, with `attempts` attempts.
pub fn ceiling_bits(level: Level, attempts: u32) -> f64 {
    let group = Kind::Id(IdKind::Group);
    let once: f64 = [FACTS, MAP, CLIPS, group]
        .iter()
        .map(|k| k.bits(level))
        .sum();
    // The rank of an attempt among the others: at most log2(attempts).
    let rank = (attempts.max(1) as f64).log2();
    once + attempts as f64 * (RESULT.bits(level) + rank)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The promise of the design (§6). A new field must fit under it.
    #[test]
    fn the_ceiling_holds() {
        for (level, bytes) in [(Level::Standard, 1000.0), (Level::Strict, 256.0)] {
            let b = ceiling_bits(level, level.attempts()) / 8.0;
            println!(
                "{level:?}: {b:.0} bytes a file; facts {:.0}, map {:.0}, clips {:.0}, result {:.0} bits",
                FACTS.bits(level),
                MAP.bits(level),
                CLIPS.bits(level),
                RESULT.bits(level)
            );
            assert!(b <= bytes, "{level:?}: {b:.0} bytes");
        }
    }

    /// Every list that [`v::listed`] can fall back in has the word to fall back to.
    #[test]
    fn lists_have_other() {
        for l in [
            v::KINDS,
            v::VERDICTS,
            v::MAKERS,
            v::BOXES,
            v::SETTINGS,
            v::FAILURES,
            v::LOSSES,
        ] {
            assert!(l.contains(&"other"), "{l:?}");
        }
        assert!(v::methods().len() >= 4 && v::methods().len() <= 8);
    }
}
