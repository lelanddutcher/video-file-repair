//! MPEG transport streams: AVCHD camcorders (`.MTS`, `.M2TS`), HDV (`.m2t`) and `.ts`
//! recordings.
//!
//! A transport stream (ISO/IEC 13818-1) is a row of 188-byte packets. Each starts with `0x47`,
//! names its stream (the PID) and counts from 0 to 15 per stream (the continuity counter).
//! AVCHD puts a 4-byte arrival time before every packet, which makes 192 bytes. Two small
//! tables, sent again and again, say which PID holds what (PAT and PMT).
//!
//! What can be wrong, and what this reader does:
//!
//! | Damage | How it is seen | What follows |
//! |---|---|---|
//! | A block overwritten or zeroed | No `0x47` where a packet should start | Skip to the next row of packets; every stream may have lost data |
//! | Packets missing | A counter jumps | Only that stream lost data |
//! | 188- and 192-byte packets mixed, bytes missing or added | The next packet is not where it should be | The packet size is found again at every such place |
//! | No PAT or PMT | None is found | The streams are told apart by their content |
//! | Time stamps wrap or jump | See [`super::build`] | The parts follow each other |
//! | The file is cut off | The last packet or picture is not complete | The unfinished picture is left out |

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::error::{Error, Result};
use crate::read_at::ReadAt;

use super::audio;
use super::build::{Builder, Clock, SoundKind};
use super::entries::Pcm;
use super::{Facts, Job, Problem, Rebuilt, video};

const SYNC: u8 = 0x47;
const PACKET: usize = 188;
/// Distances between packets in use: plain, AVCHD/Blu-ray, and with error-correction bytes.
const STRIDES: [usize; 3] = [188, 192, 204];
/// Packets in a row that must fit before the reader trusts a new position.
const CHAIN: usize = 5;
const READ: usize = 4 << 20;
/// Bytes read at each place when looking for the streams.
const PROBE: u64 = 12 << 20;
/// Bytes of a stream kept to tell its codec: sound frames are short, but the settings of a
/// picture stream come only once per group of pictures.
const SAMPLE_SOUND: usize = 256 << 10;
const SAMPLE_VIDEO: usize = PROBE as usize;

/// Time stamps count 90 000 a second and wrap at 33 bits.
pub const CLOCK: Clock = Clock {
    per_second: 90_000,
    wrap: Some(1 << 33),
};

// ---------------------------------------------------------------------------------------------
// Packets
// ---------------------------------------------------------------------------------------------

/// What [`Packets::next`] found.
enum Item {
    /// The 188 bytes start at this place in the buffer.
    Packet { at: u64, from: usize },
    /// Bytes that are not packets.
    Hole { bytes: u64 },
}

/// Walks the packets of a file, finding its place again after damage.
struct Packets<'a> {
    src: &'a (dyn ReadAt + Sync),
    size: u64,
    buf: Vec<u8>,
    base: u64,
    pos: u64,
    stride: usize,
}

impl<'a> Packets<'a> {
    fn new(src: &'a (dyn ReadAt + Sync), from: u64) -> Self {
        Packets {
            src,
            size: src.size(),
            buf: Vec::new(),
            base: from,
            pos: from,
            stride: 0,
        }
    }

    /// Bytes before the sync byte in a packet of this size.
    fn lead(stride: usize) -> usize {
        if stride == 192 { 4 } else { 0 }
    }

    /// Makes `n` bytes from `at` available, fewer only at the end of the file.
    fn fill(&mut self, at: u64, n: usize) -> io::Result<()> {
        let have = self.base + self.buf.len() as u64;
        if at >= self.base && (at + n as u64 <= have || have >= self.size) {
            return Ok(());
        }
        if at >= self.base && at <= have {
            self.buf.drain(..(at - self.base) as usize);
        } else {
            self.buf.clear();
        }
        self.base = at;
        let start = self.buf.len();
        let want = READ.max(n).min((self.size - at) as usize);
        self.buf.resize(want, 0);
        self.src
            .read_exact_at(&mut self.buf[start..], at + start as u64)
    }

    fn sync_at(&self, at: u64) -> Option<bool> {
        self.buf
            .get((at.checked_sub(self.base)?) as usize)
            .map(|&b| b == SYNC)
    }

    /// Whether a row of packets starts with a sync byte at `at`. Near the end of the file fewer
    /// packets are enough.
    fn chain(&self, at: u64, stride: usize) -> bool {
        let mut seen = 0;
        for k in 0..CHAIN as u64 {
            let p = at + k * stride as u64;
            match self.sync_at(p) {
                Some(true) => seen += 1,
                Some(false) => return false,
                None => break,
            }
        }
        seen >= 2 || (seen == 1 && at + PACKET as u64 == self.size)
    }

    /// The next row of packets at or after `from`: `(sync byte, stride)`.
    fn search(&mut self, from: u64) -> io::Result<Option<(u64, usize)>> {
        let room = CHAIN * 204;
        let mut at = from;
        while at < self.size {
            self.fill(at, READ / 2)?;
            let end = self.base + self.buf.len() as u64;
            let last = if end >= self.size {
                end
            } else {
                end - room as u64
            };
            let a = (at - self.base) as usize;
            let b = (last - self.base) as usize;
            for i in memchr::memchr_iter(SYNC, &self.buf[a..b]) {
                let p = at + i as u64;
                let old = [self.stride];
                let first = old.iter().filter(|&&s| s != 0);
                for &s in first.chain(&STRIDES) {
                    if self.chain(p, s) {
                        return Ok(Some((p, s)));
                    }
                }
            }
            if last >= self.size {
                break;
            }
            at = last;
        }
        Ok(None)
    }

