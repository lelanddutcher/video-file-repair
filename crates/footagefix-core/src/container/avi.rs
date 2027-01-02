//! AVI recordings: older cameras, capture cards, dash cameras.
//!
//! An AVI file is a list of chunks: a four-character code, a length, data. The header list
//! (`hdrl`) names the streams and their decoder settings. The `movi` list holds the pictures
//! (`00dc`) and the sound (`01wb`). When the recording stops, the program writes the index
//! (`idx1`) and fills in the lengths. Files over 1 GB have more `movi` lists and an index in
//! each (OpenDML).
//!
//! Chunks carry no times: a picture's time is its place in the row. So after damage the
//! question is how many are gone. The index still tells, when it is there: the lengths of the
//! chunks after the damage are looked up in it. Without it the number is estimated from the
//! lost bytes, and the report says so.

use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::diagnose::VideoFacts;
use crate::error::{Error, Result};
use crate::pipeline::{Loss, LossKind};
use crate::read_at::ReadAt;

use super::build::{Builder, Clock};
use super::codecs::{self, Sound, Video};
use super::lost;
use super::mkv::Window;
use super::video::Picture;
use super::{Facts, Job, Problem, Rebuilt};

const SECOND: i128 = 1_000_000_000;
const READ: usize = 1 << 20;
/// Largest chunk that is taken for a picture or a piece of sound.
const MAX_CHUNK: u64 = 256 << 20;
/// Bytes at the start in which the header is looked for.
const PROBE: usize = 4 << 20;
/// Chunks in a row that are looked up in the index.
const LOOK_UP: usize = 4;

type Code = [u8; 4];

// ---------------------------------------------------------------------------------------------
// Chunks
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
struct Chunk {
    code: Code,
    /// The kind of a list.
    list: Option<Code>,
    at: u64,
    data: u64,
    len: u64,
}

/// Whether the code of a chunk can start at `i`. At the end of `b`, where it is cut, it can.
fn can_be_code(b: &[u8], i: usize) -> bool {
    match b[i] {
        b'0'..=b'9' => b
            .get(i + 2..i + 4)
            .is_none_or(|x| matches!(x, b"dc" | b"db" | b"wb" | b"pc" | b"tx" | b"iv")),
        b'i' => b
            .get(i + 1..i + 4)
            .is_none_or(|x| x == b"dx1" || x[0] == b'x'),
        b'L' => b.get(i + 1..i + 4).is_none_or(|x| x == b"IST"),
        b'R' => b.get(i + 1..i + 4).is_none_or(|x| x == b"IFF"),
        _ => false,
    }
}

/// The stream a data chunk belongs to.
fn stream_of(code: &Code) -> Option<usize> {
    let n = |b: u8| (b as char).to_digit(16).map(|d| d as usize);
    matches!(&code[2..], b"dc" | b"db" | b"wb" | b"pc" | b"tx" | b"iv")
        .then(|| Some(n(code[0])? * 16 + n(code[1])?))?
}

impl Chunk {
    fn end(&self) -> u64 {
        self.data + self.len
    }

    /// Lists whose chunks are read as if they stood beside them.
    fn open(&self) -> bool {
        matches!(&self.code, b"RIFF")
            || matches!(&self.list, Some(l) if matches!(l, b"movi" | b"rec "))
    }
}

enum Step {
    Data {
        stream: usize,
        chunk: Chunk,
        whole: bool,
        end: u64,
    },
    Other(Chunk),
    Hole {
        at: u64,
        bytes: u64,
    },
}

struct Chunks<'a> {
    w: Window<'a>,
    pos: u64,
    streams: usize,
    cut: bool,
}

impl<'a> Chunks<'a> {
    fn new(src: &'a (dyn ReadAt + Sync), pos: u64, streams: usize) -> Self {
        Chunks {
            w: Window::new(src),
            pos,
            streams,
            cut: false,
        }
    }

    /// The chunk at `at`, when one that belongs in an AVI can start there.
    fn chunk(&mut self, at: u64) -> io::Result<Option<Chunk>> {
        let b = self.w.get(at, 12)?;
        let (Some(code), Some(len)) = (b.get(..4), b.get(4..8)) else {
            return Ok(None);
        };
        let code: Code = code.try_into().expect("four bytes");
        let len = u32::from_le_bytes(len.try_into().expect("four bytes")) as u64;
        let list = b.get(8..12).map(|l| l.try_into().expect("four bytes"));
        let mut c = Chunk {
            code,
            list: None,
            at,
            data: at + 8,
            len,
        };
        let known = match &code {
            b"RIFF" | b"LIST" => {
                c.list = list;
                matches!(
                    &list.unwrap_or_default(),
                    b"AVI " | b"AVIX" | b"movi" | b"rec " | b"hdrl" | b"INFO" | b"odml" | b"strl"
                )
            }
            b"JUNK" | b"idx1" => true,
            [b'i', b'x', a, b] => a.is_ascii_digit() && b.is_ascii_digit(),
            _ => stream_of(&code).is_some_and(|s| s < self.streams) && len < MAX_CHUNK,
        };
        if c.open() {
            c.data = at + 12;
        }
        Ok(known.then_some(c))
    }

