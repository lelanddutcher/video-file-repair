//! The "VLC and similar players" check: ffprobe lists the streams, and ffmpeg decodes the first
//! second and the last two seconds. VLC, mpv, IINA and most media-server apps use ffmpeg's
//! decoders, so a clean decode here is strong evidence that they play the file. It is not a
//! proof: VLC's own container readers differ from ffmpeg's for MP4, MKV and transport streams.
//!
//! The check runs for every container, not only MP4 and MOV. Its messages are sorted
//! ([`crate::ffmpeg::classify_line`]): a missing decoder or container reader gives "unknown",
//! never "damaged".

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Serialize;

use super::{
    Coverage, FamilyResult, Issue, PlayerFamily, Plays, Probe, Reason, Source, WhyUnknown,
};
use crate::ffmpeg::{self, LineClass};

/// Bumped when the check changes, so cached results are made again.
pub const PROBE_VERSION: u32 = 1;

/// Each decode run gives up after this long; a run that does not finish is "unknown".
const LIMIT: Duration = Duration::from_secs(20);

/// The streams ffprobe found.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Streams {
    /// ffprobe's container name (`matroska,webm`, `mpegts`, `mov,mp4,m4a,3gp,3g2,mj2`).
    pub format: String,
    pub duration: Option<f64>,
    pub video: Option<VideoStream>,
    /// Sound codecs (`aac`, `ac3`).
    pub audio: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct VideoStream {
    /// ffmpeg's codec name (`h264`, `hevc`, `vp9`, `dvvideo`).
    pub codec: String,
    /// The codec tag as written (`hvc1`, `avc1`), when the container has one.
    pub tag: Option<String>,
    pub profile: Option<String>,
    pub width: u32,
    pub height: u32,
    /// `4:2:0`, `4:2:2`, `4:4:4`, from the pixel format.
    pub chroma: Option<String>,
    pub bit_depth: Option<u32>,
    /// The length the container's header states (its frame count over its frame rate).
    pub stated_seconds: Option<f64>,
    /// The length of the video that is there.
    pub seconds: Option<f64>,
}

/// A rate written as `30000/1001`.
fn rate(r: &str) -> Option<f64> {
    let (n, d) = r.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (n > 0.0 && d > 0.0).then(|| n / d)
}

/// The playability codec name of an ffmpeg codec name (see [`super::video_codec`]).
pub fn codec_of(ffmpeg_codec: &str) -> Option<&'static str> {
    Some(match ffmpeg_codec {
        "h264" => "h264",
        "hevc" => "hevc",
        "prores" => "prores",
        "av1" => "av1",
        "vp9" => "vp9",
        "vp8" => "vp8",
        "mpeg4" | "msmpeg4v1" | "msmpeg4v2" | "msmpeg4v3" => "mpeg4",
        "mjpeg" => "mjpeg",
        "dnxhd" => "dnxhd",
        "cfhd" => "cineform",
        "dvvideo" => "dv",
        "mpeg2video" | "mpeg1video" => "mpeg2",
        "h263" | "flv1" => "h263",
        "wmv1" | "wmv2" | "wmv3" | "vc1" => "wmv",
        "theora" => "theora",
        _ => return None,
    })
}

/// Chroma and bit depth from an ffmpeg pixel format (`yuv422p10le`).
fn pix_fmt_facts(p: &str) -> (Option<String>, Option<u32>) {
    let chroma = if p.contains("444") || p.starts_with("gbr") || p.starts_with("rgb") {
        Some("4:4:4")
    } else if p.contains("422") || p.contains("yuyv") || p.contains("uyvy") {
        Some("4:2:2")
    } else if p.contains("420")
        || p.starts_with("nv12")
        || p.starts_with("p010")
        || p.contains("411")
    {
        Some(if p.contains("411") { "4:1:1" } else { "4:2:0" })
    } else {
        None
    };
    let depth = ["16", "14", "12", "10", "9"]
        .iter()
        .find(|d| p.contains(&format!("p{d}")) || p.starts_with(&format!("p0{d}")))
        .and_then(|d| d.parse().ok())
        .or(chroma.map(|_| 8));
    (chroma.map(str::to_string), depth)
}

