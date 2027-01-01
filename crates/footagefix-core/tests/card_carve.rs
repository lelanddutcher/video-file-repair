//! Lost recordings on memory cards, for cameras other than Canon. Each card is built cluster by
//! cluster the way such a camera fills it, with recordings made by ffmpeg, then handed to the
//! pipeline as an image. Every recovered picture is compared with the original.

mod common;
#[path = "common/streams.rs"]
mod streams;

use std::path::{Path, PathBuf};

use common::card::{Card, Entry};
use footagefix_core::pipeline::{self, FixOptions, FixReport, FixResult};
use streams::{Expect, check, make_long};

const KB: usize = 1 << 10;
const MB: usize = 1 << 20;

const H264: [&str; 12] = [
    "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-b:v", "3M", "-bf", "0",
    "-g", "15",
];
const HEVC: [&str; 12] = [
    "-c:v",
    "libx265",
    "-preset",
    "ultrafast",
    "-pix_fmt",
    "yuv420p",
    "-b:v",
    "3M",
    "-tag:v",
    "hvc1",
    "-x265-params",
    "log-level=error:keyint=15:bframes=0",
];
const AAC: [&str; 4] = ["-c:a", "aac", "-b:a", "128k"];
/// Another scene: no picture of it is a picture of the lost recording.
const OTHER: [&str; 2] = ["-vf", "hue=h=90"];

struct Bench {
    dir: tempfile::TempDir,
}

