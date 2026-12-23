//! Whole rows of uncompressed sound. Without a clip from the same camera the scan uses the chunk
//! lengths of another recording, but uncompressed sound carries no mark that says where a chunk
//! ends. What lies between two pictures and sounds like one piece belongs together: the bytes that
//! the scan left over are added, and several mono tracks get equal shares.

use std::ops::Range;

use crate::read_at::ReadAt;
use crate::scan::pcm_like;

use super::generic::{ScanOutput, ScannedSample};
use super::pcm_order::steps;

/// Bytes judged at a time.
const PART: u64 = 4096;
/// Shares that differ by more than this say that the chunks were taken for the wrong tracks.
const UNEVEN: f64 = 0.05;

/// The pieces of sound between two samples of other kinds.
struct Row {
    parts: Vec<Range<u64>>,
    /// The next sample of another kind, if there is one.
    before: Option<u64>,
}

/// Mends the rows of sound in `scan`. `tracks`: the uncompressed sound tracks, in order; `width`:
/// bytes of one sample; `frame`: bytes of one sample of every channel, the same for all tracks.
/// `loose`: nothing is known about the camera's chunks, so padding can be taken for sound.
pub fn mend<R: ReadAt + ?Sized>(
    src: &R,
    scan: &mut ScanOutput,
    tracks: &[usize],
    width: usize,
    frame: usize,
    loose: bool,
) -> std::io::Result<bool> {
    let is_pcm = |s: &ScannedSample| tracks.contains(&s.track);
    let Some(first) = scan.samples.iter().find(|s| is_pcm(s)) else {
        return Ok(false);
    };
    // Canon's group headers say where each chunk ends: nothing to mend.
    if src.read_vec(first.offset.saturating_sub(20), 4)? == b"repi" {
        return Ok(false);
    }
    let f = frame as u64;
    let end = scan.samples.last().map_or(0, |s| s.offset + s.size as u64);
    let end = scan.unassigned.iter().map(|r| r.end).fold(end, u64::max);

    let mut rows: Vec<Row> = Vec::new();
    let mut added = 0u64;
    let (mut open, mut joined) = (false, false);
    let mut behind = scan.samples.first().map_or(0, |s| s.offset);
    for (i, s) in scan.samples.iter().enumerate() {
        let to = s.offset + s.size as u64;
        if !is_pcm(s) {
            // A row of which nothing was recognized.
            let gap = s.offset.saturating_sub(behind);
            if !open && gap >= 2 * PART {
                let from = if loose {
                    behind + step_at(src, behind, gap, width, frame)?
                } else {
                    behind + gap % f
                };
                if s.offset - sounds_until(src, from, s.offset, f)? < 16 * f {
                    added += s.offset - from;
                    rows.push(Row {
                        parts: std::iter::once(from..s.offset).collect(),
                        before: Some(s.offset),
                    });
                }
            }
            open = false;
            behind = to;
            continue;
        }
        if !open {
            // Sound before the first piece that was recognized.
            let lead = s.offset.saturating_sub(behind) / f * f;
            let from =
                if lead >= PART && sounds_until(src, s.offset - lead, s.offset, f)? == s.offset {
                    added += lead;
                    s.offset - lead
                } else {
                    s.offset
                };
            rows.push(Row {
                parts: std::iter::once(from..to).collect(),
                before: None,
            });
            open = true;
            joined = false;
        } else {
            let row = rows.last_mut().expect("a row is open");
            let last = row.parts.last_mut().expect("a row has parts");
            if goes_on(src, last, s.offset, width, frame, joined)? {
                joined = true;
                added += s.offset - last.end;
                last.end = to;
            } else {
                row.parts.push(s.offset..to);
            }
        }
        let next = scan.samples.get(i + 1);
        if next.is_none_or(|n| !is_pcm(n)) {
            let row = rows.last_mut().expect("a row is open");
            row.before = next.map(|n| n.offset);
            let last = row.parts.last_mut().expect("a row has parts");
            // Whole samples only, counted from the start of the piece.
            last.end -= (last.end - last.start) % f;
            let more = sounds_until(src, last.end, row.before.unwrap_or(end), f)?;
            added += more - last.end;
            last.end = more;
        }
    }

    let share = |t: usize| -> u64 {
        let own = scan.samples.iter().filter(|s| s.track == t);
        own.map(|s| s.size as u64).sum()
    };
    let shares: Vec<u64> = tracks.iter().map(|&t| share(t)).collect();
    let (least, most) = (
        *shares.iter().min().unwrap_or(&0),
        *shares.iter().max().unwrap_or(&0),
    );
    let uneven = (most - least) as f64 > most as f64 * UNEVEN;
    let mut trimmed = false;
    if loose {
        for r in rows.iter_mut().filter(|r| r.parts.len() == 1) {
            trimmed |= trim(src, &mut r.parts[0], width, frame)?;
        }
    }
    let whole = |r: &Row| r.parts.iter().map(|p| p.end - p.start).sum::<u64>();
    let mut lengths: Vec<u64> = rows
        .iter()
        .filter(|r| r.before.is_some())
        .map(whole)
        .collect();
    lengths.sort_unstable();
    let usual = lengths.get(lengths.len() / 2).copied();
    if let (true, 3.., Some(usual)) = (loose, rows.len(), usual) {
        // Megabytes before the first picture are not all sound: a camera's own tables lie there.
        let first = &mut rows[0];
        if let [part] = &mut first.parts[..] {
            if part.end - part.start > 4 * usual {
                // Where a sample starts was judged by those tables: judge it again.
                *part = part.end - usual - 2 * f..first.before.unwrap_or(part.end);
                trim(src, part, width, frame)?;
                part.start = part.start.max(part.end.saturating_sub(usual));
                trimmed = true;
            }
        }
    }
    if added < PART && !uneven && !trimmed {
        return Ok(false);
    }

    let n = tracks.len() as u64;
    let mut found: Vec<ScannedSample> = Vec::new();
    let mut put = |track: usize, r: Range<u64>| {
        let mut at = r.start;
        while at < r.end {
            let size = (r.end - at).min((1 << 30) / f * f);
            found.push(ScannedSample {
                track,
                offset: at,
                size: size as u32,
                keyframe: true,
                time_hint: None,
            });
            at += size;
        }
    };
    for row in &rows {
        if n == 1 {
            row.parts.iter().for_each(|p| put(tracks[0], p.clone()));
        } else if row.parts.len() == tracks.len() {
            for (t, p) in tracks.iter().zip(&row.parts) {
                put(*t, p.clone());
            }
        } else {
            // The last row can be cut off: its first tracks are whole.
            let long = match usual {
                Some(u) if row.before.is_none() && whole(row) < u => u,
                _ => whole(row),
            };
            let each = long.div_ceil(n * f) * f;
            let (mut k, mut left) = (0, each);
            for p in &row.parts {
                let mut at = p.start;
                while at < p.end {
                    let size = left.min(p.end - at);
                    put(tracks[k], at..at + size);
                    at += size;
                    left -= size;
                    if left == 0 && k + 1 < tracks.len() {
                        (k, left) = (k + 1, each);
                    } else if left == 0 {
                        break;
                    }
                }
            }
        }
    }
    let start = scan.samples[0].offset;
    let start = scan
        .unassigned
        .iter()
        .map(|r| r.start)
        .fold(start, u64::min);
    scan.samples.retain(|s| !tracks.contains(&s.track));
    scan.samples.extend(found);
    scan.samples.sort_by_key(|s| s.offset);
    // What is left in no track.
    scan.unassigned.clear();
    let mut at = start;
    for s in &scan.samples {
        if s.offset > at {
            scan.unassigned.push(at..s.offset);
        }
        at = at.max(s.offset + s.size as u64);
    }
    if at < end {
        scan.unassigned.push(at..end);
    }
    Ok(true)
}

