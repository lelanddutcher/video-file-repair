//! Recovering the sample table of an MP4/MOV whose index (`moov`) is missing.
//!
//! # Background
//!
//! A camera, phone, drone or screen recorder writes the media (`mdat`) while it records and
//! the index (`moov`: where every frame and audio packet is) when it stops. If it never stops
//! cleanly, the index is missing and no player can open the file. The media itself is
//! usually complete. This module finds the samples in it again:
//!
//! - **Video** samples are chains of length-prefixed H.264/HEVC NAL units. Their headers are
//!   checked strictly and grouped into frames ([`video`]).
//! - **AAC** frames between video chunks are recognized by the start of their syntax and the
//!   end marker ([`aac`]).
//! - **PCM** and fixed-size metadata are placed by the layout of a healthy file from the same
//!   device ([`layout`]) or, without one, by their statistics and signatures ([`meta`]).
//! - Bytes that fit nothing are reported as unassigned; the scan resynchronizes on the next
//!   frame that passes the strict checks.
//!
//! The design is described in `docs/design/generic-scan.md`.
//!
//! # Use
//!
//! ```no_run
//! # use std::sync::atomic::AtomicBool;
//! # use footagefix_core::scan::*;
//! # use footagefix_core::mp4::reference::Reference;
//! # use footagefix_core::read_at::FileSource;
//! # fn demo(r: &Reference, broken: &FileSource, mdat: std::ops::Range<u64>) {
//! let tracks = templates_from_reference(r);
//! let layout = learn_layout(r);
//! let input = ScanInput { src: broken, range: mdat, tracks: &tracks, nal_length_size: 0 };
//! let opts = ScanOptions { layout: Some(&layout), ..Default::default() };
//! let out = scan_with(&input, &opts, &mut |_done| {}, &AtomicBool::new(false)).unwrap();
//! # }
//! ```

pub mod aac;
pub mod aac_frame;
pub mod audio;
pub mod avc_check;
mod engine;
pub mod entry;
pub mod eval;
pub(crate) mod first;
pub mod framed;
pub mod layout;
pub mod meta;
pub mod rsv;
pub mod video;
pub mod window;

#[cfg(test)]
mod tests;

use std::ops::Range;
use std::sync::atomic::AtomicBool;

use crate::error::Result;
use crate::fourcc::FourCC;
use crate::mp4::atom::Atom;
use crate::mp4::reference::{Reference, TrackKind};
use crate::read_at::ReadAt;

pub(crate) use entry::pcm_frame_bytes;
pub use entry::{ScanKind, VideoKind};
pub use layout::{
    LayoutModel, TrackLayout, Transition, layout_from_samples, lead_bytes, learn_layout,
    learn_layout_from,
};
pub(crate) use meta::{pcm_like, repi_header};

/// The reference parser's result, under the name the pipeline uses.
pub type ParsedReference = Reference;

/// What the scanner needs to know about one track.
#[derive(Clone, Debug)]
pub struct TrackTemplate {
    /// `hdlr` handler type: `vide`, `soun`, `meta`, `tmcd`, ...
    pub handler: FourCC,
    /// The raw `stsd` sample entry (box header included) with its `avcC`/`hvcC`/`esds`/...
    pub sample_entry: Vec<u8>,
    pub timescale: u32,
    /// Duration of one sample in `timescale` ticks, when constant.
    pub sample_duration: Option<u32>,
    /// Bytes per PCM frame (channels × bytes per sample); `None` for compressed tracks.
    pub pcm_frame_bytes: Option<u32>,
}

/// What to scan.
pub struct ScanInput<'a> {
    pub src: &'a dyn ReadAt,
    /// The bytes that held the `mdat` payload.
    pub range: Range<u64>,
    /// Tracks in output order. `ScannedSample::track` indexes this list.
    pub tracks: &'a [TrackTemplate],
    /// NAL length prefix size (1, 2 or 4); 0 = take it from the video sample entry.
    pub nal_length_size: u8,
}

/// One sample found.
///
/// For PCM tracks one sample covers a whole chunk (a run of PCM frames, `size` a multiple of
/// `pcm_frame_bytes`); expand it with the frame size. Every other sample is one sample of the
/// track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedSample {
    pub track: usize,
    pub offset: u64,
    pub size: u32,
    /// Random access point. Always true for audio and metadata.
    pub keyframe: bool,
    /// Video only: the frame's position in display order (0-based, in frames). Composition
    /// offset of frame `i` (decode order) = `(pts_hint - i + shift) × sample_duration`.
    pub pts_hint: Option<i64>,
}