impl Bench {
    fn new() -> Bench {
        Bench {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn make(&self, name: &str, size: &str, seconds: u32, args: &[&[&str]]) -> Option<PathBuf> {
        make_long(self.dir.path(), name, size, "30", &args.concat(), seconds)
    }

    /// Repairs the card. Its image must stay as it is.
    fn fix(&self, image: &[u8]) -> FixReport {
        let path = self.dir.path().join("card.img");
        std::fs::write(&path, image).unwrap();
        let r = pipeline::fix(
            &path,
            &FixOptions {
                out_dir: Some(self.dir.path().join("out")),
                ..Default::default()
            },
            &mut |_| {},
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap() == image, "the card changed");
        assert_eq!(r.result, FixResult::Collection, "{:#?}", r.summary);
        r
    }
}

fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}

/// The recording as the camera leaves it when the power fails: no index, no length, and the last
/// `lost` bytes never written.
fn unfinished(p: &Path, lost: usize) -> Vec<u8> {
    let mut b = read(p);
    let at = |b: &[u8], k: &[u8]| memchr::memmem::find(b, k).unwrap();
    b.truncate(memchr::memmem::rfind(&b, b"moov").unwrap() - 4 - lost);
    let mdat = at(&b, b"mdat");
    b[mdat - 4..mdat].fill(0);
    b
}

fn names(r: &FixReport) -> Vec<String> {
    r.children
        .iter()
        .map(|c| c.input.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn child<'r>(r: &'r FixReport, name: &str) -> &'r FixReport {
    r.children
        .iter()
        .find(|c| c.input.ends_with(name))
        .unwrap_or_else(|| {
            panic!(
                "no {name} in {:?}: {:#?} {:#?}",
                names(r),
                r.summary,
                r.notes
            )
        })
}

fn says(r: &FixReport, what: &str) -> bool {
    r.summary.iter().any(|s| s.contains(what))
}

/// A cut-off recording keeps all but its last moment.
fn most() -> Expect {
    Expect {
        pictures: 0.93,
        sound: 0.95,
        ..Expect::default()
    }
}

#[test]
fn a_deleted_recording_comes_back_whole_and_healthy_files_are_left_alone() {
    for exfat in [false, true] {
        let b = Bench::new();
        let Some(kept) = b.make("kept.mp4", "640x360", 3, &[&H264, &AAC, &OTHER]) else {
            return;
        };
        let lost = b.make("lost.mp4", "640x360", 4, &[&H264, &AAC]).unwrap();
        let mut card = Card::new(exfat, 32 * KB, 12 * MB, true);
        card.add("GX010001.MP4", &read(&kept), Entry::Listed);
        card.add("GX010002.MP4", &read(&lost), Entry::Deleted);
        card.add("GX010003.MP4", &read(&kept), Entry::Listed);
        let r = b.fix(&card.image());
        // FAT32 loses the first letter of a deleted name.
        let name = if exfat {
            "GX010002.MP4"
        } else {
            "_X010002.MP4"
        };
        assert_eq!(names(&r), [name], "exFAT {exfat}");
        let c = child(&r, name);
        assert_eq!(c.result, FixResult::NothingToRepair, "{:#?}", c.summary);
        assert!(says(c, "was deleted from the card"), "{:#?}", c.summary);
        assert!(c.lost.is_empty());
        assert!(
            read(&c.input) == read(&lost),
            "the copy is not the original"
        );
    }
}

#[test]
fn a_card_with_healthy_files_only_has_nothing_lost() {
    let b = Bench::new();
    let Some(a) = b.make("a.mp4", "640x360", 3, &[&H264, &AAC]) else {
        return;
    };
    let p = b.make("p.mp4", "320x180", 3, &[&H264, &AAC]).unwrap();
    for exfat in [false, true] {
        let mut card = Card::new(exfat, 32 * KB, 12 * MB, true);
        card.add("GX010001.MP4", &read(&a), Entry::Listed);
        card.add_pair(
            ("GX010002.MP4", &read(&a), Entry::Listed, 8),
            ("GL010002.LRV", &read(&p), Entry::Listed, 2),
        );
        let r = b.fix(&card.image());
        assert!(r.children.is_empty(), "{:?}", names(&r));
        assert!(says(&r, "No lost recordings"), "{:#?}", r.summary);
    }
}

/// Power loss: the file shows 0 bytes or is not there at all.
#[test]
fn an_unfinished_recording_with_0_bytes_is_found_and_repaired() {
    power_loss("DJI_0002.MP4", &H264, &AAC, true, Entry::Empty);
}

#[test]
fn an_unfinished_recording_that_only_the_table_knows_is_found_and_repaired() {
    power_loss("GX010002.MP4", &HEVC, &AAC, false, Entry::MissingWithTable);
}

#[test]
fn an_unfinished_recording_with_uncompressed_sound_is_found_and_repaired() {
    let pcm = ["-c:a", "pcm_s16be"];
    power_loss("C0002.MOV", &H264, &pcm, true, Entry::Missing);
}

fn power_loss(name: &str, video: &[&str], sound: &[&str], exfat: bool, entry: Entry) {
    {
        let b = Bench::new();
        let ext = name.rsplit('.').next().unwrap().to_ascii_lowercase();
        let (clip, whole) = (format!("clip.{ext}"), format!("whole.{ext}"));
        let Some(clip) = b.make(&clip, "640x360", 2, &[video, sound, &OTHER]) else {
            return;
        };
        let whole = b.make(&whole, "640x360", 4, &[video, sound]).unwrap();
        let mut card = Card::new(exfat, 32 * KB, 12 * MB, false);
        card.add("DJI_0001.MP4", &read(&clip), Entry::Listed);
        let at = card.add(name, &unfinished(&whole, 30_000), entry);
        let r = b.fix(&card.image());
        assert_eq!(r.children.len(), 1, "{name}: {:?}", names(&r));
        let c = &r.children[0];
        if entry == Entry::Empty {
            assert!(c.input.ends_with(name), "{:?}", names(&r));
            assert!(says(c, "0 bytes") && says(c, "a guess"), "{:#?}", c.summary);
        } else {
            let ext = ext.to_ascii_uppercase();
            assert!(c.input.ends_with(format!("recovered_{at}.{ext}")));
        }
        check(name, &whole, c, most());
        // Nothing was written behind it, so nothing can be missing.
        assert!(!says(c, "did not find the rest"), "{:#?}", c.summary);
    }
}

/// The two files of one take, a few clusters each in turn.
#[test]
fn a_deleted_recording_and_its_preview_copy_are_taken_apart() {
    for (exfat, entry, video) in [
        (false, Entry::Deleted, &H264),
        (true, Entry::Deleted, &HEVC),
        (true, Entry::Missing, &H264),
    ] {
        let b = Bench::new();
        let Some(main) = b.make("main.mp4", "640x360", 5, &[video, &AAC]) else {
            return;
        };
        let small = ["-b:v", "1M"];
        let proxy = b
            .make("proxy.mp4", "320x180", 5, &[&H264, &small, &AAC, &OTHER])
            .unwrap();
        let mut card = Card::new(exfat, 32 * KB, 12 * MB, true);
        let (m, p) = card.add_pair(
            ("GX010001.MP4", &read(&main), entry, 8),
            ("GL010001.LRV", &read(&proxy), entry, 2),
        );
        let r = b.fix(&card.image());
        assert_eq!(r.children.len(), 2, "{:?} {:#?}", names(&r), r.notes);
        for (at, original) in [(m, &main), (p, &proxy)] {
            let c = r
                .children
                .iter()
                .find(|c| read(&c.input) == read(original))
                .unwrap_or_else(|| panic!("exFAT {exfat} {entry:?}: the file at {at} differs"));
            assert_eq!(c.result, FixResult::NothingToRepair, "{:#?}", c.summary);
        }
    }
}

/// The same with the power gone: no index, no table, no entry. The pieces are found by their
/// content alone.
#[test]
fn an_unfinished_recording_and_its_preview_copy_are_taken_apart() {
    unfinished_pair(&H264, 8);
}

#[test]
fn an_unfinished_hevc_recording_and_its_preview_copy_are_taken_apart() {
    unfinished_pair(&HEVC, 5);
}

fn unfinished_pair(video: &[&str], turn: usize) {
    {
        let b = Bench::new();
        let Some(clip) = b.make("clip.mp4", "640x360", 2, &[video, &AAC, &OTHER]) else {
            return;
        };
        let small: &[&[&str]] = &[&H264, &["-b:v", "1M"], &AAC];
        let small_clip = b
            .make("small.mp4", "320x180", 2, &[small, &[&OTHER]].concat())
            .unwrap();
        let main = b.make("main.mp4", "640x360", 4, &[video, &AAC]).unwrap();
        let proxy = b.make("proxy.mp4", "320x180", 4, small).unwrap();
        let mut card = Card::new(true, 32 * KB, 12 * MB, false);
        card.add_pair(
            ("GX010001.MP4", &read(&clip), Entry::Listed, 8),
            ("GL010001.LRV", &read(&small_clip), Entry::Listed, 2),
        );
        let (m, p) = card.add_pair(
            ("GX010002.MP4", &unfinished(&main, 0), Entry::Empty, turn),
            ("GL010002.LRV", &unfinished(&proxy, 0), Entry::Empty, 1),
        );
        let r = b.fix(&card.image());
        assert_eq!(r.children.len(), 2, "{:?} {:#?}", names(&r), r.notes);
        for (at, original, bytes) in [
            (m, &main, unfinished(&main, 0)),
            (p, &proxy, unfinished(&proxy, 0)),
        ] {
            let c = child(&r, &format!("recovered_{at}.MP4"));
            let got = read(&c.input);
            assert!(
                bytes.starts_with(&got),
                "the copy at {at} is not the original"
            );
            check("pair", original, c, most());
            assert!(says(c, "pieces with other files"), "{:#?}", c.summary);
        }
    }
}

/// The recording as a drone writes it: data of the camera's own in front of every chunk of pictures, in a
/// few lengths, which no track of the index names.
fn with_camera_data(p: &Path) -> Vec<u8> {
    let b = read(p);
    let be = |at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let moov = memchr::memmem::rfind(&b, b"moov").unwrap() - 4;
    // The video track is the first one.
    let tables: Vec<usize> = memchr::memmem::find_iter(&b[moov..], b"stco")
        .map(|i| moov + i + 8)
        .collect();
    let chunks = |t: usize| (0..be(t)).map(move |i| t + 4 + i * 4);
    let mut pictures: Vec<usize> = chunks(tables[0]).map(be).collect();
    pictures.sort();
    let mut out = b[..pictures[0]].to_vec();
    // `(old position, bytes put in before it)`
    let mut moved = Vec::new();
    let mut noise = 1u32;
    for (i, &at) in pictures.iter().enumerate() {
        let n = [10_562, 10_582][i % 2];
        out.extend((0..n).map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        }));
        moved.push((at, out.len() - at));
        let end = pictures.get(i + 1).copied().unwrap_or(moov);
        out.extend(&b[at..end]);
    }
    let index = out.len();
    out.extend(&b[moov..]);
    for at in tables.into_iter().flat_map(chunks) {
        let old = be(at);
        let by = moved.iter().rev().find(|m| m.0 <= old).map_or(0, |m| m.1);
        let to = index + at - moov;
        out[to..to + 4].copy_from_slice(&((old + by) as u32).to_be_bytes());
    }
    let mdat = memchr::memmem::find(&b, b"mdat").unwrap() - 4;
    out[mdat..mdat + 4].copy_from_slice(&((index - mdat) as u32).to_be_bytes());
    out
}

