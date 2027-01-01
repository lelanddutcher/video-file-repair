//! Lost recordings of any camera on a memory card or its image.
//!
//! # Why
//!
//! A recording can be on a card without a file that shows it: the power failed before the camera
//! wrote the file's size (the file has 0 bytes or no entry), the file was deleted, or the card was
//! formatted. [`crate::carve`] finds the unfinished recordings of Canon cameras by the marks that
//! Canon writes into the data. Other cameras write no such marks. This module finds MP4 and MOV
//! recordings of every make, and Sony's `.RSV`, by where they start and by what a recording has to
//! look like from there on.
//!
//! # How
//!
//! 1. The Canon search reads the card once; [`signs`] notes the places where a recording can start.
//! 2. [`space`] works out which parts of the card belong to files that are still listed. Only the rest
//!    is searched, so a healthy file is never reported as lost.
//! 3. A recording with an index is checked against it, picture by picture ([`finished`]).
//! 4. One without is followed with the settings of a healthy clip from the same card
//!    ([`unfinished`]).
//! 5. Cameras that write a small preview copy next to the recording (GoPro `.LRV`, DJI `.LRF`,
//!    dash cameras with two lenses) give the two files a few clusters in turn. Both ways of
//!    following skip the other file's clusters. The exact place of a break is the one that gives a
//!    picture without a decoding error ([`stream`]).
//!
//! The card is only read. `docs/format/card-carving.md` has the details and the limits.

pub mod finished;
pub mod signs;
pub mod space;
pub mod stream;
pub mod unfinished;

use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

use crate::carve::{self, FileRef, Found, ScanEvent, ScanPhase, ScanReport};
use crate::error::{Error, Result};
use crate::mp4::reference::Reference;
use crate::read_at::ReadAt;
use crate::repair::RecordingHint;

use finished::{Index, boxes, follow};
use signs::{Listener, StartKind};
use space::{CardFile, Extent, Joined, Space, is_video_name};
use stream::Stream;
use unfinished::{Ended, Fit, Search};

pub use stream::Piece;

/// Clips on the card looked at for settings.
const MAX_CLIPS: usize = 64;
/// Different settings tried for one recording.
const MAX_FITS: usize = 12;
/// A clip this long shows a camera's way to write as well as a longer one.
const LONG_ENOUGH: u64 = 16 << 20;
/// The start of a recording handed to the built-in settings.
const HEAD: u64 = 32 << 20;
/// A recording shorter than this is not worth a file.
const SMALLEST: u64 = 16 << 10;
const BLOCK: usize = 8 << 20;

/// Prints what the search does, for work on this code.
pub(crate) fn debug(what: impl FnOnce() -> String) {
    static ON: std::sync::OnceLock<Option<std::time::Instant>> = std::sync::OnceLock::new();
    let since = ON.get_or_init(|| {
        std::env::var_os("FOOTAGEFIX_CARD_DEBUG").map(|_| std::time::Instant::now())
    });
    if let Some(t) = since {
        eprintln!("card: {:7.3} s  {}", t.elapsed().as_secs_f64(), what());
    }
}

/// What state a recording is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// It has its index: a deleted file, or one from before the card was formatted.
    Finished,
    /// The camera never wrote its index.
    Unfinished,
}

/// Why a recording is not among the card's healthy files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The card's list has it as deleted.
    Deleted,
    /// The list shows it with 0 bytes.
    Empty,
    /// The list does not have it.
    NotListed,
    /// It is an ordinary file, but the camera never finished it.
    NeverFinished,
    /// The card's list could not be read.
    NoList,
}

/// A recording found on the card.
#[derive(Clone, Debug, Serialize)]
pub struct Recording {
    /// Where it starts in the image.
    pub offset: u64,
    /// Bytes of the file that [`extract`] writes.
    pub length: u64,
    pub pieces: Vec<Piece>,
    pub state: State,
    pub reason: Reason,
    /// Its entry in the card's list.
    pub file: Option<FileRef>,
    /// The entry is a guess: it is the only one without data, and this the only recording without
    /// a name.
    pub name_guessed: bool,
    /// Places where it was put together from pieces with another file between them.
    pub joins: usize,
    /// Joins whose exact place could not be proven. A picture or a moment of sound there may be
    /// damaged.
    pub open_joins: usize,
    /// Bytes that newer files took, or that were not found. Zeros stand for them.
    pub gone: u64,
    /// Bytes behind the video that nothing can check (a camera's own data).
    pub unchecked: u64,
    /// The recording may go on in a place that was not found.
    pub may_go_on: bool,
    pub seconds: Option<f64>,
    /// The clip in [`Finds::clips`] whose settings fit.
    pub clip: Option<usize>,
    extension: &'static str,
}

/// A healthy clip on the card, for its settings.
#[derive(Clone, Debug, Serialize)]
pub struct Clip {
    pub offset: u64,
    pub length: u64,
    pub path: Option<String>,
    #[serde(skip)]
    pub pieces: Vec<Piece>,
}

/// What the search found besides Canon's unfinished recordings.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Finds {
    pub recordings: Vec<Recording>,
    pub clips: Vec<Clip>,
    pub notes: Vec<String>,
}

