//! A camera profile that a person can read, check and post in public.
//!
//! The built-in bank ([`crate::bank`]) lets FootageFix repair a recording without a healthy clip,
//! but only for cameras it knows. [`export`] turns a healthy clip of any camera into the same data
//! as a short text; `footagefix profiles add` puts that text into the bank ([`parse`]).
//!
//! **What may go in is listed; nothing is "removed".** The bank's own profile keeps some boxes as
//! the camera wrote them, and a box can hold a track name, a reel name or a colour profile with a
//! date. So the text is not made from boxes. Every value in it is one of these:
//!
//! - a number that a decoder or the scanner needs (picture size, clock, how samples are laid out). The
//!   sizes of single frames would tell one clip from all others, so only their range is given, rounded;
//! - a code this program knows (`avc1`, `gpmd`); an unknown one becomes `????`;
//! - the decoder settings of a listed kind ([`clean_box`]), read field by field and written again:
//!   from an `avcC` box only the parameter sets, never a message that an encoder left there;
//! - the camera's maker and model, when they look like product names ([`product_name`]).
//!
//! Names of tracks, compressors and reels, dates, places, serial numbers, the display matrix and the
//! clip's name and folder have no field here, so they cannot be in the text.
//!
//! [`parse`] accepts only a text that [`from_bank`] would write again letter for letter. A text with
//! a changed summary, a field too many or an unlisted box is refused.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::FourCC;
use crate::bank::{self, GeneralProfile, from_hex, to_hex};
use crate::diagnose::private::{self, UNLISTED};
use crate::diagnose::{self, Container, DiagnoseOptions, VerdictKind};
use crate::mp4::atom::{self, Atom};
use crate::mp4::reference::{RefTrack, Reference};
use crate::mp4::tables;
use crate::pipeline::settings::family_of;
use crate::scan::entry::{PCM_CODECS, ScanKind, classify};

mod params;

/// The version of the text.
pub const VERSION: u32 = 1;
/// What stands for a camera that the clip does not name.
pub const UNKNOWN: &str = "unknown";

/// Limits for a text from a stranger. The largest profile of the bank has a quarter of each: a layout is
/// that of the first 120 frames.
pub const MAX_TEXT: usize = 64 * 1024;
/// Bytes of the index built from it (the bank writes each as two characters).
const MAX_INDEX: usize = 32 * 1024;
const MAX_TRACKS: usize = 16;
const MAX_BOX: usize = 2048;
/// Samples of one size (uncompressed sound), in all tracks.
const MAX_SAMPLES: u64 = 2_000_000;
/// Samples of different sizes, and stretches, in all tracks.
const MAX_VARIED: usize = 4_000;

/// The text, as JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraProfile {
    /// [`VERSION`].
    pub footagefix_camera_profile: u32,
    pub make: String,
    pub model: String,
    /// The profile in words. Made from the fields below; never read.
    pub summary: String,
    /// The app that wrote the clip, when it is known: an exported copy is not a camera's file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_with: Option<String>,
    /// The kinds of file it says it is, the main one first (`ftyp` brands).
    pub file_type: Vec<String>,
    /// Ticks per second of the whole file.
    pub clock: u32,
    /// Mean size of a picture in the clip, rounded.
    pub bytes_per_frame: u64,
    /// The camera varies its frame length (many phones).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub frame_length_varies: bool,
    pub tracks: Vec<Track>,
    /// How the camera takes turns between the tracks in the first seconds: `1:30` is 30 samples of the
    /// first track, `+512` is 512 bytes that no track uses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<String>,
}

/// One track. Fields that a track does not have are left out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    /// `vide`, `soun`, `tmcd` (timecode), `meta`, ...
    pub kind: String,
    pub codec: String,
    /// Picture size, `3840x2160`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    /// The size it is shown at, when that is another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_as: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<Sound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timecode: Option<Timecode>,
    /// The frame data of Pixel phones, which the scanner recognizes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub phone_data: bool,
    /// Decoder settings by box name, in hexadecimal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    /// Ticks per second of this track.
    pub clock: u32,
    /// Length of the samples in ticks: `190x20 2x21` is 190 of 20 ticks and 2 of 21.
    pub sample_ticks: String,
    /// Where the track starts in its own time (edit list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<i64>,
    /// Frames are stored in another order than they are shown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reordered: bool,
    /// Only some samples are keyframes. Missing when every sample is one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keyframes_marked: bool,
    /// Players choose one track of a group.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub group: u16,
    /// Off in players until the person turns it on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// Other tracks it belongs to: `tmcd 3`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refers_to: Vec<String>,
    /// Size of every sample in bytes, when the track has one size for all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_bytes: Option<u32>,
    /// Else the range of the sizes: rounded, or exact when all are nearly the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_range: Option<Range>,
    /// Or the sizes that occur, for data that the scanner knows by its size only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_sizes: Option<String>,
}

fn is_zero(n: &u16) -> bool {
    *n == 0
}

/// Sizes of samples in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub smallest: u32,
    pub average: u32,
    pub largest: u32,
}

/// The numbers of a sound sample entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sound {
    pub channels: u16,
    pub bits: u16,
    pub rate: u32,
    /// The QuickTime form of the entry (1 or 2), and the numbers it adds.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub quicktime: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub numbers: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timecode {
    pub flags: u32,
    pub clock: u32,
    pub frame_ticks: u32,
    pub frames_per_second: u8,
}

/// Why no profile was made, in a sentence for the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not an MP4 or MOV file.
    Format,
    /// Broken, or it could not be read.
    NotHealthy,
    /// A codec that has no use for a profile.
    Codec,
}

impl Refusal {
    pub fn message(self) -> &'static str {
        match self {
            Refusal::Format => "A camera profile can be made only from an MP4 or MOV file.",
            Refusal::NotHealthy => {
                "A camera profile needs a healthy file, straight from the camera."
            }
            Refusal::Codec => "FootageFix can't use the settings of this kind of video yet.",
        }
    }
}

impl CameraProfile {
    /// The text to post.
    pub fn to_text(&self) -> String {
        serde_json::to_string_pretty(self).expect("a profile is plain data")
    }
}

/// Makes the profile of a healthy clip. Reads the file's structure; never writes.
pub fn export(clip: &Path) -> Result<CameraProfile, Refusal> {
    let opts = DiagnoseOptions {
        decode_check: false,
        data_check: false,
        structure_only: true,
    };
    let d = diagnose::diagnose_with(clip, &opts).map_err(|_| Refusal::NotHealthy)?;
    if !matches!(
        d.container,
        Container::Mp4 | Container::Mov | Container::FragmentedMp4
    ) {
        return Err(Refusal::Format);
    }
    if !matches!(
        d.verdict.kind,
        VerdictKind::Healthy | VerdictKind::HealthyButHard
    ) {
        return Err(Refusal::NotHealthy);
    }
    let named = |s: Option<&str>| s.and_then(product_name).unwrap_or(UNKNOWN).to_string();
    let make = named(d.device.make.as_deref());
    let model = d.device.model.as_deref();
    // A model that was found by searching the header for "Canon EOS " may stand in a title.
    let model = if d.device.model_searched {
        named(model.and_then(searched_model).as_deref())
    } else {
        named(model)
    };
    let p = bank::harvest(clip, &make, &model).map_err(|_| Refusal::NotHealthy)?;
    let mut out = from_bank(&p).map_err(|_| Refusal::Codec)?;
    out.exported_with = d
        .device
        .writer
        .as_deref()
        .and_then(product_name)
        .map(str::to_string);
    // A maintainer must be able to read what is given out.
    parse(&out.to_text()).map_err(|_| Refusal::Codec)?;
    Ok(out)
}

/// `s` when it looks like a maker's or a product's name. It is text from the file, so anything long, with
/// odd characters, a long number, a date, a place or a serial number in it is left out.
///
/// A tag that a person filled with a plain name ("Sam") cannot be told from a product. The page shows the
/// name, first of all, before anything is posted.
pub fn product_name(s: &str) -> Option<&str> {
    let s = s.trim();
    let words: Vec<String> = s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let numbers: Vec<&String> = (words.iter())
        .filter(|w| w.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    let month = words.iter().any(|w| MONTHS.contains(&w.as_str()));
    let date = numbers.len() > 2
        || (numbers.len() == 2 && numbers.iter().any(|n| n.len() == 4))
        || (month && !numbers.is_empty());
    let serial = words.iter().any(|w| w == "sn" || w.starts_with("serial"));
    // "S24+" but not "+48.85".
    let plus = s.char_indices().filter(|c| c.1 == '+').all(|(i, _)| {
        s[..i].ends_with(|c: char| c.is_ascii_alphanumeric())
            && !s[i + 1..].starts_with(|c: char| c.is_ascii_alphanumeric())
    });
    let long = |w: &String| w.split(|c: char| !c.is_ascii_digit()).any(|n| n.len() > 4);
    let fine = s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || " -+()._".contains(c))
        && s.bytes().any(|b| b.is_ascii_alphabetic())
        && !words.iter().any(long)
        && plus
        && !date
        && !serial;
    fine.then_some(s)
}

#[rustfmt::skip]
const MONTHS: [&str; 24] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "sept", "oct", "nov", "dec",
    "january", "february", "march", "april", "june", "july", "august", "september", "october",
    "november", "december",
];

