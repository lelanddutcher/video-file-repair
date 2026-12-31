//! The general built-in profile bank: codec settings of common camera and phone modes.
//!
//! A recording that was cut off before its index was written holds its frames and sound, but
//! most cameras keep the decoder settings (H.264/HEVC parameter sets, the AAC configuration)
//! only in the index. A *profile* is the part of a healthy clip's index that a rebuild needs:
//! the `ftyp` box and a stripped `moov` with one template per track (sample entry, timescale,
//! mean frame duration). It holds **no media and no personal metadata**: no samples, no
//! `udta`/`meta` (dates, location, owner, serial numbers), no thumbnails, a neutral display
//! matrix and zeroed times.
//!
//! The embedded bank (`profiles/general.json`) is built from healthy camera originals with
//! `footagefix profiles harvest-general`, and from profiles that people send ([`crate::share`],
//! `footagefix profiles add`). `FOOTAGEFIX_PROFILE_BANK` names another bank file
//! (tests use it to leave a mode out).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::mp4::atom::{self, Atom};
use crate::mp4::reference::{RefTrack, Reference, TrackKind};
use crate::mp4::tables;

const BANK_JSON: &str = include_str!("../profiles/general.json");

/// One camera mode's codec settings and track templates.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GeneralProfile {
    /// Neutral id: `make-model-codec-WxH-fps-audio`.
    pub id: String,
    pub make: String,
    pub model: String,
    /// Video sample entry type (`avc1`, `hvc1`, `apcn`, `av01`, ...).
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Short audio description (`mp4a 2ch 48000`), empty without audio.
    pub audio: String,
    /// Mean video frame size of the source clip, in bytes.
    pub mean_frame_bytes: f64,
    /// `ftyp` box, hex.
    pub ftyp: String,
    /// Stripped `moov` box, hex.
    pub moov: String,
    /// How many healthy clips gave exactly these bytes.
    pub sources: u32,
    /// The camera varies its frame length (most Android phones): `fps` is the rate it aims at,
    /// and a recording's own mean rate is usually a little lower.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub varies: bool,
}

#[derive(Serialize, Deserialize)]
pub struct GeneralBank {
    pub version: u32,
    pub profiles: Vec<GeneralProfile>,
}

impl GeneralProfile {
    /// The profile as a reference the rebuild can use like a healthy clip.
    pub fn to_reference(&self) -> Result<Reference, String> {
        let ftyp = from_hex(&self.ftyp)?;
        let moov = atom::parse_atoms(&from_hex(&self.moov)?)?
            .pop()
            .ok_or("empty profile moov")?;
        Reference::from_parts(
            &PathBuf::from(format!("built-in profile {}", self.id)),
            0,
            ftyp,
            moov,
        )
    }

    /// The codec as a box type. A bank from a file may hold any text, so a short name is
    /// filled up with spaces.
    pub fn fourcc(&self) -> crate::FourCC {
        let mut c = *b"    ";
        for (to, from) in c.iter_mut().zip(self.codec.bytes()) {
            *to = from;
        }
        crate::FourCC(c)
    }

    /// "Apple iPhone 12 Pro, HEVC 1920x1080 29.97 fps".
    pub fn plain(&self) -> String {
        format!(
            "{} {}, {} {}x{} {} fps",
            self.make,
            self.model.replace('_', " "),
            crate::diagnose::codec_name(self.fourcc()),
            self.width,
            self.height,
            crate::layout::fps_text(self.fps)
        )
    }
}

/// The bank in use: `FOOTAGEFIX_PROFILE_BANK` when set and readable, else the embedded one.
pub fn bank() -> &'static [GeneralProfile] {
    static BANK: OnceLock<Vec<GeneralProfile>> = OnceLock::new();
    BANK.get_or_init(|| {
        let text = std::env::var_os("FOOTAGEFIX_PROFILE_BANK")
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_else(|| BANK_JSON.to_string());
        serde_json::from_str::<GeneralBank>(&text)
            .map(|b| b.profiles)
            .unwrap_or_default()
    })
}

