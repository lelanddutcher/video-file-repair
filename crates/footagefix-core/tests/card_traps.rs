//! Memory cards that lead a search astray: old recordings of the same camera in the way, tables and
//! entries that are out of date, and sizes at which a careless search takes hours.

#[path = "common/bench.rs"]
mod bench;
mod common;
#[path = "common/streams.rs"]
mod streams;

use bench::*;
use common::card::{Card, Entry, Large};
use footagefix_core::card::space::Space;
use footagefix_core::card::{self, Finds, Options};
use footagefix_core::pipeline::FixResult;
use streams::{Expect, Rng, check};

const GB: u64 = 1 << 30;
/// Small pictures, all alike: what one camera records with one setting.
const SIZE: &str = "640x360";

/// Whatever part of the original came back: only its own pictures count.
fn some(pictures: f64) -> Expect {
    Expect {
        pictures,
        sound: 0.9,
        ..Expect::default()
    }
}

/// Searches a large card. Returns what was found and how much was read for it.
fn search(img: Vec<u8>, size: u64) -> (Finds, u64) {
    let card = Large::new(img, size);
    let opts = Options {
        join: true,
        decode: true,
        ..Default::default()
    };
    let (_, finds) = card::search(&card, &opts, &mut |_| None, &mut |_| {}).unwrap();
    (finds, card.read())
}

/// The place in the file where its picture number `n` or a later one is cut by exactly one cluster
/// border: `(border, end of the picture)`.
fn cut_picture(all: &[Sample], n: usize, unit: usize) -> (usize, usize) {
    all.iter()
        .filter(|s| s.video)
        .skip(n)
        .map(|s| ((s.at / unit + 1) * unit, s))
        .find(|(b, s)| s.at + 300 < *b && *b + 300 < s.end && s.end < b + unit)
        .map(|(b, s)| (b, s.end))
        .expect("a picture with one border in it")
}

/// Clusters of a file of `n` bytes from `first` on.
fn clusters(first: usize, n: usize, unit: usize) -> Vec<usize> {
    (first..first + n.div_ceil(unit)).collect()
}

#[test]
fn whole_sound_before_the_end_does_not_stall_the_search() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let main = b.make("main.mp4", SIZE, 3, &[&H264, &AAC]).unwrap();
    let unit = 32 * KB;
    let (all, whole) = (samples(&main), read(&main));
    // The last cluster holds a whole frame of sound and the start of a picture, then nothing. Behind it
    // lies other data.
    let end = (all.windows(3).skip(60))
        // A frame that says where it ends: two channels in one element.
        .filter(|w| w[0].video && whole[w[1].at] == 0x21 && w[2].video)
        .map(|w| (w[1].at, w[2].at + 1000))
        .find(|(sound, end)| sound / unit == (end + 2000) / unit)
        .unwrap()
        .1;
    let mut lost = unfinished(&main, 0)[..end].to_vec();
    lost.resize(end.next_multiple_of(unit), 0);
    lost.extend(Rng(11).bytes(40 * unit));
    let size = GB + GB / 2;
    let mut card = Card::large(true, unit, size as usize, 12 * MB, false);
    card.add("DJI_0001.MP4", &read(&clip), Entry::Listed);
    let at = card.add("DJI_0002.MP4", &lost, Entry::Missing);
    let (finds, bytes) = search(card.image(), size);
    assert_eq!(finds.recordings.len(), 1, "{finds:#?}");
    assert_eq!(finds.recordings[0].offset, at);
    assert!(finds.recordings[0].may_go_on);
    assert!(bytes < 2 * size, "{} MB read", bytes >> 20);
}

#[test]
fn finished_recordings_cost_no_second_reading_of_the_card() {
    let b = Bench::new();
    let Some(one) = b.make("one.mp4", "320x180", 1, &[&H264, &AAC]) else {
        return;
    };
    let data = read(&one);
    let size = GB + GB / 2;
    let mut card = Card::large(true, 32 * KB, size as usize, 12 * MB, false);
    for entry in [
        Entry::Deleted,
        Entry::Missing,
        Entry::Deleted,
        Entry::Missing,
    ] {
        card.add("GX010001.MP4", &data, entry);
    }
    let (finds, bytes) = search(card.image(), size);
    assert_eq!(finds.recordings.len(), 4, "{finds:#?}");
    assert!(finds.recordings.iter().all(|r| r.doubts().is_empty()));
    assert!(bytes < size + size / 4, "{} MB read", bytes >> 20);
}

