//! Test videos made with ffmpeg at test time, for the playability checks.
//!
//! Each [`Recipe`] names a file, the ffmpeg arguments that make it from a test pattern and a
//! tone, and an optional byte edit (cut it short, zero part of the media, rename a box). The
//! made files are cached under `target/fixtures/<hash of the recipes and ffmpeg version>/`:
//! never in git, never beside real media.
//!
//! A recipe whose encoder this ffmpeg lacks gives `None`, and the test skips that file.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// A byte edit applied to the made file.
#[derive(Clone, Copy, Debug)]
pub enum Edit {
    /// Cut at this fraction, at an odd byte (so never on a packet boundary).
    CutAtOdd(f64),
    None,
    /// Keep this share of the file (0.0 – 1.0).
    CutAt(f64),
    /// Drop this many bytes from the end.
    CutTail(usize),
    /// Drop this many bytes from the start.
    DropHead(usize),
    /// Set this share of the `mdat` payload to zero, from `from` to `to`.
    ZeroMdat(f64, f64),
    /// Rename every box of the first kind to the second.
    RenameBox([u8; 4], [u8; 4]),
    /// Renames only the last box of this type inside the index (the last track's table).
    RenameLastInMoov([u8; 4], [u8; 4]),
}

/// How to make one test file.
#[derive(Clone, Copy, Debug)]
pub struct Recipe {
    pub name: &'static str,
    /// ffmpeg output arguments, after the two inputs.
    pub args: &'static [&'static str],
    /// The test pattern's size (`320x240`); AV1 needs at least `1280x720`.
    pub size: &'static str,
    /// Make this other recipe first and edit a copy of it instead of running ffmpeg.
    pub from: Option<&'static str>,
    pub edit: Edit,
}

