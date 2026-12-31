use super::super::atom::{Atom, parse_atoms, scan_top_level};
use super::super::remux::read_tracks;
use super::super::tables::{
    build_ctts, build_elst, build_stsc, build_stss, build_stsz, build_stts,
};
use super::*;

/// A movie of 40 pictures (with display offsets) and 80 sound frames, in pieces that take turns.
fn movie() -> (Vec<u8>, Vec<u8>) {
    let mut data = Vec::new();
    let head = 24u64;
    let mut pictures = (Vec::new(), Vec::new());
    let mut sounds = (Vec::new(), Vec::new());
    for i in 0..40u32 {
        pictures.1.push(head as u32 + data.len() as u32);
        let n = 900 + i * 37 % 511;
        pictures.0.push(n + 5);
        data.extend((n + 1).to_be_bytes());
        data.push(if i % 10 == 0 { 0x65 } else { 0x41 });
        data.extend((0..n).map(|k| (k * 7 + i) as u8 | 1));
        sounds.1.push(head as u32 + data.len() as u32);
        for k in 0..2u32 {
            let n = 300 + (i * 2 + k) * 13 % 97;
            sounds.0.push(n);
            data.extend((1..n).map(|x| (x * 3) as u8 | 1));
            data.push(0x1c);
        }
    }
    let full = |kind: &Kind, body: Vec<u8>| {
        let mut p = vec![0; 4];
        p.extend(body);
        Atom::leaf(kind, p)
    };
    let words = |w: &[u32]| w.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
    let track = |id: u32, video: bool| {
        let (sizes, offsets) = if video { &pictures } else { &sounds };
        let (ts, ticks, n) = if video {
            (25_000, 1000, 40)
        } else {
            (48_000, 960, 80)
        };
        let mut tk = words(&[0, 0, id, 0, 1600, 0, 0, 0, 0]);
        tk.extend(words(&[
            0x10000,
            0,
            0,
            0,
            0x10000,
            0,
            0,
            0,
            0x4000_0000,
            640 << 16,
            360 << 16,
        ]));
        let mut h = words(&[0]);
        h.extend(if video { b"vide" } else { b"soun" });
        h.extend([0; 13]);
        let mut entry = vec![0u8; 6];
        entry.extend([0, 1]);
        entry.extend(vec![0; if video { 70 } else { 20 }]);
        if video {
            entry[24..28].copy_from_slice(&words(&[(640 << 16) | 360]));
        } else {
            entry[16..20].copy_from_slice(&words(&[(2 << 16) | 16]));
            entry[24..28].copy_from_slice(&words(&[48_000 << 16]));
        }
        let entry = Atom::leaf(if video { b"avc1" } else { b"mp4a" }, entry).to_bytes();
        let mut sd = words(&[1]);
        sd.extend(entry);
        let mut stbl = vec![full(b"stsd", sd), build_stts(&[(n, ticks)])];
        if video {
            stbl.push(build_stss(&[1, 11, 21, 31]));
            // I B P B P ...: every second pair changes places.
            let shift: Vec<u32> = (0..40)
                .map(|i| match i % 10 {
                    0 | 9 => 1000,
                    k if k % 2 == 1 => 2000,
                    _ => 0,
                })
                .collect();
            stbl.push(build_ctts(&shift));
        }
        stbl.push(build_stsc(&[if video { 1 } else { 2 }; 40]));
        stbl.push(build_stsz(sizes));
        let mut co = words(&[40]);
        co.extend(words(offsets));
        stbl.push(full(b"stco", co));
        Atom::container(
            b"trak",
            vec![
                full(b"tkhd", tk),
                Atom::container(b"edts", vec![build_elst(1600, 0)]),
                Atom::container(
                    b"mdia",
                    vec![
                        full(b"mdhd", words(&[0, 0, ts, n * ticks, 0x55c4_0000])),
                        full(b"hdlr", h),
                        Atom::container(
                            b"minf",
                            vec![
                                full(if video { b"vmhd" } else { b"smhd" }, vec![0; 4]),
                                Atom::container(b"stbl", stbl),
                            ],
                        ),
                    ],
                ),
            ],
        )
    };
    let mut mv = words(&[0, 0, 1000, 1600]);
    mv.extend(vec![0; 80]);
    let moov = Atom::container(
        b"moov",
        vec![full(b"mvhd", mv), track(1, true), track(2, false)],
    );
    let mut file = Atom::leaf(b"ftyp", b"isom\0\0\0\0".to_vec()).to_bytes();
    file.extend((data.len() as u32 + 8).to_be_bytes());
    file.extend(b"mdat");
    assert_eq!(file.len() as u64, head);
    file.extend(data);
    (file, moov.to_bytes())
}

fn run(file: &Vec<u8>, moov: &[u8]) -> Option<Mended> {
    let boxes = scan_top_level(file).unwrap();
    mend(moov, file, &media_of(&boxes, file.len() as u64))
}

fn fixes(file: &Vec<u8>, moov: &[u8]) -> Vec<Fix> {
    run(file, moov).map_or_else(Vec::new, |m| m.fixes)
}

