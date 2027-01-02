//! Diagnosis: what a file is, what is wrong with it, and what can be done.
//!
//! [`diagnose`] reads a file without changing it and answers in plain words: "This is a
//! Canon EOS R5 Mark II recording that was cut off. The video is still in the file." It is the
//! first step of the repair pipeline ([`crate::pipeline`]) and the whole of `footagefix diagnose`.
//!
//! It is fast on any size: it reads the first 4 MiB, the last 1 MiB, the top-level box headers,
//! the index (`moov`) when there is one, and a few small probes. It never walks the whole file.

mod behind;
pub mod datacheck;
pub mod device;
mod empty;
mod inside;
pub mod private;
pub(crate) mod probe;
pub mod unfinished;

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Serialize;

pub use probe::{PayloadProbe, codec_name, find_frames};

use crate::error::{Error, Result};
use crate::fourcc::FourCC;
use crate::layout::{self, DatLayout};
use crate::mp4::atom::Atom;
use crate::read_at::{FileSource, ReadAt};
use crate::repi;

/// Bytes read from the start of the file.
const HEAD: u64 = 4 << 20;
/// How far behind a blanked start the first readable frame is searched.
const FURTHER: u64 = 32 << 20;
/// Bytes read from the end of the file.
const TAIL: u64 = 1 << 20;
/// `repi` groups sampled for the Canon estimate.
const CANON_SAMPLE_GROUPS: usize = 96;

/// The kind of file, from its structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Container {
    /// ISO MP4 (`ftyp` with an ISO brand).
    Mp4,
    /// QuickTime MOV (`ftyp` brand `qt  `, or no `ftyp`).
    Mov,
    /// MP4 made of fragments (`moof` boxes): screen recorders, some phones and action cams.
    FragmentedMp4,
    /// Canon unfinished recording: a size-0 `mdat` with `repi` groups.
    CanonDat,
    Mxf,
    Avi,
    MpegTs,
    MpegPs,
    Matroska,
    WebM,
    /// Windows Media (`.wmv`, `.asf`).
    Asf,
    /// Flash video (`.flv`).
    Flv,
    /// Ogg (`.ogv`, `.ogg`).
    Ogg,
    R3d,
    RawH264,
    RawHevc,
    /// Media data with no file header (zeroed or cut-off start, a carved piece).
    Headerless,
    /// A memory card or disk image, or a device.
    CardImage,
    /// A photo (JPEG, PNG, HEIF, RAW).
    Image,
    /// Zero bytes, or only zeros where data should be.
    Empty,
    Unknown,
}

impl Container {
    /// Plain name.
    pub fn describe(self) -> &'static str {
        match self {
            Container::Mp4 => "MP4 video",
            Container::Mov => "QuickTime (MOV) video",
            Container::FragmentedMp4 => "fragmented MP4 video",
            Container::CanonDat => "unfinished Canon recording (.DAT)",
            Container::Mxf => "MXF video",
            Container::Avi => "AVI video",
            Container::MpegTs => "MPEG transport stream",
            Container::MpegPs => "MPEG program stream",
            Container::Matroska => "Matroska (MKV) video",
            Container::WebM => "WebM video",
            Container::Asf => "Windows Media video (WMV)",
            Container::Flv => "Flash video (FLV)",
            Container::Ogg => "Ogg video",
            Container::R3d => "RED camera file (R3D)",
            Container::RawH264 => "raw H.264 video stream (no container)",
            Container::RawHevc => "raw HEVC video stream (no container)",
            Container::Headerless => "media data without a file header",
            Container::CardImage => "memory card or disk image",
            Container::Image => "photo",
            Container::Empty => "empty file",
            Container::Unknown => "unknown file",
        }
    }
}

/// One top-level box.
#[derive(Clone, Debug, Serialize)]
pub struct BoxFact {
    pub kind: FourCC,
    pub offset: u64,
    pub size: u64,
    /// The box ends inside the file.
    pub complete: bool,
}

/// The media data box.
#[derive(Clone, Debug, Serialize)]
pub struct MdatFact {
    pub offset: u64,
    pub header_len: u64,
    /// The size field is 0 ("to the end of the file"): the writer never went back to fill it.
    pub size_field_zero: bool,
    /// The size field is a placeholder (the box is followed by its data, not by another box).
    pub size_placeholder: bool,
    pub declared_payload: u64,
    pub payload_in_file: u64,
}

/// State of the index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MoovState {
    Present,
    #[default]
    Absent,
    /// The file ends inside the `moov`.
    Truncated,
    /// The `moov` is there but cannot be read.
    Damaged,
}

/// One track listed in the index.
#[derive(Clone, Debug, Serialize)]
pub struct TrackFact {
    pub track_id: u32,
    pub handler: FourCC,
    pub codec: FourCC,
    pub samples: u64,
    /// Samples whose bytes are inside the file.
    pub samples_in_file: u64,
    pub seconds: f64,
    pub seconds_in_file: f64,
    pub timescale: u32,
    /// Most common sample duration in `timescale` ticks.
    pub sample_duration: Option<u32>,
    /// `stco` (32-bit) or `co64` (64-bit).
    pub offset_box: FourCC,
    /// "AAC, 2 ch, 48000 Hz" for sound tracks.
    pub audio: Option<String>,
    /// Sound tracks: channels in the sample entry.
    pub channels: Option<u16>,
    /// Sound tracks: samples per second in the sample entry.
    pub sample_rate: Option<u32>,
}

/// What the MP4/MOV box tree shows.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Mp4Facts {
    pub major_brand: Option<FourCC>,
    pub compatible_brands: Vec<FourCC>,
    /// The first boxes (at most 24).
    pub boxes: Vec<BoxFact>,
    pub box_count: u64,
    /// The last box claims more bytes than the file has.
    pub ends_inside_box: bool,
    /// Bytes after the last box.
    pub trailing_bytes: u64,
    pub mdat: Option<MdatFact>,
    pub moov: MoovState,
    pub moov_error: Option<String>,
    pub moov_offset: Option<u64>,
    pub moov_after_mdat: bool,
    pub fragmented: bool,
    pub fragments: u64,
    pub last_fragment_complete: bool,
    pub tracks: Vec<TrackFact>,
    /// `stco`, `co64` or `mixed`.
    pub chunk_offsets: Option<String>,
    /// 32-bit offsets wrapped around 4 GiB.
    pub offsets_wrapped: bool,
    /// Samples the index lists beyond the end of the file.
    pub samples_past_end: u64,
    /// Tracks other than video that could not be read (`soun: no stsz`). Players skip them.
    pub skipped_tracks: Vec<String>,
    /// Encoder or writer string (`©too`).
    pub writer: Option<String>,
    /// What the data the index points to looks like (complete index only).
    pub data_check: Option<datacheck::DataCheck>,
    /// Stretches of video, `[from, to]` in seconds, whose fragment header is gone.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lost_fragments: Vec<[f64; 2]>,
    /// The start of the file is gone (zeros or other data), and the index or the fragments behind it
    /// were found. The zero bytes there; 0 when other data stands in their place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lost_start: Option<u64>,
}

/// What the Canon recovery index shows (sampled, not walked to the end).
#[derive(Clone, Debug, Serialize)]
pub struct CanonFacts {
    /// Offset of the first `repi` group.
    pub payload_start: u64,
    pub groups_sampled: usize,
    /// The sample reached the end of the file (counts below are exact).
    pub walked_to_end: bool,
    pub recording: Option<String>,
    pub body_code: Option<String>,
    /// `CAEP` or `XFVC`.
    pub brand: Option<String>,
    pub fps: Option<f64>,
    /// Bytes per second of recording, from the sampled groups.
    pub byte_rate: Option<f64>,
    /// Streams in the first interval, for example `tmcd tdmt lpcm lpcm lpcm lpcm vide`.
    pub pattern: Vec<FourCC>,
    #[serde(skip)]
    pub layout: Option<DatLayout>,
}

/// A vendor signature.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VendorHit {
    pub vendor: String,
    pub evidence: String,
}

/// Video stream facts.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct VideoFacts {
    /// `HEVC`, `H.264`, `Apple ProRes`, ...
    pub codec: String,
    pub profile: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f64>,
    pub chroma: Option<String>,
    pub bit_depth: Option<u32>,
    /// Bytes in each NAL length prefix.
    pub nal_length_size: Option<u8>,
    /// VPS/SPS/PPS are repeated inside the stream (a repair needs no reference for them).
    pub in_band_parameter_sets: Option<bool>,
}

impl VideoFacts {
    /// "HEVC Main 10, 3840x2160 4:2:2 10-bit, 59.94 fps".
    pub fn describe(&self) -> String {
        let mut s = self.codec.clone();
        if let Some(p) = &self.profile {
            s.push(' ');
            s.push_str(p);
        }
        if self.width > 0 {
            s.push_str(&format!(", {}x{}", self.width, self.height));
        }
        if let Some(c) = &self.chroma {
            s.push_str(&format!(" {c}"));
        }
        if let Some(b) = self.bit_depth {
            s.push_str(&format!(" {b}-bit"));
        }
        if let Some(f) = self.fps {
            s.push_str(&format!(", {} fps", layout::fps_text(f)));
        }
        s
    }

    /// True for 10-bit (or deeper) 4:2:2 HEVC, which many computers cannot decode in hardware.
    pub fn is_hevc_422_10bit(&self) -> bool {
        self.codec == "HEVC"
            && self.chroma.as_deref() == Some("4:2:2")
            && self.bit_depth.is_some_and(|b| b >= 10)
    }
}

/// Can this computer decode the file?
#[derive(Clone, Debug, Default, Serialize)]
pub struct DecodeSupport {
    pub ffmpeg_found: bool,
    /// ffmpeg decoded the first video frame (only checked when the index is healthy).
    /// `None` when the check did not run or could not tell: then it says nothing about the
    /// file.
    pub first_frame_decodes: Option<bool>,
    pub decode_error: Option<String>,
    /// Why the first-frame check could not tell ("no decoder for vp9 in this ffmpeg").
    pub unchecked: Option<String>,
    /// The "VLC and similar players" check (`playability::vlc`): streams, then a decode of
    /// the first second and the last two seconds. Runs for every video container.
    pub vlc: Option<crate::playability::FamilyResult>,
    /// The streams ffprobe found.
    pub streams: Option<crate::playability::vlc::Streams>,
    /// Video frames the last-seconds decode put out (`None`: it did not run or could not
    /// tell). More than zero means the last pictures play.
    pub last_frames: Option<u64>,
    /// The Apple checks (`playability::apple`), macOS only: AVFoundation as any app gets it,
    /// and with the professional readers and decoders.
    pub apple: Option<crate::playability::FamilyResult>,
    pub apple_pro: Option<crate::playability::FamilyResult>,
    /// The Windows check (`playability::media_foundation`), Windows only.
    pub windows_media: Option<crate::playability::FamilyResult>,
    /// Why this computer may not play the video smoothly (no hardware decoder, large picture,
    /// high rate). From properties only, never from a timed decode.
    pub hardware_note: Option<String>,
    /// This computer has no hardware decoder for this video at its size and rate.
    pub hardware_unlikely: bool,
    /// What playing the file from start to end showed ([`play_through`]). `None`: not done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whole_file: Option<WholeFile>,
}

/// A decode of a file that looked healthy, to find damage between its first and last seconds.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WholeFile {
    pub coverage: crate::ffmpeg::DecodeCoverage,
    /// Places where the decoder reported damage, `[from, to]` in seconds.
    pub damaged: Vec<(f64, f64)>,
    /// Decoders of this codec show some damaged pictures without a message.
    pub hides_damage: bool,
    /// Why the check could not tell.
    pub unchecked: Option<String>,
}

impl WholeFile {
    /// True when the check rules out damage as far as a decoder can.
    pub fn proves_healthy(&self) -> bool {
        self.damaged.is_empty()
            && self.unchecked.is_none()
            && !self.hides_damage
            && self.coverage == crate::ffmpeg::DecodeCoverage::Full
    }