/// exFAT keeps the chain of a deleted file. A new recording that starts at the same cluster lies in
/// one piece and has no chain, so the old one's leads to old pictures.
#[test]
fn the_chain_of_an_older_deleted_file_is_not_followed() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let old = b
        .make("old.mp4", SIZE, 6, &[&H264, &AAC, &["-vf", "negate"]])
        .unwrap();
    let new = b.make("new.mp4", SIZE, 4, &[&H264, &AAC]).unwrap();
    let unit = 32 * KB;
    let mut card = Card::new(true, unit, 12 * MB, false);
    card.add("DJI_0001.MP4", &read(&clip), Entry::Listed);
    let first = card.next();
    let (old, new_data) = (read(&old), unfinished(&new, 0));
    let n = old.len().div_ceil(unit);
    let mut own: Vec<usize> = (first..first + 9).collect();
    own.extend(first + 120..first + 120 + n - 9);
    card.add_at("DJI_0002.MP4", &old, Entry::Deleted, &own);
    let all = clusters(first, new_data.len(), unit);
    let at = card.add_at("DJI_0003.MP4", &new_data, Entry::Empty, &all);
    let r = b.fix(&card.image());
    let c = r.children.iter().find(|c| {
        let name = c.input.file_name().unwrap().to_string_lossy().into_owned();
        name.contains("DJI_000") || name.contains(&at.to_string())
    });
    check("stale chain", &new, c.expect("the new recording"), most());
}

/// A camera that takes its clusters ahead of time: the end of the chain was never written, and holds
/// an older recording of the same camera.
#[test]
fn clusters_taken_ahead_of_time_give_no_old_pictures() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let old = b
        .make("old.mp4", SIZE, 6, &[&H264, &AAC, &["-vf", "negate"]])
        .unwrap();
    let new = b.make("new.mp4", SIZE, 4, &[&H264, &AAC]).unwrap();
    let unit = 32 * KB;
    let all = samples(&new);
    let (cut, _) = cut_picture(&all, 80, unit);
    for exfat in [false, true] {
        let mut card = Card::new(exfat, unit, 12 * MB, false);
        card.add("GX010001.MP4", &read(&clip), Entry::Listed);
        let first = card.next();
        let old = read(&old);
        let n = old.len().div_ceil(unit);
        let own = clusters(first, old.len(), unit);
        card.add_at("OLD.MP4", &old, Entry::Missing, &own);
        // On exFAT a chain is only written when the file is not in one piece.
        let mut own = own;
        if exfat {
            own.push(first + n + 3);
        }
        let data = &unfinished(&new, 0)[..cut];
        let at = card.add_at("GX010002.MP4", data, Entry::MissingWithTable, &own);
        let r = b.fix(&card.image());
        let c = child(&r, &format!("recovered_{at}.MP4"));
        check("taken ahead", &new, c, some(0.6));
        assert!(says(c, "did not find the rest"), "{:#?}", c.summary);
        assert!(!says(c, "Nothing that was recorded is missing"));
    }
}

