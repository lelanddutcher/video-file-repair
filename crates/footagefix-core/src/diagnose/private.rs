//! Private diagnosis: the structure of a file, and nothing about what it holds.
//!
//! A [`PrivateDiagnosis`] is safe to paste into a public bug report. It names the file by a
//! short hash ([`FileIds`]), never by its path. It copies only structural numbers and
//! technical codec parameters out of a [`Diagnosis`]: container type, boxes with their sizes
//! and offsets, track sample counts, codec, picture size, frame rate, sample rate and channels.
//!
//! It leaves out every metadata value: camera and device names, serial numbers, dates,
//! location, encoder strings, the Canon recording name and body code, and the plain-language
//! verdict (which names the file and the camera). Its sentences come from fixed text.
//!
//! It keeps the `ftyp` brand codes (for example `XAVC` or `CAEP`), because they choose the
//! repair method. [`PrivateDiagnosis::strict`] replaces each code that is not a standard brand
//! with [`CAMERA_BRAND`], for users who do not want to show the camera maker.
//!
//! A code that is in none of this program's lists is shown as [`UNLISTED`], not as it is: four
//! characters from a file can spell part of a name. The parser's error texts can quote such a
//! code, so they are replaced by fixed sentences.
//!
//! [`PrivateRepair`] does the same for a repair: outcome, method and numbers, no paths.
//!
//! Diagnose with [`DiagnoseOptions::structure_only`] so that no external program runs.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::path::Path;

use serde::Serialize;

use super::{BoxFact, Container, Diagnosis, MdatFact, MoovState, VerdictKind};
use crate::fourcc::FourCC;
use crate::pipeline::{Applicability, AttemptState, FixReport, FixResult, LossKind, StrategyId};

/// Short ids for files: the first 8 hex digits of a keyed hash of the file's full path.
///
/// The key is random for each [`FileIds`], so an id cannot be traced back to a name by
/// hashing guesses. The same file gets the same id within one run.
pub struct FileIds {
    key: RandomState,
}

impl Default for FileIds {
    fn default() -> Self {
        Self::new()
    }
}

impl FileIds {
    pub fn new() -> Self {
        FileIds {
            key: RandomState::new(),
        }
    }

    /// The id of `path`. Two spellings of one file give the same id.
    pub fn id(&self, path: &Path) -> String {
        let full = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let h = self.key.hash_one(full.as_os_str());
        format!("{:08x}", h >> 32)
    }
}

/// Where the usable data in the file stops.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ValidData {
    /// Byte offset of the end of the usable data.
    pub end: u64,
    /// `end` divided by the file size (0..=1).
    pub fraction: f64,
    /// What the offset is, in fixed words.
    pub basis: &'static str,
}

/// The index (`moov`) and the box tree of an MP4 or MOV.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateIndex {
    /// The `ftyp` major brand: a four-character code, or [`CAMERA_BRAND`] in strict mode.
    pub major_brand: Option<String>,
    /// The `ftyp` compatible brands, the same way.
    pub compatible_brands: Vec<String>,
    pub moov: MoovState,
    pub moov_offset: Option<u64>,
    pub moov_size: Option<u64>,
    pub moov_after_mdat: bool,
    /// Why the index cannot be read (parser text, no metadata).
    pub moov_error: Option<String>,
    pub mdat: Option<MdatFact>,
    pub fragmented: bool,
    pub fragments: u64,
    pub last_fragment_complete: bool,
    /// `stco`, `co64` or `mixed`.
    pub chunk_offsets: Option<String>,
    pub offsets_wrapped: bool,
    pub samples_past_end: u64,
    /// Samples the data check found damaged.
    pub damaged_samples: Option<u64>,
    /// Offset of the first damaged sample.
    pub first_damaged_offset: Option<u64>,
    /// Boxes present among the ones a playable file needs.
    pub present: Vec<&'static str>,
    /// Boxes missing among the ones a playable file needs.
    pub missing: Vec<&'static str>,
}

/// One track in the index.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateTrack {
    pub track_id: u32,
    pub handler: FourCC,
    pub codec: FourCC,
    pub samples: u64,
    pub samples_in_file: u64,
    pub seconds: f64,
    pub seconds_in_file: f64,
    pub timescale: u32,
    pub sample_duration: Option<u32>,
    pub offset_box: FourCC,
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
}

