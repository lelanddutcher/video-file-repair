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

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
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
/// Every picture of a `.RSV` has a packet that looks like the start of one. Two of them are never further
/// apart.
const RSV_APART: u64 = 64 << 20;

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
    /// The entry is a guess. It is the only one without data, and this the only recording without
    /// a name. Or it is of a deleted file that started at the same place, and its size does not fit:
    /// then it can be of an older file.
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
    /// Those bytes are the video itself: nothing shows whether pictures of its codec are in place.
    pub blind: bool,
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
    /// A healthy clip that the user gave, for recordings that no clip on the card fits.
    pub reference: Option<PathBuf>,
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
    // Sony's packets lie on every sector of a card.
    let mut starts = signs.starts;
    starts.retain(|s| space.can_start(s.0));
    let given = match &opts.reference {
        Some(p) => {
            let f = crate::read_at::FileSource::open(p)
                .map_err(|e| Error::io(format!("cannot open {}", p.display()), e))?;
            Fit::new(Reference::from_source(p, &f)?, Some(&f)).map(Rc::new)
        }
        None => None,
    };
    let named = (space.files.iter())
        .filter(|f| is_video_name(f))
        .filter_map(|f| f.start)
        .collect();
    let mut c = Card {
        src,
        space,
        starts,
        moovs: signs.moovs,
        trailers: signs.trailers,
        named,
        given,
        kinds: HashMap::new(),
        known: HashMap::new(),
        finds: Finds::default(),
        opts,
        cancel,
    };
    c.listed(on_event)?;
    c.whole_files(on_event)?;
    c.files_in_pieces(on_event)?;
    c.clips_for_listed()?;
    let rest = c.without_index(other_settings, on_event)?;
    // Last, because what was recorded over a deleted file lies in its place.
    for (at, kind) in rest {
        c.check_cancel()?;
        c.try_whole(at, kind, false, on_event);
    }
    c.guess_a_name();
    debug(|| format!("{} recordings", c.finds.recordings.len()));
    c.finds.recordings.sort_by_key(|r| r.offset);
    if !c.space.has_list() && !c.finds.recordings.is_empty() {
        c.finds.notes.push(
            "The card's list of files could not be read, so healthy files are in this list too."
                .into(),
        );
    } else if c.space.cut_short() && !c.finds.recordings.is_empty() {
        c.finds.notes.push(
            "The card's list of files could not be read to its end, so healthy files can be in this \
             list too."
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
    trailers: Vec<(u64, u64)>,
    /// Where the files of the card's list start, listed or deleted.
    named: HashSet<u64>,
    /// The user's clip.
    given: Option<Rc<Fit>>,
    /// What each clip on the card records, and the settings for that.
    kinds: HashMap<usize, Option<Kind>>,
    known: HashMap<Kind, Option<Rc<Fit>>>,
    finds: Finds,
    opts: &'a Options,
    cancel: Arc<AtomicBool>,
}

/// The sample entries of a clip: clips with the same ones have the same settings.
type Kind = Vec<Vec<u8>>;

/// Settings, and the clip on the card that they are from.
type Choice = (Rc<Fit>, Option<usize>);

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

    /// The entry in the card's list for a recording that starts at `at`.
    fn entry(&self, at: u64) -> Option<CardFile> {
        let taken = |x: u64| self.starts.binary_search_by_key(&x, |s| s.0).is_ok();
        self.space.entry_at(at, taken).cloned()
    }

    /// The end of a file whose last box ends at `end`. Insta360 cameras put their motion data behind it.
    fn trailer(&self, s: &Stream, end: u64) -> u64 {
        (self.trailers.iter())
            .filter_map(|&(stop, length)| Some((s.position_of(stop - 1)? + 1, length)))
            .find(|&(stop, length)| stop.checked_sub(end) == Some(length))
            .map_or(end, |t| t.0)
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
            // A box that is not known here can lie in front of the index.
            let index = |&(at, size): &(u64, u64)| {
                let p = s.position_of(at).filter(|&p| p >= b.end)?;
                Index::read(&s, p, size, self.ftyp(&s), s.size()).filter(|i| i.belongs(&s))
            };
            if b.open.is_none() && self.moovs.iter().any(|m| index(m).is_some()) {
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
                    blind: false,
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

    /// The name for a recording of `length` bytes, why it is not listed, and whether both are a guess. Of
    /// a deleted file the entry stays, also when something else was recorded at its place.
    fn named(
        &self,
        f: Option<&CardFile>,
        state: State,
        length: u64,
    ) -> (Option<FileRef>, Reason, bool) {
        let fits = |f: &CardFile| match state {
            State::Finished => f.size >= length,
            // The end is not exact.
            State::Unfinished => f.size.abs_diff(length) <= (f.size / 8).min(2 << 20),
        };
        let guess = f.is_some_and(|f| f.deleted && f.size > 0 && !fits(f));
        let reason = self.reason(f.filter(|_| !guess));
        (f.map(file_ref), reason, guess)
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
        let Some(r) = self.find_whole(at, kind, strict) else {
            return false;
        };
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
        true
    }

    fn find_whole(&self, at: u64, kind: StartKind, strict: bool) -> Option<Recording> {
        if kind == StartKind::Rsv || !self.space.is_free(at) {
            return None;
        }
        let entry = self.entry(at);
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
        // In one piece, and newer files lie on it.
        let rest = self.space.rest_of_volume(at, self.src.size());
        ways.extend(rest.map(|e| (vec![e], false)));
        (ways.iter()).find_map(|(extents, sized)| {
            self.whole_file(at, kind, extents, *sized, entry.as_ref(), strict)
        })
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
        // In some codecs nothing shows whether a picture is in place. A newer recording can lie among them,
        // and has to be found first.
        let blind = !fragments && !index.can_check();
        if strict && blind {
            return None;
        }
        // Newer files may have taken a part of a deleted one. Enough must be left. Otherwise every
        // picture has to be in place, or the rest lies elsewhere.
        let mut gone_bytes = self.space.not_free(&cut(extents, length));
        let mut holes: Vec<std::ops::Range<u64>> = Vec::new();
        if !fragments && index.can_check() {
            let least = if gone_bytes > 0 { 0.1 } else { 0.5 };
            if index.share(&s, 64) < least {
                return None;
            }
            for m in index.missing(&s) {
                // Clusters without any of its pictures in place are not its own. When they are free, an
                // unfinished recording can lie there.
                let unit = self.space.unit(at);
                let hole = m.at.start.next_multiple_of(unit)..m.at.end / unit * unit;
                let taken = self.space.not_free(&s.extents(m.at.clone()));
                let free = match hole.start < hole.end {
                    true => {
                        let length = hole.end - hole.start;
                        length - self.space.not_free(&s.extents(hole.clone()))
                    }
                    false => 0,
                };
                if strict && (taken == 0 || free > 0) {
                    return None;
                }
                gone_bytes += if taken == 0 { m.bytes.max(free) } else { free };
                if free > 0 {
                    holes.push(hole);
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
            length = self.trailer(&s, length);
        }
        let sure = [end, b.end]
            .iter()
            .any(|&e| e < length && self.trailer(&s, e) == length);
        let mut unchecked = match end < length && !sure && !is_blank(&s, end..length) {
            true => length - end,
            false => 0,
        };
        if let Some(m) = b.find(b"mdat").filter(|_| blind) {
            unchecked = length - m.offset;
        }
        let more = !sized && entry.is_some_and(|f| f.size > length);
        let mut pieces: Vec<Piece> = Vec::new();
        let mut from = 0;
        for hole in holes.iter().chain([&(length..length)]) {
            for (e, free) in self.space.split(&s.extents(from..hole.start)) {
                pieces.push(Piece {
                    offset: free.then_some(e.offset),
                    length: e.length,
                });
            }
            if hole.start < hole.end {
                pieces.push(Piece {
                    offset: None,
                    length: hole.end - hole.start,
                });
            }
            from = hole.end;
        }
        let (file, reason, name_guessed) = self.named(entry, State::Finished, length);
        Some(Recording {
            offset: at,
            length,
            pieces,
            state: State::Finished,
            reason,
            extension: extension(entry.filter(|_| !name_guessed), &self.ftyp(&s), kind),
            file,
            name_guessed,
            joins: 0,
            open_joins: 0,
            gone: gone_bytes,
            unchecked,
            blind,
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
            let length = self.trailer(&f.stream, media.end + size);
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
            let entry = self.entry(at);
            self.take_file(at, &pieces);
            let (file, reason, name_guessed) = self.named(entry.as_ref(), State::Finished, length);
            self.add(
                Recording {
                    offset: at,
                    length,
                    pieces,
                    state: State::Finished,
                    reason,
                    extension: extension(entry.as_ref().filter(|_| !name_guessed), &ftyp, kind),
                    file,
                    name_guessed,
                    joins: f.breaks.len(),
                    open_joins: f.breaks.iter().filter(|b| !b.proven).count(),
                    gone: f.damaged + f.lost.iter().map(|l| l.end - l.start).sum::<u64>(),
                    unchecked: 0,
                    blind: false,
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
                    n if offset + p.length >= at => unit - n,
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

    /// Where other files start, as places in the free space of `s`. Sony's packets say that only together
    /// with an entry.
    fn places(&self, s: &Stream, but: u64) -> Vec<u64> {
        (self.starts.iter())
            .filter(|x| x.0 != but && (x.1 != StartKind::Rsv || self.named.contains(&x.0)))
            .filter_map(|x| s.space().place_of(x.0))
            .collect()
    }

    /// The user's clip, then the clips on the card, the nearest first, each kind once.
    fn fits(&mut self, at: u64) -> Vec<Choice> {
        let mut out: Vec<Choice> = (self.given.iter()).map(|f| (f.clone(), None)).collect();
        let mut order: Vec<usize> = (0..self.finds.clips.len()).collect();
        order.sort_by_key(|&i| self.finds.clips[i].offset.abs_diff(at));
        // Each kind once, with the shortest of its clips: that one is copied off the card.
        let mut seen: HashMap<Kind, Option<usize>> = HashMap::new();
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
            let read = || Reference::from_source(Path::new("a clip on the card"), &j).ok();
            let kind = self.kinds.entry(i).or_insert_with(|| {
                let t = crate::scan::templates_from_reference(&read()?);
                Some(t.into_iter().map(|t| t.sample_entry).collect())
            });
            let Some(kind) = kind.clone() else { continue };
            if let Some(had) = seen.get(&kind) {
                if let Some((_, clip)) = had.and_then(|n| out.get_mut(n)) {
                    let length = |i: usize| self.finds.clips[i].length;
                    let now = clip.map_or(u64::MAX, length);
                    if c.length >= LONG_ENOUGH && c.length < now {
                        *clip = Some(i);
                    }
                }
                continue;
            }
            let fit = match self.known.get(&kind) {
                _ if out.len() >= MAX_FITS => None,
                Some(f) => f.clone(),
                None => {
                    let f = read().and_then(|r| Fit::new(r, Some(&j))).map(Rc::new);
                    self.known.insert(kind.clone(), f.clone());
                    f
                }
            };
            seen.insert(kind, fit.is_some().then_some(out.len()));
            out.extend(fit.map(|f| (f, Some(i))));
        }
        out
    }

    /// Recordings that the camera did not finish. Returns the places of finished ones that are not
    /// whole.
    fn without_index(
        &mut self,
        other_settings: &mut OtherSettings,
        on: &mut dyn FnMut(&ScanEvent),
    ) -> Result<Vec<(u64, StartKind)>> {
        let mut rest = Vec::new();
        // The last packet of a `.RSV` that nothing could read.
        let mut unread: Option<u64> = None;
        for (at, kind) in self.free_starts() {
            self.check_cancel()?;
            if !self.space.is_free(at) || self.try_whole(at, kind, true, on) {
                continue;
            }
            if self.find_whole(at, kind, false).is_some() {
                rest.push((at, kind));
                continue;
            }
            if kind == StartKind::Rsv && !self.named.contains(&at) {
                if let Some(u) = unread.as_mut().filter(|u| at - **u <= RSV_APART) {
                    *u = at;
                    continue;
                }
            }
            let entry = self.entry(at);
            let free = self.space.free_from(at);
            let s = self.stream(&free);
            let (start, limit, fragments) = if kind == StartKind::Rsv {
                (0, u64::MAX, None)
            } else {
                let b = boxes(&s);
                match (b.open, &b.broken) {
                    _ if b.in_fragments() => {
                        // Written when the recording is finished.
                        let done = b.list.last().is_some_and(|l| l.kind.0 == *b"mfra");
                        (0, u64::MAX, Some((b.end, done)))
                    }
                    (Some(p), _) => (p, u64::MAX, None),
                    (None, Some(m)) => (m.start, m.end, None),
                    // Not a recording: a header alone, or boxes that lead nowhere.
                    _ => continue,
                }
            };
            let unit = self.space.unit(at);
            // A recording in fragments has its index in small parts, as far as it goes.
            if let Some((end, done)) = fragments {
                let clip = self.clip_for(&s, at, kind)?;
                let more = (end + unfinished::BLANK).min(s.size());
                let done = done || is_blank(&s, end..more);
                self.unfinished_file(at, kind, &s, end, entry.as_ref(), None, !done, clip, on);
                continue;
            }
            // The table can still know where the file lies, when the camera got to write it. But it can
            // be an older file's, or have clusters that were never written.
            let chain = (self.space.chain_at(at))
                .filter(|c| self.space.not_free(c) == 0)
                .map(|c| self.stream(&c));
            let in_blocks = kind == StartKind::Rsv;
            let (mut fit, mut second) = (None, None);
            for s in chain.iter().chain([&s]) {
                let (best, next) = self.best_fit(s, at, start, in_blocks)?;
                fit = best;
                second = second.or(next);
                if fit.is_some() {
                    break;
                }
            }
            if fit.is_none() {
                on(&ScanEvent::Note {
                    message: "no clip on the card fits; trying the built-in settings".into(),
                });
                let head = Head(&s, written(&s, HEAD.min(s.size())));
                if let Some(f) = other_settings(&head).and_then(|r| Fit::new(r, None)) {
                    let starts = self.places(&s, at);
                    let p = f.probe(
                        &s,
                        start,
                        &starts,
                        in_blocks,
                        self.opts.decode,
                        &self.cancel,
                    )?;
                    debug(|| format!("start {at}: built-in settings: {p:?}"));
                    if p.errors.is_none_or(|e| e < stream::MANY_ERRORS) {
                        fit = Some((Rc::new(f), None));
                    }
                }
            }
            let Some((fit, clip)) = fit.or(second) else {
                self.finds.notes.push(format!(
                    "Something that starts like a recording lies at byte {at}, but nothing on the \
                     card or in FootageFix says how to read it. A healthy clip of the same camera \
                     with the same settings can (--reference)."
                ));
                if kind == StartKind::Rsv {
                    unread = Some(at);
                }
                continue;
            };
            debug(|| format!("start {at}: settings of clip {clip:?}"));
            let mut best: Option<unfinished::Found> = None;
            for s in chain.into_iter().chain([s]) {
                let starts = self.places(&s, at);
                let search = Search {
                    unit,
                    join: self.opts.join,
                    starts: &starts,
                    in_blocks,
                    decode: self.opts.decode,
                    cancel: &self.cancel,
                };
                let total = s.size();
                let found = search.follow(s, &fit, start, limit, &mut |done| {
                    on(&ScanEvent::Progress {
                        phase: ScanPhase::Following,
                        done,
                        total,
                    })
                })?;
                let Some(f) = found else { continue };
                if best.as_ref().is_none_or(|b| f.pictures > b.pictures) {
                    best = Some(f);
                }
                // The table led to an end.
                if best.as_ref().is_some_and(|b| b.ended != Ended::OtherData) {
                    break;
                }
            }
            if let Some(f) = best {
                self.unfinished_file(
                    at,
                    kind,
                    &f.stream,
                    f.end,
                    entry.as_ref(),
                    Some(&f),
                    f.ended == Ended::OtherData,
                    clip,
                    on,
                );
            }
        }
        Ok(rest)
    }

    /// The settings that fit the recording best: those that decode, and the next best ones that find
    /// pictures at all.
    fn best_fit(
        &mut self,
        s: &Stream,
        at: u64,
        start: u64,
        in_blocks: bool,
    ) -> Result<(Option<Choice>, Option<Choice>)> {
        let mut fits = self.fits(at);
        let starts = self.places(s, at);
        let mut best: Option<(unfinished::Probe, usize)> = None;
        for (i, (f, _)) in fits.iter().enumerate() {
            let p = f.probe(s, start, &starts, in_blocks, self.opts.decode, &self.cancel)?;
            debug(|| format!("start {at}: settings {i}: {p:?}"));
            if p.bytes > 0 && best.is_none_or(|(b, _)| p.rank() < b.rank()) {
                best = Some((p, i));
            }
        }
        Ok(match best {
            Some((p, i)) if p.errors.unwrap_or(0) == 0 => (Some(fits.swap_remove(i)), None),
            // A few errors can be damage. So many on a whole picture are the wrong settings.
            Some((p, _)) if p.errors.is_some_and(|e| e >= stream::MANY_ERRORS) => (None, None),
            Some((_, i)) => (None, Some(fits.swap_remove(i))),
            None => (None, None),
        })
    }

    /// The clip for a recording whose place is already known.
    fn clip_for(&mut self, s: &Stream, at: u64, kind: StartKind) -> Result<Option<usize>> {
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
        Ok(fit.and_then(|f| f.1))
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
        may_go_on: bool,
        clip: Option<usize>,
        on: &mut dyn FnMut(&ScanEvent),
    ) {
        if end < SMALLEST {
            return;
        }
        let pieces = pieces_of(&s.extents(0..end));
        self.take_file(at, &pieces);
        let breaks = found.map_or(&[][..], |f| &f.breaks);
        let (file, reason, name_guessed) = self.named(entry, State::Unfinished, end);
        self.add(
            Recording {
                offset: at,
                length: end,
                pieces,
                state: State::Unfinished,
                reason,
                extension: extension(entry.filter(|_| !name_guessed), &self.ftyp(s), kind),
                file,
                name_guessed,
                joins: breaks.len(),
                open_joins: breaks.iter().filter(|b| !b.proven).count(),
                gone: 0,
                unchecked: 0,
                blind: false,
                may_go_on,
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
                (r.file.is_none() || r.name_guessed) && r.state == State::Unfinished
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

fn size(bytes: u64) -> String {
    match bytes {
        0..100_000 => format!("{} KB", bytes.div_ceil(1000)),
        n => format!("{:.1} MB", n as f64 / 1e6),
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
        // The dates of an entry that may be another file's are worth nothing.
        let f = (self.file.as_ref()).filter(|f| !(self.name_guessed && f.deleted));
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
        if self.name_guessed && self.file.as_ref().is_some_and(|f| f.deleted) {
            out.push(
                "Its name is a guess: a deleted file of this name started at the same place, but had \
                 another size."
                    .into(),
            );
        } else if self.name_guessed {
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
                "{} of it are gone: newer files took their place, or they were not found.",
                size(self.gone)
            ));
        }
        if self.blind {
            out.push(format!(
                "FootageFix cannot check this kind of video against its index. Another file's data may \
                 lie in these {}.",
                size(self.unchecked)
            ));
        } else if self.unchecked > 0 {
            out.push(format!(
                "The last {}, behind the video, could not be checked. Cameras keep motion data \
                 there. It may be another file's.",
                size(self.unchecked)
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
