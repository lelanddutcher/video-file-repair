//! MXF recordings: Sony XDCAM and XAVC, Canon XF, Panasonic P2, Avid and ProRes recorders.
//!
//! An MXF file (SMPTE ST 377-1) is a row of KLV units: a 16-byte key that names the unit, its
//! length, its value. A partition pack starts each part of the file. The header partition holds
//! the metadata, body partitions hold the pictures and the sound, and the footer partition,
//! written last, holds the index. A camera that loses power leaves a file without a footer and
//! with an open header. The pictures and the sound are there, each in its own unit.
//!
//! Two layouts are in use. **Frame-wrapped** (OP1a cameras): one *content package* per frame, a
//! small system unit, one picture, the sound of that frame. **Clip-wrapped** (OPAtom: P2, Avid):
//! one unit holds a whole stream.
//!
//! What a stream is comes from its own bytes, not from the metadata, which may be missing. The
//! metadata gives the frame rate and the sound format. Without it both are worked out from the
//! sizes, and the report says that they are a guess.
//!
//! | Damage | How it is seen | What follows |
//! |---|---|---|
//! | No footer, open header | The partition packs | Nothing is lost; the new file has an index |
//! | A block overwritten or missing | No key where a unit should start | Search for the next key; the frame counter in the system unit says how many frames are gone |
//! | The file is cut off | The last unit is not complete | The unfinished picture is left out |
//! | Header damaged | No metadata sets | Formats from the streams and their sizes |

use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use memchr::memmem;

use crate::error::{Error, Result};
use crate::pipeline::{Loss, LossKind};
use crate::read_at::ReadAt;

use super::avci;
use super::build::{Builder, Clock, SoundKind, Timecode};
use super::entries::Pcm;
use super::intra::{self, Intra};
use super::video::{self, Picture};
use super::{Facts, Job, Problem, Rebuilt};

/// Every key starts with these bytes.
const LABEL: [u8; 4] = [0x06, 0x0e, 0x2b, 0x34];
const PARTITION: [u8; 9] = [0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01];
const ELEMENT: [u8; 8] = [0x01, 0x02, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01];
const READ: usize = 4 << 20;
/// Largest picture unit that is read whole; a larger one holds many pictures.
const MAX_FRAME: u64 = 96 << 20;
/// Bytes at the start and the end that are searched for metadata.
const PROBE: u64 = 16 << 20;
/// Content packages the probe looks at.
const PROBE_PACKAGES: usize = 60;
/// Longest loss, in seconds, that the frame counter is believed for.
const MAX_LOST: i64 = 600;

// ---------------------------------------------------------------------------------------------
// Units
// ---------------------------------------------------------------------------------------------

/// One KLV unit.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Unit {
    /// The key behind [`LABEL`].
    key: [u8; 12],
    at: u64,
    /// Where the value starts, and its length inside the file.
    data: u64,
    len: u64,
    /// The next unit starts where this one ends.
    whole: bool,
    /// The length it gives itself.
    stated: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Item {
    System,
    Picture,
    Sound,
    Data,
}

impl Unit {
    /// What an essence unit holds.
    fn item(&self) -> Option<Item> {
        if self.key[1..4] == [0x05, 0x01, 0x01] && self.key[4..8] == [0x0d, 0x01, 0x03, 0x01] {
            return matches!(self.key[8], 0x04 | 0x14).then_some(Item::System);
        }
        if self.key[..2] != ELEMENT[..2] || self.key[3..8] != ELEMENT[3..] {
            return None;
        }
        match self.key[8] {
            0x05 | 0x15 | 0x18 => Some(Item::Picture),
            0x06 | 0x16 => Some(Item::Sound),
            _ => Some(Item::Data),
        }
    }

    /// The stream it belongs to: what the metadata calls the track number.
    fn number(&self) -> u32 {
        u32::from_be_bytes(self.key[8..].try_into().unwrap_or_default())
    }

    fn partition(&self) -> Option<u8> {
        (self.key[..9] == PARTITION && matches!(self.key[9], 2..=4)).then_some(self.key[9])
    }

    fn metadata(&self) -> bool {
        // Index segments included.
        self.key[..2] == [0x02, 0x53] && self.key[4..6] == [0x0d, 0x01]
    }
}

/// Whether the 12 bytes after the label name something MXF files hold.
fn plausible(k: &[u8]) -> bool {
    matches!(
        (k[0], k[1]),
        (0x01, 0x01 | 0x02) | (0x02, 0x02..=0x7f) | (0x04, 0x01)
    ) && matches!(k[2], 0x01 | 0x02)
        && matches!(k[4], 0x01..=0x0f)
}

/// The length of a value: `(length, bytes it takes)`.
fn ber(b: &[u8]) -> Option<(u64, usize)> {
    let first = *b.first()?;
    if first < 0x80 {
        return Some((first as u64, 1));
    }
    let n = (first & 0x7f) as usize;
    if n == 0 || n > 8 {
        return None;
    }
    let v = b.get(1..1 + n)?;
    Some((v.iter().fold(0u64, |a, &x| a << 8 | x as u64), 1 + n))
}

enum Step {
    Unit(Unit),
    /// Bytes that are not units.
    Hole {
        at: u64,
        bytes: u64,
    },
}

/// Walks the units of a file, finding the next key after damage.
struct Units<'a> {
    src: &'a (dyn ReadAt + Sync),
    size: u64,
    pos: u64,
}

impl<'a> Units<'a> {
    fn new(src: &'a (dyn ReadAt + Sync), pos: u64) -> Self {
        Units {
            src,
            size: src.size(),
            pos,
        }
    }

    fn read(&self, at: u64, n: usize) -> io::Result<Vec<u8>> {
        let n = n.min(self.size.saturating_sub(at) as usize);
        let mut b = vec![0; n];
        self.src.read_exact_at(&mut b, at)?;
        Ok(b)
    }

    /// The unit at `at`, its length not checked.
    fn unit_at(&self, at: u64) -> io::Result<Option<Unit>> {
        let b = self.read(at, 25)?;
        if b.len() < 17 || b[..4] != LABEL || !plausible(&b[4..16]) {
            return Ok(None);
        }
        Ok(ber(&b[16..]).map(|(len, n)| Unit {
            key: b[4..16].try_into().unwrap_or_default(),
            at,
            data: at + 16 + n as u64,
            len,
            whole: true,
            stated: len,
        }))
    }

    /// The next place in `from..to` where a unit starts. `partition`: only a partition pack.
    fn search(&self, from: u64, to: u64, partition: bool) -> io::Result<Option<u64>> {
        let finder = memmem::Finder::new(&LABEL);
        let mut at = from;
        while at < to {
            let b = self.read(at, READ.min((to - at) as usize + 16))?;
            for i in finder.find_iter(&b) {
                let p = at + i as u64;
                if p >= to {
                    break;
                }
                let Some(u) = self.unit_at(p)? else { continue };
                if partition && u.partition().is_none() {
                    continue;
                }
                // A real unit is followed by another one, or by the end of the file, or it is
                // one that damage may have cut: pictures and sound.
                let end = u.data.saturating_add(u.len);
                if end >= self.size {
                    if u.item().is_some() || end == self.size {
                        return Ok(Some(p));
                    }
                } else if u.item().is_some() || self.unit_at(end)?.is_some() {
                    return Ok(Some(p));
                }
            }
            if b.len() < READ {
                break;
            }
            at += (b.len() - 16) as u64;
        }
        Ok(None)
    }

