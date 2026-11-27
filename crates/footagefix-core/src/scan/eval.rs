//! Scoring a scan against a known sample table (tests, corpus runs, the scorer).

use std::ops::Range;

use serde::Serialize;

use crate::mp4::atom::Atom;
use crate::mp4::reference::{Reference, TrackKind};
use crate::mp4::tables;

use super::ScanOutput;

/// The true samples of one track.
#[derive(Clone, Debug, Default)]
pub struct TruthTrack {
    /// `(offset, size)` in decode order. For PCM: contiguous runs instead of single frames.
    pub samples: Vec<(u64, u32)>,
    pub pcm: bool,
    /// Per sample: sync sample. `None` = every sample is a sync sample.
    pub keyframes: Option<Vec<bool>>,
    /// Per sample: display-order key (decode time + composition offset).
    pub display: Option<Vec<i64>>,
}

/// Merges `(offset, size)` items that touch into runs.
pub fn merge_runs(items: impl IntoIterator<Item = (u64, u64)>) -> Vec<(u64, u64)> {
    let mut v: Vec<(u64, u64)> = items.into_iter().collect();
    v.sort();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (o, s) in v {
        match out.last_mut() {
            Some(l) if l.0 + l.1 == o => l.1 += s,
            _ => out.push((o, s)),
        }
    }
    out
}

/// Reads the true sample tables of a healthy file.
pub fn truth_from_reference(r: &Reference) -> Result<Vec<TruthTrack>, String> {
    let mut out = Vec::new();
    for t in &r.tracks {
        let pcm = t.kind == TrackKind::PcmAudio;
        let stbl = r
            .trak(t)
            .find(&[b"mdia", b"minf", b"stbl"])
            .ok_or("no stbl")?;
        let samples = if pcm {
            super::layout::track_runs(r, t)?
                .into_iter()
                .map(|c| (c.offset, c.bytes))
                .collect::<Vec<_>>()
        } else {
            r.sample_locations(t)?
                .into_iter()
                .map(|(o, s)| (o, s as u64))
                .collect()
        };
        let samples: Vec<(u64, u32)> = if pcm {
            merge_runs(samples)
                .into_iter()
                .map(|(o, s)| (o, s.min(u32::MAX as u64) as u32))
                .collect()
        } else {
            samples.into_iter().map(|(o, s)| (o, s as u32)).collect()
        };
        let n = samples.len();
        let keyframes = match stbl.child(b"stss").and_then(Atom::payload) {
            Some(p) if !pcm => {
                let mut k = vec![false; n];
                for i in tables::parse_stss(p)? {
                    if let Some(x) = (i as usize).checked_sub(1).and_then(|i| k.get_mut(i)) {
                        *x = true;
                    }
                }
                Some(k)
            }
            _ => None,
        };
        let display = if !pcm {
            let stts = tables::parse_stts(
                stbl.child(b"stts")
                    .and_then(Atom::payload)
                    .ok_or("no stts")?,
            )?;
            let mut dts = Vec::with_capacity(n);
            let mut acc = 0i64;
            for (count, delta) in stts {
                for _ in 0..count {
                    if dts.len() < n {
                        dts.push(acc);
                    }
                    acc += delta as i64;
                }
            }
            dts.resize(n, acc);
            if let Some(p) = stbl.child(b"ctts").and_then(Atom::payload) {
                let c = tables::parse_ctts(p)?;
                for (d, o) in dts.iter_mut().zip(c) {
                    *d += o;
                }
            }
            Some(dts)
        } else {
            None
        };
        out.push(TruthTrack {
            samples,
            pcm,
            keyframes,
            display,
        });
    }
    Ok(out)
}

/// Moves truth offsets by `shift` (the file was cut or rearranged) and keeps only samples
/// that lie completely inside `keep`.
pub fn adjust_truth(truth: &mut [TruthTrack], shift: i64, keep: Range<u64>) {
    for t in truth {
        let mut idx = Vec::new();
        let mut samples = Vec::new();
        for (i, &(o, s)) in t.samples.iter().enumerate() {
            let o2 = (o as i64 + shift) as u64;
            let end = o2 + s as u64;
            if o2 >= keep.start && end <= keep.end {
                samples.push((o2, s));
                idx.push(i);
            } else if t.pcm && o2 < keep.end && end > keep.end && o2 >= keep.start {
                // A PCM run cut by the end keeps its complete part (frame size unknown here,
                // so the caller compares bytes).
                samples.push((o2, (keep.end - o2) as u32));
                idx.push(i);
            }
        }
        t.keyframes = t
            .keyframes
            .as_ref()
            .map(|k| idx.iter().map(|&i| k[i]).collect());
        t.display = t
            .display
            .as_ref()
            .map(|d| idx.iter().map(|&i| d[i]).collect());
        t.samples = samples;
    }
}

