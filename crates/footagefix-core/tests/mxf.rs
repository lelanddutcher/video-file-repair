//! MXF recordings in the formats cameras and editors write, damaged in up to ten ways,
//! repaired and compared with the healthy original picture by picture (`common/streams.rs`).
//! The recordings are made with ffmpeg at test time; without ffmpeg, or without an encoder, a
//! test is skipped.

#[path = "common/streams.rs"]
mod streams;

use std::path::Path;

use footagefix_core::diagnose::{self, Container, VerdictKind};
use footagefix_core::pipeline::StrategyId;
use streams::{Expect, Rng, check, copy, fix, make_long, overwrite};

const LABEL: [u8; 4] = [0x06, 0x0e, 0x2b, 0x34];

struct Unit {
    /// The key behind its first four bytes.
    key: [u8; 12],
    at: usize,
    value: usize,
    end: usize,
}

impl Unit {
    fn partition(&self) -> Option<u8> {
        (self.key[..9] == [2, 5, 1, 1, 0x0d, 1, 2, 1, 1] && matches!(self.key[9], 2..=4))
            .then_some(self.key[9])
    }

    fn system(&self) -> bool {
        self.key[..2] == [2, 5] && self.key[4..8] == [0x0d, 1, 3, 1]
    }

    fn essence(&self) -> bool {
        self.key[..2] == [1, 2] || self.system()
    }
}

fn units(d: &[u8]) -> Vec<Unit> {
    let mut at = 0;
    let mut v = Vec::new();
    while at < d.len() {
        assert_eq!(d[at..at + 4], LABEL);
        let n = d[at + 16];
        let (len, size) = if n < 0x80 {
            (n as usize, 1)
        } else {
            let k = (n & 0x7f) as usize;
            let b = &d[at + 17..at + 17 + k];
            (b.iter().fold(0, |a, &x| a << 8 | x as usize), 1 + k)
        };
        let value = at + 16 + size;
        v.push(Unit {
            key: d[at + 4..at + 16].try_into().unwrap(),
            at,
            value,
            end: value + len,
        });
        at = value + len;
    }
    v
}

/// The file as a camera leaves it that lost power: the header open and without lengths, no
/// footer, no index. The unit of a clip-wrapped stream has no length either.
fn unfinished(d: &[u8]) -> Vec<u8> {
    let u = units(d);
    let footer = u.iter().find(|u| u.partition() == Some(4)).unwrap().at;
    let mut o = d[..footer].to_vec();
    for u in u.iter().take_while(|u| u.at < footer) {
        if u.partition().is_some() {
            o[u.at + 14] = 1;
            // The place of the footer.
            o[u.value + 24..u.value + 32].fill(0);
        } else if u.key[..2] == [2, 0x53] {
            let mut i = u.value;
            while i + 4 <= u.end {
                let n = u16::from_be_bytes([o[i + 2], o[i + 3]]) as usize;
                // Every duration.
                if [[2, 2], [0x30, 2]].contains(&[o[i], o[i + 1]]) {
                    o[i + 4..i + 4 + n].fill(0xff);
                }
                i += 4 + n;
            }
        } else if u.essence() && u.end - u.value > d.len() / 2 {
            o[u.at + 17..u.value].fill(0);
        }
    }
    o
}

fn damages(d: &[u8], least: f64) -> Vec<(&'static str, Vec<u8>, Expect)> {
    let u = units(d);
    let first = u.iter().find(|u| u.essence()).unwrap().at;
    let some = Expect {
        pictures: least,
        ..Expect::default()
    };
    let half = Expect {
        pictures: 0.45,
        ..some
    };
    let all = Expect {
        pictures: 0.999,
        sound: 0.99,
        in_place: true,
        ..Expect::default()
    };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let open = unfinished(d);
    let mut v = vec![
        ("cut", d[..d.len() * 6 / 10 + 77].to_vec(), half),
        (
            "unfinished_cut",
            open[..open.len() * 6 / 10 + 13].to_vec(),
            half,
        ),
        ("unfinished", open, all),
        ("zeroed", overwrite(d, 0.45, d.len() / 12, None), some),
        (
            "noise",
            overwrite(d, 0.55, d.len() / 20, Some(&mut rng)),
            some,
        ),
    ];
    let mut head = d.to_vec();
    head[..first].fill(0);
    v.push(("no_header", head, all));
    let mut index = d.to_vec();
    for u in &u {
        if u.key[..2] == [2, 0x53] && u.key[4..11] == [0x0d, 1, 2, 1, 1, 0x10, 1] {
            index[u.at..u.end].fill(0);
        }
    }
    v.push(("no_index", index, all));
    // Bytes cut out in the middle of a picture, and whole content packages gone.
    let mut gone = d.to_vec();
    gone.drain(d.len() / 2..d.len() / 2 + d.len() / 50);
    v.push(("lost_bytes", gone, some));
    let packages: Vec<usize> = u
        .windows(2)
        .filter(|w| w[1].system() && !w[0].system())
        .map(|w| w[1].at)
        .collect();
    if packages.len() > 30 {
        let mut gone = d.to_vec();
        gone.drain(packages[20]..packages[26]);
        v.push(("lost_packages", gone, some));
    }
    v
}

