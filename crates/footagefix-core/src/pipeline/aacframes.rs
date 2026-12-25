//! Makes every rebuilt AAC sample hold exactly one frame.
//!
//! An MP4 stores AAC as bare `raw_data_block()`s, one per sample, and the sample table gives
//! each one 1024 audio samples of time. The scanner finds frame boundaries from clues (a valid
//! frame start after a valid frame end), so now and then one sample it builds holds more than
//! one frame:
//!
//! - a real frame and a tiny frame after it (an encoder's last frame of 4 bytes, a silent
//!   frame), when the tiny frame does not look like it continues the stream;
//! - a real frame and the bytes that follow it up to the next chunk, when those bytes are a
//!   damaged or foreign run that happens to parse as AAC.
//!
//! ffmpeg's AAC decoder decodes the first frame of such a packet, then feeds the bytes left
//! over to itself again as a packet without a timestamp. Every frame it finds there is extra
//! sound that the timestamps do not allow for, so the next real packet's timestamp lies
//! before the end of the sound already decoded: `ffmpeg -v error` prints "non monotonically
//! increasing dts" (`1024 >= 1024` for one extra frame, `118371 >= 114275` for four).
//!
//! [`check`] asks ffprobe how many frames each sample decodes to, from an ADTS copy of the
//! track (each sample behind an ADTS header, the decoder's view of an MP4 packet). A sample
//! that decodes to `k > 1` frames is split into `k` samples at valid frame boundaries when
//! that split decodes to one frame per sample. Otherwise its place is kept by one silent frame
//! ([`silence`]): the scan counted it as one frame, so the sound stays in step with the
//! picture, and no timestamp overlaps another.
//!
//! The check needs ffprobe. Without it (not installed, or turned off for private diagnosis)
//! nothing changes.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::mapping::{Chunk, TrackPlan};
use crate::mp4::reference::Reference;
use crate::read_at::ReadAt;
use crate::scan::aac::{self, AacConfig};

use super::generic::{ScanOutput, ScannedSample, TrackTemplate};

/// Most frames one sample may be split into. More is junk, not merged frames.
const MAX_SPLIT: usize = 8;
/// Most frame boundaries tried inside one sample.
const MAX_CANDIDATES: usize = 48;

/// What [`check`] found and did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AacCheck {
    /// The scan with merged frames split, when any were.
    pub scan: Option<ScanOutput>,
    /// `(track, offset)` of samples that decode to more than one frame and could not be
    /// split: [`silence`] replaces each with one silent frame.
    pub silence: Vec<(usize, u64)>,
    /// Plain sentences for the report.
    pub notes: Vec<String>,
}

/// The AAC settings of a template, when it is AAC that ADTS can carry (object types 1 to 4,
/// channel configurations 1 to 7).
fn aac_config(t: &TrackTemplate) -> Option<AacConfig> {
    if t.codec.0 != *b"mp4a" || t.pcm_frame_bytes.is_some() {
        return None;
    }
    let st = crate::scan::TrackTemplate {
        handler: t.handler,
        sample_entry: t.sample_entry.clone(),
        timescale: t.timescale,
        sample_duration: t.sample_duration,
        pcm_frame_bytes: None,
    };
    match crate::scan::entry::classify(&st) {
        crate::scan::entry::ScanKind::Aac(c)
            if (1..=4).contains(&c.object_type) && (1..=7).contains(&c.channel_config) =>
        {
            Some(c)
        }
        _ => None,
    }
}

/// The 7-byte ADTS header (MPEG-4, no CRC) of a frame of `len` bytes.
pub fn adts_header(cfg: &AacConfig, len: usize) -> Option<[u8; 7]> {
    let fl = len + 7;
    if fl > 0x1fff {
        return None;
    }
    let profile = (cfg.object_type - 1) & 3;
    let ch = cfg.channel_config & 7;
    Some([
        0xff,
        0xf1,
        (profile << 6) | ((cfg.sf_index & 15) << 2) | (ch >> 2),
        ((ch & 3) << 6) | ((fl >> 11) & 3) as u8,
        ((fl >> 3) & 0xff) as u8,
        (((fl & 7) << 5) as u8) | 0x1f,
        0xfc,
    ])
}

