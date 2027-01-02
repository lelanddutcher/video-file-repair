//! Low-level probes for the diagnosis: container sniffing, the MP4 box tree, the video
//! bitstream and vendor signatures. Every probe reads a few small pieces of the file.

use serde::Serialize;

use crate::codec::bits::{BitReader, unescape};
use crate::codec::{avc, hevc};
use crate::fourcc::FourCC;
use crate::mp4::atom::{self, Atom, TopBox};
use crate::mp4::mend;
use crate::mp4::remux::{self, TrackTables};
use crate::read_at::ReadAt;

use super::{Container, MoovState, Mp4Facts, VideoFacts};

/// Largest `moov` the diagnosis loads. A recording of many hours with several tracks can pass
/// 64 MiB; 1 GiB is far beyond any camera's index and still guards the memory.
const MAX_MOOV: u64 = 1 << 30;
/// Most top-level boxes listed (a fragmented file can have tens of thousands).
const MAX_BOXES: usize = 200_000;

/// What the first bytes say, before any box walk.
pub fn sniff(head: &[u8], tail: &[u8], ext: Option<&str>) -> Option<Container> {
    if head.is_empty() {
        return Some(Container::Empty);
    }
    let at = |i: usize, s: &[u8]| head.get(i..i + s.len()) == Some(s);
    // JPEG, PNG, TIFF/RAW, OpenEXR.
    if at(0, &[0xff, 0xd8, 0xff])
        || at(0, b"\x89PNG")
        || at(0, b"II*\0")
        || at(0, b"MM\0*")
        || at(0, &[0x76, 0x2f, 0x31, 0x01])
    {
        return Some(Container::Image);
    }
    if at(4, b"ftyp") {
        let brand = head.get(8..12).unwrap_or_default();
        if matches!(
            brand,
            b"heic" | b"heix" | b"mif1" | b"msf1" | b"avif" | b"crx "
        ) {
            return Some(Container::Image);
        }
    }
    if at(0, &[0x1a, 0x45, 0xdf, 0xa3]) {
        let w = head.len().min(64);
        let webm = head[..w].windows(4).any(|x| x == b"webm");
        return Some(if webm {
            Container::WebM
        } else {
            Container::Matroska
        });
    }
    // Windows Media (ASF header object GUID), Flash video, Ogg.
    if at(
        0,
        &[
            0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62,
            0xce, 0x6c,
        ],
    ) {
        return Some(Container::Asf);
    }
    if at(0, b"FLV\x01") {
        return Some(Container::Flv);
    }
    if at(0, b"OggS") {
        return Some(Container::Ogg);
    }
    if at(0, b"RIFF") && at(8, b"AVI ") {
        return Some(Container::Avi);
    }
    const MXF: [u8; 11] = [
        0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02,
    ];
    if at(0, &MXF) {
        return Some(Container::Mxf);
    }
    if at(4, b"RED1") || at(4, b"RED2") {
        return Some(Container::R3d);
    }
    if ts_start(head).is_some() {
        return Some(Container::MpegTs);
    }
    if at(0, &[0, 0, 1, 0xba]) || at(0, &[0, 0, 1, 0xb3]) {
        return Some(Container::MpegPs);
    }
    if let Some(c) = raw_es(head) {
        return Some(c);
    }
    // Up to 64 KB may stand before the first unit of an MXF file.
    if memchr::memmem::find(&head[..head.len().min(65_536 + MXF.len())], &MXF).is_some() {
        return Some(Container::Mxf);
    }
    let _ = (tail, ext);
    None
}

fn is_ts(head: &[u8], packet: usize, skip: usize) -> bool {
    (0..5).all(|i| head.get(skip + i * packet) == Some(&0x47)) && head.len() >= skip + 5 * packet
}

/// Where the first whole transport-stream packet starts: 188-byte packets, or 192-byte ones
/// (`.m2ts`, a 4-byte time code first). A stream cut out of a longer one can start in the
/// middle of a packet; players skip to the next sync byte, and so does this.
fn ts_start(head: &[u8]) -> Option<usize> {
    (0..192).find(|&k| is_ts(head, 188, k) || is_ts(head, 192, k))
}

/// Annex-B elementary stream (`00 00 00 01` + NAL header) at the start of the file.
fn raw_es(head: &[u8]) -> Option<Container> {
    let start = if head.starts_with(&[0, 0, 0, 1]) {
        4
    } else if head.starts_with(&[0, 0, 1]) {
        3
    } else {
        return None;
    };
    let h0 = *head.get(start)?;
    let h1 = *head.get(start + 1)?;
    // HEVC: VPS (32), SPS (33), AUD (35), SEI (39) with layer id 0 and temporal id 1.
    if h0 & 0x81 == 0 && h1 == 1 && matches!(hevc::nal_type(h0), 32 | 33 | 34 | 35 | 39) {
        return Some(Container::RawHevc);
    }
    if h0 & 0x80 == 0 && matches!(avc::nal_type(h0), 7 | 9) {
        return Some(Container::RawH264);
    }
    None
}

/// Top-level boxes, when the file looks like an MP4/MOV/`.DAT`. Box kinds must be printable.
pub fn top_boxes<R: ReadAt + ?Sized>(src: &R) -> Vec<TopBox> {
    let mut boxes = atom::scan_top_level(src).unwrap_or_default();
    boxes.truncate(MAX_BOXES);
    boxes
}

/// Box types that appear at the top level of MP4/MOV files.
const TOP_LEVEL: [&[u8; 4]; 16] = [
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"moof", b"mfra", b"uuid", b"pnot",
    b"styp", b"sidx", b"meta", b"udta", b"junk", b"PICT",
];

