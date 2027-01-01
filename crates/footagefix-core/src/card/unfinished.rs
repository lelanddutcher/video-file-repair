//! Lost recordings that the camera never finished: no index says where anything is.
//!
//! The recording is followed picture by picture, as [`crate::scan`] does in a file. A healthy clip
//! from the same card gives the settings. Where the data stops making sense, there are three
//! possibilities:
//!
//! 1. The recording goes on some clusters later, because the camera wrote another file in turn. Then
//!    exactly there the next picture starts, with a header that follows from the last one.
//! 2. Nothing was written behind it. Then the recording ends here.
//! 3. Something else follows, usually an older recording that was deleted. Then the recording ends
//!    here too, but nobody can know whether a further piece lies elsewhere. The report says so.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::AtomicBool;

use super::debug;
use super::finished::{Shifted, boxes, skips};
use super::stream::{Break, BreakPlace, Look, Scene, Stream, decode_errors, judge, place_break};
use crate::error::Result;
use crate::mp4::reference::Reference;
use crate::mp4::remux;
use crate::pipeline::generic as pg;
use crate::read_at::ReadAt;
use crate::scan::aac::AacConfig;
use crate::scan::aac_frame;
use crate::scan::video::VideoScanner;
use crate::scan::window::Window;
use crate::scan::{self, LayoutModel, ScanKind, ScanOptions, TrackTemplate, rsv};

/// Bytes looked at in one go: few at first, since what lies behind a break is another file's and only
/// costs time, then more while nothing breaks.
const WINDOW: u64 = 1 << 20;
const MOST: u64 = 64 << 20;
/// Bytes that show whether a clip's settings fit.
const PROBE: u64 = 8 << 20;
/// Bytes that show whether the recording goes on at a place.
const AHEAD: u64 = 2 << 20;
/// A gap at the start: some cameras leave room behind the header.
const LEAD: u64 = 1 << 20;
const SHORT_LEAD: u64 = 4 << 10;
/// How far behind a break the next picture is looked for, one stretch after the other.
const REACHES: [u64; 5] = [512 << 10, 4 << 20, 16 << 20, 64 << 20, 256 << 20];
/// How much is looked at in one go for that.
const STRETCH: u64 = 4 << 20;
/// Room for other tracks between two pictures when no clip shows it, and the most it can be.
const BETWEEN: u64 = 256 << 10;
const MOST_BETWEEN: u64 = 8 << 20;
/// So much between two pictures is looked at closely, at every possible place.
const SMALL: u64 = 64 << 10;
/// Other data between two pictures of one clip that is this long stands out.
const WIDE: u64 = 4 << 10;
/// Clusters tried when the next picture is expected at once, and when sound comes first.
const STEPS: u64 = 1 << 16;
const STEPS_SOUND: u64 = 1 << 13;
/// The header of a picture is within so many bytes.
const HEADER: u64 = 64;
/// Joins that turn out to be wrong before the search gives up at a break. Old recordings of the same
/// camera give many places that look right until the pictures are decoded.
const MOST_REFUSED: u32 = 24;
/// Bytes looked at behind a break for the pictures up to the next keyframe.
const BEHIND: u64 = 4 << 20;
const MOST_BEHIND: u64 = 32 << 20;
/// Pictures taken along behind that keyframe. Up to 7 of them are shown before it.
const SHOWN_BEFORE: u32 = 8;
/// Bytes that must be empty for "nothing was written here". Healthy GoPro and Sony clips have stretches of
/// 4 KB zeros, which fill a small cluster.
pub const BLANK: u64 = 64 << 10;

/// Settings for the search, from a healthy clip or a built-in profile.
pub struct Fit {
    pub reference: Reference,
    tracks: Vec<TrackTemplate>,
    pipeline_tracks: Vec<pg::TrackTemplate>,
    layout: LayoutModel,
    video: usize,
    look: Option<Look>,
    /// Lengths of the pieces of its own that the camera puts between the tracks.
    gaps: HashSet<u64>,
    /// The most that lies between two pictures in the clip, and every length there is.
    between: u64,
    lengths: HashSet<u64>,
    /// Those that come again and again.
    usual: Vec<u64>,
    /// Gaps between another track's data and the next picture.
    to_video: Vec<u64>,
    /// Lengths of the wide stretches between pictures in the clip: a large thumbnail in the middle of
    /// a DJI recording, for example.
    wide: Vec<u64>,
    /// Bytes between the start of the clip's media data and its first sample.
    lead: Option<u64>,
    /// The clip's pictures are stored in another order than they are shown in.
    reorders: bool,
}

impl Fit {
    /// `src` is the clip's file, when it can be read.
    pub fn new(reference: Reference, src: Option<&dyn ReadAt>) -> Option<Fit> {
        let tracks = scan::templates_from_reference(&reference);
        let video = tracks.iter().position(|t| t.handler.0 == *b"vide")?;
        let kind = scan::entry::classify(&tracks[video]);
        if !kind.is_video() {
            return None;
        }
        let layout = match src {
            Some(s) => scan::learn_layout_from(&reference, s),
            None => LayoutModel::default(),
        };
        let gaps = layout
            .transitions
            .iter()
            .flat_map(|t| t.gaps.iter().map(|g| g.0))
            .filter(|&g| g > 0)
            .collect();
        let to_video = (layout.transitions.iter())
            .filter(|t| t.to == video && t.from != video)
            .flat_map(|t| t.gaps.iter().take(4).map(|g| g.0))
            .filter(|&g| g > 0)
            .take(8)
            .collect();
        let mut wide = Vec::new();
        let mut lengths: HashMap<u64, u32> = HashMap::new();
        let mut between = 0;
        let mut lead = None;
        let mut reorders = false;
        if let Some(s) = src {
            let all: Vec<_> = (remux::read_tracks(&reference.moov, reference.file_size))
                .into_iter()
                .flatten()
                .collect();
            let first = all.iter().flat_map(|t| &t.offsets).min();
            let media = (boxes(s).list.iter())
                .find(|b| b.kind.0 == *b"mdat" && b.size > b.header_len)
                .map(|b| b.offset + b.header_len);
            lead = first.zip(media).and_then(|(f, m)| f.checked_sub(m));
            for t in &all {
                if t.handler.0 != *b"vide" || t.len() < 2 {
                    continue;
                }
                reorders = t.composition.windows(2).any(|w| w[0] != w[1]);
                let mut end = u64::MAX;
                for (&o, &n) in t.offsets.iter().zip(&t.sizes) {
                    let gap = o.saturating_sub(end);
                    end = o + n as u64;
                    between = between.max(gap);
                    if gap > 0 && lengths.len() < 4096 {
                        *lengths.entry(gap).or_default() += 1;
                    }
                    if gap >= WIDE && wide.len() < 64 {
                        wide.push(gap);
                    }
                }
                break;
            }
        }
        let mut usual: Vec<(u32, u64)> = lengths.iter().map(|(&l, &n)| (n, l)).collect();
        usual.sort_unstable_by(|a, b| b.cmp(a));
        let all: u32 = usual.iter().map(|u| u.0).sum();
        usual.truncate(8);
        // Sound takes another length each time, and one of many proves nothing.
        if usual.iter().map(|u| u.0).sum::<u32>() * 10 < all * 9 {
            usual.retain(|u| u.0 >= 4 && u.0 * 10 >= all);
        }
        Some(Fit {
            between: between.clamp(BETWEEN, MOST_BETWEEN),
            wide,
            to_video,
            lengths: lengths.into_keys().collect(),
            usual: usual.into_iter().map(|u| u.1).collect(),
            look: Look::of(&kind, &reference.tracks[video].codec.0),
            pipeline_tracks: pg::templates_from(&reference),
            tracks,
            layout,
            video,
            gaps,
            reference,
            lead,
            reorders,
        })
    }

