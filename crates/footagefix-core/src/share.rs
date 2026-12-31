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
//! - a number that a decoder or the scanner needs (picture size, clock, sample sizes, positions);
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

/// The version of the text.
pub const VERSION: u32 = 1;
/// What stands for a camera that the clip does not name.
pub const UNKNOWN: &str = "unknown";

/// Limits for a text from a stranger.
const MAX_TEXT: usize = 256 * 1024;
const MAX_TRACKS: usize = 16;
const MAX_BOX: usize = 2048;
const MAX_SAMPLES: u64 = 2_000_000;
const MAX_LISTED_SIZES: usize = 100_000;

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
    /// Mean size of a picture in the clip.
    pub bytes_per_frame: u64,
    /// The camera varies its frame length (many phones).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub frame_length_varies: bool,
    pub tracks: Vec<Track>,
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
    /// Numbers of the keyframes. Missing when every sample is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyframes: Option<String>,
    /// Players choose one track of a group.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub group: u16,
    /// Off in players until the person turns it on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// Other tracks it belongs to: `tmcd 3`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refers_to: Vec<String>,
    /// Size of every sample, when the track has one size for all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_bytes: Option<u32>,
    /// How the camera lays out its first seconds: where a stretch of samples starts, then the size
    /// of each sample in bytes (`0: 81920 3x4096`). Sizes and places only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<String>,
}

fn is_zero(n: &u16) -> bool {
    *n == 0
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
    let named = |s: &Option<String>| {
        s.as_deref()
            .and_then(product_name)
            .unwrap_or(UNKNOWN)
            .to_string()
    };
    let (make, model) = (named(&d.device.make), named(&d.device.model));
    let p = bank::harvest(clip, &make, &model).map_err(|_| Refusal::NotHealthy)?;
    let mut out = from_bank(&p).map_err(|_| Refusal::Codec)?;
    out.exported_with = d
        .device
        .writer
        .as_deref()
        .and_then(product_name)
        .map(str::to_string);
    Ok(out)
}

/// `s` when it looks like a maker's or a product's name. It is text from the file, so anything long,
/// with odd characters, a long number or a date in it is left out.
pub fn product_name(s: &str) -> Option<&str> {
    let s = s.trim();
    let digits: Vec<&str> = s.split(|c: char| !c.is_ascii_digit()).collect();
    let date = digits
        .windows(3)
        .any(|w| w[0].len() == 4 && !w[1].is_empty() && !w[2].is_empty());
    let fine = !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || " -+().,_".contains(c))
        && digits.iter().all(|d| d.len() <= 5)
        && !date;
    fine.then_some(s)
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
    // Places count from the first sample, so they say nothing about the file's header.
    let base = (r.tracks.iter())
        .filter_map(|t| r.sample_locations(t).ok()?.first().map(|l| l.0))
        .min()
        .unwrap_or(0);
    let tracks = (r.tracks.iter())
        .map(|t| track(&r, t, base))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CameraProfile {
        footagefix_camera_profile: VERSION,
        make: p.make.clone(),
        model: p.model.clone(),
        summary: summary(p),
        exported_with: None,
        file_type,
        clock: r.movie_timescale,
        bytes_per_frame: p.mean_frame_bytes.max(0.0) as u64,
        frame_length_varies: p.varies,
        tracks,
    })
}

fn summary(p: &GeneralProfile) -> String {
    let sound = if p.audio.is_empty() {
        "no sound"
    } else {
        &p.audio
    };
    format!(
        "{} {}x{} {} fps, {sound}",
        diagnose::codec_name(p.fourcc()),
        p.width,
        p.height,
        crate::layout::fps_text(p.fps)
    )
}

fn track(r: &Reference, t: &RefTrack, base: u64) -> Result<Track, String> {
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
            collect(&entry, 86, "", &mut settings);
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
            collect(&entry, at, "", &mut settings);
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
    let keyframes = match payload(stbl, b"stss") {
        Some(p) => Some(join(tables::parse_stss(&p)?)),
        None => None,
    };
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
    let layout = layout(stbl, base)?;
    let sample_bytes = Some(t.fixed_sample_size).filter(|&n| n > 0);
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
        sample_ticks: join_runs(stts.iter().map(|&(n, d)| (n as u64, d))),
        starts_at: t.edit_media_time,
        reordered: t.has_ctts,
        keyframes,
        group: of_head(10),
        off: head.flags & 1 == 0,
        refers_to,
        sample_bytes,
        layout,
    })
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

