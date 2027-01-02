//! Writing recovered streams into a new MP4 or MOV.
//!
//! A [`Builder`] takes pictures and sound in the order they come out of the damaged file and
//! writes their bytes straight into the output's media data, so a file of any size needs only
//! a few dozen bytes of memory per sample. [`Builder::finish`] then works out the timeline and
//! writes the index (`moov`) behind the media data.
//!
//! # The timeline
//!
//! 1. **Continuous stretches.** Time stamps wrap around (a transport stream's after 26.5
//!    hours) and jump (a recorder restarted, two files joined). Each stream is cut into
//!    stretches without jumps, and a single wrong stamp is ignored. A jump forwards right
//!    after missing bytes is lost time, not a restart.
//! 2. **What can be shown.** A picture with bytes missing is left out. When others refer to
//!    it, so is everything up to the next picture where decoding can start. This is why the
//!    result decodes without errors.
//! 3. **Holding still.** Every remaining picture keeps its own time. Where pictures are
//!    missing, the one before holds until the next.
//! 4. **Sound.** Sound frames keep their own times too. Missing sound becomes silence, sound
//!    before the first picture or after the last is left out, and the track ends with the
//!    picture.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::layout::FrameRate;
use crate::mp4::atom::{Atom, Body};
use crate::mp4::bytes::PutBe;
use crate::mp4::synth;
use crate::mp4::tables::{self, TimedHeader};
use crate::pipeline::score::clock;
use crate::pipeline::{Loss, LossKind};

use super::audio;
use super::entries::{self, Pcm};
use super::video::{self, Key, Picture, Refs};

const SECOND: i64 = 1_000_000_000;
/// Longest jump forwards that is taken for a pause in the recording rather than a new clock.
const MAX_PAUSE: i64 = 10;
/// The same where bytes are missing: the time was recorded and lost.
const MAX_LOST: i64 = 60;
/// How far decode times may step back before it is a jump.
const MAX_BACK: i64 = 2;
/// How far apart marked starting points may be before unmarked intra pictures are used.
const MAX_WAIT: i64 = 10 * SECOND;
/// Most pictures left out before a gap to keep display positions in order.
const MAX_TRIM: usize = 16;
/// Most pictures in a row that nothing refers to, plus one.
const MAX_UNREFERRED: f64 = 4.5;
/// Sound this far off its time is moved: silence goes in, or a frame is left out.
const SOUND_SLACK: i64 = 30_000_000;
/// Sound losses shorter than this are not worth a line in the report.
const SOUND_LOSS: i64 = 100_000_000;

/// How a stream counts time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub per_second: u32,
    /// Time stamps start again at 0 after this many ticks.
    pub wrap: Option<i64>,
}

impl Clock {
    pub const NANOS: Clock = Clock {
        per_second: 1_000_000_000,
        wrap: None,
    };

    /// `a - b`, across a wrap.
    pub(super) fn diff(&self, a: i64, b: i64) -> i64 {
        let d = a.saturating_sub(b);
        match self.wrap {
            Some(w) => (d + w / 2).rem_euclid(w) - w / 2,
            None => d,
        }
    }

    fn nanos(&self, t: i64) -> i64 {
        (t as i128 * SECOND as i128 / self.per_second.max(1) as i128) as i64
    }
}

/// How a sound track is stored.
#[derive(Clone, Debug, PartialEq)]
pub enum SoundKind {
    Compressed {
        /// The sample entry, header included.
        entry: Vec<u8>,
        rate: u32,
        /// Sound samples in one frame.
        samples: u32,
        /// One silent frame of the same format, when there is one.
        silence: Option<Vec<u8>>,
    },
    Pcm(Pcm),
}

impl SoundKind {
    pub fn of(f: &audio::Format, quicktime: bool) -> Self {
        SoundKind::Compressed {
            entry: entries::compressed(f, quicktime),
            rate: f.rate,
            samples: f.samples,
            silence: f.silence(),
        }
    }

    fn rate(&self) -> u32 {
        match self {
            SoundKind::Compressed { rate, .. } => *rate,
            SoundKind::Pcm(p) => p.rate,
        }
        .max(1)
    }
}

/// The timecode of the first picture in the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timecode {
    /// Frames since midnight, as the timecode counts them.
    pub start: u32,
    /// Frames in one second of timecode.
    pub base: u32,
    pub drop: bool,
}

/// The picture track, known in full only after the last picture.
#[derive(Clone, Debug)]
pub struct PictureTrack {
    /// The sample entry, header included.
    pub entry: Vec<u8>,
    /// Size a player shows.
    pub width: u32,
    pub height: u32,
    /// Frames per second the stream itself states.
    pub fps: Option<f64>,
}

#[derive(Clone, Debug)]
struct PictureRec {
    offset: u64,
    size: u32,
    pts: Option<i64>,
    dts: Option<i64>,
    key: Key,
    reference: bool,
    refs: Refs,
    order: Option<(u32, i64)>,
    order_bits: Option<video::OrderBits>,
    broken: bool,
    after_gap: bool,
    /// Steps between this picture and the ones around it, when only display times are known.
    apart: Option<f64>,
    source: u64,
}

#[derive(Clone, Debug)]
struct SoundRec {
    offset: u64,
    /// Bytes.
    size: u32,
    /// PCM frames in it, or how many times the track's usual frame length it lasts.
    frames: u32,
    pts: Option<i64>,
    after_gap: bool,
    source: u64,
    /// A decoder found it damaged.
    bad: bool,
}

struct SoundTrack {
    kind: SoundKind,
    clock: Clock,
    recs: Vec<SoundRec>,
}

/// What [`Builder::finish`] made.
#[derive(Clone, Debug, Default)]
pub struct Built {
    pub seconds: f64,
    pub frames: u64,
    /// Pictures the recording had over the same time, as far as its time stamps say.
    pub expected_frames: u64,
    /// The length with what was lost at the start.
    pub expected_seconds: f64,
    pub fps: f64,
    pub losses: Vec<Loss>,
    pub notes: Vec<String>,
    /// Pictures left out.
    pub dropped: u64,
}

/// Writes a new MP4 or MOV from recovered samples.
pub struct Builder {
    path: PathBuf,
    file: BufWriter<File>,
    /// Where the media data box starts.
    mdat: u64,
    pos: u64,
    pictures: Vec<PictureRec>,
    clock: Clock,
    sounds: Vec<SoundTrack>,
    /// End of the recovered samples; silence and the index come after it.
    data_end: Option<u64>,
    /// The input stops before the recording does.
    cut_off: bool,
    /// Written as a timecode track.
    pub timecode: Option<Timecode>,
    /// The container has display times but no decode times (Matroska).
    pub shown_times_only: bool,
    /// Pictures at which another recording starts.
    restarts: Vec<usize>,
}

impl Builder {
    /// Starts a new file. `quicktime`: MOV instead of MP4.
    pub fn create(path: &Path, quicktime: bool, clock: Clock) -> Result<Self> {
        let err = |e| Error::io(format!("cannot create {}", path.display()), e);
        let f = File::options()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(err)?;
        let mut file = BufWriter::with_capacity(4 << 20, f);
        let ftyp = synth::plain_ftyp(quicktime);
        let mut head = ftyp.clone();
        head.put_u32(1);
        head.extend_from_slice(b"mdat");
        head.put_u64(16);
        file.write_all(&head).map_err(err)?;
        Ok(Builder {
            path: path.to_path_buf(),
            file,
            mdat: ftyp.len() as u64,
            pos: head.len() as u64,
            pictures: Vec::new(),
            clock,
            sounds: Vec::new(),
            data_end: None,
            cut_off: false,
            timecode: None,
            shown_times_only: false,
            restarts: Vec::new(),
        })
    }

    pub fn add_sound_track(&mut self, kind: SoundKind, clock: Clock) -> usize {
        self.sounds.push(SoundTrack {
            kind,
            clock,
            recs: Vec::new(),
        });
        self.sounds.len() - 1
    }

    fn write(&mut self, data: &[u8]) -> Result<u64> {
        let at = self.pos;
        self.file
            .write_all(data)
            .map_err(|e| Error::io(format!("cannot write {}", self.path.display()), e))?;
        self.pos += data.len() as u64;
        Ok(at)
    }

    pub fn picture(&mut self, p: &Picture) -> Result<()> {
        // A broken picture is only a place in time: its bytes are of no use.
        let offset = if p.broken {
            self.pos
        } else {
            self.write(&p.data)?
        };
        self.pictures.push(PictureRec {
            offset,
            size: p.data.len() as u32,
            pts: p.pts,
            dts: p.dts.or(p.pts),
            key: p.key,
            reference: p.reference,
            refs: p.refs,
            order: p.order,
            order_bits: p.order_bits,
            broken: p.broken || p.data.is_empty(),
            after_gap: p.after_gap,
            apart: None,
            source: p.source,
        });
        Ok(())
    }

    /// One compressed sound frame.
    pub fn sound(&mut self, track: usize, f: &audio::Frame) -> Result<()> {
        self.sound_lasting(track, f, 1)
    }

    /// The same for codecs whose frames differ in length: `units` times the length that the
    /// track's [`SoundKind`] states.
    pub fn sound_lasting(&mut self, track: usize, f: &audio::Frame, units: u32) -> Result<()> {
        let offset = self.write(&f.data)?;
        self.sounds[track].recs.push(SoundRec {
            offset,
            size: f.data.len() as u32,
            frames: units,
            pts: f.pts,
            after_gap: f.after_gap,
            source: f.source,
            bad: false,
        });
        Ok(())
    }