/// Pictures and sound alone do not say where such a recording goes on: behind the other file's
/// piece comes more of the camera's own data.
#[test]
fn an_unfinished_recording_with_camera_data_and_its_preview_copy_are_taken_apart() {
    let b = Bench::new();
    let few = ["-g", "30"];
    let Some(clip) = b.make("clip.mp4", "640x360", 2, &[&H264, &few, &AAC, &OTHER]) else {
        return;
    };
    let main = b
        .make("main.mp4", "640x360", 4, &[&H264, &few, &AAC])
        .unwrap();
    let small: &[&[&str]] = &[&H264, &["-b:v", "1M"], &AAC];
    let proxy = b.make("proxy.mp4", "320x180", 4, small).unwrap();
    let small_clip = b
        .make("small.mp4", "320x180", 2, &[small, &[&OTHER]].concat())
        .unwrap();
    let drone = b.dir.path().join("drone.mp4");
    std::fs::write(&drone, with_camera_data(&main)).unwrap();
    let mut card = Card::new(true, 32 * KB, 16 * MB, false);
    card.add_pair(
        ("DJI_0001.MP4", &with_camera_data(&clip), Entry::Listed, 8),
        ("DJI_0001.LRF", &read(&small_clip), Entry::Listed, 2),
    );
    let (m, _) = card.add_pair(
        ("DJI_0002.MP4", &unfinished(&drone, 0), Entry::Empty, 8),
        ("DJI_0002.LRF", &unfinished(&proxy, 0), Entry::Empty, 2),
    );
    let r = b.fix(&card.image());
    assert_eq!(r.children.len(), 2, "{:?} {:#?}", names(&r), r.notes);
    let c = child(&r, &format!("recovered_{m}.MP4"));
    assert!(
        unfinished(&drone, 0).starts_with(&read(&c.input)),
        "the copy is not the original"
    );
    check("camera data", &main, c, most());
}