/// Parses `ffprobe -print_format json -show_streams -show_format` output.
pub fn parse_streams(json: &str) -> Option<Streams> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let format = v["format"]["format_name"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let duration = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok());
    let mut s = Streams {
        format,
        duration,
        ..Streams::default()
    };
    for st in v["streams"].as_array()? {
        match st["codec_type"].as_str() {
            Some("video") if s.video.is_none() => {
                // A cover picture is not the video.
                if st["disposition"]["attached_pic"].as_i64() == Some(1) {
                    continue;
                }
                let pix = st["pix_fmt"].as_str().unwrap_or_default();
                let (chroma, bit_depth) = pix_fmt_facts(pix);
                let tag = st["codec_tag_string"]
                    .as_str()
                    .filter(|t| t.chars().all(|c| c.is_ascii_graphic() || c == ' '))
                    .filter(|t| t.len() == 4)
                    .map(str::to_string);
                s.video = Some(VideoStream {
                    codec: st["codec_name"].as_str().unwrap_or("none").to_string(),
                    tag,
                    profile: st["profile"].as_str().map(str::to_string),
                    width: st["width"].as_u64().unwrap_or(0) as u32,
                    height: st["height"].as_u64().unwrap_or(0) as u32,
                    chroma,
                    bit_depth: st["bits_per_raw_sample"]
                        .as_str()
                        .and_then(|b| b.parse().ok())
                        .or(bit_depth),
                    stated_seconds: st["nb_frames"]
                        .as_str()
                        .and_then(|n| n.parse::<f64>().ok())
                        .zip(
                            st["avg_frame_rate"]
                                .as_str()
                                .and_then(rate)
                                .or_else(|| st["r_frame_rate"].as_str().and_then(rate)),
                        )
                        .map(|(n, r)| n / r),
                    seconds: st["duration"].as_str().and_then(|s| s.parse::<f64>().ok()),
                });
            }
            Some("audio") => s
                .audio
                .push(st["codec_name"].as_str().unwrap_or("none").to_string()),
            _ => {}
        }
    }
    Some(s)
}

/// The streams of a file. `Err` holds ffprobe's error text when it could not read the file;
/// `None` when there is no ffprobe.
pub fn streams(path: &Path) -> Option<Result<Streams, String>> {
    let probe = ffmpeg::ffprobe_path()?;
    let out = ffmpeg::run_with_timeout(
        Command::new(probe)
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_streams",
                "-show_format",
            ])
            .arg(path),
        LIMIT,
    );
    Some(match out {
        Ok(o) if o.status.success() => parse_streams(&String::from_utf8_lossy(&o.stdout))
            .ok_or_else(|| "ffprobe printed nothing readable".to_string()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e),
    })
}

/// One decode run: its class and deciding line, and the video frames it output.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub class: Option<LineClass>,
    pub line: Option<String>,
    pub frames: Option<u64>,
    /// The run did not finish (time limit) or could not start.
    pub stopped: Option<String>,
}

fn decode(path: &Path, tail: bool, video_only: bool) -> Option<Run> {
    let ff = ffmpeg::ffmpeg_path()?;
    let mut c = Command::new(ff);
    c.args(["-nostdin", "-hide_banner", "-v", "error"]);
    if tail {
        c.args(["-sseof", "-2"]);
    }
    c.arg("-i").arg(path);
    if !tail {
        c.args(["-t", "1"]);
    }
    c.args(["-map", "0:v:0?"]);
    if !video_only {
        c.args(["-map", "0:a:0?"]);
    }
    c.args(["-nostats", "-progress", "pipe:1", "-f", "null", "-"]);
    Some(match ffmpeg::run_with_timeout(&mut c, LIMIT) {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stderr);
            // A decode that seeks starts without its reference frames. ffmpeg then also prints
            // a generic summary for each packet it dropped; with seek noise before it, that
            // summary is noise too.
            let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            let noisy = tail && all.iter().any(|l| ffmpeg::is_seek_noise(l));
            let lines: Vec<&str> = all
                .into_iter()
                .filter(|l| !(tail && ffmpeg::is_seek_noise(l)))
                .filter(|l| {
                    !(noisy
                        && l.to_ascii_lowercase()
                            .contains("decoding error: invalid data found when processing input"))
                })
                .collect();
            let class = ffmpeg::classify_lines(lines.iter().copied());
            let line = class.and_then(|k| {
                lines
                    .iter()
                    .find(|l| ffmpeg::classify_line(l) == k)
                    .map(|l| l.to_string())
            });
            let frames = String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| l.strip_prefix("frame="))
                .filter_map(|v| v.trim().parse().ok())
                .next_back();
            Run {
                class,
                line,
                frames,
                stopped: None,
            }
        }
        Err(e) => Run {
            class: None,
            line: None,
            frames: None,
            stopped: Some(e),
        },
    })
}