    fn next(&mut self) -> io::Result<Option<Step>> {
        if self.pos >= self.size {
            return Ok(None);
        }
        let Some(mut u) = self.unit_at(self.pos)? else {
            let at = self.pos;
            self.pos = self.search(at + 1, self.size, false)?.unwrap_or(self.size);
            return Ok(Some(Step::Hole {
                at,
                bytes: self.pos - at,
            }));
        };
        let end = u.data.saturating_add(u.len);
        let essence = matches!(u.item(), Some(Item::Picture | Item::Sound | Item::Data));
        if essence && u.len == 0 && u.data < self.size && self.unit_at(end)?.is_none() {
            // The length of a clip is written when the recording stops: this one never did.
            let to = self.search(u.data, self.size, true)?.unwrap_or(self.size);
            u.len = to - u.data;
            u.whole = to < self.size;
            self.pos = to;
            return Ok(Some(Step::Unit(u)));
        }
        if end >= self.size {
            if end > self.size {
                u.whole = false;
                u.len = self.size.saturating_sub(u.data);
                if let Some(p) = self.search(u.data, self.size, false)? {
                    // Its length is wrong, or bytes are missing in it.
                    u.len = p - u.data;
                    self.pos = p;
                    return Ok(Some(Step::Unit(u)));
                }
            }
            self.pos = self.size;
            return Ok(Some(Step::Unit(u)));
        }
        self.pos = end;
        if self.unit_at(end)?.is_none() {
            u.whole = false;
            // Bytes missing inside this unit bring the next one nearer.
            if let Some(p) = self.search(u.data, end, false)? {
                u.len = p - u.data;
                self.pos = p;
            }
        }
        Ok(Some(Step::Unit(u)))
    }
}

// ---------------------------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------------------------

/// A partition pack (ST 377-1, 7.1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Partition {
    /// 2 header, 3 body, 4 footer.
    kind: u8,
    /// 1 open and incomplete, 2 closed and incomplete, 3 open and complete, 4 closed and complete.
    status: u8,
    footer: u64,
    index_bytes: u64,
    index_sid: u32,
}

fn be(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |a, &x| a << 8 | x as u64)
}

fn partition(u: &Unit, v: &[u8]) -> Option<Partition> {
    Some(Partition {
        kind: u.partition()?,
        status: u.key[10],
        footer: be(v.get(24..32)?),
        index_bytes: be(v.get(40..48)?),
        index_sid: be(v.get(48..52)?) as u32,
    })
}

/// What a descriptor says about one stream.
#[derive(Clone, Debug, Default, PartialEq)]
struct Descriptor {
    /// 2 picture, 3 sound, 0 unknown.
    what: u8,
    track: Option<u32>,
    duration: Option<u64>,
    /// How the picture is coded (a universal label).
    coding: Option<[u8; 16]>,
    width: Option<u32>,
    height: Option<u32>,
    bits: Option<u32>,
    rate: Option<u32>,
    channels: Option<u32>,
    align: Option<u32>,
    compressed_sound: bool,
}

#[derive(Clone, Debug, Default)]
struct Metadata {
    /// Track id, track number, frames per second as a fraction.
    tracks: Vec<(u32, u32, (u32, u32))>,
    descriptors: Vec<Descriptor>,
    /// The start: frame number, frames per second, drop-frame.
    timecode: Option<Timecode>,
    /// Bytes per frame, when the index says that all frames have one size.
    unit_bytes: Option<u64>,
    /// Sets read.
    sets: u32,
}

impl Metadata {
    /// Reads one set: two-byte tags with two-byte lengths.
    fn set(&mut self, key: &[u8; 12], v: &[u8]) {
        let mut d = Descriptor::default();
        let mut track = (None, 0, None);
        let mut code = (None, None, false);
        let mut i = 0;
        while let Some(h) = v.get(i..i + 4) {
            let tag = u16::from_be_bytes([h[0], h[1]]);
            let n = u16::from_be_bytes([h[2], h[3]]) as usize;
            let Some(b) = v.get(i + 4..i + 4 + n) else {
                break;
            };
            i += 4 + n;
            let int = || (n <= 8).then(|| be(b));
            let small = || int().map(|x| x.min(u32::MAX as u64) as u32);
            match tag {
                0x1501 => code.0 = small(),
                0x1502 => code.1 = small().filter(|b| (1..=240).contains(b)),
                0x1503 => code.2 = int() == Some(1),
                0x4801 => track.0 = small(),
                0x4804 => track.1 = small().unwrap_or(0),
                0x4b01 if n == 8 => track.2 = Some((be(&b[..4]) as u32, be(&b[4..]) as u32)),
                0x3006 => d.track = small(),
                0x3002 => d.duration = int().filter(|&x| x < 1 << 40),
                0x3201 => {
                    d.what = 2;
                    d.coding = b.try_into().ok();
                }
                0x3203 => {
                    d.what = 2;
                    d.width = small();
                }
                0x3202 => {
                    d.what = 2;
                    d.height = small();
                }
                0x3d01 => {
                    d.what = 3;
                    d.bits = small();
                }
                0x3d03 if n == 8 => {
                    d.what = 3;
                    let (a, b) = (be(&b[..4]), be(&b[4..]));
                    d.rate = (b > 0).then(|| (a / b) as u32);
                }
                0x3d07 => {
                    d.what = 3;
                    d.channels = small();
                }
                0x3f05 if key[10] == 0x10 => {
                    self.unit_bytes = self.unit_bytes.or(int().filter(|&x| x > 0));
                }
                0x3d0a => d.align = small(),
                // Anything but uncompressed sound.
                0x3d06 if n == 16 => d.compressed_sound = b[8..12] == [4, 2, 2, 2],
                _ => {}
            }
        }
        // Index segments (0d 01 02) do not describe the streams.
        self.sets += (key[6] == 1) as u32;
        // 0x3b: a timeline track. 0x44 only lists other descriptors.
        match key[10] {
            0x3b => {
                if let (Some(id), Some(r)) = (track.0, track.2) {
                    let t = (id, track.1, r);
                    if r.0 > 0 && r.1 > 0 && !self.tracks.contains(&t) {
                        self.tracks.push(t);
                    }
                }
            }
            0x44 => {}
            // Several packages have a timecode; an unset one starts at 0.
            0x14 => {
                if let (Some(start), Some(base), _) = code {
                    if self.timecode.is_none_or(|t| t.start == 0) {
                        self.timecode = Some(Timecode {
                            start,
                            base,
                            drop: code.2,
                        });
                    }
                }
            }
            _ if d.what > 0 => {
                // A later partition repeats the set, with the length filled in.
                match self
                    .descriptors
                    .iter_mut()
                    .find(|x| x.what == d.what && x.track == d.track)
                {
                    Some(x) => *x = d,
                    None => self.descriptors.push(d),
                }
            }
            _ => {}
        }
    }

    fn descriptor(&self, number: u32, what: u8) -> Option<&Descriptor> {
        let ids = || self.tracks.iter().filter(|t| t.1 == number).map(|t| t.0);
        self.descriptors
            .iter()
            .find(|d| d.what == what && d.track.is_some_and(|t| ids().any(|i| i == t)))
            .or_else(|| {
                // One stream of a kind needs no link.
                let mut all = self.descriptors.iter().filter(|d| d.what == what);
                let first = all.next()?;
                all.all(|d| {
                    Descriptor {
                        track: first.track,
                        ..d.clone()
                    } == *first
                })
                .then_some(first)
            })
    }

    /// Frames per second of the pictures.
    fn rate(&self, number: u32) -> Option<(u32, u32)> {
        let sane = |r: &(u32, u32)| (1.0..=1000.0).contains(&(r.0 as f64 / r.1 as f64));
        self.tracks
            .iter()
            .filter(|t| t.1 == number && number != 0)
            .chain(&self.tracks)
            .map(|t| t.2)
            .find(sane)
    }
}