    /// Whole PCM frames (a sample of every channel each).
    pub fn pcm(
        &mut self,
        track: usize,
        data: &[u8],
        pts: Option<i64>,
        after_gap: bool,
        source: u64,
    ) -> Result<()> {
        let SoundKind::Pcm(p) = &self.sounds[track].kind else {
            return Ok(());
        };
        let fb = p.frame_bytes().max(1);
        let frames = data.len() as u32 / fb;
        if frames == 0 {
            return Ok(());
        }
        let offset = self.write(&data[..(frames * fb) as usize])?;
        self.sounds[track].recs.push(SoundRec {
            offset,
            size: frames * fb,
            frames,
            pts,
            after_gap,
            source,
            bad: false,
        });
        Ok(())
    }

    /// The input ends inside a picture or a packet.
    pub fn cut_off(&mut self, yes: bool) {
        self.cut_off |= yes;
    }

    /// Another recording, with a clock of its own, starts here.
    pub fn restart(&mut self) {
        self.restarts.push(self.pictures.len());
    }

    pub fn sound_tracks(&self) -> usize {
        self.sounds.len()
    }

    /// Leaves out the pictures a decoder stumbled over. `errors` holds, for each error, the
    /// time of the last picture put out before it ([`super::check::errors`]). Returns how many
    /// were left out. Call [`Builder::finish`] again after it.
    pub fn leave_out_pictures(&mut self, errors: &[Option<f64>], fps: Option<f64>) -> usize {
        let Ok(p) = plan_pictures(&self.pictures, self.clock, fps, false) else {
            return 0;
        };
        let mut shown = p.at.clone();
        shown.sort_unstable();
        // A decoder holds back as many pictures as display order can lag behind.
        let tick = p.durations.iter().copied().min().unwrap_or(1).max(1);
        let held = (p.shift / tick) as usize;
        let mut n = 0;
        // Up to here the pictures are already lost with an earlier one.
        let mut until = 0;
        for e in errors {
            let after = match e {
                Some(t) => {
                    let t = (t * p.timescale as f64).round() as u64 + tick as u64 / 2;
                    shown.partition_point(|&s| s <= t)
                }
                None => 0,
            };
            let last = (after + held).min(p.kept.len() - 1);
            if after >= p.kept.len() || last < until {
                continue;
            }
            for k in after.max(until)..=last {
                self.pictures[p.kept[k]].broken = true;
                n += 1;
            }
            // Errors go on until decoding starts anew.
            until = (last + 1..p.kept.len())
                .find(|&k| matches!(self.pictures[p.kept[k]].key, Key::Clean | Key::Open))
                .map_or(p.kept.len(), |k| k + 1);
        }
        n
    }

    /// The same for a sound track.
    pub fn leave_out_sound(
        &mut self,
        track: usize,
        errors: &[Option<f64>],
        fps: Option<f64>,
    ) -> usize {
        if errors.is_empty() {
            return 0;
        }
        let Ok(video) = plan_pictures(&self.pictures, self.clock, fps, false) else {
            return 0;
        };
        // Silent tracks are left out of the file, so the decoder's count skips them.
        let filled: Vec<usize> = (0..self.sounds.len())
            .filter(|&i| {
                plan_sound(&self.sounds[i], &video, i, self.sounds.len())
                    .pieces
                    .iter()
                    .any(|p| p.offset.is_some())
            })
            .collect();
        let Some(&track) = filled.get(track) else {
            return 0;
        };
        let s = plan_sound(&self.sounds[track], &video, track, self.sounds.len());
        let rate = self.sounds[track].kind.rate() as f64;
        let mut n = 0;
        for e in errors {
            let mut at = -(s.skip as f64) / rate;
            for p in &s.pieces {
                let to = at + p.samples as f64 / rate;
                let next = e.is_none_or(|e| at > e + 1e-4);
                if let (true, Some(rec)) = (next, p.rec) {
                    if !self.sounds[track].recs[rec].bad {
                        self.sounds[track].recs[rec].bad = true;
                        n += 1;
                    }
                    break;
                }
                at = to;
            }
        }
        n
    }

    /// Works out the timeline and writes the index. `time`: seconds since 1904, for the
    /// file's date.
    pub fn finish(&mut self, video: &PictureTrack, time: u64) -> Result<Built> {
        if self.shown_times_only && self.data_end.is_none() {
            decode_times(&mut self.pictures, &self.restarts, self.clock);
        }
        let end = *self.data_end.get_or_insert(self.pos);
        let io = |path: &Path, e| Error::io(format!("cannot write {}", path.display()), e);
        // A second run starts again behind the samples.
        self.file.flush().map_err(|e| io(&self.path, e))?;
        self.file
            .get_ref()
            .set_len(end)
            .map_err(|e| io(&self.path, e))?;
        self.file
            .seek(SeekFrom::Start(end))
            .map_err(|e| io(&self.path, e))?;
        self.pos = end;

        let plan = plan_pictures(&self.pictures, self.clock, video.fps, self.cut_off)
            .map_err(Error::Unsupported)?;
        let mut built = Built {
            seconds: plan.seconds(),
            frames: plan.kept.len() as u64,
            expected_frames: plan.slots
                + ((plan.lead_seconds + plan.tail_seconds) * plan.fps).round() as u64,
            expected_seconds: plan.seconds() + plan.lead_seconds + plan.tail_seconds,
            fps: plan.fps,
            losses: plan.losses.clone(),
            notes: plan.notes.clone(),
            dropped: (self.pictures.len() - plan.kept.len()) as u64,
        };
        const MOVIE: u32 = 90_000;
        let total = (plan.seconds() * MOVIE as f64).round() as u64;
        let mut traks = Vec::new();

        // The picture track.
        let locations: Vec<(u64, u32)> = plan
            .kept
            .iter()
            .map(|&i| (self.pictures[i].offset, self.pictures[i].size))
            .collect();
        let (chunks, sizes) = chunked(&locations);
        let mut trak = synth::video_trak(
            1,
            video.entry.clone(),
            plan.timescale,
            1,
            (video.width, video.height),
        );
        let mut t = vec![tables::build_stts(&runs(&plan.durations))];
        if !plan.all_sync {
            t.push(tables::build_stss(&plan.sync));
        }
        if plan.offsets.iter().any(|&o| o != plan.offsets[0]) || plan.shift > 0 {
            t.push(tables::build_ctts(&plan.offsets));
        }
        t.push(tables::build_stsc(
            &chunks.iter().map(|c| c.1).collect::<Vec<_>>(),
        ));
        t.push(tables::build_stsz(&sizes));
        t.push(tables::build_co64(
            &chunks.iter().map(|c| c.0).collect::<Vec<_>>(),
        ));
        let media: u64 = plan.durations.iter().map(|&d| d as u64).sum();
        complete(&mut trak, t, total, media, plan.shift as i64, time)?;
        traks.push(trak);

        // The sound tracks.
        for i in 0..self.sounds.len() {
            let s = plan_sound(&self.sounds[i], &plan, i, self.sounds.len());
            built.notes.extend(s.notes.iter().cloned());
            if s.pieces.iter().all(|p| p.offset.is_none()) {
                built.losses.push(
                    Loss::new(
                        None,
                        format!(
                            "Sound track {} holds no sound that goes with the picture and was \
                             left out.",
                            i + 1
                        ),
                    )
                    .kind(LossKind::Track),
                );
                continue;
            }
            built.losses.extend(s.losses.iter().cloned());
            let kind = self.sounds[i].kind.clone();
            let trak = match &kind {
                SoundKind::Compressed {
                    entry,
                    rate,
                    samples,
                    silence,
                } => {
                    let quiet = match silence {
                        Some(q) if s.pieces.iter().any(|p| p.offset.is_none()) => {
                            (self.write(q)?, q.len() as u32)
                        }
                        _ => (0, 0),
                    };
                    let mut at = Vec::new();
                    let mut lengths = Vec::new();
                    let mut late = 0u64;
                    for p in &s.pieces {
                        match p.offset {
                            Some(o) => {
                                at.push((o, p.size));
                                lengths.push(p.samples as u32);
                            }
                            None if silence.is_some() => {
                                for _ in 0..p.samples / *samples as u64 {
                                    at.push(quiet);
                                    lengths.push(*samples);
                                }
                            }
                            // No silence to insert: the frame before lasts longer.
                            None => match lengths.last_mut() {
                                Some(l) => *l = l.saturating_add(p.samples as u32),
                                // Nothing before it: the track starts later.
                                None => late = p.samples.saturating_sub(s.skip),
                            },
                        }
                    }
                    let (chunks, sizes) = chunked(&at);
                    let media: u64 = lengths.iter().map(|&l| l as u64).sum();
                    let mut trak = synth::sound_trak(2, entry.clone(), *rate);
                    let t = vec![
                        tables::build_stts(&runs(&lengths)),
                        tables::build_stsc(&chunks.iter().map(|c| c.1).collect::<Vec<_>>()),
                        tables::build_stsz(&sizes),
                        tables::build_co64(&chunks.iter().map(|c| c.0).collect::<Vec<_>>()),
                    ];
                    let skip = if late > 0 { 0 } else { s.skip };
                    complete(&mut trak, t, total, media, skip as i64, time)?;
                    if late > 0 {
                        start_late(&mut trak, late * MOVIE as u64 / *rate as u64, total);
                    }
                    trak
                }
                SoundKind::Pcm(p) => {
                    let fb = p.frame_bytes().max(1) as u64;
                    let longest = s
                        .pieces
                        .iter()
                        .filter(|p| p.offset.is_none())
                        .map(|p| p.samples)
                        .max()
                        .unwrap_or(0)
                        .min(p.rate as u64);
                    let quiet = if longest > 0 {
                        let fill = if p.bits == 8 { 0x80 } else { 0 };
                        self.write(&vec![fill; (longest * fb) as usize])?
                    } else {
                        0
                    };
                    let mut chunks: Vec<(u64, u32)> = Vec::new();
                    for piece in &s.pieces {
                        let mut left = piece.samples;
                        let mut from = piece.offset.unwrap_or(quiet);
                        while left > 0 {
                            let n = left.min(p.rate as u64);
                            match chunks.last_mut() {
                                Some((o, c))
                                    if piece.offset.is_some()
                                        && *o + *c as u64 * fb == from
                                        && (*c as u64 + n) <= p.rate as u64 =>
                                {
                                    *c += n as u32
                                }
                                _ => chunks.push((from, n as u32)),
                            }
                            left -= n;
                            if piece.offset.is_some() {
                                from += n * fb;
                            }
                        }
                    }
                    let count: u64 = chunks.iter().map(|c| c.1 as u64).sum();
                    let mut trak = synth::sound_trak(2, entries::pcm(p), p.rate);
                    let t = vec![
                        tables::build_stts_constant(count, 1),
                        tables::build_stsc(&chunks.iter().map(|c| c.1).collect::<Vec<_>>()),
                        tables::build_stsz_fixed(
                            fb as u32,
                            u32::try_from(count).map_err(|_| {
                                Error::Unsupported("the sound is too long for one track".into())
                            })?,
                        ),
                        tables::build_co64(&chunks.iter().map(|c| c.0).collect::<Vec<_>>()),
                    ];
                    complete(&mut trak, t, total, count, 0, time)?;
                    trak
                }
            };
            traks.push(trak);
        }

        if let Some(t) = self.timecode {
            let step = SECOND as f64 / plan.fps;
            let first = plan.starts.iter().flatten().next();
            let late = first.map_or(0.0, |s| (s.0 - s.1) as f64 / step).round();
            let at = self.write(&(t.start.wrapping_add(late.max(0.0) as u32)).to_be_bytes())?;
            let mut code = timecode_track(t, plan.fps);
            let length = (total as f64 / MOVIE as f64 * code.1 as f64).round() as u64;
            let tables_ = vec![
                tables::build_stts(&[(1, length.min(u32::MAX as u64) as u32)]),
                tables::build_stsc(&[1]),
                tables::build_stsz(&[4]),
                tables::build_co64(&[at]),
            ];
            complete(&mut code.0, tables_, total, length, 0, time)?;
            let id = traks.len() as u32 + 1;
            traks[0].children_mut().insert(
                1,
                Atom::container(
                    b"tref",
                    vec![Atom::leaf(b"tmcd", id.to_be_bytes().to_vec())],
                ),
            );
            traks.push(code.0);
        }

        // The index, behind the media data.
        let mut children = vec![synth::mvhd(MOVIE, traks.len() as u32 + 1)];
        if let Body::Leaf(p) = &mut children[0].body {
            let mut h = TimedHeader::parse(p, 4).map_err(Error::Unsupported)?;
            h.duration = total;
            h.creation_time = time;
            h.modification_time = time;
            *p = h.to_payload();
        }
        for (i, mut t) in traks.into_iter().enumerate() {
            synth::set_track_id(&mut t, i as u32 + 1).map_err(Error::Unsupported)?;
            children.push(t);
        }
        let media_end = self.pos;
        self.write(&Atom::container(b"moov", children).to_bytes())?;
        self.file.flush().map_err(|e| io(&self.path, e))?;
        self.file
            .seek(SeekFrom::Start(self.mdat + 8))
            .and_then(|_| self.file.write_all(&(media_end - self.mdat).to_be_bytes()))
            .and_then(|_| self.file.flush())
            .map_err(|e| io(&self.path, e))?;
        self.file
            .get_ref()
            .sync_all()
            .map_err(|e| io(&self.path, e))?;
        Ok(built)
    }
}