/// True when the box list looks like an ISO/QuickTime file.
pub fn is_iso(boxes: &[TopBox]) -> bool {
    const KNOWN: [&[u8; 4]; 10] = [
        b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"moof", b"uuid", b"pnot", b"styp",
    ];
    boxes
        .first()
        .is_some_and(|b| KNOWN.iter().any(|k| **k == b.kind.0))
}

/// Facts from the box tree. `moov_atom` receives the parsed `moov` when it is readable.
pub fn mp4_facts<R: ReadAt + ?Sized>(
    src: &R,
    boxes: &[TopBox],
    moov_atom: &mut Option<Atom>,
    ftyp_bytes: &mut Option<Vec<u8>>,
) -> Mp4Facts {
    let len = src.size();
    let mut f = Mp4Facts {
        box_count: boxes.len() as u64,
        ..Default::default()
    };
    f.boxes = boxes
        .iter()
        .take(24)
        .map(|b| super::BoxFact {
            kind: b.kind,
            offset: b.offset,
            size: b.size,
            complete: b.offset.saturating_add(b.size) <= len,
        })
        .collect();
    if let Some(last) = boxes.last() {
        let end = last.offset.saturating_add(last.size);
        f.ends_inside_box = end > len;
        f.trailing_bytes = len.saturating_sub(end);
    }
    if let Some(ftyp) = boxes.iter().find(|b| b.kind.0 == *b"ftyp") {
        if ftyp.size <= 4096 && ftyp.offset + ftyp.size <= len {
            if let Ok(bytes) = src.read_vec(ftyp.offset, ftyp.size as usize) {
                f.major_brand = bytes.get(8..12).map(FourCC::from_slice);
                f.compatible_brands = bytes
                    .get(16..)
                    .unwrap_or_default()
                    .chunks_exact(4)
                    .filter(|c| c.iter().any(|&b| b != 0))
                    .map(FourCC::from_slice)
                    .collect();
                *ftyp_bytes = Some(bytes);
            }
        }
    }
    let mdat = boxes.iter().find(|b| b.kind.0 == *b"mdat");
    if let Some(m) = mdat {
        let mut h = [0u8; 4];
        let _ = src.read_exact_at(&mut h, m.offset);
        // An `mdat` followed by bytes that are not a top-level box holds a size the writer
        // never filled in: the payload runs to the end of the file. (ProRes frames start with
        // a size and `icpf`, which looks like a box.)
        let next = boxes.iter().find(|b| b.offset > m.offset);
        let placeholder = match next {
            None => f.trailing_bytes > 0,
            Some(b) => !TOP_LEVEL.iter().any(|k| **k == b.kind.0),
        };
        let in_file = len.saturating_sub(m.offset + m.header_len);
        f.mdat = Some(super::MdatFact {
            offset: m.offset,
            header_len: m.header_len,
            size_field_zero: h == [0, 0, 0, 0],
            size_placeholder: placeholder,
            payload_in_file: if placeholder {
                in_file
            } else {
                in_file.min(m.size.saturating_sub(m.header_len))
            },
            declared_payload: m.size.saturating_sub(m.header_len),
        });
    }
    f.fragments = boxes.iter().filter(|b| b.kind.0 == *b"moof").count() as u64;
    f.fragmented = f.fragments > 0;

    let moov = boxes.iter().find(|b| b.kind.0 == *b"moov");
    f.moov_offset = moov.map(|b| b.offset);
    f.moov_after_mdat = match (moov, mdat) {
        (Some(a), Some(b)) => a.offset > b.offset,
        _ => false,
    };
    f.moov = match moov {
        None => MoovState::Absent,
        // A size beyond any real index is damage, not a cut. This test comes first: with a
        // damaged size field the index can claim to be larger than the file, and the cut-index
        // path below would then read everything from the index to the end of the file.
        Some(b) if b.size > MAX_MOOV => {
            f.moov_error = Some(format!("the index is implausibly large ({} bytes)", b.size));
            MoovState::Damaged
        }
        Some(b) if b.offset.saturating_add(b.size) > len => {
            // The file ends inside the index. Read the part that is there and keep its
            // complete tracks and tables; the cut tail is ignored. The read is bounded twice:
            // by the claimed size (at most `MAX_MOOV`, tested above) and by `MAX_MOOV` itself.
            let avail = len.saturating_sub(b.offset).min(MAX_MOOV);
            if avail > b.header_len {
                let payload = src
                    .read_vec(b.offset + b.header_len, (avail - b.header_len) as usize)
                    .ok();
                if let Some(bytes) = payload {
                    let children = atom::parse_atoms_partial(&bytes);
                    if !children.is_empty() {
                        let moov = Atom::container(b"moov", children);
                        read_moov(&moov, len, &mut f);
                        *moov_atom = Some(moov);
                    }
                }
            }
            MoovState::Truncated
        }
        Some(b) => match src
            .read_vec(b.offset, b.size as usize)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                if b.header_len == 8 {
                    let media = mend::media_of(boxes, len);
                    if let Some((m, atoms)) = mended(src, &bytes, &media) {
                        f.index_fixes = m.fixes.len() as u64;
                        f.index_times_in_doubt = m.times_in_doubt;
                        f.index_places_in_doubt = m.places_in_doubt;
                        return Ok(atoms);
                    }
                }
                atom::parse_atoms(&bytes)
            }) {
            Ok(mut atoms) if !atoms.is_empty() => {
                let moov = atoms.remove(0);
                read_moov(&moov, len, &mut f);
                *moov_atom = Some(moov);
                if f.moov_error.is_some() {
                    MoovState::Damaged
                } else {
                    MoovState::Present
                }
            }
            Ok(_) => {
                f.moov_error = Some("the index is empty".into());
                MoovState::Damaged
            }
            Err(e) => {
                f.moov_error = Some(e);
                MoovState::Damaged
            }
        },
    };
    if f.fragmented {
        f.last_fragment_complete = last_fragment_complete(boxes, len);
    }
    f
}

