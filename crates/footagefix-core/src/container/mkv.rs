//! Matroska and WebM recordings: OBS, screen recorders, browsers.
//!
//! A Matroska file (RFC 9559) is a tree of EBML elements: an id, a length, a value. The start
//! holds the tracks with their decoder settings. Then come *clusters*, each with a time and a
//! row of *blocks*: one picture or a few sound frames, with the time relative to the cluster.
//! The seek table (*cues*) and the length of the recording are written when it stops. A program
//! that crashes leaves both out, and the last block is cut.
//!
//! The clusters are read as one flat row of elements, so a length that is unknown or wrong does
//! no harm. After damage the reader searches for the next cluster, or for a row of blocks that
//! fit together.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::diagnose::VideoFacts;
use crate::error::{Error, Result};
use crate::read_at::ReadAt;

use super::build::{Builder, Clock, PictureTrack, SoundKind};
use super::codecs::{self, Sound, Video};
use super::lost;
use super::video::Picture;
use super::{Facts, Job, Problem, Rebuilt};

const EBML: u32 = 0x1a45_dfa3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114d_9b74;
const INFO: u32 = 0x1549_a966;
const TRACKS: u32 = 0x1654_ae6b;
const CLUSTER: u32 = 0x1f43_b675;
const CUES: u32 = 0x1c53_bb6b;
const TAGS: u32 = 0x1254_c367;
const CHAPTERS: u32 = 0x1043_a770;
const ATTACHMENTS: u32 = 0x1941_a469;
const TIME: u32 = 0xe7;
const SIMPLE_BLOCK: u32 = 0xa3;
const BLOCK_GROUP: u32 = 0xa0;
const BLOCK: u32 = 0xa1;
const VOID: u32 = 0xec;
const CRC: u32 = 0xbf;
/// Small elements of a cluster: position, previous size, silent tracks.
const CLUSTER_SMALL: [u32; 3] = [0xa7, 0xab, 0x5854];

const READ: usize = 1 << 20;
/// Largest block: an uncompressed 8K picture fits.
const MAX_BLOCK: u64 = 256 << 20;
/// Bytes at the start in which the tracks are looked for.
const PROBE: u64 = 64 << 20;
/// Elements in a group of blocks that are looked at. Programs write a handful.
const MOST_IN_GROUP: usize = 64;

// ---------------------------------------------------------------------------------------------
// Elements
// ---------------------------------------------------------------------------------------------

/// Reads small pieces of a file through one buffer.
pub(super) struct Window<'a> {
    src: &'a (dyn ReadAt + Sync),
    pub(super) size: u64,
    base: u64,
    buf: Vec<u8>,
}

impl<'a> Window<'a> {
    pub(super) fn new(src: &'a (dyn ReadAt + Sync)) -> Self {
        Window {
            src,
            size: src.size(),
            base: 0,
            buf: Vec::new(),
        }
    }

    /// Up to `n` bytes at `at`, fewer only at the end of the file.
    pub(super) fn get(&mut self, at: u64, n: usize) -> io::Result<&[u8]> {
        let end = (at + n as u64).min(self.size);
        if at >= end {
            return Ok(&[]);
        }
        if at < self.base || end > self.base + self.buf.len() as u64 {
            // Little for a jump, more when reading on.
            let near = at >= self.base && at <= self.base + self.buf.len() as u64;
            let want = if near { READ } else { 4096 }.max(n);
            let to = (at + want as u64).min(self.size);
            self.buf.resize((to - at) as usize, 0);
            self.base = at;
            self.src.read_exact_at(&mut self.buf, at)?;
        }
        let i = (at - self.base) as usize;
        Ok(&self.buf[i..i + (end - at) as usize])
    }
}

/// An id: `(id, bytes)`.
fn id(b: &[u8]) -> Option<(u32, usize)> {
    let n = b.first()?.leading_zeros() as usize + 1;
    if n > 4 {
        return None;
    }
    let v = b.get(..n)?;
    Some((v.iter().fold(0, |a, &x| a << 8 | x as u32), n))
}

/// A length or track number: `(value, bytes)`. `None` in the value: not known.
fn vint(b: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *b.first()?;
    let n = first.leading_zeros() as usize + 1;
    if n > 8 {
        return None;
    }
    let v = b.get(..n)?;
    let mask = (1u64 << (7 * n)) - 1;
    let x = v.iter().fold(0u64, |a, &x| a << 8 | x as u64) & mask;
    Some(((x != mask).then_some(x), n))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Element {
    id: u32,
    at: u64,
    data: u64,
    /// `None`: not known (a live recording).
    len: Option<u64>,
}

impl Element {
    fn end(&self) -> u64 {
        self.data.saturating_add(self.len.unwrap_or(0))
    }

    /// Elements whose children are read as if they stood beside them.
    fn open(&self) -> bool {
        matches!(self.id, SEGMENT | CLUSTER)
    }
}

fn number(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |a, &x| a << 8 | x as u64)
}

fn float(b: &[u8]) -> Option<f64> {
    match b.len() {
        4 => Some(f32::from_be_bytes(b.try_into().ok()?) as f64),
        8 => Some(f64::from_be_bytes(b.try_into().ok()?)),
        _ => None,
    }
}

/// The children of an element that was read whole.
fn children(b: &[u8]) -> Vec<(u32, &[u8])> {
    let mut v = Vec::new();
    let mut i = 0;
    while let Some((id, n)) = b.get(i..).and_then(id) {
        let Some((Some(len), m)) = b.get(i + n..).and_then(vint) else {
            break;
        };
        let from = i + n + m;
        let Some(d) = b.get(from..from.saturating_add(len as usize)) else {
            break;
        };
        v.push((id, d));
        i = from + d.len();
    }
    v
}

/// What a block's header says.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Block {
    track: u64,
    /// Time relative to the cluster.
    time: i16,
    flags: u8,
    /// Where its data starts.
    data: u64,
    end: u64,
    /// The next element starts where it ends.
    whole: bool,
    /// Decoding can start at it.
    key: bool,
    at: u64,
}

enum Step {
    /// A cluster starts here.
    Cluster {
        end: Option<u64>,
    },
    Time(u64),
    Block(Block),
    /// Any other element of the file's top level.
    Other(Element),
    Hole {
        at: u64,
        bytes: u64,
    },
}

/// Walks the elements of a file as one flat row.
struct Elements<'a> {
    w: Window<'a>,
    pos: u64,
    /// The numbers of the tracks, once known.
    tracks: Vec<u64>,
    /// The file ends inside an element.
    cut: bool,
    /// The end of the cluster, when it says so.
    cluster_end: Option<u64>,
    /// Bytes that may still be searched for a place where the row goes on.
    left: u64,
}

impl<'a> Elements<'a> {
    fn new(src: &'a (dyn ReadAt + Sync), tracks: Vec<u64>) -> Self {
        Elements {
            w: Window::new(src),
            pos: 0,
            tracks,
            cut: false,
            cluster_end: None,
            left: u64::MAX,
        }
    }

    /// For data that may be anything: the search ends after [`SEARCHED`] bytes.
    fn careful(src: &'a (dyn ReadAt + Sync)) -> Self {
        Elements {
            left: SEARCHED,
            ..Elements::new(src, Vec::new())
        }
    }

    /// The element at `at`, when an element that belongs here can start there.
    fn element(&mut self, at: u64) -> io::Result<Option<Element>> {
        let size = self.w.size;
        let b = self.w.get(at, 16)?;
        let Some((id, n)) = id(b) else {
            return Ok(None);
        };
        let Some((len, m)) = b.get(n..).and_then(vint) else {
            return Ok(None);
        };
        let e = Element {
            id,
            at,
            data: at + (n + m) as u64,
            len,
        };
        let known = match id {
            SEGMENT | CLUSTER => true,
            EBML => len.is_some_and(|l| l < 4096),
            TIME => len.is_some_and(|l| (1..=8).contains(&l)),
            SIMPLE_BLOCK | BLOCK_GROUP => {
                len.is_some_and(|l| (4..MAX_BLOCK).contains(&l)) && self.header(&e)?.is_some()
            }
            CRC => len == Some(4),
            VOID => len.is_some(),
            SEEK_HEAD | INFO | TRACKS | CUES | TAGS | CHAPTERS | ATTACHMENTS => {
                len.is_some_and(|l| l < size.max(1 << 20))
            }
            x => CLUSTER_SMALL.contains(&x) && len.is_some_and(|l| l < 4096),
        };
        Ok(known.then_some(e))
    }

