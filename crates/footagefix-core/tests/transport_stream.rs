//! AVCHD and MPEG transport streams, damaged in ten ways, repaired and compared with the
//! healthy original picture by picture (`common/streams.rs`). The recordings are made with
//! ffmpeg at test time; without ffmpeg, or without an encoder, a test is skipped.

#[path = "common/streams.rs"]
mod streams;

use std::collections::HashMap;
use std::path::Path;

use footagefix_core::diagnose::{self, Container, VerdictKind};
use footagefix_core::pipeline::StrategyId;
use streams::{Expect, Rng, check, fix, make, overwrite};

struct Ts {
    /// Whole packets.
    packets: Vec<Vec<u8>>,
    /// Bytes before the sync byte.
    lead: usize,
}

impl Ts {
    fn read(p: &Path) -> Ts {
        let d = std::fs::read(p).unwrap();
        let size = if d[0] == 0x47 && d[188] == 0x47 {
            188
        } else {
            192
        };
        Ts {
            packets: d.chunks_exact(size).map(<[u8]>::to_vec).collect(),
            lead: size - 188,
        }
    }

    fn pid(&self, p: &[u8]) -> u16 {
        u16::from_be_bytes([p[self.lead + 1] & 0x1f, p[self.lead + 2]])
    }

    /// The PID of the program map.
    fn map(&self) -> u16 {
        let p = self.packets.iter().find(|p| self.pid(p) == 0).unwrap();
        let s = &p[self.lead + 5..];
        u16::from_be_bytes([s[10] & 0x1f, s[11]])
    }

    /// Adds `ticks` to the time stamps in packets from `from` on.
    fn shifted(&self, from: usize, ticks: i64) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, p) in self.packets.iter().enumerate() {
            let mut p = p.clone();
            if i >= from {
                shift(&mut p[self.lead..], ticks);
            }
            out.extend(p);
        }
        out
    }
}

/// Moves the PTS and DTS of a packet that starts a PES packet.
fn shift(p: &mut [u8], ticks: i64) {
    if p[1] & 0x40 == 0 {
        return;
    }
    let from = 4 + if p[3] & 0x20 != 0 {
        1 + p[4] as usize
    } else {
        0
    };
    let Some(b) = p.get_mut(from..) else { return };
    if b.len() < 19 || b[..3] != [0, 0, 1] || b[3] < 0xbc {
        return;
    }
    let count = match b[7] >> 6 {
        2 => 1,
        3 => 2,
        _ => 0,
    };
    for k in 0..count {
        let t = &mut b[9 + 5 * k..14 + 5 * k];
        let v = ((t[0] as i64 >> 1) & 7) << 30
            | (t[1] as i64) << 22
            | (t[2] as i64 >> 1) << 15
            | (t[3] as i64) << 7
            | t[4] as i64 >> 1;
        let v = (v + ticks).rem_euclid(1 << 33);
        t[0] = (t[0] & 0xf0) | ((v >> 29) & 0x0e) as u8 | 1;
        t[1] = (v >> 22) as u8;
        t[2] = ((v >> 14) & 0xfe) as u8 | 1;
        t[3] = (v >> 7) as u8;
        t[4] = ((v << 1) & 0xfe) as u8 | 1;
    }
}

/// Every damage type: its name, the damaged file, and what must come back.
fn damages(ts: &Ts, least: f64) -> Vec<(&'static str, Vec<u8>, Expect)> {
    let whole = ts.packets.concat();
    let n = ts.packets.len();
    let some = Expect {
        pictures: least,
        ..Expect::default()
    };
    let all = Expect {
        pictures: 0.999,
        sound: 0.97,
        in_place: true,
        ..Expect::default()
    };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut v = Vec::new();

    let cut = whole.len() * 6 / 10 + 77;
    v.push((
        "cut",
        whole[..cut].to_vec(),
        Expect {
            pictures: 0.5,
            ..some
        },
    ));
    v.push(("zeroed", overwrite(&whole, 0.45, 64 << 10, None), some));
    v.push((
        "noise",
        overwrite(&whole, 0.45, 100_000, Some(&mut rng)),
        some,
    ));
    // Single packets gone here and there: each can cost the rest of its group of pictures.
    // Only picture packets: a lost table or padding packet does no harm.
    let mut count: HashMap<u16, u32> = HashMap::new();
    ts.packets
        .iter()
        .for_each(|p| *count.entry(ts.pid(p)).or_default() += 1);
    let picture = count.into_iter().max_by_key(|c| c.1).unwrap().0;
    let kept: Vec<Vec<u8>> = ts
        .packets
        .iter()
        .enumerate()
        .filter(|(i, p)| {
            let one_of_two = i.abs_diff(n / 3) < 40 || i.abs_diff(n * 3 / 4) < 40;
            !(ts.pid(p) == picture && (one_of_two && i % 40 == 0 || rng.next() % 6000 == 0))
        })
        .map(|(_, p)| p.clone())
        .collect();
    assert!(kept.len() < n);
    v.push((
        "lost_packets",
        kept.concat(),
        Expect {
            pictures: 0.4,
            ..some
        },
    ));
    // A stretch cut out exactly at packet borders (a lost block of a card).
    let mut gone = ts.packets.clone();
    gone.drain(n / 2..n / 2 + 350);
    v.push(("lost_block", gone.concat(), some));
    // The other packet size from 40 % on.
    let mixed: Vec<u8> = ts
        .packets
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            if i < n * 2 / 5 {
                p.clone()
            } else if ts.lead == 4 {
                p[4..].to_vec()
            } else {
                [&[0u8; 4][..], p].concat()
            }
        })
        .collect();
    v.push(("mixed_sizes", mixed, all));
    // No PAT, PMT or SDT anywhere.
    let map = ts.map();
    let bare: Vec<Vec<u8>> = ts
        .packets
        .iter()
        .filter(|p| ![0, 17, map].contains(&ts.pid(p)))
        .cloned()
        .collect();
    v.push(("no_tables", bare.concat(), all));
    v.push((
        "zeroed_start",
        overwrite(&whole, 0.0, 150_000, None),
        Expect {
            pictures: 0.6,
            ..some
        },
    ));
    // The clock jumps an hour ahead in the middle; no data is missing.
    v.push(("clock_jump", ts.shifted(n / 2, 90_000 * 3600), all));
    // The 33-bit clock wraps in the middle, and the end is cut off.
    let mut wrapped = ts.shifted(0, (1 << 33) - 90_000 * 4);
    wrapped.truncate(cut);
    v.push((
        "clock_wrap_and_cut",
        wrapped,
        Expect {
            pictures: 0.5,
            ..some
        },
    ));
    v
}