    /// What the check leaves open, for the report. `None` when it leaves nothing open.
    pub fn sentence(&self) -> Option<String> {
        if self.unchecked.is_some() {
            Some(
                "FootageFix could not play the file from start to end here, so damage in the \
                 middle would not show. Watch it before you delete another copy."
                    .into(),
            )
        } else if self.coverage != crate::ffmpeg::DecodeCoverage::Full {
            Some(
                "The file is large, so only parts of it were played. Watch it before you delete \
                 another copy."
                    .into(),
            )
        } else if self.hides_damage {
            Some(
                "It played from start to end without an error, but decoders do not report every \
                 broken picture in HEVC video. Watch it before you delete another copy."
                    .into(),
            )
        } else {
            None
        }
    }
}

/// How long the recording should be when fully recovered.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Estimate {
    pub seconds: f64,
    pub frames: Option<u64>,
    /// Where the estimate comes from, in plain words.
    pub basis: String,
}

/// The kind of verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Healthy,
    /// Not broken, but this computer may not be able to play it.
    HealthyButHard,
    /// The index (`moov`) was never written or is cut off.
    MissingIndex,
    /// The file ends before the data its index lists.
    Truncated,
    /// The file plays to its end, but less than a second of it is missing there (a copy that
    /// stopped at the last block). A repair is still on offer.
    MinorFault,
    /// The index is there but wrong.
    DamagedIndex,
    /// The index is fine but the picture does not decode.
    DamagedData,
    Empty,
    NotAVideo,
    CardImage,
    /// A video FootageFix cannot repair yet.
    Unsupported,
}

/// The diagnosis in one sentence.
#[derive(Clone, Debug, Serialize)]
pub struct Verdict {
    pub kind: VerdictKind,
    pub message: String,
}

/// Advice the user can act on, for example an in-camera repair.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Advice {
    pub vendor: String,
    pub message: String,
    /// Do this before copying anything off the card.
    pub before_offload: bool,
}

/// Everything [`diagnose`] found.
#[derive(Clone, Debug, Serialize)]
pub struct Diagnosis {
    pub path: PathBuf,
    pub file_size: u64,
    pub extension: Option<String>,
    /// A browser's unfinished-download suffix (`part`, `crdownload`) after the real extension.
    pub download_suffix: Option<String>,
    pub container: Container,
    pub mp4: Option<Mp4Facts>,
    pub canon: Option<CanonFacts>,
    pub vendors: Vec<VendorHit>,
    pub camera: Option<String>,
    /// The device's maker and model, as far as the file says ([`device::identify`]).
    pub device: device::Device,
    pub video: Option<VideoFacts>,
    pub audio: Option<String>,
    /// What the payload bytes show when there is no index.
    pub payload: Option<PayloadProbe>,
    /// What a container other than MP4 and MOV holds, and what is wrong with it
    /// ([`crate::container::examine`]).
    pub contents: Option<crate::container::Facts>,
    pub decode: DecodeSupport,
    pub estimate: Option<Estimate>,
    /// A working copy that a camera left behind, when it is one of a known kind.
    pub unfinished: Option<unfinished::Unfinished>,
    /// Zero bytes at the end of the file (never written).
    pub tail_zero_bytes: u64,
    /// Zero bytes at the start of the file (a lost header).
    pub head_zero_bytes: u64,
    /// Where the media data starts, when there is no usable index.
    pub payload_offset: Option<u64>,
    /// Nothing was recorded into the file, for sure: it has no bytes, only zeros, or a short file
    /// header and only zeros after it ([`empty`]). Unknown data is not "nothing".
    #[serde(skip)]
    pub nothing_recorded: bool,
    pub verdict: Verdict,
    pub advice: Vec<Advice>,
    /// Filled by [`crate::pipeline::plan`]: which strategies apply and why.
    pub strategies: Vec<crate::pipeline::Planned>,
    pub notes: Vec<String>,
    /// Which player families play the file, and how that is known (`playability`). Today
    /// from the rule table only; the probes add measurements.
    pub playability: crate::playability::Playability,
    pub elapsed_ms: u64,
    /// The parsed index, for strategies.
    #[serde(skip)]
    pub moov: Option<Atom>,
    #[serde(skip)]
    pub ftyp: Option<Vec<u8>>,
}

/// Reads a `dref` box: does an entry name another file? Bit 0 of an entry's flags says "this file".
/// Some writers forget it and give an empty name, so there must be a name too.
fn names_another_file(dref: &[u8]) -> bool {
    let mut at = 8;
    while let Some(head) = dref.get(at..at + 12) {
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let end = at.saturating_add(size.max(12)).min(dref.len());
        if head[11] & 1 == 0 && dref[at + 12..end].iter().any(|&b| b != 0) {
            return true;
        }
        at = end;
    }
    false
}

impl Diagnosis {
    /// True when there is nothing to repair.
    pub fn is_healthy(&self) -> bool {
        matches!(
            self.verdict.kind,
            VerdictKind::Healthy | VerdictKind::HealthyButHard
        )
    }

    /// The file starts like a video, or with zeros where a header was, but what follows is data of
    /// no kind FootageFix knows. It can be damage, and it can be something else.
    pub fn holds_unknown_data(&self) -> bool {
        if self.nothing_recorded || self.canon.is_some() || self.unfinished.is_some() {
            return false;
        }
        match (self.container, &self.mp4) {
            (Container::Unknown, _) => self.head_zero_bytes >= 4096,
            (Container::Mp4 | Container::Mov, Some(m)) => {
                m.moov == MoovState::Absent && !m.fragmented && !self.has_media(m)
            }
            _ => false,
        }
    }

    /// There is something other than zeros in the box for the recording.
    fn has_media(&self, m: &Mp4Facts) -> bool {
        let end = self.file_size.saturating_sub(self.tail_zero_bytes);
        m.mdat
            .as_ref()
            .is_some_and(|x| x.payload_in_file > 0 && end > x.offset.saturating_add(x.header_len))
    }

    /// The file has an index and no recording, and the index says that the video is in another file
    /// (a reference movie). Nothing is wrong with it as far as anybody can see here.
    pub fn data_elsewhere(&self) -> bool {
        let video = |t: &&Atom| {
            let kind = t.find(&[b"mdia", b"hdlr"]).and_then(Atom::payload);
            t.kind.0 == *b"trak" && kind.and_then(|p| p.get(8..12)) == Some(b"vide")
        };
        self.mp4.as_ref().is_some_and(|m| !self.has_media(m))
            && self.moov.as_ref().is_some_and(|m| {
                m.children()
                    .iter()
                    .filter(video)
                    .filter_map(|t| t.find(&[b"mdia", b"minf", b"dinf", b"dref"])?.payload())
                    .any(names_another_file)
            })
    }

    /// A complete decode found damage that the packets do not show.
    pub(crate) fn damaged_inside(&mut self, places: usize) {
        let name = self
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let what = self.container.describe();
        self.verdict = Verdict {
            kind: VerdictKind::DamagedData,
            message: format!(
                "{name} is {} {what} whose packets are in order. Its picture does not decode \
                 cleanly in {places} place(s): the data there is damaged. FootageFix can write \
                 what is left into a new file.",
                article(what)
            ),
        };
    }

    /// The video track of the index, if any.
    pub fn video_track(&self) -> Option<&TrackFact> {
        self.mp4
            .as_ref()?
            .tracks
            .iter()
            .find(|t| t.handler.0 == *b"vide")
    }
}

/// Options for [`diagnose_with`].
#[derive(Clone, Debug)]
pub struct DiagnoseOptions {
    /// Ask ffmpeg to decode the first frame of a healthy file.
    pub decode_check: bool,
    /// Check the data a complete index points to ([`datacheck`]).
    pub data_check: bool,
    /// Read the file's structure only: do not look for ffmpeg. Private diagnosis ([`private`])
    /// uses it.
    pub structure_only: bool,
}

impl Default for DiagnoseOptions {
    fn default() -> Self {
        DiagnoseOptions {
            decode_check: true,
            data_check: true,
            structure_only: false,
        }
    }
}

/// Diagnoses the file (or card image, or device) at `path`. Reads only.
pub fn diagnose(path: &Path) -> Result<Diagnosis> {
    diagnose_with(path, &DiagnoseOptions::default())
}

/// [`diagnose`] with options.
pub fn diagnose_with(path: &Path, opts: &DiagnoseOptions) -> Result<Diagnosis> {
    diagnose_within(path, opts, Some(datacheck::TIME_BUDGET))
}

/// Like [`diagnose_with`], with the time the check of the media data may take. A repair needs all of
/// it (`None`): damage that a slow or busy computer does not reach in time would be kept.
pub(crate) fn diagnose_within(
    path: &Path,
    opts: &DiagnoseOptions,
    data_limit: Option<std::time::Duration>,
) -> Result<Diagnosis> {
    crate::init();
    let open_err = |e| Error::io(format!("cannot open {}", path.display()), e);
    if crate::carve::source::is_device_path(path) {
        let src = crate::carve::ImageSource::open(path).map_err(open_err)?;
        let mut d = diagnose_source_within(path, &src, opts, data_limit)?;
        d.container = Container::CardImage;
        d.verdict = card_verdict(path);
        return Ok(d);
    }
    let src = FileSource::open(path).map_err(open_err)?;
    src.sequential_hint(false);
    diagnose_source_within(path, &src, opts, data_limit)
}

fn card_verdict(path: &Path) -> Verdict {
    Verdict {
        kind: VerdictKind::CardImage,
        message: format!(
            "{} is a memory card or disk image. FootageFix searches it for recordings, including \
             deleted, 0-byte and unfinished ones. It only reads the card.",
            path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned()
            )
        ),
    }
}

/// [`diagnose`] over any byte source. `path` names the file (extension, messages).
pub fn diagnose_source<R: ReadAt + Sync + ?Sized>(
    path: &Path,
    src: &R,
    opts: &DiagnoseOptions,
) -> Result<Diagnosis> {
    diagnose_source_within(path, src, opts, Some(datacheck::TIME_BUDGET))
}