/// A QuickTime timecode track, and its ticks per second.
fn timecode_track(t: Timecode, fps: f64) -> (Atom, u32) {
    let (timescale, frame_duration) = synth::rate_for(fps);
    let rate = FrameRate {
        timescale,
        frame_duration,
    };
    let mut trak = synth::tmcd_trak(1, rate, t.drop, 1);
    // QuickTime and editors look for the general media header that belongs to this track type.
    let mut gmin = vec![0; 4];
    for x in [0x0040, 0x8000, 0x8000, 0x8000, 0, 0] {
        gmin.put_u16(x);
    }
    let mut tcmi = vec![0; 4];
    for x in [0, 0, 12, 0, 0, 0, 0, 0xffff, 0xffff, 0xffff] {
        tcmi.put_u16(x);
    }
    tcmi.push(0);
    let head = Atom::container(
        b"gmhd",
        vec![
            Atom::leaf(b"gmin", gmin),
            Atom::container(b"tmcd", vec![Atom::leaf(b"tcmi", tcmi)]),
        ],
    );
    if let Some(minf) = trak.find_mut(&[b"mdia", b"minf"]) {
        minf.children_mut()[0] = head;
    }
    (trak, timescale)
}

/// Puts tables, durations and the edit list into a track.
fn complete(
    trak: &mut Atom,
    tables_: Vec<Atom>,
    movie_duration: u64,
    media_duration: u64,
    media_time: i64,
    time: u64,
) -> Result<()> {
    let bad = |e: String| Error::Unsupported(e);
    let set = |a: &mut Atom, middle: usize, duration: u64| -> Result<(), String> {
        let mut h = TimedHeader::parse(a.payload().unwrap_or_default(), middle)?;
        h.duration = duration;
        h.creation_time = time;
        h.modification_time = time;
        a.body = Body::Leaf(h.to_payload());
        Ok(())
    };
    set(
        trak.find_mut(&[b"tkhd"])
            .ok_or_else(|| bad("no tkhd".into()))?,
        8,
        movie_duration,
    )
    .map_err(bad)?;
    set(
        trak.find_mut(&[b"mdia", b"mdhd"])
            .ok_or_else(|| bad("no mdhd".into()))?,
        4,
        media_duration,
    )
    .map_err(bad)?;
    let edts = Atom::container(
        b"edts",
        vec![tables::build_elst(movie_duration, media_time)],
    );
    trak.children_mut().insert(1, edts);
    let stbl = trak
        .find_mut(&[b"mdia", b"minf", b"stbl"])
        .ok_or_else(|| bad("no stbl".into()))?;
    stbl.children_mut().retain(|a| a.kind.0 == *b"stsd");
    stbl.children_mut().extend(tables_);
    Ok(())
}

/// An edit list that waits `wait` (movie ticks) before the track plays.
fn start_late(trak: &mut Atom, wait: u64, total: u64) {
    let mut p = vec![1, 0, 0, 0]; // version 1: 64-bit times
    p.put_u32(2);
    p.put_u64(wait);
    p.put_u64(u64::MAX); // -1: an empty edit
    p.put_u32(0x0001_0000);
    p.put_u64(total.saturating_sub(wait));
    p.put_u64(0);
    p.put_u32(0x0001_0000);
    if let Some(e) = trak.find_mut(&[b"edts"]) {
        *e = Atom::container(b"edts", vec![Atom::leaf(b"elst", p)]);
    }
}

/// Run-length encodes durations for `stts`.
fn runs(d: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &x in d {
        match out.last_mut() {
            Some((n, last)) if *last == x => *n += 1,
            _ => out.push((1, x)),
        }
    }
    out
}

/// Groups samples that sit back to back into chunks: `(offset, samples)`, and the sizes.
fn chunked(at: &[(u64, u32)]) -> (Vec<(u64, u32)>, Vec<u32>) {
    let mut chunks: Vec<(u64, u32)> = Vec::new();
    let mut end = 0;
    for &(o, n) in at {
        match chunks.last_mut() {
            Some((_, c)) if end == o && *c < 64 => *c += 1,
            _ => chunks.push((o, 1)),
        }
        end = o + n as u64;
    }
    (chunks, at.iter().map(|a| a.1).collect())
}

// ---------------------------------------------------------------------------------------------
// Stretches of continuous time
// ---------------------------------------------------------------------------------------------

/// A stretch of one stream without a jump in its time stamps.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stretch {
    /// First and last time, in ticks counted on from the first stamp.
    min: i64,
    max: i64,
    /// Where in the input file it starts and ends.
    source: (u64, u64),
}