/// What the scan found.
#[derive(Clone, Debug, Default)]
pub struct ScanOutput {
    /// Samples in file order.
    pub samples: Vec<ScannedSample>,
    /// Byte ranges no track claims (padding, vendor headers, damage, a cut-off last sample).
    pub unassigned: Vec<Range<u64>>,
    /// Plain-language notes for the report.
    pub notes: Vec<String>,
}

/// Optional knowledge that improves a scan.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScanOptions<'a> {
    /// Layout of a healthy file from the same device and mode ([`learn_layout`]).
    pub layout: Option<&'a LayoutModel>,
    /// Treat HEVC CRA pictures as keyframes. Default: what the layout learned, else only
    /// CRA pictures that no RASL picture follows.
    pub cra_is_sync: Option<bool>,
    /// Read buffer size in bytes (default 8 MiB).
    pub buffer_size: usize,
}

/// Scans `input.range` for samples of `input.tracks` without a layout.
pub fn scan(
    input: &ScanInput,
    on_progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<ScanOutput> {
    scan_with(input, &ScanOptions::default(), on_progress, cancel)
}

/// Scans with optional layout knowledge. `on_progress` receives the bytes scanned so far;
/// setting `cancel` stops the scan with [`crate::Error::Cancelled`].
pub fn scan_with(
    input: &ScanInput,
    opts: &ScanOptions,
    on_progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<ScanOutput> {
    let size = input.src.size();
    let range = input.range.start.min(size)..input.range.end.min(size);
    let layout = opts.layout.filter(|l| !l.is_empty());
    // A video track in a codec the scanner cannot walk (VP9, MJPEG, ...): its frames would
    // be read as junk and audio searched for blindly through all of them. Say so instead.
    if let Some(t) = input
        .tracks
        .iter()
        .find(|t| t.handler.0 == *b"vide" && !entry::classify(t).is_video())
    {
        let codec = entry::entry_type(&t.sample_entry)
            .map_or_else(|| "unknown".to_string(), |c| c.to_string());
        return Ok(ScanOutput {
            samples: Vec::new(),
            unassigned: if range.is_empty() {
                vec![]
            } else {
                vec![range]
            },
            notes: vec![format!(
                "video codec {codec} cannot be scanned yet (H.264, HEVC, ProRes and AV1 can)"
            )],
        });
    }
    let mut kinds: Vec<ScanKind> = input.tracks.iter().map(entry::classify).collect();
    for (i, k) in kinds.iter_mut().enumerate() {
        if let ScanKind::Aac(cfg) = k {
            cfg.lead_in = layout
                .and_then(|l| l.tracks.get(i))
                .and_then(|t| t.aac_lead_in)
                .unwrap_or(false);
        }
    }
    let mut video = None;
    if let Some((
        i,
        ScanKind::Video {
            kind,
            config,
            layered,
            dolby,
        },
    )) = kinds.iter().enumerate().find(|(_, k)| k.is_video())
    {
        let mut v =
            video::VideoScanner::new(*kind, config.as_deref(), input.nal_length_size, *layered);
        v.dolby = *dolby;
        if let Some(tl) = layout.and_then(|l| l.tracks.get(i)) {
            if tl.max_sample > 0 {
                let cap = (tl.max_sample as u64 * 4).max(4 << 20);
                v.max_au = cap;
                v.max_nal = cap;
            }
        }
        v.cra_sync = opts.cra_is_sync.or(layout.and_then(|l| l.cra_is_sync));
        video = Some((i, framed::VideoWalker::Nal(v)));
    } else if let Some((
        i,
        ScanKind::Framed {
            kind,
            config,
            width,
            height,
        },
    )) = kinds.iter().enumerate().find(|(_, k)| k.is_video())
    {
        let mut v = framed::FramedScanner::new(*kind, config.as_deref(), *width, *height);
        // A ProRes frame header is checked field by field, and a healthy clip of another
        // picture size or quality has much smaller frames: no size cap from the reference.
        if let Some(tl) = layout
            .and_then(|l| l.tracks.get(i))
            .filter(|_| *kind == framed::FramedKind::Av1)
        {
            if tl.max_sample > 0 {
                v.max_frame = (tl.max_sample as u64 * 4).max(4 << 20);
            }
        }
        video = Some((i, framed::VideoWalker::Framed(v)));
    }
    let cap = if opts.buffer_size == 0 {
        window::DEFAULT_CAPACITY
    } else {
        opts.buffer_size
    };
    let w = window::Window::new(input.src, cap);
    let mut out = engine::Engine::new(w, range, kinds, layout, video, cancel, on_progress).run()?;
    if input.tracks.iter().any(|t| entry::classify(t).is_video())
        && !out
            .samples
            .iter()
            .any(|s| input.tracks[s.track].handler.0 == *b"vide")
    {
        out.notes
            .push("no video frame was found (wrong reference, or the data is not video)".into());
    }
    Ok(out)
}

/// The raw first sample entry of a track's `stsd`.
fn first_entry(trak: &Atom) -> Option<Vec<u8>> {
    let stsd = trak
        .find(&[b"mdia", b"minf", b"stbl", b"stsd"])?
        .payload()?;
    let size = u32::from_be_bytes(stsd.get(8..12)?.try_into().ok()?) as usize;
    if size < 16 {
        return None;
    }
    stsd.get(8..8 + size).map(<[u8]>::to_vec)
}

/// Track templates from a healthy file of the same device and mode, in the reference's
/// track order.
pub fn templates_from_reference(reference: &Reference) -> Vec<TrackTemplate> {
    reference
        .tracks
        .iter()
        .map(|t| {
            let entry = first_entry(reference.trak(t)).unwrap_or_default();
            // The entry's own frame size first: QuickTime v1 entries keep the real one in an
            // extension (ffmpeg's `in24` says 16 bits in the base fields).
            let pcm = match (t.kind, &t.audio) {
                (TrackKind::PcmAudio, Some(a)) => entry::pcm_frame_bytes(&entry, t.codec)
                    .or_else(|| entry::frame_bytes(a.channels, a.bits_per_sample))
                    .or((t.fixed_sample_size > 0).then_some(t.fixed_sample_size)),
                _ => None,
            };
            TrackTemplate {
                handler: t.handler,
                sample_entry: entry,
                timescale: t.timescale,
                sample_duration: Some(t.sample_delta),
                pcm_frame_bytes: pcm,
            }
        })
        .collect()
}

/// The scanner as the repair pipeline's `generic_scan` strategy uses it
/// ([`crate::pipeline::UnindexedScanner`]).
///
/// It converts the pipeline's track templates, learns the chunk layout from the reference
/// clip when the pipeline passes one, scans, and converts the result back. The pipeline
/// computes display order itself, so `pts_hint` is not passed on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scanner;

impl crate::pipeline::UnindexedScanner for Scanner {
    fn name(&self) -> &'static str {
        "generic scan"
    }

    fn scan(
        &self,
        input: &crate::pipeline::generic::ScanInput,
        events: &mut dyn FnMut(crate::pipeline::generic::ScanProgress),
        cancel: &AtomicBool,
    ) -> Result<crate::pipeline::generic::ScanOutput> {
        use crate::pipeline::generic as pg;
        if let Some(out) = rsv::scan(input, events, cancel) {
            return out;
        }
        let tracks: Vec<TrackTemplate> = input
            .tracks
            .iter()
            .map(|t| TrackTemplate {
                handler: t.handler,
                sample_entry: t.sample_entry.clone(),
                timescale: t.timescale,
                sample_duration: t.sample_duration.filter(|&d| d > 0),
                // The pipeline cuts PCM runs with this same frame size.
                pcm_frame_bytes: t.pcm_frame_bytes,
            })
            .collect();
        let layout = input
            .reference
            .map(|r| match crate::read_at::FileSource::open(&r.path) {
                Ok(src) => learn_layout_from(r, &src),
                Err(_) => learn_layout(r),
            });
        let opts = ScanOptions {
            layout: layout.as_ref(),
            ..Default::default()
        };
        let own = ScanInput {
            src: input.src,
            range: input.range.clone(),
            tracks: &tracks,
            nal_length_size: input.nal_length_size,
        };
        let total = input.range.end.saturating_sub(input.range.start);
        let out = scan_with(
            &own,
            &opts,
            &mut |done| events(pg::ScanProgress { done, total }),
            cancel,
        )?;
        Ok(pg::ScanOutput {
            samples: out
                .samples
                .into_iter()
                .map(|s| pg::ScannedSample {
                    track: s.track,
                    offset: s.offset,
                    size: s.size,
                    keyframe: s.keyframe,
                    time_hint: None,
                })
                .collect(),
            unassigned: out.unassigned,
            notes: out.notes,
            ..Default::default()
        })
    }
}
