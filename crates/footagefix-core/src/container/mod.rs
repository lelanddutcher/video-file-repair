//! Containers other than MP4 and MOV: reading what is left of a damaged one and writing its
//! streams into a new file.
//!
//! An MP4 without its index has to be searched for frames ([`crate::scan`]). The containers
//! here are different: they were made to be written as a recording goes on, so each packet says
//! which stream it belongs to and, mostly, when it plays. A damaged file still holds most of
//! that. The repair reads the packets it can trust, puts the pictures and the sound back
//! together, and writes them into an MP4 or MOV with a new index. Nothing is encoded again.
//!
//! | Module | Holds |
//! |---|---|
//! | [`video`] | Cutting H.264, HEVC and MPEG-2 streams into pictures. |
//! | [`audio`] | Cutting AAC, AC-3 and MPEG sound into frames; silent frames. |
//! | [`entries`] | MP4/MOV sample entries for streams that came without them. |
//! | [`build`] | The timeline (what plays when, what is lost) and the output file. |
//! | [`check`] | Asking a decoder which frames are damaged. |
//! | [`ts`] | MPEG transport streams: AVCHD, HDV, `.ts`. |
//! | [`mkv`] | Matroska and WebM: OBS, screen recorders, browsers. |
//! | [`avi`] | AVI: older cameras, capture cards, dash cameras. |
//! | [`codecs`] | The codecs Matroska and AVI name, and their place in an MP4 or MOV. |
//! | [`mxf`] | MXF: XDCAM, XAVC, XF-AVC, P2, Avid, ProRes recorders. |
//! | [`avci`] | The settings of AVC-Intra streams that leave them out. |
//! | [`intra`] | Pictures that stand alone: DNxHD, DNxHR, ProRes, DV. |
//! | `lost` | Streams of a Matroska or AVI file whose description at the start is gone. |
//!
//! [`examine`] looks at a file for the diagnosis; [`rebuild`] writes the new file.

pub mod audio;
pub mod avci;
pub mod avi;
pub mod build;
pub mod check;
pub mod codecs;
pub mod entries;
pub mod intra;
mod lost;
pub mod mkv;
pub mod mxf;
pub mod ts;
pub mod video;

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Serialize;

use crate::diagnose::{Container, VideoFacts};
use crate::error::{Error, Result};
use crate::fourcc::FourCC;
use crate::pipeline::{Loss, LossKind};
use crate::read_at::{FileSource, ReadAt};

use build::{Builder, Built, PictureTrack, SoundKind};

/// A borrowed source of any type, usable where one shared type is asked for.
pub struct ByRef<'a, R: ?Sized>(pub &'a R);

impl<R: ReadAt + ?Sized> ReadAt for ByRef<'_, R> {
    fn size(&self) -> u64 {
        self.0.size()
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        self.0.read_at(buf, offset)
    }

    fn sequential_hint(&self, sequential: bool) {
        self.0.sequential_hint(sequential)
    }
}

pub(crate) use lost::may_be_aac;

/// What is wrong with a file, worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// Recorded data is missing or overwritten inside the file.
    DamagedData,
    /// The tables that say what is where are missing or wrong.
    DamagedIndex,
    /// The recording was never finished: its index was not written.
    Unfinished,
    /// The file ends too early.
    CutOff,
}

/// What [`examine`] found.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Facts {
    pub video: Option<VideoFacts>,
    pub audio: Vec<String>,
    /// What is wrong, worst first, each with a sentence. Empty when nothing was found.
    pub problems: Vec<(Problem, String)>,
    /// FootageFix can write the picture into a new file.
    pub repairable: bool,
    /// Why not, when it cannot.
    pub obstacle: Option<String>,
    /// The start of the file, with the description of its streams, is gone. When the file is not
    /// [`Facts::repairable`] either, a healthy file from the same program gives what is missing.
    pub lost_settings: bool,
    /// The new file is a MOV, not an MP4.
    pub quicktime: bool,
    /// The whole file was read, not only parts.
    pub complete: bool,
    pub notes: Vec<String>,
}

