//! Sony `.RSV` files, built from ffmpeg recordings in the layout that other tools published
//! (`docs/format/unfinished-camera-files.md`), then repaired with a healthy clip and compared
//! with the original picture by picture. We have no real `.RSV`: these tests prove that the
//! repair follows the description, not that every camera does.

mod common;
#[path = "common/streams.rs"]
mod streams;

use std::path::{Path, PathBuf};

use footagefix_core::diagnose::{self, VerdictKind, unfinished::Unfinished};
use footagefix_core::mp4::atom::{Atom, Body, parse_atoms};
use footagefix_core::pipeline::{self, FixOptions, FixReport, StrategyId};
use footagefix_core::repair::ReferenceSource;
use streams::{Expect, Rng, check, make_long, overwrite};

/// Bytes of one camera data packet.
const PACKET: usize = 19_456;

fn u32_at(b: &[u8], i: usize) -> usize {
    u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize
}

struct Clip {
    bytes: Vec<u8>,
    /// Per track: `(offset, size)` of every sample.
    tracks: Vec<Vec<(usize, usize)>>,
}

/// The sample places of a healthy MOV.
fn read(path: &Path) -> Clip {
    let bytes = std::fs::read(path).unwrap();
    let r = footagefix_core::mp4::reference::Reference::open(path).unwrap();
    let mut tracks = Vec::new();
    for t in &r.tracks {
        let stbl = r.trak(t).find(&[b"mdia", b"minf", b"stbl"]).unwrap();
        let get = |k: &[u8; 4]| stbl.find(&[k]).map(|a| a.payload().unwrap().to_vec());
        let stsz = get(b"stsz").unwrap();
        let (fixed, count) = (u32_at(&stsz, 4), u32_at(&stsz, 8));
        let size = |i: usize| {
            if fixed > 0 {
                fixed
            } else {
                u32_at(&stsz, 12 + 4 * i)
            }
        };
        let stco = get(b"stco").unwrap();
        let stsc = get(b"stsc").unwrap();
        let runs: Vec<(usize, usize)> = (0..u32_at(&stsc, 4))
            .map(|i| (u32_at(&stsc, 8 + 12 * i), u32_at(&stsc, 12 + 12 * i)))
            .collect();
        let mut v = Vec::new();
        for c in 0..u32_at(&stco, 4) {
            let n = runs.iter().rev().find(|r| r.0 <= c + 1).unwrap().1;
            let mut at = u32_at(&stco, 8 + 4 * c);
            for _ in 0..n {
                if v.len() < count {
                    v.push((at, size(v.len())));
                    at += size(v.len() - 1);
                }
            }
        }
        tracks.push(v);
    }
    Clip { bytes, tracks }
}

fn packet(block: usize, n: usize, rng: &mut Rng) -> Vec<u8> {
    let mut p = vec![
        0x00, 0x1c, 0x01, 0x00, 0x23, 0x03, 0x28, 0xe1, 0xf0, 0x01, 0x00, 0x10,
    ];
    p.extend([(block >> 8) as u8, block as u8, n as u8]);
    p.extend(rng.bytes(200));
    p.resize(PACKET, 0);
    p
}

/// `(the file, where each block starts)`. `gop` pictures and `sound` bytes per track and block.
fn rsv(c: &Clip, gop: usize, sound: usize) -> (Vec<u8>, Vec<usize>) {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let video = &c.tracks[0];
    let audio: Vec<Vec<u8>> = c.tracks[1..]
        .iter()
        .map(|t| {
            t.iter()
                .flat_map(|&(at, n)| c.bytes[at..at + n].to_vec())
                .collect()
        })
        .collect();
    let mut out = Vec::new();
    let mut starts = Vec::new();
    for (b, pictures) in video.chunks_exact(gop).enumerate() {
        starts.push(out.len());
        (0..gop).for_each(|n| out.extend(packet(b, n, &mut rng)));
        for &(at, n) in pictures {
            out.extend_from_slice(&c.bytes[at..at + n]);
        }
        for a in &audio {
            let from = b * sound;
            out.extend_from_slice(&a[from..(from + sound).min(a.len())]);
        }
    }
    (out, starts)
}