// ---------------------------------------------------------------------------------------------
// The streams
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    /// Units with start codes: H.264, HEVC, MPEG-2.
    Coded(video::Codec),
    /// Pictures that stand alone.
    Intra(Intra),
    Pcm(Pcm),
    /// Eight channels in 32-bit words (SMPTE ST 331, XDCAM IMX): the channels in use.
    Aes3 {
        mask: u8,
        rate: u32,
    },
    Other(String),
}

#[derive(Clone, Debug)]
struct Stream {
    number: u32,
    item: Item,
    kind: Kind,
    /// One unit holds the whole stream.
    clip: bool,
}

/// What a look at the start and the end of a file found.
struct Probe {
    streams: Vec<Stream>,
    meta: Metadata,
    /// Frames per second of the pictures.
    rate: (u32, u32),
    /// The number that counts the content packages goes up by one each time.
    counted: bool,
    info: video::VideoInfo,
    /// Length of the recording in frames, from closed metadata.
    total: Option<u64>,
    /// Decoder settings the stream leaves out.
    sets: Vec<u8>,
    /// Frames of a clip that all have this size.
    frame_size: Option<u64>,
    notes: Vec<String>,
}

impl Probe {
    fn picture(&self) -> Option<&Stream> {
        self.streams
            .iter()
            .find(|s| s.item == Item::Picture && !matches!(s.kind, Kind::Other(_)))
    }
}

/// The frame counter of a system unit (ST 326), when `v` is one.
fn package_count(u: &Unit, v: &[u8]) -> Option<u16> {
    (u.item() == Some(Item::System) && u.key[8..11] == [u.key[8], 0x01, 0x01] && v.len() >= 23)
        .then(|| u16::from_be_bytes([v[5], v[6]]))
}

/// Groups units into content packages: a new one starts at a system unit, or when a stream
/// comes for the second time.
#[derive(Default)]
struct Packages {
    seen: Vec<u32>,
}

impl Packages {
    fn starts(&mut self, u: &Unit, item: Item) -> bool {
        let n = u.number();
        // Two system units (one with metadata) stand at the start of a package.
        let first = u.key[8..11] == [u.key[8], 0x01, 0x01];
        let new = self.seen.is_empty()
            || if item == Item::System {
                first
            } else {
                self.seen.contains(&n)
            };
        if new {
            self.seen.clear();
        }
        self.seen.push(n);
        new
    }
}

fn sniff_picture(v: &[u8]) -> Option<Kind> {
    if let Some(i) = Intra::read(v) {
        return Some(Kind::Intra(i));
    }
    // Zero bytes may stand before a start code.
    let zeros = v.iter().take(64).take_while(|&&b| b == 0).count();
    if (2..64).contains(&zeros) && v.get(zeros) == Some(&1) {
        let v = &v[zeros - 2..];
        return video::guess_codec(v)
            .or_else(|| avci::last_slice(v).map(|_| video::Codec::Avc))
            .map(Kind::Coded);
    }
    let what = if v.starts_with(&[0xff, 0x4f, 0xff, 0x51]) {
        "JPEG 2000 video"
    } else if v.starts_with(&[0xff, 0xd8, 0xff]) {
        "Motion JPEG video"
    } else {
        return None;
    };
    Some(Kind::Other(what.into()))
}

/// The sound format of a stream from its descriptor.
fn described_sound(d: &Descriptor) -> Option<Kind> {
    if d.compressed_sound {
        return Some(Kind::Other("compressed sound".into()));
    }
    let rate = d.rate.filter(|r| (4_000..=384_000).contains(r))?;
    let channels = d.channels.filter(|c| (1..=64).contains(c)).or(Some(1))?;
    let bits = d
        .align
        .filter(|a| *a > 0 && a % channels == 0 && (1..=4).contains(&(a / channels)))
        .map(|a| a / channels * 8)
        .or(d.bits.map(|b| b.div_ceil(8) * 8))
        .filter(|b| matches!(b, 8 | 16 | 24 | 32))?;
    Some(Kind::Pcm(Pcm {
        rate,
        channels: channels as u16,
        bits: bits as u16,
        big_endian: false,
        float: false,
    }))
}

const RATES: [(u32, u32); 9] = [
    (25, 1),
    (30_000, 1001),
    (24_000, 1001),
    (50, 1),
    (60_000, 1001),
    (24, 1),
    (30, 1),
    (60, 1),
    (15, 1),
];

/// The frame rate and the bytes of one sound sample, from the bytes per frame of 48 kHz sound.
/// `rate` is given when it is known.
fn guess_sound(bytes: f64, rate: Option<(u32, u32)>, fast: bool) -> Option<((u32, u32), u32)> {
    let mut rates = rate.map_or(RATES.to_vec(), |r| vec![r]);
    if fast && rate.is_none() {
        rates.retain(|r| r.0 / r.1 > 40);
    }
    // Cameras write one channel per stream, with 24 or 16 bits.
    for block in [3u32, 2, 6, 4, 8, 12, 24, 32] {
        for &r in &rates {
            let want = 48_000.0 * r.1 as f64 / r.0 as f64 * block as f64;
            if (bytes - want).abs() <= want * 2e-4 {
                return Some((r, block));
            }
        }
    }
    None
}