/// What is wrong with a file whose streams are not described any more.
const LOST_START: &str = "Its start is empty or overwritten. The list of its streams, with the \
     decoder settings, was there.";
/// Why such a file cannot be repaired alone.
const NEEDS_CLIP: &str = "the decoder settings of the picture were only at the lost start";

impl Facts {
    /// Only a healthy file from the same program is missing for a repair.
    pub fn needs_clip(&self) -> bool {
        self.lost_settings && !self.repairable
    }

    fn problem(&mut self, p: Problem, message: impl Into<String>) {
        self.problems.push((p, message.into()));
        self.problems.sort_by_key(|p| p.0);
    }
}

/// How long [`examine`] may read.
const EXAMINE_LIMIT: Duration = Duration::from_secs(8);

/// True for the containers this module repairs.
pub fn handles(c: Container) -> bool {
    matches!(
        c,
        Container::MpegTs | Container::Mxf | Container::Matroska | Container::WebM | Container::Avi
    )
}

/// Looks at a file without writing anything. `None` for containers this module does not read.
pub fn examine(src: &(dyn ReadAt + Sync), c: Container) -> Option<Facts> {
    match c {
        Container::MpegTs => ts::examine(src, EXAMINE_LIMIT).ok(),
        Container::Mxf => mxf::examine(src, EXAMINE_LIMIT).ok(),
        Container::Matroska | Container::WebM => mkv::examine(src, EXAMINE_LIMIT).ok(),
        Container::Avi => avi::examine(src, EXAMINE_LIMIT).ok(),
        _ => None,
    }
}

/// Whether the new file is a MOV.
pub fn writes_quicktime(src: &(dyn ReadAt + Sync), c: Container) -> Option<bool> {
    match c {
        Container::MpegTs => ts::probe(src).ok().map(|p| p.quicktime()),
        Container::Mxf => Some(mxf::quicktime()),
        Container::Matroska | Container::WebM => mkv::quicktime(src),
        Container::Avi => avi::quicktime(src),
        _ => None,
    }
}

/// The first bytes of a file.
struct Beginning<'a>(&'a (dyn ReadAt + Sync), u64);

impl ReadAt for Beginning<'_> {
    fn size(&self) -> u64 {
        self.0.size().min(self.1)
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let n = (self.size().saturating_sub(offset)).min(buf.len() as u64);
        self.0.read_at(&mut buf[..n as usize], offset)
    }
}

/// Finds a container whose first bytes are damaged, so that its usual signature is gone.
pub fn find_inside(src: &(dyn ReadAt + Sync)) -> Option<Container> {
    // The search for a packet has no end of its own.
    if ts::find(&Beginning(src, 65 << 20)) {
        Some(Container::MpegTs)
    } else if mxf::find(src) {
        Some(Container::Mxf)
    } else if mkv::find(src) {
        Some(Container::Matroska)
    } else if avi::find(src) {
        Some(Container::Avi)
    } else {
        None
    }
}

/// Whether the healthy file at `clip` says how to decode `src`, a file whose description of its
/// streams is gone ([`Facts::lost_settings`]).
pub fn clip_fits(src: &(dyn ReadAt + Sync), c: Container, clip: &Path) -> bool {
    let Ok(clip) = FileSource::open(clip) else {
        return false;
    };
    match c {
        Container::Matroska | Container::WebM => mkv::fits(src, &clip),
        Container::Avi => avi::fits(src, &clip),
        _ => return false,
    }
    .unwrap_or(false)
}

/// A finished new file.
#[derive(Clone, Debug, Default)]
pub struct Rebuilt {
    pub built: Built,
    pub quicktime: bool,
    /// Bytes of the input that were no part of any packet.
    pub unread_bytes: u64,
}