/// Whether the last fragment and its media end inside the file.
pub(super) fn last_fragment_complete(boxes: &[TopBox], len: u64) -> bool {
    let last_moof = boxes.iter().rposition(|b| b.kind.0 == *b"moof");
    last_moof.is_some_and(|i| {
        boxes[i..]
            .iter()
            .all(|b| b.offset.saturating_add(b.size) <= len)
            && boxes[i..].iter().any(|b| b.kind.0 == *b"mdat")
    })
}

/// The index with its damaged values corrected, when that makes it readable.
fn mended<R: ReadAt + ?Sized>(
    src: &R,
    moov: &[u8],
    media: &[(u64, u64)],
) -> Option<(mend::Mended, Vec<Atom>)> {
    let m = mend::mend(moov, src, media)?;
    let atoms = atom::parse_atoms(&m.bytes).ok()?;
    let readable = |t: &TrackTables| t.handler.0 == *b"vide";
    remux::read_tracks(atoms.first()?, src.size())
        .iter()
        .flatten()
        .any(readable)
        .then_some((m, atoms))
}

/// Reads tracks, offsets and writer strings from a parsed `moov`.
fn read_moov(moov: &Atom, len: u64, f: &mut Mp4Facts) {
    let mut chunk_boxes = Vec::new();
    let traks: Vec<&Atom> = moov
        .children()
        .iter()
        .filter(|a| a.kind.0 == *b"trak")
        .collect();
    for (i, t) in remux::read_tracks(moov, len).into_iter().enumerate() {
        match t {
            Ok(t) => {
                let within = t.samples_within(len);
                f.samples_past_end += t.samples_of(t.len()) - t.samples_of(within);
                f.offsets_wrapped |= t.wrapped;
                chunk_boxes.push(t.offset_box);
                f.tracks.push(track_fact(moov, &t, within));
            }
            Err(e) => {
                // Players skip a track they cannot read. Only an unreadable video track (or
                // one whose kind is not known) damages the index.
                let handler = traks
                    .get(i)
                    .and_then(|t| t.find(&[b"mdia", b"hdlr"]))
                    .and_then(Atom::payload)
                    .and_then(|p| p.get(8..12))
                    .map(FourCC::from_slice);
                match handler {
                    Some(h) if h.0 != *b"vide" => f.skipped_tracks.push(format!("{h}: {e}")),
                    _ => {
                        f.moov_error.get_or_insert(e);
                    }
                }
            }
        }
    }
    chunk_boxes.sort();
    chunk_boxes.dedup();
    f.chunk_offsets = match chunk_boxes.as_slice() {
        [] => None,
        [one] => Some(one.to_string()),
        _ => Some("mixed".into()),
    };
    if f.tracks.is_empty() && f.moov_error.is_none() {
        f.moov_error = Some("the index lists no tracks".into());
    }
    f.writer = writer_string(moov);
}

fn track_fact(moov: &Atom, t: &TrackTables, within: usize) -> super::TrackFact {
    let trak = &moov.children()[t.moov_index];
    let entry = sample_entry(trak);
    let sound = t.handler.0 == *b"soun";
    super::TrackFact {
        track_id: t.track_id,
        handler: t.handler,
        codec: t.codec,
        samples: t.samples_of(t.len()),
        samples_in_file: t.samples_of(within),
        seconds: t.seconds_of(t.len()),
        seconds_in_file: t.seconds_of(within),
        timescale: t.timescale,
        sample_duration: t
            .grouped
            .map(|g| g.duration)
            .or_else(|| most_common(&t.durations)),
        offset_box: t.offset_box,
        audio: entry.as_deref().and_then(|e| audio_summary(t.codec, e)),
        channels: sound.then(|| entry_u16(entry.as_deref(), 24)).flatten(),
        sample_rate: sound
            .then(|| entry_u16(entry.as_deref(), 32).map(u32::from))
            .flatten(),
    }
}

/// A big-endian `u16` at `at` in a sample entry.
fn entry_u16(entry: Option<&[u8]>, at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(entry?.get(at..at + 2)?.try_into().ok()?))
}

fn most_common(v: &[u32]) -> Option<u32> {
    let mut counts = std::collections::BTreeMap::new();
    for &d in v.iter().take(10_000) {
        *counts.entry(d).or_insert(0u32) += 1;
    }
    counts.into_iter().max_by_key(|&(_, c)| c).map(|(d, _)| d)
}

/// The first sample entry of a `trak`, header included.
pub fn sample_entry(trak: &Atom) -> Option<Vec<u8>> {
    let stsd = trak
        .find(&[b"mdia", b"minf", b"stbl", b"stsd"])?
        .payload()?;
    let size = u32::from_be_bytes(stsd.get(8..12)?.try_into().ok()?) as usize;
    stsd.get(8..8 + size).map(<[u8]>::to_vec)
}

/// "AAC, 2 ch, 48 kHz" from a sound sample entry.
fn audio_summary(codec: FourCC, entry: &[u8]) -> Option<String> {
    let ch = u16::from_be_bytes(entry.get(24..26)?.try_into().ok()?);
    let bits = u16::from_be_bytes(entry.get(26..28)?.try_into().ok()?);
    let rate = u16::from_be_bytes(entry.get(32..34)?.try_into().ok()?);
    let name = match &codec.0 {
        b"mp4a" => "AAC".to_string(),
        b"ipcm" | b"lpcm" | b"sowt" | b"twos" | b"in24" | b"in32" | b"raw " => {
            format!("{bits}-bit PCM")
        }
        b"ac-3" => "AC-3".into(),
        b"ec-3" => "E-AC-3".into(),
        b"Opus" => "Opus".into(),
        b"alac" => "ALAC".into(),
        _ => codec.to_string(),
    };
    Some(format!("{name}, {ch} ch, {rate} Hz"))
}