/// Canon writes the index in front of the pictures, so it is in place even when they are not.
#[test]
fn a_deleted_recording_with_its_index_in_front_is_put_together() {
    let b = Bench::new();
    let front = ["-movflags", "+faststart"];
    let Some(main) = b.make("main.mp4", "640x360", 5, &[&H264, &AAC, &front]) else {
        return;
    };
    let proxy = b
        .make("proxy.mp4", "320x180", 5, &[&H264, &AAC, &OTHER, &front])
        .unwrap();
    let mut card = Card::new(true, 32 * KB, 12 * MB, true);
    card.add_pair(
        ("MVI_0001.MP4", &read(&main), Entry::Missing, 8),
        ("MVI_0002.MP4", &read(&proxy), Entry::Missing, 2),
    );
    let r = b.fix(&card.image());
    assert_eq!(r.children.len(), 2, "{:?} {:#?}", names(&r), r.notes);
    for original in [&main, &proxy] {
        assert!(
            r.children.iter().any(|c| read(&c.input) == read(original)),
            "a copy is not the original: {:#?}",
            r.children.iter().map(|c| &c.summary).collect::<Vec<_>>()
        );
    }
}

/// A dash camera with two lenses: both files have the same settings.
#[test]
fn two_recordings_with_the_same_settings_are_taken_apart() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", "640x360", 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let front = b.make("front.mp4", "640x360", 4, &[&H264, &AAC]).unwrap();
    let rear = ["-vf", "hflip"];
    let rear = b
        .make("rear.mp4", "640x360", 4, &[&H264, &AAC, &rear])
        .unwrap();
    let mut card = Card::new(false, 32 * KB, 12 * MB, false);
    card.add("F0001.MP4", &read(&clip), Entry::Listed);
    let (f, k) = card.add_pair(
        ("F0002.MP4", &unfinished(&front, 0), Entry::Missing, 4),
        ("R0002.MP4", &unfinished(&rear, 0), Entry::Missing, 4),
    );
    let r = b.fix(&card.image());
    assert_eq!(r.children.len(), 2, "{:?} {:#?}", names(&r), r.notes);
    for (at, original) in [(f, &front), (k, &rear)] {
        let c = child(&r, &format!("recovered_{at}.MP4"));
        check("two lenses", original, c, most());
    }
}