/// What [`rebuild`] needs besides the file.
pub struct Job<'a> {
    /// The date of the new file, in seconds since 1904.
    pub time: u64,
    /// Decode the new file with ffmpeg and leave out what does not decode.
    pub check: bool,
    /// A healthy file from the same program, for a file whose description of its streams is gone.
    pub clip: Option<&'a (dyn ReadAt + Sync)>,
    pub progress: &'a mut dyn FnMut(&'static str, u64, u64),
    pub cancel: &'a AtomicBool,
}

/// Reads what is left of `src` and writes it into a new MP4 or MOV at `out`.
pub fn rebuild(
    src: &(dyn ReadAt + Sync),
    c: Container,
    out: &Path,
    job: &mut Job,
) -> Result<Rebuilt> {
    match c {
        Container::MpegTs => ts::rebuild(src, out, job),
        Container::Mxf => mxf::rebuild(src, out, job),
        Container::Matroska | Container::WebM => mkv::rebuild(src, out, job),
        Container::Avi => avi::rebuild(src, out, job),
        c => Err(Error::Unsupported(format!(
            "FootageFix does not read {} files yet",
            c.describe()
        ))),
    }
}

/// The picture track of a stream a [`video::Splitter`] has read.
fn picture_track(v: &video::Splitter, quicktime: bool) -> Result<PictureTrack> {
    let i = v.info();
    if i.width == 0 || i.height == 0 {
        return Err(Error::Unsupported(
            "The settings a decoder needs (picture size, coding tools) are nowhere in the file."
                .into(),
        ));
    }
    let entry = match (v.codec(), v.config()) {
        (video::Codec::Mpeg2, _) if quicktime => entries::picture(
            entries::mpeg2_type(
                i.width,
                i.height,
                i.fps.unwrap_or(0.0),
                i.interlaced,
                i.chroma,
            ),
            i.width,
            i.height,
            &[],
            i.sar,
        ),
        (video::Codec::Mpeg2, _) => entries::picture(
            FourCC::new(b"mp4v"),
            i.width,
            i.height,
            &[entries::esds(
                if i.chroma == 2 { 0x65 } else { 0x61 },
                4,
                0,
                v.sequence_header(),
            )],
            i.sar,
        ),
        (_, Some((kind, config))) => entries::picture(kind, i.width, i.height, &[config], i.sar),
        (_, None) => {
            return Err(Error::Unsupported(
                "The settings a decoder needs (parameter sets) are nowhere in the file.".into(),
            ));
        }
    };
    let shown = match i.sar {
        Some((h, v)) if v > 0 => (i.width as u64 * h as u64 / v as u64) as u32,
        _ => i.width,
    };
    Ok(PictureTrack {
        entry,
        width: shown,
        height: i.height,
        fps: i.fps,
    })
}

/// How many times the new file is decoded, its damaged places left out, and written again.
const ROUNDS: usize = 6;
/// No new round starts after this long.
const ROUNDS_LIMIT: Duration = Duration::from_secs(600);

/// Writes the index, decodes the result, and leaves out what still does not decode: damage
/// inside a packet leaves no other sign. Files over [`crate::ffmpeg::FULL_DECODE_LIMIT`] are
/// not checked this way.
fn finish(out: &mut Builder, track: &PictureTrack, path: &Path, job: &mut Job) -> Result<Built> {
    use crate::ffmpeg;
    use std::sync::atomic::Ordering;
    let mut built = out.finish(track, job.time)?;
    let small = || std::fs::metadata(path).is_ok_and(|m| m.len() <= ffmpeg::FULL_DECODE_LIMIT);
    if !job.check || !small() {
        return Ok(built);
    }
    let started = std::time::Instant::now();
    let mut left_out = 0;
    for _ in 0..ROUNDS {
        if started.elapsed() > ROUNDS_LIMIT {
            break;
        }
        (job.progress)("checking", 0, 1);
        let damaged = ffmpeg::decode_check_until(path, built.seconds, true, Some(job.cancel))
            .is_some_and(|c| c.damage > 0);
        if job.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if !damaged {
            break;
        }
        let errors = check::errors(path, "0:v:0", job.cancel);
        let mut n = out.leave_out_pictures(&errors, track.fps);
        for i in 0..out.sound_tracks() {
            let errors = check::errors(path, &format!("0:a:{i}"), job.cancel);
            n += out.leave_out_sound(i, &errors, track.fps);
        }
        if n == 0 {
            break;
        }
        left_out += n;
        built = out.finish(track, job.time)?;
    }
    if left_out > 0 {
        built.notes.push(format!(
            "A test decode found damage that the file itself does not show; {left_out} frame(s) \
             and what builds on them were left out."
        ));
    }
    Ok(built)
}