/// Old pictures of the same camera lie exactly where the next picture would be, some clusters on.
#[test]
fn a_recording_does_not_go_on_in_an_older_one() {
    let b = Bench::new();
    // Mirrored as well, this test picture would be nearly the same one in brightness.
    let old_scene: &[&str] = &["-vf", "negate"];
    for (codec, what) in [(&H264, "H.264"), (&HEVC, "HEVC")] {
        let Some(clip) = b.make("clip.mp4", SIZE, 2, &[codec, &AAC, &OTHER]) else {
            return;
        };
        let old = b
            .make("old.mp4", SIZE, 6, &[codec, &AAC, old_scene])
            .unwrap();
        let new = b.make("new.mp4", SIZE, 4, &[codec, &AAC]).unwrap();
        let unit = 32 * KB;
        let all = samples(&new);
        let pictures: Vec<Sample> = samples(&old).into_iter().filter(|s| s.video).collect();
        let old = read(&old);
        // A keyframe every 15 pictures. The older one goes on with a keyframe, just behind one, far from
        // one, and with the very number that is expected.
        for (n, k) in [(75, 60), (75, 61), (75, 68), (62, 63), (50, 65), (82, 67)] {
            let (cut, end) = cut_picture(&all, n, unit);
            let mut card = Card::new(true, unit, 12 * MB, true);
            card.add("GX010001.MP4", &read(&clip), Entry::Listed);
            let data = &unfinished(&new, 0)[..cut];
            let at = card.add("GX010002.MP4", data, Entry::Missing);
            card.skip(3);
            let mut rest = Rng(5).bytes(end % unit);
            rest.extend(&old[pictures[k].at..]);
            card.add("OLD.BIN", &rest, Entry::Missing);
            let r = b.fix(&card.image());
            let c = child(&r, &format!("recovered_{at}.MP4"));
            check(&format!("{what}, picture {k}"), &new, c, some(0.4));
            assert!(
                says(c, "did not find the rest"),
                "{what} {k}: {:#?}",
                c.summary
            );
            std::fs::remove_dir_all(b.dir.path().join("out")).unwrap();
        }
        for f in ["clip.mp4", "old.mp4", "new.mp4"] {
            std::fs::remove_file(b.dir.path().join(f)).unwrap();
        }
    }
}

/// The same while a preview copy is written in turn: where the next piece of the recording would be lies an
/// older one. The pieces before it met the same distances again and again.
#[test]
fn an_older_recording_in_the_next_turn_stays_out() {
    let b = Bench::new();
    let small: &[&str] = &["-b:v", "1M"];
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let small_clip = b
        .make("small.mp4", "320x180", 2, &[&H264, small, &AAC, &OTHER])
        .unwrap();
    let old = b
        .make("old.mp4", SIZE, 6, &[&H264, &AAC, &["-vf", "negate"]])
        .unwrap();
    let new = b.make("new.mp4", SIZE, 6, &[&H264, &AAC]).unwrap();
    let proxy = b
        .make("proxy.mp4", "320x180", 6, &[&H264, small, &AAC])
        .unwrap();
    let (unit, turn) = (32 * KB, 4);
    let all = samples(&new);
    let pictures: Vec<Sample> = samples(&old).into_iter().filter(|s| s.video).collect();
    let old = read(&old);
    for (n, k) in [
        (60, 60),
        (80, 61),
        (95, 67),
        (110, 68),
        (125, 63),
        (140, 65),
    ] {
        // The power fails at the end of a turn, inside a picture.
        let (cut, end) = cut_picture(&all, n, turn * unit);
        let turns = cut / (turn * unit);
        assert!(turns >= 4, "{turns} turns");
        let mut card = Card::new(true, unit, 16 * MB, true);
        card.add("GX010001.MP4", &read(&clip), Entry::Listed);
        card.add("GL010001.LRV", &read(&small_clip), Entry::Listed);
        let (at, _) = card.add_pair(
            (
                "GX010002.MP4",
                &unfinished(&new, 0)[..cut],
                Entry::Missing,
                turn,
            ),
            (
                "GL010002.LRV",
                &unfinished(&proxy, 0)[..turns * unit],
                Entry::Missing,
                1,
            ),
        );
        let mut rest = Rng(5).bytes(end - cut);
        rest.extend(&old[pictures[k].at..]);
        card.add("OLD.BIN", &rest, Entry::Missing);
        let r = b.fix(&card.image());
        let c = child(&r, &format!("recovered_{at}.MP4"));
        assert!(
            read(&c.input).len() <= cut,
            "picture {k} behind {turns} turns: {} bytes of {cut}",
            read(&c.input).len()
        );
        check(&format!("picture {k}"), &new, c, some(0.3));
        assert!(says(c, "did not find the rest"), "{k}: {:#?}", c.summary);
        std::fs::remove_dir_all(b.dir.path().join("out")).unwrap();
    }
}