/// Finds settings for a recording when no clip on the card fits. It gets the recording's first
/// bytes.
pub type OtherSettings<'s> = dyn FnMut(&dyn ReadAt) -> Option<Reference> + 's;

/// How to search.
#[derive(Clone, Default)]
pub struct Options {
    pub cancel: Option<Arc<AtomicBool>>,
    /// Join pieces.
    pub join: bool,
    /// Check with ffmpeg where pieces meet.
    pub decode: bool,
}

/// Searches a card or its image for recordings of every camera. The Canon search is part of it.
pub fn search(
    src: &(dyn ReadAt + Sync),
    opts: &Options,
    other_settings: &mut OtherSettings,
    on_event: &mut dyn FnMut(&ScanEvent),
) -> Result<(ScanReport, Finds)> {
    let cancel = opts.cancel.clone().unwrap_or_default();
    let scan_opts = carve::ScanOptions {
        cancel: Some(cancel.clone()),
        stitch: opts.join,
    };
    debug(|| "reading the card".into());
    let listener = Listener::new(src);
    let canon = carve::scan(&listener, &scan_opts, &mut |e| match e {
        // This one reading serves both searches.
        ScanEvent::Phase { phase, message } => on_event(&ScanEvent::Phase {
            phase: *phase,
            message: message.replace(" for Canon recordings", " for recordings"),
        }),
        e => on_event(e),
    })?;
    let signs = listener
        .finish()
        .map_err(|e| Error::io("cannot read the card image", e))?;
    debug(|| format!("read; {} starts", signs.starts.len()));
    on_event(&ScanEvent::Phase {
        phase: ScanPhase::Following,
        message: "Following the recordings of other cameras".into(),
    });
    let mut space = Space::read(src);
    let of_canon: Vec<Extent> = canon
        .recordings
        .iter()
        .chain(&canon.fragments)
        .flat_map(|r| &r.pieces)
        .map(|p| Extent {
            offset: p.offset,
            length: p.length,
        })
        .collect();
    space.take(&of_canon);
    let mut c = Card {
        src,
        space,
        starts: signs.starts,
        moovs: signs.moovs,
        finds: Finds::default(),
        opts,
        cancel,
    };
    c.listed(on_event)?;
    c.whole_files(on_event)?;
    c.files_in_pieces(on_event)?;
    c.clips_for_listed()?;
    c.without_index(other_settings, on_event)?;
    c.guess_a_name();
    debug(|| format!("{} recordings", c.finds.recordings.len()));
    c.finds.recordings.sort_by_key(|r| r.offset);
    if !c.space.has_list() && !c.finds.recordings.is_empty() {
        c.finds.notes.push(
            "The card's list of files could not be read, so healthy files are in this list too."
                .into(),
        );
    }
    Ok((canon, c.finds))
}

struct Card<'a> {
    src: &'a (dyn ReadAt + Sync),
    space: Space,
    starts: Vec<(u64, StartKind)>,
    moovs: Vec<(u64, u64)>,
    finds: Finds,
    opts: &'a Options,
    cancel: Arc<AtomicBool>,
}

fn pieces_of(extents: &[Extent]) -> Vec<Piece> {
    extents
        .iter()
        .map(|e| Piece {
            offset: Some(e.offset),
            length: e.length,
        })
        .collect()
}

/// `extents` cut to `length` bytes.
fn cut(extents: &[Extent], length: u64) -> Vec<Extent> {
    let mut left = length;
    let mut out = Vec::new();
    for e in extents {
        if left == 0 {
            break;
        }
        let n = e.length.min(left);
        out.push(Extent {
            offset: e.offset,
            length: n,
        });
        left -= n;
    }
    out
}

fn total(extents: &[Extent]) -> u64 {
    extents.iter().map(|e| e.length).sum()
}

fn extension(file: Option<&CardFile>, ftyp: &[u8], kind: StartKind) -> &'static str {
    if let Some(f) = file {
        for e in [
            "MP4", "MOV", "M4V", "LRV", "LRF", "INSV", "360", "RSV", "MDT", "3GP", "SEC",
        ] {
            if f.extension().eq_ignore_ascii_case(e) {
                return e;
            }
        }
    }
    match kind {
        StartKind::Rsv => "RSV",
        StartKind::Mdat => "MOV",
        StartKind::Ftyp if ftyp.get(8..12) == Some(b"qt  ") => "MOV",
        StartKind::Ftyp => "MP4",
    }
}

fn file_ref(f: &CardFile) -> FileRef {
    FileRef {
        path: f.path.clone(),
        size: f.size,
        deleted: f.deleted,
        created: f.created,
        modified: f.modified,
    }
}