/// Repairs damaged copies of `mxf` and compares them with `original`, which holds the same
/// streams (some of ffmpeg's MXF files give the pictures no display times).
fn run(dir: &Path, mxf: &Path, original: &Path, least: f64) {
    let name = mxf.file_name().unwrap().to_str().unwrap();
    let d = diagnose::diagnose(mxf).unwrap();
    assert_eq!(d.container, Container::Mxf);
    assert_eq!(
        d.verdict.kind,
        VerdictKind::Healthy,
        "{name}: {}",
        d.verdict.message
    );
    let whole = std::fs::read(mxf).unwrap();
    for (damage, bytes, expect) in damages(&whole, least) {
        let what = format!("{name}: {damage}");
        let r = fix(dir, &format!("{damage}.{name}"), &bytes);
        let share = check(&what, original, &r, expect);
        println!("{what}: {:.1} % of the pictures", share * 100.0);
        assert_eq!(r.winner, Some(StrategyId::Rewrap));
        assert_eq!(r.output.as_ref().unwrap().extension().unwrap(), "MOV");
        if share < 0.99 && !damage.contains("cut") {
            assert!(!r.lost.is_empty(), "{what}: nothing reported lost");
        }
        let kind = r.diagnosis.as_ref().unwrap().verdict.kind;
        match damage {
            "unfinished" | "unfinished_cut" => {
                assert_eq!(kind, VerdictKind::MissingIndex, "{what}")
            }
            "cut" => assert_eq!(kind, VerdictKind::Truncated, "{what}"),
            _ => assert_ne!(kind, VerdictKind::Healthy, "{what}"),
        }
    }
}

fn case(name: &str, size: &str, rate: &str, args: &[&str], seconds: u32, least: f64) {
    let dir = tempfile::tempdir().unwrap();
    if let Some(p) = make_long(dir.path(), name, size, rate, args, seconds) {
        run(dir.path(), &p, &p, least);
    }
}

#[test]
fn mpeg2_422_long_gop() {
    let a = [
        "-c:v",
        "mpeg2video",
        "-pix_fmt",
        "yuv422p",
        "-b:v",
        "15M",
        "-g",
        "12",
        "-bf",
        "2",
        "-c:a",
        "pcm_s24le",
    ];
    case("xdcam.mxf", "720x576", "25", &a, 6, 0.7);
}

#[test]
fn h264_422_long_gop() {
    let a = [
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-pix_fmt",
        "yuv422p10le",
        "-profile:v",
        "high422",
        "-g",
        "15",
        "-bf",
        "2",
        "-b:v",
        "6M",
        "-c:a",
        "pcm_s24le",
    ];
    let dir = tempfile::tempdir().unwrap();
    let Some(mov) = make_long(dir.path(), "o.mov", "640x360", "30000/1001", &a, 6) else {
        return;
    };
    let mxf = dir.path().join("xfavc.mxf");
    if copy(&mov, &mxf, &["-bsf:v", "h264_mp4toannexb"]) {
        run(dir.path(), &mxf, &mov, 0.7);
    }
}

#[test]
fn avc_intra_100() {
    let a = [
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv422p10le",
        "-x264-params",
        "avcintra-class=100",
        "-c:a",
        "pcm_s24le",
    ];
    case("avci.mxf", "1920x1080", "25", &a, 2, 0.8);
}