/// Nothing can check MPEG-4 pictures against an index. Such a deleted file comes back, but not with the
/// recording that was made in its place, and never without a doubt.
#[test]
fn a_file_that_nothing_can_check_does_not_swallow_a_newer_recording() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let new = b.make("new.mp4", SIZE, 3, &[&H264, &AAC]).unwrap();
    let mpeg4: &[&str] = &["-c:v", "mpeg4", "-b:v", "6M"];
    let front: &[&str] = &["-movflags", "+faststart"];
    let behind: &[&str] = &[];
    let unit = 32 * KB;
    for (name, index) in [("behind.mp4", behind), ("front.mp4", front)] {
        let old = read(&b.make(name, SIZE, 10, &[mpeg4, &AAC, index]).unwrap());
        for (entry, used) in [
            (Entry::Deleted, true),
            (Entry::Missing, true),
            (Entry::Deleted, false),
        ] {
            let what = format!("{name} {entry:?} {used}");
            let mut card = Card::new(true, unit, 16 * MB, false);
            card.add("DJI_0001.MP4", &read(&clip), Entry::Listed);
            let first = card.next();
            let a = card.add("DJI_0002.MP4", &old, entry);
            let data = unfinished(&new, 0);
            let own = clusters(first + 30, data.len(), unit);
            let at = card.offset_of(first + 30);
            if used {
                card.add_at("DJI_0003.MP4", &data, Entry::Missing, &own);
            }
            let r = b.fix(&card.image());
            assert_eq!(
                r.children.len(),
                1 + used as usize,
                "{what}: {:?}",
                names(&r)
            );
            let lost = format!("recovered_{at}.MP4");
            if used {
                check(&what, &new, child(&r, &lost), most());
            }
            let c = (r.children.iter())
                .find(|c| !c.input.ends_with(&lost))
                .unwrap();
            let got = read(&c.input);
            assert_eq!(got.len(), old.len(), "{what} at {a}");
            let (from, to) = (30 * unit, (30 + own.len()) * unit);
            if !used {
                assert!(got == old, "{what}");
            } else if name == "front.mp4" && entry == Entry::Missing {
                // Nothing says whether the newer one lies on this one or between two pieces of it.
                let other = &data[data.len() / 2..][..64];
                assert!(memchr::memmem::find(&got, other).is_none(), "{what}");
            } else {
                // The newer one can end a little early, in front of its last cluster.
                assert!(
                    got[from..to - unit].iter().all(|&x| x == 0),
                    "{what}: the newer recording is in the older one"
                );
                assert!(got[..from] == old[..from] && got[to..] == old[to..]);
            }
            assert!(!c.lost.is_empty(), "{what}: {:#?}", c.summary);
            std::fs::remove_dir_all(b.dir.path().join("out")).unwrap();
        }
    }
}

/// A recording in fragments says where each one ends, but not whether another one followed.
#[test]
fn a_recording_in_fragments_with_other_data_behind_it_may_go_on() {
    let b = Bench::new();
    let parts: &[&str] = &["-movflags", "frag_keyframe+empty_moov"];
    let Some(main) = b.make("main.mp4", SIZE, 4, &[&H264, &AAC, parts]) else {
        return;
    };
    let data = read(&main);
    let last = memchr::memmem::rfind(&data, b"mdat").unwrap() + 4;
    let end = memchr::memmem::rfind(&data, b"mfra").unwrap() - 4;
    let unit = 32 * KB;
    // All of it, then without the small index at the end, then with a part overwritten.
    for (length, taken, more) in [(data.len(), 0, false), (end, 0, false), (end, 3000, true)] {
        let mut card = Card::new(true, unit, 12 * MB, false);
        let mut part = data[..length].to_vec();
        if taken > 0 {
            part.truncate(last + 2000);
            part.extend(Rng(7).bytes(end - last - 2000 + 4 * unit));
        }
        let at = card.add("DASH0001.MP4", &part, Entry::Missing);
        let r = b.fix(&card.image());
        let c = child(&r, &format!("recovered_{at}.MP4"));
        assert_eq!(says(c, "did not find the rest"), more, "{:#?}", c.summary);
        std::fs::remove_dir_all(b.dir.path().join("out")).unwrap();
    }
}