/// Encoder or writer strings stored in `udta`/`meta` (`©too`, `©swr`, Apple keys).
fn writer_string(moov: &Atom) -> Option<String> {
    let bytes = moov.to_bytes();
    for key in [b"\xa9too".as_slice(), b"\xa9swr".as_slice(), b"\xa9enc"] {
        if let Some(p) = find(&bytes, key) {
            // `©too` holds a `data` box (8 header + 8 type/locale) or a QuickTime string.
            let text = printable_run(&bytes[p + 4..(p + 4 + 96).min(bytes.len())]);
            if text.len() >= 3 {
                return Some(text);
            }
        }
    }
    None
}

/// Longest printable ASCII run in `b` (at least 3 characters).
fn printable_run(b: &[u8]) -> String {
    let mut best = String::new();
    let mut cur = String::new();
    for &c in b {
        if (0x20..0x7f).contains(&c) {
            cur.push(c as char);
        } else {
            if cur.len() > best.len() {
                best = std::mem::take(&mut cur);
            }
            cur.clear();
        }
    }
    if cur.len() > best.len() {
        best = cur;
    }
    best.trim().to_string()
}

/// Position of `needle` in `hay`.
pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

// ---------------------------------------------------------------------------------------------
// Video bitstream
// ---------------------------------------------------------------------------------------------

/// Video facts from a `trak`'s sample entry (`avcC`/`hvcC`).
pub fn video_from_entry(codec: FourCC, entry: &[u8]) -> Option<VideoFacts> {
    let children = atom::parse_atoms(entry.get(86..)?).ok()?;
    let mut v = VideoFacts {
        codec: codec_name(codec),
        width: u16::from_be_bytes(entry.get(32..34)?.try_into().ok()?) as u32,
        height: u16::from_be_bytes(entry.get(34..36)?.try_into().ok()?) as u32,
        ..Default::default()
    };
    if let Some(c) = children.iter().find(|a| a.kind.0 == *b"hvcC") {
        let p = c.payload()?;
        v.nal_length_size = p.get(21).map(|b| (b & 3) + 1);
        v.profile = p.get(1).map(|b| hevc_profile(b & 0x1f).to_string());
        if let Ok(cfg) = hevc::HevcConfig::from_hvcc(p) {
            if let Some(s) = cfg.sps.first() {
                v.chroma = Some(chroma_text(s.chroma_format_idc));
                v.bit_depth = Some(s.bit_depth);
                v.width = s.width;
                v.height = s.height;
            }
        }
    } else if let Some(c) = children.iter().find(|a| a.kind.0 == *b"avcC") {
        let p = c.payload()?;
        v.nal_length_size = p.get(4).map(|b| (b & 3) + 1);
        v.profile = p.get(1).map(|&b| avc_profile(b).to_string());
        // First SPS: count at byte 5, then u16 length + NAL.
        if p.len() > 8 && p[5] & 0x1f > 0 {
            let len = u16::from_be_bytes([p[6], p[7]]) as usize;
            if let Some(nal) = p.get(8..8 + len) {
                if let Some((chroma, depth)) = avc_chroma_depth(nal) {
                    v.chroma = Some(chroma_text(chroma));
                    v.bit_depth = Some(depth);
                }
            }
        }
    } else if codec.0 == *b"apch"
        || codec.0 == *b"apcn"
        || codec.0 == *b"apcs"
        || codec.0 == *b"apco"
        || codec.0 == *b"ap4h"
        || codec.0 == *b"ap4x"
    {
        v.profile = Some(codec.to_string());
    }
    Some(v)
}

pub fn codec_name(c: FourCC) -> String {
    match &c.0 {
        b"hvc1" | b"hev1" => "HEVC".into(),
        b"avc1" | b"avc3" => "H.264".into(),
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "Apple ProRes".into(),
        b"av01" => "AV1".into(),
        b"vp09" => "VP9".into(),
        b"apac" => "Apple Positional Audio (APAC)".into(),
        b"Opus" => "Opus".into(),
        b"ac-3" => "AC-3".into(),
        b"ec-3" => "E-AC-3".into(),
        b"alac" => "ALAC".into(),
        b"mp4v" => "MPEG-4 Part 2".into(),
        b"mjpa" | b"mjpb" | b"jpeg" => "Motion JPEG".into(),
        _ => c.to_string(),
    }
}

fn hevc_profile(idc: u8) -> &'static str {
    match idc {
        1 => "Main",
        2 => "Main 10",
        3 => "Main Still Picture",
        4 => "Range Extensions",
        _ => "other",
    }
}

fn avc_profile(idc: u8) -> &'static str {
    match idc {
        66 => "Baseline",
        77 => "Main",
        88 => "Extended",
        100 => "High",
        110 => "High 10",
        122 => "High 4:2:2",
        244 => "High 4:4:4 Predictive",
        _ => "other",
    }
}

pub fn chroma_text(idc: u32) -> String {
    match idc {
        0 => "4:0:0",
        1 => "4:2:0",
        2 => "4:2:2",
        _ => "4:4:4",
    }
    .into()
}

/// Chroma format and luma bit depth of an H.264 SPS NAL (header byte included).
fn avc_chroma_depth(nal: &[u8]) -> Option<(u32, u32)> {
    let rbsp = unescape(nal.get(1..)?);
    let mut r = BitReader::new(&rbsp);
    let profile = r.u(8).ok()?;
    r.skip(16).ok()?;
    r.ue().ok()?;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma = r.ue().ok()?;
        if chroma == 3 {
            r.skip(1).ok()?;
        }
        let depth = r.ue().ok()? + 8;
        Some((chroma, depth))
    } else {
        Some((1, 8))
    }
}