/// Behind the recording lies an older one from the same camera. Its pictures must not end up in the
/// repaired file, and the report must not promise a whole recording.
#[test]
fn an_older_recording_behind_the_lost_one_stays_out() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", "640x360", 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let old = b
        .make("old.mp4", "640x360", 4, &[&H264, &AAC, &["-vf", "negate"]])
        .unwrap();
    let new = b.make("new.mp4", "640x360", 4, &[&H264, &AAC]).unwrap();
    let mut card = Card::new(true, 32 * KB, 12 * MB, true);
    card.add("DJI_0001.MP4", &read(&clip), Entry::Listed);
    // The old one starts first, and the new one took its first clusters.
    let new = (unfinished(&new, 0), new);
    let took = new.0.len().div_ceil(32 * KB);
    let old = read(&old);
    let half = &old[took / 2 * 32 * KB..];
    let n = new.0.len();
    let at = card.add("DJI_0002.MP4", &new.0[..n / 2], Entry::Missing);
    card.add("OLD.BIN", half, Entry::Missing);
    let r = b.fix(&card.image());
    let c = child(&r, &format!("recovered_{at}.MP4"));
    check(
        "older",
        &new.1,
        c,
        Expect {
            pictures: 0.4,
            sound: 0.95,
            ..Expect::default()
        },
    );
    assert!(says(c, "did not find the rest"), "{:#?}", c.summary);
    assert!(!says(c, "Nothing that was recorded is missing"));
    assert!(!c.lost.is_empty());
}

/// A new file took a part of a deleted one.
#[test]
fn a_partly_overwritten_recording_is_not_called_whole() {
    let b = Bench::new();
    let Some(lost) = b.make("lost.mp4", "640x360", 8, &[&H264, &AAC]) else {
        return;
    };
    let kept = b
        .make("kept.mp4", "320x180", 1, &[&H264, &AAC, &OTHER])
        .unwrap();
    let mut card = Card::new(true, 32 * KB, 12 * MB, true);
    let data = read(&lost);
    let n = data.len().div_ceil(32 * KB);
    card.add_at(
        "GX010001.MP4",
        &data,
        Entry::Deleted,
        &(4..4 + n).collect::<Vec<_>>(),
    );
    let k = read(&kept).len().div_ceil(32 * KB);
    let taken: Vec<usize> = (4 + n / 2..4 + n / 2 + k).collect();
    card.add_at("GX010002.MP4", &read(&kept), Entry::Listed, &taken);
    let r = b.fix(&card.image());
    assert_eq!(names(&r), ["GX010001.MP4"]);
    let c = child(&r, "GX010001.MP4");
    assert!(says(c, "newer files took their place"), "{:#?}", c.summary);
    assert!(!says(c, "Nothing that was recorded is missing"));
    assert!(!c.lost.is_empty());
    // What the new file holds never shows up in the old one.
    let got = read(&c.input);
    let hole = n / 2 * 32 * KB;
    assert!(got[hole..hole + k * 32 * KB].iter().all(|&x| x == 0));
    assert!(got[..hole] == data[..hole]);
}