    /// The size of the packets in a row that starts right behind the packet at `sync`.
    fn row_behind(&self, sync: u64) -> Option<usize> {
        let end = sync + PACKET as u64;
        STRIDES.into_iter().find(|&s| {
            let p = end + Self::lead(s) as u64;
            p < self.size && self.chain(p, s)
        })
    }

    fn next(&mut self) -> io::Result<Option<Item>> {
        if self.pos >= self.size {
            return Ok(None);
        }
        self.fill(self.pos, (CHAIN + 2) * 204)?;
        if self.stride != 0 {
            let sync = self.pos + Self::lead(self.stride) as u64;
            let next = sync + self.stride as u64;
            let good = self.sync_at(sync) == Some(true);
            let whole = sync + PACKET as u64 <= self.size;
            // One sync byte in the right place can be chance: where the packet size changes, a
            // byte inside the next packet may look like it. The one after that tells, unless a
            // row of another size starts right behind this packet.
            let follows = next >= self.size
                || (self.sync_at(next) == Some(true)
                    && (self.sync_at(next + self.stride as u64) != Some(false)
                        || self.row_behind(sync).is_none_or(|s| s == self.stride)));
            if good && whole && follows {
                let at = self.pos;
                self.pos = (at + self.stride as u64).min(self.size);
                return Ok(Some(Item::Packet {
                    at,
                    from: (sync - self.base) as usize,
                }));
            }
            if good && whole {
                // The next packet is not where it should be. This one is whole when a new row
                // starts right behind it.
                if let Some(s) = self.row_behind(sync) {
                    let at = self.pos;
                    self.stride = s;
                    self.pos = sync + PACKET as u64;
                    return Ok(Some(Item::Packet {
                        at,
                        from: (sync - self.base) as usize,
                    }));
                }
            }
            if good && !whole {
                let bytes = self.size - self.pos;
                self.pos = self.size;
                return Ok(Some(Item::Hole { bytes }));
            }
        }
        let from = self.pos;
        let skip = if self.stride == 0 {
            0
        } else {
            Self::lead(self.stride) as u64 + 1
        };
        match self.search(from + skip)? {
            Some((sync, stride)) => {
                self.stride = stride;
                let lead = Self::lead(stride) as u64;
                self.pos = sync.saturating_sub(lead).max(from);
                if sync < from + lead {
                    // The file starts inside the arrival time of its first packet.
                    self.pos = sync + stride as u64 - lead;
                }
                let bytes = self.pos - from;
                if bytes == 0 {
                    return self.next();
                }
                Ok(Some(Item::Hole { bytes }))
            }
            None => {
                self.pos = self.size;
                Ok(Some(Item::Hole {
                    bytes: self.size - from,
                }))
            }
        }
    }

    fn packet(&self, from: usize) -> &[u8] {
        &self.buf[from..from + PACKET]
    }
}

/// The fields of a packet header the reader needs.
struct Head<'p> {
    pid: u16,
    error: bool,
    /// A PES packet or a table starts here.
    start: bool,
    scrambled: bool,
    counter: u8,
    /// The writer says the counter jumps on purpose.
    jump: bool,
    payload: &'p [u8],
}

fn head(p: &[u8]) -> Head<'_> {
    let control = (p[3] >> 4) & 3;
    let (mut from, mut jump) = (4usize, false);
    if control & 2 != 0 {
        let n = p[4] as usize;
        jump = n > 0 && p[5] & 0x80 != 0;
        from = 5 + n;
    }
    Head {
        pid: u16::from_be_bytes([p[1] & 0x1f, p[2]]),
        error: p[1] & 0x80 != 0,
        start: p[1] & 0x40 != 0,
        scrambled: p[3] & 0xc0 != 0,
        counter: p[3] & 15,
        jump,
        payload: if control & 1 != 0 {
            p.get(from..).unwrap_or_default()
        } else {
            &[]
        },
    }
}

/// Follows one stream's continuity counter.
#[derive(Clone, Copy, Debug, Default)]
struct Counter(Option<u8>);

#[derive(PartialEq)]
enum Step {
    Next,
    /// The same packet again.
    Repeat,
    Lost,
}

impl Counter {
    fn step(&mut self, h: &Head) -> Step {
        let s = match self.0 {
            Some(last) if !h.jump => {
                if h.counter == (last + 1) & 15 {
                    Step::Next
                } else if h.counter == last {
                    Step::Repeat
                } else {
                    Step::Lost
                }
            }
            _ => Step::Next,
        };
        self.0 = Some(h.counter);
        s
    }
}

// ---------------------------------------------------------------------------------------------
// Tables and PES headers
// ---------------------------------------------------------------------------------------------

/// CRC-32 of a table section (ISO/IEC 13818-1 annex A); zero over a whole section.
fn crc32(data: &[u8]) -> u32 {
    data.iter().fold(u32::MAX, |mut c, &b| {
        c ^= (b as u32) << 24;
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04c1_1db7
            } else {
                c << 1
            };
        }
        c
    })
}

/// The program map PIDs in a PAT section.
fn pat(s: &[u8]) -> Vec<u16> {
    if s.first() != Some(&0) || s.len() < 12 {
        return Vec::new();
    }
    s[8..s.len() - 4]
        .chunks_exact(4)
        .filter(|e| e[0] != 0 || e[1] != 0)
        .map(|e| u16::from_be_bytes([e[2] & 0x1f, e[3]]))
        .collect()
}

/// One stream a PMT lists: PID, stream type, format identifier from its descriptors.
type Listed = (u16, u8, Option<[u8; 4]>);

fn descriptors(mut d: &[u8]) -> Option<[u8; 4]> {
    while d.len() >= 2 {
        let n = d[1] as usize;
        let body = d.get(2..2 + n)?;
        match d[0] {
            5 if n >= 4 => return body[..4].try_into().ok(),
            0x6a => return Some(*b"AC-3"),
            0x7a => return Some(*b"EAC3"),
            _ => {}
        }
        d = &d[2 + n..];
    }
    None
}