/// The part of a file behind its last box that belongs to it: Insta360 cameras put their motion
/// data there, and end it with its length and a fixed text.
fn trailer(src: &dyn ReadAt, end: u64) -> u64 {
    const MARK: &[u8] = b"8db42d694ccc418790edff439fe026bf";
    const FURTHEST: u64 = 512 << 20;
    let mut at = end;
    let mut buf = Vec::new();
    while at < src.size().min(end + FURTHEST) {
        let keep = buf.len().min(80);
        let mut data = buf.split_off(buf.len() - keep);
        let n = (src.size() - at).min(4 << 20) as usize;
        let Ok(b) = src.read_vec(at, n) else { break };
        let base = at - keep as u64;
        data.extend(b);
        for p in memchr::memmem::find_iter(&data, MARK) {
            let stop = base + p as u64 + 32;
            // The length stands 40 bytes before the end.
            let len =
                (p >= 8).then(|| u32::from_le_bytes(data[p - 8..p - 4].try_into().unwrap()) as u64);
            if len == Some(stop - end) {
                return stop;
            }
        }
        at += n as u64;
        buf = data;
    }
    end
}

impl<'a> Card<'a> {
    fn check_cancel(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn stream(&self, extents: &[Extent]) -> Stream<'a> {
        Stream::new(Joined::new(self.src, extents))
    }

    fn ftyp(&self, s: &dyn ReadAt) -> Vec<u8> {
        let mut b = [0u8; 8];
        if s.read_exact_at(&mut b, 0).is_err() || &b[4..] != b"ftyp" {
            return Vec::new();
        }
        let n = u32::from_be_bytes(b[..4].try_into().unwrap()) as usize;
        s.read_vec(0, n.min(4096)).unwrap_or_default()
    }

    /// Files that are listed: healthy ones give settings, unfinished ones are reported.
    fn listed(&mut self, on: &mut dyn FnMut(&ScanEvent)) -> Result<()> {
        let files: Vec<CardFile> = (self.space.files.iter())
            .filter(|f| !f.deleted && f.size > 0 && is_video_name(f))
            .cloned()
            .collect();
        for f in files {
            self.check_cancel()?;
            let extents = cut(&f.extents, f.size);
            let Some(first) = extents.first().copied() else {
                continue;
            };
            let s = self.stream(&extents);
            let kind = match self.starts.binary_search_by_key(&first.offset, |x| x.0) {
                Ok(i) => self.starts[i].1,
                Err(_) => continue,
            };
            let b = boxes(&s);
            let whole = b.find(b"moov").is_some() && b.open.is_none() && b.broken.is_none();
            if whole {
                self.finds.clips.push(Clip {
                    offset: first.offset,
                    length: total(&extents),
                    path: Some(f.path.clone()),
                    pieces: pieces_of(&extents),
                });
                continue;
            }
            // Canon's own search has its files.
            let never = kind == StartKind::Rsv || b.find(b"moov").is_none();
            if !never || !(b.open.is_some() || b.broken.is_some() || kind != StartKind::Ftyp) {
                continue;
            }
            self.add(
                Recording {
                    offset: first.offset,
                    length: total(&extents),
                    pieces: pieces_of(&extents),
                    state: State::Unfinished,
                    reason: Reason::NeverFinished,
                    extension: extension(Some(&f), &self.ftyp(&s), kind),
                    file: Some(file_ref(&f)),
                    name_guessed: false,
                    joins: 0,
                    open_joins: 0,
                    gone: 0,
                    unchecked: 0,
                    may_go_on: false,
                    seconds: None,
                    clip: None,
                },
                on,
            );
        }
        Ok(())
    }

    fn add(&mut self, r: Recording, on: &mut dyn FnMut(&ScanEvent)) {
        on(&ScanEvent::Found {
            what: Found::Recording,
            offset: r.offset,
            length: r.length,
        });
        if r.state == State::Finished && r.gone == 0 && r.open_joins == 0 {
            self.finds.clips.push(Clip {
                offset: r.offset,
                length: r.length,
                path: r.file.as_ref().map(|f| f.path.clone()),
                pieces: r.pieces.clone(),
            });
        }
        self.finds.recordings.push(r);
    }

    fn reason(&self, f: Option<&CardFile>) -> Reason {
        match f {
            _ if !self.space.has_list() => Reason::NoList,
            Some(f) if f.deleted => Reason::Deleted,
            Some(_) => Reason::Empty,
            None => Reason::NotListed,
        }
    }

    /// Reads the index of a file whose boxes are in place.
    fn index_of(&self, s: &dyn ReadAt, b: &finished::Boxes, length: u64) -> Option<Index> {
        let m = b.find(b"moov")?;
        Index::read(s, m.offset, m.size, self.ftyp(s), length)
    }

    fn free_starts(&self) -> Vec<(u64, StartKind)> {
        (self.starts.iter())
            .filter(|s| self.space.is_free(s.0))
            .copied()
            .collect()
    }

    /// Lost files that lie in one piece, or where the card still says how they lay.
    fn whole_files(&mut self, on: &mut dyn FnMut(&ScanEvent)) -> Result<()> {
        for (at, kind) in self.free_starts() {
            self.check_cancel()?;
            self.try_whole(at, kind, true, on);
        }
        Ok(())
    }