/// Formatted: the list is empty, and says nothing about anything.
#[test]
fn a_formatted_card_gives_its_recordings_back() {
    let b = Bench::new();
    let Some(one) = b.make("one.mp4", "640x360", 3, &[&H264, &AAC]) else {
        return;
    };
    let two = b
        .make("two.mov", "640x360", 3, &[&HEVC, &AAC, &OTHER])
        .unwrap();
    for table in [true, false] {
        let mut card = Card::new(false, 32 * KB, 12 * MB, true);
        let x = card.add("A.MP4", &read(&one), Entry::Missing);
        card.skip(3);
        let y = card.add("B.MOV", &read(&two), Entry::Missing);
        let mut img = card.image();
        if !table {
            img[..512].fill(0);
            // The start of a card without a list still has to look like one.
            img[510..512].copy_from_slice(&[0x55, 0xaa]);
            img[450] = 0x0c;
            img[454] = 1;
        }
        let r = b.fix(&img);
        assert_eq!(
            names(&r),
            [format!("recovered_{x}.MP4"), format!("recovered_{y}.MOV")]
        );
        for (c, original) in r.children.iter().zip([&one, &two]) {
            assert_eq!(c.result, FixResult::NothingToRepair);
            assert!(read(&c.input) == read(original));
        }
    }
}

/// No clip on the card: the settings come from the recording and FootageFix's own profiles.
#[test]
fn an_unfinished_recording_alone_on_the_card() {
    let b = Bench::new();
    // Repeats its settings in the stream, as DJI and many dash cameras do.
    let own: &[&str] = &["-x264opts", "repeat-headers=1"];
    let Some(whole) = b.make("whole.mp4", "640x360", 4, &[&H264, own, &AAC]) else {
        return;
    };
    let mut card = Card::new(true, 32 * KB, 12 * MB, false);
    let at = card.add("DJI_0001.MP4", &unfinished(&whole, 10_000), Entry::Missing);
    let r = b.fix(&card.image());
    let c = child(&r, &format!("recovered_{at}.MP4"));
    assert_eq!(c.result, FixResult::Repaired, "{:#?}", c.summary);
    let new = streams::pictures(c.output.as_ref().unwrap());
    let old = streams::pictures(&whole);
    assert!(
        new.len() * 100 >= old.len() * 93,
        "{} of {}",
        new.len(),
        old.len()
    );
    assert!(new.iter().zip(&old).all(|(a, b)| a.1 == b.1));
}

/// Cameras use the same names again on every card. What one card gave must not pass for what the
/// next one holds.
#[test]
fn a_second_card_with_the_same_names_gives_its_own_recordings() {
    let b = Bench::new();
    let Some(one) = b.make("one.mp4", "320x180", 2, &[&H264, &AAC]) else {
        return;
    };
    let two = b
        .make("two.mp4", "320x180", 2, &[&H264, &AAC, &OTHER])
        .unwrap();
    let card = |p: &Path| {
        let mut card = Card::new(true, 32 * KB, 6 * MB, true);
        let at = card.add("GX010001.MP4", &read(p), Entry::Deleted);
        (card.image(), at)
    };
    let (first, _) = card(&one);
    let (second, at) = card(&two);
    for (image, name, original) in [
        (&first, "GX010001.MP4", &one),
        (&second, &*format!("recovered_{at}.MP4"), &two),
        // The first card again: its copy is there already.
        (&first, "GX010001.MP4", &one),
    ] {
        let r = b.fix(image);
        assert_eq!(names(&r), [name], "{:#?}", r.notes);
        assert!(read(&r.children[0].input) == read(original));
    }
}

/// Without joining, only the first piece is given out, and it is not called whole.
#[test]
fn a_first_piece_alone_is_not_called_whole() {
    let b = Bench::new();
    let Some(main) = b.make("main.mp4", "640x360", 4, &[&H264, &AAC]) else {
        return;
    };
    let proxy = b
        .make("proxy.mp4", "320x180", 4, &[&H264, &AAC, &OTHER])
        .unwrap();
    let mut card = Card::new(true, 32 * KB, 12 * MB, true);
    card.add("GX010001.MP4", &read(&main), Entry::Listed);
    let (m, _) = card.add_pair(
        ("GX010002.MP4", &read(&main), Entry::Missing, 8),
        ("GL010002.LRV", &read(&proxy), Entry::Missing, 2),
    );
    let image = b.dir.path().join("card.img");
    std::fs::write(&image, card.image()).unwrap();
    let (_, _, finds) = pipeline::strategies::scan_card(&image, false, &mut |_| {}).unwrap();
    let r = finds.recordings.iter().find(|r| r.offset == m).unwrap();
    assert!(r.length <= 8 * 32 * KB as u64, "{r:#?}");
    assert!(!r.doubts().is_empty(), "{r:#?}");
}