/// True when the piece of sound `last` goes on up to `next`, where the scan started another one:
/// read in the same step, the sound there is at least as smooth. `joined`: an earlier place in the
/// row did, so what the scan took for a header is none.
fn goes_on<R: ReadAt + ?Sized>(
    src: &R,
    last: &Range<u64>,
    next: u64,
    width: usize,
    frame: usize,
    joined: bool,
) -> std::io::Result<bool> {
    let f = frame as u64;
    let gap = next.saturating_sub(last.end);
    if gap >= PART && sounds_until(src, last.end, next, f)? + f <= next {
        return Ok(false);
    }
    let off = (next - last.start) % f;
    if gap == 0 || gap >= PART {
        return Ok(off == 0);
    }
    let rough = |at: u64, n: u64| -> std::io::Result<f64> {
        let d = src.read_vec(at, (n * f) as usize)?;
        let (big, little) = steps(&d, width, frame);
        Ok(big.min(little) / n as f64)
    };
    if off == 0 {
        // In step either way. A header between two pieces of sound makes a jump.
        let n = gap / f + 2;
        return Ok(joined || rough(last.end - f, n)? <= 3.0 * rough(next, 64.max(n))? + 64.0);
    }
    let n = PART / f;
    Ok(rough(next + f - off, n)? < rough(next, n)?)
}