fn diagnose_source_within<R: ReadAt + Sync + ?Sized>(
    path: &Path,
    src: &R,
    opts: &DiagnoseOptions,
    data_limit: Option<std::time::Duration>,
) -> Result<Diagnosis> {
    crate::init();
    let started = Instant::now();
    let len = src.size();
    let io = |e| Error::io(format!("cannot read {}", path.display()), e);
    let head = src.read_vec(0, len.min(HEAD) as usize).map_err(io)?;
    let tail_at = len.saturating_sub(TAIL);
    let tail = if tail_at < len {
        src.read_vec(tail_at, (len - tail_at) as usize)
            .map_err(io)?
    } else {
        Vec::new()
    };
    // An unfinished download keeps its real extension under the browser's suffix
    // (`clip.mp4.part`): judge the extension under it.
    let outer = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    let download_suffix = outer
        .clone()
        .filter(|e| DOWNLOAD_SUFFIXES.contains(&e.as_str()));
    let extension = match &download_suffix {
        Some(_) => path
            .file_stem()
            .map(Path::new)
            .and_then(Path::extension)
            .map(|e| e.to_string_lossy().to_ascii_lowercase()),
        None => outer,
    };
    let mut d = Diagnosis {
        path: path.to_path_buf(),
        file_size: len,
        extension: extension.clone(),
        download_suffix,
        container: Container::Unknown,
        mp4: None,
        canon: None,
        vendors: Vec::new(),
        camera: None,
        device: device::Device::default(),
        video: None,
        audio: None,
        payload: None,
        contents: None,
        decode: DecodeSupport {
            ffmpeg_found: !opts.structure_only && crate::ffmpeg::ffmpeg_path().is_some(),
            ..Default::default()
        },
        estimate: None,
        unfinished: None,
        tail_zero_bytes: 0,
        head_zero_bytes: 0,
        payload_offset: None,
        nothing_recorded: false,
        verdict: Verdict {
            kind: VerdictKind::NotAVideo,
            message: String::new(),
        },
        advice: Vec::new(),
        strategies: Vec::new(),
        notes: Vec::new(),
        playability: Default::default(),
        elapsed_ms: 0,
        moov: None,
        ftyp: None,
    };

    let mut boxes = probe::top_boxes(src);
    // A HEIC or AVIF photo starts with an MP4 box too. Test its brand before the MP4 path, so
    // a photo is never "a video whose index is missing".
    let photo = matches!(
        probe::sniff(&head, &tail, extension.as_deref()),
        Some(Container::Image)
    ) && !boxes.iter().any(|b| b.kind.0 == *b"moov");
    let mut iso = probe::is_iso(&boxes) && !photo;
    d.tail_zero_bytes = tail_zeros(src, &tail);
    let all_zero = !head.is_empty() && head.iter().all(|&b| b == 0) && d.tail_zero_bytes == len;
    // An archive or a document may hold a recording, but it is none.
    let other = inside::is_other_file(src, &head, &tail);
    // The start may be gone and the rest of an MP4 or MOV still be there.
    let mut lost_start = None;
    let unknown = !photo
        && !all_zero
        && !other
        && !looks_like_card(&head)
        && if iso {
            // A few boxes, and then nothing that can be read.
            boxes
                .iter()
                .all(|b| !matches!(&b.kind.0, b"moov" | b"moof" | b"mdat"))
        } else {
            probe::sniff(&head, &tail, extension.as_deref()).is_none()
        };
    if unknown && len > 0 {
        let zeros = head_zeros(src, &head);
        if let Some(b) = behind::boxes(src, zeros) {
            lost_start = Some(zeros);
            boxes = b;
            iso = true;
        }
    }
    d.container = if photo {
        Container::Image
    } else if iso {
        Container::Mp4
    } else if let Some(c) = probe::sniff(&head, &tail, extension.as_deref()) {
        c
    } else if looks_like_card(&head) {
        Container::CardImage
    } else if all_zero || other {
        Container::Unknown
    } else if let Some(c) = crate::container::find_inside(&crate::container::ByRef(src)) {
        // The first bytes are damaged, but the rows of packets behind them are not.
        c
    } else {
        Container::Unknown
    };
    if crate::container::handles(d.container) {
        d.contents = crate::container::examine(&crate::container::ByRef(src), d.container);
    }

    if iso {
        let mut moov = None;
        let mut ftyp = None;
        let facts = probe::mp4_facts(src, &boxes, &mut moov, &mut ftyp);
        let canon_header = head.starts_with(&[0, 0, 0, 0, b'm', b'd', b'a', b't']);
        d.container = if canon_header && facts.moov == MoovState::Absent {
            Container::CanonDat
        } else if facts.fragmented {
            Container::FragmentedMp4
        } else if lost_start.is_some() {
            // The file type was at the start. The name and the sound tell.
            let mov = extension.as_deref() == Some("mov")
                || (facts.tracks.iter())
                    .any(|t| matches!(&t.codec.0, b"sowt" | b"twos" | b"in24" | b"lpcm"));
            ftyp = Some(crate::mp4::synth::plain_ftyp(mov));
            if mov { Container::Mov } else { Container::Mp4 }
        } else if facts.major_brand.is_some_and(|b| b.0 == *b"qt  ") || ftyp.is_none() {
            Container::Mov
        } else {
            Container::Mp4
        };
        let mut facts = facts;
        facts.lost_start = lost_start;
        d.head_zero_bytes = lost_start.unwrap_or(0);
        if opts.data_check && facts.moov == MoovState::Present {
            // The samples of a fragmented file are listed in its fragments.
            let whole = moov.as_ref().filter(|_| facts.fragmented).and_then(|m| {
                use crate::mp4::flatten;
                let boxes = flatten::all_boxes(src).ok()?;
                flatten::flatten(src, m, &boxes).ok()
            });
            facts.lost_fragments = whole
                .as_ref()
                .map_or_else(Vec::new, |w| w.lost.iter().map(|&(a, b)| [a, b]).collect());
            let index = if facts.fragmented {
                whole.as_ref().map(|w| &w.moov)
            } else {
                moov.as_ref()
            };
            if let Some(m) = index {
                let tracks: Vec<_> = crate::mp4::remux::read_tracks(m, len)
                    .into_iter()
                    .filter_map(|t| t.ok())
                    .collect();
                if tracks.iter().any(|t| t.handler.0 == *b"vide") {
                    let mut c = datacheck::check_for(src, m, &tracks, len, data_limit);
                    if let Some(lost) = lost_start {
                        datacheck::add_lost_start(&mut c, src, m, &tracks, lost);
                    }
                    facts.data_check = Some(c);
                }
            }
        }
        for t in &facts.skipped_tracks {
            d.notes.push(format!(
                "One track other than video could not be read ({t}). Players skip it."
            ));
        }
        d.moov = moov;
        d.ftyp = ftyp;
        d.mp4 = Some(facts);
    } else if (all_zero || (head.iter().all(|&b| b == 0) && !has_repi(src, len)))
        && d.container == Container::Unknown
    {
        d.container = Container::Empty;
    }

    // Canon recovery index: in a .DAT, a Canon MP4 without its moov, or a carved piece that
    // starts with zeros.
    if matches!(
        d.container,
        Container::CanonDat | Container::Mp4 | Container::Mov | Container::Empty
    ) && d.mp4.as_ref().is_none_or(|m| m.moov != MoovState::Present)
    {
        d.canon = canon_facts(src, &d, path);
        if d.canon.is_some() && d.container == Container::Empty {
            d.container = Container::CanonDat;
        }
    }

    // No header: zeros at the start (a lost header) or media data straight away. Media data
    // can also start with bytes that happen to parse as a box or two (`wide`, then garbage).
    let boxes_without_media = d
        .mp4
        .as_ref()
        .is_some_and(|m| m.moov == MoovState::Absent && m.mdat.is_none() && !m.fragmented);
    if (matches!(d.container, Container::Empty | Container::Unknown) || boxes_without_media)
        && !all_zero
        && !other
        && len > 0
    {
        let after_boxes = if boxes_without_media {
            boxes
                .iter()
                .map(|b| b.offset.saturating_add(b.size))
                .filter(|&e| e <= len)
                .max()
                .unwrap_or(0)
        } else {
            0
        };
        d.head_zero_bytes = if after_boxes > 0 {
            0
        } else {
            head_zeros(src, &head)
        };
        // A frame's length prefix starts with zeros; probe from the sector before.
        let at = (d.head_zero_bytes & !0xfff).max(after_boxes);
        if d.head_zero_bytes < len {
            let mut buf = src
                .read_vec(at, (len - at).min(HEAD) as usize)
                .unwrap_or_default();
            // ProRes and AV1 pictures prove themselves; chance rows of H.264 units occur in both.
            let framed = framed_payload(src, at, at + HEAD);
            // A whole recording behind data of an unknown kind is only stored in this file.
            let stored = d.head_zero_bytes == 0
                && (framed.as_ref().and_then(|p| p.frames_at))
                    .is_some_and(|f| inside::whole_before(src, f).unwrap_or(false));
            let mut p = match framed {
                Some(_) if stored => Some(probe::probe_payload(&buf))
                    // Pictures of ProRes in one row were always offered for a repair.
                    .filter(|p| p.codec.as_deref() == Some("Apple ProRes"))
                    .unwrap_or_default(),
                Some(p) => probe::PayloadProbe {
                    frames_at: p.frames_at.map(|f| f - at),
                    ..p
                },
                None => probe::probe_payload(&buf),
            };
            // Behind a blanked start the first readable frame can be further on: the blank
            // took the start of a long frame, or a camera's preview picture comes first.
            if p.frames_at.is_none() && d.head_zero_bytes > 0 {
                // The ones that prove themselves first here too.
                let framed = framed_payload(src, at + HEAD, at + FURTHER).and_then(|q| {
                    let before = q.frames_at? - at;
                    let q = probe::PayloadProbe {
                        frames_at: Some(before),
                        ..q
                    };
                    Some((src.read_vec(at, before as usize).ok()?, q))
                });
                if let Some(found) = framed.or_else(|| frames_further_on(src, at, len)) {
                    (buf, p) = found;
                }
            }
            if let Some(f) = p.frames_at {
                d.container = Container::Headerless;
                d.mp4 = None;
                d.payload_offset = Some(at + f);
                d.notes
                    .push(format!("video frames start at byte {}", at + f));
                // DJI writes its protobuf metadata records (and a timecode sample) before the
                // first frame: the payload starts with them, not with the frame.
                let ends = crate::scan::meta::dji_record_ends(&buf, 64);
                if let Some(&e) = ends
                    .last()
                    .filter(|&&e| e as u64 <= f && f - e as u64 <= 16)
                {
                    d.payload_offset = Some(at);
                    d.notes.push(format!(
                        "DJI metadata records fill the {e} bytes before the first frame"
                    ));
                } else if buf.get(..f as usize).is_some_and(pcm_before) {
                    // Apple writes the first audio chunk before the first frame.
                    d.payload_offset = Some(at);
                    d.notes
                        .push(format!("audio fills the {f} bytes before the first frame"));
                }
                d.video = p.codec.clone().map(|codec| VideoFacts {
                    codec,
                    profile: p.profile.clone(),
                    width: p.width.unwrap_or(0),
                    height: p.height.unwrap_or(0),
                    chroma: p.chroma.clone(),
                    bit_depth: p.bit_depth,
                    nal_length_size: p.nal_length_size,
                    in_band_parameter_sets: Some(p.in_band_parameter_sets),
                    fps: None,
                });
                d.payload = Some(p);
            } else if d.container == Container::Unknown
                && d.head_zero_bytes > 0
                && has_repi(src, len)
            {
                // No frame to start from, but Canon's own index survived.
                d.canon = canon_facts(src, &d, path);
                if d.canon.is_some() {
                    d.container = Container::CanonDat;
                }
            } else if d.head_zero_bytes >= 1 << 20 {
                d.notes.push(format!(
                    "the first {:.1} MB are zeros; FootageFix does not recognize the data after them",
                    d.head_zero_bytes as f64 / 1e6
                ));
            }
        }
    }
    if let Some(m) = d.mp4.as_ref().filter(|m| m.moov != MoovState::Present) {
        d.payload_offset = m.mdat.as_ref().map(|x| x.offset + x.header_len);
    }
    if let Some(m) = &d.mp4 {
        if m.ends_inside_box && m.boxes.last().is_some_and(|b| b.kind.0 != *b"mdat") {
            let kind = m
                .boxes
                .last()
                .map(|b| b.kind.to_string())
                .unwrap_or_default();
            d.notes.push(format!(
                "The file ends inside its last box ('{kind}'): data after the media was cut \
                 off. Extra data kept there (for some cameras, stabilization or GPS data) may \
                 be missing."
            ));
        }
    }

    d.unfinished = unfinished::find(&crate::container::ByRef(src), &d);
    if d.unfinished.is_some() && d.container == Container::Unknown {
        d.container = Container::Headerless;
    }
    let no_data = |m: &Mp4Facts| !m.fragmented && m.moov == MoovState::Absent && !d.has_media(m);
    let looks_empty =
        len == 0 || d.container == Container::Empty || (iso && d.mp4.as_ref().is_some_and(no_data));
    if looks_empty && d.canon.is_none() && d.unfinished.is_none() {
        let until = data_limit.map(|l| Instant::now() + l);
        let boxes: &[_] = if iso { &boxes } else { &[] };
        d.nothing_recorded = empty::nothing_recorded(src, boxes, opts.data_check, until);
        if !d.nothing_recorded && d.container == Container::Empty {
            // Zeros at the start, and behind them data of an unknown kind.
            d.container = Container::Unknown;
        }
    }
    vendor_hits(&mut d, &head, &tail);
    video_and_audio(src, &mut d, &head);
    estimate(&mut d);
    if opts.decode_check && !opts.structure_only {
        decode_support(&mut d);
    }
    d.verdict = verdict(&d);
    if let Some(s) = &d.download_suffix {
        let real = d.extension.as_deref().unwrap_or("video");
        if d.is_healthy() {
            d.verdict.message.push_str(&format!(
                " It is complete, but it has an unfinished-download name (.{s}): rename it to \
                 end in .{real} and every player will open it."
            ));
        } else {
            d.notes.push(format!(
                "The name ends in .{s}, which a browser adds to a download that has not \
                 finished."
            ));
        }
    }
    d.playability = crate::playability::from_rules(&crate::playability::Facts::of(&d));
    for r in [
        &d.decode.vlc,
        &d.decode.apple,
        &d.decode.apple_pro,
        &d.decode.windows_media,
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect::<Vec<_>>()
    {
        d.playability.set(r);
    }
    if no_player_opens(&d).is_some() {
        crate::playability::mark_unfinished(&mut d.playability);
    }
    d.playability.decision = decision_of(&d);
    d.advice = advice(&d);
    d.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(d)
}

/// FAT/exFAT boot sector, MBR or GPT at the start.
fn looks_like_card(head: &[u8]) -> bool {
    let at = |i: usize, s: &[u8]| head.get(i..i + s.len()) == Some(s);
    if at(3, b"EXFAT   ") || at(82, b"FAT32   ") || at(54, b"FAT16   ") || at(54, b"FAT12   ") {
        return true;
    }
    if at(512, b"EFI PART") {
        return true;
    }
    if head.len() >= 512 && head[510..512] == [0x55, 0xaa] {
        return (0..4).any(|i| {
            let e = &head[446 + 16 * i..446 + 16 * (i + 1)];
            let lba = u32::from_le_bytes(e[8..12].try_into().unwrap());
            matches!(e[4], 0x01 | 0x04 | 0x06 | 0x07 | 0x0b | 0x0c | 0x0e | 0xee) && lba > 0
        });
    }
    false
}

/// The first ProRes or AV1 picture in `from..to`, by its place in the file.
fn framed_payload<R: ReadAt + Sync + ?Sized>(
    src: &R,
    from: u64,
    to: u64,
) -> Option<probe::PayloadProbe> {
    use crate::scan::framed::FramedKind;
    let f = crate::scan::first::find(&crate::container::ByRef(src), from, to).ok()??;
    Some(probe::PayloadProbe {
        codec: Some(
            match f.kind {
                FramedKind::ProRes => "Apple ProRes",
                FramedKind::Av1 => "AV1",
            }
            .into(),
        ),
        in_band_parameter_sets: true,
        width: Some(f.width),
        height: Some(f.height),
        frames_at: Some(f.at),
        ..Default::default()
    })
}

/// Looks for the first frame behind the first [`HEAD`] bytes of the data, up to
/// [`FURTHER`]. Returns the bytes from `at` on and the probe, with the frame's place in them.
fn frames_further_on<R: ReadAt + ?Sized>(
    src: &R,
    at: u64,
    len: u64,
) -> Option<(Vec<u8>, probe::PayloadProbe)> {
    // Half a window further each time: a run of frames across an edge is whole in the next.
    let mut from = HEAD / 2;
    while from < FURTHER && at + from < len {
        let part = src
            .read_vec(at + from, (len - at - from).min(HEAD) as usize)
            .ok()?;
        let mut p = probe::probe_payload(&part);
        if let Some(f) = p.frames_at {
            p.frames_at = Some(from + f);
            let buf = src.read_vec(at, (from + part.len() as u64) as usize).ok()?;
            return Some((buf, p));
        }
        from += HEAD / 2;
    }
    None
}

fn has_repi<R: ReadAt + ?Sized>(src: &R, len: u64) -> bool {
    // Carved pieces may start with up to a few MiB of zeros.
    let mut pos = 0u64;
    while pos < len.min(32 << 20) {
        let n = (len - pos).min(4 << 20) as usize;
        let Ok(b) = src.read_vec(pos, n) else {
            return false;
        };
        if probe::find(&b, &repi::MAGIC).is_some() {
            return true;
        }
        pos += n as u64;
    }
    false
}

/// [`head_zeros`] for a file nothing was read of yet.
pub(crate) fn head_zeros_of<R: ReadAt + ?Sized>(src: &R) -> u64 {
    let n = src.size().min(64 << 10) as usize;
    src.read_vec(0, n).map_or(0, |head| head_zeros(src, &head))
}

/// Zero bytes at the start of the file. Probes 64 KiB every 1 MiB forwards (at most 512 MiB),
/// then reads the last window exactly.
fn head_zeros<R: ReadAt + ?Sized>(src: &R, head: &[u8]) -> u64 {
    if let Some(i) = head.iter().position(|&b| b != 0) {
        return i as u64;
    }
    let len = src.size();
    let mut prev = head.len() as u64;
    let mut pos = prev;
    for _ in 0..512 {
        if pos >= len {
            return len;
        }
        let n = (len - pos).min(64 << 10) as usize;
        let Ok(b) = src.read_vec(pos, n) else {
            return pos;
        };
        if b.iter().any(|&x| x != 0) {
            // The first non-zero byte is in [prev, pos + n).
            let Ok(w) = src.read_vec(prev, (pos + n as u64 - prev) as usize) else {
                return prev;
            };
            return prev + w.iter().position(|&x| x != 0).unwrap_or(0) as u64;
        }
        prev = pos + n as u64;
        pos += 1 << 20;
    }
    prev
}

/// Zero bytes at the end of the file. Probes 64 KiB every 1 MiB backwards from the end.
fn tail_zeros<R: ReadAt + ?Sized>(src: &R, tail: &[u8]) -> u64 {
    let len = src.size();
    if tail.is_empty() {
        return 0;
    }
    let tz = tail.iter().rev().take_while(|&&b| b == 0).count() as u64;
    if tz < tail.len() as u64 {
        return tz;
    }
    // The whole tail is zero: step back in 1 MiB steps (at most 256 probes).
    let mut zero_from = len - tail.len() as u64;
    for _ in 0..256 {
        if zero_from == 0 {
            return len;
        }
        let at = zero_from.saturating_sub(1 << 20);
        let n = (zero_from - at) as usize;
        let Ok(b) = src.read_vec(at, n) else {
            break;
        };
        match b.iter().rposition(|&x| x != 0) {
            Some(i) => return len - (at + i as u64 + 1),
            None => zero_from = at,
        }
    }
    len - zero_from
}

fn canon_facts<R: ReadAt + ?Sized>(src: &R, d: &Diagnosis, path: &Path) -> Option<CanonFacts> {
    let start = d
        .mp4
        .as_ref()
        .and_then(|m| m.mdat.as_ref())
        .map_or(0, |m| m.offset + m.header_len);
    let index = repi::walk_window(src, start, CANON_SAMPLE_GROUPS, 32 << 20, &mut |_| true).ok()?;
    if index.groups.is_empty() {
        return None;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let lay = layout::analyze(src, &index, name);
    let fps = lay.frame_rate.map(|r| r.fps());
    let first = index.groups.first()?;
    let last = index.groups.last()?;
    let walked_to_end = index.groups.len() < CANON_SAMPLE_GROUPS;
    let span = last.complete_end().saturating_sub(first.header_offset);
    let frames: u64 = index
        .groups
        .iter()
        .filter(|g| g.kind.0 == *b"vide")
        .map(|g| g.complete as u64)
        .sum();
    let byte_rate = match fps {
        Some(f) if frames > 0 && span > 0 => Some(span as f64 / (frames as f64 / f)),
        _ => None,
    };
    let mut pattern = Vec::new();
    for g in &index.groups {
        if g.kind.0 == *b"vide" {
            pattern.push(g.kind);
            break;
        }
        pattern.push(g.kind);
    }
    Some(CanonFacts {
        payload_start: index.payload_start(),
        groups_sampled: index.groups.len(),
        walked_to_end,
        recording: Some(lay.describe_plain()),
        body_code: lay.body_code.map(|c| layout::hex(&c)),
        brand: lay.brand().map(|b| b.to_string()),
        fps,
        byte_rate,
        pattern,
        layout: Some(lay),
    })
}

fn push_vendor(d: &mut Diagnosis, vendor: &str, evidence: String) {
    if !d
        .vendors
        .iter()
        .any(|v| v.vendor == vendor && v.evidence == evidence)
    {
        d.vendors.push(VendorHit {
            vendor: vendor.into(),
            evidence,
        });
    }
}

fn vendor_hits(d: &mut Diagnosis, head: &[u8], tail: &[u8]) {
    if let Some(b) = d.mp4.as_ref().and_then(|m| m.major_brand) {
        if let Some((v, e)) = probe::brand_vendor(b) {
            push_vendor(d, v, e);
        }
    }
    if d.canon.is_some() {
        push_vendor(d, "Canon", "Canon recovery index (repi)".into());
        d.camera = d
            .canon
            .as_ref()
            .and_then(|c| c.layout.as_ref())
            .and_then(|l| l.camera());
    }
    let moov_bytes = d.moov.as_ref().map(Atom::to_bytes).unwrap_or_default();
    if probe::find(&moov_bytes, &crate::select::CANON_UUID).is_some() {
        push_vendor(d, "Canon", "Canon metadata box (uuid)".into());
    }
    // Short codes only in the index; maker strings also in the first 64 KiB and the tail.
    let head_small = &head[..head.len().min(64 << 10)];
    for (sig, vendor, evidence) in probe::STRING_SIGNATURES {
        let in_moov = probe::find(&moov_bytes, sig).is_some();
        let in_raw =
            sig.len() >= 5 && (probe::find(head_small, sig).or(probe::find(tail, sig))).is_some();
        if in_moov || in_raw {
            push_vendor(d, vendor, evidence.to_string());
        }
    }
    let ext_vendor = match d.extension.as_deref() {
        Some("rsv") => Some(("Sony", "file extension .RSV (Sony interrupted recording)")),
        Some("mdt") => Some((
            "Panasonic",
            "file extension .MDT (Panasonic interrupted recording)",
        )),
        Some("insv") => Some(("Insta360", "file extension .insv")),
        Some("lrf") => Some(("DJI", "file extension .LRF (DJI low-resolution proxy)")),
        Some("r3d") => Some(("RED", "file extension .R3D")),
        Some("braw") => Some(("Blackmagic", "file extension .braw")),
        _ => None,
    };
    if let Some((v, e)) = ext_vendor {
        push_vendor(d, v, e.into());
    }
    if d.container == Container::R3d {
        push_vendor(d, "RED", "RED file header".into());
    }
    // The device's own tags: a model ("Canon EOS R5", "iPhone 15 Pro") beats a maker.
    let dev = device::identify(&moov_bytes, head, tail);
    if d.camera.is_none() && dev.model.is_some() {
        d.camera = dev.name();
    }
    // A file an editing app wrote ("Blackmagic Design DaVinci Resolve") was exported, not
    // recorded by that maker's camera.
    if d.camera.is_none() && dev.make.is_none() && dev.writer.is_some() {
        d.camera = dev.name();
    }
    if d.camera.is_none() {
        if let Some(mk) = dev.make.as_deref() {
            if !d.vendors.iter().any(|v| v.vendor == mk) {
                push_vendor(d, mk, dev.evidence.join("; "));
            }
        }
    }
    d.device = dev;
    if d.camera.is_none() {
        // The first vendor with real evidence names the camera maker.
        d.camera = d.vendors.first().map(|v| match v.vendor.as_str() {
            "OBS" => "OBS Studio (screen recording)".into(),
            "Apple" => "Apple device (iPhone, iPad or Mac)".into(),
            other => format!("{other} camera"),
        });
    }
}

fn video_and_audio<R: ReadAt + ?Sized>(src: &R, d: &mut Diagnosis, head: &[u8]) {
    // From the index.
    if let Some(moov) = &d.moov {
        let traks: Vec<&Atom> = moov
            .children()
            .iter()
            .filter(|a| a.kind.0 == *b"trak")
            .collect();
        let tracks = d.mp4.as_ref().map(|m| m.tracks.clone()).unwrap_or_default();
        for (trak, t) in traks.iter().zip(&tracks) {
            if t.handler.0 == *b"vide" && d.video.is_none() {
                if let Some(entry) = probe::sample_entry(trak) {
                    let mut v = probe::video_from_entry(t.codec, &entry).unwrap_or_default();
                    if v.codec.is_empty() {
                        v.codec = probe::codec_name(t.codec);
                    }
                    v.fps = t
                        .sample_duration
                        .filter(|&s| s > 0)
                        .map(|s| t.timescale as f64 / s as f64);
                    if let (Some(ls), true) = (v.nal_length_size, t.samples_in_file > 0) {
                        let loc = crate::mp4::remux::read_track(0, trak, d.file_size)
                            .ok()
                            .map(|tt| (tt.offsets[0], tt.sizes[0]));
                        if let Some((o, s)) = loc {
                            v.in_band_parameter_sets = Some(probe::sample_has_parameter_sets(
                                src,
                                o,
                                s,
                                ls,
                                v.codec == "HEVC",
                            ));
                        }
                    }
                    d.video = Some(v);
                }
            }
            if t.handler.0 == *b"soun" && d.audio.is_none() {
                d.audio = t.audio.clone();
            }
        }
    }
    // From the Canon index.
    if d.video.is_none() {
        if let Some(lay) = d.canon.as_ref().and_then(|c| c.layout.as_ref()) {
            d.video = Some(VideoFacts {
                codec: match lay.codec.map(|c| c.0) {
                    Some(c) if c == *b"hvc1" => "HEVC".into(),
                    Some(c) if c == *b"avc1" => "H.264".into(),
                    _ => "unknown".into(),
                },
                // A rate guessed from the group size is not stated as a fact (issue #7 in
                // DATfix: 12 frames per group can be 23.976p, 24p or 25p), nor is a rate that
                // a short AAC recording leaves open (29.97p or 30p). `recording` says both.
                fps: lay
                    .frame_rate
                    .filter(|_| lay.rate_known() && lay.frame_rate_twin.is_none())
                    .map(|r| r.fps()),
                in_band_parameter_sets: Some(false),
                nal_length_size: Some(4),
                ..Default::default()
            });
            if lay.pcm_streams > 0 {
                let bits = if lay.pcm_frame_bytes == 3 { 24 } else { 16 };
                d.audio = Some(if lay.pcm_frame_bytes == 3 {
                    format!("{} x {bits}-bit PCM, 48 kHz", lay.pcm_streams)
                } else {
                    format!("{bits}-bit stereo PCM, 48 kHz")
                });
            } else if lay.shape(b"aac ").is_some() {
                d.audio = Some("AAC".into());
            }
        }
    }
    // From the packets of a transport stream and the like.
    if let Some(f) = &d.contents {
        if d.video.is_none() {
            d.video = f.video.clone();
        }
        if d.audio.is_none() && !f.audio.is_empty() {
            d.audio = Some(f.audio.join("; "));
        }
        d.notes.extend(f.notes.iter().cloned());
    }
    // From the payload bytes, when there is no usable index.
    if d.payload.is_some() {
        return;
    }
    let no_index = d.mp4.as_ref().is_some_and(|m| m.moov != MoovState::Present);
    let raw = matches!(d.container, Container::RawH264 | Container::RawHevc);
    if (no_index && d.canon.is_none()) || raw {
        let start = d
            .mp4
            .as_ref()
            .and_then(|m| m.mdat.as_ref())
            .map_or(0, |m| (m.offset + m.header_len) as usize)
            .min(head.len());
        let p = probe::probe_payload(&head[start..]);
        if d.video.is_none() {
            if let Some(codec) = &p.codec {
                d.video = Some(VideoFacts {
                    codec: codec.clone(),
                    profile: p.profile.clone(),
                    width: p.width.unwrap_or(0),
                    height: p.height.unwrap_or(0),
                    chroma: p.chroma.clone(),
                    bit_depth: p.bit_depth,
                    nal_length_size: p.nal_length_size,
                    in_band_parameter_sets: Some(p.in_band_parameter_sets),
                    fps: None,
                });
            }
        }
        if d.audio.is_none() && p.adts_audio {
            d.audio = Some("AAC (ADTS)".into());
        }
        d.payload = Some(p);
    }
}

fn estimate(d: &mut Diagnosis) {
    // A readable index says exactly what was recorded.
    if let Some(t) = d.video_track() {
        if d.mp4.as_ref().is_some_and(|m| m.moov == MoovState::Present) {
            d.estimate = Some(Estimate {
                seconds: t.seconds,
                frames: Some(t.samples),
                basis: "the file's own index".into(),
            });
            return;
        }
    }
    if let Some(c) = &d.canon {
        if let (Some(rate), Some(fps)) = (c.byte_rate, c.fps) {
            let end = d.file_size.saturating_sub(d.tail_zero_bytes);
            let bytes = end.saturating_sub(c.payload_start) as f64;
            let seconds = bytes / rate;
            d.estimate = Some(Estimate {
                seconds,
                frames: Some((seconds * fps).round() as u64),
                basis: format!(
                    "recording bytes divided by the data rate of the first {} groups",
                    c.groups_sampled
                ),
            });
        }
    }
}

/// Why no player can open the file, for an unfinished recording: a Canon `.DAT`, data without
/// a file header, or a file whose index (moov) was never written (an MP4, MOV or `.insv` cut
/// off while recording). `None` for every other file, and for files that are not video.
fn no_player_opens(d: &Diagnosis) -> Option<String> {
    use VerdictKind as K;
    if matches!(d.verdict.kind, K::Empty | K::NotAVideo | K::CardImage) {
        return None;
    }
    match (d.container, d.verdict.kind) {
        (Container::CanonDat, _) => Some("a Canon recording file without its index".to_string()),
        (Container::Headerless, _) => Some("the start of the file is missing".to_string()),
        _ if d.mp4.as_ref().is_some_and(|m| m.lost_start.is_some()) => {
            Some("the start of the file is missing".to_string())
        }
        (_, K::MissingIndex) if d.contents.is_none() => {
            Some("its index (moov) was never written".to_string())
        }
        _ => None,
    }
}

/// The decision over the likely players (`playability::decision`). `None` for files that are
/// not video (a photo, a card image, an empty file).
fn decision_of(d: &Diagnosis) -> Option<crate::playability::decision::Decision> {
    use crate::playability::decision::{self, Context, Integrity};
    use VerdictKind as K;
    let integrity = match d.verdict.kind {
        K::Healthy | K::HealthyButHard => Integrity::Intact,
        K::MinorFault => Integrity::MinorLoss,
        K::MissingIndex | K::Truncated | K::DamagedIndex | K::DamagedData => Integrity::Damaged,
        K::Unsupported => Integrity::Unknown,
        K::Empty | K::NotAVideo | K::CardImage => return None,
    };
    let no_player_opens = no_player_opens(d);
    let found = d.contents.as_ref().and_then(|f| f.problems.first());
    let finding = match d.verdict.kind {
        _ if found.is_some() => found.map(|(_, text)| text.trim_end_matches('.').to_string()),
        K::Truncated => Some("the file ends before the data its index lists".to_string()),
        K::DamagedIndex => Some("the index is damaged".to_string()),
        K::DamagedData => Some("part of the recording's data is damaged".to_string()),
        _ => None,
    };
    let minor = d
        .mp4
        .as_ref()
        .filter(|_| d.verdict.kind == K::MinorFault)
        .map(|m| {
            let lost = m
                .tracks
                .iter()
                .map(|t| t.seconds - t.seconds_in_file)
                .fold(0.0_f64, f64::max);
            let video = d
                .video_track()
                .is_some_and(|t| t.seconds - t.seconds_in_file > 0.001);
            format!(
                "only the last {} of {} is missing",
                secs_fine(lost),
                if video { "video and sound" } else { "sound" }
            )
        });
    let unchecked = d.decode.unchecked.clone().or_else(|| {
        d.decode
            .ffmpeg_found
            .then_some(())
            .is_none()
            .then(|| "no FFmpeg was found".to_string())
    });
    Some(decision::decide(
        &d.playability,
        &decision::likely(),
        integrity,
        &Context {
            no_player_opens,
            finding,
            minor,
            unchecked,
        },
    ))
}

/// The Apple check (`playability::apple`): AVFoundation plain and pro, in a helper process.
/// macOS only; needs ffmpeg's result first, to tell damage from a missing codec. "May not
/// play smoothly" comes from properties only (no hardware decoder on this Mac, a long-GOP
/// codec, a large picture at a high rate: [`apple::too_heavy_for_software`]), never from how
/// long a decode took, so identical files always get the same verdict.
fn apple_check(d: &mut Diagnosis) {
    use crate::playability::{Issue, Plays, apple};
    if !vlc_checks(d.container) {
        return;
    }
    let rename = apple::link_extension(d);
    let Some([plain, pro]) = apple::check(&d.path, rename.as_deref(), d.decode.vlc.as_ref()) else {
        return;
    };
    let slow = [&plain, &pro].iter().any(|r| match &r.plays {
        Plays::WithIssues { issues } => issues.iter().any(|i| matches!(i, Issue::NotSmooth { .. })),
        _ => false,
    });
    if slow {
        d.decode.hardware_unlikely = true;
        let what = d
            .decode
            .streams
            .as_ref()
            .and_then(|s| s.video.as_ref())
            .map(|v| format!("{} video at {} × {}", v.codec, v.width, v.height))
            .unwrap_or_else(|| "this video".into());
        d.decode.hardware_note = Some(format!(
            "This Mac has no hardware decoder for {what}, and its picture size and frame rate \
             are above what software decoding is trusted to keep up with. QuickTime Player and \
             Final Cut Pro may stutter."
        ));
    }
    d.decode.apple = Some(plain);
    d.decode.apple_pro = Some(pro);
}

fn decode_support(d: &mut Diagnosis) {
    vlc_check(d);
    apple_check(d);
    if vlc_checks(d.container) {
        d.decode.windows_media =
            crate::playability::media_foundation::check(&d.path, d.decode.vlc.as_ref());
    }
    let healthy_index = d.mp4.as_ref().is_some_and(|m| {
        m.moov == MoovState::Present
            && m.samples_past_end == 0
            && !m.offsets_wrapped
            && m.tracks.iter().any(|t| t.handler.0 == *b"vide")
    });
    if !healthy_index || !d.decode.ffmpeg_found {
        return;
    }
    use crate::ffmpeg::LineClass;
    let Some(c) = crate::ffmpeg::first_frame(&d.path) else {
        d.decode.unchecked = Some("the decode check did not finish".into());
        return;
    };
    // Only a message that means damage can call the file damaged. A missing decoder, a
    // container this ffmpeg cannot read, or a message nobody has sorted yet says nothing
    // about the file.
    match c.class {
        Some(LineClass::Damage) => {
            d.decode.first_frame_decodes = Some(false);
            d.decode.decode_error = c.deciding_line.or(c.first_error);
        }
        Some(LineClass::CannotCheck) | Some(LineClass::Unknown) => {
            let line = c.deciding_line.or(c.first_error).unwrap_or_default();
            let why = match line.rsplit_once("no decoder found for: ") {
                Some((_, codec)) if !codec.trim().is_empty() && codec.trim() != "none" => {
                    format!("this ffmpeg has no decoder for {}", codec.trim())
                }
                Some(_) => "this ffmpeg has no decoder for this video".to_string(),
                None if c.class == Some(LineClass::CannotCheck) => {
                    "this ffmpeg cannot read this file".to_string()
                }
                None => format!("ffmpeg said something not yet understood: {line}"),
            };
            d.notes.push(format!(
                "Not checked by decoding: {why}. That says nothing about the file."
            ));
            d.decode.unchecked = Some(why);
        }
        Some(LineClass::Harmless) | None => {
            d.decode.first_frame_decodes = Some(!c.open_failed);
            if c.open_failed {
                d.decode.first_frame_decodes = None;
                d.decode.unchecked = Some("ffmpeg stopped without saying why".into());
            }
        }
    }
}

/// Plays a file that looks healthy and changes the verdict when its data is damaged. Up to
/// [`crate::ffmpeg::FULL_DECODE_LIMIT`] bytes the whole file is played, else four short parts. This takes
/// as long as decoding does, so a plain diagnosis leaves it out.
pub fn play_through(d: &mut Diagnosis, full: bool, cancel: &std::sync::atomic::AtomicBool) {
    use crate::ffmpeg::{DecodeCoverage, LineClass};
    let stream = match &d.decode.streams {
        Some(s) => s.video.as_ref().map(|v| v.codec.clone()),
        None => None,
    };
    let codec = d.video.as_ref().map(|v| v.codec.clone()).or(stream);
    let seconds = d
        .video_track()
        .map(|t| t.seconds)
        .filter(|&s| s > 0.0)
        .or_else(|| d.decode.streams.as_ref().and_then(|s| s.duration))
        .unwrap_or(0.0);
    let mut out = WholeFile {
        coverage: DecodeCoverage::FirstFrame,
        damaged: Vec::new(),
        hides_damage: codec.is_some_and(|c| c.to_ascii_uppercase().contains("HEVC")),
        unchecked: None,
    };
    let Some(c) = crate::ffmpeg::decode_check_until(&d.path, seconds, full, Some(cancel)) else {
        out.unchecked = Some("no FFmpeg was found".into());
        d.decode.whole_file = Some(out);
        return;
    };
    out.coverage = c.coverage;
    // Only a message that means damage calls a file damaged. The last packets of many healthy
    // recordings are incomplete; every picture still plays.
    let at_end = seconds > 0.0
        && !c.spans.is_empty()
        && c.spans
            .iter()
            .all(|(a, _)| *a >= (seconds - 1.5).max(seconds * 0.5))
        && d.video_track()
            .is_none_or(|t| c.frames.is_none_or(|f| f >= t.samples));
    let packets = d.contents.as_ref().is_some_and(|f| f.repairable);
    match c.class {
        // Damage inside one picture leaves no sign in the packets of these containers. Errors in
        // the first second do not count: a camera may start a recording with pictures that build
        // on ones it never wrote.
        Some(LineClass::Damage | LineClass::Unknown) if packets && c.damage > 0 => {
            let mut times: Vec<f64> = crate::container::check::errors(&d.path, "0:v:0", cancel)
                .into_iter()
                .flatten()
                .filter(|&t| t > 1.0)
                .collect();
            times.sort_by(f64::total_cmp);
            times.dedup_by(|b, a| *b - *a < 0.5);
            if times.is_empty() {
                // Only the sound, which these containers' check does not place.
                out.damaged = c.spans.iter().filter(|s| s.1 > 1.5).copied().collect();
            } else {
                out.damaged = times.iter().map(|&t| (t, t)).collect();
                d.damaged_inside(times.len());
                d.playability.decision = decision_of(d);
                d.advice = advice(d);
            }
        }
        Some(LineClass::Damage) if !at_end => {
            out.damaged = c.spans.clone();
            let line = c.deciding_line.or(c.first_error).unwrap_or_default();
            let place = match out.damaged.first() {
                Some((a, _)) if out.damaged.len() == 1 => {
                    format!("at about {}", secs(*a))
                }
                Some((a, _)) => format!(
                    "in {} places, the first at about {}",
                    out.damaged.len(),
                    secs(*a)
                ),
                None => "in places".into(),
            };
            d.verdict = Verdict {
                kind: VerdictKind::DamagedData,
                message: format!(
                    "This {} looks complete, but its pictures or sound are damaged {place} \
                     ({line}). Players show broken pictures there, freeze or stop.",
                    what_it_is(d)
                ),
            };
            d.playability.decision = decision_of(d);
            d.advice = advice(d);
        }
        Some(LineClass::CannotCheck | LineClass::Unknown) => {
            out.unchecked = Some(c.deciding_line.or(c.first_error).unwrap_or_default());
        }
        _ if c.open_failed => out.unchecked = Some("ffmpeg stopped without saying why".into()),
        _ => {}
    }
    d.decode.whole_file = Some(out);
}

/// Containers the "VLC-class" check reads. A Canon `.DAT`, a file without a header and a card
/// image have nothing a player can open; photos and empty files are not video.
fn vlc_checks(c: Container) -> bool {
    !matches!(
        c,
        Container::CanonDat
            | Container::Headerless
            | Container::CardImage
            | Container::Image
            | Container::Empty
    )
}

fn vlc_check(d: &mut Diagnosis) {
    if !d.decode.ffmpeg_found || !vlc_checks(d.container) {
        return;
    }
    if let Some(c) = crate::playability::vlc::check(&d.path) {
        d.decode.streams = match &c.streams {
            Some(Ok(s)) => Some(s.clone()),
            _ => None,
        };
        d.decode.last_frames = c
            .tail
            .as_ref()
            .filter(|t| {
                t.stopped.is_none() && t.class != Some(crate::ffmpeg::LineClass::CannotCheck)
            })
            .and_then(|t| t.frames);
        d.decode.vlc = Some(c.result());
    }
}

/// The verdict of a container FootageFix rewrites ([`crate::container`]): from its own packets
/// first, then from the "VLC-class" check. `None` when neither found anything wrong.
/// Whether all that is known to be damaged in a file with a lost start is a small part at its start.
fn only_the_first_moments(m: &Mp4Facts, zeros: u64, size: u64) -> bool {
    const SMALL: f64 = 0.05;
    let Some(c) = m.data_check.as_ref().filter(|c| c.complete) else {
        return false;
    };
    let video = m.tracks.iter().find(|t| t.handler.0 == *b"vide");
    let samples = video.map_or(0, |t| t.samples) as f64;
    // Damaged pictures in one row from the first one on.
    let bad = video.map_or(&[][..], |t| c.damaged_of(t.track_id));
    let in_a_row = bad.iter().enumerate().all(|(i, &b)| i as u32 == b);
    zeros as f64 <= SMALL * size as f64 && in_a_row && bad.len() as f64 <= SMALL * samples
}

fn contents_verdict(d: &Diagnosis, name: &str) -> Option<Verdict> {
    use crate::container::Problem;
    use crate::playability::{Issue, Plays, WhyUnknown};
    use VerdictKind as K;
    let f = d.contents.as_ref()?;
    let what = d.container.describe();
    let end = |message: String, kind| {
        let after = match &f.obstacle {
            Some(_) if f.needs_clip() => " The pictures and the sound are still there. FootageFix \
                needs a healthy file from the same app or camera, recorded with the same settings, \
                to rebuild it."
                .into(),
            Some(o) => format!(" FootageFix cannot repair it: {o}."),
            None => " FootageFix can write what is left into a new file.".into(),
        };
        Some(Verdict {
            kind: if f.needs_clip() {
                K::MissingIndex
            } else if f.repairable {
                kind
            } else {
                K::Unsupported
            },
            message: message + &after,
        })
    };
    if let Some((problem, _)) = f.problems.first() {
        let kind = match problem {
            Problem::DamagedData => K::DamagedData,
            Problem::DamagedIndex => K::DamagedIndex,
            Problem::Unfinished => K::MissingIndex,
            Problem::CutOff => K::Truncated,
        };
        let text: Vec<&str> = f.problems.iter().map(|p| p.1.as_str()).collect();
        return end(
            format!(
                "{name} is {} {what} with damage. {}",
                article(what),
                text.join(" ")
            ),
            kind,
        );
    }
    // The packets are in order, but the picture inside them does not decode.
    let Some(checked) = &d.decode.vlc else {
        return (f.repairable && f.complete).then(|| Verdict {
            kind: K::Healthy,
            message: format!(
                "{name} is {} {what} whose packets are in order. Its picture was not \
                 decoded, because no FFmpeg was found or it was not asked for.",
                article(what)
            ),
        });
    };
    match &checked.plays {
        Plays::Unknown {
            why: WhyUnknown::Uncertain,
        } if f.repairable => end(
            format!(
                "{name} is {} {what} whose packets are in order. FFmpeg still prints errors when \
                 it decodes the start or the end: the data may be damaged.",
                article(what)
            ),
            K::DamagedData,
        ),
        Plays::No { reason } if reason.is_damage() => end(
            format!(
                "{name} is {} {what} whose packets are in order. Its start does not decode: the \
                 data is damaged.",
                article(what)
            ),
            K::DamagedData,
        ),
        Plays::WithIssues { issues } => {
            let early = issues.iter().any(|i| matches!(i, Issue::StopsEarly { .. }));
            let glitch = issues.iter().any(|i| matches!(i, Issue::Glitches { .. }));
            (early || glitch).then_some(())?;
            end(
                format!(
                    "{name} is {} {what} whose packets are in order. Its start decodes, but its \
                     end does not decode cleanly: the file may be cut short.",
                    article(what)
                ),
                if early { K::Truncated } else { K::DamagedData },
            )
        }
        _ => None,
    }
}

/// The verdict of a container FootageFix cannot repair, from the "VLC-class" check. `None`
/// when the check did not decide (no ffmpeg, no decoder, an unknown message): then the
/// container's own message stands.
fn checked_container_verdict(d: &Diagnosis, name: &str) -> Option<Verdict> {
    use crate::playability::{Plays, Reason};
    use VerdictKind as K;
    if matches!(
        d.container,
        Container::Mp4 | Container::Mov | Container::FragmentedMp4
    ) || !vlc_checks(d.container)
    {
        return None;
    }
    let what = match (d.container, &d.decode.streams) {
        (Container::Unknown, Some(s)) => format!("a video ({} format)", s.format),
        (c, _) => format!("{} {}", article(c.describe()), c.describe()),
    };
    let r = d.decode.vlc.as_ref()?;
    let v = |kind, message: String| Some(Verdict { kind, message });
    match &r.plays {
        Plays::Yes => v(
            K::Healthy,
            format!(
                "{name} is {what}. Its first and last seconds decode cleanly with FFmpeg's \
                 decoders, which VLC also uses. It needs no repair."
            ),
        ),
        Plays::No {
            reason: Reason::Damage(e),
        } => v(
            K::Unsupported,
            format!(
                "{name} is {what}, and its start does not decode ({e}). FootageFix cannot repair \
                 these files yet."
            ),
        ),
        Plays::WithIssues { issues }
            if issues
                .iter()
                .any(|i| matches!(i, crate::playability::Issue::NoPicture)) =>
        {
            v(
                K::Unsupported,
                format!(
                    "{name} is {what}, but FFmpeg finds no picture stream it knows in it, only \
                     sound or data. FootageFix cannot check or repair its picture."
                ),
            )
        }
        Plays::WithIssues { .. } => v(
            K::Unsupported,
            format!(
                "{name} is {what}. Its start decodes, but its end does not decode cleanly: the \
                 file may be cut short. FootageFix cannot repair these files yet."
            ),
        ),
        _ => None,
    }
}

fn article(word: &str) -> &'static str {
    match word.chars().next().map(|c| c.to_ascii_lowercase()) {
        Some('a' | 'e' | 'i' | 'o' | 'u') => "an",
        // "an MXF video", "an MPEG transport stream", "an R3D file"
        Some('m' | 'f') if word.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()) => "an",
        _ => "a",
    }
}

