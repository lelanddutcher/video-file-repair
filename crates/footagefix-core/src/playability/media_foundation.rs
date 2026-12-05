//! The Windows check: Media Foundation, the library that Media Player, Photos and Films & TV
//! use, opens the file and decodes its first and last second.
//!
//! It runs in the same kind of helper process as the Apple check (`apple.rs`), started with
//! `__footagefix_avprobe mf`, and gives the same [`Report`]. [`apple::result`] reads it for the
//! `windows_media` family. Windows decodes HEVC, AV1 and VP9 only with a Store extension; a
//! track Media Foundation finds no decoder for, in one of these codecs, gives "needs the …
//! extension".

use std::path::Path;

#[cfg(windows)]
use super::apple::Report;
use super::apple::{self, Mode};
use super::{FamilyResult, PlayerFamily};

/// The `windows_media` result for a file. `None` on systems without Media Foundation, or when
/// no helper program is known.
pub fn check(path: &Path, vlc: Option<&FamilyResult>) -> Option<FamilyResult> {
    if !cfg!(windows) || !apple::helper_known() {
        return None;
    }
    let r = apple::ask(path, Mode::MediaFoundation)?;
    Some(apple::result(PlayerFamily::WindowsMedia, &r, vlc, None))
}

/// The Media Foundation calls. Only the helper process runs them.
#[cfg(windows)]
pub fn probe(path: &Path) -> Report {
    engine::probe(path)
}

#[cfg(windows)]
mod engine {
    use std::path::Path;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use windows::Win32::Media::MediaFoundation::{
        IMFSourceReader, MF_E_TOPO_CODEC_NOT_FOUND, MF_MT_FRAME_RATE, MF_MT_MAJOR_TYPE,
        MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_MEDIASOURCE,
        MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFAudioFormat_PCM,
        MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video,
        MFSTARTUP_FULL, MFStartup, MFVideoFormat_NV12,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::core::{GUID, HSTRING};

    use crate::playability::apple::{Report, Span, TrackReport};

    /// 100-nanosecond units, Media Foundation's time.
    const SECOND: i64 = 10_000_000;
    /// One read gives up after this long.
    const READ_LIMIT: Duration = Duration::from_secs(20);

    fn describe(e: &windows::core::Error) -> String {
        format!("{:#010x}: {}", e.code().0 as u32, e.message().trim())
    }

    /// A Media Foundation subtype's name. Video subtypes are four-letter codes in the first
    /// part of the GUID; Media Foundation's own codes read little-endian (`H264`), codes it
    /// copies from a MOV or MP4 sample entry read big-endian (`CFHD`). Sound subtypes are
    /// wave-format numbers.
    fn codec(g: &GUID, video: bool) -> String {
        if !video {
            return match g.data1 {
                0x1610 => "aac",
                0x0001 => "lpcm",
                0x0003 => "float",
                0x0055 => "mp3",
                0x0050 => "mp2",
                0x2000 | 0xe06d802c => "ac-3",
                0xa7fb87af => "ec-3",
                0xf1ac => "flac",
                0x704f => "opus",
                0x6c61 => "alac",
                0x0161 | 0x0162 | 0x0163 => "wma",
                n => return format!("{n:#x}"),
            }
            .into();
        }
        const OWN: [&str; 16] = [
            "H264", "HEVC", "HEVS", "AV01", "VP90", "VP80", "MP4V", "MJPG", "MP43", "WMV1", "WMV2",
            "WMV3", "WVC1", "MPG1", "M4S2", "H263",
        ];
        let text = |b: [u8; 4]| -> String {
            b.iter()
                .map(|&c| {
                    if c.is_ascii_graphic() || c == b' ' {
                        c as char
                    } else {
                        '?'
                    }
                })
                .collect()
        };
        let le = text(g.data1.to_le_bytes());
        if OWN.contains(&le.to_ascii_uppercase().as_str()) {
            le
        } else {
            text(g.data1.to_be_bytes())
        }
    }

    fn started() -> Result<(), String> {
        static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
        STARTED
            .get_or_init(|| {
                // SAFETY: plain Windows calls, once per process.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    MFStartup(MF_VERSION, MFSTARTUP_FULL)
                        .map_err(|e| format!("Media Foundation did not start: {}", describe(&e)))
                }
            })
            .clone()
    }