/// The streams in a PMT section.
fn pmt(s: &[u8]) -> Option<Vec<Listed>> {
    if s.first() != Some(&2) || s.len() < 16 {
        return None;
    }
    let info = ((s[10] as usize & 15) << 8) | s[11] as usize;
    let mut at = 12 + info;
    let end = s.len() - 4;
    let mut out = Vec::new();
    while at + 5 <= end {
        let n = ((s[at + 3] as usize & 15) << 8) | s[at + 4] as usize;
        let d = s.get(at + 5..(at + 5 + n).min(end))?;
        out.push((
            u16::from_be_bytes([s[at + 1] & 0x1f, s[at + 2]]),
            s[at],
            descriptors(d),
        ));
        at += 5 + n;
    }
    Some(out)
}

/// Collects a table section that may span packets.
#[derive(Default)]
struct Section(Vec<u8>);

impl Section {
    fn push(&mut self, h: &Head) -> Option<Vec<u8>> {
        if h.start {
            let skip = *h.payload.first()? as usize + 1;
            self.0 = h.payload.get(skip..)?.to_vec();
        } else if !self.0.is_empty() {
            self.0.extend_from_slice(h.payload);
        }
        let b = &self.0;
        let n = 3 + (((*b.get(1)? as usize & 15) << 8) | *b.get(2)? as usize);
        let whole = b.get(..n)?;
        let ok = crc32(whole) == 0;
        let s = whole.to_vec();
        self.0.clear();
        ok.then_some(s)
    }
}

/// A PES header: what one packet of a stream says about itself.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pes {
    stream_id: u8,
    /// Payload bytes, when the header says.
    len: Option<usize>,
    pts: Option<i64>,
    dts: Option<i64>,
    /// Header bytes before the payload.
    size: usize,
}

/// A 33-bit time stamp, when its marker bits are right.
fn stamp(b: &[u8], prefix: u8) -> Option<i64> {
    let b: &[u8; 5] = b.get(..5)?.try_into().ok()?;
    if b[0] >> 4 != prefix || b[0] & 1 == 0 || b[2] & 1 == 0 || b[4] & 1 == 0 {
        return None;
    }
    Some(
        ((b[0] as i64 >> 1) & 7) << 30
            | (b[1] as i64) << 22
            | (b[2] as i64 >> 1) << 15
            | (b[3] as i64) << 7
            | b[4] as i64 >> 1,
    )
}

/// Reads a PES header. `None`: the bytes do not start one.
fn pes(b: &[u8]) -> Option<Pes> {
    if b.len() < 9 || b[..3] != [0, 0, 1] || b[3] < 0xbc || b[6] >> 6 != 2 {
        return None;
    }
    let total = u16::from_be_bytes([b[4], b[5]]) as usize;
    let size = 9 + b[8] as usize;
    let flags = b[7] >> 6;
    let pts = (flags & 2 != 0).then(|| stamp(&b[9..], flags)).flatten();
    let dts = (flags == 3).then(|| stamp(b.get(14..)?, 1)).flatten();
    Some(Pes {
        stream_id: b[3],
        len: (total > 0).then(|| (total + 6).saturating_sub(size)),
        pts,
        dts,
        size,
    })
}

/// The four bytes before the samples of Blu-ray and AVCHD PCM sound.
fn disc_pcm(b: &[u8]) -> Option<Pcm> {
    let b: &[u8; 4] = b.get(..4)?.try_into().ok()?;
    let channels = match b[2] >> 4 {
        1 | 3 => 2, // a mono track stores a second, empty channel
        4 | 5 => 4,
        6 | 7 => 4,
        8 | 9 => 6,
        10 | 11 => 8,
        _ => return None,
    };
    Some(Pcm {
        rate: match b[2] & 15 {
            1 => 48_000,
            4 => 96_000,
            5 => 192_000,
            _ => return None,
        },
        channels,
        bits: match b[3] >> 6 {
            1 => 16,
            2 | 3 => 24,
            _ => return None,
        },
        big_endian: true,
        float: false,
    })
}

// ---------------------------------------------------------------------------------------------
// Finding the streams
// ---------------------------------------------------------------------------------------------

/// What a stream holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Video(video::Codec),
    Sound(audio::Format),
    /// Blu-ray style PCM with a 4-byte header in every PES packet.
    DiscPcm(Pcm),
    /// A picture or sound format this reader does not write.
    Other {
        what: String,
        sound: bool,
    },
}

/// One stream of the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub pid: u16,
    pub kind: Kind,
    /// Not in a (readable) program map: told by its content.
    pub guessed: bool,
}

/// What the start of a transport stream, and a few places further on, show.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    /// The picture stream first, then sound in PID order.
    pub streams: Vec<Stream>,
    /// Bytes from one packet to the next.
    pub stride: usize,
    pub has_map: bool,
    /// The streams are encrypted.
    pub scrambled: bool,
    pub info: video::VideoInfo,
    /// Plain sentences about streams that are left out.
    pub notes: Vec<String>,
    pub other_pictures: usize,
}

impl Probe {
    pub fn video(&self) -> Option<video::Codec> {
        self.streams.iter().find_map(|s| match s.kind {
            Kind::Video(c) => Some(c),
            _ => None,
        })
    }

    /// PCM sound and MPEG-2 pictures go into a MOV: MP4 players mostly refuse them.
    pub fn quicktime(&self) -> bool {
        self.streams
            .iter()
            .any(|s| matches!(s.kind, Kind::DiscPcm(_) | Kind::Video(video::Codec::Mpeg2)))
    }
}