/// A list of files that is too deep to read to its end: the files that were not seen are not lost.
#[test]
fn a_list_that_was_not_read_to_its_end_is_reported() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    for (depth, said) in [(3, false), (14, true)] {
        let mut card = Card::new(true, 32 * KB, 12 * MB, false);
        card.add("GX010001.MP4", &read(&clip), Entry::Listed);
        card.put_in_folders(depth);
        let (finds, _) = search(card.image(), 13 * MB as u64);
        assert_eq!(finds.recordings.is_empty(), !said, "{finds:#?}");
        let note = finds.notes.iter().any(|n| n.contains("healthy files"));
        assert_eq!(note, said, "{:#?}", finds.notes);
    }
}

/// A new recording was cut off in the middle of the space of an older, deleted one.
#[test]
fn a_half_overwritten_recording_does_not_swallow_a_newer_one() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let old = b
        .make("old.mp4", SIZE, 10, &[&H264, &AAC, &["-vf", "negate"]])
        .unwrap();
    let new = b.make("new.mp4", SIZE, 3, &[&H264, &AAC]).unwrap();
    let unit = 32 * KB;
    for (exfat, entry) in [
        (true, Entry::Deleted),
        (false, Entry::Deleted),
        (true, Entry::Missing),
    ] {
        let mut card = Card::new(exfat, unit, 12 * MB, true);
        card.add("GX010001.MP4", &read(&clip), Entry::Listed);
        let first = card.next();
        let a = card.add("GX010002.MP4", &read(&old), entry);
        let data = unfinished(&new, 0);
        let hole = 40;
        let own = clusters(first + hole, data.len(), unit);
        let n = own.len() * unit;
        let at = card.add_at("GX010003.MP4", &data, Entry::Missing, &own);
        let r = b.fix(&card.image());
        let what = format!("exFAT {exfat} {entry:?}");
        assert_eq!(
            r.children.len(),
            2,
            "{what}: {:?} {:#?}",
            names(&r),
            r.notes
        );
        check(
            &what,
            &new,
            child(&r, &format!("recovered_{at}.MP4")),
            most(),
        );
        let c = (r.children.iter())
            .find(|c| !c.input.ends_with(format!("recovered_{at}.MP4")))
            .unwrap();
        let got = read(&c.input);
        let old = read(&old);
        assert_eq!(got.len(), old.len(), "{what} at {a}");
        let hole = hole * unit;
        assert!(got[..hole] == old[..hole] && got[hole + n..] == old[hole + n..]);
        // The newer one ends inside its last cluster, and a picture of the older one goes on there.
        assert!(
            got[hole..hole + n - unit].iter().all(|&x| x == 0),
            "{what}: the newer recording is in the older one"
        );
        assert!(!c.lost.is_empty(), "{what}: {:#?}", c.summary);
        std::fs::remove_dir_all(b.dir.path().join("out")).unwrap();
    }
}