/// `least`: the share of pictures that must come back after one damaged place.
fn run(name: &str, size: &str, rate: &str, args: &[&str], extension: &str, least: f64) {
    let dir = tempfile::tempdir().unwrap();
    let Some(original) = make(dir.path(), name, size, rate, args) else {
        return;
    };
    // A healthy file is left alone.
    let d = diagnose::diagnose(&original).unwrap();
    assert_eq!(d.container, Container::MpegTs);
    assert_eq!(
        d.verdict.kind,
        VerdictKind::Healthy,
        "{}",
        d.verdict.message
    );

    let ts = Ts::read(&original);
    for (damage, bytes, expect) in damages(&ts, least) {
        let what = format!("{name}: {damage}");
        let r = fix(dir.path(), &format!("{damage}.{name}"), &bytes);
        let share = check(&what, &original, &r, expect);
        println!("{what}: {:.1} % of the pictures", share * 100.0);
        assert_eq!(r.winner, Some(StrategyId::Rewrap));
        assert_eq!(
            r.output.as_ref().unwrap().extension().unwrap(),
            extension,
            "{what}"
        );
        // Whatever is missing is in the report.
        if share < 0.99 && !damage.contains("cut") {
            assert!(!r.lost.is_empty(), "{what}: nothing reported lost");
        }
    }
}

const X264: [&str; 12] = [
    "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-b:v", "3M", "-g", "15",
    "-bf", "2",
];

#[test]
fn avchd_h264_with_ac3() {
    let mut a = X264.to_vec();
    a.extend(["-flags", "+ildct+ilme", "-x264opts", "tff=1"]);
    a.extend(["-c:a", "ac3", "-b:a", "256k", "-mpegts_m2ts_mode", "1"]);
    run("avchd.m2ts", "640x368", "30000/1001", &a, "MP4", 0.8);
}

#[test]
fn avchd_h264_with_lpcm() {
    let mut a = X264.to_vec();
    a.extend(["-c:a", "pcm_bluray", "-mpegts_m2ts_mode", "1"]);
    run("lpcm.m2ts", "640x360", "50", &a, "MOV", 0.8);
}

#[test]
fn h264_open_groups_with_aac() {
    let mut a = X264.to_vec();
    a.extend([
        "-x264opts",
        "open-gop=1:keyint=12:min-keyint=12",
        "-c:a",
        "aac",
    ]);
    // This stream numbers display places with 6 bits. After a gap of a group or more a decoder
    // can take the next group for an older one, so more must be left out.
    run("open.ts", "640x360", "25", &a, "MP4", 0.6);
}

#[test]
fn hevc_with_aac() {
    let a = [
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-b:v",
        "3M",
        "-x265-params",
        "log-level=error:keyint=25:open-gop=1",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
    ];
    run("hevc.ts", "640x360", "50", &a, "MP4", 0.8);
}

#[test]
fn hdv_mpeg2_with_mpeg_audio() {
    let a = [
        "-c:v",
        "mpeg2video",
        "-b:v",
        "8M",
        "-g",
        "12",
        "-bf",
        "2",
        "-flags",
        "+ildct+ilme",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "mp2",
        "-b:a",
        "384k",
        "-f",
        "mpegts",
    ];
    run("hdv.m2t", "720x576", "25", &a, "MOV", 0.8);
}