/// The model at the start of a text that begins with a maker's prefix: "Canon EOS R5 - Sam Smith" gives
/// "Canon EOS R5". Only words built like a model are taken.
fn searched_model(s: &str) -> Option<String> {
    let prefix = ["Canon EOS ", "NIKON "]
        .into_iter()
        .find(|p| s.starts_with(p))
        .unwrap_or("");
    let mut words = s[prefix.len()..].split(' ');
    let digits = |w: &str| w.bytes().any(|b| b.is_ascii_digit());
    // Built like a part of a model: "7M4" and "T7i", but not "Smith" or "Sam1990".
    let part = |w: &str| {
        let own = w.strip_prefix("GFX").or(w.strip_prefix("Pro")).unwrap_or(w);
        digits(w)
            && own
                .split(|c: char| !c.is_ascii_alphabetic())
                .all(|l| l.len() < 3)
    };
    // The first word without what is glued to it: "R5-Smith" gives "R5". A series ("ILCE-") stays.
    let word = words.next()?;
    let mut end = 0;
    for piece in word.split_inclusive(['-', '_']) {
        let series = end == 0 && prefix.is_empty() && piece.ends_with('-') && piece.len() <= 5;
        if !series && !part(piece.trim_end_matches(['-', '_'])) {
            break;
        }
        end += piece.len();
    }
    let first = word[..end].trim_end_matches(['-', '_']);
    let numbered =
        part(first.rsplit(['-', '_']).next()?) && first.bytes().any(|b| b.is_ascii_alphabetic());
    let named = ["R", "M", "RP", "Ra", "Rebel", "Kiss", "Z", "Zf", "Zfc"]
        .iter()
        .find(|n| **n == word);
    let first = match named {
        Some(n) => n,
        None if numbered && first.len() <= 12 => first,
        None => return None,
    };
    let more = words.take_while(|w| {
        ["Mark", "II", "III", "IV", "V", "C", "f", "fc"].contains(w)
            || (named.is_some() && part(w) && w.len() <= 4)
    });
    let all: Vec<&str> = std::iter::once(first).chain(more).collect();
    Some(format!("{prefix}{}", all.join(" ")))
}

// ---------------------------------------------------------------------------------------------
// From the bank's form to the text
// ---------------------------------------------------------------------------------------------

/// A profile of the bank as a text.
pub fn from_bank(p: &GeneralProfile) -> Result<CameraProfile, String> {
    let r = p.to_reference()?;
    let video = r.video_track().ok_or("no video track")?;
    if family_of(video.codec) == "other" {
        return Err(format!("no use for a profile of {}", known(video.codec)));
    }
    if r.tracks.len() > MAX_TRACKS {
        return Err("too many tracks".into());
    }
    let file_type = diagnose::device::ftyp_brands(&r.ftyp)
        .map(|b| {
            let mut all = vec![b.major];
            all.extend(b.compatible.iter().filter(|c| **c != [0; 4]));
            all.into_iter()
                .map(|b| known(FourCC(b)).to_string())
                .collect::<Vec<_>>()
        })
        .ok_or("no file type")?;
    let templates = crate::scan::templates_from_reference(&r);
    let mut stretches = Vec::new();
    let mut tracks = Vec::new();
    for (i, (t, template)) in r.tracks.iter().zip(&templates).enumerate() {
        let (own, sizes) = stretches_of(&r, t, i)?;
        stretches.extend(own);
        // Such data has no form the scanner could check, so it goes by the exact size.
        let by_size = !matches!(&t.handler.0, b"vide" | b"soun")
            && matches!(classify(template), ScanKind::Other | ScanKind::Mebx { .. });
        tracks.push(track(&r, t, &sizes, by_size)?);
    }
    Ok(CameraProfile {
        footagefix_camera_profile: VERSION,
        make: p.make.clone(),
        model: p.model.clone(),
        summary: summary(p, &tracks),
        exported_with: None,
        file_type,
        clock: r.movie_timescale,
        bytes_per_frame: rounded(p.mean_frame_bytes.clamp(0.0, 4e9) as u32, Way::Nearest) as u64,
        frame_length_varies: p.varies,
        tracks,
        layout: layout(stretches),
    })
}

/// Made from what the tracks say, never from the bank's own words: those can hold an unknown code.
fn summary(p: &GeneralProfile, tracks: &[Track]) -> String {
    let sound: Vec<String> = (tracks.iter())
        .filter_map(|t| {
            let s = t.sound.as_ref()?;
            // The QuickTime form 2 has the real numbers in its own fields.
            let (channels, rate) = match (s.quicktime, &s.numbers[..]) {
                (2, [hi, lo, channels, ..]) => {
                    let rate = f64::from_bits((*hi as u64) << 32 | *lo as u64);
                    (*channels, rate.round() as u32)
                }
                _ => (s.channels as u32, s.rate),
            };
            Some(format!("{} {channels}ch {rate}", t.codec))
        })
        .collect();
    let sound = if sound.is_empty() {
        "no sound".to_string()
    } else {
        sound.join(" + ")
    };
    format!(
        "{} {}x{} {} fps, {sound}",
        diagnose::codec_name(p.fourcc()),
        p.width,
        p.height,
        crate::layout::fps_text(p.fps)
    )
}

fn track(r: &Reference, t: &RefTrack, sizes: &[u32], by_size: bool) -> Result<Track, String> {
    let trak = r.trak(t);
    let stbl = trak
        .find(&[b"mdia", b"minf", b"stbl"])
        .ok_or("no sample table")?;
    let payload = |a: &Atom, k: &[u8; 4]| a.child(k).and_then(Atom::payload).map(<[u8]>::to_vec);
    let entry = payload(stbl, b"stsd")
        .and_then(|s| {
            let n = be32(&s, 8)? as usize;
            s.get(8..8 + n).map(<[u8]>::to_vec)
        })
        .ok_or("no sample entry")?;
    let tkhd = trak
        .child(b"tkhd")
        .and_then(Atom::payload)
        .ok_or("no track header")?;
    let head = tables::TimedHeader::parse(tkhd, 8)?;
    let of_head = |at: usize| be16(&head.tail, at).unwrap_or(0);

    let (mut picture, mut shown_as, mut sound, mut timecode) = (None, None, None, None);
    let mut settings = BTreeMap::new();
    let codec = known(t.codec);
    match &t.handler.0 {
        b"vide" => {
            let size = (be16(&entry, 32), be16(&entry, 34));
            let (Some(w), Some(h)) = size else {
                return Err("no picture size".into());
            };
            picture = Some(format!("{w}x{h}"));
            let shown = (of_head(52), of_head(56));
            if shown != (w, h) && shown.0 > 0 && shown.1 > 0 {
                shown_as = Some(format!("{}x{}", shown.0, shown.1));
            }
            collect(&entry, 86, "", &codec.0, &mut settings);
        }
        b"soun" => {
            let quicktime = be16(&entry, 16).unwrap_or(0);
            let (numbers, at) = match quicktime {
                1 => ((36..52).step_by(4), 52),
                2 => ((40..72).step_by(4), 72),
                _ => ((0..0).step_by(4), 36),
            };
            let numbers: Vec<u32> = numbers.filter_map(|i| be32(&entry, i)).collect();
            sound = Some(Sound {
                channels: be16(&entry, 24).ok_or("short sound entry")?,
                bits: be16(&entry, 26).ok_or("short sound entry")?,
                rate: be32(&entry, 32).ok_or("short sound entry")? >> 16,
                quicktime: if numbers.is_empty() { 0 } else { quicktime },
                numbers,
            });
            collect(&entry, at, "", &codec.0, &mut settings);
        }
        _ if t.codec.0 == *b"tmcd" => {
            timecode = Some(Timecode {
                flags: be32(&entry, 20).unwrap_or(0),
                clock: be32(&entry, 24).unwrap_or(0),
                frame_ticks: be32(&entry, 28).unwrap_or(0),
                frames_per_second: entry.get(32).copied().unwrap_or(0),
            });
        }
        // Timed data: the codec is enough. What else the entry says can be free text.
        _ => {}
    }

    let phone_data =
        t.codec.0 == *b"mett" && entry.windows(PHONE_DATA.len()).any(|w| w == PHONE_DATA);
    let stts = tables::parse_stts(&payload(stbl, b"stts").ok_or("no sample lengths")?)?;
    let number = |to: u32| r.tracks.iter().position(|o| o.track_id == to);
    let refers_to = (trak.child(b"tref").into_iter())
        .flat_map(Atom::children)
        .filter(|k| REFERENCES.contains(&&k.kind.0))
        .flat_map(|k| {
            (k.payload().unwrap_or(&[]).chunks_exact(4))
                .filter_map(|c| number(be32(c, 0)?))
                .map(|i| format!("{} {}", k.kind, i + 1))
                .collect::<Vec<_>>()
        })
        .collect();
    let sample_ticks = ticks_of(t, timecode.as_ref(), &stts);
    let sample_bytes = Some(t.fixed_sample_size).filter(|&n| n > 0);
    let varied = sample_bytes.is_none() && !sizes.is_empty();
    Ok(Track {
        kind: known(t.handler).to_string(),
        codec: codec.to_string(),
        picture,
        shown_as,
        sound,
        timecode,
        phone_data,
        settings,
        clock: t.timescale,
        sample_ticks,
        starts_at: t.edit_media_time,
        reordered: t.has_ctts,
        keyframes_marked: t.has_stss,
        group: of_head(10),
        off: head.flags & 1 == 0,
        refers_to,
        sample_bytes,
        sample_range: (varied && !by_size).then(|| settled(sizes, t.handler.0 == *b"vide")),
        sample_sizes: (varied && by_size).then(|| join(usual(sizes))),
    })
}