/// Parameter sets and framing found in raw payload bytes (no index).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PayloadProbe {
    /// `HEVC` or `H.264`, when parameter sets or slices were recognized.
    pub codec: Option<String>,
    /// `annex_b` (start codes) or `length_prefixed`.
    pub framing: Option<String>,
    pub nal_length_size: Option<u8>,
    pub in_band_parameter_sets: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub chroma: Option<String>,
    pub bit_depth: Option<u32>,
    pub profile: Option<String>,
    /// ADTS AAC frames were seen.
    pub adts_audio: bool,
    /// Where in the probed bytes the first run of video frames starts.
    pub frames_at: Option<u64>,
}

fn be32(b: &[u8]) -> usize {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
}

/// Is `b0 b1` a plausible NAL header? Returns whether it is a slice (VCL).
fn nal_header(b0: u8, b1: u8, hevc_codec: bool) -> Option<bool> {
    if b0 & 0x80 != 0 {
        return None;
    }
    if hevc_codec {
        let layer = ((b0 & 1) << 5) | (b1 >> 3);
        let t = hevc::nal_type(b0);
        if layer != 0 || b1 & 7 == 0 {
            return None;
        }
        match t {
            0..=9 | 16..=21 => Some(true),
            // Parameter sets, AUD, SEI; 48..=63 are unspecified (Dolby Vision RPU is 62).
            32..=40 | 48..=63 => Some(false),
            _ => None,
        }
    } else {
        let t = avc::nal_type(b0);
        let refidc = b0 >> 5;
        match t {
            1 => Some(true),
            5 if refidc != 0 => Some(true),
            7 | 8 if refidc != 0 => Some(false),
            6 | 9 | 12 => Some(false),
            _ => None,
        }
    }
}

/// Consecutive length-prefixed (4-byte) NAL units from `at`: how many, how many are slices,
/// and how many bytes they cover.
fn chain(buf: &[u8], at: usize, hevc_codec: bool) -> (usize, usize, usize) {
    let mut pos = at;
    let mut n = 0;
    let mut vcl = 0;
    while pos + 6 <= buf.len() {
        let len = be32(&buf[pos..]);
        // Only units that end inside the bytes read count; a random "length" points past them.
        if !(2..=(16 << 20)).contains(&len) || pos + 4 + len > buf.len() {
            break;
        }
        let Some(v) = nal_header(buf[pos + 4], buf[pos + 5], hevc_codec) else {
            break;
        };
        vcl += v as usize;
        n += 1;
        pos += 4 + len;
    }
    (n, vcl, pos - at)
}

/// A frame-sized unit at `at`: a NAL chain with a slice that starts a picture (first slice
/// segment / first macroblock 0: the bit after the NAL header is 1) and covers at least 4 KiB.
/// Returns the unit's end and the slice's NAL header.
fn frame_unit(buf: &[u8], at: usize, hevc_codec: bool) -> Option<(usize, [u8; 2])> {
    let mut pos = at;
    let mut slice = None;
    while pos + 7 <= buf.len() {
        let len = be32(&buf[pos..]);
        if !(2..=(16 << 20)).contains(&len) || pos + 4 + len > buf.len() {
            break;
        }
        let (b0, b1) = (buf[pos + 4], buf[pos + 5]);
        let Some(vcl) = nal_header(b0, b1, hevc_codec) else {
            break;
        };
        if vcl && slice.is_none() {
            let first = if hevc_codec { buf[pos + 6] } else { b1 };
            if first & 0x80 == 0 {
                return None;
            }
            slice = Some([b0, b1]);
        }
        pos += 4 + len;
    }
    let s = slice?;
    (pos - at >= 4 << 10).then_some((pos, s))
}

/// Eight frame units in a row (or four that reach the end of the bytes read), at most 16 KiB
/// apart (metadata and audio sit between them), with the same codec and, for HEVC, the same
/// layer/temporal byte. Cameras that store one NAL unit per frame (DJI, GoPro) interleave
/// this way. Random data passes the loose H.264 header test about once per 16 KiB, so shorter
/// runs or wider gaps match compressed AV1 data.
///
/// `strict` false: HEVC units need the same layer only. Cameras with temporal sub-layers
/// (DJI) alternate the temporal id from frame to frame.
fn frame_sequence(buf: &[u8], at: usize, hevc_codec: bool, strict: bool) -> bool {
    let Some((end, first)) = frame_unit(buf, at, hevc_codec) else {
        return false;
    };
    // Trying more than one unit per window only from a large keyframe: from a chance unit
    // inside PCM or timecode data, more tries would also bridge into the real frames.
    let fanout = if key_unit(buf, at, hevc_codec).is_some() {
        3
    } else {
        1
    };
    let walk = Walk {
        first,
        hevc_codec,
        strict,
        fanout,
    };
    let mut budget = 64;
    frame_walk(buf, end, 1, &walk, &mut budget)
}

/// The fixed settings of a frame walk.
struct Walk {
    /// NAL header bytes of the first unit.
    first: [u8; 2],
    hevc_codec: bool,
    strict: bool,
    /// Units tried per window.
    fanout: usize,
}

/// Continues a frame walk after a unit that ends at `end`. A chance unit inside metadata
/// (DJI's protobuf records) can come before the real next frame, so up to `fanout` units in
/// the window are tried, within `budget` units overall.
fn frame_walk(buf: &[u8], end: usize, count: usize, w: &Walk, budget: &mut u32) -> bool {
    if count >= 8 {
        return true;
    }
    if end + GAP + (64 << 10) > buf.len() {
        // Too close to the end of the bytes read to see the next frame.
        return count >= 4;
    }
    let layer = |h: &[u8; 2]| (h[0] & 1, h[1] >> 3);
    let next = (end..end + GAP).filter_map(|j| {
        frame_unit(buf, j, w.hevc_codec).filter(|(_, h)| {
            !w.hevc_codec
                || if w.strict {
                    h[1] == w.first[1]
                } else {
                    layer(h) == layer(&w.first)
                }
        })
    });
    for (e, _) in next.take(w.fanout) {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        if frame_walk(buf, e, count + 1, w, budget) {
            return true;
        }
    }
    false
}