/// Video codec parameters.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateVideo {
    pub codec: String,
    pub profile: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f64>,
    pub chroma: Option<String>,
    pub bit_depth: Option<u32>,
    pub nal_length_size: Option<u8>,
    pub in_band_parameter_sets: Option<bool>,
}

/// The Canon recovery index (`repi`), sampled.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateCanon {
    pub payload_start: u64,
    pub groups_sampled: usize,
    pub walked_to_end: bool,
    pub fps: Option<f64>,
    pub byte_rate: Option<f64>,
    /// Streams in the first interval (`tmcd lpcm vide`).
    pub pattern: Vec<FourCC>,
}

/// The length a full recovery should have.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateEstimate {
    pub seconds: f64,
    pub frames: Option<u64>,
}

/// One repair method and whether it applies.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateStrategy {
    pub strategy: StrategyId,
    /// `applicable`, `needs_reference` or `not_applicable`.
    pub state: &'static str,
    /// What the method does (fixed text).
    pub method: &'static str,
}

/// The structure of one file, with no names and no metadata values.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateDiagnosis {
    /// [`FileIds::id`] of the file.
    pub id: String,
    pub file_size: u64,
    pub container: Container,
    pub verdict: VerdictKind,
    /// The likely cause, in fixed words.
    pub cause: &'static str,
    pub valid_data: ValidData,
    pub head_zero_bytes: u64,
    pub tail_zero_bytes: u64,
    /// Where the media data starts, when there is no usable index.
    pub payload_offset: Option<u64>,
    /// The first top-level boxes (at most 24).
    pub boxes: Vec<BoxFact>,
    pub box_count: u64,
    /// The last box claims more bytes than the file has.
    pub ends_inside_box: bool,
    pub trailing_bytes: u64,
    pub index: Option<PrivateIndex>,
    pub tracks: Vec<PrivateTrack>,
    pub video: Option<PrivateVideo>,
    /// Sound format: codec, sample size, channels, sample rate.
    pub audio: Option<String>,
    pub canon: Option<PrivateCanon>,
    pub expected: Option<PrivateEstimate>,
    pub strategies: Vec<PrivateStrategy>,
}

/// Boxes a playable MP4 or MOV needs at the top level.
const NEEDED: [&str; 3] = ["ftyp", "moov", "mdat"];