/// Frames decoded from each packet, from ffprobe's `frame=pkt_pos` lines in decode order.
/// `starts` holds each packet's position in the ADTS file, ascending. A frame without a
/// position is one the decoder made from the bytes left over in the packet before it.
pub fn frames_per_packet(csv: &str, starts: &[u64]) -> Vec<u32> {
    let mut count = vec![0u32; starts.len()];
    let mut last: Option<usize> = None;
    for line in csv.lines() {
        let v = line.trim().trim_end_matches(',');
        if v.is_empty() {
            continue;
        }
        match v.parse::<u64>() {
            Ok(pos) => {
                if let Ok(i) = starts.binary_search(&pos) {
                    count[i] += 1;
                    last = Some(i);
                }
            }
            Err(_) => {
                if let Some(i) = last {
                    count[i] += 1;
                }
            }
        }
    }
    count
}

static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn scratch_path() -> PathBuf {
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("footagefix-aac-{}-{n}.aac", std::process::id()))
}

/// A new file that only this user can read: it holds the recording's sound. Fails when something
/// is there already, also a link that another user put there.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// How many frames ffmpeg decodes from each of `n` packets; `packet(i)` reads packet `i`.
/// The ADTS copy is written to a scratch file as it is read. `None` when a packet cannot be
/// read or is too large for ADTS, or ffprobe fails.
fn decode_counts(
    ffprobe: &Path,
    cfg: &AacConfig,
    n: usize,
    packet: &mut dyn FnMut(usize) -> Option<Vec<u8>>,
) -> Option<Vec<u32>> {
    let path = scratch_path();
    let mut write = |starts: &mut Vec<u64>| -> Option<()> {
        let mut f = std::io::BufWriter::new(create_private(&path).ok()?);
        let mut at = 0u64;
        for i in 0..n {
            let p = packet(i)?;
            starts.push(at);
            f.write_all(&adts_header(cfg, p.len())?).ok()?;
            f.write_all(&p).ok()?;
            at += p.len() as u64 + 7;
        }
        f.flush().ok()
    };
    let mut starts = Vec::with_capacity(n);
    let out = write(&mut starts).and_then(|_| {
        crate::ffmpeg::run_with_timeout(
            Command::new(ffprobe)
                .args(["-v", "error", "-f", "aac", "-i"])
                .arg(&path)
                .args(["-select_streams", "a:0", "-show_entries", "frame=pkt_pos"])
                .args(["-of", "csv=p=0"]),
            Duration::from_secs(60 + n as u64 / 2000),
        )
        .ok()
    });
    let _ = std::fs::remove_file(&path);
    let out = out.filter(|o| o.status.success())?;
    Some(frames_per_packet(
        &String::from_utf8_lossy(&out.stdout),
        &starts,
    ))
}