/// Largest gap between two frames in a frame walk.
const GAP: usize = 16 << 10;

/// Largest gap before a confirmed frame run that a keyframe may leave: the first frames of a
/// recording are large and the audio chunk after each can be too (4-channel AAC next to a
/// 1 MB Insta360 frame: about 30 KB).
const LEAD_GAP: usize = 64 << 10;

/// A keyframe unit: an H.264 IDR or HEVC IRAP slice of at least 64 KiB (the first frame of a
/// recording is large; PCM and metadata bytes produce small chance units).
fn key_unit(buf: &[u8], at: usize, hevc_codec: bool) -> Option<usize> {
    let e = key_frame(buf, at, hevc_codec)?;
    (e - at >= 64 << 10).then_some(e)
}

/// A frame unit whose slice is an H.264 IDR or HEVC IRAP slice, of any size from 4 KiB.
fn key_frame(buf: &[u8], at: usize, hevc_codec: bool) -> Option<usize> {
    let (e, h) = frame_unit(buf, at, hevc_codec)?;
    let key = if hevc_codec {
        (16..=21).contains(&hevc::nal_type(h[0]))
    } else {
        avc::nal_type(h[0]) == 5
    };
    key.then_some(e)
}

fn other_codec(name: &'static str) -> &'static str {
    if name == "HEVC" { "H.264" } else { "HEVC" }
}

/// The payload starts with a keyframe of the run's codec: after at most 64 zero bytes, the
/// first bytes are a keyframe unit. A recording starts with one, and the start of the data is
/// the one place where a small keyframe is not a chance match. Low-resolution proxies (Insta360
/// `.lrv`: a 20 KB keyframe, then frames under 4 KiB) reach a confirmed run only far later.
fn payload_starts_with_key(buf: &[u8], hevc_codec: bool) -> Option<usize> {
    let s = buf.iter().take(65).position(|&b| b != 0)?;
    // The first non-zero byte is inside the 4-byte length: step back to its start.
    let at = (0..=s)
        .rev()
        .find(|&a| a + 4 > s && key_frame(buf, a, hevc_codec).is_some())?;
    Some(at)
}

/// Frames before a confirmed run at `at` that the run's walk could not reach (a gap wider
/// than [`GAP`]). Walks back over units whose end lies at most [`LEAD_GAP`] before the
/// current start, up to 4 of them, and moves the start only to a keyframe: a recording starts
/// with one, and a chance unit almost never is one that ends in the right window.
fn lead_frames(buf: &[u8], at: usize, hevc_codec: bool) -> usize {
    let mut start = at;
    let mut best = at;
    for _ in 0..4 {
        let lo = start.saturating_sub(LEAD_GAP + (16 << 20));
        // The unit closest before `start` whose end falls in the window.
        let prev = (lo..start).rev().find(|&j| {
            frame_unit(buf, j, hevc_codec).is_some_and(|(e, _)| e <= start && start - e <= LEAD_GAP)
        });
        let Some(j) = prev else { break };
        if key_unit(buf, j, hevc_codec).is_some() {
            best = j;
        }
        start = j;
    }
    best
}

/// The first run of length-prefixed H.264/HEVC NAL units (four with a slice, or three with
/// two slices covering 64 KiB: All-Intra cameras interleave a few large frames with audio), or
/// of two ProRes frames (`icpf`). Returns its offset and codec.
pub fn find_frames(buf: &[u8]) -> Option<(usize, &'static str)> {
    // A strict walk first: a relaxed one can start a few bytes early on a chance header.
    for strict in [true, false] {
        if let Some((i, name)) = find_frames_with(buf, strict) {
            if name == "Apple ProRes" {
                return Some((i, name));
            }
            let hevc_codec = name == "HEVC";
            // The run's codec first; the other one too, since a proxy whose frames are all
            // under 4 KiB is found only by a chance run of the wrong codec.
            for (hevc, codec) in [(hevc_codec, name), (!hevc_codec, other_codec(name))] {
                if let Some(at) = payload_starts_with_key(buf, hevc).filter(|&a| a < i) {
                    return Some((at, codec));
                }
            }
            return Some((lead_frames(buf, i, hevc_codec), name));
        }
    }
    None
}

fn find_frames_with(buf: &[u8], strict: bool) -> Option<(usize, &'static str)> {
    for i in 0..buf.len().saturating_sub(8) {
        if &buf[i + 4..i + 8] == b"icpf" {
            let size = be32(&buf[i..]);
            if size > 8 && i + size + 8 <= buf.len() && &buf[i + size + 4..i + size + 8] == b"icpf"
            {
                return Some((i, "Apple ProRes"));
            }
        }
        let len = be32(&buf[i..]);
        if !(2..=(16 << 20)).contains(&len) {
            continue;
        }
        for (hevc_codec, name) in [(true, "HEVC"), (false, "H.264")] {
            if !strict && !hevc_codec {
                continue;
            }
            if nal_header(buf[i + 4], buf[i + 5], hevc_codec).is_none() {
                continue;
            }
            let (n, vcl, bytes) = chain(buf, i, hevc_codec);
            if strict && ((n >= 4 && vcl > 0) || (n >= 3 && vcl >= 2 && bytes >= 64 << 10))
                || frame_sequence(buf, i, hevc_codec, strict)
            {
                return Some((i, name));
            }
        }
    }
    None
}

/// Looks for SPS/VPS NAL units in `buf` (start of a payload with no index).
pub fn probe_payload(buf: &[u8]) -> PayloadProbe {
    let mut p = PayloadProbe::default();
    // Length-prefixed (4-byte) HEVC SPS: length, then 0x42 0x01.
    for i in 0..buf.len().saturating_sub(8) {
        let len = u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) as usize;
        let h0 = buf[i + 4];
        let h1 = buf[i + 5];
        let annex_b = buf[i..i + 4] == [0, 0, 0, 1];
        let hevc_sps = h0 == 0x42 && h1 == 0x01;
        let avc_sps = h0 & 0x9f == 0x07 && h0 & 0x60 != 0;
        if !(hevc_sps || avc_sps) {
            continue;
        }
        let plausible_len = (4..2048).contains(&len);
        if !(annex_b || plausible_len) {
            continue;
        }
        let end = if annex_b {
            // Up to the next start code.
            find(&buf[i + 4..(i + 4 + 2048).min(buf.len())], &[0, 0, 1])
                .map_or((i + 4 + 512).min(buf.len()), |n| i + 4 + n)
        } else {
            (i + 4 + len).min(buf.len())
        };
        let nal = &buf[i + 4..end];
        let parsed = if hevc_sps {
            hevc::parse_sps(&unescape(nal.get(2..).unwrap_or_default()))
                .ok()
                .map(|s| {
                    let profile = nal.get(3).map(|b| hevc_profile(b & 0x1f).to_string());
                    (
                        "HEVC",
                        s.width,
                        s.height,
                        s.chroma_format_idc,
                        s.bit_depth,
                        profile,
                    )
                })
        } else {
            avc::parse_sps(&unescape(nal.get(1..).unwrap_or_default()))
                .ok()
                .map(|s| {
                    let (c, d) = avc_chroma_depth(nal).unwrap_or((1, 8));
                    let profile = nal.get(1).map(|&b| avc_profile(b).to_string());
                    ("H.264", s.width, s.height, c, d, profile)
                })
        };
        let Some((codec, w, h, chroma, depth, profile)) = parsed else {
            continue;
        };
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            continue;
        }
        p.codec = Some(codec.into());
        p.in_band_parameter_sets = true;
        p.width = Some(w);
        p.height = Some(h);
        p.chroma = Some(chroma_text(chroma));
        p.bit_depth = Some(depth);
        p.profile = profile;
        if annex_b {
            p.framing = Some("annex_b".into());
        } else {
            p.framing = Some("length_prefixed".into());
            p.nal_length_size = Some(4);
        }
        break;
    }
    if let Some((at, codec)) = find_frames(buf) {
        p.frames_at = Some(at as u64);
        // A parameter set of the other codec is a chance match (an H.264 SPS is any `0x67`
        // byte that parses) unless the frames also read as that codec: H.264 slices can pass
        // the looser HEVC header test, HEVC slices rarely pass H.264's.
        let sps_fits = |c: &str| {
            let hevc_codec = c == "HEVC";
            (c == "HEVC" || c == "H.264") && chain(buf, at, hevc_codec).1 >= 1
        };
        if p.codec
            .as_deref()
            .is_some_and(|c| c != codec && !sps_fits(c))
        {
            p = PayloadProbe {
                frames_at: Some(at as u64),
                ..Default::default()
            };
        }
        if p.codec.is_none() {
            p.codec = Some(codec.into());
            if codec != "Apple ProRes" {
                p.framing = Some("length_prefixed".into());
                p.nal_length_size = Some(4);
            }
        }
    }
    // ADTS: 0xFFF sync, layer 0, then a frame length that leads to another sync word.
    for i in 0..buf.len().saturating_sub(16) {
        if buf[i] == 0xff && buf[i + 1] & 0xf6 == 0xf0 {
            let len = (((buf[i + 3] & 3) as usize) << 11)
                | ((buf[i + 4] as usize) << 3)
                | ((buf[i + 5] as usize) >> 5);
            if len > 7
                && i + len + 2 < buf.len()
                && buf[i + len] == 0xff
                && buf[i + len + 1] & 0xf6 == 0xf0
            {
                p.adts_audio = true;
                break;
            }
        }
    }
    p
}