fn layout(stbl: &Atom, base: u64) -> Result<Vec<String>, String> {
    let payload = |k: &[u8; 4]| stbl.child(k).and_then(Atom::payload);
    let (fixed, count, sizes) = tables::parse_stsz(payload(b"stsz").ok_or("no sizes")?)?;
    let stsc = tables::parse_stsc(payload(b"stsc").ok_or("no chunks")?)?;
    let at = stbl
        .child(b"co64")
        .or_else(|| stbl.child(b"stco"))
        .ok_or("no places")?;
    let mut per = tables::ChunkEntries::new(&stsc);
    let mut done = 0usize;
    let mut out = Vec::new();
    for (i, offset) in tables::parse_chunk_offsets(at)?.into_iter().enumerate() {
        let n = per.of(i as u32 + 1).map_or(0, |e| e.1) as usize;
        let n = n.min((count as usize).saturating_sub(done));
        if n == 0 {
            break;
        }
        let text = if fixed > 0 {
            join_runs([(n as u64, fixed)])
        } else {
            let part = sizes.get(done..done + n).ok_or("sizes are missing")?;
            join_runs(part.iter().map(|&s| (1, s)))
        };
        out.push(format!("{}: {text}", offset - base.min(offset)));
        done += n;
    }
    Ok(out)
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
fn collect(data: &[u8], at: usize, under: &str, out: &mut BTreeMap<String, String>) {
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
            collect(body, 0, "wave/", out);
        } else if let Some(clean) = clean_box(&kind, body) {
            out.entry(format!("{under}{}", FourCC(kind)))
                .or_insert_with(|| to_hex(&clean));
        }
        pos += n as usize;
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
        b"pasp" | b"clap" | b"fiel" | b"gama" | b"chrm" | b"btrt" | b"mdcv" | b"clli" | b"amve"
        | b"dvcC" | b"dvvC" | b"dvwC" | b"pcmC" | b"enda" | b"dac3" | b"damr" => {
            first(match kind {
                b"pasp" | b"amve" => 8,
                b"clap" => 32,
                b"fiel" | b"chrm" | b"enda" => 2,
                b"gama" | b"clli" => 4,
                b"btrt" => 12,
                b"dac3" => 3,
                b"pcmC" => 6,
                b"damr" => 9,
                _ => 24,
            })?
        }
        // One independent stream: data rate, then its layout.
        b"dec3" => first(5)?,
        b"alac" => first(28)?,
        b"dOps" => {
            let channels = *body.get(1)? as usize;
            first(if *body.get(10)? == 0 {
                11
            } else {
                13 + channels
            })?
        }
        // A layout tag, then 20 bytes of numbers for each channel.
        b"chan" => {
            let n = be32(body, 12)? as usize;
            first(16 + 20 * (n <= 64).then_some(n)?)?
        }
        _ => return None,
    };
    (out.len() <= MAX_BOX).then_some(out)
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
    if sps.is_empty() || pps.is_empty() {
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
            kept.push((kind & 0xbf, set));
        }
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
        .map_err(|e| format!("the profile cannot be read: {e}"))?;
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
    let mut children = vec![mvhd(p.clock, p.tracks.len() as u32 + 1)];
    for (i, t) in p.tracks.iter().enumerate() {
        children
            .push(trak(t, i as u32 + 1, quicktime).map_err(|e| format!("track {}: {e}", i + 1))?);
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
    Ok(out)
}