    /// What these settings find at the start of the recording.
    pub fn probe(
        &self,
        s: &Stream,
        start: u64,
        starts: &[u64],
        in_blocks: bool,
        decode: bool,
        cancel: &AtomicBool,
    ) -> Result<Probe> {
        let w = self.look_at(s, start..(start + PROBE).min(s.size()), in_blocks, cancel)?;
        let to = w
            .gap(self, s, start, s.size(), starts)
            .map_or(u64::MAX, |g| g.start);
        let pics: Vec<(u64, u32)> = w
            .samples
            .iter()
            .filter(|p| p.track == self.video && p.at + p.size as u64 <= to)
            .map(|p| (p.at, p.size))
            .collect();
        let errors = |n: usize| match &self.look {
            Some(l) if decode && pics.len() >= n => decode_errors(s, l, &pics[..n], cancel),
            _ => None,
        };
        // A break in one of the first pictures says nothing about the settings.
        let mut found = errors(pics.len().clamp(2, 9) - 1);
        if found.is_some_and(|e| e > 0) && pics.len() > 2 {
            let few = errors(2).filter(|&e| e == 0);
            found = few.or_else(|| errors(1).filter(|&e| e == 0)).or(found);
        } else if pics.len() < 2 {
            // The only one can hold the break.
            found = found.filter(|&e| e == 0);
        }
        Ok(Probe {
            bytes: pics.iter().map(|p| p.1 as u64).sum(),
            lead: pics.first().map_or(0, |p| p.0 - start),
            errors: found,
        })
    }

    fn look_at(
        &self,
        s: &dyn SyncRead,
        range: Range<u64>,
        in_blocks: bool,
        cancel: &AtomicBool,
    ) -> Result<Seen> {
        if in_blocks {
            let prefix = match &self.look {
                Some(Look::Units { prefix, .. }) => *prefix as u8,
                _ => 4,
            };
            let input = pg::ScanInput {
                src: s.sync(),
                range: range.clone(),
                tracks: &self.pipeline_tracks,
                nal_length_size: prefix,
                reference: Some(&self.reference),
            };
            if let Some(out) = rsv::scan(&input, &mut |_| {}, cancel) {
                let out = out?;
                return Ok(Seen {
                    range,
                    samples: (out.samples.iter())
                        .map(|x| Sample {
                            track: x.track,
                            at: x.offset,
                            size: x.size,
                            key: x.keyframe,
                        })
                        .collect(),
                    unknown: out.unassigned,
                });
            }
        }
        let input = scan::ScanInput {
            src: s.plain(),
            range: range.clone(),
            tracks: &self.tracks,
            nal_length_size: 0,
        };
        let opts = ScanOptions {
            layout: Some(&self.layout),
            buffer_size: (range.end - range.start).clamp(1 << 20, 8 << 20) as usize,
            ..Default::default()
        };
        let out = scan::scan_with(&input, &opts, &mut |_| {}, cancel)?;
        Ok(Seen {
            range,
            samples: (out.samples.iter())
                .map(|x| Sample {
                    track: x.track,
                    at: x.offset,
                    size: x.size,
                    key: x.keyframe,
                })
                .collect(),
            unknown: out.unassigned,
        })
    }

    /// The settings of the sound, when it is AAC whose frames can be read to their end.
    fn aac(&self) -> Option<AacConfig> {
        self.tracks
            .iter()
            .find_map(|t| match scan::entry::classify(t) {
                ScanKind::Aac(c) if aac_frame::supported(&c) => Some(c),
                _ => None,
            })
    }

    /// Where the unit that starts with `b` at `at` ends.
    fn unit_end(&self, b: &[u8], at: u64) -> Option<u64> {
        let Some(Look::Units { prefix, .. }) = &self.look else {
            return None;
        };
        let len = b[..*prefix].iter().fold(0u64, |a, &x| a << 8 | x as u64);
        Some(at + *prefix as u64 + len)
    }

    /// A scanner that knows the last few pictures before a break.
    fn scanner(&self, s: &Stream, last: &[(u64, u32)]) -> Option<VideoScanner> {
        let ScanKind::Video {
            kind,
            config,
            layered,
            dolby,
        } = scan::entry::classify(&self.tracks[self.video])
        else {
            return None;
        };
        let mut v = VideoScanner::new(kind, config.as_deref(), 0, layered);
        v.dolby = dolby;
        let mut w = Window::new(s, 1 << 20);
        for &(at, size) in last.iter().rev().take(12).rev() {
            let _ = v.walk_run(&mut w, at, at + size as u64);
        }
        Some(v)
    }
}

/// What settings find at the start of a recording.
#[derive(Clone, Copy, Debug)]
pub struct Probe {
    /// Bytes of the pictures.
    pub bytes: u64,
    /// Bytes before the first one.
    pub lead: u64,
    /// Errors a decoder has with the first few. `None`: too few, or no decoder.
    pub errors: Option<u32>,
}

impl Probe {
    /// The better of two has the smaller rank. Settings of another recording on the card can find that
    /// one's pictures further on, so what starts at once comes before what starts later, also when its
    /// first pictures are too few to decode.
    pub fn rank(&self) -> (bool, bool, bool, std::cmp::Reverse<u64>) {
        (
            self.errors.is_some_and(|e| e > 0),
            self.lead > SHORT_LEAD,
            self.errors.is_none(),
            std::cmp::Reverse(self.bytes),
        )
    }
}

/// The two ways the scanners take a source.
trait SyncRead {
    fn sync(&self) -> &(dyn ReadAt + Sync);
    fn plain(&self) -> &dyn ReadAt;
}