/// Adds the camera data track that every Sony MP4 has, one packet for each picture.
fn with_camera_data(path: &Path, out: &Path) {
    let bytes = std::fs::read(path).unwrap();
    let moov_at = memchr::memmem::rfind(&bytes, b"moov").unwrap() - 4;
    let len = u32_at(&bytes, moov_at);
    let mut moov = parse_atoms(&bytes[moov_at..moov_at + len])
        .unwrap()
        .remove(0);
    let video = moov
        .children()
        .iter()
        .find(|a| a.kind.0 == *b"trak")
        .unwrap()
        .clone();
    let count = u32_at(
        video
            .find(&[b"mdia", b"minf", b"stbl", b"stsz"])
            .unwrap()
            .payload()
            .unwrap(),
        8,
    );
    let mut rng = Rng(99);
    let mut file = bytes[..moov_at].to_vec();
    // The packets go into a media data box of their own.
    file.extend(((8 + count * PACKET) as u32).to_be_bytes());
    file.extend(b"mdat");
    let first = file.len();
    (0..count).for_each(|n| file.extend(packet(n / 12, n % 12, &mut rng)));

    let be = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
    let mut trak = video;
    let set = |trak: &mut Atom, path: &[&[u8; 4]], body: Vec<u8>| {
        trak.find_mut(path).unwrap().body = Body::Leaf(body);
    };
    let mut hdlr = vec![0; 8];
    hdlr.extend(b"meta");
    hdlr.extend([0; 13]);
    set(&mut trak, &[b"mdia", b"hdlr"], hdlr);
    let mut stsd = be(&[0, 1, 16]);
    stsd.extend(b"rtmd");
    stsd.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    let stbl: &[&[u8; 4]] = &[b"mdia", b"minf", b"stbl"];
    let kids = trak.find_mut(stbl).unwrap().children_mut();
    kids.retain(|a| matches!(&a.kind.0, b"stsd" | b"stts" | b"stsc" | b"stsz" | b"stco"));
    for a in kids {
        a.body = Body::Leaf(match &a.kind.0 {
            b"stsd" => stsd.clone(),
            b"stsc" => be(&[0, 1, 1, count as u32, 1]),
            b"stsz" => be(&[0, PACKET as u32, count as u32]),
            b"stco" => be(&[0, 1, first as u32]),
            _ => continue,
        });
    }
    let n = moov.children().len() as u32;
    footagefix_core::mp4::synth::set_track_id(&mut trak, n + 1).unwrap();
    moov.children_mut().push(trak);
    file.extend(moov.to_bytes());
    std::fs::write(out, file).unwrap();
}

struct Setup {
    dir: tempfile::TempDir,
    original: PathBuf,
    healthy: PathBuf,
    rsv: Vec<u8>,
    blocks: Vec<usize>,
}

fn setup(name: &str, rate: &str, gop: usize, sound: usize, args: &[&str]) -> Option<Setup> {
    let dir = tempfile::tempdir().unwrap();
    let original = make_long(dir.path(), name, "640x360", rate, args, 12)?;
    let clip = make_long(dir.path(), "clip.mov", "640x360", rate, args, 4)?;
    let healthy = dir.path().join("healthy.mov");
    with_camera_data(&clip, &healthy);
    let (rsv, blocks) = rsv(&read(&original), gop, sound);
    Some(Setup {
        dir,
        original,
        healthy,
        rsv,
        blocks,
    })
}