/// Panasonic P2: the stream leaves out its decoder settings.
#[test]
fn avc_intra_without_settings() {
    for (name, size, rate, pixels, options) in [
        (
            "p2_100i.mxf",
            "1920x1080",
            "25",
            "yuv422p10le",
            "avcintra-class=100:interlaced=1:tff=1",
        ),
        (
            "p2_50.mxf",
            "960x720",
            "50",
            "yuv420p10le",
            "avcintra-class=50",
        ),
    ] {
        let a = [
            "-c:v",
            "libx264",
            "-pix_fmt",
            pixels,
            "-x264-params",
            options,
            "-c:a",
            "pcm_s16le",
        ];
        let dir = tempfile::tempdir().unwrap();
        let Some(full) = make_long(dir.path(), name, size, rate, &a, 1) else {
            return;
        };
        let mut d = std::fs::read(&full).unwrap();
        // Turn the parameter sets into filler units.
        let mut n = 0;
        for i in 0..d.len() - 5 {
            if d[i..i + 3] == [0, 0, 1]
                && matches!(
                    (d[i + 3], d[i + 4]),
                    (0x67, 0x6e | 0x7a) | (0x68, 0xce | 0xee)
                )
            {
                d[i + 3] = 12;
                n += 1;
            }
        }
        assert!(n >= 50, "{n}");
        let bare = dir.path().join(format!("bare_{name}"));
        std::fs::write(&bare, d).unwrap();
        // The reference is this file: ffmpeg knows the settings too. The sets x264 writes for
        // interlaced pictures after the first do not fit the pictures.
        run(dir.path(), &bare, &bare, 0.7);
    }
}

#[test]
fn dnxhd() {
    let a = [
        "-c:v",
        "dnxhd",
        "-pix_fmt",
        "yuv422p",
        "-b:v",
        "90M",
        "-c:a",
        "pcm_s24le",
    ];
    case("dnxhd.mxf", "1280x720", "25", &a, 3, 0.8);
}

#[test]
fn dnxhr() {
    let a = [
        "-c:v",
        "dnxhd",
        "-profile:v",
        "dnxhr_lb",
        "-pix_fmt",
        "yuv422p",
        "-c:a",
        "pcm_s16le",
    ];
    case("dnxhr.mxf", "960x540", "24000/1001", &a, 3, 0.8);
}

/// One unit holds the whole stream (OPAtom, as Avid and P2 write it).
#[test]
fn dnxhd_opatom() {
    let a = [
        "-map",
        "0:v",
        "-c:v",
        "dnxhd",
        "-pix_fmt",
        "yuv422p",
        "-b:v",
        "90M",
        "-f",
        "mxf_opatom",
    ];
    case("dnxhd_atom.mxf", "1280x720", "25", &a, 3, 0.8);
}

#[test]
fn avc_intra_opatom() {
    let a = [
        "-map",
        "0:v",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv422p10le",
        "-x264-params",
        "avcintra-class=100",
        "-f",
        "mxf_opatom",
    ];
    case("avci_atom.mxf", "1920x1080", "25", &a, 2, 0.8);
}

#[test]
fn prores() {
    let a = [
        "-c:v",
        "prores_ks",
        "-profile:v",
        "standard",
        "-c:a",
        "pcm_s24le",
    ];
    case("prores.mxf", "640x360", "25", &a, 4, 0.8);
}

/// XDCAM IMX: MPEG-2 intra with eight channels in 32-bit words.
#[test]
fn mpeg_imx() {
    let a = [
        "-c:v",
        "mpeg2video",
        "-pix_fmt",
        "yuv422p",
        "-g",
        "1",
        "-b:v",
        "50M",
        "-minrate",
        "50M",
        "-maxrate",
        "50M",
        "-bufsize",
        "2M",
        "-rc_init_occupancy",
        "2M",
        "-flags",
        "+ildct+ilme+low_delay",
        "-intra_vlc",
        "1",
        "-non_linear_quant",
        "1",
        "-ps",
        "1",
        "-qmin",
        "1",
        "-qmax",
        "12",
        "-c:a",
        "pcm_s16le",
        "-f",
        "mxf_d10",
    ];
    case("imx.mxf", "720x576", "25", &a, 3, 0.8);
}