    /// The header of a simple block, or of the block in a group.
    fn header(&mut self, e: &Element) -> io::Result<Option<Block>> {
        let (mut from, mut end) = (e.data, e.end());
        let mut key = None;
        if e.id == BLOCK_GROUP {
            // The block and, when it needs other pictures, references to them.
            let mut block = None;
            let mut at = e.data;
            let mut reference = false;
            for _ in 0..MOST_IN_GROUP {
                if at >= e.end() {
                    break;
                }
                let b = self.w.get(at, 16)?;
                let Some((id, n)) = id(b) else { break };
                let Some((Some(len), m)) = b.get(n..).and_then(vint) else {
                    break;
                };
                let data = at + (n + m) as u64;
                match id {
                    BLOCK => block = Some((data, data.saturating_add(len))),
                    0xfb => reference = true,
                    _ => {}
                }
                at = data.saturating_add(len);
            }
            let Some(b) = block else { return Ok(None) };
            (from, end) = b;
            key = Some(!reference);
        }
        let b = self.w.get(from, 16)?;
        let Some((Some(track), n)) = vint(b) else {
            return Ok(None);
        };
        let Some(h) = b.get(n..n + 3) else {
            return Ok(None);
        };
        let flags = h[2];
        // Three bits are reserved.
        if flags & 0x70 != 0 || !self.tracks.is_empty() && !self.tracks.contains(&track) {
            return Ok(None);
        }
        let time = i16::from_be_bytes([h[0], h[1]]);
        let data = from + n as u64 + 3;
        // Shorter than its own header.
        if data > end {
            return Ok(None);
        }
        Ok(Some(Block {
            track,
            time,
            flags,
            data,
            end,
            whole: true,
            key: key.unwrap_or(flags & 0x80 != 0),
            at: e.at,
        }))
    }

    /// Follows up to `n` elements in a row from `at`: how many there are, and whether the last
    /// one reaches past the end of the file. `None` when one of them does not belong here.
    fn row(&mut self, mut at: u64, n: usize) -> io::Result<Option<(usize, bool)>> {
        for k in 0..n {
            if at >= self.w.size {
                return Ok(Some((k, at > self.w.size)));
            }
            let Some(e) = self.element(at)? else {
                return Ok(None);
            };
            at = if e.open() { e.data } else { e.end() };
        }
        Ok(Some((n, false)))
    }

    /// Whether the row of elements at `at` has blocks with something in them, not only fillers.
    fn holds_blocks(&mut self, mut at: u64) -> io::Result<bool> {
        let mut n = 0;
        for _ in 0..PROOF {
            let Some(e) = self.element(at)? else { break };
            if matches!(e.id, SIMPLE_BLOCK | BLOCK_GROUP) {
                n += self.header(&e)?.is_some_and(|b| b.end > b.data) as usize;
            }
            at = if e.open() { e.data } else { e.end() };
        }
        Ok(n >= PROOF_BLOCKS)
    }

    /// Whether the file goes on at `at`. The ids of the small elements are single bytes that
    /// also stand in any data by chance, so what comes after them must fit too.
    fn goes_on(&mut self, at: u64) -> io::Result<bool> {
        Ok(match self.element(at)? {
            None => false,
            Some(e) if e.id > 0xffff || matches!(e.id, SIMPLE_BLOCK | BLOCK_GROUP) => true,
            Some(_) => self.row(at, 3)?.is_some_and(|r| !r.1),
        })
    }

    /// The next place in `from..to` where the row goes on.
    fn search(&mut self, from: u64, to: u64) -> io::Result<Option<u64>> {
        let mut at = from;
        // The last block of a cut-off file reaches past its end, and so does a chance hit with
        // an absurd length. Such a row counts only when there is no better one.
        let mut last: Option<(usize, u64)> = None;
        while at < to && self.left > 0 {
            let b = self.w.get(at, READ.min((to - at) as usize))?.to_vec();
            self.left = self.left.saturating_sub(b.len() as u64);
            for (i, w) in b.iter().enumerate() {
                let p = at + i as u64;
                let hit = match w {
                    0x1f => b
                        .get(i..i + 4)
                        .is_none_or(|x| x == [0x1f, 0x43, 0xb6, 0x75]),
                    // A length of more than 5 bytes is never written for one block.
                    0xa3 | 0xa0 => b.get(i + 1).is_none_or(|&x| x >= 0x08),
                    _ => false,
                };
                if !hit {
                    continue;
                }
                match self.row(p, 4)? {
                    Some((_, false)) => return Ok(Some(p)),
                    Some((n, true)) if last.is_none_or(|l| n > l.0) => last = Some((n, p)),
                    _ => {}
                }
            }
            at += b.len() as u64;
        }
        Ok(last.map(|l| l.1))
    }

    fn next(&mut self) -> io::Result<Option<Step>> {
        let size = self.w.size;
        if self.pos >= size {
            return Ok(None);
        }
        let at = self.pos;
        let Some(e) = self.element(at)? else {
            // A few bytes at the very end are a cut element.
            self.pos = self.search(at + 1, size)?.unwrap_or(size);
            return Ok(Some(Step::Hole {
                at,
                bytes: self.pos - at,
            }));
        };
        if e.open() {
            self.pos = e.data;
            self.cluster_end = e.len.map(|_| e.end());
            return Ok(Some(match e.id {
                CLUSTER => Step::Cluster {
                    end: e.len.map(|_| e.end()),
                },
                _ => Step::Other(e),
            }));
        }
        let end = e.end();
        let mut whole = true;
        self.pos = end;
        if end > size {
            whole = false;
            self.cut = true;
            self.pos = size;
        }
        // Damage inside this element, or bytes missing in it: the next one is not where it
        // should be.
        if end < size && !self.goes_on(end)? || end > size {
            whole = false;
            if let Some(p) = self.search(e.data, end.min(size))? {
                self.pos = p;
                self.cut = false;
            } else if self.cluster_end == Some(end) && end < size {
                // The last block of its cluster, and only the seek table after it is damaged.
                whole = self.search(end, size)?.is_none();
            }
        }
        Ok(Some(match e.id {
            TIME => {
                let b = self.w.get(e.data, (end - e.data) as usize)?;
                Step::Time(number(b))
            }
            SIMPLE_BLOCK | BLOCK_GROUP => match self.header(&e)? {
                Some(mut b) => {
                    b.whole = whole;
                    b.end = b.end.min(self.pos.max(b.data)).min(size);
                    Step::Block(b)
                }
                None => Step::Hole {
                    at,
                    bytes: self.pos - at,
                },
            },
            _ => Step::Other(e),
        }))
    }
}

// ---------------------------------------------------------------------------------------------
// Tracks
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Track {
    number: u64,
    /// 1 picture, 2 sound.
    kind: u8,
    codec: String,
    private: Vec<u8>,
    size: (u32, u32),
    shown: (u32, u32),
    rate: f64,
    channels: u32,
    bits: u32,
    /// Nanoseconds.
    duration: u64,
    delay: u64,
    /// Bytes that were taken off the front of every block.
    stripped: Vec<u8>,
    /// The blocks are compressed.
    packed: bool,
}