/// Cuts that split `buf` into exactly `k` frames: positions after a valid frame end where a
/// valid frame starts. Of all such splits, the one whose frame sizes are closest to `typical`
/// (squared log ratio) wins. `None` when there is none.
pub fn split_points(buf: &[u8], cfg: &AacConfig, k: usize, typical: f64) -> Option<Vec<usize>> {
    if !(2..=MAX_SPLIT).contains(&k) {
        return None;
    }
    let mut pos = vec![0usize];
    for i in 2..buf.len() {
        if aac::end_ok(buf[i - 2], buf[i - 1]) && aac::check_start(&buf[i..], cfg).is_some() {
            pos.push(i);
            if pos.len() > MAX_CANDIDATES {
                return None;
            }
        }
    }
    pos.push(buf.len());
    if !aac::end_ok(buf[buf.len().saturating_sub(2)], *buf.last().unwrap_or(&0)) {
        return None;
    }
    let m = typical.max(1.0);
    let cost = |n: usize| ((n.max(1) as f64) / m).ln().powi(2);
    let n = pos.len();
    // best[j][f]: least cost to reach position j with f frames, and from where.
    let mut best = vec![vec![(f64::INFINITY, usize::MAX); k + 1]; n];
    best[0][0] = (0.0, usize::MAX);
    for j in 1..n {
        for i in 0..j {
            for f in 1..=k {
                let (c, _) = best[i][f - 1];
                if c.is_infinite() {
                    continue;
                }
                let c = c + cost(pos[j] - pos[i]);
                if c < best[j][f].0 {
                    best[j][f] = (c, i);
                }
            }
        }
    }
    if best[n - 1][k].0.is_infinite() {
        return None;
    }
    let mut cuts = Vec::new();
    let (mut j, mut f) = (n - 1, k);
    while f > 0 {
        let i = best[j][f].1;
        if i != 0 {
            cuts.push(pos[i]);
        }
        j = i;
        f -= 1;
    }
    cuts.reverse();
    (cuts.len() == k - 1).then_some(cuts)
}

/// Checks every AAC track of a scan: see the module docs.
pub fn check<R: ReadAt + ?Sized>(
    templates: &[TrackTemplate],
    src: &R,
    scan: &ScanOutput,
) -> AacCheck {
    let mut result = AacCheck::default();
    let Some(ffprobe) = crate::ffmpeg::ffprobe_path() else {
        return result;
    };
    let mut samples = scan.samples.clone();
    let mut changed = false;
    for (t, tpl) in templates.iter().enumerate() {
        let Some(cfg) = aac_config(tpl) else {
            continue;
        };
        let idx: Vec<usize> = (0..samples.len())
            .filter(|&i| samples[i].track == t)
            .collect();
        if idx.is_empty() {
            continue;
        }
        let read = |s: &ScannedSample| src.read_vec(s.offset, s.size as usize).ok();
        let Some(counts) =
            decode_counts(&ffprobe, &cfg, idx.len(), &mut |j| read(&samples[idx[j]]))
        else {
            continue;
        };
        let bad: Vec<usize> = (0..idx.len()).filter(|&j| counts[j] > 1).collect();
        if bad.is_empty() {
            continue;
        }
        let mut sizes: Vec<u32> = idx.iter().map(|&i| samples[i].size).collect();
        sizes.sort_unstable();
        let typical = sizes[sizes.len() / 2] as f64;
        // Try a split for each; check all splits with one more decode.
        let mut splits: Vec<(usize, Vec<usize>)> = Vec::new();
        let mut unsplit: Vec<usize> = Vec::new();
        let mut packets: std::collections::HashMap<usize, Vec<u8>> = Default::default();
        for &j in &bad {
            let Some(p) = read(&samples[idx[j]]) else {
                continue;
            };
            match split_points(&p, &cfg, counts[j] as usize, typical) {
                Some(c) => splits.push((j, c)),
                None => unsplit.push(j),
            }
            packets.insert(j, p);
        }
        let mut pieces: Vec<Vec<u8>> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        for (si, (j, cuts)) in splits.iter().enumerate() {
            let p = &packets[j];
            let mut a = 0;
            for &c in cuts.iter().chain(std::iter::once(&p.len())) {
                pieces.push(p[a..c].to_vec());
                owner.push(si);
                a = c;
            }
        }
        let good: Vec<bool> = if pieces.is_empty() {
            Vec::new()
        } else {
            match decode_counts(&ffprobe, &cfg, pieces.len(), &mut |x| {
                Some(pieces[x].clone())
            }) {
                Some(c) => (0..splits.len())
                    .map(|si| (0..pieces.len()).all(|x| owner[x] != si || c[x] == 1))
                    .collect(),
                None => vec![false; splits.len()],
            }
        };
        let (mut n_split, mut n_frames) = (0usize, 0usize);
        let mut replace: Vec<(usize, Vec<ScannedSample>)> = Vec::new();
        for (si, (j, cuts)) in splits.iter().enumerate() {
            if !good[si] {
                unsplit.push(*j);
                continue;
            }
            let s = &samples[idx[*j]];
            let step = tpl.sample_duration.unwrap_or(0) as i64;
            let mut a = 0u64;
            let mut new = Vec::new();
            for (n, &c) in cuts
                .iter()
                .chain(std::iter::once(&(s.size as usize)))
                .enumerate()
            {
                new.push(ScannedSample {
                    track: t,
                    offset: s.offset + a,
                    size: (c as u64 - a) as u32,
                    keyframe: true,
                    time_hint: s.time_hint.map(|h| h + n as i64 * step),
                });
                a = c as u64;
            }
            n_split += 1;
            n_frames += new.len();
            replace.push((idx[*j], new));
        }
        for &j in &unsplit {
            result.silence.push((t, samples[idx[j]].offset));
        }
        if n_split > 0 {
            result.notes.push(format!(
                "{n_split} AAC sample(s) held more than one frame; they were split into \
                 {n_frames} frames"
            ));
        }
        if !replace.is_empty() {
            changed = true;
            replace.sort_by_key(|r| std::cmp::Reverse(r.0));
            for (i, new) in replace {
                samples.splice(i..=i, new);
            }
        }
    }
    if changed {
        result.scan = Some(ScanOutput {
            lost_pictures: scan.lost_pictures.clone(),
            layout_fits: scan.layout_fits,
            samples,
            unassigned: scan.unassigned.clone(),
            notes: scan.notes.clone(),
            frame_lengths: scan.frame_lengths.clone(),
        });
    }
    result
}