impl PrivateDiagnosis {
    /// Copies the structural facts of `d`. `id` names the file.
    pub fn from_diagnosis(d: &Diagnosis, id: String) -> Self {
        let m = d.mp4.as_ref();
        let index = m.map(|m| {
            let listed = |k: &str| m.boxes.iter().any(|b| b.kind.0[..] == *k.as_bytes());
            let has = |k: &str| match k {
                "moov" => m.moov != MoovState::Absent,
                "mdat" => m.mdat.is_some() || listed("mdat"),
                "ftyp" => m.major_brand.is_some() || listed("ftyp"),
                _ => listed(k),
            };
            let damaged = m.data_check.as_ref().filter(|c| c.is_damaged());
            PrivateIndex {
                major_brand: m.major_brand.map(|b| brand(b).to_string()),
                compatible_brands: m
                    .compatible_brands
                    .iter()
                    .map(|&b| brand(b).to_string())
                    .collect(),
                moov: m.moov,
                moov_offset: m.moov_offset,
                moov_size: m
                    .boxes
                    .iter()
                    .find(|b| b.kind.0 == *b"moov")
                    .map(|b| b.size),
                moov_after_mdat: m.moov_after_mdat,
                moov_error: m.moov_error.as_deref().map(|e| index_error(e).to_string()),
                mdat: m.mdat.clone(),
                fragmented: m.fragmented,
                fragments: m.fragments,
                last_fragment_complete: m.last_fragment_complete,
                chunk_offsets: m.chunk_offsets.clone(),
                offsets_wrapped: m.offsets_wrapped,
                samples_past_end: m.samples_past_end,
                damaged_samples: damaged.map(|c| c.damaged_samples),
                first_damaged_offset: damaged
                    .and_then(|c| c.spans.iter().map(|s| s.start_offset).min()),
                present: NEEDED.iter().copied().filter(|k| has(k)).collect(),
                missing: NEEDED.iter().copied().filter(|k| !has(k)).collect(),
            }
        });
        PrivateDiagnosis {
            id,
            file_size: d.file_size,
            container: d.container,
            verdict: d.verdict.kind,
            cause: cause(d),
            valid_data: valid_data(d),
            head_zero_bytes: d.head_zero_bytes,
            tail_zero_bytes: d.tail_zero_bytes,
            payload_offset: d.payload_offset,
            boxes: m
                .map(|m| {
                    m.boxes
                        .iter()
                        .map(|b| BoxFact {
                            kind: code(b.kind),
                            ..b.clone()
                        })
                        .collect()
                })
                .unwrap_or_default(),
            box_count: m.map_or(0, |m| m.box_count),
            ends_inside_box: m.is_some_and(|m| m.ends_inside_box),
            trailing_bytes: m.map_or(0, |m| m.trailing_bytes),
            index,
            tracks: m
                .map(|m| {
                    m.tracks
                        .iter()
                        .map(|t| PrivateTrack {
                            track_id: t.track_id,
                            handler: code(t.handler),
                            codec: code(t.codec),
                            samples: t.samples,
                            samples_in_file: t.samples_in_file,
                            seconds: t.seconds,
                            seconds_in_file: t.seconds_in_file,
                            timescale: t.timescale,
                            sample_duration: t.sample_duration,
                            offset_box: t.offset_box,
                            channels: t.channels,
                            sample_rate: t.sample_rate,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            video: d.video.as_ref().map(|v| PrivateVideo {
                codec: codec_text(&v.codec),
                profile: v.profile.clone(),
                width: v.width,
                height: v.height,
                fps: v.fps,
                chroma: v.chroma.clone(),
                bit_depth: v.bit_depth,
                nal_length_size: v.nal_length_size,
                in_band_parameter_sets: v.in_band_parameter_sets,
            }),
            audio: d.audio.as_deref().map(codec_text),
            canon: d.canon.as_ref().map(|c| PrivateCanon {
                payload_start: c.payload_start,
                groups_sampled: c.groups_sampled,
                walked_to_end: c.walked_to_end,
                fps: c.fps,
                byte_rate: c.byte_rate,
                pattern: c.pattern.iter().map(|&k| code(k)).collect(),
            }),
            expected: d.estimate.as_ref().map(|e| PrivateEstimate {
                seconds: e.seconds,
                frames: e.frames,
            }),
            strategies: d
                .strategies
                .iter()
                .map(|p| PrivateStrategy {
                    strategy: p.strategy,
                    state: state_name(&p.applicability),
                    method: p.strategy.describe(),
                })
                .collect(),
        }
    }

    /// Strict mode: replaces each brand code that is not a standard brand ([`STANDARD_BRANDS`])
    /// with [`CAMERA_BRAND`]. A camera maker's code (`CAEP` Canon, `XAVC` Sony, ...) names the
    /// maker; the standard codes (`isom`, `mp42`, `qt  `, ...) name only the file format.
    pub fn strict(&mut self) {
        let Some(i) = &mut self.index else { return };
        if let Some(b) = &mut i.major_brand {
            *b = strict_brand(b);
        }
        let mut seen = Vec::new();
        for b in i.compatible_brands.drain(..) {
            let b = strict_brand(&b);
            if !seen.contains(&b) {
                seen.push(b);
            }
        }
        i.compatible_brands = seen;
    }

    /// The methods that apply, first to run first.
    pub fn applicable(&self) -> impl Iterator<Item = StrategyId> + '_ {
        self.strategies
            .iter()
            .filter(|s| s.state == "applicable")
            .map(|s| s.strategy)
    }
}

/// What strict mode prints in place of a camera maker's brand code.
pub const CAMERA_BRAND: &str = "camera brand code present";

/// Brand codes that name a file format or codec family, not a maker. Strict mode keeps them.
pub const STANDARD_BRANDS: [&str; 33] = [
    "isom", "iso2", "iso3", "iso4", "iso5", "iso6", "iso7", "iso8", "iso9", "mp41", "mp42", "mp71",
    "avc1", "hvc1", "hev1", "av01", "qt  ", "M4V ", "M4VH", "M4VP", "M4A ", "3gp4", "3gp5", "3gp6",
    "3gp7", "3g2a", "dash", "msdh", "msix", "cmfc", "cmf2", "mif1", "msf1",
];

/// What the report shows for a four-character code that is in no list of this program.
pub const UNLISTED: FourCC = FourCC(*b"????");

/// Brand codes that name a camera maker or a maker's format.
const MAKER_BRANDS: [&[u8; 4]; 14] = [
    b"CAEP", b"XFVC", b"crx ", b"XAVC", b"MSNV", b"NIKO", b"niko", b"RED1", b"RED2", b"GPRO",
    b"pana", b"dby1", b"heic", b"avif",
];

/// Box, handler and codec codes that this program knows.
const CODES: [&[u8; 4]; 128] = [
    // Boxes.
    b"ftyp", b"styp", b"moov", b"hoov", b"mdat", b"moof", b"mfra", b"mfhd", b"traf", b"tfhd",
    b"tfdt", b"trun", b"sidx", b"ssix", b"prft", b"free", b"skip", b"wide", b"junk", b"pnot",
    b"uuid", b"udta", b"meta", b"trak", b"mdia", b"minf", b"stbl", b"mvhd", b"tkhd", b"mdhd",
    b"hdlr", b"edts", b"elst", b"stsd", b"stts", b"ctts", b"stsc", b"stsz", b"stz2", b"stco",
    b"co64", b"stss", b"PICT", b"emsg", b"gpmd", b"inst", // Handlers.
    b"vide", b"soun", b"tmcd", b"hint", b"text", b"sbtl", b"subt", b"clcp", b"mdta", b"data",
    b"alis", b"url ", b"camm", b"tdmt", b"repi", b"rtmd", b"djmd", b"dbgi", b"mebx", b"cndm",
    // Video.
    b"avc1", b"avc2", b"avc3", b"avc4", b"hvc1", b"hev1", b"dvh1", b"dvhe", b"dvav", b"dva1",
    b"av01", b"vp08", b"vp09", b"apch", b"apcn", b"apcs", b"apco", b"ap4h", b"ap4x", b"aprn",
    b"aprh", b"mp4v", b"jpeg", b"mjpa", b"mjpb", b"AVdn", b"AVdh", b"CFHD", b"dvc ", b"dvcp",
    b"dvpp", b"dv5n", b"dv5p", b"dvh5", b"dvh6", b"s263", b"h263", b"m2v1", b"CRAW", b"braw",
    // Sound.
    b"mp4a", b"lpcm", b"ipcm", b"fpcm", b"sowt", b"twos", b"in24", b"in32", b"fl32", b"fl64",
    b"raw ", b"NONE", b"ac-3", b"ec-3", b"ac-4", b"Opus", b"alac", b"fLaC", b"apac", b"ulaw",
    b"alaw", b"samr",
];

/// `c` when this program knows it, else [`UNLISTED`].
fn code(c: FourCC) -> FourCC {
    if CODES.iter().any(|k| **k == c.0) {
        c
    } else {
        UNLISTED
    }
}

/// `b` when it is a standard brand or a maker's code this program knows, else [`UNLISTED`].
fn brand(b: FourCC) -> FourCC {
    if STANDARD_BRANDS.iter().any(|k| k.as_bytes() == b.0)
        || MAKER_BRANDS.iter().any(|k| **k == b.0)
    {
        b
    } else {
        UNLISTED
    }
}

/// A codec text of the diagnosis ("HEVC", "24-bit PCM, 2 ch, 48000 Hz"). A codec without a
/// name appears there as its code from the file: keep the code only when it is listed.
fn codec_text(s: &str) -> String {
    const NAMES: [&str; 13] = [
        "HEVC",
        "H.264",
        "Apple ProRes",
        "AV1",
        "VP9",
        "VP8",
        "MPEG-4 Part 2",
        "Motion JPEG",
        "Apple Positional Audio (APAC)",
        "AAC",
        "AC-3",
        "E-AC-3",
        "ALAC",
    ];
    let (name, rest) = s.split_once(", ").map_or((s, ""), |(a, b)| (a, b));
    let numbers_only = |t: &str| {
        t.split([' ', ',', '-', '.'])
            .all(|w| w.bytes().all(|b| b.is_ascii_digit()) || WORDS.contains(&w))
    };
    const WORDS: [&str; 9] = [
        "x", "bit", "stereo", "mono", "PCM", "ch", "Hz", "kHz", "AAC",
    ];
    let listed = NAMES.contains(&name)
        || matches!(name, "unknown" | "AAC (ADTS)" | "Opus" | "MPEG-2")
        // "24-bit PCM". Not a code of digits, such as a year.
        || (name.ends_with("PCM") && numbers_only(name))
        || <[u8; 4]>::try_from(name.as_bytes()).is_ok_and(|c| code(FourCC(c)) != UNLISTED);
    match (listed, numbers_only(rest)) {
        (true, true) => s.to_string(),
        (false, true) if !rest.is_empty() => format!("{UNLISTED}, {rest}"),
        (true, false) => name.to_string(),
        _ => UNLISTED.to_string(),
    }
}

/// The parser's error in fixed words. Its own text can quote a box code from the file.
fn index_error(e: &str) -> &'static str {
    if e == "the index is empty" {
        "the index is empty"
    } else if e == "the index lists no tracks" {
        "the index lists no tracks"
    } else if e.starts_with("the index is implausibly large") {
        "the index is implausibly large"
    } else if e.contains("stray bytes after the last box") {
        "bytes after the last box of the index"
    } else if e.contains(" claims ") || e.contains("truncated 64-bit size") {
        "a box in the index claims a size that does not fit"
    } else if e.starts_with("no ") {
        "a table that a track needs is missing"
    } else {
        "the index cannot be parsed"
    }
}

fn strict_brand(code: &str) -> String {
    if code == CAMERA_BRAND || code == "????" || STANDARD_BRANDS.contains(&code) {
        code.to_string()
    } else {
        CAMERA_BRAND.to_string()
    }
}

fn state_name(a: &Applicability) -> &'static str {
    match a {
        Applicability::Applicable { .. } => "applicable",
        Applicability::NeedsReference { .. } => "needs_reference",
        Applicability::NotApplicable { .. } => "not_applicable",
    }
}

/// The likely cause, from the structure only.
fn cause(d: &Diagnosis) -> &'static str {
    use VerdictKind as K;
    let m = d.mp4.as_ref();
    if let Some((p, _)) = d.contents.as_ref().and_then(|f| f.problems.first()) {
        use crate::container::Problem;
        return match p {
            Problem::DamagedData => "Packets are missing or overwritten inside the file.",
            Problem::DamagedIndex => {
                "The tables that say what is where in the file are missing or do not fit."
            }
            Problem::Unfinished => {
                "The recording stopped before the file was finished. Its packets are in the file."
            }
            Problem::CutOff => "The file ends too early. The end was cut off.",
        };
    }
    match d.verdict.kind {
        K::Healthy => "The structure is complete. Nothing needs repair.",
        K::HealthyButHard => {
            "The structure is complete. The video format is hard to decode on some computers."
        }
        K::MissingIndex if d.canon.is_some() => {
            "The recording stopped before the camera wrote the index (moov). The Canon recovery \
             index (repi) is in the file."
        }
        K::MissingIndex if d.container == Container::Headerless => {
            "The file header and the index are missing. Media data starts without them."
        }
        K::MissingIndex if m.is_some_and(|m| m.moov == MoovState::Truncated) => {
            "The file was cut off inside its index (moov)."
        }
        K::MissingIndex if m.is_some_and(|m| m.fragmented) => {
            "The header (moov) of a fragmented file is missing. The fragments are in the file."
        }
        K::MissingIndex => {
            "The recording stopped before the index (moov) was written. The media data is in \
             the file."
        }
        K::Truncated if m.is_some_and(|m| m.fragmented) => {
            "The file was cut off inside its last fragment."
        }
        K::Truncated => "The file ends before the data its index lists. The end was cut off.",
        K::MinorFault => {
            "The file ends less than a second before the data its index lists. It plays to its \
             end."
        }
        K::DamagedIndex if m.is_some_and(|m| m.offsets_wrapped) => {
            "The file is larger than 4 GiB, but its index uses 32-bit offsets."
        }
        K::DamagedIndex if m.is_some_and(|m| m.index_fixes > 0) => {
            "Some values in the index (moov) are damaged. The rest of the index says what they were."
        }
        K::DamagedIndex => "The index (moov) is in the file but cannot be read.",
        K::DamagedData => "The index is complete, but some samples point to damaged data.",
        K::Empty => "The file holds no recorded data (no bytes, or only zeros).",
        K::NotAVideo => "The file is not a video file that FootageFix recognizes.",
        K::CardImage => "The input is a memory card or disk image.",
        K::Unsupported => "FootageFix cannot check or repair this format yet.",
    }
}