    /// Takes the file at `at` when its data is in place. Every file found makes room for this: what
    /// lay between the pieces of one is one piece without it. `strict`: all of it, unless newer files took
    /// a part.
    fn try_whole(
        &mut self,
        at: u64,
        kind: StartKind,
        strict: bool,
        on: &mut dyn FnMut(&ScanEvent),
    ) -> bool {
        if kind == StartKind::Rsv || !self.space.is_free(at) {
            return false;
        }
        let entry = self.space.entry_at(at).cloned();
        // The card's own word first: the deleted entry, then the allocation table.
        let mut ways: Vec<(Vec<Extent>, bool)> = Vec::new();
        if let Some(f) = entry.as_ref().filter(|f| !f.extents.is_empty()) {
            ways.push((cut(&f.extents, f.size), true));
        }
        if let Some(chain) = self.space.chain_at(at) {
            if self.space.not_free(&chain) == 0 {
                ways.push((chain, false));
            }
        }
        ways.push((self.space.free_from(at), false));
        for (extents, sized) in ways {
            if let Some(r) = self.whole_file(at, kind, &extents, sized, entry.as_ref(), strict) {
                // What nothing can check may be another recording's.
                let mut left = r.length - r.unchecked;
                let sure: Vec<Piece> = (r.pieces.iter())
                    .map(|p| {
                        let length = p.length.min(left);
                        left -= length;
                        Piece { length, ..*p }
                    })
                    .filter(|p| p.length > 0)
                    .collect();
                self.take_file(at, &sure);
                self.add(r, on);
                return true;
            }
        }
        false
    }

    fn whole_file(
        &self,
        at: u64,
        kind: StartKind,
        extents: &[Extent],
        sized: bool,
        entry: Option<&CardFile>,
        strict: bool,
    ) -> Option<Recording> {
        let s = self.stream(extents);
        let b = boxes(&s);
        let mut length = if sized { total(extents) } else { b.end };
        let index = self.index_of(&s, &b, length)?;
        // A recording in fragments lists its pictures there and not in the index; the boxes lead
        // through it, and that is the proof.
        let fragments = b.in_fragments();
        if !fragments && index.span.end > length {
            return None;
        }
        // Newer files may have taken a part of a deleted one. Enough must be left. Otherwise every
        // picture has to be in place, or the rest lies elsewhere.
        let mut gone_bytes = self.space.not_free(&cut(extents, length));
        if !fragments && index.can_check() {
            let least = if gone_bytes > 0 { 0.1 } else { 0.5 };
            if index.share(&s, 64) < least {
                return None;
            }
            if gone_bytes == 0 {
                gone_bytes = index.missing(&s);
                if strict && gone_bytes > 0 {
                    return None;
                }
            }
        }
        // Cameras may put data of their own behind the video, some in a `free` box. Only its end can be
        // checked.
        let end = (b.list.iter())
            .filter(|b| !matches!(&b.kind.0, b"free" | b"skip" | b"wide"))
            .map(|b| b.offset + b.size)
            .max()
            .unwrap_or(b.end);
        if !sized {
            length = trailer(&s, length);
        }
        let sure = [end, b.end]
            .iter()
            .any(|&e| trailer(&s, e) == length && e < length);
        let mut unchecked = match end < length && !sure && !is_blank(&s, end..length) {
            true => length - end,
            false => 0,
        };
        // An index behind the media data proves that they lie in one piece. One in front of data that
        // nothing can check proves nothing.
        if let (Some(i), Some(m)) = (b.find(b"moov"), b.find(b"mdat")) {
            if !fragments && !index.can_check() && i.offset < m.offset {
                unchecked = length - m.offset;
            }
        }
        let more = !sized && entry.is_some_and(|f| f.size > length);
        let mut pieces = Vec::new();
        for (e, free) in self.space.split(&cut(extents, length)) {
            pieces.push(Piece {
                offset: free.then_some(e.offset),
                length: e.length,
            });
        }
        Some(Recording {
            offset: at,
            length,
            pieces,
            state: State::Finished,
            reason: self.reason(entry),
            extension: extension(entry, &self.ftyp(&s), kind),
            file: entry.map(file_ref),
            name_guessed: false,
            joins: 0,
            open_joins: 0,
            gone: gone_bytes,
            unchecked,
            may_go_on: more,
            seconds: index.seconds,
            clip: None,
        })
    }