/// The report's sentences for samples that could not be split: `done` of `listed` were replaced
/// by [`silence`].
pub fn silence_notes(listed: usize, done: usize) -> Vec<String> {
    let mut notes = Vec::new();
    if done > 0 {
        notes.push(format!(
            "{done} AAC sample(s) decoded as more than one frame and could not be split; a \
             silent frame takes the place of each, so the sound stays in step"
        ));
    }
    if listed > done {
        notes.push(format!(
            "{} AAC sample(s) decoded as more than one frame and were left as they are; the \
             sound may jump there",
            listed - done
        ));
    }
    notes
}

/// Replaces each listed sample of the plans with one silent AAC frame. Samples that are no
/// longer in a plan, and tracks without a silent frame for their channel count, are left as
/// they are. Returns how many were replaced.
pub fn silence(plans: &mut [TrackPlan], reference: &Reference, list: &[(usize, u64)]) -> usize {
    let mut done = 0;
    for p in plans.iter_mut().filter(|p| p.fixed_size == 0) {
        let offsets: Vec<u64> = list
            .iter()
            .filter(|(t, _)| *t == p.ref_track)
            .map(|x| x.1)
            .collect();
        let frame = reference.tracks[p.ref_track]
            .audio
            .as_ref()
            .and_then(|a| super::audiofit::silent_aac(a.channels));
        if let (false, Some(frame)) = (offsets.is_empty(), frame) {
            done += silence_plan(p, &offsets, frame);
        }
    }
    done
}