    /// The chunk after `c`: chunks start at even places, but some programs forget that.
    fn after(&mut self, c: &Chunk) -> io::Result<Option<u64>> {
        let end = c.end();
        let even = end + (end & 1);
        for p in [even, end] {
            if p >= self.w.size || self.chunk(p)?.is_some() {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    fn row(&mut self, mut at: u64, n: usize) -> io::Result<bool> {
        for k in 0..n {
            if at >= self.w.size {
                return Ok(k > 0);
            }
            let Some(c) = self.chunk(at)? else {
                return Ok(false);
            };
            at = if c.open() {
                c.data
            } else {
                match self.after(&c)? {
                    Some(p) => p,
                    None => return Ok(false),
                }
            };
        }
        Ok(true)
    }

    fn search(&mut self, from: u64, to: u64) -> io::Result<Option<u64>> {
        let mut at = from;
        while at < to {
            let b = self.w.get(at, READ.min((to - at) as usize))?.to_vec();
            for i in 0..b.len() {
                if can_be_code(&b, i) && self.row(at + i as u64, 3)? {
                    return Ok(Some(at + i as u64));
                }
            }
            at += b.len() as u64;
        }
        Ok(None)
    }

    fn next(&mut self) -> io::Result<Option<Step>> {
        let size = self.w.size;
        if self.pos >= size {
            return Ok(None);
        }
        let at = self.pos;
        let Some(c) = self.chunk(at)? else {
            self.pos = self.search(at + 1, size)?.unwrap_or(size);
            return Ok(Some(Step::Hole {
                at,
                bytes: self.pos - at,
            }));
        };
        if c.open() {
            self.pos = c.data;
            return Ok(Some(Step::Other(c)));
        }
        let next = self.after(&c)?;
        let mut whole = c.end() <= size;
        self.pos = next.unwrap_or(c.end()).min(size);
        self.cut |= !whole;
        if next.is_none() || !whole {
            // Damage in this chunk, or right after it.
            if let Some(p) = self.search(c.data, c.end().min(size))? {
                self.pos = p;
                self.cut = false;
                whole = false;
            } else if whole {
                // At the end of the file only the index is damaged.
                whole = self.search(c.end(), size)?.is_none();
            }
        }
        Ok(Some(match stream_of(&c.code) {
            Some(stream) => Step::Data {
                stream,
                end: c.end().min(self.pos),
                chunk: c,
                whole,
            },
            None => Step::Other(c),
        }))
    }

    /// The next few data chunks from `pos` on, without moving.
    fn ahead(&mut self, n: usize) -> io::Result<Vec<Chunk>> {
        Ok(self.follow(self.pos, n)?.0)
    }

    /// Up to `n` data chunks in the row that starts at `at`, and the last place of the row that was
    /// looked at. Lists and fillers may stand between them, but not without end.
    fn follow(&mut self, mut at: u64, n: usize) -> io::Result<(Vec<Chunk>, u64)> {
        let mut v = Vec::new();
        let mut last = at;
        for _ in 0..4 * n {
            if v.len() == n {
                break;
            }
            let Some(c) = self.chunk(at)? else { break };
            last = at;
            if c.open() {
                at = c.data;
                continue;
            }
            if stream_of(&c.code).is_some() {
                v.push(c);
            }
            match self.after(&c)? {
                Some(p) if p < self.w.size => at = p,
                _ => break,
            }
        }
        Ok((v, last))
    }
}

// ---------------------------------------------------------------------------------------------
// The header and the index
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Kind {
    Video(Box<Video>),
    Sound(Box<Sound>),
    /// What it is, for the report.
    Other(String),
    /// A sound stream without any sound.
    Empty,
}

#[derive(Clone, Debug)]
struct Stream {
    kind: Kind,
    picture: bool,
    /// One unit lasts `scale / rate` seconds.
    scale: u32,
    rate: u32,
    /// Units before the first chunk.
    start: u32,
    /// Bytes in a unit; 0: every chunk is one unit.
    unit: u32,
    /// Places of the OpenDML index chunks.
    index: Vec<u64>,
}

impl Stream {
    /// Nanoseconds from the start of the recording to unit `n`.
    fn time(&self, n: u64) -> i64 {
        let t = (n as i128 + self.start as i128) * self.scale as i128 * SECOND
            / self.rate.max(1) as i128;
        t.min(1 << 60) as i64
    }

    /// Units in a chunk of `len` bytes, times `max(unit, 1)`.
    fn counts(&self, len: u64) -> u64 {
        if self.unit == 0 { 1 } else { len }
    }

    /// The time after `count` of what [`Stream::counts`] counts.
    fn time_of(&self, count: u64) -> i64 {
        if self.unit <= 1 {
            self.time(count)
        } else {
            let whole = count / self.unit as u64;
            self.time(whole)
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Probe {
    streams: Vec<Stream>,
    /// Where the first `movi` list starts, header included.
    movi: u64,
    /// Its stated end.
    movi_end: Option<u64>,
    riff_end: Option<u64>,
    /// Pictures the header counts.
    frames: u32,
    /// Microseconds in one picture, as the main header has it.
    step: u32,
    bad_start: bool,
    /// The header is gone. The streams come from a healthy file and from the chunks themselves.
    lost: bool,
    /// Behind a lost header: a stream holds what looks like pictures.
    pictures: bool,
    /// Nothing in the file or a healthy one says how many pictures there are in a second.
    rate_guessed: bool,
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

/// A stream's `strh`, `strf` and `indx` chunks.
#[derive(Clone, Debug, Default)]
struct Raw {
    head: Vec<u8>,
    format: Vec<u8>,
    index: Vec<u64>,
}

/// Reads the chunks of the header into `p` and the streams it lists. The second value is where the
/// reading ended.
fn header(head: &[u8], p: &mut Probe) -> (Vec<Raw>, usize) {
    // The chunks of the header one after the other. Their codes are looked for, so that damage
    // to a length does no harm.
    let mut raw: Vec<Raw> = Vec::new();
    let mut at = 0;
    while at + 8 <= head.len() {
        let code = &head[at..at + 4];
        let len = u32_at(head, at + 4).unwrap_or(0) as usize;
        let body = head.get(at + 8..(at + 8).saturating_add(len));
        if code == b"LIST" && head.get(at + 8..at + 12) == Some(b"movi") {
            p.movi = at as u64;
            p.movi_end = (len > 4).then_some((at + 8 + len) as u64);
            break;
        }
        match (code, body) {
            (b"avih", Some(b)) if len >= 40 => {
                p.step = u32_at(b, 0).unwrap_or(0);
                p.frames = u32_at(b, 16).unwrap_or(0);
            }
            (b"strh", Some(b)) if len >= 48 => raw.push(Raw {
                head: b.to_vec(),
                ..Raw::default()
            }),
            (b"strf", Some(b)) => {
                if let Some(r) = raw.last_mut() {
                    r.format = b.to_vec();
                }
            }
            (b"indx", Some(b)) => {
                // An index of indexes: 24 bytes, then place, length and duration of each.
                if let (Some(r), Some(0), Some(n)) =
                    (raw.last_mut(), b.get(3).copied(), u32_at(b, 4))
                {
                    r.index = (0..n as usize)
                        .map_while(|i| u64_at(b, 24 + 16 * i))
                        .collect();
                }
            }
            (b"JUNK", Some(_)) => {}
            _ => {
                at += 1;
                continue;
            }
        }
        at += 8 + len + (len & 1);
    }
    (raw, at)
}

/// How far behind a lost start the first chunk is looked for.
const FIRST_CHUNK: u64 = 64 << 20;
/// Chunks in a row that prove an AVI, and the most streams it may have.
const PROOF: usize = 12;
const MOST_STREAMS: usize = 16;
/// Places that are tried, at most. Other data holds about a thousand by chance.
const MOST_PLACES: usize = 100_000;

/// The first chunk of a row that proves an AVI whose header is gone.
fn first_chunk(src: &(dyn ReadAt + Sync)) -> io::Result<Option<u64>> {
    let size = src.size();
    // Zeros hold no chunk.
    let mut at = crate::diagnose::head_zeros_of(src);
    let to = at.saturating_add(FIRST_CHUNK).min(size);
    let mut c = Chunks::new(src, 0, MOST_STREAMS);
    let mut tried = 0;
    // What a row that proved nothing has used up.
    let mut done = at;
    while at < to {
        let b = c.w.get(at, READ.min((to - at) as usize))?.to_vec();
        for i in 0..b.len() {
            let p = at + i as u64;
            if p < done || !can_be_code(&b, i) {
                continue;
            }
            tried += 1;
            if tried > MOST_PLACES {
                return Ok(None);
            }
            if !c.row(p, 3)? {
                continue;
            }
            let (next, last) = c.follow(p, PROOF)?;
            // Pictures, not only what looks like chunks up to the end of the file.
            let full = next.iter().filter(|c| c.len > 0).count();
            let pictures =
                (next.iter()).any(|c| matches!(&c.code[2..], b"dc" | b"db") && c.len > 0);
            if full >= 4 && pictures && c.row(p, PROOF)? {
                return Ok(Some(p));
            }
            done = last + 1;
        }
        at += b.len() as u64;
    }
    Ok(None)
}

/// Chunks looked at to tell the streams apart.
const LOOKED_AT: usize = 4000;
/// The same while no picture says what it is.
const FAR_CHUNKS: usize = 60_000;
/// Bytes of pictures read to find out what they are, and of sound.
const KEPT: usize = 256 << 20;
const SOUND: usize = 1 << 20;

/// The streams of a file whose header is gone: those of a healthy file from the same program, when
/// the chunks agree with them, and else what the chunks say.
fn lost_streams(
    src: &(dyn ReadAt + Sync),
    from: u64,
    clip: Option<&(dyn ReadAt + Sync)>,
    p: &mut Probe,
) -> io::Result<(Vec<Raw>, Vec<Vec<u8>>)> {
    #[derive(Default)]
    struct Seen {
        sound: bool,
        chunks: u64,
        bytes: u64,
        /// The first picture that says what it is.
        picture: Option<(lost::Picture, Vec<u8>)>,
        /// Pictures that only show their form: H.264 and others with start codes or lengths.
        formed: u64,
        /// The first bytes of the sound.
        data: Vec<u8>,
    }
    let mut seen: Vec<Seen> = Vec::new();
    let mut c = Chunks::new(src, from, MOST_STREAMS);
    let mut room = KEPT;
    for n in 0..FAR_CHUNKS {
        // The first picture that says what it is can be many seconds away.
        if n >= LOOKED_AT && seen.iter().any(|s| s.picture.is_some()) {
            break;
        }
        let Some(step) = c.next()? else { break };
        let Step::Data {
            stream,
            chunk,
            whole: true,
            ..
        } = step
        else {
            continue;
        };
        while seen.len() <= stream {
            seen.push(Seen::default());
        }
        let s = &mut seen[stream];
        s.sound = chunk.code[2..] == *b"wb";
        s.chunks += 1;
        s.bytes += chunk.len;
        if s.sound && s.data.len() < SOUND {
            let n = chunk.len.min((SOUND - s.data.len()) as u64) as usize;
            s.data.extend_from_slice(c.w.get(chunk.data, n)?);
        }
        if !s.sound && s.picture.is_none() && room > 0 {
            let b = c.w.get(chunk.data, chunk.len.min(16 << 20) as usize)?;
            room = room.saturating_sub(b.len());
            s.picture = lost::picture(b).map(|k| (k, b.to_vec()));
            s.formed += (b.starts_with(&[0, 0, 1])
                || b.starts_with(&[0, 0, 0, 1])
                || lost::unit_codec(b).is_some()) as u64;
        }
    }
    p.pictures = (seen.iter())
        .any(|s| !s.sound && (s.picture.is_some() || s.formed > 0 && s.formed * 2 >= s.chunks));
    let samples = |seen: Vec<Seen>| {
        (seen.into_iter())
            .map(|s| s.picture.map_or(s.data, |p| p.1))
            .collect()
    };
    // Numbers that no stream uses, and data of another kind.
    let mut known: Vec<Raw> = Vec::new();
    if let Some(clip) = clip {
        let head = clip.read_vec(0, clip.size().min(PROBE as u64) as usize)?;
        let mut q = Probe::default();
        if head.starts_with(b"RIFF") {
            known = header(&head, &mut q).0;
        }
        p.step = q.step;
    }
    // A healthy file fits as a whole or not at all.
    let kinds = |r: &Raw, s: &Seen| {
        s.chunks == 0
            || r.head.starts_with(b"auds") == s.sound && {
                let same = |k: &lost::Picture| {
                    let code = r.format.get(16..20).unwrap_or_default();
                    let d = |b| codecs::Described {
                        codec: "",
                        private: r.format.get(40..).unwrap_or_default(),
                        size: (16, 16),
                        rate: 0,
                        channels: 0,
                        bits: 0,
                        sample: b,
                    };
                    let name = |v: Option<Video>| v.map(|v| v.facts().codec);
                    let b = s.picture.as_ref().map_or(&[][..], |p| &p.1);
                    let theirs = <Code>::try_from(code)
                        .ok()
                        .and_then(|c| codecs::fourcc_video(&c, &d(b)));
                    name(theirs) == name(codecs::fourcc_video(&k.fourcc, &d(b)))
                };
                // A picture that does not say what it is must at least have a known form.
                s.sound || (s.picture.as_ref()).map_or(s.formed > 0, |(k, _)| same(k))
            }
    };
    if !known.is_empty()
        && known.len() >= seen.len()
        && known.iter().zip(&seen).all(|(r, s)| kinds(r, s))
    {
        for r in &mut known {
            // Where the other file has its index.
            r.index.clear();
        }
        return Ok((known, samples(seen)));
    }
    p.step = 0;

    let pictures = seen
        .iter()
        .filter(|s| !s.sound)
        .map(|s| s.chunks)
        .max()
        .unwrap_or(0);
    // What the pictures themselves say of their rate.
    let stated = seen.iter().find_map(|s| {
        let (k, b) = s.picture.as_ref()?;
        let d = codecs::Described {
            codec: "",
            private: &[],
            size: (0, 0),
            rate: 0,
            channels: 0,
            bits: 0,
            sample: b,
        };
        codecs::fourcc_video(&k.fourcc, &d)?.fps()
    });
    let stated = stated.filter(|f| (5.0..=240.0).contains(f));
    let mut fps = stated;
    let mut out: Vec<Raw> = Vec::new();
    for s in &seen {
        if !s.sound {
            out.push(Raw::default());
            continue;
        }
        let per_picture = s.bytes as f64 / pictures.max(1) as f64;
        let (format, own) = lost_sound(&s.data, per_picture, stated);
        // Sound with a clock of its own gives the rate of the pictures.
        fps = fps.or(own);
        out.push(format);
    }
    p.rate_guessed = stated.is_none();
    let (rate, scale) = crate::mp4::synth::rate_for(fps.unwrap_or(30.0));
    for (r, s) in out.iter_mut().zip(&seen) {
        if s.sound {
            continue;
        }
        let code = s.picture.as_ref().map_or(*b"H264", |p| p.0.fourcc);
        let known = s.picture.is_some();
        r.head = stream_head(
            if s.chunks == 0 { b"none" } else { b"vids" },
            scale,
            rate,
            0,
        );
        r.head[4..8].copy_from_slice(&code);
        r.format = vec![0; 40];
        r.format[..4].copy_from_slice(&40u32.to_le_bytes());
        // A code nobody reads, when the picture does not say what it is.
        r.format[16..20].copy_from_slice(if known { &code } else { b"????" });
    }
    Ok((out, samples(seen)))
}

/// A stream header (`strh`).
fn stream_head(kind: &Code, scale: u32, rate: u32, unit: u32) -> Vec<u8> {
    let mut h = vec![0; 56];
    h[..4].copy_from_slice(kind);
    h[20..24].copy_from_slice(&scale.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[44..48].copy_from_slice(&unit.to_le_bytes());
    h
}

/// Rates that cameras, dash cameras and capture programs use, the usual ones first.
const RATES: [f64; 13] = [
    25.0,
    30_000.0 / 1001.0,
    30.0,
    24_000.0 / 1001.0,
    24.0,
    50.0,
    60_000.0 / 1001.0,
    60.0,
    15.0,
    20.0,
    12.5,
    12.0,
    10.0,
];

/// The headers of a sound stream, from its data and its bytes for each picture. The second value is the
/// rate of the pictures that follows from it. A format that only the header named stays unnamed.
fn lost_sound(data: &[u8], per_picture: f64, fps: Option<f64>) -> (Raw, Option<f64>) {
    let wave = |tag: u16, channels: u16, rate: u32, per_second: u32, unit: u16, bits: u16| {
        let mut w = Vec::new();
        w.extend_from_slice(&tag.to_le_bytes());
        w.extend_from_slice(&channels.to_le_bytes());
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&per_second.to_le_bytes());
        w.extend_from_slice(&unit.to_le_bytes());
        w.extend_from_slice(&bits.to_le_bytes());
        w.extend_from_slice(&[0, 0]);
        w
    };
    let nearest = |f: f64| {
        RATES
            .into_iter()
            .find(|r| (f / r - 1.0).abs() < 0.0004)
            .or_else(|| RATES.into_iter().find(|r| (f / r - 1.0).abs() < 0.01))
    };
    if let Some(f) = super::audio::guess(data) {
        use super::audio::Codec::*;
        let tag = match f.codec {
            Mpeg(_) => 0x55,
            Ac3 | Eac3 => 0x2000,
            Aac => 0xff,
        };
        // Bytes in a second, as the frames have it.
        let (mut at, mut bytes, mut frames) = (0, 0u64, 0u64);
        while let Some((n, _)) = data.get(at..).and_then(|b| super::audio::frame(f.codec, b)) {
            if n == 0 || at + n > data.len() {
                break;
            }
            at += n;
            bytes += n as u64;
            frames += 1;
        }
        let seconds = frames as f64 * f.samples as f64 / f.rate.max(1) as f64;
        let per_second = if seconds > 0.0 {
            (bytes as f64 / seconds).round() as u32
        } else {
            f.bitrate() / 8
        }
        .max(1);
        let raw = Raw {
            head: stream_head(b"auds", 1, per_second, 1),
            format: wave(tag, f.channels, f.rate, per_second, 1, 0),
            index: Vec::new(),
        };
        return (raw, nearest(per_second as f64 / per_picture.max(1.0)));
    }
    // Uncompressed: 16 bits, and the rates and channels that make a usual frame rate.
    let one = lost::one_channel(data);
    let mut best = None;
    let rates: Vec<f64> = fps.map_or(RATES.to_vec(), |f| vec![f]);
    for rate in [48_000u32, 44_100, 32_000, 16_000, 8_000, 22_050, 11_025] {
        let unit = if one { 2 } else { 4 };
        let f = (rate * unit) as f64 / per_picture.max(1.0);
        let off = rates
            .iter()
            .map(|r| ((f / r - 1.0).abs(), *r))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        // The first chunks and the last ones need not hold equally much.
        if let Some((off, r)) = off.filter(|o| o.0 < 0.01) {
            if best.is_none_or(|(b, _, _): (f64, u32, f64)| off < b * 0.5) {
                best = Some((off, rate, r));
            }
        }
    }
    let Some((_, rate, own)) = best.filter(|_| lost::plain_sound(data)) else {
        let raw = Raw {
            head: stream_head(b"auds", 1, 48_000, 1),
            ..Raw::default()
        };
        return (raw, None);
    };
    let channels = if one { 1 } else { 2 };
    let unit = channels * 2;
    let raw = Raw {
        head: stream_head(b"auds", 1, rate, unit as u32),
        format: wave(1, channels, rate, rate * unit as u32, unit, 16),
        index: Vec::new(),
    };
    (raw, Some(own))
}

/// What the header says. When it is gone, `clip` (a healthy file from the same program) says what
/// the chunks do not.
fn probe(src: &(dyn ReadAt + Sync), clip: Option<&(dyn ReadAt + Sync)>) -> io::Result<Probe> {
    let mut p = Probe::default();
    let size = src.size();
    let head = src.read_vec(0, size.min(PROBE as u64) as usize)?;
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
        p.riff_end = u32_at(&head, 4).filter(|&n| n > 0).map(|n| n as u64 + 8);
    } else {
        p.bad_start = true;
    }
    let (mut raw, at) = header(&head, &mut p);
    // The first bytes of every stream.
    let mut samples: Vec<Vec<u8>> = Vec::new();
    if p.movi == 0 {
        // The header is there, but the list's own start is damaged.
        let known = raw.len();
        let mut c = Chunks::new(src, 0, known.max(1));
        match c.search(at.min(head.len()) as u64 / 2, size.min(PROBE as u64 * 4))? {
            Some(x) if known > 0 => p.movi = x,
            _ => {
                let Some(first) = first_chunk(src)? else {
                    return Ok(p);
                };
                p.movi = first;
                p.lost = true;
                (raw, samples) = lost_streams(src, first, clip, &mut p)?;
            }
        }
    }
    samples.resize(raw.len(), Vec::new());
    let mut c = Chunks::new(src, p.movi, raw.len());
    for _ in 0..if p.lost { 0 } else { 600 } {
        match c.next()? {
            Some(Step::Data {
                stream,
                chunk,
                whole: true,
                ..
            }) => {
                let s = &mut samples[stream];
                if s.len() < 8000 {
                    let b = c.w.get(chunk.data, chunk.len.min(4 << 20) as usize)?;
                    s.extend_from_slice(b);
                }
            }
            Some(_) => {}
            None => break,
        }
        if samples.iter().all(|s| s.len() >= 8000) {
            break;
        }
    }
    for (r, sample) in raw.iter().zip(&samples) {
        let h = &r.head;
        let n = |i| u32_at(h, i).unwrap_or(0);
        let code: Code = h[..4].try_into().expect("48 bytes at least");
        let picture = matches!(&code, b"vids" | b"iavs");
        let mut s = Stream {
            kind: Kind::Other("stream of another kind".into()),
            picture,
            scale: n(20),
            rate: n(24),
            start: n(28),
            unit: n(44),
            index: r.index.clone(),
        };
        if picture {
            s.unit = 0;
        }
        // Damage can make the rate absurd. The main header has the picture's too, and the sound
        // format its bytes in a second.
        let per_second = s.rate as f64 / s.scale.max(1) as f64;
        let fits = if picture { 1.0..=1000.0 } else { 0.5..=2e6 };
        if s.scale == 0 || !fits.contains(&per_second) {
            (s.scale, s.rate) = if picture {
                (p.step.clamp(1_000, 1_000_000), 1_000_000)
            } else {
                s.unit = s.unit.max(1);
                (
                    s.unit,
                    u32_at(&r.format, 8).unwrap_or(0).clamp(1_000, 6_000_000),
                )
            };
        }
        // A start of more than a minute is damage.
        if s.time(0) > 60 * SECOND as i64 {
            s.start = 0;
        }
        if picture {
            let f = &r.format;
            let kind: Code = f
                .get(16..20)
                .filter(|k| k.iter().any(|&b| b != 0) && f.len() >= 40)
                .or(h.get(4..8))
                .and_then(|k| k.try_into().ok())
                .unwrap_or_default();
            let size = |i: usize| (u32_at(f, i).unwrap_or(0) as i32).unsigned_abs();
            let d = codecs::Described {
                codec: "",
                private: f.get(40..).unwrap_or_default(),
                size: if code == *b"vids" {
                    (size(4), size(8))
                } else {
                    (0, 0)
                },
                rate: 0,
                channels: 0,
                bits: 0,
                sample,
            };
            s.kind = match codecs::fourcc_video(&kind, &d) {
                Some(v) => Kind::Video(Box::new(v)),
                None => Kind::Other(format!(
                    "video in the format {}",
                    kind.iter()
                        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
                        .collect::<String>()
                )),
            };
        } else if code == *b"auds" {
            // Frames may run across chunks when the stream counts bytes.
            let stream = s.unit > 0;
            s.kind = match codecs::wave_sound(&r.format, sample, stream) {
                None if sample.is_empty() => Kind::Empty,
                Some(a) => Kind::Sound(Box::new(a)),
                None if p.lost && r.format.is_empty() => Kind::Other(lost::UNNAMED.into()),
                None => Kind::Other(format!(
                    "sound in the format 0x{:04x}",
                    u16_at(&r.format, 0).unwrap_or(0)
                )),
            };
        }
        p.streams.push(s);
    }
    Ok(p)
}

impl Probe {
    fn picture(&self) -> Option<(usize, &Video)> {
        self.streams
            .iter()
            .enumerate()
            .find_map(|(i, s)| match &s.kind {
                Kind::Video(v) => Some((i, &**v)),
                _ => None,
            })
    }

    fn quicktime(&self) -> bool {
        self.picture().is_some_and(|v| v.1.quicktime())
            || self
                .streams
                .iter()
                .any(|s| matches!(&s.kind, Kind::Sound(a) if a.is_pcm()))
    }
}

/// One line of the index.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Entry {
    stream: usize,
    len: u64,
    /// Where the chunk's header was when the file was whole.
    at: u64,
    /// What [`Stream::counts`] adds up to before it.
    before: u64,
}

/// Reads the index of a file: OpenDML's when there is one, else `idx1`.
fn index(src: &(dyn ReadAt + Sync), p: &Probe) -> io::Result<Vec<Entry>> {
    let size = src.size();
    let mut out: Vec<Entry> = Vec::new();
    for (stream, s) in p.streams.iter().enumerate() {
        for &at in &s.index {
            if at + 32 > size {
                continue;
            }
            let h = src.read_vec(at, 32)?;
            let (n, base) = (u32_at(&h, 12).unwrap_or(0), u64_at(&h, 20).unwrap_or(0));
            let own = h[..2] == *b"ix" && h[8..10] == [2, 0] && h[11] == 1;
            let bytes = n as u64 * 8;
            if !own || at + 32 + bytes > size {
                continue;
            }
            for e in src.read_vec(at + 32, bytes as usize)?.chunks_exact(8) {
                let (o, len) = (u32_at(e, 0).unwrap_or(0), u32_at(e, 4).unwrap_or(0));
                out.push(Entry {
                    stream,
                    len: (len & 0x7fff_ffff) as u64,
                    at: (base + o as u64).saturating_sub(8),
                    before: 0,
                });
            }
        }
    }
    if out.is_empty() {
        out = idx1(src, p)?;
    }
    out.sort_by_key(|e| e.at);
    let mut count = vec![0u64; p.streams.len()];
    for e in &mut out {
        e.before = count[e.stream];
        count[e.stream] += p.streams[e.stream].counts(e.len);
    }
    Ok(out)
}

fn idx1(src: &(dyn ReadAt + Sync), p: &Probe) -> io::Result<Vec<Entry>> {
    let size = src.size();
    // Right after the list, or somewhere near the end when bytes are gone.
    let mut at = None;
    if let Some(e) = p.movi_end.map(|e| e + (e & 1)).filter(|&e| e + 8 < size) {
        at = (src.read_vec(e, 4)? == b"idx1").then_some(e);
    }
    if at.is_none() {
        let from = size.saturating_sub(64 << 20).max(p.movi);
        let tail = src.read_vec(from, (size - from) as usize)?;
        at = memchr::memmem::rfind(&tail, b"idx1").map(|i| from + i as u64);
    }
    let Some(at) = at else { return Ok(Vec::new()) };
    if at + 24 > size {
        return Ok(Vec::new());
    }
    let len = u32_at(&src.read_vec(at + 4, 4)?, 0).unwrap_or(0) as u64;
    let b = src.read_vec(at + 8, len.min(size - at - 8) as usize)?;
    let first = u32_at(&b, 8).unwrap_or(0) as u64;
    // Places count from the list's name, or from the start of the file.
    let base = if first < p.movi + 8 { p.movi + 8 } else { 0 };
    let mut out = Vec::new();
    for e in b.chunks_exact(16) {
        let code: Code = e[..4].try_into().expect("four bytes");
        let Some(stream) = stream_of(&code).filter(|&s| s < p.streams.len()) else {
            continue;
        };
        out.push(Entry {
            stream,
            len: u32_at(e, 12).unwrap_or(0) as u64,
            at: base + u32_at(e, 8).unwrap_or(0) as u64,
            before: 0,
        });
    }
    Ok(out)
}

/// The line of the index the first of `next` is, looking from `from` on. `shift`: how far the
/// chunks before were from where the index has them.
fn look_up(index: &[Entry], from: usize, next: &[Chunk], shift: i64) -> Option<usize> {
    if next.is_empty() {
        return None;
    }
    let fits = |k: usize| {
        next.iter().enumerate().all(|(i, c)| {
            index
                .get(k + i)
                .is_some_and(|e| Some(e.stream) == stream_of(&c.code) && e.len == c.len)
        })
    };
    (from..(index.len() + 1).saturating_sub(next.len()))
        .filter(|&k| fits(k))
        .min_by_key(|&k| (next[0].at as i64 - index[k].at as i64 - shift).abs())
}

// ---------------------------------------------------------------------------------------------
// Diagnosis and repair
// ---------------------------------------------------------------------------------------------

/// True when a header list and pictures, or a row of chunks, follow a damaged start.
pub fn find(src: &(dyn ReadAt + Sync)) -> bool {
    probe(src, None).is_ok_and(|p| p.picture().is_some() || p.lost && p.pictures)
}

/// Whether a healthy file gives the picture settings of `src`, whose header is gone.
pub(super) fn fits(src: &(dyn ReadAt + Sync), clip: &(dyn ReadAt + Sync)) -> io::Result<bool> {
    let p = probe(src, Some(clip))?;
    Ok(p.picture().is_some())
}

pub fn quicktime(src: &(dyn ReadAt + Sync)) -> Option<bool> {
    probe(src, None).ok().map(|p| p.quicktime())
}

pub fn examine(src: &(dyn ReadAt + Sync), limit: Duration) -> io::Result<Facts> {
    let started = Instant::now();
    let p = probe(src, None)?;
    let size = src.size();
    let mut f = Facts {
        quicktime: p.quicktime(),
        complete: true,
        ..Facts::default()
    };
    for s in &p.streams {
        match &s.kind {
            Kind::Video(v) if f.video.is_none() => {
                f.video = Some(VideoFacts {
                    fps: Some(s.rate as f64 / s.scale as f64),
                    ..v.facts()
                });
            }
            Kind::Sound(a) => f.audio.push(a.describe()),
            Kind::Other(what) if !s.picture => f.audio.push(what.clone()),
            _ => {}
        }
    }
    f.repairable = f.video.is_some();
    f.lost_settings = p.lost;
    if p.lost {
        f.problem(Problem::DamagedIndex, super::LOST_START);
        if !f.repairable {
            f.obstacle = Some(super::NEEDS_CLIP.into());
            return Ok(f);
        }
    }
    if !f.repairable {
        f.obstacle = Some(match p.streams.iter().find(|s| s.picture) {
            Some(Stream {
                kind: Kind::Other(what),
                ..
            }) => format!("it holds {what}, which FootageFix does not write yet"),
            _ if p.streams.is_empty() => {
                "its header, which holds the frame rate and the decoder settings, is damaged or \
                 missing"
                    .into()
            }
            _ => "no picture stream was found in it".into(),
        });
        return Ok(f);
    }
    let picture = p.picture();
    let mut reader = picture.map(|(i, v)| (i, v.reader()));
    let (mut holes, mut bytes, mut torn, mut bad, mut n) = (0u32, 0u64, 0u32, 0u64, 0u64);
    let (mut indexed, mut cut) = (false, false);
    let mut c = Chunks::new(src, p.movi, p.streams.len());
    while let Some(step) = c.next()? {
        match step {
            Step::Hole { at, bytes: b } if at + b >= size => {
                cut = true;
                bytes += b;
            }
            Step::Hole { bytes: b, .. } => {
                holes += 1;
                bytes += b;
            }
            Step::Other(x) => indexed |= x.code == *b"idx1" || x.code.starts_with(b"ix"),
            Step::Data {
                stream,
                chunk,
                whole,
                ..
            } => {
                if !whole && !c.cut {
                    torn += 1;
                }
                if let Some((_, r)) = reader.as_mut().filter(|r| r.0 == stream && whole) {
                    let v = c.w.get(chunk.data, chunk.len as usize)?;
                    if !v.is_empty() {
                        let mut broken = false;
                        let at = codecs::Stamp {
                            whole: true,
                            ..codecs::Stamp::default()
                        };
                        let _ = r.take(v, at, &mut |p| {
                            broken |= p.broken;
                            Ok(())
                        });
                        bad += broken as u64;
                    }
                }
            }
        }
        n += 1;
        if n % 1024 == 0 && started.elapsed() > limit {
            f.complete = false;
            break;
        }
    }
    let ended = p.riff_end.is_none_or(|e| e <= size + 1);
    let closed = p.frames > 0 && p.movi_end.is_some();
    if holes + torn > 0 {
        f.problem(
            Problem::DamagedData,
            format!(
                "It has {} place(s) where data is missing or overwritten ({:.1} KB).",
                holes.max(torn),
                bytes as f64 / 1e3
            ),
        );
    }
    if bad > 0 {
        f.problem(
            Problem::DamagedData,
            format!("The data of {bad} picture(s) is damaged."),
        );
    }
    if p.bad_start && !p.lost {
        f.problem(
            Problem::DamagedIndex,
            "The first bytes of the file are damaged.",
        );
    }
    if p.lost {
        if cut || c.cut {
            f.problem(Problem::CutOff, "The end of the file is missing.");
        }
    } else if !closed && !indexed && f.complete {
        f.problem(
            Problem::Unfinished,
            "The recording was never finished: its length and its index were not written.",
        );
    } else if c.cut || !ended {
        f.problem(Problem::CutOff, "The end of the file is missing.");
    } else if f.complete && (!indexed || cut) {
        f.problem(Problem::DamagedIndex, "Its index is missing or damaged.");
    }
    if !f.complete {
        f.notes.push(format!(
            "The file is large: {:.0} % of it was checked for damage. A repair reads all of it.",
            c.pos as f64 / size.max(1) as f64 * 100.0
        ));
    }
    Ok(f)
}

/// Where a stream's row of chunks stands.
struct Reader {
    feed: Feed,
    /// Units (or bytes) before the next chunk.
    count: u64,
    gap: bool,
    /// The next sound needs a time of its own.
    stamp: bool,
}

enum Feed {
    Video(Box<codecs::VideoReader>),
    Sound(Box<codecs::SoundReader>, usize),
    None,
}

pub fn rebuild(src: &(dyn ReadAt + Sync), out: &Path, job: &mut Job) -> Result<Rebuilt> {
    let io = |e| Error::io("cannot read the recording".to_string(), e);
    let p = probe(src, job.clip).map_err(io)?;
    let Some((picture, video)) = p.picture() else {
        return Err(Error::Unsupported(
            "No picture stream that FootageFix can write was found in the file.".into(),
        ));
    };
    let quicktime = p.quicktime();
    let mut b = Builder::create(out, quicktime, Clock::NANOS)?;
    let mut losses = Vec::new();
    let mut notes = Vec::new();
    let mut readers = Vec::new();
    for (i, s) in p.streams.iter().enumerate() {
        let feed = match &s.kind {
            Kind::Video(v) if i == picture => Feed::Video(Box::new(v.reader())),
            Kind::Video(_) => {
                losses.push(super::left_out("second picture stream"));
                Feed::None
            }
            Kind::Sound(a) => {
                notes.extend(a.note());
                Feed::Sound(
                    Box::new(a.reader()),
                    b.add_sound_track(a.kind(quicktime), Clock::NANOS),
                )
            }
            Kind::Other(what) => {
                losses.push(super::left_out(what));
                Feed::None
            }
            Kind::Empty => Feed::None,
        };
        readers.push(Reader {
            feed,
            count: 0,
            gap: false,
            stamp: true,
        });
    }

    let index = index(src, &p).map_err(io)?;
    let size = src.size();
    let mut c = Chunks::new(src, p.movi, p.streams.len());
    let mut unread = 0;
    let mut shown = 0;
    // The line of the index that comes next, and how far the chunks are from their places.
    let (mut line, mut shift) = (0usize, 0i64);
    // Where the stretch without a time starts, and the time before it.
    let mut lost: Option<u64> = p.lost.then_some(p.movi);
    // The time of the first chunk behind a lost start, when the index knows it.
    let mut begins = None;
    let mut guessed = false;
    let mut read = 0u64;
    let time = |r: &[Reader], i: usize| p.streams[i].time_of(r[i].count);
    while let Some(step) = c.next().map_err(io)? {
        if c.pos.saturating_sub(shown) > 16 << 20 {
            shown = c.pos;
            (job.progress)("reading", shown, size);
            if job.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
        }
        let (stream, chunk, whole, end) = match step {
            Step::Hole { at, bytes } => {
                unread += bytes;
                lost.get_or_insert(at);
                if at + bytes >= size {
                    b.cut_off(true);
                }
                continue;
            }
            Step::Other(_) => continue,
            Step::Data {
                stream,
                chunk,
                whole,
                end,
            } => (stream, chunk, whole, end),
        };
        if let Some(from) = lost.take() {
            // Which chunk is this?
            let here = c.pos;
            c.pos = chunk.at;
            let next = c.ahead(LOOK_UP).map_err(io)?;
            c.pos = here;
            let found = look_up(&index, line, &next, shift).or_else(|| {
                // The chunks after this one may be damaged too.
                look_up(&index, line, &next[..next.len().min(1)], shift)
                    .filter(|&k| index[k].at as i64 + shift == chunk.at as i64)
            });
            match found {
                Some(k) => {
                    line = k;
                    shift = chunk.at as i64 - index[k].at as i64;
                    for (i, r) in readers.iter_mut().enumerate() {
                        if let Some(e) = index[k..].iter().find(|e| e.stream == i) {
                            r.count = e.before;
                        }
                    }
                    if p.lost && read == 0 {
                        begins = Some(time(&readers, picture));
                    }
                }
                None => {
                    // As much time as the bytes would hold at the rate so far.
                    let past = time(&readers, picture).max(1) as f64;
                    let gone = chunk.at.saturating_sub(from) as f64 * past / read.max(1) as f64;
                    for (r, s) in readers.iter_mut().zip(&p.streams) {
                        let units = gone / 1e9 * s.rate as f64 / s.scale as f64;
                        r.count += units.round() as u64 * s.unit.max(1) as u64;
                    }
                    guessed |= read > 0;
                }
            }
            readers.iter_mut().for_each(|r| {
                r.gap = true;
                r.stamp = true;
            });
        }
        read = chunk.at + chunk.len - p.movi;
        let s = &p.streams[stream];
        let at = time(&readers, stream);
        let r = &mut readers[stream];
        r.count += s.counts(chunk.len);
        if index
            .get(line)
            .is_some_and(|e| e.stream == stream && e.len == chunk.len)
        {
            line += 1;
        }
        if !whole {
            // What stands after it is found anew.
            if end < size {
                lost = Some(end);
            } else {
                b.cut_off(true);
            }
        }
        // An empty chunk: the picture before is shown again.
        if chunk.len == 0 {
            continue;
        }
        let v =
            c.w.get(chunk.data, end.saturating_sub(chunk.data) as usize)
                .map_err(io)?;
        let gap = std::mem::take(&mut r.gap);
        match &mut r.feed {
            Feed::Video(reader) => {
                let stamp = codecs::Stamp {
                    pts: None,
                    dts: Some(at),
                    key: false,
                    whole,
                    gap,
                    source: chunk.at,
                };
                reader.take(v, stamp, &mut |p: &Picture| b.picture(p))?;
            }
            Feed::Sound(reader, track) => {
                let stamp = std::mem::take(&mut r.stamp).then_some(at);
                if whole || matches!(&s.kind, Kind::Sound(a) if a.is_pcm()) {
                    reader.take(v, stamp, gap, chunk.at, *track, &mut b)?;
                }
                if !whole {
                    r.gap = true;
                    r.stamp = true;
                }
            }
            Feed::None => {}
        }
    }
    (job.progress)("reading", size, size);
    b.cut_off(c.cut);
    for r in &mut readers {
        if let Feed::Sound(reader, track) = &mut r.feed {
            reader.finish(*track, &mut b)?;
        }
    }
    let Feed::Video(reader) = &mut readers[picture].feed else {
        unreachable!("made above");
    };
    reader.finish(&mut |p: &Picture| b.picture(p))?;
    let mut track = reader.track(quicktime)?;
    let s = &p.streams[picture];
    track.fps = Some(s.rate as f64 / s.scale as f64);
    let mut built = super::finish(&mut b, &track, out, job)?;
    if p.lost {
        let loss = match begins {
            Some(t) => super::lost_seconds(t as f64 / 1e9, p.movi, size, &mut built),
            None => Some(super::lost_start(p.movi, size, &mut built.expected_seconds)),
        };
        losses.splice(0..0, loss);
        if p.rate_guessed {
            losses.push(
                Loss::new(
                    None,
                    "The frame rate was stored only at the lost start. It was worked out from the \
                     sound, or guessed: the picture may play at the wrong speed.",
                )
                .kind(LossKind::Timing),
            );
        }
    }
    if guessed {
        notes.push(
            "The file's index is gone, so the time that is missing at the damaged places is \
             estimated from their size. This is a guess: what follows them may play a little \
             early or late."
                .into(),
        );
    }
    notes.extend(video.note());
    built.losses.extend(losses);
    built.notes.extend(notes);
    Ok(Rebuilt {
        built,
        quicktime,
        unread_bytes: unread,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(stream: u8, len: u64, at: u64) -> Chunk {
        Chunk {
            code: [b'0', b'0' + stream, b'd', b'c'],
            list: None,
            at,
            data: at + 8,
            len,
        }
    }

    #[test]
    fn chunks_after_damage_are_found_in_the_index() {
        let sizes = [100, 50, 120, 50, 130, 50, 100, 50, 120, 50, 140, 50];
        let mut at = 0;
        let index: Vec<Entry> = sizes
            .iter()
            .enumerate()
            .map(|(i, &len)| {
                at += len + 8;
                Entry {
                    stream: i % 2,
                    len,
                    at: at - len - 8,
                    before: 0,
                }
            })
            .collect();
        let next = |k: usize, shift: i64| -> Vec<Chunk> {
            (k..k + 3)
                .map(|i| {
                    let e = index[i];
                    chunk(e.stream as u8, e.len, (e.at as i64 + shift) as u64)
                })
                .collect()
        };
        // Lengths tell, and where they repeat, the place.
        assert_eq!(look_up(&index, 2, &next(4, 0), 0), Some(4));
        assert_eq!(look_up(&index, 0, &next(6, 0), 0), Some(6));
        assert_eq!(look_up(&index, 3, &next(8, -90), 0), Some(8));
        assert_eq!(look_up(&index, 0, &[chunk(0, 999, 0)], 0), None);
    }

    #[test]
    fn stream_numbers() {
        assert_eq!(stream_of(b"00dc"), Some(0));
        assert_eq!(stream_of(b"01wb"), Some(1));
        assert_eq!(stream_of(b"0adb"), Some(10));
        assert_eq!(stream_of(b"JUNK"), None);
    }
}