    /// Lost files with an index, whose data has another file's pieces in between.
    fn files_in_pieces(&mut self, on: &mut dyn FnMut(&ScanEvent)) -> Result<()> {
        if !self.opts.join {
            return Ok(());
        }
        for (at, kind) in self.free_starts() {
            self.check_cancel()?;
            if kind == StartKind::Rsv
                || self.try_whole(at, kind, true, on)
                || !self.space.is_free(at)
            {
                continue;
            }
            let free = self.space.free_from(at);
            let s = self.stream(&free);
            let b = boxes(&s);
            // The index lies in front of the media data, as Canon writes it, or somewhere behind.
            let front = (b.find(b"moov").zip(b.find(b"mdat")))
                .filter(|(i, m)| i.offset < m.offset)
                .map(|(_, m)| m.offset + m.header_len..m.offset + m.size);
            let Some(media) = b.broken.clone().or(front.clone()) else {
                continue;
            };
            let unit = self.space.unit(at);
            let ftyp = self.ftyp(&s);
            let starts = self.places(&s, at);
            let mut hit = None;
            if front.is_some() {
                let index = self.index_of(&s, &b, media.end);
                if let Some(i) = index.filter(|i| i.can_check() && i.belongs(&s)) {
                    let f = follow(
                        s.clone(),
                        &i,
                        media.end,
                        None,
                        unit,
                        &starts,
                        self.opts.decode,
                        &self.cancel,
                    );
                    self.check_cancel()?;
                    hit = f.map(|f| (f, i, 0));
                }
            }
            for &(moov_at, size) in &self.moovs {
                if front.is_some() {
                    break;
                }
                if moov_at < at || !self.space.is_free(moov_at) {
                    continue;
                }
                let Some(place) = s.space().place_of(moov_at) else {
                    continue;
                };
                if place < media.end || (place - media.end) % unit != 0 {
                    continue;
                }
                let index = Index::read(s.space(), place, size, ftyp.clone(), media.end + size);
                let Some(index) = index.filter(|i| {
                    i.span.start >= media.start
                        && i.span.end <= media.end
                        && i.can_check()
                        && i.belongs(&s)
                }) else {
                    continue;
                };
                let f = follow(
                    s.clone(),
                    &index,
                    media.end,
                    Some(place),
                    unit,
                    &starts,
                    self.opts.decode,
                    &self.cancel,
                );
                self.check_cancel()?;
                if let Some(f) = f {
                    hit = Some((f, index, size));
                    break;
                }
            }
            let Some((f, index, size)) = hit else {
                continue;
            };
            let length = trailer(&f.stream, media.end + size);
            let mut pieces: Vec<Piece> = Vec::new();
            let mut from = 0;
            for l in f.lost.iter().chain([&(length..length)]) {
                pieces.extend(pieces_of(&f.stream.extents(from..l.start)));
                if l.end > l.start {
                    pieces.push(Piece {
                        offset: None,
                        length: l.end - l.start,
                    });
                }
                from = l.end;
            }
            let entry = self.space.entry_at(at).cloned();
            self.take_file(at, &pieces);
            self.add(
                Recording {
                    offset: at,
                    length,
                    pieces,
                    state: State::Finished,
                    reason: self.reason(entry.as_ref()),
                    extension: extension(entry.as_ref(), &ftyp, kind),
                    file: entry.as_ref().map(file_ref),
                    name_guessed: false,
                    joins: f.breaks.len(),
                    open_joins: f.breaks.iter().filter(|b| !b.proven).count(),
                    gone: f.lost.iter().map(|l| l.end - l.start).sum(),
                    unchecked: 0,
                    may_go_on: entry.as_ref().is_some_and(|f| f.size > length),
                    seconds: index.seconds,
                    clip: None,
                },
                on,
            );
        }
        Ok(())
    }

    /// Takes the clusters of a recording out of the free space, the rest of the last one too.
    fn take_file(&mut self, at: u64, pieces: &[Piece]) {
        let unit = self.space.unit(at);
        let used: Vec<Extent> = (pieces.iter())
            .filter_map(|p| {
                let offset = p.offset?;
                // Every cluster lies a whole number of clusters from the first one.
                let past = (offset + p.length).abs_diff(at) % unit;
                let rest = match past {
                    0 => 0,
                    n if offset >= at => unit - n,
                    n => n,
                };
                Some(Extent {
                    offset,
                    length: p.length + rest,
                })
            })
            .collect();
        self.space.take(&used);
    }

    /// Where other files start, as places in the free space of `s`.
    fn places(&self, s: &Stream, but: u64) -> Vec<u64> {
        (self.starts.iter())
            .filter(|x| x.0 != but)
            .filter_map(|x| s.space().place_of(x.0))
            .collect()
    }

    /// Settings from the clips on the card, the nearest first, each kind once.
    fn fits(&self, at: u64) -> Vec<Fit> {
        let mut order: Vec<usize> = (0..self.finds.clips.len()).collect();
        order.sort_by_key(|&i| self.finds.clips[i].offset.abs_diff(at));
        // Each kind once, with the shortest of its clips: that one is copied off the card.
        let mut seen: Vec<(Vec<Vec<u8>>, Option<usize>)> = Vec::new();
        let mut out: Vec<Fit> = Vec::new();
        for i in order.into_iter().take(MAX_CLIPS) {
            let c = &self.finds.clips[i];
            if c.pieces.iter().any(|p| p.offset.is_none()) {
                continue;
            }
            let extents: Vec<Extent> = (c.pieces.iter())
                .map(|p| Extent {
                    offset: p.offset.unwrap_or(0),
                    length: p.length,
                })
                .collect();
            let j = Joined::new(self.src, &extents);
            let Ok(r) = Reference::from_source(Path::new("a clip on the card"), &j) else {
                continue;
            };
            let key: Vec<Vec<u8>> = (crate::scan::templates_from_reference(&r).into_iter())
                .map(|t| t.sample_entry)
                .collect();
            if let Some((_, had)) = seen.iter().find(|s| s.0 == key) {
                if let Some(f) = had.and_then(|n| out.get_mut(n)) {
                    let length = |i: usize| self.finds.clips[i].length;
                    let now = f.clip.map_or(u64::MAX, length);
                    if c.length >= LONG_ENOUGH && c.length < now {
                        f.clip = Some(i);
                    }
                }
                continue;
            }
            let fit = (out.len() < MAX_FITS)
                .then(|| Fit::new(r, Some(&j), Some(i)))
                .flatten();
            seen.push((key, fit.is_some().then_some(out.len())));
            out.extend(fit);
        }
        out
    }