/// Where between `at` and one sample later a sample starts: read from there, the sound is smoothest.
fn step_at<R: ReadAt + ?Sized>(
    src: &R,
    at: u64,
    len: u64,
    width: usize,
    frame: usize,
) -> std::io::Result<u64> {
    // In the middle: the start can be padding.
    let f = frame as u64;
    let n = (len / 2).min(3 * PART) / f * f;
    let middle = at + (len - n) / 2 / f * f;
    let d = src.read_vec(middle, n as usize + width)?;
    let rough = |from: usize| {
        let (big, little) = steps(&d[from.min(d.len())..], width, frame);
        big.min(little)
    };
    let best = (0..width).min_by(|&a, &b| rough(a).total_cmp(&rough(b)));
    Ok(best.unwrap_or(0) as u64)
}

/// Cuts padding, and what is written between two runs of padding, off both ends of a piece of
/// sound, and starts it with a whole sample.
fn trim<R: ReadAt + ?Sized>(
    src: &R,
    part: &mut Range<u64>,
    width: usize,
    frame: usize,
) -> std::io::Result<bool> {
    const EDGE: usize = 1024;
    // Cameras pad to 512 bytes at most; longer runs are silence.
    const ZEROS: usize = 24;
    const LONGEST: usize = 512;
    let len = part.end - part.start;
    if len < 4 * PART {
        return Ok(false);
    }
    let runs = |d: &[u8]| -> Vec<Range<usize>> {
        let mut found = Vec::new();
        let mut from = None;
        for i in 0..=d.len() {
            let zero = d.get(i) == Some(&0);
            match from {
                None if zero => from = Some(i),
                Some(a) if !zero => {
                    if (ZEROS..LONGEST).contains(&(i - a)) {
                        found.push(a..i);
                    }
                    from = None;
                }
                _ => {}
            }
        }
        found
    };
    let step = step_at(src, part.start, len, width, frame)?;
    let head = src.read_vec(part.start, EDGE)?;
    let tail = src.read_vec(part.end - EDGE as u64, EDGE)?;
    // Silence is no padding: it goes on.
    let first = runs(&head)
        .last()
        .filter(|r| r.end < EDGE)
        .map_or(0, |r| r.end) as u64;
    let last = runs(&tail)
        .first()
        .filter(|r| r.start > 0)
        .map_or(EDGE, |r| r.start);
    let w = width as u64;
    // The sample that holds the first byte behind the padding.
    let from = if first < step {
        step
    } else {
        step + (first - step) / w * w
    };
    let (start, f) = (part.start + from, frame as u64);
    let mut end = part.end - EDGE as u64 + last as u64;
    // The last sample can end in zero bytes itself.
    let over = (end - start) % f;
    end = if over > 0 && end + f - over <= part.end {
        end + f - over
    } else {
        end - over
    };
    let changed = start != part.start || end != part.end;
    *part = start..end;
    Ok(changed)
}