/// All pictures are large, so the first piece holds one and a part of the next. The preview copy
/// behind it has many small ones.
#[test]
fn the_preview_copy_does_not_take_the_place_of_the_recording() {
    let b = Bench::new();
    let big: &[&str] = &[
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "1",
        "-b:v",
        "45M",
        "-minrate",
        "45M",
        "-maxrate",
        "45M",
        "-bufsize",
        "2M",
        "-x264opts",
        "nal-hrd=cbr",
    ];
    let small: &[&str] = &["-b:v", "1M"];
    let Some(clip) = b.make("clip.mp4", "1280x720", 1, &[big, &AAC, &OTHER]) else {
        return;
    };
    let main = b.make("main.mp4", "1280x720", 2, &[big, &AAC]).unwrap();
    let small_clip = b
        .make("small.mp4", "320x180", 1, &[&H264, small, &AAC, &OTHER])
        .unwrap();
    let proxy = b
        .make("proxy.mp4", "320x180", 2, &[&H264, small, &AAC])
        .unwrap();
    for with_clip in [true, false] {
        let mut card = Card::new(true, 32 * KB, 40 * MB, false);
        if with_clip {
            card.add("DJI_0001.MP4", &read(&clip), Entry::Listed);
        }
        card.add("DJI_0001.LRF", &read(&small_clip), Entry::Listed);
        let (m, p) = card.add_pair(
            ("DJI_0002.MP4", &unfinished(&main, 0), Entry::Missing, 8),
            ("DJI_0002.LRF", &unfinished(&proxy, 0), Entry::Missing, 1),
        );
        let r = b.fix(&card.image());
        let name = format!("recovered_{m}.MP4");
        if with_clip {
            check("large pictures", &main, child(&r, &name), some(0.5));
        } else {
            // Nothing says how to read it, and the other file's settings must not.
            for c in (r.children.iter()).filter(|c| c.input.ends_with(&name)) {
                assert_eq!(c.result, FixResult::Failed, "{:#?}", c.summary);
            }
        }
        check(
            "the preview copy",
            &proxy,
            child(&r, &format!("recovered_{p}.MP4")),
            most(),
        );
        std::fs::remove_dir_all(b.dir.path().join("out")).unwrap();
    }
}

/// A broken table can lead in a circle.
#[test]
fn a_table_that_leads_in_a_circle_ends() {
    for exfat in [false, true] {
        let unit = 4 * KB;
        let count = 4 << 20;
        let size = count * unit;
        let mut card = Card::large(exfat, unit, size, MB, false);
        // A listed file in two pieces, whose second one leads back to the first.
        card.add_at(
            "GX010001.MP4",
            &vec![1; 9 * unit],
            Entry::Listed,
            &[10, 12, 14, 16, 18, 20, 22, 24, 26],
        );
        card.point(14, 10);
        // A start that no file has, and the folder itself.
        card.point(40, 42);
        card.point(42, 40);
        card.point(3, 50);
        card.point(50, 3);
        let free = card.offset_of(40) as u64;
        let img = Large::new(card.image(), size as u64);
        let space = Space::read(&img);
        assert!(space.files.len() < 64, "{} files", space.files.len());
        assert!(space.files.iter().all(|f| f.extents.len() < 64));
        assert_eq!(space.chain_at(free), None);
        // The table, twice at most, and a little.
        assert!(img.read() < 40 * MB as u64, "{} MB read", img.read() >> 20);
    }
}

/// The camera's only healthy clip is somewhere else.
#[test]
fn a_clip_from_the_user_reads_what_no_clip_on_the_card_fits() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let small = b.make("small.mp4", "320x180", 2, &[&H264, &AAC]).unwrap();
    let main = b.make("main.mp4", SIZE, 4, &[&H264, &AAC]).unwrap();
    let mut card = Card::new(true, 32 * KB, 12 * MB, false);
    card.add("DJI_0001.LRF", &read(&small), Entry::Listed);
    let at = card.add("DJI_0002.MP4", &unfinished(&main, 0), Entry::Missing);
    let image = card.image();
    let name = format!("recovered_{at}.MP4");
    let r = b.fix(&image);
    assert!(
        r.children.is_empty() || child(&r, &name).result == FixResult::Failed,
        "{:#?}",
        r.children[0].summary
    );
    let _ = std::fs::remove_dir_all(b.dir.path().join("out"));
    let r = b.fix_with(&image, Some(&clip));
    check("the user's clip", &main, child(&r, &name), most());
}