    /// Recordings that the camera did not finish.
    fn without_index(
        &mut self,
        other_settings: &mut OtherSettings,
        on: &mut dyn FnMut(&ScanEvent),
    ) -> Result<()> {
        for (at, kind) in self.free_starts() {
            self.check_cancel()?;
            if self.try_whole(at, kind, false, on) || !self.space.is_free(at) {
                continue;
            }
            let entry = self.space.entry_at(at).cloned();
            let free = self.space.free_from(at);
            let s = self.stream(&free);
            let (start, limit, fragments) = if kind == StartKind::Rsv {
                (0, s.size(), None)
            } else {
                let b = boxes(&s);
                match (b.open, &b.broken) {
                    _ if b.in_fragments() => (0, s.size(), Some(b.end)),
                    (Some(p), _) => (p, s.size(), None),
                    (None, Some(m)) => (m.start, m.end, None),
                    // Not a recording: a header alone, or boxes that lead nowhere.
                    _ => continue,
                }
            };
            let unit = self.space.unit(at);
            // A recording in fragments has its index in small parts, as far as it goes.
            if let Some(end) = fragments {
                let clip = self.clip_for(&s, at, kind)?;
                self.unfinished_file(at, kind, &s, end, entry.as_ref(), None, clip, on);
                continue;
            }
            // The table still knows where the file lies, when the camera got to write it.
            if let Some(chain) = self.space.chain_at(at) {
                if self.space.not_free(&chain) == 0 {
                    let s = self.stream(&chain);
                    let end = written(&s, s.size());
                    let clip = self.clip_for(&s, at, kind)?;
                    self.unfinished_file(at, kind, &s, end, entry.as_ref(), None, clip, on);
                    continue;
                }
            }
            let in_blocks = kind == StartKind::Rsv;
            let (mut fit, second) = self.best_fit(&s, at, start, in_blocks)?;
            if fit.is_none() {
                on(&ScanEvent::Note {
                    message: "no clip on the card fits; trying the built-in settings".into(),
                });
                let head = Head(&s, written(&s, HEAD.min(s.size())));
                fit = other_settings(&head).and_then(|r| Fit::new(r, None, None));
            }
            fit = fit.or(second);
            debug(|| {
                format!(
                    "start {at}: settings of clip {:?}",
                    fit.as_ref().map(|f| f.clip)
                )
            });
            let Some(fit) = fit else {
                self.finds.notes.push(format!(
                    "Something that starts like a recording lies at byte {at}, but nothing on the \
                     card or in FootageFix says how to read it."
                ));
                continue;
            };
            let starts = self.places(&s, at);
            let search = Search {
                unit,
                join: self.opts.join,
                starts: &starts,
                in_blocks,
                decode: self.opts.decode,
                cancel: &self.cancel,
            };
            let whole = s.size();
            let found = search.follow(s, &fit, start, limit, &mut |done| {
                on(&ScanEvent::Progress {
                    phase: ScanPhase::Following,
                    done,
                    total: whole,
                })
            })?;
            let Some(f) = found else {
                continue;
            };
            let clip = fit.clip;
            self.unfinished_file(
                at,
                kind,
                &f.stream,
                f.end,
                entry.as_ref(),
                Some(&f),
                clip,
                on,
            );
        }
        Ok(())
    }

    /// The settings that fit the recording best: those that decode, and the next best ones that find
    /// pictures at all.
    fn best_fit(
        &self,
        s: &Stream,
        at: u64,
        start: u64,
        in_blocks: bool,
    ) -> Result<(Option<Fit>, Option<Fit>)> {
        let mut fits = self.fits(at);
        let mut best: Option<(unfinished::Probe, usize)> = None;
        for (i, f) in fits.iter().enumerate() {
            let p = f.probe(s, start, in_blocks, self.opts.decode, &self.cancel)?;
            debug(|| format!("start {at}: settings {i}: {p:?}"));
            if p.bytes > 0 && best.is_none_or(|(b, _)| p.rank() < b.rank()) {
                best = Some((p, i));
            }
        }
        Ok(match best {
            Some((p, i)) if p.errors.unwrap_or(0) == 0 => (Some(fits.swap_remove(i)), None),
            Some((_, i)) => (None, Some(fits.swap_remove(i))),
            None => (None, None),
        })
    }

    /// The clip for a recording whose place is already known.
    fn clip_for(&self, s: &Stream, at: u64, kind: StartKind) -> Result<Option<usize>> {
        let b = boxes(s);
        let start = match kind {
            StartKind::Rsv => 0,
            _ => match (b.open, &b.broken, b.find(b"mdat")) {
                (Some(p), _, _) => p,
                (_, Some(m), _) => m.start,
                (_, _, Some(m)) => m.offset + m.header_len,
                _ => return Ok(None),
            },
        };
        let (fit, _) = self.best_fit(s, at, start, kind == StartKind::Rsv)?;
        Ok(fit.and_then(|f| f.clip))
    }