/// Where the usable data stops.
fn valid_data(d: &Diagnosis) -> ValidData {
    let size = d.file_size;
    let data_end = size.saturating_sub(d.tail_zero_bytes);
    let (end, basis) = match d.mp4.as_ref() {
        Some(m) if m.moov == MoovState::Truncated && m.moov_offset.is_some() => (
            m.moov_offset.unwrap_or(data_end),
            "the start of the cut-off index (moov)",
        ),
        Some(m) if m.data_check.as_ref().is_some_and(|c| c.is_damaged()) => {
            let first = m
                .data_check
                .as_ref()
                .and_then(|c| c.spans.iter().map(|s| s.start_offset).min());
            match first {
                Some(o) => (o, "the first damaged sample"),
                None => (data_end, "the last byte that is not zero"),
            }
        }
        Some(m)
            if m.fragmented
                && !m.last_fragment_complete
                && m.box_count as usize <= m.boxes.len() =>
        {
            let last_moof = m.boxes.iter().rposition(|b| b.kind.0 == *b"moof");
            match last_moof {
                Some(i) => (m.boxes[i].offset, "the start of the cut-off last fragment"),
                None => (data_end, "the last byte that is not zero"),
            }
        }
        _ if d.tail_zero_bytes > 0 => (data_end, "the last byte that is not zero"),
        Some(m) if m.ends_inside_box => (
            size,
            "the end of the file, inside the last box: the file was cut short",
        ),
        _ => (size, "the end of the file"),
    };
    ValidData {
        end,
        fraction: if size > 0 {
            (end as f64 / size as f64).clamp(0.0, 1.0)
        } else {
            0.0
        },
        basis,
    }
}