/// Cuts a stream into stretches: for every record its stretch and time, when it has one.
fn stretches(
    clock: Clock,
    recs: &[(Option<i64>, bool, u64)],
) -> (Vec<Option<(usize, i64)>>, Vec<Stretch>) {
    let sec = clock.per_second as i64;
    let mut out = vec![None; recs.len()];
    let mut all: Vec<Stretch> = Vec::new();
    let mut last: Option<(i64, i64)> = None;
    let mut gap = false;
    for (i, &(raw, after_gap, source)) in recs.iter().enumerate() {
        gap |= after_gap;
        let Some(r) = raw else { continue };
        let t = match last {
            None => None,
            Some((lr, lt)) => {
                let d = clock.diff(r, lr);
                let limit = if gap { MAX_LOST } else { MAX_PAUSE };
                // Decode times never go back, however little, unless a new clock starts.
                let restarts = d < 0 && {
                    let next: Vec<i64> = recs[i + 1..].iter().filter_map(|n| n.0).take(4).collect();
                    !next.is_empty()
                        && next
                            .iter()
                            .all(|&n| clock.diff(n, r) > 0 && clock.diff(n, lr) < 0)
                };
                if restarts {
                    None
                } else if d < -MAX_BACK * sec || d > limit * sec {
                    // One wrong stamp, or a new clock? The next stamps tell.
                    let near = |x: i64| {
                        recs[i + 1..]
                            .iter()
                            .filter_map(|n| n.0)
                            .take(4)
                            .filter(|&n| clock.diff(n, x).abs() < 5 * sec)
                            .count()
                    };
                    let (new, old) = (near(r), near(lr));
                    if new == 0 || new < old {
                        continue;
                    }
                    None
                } else {
                    Some(lt + d)
                }
            }
        };
        let t = match t {
            Some(t) => {
                let s = all.last_mut().expect("a stamp was seen");
                s.min = s.min.min(t);
                s.max = s.max.max(t);
                s.source.1 = s.source.1.max(source);
                t
            }
            None => {
                all.push(Stretch {
                    min: r,
                    max: r,
                    source: (source, source),
                });
                r
            }
        };
        out[i] = Some((all.len() - 1, t));
        last = Some((r, t));
        gap = false;
    }
    (out, all)
}

// ---------------------------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct PicturePlan {
    /// Records in the output, in decode order.
    kept: Vec<usize>,
    /// Display time of each kept picture, in ticks from the first.
    at: Vec<u64>,
    timescale: u32,
    durations: Vec<u32>,
    offsets: Vec<u32>,
    shift: u32,
    sync: Vec<u32>,
    all_sync: bool,
    fps: f64,
    /// Places for a picture over the whole timeline.
    slots: u64,
    /// Lost before the first picture that can be shown.
    lead_seconds: f64,
    /// Lost after the last one.
    tail_seconds: f64,
    losses: Vec<Loss>,
    notes: Vec<String>,
    /// Per stretch: its time in the source, in nanoseconds, that is `starts[i].1` in the output.
    starts: Vec<Option<(i64, i64)>>,
    stretches: Vec<Stretch>,
    /// Spans where the picture holds, in nanoseconds.
    holds: Vec<(i64, i64)>,
}

impl PicturePlan {
    fn seconds(&self) -> f64 {
        self.durations.iter().map(|&d| d as u64).sum::<u64>() as f64 / self.timescale.max(1) as f64
    }
}

/// The usual distance between pictures in nanoseconds, from their sorted times.
fn usual_step(sorted: &[Vec<i64>], stated: Option<f64>) -> Option<f64> {
    let mut diffs: Vec<i64> = sorted
        .iter()
        .flat_map(|v| v.windows(2).map(|w| w[1] - w[0]))
        .filter(|&d| d > 0)
        .collect();
    let stated = stated.filter(|f| (1.0..=1000.0).contains(f));
    if diffs.is_empty() {
        return stated.map(|f| SECOND as f64 / f);
    }
    let mid = diffs.len() / 2;
    let median = *diffs.select_nth_unstable(mid).1 as f64;
    // The mean over whole steps is finer than any single, rounded stamp.
    let (mut time, mut steps) = (0.0, 0.0);
    for &d in &diffs {
        let n = (d as f64 / median).round();
        if n >= 1.0 && (d as f64 - n * median).abs() < 0.2 * median {
            time += d as f64;
            steps += n;
        }
    }
    let mean = if steps > 0.0 { time / steps } else { median };
    // Stamps are rounded to 1 ms in some containers: the shorter the clip, the less exact.
    let slack = (2.0e6 / time.max(1.0)).clamp(3e-4, 5e-3);
    let near = |f: f64| ((SECOND as f64 / f) / mean - 1.0).abs();
    if let Some(f) = stated.filter(|&f| near(f) <= slack.max(1e-3) && near(f) <= 5e-3) {
        return Some(SECOND as f64 / f);
    }
    const RATES: [f64; 16] = [
        24_000.0 / 1001.0,
        24.0,
        25.0,
        30_000.0 / 1001.0,
        30.0,
        48_000.0 / 1001.0,
        48.0,
        50.0,
        60_000.0 / 1001.0,
        60.0,
        100.0,
        120_000.0 / 1001.0,
        120.0,
        240_000.0 / 1001.0,
        240.0,
        15.0,
    ];
    let best = RATES
        .into_iter()
        .min_by(|a, b| near(*a).total_cmp(&near(*b)))?;
    Some(if near(best) <= slack {
        SECOND as f64 / best
    } else {
        mean
    })
}

/// Gives every picture a display and a decode time in nanoseconds, within its stretch.
struct Times {
    stretch: Vec<usize>,
    pts: Vec<i64>,
    dts: Vec<i64>,
    step: f64,
    stretches: Vec<Stretch>,
}

/// Display times for pictures that have only a place in decode order (MXF): each group of
/// pictures is shown from the time its first picture is decoded, in the order the stream gives.
fn display_times(recs: &mut [PictureRec]) {
    let mut steps: Vec<i64> = recs
        .windows(2)
        .filter_map(|w| Some(w[1].dts? - w[0].dts?))
        .filter(|&d| d > 0)
        .collect();
    if steps.is_empty() {
        return;
    }
    let mid = steps.len() / 2;
    let step = *steps.select_nth_unstable(mid).1;
    let unit = order_unit(recs);
    let mut from = 0;
    while from < recs.len() {
        // A group lasts while positions count on. After a gap the count may be off: the next
        // picture where decoding can start begins a new group.
        let mut gap = false;
        let to = (from + 1..recs.len())
            .find(|&i| {
                gap |= recs[i].after_gap;
                let on = matches!(
                    (recs[i - 1].order, recs[i].order),
                    (Some(x), Some(y)) if x.0 == y.0
                );
                !on || gap && recs[i].key != Key::No
            })
            .unwrap_or(recs.len());
        let start = (from..to).find(|&i| recs[i].key != Key::No).unwrap_or(from);
        if let (Some((_, first)), Some(at)) = (recs[start].order, recs[start].dts) {
            // Pictures coded after the first one but shown before it.
            let lowest = recs[start + 1..to]
                .iter()
                .take_while(|r| !r.reference || r.order.is_some_and(|o| o.1 < first))
                .filter_map(|r| r.order)
                .map(|o| o.1)
                .fold(first, i64::min);
            for r in &mut recs[from..to] {
                r.pts = r.order.map(|o| at + (o.1 - lowest) * step / unit);
            }
        }
        from = to;
    }
}

/// Decode times for pictures that have only display times (Matroska): each is decoded when the
/// next picture in display order is due, counted over one recording.
fn decode_times(recs: &mut [PictureRec], restarts: &[usize], clock: Clock) {
    let second = clock.per_second as i64;
    // A clock that jumps back starts a new part. One wrong time does not.
    let mut from = vec![0];
    let mut newest = i64::MIN;
    for i in 0..recs.len() {
        let Some(p) = recs[i].pts else { continue };
        let back = newest != i64::MIN && p < newest - MAX_BACK * second && {
            let mut next = recs[i + 1..].iter().filter_map(|r| r.pts).take(8);
            next.all(|n| n < newest - MAX_BACK * second)
        };
        if back || restarts.contains(&i) {
            from.push(i);
            newest = p;
        }
        newest = newest.max(p);
    }
    from.push(recs.len());
    for w in from.windows(2) {
        let part = &mut recs[w[0]..w[1]];
        let mut times: Vec<i64> = part.iter().filter_map(|r| r.pts).collect();
        times.sort_unstable();
        let mut diffs: Vec<i64> = times.windows(2).map(|w| w[1] - w[0]).collect();
        diffs.retain(|&d| d > 0);
        diffs.sort_unstable();
        let step = diffs.get(diffs.len() / 2).copied().unwrap_or(1) as f64;
        let mut next = times.iter();
        for r in part.iter_mut() {
            r.dts = r.pts.and(next.next().copied());
        }
        // The decode times say little about where a picture is missing: display order hides
        // the place. So the longest step among the pictures around it counts.
        for i in 0..part.len() {
            let near = &part[i.saturating_sub(MAX_TRIM)..(i + MAX_TRIM).min(part.len())];
            part[i].apart = Some(if part[i].after_gap {
                let mut t: Vec<i64> = near.iter().filter_map(|r| r.pts).collect();
                t.sort_unstable();
                let most = t.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0);
                most as f64 / step
            } else {
                1.0
            });
        }
    }
}

/// How much the display position grows from one picture to the next.
fn order_unit(recs: &[PictureRec]) -> i64 {
    recs.windows(2)
        .filter_map(|w| Some((w[0].order?, w[1].order?)))
        .filter(|(a, b)| a.0 == b.0 && a.1 != b.1)
        .map(|(a, b)| (a.1 - b.1).abs())
        .min()
        .map_or(1, |u| u.clamp(1, 1 << 20))
}