    /// Listed recordings that the camera did not finish get their clip once all clips are known.
    fn clips_for_listed(&mut self) -> Result<()> {
        for i in 0..self.finds.recordings.len() {
            let r = &self.finds.recordings[i];
            if r.reason != Reason::NeverFinished {
                continue;
            }
            let extents: Vec<Extent> = (r.pieces.iter())
                .filter_map(|p| {
                    Some(Extent {
                        offset: p.offset?,
                        length: p.length,
                    })
                })
                .collect();
            let at = r.offset;
            let Ok(n) = self.starts.binary_search_by_key(&at, |x| x.0) else {
                continue;
            };
            let s = self.stream(&extents);
            self.finds.recordings[i].clip = self.clip_for(&s, at, self.starts[n].1)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn unfinished_file(
        &mut self,
        at: u64,
        kind: StartKind,
        s: &Stream,
        end: u64,
        entry: Option<&CardFile>,
        found: Option<&unfinished::Found>,
        clip: Option<usize>,
        on: &mut dyn FnMut(&ScanEvent),
    ) {
        if end < SMALLEST {
            return;
        }
        let pieces = pieces_of(&s.extents(0..end));
        self.take_file(at, &pieces);
        let breaks = found.map_or(&[][..], |f| &f.breaks);
        self.add(
            Recording {
                offset: at,
                length: end,
                pieces,
                state: State::Unfinished,
                reason: self.reason(entry),
                extension: extension(entry, &self.ftyp(s), kind),
                file: entry.map(file_ref),
                name_guessed: false,
                joins: breaks.len(),
                open_joins: breaks.iter().filter(|b| !b.proven).count(),
                gone: 0,
                unchecked: 0,
                may_go_on: found.is_some_and(|f| f.ended == Ended::OtherData),
                seconds: None,
                clip,
            },
            on,
        );
    }

    /// One entry of 0 bytes and one unfinished recording without a name belong together.
    fn guess_a_name(&mut self) {
        let named = |p: &str| {
            (self.finds.recordings.iter()).any(|r| r.file.as_ref().is_some_and(|f| f.path == p))
        };
        let empty: Vec<&CardFile> = (self.space.files.iter())
            .filter(|f| !f.deleted && f.size == 0 && is_video_name(f) && !named(&f.path))
            .collect();
        let open: Vec<usize> = (0..self.finds.recordings.len())
            .filter(|&i| {
                let r = &self.finds.recordings[i];
                r.file.is_none() && r.state == State::Unfinished
            })
            .collect();
        if let ([f], [i]) = (&empty[..], &open[..]) {
            let r = &mut self.finds.recordings[*i];
            r.file = Some(file_ref(f));
            r.reason = Reason::Empty;
            r.name_guessed = true;
        }
    }
}

fn is_blank(s: &dyn ReadAt, range: std::ops::Range<u64>) -> bool {
    const STEP: u64 = 1 << 20;
    let mut at = range.start;
    while at < range.end {
        let n = (range.end - at).min(STEP);
        if !(s.read_vec(at, n as usize)).is_ok_and(|b| b.iter().all(|&x| x == 0)) {
            return false;
        }
        at += n;
    }
    true
}

/// `end`, without the empty space before it.
fn written(s: &dyn ReadAt, mut end: u64) -> u64 {
    const STEP: u64 = 64 << 10;
    while end > STEP {
        let empty = s
            .read_vec(end - STEP, STEP as usize)
            .is_ok_and(|b| b.iter().all(|&x| x == 0));
        if !empty {
            break;
        }
        end -= STEP;
    }
    end
}

/// The first bytes of a stream.
struct Head<'s>(&'s dyn ReadAt, u64);

impl ReadAt for Head<'_> {
    fn size(&self) -> u64 {
        self.1
    }
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let n = self.1.saturating_sub(offset).min(buf.len() as u64) as usize;
        self.0.read_at(&mut buf[..n], offset)
    }
}

impl Recording {
    /// The file name for the copy: the one on the card, else the place on the card.
    pub fn name(&self) -> String {
        self.original_name()
            .unwrap_or_else(|| format!("recovered_{}.{}", self.offset, self.extension))
    }

    /// The name by its place on the card, for a second recording of the same name.
    pub fn name_by_place(&self) -> String {
        format!("recovered_{}.{}", self.offset, self.extension)
    }

    fn original_name(&self) -> Option<String> {
        let name = self.file.as_ref()?.path.rsplit('/').next()?.trim();
        let safe = !name.is_empty()
            && name.len() <= 200
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '));
        safe.then(|| name.to_string())
    }

    /// What the card says about the recording, for its date in the repaired file.
    pub fn hint(&self) -> RecordingHint {
        let f = self.file.as_ref();
        RecordingHint {
            name: self.original_name(),
            created_local: f.and_then(|f| f.created).map(|t| t.local),
            modified_local: f.and_then(|f| f.modified).map(|t| t.local),
            utc_offset: f
                .and_then(|f| f.created.or(f.modified))
                .and_then(|t| t.utc_offset),
            ignore_file_time: true,
        }
    }