/// True when the first video sample of a track carries VPS/SPS/PPS NAL units.
pub fn sample_has_parameter_sets<R: ReadAt + ?Sized>(
    src: &R,
    offset: u64,
    size: u32,
    length_size: u8,
    hevc_codec: bool,
) -> bool {
    let take = (size as usize).min(256 * 1024);
    let Ok(buf) = src.read_vec(offset, take) else {
        return false;
    };
    let ls = length_size as usize;
    let mut pos = 0usize;
    while pos + ls < buf.len() {
        let len = buf[pos..pos + ls]
            .iter()
            .fold(0usize, |a, &b| (a << 8) | b as usize);
        let h = buf[pos + ls];
        let is_ps = if hevc_codec {
            matches!(hevc::nal_type(h), 32..=34)
        } else {
            matches!(avc::nal_type(h), 7 | 8)
        };
        if is_ps {
            return true;
        }
        if len == 0 {
            return false;
        }
        pos += ls + len;
    }
    false
}

// ---------------------------------------------------------------------------------------------
// Vendor signatures
// ---------------------------------------------------------------------------------------------

/// Signatures searched in the head, the tail and the `moov` bytes.
pub const STRING_SIGNATURES: [(&[u8], &str, &str); 14] = [
    (b"GoPro", "GoPro", "\"GoPro\" maker string"),
    (b"gpmd", "GoPro", "GPMF telemetry track (gpmd)"),
    (b"GPRO", "GoPro", "GoPro user data box (GPRO)"),
    (b"djmd", "DJI", "DJI metadata track (djmd)"),
    (b"DJI", "DJI", "\"DJI\" maker string"),
    (b"rtmd", "Sony", "Sony real-time metadata track (rtmd)"),
    (b"mebx", "Apple", "Apple timed metadata track (mebx)"),
    (
        b"com.apple.quicktime",
        "Apple",
        "Apple QuickTime metadata keys",
    ),
    (b"Insta360", "Insta360", "\"Insta360\" maker string"),
    (b"OBS Studio", "OBS", "OBS Studio writer string"),
    (b"Panasonic", "Panasonic", "\"Panasonic\" maker string"),
    (b"Atomos", "Atomos", "\"Atomos\" writer string"),
    (b"Blackmagic", "Blackmagic", "\"Blackmagic\" writer string"),
    (b"ARRI", "ARRI", "\"ARRI\" maker string"),
];