fn picture_times(recs: &[PictureRec], clock: Clock, stated: Option<f64>) -> Option<Times> {
    let own;
    let recs = if recs.iter().all(|r| r.pts.is_none()) && recs.iter().any(|r| r.dts.is_some()) {
        let mut v = recs.to_vec();
        display_times(&mut v);
        own = v;
        &own[..]
    } else {
        recs
    };
    let raw: Vec<_> = recs
        .iter()
        .map(|r| (r.dts, r.after_gap || r.broken, r.source))
        .collect();
    let (placed, mut all) = stretches(clock, &raw);
    let sec = clock.per_second as i64;
    let mut known: Vec<Option<(usize, i64, Option<i64>)>> = Vec::with_capacity(recs.len());
    for (r, p) in recs.iter().zip(&placed) {
        known.push(p.map(|(s, d)| {
            let shown = r
                .pts
                .zip(r.dts)
                .map(|(p, d)| clock.diff(p, d))
                .filter(|&c| c >= -sec && c <= 10 * sec)
                .map(|c| clock.nanos(d + c));
            (s, clock.nanos(d), shown)
        }));
    }
    let mut sorted: Vec<Vec<i64>> = vec![Vec::new(); all.len()];
    for k in known.iter().flatten() {
        if let Some(p) = k.2 {
            sorted[k.0].push(p);
        }
    }
    sorted.iter_mut().for_each(|v| v.sort_unstable());
    let step = usual_step(&sorted, stated)?;
    if all.is_empty() {
        // No time stamps at all: pictures in display order, one step apart.
        all.push(Stretch {
            min: 0,
            max: 0,
            source: (0, u64::MAX),
        });
        let mut order: Vec<usize> = (0..recs.len()).collect();
        if recs.iter().all(|r| r.order.is_some()) {
            order.sort_by_key(|&i| (recs[i].order, i));
        }
        let mut pts = vec![0; recs.len()];
        for (rank, &i) in order.iter().enumerate() {
            pts[i] = (rank as f64 * step) as i64;
        }
        return Some(Times {
            stretch: vec![0; recs.len()],
            pts,
            dts: (0..recs.len()).map(|i| (i as f64 * step) as i64).collect(),
            step,
            stretches: all,
        });
    }
    // Display positions count in this unit per picture.
    let mut unit = i64::MAX;
    for w in recs.windows(2) {
        if let (Some(a), Some(b)) = (w[0].order, w[1].order) {
            if a.0 == b.0 && a.1 != b.1 {
                unit = unit.min((a.1 - b.1).abs());
            }
        }
    }
    let per_unit = step / unit.clamp(1, 1 << 20) as f64;
    let n = recs.len();
    let mut t = Times {
        stretch: vec![0; n],
        pts: vec![0; n],
        dts: vec![0; n],
        step,
        stretches: all,
    };
    let first = known.iter().position(Option::is_some)?;
    let (s0, d0, _) = known[first]?;
    for i in 0..n {
        let (s, d) = match known[i] {
            Some((s, d, _)) => (s, d),
            None if i < first => (s0, d0 - ((first - i) as f64 * step) as i64),
            None => (t.stretch[i - 1], t.dts[i - 1] + step as i64),
        };
        t.stretch[i] = s;
        t.dts[i] = d;
        t.pts[i] = match known[i].and_then(|k| k.2) {
            Some(p) => p,
            // Without a stamp of its own: from the display position, counted from a picture
            // that has one.
            None => {
                let from = |j: usize| {
                    let (a, b) = (recs[i].order?, recs[j].order?);
                    let p = known[j].filter(|k| k.0 == s)?.2?;
                    (a.0 == b.0 && unit != i64::MAX)
                        .then(|| p + ((a.1 - b.1) as f64 * per_unit) as i64)
                };
                (1..=64)
                    .flat_map(|k| [i.checked_sub(k), Some(i + k).filter(|&j| j < n)])
                    .flatten()
                    .find_map(from)
                    .unwrap_or(d)
            }
        };
    }
    Some(t)
}

/// Follows the display positions as a decoder works them out from their low bits. After lost
/// pictures it can take a later picture for an older one and throw it away.
#[derive(Clone, Copy, Default)]
struct Positions {
    /// High part and low bits of the last picture others refer to.
    last: (i64, i64),
    highest: Option<i64>,
    /// Its place in the count of reference pictures.
    count: Option<u32>,
}

impl Positions {
    fn position(&self, b: video::OrderBits) -> (i64, i64) {
        let (low, range) = (b.low as i64, b.range as i64);
        let (high, last) = self.last;
        let high = if low < last && last - low >= range / 2 {
            high + range
        } else if low > last && low - last > range / 2 {
            high - range
        } else {
            high
        };
        (high, low)
    }

    /// Whether a decoder would show this picture after the ones before it.
    fn accepts(&self, r: &PictureRec) -> bool {
        let (Some(bits), Some(highest)) = (r.order_bits, self.highest) else {
            return true;
        };
        let (high, low) = self.position(bits);
        // A decoder makes up pictures for lost ones, two positions apart from the last one on:
        // the new picture must come after those too.
        let made_up = match (bits.count, self.count) {
            (Some((n, range, kept)), Some(last)) => (n + 2 * range - last - 1)
                .rem_euclid(range.max(1))
                .min(kept),
            _ => 0,
        };
        r.key == Key::Clean || high + low > highest + 2 * made_up as i64
    }

    fn take(&mut self, r: &PictureRec) {
        let Some(bits) = r.order_bits else { return };
        if r.key == Key::Clean {
            *self = Positions::default();
        }
        let (high, low) = self.position(bits);
        if r.reference {
            self.last = (high, low);
            self.count = bits.count.map(|c| c.0);
        }
        self.highest = Some(self.highest.map_or(high + low, |h| h.max(high + low)));
    }
}

/// Whether decoding can start at each picture.
fn starts(recs: &[PictureRec], t: &Times) -> (Vec<bool>, bool) {
    let mut out = vec![false; recs.len()];
    let mut guessed = false;
    // Time of the next marked start, from the end backwards.
    let mut next: Option<(usize, i64)> = None;
    for i in (0..recs.len()).rev() {
        let r = &recs[i];
        if r.broken {
            continue;
        }
        match r.key {
            Key::Clean | Key::Open => {
                out[i] = true;
                next = Some((t.stretch[i], t.dts[i]));
            }
            Key::Intra => {
                let soon = next.is_some_and(|(s, d)| s == t.stretch[i] && d - t.dts[i] <= MAX_WAIT);
                out[i] = !soon;
                guessed |= !soon;
            }
            Key::No => {}
        }
    }
    (out, guessed)
}