/// What a private repair reports about one candidate method.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateAttempt {
    pub strategy: StrategyId,
    /// `skipped`, `failed`, `scored` or `expanded`.
    pub state: &'static str,
    pub score: Option<u32>,
}

/// One thing that is not in the output.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateLoss {
    pub kind: LossKind,
    pub seconds: Option<f64>,
}

/// The result of a repair, with no names, paths or content.
#[derive(Clone, Debug, Serialize)]
pub struct PrivateRepair {
    pub id: String,
    pub result: FixResult,
    /// A new file was written next to the original.
    pub written: bool,
    pub winner: Option<StrategyId>,
    pub score: Option<u32>,
    pub complete: Option<bool>,
    pub video_frames: Option<u64>,
    pub seconds: Option<f64>,
    pub tracks: Option<usize>,
    pub lost: Vec<PrivateLoss>,
    pub attempts: Vec<PrivateAttempt>,
    /// A stable error code when the file could not be processed (`output_exists`, ...).
    pub error: Option<&'static str>,
    /// Recordings found inside a card image.
    pub children: Vec<PrivateRepair>,
}

impl PrivateRepair {
    /// Copies the numbers of `r`. `ids` names `r.input` and any recordings found in it.
    pub fn from_report(r: &FixReport, ids: &FileIds) -> Self {
        let winner = r
            .attempts
            .iter()
            .find(|a| a.winner)
            .and_then(|a| match &a.state {
                AttemptState::Scored { score } => Some(score.as_ref()),
                _ => None,
            });
        PrivateRepair {
            id: ids.id(&r.input),
            result: r.result,
            written: r.output.is_some(),
            winner: r.winner,
            score: winner.map(|s| s.total),
            complete: winner.map(|s| s.complete),
            video_frames: r.recovered.as_ref().map(|x| x.video_frames),
            seconds: r.recovered.as_ref().map(|x| x.seconds),
            tracks: r.recovered.as_ref().map(|x| x.tracks),
            lost: r
                .lost
                .iter()
                .map(|l| PrivateLoss {
                    kind: l.kind,
                    seconds: l.seconds,
                })
                .collect(),
            attempts: r
                .attempts
                .iter()
                .map(|a| {
                    let (state, score) = match &a.state {
                        AttemptState::Skipped { .. } => ("skipped", None),
                        AttemptState::Failed { .. } => ("failed", None),
                        AttemptState::Scored { score } => ("scored", Some(score.total)),
                        AttemptState::Expanded { .. } => ("expanded", None),
                    };
                    PrivateAttempt {
                        strategy: a.strategy,
                        state,
                        score,
                    }
                })
                .collect(),
            error: r.error.as_ref().map(|_| "error"),
            children: r
                .children
                .iter()
                .map(|c| PrivateRepair::from_report(c, ids))
                .collect(),
        }
    }