/// How well a scan matched one track.
#[derive(Clone, Debug, Default, Serialize)]
pub struct TrackScore {
    pub track: usize,
    pub pcm: bool,
    /// True samples (PCM: runs).
    pub truth: u64,
    pub found: u64,
    /// Found with exactly the true offset and size.
    pub exact: u64,
    /// Found samples that match no true sample.
    pub extra: u64,
    /// Found samples whose bytes overlap a true sample of another track.
    pub misassigned: u64,
    /// PCM: true bytes covered by found chunks of this track.
    pub bytes_truth: u64,
    pub bytes_found: u64,
    /// Exact video matches whose keyframe flag differs.
    pub keyframe_mismatch: u64,
    /// Exact video matches whose display order differs from the truth.
    pub order_mismatch: u64,
}

impl TrackScore {
    /// Share of true samples found exactly (PCM: share of true bytes covered).
    pub fn accuracy(&self) -> f64 {
        if self.pcm {
            if self.bytes_truth == 0 {
                return 1.0;
            }
            return self.bytes_found as f64 / self.bytes_truth as f64;
        }
        if self.truth == 0 {
            return if self.found == 0 { 1.0 } else { 0.0 };
        }
        self.exact as f64 / self.truth as f64
    }
}

/// Compares a scan with the truth, track by track (both indexed the same way).
pub fn evaluate(out: &ScanOutput, truth: &[TruthTrack]) -> Vec<TrackScore> {
    // Every true interval, sorted, for overlap lookups.
    let mut all: Vec<(u64, u64, usize)> = Vec::new();
    for (ti, t) in truth.iter().enumerate() {
        for &(o, s) in &t.samples {
            all.push((o, o + s as u64, ti));
        }
    }
    all.sort();
    let overlaps_other = |o: u64, e: u64, t: usize| -> bool {
        let i = all.partition_point(|x| x.1 <= o);
        all[i..]
            .iter()
            .take_while(|x| x.0 < e)
            .any(|x| x.2 != t && x.0 < e && o < x.1)
    };
    let mut scores = Vec::new();
    for (ti, t) in truth.iter().enumerate() {
        let mine: Vec<(u64, u32, bool, Option<i64>)> = out
            .samples
            .iter()
            .filter(|s| s.track == ti)
            .map(|s| (s.offset, s.size, s.keyframe, s.pts_hint))
            .collect();
        let mut sc = TrackScore {
            track: ti,
            pcm: t.pcm,
            truth: t.samples.len() as u64,
            ..Default::default()
        };
        sc.misassigned = mine
            .iter()
            .filter(|m| overlaps_other(m.0, m.0 + m.1 as u64, ti))
            .count() as u64;
        if t.pcm {
            let runs = merge_runs(mine.iter().map(|m| (m.0, m.1 as u64)));
            sc.found = runs.len() as u64;
            let truth_runs: Vec<(u64, u64)> =
                t.samples.iter().map(|&(o, s)| (o, s as u64)).collect();
            sc.bytes_truth = truth_runs.iter().map(|r| r.1).sum();
            sc.exact = runs.iter().filter(|r| truth_runs.contains(r)).count() as u64;
            sc.extra = sc.found - sc.exact;
            // Bytes of truth covered by found runs.
            let mut covered = 0u64;
            for &(o, s) in &truth_runs {
                let e = o + s;
                let i = runs.partition_point(|r| r.0 + r.1 <= o);
                for r in runs[i..].iter().take_while(|r| r.0 < e) {
                    covered += (r.0 + r.1).min(e).saturating_sub(r.0.max(o));
                }
            }
            sc.bytes_found = covered;
        } else {
            sc.found = mine.len() as u64;
            let mut matched: Vec<(usize, usize)> = Vec::new();
            let mut j = 0;
            for (i, m) in mine.iter().enumerate() {
                while j < t.samples.len() && t.samples[j].0 < m.0 {
                    j += 1;
                }
                if j < t.samples.len() && t.samples[j] == (m.0, m.1) {
                    matched.push((i, j));
                }
            }
            sc.exact = matched.len() as u64;
            sc.extra = sc.found - sc.exact;
            for &(i, j) in &matched {
                let tk = t.keyframes.as_ref().is_none_or(|k| k[j]);
                if tk != mine[i].2 {
                    sc.keyframe_mismatch += 1;
                }
            }
            if let Some(d) = &t.display {
                let mut by_truth: Vec<usize> = (0..matched.len()).collect();
                by_truth.sort_by_key(|&k| (d[matched[k].1], k));
                let mut by_mine: Vec<usize> = (0..matched.len()).collect();
                by_mine.sort_by_key(|&k| (mine[matched[k].0].3.unwrap_or(k as i64), k));
                sc.order_mismatch = by_truth
                    .iter()
                    .zip(&by_mine)
                    .filter(|(a, b)| a != b)
                    .count() as u64;
            }
        }
        scores.push(sc);
    }
    scores
}