impl<T: ReadAt + Sync> SyncRead for T {
    fn sync(&self) -> &(dyn ReadAt + Sync) {
        self
    }
    fn plain(&self) -> &dyn ReadAt {
        self
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    track: usize,
    at: u64,
    size: u32,
    key: bool,
}

impl Sample {
    fn end(&self) -> u64 {
        self.at + self.size as u64
    }
}

struct Seen {
    range: Range<u64>,
    samples: Vec<Sample>,
    unknown: Vec<Range<u64>>,
}

impl Seen {
    /// The first stretch that nothing explains. `from` is where the recording's data starts, `end`
    /// where the stream ends, `starts` are the places where other files start.
    fn gap(
        &self,
        fit: &Fit,
        s: &Stream,
        from: u64,
        end: u64,
        starts: &[u64],
    ) -> Option<Range<u64>> {
        let largest = self.samples.iter().map(|p| p.size as u64).max();
        let edge = largest.unwrap_or(0) * 2 + (1 << 20);
        self.unknown
            .iter()
            .find(|g| {
                let len = g.end - g.start;
                // Data cut by the edge of the window: the next window shows it.
                let cut = g.end == self.range.end && self.range.end < end && len <= edge;
                let lead = || {
                    let other = s.place(g.start) + 1..s.place(g.end);
                    g.start == from
                        && len <= LEAD
                        && !self.samples.is_empty()
                        && !starts.iter().any(|p| other.contains(p))
                        && (len <= SHORT_LEAD
                            || s.read_vec(g.start, 12).is_ok_and(|b| rsv::starts(&b))
                            || fit.lead.is_none_or(|l| len <= l * 2)
                            || super::is_blank(s, g.start..g.end))
                };
                !(cut || fit.gaps.contains(&len) || padding(fit, s, g) || own_box(s, g) || lead())
            })
            .cloned()
    }
}

/// Whether the stretch is a box that cameras put between pictures (dash cameras keep their
/// position data in `free` boxes).
fn own_box(s: &dyn ReadAt, g: &Range<u64>) -> bool {
    let mut b = [0u8; 8];
    let mut at = g.start;
    for _ in 0..64 {
        if at == g.end {
            return true;
        }
        if at + 8 > g.end || s.read_exact_at(&mut b, at).is_err() {
            return false;
        }
        if !matches!(&b[4..], b"free" | b"skip" | b"udta" | b"uuid") {
            return false;
        }
        at += (u32::from_be_bytes(b[..4].try_into().unwrap()) as u64).max(8);
    }
    false
}

/// A few zeros that bring the next sample to a round place. Other bytes, as few as they are, are the
/// start of something else: behind a cut picture another file's next sample can follow closely. Only
/// uncompressed sound can be a few bytes longer than the scan makes it.
fn padding(fit: &Fit, s: &dyn ReadAt, g: &Range<u64>) -> bool {
    let n = g.end - g.start;
    let pcm = || fit.tracks.iter().any(|t| t.pcm_frame_bytes.is_some());
    let zeros = |b: Vec<u8>| b.iter().all(|&x| x == 0);
    n < 8 && (pcm() || s.read_vec(g.start, n as usize).is_ok_and(zeros))
}

fn blank(s: &Stream, at: u64) -> bool {
    let end = s.size().min(at + BLANK);
    // Most places are not, and the first bytes show it.
    [at + 4096, end].into_iter().all(|to| {
        let n = to.min(end).saturating_sub(at) as usize;
        n == 0
            || s.read_vec(at, n)
                .is_ok_and(|b| b.iter().all(|&x| x == b[0]) && matches!(b[0], 0 | 0xff))
    })
}

/// The end of what was written in `from..to`.
fn filled(s: &Stream, from: u64, to: u64) -> u64 {
    let b = s.read_vec(from, (to - from) as usize).unwrap_or_default();
    from + b.iter().rposition(|&x| x != 0).map_or(0, |i| i as u64 + 1)
}

/// Why the recording ends where it ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// Nothing was written behind it.
    Blank,
    /// The free space ends.
    SpaceEnd,
    /// Other data follows. A further piece could lie elsewhere.
    OtherData,
}

/// An unfinished recording, followed to its end.
pub struct Found<'a> {
    pub stream: Stream<'a>,
    /// File position behind the last whole sample.
    pub end: u64,
    pub breaks: Vec<BreakPlace>,
    pub ended: Ended,
    pub pictures: u64,
}

pub struct Search<'s> {
    /// Size of a cluster.
    pub unit: u64,
    /// Look for further pieces.
    pub join: bool,
    /// Places in the free space where another file starts.
    pub starts: &'s [u64],
    /// Sony's blocks.
    pub in_blocks: bool,
    pub decode: bool,
    pub cancel: &'s AtomicBool,
}