/// How long the samples are. A timecode is often one sample for the whole clip, and phones write some
/// data now and then: both would give the clip's exact length, which nothing needs.
fn ticks_of(t: &RefTrack, timecode: Option<&Timecode>, stts: &[(u32, u32)]) -> String {
    let own = || join_runs(stts.iter().map(|&(n, d)| (n as u64, d)));
    if matches!(&t.handler.0, b"vide" | b"soun") {
        return own();
    }
    // One frame of timecode, in this track's clock.
    if let Some(c) = timecode.filter(|c| c.clock > 0 && c.frame_ticks > 0) {
        let one = c.frame_ticks as u64 * t.timescale as u64 / c.clock as u64;
        return format!("2x{}", one.clamp(1, u32::MAX as u64));
    }
    if stts.len() > 1 || stts.iter().any(|s| s.1 > t.timescale) {
        let mean = t.mean_delta.clamp(0.0, 4e9) as u32;
        return format!("2x{}", rounded(mean, Way::Nearest));
    }
    own()
}

/// What the entry of [`Track::phone_data`] says.
const PHONE_DATA: &[u8] = b"application/meta\0";

/// Codes of cameras that private diagnosis does not list: GoPro and phone data tracks, a Sony brand.
const MORE: [&[u8; 4]; 4] = [b"fdsc", b"mett", b"nail", b"nras"];

/// `c` when this program knows it as a track, codec or brand, else [`UNLISTED`].
fn known(c: FourCC) -> FourCC {
    if MORE.contains(&&c.0) || private::code(c) == c {
        return c;
    }
    private::brand(c)
}

/// Kinds of reference between tracks that are kept.
const REFERENCES: [&[u8; 4]; 6] = [b"tmcd", b"cdsc", b"fall", b"auxl", b"sync", b"folw"];

/// Samples of one track in one piece.
struct Stretch {
    at: u64,
    end: u64,
    track: usize,
    samples: u32,
}

/// Where the samples of a track are, and the size of each when they differ.
fn stretches_of(
    r: &Reference,
    t: &RefTrack,
    track: usize,
) -> Result<(Vec<Stretch>, Vec<u32>), String> {
    let stbl = (r.trak(t).find(&[b"mdia", b"minf", b"stbl"])).ok_or("no sample table")?;
    let sizes = (stbl.child(b"stsz").and_then(Atom::payload)).ok_or("no sizes")?;
    let (_, _, sizes) = tables::parse_stsz(sizes)?;
    let runs = crate::scan::layout::track_runs(r, t)?;
    let runs = runs.into_iter().map(|c| Stretch {
        at: c.offset,
        end: c.offset + c.bytes,
        track,
        samples: c.samples,
    });
    Ok((runs.collect(), sizes))
}

/// The turns the tracks take, twelve to a line.
fn layout(mut all: Vec<Stretch>) -> Vec<String> {
    all.sort_by_key(|s| (s.at, s.end, s.track));
    let mut words = Vec::new();
    let mut end = all.first().map_or(0, |s| s.at);
    for s in &all {
        if s.at > end {
            words.push(format!("+{}", s.at - end));
        }
        words.push(format!("{}:{}", s.track + 1, s.samples));
        end = end.max(s.end);
    }
    words.chunks(12).map(|c| c.join(" ")).collect()
}

enum Way {
    Down,
    Nearest,
    Up,
}

/// Two digits, then zeros.
fn rounded(n: u32, way: Way) -> u32 {
    let n = n as u64;
    let step = 10u64.pow(n.max(1).ilog10().saturating_sub(1));
    let add = match way {
        Way::Down => 0,
        Way::Nearest => step / 2,
        Way::Up => step - 1,
    };
    ((n + add) / step * step).min(u32::MAX as u64) as u32
}

fn range(sizes: &[u32], video: bool) -> Range {
    let smallest = sizes.iter().copied().min().unwrap_or(0);
    let largest = sizes.iter().copied().max().unwrap_or(0);
    let sum: u64 = sizes.iter().map(|&s| s as u64).sum();
    let average = ((sum + sizes.len() as u64 / 2) / sizes.len().max(1) as u64) as u32;
    // A sound encoder with a constant rate: the narrow range is the camera's, and the scanner uses it.
    if !video && largest - smallest <= largest / 10 {
        return Range {
            smallest,
            average,
            largest,
        };
    }
    Range {
        smallest: rounded(smallest, Way::Down),
        average: rounded(average, Way::Nearest),
        largest: rounded(largest, Way::Up),
    }
}

/// `n` sizes with this range: the largest, the smallest, then all alike.
fn spread(g: Range, n: usize) -> Vec<u32> {
    let mut out = vec![g.average.clamp(g.smallest, g.largest.max(g.smallest)); n];
    if let Some(rest) = n.checked_sub(2).filter(|&r| r > 0) {
        let sum =
            (g.average as u64 * n as u64).saturating_sub(g.largest as u64 + g.smallest as u64);
        let each = ((sum + rest as u64 / 2) / rest as u64).min(u32::MAX as u64) as u32;
        out.fill(each.clamp(g.smallest, g.largest.max(g.smallest)));
    }
    if n > 1 {
        out[1] = g.smallest;
    }
    if n > 0 {
        out[0] = g.largest;
    }
    out
}

/// The range of `sizes` that stays the same when sizes are made from it and read again.
fn settled(sizes: &[u32], video: bool) -> Range {
    let mut g = range(sizes, video);
    for _ in 0..16 {
        let next = range(&spread(g, sizes.len()), video);
        if next == g {
            break;
        }
        g = next;
    }
    g
}

/// The 32 most common sizes (the scanner tries no more), in order.
fn usual(sizes: &[u32]) -> Vec<u32> {
    let mut count: BTreeMap<u32, u32> = BTreeMap::new();
    for &s in sizes {
        *count.entry(s).or_default() += 1;
    }
    let mut all: Vec<(u32, u32)> = count.into_iter().collect();
    all.sort_by_key(|&(s, n)| (std::cmp::Reverse(n), s));
    all.truncate(32);
    let mut out: Vec<u32> = all.into_iter().map(|a| a.0).collect();
    out.sort_unstable();
    out
}

fn join(n: impl IntoIterator<Item = u32>) -> String {
    let n: Vec<String> = n.into_iter().map(|n| n.to_string()).collect();
    n.join(" ")
}

/// `190x20 2x21 20`: equal neighbours are counted.
fn join_runs(runs: impl IntoIterator<Item = (u64, u32)>) -> String {
    let mut all: Vec<(u64, u32)> = Vec::new();
    for (n, v) in runs {
        match all.last_mut() {
            Some(l) if l.1 == v => l.0 += n,
            _ => all.push((n, v)),
        }
    }
    let words: Vec<String> = (all.iter())
        .map(|&(n, v)| {
            if n == 1 {
                v.to_string()
            } else {
                format!("{n}x{v}")
            }
        })
        .collect();
    words.join(" ")
}

// ---------------------------------------------------------------------------------------------
// Decoder settings
// ---------------------------------------------------------------------------------------------

/// Adds the listed boxes of a sample entry, from `at` on. QuickTime keeps those of a sound one level
/// down, in `wave`.
fn collect(
    data: &[u8],
    at: usize,
    under: &str,
    codec: &[u8; 4],
    out: &mut BTreeMap<String, String>,
) {
    let mut pos = at;
    while let (Some(n), Some(kind)) = (be32(data, pos), data.get(pos + 4..pos + 8)) {
        let Some(body) = data.get(pos + 8..pos + (n as usize).max(8)) else {
            return;
        };
        if n < 8 {
            return;
        }
        let kind: [u8; 4] = kind.try_into().expect("four bytes");
        if kind == *b"wave" && under.is_empty() {
            collect(body, 0, "wave/", codec, out);
        } else if let Some(clean) = clean_box(&kind, body).filter(|_| belongs(&kind, codec)) {
            out.entry(format!("{under}{}", FourCC(kind)))
                .or_insert_with(|| to_hex(&clean));
        }
        pos += n as usize;
    }
}

/// Does a track of this codec use the box? Any other would only carry bytes that nothing reads.
fn belongs(kind: &[u8; 4], codec: &[u8; 4]) -> bool {
    let sound = matches!(
        codec,
        b"mp4a" | b"ac-3" | b"ec-3" | b"Opus" | b"alac" | b"samr" | b"sawb" | b"apac"
    ) || PCM_CODECS.contains(&codec);
    let hevc = matches!(codec, b"hvc1" | b"hev1" | b"dvh1" | b"dvhe");
    match kind {
        b"avcC" => matches!(codec, b"avc1" | b"avc2" | b"avc3" | b"avc4"),
        b"hvcC" | b"lhvC" => hevc,
        b"dvcC" | b"dvvC" | b"dvwC" => hevc || codec == b"av01",
        b"av1C" => codec == b"av01",
        b"esds" => codec == b"mp4a",
        b"dac3" => codec == b"ac-3",
        b"dec3" => codec == b"ec-3",
        b"dOps" => codec == b"Opus",
        b"alac" => codec == b"alac",
        b"damr" => matches!(codec, b"samr" | b"sawb"),
        b"pcmC" | b"enda" => PCM_CODECS.contains(&codec),
        b"chan" => sound,
        // What the picture looks like.
        _ => !sound && *codec != UNLISTED.0,
    }
}