/// Below this much missing at the end, a file that still plays has a minor fault.
const MINOR_SECONDS: f64 = 1.0;

/// Extensions browsers add to an unfinished download.
const DOWNLOAD_SUFFIXES: [&str; 5] = ["part", "crdownload", "download", "partial", "opdownload"];

/// Seconds for small amounts: "0.02 s".
fn secs_fine(s: f64) -> String {
    if s < 0.1 {
        format!("{:.2} s", s.max(0.01))
    } else {
        format!("{s:.1} s")
    }
}

fn secs(s: f64) -> String {
    if s >= 3600.0 {
        format!(
            "{}:{:02}:{:02}",
            (s / 3600.0) as u64,
            (s / 60.0) as u64 % 60,
            s as u64 % 60
        )
    } else if s >= 60.0 {
        format!("{}:{:02}", (s / 60.0) as u64, s as u64 % 60)
    } else {
        format!("{s:.1} s")
    }
}

fn bytes_text(n: u64) -> String {
    if n < 1_000_000 {
        format!("{} KB", n.div_ceil(1000))
    } else {
        format!("{:.1} MB", n as f64 / 1e6)
    }
}

fn what_it_is(d: &Diagnosis) -> String {
    match (&d.camera, &d.canon) {
        (_, Some(c)) => c
            .recording
            .clone()
            .unwrap_or_else(|| "a Canon recording".into()),
        (Some(cam), None) => format!("{} from {cam}", d.container.describe()),
        (None, None) => d.container.describe().to_string(),
    }
}

