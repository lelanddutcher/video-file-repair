//! Damaged indexes that fuzzing found (`fuzz/fuzz_targets/mp4_index.rs`): a few bytes that claim
//! millions of samples must not get the memory or the time for them. The limits are in
//! `canon-dat`, with their own tests there; these check that this crate uses them. Every
//! input is built here.

use footagefix_core::bank;
use footagefix_core::mp4::atom::{Atom, scan_top_level};
use footagefix_core::mp4::{fragment, remux, tables};

const FILE_SIZE: u64 = 3_000;

/// A built-in profile's index whose picture track has these sample tables.
fn index_with(list: Vec<Atom>) -> (Atom, usize) {
    let r = bank::bank()[0].to_reference().unwrap();
    let at = r.video_track().unwrap().moov_index;
    let mut moov = r.moov.clone();
    let stbl = moov.children_mut()[at]
        .find_mut(&[b"mdia", b"minf", b"stbl"])
        .unwrap();
    stbl.children_mut().retain(|a| a.kind.0 == *b"stsd");
    stbl.children_mut().extend(list);
    (moov, at)
}

fn picture_track(list: Vec<Atom>) -> Result<remux::TrackTables, String> {
    let (moov, at) = index_with(list);
    // One result for each track, in the order of the index.
    let before = moov.children()[..at]
        .iter()
        .filter(|a| a.kind.0 == *b"trak")
        .count();
    remux::read_tracks(&moov, FILE_SIZE).swap_remove(before)
}

#[test]
fn a_fixed_size_table_cannot_claim_more_samples_than_the_file_holds() {
    let table = |count: u32| {
        picture_track(vec![
            tables::build_stts(&[(count, 1)]),
            tables::build_stsc(&[count]),
            tables::build_stsz_fixed(4, count),
            tables::build_co64(&[100]),
        ])
    };
    assert_eq!(table(5).unwrap().sizes, [4; 5]);
    let e = table(20_000_000).unwrap_err();
    assert!(e.contains("more samples than the file can hold"), "{e}");
}

#[test]
fn a_track_gets_no_more_offsets_than_samples() {
    // Version and flags, one entry: 30 million times the offset 7.
    let mut ctts = vec![0, 0, 0, 0, 0, 0, 0, 1];
    ctts.extend(30_000_000u32.to_be_bytes());
    ctts.extend(7u32.to_be_bytes());
    let t = picture_track(vec![
        tables::build_stts(&[(2, 1)]),
        tables::build_stsc(&[2]),
        tables::build_stsz(&[10, 20]),
        tables::build_co64(&[100]),
        Atom::leaf(b"ctts", ctts),
    ])
    .unwrap();
    assert_eq!(t.composition, [7, 7]);
}

fn put(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend((body.len() as u32 + 8).to_be_bytes());
    out.extend(kind);
    out.extend(body);
}

/// A run without lists takes 8 bytes whatever it claims.
#[test]
fn the_runs_of_one_fragment_share_one_limit() {
    let samples = |runs: &[u32]| {
        let mut traf = Vec::new();
        // The data starts at the fragment; every sample lasts 1 and has 1 byte.
        let mut tfhd = 0x02_0018u32.to_be_bytes().to_vec();
        [1u32, 1, 1]
            .iter()
            .for_each(|x| tfhd.extend(x.to_be_bytes()));
        put(&mut traf, b"tfhd", &tfhd);
        for n in runs {
            let mut trun = vec![0; 4];
            trun.extend(n.to_be_bytes());
            put(&mut traf, b"trun", &trun);
        }
        let (mut moof, mut file) = (Vec::new(), Vec::new());
        put(&mut moof, b"traf", &traf);
        put(&mut file, b"moof", &moof);
        put(&mut file, b"mdat", &[0; 100]);
        let boxes = scan_top_level(&file).unwrap();
        let mut read = |o: u64, n: usize| file.get(o as usize..o as usize + n).map(<[u8]>::to_vec);
        let mut seen = 0u64;
        fragment::for_each_sample(&boxes, &Vec::new(), &mut read, &mut |_, _, _, _| seen += 1);
        seen
    };
    assert_eq!(samples(&[3, 4]), 7);
    assert_eq!(samples(&[3_000_000]), 3_000_000);
    assert!(samples(&[3_000_000; 4]) <= 1 << 22);
}
