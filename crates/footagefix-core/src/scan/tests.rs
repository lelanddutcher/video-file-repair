//! Scanner tests on synthetic streams built here: real H.264 parameter sets and slice
//! headers, real AAC frame starts and end markers, random payload. Plus a randomized
//! robustness test: mutated streams must never panic and must give consistent output.

use std::sync::atomic::AtomicBool;

use super::*;
use crate::fourcc::FourCC;

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    n: usize,
}

impl Bits {
    fn bit(&mut self, b: bool) {
        if self.n % 8 == 0 {
            self.bytes.push(0);
        }
        if b {
            *self.bytes.last_mut().unwrap() |= 0x80 >> (self.n % 8);
        }
        self.n += 1;
    }
    fn u(&mut self, n: u32, v: u32) {
        for i in (0..n).rev() {
            self.bit((v >> i) & 1 == 1);
        }
    }
    fn ue(&mut self, v: u32) {
        let x = v + 1;
        let len = 32 - x.leading_zeros();
        self.u(len - 1, 0);
        self.u(len, x);
    }
    fn se(&mut self, v: i32) {
        self.ue(if v > 0 {
            2 * v as u32 - 1
        } else {
            (-2 * v) as u32
        });
    }
    fn aligned(&self) -> bool {
        self.n % 8 == 0
    }
    /// rbsp_trailing_bits.
    fn trailing(mut self) -> Vec<u8> {
        self.bit(true);
        while !self.aligned() {
            self.bit(false);
        }
        self.bytes
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn sps() -> Vec<u8> {
    let mut b = Bits::default();
    b.u(8, 100); // profile_idc high
    b.u(16, 0x001f); // constraints, level 3.1
    b.ue(0); // sps id
    b.ue(1); // chroma 4:2:0
    b.ue(0);
    b.ue(0);
    b.u(1, 0);
    b.u(1, 0); // no scaling matrix
    b.ue(0); // log2_max_frame_num - 4
    b.ue(0); // poc type 0
    b.ue(2); // log2_max_poc_lsb - 4
    b.ue(2); // refs
    b.u(1, 0);
    b.ue(19); // 320 px
    b.ue(11); // 192 px
    b.u(1, 1); // frame_mbs_only
    b.u(1, 1); // direct_8x8
    b.u(1, 0); // cropping
    b.u(1, 0); // vui
    let mut nal = vec![0x67];
    nal.extend(b.trailing());
    nal
}

fn pps() -> Vec<u8> {
    let mut b = Bits::default();
    b.ue(0);
    b.ue(0);
    b.u(1, 1); // CABAC
    b.u(1, 0);
    b.ue(0); // slice groups
    b.ue(0);
    b.ue(0);
    b.u(1, 0);
    b.u(2, 0);
    b.se(0);
    b.se(0);
    b.se(0);
    b.u(1, 1); // deblocking control
    b.u(1, 0);
    b.u(1, 0);
    let mut nal = vec![0x68];
    nal.extend(b.trailing());
    nal
}

fn avcc() -> Vec<u8> {
    let (s, p) = (sps(), pps());
    let mut c = vec![1, 100, 0, 31, 0xff, 0xe1];
    c.extend((s.len() as u16).to_be_bytes());
    c.extend(&s);
    c.push(1);
    c.extend((p.len() as u16).to_be_bytes());
    c.extend(&p);
    c
}

/// One H.264 frame (a single slice NAL, length-prefixed): IDR when `idr`, else P.
fn frame(rng: &mut Rng, idr: bool, frame_num: u32, poc: u32, payload: usize) -> Vec<u8> {
    let mut b = Bits::default();
    b.ue(0); // first_mb
    b.ue(if idr { 7 } else { 5 });
    b.ue(0); // pps
    b.u(4, frame_num % 16);
    if idr {
        b.ue(0);
    }
    b.u(6, poc % 64);
    if !idr {
        b.u(1, 0); // num_ref_idx_override
        b.u(1, 0); // ref_pic_list_modification
    }
    if idr {
        b.u(2, 0);
    } else {
        b.u(1, 0); // adaptive marking
        b.ue(0); // cabac_init_idc
    }
    b.se(0); // qp delta
    b.ue(0); // deblocking idc
    b.se(0);
    b.se(0);
    while !b.aligned() {
        b.bit(true);
    }
    let mut nal = vec![if idr { 0x65 } else { 0x41 }];
    nal.extend(b.bytes);
    let mut body = rng.bytes(payload);
    if let Some(l) = body.last_mut() {
        *l |= 1;
    }
    nal.extend(body);
    let mut out = (nal.len() as u32).to_be_bytes().to_vec();
    out.extend(nal);
    out
}

/// A channel pair with a common window and 40 silent bands.
fn aac_pair(b: &mut Bits, gain: u32) {
    b.u(3, 1); // CPE
    b.u(4, 0);
    b.u(1, 1); // common_window
    b.u(1, 0);
    b.u(2, 0); // ONLY_LONG
    b.u(1, 0);
    b.u(6, 40); // max_sfb
    b.u(1, 0);
    b.u(2, 0); // ms_mask_present
    for _ in 0..2 {
        b.u(8, gain);
        b.u(4, 0); // section codebook: no spectral data
        b.u(5, 31);
        b.u(5, 9); // 40 bands
        b.u(3, 0); // no pulses, noise shaping or gain control
    }
}

/// One raw AAC LC stereo frame of about `len` bytes: a channel pair with a common window and
/// silent bands, fill elements with random bytes, END.
fn aac_frame(rng: &mut Rng, gain: u32, len: usize) -> Vec<u8> {
    let mut b = Bits::default();
    aac_pair(&mut b, gain);
    while b.bytes.len() + 4 < len {
        let n = (len - b.bytes.len() - 3).min(269);
        b.u(3, 6); // FIL
        if n < 15 {
            b.u(4, n as u32);
        } else {
            b.u(4, 15);
            b.u(8, n as u32 - 14);
        }
        for _ in 0..n {
            b.u(8, rng.next() as u32 & 0xff);
        }
    }
    b.u(3, 7); // END
    while !b.aligned() {
        b.bit(false);
    }
    b.bytes
}

fn esds() -> Vec<u8> {
    let dsi = [5u8, 2, 0x11, 0x90];
    let mut dcd = vec![4u8, (13 + dsi.len()) as u8, 0x40, 0x15];
    dcd.extend([0u8; 11]);
    dcd.extend(dsi);
    let mut es = vec![3u8, (3 + dcd.len()) as u8, 0, 1, 0];
    es.extend(dcd);
    let mut p = vec![0u8; 4];
    p.extend(es);
    p
}

fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut b = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend(kind);
    b.extend(payload);
    b
}

fn templates() -> Vec<TrackTemplate> {
    let mut v = vec![0u8; 78];
    v[24..26].copy_from_slice(&320u16.to_be_bytes());
    v[26..28].copy_from_slice(&192u16.to_be_bytes());
    v.extend(boxed(b"avcC", &avcc()));
    let video = boxed(b"avc1", &v);
    let mut a = vec![0u8; 28];
    a[8 + 8..8 + 10].copy_from_slice(&2u16.to_be_bytes());
    a[8 + 10..8 + 12].copy_from_slice(&16u16.to_be_bytes());
    a.extend(boxed(b"esds", &esds()));
    let audio = boxed(b"mp4a", &a);
    vec![
        TrackTemplate {
            handler: FourCC::new(b"vide"),
            sample_entry: video,
            timescale: 30000,
            sample_duration: Some(1001),
            pcm_frame_bytes: None,
        },
        TrackTemplate {
            handler: FourCC::new(b"soun"),
            sample_entry: audio,
            timescale: 48000,
            sample_duration: Some(1024),
            pcm_frame_bytes: None,
        },
    ]
}

/// A synthetic `mdat` payload: `groups` × (video frames, AAC frames), optionally with junk
/// between some chunks. Returns the bytes and the true `(track, offset, size)` list.
fn stream(rng: &mut Rng, groups: usize, junk: bool) -> (Vec<u8>, Vec<(usize, u64, u32)>) {
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut fnum = 0;
    for g in 0..groups {
        for f in 0..2 {
            let idr = g % 8 == 0 && f == 0;
            if idr {
                fnum = 0;
            }
            let size = 300 + rng.below(3000);
            let fr = frame(rng, idr, fnum, fnum * 2, size);
            fnum += 1;
            truth.push((0, d.len() as u64, fr.len() as u32));
            d.extend(fr);
        }
        for _ in 0..1 + rng.below(3) {
            let (gain, len) = (100 + rng.below(5) as u32, 150 + rng.below(250));
            let a = aac_frame(rng, gain, len);
            truth.push((1, d.len() as u64, a.len() as u32));
            d.extend(a);
        }
        if junk && g % 5 == 3 {
            let n = 37 + rng.below(500);
            d.extend(std::iter::repeat_n(0u8, n));
        }
    }
    (d, truth)
}

fn run(d: &[u8], start: u64, opts: &ScanOptions) -> ScanOutput {
    let t = templates();
    let input = ScanInput {
        src: &d,
        range: start..d.len() as u64,
        tracks: &t,
        nal_length_size: 0,
    };
    scan_with(&input, opts, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

fn found(out: &ScanOutput) -> Vec<(usize, u64, u32)> {
    out.samples
        .iter()
        .map(|s| (s.track, s.offset, s.size))
        .collect()
}

#[test]
fn finds_every_frame_of_a_clean_stream() {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let (d, truth) = stream(&mut rng, 40, false);
    let out = run(&d, 16, &ScanOptions::default());
    assert_eq!(found(&out), truth, "{:?}", out.notes);
    assert!(out.unassigned.is_empty(), "{:?}", out.unassigned);
    let keys = out
        .samples
        .iter()
        .filter(|s| s.track == 0 && s.keyframe)
        .count();
    assert_eq!(keys, 5);
    assert!(
        out.samples
            .iter()
            .all(|s| s.track != 0 || s.pts_hint.is_some())
    );
}

/// Frames whose own bytes hold a frame end followed by a complete valid frame. Judged by its
/// first and last bits alone, the outer frame ends there; only reading its syntax shows that
/// it does not. Phones without a healthy clip got such cuts in half of all repairs, and the
/// decoder reported errors on sound that was intact.
#[test]
fn an_aac_frame_ends_where_its_syntax_ends() {
    let mut rng = Rng(0x5eed_aac0_0000_0007);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    for g in 0..24u32 {
        let size = 300 + rng.below(3000);
        let f = frame(&mut rng, g % 8 == 0, g % 8, (g % 8) * 2, size);
        truth.push((0, d.len() as u64, f.len() as u32));
        d.extend(f);
        for _ in 0..3 {
            let inner = aac_frame(&mut rng, 100, 120);
            // A channel pair, then a data stream element (byte aligned) that holds the end
            // of a frame and all of another one.
            let mut b = Bits::default();
            aac_pair(&mut b, 100);
            b.u(3, 4); // DSE
            b.u(4, 0);
            b.u(1, 1); // data_byte_align_flag
            b.u(8, inner.len() as u32 + 1);
            while !b.aligned() {
                b.bit(false);
            }
            b.u(8, 0x07);
            inner.iter().for_each(|&x| b.u(8, x as u32));
            b.u(3, 7); // END
            while !b.aligned() {
                b.bit(false);
            }
            truth.push((1, d.len() as u64, b.bytes.len() as u32));
            d.extend(b.bytes);
        }
    }
    let out = run(&d, 16, &ScanOptions::default());
    assert_eq!(found(&out), truth, "{:?}", out.notes);
}

/// Pads a length-prefixed NAL unit with zero bytes inside its length to a multiple of 32
/// bytes, as Ambarella encoders (Insta360) do (0 to 31 zero bytes).
fn pad32(unit: &[u8]) -> Vec<u8> {
    let mut v = unit.to_vec();
    while v.len() % 32 != 0 {
        v.push(0);
    }
    let len = (v.len() - 4) as u32;
    v[..4].copy_from_slice(&len.to_be_bytes());
    v
}

#[test]
fn finds_frames_padded_to_32_bytes() {
    let mut rng = Rng(0x0a3b_a7e1_1a32_0001);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    for g in 0..30u32 {
        let idr = g % 10 == 0;
        let size = 200 + rng.below(2000);
        let f = pad32(&frame(&mut rng, idr, g % 10, (g % 10) * 2, size));
        truth.push((0, d.len() as u64, f.len() as u32));
        d.extend(f);
        let len = 150 + rng.below(200);
        let a = aac_frame(&mut rng, 100, len);
        truth.push((1, d.len() as u64, a.len() as u32));
        d.extend(a);
    }
    // Most frames carry more than the 7 zero bytes other writers use.
    let long = truth
        .iter()
        .filter(|t| t.0 == 0)
        .filter(|t| d[(t.1 + t.2 as u64 - 8) as usize..(t.1 + t.2 as u64) as usize] == [0; 8])
        .count();
    assert!(long >= 10, "{long}");
    let out = run(&d, 16, &ScanOptions::default());
    assert_eq!(found(&out), truth, "{:?}", out.notes);
}

/// A metadata track template with the given sample entry type.
fn meta_template(kind: &[u8; 4]) -> TrackTemplate {
    TrackTemplate {
        handler: FourCC::new(b"meta"),
        sample_entry: boxed(kind, &[0u8; 8]),
        timescale: 30000,
        sample_duration: Some(1001),
        pcm_frame_bytes: None,
    }
}

/// A DJI-style protobuf record: one top-level length-delimited field (`key`) holding a few
/// small fields and a nested message of about `size` bytes of fixed32 fields with random
/// values (DJI's records are messages nested inside messages).
fn dji_record(rng: &mut Rng, key: u8, size: usize) -> Vec<u8> {
    let varint = |mut v: usize| {
        let mut out = Vec::new();
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return out;
            }
            out.push(b | 0x80);
        }
    };
    let mut nested = Vec::new();
    while nested.len() < size {
        nested.push(0x0d);
        nested.extend(rng.bytes(4));
    }
    let mut inner = vec![0x08, 0x01, 0x10, 0x02, 0x22];
    inner.extend(varint(nested.len()));
    inner.extend(nested);
    let mut rec = vec![key];
    rec.extend(varint(inner.len()));
    rec.extend(inner);
    rec
}

#[test]
fn dji_metadata_is_never_taken_for_audio() {
    let mut rng = Rng(0x0d11_5ca7_0000_0003);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut meta = Vec::new();
    for g in 0..24u32 {
        let idr = g % 8 == 0;
        let size = 300 + rng.below(3000);
        let f = frame(&mut rng, idr, g % 8, (g % 8) * 2, size);
        truth.push((0, d.len() as u64, f.len() as u32));
        d.extend(f);
        for _ in 0..1 + rng.below(2) {
            let len = 150 + rng.below(250);
            let a = aac_frame(&mut rng, 100, len);
            truth.push((1, d.len() as u64, a.len() as u32));
            d.extend(a);
        }
        let start = d.len() as u64;
        let r = dji_record(&mut rng, 0x1a, 30);
        d.extend(r);
        let n = 600 + rng.below(1500);
        let r = dji_record(&mut rng, 0x12, n);
        d.extend(r);
        meta.push(start..d.len() as u64);
    }
    let mut t = templates();
    t.push(meta_template(b"djmd"));
    t.push(meta_template(b"dbgi"));
    let input = ScanInput {
        src: &d.as_slice(),
        range: 16..d.len() as u64,
        tracks: &t,
        nal_length_size: 0,
    };
    let out = scan_with(
        &input,
        &ScanOptions::default(),
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    // Every frame; the synthetic AAC frames are random bits, so a chance boundary inside one
    // may split it, but never into the metadata.
    let f = found(&out);
    let video =
        |v: &[(usize, u64, u32)]| v.iter().filter(|s| s.0 == 0).copied().collect::<Vec<_>>();
    assert_eq!(video(&f), video(&truth), "{:?}", out.notes);
    let exact = truth.iter().filter(|t| t.0 == 1 && f.contains(t)).count();
    let total = truth.iter().filter(|t| t.0 == 1).count();
    assert!(
        exact * 100 >= total * 95,
        "{exact} of {total}: {:?}",
        out.notes
    );
    for s in &out.samples {
        let r = s.offset..s.offset + s.size as u64;
        assert!(
            !meta.iter().any(|m| r.start < m.end && m.start < r.end) || s.track >= 2,
            "track {} took metadata bytes {r:?}",
            s.track
        );
    }
}

#[test]
fn skips_boxes_inside_the_media_data() {
    // iPhones write a provisional movie header (`hoov`) and fragment headers (`moof`) into the
    // media data; an AAC chain must end before them and the scan must go on after them.
    let mut rng = Rng(0x1fb0_7e5e_0000_0004);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    for g in 0..20u32 {
        let idr = g % 10 == 0;
        let size = 300 + rng.below(3000);
        let f = frame(&mut rng, idr, g % 10, (g % 10) * 2, size);
        truth.push((0, d.len() as u64, f.len() as u32));
        d.extend(f);
        for _ in 0..2 {
            let len = 150 + rng.below(250);
            let a = aac_frame(&mut rng, 100, len);
            truth.push((1, d.len() as u64, a.len() as u32));
            d.extend(a);
        }
        if g % 4 == 2 {
            let (kind, child) = if g % 8 == 2 {
                (b"hoov", b"mvhd")
            } else {
                (b"moof", b"mfhd")
            };
            let n = 200 + rng.below(500);
            let body = rng.bytes(n);
            let mut inner = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            inner.extend(child);
            inner.extend(body);
            d.extend(boxed(kind, &inner));
            // A new `mdat` header follows the provisional header.
            d.extend(b"\0\0\0\x08wide\0\0\0\0mdat");
        }
    }
    let out = run(&d, 16, &ScanOptions::default());
    assert_eq!(found(&out), truth, "{:?}", out.notes);
}

#[test]
fn resyncs_over_junk_and_drops_a_cut_tail() {
    let mut rng = Rng(0x0bad_cafe_dead_beef);
    let (d, truth) = stream(&mut rng, 40, true);
    let out = run(&d, 16, &ScanOptions::default());
    let f = found(&out);
    let hit = truth.iter().filter(|t| f.contains(t)).count();
    // A chunk right before junk may be lost; nothing may be invented.
    assert!(
        hit as f64 >= truth.len() as f64 * 0.9,
        "{hit}/{}",
        truth.len()
    );
    let bad: Vec<_> = f.iter().filter(|x| !truth.contains(x)).collect();
    let near: Vec<_> = truth
        .iter()
        .filter(|t| bad.iter().any(|b| t.1 + 6000 > b.1 && t.1 < b.1 + 6000))
        .collect();
    assert!(
        bad.is_empty(),
        "invented samples {bad:?}\nnear {near:?}\n{:?}",
        out.unassigned
    );
    // Cut the data in the middle of the last video frame.
    let last_video = truth.iter().rev().find(|t| t.0 == 0).unwrap();
    let cut = (last_video.1 + last_video.2 as u64 / 2) as usize;
    let out = run(&d[..cut], 16, &ScanOptions::default());
    let f = found(&out);
    assert!(!f.contains(last_video));
    assert!(f.iter().all(|x| x.1 + x.2 as u64 <= cut as u64));
}

#[test]
fn reports_progress_and_stops_when_cancelled() {
    let mut rng = Rng(7);
    let (d, _) = stream(&mut rng, 20, false);
    let t = templates();
    let input = ScanInput {
        src: &d,
        range: 16..d.len() as u64,
        tracks: &t,
        nal_length_size: 0,
    };
    let mut last = 0;
    scan(&input, &mut |p| last = p, &AtomicBool::new(false)).unwrap();
    assert_eq!(last, d.len() as u64 - 16);
    let r = scan(&input, &mut |_| {}, &AtomicBool::new(true));
    assert!(matches!(r, Err(crate::Error::Cancelled)));
}

#[test]
fn learns_parameter_sets_in_band() {
    let mut rng = Rng(99);
    let (body, truth) = stream(&mut rng, 10, false);
    // Prefix the first frame with SPS and PPS and drop avcC from the template.
    let mut d = body[..16].to_vec();
    for nal in [sps(), pps()] {
        d.extend((nal.len() as u32).to_be_bytes());
        d.extend(nal);
    }
    let shift = d.len() as u64 - 16;
    d.extend(&body[16..]);
    let mut t = templates();
    t[0].sample_entry.truncate(86);
    let n = t[0].sample_entry.len() as u32;
    t[0].sample_entry[..4].copy_from_slice(&n.to_be_bytes());
    let input = ScanInput {
        src: &d,
        range: 16..d.len() as u64,
        tracks: &t,
        nal_length_size: 4,
    };
    let out = scan(&input, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let f = found(&out);
    // The first frame now starts at the parameter sets.
    let mut expect = truth.clone();
    expect[0].2 += shift as u32;
    for e in expect.iter_mut().skip(1) {
        e.1 += shift;
    }
    assert_eq!(f, expect, "{:?}", out.notes);
}

fn iters() -> usize {
    std::env::var("FOOTAGEFIX_SMOKE_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300)
}

fn mutate(rng: &mut Rng, input: &[u8]) -> Vec<u8> {
    let mut d = input.to_vec();
    for _ in 0..1 + rng.below(8) {
        if d.is_empty() {
            d.push(rng.next() as u8);
            continue;
        }
        let at = rng.below(d.len());
        match rng.below(7) {
            0 => d[at] ^= 1 << rng.below(8),
            1 => {
                let v: [u32; 6] = [0, 1, 0x7fff_ffff, 0xffff_ffff, 0x8000_0000, 0x0100_0000];
                let b = v[rng.below(v.len())].to_be_bytes();
                for (i, x) in b.iter().enumerate() {
                    if at + i < d.len() {
                        d[at + i] = *x;
                    }
                }
            }
            2 => d.truncate(at),
            3 => {
                let len = rng.below(512).min(d.len() - at);
                let block = d[at..at + len].to_vec();
                let to = rng.below(d.len());
                d.splice(to..to, block);
            }
            4 => {
                let n = rng.below(4096);
                d.splice(at..at, std::iter::repeat_n(0u8, n));
            }
            5 => {
                let n = rng.below(2048);
                let junk = rng.bytes(n);
                d.splice(at..at, junk);
            }
            _ => d[at] = rng.next() as u8,
        }
    }
    d
}

fn check_invariants(out: &ScanOutput, range: std::ops::Range<u64>, tracks: usize) {
    let mut prev_end = range.start;
    for s in &out.samples {
        assert!(s.track < tracks);
        assert!(s.size > 0);
        assert!(s.offset >= prev_end, "samples overlap or go backwards");
        prev_end = s.offset + s.size as u64;
        assert!(prev_end <= range.end);
    }
    for u in &out.unassigned {
        assert!(u.start < u.end && u.start >= range.start && u.end <= range.end);
    }
}

#[test]
fn survives_mutated_streams() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let seeds: Vec<Vec<u8>> = (0..3).map(|_| stream(&mut rng, 12, true).0).collect();
    let base = templates();
    for i in 0..iters() {
        let d = mutate(&mut rng, &seeds[i % seeds.len()]);
        let mut t = base.clone();
        if i % 7 == 0 {
            let k = rng.below(2);
            t[k].sample_entry = mutate(&mut rng, &t[k].sample_entry);
        }
        let start = (rng.below(64) as u64).min(d.len() as u64);
        let input = ScanInput {
            src: &d,
            range: start..d.len() as u64 + rng.below(3) as u64,
            tracks: &t,
            nal_length_size: [0, 1, 2, 4, 3][rng.below(5)],
        };
        let opts = ScanOptions {
            buffer_size: 1 << 20,
            ..Default::default()
        };
        if let Ok(out) = scan_with(&input, &opts, &mut |_| {}, &AtomicBool::new(false)) {
            check_invariants(&out, start..d.len() as u64, t.len());
        }
    }
}

#[test]
fn survives_random_bytes_and_tiny_inputs() {
    let mut rng = Rng(42);
    let t = templates();
    for n in [0usize, 1, 3, 7, 16, 100, 5000, 200_000] {
        let d = rng.bytes(n);
        let input = ScanInput {
            src: &d,
            range: 0..n as u64,
            tracks: &t,
            nal_length_size: 0,
        };
        let out = scan(&input, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        check_invariants(&out, 0..n as u64, t.len());
    }
    // No tracks at all.
    let d = rng.bytes(1000);
    let input = ScanInput {
        src: &d,
        range: 0..1000,
        tracks: &[],
        nal_length_size: 0,
    };
    let out = scan(&input, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    assert!(out.samples.is_empty());
}

// ----- ProRes, AV1, AC-3, Opus, APAC -------------------------------------------------------

/// A visual sample entry of type `kind`, 640×360, with child boxes `children`.
fn visual_entry(kind: &[u8; 4], children: &[u8]) -> Vec<u8> {
    let mut v = vec![0u8; 78];
    v[24..26].copy_from_slice(&640u16.to_be_bytes());
    v[26..28].copy_from_slice(&360u16.to_be_bytes());
    v.extend_from_slice(children);
    boxed(kind, &v)
}

/// A sound sample entry (version 0) of type `kind` with `channels` × `bits`.
fn sound_entry(kind: &[u8; 4], channels: u16, bits: u16, children: &[u8]) -> Vec<u8> {
    let mut a = vec![0u8; 28];
    a[16..18].copy_from_slice(&channels.to_be_bytes());
    a[18..20].copy_from_slice(&bits.to_be_bytes());
    a.extend_from_slice(children);
    boxed(kind, &a)
}

fn template(handler: &[u8; 4], entry: Vec<u8>, pcm: Option<u32>) -> TrackTemplate {
    TrackTemplate {
        handler: FourCC::new(handler),
        sample_entry: entry,
        timescale: 48000,
        sample_duration: Some(1024),
        pcm_frame_bytes: pcm,
    }
}

/// Stereo 16-bit PCM of a slow sine: `frames` frames.
fn pcm(frames: usize, phase: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(frames * 4);
    for i in 0..frames {
        let x = (((i + phase) as f64) * 0.031).sin() * 6000.0;
        let s = (x as i16).to_le_bytes();
        v.extend(s);
        v.extend(s);
    }
    v
}

fn scan_tracks(d: &[u8], tracks: &[TrackTemplate], layout: Option<&LayoutModel>) -> ScanOutput {
    let input = ScanInput {
        src: &d,
        range: 16..d.len() as u64,
        tracks,
        nal_length_size: 0,
    };
    let opts = ScanOptions {
        layout,
        ..Default::default()
    };
    scan_with(&input, &opts, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// Layout of a synthetic stream from its truth. PCM chunks are expanded to frames.
fn layout_of(truth: &[(usize, u64, u32)], tracks: usize, pcm: &[(usize, u32)]) -> LayoutModel {
    let mut per: Vec<Vec<(u64, u32)>> = vec![Vec::new(); tracks];
    for &(t, o, s) in truth {
        match pcm.iter().find(|p| p.0 == t) {
            Some(&(_, fb)) => {
                per[t].extend((0..s / fb).map(|k| (o + (k * fb) as u64, fb)));
            }
            None => per[t].push((o, s)),
        }
    }
    layout_from_samples(&per, Some(16))
}

#[test]
fn prores_with_pcm_in_both_orders() {
    use super::framed::tests::prores_frame;
    let tracks = vec![
        template(b"vide", visual_entry(b"apcn", &[]), None),
        template(b"soun", sound_entry(b"sowt", 2, 16, &[]), Some(4)),
    ];
    let mut rng = Rng(0x0dd5_eed5);
    for audio_first in [false, true] {
        let mut d = vec![0u8; 16];
        let mut truth = Vec::new();
        for g in 0..12 {
            let mut push = |d: &mut Vec<u8>, t: usize, b: Vec<u8>| {
                truth.push((t, d.len() as u64, b.len() as u32));
                d.extend(b);
            };
            let a = pcm(2002, g * 2002);
            if audio_first {
                push(&mut d, 1, a.clone());
            }
            for _ in 0..2 {
                let f = prores_frame(4000 + rng.below(3000), 640, 360, rng.next() as u8 | 1);
                push(&mut d, 0, f);
            }
            if !audio_first {
                push(&mut d, 1, a);
            }
        }
        let layout = layout_of(&truth, 2, &[(1, 4)]);
        for l in [None, Some(&layout)] {
            let out = scan_tracks(&d, &tracks, l);
            assert_eq!(
                found(&out),
                truth,
                "audio first {audio_first}, layout {}",
                l.is_some()
            );
            assert!(out.samples.iter().all(|s| s.keyframe));
        }
    }
}

#[test]
fn av1_interleaved_with_aac() {
    use super::framed::tests::{av1c, frame as av1_frame, obu, sequence_header};
    use crate::codec::av1;
    let sh = sequence_header(640, 360);
    let tracks = vec![
        template(
            b"vide",
            visual_entry(b"av01", &boxed(b"av1C", &av1c(&sh))),
            None,
        ),
        templates()[1].clone(),
    ];
    let mut rng = Rng(0xa1a1_0042);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut keys = Vec::new();
    let mut hint = 0u32;
    for i in 0..40 {
        // A key unit every 16, a show-existing unit every fourth, otherwise a hidden and a
        // shown frame, or a shown frame alone; one AAC frame after each.
        let tu = if i % 16 == 0 {
            hint = 0;
            let mut k = obu(av1::OBU_SEQUENCE_HEADER, &sh);
            k.extend(av1_frame(0, true, 0, 3000 + rng.below(2000)));
            k
        } else if i % 4 == 2 {
            hint += 1;
            obu(av1::OBU_FRAME_HEADER, &[0b1010_1000])
        } else if i % 4 == 1 {
            hint += 1;
            let mut h = av1_frame(1, false, hint + 1, 400 + rng.below(400));
            h.extend(av1_frame(1, true, hint, 200 + rng.below(400)));
            h
        } else {
            hint += 1;
            av1_frame(1, true, hint, 200 + rng.below(900))
        };
        keys.push(i % 16 == 0);
        truth.push((0, d.len() as u64, tu.len() as u32));
        d.extend(tu);
        let a = {
            let (g, l) = (100 + rng.below(5) as u32, 150 + rng.below(250));
            aac_frame(&mut rng, g, l)
        };
        truth.push((1, d.len() as u64, a.len() as u32));
        d.extend(a);
    }
    let layout = layout_of(&truth, 2, &[]);
    for l in [None, Some(&layout)] {
        let out = scan_tracks(&d, &tracks, l);
        assert_eq!(found(&out), truth, "layout {}", l.is_some());
        let k: Vec<bool> = out
            .samples
            .iter()
            .filter(|s| s.track == 0)
            .map(|s| s.keyframe)
            .collect();
        assert_eq!(k, keys);
    }
}

#[test]
fn ac3_and_eac3_between_video_frames() {
    use super::audio::tests::{ac3_frame, eac3_frame};
    for eac3 in [false, true] {
        let mut rng = Rng(0xac3 + eac3 as u64);
        let entry = if eac3 {
            sound_entry(
                b"ec-3",
                2,
                16,
                &boxed(b"dec3", &[0x01, 0x00, 0x20, 0x04, 0x00]),
            )
        } else {
            sound_entry(b"ac-3", 2, 16, &boxed(b"dac3", &[0x10, 0x10, 0x60]))
        };
        let tracks = vec![templates()[0].clone(), template(b"soun", entry, None)];
        let mut d = vec![0u8; 16];
        let mut truth = Vec::new();
        let mut fnum = 0;
        for g in 0..10 {
            for f in 0..2 {
                let idr = g % 5 == 0 && f == 0;
                if idr {
                    fnum = 0;
                }
                let fr = {
                    let n = 300 + rng.below(2000);
                    frame(&mut rng, idr, fnum, fnum * 2, n)
                };
                fnum += 1;
                truth.push((0, d.len() as u64, fr.len() as u32));
                d.extend(fr);
            }
            for _ in 0..1 + rng.below(3) {
                let s = if eac3 {
                    // Two frames of three blocks make one sample.
                    let mut s = eac3_frame(384, 0, 0, 3, rng.next() as u8);
                    s.extend(eac3_frame(384, 0, 0, 3, rng.next() as u8));
                    s
                } else {
                    ac3_frame(16, rng.next() as u8)
                };
                truth.push((1, d.len() as u64, s.len() as u32));
                d.extend(s);
            }
        }
        let out = scan_tracks(&d, &tracks, None);
        assert_eq!(found(&out), truth, "eac3 {eac3}");
    }
}

/// H.264 frames, then a chunk of track 1 (`audio(g)`), `groups` times.
fn video_and(
    rng: &mut Rng,
    groups: usize,
    mut audio: impl FnMut(&mut Rng, usize) -> Vec<Vec<u8>>,
) -> (Vec<u8>, Vec<(usize, u64, u32)>) {
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut fnum = 0;
    for g in 0..groups {
        for f in 0..2 {
            let idr = g % 5 == 0 && f == 0;
            if idr {
                fnum = 0;
            }
            let fr = {
                let n = 300 + rng.below(2000);
                frame(rng, idr, fnum, fnum * 2, n)
            };
            fnum += 1;
            truth.push((0, d.len() as u64, fr.len() as u32));
            d.extend(fr);
        }
        for p in audio(rng, g) {
            truth.push((1, d.len() as u64, p.len() as u32));
            d.extend(p);
        }
    }
    (d, truth)
}

#[test]
fn opus_constant_size_is_split_and_variable_size_left_out() {
    let dops = boxed(b"dOps", &[0, 2, 0x01, 0x38, 0, 0, 0xbb, 0x80, 0, 0, 0]);
    let tracks = vec![
        templates()[0].clone(),
        template(b"soun", sound_entry(b"Opus", 2, 16, &dops), None),
    ];
    let packet = |rng: &mut Rng, n: usize| {
        let mut p = vec![0xfc];
        p.extend(rng.bytes(n - 1));
        p
    };
    // Constant bit rate: every packet 160 bytes.
    let mut rng = Rng(0x0905);
    let (d, truth) = video_and(&mut rng, 10, |r, _| {
        (0..3).map(|_| packet(r, 160)).collect()
    });
    let layout = layout_of(&truth, 2, &[]);
    let mut layout = layout;
    layout.tracks[1].sample_lead = vec![0xfc];
    let out = scan_tracks(&d, &tracks, Some(&layout));
    assert_eq!(found(&out), truth);
    // Variable bit rate: the chunks are recognized and left out; video is untouched.
    let (d, truth) = video_and(&mut rng, 10, |r, _| {
        (0..3)
            .map(|_| {
                let n = 120 + r.below(80);
                packet(r, n)
            })
            .collect()
    });
    let mut layout = layout_of(&truth, 2, &[]);
    layout.tracks[1].sample_lead = vec![0xfc];
    layout.tracks[1].chunk_lead = truth
        .iter()
        .filter(|t| t.0 == 1)
        .map(|t| [d[t.1 as usize], d[t.1 as usize + 1]])
        .collect();
    let out = scan_tracks(&d, &tracks, Some(&layout));
    let video: Vec<_> = truth.iter().filter(|t| t.0 == 0).copied().collect();
    assert_eq!(found(&out), video);
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("recognized but left out"))
    );
}

#[test]
fn apac_chunks_are_left_out_and_aac_stays_exact() {
    let tracks = vec![
        templates()[0].clone(),
        templates()[1].clone(),
        template(b"soun", sound_entry(b"apac", 4, 16, &[]), None),
    ];
    let mut rng = Rng(0xa9ac);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut apac = Vec::new();
    let mut fnum = 0;
    for g in 0..12 {
        for f in 0..2 {
            let idr = g % 6 == 0 && f == 0;
            if idr {
                fnum = 0;
            }
            let fr = {
                let n = 300 + rng.below(2000);
                frame(&mut rng, idr, fnum, fnum * 2, n)
            };
            fnum += 1;
            truth.push((0, d.len() as u64, fr.len() as u32));
            d.extend(fr);
        }
        for _ in 0..3 {
            let a = {
                let (g, l) = (100 + rng.below(5) as u32, 150 + rng.below(250));
                aac_frame(&mut rng, g, l)
            };
            truth.push((1, d.len() as u64, a.len() as u32));
            d.extend(a);
        }
        for _ in 0..3 {
            let mut p = vec![0x4b, 0x18 + rng.below(2) as u8];
            let n = 300 + rng.below(600);
            p.extend(rng.bytes(n));
            apac.push((2, d.len() as u64, p.len() as u32));
            d.extend(p);
        }
    }
    let mut all = truth.clone();
    all.extend(apac.iter().copied());
    all.sort_by_key(|t| t.1);
    let mut layout = layout_of(&all, 3, &[]);
    layout.tracks[2].chunk_lead = vec![[0x4b, 0x18], [0x4b, 0x19]];
    let out = scan_tracks(&d, &tracks, Some(&layout));
    // Video exact; AAC exact but for at most one chance boundary (section 5.1 of the design);
    // no found sample takes APAC bytes.
    let got = found(&out);
    let video =
        |v: &[(usize, u64, u32)]| v.iter().filter(|t| t.0 == 0).copied().collect::<Vec<_>>();
    assert_eq!(video(&got), video(&truth));
    let aac_exact = got.iter().filter(|g| g.0 == 1 && truth.contains(g)).count();
    assert!(
        aac_exact + 1 >= truth.iter().filter(|t| t.0 == 1).count(),
        "{aac_exact}"
    );
    for g in &got {
        assert!(
            !apac
                .iter()
                .any(|a| g.1 < a.1 + a.2 as u64 && a.1 < g.1 + g.2 as u64),
            "{g:?} takes APAC bytes"
        );
    }
    let left: u64 = apac.iter().map(|a| a.2 as u64).sum();
    let un: u64 = out.unassigned.iter().map(|r| r.end - r.start).sum();
    assert!(un >= left, "{un} < {left}");
}

/// Found by fuzzing (`fuzz/fuzz_targets/saved_files.rs`): channels times bytes went over 32 bits.
#[test]
fn an_absurd_channel_count_is_no_frame_size() {
    assert_eq!(entry::frame_bytes(2, 24), Some(6));
    assert_eq!(entry::frame_bytes(0x8000_0000, 16), None);
    assert_eq!(entry::frame_bytes(u32::MAX, u32::MAX), None);
    assert_eq!(entry::frame_bytes(0, 16), None);
}

/// Found by fuzzing (`fuzz/fuzz_targets/saved_files.rs`): a chunk at the very end of the 64-bit
/// range overflowed when the next chunk was compared with it.
#[test]
fn a_chunk_at_the_end_of_the_64_bit_range_is_an_error() {
    use crate::mp4::{atom::Atom, tables};
    let mut r = crate::bank::bank()[0].to_reference().unwrap();
    let track = r.video_track().unwrap().clone();
    let trak = &mut r.moov.children_mut()[track.moov_index];
    let stbl = trak.find_mut(&[b"mdia", b"minf", b"stbl"]).unwrap();
    let list = |stbl: &mut Atom, chunks: &[u64]| {
        stbl.children_mut()
            .retain(|a| !matches!(&a.kind.0, b"stsc" | b"stsz" | b"stco" | b"co64"));
        stbl.children_mut().extend([
            tables::build_stsc(&[1, 1]),
            tables::build_stsz_fixed(8, 2),
            tables::build_co64(chunks),
        ]);
    };
    list(stbl, &[100, 200]);
    assert_eq!(layout::track_runs(&r, &track).unwrap().len(), 2);
    let trak = &mut r.moov.children_mut()[track.moov_index];
    let stbl = trak.find_mut(&[b"mdia", b"minf", b"stbl"]).unwrap();
    list(stbl, &[u64::MAX - 3, 4]);
    assert!(layout::track_runs(&r, &track).is_err());
    let _ = learn_layout(&r);
}

/// A Pixel phone writes about 200 bytes of its own metadata before each frame. They give their
/// own length, so the scan does not lose its place, also with settings that name no such track.
#[test]
fn phone_metadata_between_the_frames_costs_no_sample() {
    let mut rng = Rng(0x0919_e100_0000_0007);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    for g in 0..24u32 {
        let meta = super::meta::phone_sample(g as u8);
        truth.push((2, d.len() as u64, meta.len() as u32));
        d.extend(meta);
        let size = 300 + rng.below(3000);
        let f = frame(&mut rng, g % 8 == 0, g % 8, (g % 8) * 2, size);
        truth.push((0, d.len() as u64, f.len() as u32));
        d.extend(f);
        for _ in 0..rng.below(3) {
            let len = 150 + rng.below(250);
            let a = aac_frame(&mut rng, 100, len);
            truth.push((1, d.len() as u64, a.len() as u32));
            d.extend(a);
        }
    }
    let plain = run(&d, 16, &ScanOptions::default());
    let known: Vec<_> = truth.iter().filter(|t| t.0 < 2).copied().collect();
    assert_eq!(found(&plain), known, "{:?}", plain.notes);

    let mut entry = vec![0u8; 8];
    entry.extend(b"application/meta\0application/meta\0");
    let mut t = templates();
    t.push(TrackTemplate {
        sample_entry: boxed(b"mett", &entry),
        ..meta_template(b"mett")
    });
    assert_eq!(found(&scan_tracks(&d, &t, None)), truth);
}

/// Other phones put a second of metadata in an unknown form before each second of sound.
#[test]
fn sound_far_behind_unknown_bytes_is_found() {
    let mut rng = Rng(0x0919_e100_0000_0011);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut n = 0;
    for g in 0..6 {
        for _ in 0..10 {
            let size = 300 + rng.below(3000);
            let f = frame(&mut rng, n % 20 == 0, n % 20, (n % 20) * 2, size);
            n += 1;
            truth.push((0, d.len() as u64, f.len() as u32));
            d.extend(f);
        }
        // No start of AAC, of a frame or of a box.
        d.extend((0..14_000 + g * 100).map(|i| 0xe0 | (i % 23) as u8));
        for _ in 0..47 {
            let a = aac_frame(&mut rng, 100, 300);
            truth.push((1, d.len() as u64, a.len() as u32));
            d.extend(a);
        }
    }
    let out = run(&d, 16, &ScanOptions::default());
    assert_eq!(found(&out), truth, "{:?}", out.notes);
}

/// GoPro writes a record with the size of each sample before it. A profile made from a short clip
/// has no telemetry track: the telemetry is stepped over, and the sound beside it is kept.
#[test]
fn an_announced_sample_of_no_track_is_stepped_over() {
    let mut rng = Rng(0x6070_0000_0000_0005);
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut put = |d: &mut Vec<u8>, track: Option<usize>, sample: Vec<u8>| {
        let mut record = b"GP\x04\0".to_vec();
        record.extend((sample.len() as u32).to_be_bytes());
        record.extend([0; 8]);
        truth.push((2, d.len() as u64, 16));
        d.extend(record);
        if let Some(t) = track {
            truth.push((t, d.len() as u64, sample.len() as u32));
        }
        d.extend(sample);
    };
    for n in 0..48u32 {
        if n > 0 && n % 12 == 0 {
            // Telemetry, right between two frames of sound.
            let a = aac_frame(&mut rng, 100, 400);
            put(&mut d, Some(1), a);
            let mut t = b"DEVC\0\x01\x0f\x44DVID".to_vec();
            t.extend(rng.bytes(3900));
            put(&mut d, None, t);
            let a = aac_frame(&mut rng, 100, 400);
            put(&mut d, Some(1), a);
        }
        let size = 300 + rng.below(3000);
        let f = frame(&mut rng, n % 24 == 0, n % 24, (n % 24) * 2, size);
        put(&mut d, Some(0), f);
        let a = aac_frame(&mut rng, 100, 400);
        put(&mut d, Some(1), a);
    }
    let mut t = templates();
    t.push(meta_template(b"fdsc"));
    let out = scan_tracks(&d, &t, None);
    assert_eq!(found(&out), truth, "{:?}", out.notes);
}

/// Canon writes a header before each group of samples. The chunks of four mono tracks lie side by
/// side and sound alike: only the headers say which is which.
#[test]
fn canons_group_headers_tell_four_mono_tracks_apart() {
    let mut rng = Rng(0xca40_0000_0000_0011);
    let group = |d: &mut Vec<u8>, kind: &[u8; 4], fixed: u32, samples: &[Vec<u8>]| {
        let n = if fixed == 0 {
            samples.len()
        } else {
            samples[0].len() / fixed as usize
        };
        let sizes = if fixed == 0 { 4 * n } else { 0 };
        d.extend(b"repi");
        d.extend(&(20 + sizes as u32).to_le_bytes()[..3]);
        d.push(0x83);
        d.extend(kind);
        d.extend(fixed.to_le_bytes());
        d.extend((n as u32).to_le_bytes());
        if fixed == 0 {
            for s in samples {
                d.extend((s.len() as u32).to_le_bytes());
            }
        }
        let at = d.len();
        for s in samples {
            d.extend(s);
        }
        at as u64
    };
    let mut d = vec![0u8; 16];
    let mut truth = Vec::new();
    let mut rows = Vec::new();
    let mut n = 0u32;
    for interval in 0..6 {
        group(&mut d, b"tdmt", 0, &[rng.bytes(700), rng.bytes(700)]);
        rows.push(d.len());
        for t in 0..4 {
            // The same quiet sound on each track, 24-bit; the last interval is shorter.
            let len = if interval == 5 { 1500 } else { 6000 };
            let sound: Vec<u8> = (0..len)
                .flat_map(|i| {
                    let v = ((i as f64 / 40.0).sin() * 90_000.0) as i32 + t as i32;
                    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
                })
                .collect();
            let size = sound.len() as u32;
            truth.push((1 + t as usize, group(&mut d, b"lpcm", 3, &[sound]), size));
        }
        let frames: Vec<Vec<u8>> = (0..12)
            .map(|k| {
                let size = 300 + rng.below(3000);
                frame(&mut rng, k == 0, k, k * 2, size)
            })
            .collect();
        n += 12;
        let mut at = group(&mut d, b"vide", 0, &frames);
        for f in &frames {
            truth.push((0, at, f.len() as u32));
            at += f.len() as u64;
        }
        // Bytes no header describes.
        d.extend(vec![0u8; 1536]);
    }
    assert_eq!(n, 72);
    let mut entry = vec![0u8; 28];
    entry[7] = 1; // data reference
    entry[17] = 1; // channels
    entry[19] = 24; // bits
    entry[24..26].copy_from_slice(&48_000u16.to_be_bytes());
    let pcm = TrackTemplate {
        handler: FourCC::new(b"soun"),
        sample_entry: boxed(b"in24", &entry),
        pcm_frame_bytes: Some(3),
        ..meta_template(b"in24")
    };
    let mut t = vec![templates().remove(0)];
    t.extend(std::iter::repeat_n(pcm, 4));
    let out = scan_tracks(&d, &t, None);
    assert_eq!(found(&out), truth, "{:?}", out.notes);

    // A blank over the first two sound chunks of a row: the other two keep their tracks.
    let mut hurt = d.clone();
    let from = rows[2];
    hurt[from..from + 2 * 18_020 + 8].fill(0);
    let left: Vec<_> = truth
        .iter()
        .filter(|x| !(from as u64..from as u64 + 2 * 18_020).contains(&x.1))
        .copied()
        .collect();
    let mut hidden = left.clone();
    hidden.retain(|x| x.1 != from as u64 + 2 * 18_020 + 20);
    let got = found(&scan_tracks(&hurt, &t, None));
    assert_eq!(got, hidden);
}