fn fix(s: &Setup, name: &str, bytes: &[u8]) -> FixReport {
    let work = s.dir.path().join(name);
    std::fs::create_dir_all(&work).unwrap();
    let input = work.join("C0001.RSV");
    std::fs::write(&input, bytes).unwrap();
    let d = diagnose::diagnose(&input).unwrap();
    assert_eq!(d.unfinished, Some(Unfinished::SonyRsv));
    assert_eq!(d.verdict.kind, VerdictKind::MissingIndex);
    pipeline::fix(
        &input,
        &FixOptions {
            reference: Some(ReferenceSource::File(s.healthy.clone())),
            out_dir: Some(work),
            overwrite: true,
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap()
}

fn run(name: &str, rate: &str, gop: usize, sound: usize, args: &[&str]) {
    let Some(s) = setup(name, rate, gop, sound, args) else {
        return;
    };
    let whole = &s.rsv;
    let all = Expect {
        pictures: 0.95,
        sound: 0.97,
        ..Expect::default()
    };
    // Damage shortens a file without an index, so what follows moves up.
    let some = Expect {
        pictures: 0.8,
        in_place: false,
        ..Expect::default()
    };
    let mut rng = Rng(7);
    let at = |b: usize, add: usize| (s.blocks[b] + add) as f64 / whole.len() as f64;
    let mut lost = whole.clone();
    let hole = s.blocks[8] + PACKET * gop + 60_000;
    lost.drain(hole..hole + 3_000);
    // Inside the last block's pictures.
    let last = s.blocks[s.blocks.len() - 1];
    let cases = [
        ("whole_blocks", whole.clone(), all),
        (
            "cut_in_pictures",
            whole[..last + PACKET * gop + 40_000].to_vec(),
            all,
        ),
        (
            "cut_in_sound",
            whole[..whole.len() - sound / 2].to_vec(),
            all,
        ),
        (
            "cut_in_camera_data",
            whole[..last + PACKET * 3 + 99].to_vec(),
            all,
        ),
        (
            "noise",
            // Over several pictures: noise inside one leaves no sign in the file.
            overwrite(whole, at(6, PACKET * gop + 30_000), 150_000, Some(&mut rng)),
            some,
        ),
        (
            "zeroed",
            overwrite(whole, at(6, PACKET * gop - 100_000), 200_000, None),
            some,
        ),
        ("lost_bytes", lost, some),
    ];
    for (damage, bytes, expect) in cases {
        let what = format!("{name}: {damage}");
        let r = fix(&s, damage, &bytes);
        let share = check(&what, &s.original, &r, expect);
        println!("{what}: {:.1} % of the pictures", share * 100.0);
        assert_eq!(r.winner, Some(StrategyId::GenericScan));
        if matches!(damage, "noise" | "zeroed" | "lost_bytes") {
            assert!(share < 1.0);
            assert!(!r.lost.is_empty(), "{what}: nothing reported lost");
        }
        if damage == "whole_blocks" {
            assert!(r.lost.is_empty(), "{:#?}", r.lost);
        }
    }
}

const X264: [&str; 12] = [
    "-c:v",
    "libx264",
    "-preset",
    "veryfast",
    "-pix_fmt",
    "yuv420p",
    "-b:v",
    "8M",
    "-bf",
    "2",
    "-x264opts",
    "aud=1:open-gop=0:scenecut=0:keyint=12:min-keyint=12",
];

#[test]
fn h264_with_stereo_sound() {
    let mut a = X264.to_vec();
    a.extend(["-c:a", "pcm_s16be"]);
    run("stereo.mov", "25", 12, 23_040 * 4, &a);
}

#[test]
fn h264_with_two_mono_tracks_of_24_bits() {
    let mut a = X264.to_vec();
    a.extend([
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "1:a",
        "-ac",
        "1",
        "-c:a",
        "pcm_s24be",
    ]);
    run("mono.mov", "25", 12, 23_040 * 3, &a);
}

#[test]
fn hevc_with_stereo_sound() {
    let a = [
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "8M",
        "-tag:v",
        "hvc1",
        "-x265-params",
        "log-level=error:aud=1:open-gop=0:scenecut=0:keyint=24:min-keyint=24",
        "-c:a",
        "pcm_s16be",
    ];
    run("hevc.mov", "50", 24, 23_040 * 4, &a);
}

/// Two lost `.RSV` recordings on a card, next to a healthy clip: one whose entry shows 0 bytes, and
/// one that is still listed.
#[test]
fn lost_recordings_on_a_card() {
    use common::card::{Card, Entry};
    let mut a = X264.to_vec();
    a.extend(["-c:a", "pcm_s16be"]);
    let Some(s) = setup("stereo.mov", "25", 12, 23_040 * 4, &a) else {
        return;
    };
    let cluster = 32 << 10;
    let mut card = Card::new(true, cluster, s.rsv.len() * 2 + (24 << 20), false);
    card.add(
        "C0001.MP4",
        &std::fs::read(&s.healthy).unwrap(),
        Entry::Listed,
    );
    let lost = &s.rsv[..s.rsv.len() - 50_000];
    card.add("C0002.RSV", lost, Entry::Empty);
    card.skip(40);
    card.add("C0003.RSV", &s.rsv, Entry::Listed);
    let image = s.dir.path().join("card.img");
    std::fs::write(&image, card.image()).unwrap();
    let r = pipeline::fix(
        &image,
        &FixOptions {
            out_dir: Some(s.dir.path().join("out")),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    let names: Vec<_> = r
        .children
        .iter()
        .map(|c| c.input.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(names, ["C0002.RSV", "C0003.RSV"], "{:#?}", r.notes);
    for c in &r.children {
        check("a card", &s.original, c, Expect::default());
    }
    assert!(
        s.rsv
            .starts_with(&std::fs::read(&r.children[0].input).unwrap())
    );
}

/// Every picture of a `.RSV` has a packet of camera data that looks like the start of one. When nothing
/// says how to read the recording, it must be asked about once and not once for each picture.
#[test]
fn a_recording_that_no_clip_fits_is_looked_at_once() {
    use common::card::{Card, Entry, Large};
    use footagefix_core::card::{self, Options};
    let mut a = X264.to_vec();
    a.extend(["-c:a", "pcm_s16be"]);
    let Some(s) = setup("stereo.mov", "25", 12, 23_040 * 4, &a) else {
        return;
    };
    // Clusters as small as the packets' sectors: each packet lies where a file could start.
    let cluster = 512;
    let used = s.rsv.len() + (4 << 20);
    let size = used + (256 << 20);
    let mut card = Card::large(false, cluster, size, used, false);
    let at = card.add("C0001.RSV", &s.rsv, Entry::Missing);
    let card = Large::new(card.image(), size as u64);
    let mut asked = 0;
    let (_, finds) = card::search(
        &card,
        &Options {
            join: true,
            decode: true,
            ..Default::default()
        },
        &mut |_| {
            asked += 1;
            None
        },
        &mut |_| {},
    )
    .unwrap();
    assert!(finds.recordings.is_empty());
    assert_eq!(asked, 1, "times the settings were looked for");
    assert_eq!(finds.notes.len(), 1, "{:#?}", finds.notes);
    assert!(finds.notes[0].contains(&at.to_string()));
    let read = footagefix_core::read_at::ReadAt::size(&card) + (64 << 20);
    assert!(card.read() < read, "{} MB read", card.read() >> 20);
}