    /// A file that could not be processed: only its id and the error code.
    pub fn failed(id: String, code: &'static str) -> Self {
        PrivateRepair {
            id,
            result: FixResult::Failed,
            written: false,
            winner: None,
            score: None,
            complete: None,
            video_frames: None,
            seconds: None,
            tracks: None,
            lost: Vec::new(),
            attempts: Vec::new(),
            error: Some(code),
            children: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_short_stable_and_differ() {
        let ids = FileIds::new();
        let a = ids.id(Path::new("/nowhere/a.mp4"));
        let b = ids.id(Path::new("/nowhere/b.mp4"));
        assert_eq!(a.len(), 8);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(a, ids.id(Path::new("/nowhere/a.mp4")));
        assert_ne!(a, b);
    }

    fn with_brands(major: &str, compatible: &[&str]) -> PrivateDiagnosis {
        PrivateDiagnosis {
            id: "00000000".into(),
            file_size: 0,
            container: Container::Mp4,
            verdict: VerdictKind::NotAVideo,
            cause: "",
            valid_data: ValidData {
                end: 0,
                fraction: 0.0,
                basis: "",
            },
            head_zero_bytes: 0,
            tail_zero_bytes: 0,
            payload_offset: None,
            boxes: Vec::new(),
            box_count: 0,
            ends_inside_box: false,
            trailing_bytes: 0,
            index: Some(PrivateIndex {
                major_brand: Some(major.into()),
                compatible_brands: compatible.iter().map(|s| s.to_string()).collect(),
                moov: MoovState::Absent,
                moov_offset: None,
                moov_size: None,
                moov_after_mdat: false,
                moov_error: None,
                mdat: None,
                fragmented: false,
                fragments: 0,
                last_fragment_complete: false,
                chunk_offsets: None,
                offsets_wrapped: false,
                samples_past_end: 0,
                damaged_samples: None,
                first_damaged_offset: None,
                present: Vec::new(),
                missing: Vec::new(),
            }),
            tracks: Vec::new(),
            video: None,
            audio: None,
            canon: None,
            expected: None,
            strategies: Vec::new(),
        }
    }

    /// Text from a file never comes through a code, a codec name or a parser error.
    #[test]
    fn unlisted_codes_and_parser_text_are_hidden() {
        assert_eq!(code(FourCC(*b"hvc1")), FourCC(*b"hvc1"));
        assert_eq!(code(FourCC(*b"ANNA")), UNLISTED);
        assert_eq!(brand(FourCC(*b"XAVC")), FourCC(*b"XAVC"));
        assert_eq!(brand(FourCC(*b"mp42")), FourCC(*b"mp42"));
        assert_eq!(brand(FourCC(*b"ANNA")), UNLISTED);
        for keep in [
            "HEVC",
            "Apple ProRes",
            "AAC, 2 ch, 48000 Hz",
            "24-bit PCM, 1 ch, 48000 Hz",
            "4 x 24-bit PCM, 48 kHz",
            "16-bit stereo PCM, 48 kHz",
            "AAC (ADTS)",
            "samr, 1 ch, 8000 Hz",
        ] {
            assert_eq!(codec_text(keep), keep);
        }
        assert_eq!(codec_text("ANNA, 2 ch, 48000 Hz"), "????, 2 ch, 48000 Hz");
        assert_eq!(codec_text("ANNA"), "????");
        assert_eq!(codec_text("2019"), "????");
        assert_eq!(codec_text("AAC, ANNA"), "AAC");
        let e =
            index_error("inside trak: box ANNA at position 4 claims 9 bytes but only 8 are left");
        assert_eq!(e, "a box in the index claims a size that does not fit");
        assert_eq!(index_error("ANNA"), "the index cannot be parsed");
    }

    /// Strict mode hides the makers' codes and keeps the standard ones.
    #[test]
    fn strict_replaces_camera_brand_codes_only() {
        let mut d = with_brands("XAVC", &["XAVC", "mp42", "CAEP", "iso2"]);
        d.strict();
        let i = d.index.unwrap();
        assert_eq!(i.major_brand.as_deref(), Some(CAMERA_BRAND));
        assert_eq!(i.compatible_brands, [CAMERA_BRAND, "mp42", "iso2"]);

        let mut d = with_brands("qt  ", &["qt  "]);
        d.strict();
        let i = d.index.unwrap();
        assert_eq!(i.major_brand.as_deref(), Some("qt  "));
        assert_eq!(i.compatible_brands, ["qt  "]);
    }
}