const fn r(name: &'static str, args: &'static [&'static str]) -> Recipe {
    Recipe {
        name,
        args,
        size: "320x240",
        from: None,
        edit: Edit::None,
    }
}

const fn edit(name: &'static str, from: &'static str, edit: Edit) -> Recipe {
    Recipe {
        name,
        args: &[],
        size: "320x240",
        from: Some(from),
        edit,
    }
}

/// Every recipe the playability tests use. One row per file; kept as a table.
#[rustfmt::skip]
pub const RECIPES: &[Recipe] = &[
    r(
        "h264_aac_faststart.mp4",
        &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "15", "-bf", "2", "-c:a", "aac",
            "-movflags", "+faststart",
        ],
    ),
    r(
        "vp9_aac.mp4",
        &["-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p", "-c:a", "aac"],
    ),
    r(
        "dv_pcm.mov",
        &[
            "-c:v", "dvvideo", "-s", "720x480", "-r", "30000/1001", "-pix_fmt", "yuv411p",
            "-c:a", "pcm_s16le", "-ar", "48000", "-ac", "2",
        ],
    ),
    Recipe {
        size: "1280x720",
        ..r(
            "dnxhr_hq_pcm.mov",
            &[
                "-c:v", "dnxhd", "-profile:v", "dnxhr_hq", "-pix_fmt", "yuv422p", "-c:a",
                "pcm_s16le",
            ],
        )
    },
    r("wmv2_wma.wmv", &["-c:v", "wmv2", "-c:a", "wmav2"]),
    r(
        "h264_aac.flv",
        &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "15", "-bf", "2", "-c:a", "aac",
        ],
    ),
    r(
        "h264_aac.ts",
        &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "15", "-bf", "2", "-c:a", "aac",
        ],
    ),
    edit("ts_starts_midpacket.ts", "h264_aac.ts", Edit::DropHead(100)),
    r(
        "h264_aac.mkv",
        &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "15", "-bf", "2", "-c:a", "aac",
        ],
    ),
    r("vp9_opus.webm", &["-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p", "-c:a", "libopus"]),
    Recipe {
        size: "1280x720",
        ..r(
            "mpeg2_pcm.mxf",
            &[
                "-c:v", "mpeg2video", "-pix_fmt", "yuv422p", "-b:v", "20M", "-r", "30000/1001",
                "-c:a", "pcm_s16le", "-ar", "48000",
            ],
        )
    },
    r("mjpeg_pcm.avi", &["-c:v", "mjpeg", "-q:v", "5", "-c:a", "pcm_s16le"]),
    edit("cut_mkv_70pct.mkv", "h264_aac.mkv", Edit::CutAt(0.7)),
    edit("cut_webm_70pct.webm", "vp9_opus.webm", Edit::CutAt(0.7)),
    edit("cut_mxf_70pct.mxf", "mpeg2_pcm.mxf", Edit::CutAt(0.7)),
    edit("cut_avi_70pct.avi", "mjpeg_pcm.avi", Edit::CutAt(0.7)),
    // A copy that stops mid-packet. A cut on a packet boundary is a valid, shorter stream.
    edit("cut_ts_70pct.ts", "h264_aac.ts", Edit::CutAtOdd(0.7)),
    edit("cut_flv_70pct.flv", "h264_aac.flv", Edit::CutAt(0.7)),
    edit("cut_wmv_70pct.wmv", "wmv2_wma.wmv", Edit::CutAt(0.7)),
    edit(
        "damaged_zeroed_middle.mp4",
        "h264_aac_faststart.mp4",
        Edit::ZeroMdat(0.40, 0.65),
    ),
    edit(
        "cut_faststart_60pct.mp4",
        "h264_aac_faststart.mp4",
        Edit::CutAt(0.6),
    ),
    edit(
        "cut_faststart_last600B.mp4",
        "h264_aac_faststart.mp4",
        Edit::CutTail(600),
    ),
    edit(
        "cut_faststart_60pct.mp4.part",
        "h264_aac_faststart.mp4",
        Edit::CutAt(0.6),
    ),
    edit("complete.mp4.part", "h264_aac_faststart.mp4", Edit::None),
    // A repaired file whose last sound packet was missing: its sound ends 0.02 s early.
    r(
        "short_sound.mp4",
        &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "15", "-bf", "2", "-af",
            "atrim=end=1.979", "-c:a", "aac", "-movflags", "+faststart",
        ],
    ),
    r(
        "hevc_hev1.mp4",
        &["-c:v", "libx265", "-x265-params", "log-level=error", "-pix_fmt", "yuv420p", "-c:a", "aac"],
    ),
    edit(
        "no_stss.mp4",
        "h264_aac_faststart.mp4",
        Edit::RenameBox(*b"stss", *b"skip"),
    ),
    edit(
        "unreadable_sound_track.mp4",
        "h264_aac_faststart.mp4",
        Edit::RenameLastInMoov(*b"stsz", *b"skip"),
    ),
];

/// The recipe called `name`.
pub fn recipe(name: &str) -> Recipe {
    *RECIPES
        .iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no recipe {name}"))
}