/// [`silence`] for one plan.
fn silence_plan(p: &mut TrackPlan, offsets: &[u64], frame: &[u8]) -> usize {
    let mut done = 0;
    let mut chunks = Vec::with_capacity(p.chunks.len() + 2 * offsets.len());
    let mut si = 0usize;
    for c in std::mem::take(&mut p.chunks) {
        if c.silence {
            si += c.samples as usize;
            chunks.push(c);
            continue;
        }
        let mut start = c.offset;
        let mut run = 0u32;
        let mut off = c.offset;
        for _ in 0..c.samples {
            let size = p.sizes[si] as u64;
            if offsets.contains(&off) {
                if run > 0 {
                    chunks.push(Chunk {
                        offset: start,
                        samples: run,
                        ..c.clone()
                    });
                }
                chunks.push(Chunk {
                    offset: 0,
                    samples: 1,
                    group: c.group,
                    silence: true,
                });
                p.sizes[si] = frame.len() as u32;
                done += 1;
                run = 0;
                start = off + size;
            } else {
                run += 1;
            }
            off += size;
            si += 1;
        }
        if run > 0 {
            chunks.push(Chunk {
                offset: start,
                samples: run,
                ..c
            });
        }
    }
    p.chunks = chunks;
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo48() -> AacConfig {
        aac::parse_asc(&[0x11, 0x90]).unwrap()
    }

    #[test]
    fn adts_header_fields() {
        let h = adts_header(&stereo48(), 100).unwrap();
        assert_eq!(h[0], 0xff);
        assert_eq!(h[1], 0xf1);
        // LC (profile 1), 48 kHz (index 3), stereo.
        assert_eq!(h[2] >> 6, 1);
        assert_eq!((h[2] >> 2) & 15, 3);
        assert_eq!(((h[2] & 1) << 2) | (h[3] >> 6), 2);
        let fl = ((h[3] as usize & 3) << 11) | ((h[4] as usize) << 3) | (h[5] as usize >> 5);
        assert_eq!(fl, 107);
        assert!(adts_header(&stereo48(), 9000).is_none());
    }

    #[test]
    fn frames_without_a_position_belong_to_the_packet_before() {
        let csv = "0\n110\nN/A\nN/A\n230,\n";
        assert_eq!(frames_per_packet(csv, &[0, 110, 230]), vec![1, 3, 1]);
        // A packet the decoder rejected has no frame.
        assert_eq!(frames_per_packet("0\n230\n", &[0, 110, 230]), vec![1, 0, 1]);
    }

    #[test]
    fn a_frame_and_the_silent_frame_after_it_split_where_the_silent_one_starts() {
        let silent = super::super::audiofit::silent_aac(2).unwrap();
        let mut buf = silent.to_vec();
        buf.extend_from_slice(silent);
        let cfg = stereo48();
        assert_eq!(split_points(&buf, &cfg, 2, 9.0), Some(vec![silent.len()]));
        // No split into more frames than there are.
        assert_eq!(split_points(&buf, &cfg, 3, 9.0), None);
        // A buffer that does not end like a frame is never split.
        buf.push(0);
        assert_eq!(split_points(&buf, &cfg, 2, 9.0), None);
    }

    #[test]
    fn notes_say_what_was_silenced_and_what_was_left() {
        assert!(silence_notes(0, 0).is_empty());
        assert_eq!(silence_notes(3, 3).len(), 1);
        let n = silence_notes(3, 1);
        assert!(n[0].starts_with("1 AAC") && n[1].starts_with("2 AAC"));
    }

    #[test]
    fn silence_replaces_one_sample_inside_a_chunk() {
        let mut p = TrackPlan {
            ref_track: 0,
            repi_type: crate::fourcc::FourCC(*b"soun"),
            chunks: vec![Chunk::data(1000, 3, 0), Chunk::data(5000, 2, 1)],
            fixed_size: 0,
            sizes: vec![10, 20, 30, 40, 50],
            sample_count: 5,
            steps: Vec::new(),
            ticks: Vec::new(),
        };
        let frame = super::super::audiofit::silent_aac(2).unwrap();
        let n = silence_plan(&mut p, &[1010, 5040, 7], frame);
        assert_eq!(n, 2);
        let got: Vec<(u64, u32, bool)> = p
            .chunks
            .iter()
            .map(|c| (if c.silence { 0 } else { c.offset }, c.samples, c.silence))
            .collect();
        assert_eq!(
            got,
            vec![
                (1000, 1, false),
                (0, 1, true),
                (1030, 1, false),
                (5000, 1, false),
                (0, 1, true),
            ]
        );
        assert_eq!(p.sizes, vec![10, 9, 30, 40, 9]);
        assert_eq!(p.sample_count, 5);
    }
}