fn plan_pictures(
    recs: &[PictureRec],
    clock: Clock,
    stated: Option<f64>,
    cut_off: bool,
) -> Result<PicturePlan, String> {
    if recs.is_empty() {
        return Err("no picture was found in the file".into());
    }
    let t = picture_times(recs, clock, stated).ok_or("the frame rate is not known")?;
    let step = t.step;
    let (start, guessed) = starts(recs, &t);
    let mut plan = PicturePlan {
        fps: SECOND as f64 / step,
        stretches: t.stretches.clone(),
        ..Default::default()
    };

    // Which pictures can be shown.
    let mut wait = true;
    let mut leading: Option<i64> = None;
    let mut guessed_used = false;
    let mut positions = Positions::default();
    let mut refused: Option<i64> = None;
    // The positions after each kept picture.
    let mut trail: Vec<Positions> = Vec::new();
    for (i, r) in recs.iter().enumerate() {
        let moved = i > 0 && t.stretch[i] != t.stretch[i - 1];
        // Steps from the picture before.
        let steps = match r.apart {
            _ if i == 0 || moved => 0.0,
            Some(n) => n,
            None => (t.dts[i] - t.dts[i - 1]) as f64 / step,
        };
        let on_time = (steps - 1.0).abs() < 0.5;
        let missing = match r.refs {
            // Only pictures that nothing refers to are gone: a few at most. After a longer
            // gap `frame_num`, which starts again with every group, fits by chance.
            Refs::Complete => r.after_gap && r.key == Key::No && steps > MAX_UNREFERRED,
            // `frame_num` also jumps in some valid streams: believe it when time jumps too, or
            // when bytes are known to be missing.
            Refs::Missing => r.after_gap || !on_time,
            Refs::Unknown => r.after_gap && !on_time,
        };
        if missing {
            wait = true;
        }
        if r.broken {
            // Nothing refers to it, so only this picture is lost.
            if r.reference {
                wait = true;
            }
            continue;
        }
        if wait {
            if !start[i] {
                continue;
            }
            // A decoder would take it for an older picture. Leaving out a few more pictures
            // before the damage can put it right; else a later start may do better.
            if !positions.accepts(r) {
                let fits = (1..=MAX_TRIM.min(trail.len().saturating_sub(1)))
                    .find(|k| trail[trail.len() - 1 - k].accepts(r));
                if let Some(k) = fits {
                    trail.truncate(trail.len() - k);
                    plan.kept.truncate(trail.len());
                    positions = trail[trail.len() - 1];
                } else {
                    let since = *refused.get_or_insert(t.dts[i]);
                    if (0..MAX_WAIT).contains(&(t.dts[i] - since)) {
                        continue;
                    }
                }
            }
            refused = None;
            wait = false;
            guessed_used |= r.key == Key::Intra && i > 0;
            leading = (r.key != Key::Clean).then_some(t.pts[i]);
        } else if let Some(k) = leading {
            // Shown before the picture decoding starts at, so it may refer to lost ones.
            if t.stretch[i] == t.stretch[i - 1] && t.pts[i] < k {
                continue;
            }
            if r.reference {
                leading = None;
            }
        }
        positions.take(r);
        trail.push(positions);
        plan.kept.push(i);
    }
    if plan.kept.is_empty() {
        return Err("no picture that decoding can start at was found".into());
    }
    if guessed && guessed_used {
        plan.notes.push(
            "The stream does not mark where decoding can start again after the damage. \
             FootageFix used its complete still pictures for that. This is a guess: if it is \
             wrong, some pictures after the damage show marks."
                .into(),
        );
    }

    // Stretches one after another: decoding goes on where it stopped.
    let n = t.stretches.len();
    let mut span: Vec<Option<(i64, i64)>> = vec![None; n];
    for &i in &plan.kept {
        let s = &mut span[t.stretch[i]];
        let p = t.pts[i];
        *s = Some(s.map_or((p, p), |(a, b)| (a.min(p), b.max(p))));
    }
    plan.starts = vec![None; n];
    let mut ends: Vec<(i64, i64)> = vec![(i64::MAX, i64::MIN); n];
    for i in 0..recs.len() {
        let e = &mut ends[t.stretch[i]];
        *e = (e.0.min(t.dts[i]), e.1.max(t.dts[i]));
    }
    let mut decoded: Option<i64> = None;
    for s in 0..n {
        let (from, to) = ends[s];
        let first = match (decoded, span[s]) {
            (Some(d), _) if from <= to => (from, d + step as i64),
            (None, Some((shown, _))) => (shown, 0),
            _ => continue,
        };
        decoded = Some(to - first.0 + first.1);
        if span[s].is_some() {
            plan.starts[s] = Some(first);
        }
    }
    let used = span.iter().flatten().count();
    if used > 1 {
        plan.notes.push(format!(
            "The recording's clock starts again {} time(s) inside the file. The parts play one \
             after another.",
            used - 1
        ));
    }
    let shown = |i: usize| {
        let (from, to) = plan.starts[t.stretch[i]]?;
        Some(t.pts[i] - from + to)
    };

    // Places on the timeline: a fixed grid when the pictures keep to one.
    let times: Vec<i64> = plan.kept.iter().filter_map(|&i| shown(i)).collect();
    let mut sorted: Vec<(i64, usize)> = times.iter().copied().zip(0..).collect();
    sorted.sort_unstable();
    let off = sorted
        .iter()
        .filter(|(p, _)| {
            let x = *p as f64 / step;
            (x - x.round()).abs() > 0.2
        })
        .count();
    let fixed = off * 50 <= sorted.len();
    let (timescale, tick) = if fixed {
        synth::rate_for(plan.fps)
    } else {
        (90_000, 1)
    };
    plan.timescale = timescale;
    let wanted: Vec<u64> = sorted
        .iter()
        .map(|&(p, _)| {
            if fixed {
                (p.max(0) as f64 / step).round() as u64
            } else {
                (p.max(0) as f64 * timescale as f64 / SECOND as f64).round() as u64
            }
        })
        .collect();
    let mut place = vec![0u64; sorted.len()];
    for (x, &(_, k)) in one_each(&wanted).into_iter().zip(&sorted) {
        place[k] = x;
    }
    let tick = tick as u64;
    let mut order: Vec<u64> = place.clone();
    order.sort_unstable();
    let last = if fixed {
        1
    } else {
        ((step * timescale as f64 / SECOND as f64).round() as u64).max(1)
    };
    plan.durations = order
        .windows(2)
        .map(|w| w[1] - w[0])
        .chain([last])
        .map(|d| (d * tick).min(u32::MAX as u64) as u32)
        .collect();
    let shift = order
        .iter()
        .zip(&place)
        .map(|(d, p)| d.saturating_sub(*p))
        .max()
        .unwrap_or(0);
    plan.shift = (shift * tick) as u32;
    plan.offsets = order
        .iter()
        .zip(&place)
        .map(|(d, p)| ((p + shift - d) * tick) as u32)
        .collect();
    plan.at = place.iter().map(|p| p * tick).collect();
    let one = if fixed { 1.0 } else { last as f64 };
    plan.slots = ((order.last().copied().unwrap_or(0) as f64 / one).round() as u64) + 1;

    // Keyframes. When complete restarts recur often enough, only those are listed: every
    // player can seek to them.
    let clean: Vec<usize> = (0..plan.kept.len())
        .filter(|&k| recs[plan.kept[k]].key == Key::Clean)
        .collect();
    let often = clean.len() > 1
        && clean.first() == Some(&0)
        && clean
            .windows(2)
            .map(|w| (w[0], w[1]))
            .chain([(*clean.last().unwrap_or(&0), plan.kept.len() - 1)])
            .all(|(a, b)| t.dts[plan.kept[b]].saturating_sub(t.dts[plan.kept[a]]) <= MAX_WAIT);
    let sync: Vec<u32> = (0..plan.kept.len())
        .filter(|&k| {
            let i = plan.kept[k];
            if often {
                recs[i].key == Key::Clean
            } else {
                // Not the guessed starts: a decoder that jumps to one may show nothing at all.
                k == 0 || (start[i] && recs[i].key != Key::Intra)
            }
        })
        .map(|k| k as u32 + 1)
        .collect();
    plan.all_sync = plan.kept.iter().all(|&i| recs[i].key != Key::No);
    plan.sync = sync;

    // What is missing: at the start.
    let first = plan.kept[0];
    let lead: Vec<i64> = (0..first)
        .filter(|&i| t.stretch[i] == t.stretch[first])
        .map(|i| t.pts[i])
        .collect();
    if let Some(&from) = lead.iter().min() {
        let s = (t.pts[first] - from).max(0) as f64 / SECOND as f64;
        if s > 0.0 {
            plan.lead_seconds = s;
            plan.losses.push(
                Loss::new(
                    Some(s),
                    format!(
                        "The first {} ({} frames) could not be shown: the picture they build on \
                         is not in the file.",
                        clock_text(s),
                        lead.len()
                    ),
                )
                .kind(LossKind::Damaged),
            );
        }
    }
    // Inside: longer steps than usual, near missing bytes or pictures left out.
    let is_kept = {
        let mut v = vec![false; recs.len()];
        plan.kept.iter().for_each(|&i| v[i] = true);
        v
    };
    let mut evidence: Vec<i64> = (first..recs.len())
        .filter(|&i| recs[i].after_gap || recs[i].broken || !is_kept[i])
        .filter_map(shown)
        .collect();
    evidence.sort_unstable();
    let mut sparse = 0u64;
    let half = SECOND / 2;
    let mut found: Vec<(i64, i64, u64)> = Vec::new();
    for w in order.windows(2) {
        let steps = ((w[1] - w[0]) as f64 / one).round() as u64;
        if steps < 2 {
            continue;
        }
        let ns = |x: u64| {
            (x as f64
                * if fixed {
                    step
                } else {
                    SECOND as f64 / timescale as f64
                }) as i64
        };
        let (a, b) = (ns(w[0]) + step as i64, ns(w[1]));
        let i = evidence.partition_point(|&e| e < a - half);
        if evidence.get(i).is_some_and(|&e| e <= b + half) {
            match found.last_mut() {
                // Pictures lost here and there belong to one place.
                Some(f) if a - f.1 < SECOND / 4 => {
                    f.1 = b;
                    f.2 += steps - 1;
                }
                _ => found.push((a, b, steps - 1)),
            }
        } else if fixed {
            sparse += steps - 1;
        }
    }
    for &(a, b, lost) in &found {
        let (from, to) = (a as f64 / SECOND as f64, b as f64 / SECOND as f64);
        let s = lost as f64 * step / SECOND as f64;
        plan.losses.push(
            Loss::held(
                s,
                format!(
                    "{} of video from {} to {} ({lost} frames) was damaged or missing and was \
                     left out; the picture holds still there.",
                    clock_text(s),
                    clock_text(from),
                    clock_text(to),
                ),
            )
            .with_span(from, to),
        );
        plan.holds.push((a, b));
    }
    // After the last picture.
    let end = plan.seconds();
    let last = *plan.kept.last().unwrap_or(&0);
    let tail: Vec<usize> = (last + 1..recs.len()).collect();
    let until = tail
        .iter()
        .filter_map(|&i| shown(i))
        .max()
        .map_or(0.0, |t| (t as f64 + step) / SECOND as f64);
    if until > end + 0.5 * step / SECOND as f64 {
        let s = until - end;
        plan.tail_seconds = s;
        let unfinished = cut_off && tail.len() <= 2;
        plan.losses.push(
            Loss::new(
                Some(s),
                if unfinished {
                    format!(
                        "The last {} picture(s) were only partly saved when the file was cut off.",
                        tail.len()
                    )
                } else {
                    format!(
                        "The last {} ({} frames) could not be shown: the data there is damaged.",
                        clock_text(s),
                        tail.len()
                    )
                },
            )
            .kind(if unfinished {
                LossKind::Cutoff
            } else {
                LossKind::Damaged
            })
            .with_span(end, until),
        );
    }
    if sparse > 0 {
        plan.notes.push(format!(
            "The recording itself skips {sparse} frame(s): its time stamps leave room for them, \
             but no data is missing there."
        ));
    }
    Ok(plan)
}