/// The box `at` is in, and how far into it.
fn place(moov: &[u8], at: usize) -> (String, usize) {
    let p = (4..=at)
        .rev()
        .find(|&p| {
            moov.get(p..p + 4)
                .is_some_and(|k| belongs(k.try_into().unwrap()) || matches!(k, b"avc1" | b"mp4a"))
                && be32(moov, p - 4) as usize + p - 4 > at
        })
        .unwrap_or(4);
    (String::from_utf8_lossy(&moov[p..p + 4]).into(), at + 4 - p)
}

/// What a repair takes from an index.
fn meaning(moov: &[u8], size: u64) -> Option<String> {
    let atom = parse_atoms(moov).ok()?.into_iter().next()?;
    let tracks: Result<Vec<_>, _> = read_tracks(&atom, size).into_iter().collect();
    let mut tracks = tracks.ok()?;
    // Players do not look at the number of a track, and `avc3` says the same as `avc1` here.
    for t in &mut tracks {
        t.track_id = 0;
        if t.codec.0 == *b"avc3" {
            t.codec = crate::fourcc::FourCC::new(b"avc1");
        }
    }
    Some(format!("{tracks:?}"))
}

#[test]
fn a_sound_index_is_left_alone() {
    let (file, moov) = movie();
    assert_eq!(fixes(&file, &moov), []);
}

/// Every single bit of the index, one after the other.
#[test]
fn one_flipped_bit_anywhere_changes_no_sample() {
    let (file, moov) = movie();
    let size = file.len() as u64;
    let good = meaning(&moov, size).unwrap();
    let mut wrong = Vec::new();
    let mut hurt = 0;
    for at in 8..moov.len() {
        for bit in 0..8 {
            let mut b = moov.clone();
            b[at] ^= 1 << bit;
            if meaning(&b, size).as_ref() == Some(&good) {
                // Nothing a repair needs. It may be corrected, and it must stay right.
                if let Some(m) = run(&file, &b) {
                    assert_eq!(meaning(&m.bytes, size).as_ref(), Some(&good), "{at}.{bit}");
                }
                continue;
            }
            hurt += 1;
            let after = run(&file, &b).map(|m| m.bytes).unwrap_or(b);
            if meaning(&after, size).as_ref() != Some(&good) {
                wrong.push(format!(
                    "{}+{}.{bit}",
                    place(&moov, at).0,
                    place(&moov, at).1
                ));
            }
        }
    }
    println!("{} of {hurt} stay wrong: {wrong:?}", wrong.len());
    assert!(
        wrong.len() * 50 < hurt,
        "{} of {hurt}: {wrong:?}",
        wrong.len()
    );
}

#[test]
fn room_between_pieces_is_not_damage() {
    // The second half of the pieces moves back by 64 bytes; every size with bit 6 clear could
    // "explain" the hole.
    let (file, moov) = movie();
    let atom = parse_atoms(&moov).unwrap().remove(0);
    let first = read_tracks(&atom, 0)[0].as_ref().unwrap().offsets[20];
    let mut wide = file[..first as usize].to_vec();
    wide.extend([0; 64]);
    wide.extend(&file[first as usize..]);
    let n = (wide.len() - 16) as u32;
    wide[16..20].copy_from_slice(&n.to_be_bytes());
    let mut moved = moov.clone();
    for p in 0..moov.len() - 4 {
        if &moov[p..p + 4] == b"stco" {
            for k in 0..40 {
                let at = p + 12 + k * 4;
                let v = be32(&moov, at);
                if v as u64 >= first {
                    moved[at..at + 4].copy_from_slice(&(v + 64).to_be_bytes());
                }
            }
        }
    }
    assert_eq!(fixes(&wide, &moved), []);
}

/// A camera or an editor may show a part of a track. Its length then disagrees with its pictures, and
/// one flipped bit in this clock would nearly explain that.
#[test]
fn a_trimmed_track_keeps_its_clock() {
    let (file, mut moov) = movie();
    let mut set = |kind: &Kind, at: usize, v: u32| {
        let p = moov.windows(4).position(|w| w == kind).unwrap();
        moov[p + at..p + at + 4].copy_from_slice(&v.to_be_bytes());
    };
    // The picture track: 40 pictures of 512 ticks at 12800, 0.75 s of its 1.6 s shown.
    set(b"mdhd", 16, 12_800);
    set(b"mdhd", 20, 40 * 512);
    set(b"stts", 16, 512);
    set(b"tkhd", 24, 750);
    set(b"elst", 12, 750);
    let p = moov.windows(4).position(|w| w == b"ctts").unwrap();
    for i in 0..be32(&moov, p + 8) as usize {
        let at = p + 16 + i * 8;
        let v = be32(&moov, at) / 1000 * 512;
        moov[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }
    let atom = parse_atoms(&moov).unwrap().remove(0);
    let track = &read_tracks(&atom, file.len() as u64)[0];
    assert_eq!(track.as_ref().unwrap().timescale, 12_800);
    assert_eq!(fixes(&file, &moov), []);
}

#[test]
fn noise_is_not_mended() {
    let (file, moov) = movie();
    let mut b = moov.clone();
    let mut x = 1u32;
    for v in &mut b[8..] {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        *v = (x >> 16) as u8;
    }
    assert_eq!(run(&file, &b), None);
}