/// The first bytes of one stream.
#[derive(Default)]
struct Sample {
    es: Vec<u8>,
    bytes: u64,
    stream_id: u8,
    /// First payload bytes of each PES packet and its stated length.
    heads: Vec<([u8; 4], usize)>,
    counter: Counter,
    closed: bool,
}

fn listed_kind(kind: u8, id: Option<[u8; 4]>) -> Option<(&'static str, bool)> {
    Some(match (kind, id) {
        (0x01 | 0x02, _) => ("MPEG-2 video", false),
        (0x1b, _) => ("H.264 video", false),
        (0x24, _) => ("HEVC video", false),
        (0x10, _) => ("MPEG-4 video", false),
        (0xea, _) => ("VC-1 video", false),
        (0x03 | 0x04, _) => ("MPEG audio", true),
        (0x0f, _) => ("AAC audio", true),
        (0x11, _) => ("AAC audio in LATM form", true),
        (0x81, _) | (_, Some([b'A', b'C', b'-', b'3'])) => ("Dolby Digital (AC-3) audio", true),
        (0x84 | 0x87, _) | (_, Some([b'E', b'A', b'C', b'3'])) => {
            ("Dolby Digital Plus (E-AC-3) audio", true)
        }
        (0x82 | 0x85 | 0x86 | 0x8a, _) => ("DTS audio", true),
        (0x83, _) => ("Dolby TrueHD audio", true),
        (_, Some([b'B', b'S', b'S', b'D'])) => ("SMPTE 302M PCM audio", true),
        (_, Some([b'O', b'p', b'u', b's'])) => ("Opus audio", true),
        _ => return None,
    })
}