    /// Plain sentences: what was found, and what is open.
    pub fn sentences(&self) -> Vec<String> {
        let mut out = vec![
            match (self.reason, self.state) {
                (Reason::Deleted, _) => "This recording was deleted from the card.",
                (Reason::Empty, _) => "The card shows this recording with 0 bytes.",
                (Reason::NeverFinished, _) => {
                    "This file is on the card, but the camera never finished it."
                }
                (Reason::NotListed, State::Finished) => {
                    "The card's list of files does not have this recording. It was deleted, or the \
                     card was formatted."
                }
                (Reason::NotListed, State::Unfinished) => {
                    "The card's list of files does not have this recording, and no index for it \
                     was found."
                }
                (Reason::NoList, _) => "This recording was found by its content.",
            }
            .to_string(),
        ];
        if self.name_guessed {
            out.push(
                "Its name is a guess: it is the only recording without a name, and the card has \
                 only one empty file."
                    .into(),
            );
        }
        if self.pieces.len() > 1 && self.gone == 0 {
            out.push(format!(
                "It lay in {} pieces with other files between them, and was put together.",
                self.pieces.len()
            ));
        }
        out.extend(self.doubts());
        out
    }

    /// What may be wrong with the recording, in plain sentences.
    pub fn doubts(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.open_joins > 0 {
            out.push(format!(
                "In {} place(s) FootageFix could not prove where one piece ends. A picture or a moment \
                 of sound there may be damaged.",
                self.open_joins
            ));
        }
        if self.gone > 0 {
            out.push(format!(
                "{:.1} MB of it are gone: newer files took their place, or they were not found.",
                self.gone as f64 / 1e6
            ));
        }
        if self.unchecked > 0 {
            out.push(format!(
                "The last {:.1} MB, behind the video, could not be checked. Cameras keep motion data \
                 there. It may be another file's.",
                self.unchecked as f64 / 1e6
            ));
        }
        if self.may_go_on {
            out.push(
                "Other data follows where it ends. If the recording was longer, FootageFix did not \
                 find the rest."
                    .into(),
            );
        }
        out
    }
}

/// Whether the file at `path` is the copy of a recording that an earlier run made: the same length,
/// and the same bytes in up to 64 places. Another card can have another recording of the same name.
pub fn is_copy(src: &dyn ReadAt, pieces: &[Piece], path: &Path) -> bool {
    const PLACES: u64 = 64;
    const N: usize = 4096;
    let length: u64 = pieces.iter().map(|p| p.length).sum();
    let Ok(f) = crate::read_at::FileSource::open(path) else {
        return false;
    };
    if f.size() != length {
        return false;
    }
    let step = (length / PLACES).max(N as u64);
    let mut from = 0u64;
    for p in pieces {
        let mut at = from.next_multiple_of(step);
        while at < from + p.length {
            let n = (from + p.length - at).min(N as u64) as usize;
            let there = match p.offset {
                Some(o) => src.read_vec(o + at - from, n).ok(),
                None => Some(vec![0; n]),
            };
            // What the card does not give is zeros in the copy.
            let there = there.unwrap_or_else(|| vec![0; n]);
            if f.read_vec(at, n).ok() != Some(there) {
                return false;
            }
            at += step;
        }
        from += p.length;
    }
    true
}

/// Copies a recording into a new file. The output must not exist. Parts of the card that cannot be
/// read become zeros; their number of bytes is returned.
pub fn extract(
    src: &dyn ReadAt,
    pieces: &[Piece],
    output: &Path,
    cancel: Option<&AtomicBool>,
    on_event: &mut dyn FnMut(&ScanEvent),
) -> Result<u64> {
    if output.exists() {
        return Err(Error::OutputExists(output.to_path_buf()));
    }
    let tmp = crate::repair::temp_path(output);
    let wrong = |e| Error::io(format!("cannot write {}", output.display()), e);
    let mut file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(wrong)?;
    let total: u64 = pieces.iter().map(|p| p.length).sum();
    let mut unread = 0;
    let mut done = 0u64;
    let mut copy = || -> Result<()> {
        let mut buf = vec![0u8; BLOCK];
        for p in pieces {
            let mut at = 0;
            while at < p.length {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(Error::Cancelled);
                }
                let n = (p.length - at).min(BLOCK as u64) as usize;
                match p.offset {
                    None => buf[..n].fill(0),
                    Some(o) if src.read_exact_at(&mut buf[..n], o + at).is_ok() => {}
                    // A failing card: sector by sector.
                    Some(o) => {
                        for (i, b) in buf[..n].chunks_mut(4096).enumerate() {
                            if src.read_exact_at(b, o + at + i as u64 * 4096).is_err() {
                                b.fill(0);
                                unread += b.len() as u64;
                            }
                        }
                    }
                }
                file.write_all(&buf[..n]).map_err(wrong)?;
                at += n as u64;
                done += n as u64;
                on_event(&ScanEvent::Progress {
                    phase: ScanPhase::Extracting,
                    done,
                    total,
                });
            }
        }
        file.sync_all().map_err(wrong)
    };
    let result = copy();
    drop(file);
    match result.and_then(|()| std::fs::rename(&tmp, output).map_err(wrong)) {
        Ok(()) => Ok(unread),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}