fn verdict(d: &Diagnosis) -> Verdict {
    use VerdictKind as K;
    let v = |kind, message: String| Verdict { kind, message };
    let name = d
        .path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    if d.file_size == 0 {
        return v(
            K::Empty,
            format!(
                "{name} is empty (0 bytes). The recording is not in this file. If it came from a \
                 memory card, the data may still be on the card: search an image of the card \
                 with `footagefix fix <card image>`."
            ),
        );
    }
    if let Some(u) = d.unfinished {
        return u.verdict(&name);
    }
    if let Some(v) = contents_verdict(d, &name) {
        return v;
    }
    if let Some(v) = checked_container_verdict(d, &name) {
        return v;
    }
    if d.nothing_recorded {
        return v(
            K::Empty,
            if d.mp4.is_some() {
                format!(
                    "{name} has a file header but no recorded data. The data is not in this file."
                )
            } else {
                format!(
                    "{name} holds only zero bytes where the recording should be. The data is not \
                     in this file. Search the card it came from (`footagefix fix <card image>`)."
                )
            },
        );
    }
    if d.data_elsewhere() {
        return v(
            K::Unsupported,
            format!(
                "{name} holds only an index. It says that the video is in another file, so \
                 FootageFix cannot check it."
            ),
        );
    }
    if d.holds_unknown_data() {
        return v(
            K::Unsupported,
            format!(
                "{name} holds data that FootageFix does not recognize, so it cannot tell whether \
                 this is a damaged video."
            ),
        );
    }
    match d.container {
        Container::Image => {
            return v(K::NotAVideo, format!("{name} is a photo, not a video."));
        }
        Container::CardImage => return card_verdict(&d.path),
        Container::Headerless => {
            let codec = d
                .video
                .as_ref()
                .map_or("video".to_string(), |v| format!("{} video", v.codec));
            let start = if d.head_zero_bytes >= 4096 {
                format!(
                    "The first {:.1} MB of {name} are zeros: the file header and index were \
                     lost.",
                    d.head_zero_bytes as f64 / 1e6
                )
            } else {
                format!("{name} has no file header: it starts directly with media data.")
            };
            return v(
                K::MissingIndex,
                format!(
                    "{start} The data after it looks like {codec} frames, so most of the \
                     recording is probably still there. Rebuilding it needs a healthy clip \
                     from the same camera with the same settings."
                ),
            );
        }
        Container::Unknown => {
            return v(
                K::NotAVideo,
                format!("{name} is not a video file FootageFix recognizes."),
            );
        }
        Container::Mxf => {
            return v(
                K::Unsupported,
                match d.contents.as_ref().and_then(|f| f.obstacle.as_ref()) {
                    Some(why) => {
                        format!("{name} is an MXF video. FootageFix cannot repair it: {why}.")
                    }
                    None => format!("{name} is an MXF video that FootageFix cannot check."),
                },
            );
        }
        Container::MpegTs | Container::MpegPs => {
            return v(
                K::Unsupported,
                format!(
                    "{name} is an {}. These streams need no index: a player such as VLC opens \
                     them, and a cut-off file plays up to the cut.",
                    d.container.describe()
                ),
            );
        }
        Container::Asf | Container::Flv | Container::Ogg => {
            return v(
                K::Unsupported,
                format!(
                    "{name} is a {}. FootageFix cannot check or repair these yet; a player \
                     with its own decoders, such as VLC, opens them.",
                    d.container.describe()
                ),
            );
        }
        Container::Avi | Container::Matroska | Container::WebM => {
            let what = d.container.describe();
            return v(
                K::Unsupported,
                format!(
                    "{name} is {} {what} that FootageFix could not read to its end.",
                    article(what)
                ),
            );
        }
        Container::R3d => {
            return v(
                K::Unsupported,
                format!("{name} is a RED camera file. FootageFix cannot repair R3D files."),
            );
        }
        Container::RawH264 | Container::RawHevc => {
            return v(
                K::Unsupported,
                format!(
                    "{name} is a {}. Nothing is missing from the stream itself; it needs a \
                     container to play in most players.",
                    d.container.describe()
                ),
            );
        }
        _ => {}
    }
    let what = what_it_is(d);
    if let Some(c) = &d.canon {
        let lost_tail = if d.tail_zero_bytes > 0 {
            " The end of the file is empty (zeros): the camera reserved the space but never \
             wrote it."
        } else {
            ""
        };
        let _ = c;
        return v(
            K::MissingIndex,
            format!(
                "This is an unfinished Canon recording ({what}). The camera stopped before it \
                 wrote the index that players need. The video is still in the file, and \
                 Canon's recovery index lists every frame, so it can be rebuilt.{lost_tail}"
            ),
        );
    }
    let Some(m) = &d.mp4 else {
        return v(
            K::NotAVideo,
            format!("{name} is not a video file FootageFix recognizes."),
        );
    };
    if d.container == Container::CanonDat {
        return v(
            K::Unsupported,
            "This is an unfinished Canon recording from a body that does not write a recovery \
             index (repi), such as the EOS R or M50 Mark II. FootageFix cannot rebuild these yet. \
             Keep the file unchanged."
                .into(),
        );
    }
    if let Some(zeros) = m.lost_start {
        let start = if zeros >= 4096 {
            format!("The first {} of {name} are zeros", bytes_text(zeros))
        } else {
            format!("The start of {name} is damaged")
        };
        return if m.moov == MoovState::Present {
            v(
                K::DamagedData,
                if only_the_first_moments(m, zeros, d.file_size) {
                    format!(
                        "{start}, so no player can open it. Its index at the end of the file is \
                         still there and says where every picture is. Only the first moments are \
                         lost."
                    )
                } else {
                    format!(
                        "{start}, so no player can open it. Its index at the end of the file is \
                         still there and says where every picture is."
                    )
                },
            )
        } else {
            v(
                K::MissingIndex,
                format!(
                    "{start}: the file header and the decoder settings were lost. The rest of \
                     this {what} is still there, and small indexes in it say where every picture \
                     is. Rebuilding it needs the settings of a healthy clip from the same camera \
                     or app, unless the recording repeats them."
                ),
            )
        };
    }
    match m.moov {
        MoovState::Present => {
            if m.fragmented && !m.last_fragment_complete {
                return v(
                    K::Truncated,
                    format!(
                        "This {what} was cut off inside its last fragment. Everything before it \
                         should play."
                    ),
                );
            }
            if m.samples_past_end > 0 {
                let lost = d
                    .video_track()
                    .map(|t| t.seconds - t.seconds_in_file)
                    .unwrap_or(0.0);
                // The most any track lost: sound can end after the last picture.
                let lost_any = m
                    .tracks
                    .iter()
                    .map(|t| t.seconds - t.seconds_in_file)
                    .fold(0.0_f64, f64::max);
                let start_damaged = d.decode.vlc.as_ref().is_some_and(|r| {
                    matches!(&r.plays, crate::playability::Plays::No { reason } if reason.is_damage())
                });
                if lost_any < MINOR_SECONDS
                    && d.decode.last_frames.is_some_and(|n| n > 0)
                    && !start_damaged
                {
                    let part = if lost < 0.001 {
                        "sound"
                    } else {
                        "video and sound"
                    };
                    return v(
                        K::MinorFault,
                        format!(
                            "This {what} plays to its end. Only the last {} of {part} is missing \
                             (its index lists {} samples past the end of the file). A repair can \
                             tidy the end, but it is optional.",
                            secs_fine(lost_any),
                            m.samples_past_end,
                        ),
                    );
                }
                return v(
                    K::Truncated,
                    format!(
                        "This {what} ends early: its index lists {} samples past the end of the \
                         file (about {} of video). The rest can be rebuilt without them.",
                        m.samples_past_end,
                        secs(lost)
                    ),
                );
            }
            if m.offsets_wrapped {
                return v(
                    K::DamagedIndex,
                    format!(
                        "This {what} is larger than 4 GiB but its index uses 32-bit offsets, so \
                         every position past 4 GiB points to the wrong place. It can be fixed by \
                         rewriting the index."
                    ),
                );
            }
            if !m.tracks.iter().any(|t| t.handler.0 == *b"vide") {
                return v(
                    K::NotAVideo,
                    format!("{name} has no video track (it may be an audio-only file)."),
                );
            }
            if let Some(c) = m.data_check.as_ref().filter(|c| c.is_damaged()) {
                return v(K::DamagedData, damaged_data_message(&what, c));
            }
            if let Some(first) = m.lost_fragments.first() {
                let seconds: f64 = m.lost_fragments.iter().map(|l| l[1] - l[0]).sum();
                return v(
                    K::DamagedData,
                    format!(
                        "This {what} has a hole at {}: about {} of video is damaged. Players stop \
                         there. FootageFix can write a copy that goes on after it.",
                        secs(first[0]),
                        secs(seconds)
                    ),
                );
            }
            if d.decode.first_frame_decodes == Some(false) {
                let e = d.decode.decode_error.clone().unwrap_or_default();
                return v(
                    K::DamagedData,
                    format!(
                        "This {what} has a complete index, but its first frame does not decode \
                         here ({e})."
                    ),
                );
            }
            if d.decode.hardware_unlikely {
                return v(
                    K::HealthyButHard,
                    "This file is not broken, but this computer has no hardware decoder for its \
                     video at this picture size and frame rate, so it may stutter here. Open it \
                     in software that decodes it in hardware, or make an editable copy (for \
                     example ProRes)."
                        .into(),
                );
            }
            v(
                K::Healthy,
                format!(
                    "This {what} looks healthy: its index is complete and lists {} track(s). It \
                     does not need repairing.",
                    m.tracks.len()
                ),
            )
        }
        MoovState::Absent if m.fragmented => v(
            K::MissingIndex,
            format!(
                "This {what} is a fragmented recording whose header (moov) is missing. Its \
                 fragments are still in the file."
            ),
        ),
        MoovState::Absent => v(
            K::MissingIndex,
            format!(
                "This {what} was cut off before its index (moov) was written. The video \
                 data is still in the file. Rebuilding it needs a healthy clip from the same \
                 camera with the same settings (resolution, frame rate, codec)."
            ),
        ),
        MoovState::Truncated => v(
            K::MissingIndex,
            format!(
                "This {what} was cut off inside its index (moov), which is at the end of the \
                 file. The video data before it is still there."
            ),
        ),
        MoovState::Damaged => v(
            K::DamagedIndex,
            format!(
                "This {what} has an index (moov) that cannot be read: {}.",
                m.moov_error.as_deref().unwrap_or("unknown error")
            ),
        ),
    }
}