impl Search<'_> {
    /// Follows the recording whose data starts at file position `start`. `limit` is the last
    /// position it can have.
    pub fn follow<'a>(
        &self,
        mut s: Stream<'a>,
        fit: &Fit,
        start: u64,
        limit: u64,
        on_progress: &mut dyn FnMut(u64),
    ) -> Result<Option<Found<'a>>> {
        let mut breaks: Vec<BreakPlace> = Vec::new();
        let mut met: Vec<u64> = Vec::new();
        // Pictures from the last keyframe on, up to the window, and those from the keyframe before.
        let mut group: Vec<Sample> = Vec::new();
        let mut earlier: Vec<Sample> = Vec::new();
        let mut pictures = 0u64;
        let mut counted = 0u64;
        let mut anchor = start;
        // Stretches before this place were already explained by a break.
        let mut explained = 0u64;
        let mut window = WINDOW;
        let mut last_end = start;
        let (end, ended) = loop {
            on_progress(anchor);
            let limit = limit.min(s.size());
            let to = (anchor + window).min(limit);
            let seen = fit.look_at(&s, anchor..to, self.in_blocks, self.cancel)?;
            let gap = seen
                .gap(fit, &s, start, limit, self.starts)
                .filter(|g| g.start >= explained);
            let upto = gap.as_ref().map_or(u64::MAX, |g| g.start);
            let kept: Vec<Sample> = (seen.samples.iter().copied())
                .take_while(|p| p.at < upto)
                .collect();
            group.retain(|p| p.at < anchor);
            for p in kept.iter().filter(|p| p.track == fit.video) {
                if p.key && !group.is_empty() {
                    earlier = std::mem::take(&mut group);
                }
                group.push(*p);
                if p.at >= counted {
                    pictures += 1;
                    counted = p.end();
                }
            }
            if let Some(l) = kept.last() {
                last_end = l.end();
            }
            let Some(gap) = gap else {
                if to == limit {
                    break (last_end, Ended::SpaceEnd);
                }
                match self.restart(fit, &kept).filter(|&a| a > anchor) {
                    Some(a) => {
                        anchor = a;
                        window = (window * 2).min(MOST);
                    }
                    None if window < MOST => window = (window * 4).min(MOST),
                    None => break (last_end, Ended::OtherData),
                }
                continue;
            };
            // To see that a picture fits, the decoder needs a few before it.
            let more = if group.len() < 4 { &earlier[..] } else { &[] };
            let pics: Vec<(u64, u32)> = (more.iter().chain(&group))
                .map(|p| (p.at, p.size))
                .collect();
            let Some(last) = kept.last().copied() else {
                break (last_end, Ended::OtherData);
            };
            debug(|| format!("unknown data at {gap:?}, last sample {last:?}"));
            // The unit that starts at the gap can be the one the break lies in.
            let cut = chain_end(fit, &s, gap.start);
            let far = cut.unwrap_or(gap.start).max(gap.start);
            let first = (last.at / self.unit + 1) * self.unit;
            // Uncompressed sound behind the last picture is only known by the picture after it.
            let sound = (fit.tracks.iter().zip(&fit.layout.tracks))
                .filter(|(t, _)| t.pcm_frame_bytes.is_some())
                .flat_map(|(_, l)| l.run_bytes.iter().map(|r| r.0))
                .max()
                .unwrap_or(0);
            // And a picture that was cut off can stand behind that sound.
            let picture = kept.iter().map(|p| p.size as u64).max().unwrap_or(0) * 2;
            let empty = (first..=far + sound + picture + self.unit)
                .step_by(self.unit as usize)
                .take(4096)
                .find(|&b| blank(&s, b));
            // Blank clusters further on say nothing when other data comes first.
            let adjacent = |b: u64| b < gap.start + self.unit;
            let next = match empty {
                Some(b) if adjacent(b) => None,
                _ => {
                    let g = Gap {
                        range: gap.clone(),
                        last,
                        cut,
                        pics: &pics,
                        met: &met,
                        refused: Cell::new(0),
                    };
                    self.next_piece(&s, fit, &g)?
                }
            };
            debug(|| format!("goes on: {next:?}"));
            let Some(n) = next else {
                // Sound without a compressed form lies before the empty space, and nothing but its length and
                // its shape says so.
                let heard = empty
                    .zip(whole(&kept, empty.unwrap_or(0)))
                    .filter(|&(b, e)| {
                        let other = s.place(gap.start)..s.place(b);
                        sound > 0
                            && breaks.is_empty()
                            && e <= gap.start
                            && !self.starts.iter().any(|p| other.contains(p))
                    });
                if let Some((b, e)) = heard {
                    // The start of a picture can follow.
                    let all = filled(&s, e, b);
                    let end = all.min(e + sound);
                    if all - e <= sound + picture && is_sound(&s, e..end) {
                        break (end, Ended::Blank);
                    }
                }
                match empty.filter(|&b| adjacent(b)) {
                    Some(b) => break (whole(&kept, b).unwrap_or(last_end), Ended::Blank),
                    None => break (self.proven_end(&kept), Ended::OtherData),
                }
            };
            let Some(place) = n.place else {
                // No break: the camera wrote something large of its own.
                explained = n.goes_on;
                anchor = n.goes_on;
                window = WINDOW;
                continue;
            };
            debug(|| format!("break at {} (proven {})", place.at, place.proven));
            s = s.with_break(place.at, n.skip);
            breaks.push(place);
            met.push(n.skip);
            // The next piece is about as long as the last one.
            let piece = s.lengths().first().copied().unwrap_or(WINDOW);
            window = (piece + piece / 4).clamp(WINDOW, MOST);
            explained = n.goes_on;
            // In Sony's blocks a window has to start with a block.
            if !self.in_blocks {
                anchor = n.low;
            }
        };
        debug(|| format!("ends at {end}, {ended:?}, {pictures} pictures"));
        Ok((pictures > 0).then_some(Found {
            stream: s,
            end,
            breaks,
            ended,
            pictures,
        }))
    }

    /// Where the next window starts: at the last picture, or at Sony's last block.
    fn restart(&self, fit: &Fit, kept: &[Sample]) -> Option<u64> {
        if !self.in_blocks {
            return (kept.iter().rev())
                .find(|p| p.track == fit.video)
                .map(|p| p.at);
        }
        let data = fit.tracks.iter().position(|t| t.handler.0 == *b"meta")?;
        (1..kept.len())
            .rev()
            .find(|&i| kept[i].track == data && kept[i - 1].track != data)
            .map(|i| kept[i].at)
    }

    /// Whether the recording really goes on as `n` says, and where exactly the break is. Everything up to
    /// here only looked at headers and lengths, and those of an older recording from the same camera fit
    /// just as well. So the pictures from before the break up to the next keyframe are decoded: they have
    /// to show one scene.
    fn join(&self, s: &Stream, fit: &Fit, gap: &Gap, n: Next) -> Result<Option<Next>> {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::Error::Cancelled);
        }
        if gap.refused.get() >= MOST_REFUSED {
            return Ok(None);
        }
        let mut pics = gap.pics.to_vec();
        if n.picture {
            let end = n.ends.unwrap_or(n.goes_on);
            pics.push((gap.range.start, (end - gap.range.start) as u32));
        } else if let (Some(e), Some(p)) = (n.ends, pics.last_mut()) {
            if gap.last.track == fit.video && gap.last.at == p.0 {
                p.1 = (e - p.0) as u32;
            }
        }
        let place = match n.at {
            Some(at) => Some(BreakPlace { at, proven: true }),
            None => {
                let b = Break {
                    low: n.low,
                    high: n.goes_on,
                    skip: n.skip,
                    pictures: &pics,
                    starts: self.starts,
                };
                place_break(
                    s,
                    fit.look.as_ref(),
                    &b,
                    self.unit,
                    self.decode,
                    self.cancel,
                )
            }
        };
        let Some(mut place) = place else {
            return Ok(None);
        };
        // The camera took turns like this before. Then a picture that is only odd does not end the recording:
        // one with thousands of pieces has some at a break. But the join is not proven.
        let piece = place.at - s.last_break();
        let turns = gap.met.iter().filter(|&&m| m == n.skip).count() >= 2
            && s.lengths().iter().take(4).filter(|&&l| l == piece).count() >= 2;
        let t = s.with_break(place.at, n.skip);
        let look = fit.look.as_ref().filter(|_| self.decode);
        let broken = pics.len();
        let end = pics.last().map_or(0, |p| p.0 + p.1 as u64);
        let (behind, past_key) = self.up_to_keyframe(&t, fit, &pics, n.goes_on)?;
        pics.extend(behind);
        // Something from behind the break has to be among them.
        let look = look.filter(|_| pics.len() > broken || place.at < end);
        let judged = look.and_then(|l| judge(&t, l, &pics, self.cancel));
        // The last picture can be some ahead of the one shown before it: those between come later.
        let ahead = past_key && fit.reorders;
        let scene = judged
            .as_ref()
            .map(|j| j.scene(pics.len() + 1 - broken, ahead));
        debug(|| format!("  join {n:?} at {place:?}: {broken} + {judged:?}: {scene:?}"));
        let goes_on = match scene {
            Some(Scene::One) => true,
            Some(Scene::Unclear) => turns,
            Some(Scene::Another) => false,
            // Nothing can decode it. Then the other file has to start right there, or the distance was met
            // before.
            None => self.starts.contains(&s.place(place.at)) || gap.met.contains(&n.skip),
        };
        if !goes_on {
            gap.refused.set(gap.refused.get() + 1);
            return Ok(None);
        }
        place.proven &= scene == Some(Scene::One);
        Ok(Some(Next {
            place: Some(place),
            ..n
        }))
    }

    /// The whole pictures from `from` up to the first keyframe and a few more, as far as one piece goes, and
    /// whether it goes that far.
    fn up_to_keyframe(
        &self,
        t: &Stream,
        fit: &Fit,
        before: &[(u64, u32)],
        from: u64,
    ) -> Result<(Vec<(u64, u32)>, bool)> {
        let known = before.last().map_or(0, |p| p.0 + p.1 as u64);
        // The cut picture can have a unit more behind the break, and the scan knows no picture by that.
        let from = from.max(known);
        let room = crate::ffmpeg::SMALL_FRAMES.saturating_sub(before.len());
        let mut length = BEHIND;
        loop {
            let to = (from + length).min(t.size());
            let seen = fit.look_at(t, from..to, self.in_blocks, self.cancel)?;
            let gap = seen.gap(fit, t, u64::MAX, t.size(), self.starts);
            let upto = gap.as_ref().map_or(u64::MAX, |g| g.start);
            let mut out = Vec::new();
            // Pictures that are shown before the keyframe can come behind it.
            let mut left = None;
            for p in (seen.samples.iter()).filter(|p| p.track == fit.video && p.at >= known) {
                // The last one before a gap can hold the next break.
                if left == Some(0) || p.end() >= upto.min(to) || out.len() >= room {
                    break;
                }
                out.push((p.at, p.size));
                left = match left {
                    None => p.key.then_some(SHOWN_BEFORE),
                    Some(n) => Some(n - 1),
                };
            }
            if left == Some(0)
                || gap.is_some()
                || to == t.size()
                || length >= MOST_BEHIND
                || out.len() >= room
            {
                return Ok((out, left == Some(0)));
            }
            length *= 2;
        }
    }

    /// Looks for the place where the recording goes on.
    fn next_piece(&self, s: &Stream, fit: &Fit, g: &Gap) -> Result<Option<Next>> {
        let Gap {
            range: gap,
            last,
            cut,
            pics,
            met,
            ..
        } = g;
        let (last, cut, pics, met) = (*last, *cut, *pics, *met);
        // Where the next sample is expected, and after which place the break lies.
        let mut targets: Vec<(u64, u64, bool)> = vec![(last.at, gap.start, false)];
        // The camera's own data can come first.
        let (at, size) = pics.last().copied().unwrap_or((last.at, last.size));
        let video = at + size as u64;
        let behind = fit.usual.iter().map(|&n| (at, video + n, false));
        targets.extend(behind.filter(|t| t.1 > gap.start));
        // The same behind sound, where only the gap itself is always the same. The scan leaves a lone
        // sound frame in front of a break to the unknown data.
        let more = (gap.start + SMALL).min(s.size());
        let heard = match fit.aac() {
            Some(a) => sound_end(s, gap.start..more, &a, &fit.gaps),
            None => gap.start,
        };
        if video < heard {
            targets.extend(fit.to_video.iter().map(|&n| (at, heard + n, false)));
        }
        if let Some(e) = cut.filter(|&e| e > gap.start) {
            targets.push((gap.start, e, true));
        }
        for (t, l) in fit.tracks.iter().zip(&fit.layout.tracks) {
            if t.pcm_frame_bytes.is_some() {
                // Uncompressed sound has no sign of its own, but its pieces have a usual length.
                for &(n, _) in l.run_bytes.iter().take(4) {
                    targets.push((last.at, gap.start + n, false));
                }
            }
        }
        // A piece ends with a cluster, so one has to end in between.
        targets.retain(|&(low, at, _)| low / self.unit < at / self.unit);
        // Behind a picture that holds the break comes the one after that.
        let mut and_cut = pics.to_vec();
        and_cut.extend(
            cut.filter(|&e| e > gap.start)
                .map(|e| (gap.start, (e - gap.start) as u32)),
        );
        let scanner = Scanners {
            last: fit.scanner(s, pics),
            cut: fit.scanner(s, &and_cut),
        };
        let (at, size) = pics.last().copied().unwrap_or((last.at, last.size));
        if let Some(v) = scanner.last.as_ref().filter(|_| !self.in_blocks) {
            if let Some(n) = self.no_break(s, fit, v, gap.start, at + size as u64, pics)? {
                return Ok(Some(n));
            }
        }
        if !self.join {
            return Ok(None);
        }
        let mut near = 0;
        for reach in REACHES.into_iter().chain([u64::MAX]) {
            // The distances met before belong to the first round.
            let met = if near == 0 { met } else { &[] };
            let last_round = reach == u64::MAX;
            let clusters = (near / self.unit + 1)..=(reach / self.unit).min(STEPS);
            let known = skips(met, self.unit, 0);
            let steps = known.chain(clusters.map(|k| k * self.unit));
            if let Some(n) = self.at_once(s, fit, &scanner, &targets, g, steps.clone())? {
                return Ok(Some(n));
            }
            if self.in_blocks {
                near = reach;
                continue;
            }
            if !last_round {
                if let Some(n) = self.by_next_picture(s, fit, &scanner, g, near..reach)? {
                    return Ok(Some(n));
                }
            }
            let steps = steps.take_while(|&k| k <= STEPS_SOUND * self.unit);
            if let Some(n) = self.in_the_next_sample(s, fit, &scanner, g, steps)? {
                return Ok(Some(n));
            }
            if g.refused.get() >= MOST_REFUSED {
                break;
            }
            near = reach;
        }
        Ok(None)
    }

    /// The clip has such a stretch between two pictures, and it ends where the next picture starts: there
    /// is no break. With one, the next picture would be a cluster or more further on.
    fn no_break(
        &self,
        s: &Stream,
        fit: &Fit,
        scanner: &VideoScanner,
        from: u64,
        video: u64,
        pics: &[(u64, u32)],
    ) -> Result<Option<Next>> {
        let Some(&most) = fit.wide.iter().max() else {
            return Ok(None);
        };
        let to = (from + STRETCH).min(s.size());
        let seen = fit.look_at(s, from..to, false, self.cancel)?;
        let next = (seen.samples.iter()).find(|p| p.track == fit.video && p.at > from);
        let Some(p) = next.filter(|p| p.at - video <= most + most / 4) else {
            return Ok(None);
        };
        let near = |w: u64| (p.at - video).abs_diff(w) < (w / 4).min(self.unit / 2);
        let fits = fit.wide.iter().any(|&w| near(w));
        let goes_on = fits
            && self.header_follows(s, scanner, p.at)?
            && self.goes_on(s, fit, p.at)?
            && self.is_own(s, fit, video..p.at, pics, p.size);
        Ok(goes_on.then_some(Next {
            low: from,
            goes_on: p.at,
            skip: 0,
            at: Some(from),
            picture: false,
            ends: None,
            place: None,
        }))
    }

    /// Whether the picture behind `gap`, which has about the length of one in the clip, is this
    /// recording's. Another file's can have a header that fits too.
    fn is_own(
        &self,
        s: &Stream,
        fit: &Fit,
        gap: Range<u64>,
        pics: &[(u64, u32)],
        size: u32,
    ) -> bool {
        // Inside one cluster there is no break, nor in the picture before when it lies there too.
        let from = pics.last().map_or(gap.start, |p| p.0);
        if from / self.unit == gap.end / self.unit {
            return true;
        }
        let exact = fit.lengths.contains(&(gap.end - gap.start));
        let Some(look) = fit.look.as_ref().filter(|_| self.decode) else {
            return exact;
        };
        let mut pics = pics.to_vec();
        pics.push((gap.end, size));
        match judge(s, look, &pics, self.cancel) {
            Some(j) => j.is_calm() || (exact && j.errors == 0),
            None => exact,
        }
    }

    /// The next picture lies exactly where it is expected, some clusters further on.
    fn at_once(
        &self,
        s: &Stream,
        fit: &Fit,
        scanner: &Scanners,
        targets: &[(u64, u64, bool)],
        gap: &Gap,
        steps: impl Iterator<Item = u64>,
    ) -> Result<Option<Next>> {
        let space = s.space();
        for skip in steps {
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(crate::Error::Cancelled);
            }
            let mut any = false;
            for &(low, at, picture) in targets {
                let delta = s.place(at) + skip - at;
                let view = Shifted { space, delta };
                any |= at < view.size();
                if self.picture_starts(&view, fit, scanner.behind(picture), at)? {
                    let start = gap.range.start;
                    let n = Next {
                        low,
                        goes_on: at,
                        skip,
                        at: None,
                        picture,
                        ends: (!picture && at > start).then_some(start),
                        place: None,
                    };
                    if let Some(n) = self.join(s, fit, gap, n)? {
                        return Ok(Some(n));
                    }
                }
            }
            if !any {
                break;
            }
        }
        Ok(None)
    }

    /// Cameras put sound, position data and padding between pictures, in ways that no list covers, and
    /// cut a picture into several units. So this looks for the next picture itself. Its place gives
    /// the skip, but for whole clusters, and the right skip is the one with which everything up to that
    /// picture has a meaning.
    fn by_next_picture(
        &self,
        s: &Stream,
        fit: &Fit,
        scanners: &Scanners,
        g: &Gap,
        range: Range<u64>,
    ) -> Result<Option<Next>> {
        let (Some(scanner), Some(behind_cut)) = (&scanners.last, &scanners.cut) else {
            return Ok(None);
        };
        let (gap, last, cut, pics) = (&g.range, g.last, g.cut, g.pics);
        /// Tries in one stretch: with small clusters and much between pictures there are many.
        const TRIES: usize = 1 << 16;
        let space = s.space();
        let mut froms = vec![(last.at, gap.start, false)];
        if let Some(e) = cut.filter(|&e| e > gap.start) {
            froms.push((gap.start, e, true));
        }
        // The rest of a large picture can come first.
        let largest = pics.iter().map(|p| p.1 as u64).max().unwrap_or(0);
        let most = fit.between + largest * 2;
        // The last picture, and where it ends: behind it other data was still understood.
        let (v_at, v_size) = pics.last().copied().unwrap_or((last.at, last.size));
        let v_end = v_at + v_size as u64;
        let base = s.place(gap.start);
        let end = (base + range.end + most).min(space.size());
        let mut at = base + range.start;
        let mut tried: HashSet<(u64, u64)> = HashSet::new();
        while at < end {
            // A picture cut by the edge is whole in the next window.
            let to = (at + STRETCH * 2).min(space.size());
            let half = (at + STRETCH).min(end);
            if super::is_blank(space, at..half) {
                at = half;
                continue;
            }
            let seen = fit.look_at(space, at..to, false, self.cancel)?;
            debug(|| {
                format!(
                    "  {at}..{to}: {} samples, unknown {:?}",
                    seen.samples.len(),
                    &seen.unknown[..seen.unknown.len().min(6)]
                )
            });
            let mut next: Vec<(u64, u32)> = (seen.samples.iter())
                .filter(|p| p.track == fit.video && p.at < end)
                .map(|p| (p.at, p.size))
                .collect();
            // Behind another file's pictures the scan compares with those, and does not know this
            // recording's before the next keyframe.
            let mut from = at;
            for u in &seen.unknown {
                // Its last one, cut off, can cover the start of this recording's next piece.
                from = from.max(u.start / self.unit * self.unit);
                let to = u.end.min(half);
                next.extend(self.headers(space, fit, scanners, from..to)?);
                from = from.max(to);
            }
            next.sort_unstable();
            for (p_at, p_size) in next {
                let follows = self.header_follows(space, scanner, p_at)?;
                let follows_cut = cut.is_some() && self.header_follows(space, behind_cut, p_at)?;
                debug(|| format!("  picture {} on, follows {follows}", p_at - base.min(p_at)));
                if g.refused.get() >= MOST_REFUSED {
                    return Ok(None);
                }
                for &(low, from, picture) in &froms {
                    if !(if picture { follows_cut } else { follows }) {
                        continue;
                    }
                    let first = s.place(from);
                    let Some(ahead) = p_at.checked_sub(first) else {
                        continue;
                    };
                    let mut other = ahead % self.unit;
                    while other <= most && other < ahead && tried.len() < TRIES {
                        let skip = ahead - other;
                        let to = from + other;
                        other += self.unit;
                        if !tried.insert((from, skip)) {
                            continue;
                        }
                        let view = Shifted {
                            space,
                            delta: first + skip - from,
                        };
                        let in_picture = low / self.unit < from / self.unit;
                        // Of the lengths that the clip has between two pictures this is one: the break
                        // can lie in the picture or behind it.
                        let usual = |from: u64| fit.lengths.contains(&(to - from));
                        let known = usual(from) || (!picture && usual(v_end));
                        if known && self.goes_on(&view, fit, to)? {
                            let n = Next {
                                low: if picture { low } else { v_at },
                                goes_on: to,
                                skip,
                                at: None,
                                picture,
                                ends: Some(from),
                                place: None,
                            };
                            if let Some(n) = self.join(s, fit, g, n)? {
                                return Ok(Some(n));
                            }
                        }
                        if in_picture {
                            if let Some(ends) = self.explained(&view, fit, scanner, from, to)? {
                                let n = Next {
                                    low,
                                    goes_on: from,
                                    skip,
                                    at: None,
                                    picture,
                                    ends: Some(ends),
                                    place: None,
                                };
                                if let Some(n) = self.join(s, fit, g, n)? {
                                    return Ok(Some(n));
                                }
                            }
                        }
                        if picture || to - from > 16 * self.unit {
                            continue;
                        }
                        // The break lies in the other data. Nothing decodes that, but its lengths have
                        // to come out right.
                        let mut fits: Vec<u64> = Vec::new();
                        let borders = (from / self.unit + 1) * self.unit..=to;
                        for b in borders.step_by(self.unit as usize) {
                            let t = s.with_break(b, skip);
                            if self.explained(&t, fit, scanner, from, to)?.is_some() {
                                fits.push(b);
                            }
                        }
                        if let Some(&b) = fits.first() {
                            let n = Next {
                                low: from,
                                goes_on: to,
                                skip,
                                at: (fits.len() == 1).then_some(b),
                                picture: false,
                                ends: None,
                                place: None,
                            };
                            if let Some(n) = self.join(s, fit, g, n)? {
                                return Ok(Some(n));
                            }
                        }
                    }
                }
                if !follows {
                    continue;
                }
                // A wide stretch between two pictures, as the clip has it.
                let ahead = p_at.saturating_sub(base);
                let whole = gap.start + ahead - v_end;
                if fit.wide.iter().any(|&w| whole.abs_diff(w) <= w / 4)
                    && self.goes_on(s, fit, gap.start + ahead)?
                    && self.is_own(s, fit, v_end..gap.start + ahead, pics, p_size)
                {
                    return Ok(Some(Next {
                        low: gap.start,
                        goes_on: gap.start + ahead,
                        skip: 0,
                        at: Some(gap.start),
                        picture: false,
                        ends: None,
                        place: None,
                    }));
                }
            }
            at = half;
        }
        Ok(None)
    }

    /// Pictures in `range` whose header follows from the last ones, found byte by byte.
    fn headers(
        &self,
        space: &(dyn ReadAt + Sync),
        fit: &Fit,
        scanners: &Scanners,
        range: Range<u64>,
    ) -> Result<Vec<(u64, u32)>> {
        const HEAD: usize = 16;
        let mut out = Vec::new();
        let n = range.end.saturating_sub(range.start) as usize;
        let b = space.read_vec(range.start, n).unwrap_or_default();
        for (i, head) in b.windows(HEAD).enumerate() {
            // Lengths have four bytes, and no picture is that large.
            if head[0] != 0 || head[..4] == [0; 4] {
                continue;
            }
            let at = range.start + i as u64;
            for v in [&scanners.last, &scanners.cut].into_iter().flatten() {
                if v.prefilter(head) && self.header_follows(space, v, at)? {
                    let end = fit.unit_end(head, at).unwrap_or(at);
                    out.push((at, (end - at) as u32));
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Whether the picture at `at` has a header that follows from the last ones.
    fn header_follows(&self, src: &(dyn ReadAt + Sync), v: &VideoScanner, at: u64) -> Result<bool> {
        let mut w = Window::new(src, 1 << 20);
        let p = v
            .probe(&mut w, at, src.size())
            .map_err(|e| crate::Error::io("cannot read the card image", e))?;
        Ok(p.is_some_and(|p| {
            !p.contradicts && matches!((p.next_valid, p.score), (true, 4..) | (false, 3..))
        }))
    }

    /// Whether everything from `from` to the picture at `to` has a meaning, and the recording goes on
    /// from there. Gives the end of the picture before `from`: more of its units can follow.
    fn explained<R: ReadAt + Sync>(
        &self,
        view: &R,
        fit: &Fit,
        scanner: &VideoScanner,
        from: u64,
        to: u64,
    ) -> Result<Option<u64>> {
        if to >= view.size() {
            return Ok(None);
        }
        let mut ends = from;
        let mut b = [0u8; 16];
        while ends < to && view.read_exact_at(&mut b, ends).is_ok() && scanner.prefilter(&b) {
            let Some(e) = fit.unit_end(&b, ends).filter(|&e| e <= to) else {
                break;
            };
            ends = e;
        }
        for q in [ends, from] {
            // Sound, then what the camera puts there.
            let sound = fit.aac();
            let heard = sound.map_or(q, |a| sound_end(view, q..to, &a, &fit.gaps));
            let known = heard == to
                || fit.lengths.contains(&(to - heard))
                || fit.to_video.contains(&(to - heard))
                || fit.lengths.contains(&(to - q))
                || (to - q <= SMALL && self.all_known(view, fit, q, to)?);
            if known && self.goes_on(view, fit, to)? {
                return Ok(Some(q));
            }
            if ends == from {
                break;
            }
        }
        Ok(None)
    }

    /// Whether the scan knows everything from `from` to the picture at `to`.
    fn all_known<R: ReadAt + Sync>(&self, view: &R, fit: &Fit, from: u64, to: u64) -> Result<bool> {
        let edge = (to + (256 << 10)).min(view.size());
        let seen = fit.look_at(view, from..edge, false, self.cancel)?;
        let there = (seen.samples.iter()).any(|p| p.track == fit.video && p.at == to);
        let open = (seen.unknown.iter()).any(|g| {
            let len = g.end.min(to).saturating_sub(g.start);
            g.start < to
                && !padding(fit, view, &(g.start..g.end.min(to)))
                && !fit.gaps.contains(&len)
                && !own_box(view, g)
        });
        Ok(there && !open)
    }

    /// The break lies in the sample at the gap, or in sound before it. An AAC frame reads to its exact
    /// end, or it is none.
    fn in_the_next_sample(
        &self,
        s: &Stream,
        fit: &Fit,
        scanners: &Scanners,
        g: &Gap,
        steps: impl Iterator<Item = u64>,
    ) -> Result<Option<Next>> {
        let (gap, last) = (&g.range, g.last);
        let scanner = scanners.last.as_ref();
        let space = s.space();
        let sound = fit.aac();
        let b = (gap.start / self.unit + 1) * self.unit;
        let in_last = (last.at / self.unit + 1) * self.unit;
        // Frames that end before a break are the same wherever the recording goes on, and say nothing
        // about that. The one that the break lies in does.
        let crossing = |from: u64, at: u64| {
            let bytes = s.read_vec(from, (at - from).min(SMALL) as usize);
            let (b, mut i) = (bytes.unwrap_or_default(), 0);
            while let Some(n) = (sound.as_ref())
                .and_then(|a| aac_frame::frame_len(&b[i..], a).ok())
                .filter(|&n| n > 0 && i + n <= b.len())
            {
                i += n;
            }
            (from + i as u64, at)
        };
        let mut ways = vec![crossing(gap.start, b)];
        if in_last <= gap.start {
            ways.push((gap.start, gap.start));
        }
        if last.track != fit.video && in_last < last.end() {
            // A sound frame with a few foreign bytes at its end can still read like a whole one.
            ways.push((last.at, in_last));
        }
        for skip in steps {
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(crate::Error::Cancelled);
            }
            if s.place(b) + skip >= space.size() || g.refused.get() >= MOST_REFUSED {
                break;
            }
            for &(from, at) in &ways {
                let t = s.with_break(at, skip);
                if blank(&t, at) {
                    continue;
                }
                let heard = match &sound {
                    Some(a) => sound_starts(&t, from, a, scanner) && self.goes_on(&t, fit, from)?,
                    None => false,
                };
                // The head of a picture, cut in two.
                let head = at > from && at - from < HEADER;
                if heard || (head && self.picture_starts(&t, fit, scanner, from)?) {
                    let sure = at > from;
                    let n = Next {
                        low: if sure { from } else { last.at },
                        goes_on: at.max(from),
                        skip,
                        at: sure.then_some(at),
                        picture: false,
                        ends: None,
                        place: None,
                    };
                    if let Some(n) = self.join(s, fit, g, n)? {
                        return Ok(Some(n));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Whether a picture that follows from the last ones starts at `at` of `view`.
    fn picture_starts<R: ReadAt + Sync>(
        &self,
        view: &R,
        fit: &Fit,
        scanner: Option<&VideoScanner>,
        at: u64,
    ) -> Result<bool> {
        let mut b = [0u8; 16];
        if view.read_exact_at(&mut b, at).is_err() {
            return Ok(false);
        }
        let io = |e| crate::Error::io("cannot read the card image", e);
        match scanner {
            Some(v) => {
                if !v.prefilter(&b) {
                    return Ok(false);
                }
                let mut w = Window::new(view, 1 << 20);
                let Some(p) = v.probe(&mut w, at, view.size()).map_err(io)? else {
                    return Ok(false);
                };
                match (p.next_valid, p.score) {
                    (true, 4..) | (false, 3..) if !p.contradicts => self.goes_on(view, fit, at),
                    _ => Ok(false),
                }
            }
            None if matches!(fit.look, Some(Look::ProRes)) && b[4..8] == *b"icpf" => {
                self.goes_on(view, fit, at)
            }
            None => Ok(false),
        }
    }

    /// Whether the scan explains everything from `at` up to the second picture.
    fn goes_on<R: ReadAt + Sync>(&self, view: &R, fit: &Fit, at: u64) -> Result<bool> {
        let to = (at + AHEAD).min(view.size());
        let seen = fit.look_at(view, at..to, false, self.cancel)?;
        if seen.samples.first().is_none_or(|p| p.at != at) {
            return Ok(false);
        }
        let gap = (seen.unknown.iter())
            .find(|g| !padding(fit, view, g) && !fit.gaps.contains(&(g.end - g.start)))
            .map_or(u64::MAX, |g| g.start);
        let n = seen
            .samples
            .iter()
            .filter(|p| p.track == fit.video && p.at < gap)
            .count();
        // Large pictures: one fills the stretch, or ends in the next piece.
        let large = (AHEAD / 4).min(self.unit.max(SMALL));
        let big = seen.samples.iter().any(|p| p.size as u64 > large);
        Ok(n >= 2 || (n == 1 && big))
    }

    /// The end of the last sample that is whole, when other data follows it in its last cluster. That cluster
    /// is then the other file's, and so is the end of a sample that started in an earlier one. A decoder
    /// often does not notice.
    fn proven_end(&self, kept: &[Sample]) -> u64 {
        let last = kept[kept.len() - 1];
        if last.at / self.unit == (last.end() - 1) / self.unit || last.end() % self.unit == 0 {
            return last.end();
        }
        let before = kept.iter().rev().nth(1).map_or(last.at, |p| p.end());
        before.min(last.at)
    }
}

/// Where the AAC frames that start with `range` end, perhaps behind a gap that the camera puts there.
fn sound_end(src: &dyn ReadAt, range: Range<u64>, sound: &AacConfig, gaps: &HashSet<u64>) -> u64 {
    let n = (range.end - range.start).min(SMALL);
    let Ok(b) = src.read_vec(range.start, n as usize) else {
        return range.start;
    };
    let run = |from: u64| {
        let mut at = from as usize;
        while let Some(Ok(l)) = b.get(at..).map(|b| aac_frame::frame_len(b, sound)) {
            if l == 0 || at + l > b.len() {
                break;
            }
            at += l;
        }
        at as u64
    };
    let ends = std::iter::once(0).chain(gaps.iter().copied().filter(|&g| g < n));
    let best = ends.map(|g| (run(g), g)).filter(|&(e, g)| e > g);
    range.start + best.map(|b| b.0).max().unwrap_or(0)
}

/// Whether a whole AAC frame starts at `at`, with another one or a picture behind it.
fn sound_starts(src: &dyn ReadAt, at: u64, sound: &AacConfig, v: Option<&VideoScanner>) -> bool {
    let n = src.size().saturating_sub(at).min(16 << 10) as usize;
    let Ok(b) = src.read_vec(at, n) else {
        return false;
    };
    let Ok(first) = aac_frame::frame_len(&b, sound) else {
        return false;
    };
    let rest = b.get(first..).unwrap_or_default();
    aac_frame::frame_len(rest, sound).is_ok() || v.is_none_or(|v| v.prefilter(rest))
}

/// Whether bytes look like uncompressed sound: one value is near the next one of the same channel. In
/// compressed data they have nothing to do with each other.
fn is_sound(s: &dyn ReadAt, range: Range<u64>) -> bool {
    let n = (range.end - range.start).min(1 << 20) as usize;
    let b = s.read_vec(range.start, n).unwrap_or_default();
    let fits = |width: usize, big: bool, channels: usize| {
        let value = |i: usize| {
            let (hi, lo) = if big { (0, 1) } else { (width - 1, width - 2) };
            i16::from_be_bytes([b[i * width + hi], b[i * width + lo]]) as f64
        };
        let all = (b.len() / width).saturating_sub(channels);
        let sum = |f: &dyn Fn(usize) -> f64| (0..all).map(f).sum::<f64>();
        // Random values are on average half the range from zero and two thirds from each other.
        sum(&|i| (value(i + channels) - value(i)).abs()) <= sum(&|i| value(i).abs()) * 1.1
    };
    b.iter().all(|&x| x == 0)
        || [2, 3, 4].iter().any(|&w| {
            [true, false]
                .iter()
                .any(|&big| [1, 2, 4].iter().any(|&c| fits(w, big, c)))
        })
}

/// A place where the data stops making sense.
struct Gap<'g> {
    range: Range<u64>,
    /// The last sample before it.
    last: Sample,
    /// Where the unit that starts at the gap ends.
    cut: Option<u64>,
    /// The pictures before it, from a keyframe on.
    pics: &'g [(u64, u32)],
    /// The distances skipped before.
    met: &'g [u64],
    /// Joins that turned out to be wrong.
    refused: Cell<u32>,
}

/// Scanners that know the pictures before a break: without and with the one that starts at the gap.
struct Scanners {
    last: Option<VideoScanner>,
    cut: Option<VideoScanner>,
}

impl Scanners {
    fn behind(&self, cut: bool) -> Option<&VideoScanner> {
        if cut { &self.cut } else { &self.last }.as_ref()
    }
}

#[derive(Debug)]
struct Next {
    /// The break lies behind this place.
    low: u64,
    /// The first position known to lie behind the break.
    goes_on: u64,
    skip: u64,
    /// The place of the break, when it is already known.
    at: Option<u64>,
    /// The picture that starts at the gap holds the break.
    picture: bool,
    /// Where the picture with the break ends, when that is further on than its units showed.
    ends: Option<u64>,
    /// The break, once the join is proven. `None` at the end: there is none.
    place: Option<BreakPlace>,
}

/// End of the last sample that ends before `at`.
fn whole(kept: &[Sample], at: u64) -> Option<u64> {
    (kept.iter().rev()).map(|p| p.end()).find(|&e| e <= at)
}

/// Where the units that start at `at` lead: past a picture that holds a break, its length is still
/// right.
fn chain_end(fit: &Fit, s: &Stream, at: u64) -> Option<u64> {
    let v = fit.scanner(s, &[]);
    let mut b = [0u8; 16];
    let mut pos = at;
    let mut end = None;
    for _ in 0..64 {
        s.read_exact_at(&mut b, pos).ok()?;
        match (&v, &fit.look) {
            (Some(v), Some(Look::Units { prefix, .. })) if v.prefilter(&b) => {
                let len = b[..*prefix].iter().fold(0u64, |a, &x| a << 8 | x as u64);
                pos += *prefix as u64 + len;
            }
            (_, Some(Look::ProRes)) if b[4..8] == *b"icpf" => {
                pos += u32::from_be_bytes(b[..4].try_into().unwrap()) as u64;
            }
            _ => break,
        }
        end = Some(pos);
        if pos - at > 1 << 16 {
            break;
        }
    }
    end
}