/// Gives every picture a place of its own, near the one it wants. The first starts at 0. When
/// two want the same place, the ones before move back into a free place, if one is near;
/// else the later ones move on.
fn one_each(wanted: &[u64]) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::with_capacity(wanted.len());
    for &x in wanted {
        let Some(&last) = out.last() else {
            out.push(0);
            continue;
        };
        if x <= last {
            let free = (out.len().saturating_sub(MAX_TRIM).max(1)..out.len())
                .rev()
                .find(|&j| out[j] > out[j - 1] + 1);
            if let Some(j) = free {
                out[j..].iter_mut().for_each(|p| *p -= 1);
            }
        }
        let last = out[out.len() - 1];
        out.push(x.max(last + 1));
    }
    out
}

fn clock_text(s: f64) -> String {
    clock(s)
}

// ---------------------------------------------------------------------------------------------
// Sound
// ---------------------------------------------------------------------------------------------

/// Part of a sound track: samples from the file, or silence.
#[derive(Clone, Debug, PartialEq)]
struct Piece {
    /// `None` is silence.
    offset: Option<u64>,
    /// The record it comes from.
    rec: Option<usize>,
    /// Bytes (compressed sound only).
    size: u32,
    /// Sound samples it lasts.
    samples: u64,
}

#[derive(Clone, Debug, Default)]
struct SoundPlan {
    pieces: Vec<Piece>,
    /// Sound samples before the first picture, inside the first frame.
    skip: u64,
    losses: Vec<Loss>,
    notes: Vec<String>,
}