/// The verdict for a complete index that points at damaged data.
fn damaged_data_message(what: &str, c: &datacheck::DataCheck) -> String {
    let video: Vec<_> = c.spans.iter().filter(|s| s.handler.0 == *b"vide").collect();
    let frames: u64 = video.iter().map(|s| (s.last - s.first + 1) as u64).sum();
    let place = match video.first() {
        Some(s) if video.len() == 1 => format!(" at {}", secs(s.start_seconds)),
        Some(_) => format!(" in {} places", video.len()),
        None => String::new(),
    };
    let what_lost = if frames > 0 {
        format!("{frames} video frame(s){place}")
    } else {
        format!("{} audio packet(s)", c.damaged_samples)
    };
    format!(
        "This {what} has a complete index, but {what_lost} point to data that is damaged \
         ({}). Players freeze, smear or stop there. FootageFix can write a copy that leaves the \
         damaged part out and keeps the sound in sync.",
        video
            .first()
            .copied()
            .or(c.spans.first())
            .map_or("unreadable data", |s| s.reason.as_str())
    )
}

/// In-camera and vendor-tool advice for the diagnosed camera.
fn advice(d: &Diagnosis) -> Vec<Advice> {
    if d.is_healthy() || matches!(d.verdict.kind, VerdictKind::NotAVideo) {
        return Vec::new();
    }
    let has = |v: &str| d.vendors.iter().any(|h| h.vendor == v);
    let mut out = Vec::new();
    let mut add = |vendor: &str, message: &str, before_offload: bool| {
        out.push(Advice {
            vendor: vendor.into(),
            message: message.into(),
            before_offload,
        })
    };
    if has("Sony") {
        add(
            "Sony",
            "If this was recorded on a Sony pro camcorder (FX6, FX9, F55, PMW), put the card \
             back in the camera and accept \"Restore Media\" when it starts. Do this before you \
             copy anything off: after offload the camera can no longer restore the clip.",
            true,
        );
    }
    if has("Panasonic") {
        add(
            "Panasonic",
            "Panasonic GH6, GH7, S5II and S5IIX can repair MOV and Apple ProRes recordings in the \
             camera (Playback, Edit Image, Video Repair). It does not work for MP4 recordings. \
             Use the same camera, with free space on the card.",
            true,
        );
    }
    if has("GoPro") {
        add(
            "GoPro",
            "Put the card back in the GoPro and turn it on. If it shows the SOS or repair icon, \
             press any button and the camera repairs the file.",
            true,
        );
    }
    if has("DJI") {
        add(
            "DJI",
            "Put the card back in the drone and switch it off and on: many DJI drones restore an \
             interrupted file at start-up. The last 2 to 3 seconds are usually lost. The .LRF \
             file next to it is a low-resolution copy.",
            true,
        );
    }
    if has("Atomos") {
        add(
            "Atomos",
            "Put the drive back in the Atomos recorder: on restart or playback it offers to \
             recover the file (all but the last few seconds).",
            true,
        );
    }
    if has("Insta360") {
        add(
            "Insta360",
            "Insta360 offers a free official tool, Insta360 File Repair. For .insv files it \
             needs a healthy clip from the same camera.",
            false,
        );
    }
    if has("RED") || d.container == Container::R3d {
        add(
            "RED",
            "Use REDUNDEAD, RED's free recovery tool, then trim in REDCINE-X.",
            false,
        );
    }
    if has("ARRI") {
        add(
            "ARRI",
            "Finish the MXF with ARRI Reference Tool CLI: art-cmd copy --input <file>.mxf \
             --output <new>.mxf",
            false,
        );
    }
    out
}