/// Reads the start and the end of the file.
fn probe(src: &(dyn ReadAt + Sync)) -> io::Result<Probe> {
    let mut units = Units::new(src, 0);
    let mut meta = Metadata::default();
    let mut packages = Packages::default();
    let mut found: Vec<(u32, Item, Unit, Vec<u8>, u64, u32)> = Vec::new();
    let mut counts: Vec<u16> = Vec::new();
    let mut n = 0;
    let mut coded: Option<video::Splitter> = None;
    // Damage at the start must not hide the streams: go on until some packages were read.
    while n <= PROBE_PACKAGES {
        let u = match units.next()? {
            None => break,
            Some(Step::Hole { .. }) => {
                if !counts.is_empty() {
                    counts.clear();
                }
                continue;
            }
            Some(Step::Unit(u)) => u,
        };
        if u.metadata() && u.len < 1 << 20 {
            meta.set(&u.key, &units.read(u.data, u.len as usize)?);
            continue;
        }
        let Some(item) = u.item() else { continue };
        if packages.starts(&u, item) {
            n += 1;
        }
        if item == Item::System {
            let v = units.read(u.data, u.len.min(64) as usize)?;
            counts.extend(package_count(&u, &v));
            continue;
        }
        let number = u.number();
        let first = !found.iter().any(|f| f.0 == number);
        if first && found.len() < 64 && u.len > 0 {
            let v = units.read(u.data, u.len.min(4 << 20) as usize)?;
            found.push((number, item, u, v, 0, 0));
        }
        if let Some(f) = found.iter_mut().find(|f| f.0 == number) {
            if u.whole {
                f.4 += u.len;
                f.5 += 1;
            }
            // A first unit that is damaged says little: take the next one.
            if item == Item::Picture && !first && sniff_picture(&f.3).is_none() && f.5 < 30 {
                f.2 = u;
                f.3 = units.read(u.data, u.len.min(4 << 20) as usize)?;
            }
        }
        if item == Item::Picture && u.len < MAX_FRAME {
            let known = coded.as_ref().is_some_and(|c| c.info().width > 0);
            if !known {
                let v = units.read(u.data, u.len.min(4 << 20) as usize)?;
                if let Some(Kind::Coded(c)) = sniff_picture(&v) {
                    let s = coded.get_or_insert_with(|| video::Splitter::new(c));
                    s.push(&v);
                    s.flush(true);
                    while s.next_picture().is_some() {}
                }
            }
        }
    }
    // The footer repeats the metadata, with the length filled in.
    if let Some(at) = tail_partition(src)? {
        let mut t = Units::new(src, at);
        while let Some(s) = t.next()? {
            if let Step::Unit(u) = s {
                if u.metadata() && u.len < 1 << 20 {
                    meta.set(&u.key, &t.read(u.data, u.len as usize)?);
                }
            }
        }
    }

    let mut notes = Vec::new();
    let mut streams = Vec::new();
    let mut info = video::VideoInfo::default();
    let mut frame_size = None;
    let mut sets = Vec::new();
    // 720-line AVC-Intra has 50 or 60 pictures a second.
    let mut fast = false;
    // The frame rate as the sound per frame tells it.
    let heard = found
        .iter()
        .filter(|f| f.1 == Item::Sound && f.5 > 3)
        .find_map(|f| guess_sound(f.4 as f64 / f.5 as f64, None, false))
        .map(|g| g.0);
    let mut stated = None;
    for (number, item, unit, v, _, _) in &found {
        if *item != Item::Picture {
            continue;
        }
        let kind = sniff_picture(v).unwrap_or_else(|| {
            let d = meta.descriptor(*number, 2);
            Kind::Other(match d.and_then(|d| d.coding) {
                Some(c) => format!("an unknown picture format (coding {})", hex(&c[8..])),
                None => "an unknown picture format".into(),
            })
        });
        // The type byte of a clip-wrapped unit, or a unit that holds more than one picture.
        let mut clip = unit.key[8] != 0x05 && matches!(unit.key[10], 0x06 | 0x09 | 0x0d);
        match &kind {
            Kind::Intra(i) => {
                info = i.info();
                let one = match i.stated_len(v) {
                    Some(n) => Some(n as u64),
                    None => {
                        let end = (unit.data + unit.len).min(unit.data + PROBE);
                        intra::search(src, unit.data + 1, end)?.map(|p| p - unit.data)
                    }
                };
                clip = one.is_some_and(|n| n * 2 <= unit.len);
                if clip && i.fixed_size() {
                    frame_size = one;
                }
            }
            Kind::Coded(c) => {
                // Some writers name a clip-wrapped unit as if it held one frame.
                clip = clip || unit.len >= MAX_FRAME || many_pictures(*c, v);
                if clip {
                    frame_size = meta
                        .unit_bytes
                        .filter(|&n| n > 1000 && unit.len >= n)
                        .or_else(|| even_pictures(v));
                }
                let known = coded.as_ref().filter(|c| c.info().width > 0);
                if let Some(c) = known {
                    info = c.info().clone();
                } else if *c == video::Codec::Avc {
                    let one = frame_size.unwrap_or(unit.len);
                    let v = &v[..v.len().min(one as usize)];
                    if let (Some(last), true) = (avci::last_slice(v), info.width == 0) {
                        let d = meta.descriptor(*number, 2);
                        let rate = meta.rate(*number).or(heard);
                        let ntsc = rate.is_some_and(|r| r.1 == 1001);
                        let (mode, sure) = intra_mode(d, last, ntsc);
                        fast = mode.lines == 720;
                        sets = mode.sets();
                        let mut s = video::Splitter::new(*c);
                        s.push(&sets);
                        s.flush(true);
                        info = s.info().clone();
                        // Its own frame rate stands in the metadata.
                        info.fps = None;
                        if !sure {
                            notes.push(
                                "The recording leaves out its AVC-Intra settings, and the file no \
                                 longer says which ones it used. The ones that fit its frame size \
                                 are used; this is a guess."
                                    .into(),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
        stated = stated.or(info.fps);
        streams.push(Stream {
            number: *number,
            item: *item,
            kind,
            clip,
        });
    }
    let picture = streams.iter().map(|s| s.number).next().unwrap_or(0);
    let mut rate = meta.rate(picture).or_else(|| {
        stated.and_then(|f| {
            RATES
                .into_iter()
                .find(|r| (r.0 as f64 / r.1 as f64 / f - 1.0).abs() < 2e-4)
        })
    });
    let packages = n.max(1) as u32;
    for (number, item, _, v, bytes, units) in &found {
        if *item != Item::Sound {
            continue;
        }
        let per_package = *bytes as f64 / (*units).max(1) as f64;
        let clip = v.len() > 4
            && (number.to_be_bytes()[0] == 0x16 && matches!(number.to_be_bytes()[2], 0x02 | 0x04)
                || *units < 2 && packages > 4);
        let kind = if v.len() > 4 && number.to_be_bytes()[0] == 0x06 && {
            number.to_be_bytes()[2] == 0x10 && (v.len() - 4) % 32 == 0
        } {
            Kind::Aes3 {
                mask: if v[3] == 0 { 0xff } else { v[3] },
                rate: 48_000,
            }
        } else if let Some(k) = meta.descriptor(*number, 3).and_then(described_sound) {
            k
        } else if let Some((r, block)) = (!clip)
            .then(|| guess_sound(per_package, rate, fast))
            .flatten()
        {
            if rate.is_none() {
                rate = Some(r);
            }
            let (channels, bytes) = match block {
                2 | 3 => (1, block),
                b if b % 3 == 0 => (b / 3, 3),
                b => (b / 2, 2),
            };
            notes.push(format!(
                "The file no longer says how its sound is stored. {channels} channel(s) with {} \
                 bits at 48 kHz fit the sizes; this is a guess.",
                bytes * 8
            ));
            Kind::Pcm(Pcm {
                rate: 48_000,
                channels: channels as u16,
                bits: bytes as u16 * 8,
                big_endian: false,
                float: false,
            })
        } else {
            Kind::Other("sound in an unknown format".into())
        };
        streams.push(Stream {
            number: *number,
            item: *item,
            kind,
            clip,
        });
    }
    notes.dedup();
    if found.iter().any(|f| f.1 == Item::Data) {
        notes.push(
            "The data stream of the recording (captions or camera data) is not copied into the \
             new file."
                .into(),
        );
    }
    let rate = rate.unwrap_or_else(|| {
        notes.push(
            "The file no longer says its frame rate. 25 pictures a second are used; this is a \
             guess."
                .into(),
        );
        (25, 1)
    });
    let total = meta
        .descriptor(picture, 2)
        .and_then(|d| d.duration)
        .filter(|&d| d > 0);
    let counted = counts.len() >= 3
        && counts
            .windows(2)
            .filter(|w| w[1] == w[0].wrapping_add(1))
            .count()
            * 10
            >= (counts.len() - 1) * 9;
    Ok(Probe {
        streams,
        meta,
        rate,
        counted,
        info,
        total,
        sets,
        frame_size,
        notes,
    })
}

/// The AVC-Intra mode of a stream without parameter sets, and whether the metadata says so.
fn intra_mode(d: Option<&Descriptor>, last_slice: u32, ntsc: bool) -> (avci::Mode, bool) {
    // A picture has ten slices of about the same height, so where the last one starts tells
    // the number of 16 by 16 blocks in the picture or field: columns, rows, class 50, lines.
    const SIZES: [(u32, u32, bool, u32, bool); 6] = [
        (60, 45, true, 720, false),
        (90, 34, true, 1080, true),
        (80, 45, false, 720, false),
        (120, 34, false, 1080, true),
        (90, 68, true, 1080, false),
        (120, 68, false, 1080, false),
    ];
    let far = |s: &(u32, u32, bool, u32, bool)| (s.0 * s.1 * 9 / 10).abs_diff(last_slice);
    let (_, _, class_50, lines, interlaced) = SIZES.into_iter().min_by_key(far).unwrap_or(SIZES[5]);
    // SMPTE RP 2027 labels: 32 21 is class 50, 32 31 class 100.
    let label = d
        .and_then(|d| d.coding)
        .filter(|c| c[8..14] == [4, 1, 2, 2, 1, 0x32])
        .map(|c| c[14] == 0x21);
    let mode = avci::Mode {
        class_50: label.unwrap_or(class_50),
        lines,
        interlaced,
        ntsc,
    };
    (mode, label == Some(class_50))
}

/// Whether a unit holds more than one picture (two fields count as one).
fn many_pictures(codec: video::Codec, v: &[u8]) -> bool {
    let mut s = video::Splitter::new(codec);
    s.push(v);
    s.next_picture().is_some() && s.next_picture().is_some()
}

/// The size of the pictures of a clip, when delimiters stand at even distances.
fn even_pictures(v: &[u8]) -> Option<u64> {
    let at: Vec<usize> = memmem::find_iter(v, &[0u8, 0, 0, 1, 9]).take(6).collect();
    let n = at.get(1)? - at[0];
    (at.len() > 2 && at[0] == 0 && at.windows(2).all(|w| w[1] - w[0] == n)).then_some(n as u64)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The last partition pack, near the end of the file.
fn tail_partition(src: &(dyn ReadAt + Sync)) -> io::Result<Option<u64>> {
    let u = Units::new(src, 0);
    let mut from = src.size().saturating_sub(PROBE);
    let mut last = None;
    while let Some(p) = u.search(from, src.size(), true)? {
        if u.unit_at(p)?.and_then(|u| u.partition()) == Some(4) {
            last = Some(p);
        }
        from = p + 1;
    }
    Ok(last)
}

// ---------------------------------------------------------------------------------------------
// Reading everything
// ---------------------------------------------------------------------------------------------

/// What reading the whole file showed.
#[derive(Clone, Debug, Default)]
struct Health {
    /// Places where units are missing or overwritten, and the bytes in them.
    holes: u32,
    hole_bytes: u64,
    /// Bytes before the first unit.
    start_bytes: u64,
    /// Units that are not complete.
    torn: u32,
    /// The file ends inside a unit.
    cut: bool,
    partitions: Vec<Partition>,
    index_segments: u32,
    packages: u64,
    /// The frame counter jumps where no byte is damaged.
    jumps: u32,
}

impl Health {
    fn hole(&mut self, at: u64, bytes: u64, size: u64) {
        if at == 0 {
            // Up to 64 KB may stand before the header.
            if bytes > 65_536 {
                self.start_bytes = bytes;
            }
        } else if at + bytes >= size {
            self.cut = true;
            self.hole_bytes += bytes;
        } else {
            self.holes += 1;
            self.hole_bytes += bytes;
        }
    }

    fn unit(&mut self, u: &Unit, units: &Units) -> io::Result<()> {
        if u.partition().is_some() {
            let v = units.read(u.data, u.len.min(128) as usize)?;
            self.partitions.extend(partition(u, &v));
        }
        if u.key[..2] == [0x02, 0x53] && u.key[4..11] == [0x0d, 0x01, 0x02, 0x01, 0x01, 0x10, 0x01]
        {
            self.index_segments += 1;
        }
        if !u.whole {
            if u.data + u.len >= units.size {
                self.cut = true;
            } else {
                self.torn += 1;
            }
        }
        Ok(())
    }

    fn footer(&self) -> bool {
        self.partitions.iter().any(|p| p.kind == 4)
    }
}

/// Follows the content packages and says which frame each one is.
struct Place {
    packages: Packages,
    frame: i64,
    started: bool,
    /// Where the current package starts, and where the first one did.
    at: u64,
    first_at: u64,
    /// The last frame counter and its frame; `None` when the counter does not count.
    counter: Option<(u16, i64)>,
    counted: bool,
    /// Where in its package each stream's unit was seen last.
    inside: Vec<(u32, u64)>,
    /// Bytes are damaged or missing before the next unit.
    hole: bool,
    /// Data may be missing before this unit: every stream must check its place.
    gap: bool,
    most: i64,
}

impl Place {
    fn new(counted: bool, rate: (u32, u32)) -> Self {
        Place {
            packages: Packages::default(),
            frame: 0,
            started: false,
            at: 0,
            first_at: 0,
            counter: None,
            counted,
            inside: Vec::new(),
            hole: false,
            gap: false,
            most: MAX_LOST * rate.0 as i64 / rate.1.max(1) as i64,
        }
    }

    /// Takes the next essence unit. `count`: the frame counter in it. Returns whether the
    /// counter jumps where no damage is seen.
    fn unit(&mut self, u: &Unit, item: Item, count: Option<u16>) -> bool {
        let number = u.number();
        let hole = std::mem::take(&mut self.hole);
        self.gap |= hole;
        let counted = match (self.counted, self.counter, count) {
            (true, Some((a, frame)), Some(b)) => Some((frame, b.wrapping_sub(a) as i64)),
            _ => None,
        }
        .filter(|&(_, d)| d > 0 && d <= self.most)
        .map(|(frame, d)| frame + d);
        let mut jump = false;
        let new = if !self.started {
            self.started = true;
            self.first_at = u.at;
            self.packages.starts(u, item)
        } else if let (true, None) = (hole, counted) {
            // How far on this unit is, by the usual size of a package.
            let inside = self
                .inside
                .iter()
                .find(|x| x.0 == number)
                .map_or(0, |x| x.1);
            let mean = (self.at - self.first_at) as f64 / self.frame.max(1) as f64;
            let past = (u.at - self.at) as f64 - inside as f64;
            let again = self.packages.seen.contains(&number) as i64;
            let n = if mean > 0.0 {
                ((past / mean).round() as i64).max(again)
            } else {
                again
            };
            if n > 0 {
                self.packages.seen = vec![number];
                self.frame += n;
                self.at = u.at.saturating_sub(inside).max(self.at + 1);
            } else {
                self.packages.seen.push(number);
            }
            false
        } else {
            let new = self.packages.starts(u, item) || hole;
            if new {
                let next = counted.unwrap_or(self.frame + 1);
                jump = !hole && next > self.frame + 1;
                self.gap |= jump;
                self.frame = next;
            }
            new
        };
        if new {
            self.at = u.at;
        }
        if let Some(c) = count {
            self.counter = Some((c, self.frame));
        }
        let inside = u.at.saturating_sub(self.at);
        match self.inside.iter_mut().find(|x| x.0 == number) {
            Some(x) => x.1 = inside,
            None => self.inside.push((number, inside)),
        }
        jump
    }
}

struct Reader {
    number: u32,
    clip: bool,
    kind: Feed,
    gap: bool,
    /// Frames (pictures) or samples (sound) of a clip so far.
    count: i64,
}

enum Feed {
    Coded(Box<video::Splitter>),
    Intra,
    Pcm { pcm: Pcm, track: usize },
    Aes3 { mask: u8, track: usize },
}

/// 24-bit samples of the channels in `mask` from a unit of 32-bit words.
fn aes3(v: &[u8], mask: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 3 / 4);
    for frame in v.get(4..).unwrap_or_default().chunks_exact(32) {
        for (c, w) in frame.chunks_exact(4).enumerate() {
            if mask >> c & 1 == 1 {
                let s = u32::from_le_bytes([w[0], w[1], w[2], w[3]]) >> 4;
                out.extend_from_slice(&s.to_le_bytes()[..3]);
            }
        }
    }
    out
}

/// Reads the whole file and hands every picture and sound frame to `out`.
fn read(
    src: &(dyn ReadAt + Sync),
    probe: &Probe,
    tracks: &[Option<usize>],
    out: &mut Builder,
    job: &mut Job,
) -> Result<(Option<video::Splitter>, Health, i64)> {
    let io = |e| Error::io("cannot read the recording".to_string(), e);
    let tick = probe.rate.1 as i64;
    let picture = probe.picture().map(|s| s.number);
    let mut readers: Vec<Reader> = Vec::new();
    for (s, track) in probe.streams.iter().zip(tracks) {
        let kind = match (&s.kind, track) {
            (Kind::Coded(c), _) if Some(s.number) == picture => {
                let mut s = video::Splitter::new(*c);
                if !probe.sets.is_empty() {
                    s.push(&probe.sets);
                    s.flush(true);
                }
                Feed::Coded(Box::new(s))
            }
            (Kind::Intra(_), _) if Some(s.number) == picture => Feed::Intra,
            (Kind::Pcm(p), Some(t)) => Feed::Pcm { pcm: *p, track: *t },
            (Kind::Aes3 { mask, .. }, Some(t)) => Feed::Aes3 {
                mask: *mask,
                track: *t,
            },
            _ => continue,
        };
        readers.push(Reader {
            number: s.number,
            clip: s.clip,
            kind,
            gap: false,
            count: 0,
        });
    }
    let mut health = Health::default();
    let mut units = Units::new(src, 0);
    let mut place = Place::new(probe.counted, probe.rate);
    let mut shown = 0;
    let mut last = -1;
    while let Some(step) = units.next().map_err(io)? {
        if units.pos - shown > 16 << 20 {
            shown = units.pos;
            (job.progress)("reading", shown, units.size);
            if job.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
        }
        let u = match step {
            Step::Hole { at, bytes } => {
                health.hole(at, bytes, units.size);
                place.hole |= at > 0;
                readers.iter_mut().for_each(|r| r.gap = true);
                continue;
            }
            Step::Unit(u) => u,
        };
        health.unit(&u, &units).map_err(io)?;
        let Some(item) = u.item() else { continue };
        let count = match item {
            Item::System => {
                let v = units.read(u.data, u.len.min(64) as usize).map_err(io)?;
                package_count(&u, &v)
            }
            _ => None,
        };
        if place.unit(&u, item, count) {
            health.jumps += 1;
        }
        if place.gap {
            readers.iter_mut().for_each(|r| r.gap = true);
            place.gap = false;
        }
        let cut = !u.whole && u.data + u.len >= units.size;
        let torn = !u.whole && !cut;
        let Some(r) = readers.iter_mut().find(|r| r.number == u.number()) else {
            place.hole |= torn;
            continue;
        };
        health.packages = (place.frame + 1) as u64;
        if item == Item::Picture && cut {
            out.cut_off(true);
        }
        if r.clip || u.len >= MAX_FRAME {
            clip(r, &u, &units, probe, out, job)?;
            if item == Item::Picture {
                last = last.max(r.count - 1);
            }
        } else {
            let v = units.read(u.data, u.len as usize).map_err(io)?;
            let gap = std::mem::take(&mut r.gap);
            let frame = place.frame;
            match &mut r.kind {
                Feed::Coded(s) => {
                    if gap {
                        s.gap();
                    }
                    s.stamp(None, Some(frame * tick), u.at);
                    s.push(&v);
                    s.flush(u.whole && !hollow(&v));
                    while let Some(p) = s.next_picture() {
                        out.picture(&p)?;
                    }
                }
                Feed::Intra => {
                    let broken = !u.whole || Intra::read(&v).is_none() || intra::hollow(&v);
                    out.picture(&still(v, frame * tick, broken, gap, u.at))?;
                }
                Feed::Pcm { pcm, track } => {
                    let at = sound_at(frame, pcm.rate, probe.rate);
                    out.pcm(*track, &v, Some(at), gap, u.at)?;
                }
                Feed::Aes3 { mask, track } => {
                    let at = sound_at(frame, 48_000, probe.rate);
                    out.pcm(*track, &aes3(&v, *mask), Some(at), gap, u.at)?;
                }
            }
            if item == Item::Picture {
                last = last.max(frame);
            }
        }
        if torn {
            // What comes next may be some frames on.
            place.hole = true;
        }
    }
    (job.progress)("reading", units.size, units.size);
    let mut coded = None;
    for r in readers {
        if let Feed::Coded(s) = r.kind {
            coded = Some(*s);
        }
    }
    Ok((coded, health, last + 1))
}

/// The sound sample a frame starts at. At 29.97 frames a second these are not whole numbers;
/// writers round them (1602, 1601, 1602, 1601 and 1602 samples).
fn sound_at(frame: i64, rate: u32, fps: (u32, u32)) -> i64 {
    let n = frame as i128 * fps.1 as i128 * rate as i128;
    let d = fps.0.max(1) as i128;
    ((n + d / 2) / d) as i64
}

/// A picture that stands alone.
fn still(data: Vec<u8>, at: i64, broken: bool, after_gap: bool, source: u64) -> Picture {
    Picture {
        data,
        pts: Some(at),
        dts: Some(at),
        key: video::Key::Clean,
        refs: video::Refs::Complete,
        broken,
        after_gap,
        source,
        ..Picture::default()
    }
}

/// Whether zero bytes stand inside coded data. Three in a row cannot occur there except before
/// a start code, so more followed by anything else are an overwritten block.
fn hollow(v: &[u8]) -> bool {
    const RUN: [u8; 16] = [0; 16];
    let mut from = 0;
    while let Some(i) = v.get(from..).and_then(|b| memmem::find(b, &RUN)) {
        let at = from + i;
        let n = v[at..].iter().take_while(|&&b| b == 0).count();
        match v.get(at + n) {
            None | Some(1) => from = at + n,
            Some(_) => return true,
        }
    }
    false
}

/// The next place in `from..to` with `mark`, or `to`.
fn seek(units: &Units, mark: &[u8], from: u64, to: u64) -> io::Result<u64> {
    let mut at = from;
    while at < to {
        let b = units.read(at, READ.min((to - at) as usize))?;
        if let Some(i) = memmem::find(&b, mark) {
            return Ok(at + i as u64);
        }
        if b.len() < READ {
            break;
        }
        at += (b.len() - mark.len()) as u64;
    }
    Ok(to)
}

/// Bytes cut out of a unit that is followed by others: the length it states less its real one.
fn missing_in(u: &Unit, units: &Units) -> u64 {
    if u.whole || u.data + u.len >= units.size {
        return 0;
    }
    // An open length says nothing.
    u.stated
        .checked_sub(u.len)
        .filter(|&n| n < u.len)
        .unwrap_or(0)
}

/// How many frames of `n` bytes go by with the next `step` bytes. When these end too early,
/// what is missing in the unit is missing here.
fn frames_in(step: u64, n: u64, gone: &mut u64) -> i64 {
    if step >= n {
        return 1;
    }
    (((step + std::mem::take(gone)) as f64 / n as f64).round() as i64).max(1)
}

/// Reads a unit that holds a whole stream.
fn clip(
    r: &mut Reader,
    u: &Unit,
    units: &Units,
    probe: &Probe,
    out: &mut Builder,
    job: &mut Job,
) -> Result<()> {
    let io = |e| Error::io("cannot read the recording".to_string(), e);
    let tick = probe.rate.1 as i64;
    let end = u.data + u.len;
    let mut at = u.data;
    let stop = |at: u64, progress: &mut dyn FnMut(&'static str, u64, u64)| {
        progress("reading", at, units.size);
        job.cancel.load(Ordering::Relaxed)
    };
    match &mut r.kind {
        Feed::Pcm { pcm, track } => {
            let fb = pcm.frame_bytes().max(1) as u64;
            // A quarter of a second at a time.
            let piece = (pcm.rate as u64 / 4).max(1) * fb;
            while at < end {
                let v = units.read(at, piece.min(end - at) as usize).map_err(io)?;
                out.pcm(*track, &v, Some(r.count), std::mem::take(&mut r.gap), at)?;
                r.count += v.len() as i64 / fb as i64;
                at += v.len() as u64;
                if (at - u.data) % (64 * piece) < piece && stop(at, job.progress) {
                    return Err(Error::Cancelled);
                }
            }
        }
        Feed::Aes3 { .. } => {}
        Feed::Coded(s) => {
            let mut base = 0;
            let mut gone = missing_in(u, units);
            // Pictures of one size have a place each. Otherwise they are counted.
            if let Some(n) = probe.frame_size {
                let mark = units.read(u.data, 5).map_err(io)?;
                while at < end {
                    let mut v = units.read(at, n.min(end - at) as usize).map_err(io)?;
                    let mut whole = v.len() as u64 == n;
                    if !v.starts_with(&mark) && v.len() > 5 {
                        // Overwritten, or bytes are missing: find the next picture.
                        let next = seek(units, &mark, at + 1, end).map_err(io)?;
                        r.gap = true;
                        // The unit says how long it was, so what is missing in it is known.
                        let gone = std::mem::take(&mut gone);
                        if (next - at) % n != 0 || gone > 0 {
                            r.count += ((next - at + gone) as f64 / n as f64).round() as i64;
                            at = next;
                            continue;
                        }
                    } else if let Some(i) = memmem::find(&v[mark.len().min(v.len())..], &mark) {
                        // The next picture comes too early: this one is not complete.
                        v.truncate(i + mark.len());
                        whole = false;
                    }
                    if !whole && end >= units.size {
                        out.cut_off(true);
                    }
                    if std::mem::take(&mut r.gap) {
                        s.gap();
                    }
                    s.stamp(None, Some(r.count * tick), at);
                    s.push(&v);
                    s.flush(whole && !hollow(&v));
                    while let Some(p) = s.next_picture() {
                        out.picture(&p)?;
                    }
                    let step = v.len().max(1) as u64;
                    r.count += frames_in(step, n, &mut gone);
                    at += step;
                    if r.count % 256 == 0 && stop(at.min(end), job.progress) {
                        return Err(Error::Cancelled);
                    }
                }
                return Ok(());
            }
            while at < end {
                let v = units.read(at, READ.min((end - at) as usize)).map_err(io)?;
                if std::mem::take(&mut r.gap) {
                    s.gap();
                }
                s.stamp(None, None, at);
                s.push(&v);
                at += v.len() as u64;
                if at >= end {
                    s.flush(u.whole);
                }
                while let Some(mut p) = s.next_picture() {
                    p.dts = Some((r.count + base) * tick);
                    p.pts = None;
                    base += 1;
                    out.picture(&p)?;
                }
                if stop(at, job.progress) {
                    return Err(Error::Cancelled);
                }
            }
            r.count += base;
        }
        Feed::Intra => {
            let mut gone = missing_in(u, units);
            let mut start = r.count;
            let mut shown = at;
            while at < end {
                if at - shown > 64 << 20 {
                    shown = at;
                    if stop(at, job.progress) {
                        return Err(Error::Cancelled);
                    }
                }
                // The frame's own size, or the size all of them have.
                let head = units
                    .read(at, intra::HEAD.min((end - at) as usize))
                    .map_err(io)?;
                let known = Intra::read(&head);
                let stated = known.as_ref().and_then(|i| i.stated_len(&head));
                let n = match (probe.frame_size, stated, &known) {
                    (Some(n), _, Some(_)) => n,
                    (None, Some(n), _) => n as u64,
                    _ => {
                        // Lost its place: search for the next picture, and guess how many the
                        // bytes between held.
                        let mean = probe
                            .frame_size
                            .unwrap_or((at - u.data) / (r.count - start).max(1) as u64);
                        let next = intra::search(units.src, at + 1, end).map_err(io)?;
                        let to = next.unwrap_or(end);
                        r.gap = true;
                        if mean > 0 && (at > u.data || probe.frame_size.is_some()) {
                            let gone = std::mem::take(&mut gone);
                            let lost = ((to - at + gone) as f64 / mean as f64).round() as i64;
                            r.count += lost.max(1);
                        }
                        if next.is_some() && at == u.data {
                            start = r.count;
                        }
                        at = to;
                        continue;
                    }
                };
                let whole = at + n <= end;
                let mut v = units.read(at, n.min(end - at) as usize).map_err(io)?;
                // The next picture comes too early when bytes are missing in this one.
                let early = intra::find(&v, 1);
                if let Some(i) = early {
                    v.truncate(i);
                }
                let broken = !whole || known.is_none() || early.is_some() || intra::hollow(&v);
                if !whole && end >= units.size {
                    out.cut_off(true);
                }
                let gap = std::mem::take(&mut r.gap);
                out.picture(&still(v, r.count * tick, broken, gap, at))?;
                let step = early.map_or(n, |i| i as u64);
                r.count += frames_in(step, n, &mut gone);
                at += step;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Diagnosis and repair
// ---------------------------------------------------------------------------------------------

/// True when MXF units follow a damaged start.
pub fn find(src: &(dyn ReadAt + Sync)) -> bool {
    let u = Units::new(src, 0);
    let Ok(Some(mut at)) = u.search(0, src.size().min(64 << 20), false) else {
        return false;
    };
    let mut essence = 0;
    for _ in 0..24 {
        match u.unit_at(at) {
            Ok(Some(x)) => {
                essence += x.item().is_some() as u32;
                at = x.data.saturating_add(x.len);
                if at >= src.size() {
                    return essence > 0;
                }
            }
            _ => return false,
        }
    }
    essence > 0
}

/// Looks inside the pictures at `at` (place, length) until `limit` ends, spread over the whole
/// recording. Returns how many are damaged, and the share that was looked at.
fn look_inside(
    units: &Units,
    kind: &Kind,
    at: &[(u64, u64)],
    started: Instant,
    limit: Duration,
) -> io::Result<(u32, f64)> {
    let n = at.len();
    let mut bad = 0;
    // A step without a common factor with `n` visits every picture once, far from the last.
    let common = |mut a: usize, mut b: usize| {
        while b > 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let step = (n * 5 / 8..n * 2)
        .find(|&s| s > 0 && common(s, n) == 1)
        .unwrap_or(1);
    for k in 0..n {
        if started.elapsed() > limit {
            return Ok((bad, k as f64 / n as f64));
        }
        let (from, len) = at[k * step % n];
        let v = units.read(from, len.min(MAX_FRAME) as usize)?;
        bad += match kind {
            Kind::Coded(_) => {
                let zeros = v.iter().take_while(|&&b| b == 0).count();
                !(2..64).contains(&zeros) || v.get(zeros) != Some(&1) || hollow(&v)
            }
            _ => Intra::read(&v).is_none() || intra::hollow(&v),
        } as u32;
    }
    Ok((bad, 1.0))
}

pub fn quicktime() -> bool {
    // Uncompressed sound and editing codecs belong in a MOV.
    true
}

/// Looks for damage: reads the keys of the whole file as far as `limit` allows.
pub fn examine(src: &(dyn ReadAt + Sync), limit: Duration) -> io::Result<Facts> {
    let started = Instant::now();
    let p = probe(src)?;
    let mut f = Facts {
        quicktime: quicktime(),
        notes: p.notes.clone(),
        ..Facts::default()
    };
    let fps = p.rate.0 as f64 / p.rate.1 as f64;
    for s in &p.streams {
        match &s.kind {
            Kind::Coded(c) => {
                if f.video.is_none() {
                    f.video = Some(super::video_facts(*c, &p.info));
                }
            }
            Kind::Intra(i) => {
                if f.video.is_none() {
                    f.video = Some(i.facts());
                }
            }
            Kind::Pcm(x) => f.audio.push(x.describe()),
            Kind::Aes3 { mask, rate } => f
                .audio
                .push(format!("24-bit PCM, {} ch, {rate} Hz", mask.count_ones())),
            Kind::Other(what) => {
                if s.item == Item::Sound {
                    f.audio.push(what.clone());
                }
            }
        }
    }
    if let Some(v) = &mut f.video {
        v.fps = Some(fps);
    }
    f.repairable = f.video.is_some();
    if !f.repairable {
        f.obstacle = Some(match p.streams.iter().find(|s| s.item == Item::Picture) {
            Some(Stream {
                kind: Kind::Other(what),
                ..
            }) => format!("its picture is {what}, which FootageFix does not write yet"),
            _ if p.streams.is_empty() => "no picture or sound was found in it".into(),
            _ => "it holds only sound, and FootageFix needs a picture (cards that keep \
                      picture and sound in separate files, such as P2, have the picture in the \
                      VIDEO folder)"
                .into(),
        });
    }

    let mut h = Health::default();
    let mut units = Units::new(src, 0);
    let mut place = Place::new(p.counted, p.rate);
    let mut n = 0u64;
    let picture = p.picture().cloned();
    let mut pictures: Vec<(u64, u64)> = Vec::new();
    f.complete = true;
    while let Some(step) = units.next()? {
        match step {
            Step::Hole { at, bytes } => {
                h.hole(at, bytes, units.size);
                place.hole |= at > 0;
            }
            Step::Unit(u) => {
                h.unit(&u, &units)?;
                if let Some(s) = picture.as_ref().filter(|s| s.number == u.number()) {
                    match (s.clip, p.frame_size) {
                        _ if u.item() != Some(Item::Picture) || !u.whole => {}
                        (true, Some(size)) => {
                            pictures.extend((0..u.len / size).map(|k| (u.data + k * size, size)))
                        }
                        (true, None) => {}
                        _ => pictures.push((u.data, u.len)),
                    }
                }
                if let Some(item) = u.item() {
                    let count = match item {
                        Item::System if p.counted => {
                            package_count(&u, &units.read(u.data, u.len.min(64) as usize)?)
                        }
                        _ => None,
                    };
                    h.jumps += place.unit(&u, item, count) as u32;
                }
            }
        }
        n += 1;
        if n % 256 == 0 && started.elapsed() > limit {
            f.complete = false;
            break;
        }
    }
    let mut looked = 1.0;
    if let Some(s) = &picture {
        let (bad, share) = look_inside(&units, &s.kind, &pictures, started, limit)?;
        h.torn += bad;
        looked = share;
    }
    let footer = h.footer() || !f.complete && tail_partition(src)?.is_some();

    if h.holes + h.torn + h.jumps > 0 {
        let places = h.holes.max(h.torn) + h.jumps;
        f.problem(
            Problem::DamagedData,
            format!(
                "It has {places} place(s) where data is missing or overwritten{}.",
                if h.hole_bytes > 0 {
                    format!(" ({:.1} KB)", h.hole_bytes as f64 / 1e3)
                } else {
                    String::new()
                }
            ),
        );
    }
    if h.start_bytes > 0 && p.meta.sets > 0 {
        f.problem(
            Problem::DamagedData,
            format!(
                "The first {:.1} KB hold no readable data.",
                h.start_bytes as f64 / 1e3
            ),
        );
    }
    let header = h.partitions.iter().find(|p| p.kind == 2);
    if header.is_none() && h.start_bytes == 0 && p.meta.sets > 0 {
        f.problem(Problem::DamagedIndex, "The header at its start is damaged.");
    }
    let closed = header.is_some_and(|p| matches!(p.status, 2 | 4) || p.footer > 0);
    if !footer && !closed && f.video.is_some() {
        f.problem(
            Problem::Unfinished,
            "The recording was never finished: the end part with its index was not written.",
        );
    } else if h.cut || !footer {
        f.problem(Problem::CutOff, "The end of the file is missing.");
    }
    let stated = h
        .partitions
        .iter()
        .any(|p| p.index_sid > 0 && p.index_bytes > 0);
    if p.meta.sets == 0 {
        f.problem(
            Problem::DamagedIndex,
            "The start of the file, which describes the picture and the sound, is damaged.",
        );
    } else if footer && stated && h.index_segments == 0 && f.complete {
        f.problem(
            Problem::DamagedIndex,
            "Its index table is missing or damaged.",
        );
    }
    if !f.complete {
        f.notes.push(format!(
            "The file is large: {:.0} % of it was checked for damage. A repair reads all of it.",
            units.pos as f64 / units.size.max(1) as f64 * 100.0
        ));
    } else if looked < 1.0 {
        f.notes.push(format!(
            "The file is large: {:.0} % of its pictures were checked for overwritten blocks. A \
             repair reads all of them.",
            looked * 100.0
        ));
    }
    Ok(f)
}

/// Writes what is left into a new MOV.
pub fn rebuild(src: &(dyn ReadAt + Sync), out: &Path, job: &mut Job) -> Result<Rebuilt> {
    let io = |e| Error::io("cannot read the recording".to_string(), e);
    let probe = probe(src).map_err(io)?;
    let Some(picture) = probe.picture() else {
        return Err(Error::Unsupported(
            "No picture stream that FootageFix can write was found in the file.".into(),
        ));
    };
    let clock = Clock {
        per_second: probe.rate.0,
        wrap: None,
    };
    let mut b = Builder::create(out, true, clock)?;
    b.timecode = probe.meta.timecode;
    let mut tracks = Vec::new();
    let mut losses = Vec::new();
    for s in &probe.streams {
        let pcm = match &s.kind {
            Kind::Pcm(p) => Some(*p),
            Kind::Aes3 { mask, rate } => Some(Pcm {
                rate: *rate,
                channels: mask.count_ones() as u16,
                bits: 24,
                big_endian: false,
                float: false,
            }),
            Kind::Other(what) => {
                losses.push(super::left_out(what));
                None
            }
            _ => {
                if s.number != picture.number {
                    losses.push(super::left_out("second picture stream"));
                }
                None
            }
        };
        tracks.push(pcm.map(|p| {
            b.add_sound_track(
                SoundKind::Pcm(p),
                Clock {
                    per_second: p.rate,
                    wrap: None,
                },
            )
        }));
    }
    let (coded, health, frames) = read(src, &probe, &tracks, &mut b, job)?;
    let fps = probe.rate.0 as f64 / probe.rate.1 as f64;
    let coding = probe
        .meta
        .descriptor(picture.number, 2)
        .and_then(|d| d.coding);
    let mut track = match (&picture.kind, &coded) {
        (Kind::Intra(i), _) => i.track(coding),
        (_, Some(s)) => super::picture_track(s, true)?,
        _ => return Err(Error::Unsupported("No picture was found.".into())),
    };
    track.fps = Some(fps);
    let mut built = super::finish(&mut b, &track, out, job)?;
    if health.start_bytes > 0 {
        losses.push(super::lost_start(
            health.start_bytes,
            src.size(),
            &mut built.expected_seconds,
        ));
    }
    // A closed header says how long the recording was.
    let missing = probe.total.unwrap_or(0) as i64 - frames;
    if missing > 1 && (health.cut || !health.footer()) {
        let s = missing as f64 / fps;
        built.expected_seconds += s;
        built.expected_frames += missing as u64;
        losses.push(
            Loss::new(
                Some(s),
                format!(
                    "The last {} ({missing} frames) are not in the file: it was cut off.",
                    crate::pipeline::score::clock(s)
                ),
            )
            .kind(LossKind::Cutoff),
        );
    }
    built.losses.extend(losses);
    built.notes.extend(probe.notes.iter().cloned());
    if let Kind::Intra(i) = &picture.kind {
        built.notes.extend(i.note(coding));
    }
    Ok(Rebuilt {
        built,
        quicktime: true,
        unread_bytes: health.hole_bytes + health.start_bytes,
    })
}