/// Vendor from an `ftyp` brand.
pub fn brand_vendor(brand: FourCC) -> Option<(&'static str, String)> {
    let v = match &brand.0 {
        b"CAEP" | b"XFVC" | b"crx " => "Canon",
        b"XAVC" | b"MSNV" => "Sony",
        b"qt  " => return None,
        b"NIKO" => "Nikon",
        _ => return None,
    };
    Some((v, format!("file type brand '{brand}'")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source that claims a large size, serves `head` and zeros after it, and records the
    /// largest single read it was asked for.
    struct HugeFile {
        head: Vec<u8>,
        len: u64,
        largest_read: std::cell::Cell<usize>,
    }

    impl ReadAt for HugeFile {
        fn size(&self) -> u64 {
            self.len
        }
        fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
            self.largest_read
                .set(self.largest_read.get().max(buf.len()));
            if offset >= self.len {
                return Ok(0);
            }
            let n = (buf.len() as u64).min(self.len - offset) as usize;
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b = self.head.get(offset as usize + i).copied().unwrap_or(0);
            }
            Ok(n)
        }
    }

    #[test]
    fn a_damaged_moov_size_larger_than_the_file_is_not_read() {
        // A 20 GB file with its index at the start. One damaged byte makes the index claim
        // more bytes than the file has: that must be called damaged, not read to the end.
        let mut head = Vec::new();
        head.extend_from_slice(&24u32.to_be_bytes());
        head.extend_from_slice(b"ftypisom\0\0\0\0isomiso2");
        head.extend_from_slice(&1u32.to_be_bytes());
        head.extend_from_slice(b"moov");
        head.extend_from_slice(&(40u64 << 30).to_be_bytes());
        head.extend_from_slice(&[0, 0, 0, 108]);
        head.extend_from_slice(b"mvhd");
        let src = HugeFile {
            head,
            len: 20 << 30,
            largest_read: std::cell::Cell::new(0),
        };
        let boxes = top_boxes(&src);
        assert!(boxes.iter().any(|b| b.kind.0 == *b"moov"));
        let mut moov = None;
        let mut ftyp = None;
        let f = mp4_facts(&src, &boxes, &mut moov, &mut ftyp);
        assert_eq!(f.moov, MoovState::Damaged);
        assert!(moov.is_none());
        assert!(
            src.largest_read.get() <= 1 << 20,
            "read {} bytes at once",
            src.largest_read.get()
        );
    }

    #[test]
    fn random_bytes_are_not_frames() {
        // xorshift noise, 4 MiB, several seeds.
        for seed in 1..=4u64 {
            let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let buf: Vec<u8> = (0..4 << 20)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            assert_eq!(find_frames(&buf), None, "seed {seed}");
        }
    }

    #[test]
    fn single_nal_frames_with_metadata_between() {
        let mut buf = vec![0x5au8; 3000];
        for _ in 0..10 {
            // HEVC TRAIL_R slice, first slice segment bit set, 20 KB.
            buf.extend_from_slice(&20_000u32.to_be_bytes());
            buf.extend_from_slice(&[0x02, 0x01, 0xd0]);
            buf.extend(vec![0x33u8; 19_997]);
            buf.extend(vec![0x7eu8; 9_890]); // metadata between frames
        }
        buf.extend(vec![0x5au8; 100_000]);
        assert_eq!(find_frames(&buf), Some((3000, "HEVC")));
    }

    fn avc_frame(buf: &mut Vec<u8>, header: u8, size: u32) {
        buf.extend_from_slice(&size.to_be_bytes());
        buf.extend_from_slice(&[header, 0x88]);
        buf.extend(vec![0x33u8; size as usize - 2]);
    }

    #[test]
    fn payload_that_starts_with_a_small_keyframe() {
        // A 20 KB IDR at the start of the data, then 200 KB that the frame walk cannot cross
        // (small frames and audio in a proxy), then a confirmed run.
        let run = |lead: &[u8]| {
            let mut buf = lead.to_vec();
            avc_frame(&mut buf, 0x65, 20_000);
            buf.extend(vec![0x5au8; 200_000]);
            for _ in 0..10 {
                avc_frame(&mut buf, 0x41, 20_000);
                buf.extend(vec![0x5au8; 3_000]);
            }
            buf.extend(vec![0x5au8; 100_000]);
            buf
        };
        assert_eq!(find_frames(&run(&[])), Some((0, "H.264")));
        assert_eq!(find_frames(&run(&[0; 7])), Some((7, "H.264")));
        // The run is found as the other codec (a chance match): the keyframe's codec wins.
        let mut buf = vec![];
        avc_frame(&mut buf, 0x65, 20_000);
        buf.extend(vec![0x5au8; 200_000]);
        for _ in 0..10 {
            buf.extend_from_slice(&20_000u32.to_be_bytes());
            buf.extend_from_slice(&[0x02, 0x01, 0xd0]);
            buf.extend(vec![0x33u8; 19_997]);
            buf.extend(vec![0x5au8; 3_000]);
        }
        buf.extend(vec![0x5au8; 100_000]);
        assert_eq!(find_frames(&buf), Some((0, "H.264")));
        // A non-key slice at the start is not taken: the run starts after the filler.
        let mut buf = run(&[]);
        buf[4] = 0x41;
        assert_eq!(find_frames(&buf), Some((220_004, "H.264")));
    }
}