/// The body of a box with decoder settings, written again from the fields it is known to have. `None`
/// for a box that is not listed, that is not built as it should be, or that is a colour profile
/// (which holds text and a date).
pub fn clean_box(kind: &[u8; 4], body: &[u8]) -> Option<Vec<u8>> {
    let first = |n: usize| body.get(..n).map(<[u8]>::to_vec);
    let out = match kind {
        b"avcC" => clean_avcc(body)?,
        b"hvcC" => clean_arrays(body, 22)?,
        // The second layer of spatial video.
        b"lhvC" => clean_arrays(body, 5)?,
        b"av1C" => clean_av1c(body)?,
        b"esds" => clean_esds(body)?,
        b"colr" => match body.get(..4)? {
            b"nclx" => first(11)?,
            b"nclc" => first(10)?,
            _ => return None,
        },
        b"pasp" | b"clap" | b"fiel" | b"gama" | b"chrm" | b"mdcv" | b"clli" | b"amve" | b"dvcC"
        | b"dvvC" | b"dvwC" | b"pcmC" | b"enda" | b"dac3" | b"damr" => first(match kind {
            b"pasp" | b"amve" => 8,
            b"clap" => 32,
            b"fiel" | b"chrm" | b"enda" => 2,
            b"gama" | b"clli" => 4,
            b"dac3" => 3,
            b"pcmC" => 6,
            b"damr" => 9,
            _ => 24,
        })?,
        // One independent stream: data rate, then its layout.
        b"dec3" => first(5)?,
        b"alac" => first(28)?,
        b"dOps" => {
            let channels = *body.get(1)? as usize;
            if !(1..=8).contains(&channels) {
                return None;
            }
            first(if *body.get(10)? == 0 {
                11
            } else {
                13 + channels
            })?
        }
        // A layout tag, then 20 bytes of numbers for each channel.
        b"chan" => {
            let n = be32(body, 12)? as usize;
            first(16 + 20 * (n <= 8).then_some(n)?)?
        }
        _ => return None,
    };
    (out.len() <= MAX_BOX && !params::holds_text(&out)).then_some(out)
}

/// `n` units of a two-byte length and that many bytes. Keeps those that `keep` accepts.
fn units(b: &[u8], pos: &mut usize, n: usize, keep: impl Fn(u8) -> bool) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    for _ in 0..n {
        let len = be16(b, *pos)? as usize;
        let unit = b.get(*pos + 2..*pos + 2 + len)?;
        *pos += 2 + len;
        if unit.first().is_some_and(|&h| keep(h)) {
            out.push(unit.to_vec());
        }
    }
    Some(out)
}

fn put_units(out: &mut Vec<u8>, units: &[Vec<u8>]) {
    for u in units {
        out.extend((u.len() as u16).to_be_bytes());
        out.extend(u);
    }
}

/// H.264: sequence and picture parameter sets only.
fn clean_avcc(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.get(..5)?.to_vec();
    let mut pos = 6;
    let sps = units(b, &mut pos, (*b.get(5)? & 31) as usize, |h| h & 31 == 7)?;
    let n = *b.get(pos)? as usize;
    pos += 1;
    let pps = units(b, &mut pos, n, |h| h & 31 == 8)?;
    if sps.is_empty() || pps.is_empty() || !sps.iter().chain(&pps).all(|s| params::avc(s)) {
        return None;
    }
    out.push(0xe0 | sps.len() as u8);
    put_units(&mut out, &sps);
    out.push(pps.len() as u8);
    put_units(&mut out, &pps);
    // High profiles: chroma format, bit depths, extensions of the sequence parameter set.
    if let Some(&[chroma, luma, depth, n]) = b.get(pos..pos + 4)
        && matches!(b[1], 100 | 110 | 122 | 144 | 244)
    {
        pos += 4;
        let ext = units(b, &mut pos, n as usize, |h| h & 31 == 13)?;
        if !ext.iter().all(|s| params::avc(s)) {
            return None;
        }
        out.extend([chroma, luma, depth, ext.len() as u8]);
        put_units(&mut out, &ext);
    }
    Some(out)
}

/// HEVC: video, sequence and picture parameter sets only. x265 leaves its whole command line in a
/// message (SEI) beside them.
fn clean_arrays(b: &[u8], head: usize) -> Option<Vec<u8>> {
    let mut out = b.get(..head)?.to_vec();
    let arrays = *b.get(head)?;
    let mut pos = head + 1;
    let mut kept = Vec::new();
    for _ in 0..arrays {
        let kind = *b.get(pos)?;
        let n = be16(b, pos + 1)? as usize;
        pos += 3;
        let set = units(b, &mut pos, n, |h| (h >> 1) & 63 == kind & 63)?;
        if matches!(kind & 63, 32..=34) && !set.is_empty() {
            // A stream has one video set; a second would only be more bytes.
            if (kind & 63 == 32 && set.len() > 1) || !set.iter().all(|s| params::hevc(s)) {
                return None;
            }
            kept.push((kind & 0xbf, set));
        }
    }
    if kept.is_empty() {
        return None;
    }
    out.push(kept.len() as u8);
    for (kind, set) in &kept {
        out.push(*kind);
        out.extend((set.len() as u16).to_be_bytes());
        put_units(&mut out, set);
    }
    Some(out)
}

/// AV1: the sequence header only, no metadata unit.
fn clean_av1c(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.get(..4)?.to_vec();
    let mut pos = 4;
    while let Some(&h) = b.get(pos) {
        let start = pos;
        // Each unit here must give its size.
        if h & 2 == 0 {
            return None;
        }
        pos += 1 + usize::from(h & 4 != 0);
        let (mut size, mut shift) = (0usize, 0);
        loop {
            let v = *b.get(pos)?;
            pos += 1;
            size |= ((v & 127) as usize) << shift;
            shift += 7;
            if v & 128 == 0 {
                break;
            }
            if shift > 21 {
                return None;
            }
        }
        let unit = b.get(start..pos + size)?;
        pos += size;
        if (h >> 3) & 15 == 1 {
            // One header; the known ones have up to 18 bytes.
            if out.len() > 4 || unit.len() > params::MAX_SHORT {
                return None;
            }
            out.extend(unit);
        }
    }
    Some(out)
}

/// MPEG-4 descriptors: what the codec is, its rates and its configuration.
fn clean_esds(b: &[u8]) -> Option<Vec<u8>> {
    /// Tag and body of the descriptor at `pos`.
    fn descriptor<'a>(b: &'a [u8], pos: &mut usize) -> Option<(u8, &'a [u8])> {
        let tag = *b.get(*pos)?;
        *pos += 1;
        let mut size = 0usize;
        for _ in 0..4 {
            let v = *b.get(*pos)?;
            *pos += 1;
            size = size << 7 | (v & 127) as usize;
            if v & 128 == 0 {
                break;
            }
        }
        let body = b.get(*pos..*pos + size)?;
        *pos += size;
        Some((tag, body))
    }
    fn put(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
        out.push(tag);
        out.extend([0x80, 0x80, 0x80, body.len() as u8]);
        out.extend(body);
    }
    let (3, es) = descriptor(b, &mut 4)? else {
        return None;
    };
    // Optional parts of the stream descriptor; one of them is an address.
    let flags = *es.get(2)?;
    let mut pos = 3 + if flags & 0x80 != 0 { 2 } else { 0 };
    if flags & 0x40 != 0 {
        pos += 1 + *es.get(pos)? as usize;
    }
    pos += if flags & 0x20 != 0 { 2 } else { 0 };
    let (4, config) = descriptor(es, &mut pos)? else {
        return None;
    };
    let mut inner = config.get(..13)?.to_vec();
    // The scanner uses a constant rate. An encoder is set to a whole number of kilobits; any other value
    // was measured on this clip, and would tell it from others.
    let rate = be32(&inner, 9)?;
    if inner[5..9] != inner[9..13] || rate % 1000 != 0 {
        inner[2..].fill(0);
    }
    if let Some((5, own)) = descriptor(config, &mut 13) {
        if own.len() > 64 {
            return None;
        }
        put(&mut inner, 5, own);
    }
    let mut outer = vec![0, 0, 0];
    put(&mut outer, 4, &inner);
    put(&mut outer, 6, &[2]);
    let mut out = vec![0; 4];
    put(&mut out, 3, &outer);
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// From the text to the bank's form
// ---------------------------------------------------------------------------------------------

/// Reads a posted profile: the JSON alone, or a whole issue with the JSON in it. Refuses one that
/// this program would not have written.
pub fn parse(text: &str) -> Result<(CameraProfile, GeneralProfile), String> {
    if text.len() > MAX_TEXT {
        return Err("the text is too long for a camera profile".into());
    }
    let mark = text
        .find("\"footagefix_camera_profile\"")
        .ok_or("there is no camera profile in this text")?;
    let start = text[..mark]
        .rfind('{')
        .ok_or("the start of the profile is missing")?;
    let p: CameraProfile = serde_json::Deserializer::from_str(&text[start..])
        .into_iter()
        .next()
        .ok_or("the profile is empty")?
        .map_err(|e| format!("the profile cannot be read: {}", harmless(&e.to_string())))?;
    let made = to_bank(&p)?;
    let mut again = from_bank(&made)?;
    again.exported_with = p.exported_with.clone();
    if again != p {
        return Err(format!(
            "the profile was changed after FootageFix made it ({})",
            difference(&p, &again)
        ));
    }
    Ok((p, made))
}