/// The file length a container's header states, for containers that write one: AVI (the
/// first RIFF chunk), ASF/WMV (the file properties object) and Matroska/WebM (the segment
/// size). `None` when the header states none, or an unknown size.
pub fn stated_len(head: &[u8]) -> Option<u64> {
    let u32le = |b: &[u8], at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let u64le = |b: &[u8], at: usize| Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?));
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
        return Some(u32le(head, 4)? as u64 + 8);
    }
    const ASF: [u8; 16] = [
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ];
    const FILE_PROPERTIES: [u8; 16] = [
        0xA1, 0xDC, 0xAB, 0x8C, 0x47, 0xA9, 0xCF, 0x11, 0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53,
        0x65,
    ];
    if head.starts_with(&ASF) {
        let mut at = 30;
        while at + 24 <= head.len() {
            let size = u64le(head, at + 16)? as usize;
            if head[at..at + 16] == FILE_PROPERTIES {
                return u64le(head, at + 40).filter(|&n| n > 0);
            }
            if size < 24 {
                return None;
            }
            at = at.checked_add(size)?;
        }
        return None;
    }
    // An EBML variable-length integer: (value, length). All ones means "unknown".
    fn vint(b: &[u8], at: usize) -> Option<(Option<u64>, usize)> {
        let first = *b.get(at)?;
        let len = first.leading_zeros() as usize + 1;
        if len > 8 {
            return None;
        }
        let mut v = (first as u64) & (0xFF >> len);
        let mut ones = v == (0xFF >> len);
        for i in 1..len {
            let x = *b.get(at + i)?;
            ones &= x == 0xFF;
            v = (v << 8) | x as u64;
        }
        Some(((!ones).then_some(v), len))
    }
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let (size, n) = vint(head, 4)?;
        let seg = 4 + n + size? as usize;
        if head.get(seg..seg + 4)? != [0x18, 0x53, 0x80, 0x67] {
            return None;
        }
        let (size, n) = vint(head, seg + 4)?;
        return Some((seg + 4 + n) as u64 + size?);
    }
    None
}

/// A transport stream's packet size (188, or 192 for M2TS) and the offset of its first whole
/// packet. A stream has no stated length, but it is written in whole packets.
pub fn ts_packets(head: &[u8]) -> Option<(u64, u64)> {
    for size in [188usize, 192] {
        let sync = size - 188; // M2TS: a 4-byte time code before each sync byte
        for o in 0..size {
            if (0..4).all(|k| head.get(o + sync + k * size) == Some(&0x47)) {
                return Some((size as u64, o as u64));
            }
        }
    }
    None
}

/// The file is shorter than its header states, or ends inside a transport stream packet: the
/// bytes missing from its end.
fn missing_bytes(path: &Path) -> Option<u64> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = Vec::new();
    f.by_ref().take(64 * 1024).read_to_end(&mut head).ok()?;
    if let Some(n) = stated_len(&head) {
        return (n > len).then(|| n - len);
    }
    let (size, first) = ts_packets(&head)?;
    let partial = len.checked_sub(first)? % size;
    (partial != 0).then(|| size - partial)
}

/// What the check found, before it becomes a [`FamilyResult`].
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub streams: Option<Result<Streams, String>>,
    pub head: Option<Run>,
    pub tail: Option<Run>,
    /// Bytes the header says the file has beyond its end ([`stated_len`]).
    pub missing_bytes: Option<u64>,
}

/// Runs the check. `None` when there is no ffmpeg.
pub fn check(path: &Path) -> Option<Check> {
    ffmpeg::ffmpeg_path()?;
    let streams = streams(path);
    let has_video = !matches!(&streams, Some(Ok(s)) if s.video.is_none());
    if !has_video {
        return Some(Check {
            streams,
            head: None,
            tail: None,
            missing_bytes: None,
        });
    }
    let mut head = decode(path, false, false)?;
    let mut video_only = false;
    // A sound codec this ffmpeg lacks stops the whole run: judge the picture alone.
    if head.class == Some(LineClass::CannotCheck) {
        let video_codec = match &streams {
            Some(Ok(s)) => s.video.as_ref().map(|v| v.codec.clone()),
            _ => None,
        };
        let about_video = match (&head.line, &video_codec) {
            (Some(l), Some(c)) => l.contains(&format!("for: {c}")),
            _ => true,
        };
        if !about_video {
            video_only = true;
            head = decode(path, false, true)?;
        }
    }
    let short = matches!(&streams, Some(Ok(s)) if s.duration.is_some_and(|d| d <= 1.0));
    let tail = if head.class == Some(LineClass::CannotCheck) || head.stopped.is_some() || short {
        None
    } else {
        decode(path, true, video_only)
    };
    Some(Check {
        streams,
        head: Some(head),
        tail,
        missing_bytes: missing_bytes(path),
    })
}