/// The ffmpeg used to make the files: `FOOTAGEFIX_FIXTURE_FFMPEG`, else `ffmpeg` on the PATH.
/// It must be a full build (with encoders); the ffmpeg under test is a separate setting.
pub fn maker() -> Option<PathBuf> {
    let p = std::env::var_os("FOOTAGEFIX_FIXTURE_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    Command::new(&p)
        .arg("-version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|_| p)
}

fn version(ff: &Path) -> String {
    Command::new(ff)
        .arg("-version")
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default()
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The cache folder for this set of recipes and this ffmpeg.
fn dir(ff: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let key = format!("{:?}{}", RECIPES, version(ff));
    target.join("fixtures").join(format!("{:016x}", fnv(&key)))
}

/// Makes (or finds) the file of recipe `name`. `None` when this ffmpeg cannot make it.
pub fn make(name: &str) -> Option<PathBuf> {
    let ff = maker()?;
    let dir = dir(&ff);
    std::fs::create_dir_all(&dir).ok()?;
    let out = dir.join(name);
    if std::fs::metadata(&out).is_ok_and(|m| m.len() > 0) {
        return Some(out);
    }
    let rc = recipe(name);
    // Make into a temporary name, then rename: tests run in parallel, in several processes
    // and in several threads of one process.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{}-{n}.{}", std::process::id(), name));
    if let Some(src) = rc.from {
        let b = std::fs::read(make(src)?).ok()?;
        std::fs::write(&tmp, apply(b, rc.edit)).ok()?;
    } else {
        let ok = Command::new(&ff)
            .args([
                "-nostdin",
                "-hide_banner",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!("testsrc2=size={}:rate=30:duration=2", rc.size))
            .args(["-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=2")
            .args(rc.args)
            .arg(&tmp)
            .status()
            .is_ok_and(|s| s.success());
        if !ok || std::fs::metadata(&tmp).map_or(true, |m| m.len() == 0) {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
    }
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

/// The top-level boxes: (kind, offset, size, header length).
fn boxes(b: &[u8]) -> Vec<([u8; 4], usize, usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= b.len() {
        let mut size = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = b[at + 4..at + 8].try_into().unwrap();
        let mut hl = 8;
        if size == 1 && at + 16 <= b.len() {
            size = u64::from_be_bytes(b[at + 8..at + 16].try_into().unwrap()) as usize;
            hl = 16;
        } else if size == 0 {
            size = b.len() - at;
        }
        if size < hl {
            break;
        }
        out.push((kind, at, size, hl));
        at += size;
    }
    out
}

/// Applies a byte edit.
pub fn apply(mut b: Vec<u8>, e: Edit) -> Vec<u8> {
    match e {
        Edit::None => b,
        Edit::CutAtOdd(f) => {
            b.truncate((b.len() as f64 * f) as usize | 1);
            b
        }
        Edit::CutAt(f) => {
            b.truncate((b.len() as f64 * f) as usize);
            b
        }
        Edit::CutTail(n) => {
            b.truncate(b.len().saturating_sub(n));
            b
        }
        Edit::DropHead(n) => b.split_off(n.min(b.len())),
        Edit::ZeroMdat(from, to) => {
            for (k, pos, size, hl) in boxes(&b) {
                if &k == b"mdat" {
                    let pay = size - hl;
                    let a = pos + hl + (pay as f64 * from) as usize;
                    let z = (pos + hl + (pay as f64 * to) as usize).min(b.len());
                    b[a..z].fill(0);
                }
            }
            b
        }
        Edit::RenameLastInMoov(from, to) => {
            let (_, at, size, _) = boxes(&b)
                .into_iter()
                .find(|x| &x.0 == b"moov")
                .expect("a moov");
            if let Some(i) = b[at..at + size].windows(4).rposition(|w| w == from) {
                b[at + i..at + i + 4].copy_from_slice(&to);
            }
            b
        }
        Edit::RenameBox(from, to) => {
            let mut i = 0;
            while i + 4 <= b.len() {
                if b[i..i + 4] == from {
                    b[i..i + 4].copy_from_slice(&to);
                }
                i += 1;
            }
            b
        }
    }
}

/// A HEIC photo, when this system can make one (macOS `sips`). `None` elsewhere.
pub fn heic() -> Option<PathBuf> {
    let ff = maker()?;
    let dir = dir(&ff);
    std::fs::create_dir_all(&dir).ok()?;
    let out = dir.join("photo.heic");
    if out.exists() {
        return Some(out);
    }
    let png = dir.join(format!(".{}.photo.png", std::process::id()));
    Command::new(&ff)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240")
        .args(["-frames:v", "1"])
        .arg(&png)
        .status()
        .ok()?;
    let tmp = dir.join(format!(".{}.photo.heic", std::process::id()));
    let ok = Command::new("sips")
        .args(["-s", "format", "heic"])
        .arg(&png)
        .arg("--out")
        .arg(&tmp)
        .output()
        .is_ok_and(|o| o.status.success());
    let _ = std::fs::remove_file(&png);
    (ok && std::fs::rename(&tmp, &out).is_ok()).then_some(out)
}