    /// Selects only stream `i` and asks for decoded output: NV12 pictures or PCM sound. This
    /// makes Windows find a decoder; `false` when it has none.
    unsafe fn decode_to_raw(reader: &IMFSourceReader, i: u32, video: bool) -> Result<(), String> {
        unsafe {
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader
                .SetStreamSelection(i, true)
                .map_err(|e| describe(&e))?;
            let t = MFCreateMediaType().map_err(|e| describe(&e))?;
            let (major, sub) = if video {
                (MFMediaType_Video, MFVideoFormat_NV12)
            } else {
                (MFMediaType_Audio, MFAudioFormat_PCM)
            };
            t.SetGUID(&MF_MT_MAJOR_TYPE, &major)
                .map_err(|e| describe(&e))?;
            t.SetGUID(&MF_MT_SUBTYPE, &sub).map_err(|e| describe(&e))?;
            reader
                .SetCurrentMediaType(i, None, &t)
                .map_err(|e| describe(&e))
        }
    }

    /// Reads stream `i` from `from` for `len` (100-ns units).
    unsafe fn read(reader: &IMFSourceReader, i: u32, from: i64, len: i64) -> Span {
        let t0 = Instant::now();
        let mut span = Span {
            seconds: len as f64 / SECOND as f64,
            ..Span::default()
        };
        unsafe {
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            let _ = reader.SetStreamSelection(i, true);
            if let Err(e) = reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(from)) {
                span.error = Some(describe(&e));
                return span;
            }
            loop {
                if t0.elapsed() > READ_LIMIT {
                    span.error = Some("the read took too long".into());
                    break;
                }
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample = None;
                if let Err(e) = reader.ReadSample(
                    i,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                ) {
                    span.error = Some(describe(&e));
                    break;
                }
                if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    span.error = Some("the reader reported an error".into());
                    break;
                }
                if sample.is_some() {
                    span.frames += 1;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || ts >= from + len {
                    break;
                }
            }
        }
        span.ms = t0.elapsed().as_millis() as u64;
        span
    }

    pub fn probe(path: &Path) -> Report {
        let mut r = Report::default();
        if let Err(e) = started() {
            r.error = Some(e);
            return r;
        }
        // SAFETY: Media Foundation calls on objects this function owns.
        unsafe {
            let url = HSTRING::from(path.as_os_str());
            let reader = match MFCreateSourceReaderFromURL(&url, None) {
                Ok(x) => x,
                Err(e) => {
                    r.error = Some(describe(&e));
                    return r;
                }
            };
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|v| u64::try_from(&v).ok())
                .unwrap_or(0) as i64;
            r.seconds = duration as f64 / SECOND as f64;
            let mut streams = Vec::new();
            let mut i = 0u32;
            while let Ok(t) = reader.GetNativeMediaType(i, 0) {
                let major = t.GetGUID(&MF_MT_MAJOR_TYPE).unwrap_or_default();
                let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                let fps = t
                    .GetUINT64(&MF_MT_FRAME_RATE)
                    .ok()
                    .map(|v| ((v >> 32) as f64, (v & 0xffff_ffff) as f64))
                    .filter(|(_, d)| *d > 0.0)
                    .map_or(0.0, |(n, d)| n / d);
                let kind = if major == MFMediaType_Video {
                    "video"
                } else if major == MFMediaType_Audio {
                    "audio"
                } else {
                    "other"
                };
                streams.push((i, kind));
                r.tracks.push(TrackReport {
                    kind: kind.into(),
                    codec: codec(&sub, kind == "video"),
                    decodable: true,
                    fps,
                    width: 0.0,
                    height: 0.0,
                    hardware: None,
                    head: None,
                    tail: None,
                });
                i += 1;
            }
            r.opened = !r.tracks.is_empty();
            r.playable = r.opened;
            for kind in ["video", "audio"] {
                let Some(&(i, _)) = streams.iter().find(|(_, k)| *k == kind) else {
                    continue;
                };
                let t = &mut r.tracks[i as usize];
                match decode_to_raw(&reader, i, kind == "video") {
                    Err(e)
                        if e.starts_with(&format!(
                            "{:#010x}",
                            MF_E_TOPO_CODEC_NOT_FOUND.0 as u32
                        )) || e.contains("0xc00d36b4") =>
                    {
                        t.decodable = false;
                    }
                    Err(e) => {
                        t.head = Some(Span {
                            error: Some(e),
                            ..Span::default()
                        });
                    }
                    Ok(()) => {
                        let one = SECOND.min(duration.max(0));
                        t.head = Some(read(&reader, i, 0, one));
                        t.tail = Some(read(&reader, i, (duration - one).max(0), one));
                    }
                }
            }
        }
        r
    }
}