/// The loss of the first `bytes` of a file of `size` bytes, whose rest holds `seconds`. Its
/// length is a guess from the data rate; it is added to `seconds`.
fn lost_start(bytes: u64, size: u64, seconds: &mut f64) -> Loss {
    let s = *seconds * bytes as f64 / size.saturating_sub(bytes).max(1) as f64;
    *seconds += s;
    Loss::new(
        Some(s),
        format!(
            "The first {:.1} MB of the file hold no readable data: about {} at the start, by the \
             file's data rate, is missing.",
            bytes as f64 / 1e6,
            crate::pipeline::score::clock(s)
        ),
    )
    .kind(LossKind::Damaged)
}

/// The loss before the first packet, which plays `begins` seconds into the recording. A program that
/// does not count from 0 cannot have lost more than the `bytes` before it held.
fn lost_seconds(begins: f64, bytes: u64, size: u64, built: &mut Built) -> Option<Loss> {
    let rate = size.saturating_sub(bytes).max(1) as f64 / built.expected_seconds.max(0.1);
    if !(0.0..5.0 + 5.0 * bytes as f64 / rate).contains(&begins) {
        return Some(lost_start(bytes, size, &mut built.expected_seconds));
    }
    // The first picture is there: only the description was lost.
    if begins < 1e-4 {
        return None;
    }
    built.expected_seconds += begins;
    let message = format!(
        "The first {} are lost: the start of the file is empty or overwritten.",
        crate::pipeline::score::clock(begins)
    );
    Some(
        Loss::new(Some(begins), message)
            .kind(LossKind::Damaged)
            .with_span(0.0, begins),
    )
}

/// The loss of a stream FootageFix cannot write.
fn left_out(what: &str) -> Loss {
    Loss::new(
        None,
        format!("The {what} was left out: FootageFix cannot write that format into the new file."),
    )
    .kind(LossKind::Track)
}

/// Facts for the diagnosis from what a splitter learned.
fn video_facts(codec: video::Codec, i: &video::VideoInfo) -> VideoFacts {
    VideoFacts {
        codec: match codec {
            video::Codec::Avc => "H.264",
            video::Codec::Hevc => "HEVC",
            video::Codec::Mpeg2 => "MPEG-2",
        }
        .into(),
        width: i.width,
        height: i.height,
        fps: i.fps,
        chroma: (i.width > 0).then(|| crate::diagnose::probe::chroma_text(i.chroma)),
        bit_depth: (i.width > 0).then_some(i.bit_depth),
        in_band_parameter_sets: Some(i.width > 0),
        ..Default::default()
    }
}

/// "AC-3, 2 ch, 48000 Hz".
fn sound_text(f: &audio::Format) -> String {
    let name = match f.codec {
        audio::Codec::Aac => "AAC".to_string(),
        audio::Codec::Ac3 => "AC-3".into(),
        audio::Codec::Eac3 => "E-AC-3".into(),
        audio::Codec::Mpeg(l) => format!(
            "MPEG audio layer {}",
            ["I", "II", "III"][(l.clamp(1, 3) - 1) as usize]
        ),
    };
    format!("{name}, {} ch, {} Hz", f.channels, f.rate)
}

fn compressed_sound(f: &audio::Format, quicktime: bool) -> SoundKind {
    SoundKind::of(f, quicktime)
}