/// A deleted entry stays when a new recording starts at the same place. Its name and its date are not the
/// new one's.
#[test]
fn the_name_of_an_older_file_is_called_a_guess() {
    let b = Bench::new();
    let Some(clip) = b.make("clip.mp4", SIZE, 2, &[&H264, &AAC, &OTHER]) else {
        return;
    };
    let main = b.make("main.mp4", SIZE, 3, &[&H264, &AAC]).unwrap();
    for named in [true, false] {
        let mut card = Card::new(true, 32 * KB, 12 * MB, false);
        card.add("GX010001.MP4", &read(&clip), Entry::Listed);
        let first = card.next();
        let old = vec![0x55; 5 * MB];
        let all = clusters(first, old.len(), 32 * KB);
        card.add_at("GX010002.MP4", &old, Entry::Deleted, &all);
        let data = unfinished(&main, 0);
        let own = clusters(first, data.len(), 32 * KB);
        let entry = if named { Entry::Empty } else { Entry::Missing };
        card.add_at("GX010003.MP4", &data, entry, &own);
        let r = b.fix(&card.image());
        let c = child(
            &r,
            if named {
                "GX010003.MP4"
            } else {
                "GX010002.MP4"
            },
        );
        check("a reused place", &main, c, most());
        assert!(!says(c, "was deleted"), "{:#?}", c.summary);
        assert!(says(c, "name is a guess"), "{:#?}", c.summary);
        std::fs::remove_dir_all(b.dir.path().join("out")).unwrap();
    }
}

/// Behind the recording lies other data, and only then nothing.
#[test]
fn other_data_before_the_empty_space_is_reported() {
    let b = Bench::new();
    let pcm: &[&str] = &["-c:a", "pcm_s16be"];
    for (sound, ext) in [(&AAC[..], "mp4"), (pcm, "mov")] {
        let Some(clip) = b.make(&format!("clip.{ext}"), SIZE, 2, &[&H264, sound, &OTHER]) else {
            return;
        };
        let main = b
            .make(&format!("main.{ext}"), SIZE, 4, &[&H264, sound])
            .unwrap();
        let unit = 32 * KB;
        let (cut, _) = cut_picture(&samples(&main), 80, unit);
        let mut card = Card::new(true, unit, 12 * MB, false);
        card.add("DJI_0001.MP4", &read(&clip), Entry::Listed);
        let mut data = unfinished(&main, 0)[..cut].to_vec();
        data.extend(Rng(3).bytes(2 * unit));
        let at = card.add("DJI_0002.MP4", &data, Entry::Missing);
        let r = b.fix(&card.image());
        let c = child(&r, &format!("recovered_{at}.{}", ext.to_uppercase()));
        check(ext, &main, c, some(0.6));
        assert!(
            read(&c.input).len() <= cut,
            "{ext}: other data is in the copy"
        );
        assert!(says(c, "did not find the rest"), "{ext}: {:#?}", c.summary);
    }
}

/// Single pictures of a finished recording in pieces were overwritten.
#[test]
fn damaged_pictures_of_a_finished_recording_are_reported() {
    let b = Bench::new();
    let Some(main) = b.make("main.mp4", SIZE, 5, &[&H264, &AAC]) else {
        return;
    };
    let proxy = b
        .make(
            "proxy.mp4",
            "320x180",
            5,
            &[&H264, &["-b:v", "1M"], &AAC, &OTHER],
        )
        .unwrap();
    let mut data = read(&main);
    let bad = (samples(&main).into_iter().filter(|s| s.video))
        .nth(70)
        .unwrap();
    data[bad.at..bad.end].copy_from_slice(&Rng(9).bytes(bad.end - bad.at));
    let mut card = Card::new(true, 32 * KB, 12 * MB, true);
    card.add_pair(
        ("GX010001.MP4", &data, Entry::Missing, 8),
        ("GL010001.LRV", &read(&proxy), Entry::Missing, 2),
    );
    let r = b.fix(&card.image());
    let c = (r.children.iter())
        .find(|c| read(&c.input) == data)
        .expect("the recording as it lies on the card");
    assert!(!c.lost.is_empty(), "{:#?}", c.summary);
    assert!(says(c, "are gone"), "{:#?}", c.summary);
    assert!(!says(c, "looks healthy"), "{:#?}", c.summary);
    assert!(!says(&r, "2 healthy"), "{:#?}", r.summary);
}