/// Where the sound that starts at `from` ends, `stop` at the latest.
fn sounds_until<R: ReadAt + ?Sized>(
    src: &R,
    from: u64,
    stop: u64,
    frame: u64,
) -> std::io::Result<u64> {
    // A loud moment can look like anything, but pictures never look like sound again soon. More
    // zeros than these may be a blanked place instead of silence.
    const LOUD: u32 = 4;
    const SILENT: u32 = 16;
    let part = PART / frame * frame;
    let (mut sure, mut at) = (from, from);
    let (mut loud, mut silent) = (0, 0);
    while at < stop {
        let n = (stop - at).min(part) / frame * frame;
        // A few bytes before the next sample prove nothing. Behind sound they belong to it when they
        // are whole samples.
        if n < 16 * frame {
            if at > from && loud == 0 && (stop - at) % frame == 0 {
                sure = stop;
            }
            break;
        }
        let d = src.read_vec(at, n as usize)?;
        if d.len() < n as usize {
            break;
        }
        at += n;
        if d.iter().all(|&b| b == 0) {
            silent += 1;
        } else if pcm_like(&d, frame as u32) {
            (loud, silent) = (0, 0);
            sure = at;
        } else {
            loud += 1;
        }
        if loud > LOUD || silent > SILENT {
            break;
        }
        if at == stop && loud == 0 && sure > from {
            sure = stop;
        }
    }
    Ok(sure)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone, one 24-bit sample after the other; `phase` tells the tracks apart.
    fn tone(samples: usize, phase: f64) -> Vec<u8> {
        (0..samples)
            .flat_map(|i| {
                let v = ((i as f64 / 25.0 + phase).sin() * 3_000_000.0) as i32;
                let b = v.to_le_bytes();
                [b[0], b[1], b[2]]
            })
            .collect()
    }

    fn picture(n: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn sample(track: usize, offset: usize, size: usize) -> ScannedSample {
        ScannedSample {
            track,
            offset: offset as u64,
            size: size as u32,
            keyframe: true,
            time_hint: None,
        }
    }

    fn sound(scan: &ScanOutput) -> Vec<(usize, u64, u32)> {
        let own = scan.samples.iter().filter(|s| s.track > 0);
        own.map(|s| (s.track, s.offset, s.size)).collect()
    }

    /// The profile's chunks are shorter than the camera's: the rest of each chunk was left over, and
    /// the last one, which ends in silence, was not found at all.
    #[test]
    fn the_rest_of_a_chunk_is_added() {
        let mut d = Vec::new();
        let mut scan = ScanOutput::default();
        let mut truth = Vec::new();
        for k in 0..4 {
            let p = picture(30_000, 77 + k);
            scan.samples.push(sample(0, d.len(), p.len()));
            d.extend(p);
            let mut t = tone(16_000, 0.0);
            if k == 3 {
                t[42_000..].fill(0);
            } else {
                scan.samples.push(sample(1, d.len(), 12_000));
            }
            truth.push((1, d.len() as u64, 48_000));
            d.extend(t);
        }
        scan.samples.push(sample(0, d.len(), 30_000));
        d.extend(picture(30_000, 99));
        assert!(mend(&d.as_slice(), &mut scan, &[1], 3, 3, false).unwrap());
        assert_eq!(sound(&scan), truth);
        assert!(scan.unassigned.is_empty());
        // Whole rows are left alone.
        assert!(!mend(&d.as_slice(), &mut scan, &[1], 3, 3, false).unwrap());
    }

    /// Four mono tracks, cut up with the chunk length and the gaps of another recording.
    #[test]
    fn mono_tracks_get_equal_shares() {
        let mut d = picture(20_000, 5);
        let mut scan = ScanOutput::default();
        scan.samples.push(sample(0, 0, d.len()));
        let from = d.len();
        for t in 0..4 {
            d.extend(tone(20_000, t as f64));
        }
        let to = d.len();
        let mut at = from;
        for t in [1, 2, 3, 4, 1, 1] {
            scan.samples.push(sample(t, at, 36_000));
            at += 36_000 + 20;
        }
        scan.samples.push(sample(0, to, 20_000));
        d.extend(picture(20_000, 9));
        assert!(mend(&d.as_slice(), &mut scan, &[1, 2, 3, 4], 3, 3, false).unwrap());
        let truth: Vec<_> = (0..4)
            .map(|t| (t + 1, (from + 60_000 * t) as u64, 60_000))
            .collect();
        assert_eq!(sound(&scan), truth);
    }

    /// A camera that no profile knows pads its chunks and writes timecode behind them.
    #[test]
    fn padding_around_a_chunk_is_cut_off() {
        let mut d = Vec::new();
        let mut scan = ScanOutput::default();
        let mut truth = Vec::new();
        for k in 0..4usize {
            let p = picture(30_000 + k, 77 + k as u64);
            scan.samples.push(sample(0, d.len(), p.len()));
            d.extend(p);
            let from = d.len();
            d.extend(vec![0u8; 100 * k + 1]);
            truth.push((1, d.len() as u64, 48_000));
            d.extend(tone(16_000, 0.3));
            d.extend([0; 32]);
            d.extend((0..24).flat_map(|i| (70_000u32 + i).to_be_bytes()));
            d.extend([0; 32]);
            // The scan takes it all for sound, or nothing.
            if k < 3 {
                scan.samples.push(sample(1, from, (d.len() - from) / 3 * 3));
            }
        }
        scan.samples.push(sample(0, d.len(), 30_000));
        d.extend(picture(30_000, 99));
        assert!(mend(&d.as_slice(), &mut scan, &[1], 3, 3, true).unwrap());
        assert_eq!(sound(&scan), truth);

        // The scan starts far before the first chunk, in tables that look like sound.
        let far = 400_000;
        let mut moved = tone(far / 3 + 1, 0.0);
        moved.truncate(far);
        moved.extend(&d[30_000 + 1..]);
        let back = far as i64 - 30_001;
        for s in &mut scan.samples {
            s.offset = (s.offset as i64 + back).max(0) as u64;
        }
        scan.samples.remove(0);
        scan.samples[0] = sample(1, 0, 300_000);
        assert!(mend(&moved.as_slice(), &mut scan, &[1], 3, 3, true).unwrap());
        assert_eq!(sound(&scan)[0], (1, far as u64, 48_000));
    }

    /// Damaged pictures and blanked places next to sound stay out of it.
    #[test]
    fn pictures_and_blanks_are_no_sound() {
        let mut d = picture(20_000, 5);
        let mut scan = ScanOutput::default();
        scan.samples.push(sample(0, 0, d.len()));
        scan.samples.push(sample(1, d.len(), 30_000));
        d.extend(tone(10_000, 0.0));
        d.extend(picture(60_000, 6));
        scan.samples.push(sample(0, d.len(), 20_000));
        d.extend(picture(20_000, 7));
        d.extend(vec![0u8; 200_000]);
        scan.samples.push(sample(0, d.len(), 20_000));
        d.extend(picture(20_000, 8));
        assert!(!mend(&d.as_slice(), &mut scan, &[1], 3, 3, false).unwrap());
    }
}