fn plan_sound(track: &SoundTrack, video: &PicturePlan, index: usize, count: usize) -> SoundPlan {
    let mut plan = SoundPlan::default();
    let rate = track.kind.rate() as i64;
    let (unit, is_pcm, fb) = match &track.kind {
        SoundKind::Compressed { samples, .. } => ((*samples).max(1) as i64, false, 0),
        SoundKind::Pcm(p) => (1, true, p.frame_bytes() as u64),
    };
    let nanos = |samples: i64| (samples as i128 * SECOND as i128 / rate as i128) as i64;
    let to_samples =
        |ns: i64| ((ns as i128 * rate as i128 + SECOND as i128 / 2) / SECOND as i128) as i64;
    let total = (video.seconds() * SECOND as f64) as i64;
    let step = (SECOND as f64 / video.fps) as i64;

    let raw: Vec<_> = track
        .recs
        .iter()
        .map(|r| (r.pts, r.after_gap, r.source))
        .collect();
    let (placed, own) = stretches(track.clock, &raw);
    let stamped = !own.is_empty();
    let lasts = |r: &SoundRec| {
        (r.frames as i64 * unit) as f64 / rate as f64 * track.clock.per_second as f64
    };
    // Where the sound of each stretch ends: frames without a stamp follow the last one.
    let mut ends: Vec<i64> = own.iter().map(|s| s.max).collect();
    let mut last: Option<(usize, f64)> = None;
    for (r, p) in track.recs.iter().zip(&placed) {
        last = match (p, last) {
            (Some((s, t)), _) => Some((*s, *t as f64 + lasts(r))),
            (None, Some((s, t))) if !r.after_gap => Some((s, t + lasts(r))),
            _ => None,
        };
        if let Some((s, t)) = last {
            ends[s] = ends[s].max(t as i64);
        }
    }
    // The picture's stretch each sound stretch goes with, and what to add to its times.
    let mut with: Vec<Option<(usize, i64)>> = Vec::new();
    let mut from = 0;
    for (s, &ends) in own.iter().zip(&ends) {
        let mut best: Option<(u64, usize, i64)> = None;
        for (v, vs) in video.stretches.iter().enumerate().skip(from) {
            let Some((start, out)) = video.starts[v] else {
                continue;
            };
            let w = track.clock.wrap.map_or(0, |w| track.clock.nanos(w));
            let mut t = track.clock.nanos(s.min);
            let mut end = track.clock.nanos(ends);
            let vend = track.clock.nanos(vs.max);
            if w > 0 {
                let k = ((start - t) as f64 / w as f64).round() as i64;
                t += k * w;
                end += k * w;
            }
            if t > vend + 3 * SECOND || end < start - 3 * SECOND {
                continue;
            }
            let near = s
                .source
                .1
                .min(vs.source.1)
                .saturating_sub(s.source.0.max(vs.source.0))
                + 1;
            if best.is_none_or(|b| near > b.0) {
                let moved = t - track.clock.nanos(s.min);
                best = Some((near, v, moved - start + out));
            }
        }
        if let Some((_, v, _)) = best {
            from = v;
        }
        with.push(best.map(|(_, v, add)| (v, add)));
    }

    // Frames without a stamp follow the one before them. After a gap they are timed from the
    // next stamp backwards instead.
    let mut placed = placed;
    let mut loose: Option<usize> = Some(0);
    for i in 0..track.recs.len() {
        if track.recs[i].after_gap {
            loose = Some(i);
        }
        let Some((s, t)) = placed[i] else { continue };
        if let Some(from) = loose.take() {
            let mut at = t as f64;
            for j in (from..i).rev() {
                let r = &track.recs[j];
                at -= lasts(r);
                placed[j] = Some((s, at.round() as i64));
            }
        }
    }

    let mut before: Option<(usize, f64)> = None;
    for (r, p) in track.recs.iter().zip(&mut placed) {
        let lasts = lasts(r);
        match (&p, before) {
            (Some((s, t)), _) => before = Some((*s, *t as f64 + lasts)),
            (None, Some((s, t))) if !r.after_gap => {
                *p = Some((s, t.round() as i64));
                before = Some((s, t + lasts));
            }
            _ => before = None,
        }
    }

    let slack = SOUND_SLACK.max(nanos(unit) * 3 / 4);
    // The time of the first sound sample, and how many samples follow.
    let mut origin: Option<i64> = None;
    let mut written = 0i64;
    let mut gaps: Vec<(i64, i64)> = Vec::new();
    let mut lost_place = false;
    let push = |plan: &mut SoundPlan, p: Piece| match plan.pieces.last_mut() {
        Some(q) if q.offset.is_none() && p.offset.is_none() => q.samples += p.samples,
        _ => plan.pieces.push(p),
    };
    for (i, (r, p)) in track.recs.iter().zip(&placed).enumerate() {
        let mut offset = r.offset;
        let mut size = r.size;
        let mut samples = r.frames as i64 * unit;
        let at = match p {
            Some((s, t)) => match with[*s] {
                Some((_, add)) => {
                    lost_place = false;
                    Some(track.clock.nanos(*t) + add)
                }
                None => {
                    lost_place = true;
                    continue;
                }
            },
            // Without a stamp it follows the frame before.
            None if lost_place => continue,
            None if origin.is_none() && stamped => continue,
            None => None,
        };
        // A damaged frame keeps its time as silence.
        let gone = r.bad.then_some(());
        let now = origin.map(|o| o + nanos(written));
        let at = at.or(now).unwrap_or(0);
        // PCM frames to leave out at the front.
        let mut cut = 0i64;
        match now {
            None => {
                if at + nanos(samples) <= 0 {
                    continue;
                }
                if at >= total {
                    break;
                }
                if at < 0 {
                    if is_pcm {
                        cut = to_samples(-at).min(samples);
                        origin = Some(0);
                    } else {
                        origin = Some(at);
                        plan.skip = to_samples(-at).min(samples - 1) as u64;
                    }
                } else {
                    let quiet = if is_pcm {
                        to_samples(at)
                    } else {
                        let one = nanos(unit);
                        ((at + one - 1) / one) * unit
                    };
                    let o = at - nanos(quiet);
                    origin = Some(o.min(0));
                    plan.skip = to_samples(-o).max(0) as u64;
                    if quiet > 0 {
                        push(
                            &mut plan,
                            Piece {
                                offset: None,
                                rec: None,
                                size: 0,
                                samples: quiet as u64,
                            },
                        );
                        written += quiet;
                        if at > SOUND_LOSS {
                            gaps.push((0, at));
                        }
                    }
                }
            }
            Some(now) => {
                if now >= total {
                    break;
                }
                let drift = at.min(total) - now;
                if drift > slack || (is_pcm && r.after_gap && drift > 0) {
                    let quiet = if is_pcm {
                        to_samples(drift)
                    } else {
                        let one = nanos(unit);
                        ((drift + one / 2) / one) * unit
                    };
                    push(
                        &mut plan,
                        Piece {
                            offset: None,
                            rec: None,
                            size: 0,
                            samples: quiet as u64,
                        },
                    );
                    written += quiet;
                    gaps.push((now, now + nanos(quiet)));
                    if at >= total {
                        break;
                    }
                } else if drift < -slack {
                    if !is_pcm {
                        continue;
                    }
                    cut = to_samples(-drift).min(samples);
                }
            }
        }
        if is_pcm {
            offset += cut as u64 * fb;
            size -= (cut as u64 * fb) as u32;
            samples -= cut;
            // Not past the last picture.
            let room = to_samples(total) - written;
            samples = samples.min(room.max(0));
        }
        if samples > 0 {
            push(
                &mut plan,
                Piece {
                    offset: gone.is_none().then_some(offset),
                    rec: gone.is_none().then_some(i),
                    size,
                    samples: samples as u64,
                },
            );
            written += samples;
        }
    }
    let end = origin.map_or(0, |o| o + nanos(written));
    let short = total - end;
    if short > step / 2 && !plan.pieces.is_empty() {
        let quiet = if is_pcm {
            to_samples(total) - written
        } else {
            let one = nanos(unit);
            ((short + one - 1) / one) * unit
        };
        push(
            &mut plan,
            Piece {
                offset: None,
                rec: None,
                size: 0,
                samples: quiet.max(0) as u64,
            },
        );
        if short > SOUND_LOSS {
            gaps.push((end, total));
        }
    }

    // Say where sound is missing, unless the picture's own loss there already says so.
    let name = if count > 1 {
        format!("Sound track {}", index + 1)
    } else {
        "The sound".into()
    };
    let covered = |a: i64, b: i64| {
        let shared: i64 = video
            .holds
            .iter()
            .map(|&(x, y)| (y.min(b) - x.max(a)).max(0))
            .sum();
        shared * 5 >= (b - a) * 4
    };
    let mut joined: Vec<(i64, i64)> = Vec::new();
    for (a, b) in gaps {
        match joined.last_mut() {
            Some(j) if a - j.1 < SECOND / 4 => j.1 = b,
            _ => joined.push((a, b)),
        }
    }
    let mut short_ones = (0u32, 0i64);
    for (a, b) in joined {
        if covered(a, b) {
            continue;
        }
        if b - a < SOUND_LOSS {
            short_ones.0 += 1;
            short_ones.1 += b - a;
            continue;
        }
        let (from, to) = (a as f64 / SECOND as f64, b as f64 / SECOND as f64);
        let tail = b >= total;
        plan.losses.push(
            Loss::held(
                to - from,
                if tail {
                    format!(
                        "{name} ends {} before the picture: the rest of it is not in the file. \
                         It is silent there.",
                        clock_text(to - from)
                    )
                } else {
                    format!(
                        "{name} is missing from {} to {} and is silent there.",
                        clock_text(from),
                        clock_text(to)
                    )
                },
            )
            .kind(if tail {
                LossKind::Cutoff
            } else {
                LossKind::Damaged
            })
            .audio_only()
            .with_span(from, to),
        );
    }
    if short_ones.0 > 0 {
        let s = short_ones.1 as f64 / SECOND as f64;
        plan.losses.push(
            Loss::held(
                s,
                format!(
                    "{name} is silent in {} very short place(s), {s:.3} s in all: the data \
                     there is missing.",
                    short_ones.0
                ),
            )
            .audio_only(),
        );
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: Clock = Clock {
        per_second: 90_000,
        wrap: Some(1 << 33),
    };

    fn pic(pts: i64, dts: i64, key: Key, reference: bool) -> PictureRec {
        PictureRec {
            offset: 0,
            size: 1,
            pts: Some(pts),
            dts: Some(dts),
            key,
            reference,
            refs: Refs::Unknown,
            order: None,
            order_bits: None,
            broken: false,
            after_gap: false,
            apart: None,
            source: dts.max(0) as u64,
        }
    }

    /// `n` pictures of a closed I B P B P group at 25 fps, starting at `from` ticks.
    fn group(from: i64, n: i64) -> Vec<PictureRec> {
        let f = 3600;
        let mut v = vec![pic(from + f, from, Key::Clean, true)];
        for k in 0..(n - 1) / 2 {
            let d = from + (1 + 2 * k) * f;
            v.push(pic(from + (3 + 2 * k) * f, d, Key::No, true));
            v.push(pic(from + (2 + 2 * k) * f, d + f, Key::No, false));
        }
        v
    }

    #[test]
    fn two_pictures_at_one_place_do_not_move_the_rest() {
        assert_eq!(one_each(&[0, 1, 3, 3, 4]), [0, 1, 2, 3, 4]);
        assert_eq!(one_each(&[0, 1, 1, 2, 5]), [0, 1, 2, 3, 5]);
        assert_eq!(one_each(&[7, 8]), [0, 8]);
    }

    #[test]
    fn a_guessed_start_is_not_a_place_to_jump_to() {
        let mut recs = group(0, 25);
        let mut later = group(25 * 3600, 25);
        later[0].key = Key::Intra;
        later[0].after_gap = true;
        later[0].refs = Refs::Missing;
        recs.extend(later);
        let p = plan_pictures(&recs, TS, None, false).unwrap();
        assert_eq!(p.kept.len(), 50);
        assert_eq!(p.sync, [1]);
    }

    #[test]
    fn a_short_clip_repeated_plays_after_the_first() {
        let mut recs = group(90_000, 25);
        recs.extend(group(90_000, 25));
        let p = plan_pictures(&recs, TS, None, false).unwrap();
        assert_eq!((p.kept.len(), p.slots), (50, 50));
        assert!(p.at[..25].iter().max() < p.at[25..].iter().min());
    }

    #[test]
    fn display_times_give_offsets_and_a_shift() {
        let p = plan_pictures(&group(1000, 5), TS, None, false).unwrap();
        assert_eq!((p.kept.len(), p.fps.round()), (5, 25.0));
        assert_eq!(p.durations.iter().sum::<u32>(), 5 * p.timescale / 25);
        // I P B P B: shown at 0 2 1 4 3.
        let unit = p.timescale as u64 / 25;
        assert_eq!(
            p.at.iter().map(|a| a / unit).collect::<Vec<_>>(),
            [0, 2, 1, 4, 3]
        );
        assert_eq!(p.sync, [1]);
        assert!(p.losses.is_empty() && p.notes.is_empty());
    }

    #[test]
    fn a_broken_picture_takes_what_refers_to_it() {
        let mut recs = group(0, 9);
        recs.extend(group(9 * 3600, 9));
        // A broken B picture: only it is lost.
        recs[2].broken = true;
        recs[3].after_gap = true;
        let p = plan_pictures(&recs, TS, None, false).unwrap();
        assert_eq!(p.kept.len(), 17);
        assert_eq!(p.losses.len(), 1);
        assert_eq!(p.slots, 18);
        // A broken P picture: everything up to the next group.
        recs[3].broken = true;
        let p = plan_pictures(&recs, TS, None, false).unwrap();
        assert_eq!(p.kept.len(), 2 + 9);
        assert!((p.seconds() - 18.0 / 25.0).abs() < 1e-9);
        assert!(p.losses[0].held);
    }

    #[test]
    fn stamps_wrap_and_jump() {
        let w = 1i64 << 33;
        // The clock wraps inside the group.
        let mut recs = group(w - 3 * 3600, 9);
        for r in &mut recs {
            r.pts = r.pts.map(|p| p % w);
            r.dts = r.dts.map(|p| p % w);
        }
        let p = plan_pictures(&recs, TS, None, false).unwrap();
        assert_eq!(p.starts.len(), 1);
        assert!((p.seconds() - 9.0 / 25.0).abs() < 1e-9);
        // The clock starts again: the parts follow each other.
        let mut recs = group(50_000_000, 9);
        recs.extend(group(900, 9));
        let p = plan_pictures(&recs, TS, None, false).unwrap();
        assert_eq!(p.starts.len(), 2);
        assert!((p.seconds() - 18.0 / 25.0).abs() < 1e-9, "{}", p.seconds());
        assert_eq!(p.kept.len(), 18);
        // One wrong stamp is not a new clock.
        let mut recs = group(0, 9);
        recs[4].dts = Some(5_000_000_000);
        recs[4].pts = Some(5_000_000_000);
        let p = plan_pictures(&recs, TS, None, false).unwrap();
        assert_eq!((p.starts.len(), p.kept.len()), (1, 9));
    }

    #[test]
    fn stamps_rounded_to_a_millisecond_keep_the_rate() {
        let mut recs = Vec::new();
        for i in 0..120i64 {
            let ms = (i as f64 * 1001.0 / 60.0).round() as i64;
            let key = if i == 0 { Key::Clean } else { Key::No };
            recs.push(pic(ms * 1_000_000, ms * 1_000_000, key, true));
        }
        let p = plan_pictures(&recs, Clock::NANOS, None, false).unwrap();
        assert_eq!((p.timescale, p.durations[0]), (60_000, 1001));
        assert_eq!(p.slots, 120);
    }

    fn pcm_track(recs: Vec<SoundRec>) -> SoundTrack {
        SoundTrack {
            kind: SoundKind::Pcm(Pcm {
                rate: 48_000,
                channels: 1,
                bits: 16,
                big_endian: true,
                float: false,
            }),
            clock: TS,
            recs,
        }
    }

    #[test]
    fn missing_sound_becomes_silence() {
        let video = plan_pictures(&group(0, 9), TS, None, false).unwrap(); // 0.36 s from tick 3600
        let rec = |pts: i64, frames: u32, after_gap| SoundRec {
            offset: 100,
            size: frames * 2,
            frames,
            pts: Some(pts),
            after_gap,
            source: 0,
            bad: false,
        };
        // Sound from 40 ms before the picture; 0.12 s missing in the middle.
        let s = plan_sound(
            &pcm_track(vec![rec(0, 4800, false), rec(19_800, 9600, true)]),
            &video,
            0,
            1,
        );
        assert_eq!(s.pieces[0].samples, 2880, "0.06 s after the first picture");
        assert_eq!(s.pieces[0].offset, Some(100 + 1920 * 2));
        assert_eq!((s.pieces[1].offset, s.pieces[1].samples), (None, 5760));
        let total: u64 = s.pieces.iter().map(|p| p.samples).sum();
        assert_eq!(total, 48_000 * 36 / 100, "as long as the picture");
        assert_eq!(s.losses.len(), 1);
        assert!(s.losses[0].audio_only);
    }
}