pub(crate) fn from_hex(s: &str) -> Result<Vec<u8>, String> {
    if s.len() % 2 != 0 {
        return Err("odd hex length".into());
    }
    if !s.is_ascii() {
        return Err("not hex".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}

pub(crate) fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Two `stts` runs whose mean equals `mean` within 1e-5 (iPhone 29.97 fps in 1/600 s ticks:
/// most frames 20 ticks, some 21). A single run when `mean` is whole.
pub fn stts_for_mean(mean: f64) -> Vec<(u32, u32)> {
    let base = mean.floor().max(1.0) as u32;
    let frac = mean - base as f64;
    if frac < 1e-6 {
        return vec![(2, base)];
    }
    let mut best = (1u32, 0u32, f64::MAX);
    for n in 2..=2000u32 {
        let k = (frac * n as f64).round() as u32;
        if k == 0 || k >= n {
            continue;
        }
        let err = ((base as f64 * n as f64 + k as f64) / n as f64 - mean).abs();
        if err < best.2 - 1e-12 {
            best = (n, k, err);
        }
        if err < 1e-7 {
            break;
        }
    }
    let (n, k, _) = best;
    if n <= 1 {
        return vec![(2, base)];
    }
    // The parser leaves out a last run of one sample (a short last frame): keep both runs
    // at two or more.
    let m = if k == 1 || n - k == 1 { 2 } else { 1 };
    vec![((n - k) * m, base), (k * m, base + 1)]
}

/// Replaces every `stts` in a stripped `moov` with runs that keep the source track's mean
/// sample duration, and drops `udta`, `meta` and `uuid` boxes at every level.
fn finish_strip(
    moov: &mut Atom,
    means: &[(usize, f64)],
    layouts: &[Option<Vec<Atom>>],
) -> Result<(), String> {
    moov.children_mut()
        .retain(|a| !matches!(&a.kind.0, b"udta" | b"meta" | b"uuid"));
    let mut trak_i = 0usize;
    for child in moov.children_mut().iter_mut() {
        if child.kind.0 != *b"trak" {
            continue;
        }
        if let Some((_, mean)) = means.iter().find(|m| m.0 == trak_i) {
            if let Some(stbl) = child.find_mut(&[b"mdia", b"minf", b"stbl"]) {
                for a in stbl.children_mut().iter_mut() {
                    if a.kind.0 == *b"stts" && *mean > 0.0 {
                        *a = tables::build_stts(&stts_for_mean(*mean));
                    }
                }
                if let Some(Some(tabs)) = layouts.get(trak_i) {
                    stbl.children_mut().retain(|a| {
                        !matches!(&a.kind.0, b"stsc" | b"stsz" | b"stco" | b"co64" | b"stss")
                    });
                    stbl.children_mut().extend(tabs.iter().cloned());
                }
            }
        }
        trak_i += 1;
    }
    // Timed metadata tracks (Apple `mebx`) carry setup data such as the OS build, and the
    // scan leaves them unassigned without a layout: leave them out.
    moov.children_mut().retain(|t| {
        t.kind.0 != *b"trak"
            || t.find(&[b"mdia", b"minf", b"stbl", b"stsd"])
                .and_then(Atom::payload)
                .is_none_or(|p| p.get(12..16) != Some(b"mebx"))
    });
    Ok(())
}

/// Video samples whose layout a profile keeps.
const LAYOUT_VIDEO_SAMPLES: usize = 120;

/// The start of each track's real sample table (offsets, sizes, chunks, keyframes), up to
/// the end of the first [`LAYOUT_VIDEO_SAMPLES`] video samples. The scanner learns the
/// camera's chunk layout from it (which track follows which, chunk sizes, gaps). It holds
/// positions and sizes only, no media.
fn layout_tables(r: &Reference) -> Vec<Option<Vec<Atom>>> {
    let Some(v) = r.video_track() else {
        return vec![None; r.tracks.len()];
    };
    let Ok(vlocs) = r.sample_locations(v) else {
        return vec![None; r.tracks.len()];
    };
    let Some(&(o, s)) = vlocs.get(LAYOUT_VIDEO_SAMPLES.min(vlocs.len()).saturating_sub(1)) else {
        return vec![None; r.tracks.len()];
    };
    let cut = o + s as u64;
    r.tracks
        .iter()
        .map(|t| {
            let locs = r.sample_locations(t).ok()?;
            let keep: Vec<(u64, u32)> = locs.into_iter().filter(|l| l.0 < cut).collect();
            if keep.is_empty() {
                return None;
            }
            let mut chunks: Vec<u64> = Vec::new();
            let mut counts: Vec<u32> = Vec::new();
            let mut end = u64::MAX;
            for &(off, size) in &keep {
                if off == end {
                    *counts.last_mut().unwrap() += 1;
                } else {
                    chunks.push(off);
                    counts.push(1);
                }
                end = off + size as u64;
            }
            let n = keep.len() as u32;
            let mut out = vec![
                tables::build_stsc(&counts),
                if t.fixed_sample_size > 0 {
                    tables::build_stsz_fixed(t.fixed_sample_size, n)
                } else {
                    tables::build_stsz(&keep.iter().map(|l| l.1).collect::<Vec<_>>())
                },
                tables::build_co64(&chunks),
            ];
            let stss = r
                .trak(t)
                .find(&[b"mdia", b"minf", b"stbl", b"stss"])
                .and_then(Atom::payload)
                .and_then(|p| tables::parse_stss(p).ok());
            if let Some(sync) = stss {
                out.push(tables::build_stss(
                    &sync.into_iter().filter(|&k| k <= n).collect::<Vec<_>>(),
                ));
            }
            Some(out)
        })
        .collect()
}

/// The frame length of the standard rate closest to a clip's most common frame length, within 5 %.
fn nominal_delta(timescale: u32, sample_delta: u32) -> Option<f64> {
    let fps = timescale as f64 / sample_delta.max(1) as f64;
    [24.0, 25.0, 30.0, 50.0, 60.0, 120.0, 240.0]
        .into_iter()
        .min_by(|a, b| (a / fps - 1.0).abs().total_cmp(&(b / fps - 1.0).abs()))
        .filter(|r| (r / fps - 1.0).abs() <= 0.05)
        .map(|r| timescale as f64 / r)
}

/// Builds a profile from one healthy camera original. `make` and `model` are labels for
/// listings (product names, never owner data).
pub fn harvest(path: &Path, make: &str, model: &str) -> Result<GeneralProfile, String> {
    let r = Reference::open(path).map_err(|e| e.to_string())?;
    let v = r.video_track().ok_or("no video track")?.clone();
    let (mut moov, _) = crate::profile::strip_moov(&r.moov)?;
    // Frames of varying length: this clip's mean says nothing about the next recording. Keep the
    // rate the camera aims at.
    let varies = crate::pipeline::generic::reference_varies(&v);
    let aim = nominal_delta(v.timescale, v.sample_delta).filter(|_| varies);
    let delta = aim.unwrap_or(v.mean_delta);
    let means: Vec<(usize, f64)> = r
        .tracks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let video = t.kind == TrackKind::Video;
            (
                i,
                if video {
                    aim.unwrap_or(t.mean_delta)
                } else {
                    t.mean_delta
                },
            )
        })
        .collect();
    let layouts = layout_tables(&r);
    finish_strip(&mut moov, &means, &layouts)?;
    Ok(label(
        &r,
        &v,
        &moov,
        [make, model],
        v.timescale as f64 / delta.max(1e-9),
        varies && aim.is_some(),
    ))
}

/// A profile from its parts: `r` gives the tracks, `v` the picture track, `moov` the stripped index.
pub(crate) fn label(
    r: &Reference,
    v: &RefTrack,
    moov: &Atom,
    [make, model]: [&str; 2],
    fps: f64,
    varies: bool,
) -> GeneralProfile {
    let audio = r
        .tracks
        .iter()
        .filter(|t| matches!(t.kind, TrackKind::CompressedAudio | TrackKind::PcmAudio))
        .map(|t| {
            let a = t.audio.as_ref();
            format!(
                "{} {}ch {}",
                t.codec,
                a.map_or(0, |a| a.channels),
                a.map_or(0, |a| a.sample_rate)
            )
        })
        .collect::<Vec<_>>()
        .join(" + ");
    let (w, h) = v
        .video
        .as_ref()
        .map_or((0, 0), |f| (f.width as u32, f.height as u32));
    let slug = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let audio_slug = r
        .tracks
        .iter()
        .find(|t| matches!(t.kind, TrackKind::CompressedAudio | TrackKind::PcmAudio))
        .map_or("noaudio".to_string(), |t| {
            format!(
                "{}{}",
                slug(&t.codec.to_string()),
                t.audio.as_ref().map_or(0, |a| a.channels)
            )
        });
    let id = format!(
        "{}-{}-{}-{}x{}-{}-{}",
        slug(make),
        slug(model),
        slug(&v.codec.to_string()),
        w,
        h,
        crate::layout::fps_text(fps).replace('.', "_"),
        audio_slug
    );
    GeneralProfile {
        id,
        make: make.to_string(),
        model: model.to_string(),
        codec: v.codec.to_string(),
        width: w,
        height: h,
        fps: (fps * 1000.0).round() / 1000.0,
        audio,
        mean_frame_bytes: v.mean_sample_size.round(),
        ftyp: to_hex(&r.ftyp),
        moov: to_hex(&moov.to_bytes()),
        sources: 1,
        varies,
    }
}

/// Adds `p` to the bank, or counts one more source when the same bytes are there. Returns the id it has
/// there.
pub fn merge(into: &mut Vec<GeneralProfile>, p: GeneralProfile) -> String {
    if let Some(e) = into
        .iter_mut()
        .find(|e| e.moov == p.moov && e.ftyp == p.ftyp)
    {
        e.sources += 1;
        return e.id.clone();
    }
    let mut p = p;
    let base = p.id.clone();
    let mut n = 2;
    while into.iter().any(|e| e.id == p.id) {
        p.id = format!("{base}-{n}");
        n += 1;
    }
    let id = p.id.clone();
    into.push(p);
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Found by fuzzing (`fuzz/fuzz_targets/saved_files.rs`): a character of two bytes in a
    /// profile's hex text was cut in half, and the program stopped.
    #[test]
    fn text_that_is_not_hex_is_an_error() {
        assert!(from_hex("a\u{51a}b").is_err());
        assert!(from_hex("zz").is_err());
        assert_eq!(from_hex("00ff"), Ok(vec![0, 255]));
    }

    /// Found by fuzzing: a codec name under four characters stopped the program.
    #[test]
    fn a_short_codec_name_is_not_a_crash() {
        let mut p = serde_json::to_value(&bank()[0]).unwrap();
        for codec in ["", "a", "\u{51a}", "avc1x"] {
            p["codec"] = codec.into();
            let p: GeneralProfile = serde_json::from_value(p.clone()).unwrap();
            assert!(!p.plain().is_empty());
        }
    }

    #[test]
    fn a_varying_phone_keeps_the_rate_it_aims_at() {
        assert_eq!(nominal_delta(90_000, 2998), Some(3000.0));
        assert_eq!(nominal_delta(90_000, 3003), Some(3000.0));
        assert_eq!(nominal_delta(90_000, 1502), Some(1500.0));
        assert_eq!(
            nominal_delta(90_000, 2400),
            None,
            "37.5 is no standard rate"
        );
    }

    #[test]
    fn stts_runs_keep_the_mean() {
        for mean in [20.0, 20.02, 1001.0, 20.0333, 512.5, 3003.0] {
            let runs = stts_for_mean(mean);
            let n: u64 = runs.iter().map(|r| r.0 as u64).sum();
            let t: u64 = runs.iter().map(|r| r.0 as u64 * r.1 as u64).sum();
            assert!(
                (t as f64 / n as f64 - mean).abs() < 1e-4,
                "{mean} -> {runs:?}"
            );
            assert!(runs.iter().all(|r| r.0 >= 2), "{runs:?}");
        }
    }

    #[test]
    fn embedded_bank_parses_and_holds_no_personal_boxes() {
        assert!(bank().len() > 50, "bank has {} profiles", bank().len());
        for p in bank() {
            let r = p.to_reference().unwrap_or_else(|e| panic!("{}: {e}", p.id));
            assert!(r.video_track().is_some(), "{}", p.id);
            for c in r.moov.children() {
                assert!(
                    !matches!(&c.kind.0, b"udta" | b"meta" | b"uuid"),
                    "{} keeps {}",
                    p.id,
                    c.kind
                );
            }
            // No location strings anywhere in the profile.
            let moov = from_hex(&p.moov).unwrap();
            for needle in [&b"\xa9xyz"[..], b"loci", b"\xa9day"] {
                assert!(
                    !moov.windows(needle.len()).any(|w| w == needle),
                    "{} holds {:?}",
                    p.id,
                    String::from_utf8_lossy(needle)
                );
            }
        }
    }
}