fn measured(coverage: Coverage) -> Source {
    Source::Measured {
        probe: Probe::Ffmpeg,
        coverage,
        os: std::env::consts::OS.to_string(),
        probe_version: PROBE_VERSION,
    }
}

impl Check {
    /// The `vlc_class` result.
    pub fn result(&self) -> FamilyResult {
        let family = PlayerFamily::VlcClass;
        let unknown = |why: WhyUnknown, coverage| FamilyResult {
            family,
            plays: Plays::Unknown { why },
            source: measured(coverage),
        };
        let duration = match &self.streams {
            Some(Ok(s)) => s.duration,
            _ => None,
        };
        if let Some(Ok(s)) = &self.streams
            && s.video.is_none()
        {
            return FamilyResult {
                family,
                plays: Plays::WithIssues {
                    issues: vec![Issue::NoPicture],
                },
                source: measured(Coverage::OpenOnly),
            };
        }
        let Some(head) = &self.head else {
            return unknown(WhyUnknown::NotChecked, Coverage::OpenOnly);
        };
        if let Some(e) = &head.stopped {
            return unknown(
                if e.starts_with("timed out") {
                    WhyUnknown::TimedOut
                } else {
                    WhyUnknown::ToolCannotCheck(e.clone())
                },
                Coverage::OpenOnly,
            );
        }
        let line = |r: &Run| r.line.clone().unwrap_or_default();
        match head.class {
            Some(LineClass::CannotCheck) => {
                return unknown(WhyUnknown::ToolCannotCheck(line(head)), Coverage::OpenOnly);
            }
            Some(LineClass::Damage) => {
                return FamilyResult {
                    family,
                    plays: Plays::No {
                        reason: Reason::Damage(line(head)),
                    },
                    source: measured(Coverage::FirstAndLast),
                };
            }
            Some(LineClass::Unknown) => {
                return unknown(WhyUnknown::Uncertain, Coverage::FirstAndLast);
            }
            _ => {}
        }
        // The start decoded cleanly, but no picture came out of it.
        if head.frames == Some(0) {
            return FamilyResult {
                family,
                plays: Plays::No {
                    reason: Reason::Damage("no picture decodes at the start".into()),
                },
                source: measured(Coverage::FirstAndLast),
            };
        }
        let coverage = if self.tail.is_some() {
            Coverage::FirstAndLast
        } else {
            Coverage::OpenOnly
        };
        // The header counts more pictures than the file holds: the end is missing, though what
        // remains decodes cleanly (an AVI or MXF cut short keeps its header).
        let stops_early = match &self.streams {
            Some(Ok(s)) => s
                .video
                .as_ref()
                // Only AVI: its header counts every frame. In MP4 and MOV the count over the
                // average rate differs from the length for variable frame rates and edit
                // lists, and their index has its own checks.
                .filter(|_| s.format.split(',').any(|f| f == "avi"))
                .and_then(|v| {
                    let found = v.seconds.or(s.duration)?;
                    let stated = v.stated_seconds?;
                    (stated - found > 0.25).then_some(Issue::StopsEarly {
                        at_seconds: found,
                        missing_seconds: stated - found,
                    })
                })
                .or_else(|| {
                    // The header states more bytes than the file holds. The length lost is
                    // not known; 0 says "unknown".
                    self.missing_bytes.map(|_| Issue::StopsEarly {
                        at_seconds: s.duration.unwrap_or(0.0),
                        missing_seconds: 0.0,
                    })
                }),
            _ => None,
        };
        let plays = match &self.tail {
            Some(t) if t.class == Some(LineClass::Damage) => Plays::WithIssues {
                issues: vec![Issue::Glitches {
                    spans: vec![(
                        duration.map_or(0.0, |d| (d - 2.0).max(0.0)),
                        duration.unwrap_or(0.0),
                    )],
                }],
            },
            Some(t) if t.class == Some(LineClass::Unknown) || t.stopped.is_some() => {
                Plays::Unknown {
                    why: WhyUnknown::Uncertain,
                }
            }
            _ => Plays::Yes,
        };
        let plays = match (plays, stops_early) {
            (Plays::Yes, Some(i)) => Plays::WithIssues { issues: vec![i] },
            (Plays::WithIssues { mut issues }, Some(i)) => {
                issues.push(i);
                Plays::WithIssues { issues }
            }
            // The end did not decode in a way the sorted messages explain, but the header
            // proves the end is missing.
            (Plays::Unknown { .. }, Some(i)) => Plays::WithIssues { issues: vec![i] },
            (p, _) => p,
        };
        FamilyResult {
            family,
            plays,
            source: measured(coverage),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffprobe_output_gives_the_video_facts() {
        let json = r#"{"streams":[
            {"codec_type":"video","codec_name":"hevc","codec_tag_string":"hev1","profile":"Main 10",
             "width":1920,"height":1080,"pix_fmt":"yuv422p10le","disposition":{"attached_pic":0}},
            {"codec_type":"audio","codec_name":"aac"}],
            "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"2.000000"}}"#;
        let s = parse_streams(json).unwrap();
        let v = s.video.unwrap();
        assert_eq!(
            (
                v.codec.as_str(),
                v.tag.as_deref(),
                v.chroma.as_deref(),
                v.bit_depth
            ),
            ("hevc", Some("hev1"), Some("4:2:2"), Some(10))
        );
        assert_eq!(s.audio, vec!["aac"]);
        assert_eq!(s.duration, Some(2.0));
        // A transport stream's tag is a number, not a label.
        let json = r#"{"streams":[{"codec_type":"video","codec_name":"h264",
            "codec_tag_string":"[27][0][0][0]","pix_fmt":"yuv420p"}],"format":{"format_name":"mpegts"}}"#;
        let v = parse_streams(json).unwrap().video.unwrap();
        assert_eq!((v.tag, v.bit_depth), (None, Some(8)));
    }

    #[test]
    fn a_missing_decoder_is_unknown_and_broken_data_is_damage() {
        let run = |class, line: &str, frames| Run {
            class,
            line: Some(line.into()),
            frames,
            stopped: None,
        };
        let c = Check {
            streams: None,
            head: Some(run(
                Some(LineClass::CannotCheck),
                "Decoding requested, but no decoder found for: vp9",
                None,
            )),
            tail: None,
            missing_bytes: None,
        };
        assert!(matches!(
            c.result().plays,
            Plays::Unknown {
                why: WhyUnknown::ToolCannotCheck(_)
            }
        ));
        let c = Check {
            streams: None,
            head: Some(run(
                Some(LineClass::Damage),
                "Invalid NAL unit size",
                Some(3),
            )),
            tail: None,
            missing_bytes: None,
        };
        assert!(matches!(
            c.result().plays,
            Plays::No {
                reason: Reason::Damage(_)
            }
        ));
        let clean = |frames| run(None, "", frames);
        let c = Check {
            streams: None,
            head: Some(clean(Some(30))),
            tail: Some(clean(Some(60))),
            missing_bytes: None,
        };
        let r = c.result();
        assert_eq!(r.plays, Plays::Yes);
        assert!(r.source.is_measured());
        let c = Check {
            streams: None,
            head: Some(clean(Some(30))),
            tail: Some(run(Some(LineClass::Damage), "partial file", Some(10))),
            missing_bytes: None,
        };
        assert!(matches!(c.result().plays, Plays::WithIssues { .. }));
        // A clean decode of a file shorter than its header says: it stops early.
        let c = Check {
            streams: Some(Ok(Streams {
                video: Some(VideoStream::default()),
                duration: Some(1.4),
                ..Streams::default()
            })),
            head: Some(clean(Some(30))),
            tail: Some(clean(Some(42))),
            missing_bytes: Some(4096),
        };
        assert!(matches!(
            c.result().plays,
            Plays::WithIssues { ref issues } if matches!(issues[..], [Issue::StopsEarly { .. }])
        ));
    }

    #[test]
    fn headers_state_the_file_length() {
        let mut avi = b"RIFF\x00\x10\x00\x00AVI LIST".to_vec();
        avi.resize(64, 0);
        assert_eq!(stated_len(&avi), Some(0x1000 + 8));
        // EBML header of 4 bytes, then a segment of 0x2000 bytes with a 2-byte size.
        let mkv = [
            0x1A, 0x45, 0xDF, 0xA3, 0x84, 0, 0, 0, 0, 0x18, 0x53, 0x80, 0x67, 0x60, 0x00,
        ];
        assert_eq!(stated_len(&mkv), Some(15 + 0x2000));
        // A segment of unknown size (all ones) states nothing.
        let live = [
            0x1A, 0x45, 0xDF, 0xA3, 0x80, 0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFF, 0xFF,
        ];
        assert_eq!(stated_len(&live), None);
        assert_eq!(stated_len(b"\x00\x00\x00\x18ftypmp42"), None);
        // A transport stream that starts 100 bytes into a packet.
        let mut ts = vec![0u8; 100 + 188 * 5];
        for k in 0..5 {
            ts[100 + 188 * k] = 0x47;
        }
        assert_eq!(ts_packets(&ts), Some((188, 100)));
    }
}