fn track(b: &[u8]) -> Track {
    let mut t = Track {
        rate: 8000.0,
        channels: 1,
        ..Track::default()
    };
    for (id, d) in children(b) {
        match id {
            0xd7 => t.number = number(d),
            0x83 => t.kind = number(d) as u8,
            0x86 => {
                t.codec = String::from_utf8_lossy(d)
                    .trim_end_matches('\0')
                    .to_string()
            }
            0x63a2 => t.private = d.to_vec(),
            0x23_e383 => t.duration = number(d),
            0x56aa => t.delay = number(d),
            0xe0 => {
                for (id, d) in children(d) {
                    let n = number(d) as u32;
                    match id {
                        0xb0 => t.size.0 = n,
                        0xba => t.size.1 = n,
                        0x54b0 => t.shown.0 = n,
                        0x54ba => t.shown.1 = n,
                        _ => {}
                    }
                }
            }
            0xe1 => {
                for (id, d) in children(d) {
                    match id {
                        0xb5 => t.rate = float(d).unwrap_or(t.rate),
                        0x9f => t.channels = number(d) as u32,
                        0x6264 => t.bits = number(d) as u32,
                        _ => {}
                    }
                }
            }
            // Content encodings.
            0x6d80 => {
                for (_, e) in children(d).into_iter().filter(|c| c.0 == 0x6240) {
                    for (id, d) in children(e) {
                        let c = children(d);
                        let get = |want| c.iter().find(|x| x.0 == want).map(|x| x.1);
                        match id {
                            // Compression: 3 is "header stripping", the default is zlib.
                            0x5034 if get(0x4254).map(number) == Some(3) => {
                                t.stripped = get(0x4255).unwrap_or_default().to_vec();
                            }
                            0x5034 | 0x5035 => t.packed = true,
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    t
}

struct Stream {
    number: u64,
    track: Track,
    kind: Kind,
}

enum Kind {
    Video(Video),
    Sound(Sound),
    Other(String),
}

struct Probe {
    streams: Vec<Stream>,
    /// Nanoseconds per time tick.
    scale: u64,
    duration: Option<f64>,
    /// The seek head names a seek table.
    promises_cues: bool,
    /// The segment's end, when its length is known.
    end: Option<u64>,
    /// The first bytes are not the ones a Matroska file starts with.
    bad_start: u64,
    /// The description of the tracks is gone. The tracks come from a healthy file and from the
    /// blocks themselves.
    lost: bool,
}

impl Probe {
    fn picture(&self) -> Option<&Stream> {
        self.streams
            .iter()
            .find(|s| matches!(s.kind, Kind::Video(_)))
    }

    fn numbers(&self) -> Vec<u64> {
        self.streams.iter().map(|s| s.number).collect()
    }

    fn quicktime(&self) -> bool {
        self.picture().is_some_and(|s| match &s.kind {
            Kind::Video(v) => v.quicktime(),
            _ => false,
        }) || self
            .streams
            .iter()
            .any(|s| matches!(&s.kind, Kind::Sound(a) if a.is_pcm()))
    }
}

/// Finds the description at the start of the file. A damaged start may hide the first elements,
/// so the description is searched for by its id. When it is gone, `clip` (a healthy file from the
/// same program) says what the blocks do not.
fn probe(src: &(dyn ReadAt + Sync), clip: Option<&(dyn ReadAt + Sync)>) -> io::Result<Probe> {
    let mut p = Probe {
        streams: Vec::new(),
        scale: 1_000_000,
        duration: None,
        promises_cues: false,
        end: None,
        bad_start: 0,
        lost: false,
    };
    let mut tracks: Vec<Track> = Vec::new();
    let mut e = Elements::new(src, Vec::new());
    let size = e.w.size;
    let mut at = 0;
    let mut clusters = 0;
    // Names of elements by chance can claim the same bytes again and again.
    let mut room = DESCRIPTIONS;
    while at < size.min(PROBE) && clusters < 1 && room > 0 {
        let Some(x) = e.element(at)? else {
            // Search for the info or the tracks.
            let head = e.w.get(at, 4 << 20)?;
            let next = (1..head.len().saturating_sub(8)).find(|&i| {
                let h = &head[i..];
                let known = h.starts_with(&TRACKS.to_be_bytes())
                    || h.starts_with(&INFO.to_be_bytes())
                    || h.starts_with(&CLUSTER.to_be_bytes());
                known && vint(&h[4..]).is_some_and(|(n, _)| n.is_none_or(|n| n < size))
            });
            let Some(i) = next else { break };
            if tracks.is_empty() {
                p.bad_start += i as u64;
            }
            at += i as u64;
            continue;
        };
        at = if x.open() { x.data } else { x.end() };
        match x.id {
            SEGMENT => p.end = x.len.map(|_| x.end()),
            CLUSTER => clusters += 1,
            INFO | TRACKS | SEEK_HEAD if x.len.is_some_and(|l| l < 16 << 20) => {
                room = room.saturating_sub(x.len.unwrap_or(0));
                let b = e.w.get(x.data, x.len.unwrap_or(0) as usize)?.to_vec();
                match x.id {
                    INFO => {
                        let parts = children(&b);
                        // The table of contents names the element too. What follows there is not
                        // a scale, a length or the name of a program.
                        let known = [0x2a_d7b1, 0x4489, 0x4d80, 0x5741];
                        if !parts.iter().any(|(id, _)| known.contains(id)) {
                            at = x.at + 1;
                            continue;
                        }
                        for (id, d) in parts {
                            match id {
                                0x2a_d7b1 => p.scale = number(d).clamp(1, 1_000_000_000),
                                0x4489 => p.duration = float(d).filter(|&d| d > 0.0),
                                _ => {}
                            }
                        }
                    }
                    TRACKS => {
                        let found: Vec<Track> = children(&b)
                            .into_iter()
                            .filter(|c| c.0 == 0xae)
                            .map(|c| track(c.1))
                            .filter(|t| t.number > 0 && !t.codec.is_empty())
                            .collect();
                        if found.is_empty() {
                            // The table of contents names the element too.
                            at = x.at + 1;
                            continue;
                        }
                        tracks = found;
                    }
                    _ => {
                        p.promises_cues |= children(&b).iter().any(|c| {
                            children(c.1)
                                .iter()
                                .any(|s| s.0 == 0x53ab && number(s.1) == CUES as u64)
                        });
                    }
                }
            }
            _ => {}
        }
    }
    // What the blocks of a track start with, when the description is gone.
    let mut samples: Vec<(u64, Vec<u8>)> = Vec::new();
    if tracks.is_empty() {
        if let Some(first) = first_cluster(src)? {
            let clip = match clip {
                Some(c) => Some(probe(c, None)?).filter(|c| !c.lost),
                None => None,
            };
            p.lost = true;
            p.bad_start = first;
            p.scale = clip.as_ref().map_or(p.scale, |c| c.scale);
            for (t, sample) in lost_tracks(src, first, clip.as_ref())? {
                samples.push((t.number, sample));
                tracks.push(t);
            }
        }
    }
    // Some formats are only known from the data.
    let mut first = samples;
    let sampled: Vec<u64> = tracks
        .iter()
        .filter(|t| matches!(t.kind, 1 | 2))
        .map(|t| t.number)
        .collect();
    let mut e = Elements::new(src, tracks.iter().map(|t| t.number).collect());
    e.pos = at.min(size);
    let mut blocks = 0;
    while !p.lost
        && blocks < 400
        && first.iter().filter(|f| f.1.len() > 8000).count() < sampled.len()
    {
        match e.next()? {
            None => break,
            Some(Step::Block(b)) if b.whole => {
                blocks += 1;
                if !sampled.contains(&b.track) {
                    continue;
                }
                let have = match first.iter().position(|f| f.0 == b.track) {
                    Some(i) => i,
                    // A picture where decoding can start says the most.
                    None if b.key => {
                        first.push((b.track, Vec::new()));
                        first.len() - 1
                    }
                    None => continue,
                };
                if first[have].1.len() < 8000 {
                    let n = (b.end - b.data).min(4 << 20) as usize;
                    let v = e.w.get(b.data, n)?.to_vec();
                    first[have].1.extend(v);
                }
            }
            _ => {}
        }
    }
    for t in tracks {
        if !matches!(t.kind, 1 | 2) {
            continue;
        }
        let mut sample = t.stripped.clone();
        if let Some(f) = first.iter().find(|f| f.0 == t.number) {
            sample.extend_from_slice(&f.1);
        }
        let d = codecs::Described {
            codec: &t.codec,
            private: &t.private,
            size: t.size,
            rate: t.rate as u32,
            channels: t.channels as u16,
            bits: t.bits as u16,
            sample: &sample,
        };
        let kind = if t.packed {
            Kind::Other(format!("compressed {} stream", t.codec))
        } else if t.kind == 1 {
            match codecs::matroska_video(&d) {
                Some(v) => Kind::Video(v),
                None if p.lost => Kind::Other(format!("{} video", codec_name(&t.codec))),
                None => Kind::Other(format!("video in the format {}", t.codec)),
            }
        } else {
            match codecs::matroska_sound(&d) {
                None if sample.is_empty() => continue,
                Some(s) => Kind::Sound(s),
                None if t.codec == UNKNOWN => Kind::Other(lost::UNNAMED.into()),
                None => Kind::Other(format!("sound in the format {}", t.codec)),
            }
        };
        p.streams.push(Stream {
            number: t.number,
            track: t,
            kind,
        });
    }
    Ok(p)
}

/// "H.264" for "V_MPEG4/ISO/AVC".
fn codec_name(id: &str) -> &str {
    match id {
        "V_MPEG4/ISO/AVC" => "H.264",
        "V_MPEGH/ISO/HEVC" => "HEVC",
        _ => id.trim_start_matches("V_"),
    }
}

/// How far the first cluster is looked for behind a lost start.
const FIRST_CLUSTER: u64 = 64 << 20;
/// Elements in a row that prove a cluster, and the blocks with data among them.
const PROOF: usize = 12;
const PROOF_BLOCKS: usize = 2;
/// Places with the id of a cluster that are looked at, at most.
const MOST_CLUSTERS: usize = 20_000;
/// Limits for data that may be anything: bytes searched, and bytes of descriptions read.
const SEARCHED: u64 = 1 << 30;
const DESCRIPTIONS: u64 = 128 << 20;

/// The first cluster of a file without a description. The letters of its id also occur by chance, so
/// a row of elements must follow, or a few up to the end of the file.
fn first_cluster(src: &(dyn ReadAt + Sync)) -> io::Result<Option<u64>> {
    let mut e = Elements::careful(src);
    let size = e.w.size;
    let mut at = crate::diagnose::head_zeros_of(src);
    let mut tried = 0;
    let to = at.saturating_add(FIRST_CLUSTER).min(size);
    while at < to {
        let b = e.w.get(at, READ + 3)?.to_vec();
        for i in memchr::memmem::find_iter(&b, &CLUSTER.to_be_bytes()) {
            let p = at + i as u64;
            tried += 1;
            if tried > MOST_CLUSTERS {
                return Ok(None);
            }
            let Some(c) = e.element(p)? else { continue };
            // Its time comes first, or a checksum and then its time.
            let mut inner = e.element(c.data)?;
            if let Some(x) = inner.filter(|x| x.id != TIME && !x.open()) {
                inner = e.element(x.end())?;
            }
            if inner.is_none_or(|x| x.id != TIME) {
                continue;
            }
            if e.row(p, PROOF)?.is_some_and(|(n, _)| n >= 4) && e.holds_blocks(p)? {
                return Ok(Some(p));
            }
        }
        if b.len() < READ {
            break;
        }
        at += READ as u64;
    }
    Ok(None)
}

/// What the blocks of one track look like.
#[derive(Default)]
struct Seen {
    number: u64,
    /// A picture where decoding can start: one that says how, when there is one.
    picture: Vec<u8>,
    says_how: bool,
    /// `picture` has the form of H.264 or HEVC.
    in_units: bool,
    /// Blocks looked at for `picture`, and those that say how. Sound looks like a picture now and then.
    keys: usize,
    hows: usize,
    /// The first frames: sound, or whatever is in the blocks. And their bytes.
    frames: Vec<Vec<u8>>,
    kept: usize,
    /// Time of the first and the last block, and the frames before the last block.
    first: Option<i64>,
    last: i64,
    before: usize,
    count: usize,
}

impl Seen {
    /// Its keyframes look like pictures so far.
    fn is_picture(&self) -> bool {
        self.keys > 0 && (self.says_how && self.hows * 2 >= self.keys || self.in_units)
    }

    /// H.264 or HEVC whose settings are not in the stream.
    fn units(&self) -> Option<super::video::Codec> {
        if !self.picture.is_empty() {
            return lost::unit_codec(&self.picture);
        }
        // No keyframe was found; other pictures have the same form.
        let some: Vec<_> = (self.frames.iter().take(8))
            .map(|f| lost::unit_codec(f))
            .collect();
        let first = (*some.first()?)?;
        (some.len() >= 4 && some.iter().all(|c| *c == Some(first))).then_some(first)
    }
}

/// Blocks looked at to tell the tracks apart, and frames kept of each.
const LOOKED_AT: usize = 4000;
const KEPT_FRAMES: usize = 200;
/// The same while no picture track is known: a keyframe can be many seconds away.
const FAR_BLOCKS: usize = 60_000;
const FAR: u64 = 1 << 30;
/// Bytes of pictures kept in all, of frames kept of a track, and of a sample that says what the format
/// is.
const KEPT_BYTES: usize = 128 << 20;
const KEPT_OF_TRACK: usize = 4 << 20;
/// Largest frame kept to tell what a track is. Packets of sound are far smaller.
const KEPT_FRAME: usize = 1 << 20;
const SAMPLE: usize = 64 << 10;
/// Most tracks.
const MOST_TRACKS: usize = 64;

/// The tracks of a file whose description is gone, each with a sample of its data: those of a healthy
/// file from the same program, as far as the blocks agree with them, and else what the blocks say.
fn lost_tracks(
    src: &(dyn ReadAt + Sync),
    from: u64,
    clip: Option<&Probe>,
) -> io::Result<Vec<(Track, Vec<u8>)>> {
    let mut seen: Vec<Seen> = Vec::new();
    let mut e = Elements::careful(src);
    e.pos = from;
    let mut cluster = None;
    let mut blocks = 0;
    let mut room = KEPT_BYTES;
    // One of the tracks is a picture.
    let mut known = false;
    while (blocks < LOOKED_AT && e.pos < from.saturating_add(FIRST_CLUSTER))
        || (!known && blocks < FAR_BLOCKS && e.pos < from.saturating_add(FAR))
    {
        let Some(step) = e.next()? else { break };
        match step {
            Step::Cluster { .. } => cluster = None,
            Step::Time(t) => cluster = Some(t.min(1 << 50) as i64),
            Step::Block(b) if b.whole => {
                blocks += 1;
                let i = match seen.iter().position(|s| s.number == b.track) {
                    Some(i) => i,
                    None if seen.len() == MOST_TRACKS => continue,
                    None => {
                        seen.push(Seen {
                            number: b.track,
                            ..Seen::default()
                        });
                        seen.len() - 1
                    }
                };
                let s = &mut seen[i];
                let for_picture = b.key && s.keys < KEPT_FRAMES;
                let keep = s.frames.len() < KEPT_FRAMES && s.kept < KEPT_OF_TRACK;
                // The sizes of the frames stand at the start.
                let n = if for_picture || keep {
                    16 << 20
                } else {
                    SAMPLE
                };
                let v = e.w.get(b.data, (b.end - b.data).min(n as u64) as usize)?;
                if for_picture {
                    let how = lost::picture(v).is_some();
                    s.keys += 1;
                    s.hows += how as usize;
                    if (how && !s.says_how || s.picture.is_empty()) && v.len() <= room {
                        room -= v.len();
                        s.picture = v.to_vec();
                        s.says_how = how;
                        s.in_units = lost::unit_codec(v).is_some();
                    }
                }
                let frames = match (b.flags >> 1) & 3 {
                    0 => 1,
                    _ => v.first().map_or(0, |&n| n as usize + 1),
                };
                if let Some(t) = cluster.map(|c| c + b.time as i64) {
                    s.first.get_or_insert(t);
                    s.last = t;
                    s.before = s.count;
                }
                s.count += frames;
                if keep {
                    for (a, n) in laces(b.flags, v) {
                        if s.kept < KEPT_OF_TRACK && s.frames.len() < KEPT_FRAMES {
                            s.kept += n;
                            if n <= KEPT_FRAME {
                                s.frames.push(v[a..a + n].to_vec());
                            }
                        }
                    }
                }
                if for_picture {
                    known = seen.iter().any(Seen::is_picture);
                }
            }
            _ => {}
        }
    }
    let scale = clip.map_or(1_000_000, |c| c.scale) as f64 / 1e9;
    Ok(seen
        .into_iter()
        // A track number by chance.
        .filter(|s| s.count * 200 >= blocks || s.count > 20)
        .map(|s| {
            let known = clip
                .into_iter()
                .flat_map(|c| &c.streams)
                .map(|x| &x.track)
                .find(|t| t.number == s.number);
            let t = describe(&s, known, scale);
            let sample = if t.kind == 1 {
                s.picture
            } else {
                let mut b = Vec::new();
                for f in s.frames {
                    if b.len() >= SAMPLE {
                        break;
                    }
                    b.extend(f);
                }
                b
            };
            (t, sample)
        })
        .collect())
}

fn describe(s: &Seen, known: Option<&Track>, scale: f64) -> Track {
    let mut t = Track {
        number: s.number,
        rate: 8000.0,
        channels: 1,
        ..Track::default()
    };
    let step = (s.last - s.first.unwrap_or(s.last)) as f64 * scale / s.before.max(1) as f64;
    let frames: Vec<&[u8]> = s.frames.iter().map(|f| &f[..]).collect();
    let picture = lost::picture(&s.picture).filter(|_| s.hows * 2 >= s.keys);
    let units = s.units();
    let sound = (picture.is_none() && units.is_none())
        .then(|| lost::sound(&frames, step))
        .flatten();
    if let Some(k) = known {
        let whole = |b: &[u8]| [&k.stripped[..], b].concat();
        let family = |c: &str| c.split(['/', ' ']).next().unwrap_or("").to_string();
        let fits = match k.kind {
            1 => {
                let some = match &s.picture[..] {
                    [] => frames.first().copied().unwrap_or_default(),
                    p => p,
                };
                sound.is_none() && lost::same_kind(&whole(some), &k.codec, &k.private)
            }
            _ => {
                picture.is_none()
                    && sound
                        .as_ref()
                        .is_none_or(|x| family(x.id) == family(&k.codec))
            }
        };
        if fits {
            return k.clone();
        }
    }
    if let Some(p) = picture {
        t.kind = 1;
        t.codec = p.id.into();
        t.private = p.private;
    } else if let Some(x) = sound {
        t.kind = 2;
        t.codec = x.id.into();
        t.private = x.private;
        t.rate = x.rate as f64;
        t.channels = x.channels as u32;
        t.bits = x.bits as u32;
    } else {
        // The settings stood only in the description.
        t.kind = if units.is_some() { 1 } else { 2 };
        t.codec = match units {
            Some(super::video::Codec::Hevc) => "V_MPEGH/ISO/HEVC",
            Some(_) => "V_MPEG4/ISO/AVC",
            None => UNKNOWN,
        }
        .into();
    }
    t
}

/// The codec of a track nothing is known about.
const UNKNOWN: &str = "unknown";

// ---------------------------------------------------------------------------------------------
// Reading everything
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Health {
    holes: u32,
    hole_bytes: u64,
    torn: u32,
    cut: bool,
    cues: bool,
    blocks: u64,
    clusters: u64,
}

impl Health {
    fn hole(&mut self, at: u64, bytes: u64, size: u64) {
        if self.blocks == 0 && at + bytes < size {
            // The start is judged by the probe.
        } else if at + bytes >= size {
            self.cut = true;
            self.hole_bytes += bytes;
        } else {
            self.holes += 1;
            self.hole_bytes += bytes;
        }
    }
}

/// The frames in a block's data: `(from, length)` of each.
fn laces(flags: u8, b: &[u8]) -> Vec<(usize, usize)> {
    let lacing = (flags >> 1) & 3;
    if lacing == 0 {
        return vec![(0, b.len())];
    }
    let Some(&n) = b.first() else {
        return Vec::new();
    };
    let n = n as usize + 1;
    let mut at = 1;
    let mut sizes: Vec<usize> = Vec::with_capacity(n);
    match lacing {
        // Equal sizes.
        2 => sizes = vec![(b.len() - 1) / n; n],
        // Sizes in bytes of 255.
        1 => {
            for _ in 1..n {
                let mut s = 0;
                loop {
                    let Some(&x) = b.get(at) else {
                        return Vec::new();
                    };
                    at += 1;
                    s += x as usize;
                    if x < 255 {
                        break;
                    }
                }
                sizes.push(s);
            }
        }
        // The first size, then differences.
        _ => {
            let mut last = 0i64;
            for k in 1..n {
                let Some((Some(v), m)) = b.get(at..).and_then(vint) else {
                    return Vec::new();
                };
                at += m;
                let v = v as i64;
                last = if k == 1 {
                    v
                } else {
                    last + v - ((1i64 << (7 * m - 1)) - 1)
                };
                // No frame is larger than its block.
                if last < 0 || last > b.len() as i64 {
                    return Vec::new();
                }
                sizes.push(last as usize);
            }
        }
    }
    if sizes.len() < n {
        let used = (sizes.iter()).try_fold(at, |sum, &s| sum.checked_add(s));
        let Some(rest) = used.and_then(|u| b.len().checked_sub(u)) else {
            return Vec::new();
        };
        sizes.push(rest);
    }
    let mut out = Vec::with_capacity(n);
    for s in sizes {
        if s > b.len() - at {
            return Vec::new();
        }
        out.push((at, s));
        at += s;
    }
    out
}

/// Follows the time of the clusters.
#[derive(Default)]
struct Times {
    cluster: Option<u64>,
    /// Where the cluster ends, when it says so.
    end: Option<u64>,
    /// The last block's relative time.
    last: i16,
    hole: bool,
    /// Counts the clusters, as far as they can be told apart.
    part: u32,
    /// The last block of each track in this cluster: track, relative time.
    tracks: Vec<(u64, i16)>,
    /// Tracks whose blocks do not come in the order of their times (B-frames).
    reordered: Vec<u64>,
    /// After missing bytes: the time of the cluster before them, while the blocks may still
    /// belong to it.
    maybe: Option<u64>,
}

impl Times {
    fn start(&mut self, end: Option<u64>) {
        *self = Times {
            end,
            part: self.part + 1,
            reordered: std::mem::take(&mut self.reordered),
            ..Times::default()
        };
    }

    /// Whether a block can follow the ones of its track in the same cluster.
    fn follows(&self, b: &Block) -> bool {
        self.tracks
            .iter()
            .find(|t| t.0 == b.track)
            .is_none_or(|t| b.time > t.1 || (b.time != t.1 && self.reordered.contains(&b.track)))
    }

    /// The time of a block in ticks. `None` when its cluster's start was lost, or may be:
    /// `end_holds` tells whether another part of the file starts where the cluster should end.
    fn of(&mut self, b: &Block, end_holds: impl Fn(u64) -> bool) -> Option<i64> {
        if std::mem::take(&mut self.hole) {
            // Was the start of another cluster in the damaged bytes?
            let outside = self.end.is_some_and(|e| b.at >= e);
            if outside || b.time < self.last.saturating_sub(300) {
                self.cluster = None;
                self.maybe = None;
                self.end = None;
                self.part += 1;
                self.tracks.clear();
            } else if self.cluster.is_some() && !self.end.is_some_and(end_holds) {
                // Bytes are missing, not only overwritten. The blocks after them tell.
                self.maybe = self.cluster.take();
                self.end = None;
                self.part += 1;
            }
        }
        if !self.follows(b) {
            self.maybe = None;
        }
        match self.tracks.iter_mut().find(|t| t.0 == b.track) {
            Some(t) => {
                if b.time < t.1 && self.cluster.is_some() && !self.reordered.contains(&b.track) {
                    self.reordered.push(b.track);
                }
                t.1 = b.time;
            }
            None => self.tracks.push((b.track, b.time)),
        }
        self.last = b.time;
        self.cluster.map(|c| c as i64 + b.time as i64)
    }
}

struct Reader {
    number: u64,
    stripped: Vec<u8>,
    delay: i64,
    feed: Feed,
    gap: bool,
    /// The times of its last blocks, in ticks.
    recent: VecDeque<i64>,
    /// The earliest time, in nanoseconds.
    first: Option<i64>,
}

impl Reader {
    /// The usual time from one block to the next.
    fn step(&self) -> Option<i64> {
        let mut t: Vec<i64> = self.recent.iter().copied().collect();
        t.sort_unstable();
        let mut d: Vec<i64> = t.windows(2).map(|w| w[1] - w[0]).collect();
        d.retain(|&d| d > 0);
        d.sort_unstable();
        d.get(d.len() / 2).copied()
    }

    fn seen(&mut self, t: i64) {
        if self.recent.len() > 16 {
            self.recent.pop_front();
        }
        self.recent.push_back(t);
    }
}

enum Feed {
    Video(Box<codecs::VideoReader>),
    Sound(Box<codecs::SoundReader>, usize),
}

impl Reader {
    fn take(&mut self, b: &Block, time: Option<i64>, v: &[u8], out: &mut Builder) -> Result<()> {
        let gap = std::mem::take(&mut self.gap);
        let time = time.map(|t| t - self.delay);
        self.first = self.first.into_iter().chain(time).min();
        match &mut self.feed {
            Feed::Video(r) => {
                let mut data = self.stripped.clone();
                data.extend_from_slice(v);
                let mut each = |p: &Picture| out.picture(p);
                let at = codecs::Stamp {
                    pts: time,
                    dts: None,
                    key: b.key,
                    whole: b.whole,
                    gap,
                    source: b.at,
                };
                r.take(&data, at, &mut each)?;
            }
            Feed::Sound(r, track) => {
                let track = *track;
                let frames = laces(b.flags, v);
                if frames.is_empty() || !b.whole && frames.len() == 1 {
                    self.gap = true;
                    return Ok(());
                }
                for (k, (at, n)) in frames.into_iter().enumerate() {
                    let mut data = self.stripped.clone();
                    data.extend_from_slice(&v[at..at + n]);
                    let first = k == 0;
                    r.take(
                        &data,
                        time.filter(|_| first),
                        gap && first,
                        b.at,
                        track,
                        out,
                    )?;
                }
                if !b.whole {
                    self.gap = true;
                }
            }
        }
        Ok(())
    }
}

/// A block that waits for its time. Blocks of the same `part` count from the same moment.
struct Waiting {
    block: Block,
    data: Vec<u8>,
    part: u32,
    /// In ticks, when its cluster said so.
    time: Option<i64>,
    /// The time of the cluster it may belong to.
    maybe: Option<i64>,
    /// Bytes are missing before it.
    gap: bool,
}

/// Reads the whole file and hands every picture and sound frame to `out`.
fn read(
    src: &(dyn ReadAt + Sync),
    probe: &Probe,
    readers: &mut [Reader],
    out: &mut Builder,
    job: &mut Job,
) -> Result<Health> {
    let io = |e| Error::io("cannot read the recording".to_string(), e);
    let mut h = Health::default();
    let mut e = Elements::new(src, probe.numbers());
    let size = e.w.size;
    let mut times = Times::default();
    // Blocks of a cluster whose start was lost, until the blocks after it tell the time.
    let mut waiting: Vec<Waiting> = Vec::new();
    let mut gap = false;
    let mut shown = 0;
    let mut newest = i64::MIN;
    let scale = probe.scale as i64;
    while let Some(step) = e.next().map_err(io)? {
        if e.pos - shown > 16 << 20 {
            shown = e.pos;
            (job.progress)("reading", shown, size);
            if job.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
        }
        match step {
            Step::Hole { at, bytes } => {
                h.hole(at, bytes, size);
                times.hole = true;
                if waiting.is_empty() {
                    readers.iter_mut().for_each(|r| r.gap = true);
                } else {
                    gap = true;
                }
            }
            Step::Cluster { end } => {
                h.clusters += 1;
                times.start(end);
            }
            Step::Time(t) => {
                // Damage can make it absurd: more than fits is as good as none.
                let t = t.min(((1 << 60) / scale) as u64) as i64;
                // One wrong time among right ones is damage.
                let far = newest != i64::MIN && (t < newest - 5000 || t > newest + 60_000);
                let wrong = far
                    && next_time(src, &e)
                        .map_err(io)?
                        .is_some_and(|n| n >= newest && n < newest + 60_000);
                times.cluster = (!wrong).then_some(t as u64);
            }
            Step::Other(x) => {
                h.cues |= x.id == CUES;
                // Another recording was added to this file.
                if x.id == EBML && h.blocks > 0 {
                    release(&mut waiting, newest, probe, scale, readers, out)?;
                    out.restart();
                    newest = i64::MIN;
                }
            }
            Step::Block(b) => {
                h.blocks += 1;
                if !b.whole {
                    if e.cut || b.end >= size {
                        h.cut = true;
                    } else {
                        h.torn += 1;
                        times.hole = true;
                    }
                }
                let time = times.of(&b, |end| {
                    end >= size || {
                        let mut id = [0; 4];
                        src.read_exact_at(&mut id, end).is_ok()
                            && [CLUSTER, CUES].contains(&u32::from_be_bytes(id))
                    }
                });
                let n = (b.end.saturating_sub(b.data)) as usize;
                let v = e.w.get(b.data, n).map_err(io)?;
                if time.is_none() || !waiting.is_empty() {
                    let sound = readers
                        .iter()
                        .any(|r| r.number == b.track && matches!(r.feed, Feed::Sound(..)));
                    let known = time.is_some()
                        && waiting
                            .iter()
                            .any(|w| w.time.is_none() && w.block.track == b.track)
                        && (sound || waiting.iter().filter(|w| w.time.is_some()).count() > 60);
                    waiting.push(Waiting {
                        block: b,
                        data: v.to_vec(),
                        part: times.part,
                        time,
                        maybe: times.maybe.map(|t| t as i64),
                        gap: std::mem::take(&mut gap),
                    });
                    if known || waiting.len() > 20_000 {
                        let last = waiting.iter().filter_map(|w| w.time).max();
                        release(&mut waiting, newest, probe, scale, readers, out)?;
                        newest = newest.max(last.unwrap_or(newest));
                    }
                } else if let Some(t) = time {
                    newest = newest.max(t);
                    if let Some(r) = readers.iter_mut().find(|r| r.number == b.track) {
                        r.seen(t);
                        r.take(&b, Some(t * scale), v, out)?;
                        r.gap |= !b.whole;
                    }
                }
            }
        }
    }
    release(&mut waiting, newest, probe, scale, readers, out)?;
    (job.progress)("reading", size, size);
    h.cut |= e.cut;
    out.cut_off(h.cut);
    Ok(h)
}

/// The time of the next cluster after the place `e` reads at.
fn next_time(src: &(dyn ReadAt + Sync), e: &Elements) -> io::Result<Option<i64>> {
    let mut a = Elements::new(src, e.tracks.clone());
    a.pos = e.pos;
    for _ in 0..20_000 {
        match a.next()? {
            Some(Step::Time(t)) => return Ok(Some(t as i64)),
            Some(_) => {}
            None => break,
        }
    }
    Ok(None)
}

/// Hands on blocks that waited. A part without a time ends one step before the part after it
/// starts; when nothing follows, it starts one step after `newest`.
fn release(
    waiting: &mut Vec<Waiting>,
    newest: i64,
    probe: &Probe,
    scale: i64,
    readers: &mut [Reader],
    out: &mut Builder,
) -> Result<()> {
    let picture = probe.picture().map(|s| s.number);
    let mut parts: Vec<u32> = waiting.iter().map(|w| w.part).collect();
    parts.dedup();
    let ahead = waiting
        .iter()
        .filter(|w| w.time.is_none())
        .map(|w| w.part)
        .next_back();
    for part in parts.iter().rev() {
        // Times within the part, per track: first, last, usual step.
        let track = |n: u64| {
            let mut t: Vec<i64> = waiting
                .iter()
                .filter(|w| w.part == *part && w.time.is_none() && w.block.track == n)
                .map(|w| w.block.time as i64)
                .collect();
            t.sort_unstable();
            let mut steps: Vec<i64> = t.windows(2).map(|w| w[1] - w[0]).collect();
            steps.retain(|&s| s > 0);
            steps.sort_unstable();
            let own = steps.get(steps.len() / 2).copied();
            let step = readers
                .iter()
                .find(|r| r.number == n)
                .and_then(Reader::step)
                .or(own)
                .unwrap_or(1);
            Some((*t.first()?, *t.last()?, step))
        };
        if waiting.iter().all(|w| w.part != *part || w.time.is_some()) {
            continue;
        }
        // Sound comes in order and in equal steps: it says it best.
        let mut order: Vec<u64> = probe.numbers();
        order.sort_by_key(|&n| Some(n) == picture);
        let after = order.iter().find_map(|&n| {
            let (_, last, step) = track(n)?;
            let next = waiting
                .iter()
                .filter(|w| w.part > *part && w.block.track == n)
                .filter_map(|w| w.time)
                .min()?;
            Some((next - step - last, step))
        });
        // The cluster before the missing bytes, when no block speaks against it.
        let same = waiting
            .iter()
            .filter(|w| w.part == *part && w.time.is_none())
            .map(|w| w.maybe)
            .reduce(|a, b| a.filter(|_| a == b))
            .flatten()
            .filter(|m| after.is_none_or(|(t, step)| (t - m).abs() <= 2 * step));
        let base = same.or(after.map(|a| a.0)).unwrap_or_else(|| {
            let (first, step) = order
                .iter()
                .find_map(|&n| track(n))
                .map_or((0, 1), |t| (t.0, t.2));
            if newest == i64::MIN || ahead != Some(*part) {
                -first
            } else {
                newest + step - first
            }
        });
        for w in waiting
            .iter_mut()
            .filter(|w| w.part == *part && w.time.is_none())
        {
            w.time = Some(base + w.block.time as i64);
        }
    }
    for w in waiting.drain(..) {
        if w.gap {
            readers.iter_mut().for_each(|r| r.gap = true);
        }
        if let Some(r) = readers.iter_mut().find(|r| r.number == w.block.track) {
            r.take(&w.block, w.time.map(|t| t * scale), &w.data, out)?;
            r.gap |= !w.block.whole;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Diagnosis and repair
// ---------------------------------------------------------------------------------------------

/// True when the description or a row of clusters follows a damaged start.
pub fn find(src: &(dyn ReadAt + Sync)) -> bool {
    let Ok(p) = probe(src, None) else {
        return false;
    };
    // Clusters alone are not enough: a track must look like pictures.
    p.picture().is_some() || p.lost && p.streams.iter().any(|s| s.track.kind == 1)
}

/// Whether a healthy file gives the picture settings of `src`, whose description is gone.
pub(super) fn fits(src: &(dyn ReadAt + Sync), clip: &(dyn ReadAt + Sync)) -> io::Result<bool> {
    Ok(probe(src, Some(clip))?.picture().is_some())
}

pub fn quicktime(src: &(dyn ReadAt + Sync)) -> Option<bool> {
    probe(src, None).ok().map(|p| p.quicktime())
}

pub fn examine(src: &(dyn ReadAt + Sync), limit: Duration) -> io::Result<Facts> {
    let started = Instant::now();
    let p = probe(src, None)?;
    let mut f = Facts {
        quicktime: p.quicktime(),
        ..Facts::default()
    };
    for s in &p.streams {
        match &s.kind {
            Kind::Video(v) if f.video.is_none() => {
                let fps = (s.track.duration > 0).then(|| 1e9 / s.track.duration as f64);
                f.video = Some(VideoFacts {
                    fps: fps.or(v.fps()),
                    ..v.facts()
                });
            }
            Kind::Video(_) => {}
            Kind::Sound(a) => f.audio.push(a.describe()),
            Kind::Other(what) if s.track.kind == 2 => f.audio.push(what.clone()),
            Kind::Other(_) => {}
        }
    }
    f.repairable = f.video.is_some();
    f.lost_settings = p.lost;
    if p.lost && !f.repairable {
        // The codec at least is known.
        f.video = (p.streams.iter())
            .filter(|s| s.track.kind == 1)
            .find_map(|s| match &s.kind {
                Kind::Other(what) => Some(VideoFacts {
                    codec: what.trim_end_matches(" video").into(),
                    ..VideoFacts::default()
                }),
                _ => None,
            });
        f.obstacle = Some(super::NEEDS_CLIP.into());
    } else if !f.repairable {
        f.obstacle = Some(match p.streams.iter().find(|s| s.track.kind == 1) {
            Some(Stream {
                kind: Kind::Other(what),
                ..
            }) => format!("it holds {what}, which FootageFix does not write yet"),
            _ if p.streams.is_empty() => {
                "its start, which holds the decoder settings, is damaged or missing".into()
            }
            _ => "no picture stream was found in it".into(),
        });
    }
    let mut h = Health::default();
    let mut e = Elements::new(src, p.numbers());
    f.complete = true;
    let mut n = 0u64;
    // Pictures whose own data shows damage.
    let mut bad = 0u64;
    let mut reader = p.picture().and_then(|s| match &s.kind {
        Kind::Video(v) => Some((s.number, s.track.stripped.clone(), v.reader())),
        _ => None,
    });
    while let Some(step) = e.next()? {
        match step {
            Step::Hole { at, bytes } => h.hole(at, bytes, e.w.size),
            Step::Cluster { .. } => h.clusters += 1,
            Step::Other(x) => h.cues |= x.id == CUES,
            Step::Block(b) => {
                h.blocks += 1;
                if !b.whole {
                    if e.cut || b.end >= e.w.size {
                        h.cut = true;
                    } else {
                        h.torn += 1;
                    }
                }
                if let Some((number, stripped, r)) = &mut reader {
                    if b.whole && b.track == *number {
                        let v = e.w.get(b.data, (b.end - b.data) as usize)?;
                        let mut data = stripped.clone();
                        data.extend_from_slice(v);
                        let at = codecs::Stamp {
                            key: b.key,
                            whole: true,
                            ..codecs::Stamp::default()
                        };
                        let mut broken = false;
                        let _ = r.take(&data, at, &mut |p| {
                            broken |= p.broken;
                            Ok(())
                        });
                        bad += broken as u64;
                    }
                }
            }
            Step::Time(_) => {}
        }
        n += 1;
        if n % 64 == 0 && started.elapsed() > limit {
            f.complete = false;
            break;
        }
    }
    h.cut |= e.cut || p.end.is_some_and(|x| x > e.w.size);
    if h.holes + h.torn > 0 {
        f.problem(
            Problem::DamagedData,
            format!(
                "It has {} place(s) where data is missing or overwritten{}.",
                h.holes.max(h.torn),
                if h.hole_bytes > 0 {
                    format!(" ({:.1} KB)", h.hole_bytes as f64 / 1e3)
                } else {
                    String::new()
                }
            ),
        );
    }
    if bad > 0 {
        f.problem(
            Problem::DamagedData,
            format!("The data of {bad} picture(s) is damaged."),
        );
    }
    if p.lost {
        f.problem(Problem::DamagedIndex, super::LOST_START);
        if h.cut {
            f.problem(Problem::CutOff, "The end of the file is missing.");
        }
    } else if p.bad_start > 0 {
        f.problem(
            Problem::DamagedIndex,
            "The first bytes of the file are damaged.",
        );
    }
    if f.repairable && !p.lost {
        if p.duration.is_none() && !p.promises_cues && !h.cues {
            f.problem(
                Problem::Unfinished,
                "The recording was never finished: its length and its seek table were not written. \
                 (Web browsers never write them.)",
            );
        } else if h.cut {
            f.problem(Problem::CutOff, "The end of the file is missing.");
        } else if p.promises_cues && !h.cues && f.complete {
            f.problem(
                Problem::DamagedIndex,
                "Its seek table is missing or damaged.",
            );
        }
    }
    if !f.complete {
        f.notes.push(format!(
            "The file is large: {:.0} % of it was checked for damage. A repair reads all of it.",
            e.pos as f64 / e.w.size.max(1) as f64 * 100.0
        ));
    }
    Ok(f)
}

pub fn rebuild(src: &(dyn ReadAt + Sync), out: &Path, job: &mut Job) -> Result<Rebuilt> {
    let io = |e| Error::io("cannot read the recording".to_string(), e);
    let probe = probe(src, job.clip).map_err(io)?;
    let Some(picture) = probe.picture() else {
        return Err(Error::Unsupported(
            "No picture stream that FootageFix can write was found in the file.".into(),
        ));
    };
    let quicktime = probe.quicktime();
    let mut b = Builder::create(out, quicktime, Clock::NANOS)?;
    b.shown_times_only = true;
    let mut losses = Vec::new();
    let mut notes = Vec::new();
    let mut readers = Vec::new();
    for s in &probe.streams {
        let feed = match &s.kind {
            Kind::Video(v) if s.number == picture.number => Feed::Video(Box::new(v.reader())),
            Kind::Video(_) => {
                losses.push(super::left_out("second picture stream"));
                continue;
            }
            Kind::Sound(a) => {
                let kind: SoundKind = a.kind(quicktime);
                notes.extend(a.note());
                Feed::Sound(Box::new(a.reader()), b.add_sound_track(kind, Clock::NANOS))
            }
            Kind::Other(what) => {
                losses.push(super::left_out(what));
                continue;
            }
        };
        readers.push(Reader {
            number: s.number,
            stripped: s.track.stripped.clone(),
            delay: s.track.delay as i64,
            feed,
            gap: false,
            recent: VecDeque::new(),
            first: None,
        });
    }
    let health = read(src, &probe, &mut readers, &mut b, job)?;
    let begins = (readers.iter())
        .filter(|r| matches!(r.feed, Feed::Video(_)))
        .find_map(|r| r.first);
    let mut track: Option<PictureTrack> = None;
    for r in &readers {
        if let Feed::Video(v) = &r.feed {
            track = Some(v.track(quicktime)?);
        }
    }
    let mut track = track.ok_or_else(|| Error::Unsupported("No picture was found.".into()))?;
    let t = &picture.track;
    if t.duration > 0 {
        track.fps = Some(1e9 / t.duration as f64);
    }
    // The shape of the picture stands in the container.
    if t.shown.0 > 0 && t.shown.1 > 0 && t.size.0 > 0 && t.size.1 > 0 && t.shown.0 > t.size.0 / 2 {
        let wide = t.size.1 as u64 * t.shown.0 as u64 / t.shown.1 as u64;
        track.width = wide as u32;
        track.height = t.size.1;
    }
    let mut built = super::finish(&mut b, &track, out, job)?;
    if let Kind::Video(v) = &picture.kind {
        notes.extend(v.note());
    }
    if probe.lost {
        let begins = begins.unwrap_or(0) as f64 / 1e9;
        let loss = super::lost_seconds(begins, probe.bad_start, src.size(), &mut built);
        losses.splice(0..0, loss);
    }
    built.losses.extend(losses);
    built.notes.extend(notes);
    Ok(Rebuilt {
        built,
        quicktime,
        unread_bytes: health.hole_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_any_length() {
        assert_eq!(vint(&[0x81]), Some((Some(1), 1)));
        assert_eq!(vint(&[0x40, 0x02]), Some((Some(2), 2)));
        assert_eq!(vint(&[0xff]), Some((None, 1)));
        assert_eq!(
            vint(&[1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            Some((None, 8))
        );
        assert_eq!(vint(&[0]), None);
        assert_eq!(id(&[0x1a, 0x45, 0xdf, 0xa3]), Some((EBML, 4)));
        assert_eq!(id(&[0x08, 0, 0, 0]), None);
    }

    #[test]
    fn frames_in_one_block() {
        let sizes =
            |flags, b: &[u8]| -> Vec<usize> { laces(flags, b).into_iter().map(|l| l.1).collect() };
        assert_eq!(sizes(0, &[0; 9]), [9]);
        // Equal.
        assert_eq!(sizes(4, &[2, 1, 1, 2, 2, 3, 3]), [2, 2, 2]);
        // Bytes of 255.
        let mut b = vec![1, 255, 1];
        b.resize(3 + 256 + 5, 0);
        assert_eq!(sizes(2, &b), [256, 5]);
        // The first size, then differences: 4, 4 + 1, the rest.
        let mut b = vec![2, 0x84, 0xc0];
        b.resize(3 + 4 + 5 + 7, 0);
        assert_eq!(sizes(6, &b), [4, 5, 7]);
        // More than there is.
        assert_eq!(sizes(2, &[1, 200, 0]), Vec::<usize>::new());
    }

    /// A simple block of track 1 with `n` bytes of data, and what its length says.
    fn simple(time: i16, n: usize, says: usize) -> Vec<u8> {
        let len = (says as u32 + 4) | 0x1000_0000;
        let mut b = vec![0xa3];
        b.extend(len.to_be_bytes());
        b.push(0x81);
        b.extend(time.to_be_bytes());
        b.push(0x80);
        b.resize(b.len() + n, 0x55);
        b
    }

    fn blocks(d: &(dyn ReadAt + Sync)) -> Vec<(i16, bool)> {
        let mut e = Elements::new(d, vec![1]);
        let mut out = Vec::new();
        while let Some(s) = e.next().unwrap() {
            if let Step::Block(b) = s {
                out.push((b.time, b.whole));
            }
        }
        out
    }

    #[test]
    fn chance_bytes_do_not_pass_for_elements() {
        let row = |from: i16| (from..from + 6).flat_map(|t| simple(t, 300, 300));
        // Bytes are gone inside block 6, so it ends inside block 7, where two bytes look like
        // a small element.
        let mut d: Vec<u8> = row(0).collect();
        d.extend(simple(6, 200, 300));
        let next = d.len();
        d.extend(simple(7, 300, 300));
        d[next + 100..next + 102].copy_from_slice(&[0xab, 0x90]);
        d.extend(row(8));
        let b = blocks(&d);
        assert_eq!(b[6], (6, false), "{b:?}");
        assert_eq!(b.iter().filter(|x| x.1).count(), 13, "{b:?}");
        // Inside the damage, bytes look like a block that ends far behind the end of the file.
        let mut d: Vec<u8> = row(0).collect();
        d.extend([0x55; 50]);
        d.extend(simple(9999, 100, 5_000_000));
        d.extend(row(8));
        let b = blocks(&d);
        assert_eq!(b.len(), 12, "{b:?}");
        assert!(b.iter().all(|x| x.0 < 14), "{b:?}");
        // The last block of a cut-off file is still found after damage.
        let mut d: Vec<u8> = row(0).collect();
        d.extend([0x55; 50]);
        d.extend(simple(8, 100, 300));
        assert_eq!(blocks(&d).last(), Some(&(8, false)));
    }

    #[test]
    fn lost_cluster_starts_are_noticed() {
        let block = |time, at| Block {
            track: 1,
            time,
            flags: 0,
            data: at + 4,
            end: at + 10,
            whole: true,
            key: false,
            at,
        };
        let mut t = Times::default();
        t.start(Some(1000));
        t.cluster = Some(5000);
        assert_eq!(t.of(&block(40, 500), |_| true), Some(5040));
        // A hole inside the cluster changes nothing.
        t.hole = true;
        assert_eq!(t.of(&block(80, 800), |_| true), Some(5080));
        // A hole over its end hides the next one's start.
        t.hole = true;
        assert_eq!(t.of(&block(0, 1100), |_| true), None);
        // Bytes are gone, so the cluster no longer ends where it says. The next block may still
        // belong to it, but one that steps back in time does not.
        let mut t = Times::default();
        t.start(Some(1000));
        t.cluster = Some(5000);
        t.of(&block(40, 500), |_| true);
        t.hole = true;
        assert_eq!(t.of(&block(80, 800), |_| false), None);
        assert_eq!(t.maybe, Some(5000));
        assert_eq!(t.of(&block(20, 900), |_| false), None);
        assert_eq!(t.maybe, None);
    }
}