/// True when the bytes before the first frame look like PCM audio: at least 4 KiB, and the
/// last 64 KiB (or all of them) pass the audio statistics for a common frame size (16- or
/// 24-bit, mono to quad).
fn pcm_before(b: &[u8]) -> bool {
    if b.len() < 4096 {
        return false;
    }
    let tail = &b[b.len().saturating_sub(64 << 10)..];
    [2u32, 4, 6, 8, 12]
        .iter()
        .any(|&fb| crate::scan::meta::pcm_like(tail, fb))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(bytes: &[u8], name: &str) -> Diagnosis {
        diagnose_source(
            Path::new(name),
            bytes,
            &DiagnoseOptions {
                decode_check: false,
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn empty_and_zero_files() {
        let d = diag(&[], "a.mp4");
        assert_eq!(d.verdict.kind, VerdictKind::Empty);
        let d = diag(&vec![0u8; 3 << 20], "b.mp4");
        assert_eq!(d.container, Container::Empty);
        assert_eq!(d.verdict.kind, VerdictKind::Empty);
        assert_eq!(d.tail_zero_bytes, 3 << 20);
    }

    /// Coded pictures hold short rows that read as H.264 by chance. Behind a blank start they must not
    /// hide the AV1 pictures, which prove themselves.
    #[test]
    fn chance_units_do_not_hide_av1() {
        use crate::scan::framed::tests::{frame, obu, sequence_header};
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut b: Vec<u8> = (0..7 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        b[..64 << 10].fill(0);
        for i in 0..5 {
            let at = (5 << 20) + i * 14;
            b[at..at + 6].copy_from_slice(&[0, 0, 0, 10, 0x41, 0x9a]);
        }
        let start = b.len() as u64;
        for _ in 0..3 {
            b.extend(obu(1, &sequence_header(640, 360)));
            b.extend(frame(0, true, 0, 40_000));
        }
        let d = diag(&b, "a.mp4");
        let codec = d.video.as_ref().map(|v| v.codec.as_str());
        assert_eq!((codec, d.payload_offset), (Some("AV1"), Some(start)));
    }

    #[test]
    fn photos_and_unknown() {
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0];
        jpeg.extend(vec![7u8; 1000]);
        let d = diag(&jpeg, "x.jpg");
        assert_eq!(d.container, Container::Image);
        assert_eq!(d.verdict.kind, VerdictKind::NotAVideo);
        let d = diag(&[9u8; 5000], "x.bin");
        assert_eq!(d.verdict.kind, VerdictKind::NotAVideo);
    }

    #[test]
    fn mp4_without_moov_is_missing_index() {
        let mut f = Atom::leaf(b"ftyp", b"isom\0\0\x02\0isomiso2mp41".to_vec()).to_bytes();
        f.extend_from_slice(&[0, 0, 0, 0]);
        f.extend_from_slice(b"mdat");
        f.extend(vec![0x55u8; 100_000]);
        let d = diag(&f, "phone.mp4");
        assert_eq!(d.container, Container::Mp4);
        assert_eq!(d.mp4.as_ref().unwrap().moov, MoovState::Absent);
        assert_eq!(d.verdict.kind, VerdictKind::MissingIndex);
    }

    /// Length-prefixed H.264 frames: AUD + IDR slice, `n` times.
    fn h264_frames(n: usize) -> Vec<u8> {
        let mut v = Vec::new();
        for _ in 0..n {
            v.extend_from_slice(&[0, 0, 0, 2, 0x09, 0xf0]);
            v.extend_from_slice(&[0, 0, 0, 40, 0x65]);
            v.extend(vec![0x88u8; 39]);
        }
        v
    }

    /// Bytes that look like nothing in particular.
    fn noise(n: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 32) as u8 | 1
            })
            .collect()
    }

    #[test]
    fn frames_far_behind_a_zeroed_head_are_found() {
        let mut f = vec![0u8; 64 << 10];
        f.extend(noise(9 << 20));
        let at = f.len() as u64;
        f.extend(h264_frames(50));
        let d = diag(&f, "lost_header.mov");
        assert_eq!(d.container, Container::Headerless, "{:?}", d.notes);
        assert_eq!(d.payload_offset, Some(at));
        assert_eq!(d.verdict.kind, VerdictKind::MissingIndex);

        // Without the zeros nothing says that this was ever a video.
        let d = diag(&f[64 << 10..], "noise.bin");
        assert_eq!(d.container, Container::Unknown);
    }

    #[test]
    fn canon_index_behind_a_zeroed_head_is_found() {
        let mut f = vec![0u8; 64 << 10];
        f.extend(noise(5 << 20));
        for _ in 0..3 {
            f.extend_from_slice(b"repi");
            f.extend_from_slice(&[20, 0, 0, 0x83]);
            f.extend_from_slice(b"vide");
            f.extend_from_slice(&500u32.to_le_bytes());
            f.extend_from_slice(&4u32.to_le_bytes());
            f.extend(noise(2000));
        }
        let d = diag(&f, "lost_header.mp4");
        assert_eq!(d.container, Container::CanonDat, "{:?}", d.notes);
        assert!(d.canon.is_some());
    }

    #[test]
    fn zeroed_head_with_frames_is_headerless() {
        let mut f = vec![0u8; 5 << 20];
        f.extend(h264_frames(50));
        let d = diag(&f, "lost_header.mov");
        assert_eq!(d.container, Container::Headerless);
        assert_eq!(
            d.head_zero_bytes,
            (5 << 20) + 3,
            "the length prefix starts with zeros"
        );
        assert_eq!(d.payload_offset, Some(5 << 20));
        assert_eq!(d.verdict.kind, VerdictKind::MissingIndex);
        assert_eq!(d.video.as_ref().unwrap().codec, "H.264");
        // One leading zero byte is not a lost header.
        let mut g = vec![0u8];
        g.extend(vec![0x37u8; 10_000]);
        assert_eq!(diag(&g, "x.bin").container, Container::Unknown);
    }

    /// A DJI-style protobuf record: field `key` holding a message of `n` fixed32 fields.
    fn dji_record(key: u8, n: usize) -> Vec<u8> {
        let mut inner = Vec::new();
        for i in 0..n {
            inner.push(0x0d);
            inner.extend((i as u32).wrapping_mul(2_654_435_761).to_be_bytes());
        }
        let mut v = vec![key];
        let mut len = inner.len();
        while len >= 0x80 {
            v.push((len as u8 & 0x7f) | 0x80);
            len >>= 7;
        }
        v.push(len as u8);
        v.extend(inner);
        v
    }

    /// One-NAL HEVC frame of `size` bytes with header `h`.
    fn hevc_frame(h: [u8; 2], size: usize) -> Vec<u8> {
        let mut v = ((size - 4) as u32).to_be_bytes().to_vec();
        v.extend(h);
        v.push(0xaf);
        v.resize(size, 0x5a);
        v
    }

    #[test]
    fn an_unfinished_blackmagic_clip_is_named_and_not_repaired() {
        let mut b = crate::mp4::synth::plain_ftyp(true);
        b.extend([0, 0, 0, 0]);
        b.extend(b"mdat");
        for k in 0..20u8 {
            b.extend(256u32.to_be_bytes());
            b.extend(b"bmdf");
            b.extend([0; 248]);
            b.extend(b"braw");
            b.extend(5008u32.to_be_bytes());
            b.extend((0..5000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 ^ k));
        }
        for bytes in [&b[..], &b[28..]] {
            let dir = tempfile::tempdir().unwrap();
            let p = dir.path().join("A001.braw");
            std::fs::write(&p, bytes).unwrap();
            let d = diagnose(&p).unwrap();
            assert_eq!(d.unfinished, Some(unfinished::Unfinished::BlackmagicRaw));
            assert_eq!(d.verdict.kind, VerdictKind::Unsupported, "{:?}", d.verdict);
            assert!(!d.strategies.iter().any(|s| s.applicability.is_applicable()));
        }
    }

    #[test]
    fn dji_payload_starting_with_metadata_is_headerless() {
        // DJI: protobuf records and a timecode sample first, then HEVC frames whose temporal
        // id alternates (sub-layers), with records between them.
        let mut f = dji_record(0x0a, 30);
        f.extend(dji_record(0x12, 2000));
        f.extend([0, 1, 0xf3, 0xe8]);
        for i in 0..14 {
            let h = match i {
                0 => [0x28, 0x01],
                _ if i % 2 == 1 => [0x02, 0x01],
                _ => [0x00, 0x02],
            };
            f.extend(hevc_frame(h, 24 << 10));
            f.extend(dji_record(0x1a, 9));
            f.extend(dji_record(0x12, 2000));
        }
        let d = diag(&f, "DJI_0001.MP4");
        assert_eq!(d.container, Container::Headerless, "{:?}", d.notes);
        assert_eq!(d.payload_offset, Some(0), "{:?}", d.notes);
        assert_eq!(d.video.as_ref().unwrap().codec, "HEVC");
    }

    #[test]
    fn mdat_size_placeholder_runs_to_the_end() {
        let mut f = Atom::leaf(b"ftyp", b"qt  \0\0\x02\0qt  ".to_vec()).to_bytes();
        f.extend_from_slice(&[0, 0, 0, 8]);
        f.extend_from_slice(b"mdat");
        for _ in 0..3 {
            f.extend_from_slice(&1000u32.to_be_bytes());
            f.extend_from_slice(b"icpf");
            f.extend(vec![0x21u8; 992]);
        }
        let d = diag(&f, "proxy.mov");
        let m = d.mp4.as_ref().unwrap().mdat.as_ref().unwrap();
        assert!(m.size_placeholder);
        assert_eq!(m.payload_in_file, 3000);
        assert_eq!(d.verdict.kind, VerdictKind::MissingIndex);
        assert_eq!(d.video.as_ref().unwrap().codec, "Apple ProRes");
    }

    #[test]
    fn card_image_boot_sector() {
        let mut img = vec![0u8; 1 << 16];
        img[3..11].copy_from_slice(b"EXFAT   ");
        let d = diag(&img, "card.img");
        assert_eq!(d.container, Container::CardImage);
        assert_eq!(d.verdict.kind, VerdictKind::CardImage);
    }

    #[test]
    fn tail_zero_probe_steps_back() {
        let mut f = vec![1u8; 5 << 20];
        let len = f.len();
        for b in &mut f[len - (3 << 20) - 17..] {
            *b = 0;
        }
        let tail = f[len - (1 << 20)..].to_vec();
        assert_eq!(tail_zeros(f.as_slice(), &tail), (3 << 20) + 17);
    }
}