/// Finds the streams: from the program map, checked against and completed by the content.
pub fn probe(src: &(dyn ReadAt + Sync)) -> io::Result<Probe> {
    let size = src.size();
    let mut out = Probe::default();
    let mut maps: Vec<u16> = Vec::new();
    let mut listed: Vec<(u16, Vec<Listed>)> = Vec::new();
    let mut sections: Vec<(u16, Section)> = vec![(0, Section::default())];
    let mut samples: Vec<Option<Box<Sample>>> = Vec::new();
    samples.resize_with(8192, || None);
    let mut scrambled = 0u64;
    let mut clear = 0u64;

    // The start, and three places inside: the start may be damaged, and a stream may begin
    // later.
    let mut places = vec![0u64];
    if size > 2 * PROBE {
        places.extend([size / 4, size / 2, size / 4 * 3]);
    }
    for (n, &at) in places.iter().enumerate() {
        let budget = if n == 0 { PROBE } else { PROBE / 4 };
        let mut p = Packets::new(src, at);
        for s in samples.iter_mut().flatten() {
            s.counter = Counter::default();
            s.closed = true;
        }
        while p.pos < at + budget {
            let from = match p.next()? {
                None => break,
                Some(Item::Hole { .. }) => {
                    samples.iter_mut().flatten().for_each(|s| s.closed = true);
                    continue;
                }
                Some(Item::Packet { from, .. }) => from,
            };
            if out.stride == 0 {
                out.stride = p.stride;
            }
            let h = head(p.packet(from));
            if h.error || h.pid == 0x1fff || h.payload.is_empty() {
                continue;
            }
            if h.scrambled {
                scrambled += 1;
                continue;
            }
            clear += 1;
            if let Some((_, s)) = sections.iter_mut().find(|s| s.0 == h.pid) {
                let Some(section) = s.push(&h) else { continue };
                if h.pid == 0 {
                    for m in pat(&section) {
                        if !maps.contains(&m) {
                            maps.push(m);
                            sections.push((m, Section::default()));
                            samples[m as usize] = None;
                        }
                    }
                } else if let Some(streams) = pmt(&section) {
                    match listed.iter_mut().find(|l| l.0 == h.pid) {
                        Some(l) => {
                            for s in streams {
                                if !l.1.iter().any(|x| x.0 == s.0) {
                                    l.1.push(s);
                                }
                            }
                        }
                        None => listed.push((h.pid, streams)),
                    }
                }
                continue;
            }
            let s = samples[h.pid as usize].get_or_insert_with(Default::default);
            match s.counter.step(&h) {
                Step::Repeat => continue,
                Step::Lost => s.closed = true,
                Step::Next => {}
            }
            let mut data = h.payload;
            if h.start {
                let Some(head) = pes(data) else { continue };
                s.stream_id = head.stream_id;
                data = data.get(head.size..).unwrap_or_default();
                if let Some(b) = data.get(..4) {
                    if s.heads.len() < 64 {
                        s.heads
                            .push((b.try_into().unwrap_or_default(), head.len.unwrap_or(0)));
                    }
                }
                // A sample starts at a PES packet; a longer one replaces a short one that a
                // gap closed.
                if s.closed && s.es.len() < SAMPLE_SOUND / 2 {
                    s.es.clear();
                    s.closed = false;
                }
            } else if s.stream_id == 0 {
                continue;
            }
            s.bytes += data.len() as u64;
            let enough = if matches!(s.stream_id, 0xe0..=0xef) {
                SAMPLE_VIDEO
            } else {
                SAMPLE_SOUND
            };
            if !s.closed && s.es.len() < enough {
                s.es.extend_from_slice(data);
            }
        }
    }
    out.scrambled = scrambled > clear;
    out.has_map = !listed.is_empty();

    // What each PID holds.
    let find = |pid: u16| -> Option<(usize, Listed)> {
        listed
            .iter()
            .enumerate()
            .find_map(|(i, l)| Some((i, *l.1.iter().find(|s| s.0 == pid)?)))
    };
    struct Found {
        stream: Stream,
        program: Option<usize>,
        bytes: u64,
        info: Option<video::VideoInfo>,
    }
    let mut found: Vec<Found> = Vec::new();
    for (pid, s) in samples.iter().enumerate() {
        let Some(s) = s else { continue };
        let pid = pid as u16;
        let at = find(pid);
        let label = at.and_then(|(_, l)| listed_kind(l.1, l.2));
        let is_video = matches!(s.stream_id, 0xe0..=0xef)
            || matches!(label, Some((_, false)))
            || s.stream_id == 0xfd && label.is_none();
        let mut info = None;
        let mut kind = None;
        if is_video {
            // The map's word is enough when the sample holds no settings.
            let said = match at.map(|a| a.1.1) {
                Some(0x01 | 0x02) => Some(video::Codec::Mpeg2),
                Some(0x1b) => Some(video::Codec::Avc),
                Some(0x24) => Some(video::Codec::Hevc),
                _ => None,
            };
            if let Some(c) = video::guess_codec(&s.es).or(said) {
                let mut sp = video::Splitter::new(c);
                sp.push(&s.es);
                if sp.sets_known() {
                    info = Some(sp.info().clone());
                }
                kind = Some(Kind::Video(c));
            }
        }
        if kind.is_none() && (s.stream_id != 0) {
            // PCM packets all say the same, and their length.
            let pcm = s
                .heads
                .iter()
                .filter(|(b, n)| *n > 4 && u16::from_be_bytes([b[0], b[1]]) as usize == n - 4)
                .count();
            if s.stream_id == 0xbd && pcm >= 2 && pcm * 2 > s.heads.len() {
                kind = s
                    .heads
                    .iter()
                    .find_map(|(b, _)| disc_pcm(b))
                    .map(Kind::DiscPcm);
            } else if !is_video || label.is_none() {
                kind = audio::guess(&s.es).map(Kind::Sound);
            }
        }
        let kind = match (kind, label) {
            (Some(k), _) => k,
            (None, Some((what, sound))) => Kind::Other {
                what: what.into(),
                sound,
            },
            // Data, subtitles, or nothing known.
            (None, None) => continue,
        };
        found.push(Found {
            stream: Stream {
                pid,
                kind,
                guessed: at.is_none(),
            },
            program: at.map(|a| a.0),
            bytes: s.bytes,
            info,
        });
    }

    // The picture stream with the most data leads; the sound of its program goes with it.
    let lead = found
        .iter()
        .enumerate()
        .filter(|(_, f)| matches!(f.stream.kind, Kind::Video(_)))
        .max_by_key(|(_, f)| (f.info.is_some(), f.bytes))
        .map(|(i, _)| i);
    let program = lead.and_then(|i| found[i].program);
    if let Some(i) = lead {
        out.info = found[i].info.clone().unwrap_or_default();
        out.streams.push(found[i].stream.clone());
    }
    for (i, f) in found.iter().enumerate() {
        if Some(i) == lead {
            continue;
        }
        let mine = f.program == program || f.program.is_none();
        match &f.stream.kind {
            Kind::Video(_) => out.other_pictures += 1,
            Kind::Other { sound: false, .. } if lead.is_some() => out.other_pictures += 1,
            _ if mine => out.streams.push(f.stream.clone()),
            _ => {}
        }
    }
    if out.other_pictures > 0 {
        out.notes.push(format!(
            "{} other picture stream(s) in the file were left out.",
            out.other_pictures
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Reading the streams
// ---------------------------------------------------------------------------------------------

/// What a whole read of the file found.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Health {
    pub packets: u64,
    /// Places where bytes are not packets, and how many bytes.
    pub holes: u64,
    pub hole_bytes: u64,
    /// Bytes before the first readable packet.
    pub start_bytes: u64,
    /// Places where a stream's counter jumps.
    pub jumps: u64,
    /// The file ends inside a packet.
    pub cut_packet: bool,
    /// The packet size changes inside the file.
    pub sizes_mixed: bool,
}

struct Reader {
    pid: u16,
    kind: Work,
    counter: Counter,
    /// Header bytes of a PES packet whose header spans packets.
    head: Vec<u8>,
    in_head: bool,
    /// Payload bytes the PES packet still has to bring, when it says.
    left: Option<usize>,
    /// The last packet had room to spare: writers fill up only a unit's last packet.
    ended: bool,
}

enum Work {
    Video(Box<video::Splitter>),
    Sound(Box<audio::Splitter>, usize),
    Pcm {
        pcm: Pcm,
        track: usize,
        buf: Vec<u8>,
        pts: Option<i64>,
        gap: bool,
        /// Bytes are missing after what `buf` holds.
        torn: bool,
        /// The start of this PES packet was lost: its samples have no known alignment.
        lost: bool,
        source: u64,
    },
}

impl Reader {
    fn gap(&mut self) {
        // The last packet before the gap ended its unit: what came before is whole.
        let whole = std::mem::take(&mut self.ended);
        match &mut self.kind {
            Work::Video(v) if whole => v.break_after(),
            Work::Video(v) => v.gap(),
            Work::Sound(a, _) => a.gap(),
            Work::Pcm { torn, lost, .. } => {
                *torn = true;
                *lost = true;
            }
        }
        self.in_head = false;
        self.head.clear();
    }

    fn drain(&mut self, out: &mut Builder) -> Result<()> {
        match &mut self.kind {
            Work::Video(v) => {
                while let Some(p) = v.next_picture() {
                    out.picture(&p)?;
                }
            }
            Work::Sound(a, track) => {
                while let Some(f) = a.next_frame() {
                    out.sound(*track, &f)?;
                }
            }
            Work::Pcm {
                pcm,
                track,
                buf,
                pts,
                gap,
                torn,
                source,
                ..
            } => {
                let fb = pcm.frame_bytes().max(1) as usize;
                if buf.len() > 4 {
                    let n = (buf.len() - 4) / fb * fb;
                    out.pcm(*track, &buf[4..4 + n], *pts, *gap, *source)?;
                    if n > 0 {
                        *gap = false;
                    }
                }
                buf.clear();
                *gap |= std::mem::take(torn);
            }
        }
        Ok(())
    }

    fn begin(&mut self, p: &Pes, at: u64, out: &mut Builder) -> Result<()> {
        if let Work::Pcm { .. } = self.kind {
            self.drain(out)?;
        }
        match &mut self.kind {
            Work::Video(v) => v.stamp(p.pts, p.dts, at),
            Work::Sound(a, _) => a.stamp(p.pts, at),
            Work::Pcm {
                pts, lost, source, ..
            } => {
                *pts = p.pts;
                *lost = false;
                *source = at;
            }
        }
        self.left = p.len;
        Ok(())
    }

    fn data(&mut self, mut b: &[u8]) {
        if let Some(left) = &mut self.left {
            // Bytes after the stated end are padding.
            b = &b[..b.len().min(*left)];
            *left -= b.len();
        }
        match &mut self.kind {
            Work::Video(v) => v.push(b),
            Work::Sound(a, _) => a.push(b),
            Work::Pcm { buf, lost, .. } => {
                if !*lost {
                    buf.extend_from_slice(b);
                }
            }
        }
    }
}

/// Reads the whole file and hands every picture and sound frame to `out`. `tracks` holds the
/// sound track of `out` for each stream of the probe (`None` for the ones left out).
pub fn read(
    src: &(dyn ReadAt + Sync),
    probe: &Probe,
    tracks: &[Option<usize>],
    out: &mut Builder,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<(video::Splitter, Health)> {
    let io = |e| Error::io("cannot read the recording".to_string(), e);
    let mut readers: Vec<Reader> = Vec::new();
    for (s, track) in probe.streams.iter().zip(tracks) {
        let kind = match (&s.kind, track) {
            (Kind::Video(c), _) => Work::Video(Box::new(video::Splitter::new(*c))),
            (Kind::Sound(f), Some(t)) => Work::Sound(Box::new(audio::Splitter::new(f.clone())), *t),
            (Kind::DiscPcm(p), Some(t)) => Work::Pcm {
                pcm: *p,
                track: *t,
                buf: Vec::new(),
                pts: None,
                gap: false,
                torn: false,
                lost: true,
                source: 0,
            },
            _ => continue,
        };
        readers.push(Reader {
            pid: s.pid,
            kind,
            counter: Counter::default(),
            head: Vec::new(),
            in_head: false,
            left: None,
            ended: false,
        });
    }
    let mut health = Health::default();
    let size = src.size();
    let mut packets = Packets::new(src, 0);
    let mut stride = 0;
    let mut shown = 0u64;
    let mut torn = false;
    while let Some(item) = packets.next().map_err(io)? {
        if packets.pos - shown > 16 << 20 {
            shown = packets.pos;
            progress(shown, size);
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
        }
        if stride != 0 && packets.stride != stride {
            health.sizes_mixed = true;
        }
        stride = packets.stride;
        let (at, from) = match item {
            Item::Packet { at, from } => (at, from),
            Item::Hole { bytes } => {
                let last = packets.pos >= size;
                if last && bytes < 204 && health.packets > 0 {
                    health.cut_packet = true;
                    torn = true;
                    continue;
                }
                // A few bytes before the first packet are not damage: the file was cut out of a
                // longer one.
                if health.packets == 0 && bytes >= 204 {
                    health.start_bytes += bytes;
                }
                if health.packets > 0 || bytes >= 204 {
                    health.holes += 1;
                    health.hole_bytes += bytes;
                }
                // The counters show up to 15 lost packets. After more, any stream may have
                // lost data without a sign.
                if bytes >= 16 * PACKET as u64 {
                    readers.iter_mut().for_each(Reader::gap);
                }
                continue;
            }
        };
        torn = false;
        health.packets += 1;
        let h = head(packets.packet(from));
        let Some(r) = readers.iter_mut().find(|r| r.pid == h.pid) else {
            continue;
        };
        if h.error {
            health.jumps += 1;
            r.gap();
            continue;
        }
        if h.payload.is_empty() {
            if h.jump {
                r.counter = Counter::default();
            }
            continue;
        }
        match r.counter.step(&h) {
            Step::Repeat => continue,
            Step::Lost => {
                health.jumps += 1;
                r.gap();
            }
            Step::Next => {}
        }
        if h.scrambled {
            r.gap();
            continue;
        }
        r.ended = h.payload.len() < PACKET - 4;
        if h.start || r.in_head {
            // A PES header is nearly always whole in its first packet.
            let whole: &[u8] = if h.start && h.payload.len() >= 9 && {
                h.payload.len() >= 9 + h.payload[8] as usize
            } {
                h.payload
            } else {
                if h.start {
                    r.head.clear();
                }
                r.head.extend_from_slice(h.payload);
                let b = &r.head;
                if b.len() < 9 || b.len() < 9 + b[8] as usize {
                    r.in_head = true;
                    continue;
                }
                &r.head.clone()
            };
            r.in_head = false;
            match pes(whole) {
                Some(p) => {
                    r.begin(&p, at, out)?;
                    r.data(&whole[p.size..]);
                }
                None => {
                    r.gap();
                    r.left = None;
                }
            }
        } else {
            r.data(h.payload);
        }
        r.drain_ready(out)?;
    }
    progress(size, size);
    out.cut_off(torn);
    let mut video = None;
    for mut r in readers {
        let whole = match r.left {
            Some(n) => n == 0,
            None => r.ended && !torn,
        };
        if matches!(r.kind, Work::Video(_)) && !whole {
            out.cut_off(true);
        }
        match &mut r.kind {
            Work::Video(v) => v.flush(whole),
            Work::Sound(a, _) => a.flush(),
            Work::Pcm { .. } => {}
        }
        r.drain(out)?;
        if let Work::Video(v) = r.kind {
            video = Some(*v);
        }
    }
    let video = video.ok_or_else(|| {
        Error::Unsupported("no picture stream was found in the transport stream".into())
    })?;
    Ok((video, health))
}

// ---------------------------------------------------------------------------------------------
// Diagnosis and repair
// ---------------------------------------------------------------------------------------------

/// True when a transport stream starts somewhere in the first megabytes: its start is
/// overwritten, but a long row of packets follows.
pub fn find(src: &(dyn ReadAt + Sync)) -> bool {
    let mut p = Packets::new(src, 0);
    let mut seen = 0;
    while p.pos < 64 << 20 && seen < 40 {
        match p.next() {
            Ok(Some(Item::Packet { .. })) => seen += 1,
            Ok(Some(Item::Hole { .. })) => seen = 0,
            _ => return false,
        }
    }
    seen >= 40
}

/// Looks for damage: reads as much of the file as `limit` allows.
pub fn examine(src: &(dyn ReadAt + Sync), limit: Duration) -> io::Result<Facts> {
    let started = Instant::now();
    let probe = probe(src)?;
    let mut f = Facts {
        quicktime: probe.quicktime(),
        notes: probe.notes.clone(),
        ..Facts::default()
    };
    for s in &probe.streams {
        match &s.kind {
            Kind::Video(c) => f.video = Some(super::video_facts(*c, &probe.info)),
            Kind::Sound(a) => f.audio.push(super::sound_text(a)),
            Kind::DiscPcm(p) => f.audio.push(p.describe()),
            Kind::Other { what, sound } => {
                if *sound {
                    f.audio.push(what.clone());
                }
            }
        }
    }
    f.repairable = f.video.is_some() && !probe.scrambled;
    if probe.scrambled {
        f.obstacle = Some("the stream is encrypted".into());
    } else if !f.repairable {
        f.obstacle = Some(
            match probe.streams.iter().find_map(|s| match &s.kind {
                Kind::Other { what, sound: false } => Some(what.clone()),
                _ => None,
            }) {
                Some(what) => format!("its picture is {what}, which FootageFix does not write yet"),
                None => "no picture stream was found in it".into(),
            },
        );
    }

    // Counters and packet rows, over the whole file when time allows.
    let mut counters: Vec<(u16, Counter)> = probe
        .streams
        .iter()
        .map(|s| (s.pid, Counter::default()))
        .collect();
    let lead = probe.streams.first().map(|s| s.pid);
    let mut h = Health::default();
    let mut p = Packets::new(src, 0);
    let mut stride = 0;
    let mut clock_at: Option<i64> = None;
    let mut wrong = 0;
    let mut restarts = 0;
    while let Some(item) = p.next()? {
        if stride != 0 && p.stride != stride {
            h.sizes_mixed = true;
        }
        stride = p.stride;
        let from = match item {
            Item::Hole { bytes } => {
                if p.pos >= p.size && bytes < 204 && h.packets > 0 {
                    h.cut_packet = true;
                } else if h.packets > 0 || bytes >= 204 {
                    h.holes += 1;
                    h.hole_bytes += bytes;
                }
                continue;
            }
            Item::Packet { from, .. } => from,
        };
        h.packets += 1;
        if h.packets % 65_536 == 0 && started.elapsed() > limit {
            break;
        }
        let head = head(p.packet(from));
        let Some((_, c)) = counters.iter_mut().find(|c| c.0 == head.pid) else {
            continue;
        };
        if head.error || !head.payload.is_empty() && c.step(&head) == Step::Lost {
            h.jumps += 1;
        }
        if head.start && Some(head.pid) == lead {
            if let Some(t) = pes(head.payload).and_then(|p| p.dts.or(p.pts)) {
                let sec = CLOCK.per_second as i64;
                let jumped = clock_at.is_some_and(|l| {
                    let d = CLOCK.diff(t, l);
                    d < -2 * sec || d > 10 * sec
                });
                // Two stamps in a row must agree on the new time.
                wrong = if jumped { wrong + 1 } else { 0 };
                if wrong == 2 {
                    restarts += 1;
                }
                if !jumped || wrong == 2 {
                    clock_at = Some(t);
                    wrong = 0;
                }
            }
        }
    }
    f.complete = p.pos >= p.size;
    if h.holes > 0 || h.jumps > 0 {
        let mut what = Vec::new();
        if h.holes > 0 {
            what.push(format!(
                "{} place(s) with {:.1} KB that hold no readable packets",
                h.holes,
                h.hole_bytes as f64 / 1e3
            ));
        }
        if h.jumps > 0 {
            what.push(format!("{} place(s) where packets are missing", h.jumps));
        }
        f.problem(
            Problem::DamagedData,
            format!("It has {}.", what.join(" and ")),
        );
    }
    if !probe.has_map && f.video.is_some() {
        f.problem(
            Problem::DamagedIndex,
            "The tables that say which stream is the picture and which the sound are missing.",
        );
    }
    if h.sizes_mixed {
        f.problem(
            Problem::DamagedIndex,
            "Its packets change size inside the file (188 and 192 bytes), which players cannot \
             follow.",
        );
    }
    if restarts > 0 {
        f.problem(
            Problem::DamagedIndex,
            format!("Its clock starts again {restarts} time(s) inside the file."),
        );
    }
    if h.cut_packet {
        f.problem(
            Problem::CutOff,
            "It ends in the middle of a packet: the end was cut off.",
        );
    }
    Ok(f)
}

/// Writes the pictures and the sound of a transport stream into a new file.
pub fn rebuild(src: &(dyn ReadAt + Sync), out: &Path, job: &mut Job) -> Result<Rebuilt> {
    let probe = probe(src).map_err(|e| Error::io("cannot read the recording".to_string(), e))?;
    if probe.scrambled {
        return Err(Error::Unsupported("The stream is encrypted.".into()));
    }
    if probe.video().is_none() {
        return Err(Error::Unsupported(
            "No picture stream that FootageFix can write was found in the file.".into(),
        ));
    }
    let quicktime = probe.quicktime();
    let mut b = Builder::create(out, quicktime, CLOCK)?;
    let mut losses = Vec::new();
    let tracks: Vec<Option<usize>> = probe
        .streams
        .iter()
        .map(|s| match &s.kind {
            Kind::Sound(f) => Some(b.add_sound_track(super::compressed_sound(f, quicktime), CLOCK)),
            Kind::DiscPcm(p) => Some(b.add_sound_track(SoundKind::Pcm(*p), CLOCK)),
            Kind::Other { what, sound: true } => {
                losses.push(super::left_out(what));
                None
            }
            _ => None,
        })
        .collect();
    let progress = &mut *job.progress;
    let (video, health) = read(
        src,
        &probe,
        &tracks,
        &mut b,
        &mut |done, total| progress("reading", done, total),
        job.cancel,
    )?;
    let track = super::picture_track(&video, quicktime)?;
    let mut built = super::finish(&mut b, &track, out, job)?;
    built.losses.extend(losses);
    if health.start_bytes > 0 {
        built.losses.insert(
            0,
            super::lost_start(health.start_bytes, src.size(), &mut built.expected_seconds),
        );
    }
    built.notes.extend(probe.notes.iter().cloned());
    if !probe.has_map {
        built.notes.push(
            "The file's list of streams is missing. FootageFix told picture and sound apart by \
             their content; this is a guess."
                .into(),
        );
    }
    if health.sizes_mixed {
        built
            .notes
            .push("The file mixes 188-byte and 192-byte packets; all of them were read.".into());
    }
    Ok(Rebuilt {
        built,
        quicktime,
        unread_bytes: health.hole_bytes,
    })
}

impl Reader {
    /// Hands on what is finished. PCM waits for the end of its PES packet.
    fn drain_ready(&mut self, out: &mut Builder) -> Result<()> {
        match self.kind {
            Work::Pcm { .. } => Ok(()),
            _ => self.drain(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pid: u16, counter: u8, fill: u8) -> Vec<u8> {
        let mut p = vec![SYNC, (pid >> 8) as u8, pid as u8, 0x10 | (counter & 15)];
        p.resize(PACKET, fill);
        p
    }

    fn walk(data: &[u8]) -> Vec<(u64, u64)> {
        let data = data.to_vec();
        let mut p = Packets::new(&data, 0);
        let mut out = Vec::new();
        while let Some(i) = p.next().unwrap() {
            out.push(match i {
                Item::Packet { at, .. } => (at, 0),
                Item::Hole { bytes } => (p.pos - bytes, bytes),
            });
        }
        out
    }

    #[test]
    fn packets_are_found_again_when_their_size_changes() {
        let mut d = Vec::new();
        for i in 0..10 {
            d.extend([1, 2, 3, i]);
            d.extend(packet(100, i, i));
        }
        let change = d.len() as u64;
        for i in 10..20 {
            d.extend(packet(100, i, i));
        }
        let w = walk(&d);
        assert_eq!(w.len(), 20, "{w:?}");
        assert!(w.iter().all(|x| x.1 == 0));
        assert_eq!(w[10].0, change);
    }

    #[test]
    fn a_sync_byte_inside_a_packet_does_not_hide_a_new_size() {
        for (from, to) in [(4, 0), (0, 4)] {
            let mut d = Vec::new();
            let mut starts = Vec::new();
            for i in 0..20u8 {
                starts.push((d.len() as u64, 0));
                let lead = if i < 10 { from } else { to };
                // Where the old size expects the next sync byte, there is one by chance.
                d.extend(vec![if i == 10 { SYNC } else { 0 }; lead]);
                let mut p = packet(100, i, i);
                if i == 10 {
                    p[4] = SYNC;
                }
                d.extend(p);
            }
            assert_eq!(walk(&d), starts, "{from} to {to}");
        }
    }

    #[test]
    fn a_short_packet_and_a_zeroed_block_are_holes() {
        let mut d = Vec::new();
        for i in 0..30u8 {
            let mut p = packet(100, i, i);
            if i == 10 {
                p.truncate(150);
            }
            if (20..23).contains(&i) {
                p.fill(0);
            }
            d.extend(p);
        }
        let w = walk(&d);
        let holes: Vec<u64> = w.iter().filter(|x| x.1 > 0).map(|x| x.1).collect();
        // The packet before the zeros is not trusted either.
        assert_eq!(holes, [150, 4 * 188]);
        assert_eq!(w.iter().filter(|x| x.1 == 0).count(), 25);
    }

    #[test]
    fn a_cut_end_is_a_hole() {
        let mut d = Vec::new();
        for i in 0..10 {
            d.extend(packet(100, i, i));
        }
        d.truncate(9 * 188 + 77);
        assert_eq!(walk(&d).last(), Some(&(9 * 188, 77)));
    }

    #[test]
    fn time_stamps_need_their_marker_bits() {
        // 0x1_2345_6789 with prefix 2.
        let v: i64 = 0x1_2345_6789;
        let b = [
            0x21 | ((v >> 29) & 0x0e) as u8,
            (v >> 22) as u8,
            ((v >> 14) & 0xfe) as u8 | 1,
            (v >> 7) as u8,
            ((v << 1) & 0xfe) as u8 | 1,
        ];
        assert_eq!(stamp(&b, 2), Some(v));
        assert_eq!(stamp(&b, 3), None);
        let mut bad = b;
        bad[4] &= 0xfe;
        assert_eq!(stamp(&bad, 2), None);
    }
}