/// What the reader says can repeat a word of the stranger's text, and a terminal obeys some characters.
fn harmless(s: &str) -> String {
    s.chars()
        .take(200)
        .map(|c| {
            if c == ' ' || c.is_ascii_graphic() {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// The first field that differs, for the maintainer.
fn difference(a: &CameraProfile, b: &CameraProfile) -> String {
    let fields = |p: &CameraProfile| match serde_json::to_value(p) {
        Ok(serde_json::Value::Object(m)) => m,
        _ => Default::default(),
    };
    let (fa, fb) = (fields(a), fields(b));
    let name = (fa.keys()).find(|k| **k != "tracks" && fa.get(*k) != fb.get(*k));
    if let Some(n) = name {
        return n.clone();
    }
    let i = (a.tracks.iter().zip(&b.tracks)).position(|(x, y)| x != y);
    format!("track {}", i.unwrap_or(0) + 1)
}

/// The bank's form of a text: `ftyp` and `moov` built from its values, with neutral names and no
/// times.
pub fn to_bank(p: &CameraProfile) -> Result<GeneralProfile, String> {
    if p.footagefix_camera_profile != VERSION {
        return Err("this profile is of another version of FootageFix".into());
    }
    for name in [Some(&p.make), Some(&p.model), p.exported_with.as_ref()]
        .into_iter()
        .flatten()
    {
        if product_name(name) != Some(name) {
            return Err("the maker or model does not look like a product name".into());
        }
    }
    if p.tracks.is_empty() || p.tracks.len() > MAX_TRACKS || p.file_type.len() > 16 {
        return Err("the number of tracks is wrong".into());
    }
    let mut kinds = p.file_type.iter().map(|b| four(b));
    let major = kinds.next().ok_or("no file type")??;
    let mut body = [major, [0; 4]].concat();
    for b in kinds {
        body.extend(b?);
    }
    let ftyp = Atom::leaf(b"ftyp", body).to_bytes();
    let quicktime = major == *b"qt  ";
    let mut tables = tables_of(p)?.into_iter();
    let mut children = vec![mvhd(p.clock, p.tracks.len() as u32 + 1)];
    for (i, t) in p.tracks.iter().enumerate() {
        let own = tables.next().ok_or("no layout")?;
        children.push(
            trak(t, i as u32 + 1, quicktime, own).map_err(|e| format!("track {}: {e}", i + 1))?,
        );
    }
    let moov = Atom::container(b"moov", children);
    let r = Reference::from_parts(Path::new(UNKNOWN), 0, ftyp, moov.clone())?;
    let v = r.video_track().ok_or("no video track")?;
    let fps = v.timescale as f64 / v.mean_delta.max(1e-9);
    let mut out = bank::label(
        &r,
        v,
        &moov,
        [&p.make, &p.model],
        fps,
        p.frame_length_varies,
    );
    out.mean_frame_bytes = p.bytes_per_frame as f64;
    if out.moov.len() / 2 > MAX_INDEX {
        return Err("the profile is too large".into());
    }
    Ok(out)
}

fn trak(t: &Track, id: u32, quicktime: bool, tables: Vec<Atom>) -> Result<Atom, String> {
    let (kind, codec) = (four(&t.kind)?, four(&t.codec)?);
    let mut entry = vec![0; 8];
    entry.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    let mut shown = (0, 0);
    if kind == *b"vide" {
        let (w, h) = size(t.picture.as_deref().ok_or("no picture size")?)?;
        shown = match &t.shown_as {
            Some(s) => size(s)?,
            None => (w, h),
        };
        entry.extend([0; 16]);
        entry.extend(w.to_be_bytes());
        entry.extend(h.to_be_bytes());
        // 72 dots per inch, one frame per sample, no name, 24 bits, no colour table.
        entry.extend([0, 72, 0, 0, 0, 72, 0, 0, 0, 0, 0, 0, 0, 1]);
        entry.extend([0; 32]);
        entry.extend([0, 24, 0xff, 0xff]);
    } else if kind == *b"soun" {
        let s = t.sound.as_ref().ok_or("no sound format")?;
        let count = match s.quicktime {
            0 => 0,
            1 => 4,
            2 => 8,
            _ => return Err("an unknown sound format".into()),
        };
        if s.numbers.len() != count || s.rate > 0xffff {
            return Err("the sound format does not add up".into());
        }
        entry.extend(s.quicktime.to_be_bytes());
        entry.extend([0; 6]);
        entry.extend(s.channels.to_be_bytes());
        entry.extend(s.bits.to_be_bytes());
        // Compressed sound in a QuickTime entry says so here (-2).
        let packed = s.quicktime == 2 || (s.quicktime == 1 && codec == *b"mp4a");
        entry.extend(if packed { [0xff, 0xfe, 0, 0] } else { [0; 4] });
        entry.extend((s.rate << 16).to_be_bytes());
        if s.quicktime == 2 {
            entry.extend(72u32.to_be_bytes());
        }
        for n in &s.numbers {
            entry.extend(n.to_be_bytes());
        }
    } else if let Some(c) = &t.timecode {
        entry.extend([0; 4]);
        entry.extend(c.flags.to_be_bytes());
        entry.extend(c.clock.to_be_bytes());
        entry.extend(c.frame_ticks.to_be_bytes());
        entry.extend([c.frames_per_second, 0]);
    } else if codec == *b"mett" {
        // Two texts, each with a zero at its end.
        entry.extend(if t.phone_data {
            PHONE_DATA.repeat(2)
        } else {
            vec![0; 2]
        });
    }
    let config = match &codec {
        b"avc1" => Some("avcC"),
        b"hvc1" | b"dvh1" => Some("hvcC"),
        _ => None,
    };
    if config.is_some_and(|c| !t.settings.contains_key(c)) {
        return Err("the picture has no decoder settings".into());
    }
    let mut wave = Vec::new();
    for (name, hex) in &t.settings {
        let body = from_hex(hex)?;
        let (inside, name) = match name.strip_prefix("wave/") {
            Some(n) => (true, n),
            None => (false, name.as_str()),
        };
        let name = four(name)?;
        if !belongs(&name, &codec) || clean_box(&name, &body).as_ref() != Some(&body) {
            return Err("a decoder setting is not one that FootageFix writes".into());
        }
        let to = if inside { &mut wave } else { &mut entry };
        to.extend(Atom::leaf(&name, body).to_bytes());
    }
    if !wave.is_empty() {
        let mut body = Atom::leaf(b"frma", codec.to_vec()).to_bytes();
        if codec == *b"mp4a" {
            body.extend(Atom::leaf(b"mp4a", vec![0; 4]).to_bytes());
        }
        body.extend(wave);
        body.extend([0, 0, 0, 8, 0, 0, 0, 0]);
        entry.extend(Atom::leaf(b"wave", body).to_bytes());
    }
    let n = entry.len() as u32;
    entry[..4].copy_from_slice(&n.to_be_bytes());
    entry[4..8].copy_from_slice(&codec);

    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(entry);
    let ticks = runs(&t.sample_ticks)?;
    if ticks.is_empty()
        || ticks.len() > 8
        || ticks.iter().map(|r| r.0).sum::<u64>() > MAX_VARIED as u64
    {
        return Err("the sample lengths do not add up".into());
    }
    let ticks: Vec<(u32, u32)> = ticks.iter().map(|&(n, d)| (n as u32, d)).collect();
    let mut stbl = vec![Atom::leaf(b"stsd", stsd), tables::build_stts(&ticks)];
    if t.reordered {
        stbl.push(tables::build_ctts(&[]));
    }
    if t.keyframes_marked {
        stbl.push(tables::build_stss(&[]));
    }
    stbl.extend(tables);

    let (head, name): (Atom, &str) = match &kind {
        b"vide" => (
            Atom::leaf(b"vmhd", [&[0, 0, 0, 1][..], &[0; 8]].concat()),
            "VideoHandler",
        ),
        b"soun" => (Atom::leaf(b"smhd", vec![0; 8]), "SoundHandler"),
        _ if quicktime => (gmhd(codec), "DataHandler"),
        _ => (Atom::leaf(b"nmhd", vec![0; 4]), "DataHandler"),
    };
    // A MOV file counts the letters of the name; an MP4 file ends it with a zero.
    let mut hdlr = vec![0; 4];
    hdlr.extend(if quicktime { *b"mhlr" } else { [0; 4] });
    hdlr.extend(kind);
    hdlr.extend([0; 12]);
    if quicktime {
        hdlr.push(name.len() as u8);
        hdlr.extend(name.as_bytes());
    } else {
        hdlr.extend(name.as_bytes());
        hdlr.push(0);
    }
    let dref = [
        &[0, 0, 0, 0, 0, 0, 0, 1][..],
        &Atom::leaf(b"url ", vec![0, 0, 0, 1]).to_bytes(),
    ]
    .concat();
    let minf = Atom::container(
        b"minf",
        vec![
            head,
            Atom::container(b"dinf", vec![Atom::leaf(b"dref", dref)]),
            Atom::container(b"stbl", stbl),
        ],
    );
    let mdhd = [
        &[0; 12][..],
        &t.clock.to_be_bytes(),
        &[0; 4],
        &[0x55, 0xc4, 0, 0],
    ]
    .concat();
    let mut out = vec![tkhd(t, id, kind == *b"soun", shown)];
    if let Some(at) = t.starts_at {
        out.push(Atom::container(b"edts", vec![tables::build_elst(0, at)]));
    }
    let mut refs: Vec<Atom> = Vec::new();
    for r in &t.refers_to {
        let (k, to) = r.split_once(' ').ok_or("a reference is not one")?;
        let (k, to) = (four(k)?, to.parse::<u32>().map_err(|e| e.to_string())?);
        if !REFERENCES.contains(&&k) || !(1..=MAX_TRACKS as u32).contains(&to) {
            return Err("a reference to a track that is not there".into());
        }
        match refs.iter_mut().find(|a| a.kind.0 == k) {
            Some(Atom {
                body: atom::Body::Leaf(b),
                ..
            }) => b.extend(to.to_be_bytes()),
            _ => refs.push(Atom::leaf(&k, to.to_be_bytes().to_vec())),
        }
    }
    if !refs.is_empty() {
        out.push(Atom::container(b"tref", refs));
    }
    out.push(Atom::container(
        b"mdia",
        vec![Atom::leaf(b"mdhd", mdhd), Atom::leaf(b"hdlr", hdlr), minf],
    ));
    Ok(Atom::container(b"trak", out))
}

/// Reads the lines of the layout: for each track, where its stretches start and how many samples each has;
/// then the tables that say so.
fn tables_of(p: &CameraProfile) -> Result<Vec<Vec<Atom>>, String> {
    let bad = || "the layout does not add up".to_string();
    let words: Vec<&str> = (p.layout.iter())
        .flat_map(|l| l.split_whitespace())
        .collect();
    if words.len() > MAX_VARIED {
        return Err("the layout is too long".into());
    }
    let mut turns: Vec<(u64, usize, u32)> = Vec::new();
    let mut count = vec![0u64; p.tracks.len()];
    let mut gap = 0;
    for w in words {
        if let Some(n) = w.strip_prefix('+') {
            gap = n.parse::<u32>().map_err(|_| bad())? as u64;
            continue;
        }
        let (t, n) = w.split_once(':').ok_or_else(bad)?;
        let t = (t.parse::<usize>().ok())
            .and_then(|t| t.checked_sub(1))
            .filter(|&t| t < count.len())
            .ok_or_else(bad)?;
        let n = n.parse::<u32>().ok().filter(|&n| n > 0).ok_or_else(bad)?;
        count[t] += n as u64;
        turns.push((std::mem::take(&mut gap), t, n));
    }
    // Every sample's size.
    let (mut varied, mut fixed) = (0, 0);
    let mut sizes: Vec<Vec<u32>> = Vec::new();
    for (t, &n) in p.tracks.iter().zip(&count) {
        if let Some(each) = t.sample_bytes {
            fixed += n;
            if each == 0
                || fixed > MAX_SAMPLES
                || t.sample_range.is_some()
                || t.sample_sizes.is_some()
            {
                return Err("the sample sizes do not add up".into());
            }
            sizes.push(vec![each]);
            continue;
        }
        varied += n;
        if varied > MAX_VARIED as u64 {
            return Err("the layout is too long".into());
        }
        sizes.push(match (&t.sample_range, &t.sample_sizes) {
            (Some(g), None) => spread(*g, n as usize),
            (None, Some(s)) => {
                let s: Vec<u32> = runs(s)?.into_iter().map(|r| r.1).collect();
                (s.iter().copied().cycle()).take(n as usize).collect()
            }
            _ => Vec::new(),
        });
        if sizes.last().map_or(0, Vec::len) as u64 != n {
            return Err("the sample sizes are missing".into());
        }
    }
    let mut at = 0u64;
    let mut done = vec![0usize; count.len()];
    let mut offsets = vec![Vec::new(); count.len()];
    let mut per = vec![Vec::new(); count.len()];
    for (gap, t, n) in turns {
        at += gap;
        offsets[t].push(at);
        per[t].push(n);
        at += if p.tracks[t].sample_bytes.is_some() {
            sizes[t][0] as u64 * n as u64
        } else {
            let own = &sizes[t][done[t]..done[t] + n as usize];
            own.iter().map(|&s| s as u64).sum()
        };
        done[t] += n as usize;
    }
    Ok((0..count.len())
        .map(|i| {
            vec![
                tables::build_stsc(if per[i].is_empty() { &[1] } else { &per[i] }),
                match p.tracks[i].sample_bytes {
                    Some(each) => tables::build_stsz_fixed(each, count[i] as u32),
                    None => tables::build_stsz(&sizes[i]),
                },
                tables::build_co64(&offsets[i]),
            ]
        })
        .collect())
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

fn mvhd(clock: u32, next: u32) -> Atom {
    let mut p = vec![0; 12];
    p.extend(clock.to_be_bytes());
    // Length unknown, normal speed, full volume.
    p.extend([0, 0, 0, 0, 0, 1, 0, 0, 1, 0]);
    p.extend([0; 10]);
    p.extend(MATRIX.iter().flat_map(|v| v.to_be_bytes()));
    p.extend([0; 24]);
    p.extend(next.to_be_bytes());
    Atom::leaf(b"mvhd", p)
}

fn tkhd(t: &Track, id: u32, sound: bool, shown: (u16, u16)) -> Atom {
    let mut p = vec![0, 0, 0, if t.off { 2 } else { 3 }];
    p.extend([0; 8]);
    p.extend(id.to_be_bytes());
    p.extend([0; 18]);
    p.extend(t.group.to_be_bytes());
    p.extend([u8::from(sound), 0, 0, 0]);
    p.extend(MATRIX.iter().flat_map(|v| v.to_be_bytes()));
    p.extend((u32::from(shown.0) << 16).to_be_bytes());
    p.extend((u32::from(shown.1) << 16).to_be_bytes());
    Atom::leaf(b"tkhd", p)
}

/// The header QuickTime wants for tracks that are neither picture nor sound.
fn gmhd(codec: [u8; 4]) -> Atom {
    let mut all = vec![Atom::leaf(
        b"gmin",
        vec![0, 0, 0, 0, 0, 64, 128, 0, 128, 0, 128, 0, 0, 0, 0, 0],
    )];
    if codec == *b"tmcd" {
        // The font of a timecode that is drawn: size 12, black on white, no name.
        let mut p = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 12, 0, 0];
        p.extend([0; 6]);
        p.extend([255; 6]);
        p.push(0);
        all.push(Atom::container(b"tmcd", vec![Atom::leaf(b"tcmi", p)]));
    }
    Atom::container(b"gmhd", all)
}

/// A code of four characters that this program knows.
fn four(s: &str) -> Result<[u8; 4], String> {
    let c: [u8; 4] = (s.as_bytes().try_into()).map_err(|_| "a code is not four characters")?;
    let listed = c == UNLISTED.0
        || known(FourCC(c)) != UNLISTED
        || REFERENCES.contains(&&c)
        || clean_kinds(&c);
    listed
        .then_some(c)
        .ok_or_else(|| "a code that FootageFix does not know".into())
}

/// Names of boxes that [`clean_box`] lists; it checks their content.
fn clean_kinds(c: &[u8; 4]) -> bool {
    c.iter().all(u8::is_ascii_alphanumeric)
        && [
            b"avcC", b"hvcC", b"lhvC", b"av1C", b"esds", b"colr", b"pasp", b"clap", b"fiel",
            b"gama", b"chrm", b"mdcv", b"clli", b"amve", b"dvcC", b"dvvC", b"dvwC", b"pcmC",
            b"enda", b"dac3", b"damr", b"dec3", b"alac", b"dOps", b"chan",
        ]
        .contains(&c)
}

fn size(s: &str) -> Result<(u16, u16), String> {
    let bad = || "a picture size is not one".to_string();
    let (w, h) = s.split_once('x').ok_or_else(bad)?;
    Ok((w.parse().map_err(|_| bad())?, h.parse().map_err(|_| bad())?))
}

/// Reads what [`join_runs`] writes.
fn runs(s: &str) -> Result<Vec<(u64, u32)>, String> {
    s.split_whitespace()
        .map(|w| {
            let (n, v) = w.split_once('x').unwrap_or(("1", w));
            match (n.parse::<u32>(), v.parse::<u32>()) {
                (Ok(n), Ok(v)) if n > 0 => Ok((n as u64, v)),
                _ => Err("a number is not one".to_string()),
            }
        })
        .collect()
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The profile of `known` that has the same settings and layout of tracks as `p`, if any. The sizes of
/// single samples are not compared: they differ from clip to clip.
pub fn same_settings<'a>(
    p: &GeneralProfile,
    known: &'a [GeneralProfile],
) -> Option<&'a GeneralProfile> {
    /// What must be equal, without the parts that belong to one clip.
    fn settings(p: &GeneralProfile) -> Option<CameraProfile> {
        let mut s = from_bank(p).ok()?;
        s.make.clear();
        s.model.clear();
        s.bytes_per_frame = 0;
        s.layout.clear();
        for t in &mut s.tracks {
            t.starts_at = None;
            t.sample_range = None;
            t.sample_sizes = None;
            t.sample_ticks.clear();
        }
        Some(s)
    }
    let own = settings(p)?;
    known.iter().find(|k| {
        k.codec == p.codec
            && (k.width, k.height) == (p.width, p.height)
            && (k.fps - p.fps).abs() < 0.02
            && settings(k).as_ref() == Some(&own)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{learn_layout, templates_from_reference};

    /// The scanner learns the same rhythm. Sizes that differ from sample to sample are close, not equal: the
    /// text gives their range only.
    fn same_layout(id: &str, a: &crate::scan::LayoutModel, b: &crate::scan::LayoutModel) {
        let json = |l: &crate::scan::LayoutModel| serde_json::to_value(&l.transitions).unwrap();
        assert_eq!(json(a), json(b), "{id}");
        for (x, y) in a.tracks.iter().zip(&b.tracks) {
            assert_eq!(x.run_samples, y.run_samples, "{id}");
            assert_eq!(x.fixed_sample_size, y.fixed_sample_size, "{id}");
            if x.fixed_sample_size > 0 {
                assert_eq!(x.run_bytes, y.run_bytes, "{id}");
            }
            let near = |p: f64, q: f64, off: f64| (p - q).abs() <= p.max(q) * off + 1.0;
            assert!(near(x.mean_sample, y.mean_sample, 0.1), "{id}: {x:?} {y:?}");
            assert!(
                x.min_sample >= y.min_sample && x.max_sample <= y.max_sample,
                "{id}"
            );
            assert!(near(x.min_sample as f64, y.min_sample as f64, 0.1), "{id}");
            assert!(near(x.max_sample as f64, y.max_sample as f64, 0.1), "{id}");
        }
    }

    /// What the scanner sees in a track. iPhones keep a message (SEI) beside the HEVC parameter sets;
    /// the text leaves it out on purpose.
    fn kind(t: &crate::scan::TrackTemplate) -> String {
        use crate::scan::entry::{ScanKind, VideoKind, classify};
        let mut k = classify(t);
        if let ScanKind::Video {
            kind: VideoKind::Hevc,
            config: Some(c),
            ..
        } = &mut k
        {
            *c = clean_box(b"hvcC", c).unwrap();
        }
        // A rate that is no whole number of kilobits was measured on the clip.
        if let ScanKind::Aac(c) = &mut k
            && t.sample_entry
                .windows(4)
                .position(|w| w == b"esds")
                .is_some_and(|at| {
                    let body = &t.sample_entry[at + 4..];
                    clean_esds(body).is_some_and(|b| {
                        crate::scan::aac::asc_from_esds(&b)
                            .unwrap()
                            .cbr_frame_bytes
                            .is_none()
                    })
                })
        {
            c.cbr_frame_bytes = None;
        }
        format!("{k:?}")
    }

    /// Every profile of the bank goes through the text and back: the scanner must learn the same
    /// from both, and the decoder must get the same settings.
    #[test]
    fn the_text_keeps_what_a_repair_needs() {
        for p in bank::bank() {
            let text = from_bank(p).unwrap_or_else(|e| panic!("{}: {e}", p.id));
            let codes = text.tracks.iter().flat_map(|t| [&t.kind, &t.codec]);
            let codes: Vec<_> = codes.chain(&text.file_type).collect();
            assert!(
                !codes.contains(&&UNLISTED.to_string()),
                "{}: {codes:?}",
                p.id
            );
            let mut named = text.clone();
            for n in [&mut named.make, &mut named.model] {
                *n = product_name(n).unwrap_or(UNKNOWN).to_string();
            }
            let (_, made) = parse(&named.to_text()).unwrap_or_else(|e| panic!("{}: {e}", p.id));
            let (a, b) = (p.to_reference().unwrap(), made.to_reference().unwrap());
            same_layout(&p.id, &learn_layout(&a), &learn_layout(&b));
            assert_eq!((p.fps, &p.audio), (made.fps, &made.audio), "{}", p.id);
            for (x, y) in a.tracks.iter().zip(&b.tracks) {
                assert_eq!(x.kind, y.kind, "{}", p.id);
                assert_eq!(x.audio, y.audio, "{}", p.id);
                assert_eq!(x.has_ctts, y.has_ctts, "{}", p.id);
                // The length of data samples can be that of the clip.
                if matches!(&x.handler.0, b"vide" | b"soun") {
                    assert!((x.mean_delta - y.mean_delta).abs() < 1e-6, "{}", p.id);
                }
            }
            for (x, y) in (templates_from_reference(&a).iter()).zip(&templates_from_reference(&b)) {
                assert_eq!(x.pcm_frame_bytes, y.pcm_frame_bytes, "{}", p.id);
                assert_eq!(kind(x), kind(y), "{}", p.id);
            }
        }
    }

    #[test]
    fn a_profile_is_found_among_known_ones_whatever_its_clip() {
        let all = bank::bank();
        for p in all.iter().step_by(17) {
            let mut named = from_bank(p).unwrap();
            (named.make, named.model) = ("Test".into(), "Camera".into());
            let other = to_bank(&named).unwrap();
            assert!(same_settings(&other, all).is_some(), "{}", p.id);
        }
        assert!(same_settings(&all[0], &all[1..2]).is_none());
    }

    #[test]
    fn names_that_may_be_personal_stay_out() {
        for good in [
            "X-T5",
            "ILCE-7M4",
            "Galaxy S24 (SM-S921B)",
            "HERO6 Black",
            "Galaxy S24+",
            "moto g play - 2023",
            "NIKON Z f",
        ] {
            assert_eq!(product_name(good), Some(good));
        }
        for bad in [
            "",
            "sam@example.com",
            "Sam's camera",
            "Camera 0123456789",
            "Trip 2026-05-12",
            "a camera with a very long name that says too much",
            "/Users/sam",
            "+48.8584,+2.2945",
            "+48.8584+2.2945",
            "SN-12345-67890",
            "SN 77",
            "Trip 12-05-2026",
            "2026 - 05 - 12",
            "12 May 2026",
            "Trip 12.05.26",
            "---",
            "2026",
        ] {
            assert_eq!(product_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn messages_and_colour_profiles_are_not_settings() {
        // x265's message beside the parameter sets.
        let clip = bank::bank().iter().find(|p| p.codec == "hvc1").unwrap();
        let own = from_hex(&from_bank(clip).unwrap().tracks[0].settings["hvcC"]).unwrap();
        let mut more = own.clone();
        more[22] += 1;
        more.extend([39, 0, 1, 0, 6, 0x4e, 1, b'S', b'a', b'm', b'!']);
        assert_eq!(clean_box(b"hvcC", &more), Some(own));
        assert_eq!(clean_box(b"colr", b"profSam Smith 2026"), None);
        assert_eq!(clean_box(b"name", b"Sam Smith"), None);
        assert_eq!(
            clean_box(b"pasp", b"\0\0\0\x01\0\0\0\x01Sam")
                .unwrap()
                .len(),
            8
        );
    }

    /// Thousands of damaged texts: each is refused or read, and none stops the program.
    #[test]
    fn a_damaged_text_is_never_a_crash() {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        for p in bank::bank().iter().step_by(40) {
            let mut p = from_bank(p).unwrap();
            (p.make, p.model) = ("Test".into(), "Camera".into());
            let text = p.to_text().into_bytes();
            for _ in 0..300 {
                let mut t = text.clone();
                for _ in 0..=next(3) {
                    let at = next(t.len());
                    t[at] = b"0f9x \"-1,"[next(9)];
                }
                let _ = parse(std::str::from_utf8(&t).unwrap());
            }
        }
    }

    /// Texts from strangers: changed, unlisted or huge ones are refused, never a crash.
    #[test]
    fn only_what_this_program_writes_is_read() {
        let mut p = from_bank(&bank::bank()[0]).unwrap();
        (p.make, p.model) = ("Test".into(), "Camera".into());
        let text = p.to_text();
        assert!(parse(&text).is_ok());
        assert!(
            parse(&format!(
                "### Profile\n\n```json\n{text}\n```\n\n### More {{x}}"
            ))
            .is_ok()
        );
        assert!(parse("nothing here").is_err());
        assert!(parse(&text[..text.len() / 2]).is_err());
        let change = |f: &dyn Fn(&mut CameraProfile)| {
            let mut q = p.clone();
            f(&mut q);
            parse(&q.to_text()).err()
        };
        assert!(change(&|q| q.summary.push_str(" by Sam")).is_some());
        assert!(change(&|q| q.model = "sam@example.com".into()).is_some());
        assert!(change(&|q| q.file_type.push("Sam ".into())).is_some());
        assert!(change(&|q| q.clock = 0).is_some());
        assert!(change(&|q| q.tracks.clear()).is_some());
        assert!(change(&|q| q.tracks[0].codec = "SamS".into()).is_some());
        for l in ["1:4000000000", "1:0", "0:1", "99:1", "Sam", "1:5 1:5", "+5"] {
            assert!(change(&|q| q.layout = vec![l.into()]).is_some(), "{l}");
        }
        assert!(change(&|q| q.tracks[0].refers_to = vec!["tmcd 9".into()]).is_some());
        assert!(
            change(&|q| {
                q.tracks[0].settings.insert("name".into(), "53616d".into());
            })
            .is_some()
        );
        let extra = text.replacen("\"make\"", "\"owner\": \"Sam\",\n  \"make\"", 1);
        assert!(parse(&extra).unwrap_err().contains("owner"));
    }

    #[test]
    fn a_model_from_a_title_loses_the_rest_of_the_title() {
        for (text, model) in [
            ("Canon EOS R5 - Sam Smith", Some("Canon EOS R5")),
            ("Canon EOS R5 Sam", Some("Canon EOS R5")),
            ("Canon EOS R5 2026", Some("Canon EOS R5")),
            ("Canon EOS 5D Mark IV", Some("Canon EOS 5D Mark IV")),
            ("Canon EOS R5m2", Some("Canon EOS R5m2")),
            ("Canon EOS Rebel T7i", Some("Canon EOS Rebel T7i")),
            ("Canon EOS of Sam", None),
            ("Canon EOS 2026", None),
            ("NIKON Z f", Some("NIKON Z f")),
            ("NIKON Z 6_2", Some("NIKON Z 6_2")),
            ("NIKON D5", Some("NIKON D5")),
            ("ILCE-7M4", Some("ILCE-7M4")),
            ("ILCE-7M4-Sam", Some("ILCE-7M4")),
            ("Canon EOS R5-Smith", Some("Canon EOS R5")),
            ("Canon EOS R5_Sam", Some("Canon EOS R5")),
            ("Canon EOS R5Smith", None),
            ("ILCE-Sam1990 holiday", None),
            ("NIKON Z Sam1", Some("NIKON Z")),
            ("X-Pro3", Some("X-Pro3")),
            ("GFX100S II", Some("GFX100S II")),
            ("X100VI", Some("X100VI")),
            ("DMC-FZ1000", Some("DMC-FZ1000")),
            ("DC-GH6 wedding", Some("DC-GH6")),
            ("X-H2S", Some("X-H2S")),
        ] {
            assert_eq!(searched_model(text).as_deref(), model, "{text}");
        }
        // Every model of the bank that is found this way is still found.
        for p in bank::bank() {
            let m = p.model.replace('_', " ");
            if m.starts_with("Canon EOS ") || m.starts_with("NIKON D") || m.starts_with("DC-") {
                assert_eq!(searched_model(&m), Some(m.clone()));
            }
        }
    }

    /// The text cannot tell one clip from another of the same camera by its frame sizes, and what is made
    /// from a range gives that range again.
    #[test]
    fn sizes_are_a_range() {
        let mut seed = 5u64;
        let mut next = |n: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(11);
            (seed >> 33) % n
        };
        for _ in 0..3000 {
            let bits = next(24);
            let (n, top) = (1 + next(200), 1 + next(1 << bits));
            let sizes: Vec<u32> = (0..n).map(|_| next(top) as u32).collect();
            for video in [true, false] {
                let g = settled(&sizes, video);
                assert_eq!(range(&spread(g, sizes.len()), video), g, "{sizes:?}");
            }
        }
        let a: Vec<u32> = (0..120).map(|i| 40_000 + i * 317 % 9_001).collect();
        let b: Vec<u32> = (0..120).map(|i| 40_100 + i * 523 % 8_807).collect();
        assert_eq!(settled(&a, true), settled(&b, true));
        // A constant rate is kept: the scanner relies on it.
        let g = settled(&[675, 676, 675, 676], false);
        assert_eq!((g.smallest, g.largest), (675, 676));
    }

    /// Found in review: 3 KB of text became 12.8 MB of bank, or half a gigabyte of memory at each read.
    #[test]
    fn a_small_text_does_not_grow() {
        let mut p = from_bank(&bank::bank()[0]).unwrap();
        (p.make, p.model) = ("Test".into(), "Camera".into());
        let one = p.tracks[0].clone();
        p.tracks = vec![one; MAX_TRACKS];
        for n in [100_000, 2_000_000_000] {
            let mut q = p.clone();
            q.layout = (1..=MAX_TRACKS).map(|t| format!("{t}:{n}")).collect();
            assert!(to_bank(&q).unwrap_err().contains("too long"));
            for t in &mut q.tracks {
                (t.sample_bytes, t.sample_range) = (Some(1), None);
            }
            // One size for all needs no list, but the engine makes one: the limit is for all tracks.
            assert!(to_bank(&q).map_or(true, |m| m.moov.len() / 2 <= MAX_INDEX));
            q.layout = (1..=MAX_TRACKS).map(|t| format!("{t}:1000000")).collect();
            assert!(to_bank(&q).unwrap_err().contains("do not add up"));
        }
        p.layout = vec!["1:1 +1".into(); 3_000];
        assert!(to_bank(&p).is_err());
        assert!(bank::bank().iter().all(|p| p.moov.len() < MAX_INDEX));
    }

    /// Found in review: the length of the clip and its measured sound rate told it from others.
    #[test]
    fn the_length_of_the_clip_stays_out() {
        let clip = (bank::bank().iter())
            .find(|p| {
                from_bank(p).unwrap().tracks.iter().any(|t| {
                    let c = t.timecode.as_ref();
                    c.is_some_and(|c| (c.clock, c.frame_ticks) == (24000, 1001)) && t.clock == 24000
                })
            })
            .unwrap();
        let mut p = from_bank(clip).unwrap();
        let at = p.tracks.iter().position(|t| t.timecode.is_some()).unwrap();
        (p.make, p.model) = ("Test".into(), "Camera".into());
        assert_eq!(p.tracks[at].sample_ticks, "2x1001");
        p.tracks[at].sample_ticks = "2x101101".into();
        assert!(parse(&p.to_text()).unwrap_err().contains("track"));
        assert_eq!(
            from_bank(&to_bank(&p).unwrap()).unwrap().tracks[at].sample_ticks,
            "2x1001"
        );

        // Rates of an `esds`: 128 kbit/s stays, 69,440 bit/s was measured.
        let esds = |rate: u32| {
            let r = rate.to_be_bytes();
            let config = [&[0x40, 0x15, 0, 0, 0][..], &r, &r, &[5, 2, 0x11, 0x90]].concat();
            let es = [&[0, 0, 0, 4, config.len() as u8][..], &config, &[6, 1, 2]].concat();
            let body = [&[0, 0, 0, 0, 3, es.len() as u8][..], &es].concat();
            clean_box(b"esds", &body).unwrap()
        };
        assert!(
            esds(128_000)
                .windows(4)
                .any(|w| w == 128_000u32.to_be_bytes())
        );
        assert_eq!(esds(69_440), esds(69_371));
    }

    /// Found in review: kilobytes of any bytes passed as settings.
    #[test]
    fn a_box_belongs_to_its_codec_and_is_short() {
        for p in bank::bank() {
            for t in from_bank(p).unwrap().tracks {
                let codec = four(&t.codec).unwrap();
                for k in t.settings.keys() {
                    let k = four(k.trim_start_matches("wave/")).unwrap();
                    assert!(belongs(&k, &codec), "{} {k:?}", p.id);
                }
            }
        }
        let av1 = |n: usize| [&[0x81, 0x0c, 0x4c, 0, 0x0a, n as u8][..], &vec![7; n]].concat();
        assert!(clean_box(b"av1C", &av1(16)).is_some());
        assert_eq!(clean_box(b"av1C", &av1(100)), None);
        let twice = [&av1(16)[..], &av1(16)[4..]].concat();
        assert_eq!(clean_box(b"av1C", &twice), None);
        let mut p = from_bank(&bank::bank()[0]).unwrap();
        assert_eq!(p.tracks[0].codec, "avc1");
        p.tracks[0].settings.insert("av1C".into(), to_hex(&av1(16)));
        assert!(to_bank(&p).is_err());

        // A long video set, and two of them.
        let clip = bank::bank().iter().find(|p| p.codec == "hvc1").unwrap();
        let hvcc = from_hex(&from_bank(clip).unwrap().tracks[0].settings["hvcC"]).unwrap();
        assert_eq!(hvcc[23] & 63, 32);
        let len = be16(&hvcc, 26).unwrap() as usize;
        let (vps, rest) = hvcc[28..].split_at(len);
        let with = |sets: &[Vec<u8>]| {
            let mut b = [&hvcc[..24], &(sets.len() as u16).to_be_bytes()].concat();
            put_units(&mut b, sets);
            b.extend(rest);
            clean_box(b"hvcC", &b)
        };
        assert_eq!(with(&[vps.to_vec()]), Some(hvcc.clone()));
        assert_eq!(with(&[[vps, &[0x99; 500]].concat()]), None);
        assert_eq!(with(&[vps.to_vec(), vps.to_vec()]), None);
        assert_eq!(
            clean_box(
                b"chan",
                &[&[0; 12][..], &[0, 0, 0, 60], &[9; 1200]].concat()
            ),
            None
        );
    }

    #[test]
    fn a_parameter_set_holds_nothing_else() {
        let clip = bank::bank().iter().find(|p| p.codec == "avc1").unwrap();
        let avcc = from_hex(&from_bank(clip).unwrap().tracks[0].settings["avcC"]).unwrap();
        let sps_len = be16(&avcc, 6).unwrap() as usize;
        assert_eq!(clean_box(b"avcC", &avcc), Some(avcc.clone()));
        // Text in place of the set, and a short word behind its last field.
        let with = |sps: &[u8]| {
            let mut b = avcc[..6].to_vec();
            b.extend((sps.len() as u16).to_be_bytes());
            b.extend(sps);
            b.extend(&avcc[8 + sps_len..]);
            clean_box(b"avcC", &b)
        };
        let sps = &avcc[8..8 + sps_len];
        assert!(with(sps).is_some());
        assert_eq!(
            with(b"\x67HELLO_ARBITRARY_PAYLOAD_https://evil.example"),
            None
        );
        assert_eq!(with(&[sps, b"Sam"].concat()), None);

        let clip = bank::bank().iter().find(|p| p.codec == "hvc1").unwrap();
        let hvcc = from_hex(&from_bank(clip).unwrap().tracks[0].settings["hvcC"]).unwrap();
        let mut empty = hvcc[..23].to_vec();
        empty[22] = 0;
        assert_eq!(clean_box(b"hvcC", &empty), None);
        let mut text = hvcc.clone();
        let at = text.len() - 14;
        text[at..].copy_from_slice(b"Sam Smith 2026");
        assert_eq!(clean_box(b"hvcC", &text), None);
        // Without its settings a picture is of no use.
        let mut p = from_bank(clip).unwrap();
        p.tracks[0].settings.remove("hvcC");
        assert!(to_bank(&p).is_err());
    }
}