fn trak(t: &Track, id: u32, quicktime: bool) -> Result<Atom, String> {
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
    let mut wave = Vec::new();
    for (name, hex) in &t.settings {
        let body = from_hex(hex)?;
        let (inside, name) = match name.strip_prefix("wave/") {
            Some(n) => (true, n),
            None => (false, name.as_str()),
        };
        let name = four(name)?;
        if clean_box(&name, &body).as_ref() != Some(&body) {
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
    if ticks.is_empty() || ticks.len() > 8 || ticks.iter().any(|r| r.0 > MAX_SAMPLES) {
        return Err("the sample lengths do not add up".into());
    }
    let ticks: Vec<(u32, u32)> = ticks.iter().map(|&(n, d)| (n as u32, d)).collect();
    let mut stbl = vec![Atom::leaf(b"stsd", stsd), tables::build_stts(&ticks)];
    if t.reordered {
        stbl.push(tables::build_ctts(&[]));
    }
    if let Some(k) = &t.keyframes {
        let k = runs(k)?.into_iter().map(|r| r.1).collect::<Vec<_>>();
        stbl.push(tables::build_stss(&k));
    }
    stbl.extend(sample_tables(&t.layout, t.sample_bytes)?);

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

/// The tables that say where samples are and how long they are, from the lines of a layout.
fn sample_tables(lines: &[String], each: Option<u32>) -> Result<Vec<Atom>, String> {
    let (mut at, mut per, mut all) = (Vec::new(), Vec::new(), Vec::new());
    let mut end = 0u64;
    let mut total = 0u64;
    for l in lines {
        let (offset, rest) = l
            .split_once(": ")
            .ok_or("a line of the layout is not one")?;
        let offset: u64 = offset.parse().map_err(|_| "a place is not a number")?;
        let sizes = runs(rest)?;
        let n: u64 = sizes.iter().map(|r| r.0).sum();
        total = total.saturating_add(n);
        if sizes.is_empty() || offset < end || offset > 1 << 48 || total > MAX_SAMPLES {
            return Err("the layout does not add up".into());
        }
        end = offset + sizes.iter().map(|r| r.0 * r.1 as u64).sum::<u64>();
        at.push(offset);
        per.push(n as u32);
        all.extend(sizes);
    }
    let stsz = if let Some(each) = each {
        if each == 0 || all.iter().any(|r| r.1 != each) {
            return Err("the sample sizes do not add up".into());
        }
        tables::build_stsz_fixed(each, total as u32)
    } else if total as usize > MAX_LISTED_SIZES {
        return Err("the layout is too long".into());
    } else {
        let sizes: Vec<u32> = (all.iter())
            .flat_map(|&(n, s)| std::iter::repeat_n(s, n as usize))
            .collect();
        tables::build_stsz(&sizes)
    };
    Ok(vec![
        tables::build_stsc(if per.is_empty() { &[1] } else { &per }),
        stsz,
        tables::build_co64(&at),
    ])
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
            b"gama", b"chrm", b"btrt", b"mdcv", b"clli", b"amve", b"dvcC", b"dvvC", b"dvwC",
            b"pcmC", b"enda", b"dac3", b"damr", b"dec3", b"alac", b"dOps", b"chan",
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
        for t in &mut s.tracks {
            t.layout.clear();
            t.starts_at = None;
            t.keyframes = t.keyframes.take().map(|_| String::new());
            t.settings.retain(|k, _| k != "btrt");
            if let Some(e) = t
                .settings
                .values_mut()
                .find(|v| v.starts_with("0000000003"))
            {
                // The rates in `esds` are measured on the clip.
                e.replace_range(38..60, "");
            }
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
            assert_eq!(
                serde_json::to_value(learn_layout(&a)).unwrap(),
                serde_json::to_value(learn_layout(&b)).unwrap(),
                "{}: layout",
                p.id
            );
            assert_eq!((p.fps, &p.audio), (made.fps, &made.audio), "{}", p.id);
            for (x, y) in a.tracks.iter().zip(&b.tracks) {
                assert_eq!(x.kind, y.kind, "{}", p.id);
                assert_eq!(x.audio, y.audio, "{}", p.id);
                assert_eq!(x.has_ctts, y.has_ctts, "{}", p.id);
                assert!((x.mean_delta - y.mean_delta).abs() < 1e-6, "{}", p.id);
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
        for good in ["X-T5", "ILCE-7M4", "Galaxy S24 (SM-S921B)", "HERO6 Black"] {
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
        ] {
            assert_eq!(product_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn messages_and_colour_profiles_are_not_settings() {
        // x265's message beside the parameter sets.
        let mut hvcc = vec![1; 22];
        hvcc.push(2);
        hvcc.extend([0xa1, 0, 1, 0, 3, 0x42, 1, 7]);
        hvcc.extend([39, 0, 1, 0, 6, 0x4e, 1, b'S', b'a', b'm', b'!']);
        let clean = clean_box(b"hvcC", &hvcc).unwrap();
        assert!(!clean.windows(3).any(|w| w == b"Sam"));
        assert_eq!((clean[22], clean.len()), (1, 31));
        // A sequence parameter set that calls itself one but is a message.
        let mut fake = hvcc.clone();
        fake[28] = 0x4e;
        assert_eq!(clean_box(b"hvcC", &fake).unwrap()[22], 0);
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
        assert!(change(&|q| q.tracks[0].layout[0] = "0: 4000000000x4000000000".into()).is_some());
        assert!(change(&|q| q.tracks[0].layout[0] = "0: Sam".into()).is_some());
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
}
