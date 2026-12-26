//! Finding the exact picture or sound frame a decoder stumbles over.
//!
//! Damage inside a packet leaves no sign in the container: the packet is there, but some of its
//! bytes are wrong. Only a decoder notices. ffmpeg's `-debug_ts` prints a line for every frame
//! a decoder puts out, in the same stream as its error messages, so an error's place is known
//! from the frame before it. This runs one stream on one thread, which keeps the lines in
//! order; it is only used after a normal decode found damage.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ffmpeg::{self, LineClass};

/// Most errors listed: a stream with more is damaged everywhere.
const MOST: usize = 20_000;

/// The time (seconds) of the last frame put out before each error, for stream `map` (`0:v:0`,
/// `0:a:1`). `None` before the first frame. Empty without ffmpeg.
pub fn errors(path: &Path, map: &str, cancel: &AtomicBool) -> Vec<Option<f64>> {
    let Some(ff) = ffmpeg::ffmpeg_path() else {
        return Vec::new();
    };
    let Ok(mut child) = ffmpeg::no_window(&mut Command::new(ff))
        .args(["-nostdin", "-hide_banner", "-nostats", "-v", "level+info"])
        .args(["-debug_ts", "-threads", "1", "-i"])
        .arg(path)
        .args(["-map", map, "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut last = None;
    if let Some(err) = child.stderr.take() {
        let mut lines = BufReader::new(err);
        let mut raw = Vec::new();
        while lines.read_until(b'\n', &mut raw).is_ok_and(|n| n > 0) {
            read_line(&String::from_utf8_lossy(&raw), &mut last, &mut out);
            raw.clear();
            if out.len() >= MOST || cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                break;
            }
        }
    }
    let _ = child.wait();
    out
}

fn read_line(line: &str, last: &mut Option<f64>, out: &mut Vec<Option<f64>>) {
    let l = line.trim();
    // ffmpeg 6 prints the first form for pictures and only the second for sound.
    if l.contains("decoder -> ") || l.contains("filter_raw -> ") {
        let stamp = l
            .split_whitespace()
            .find_map(|w| {
                w.strip_prefix("pts_time:")
                    .or(w.strip_prefix("frame_pts_time:"))
            })
            .and_then(|t| t.parse().ok());
        *last = stamp.or(*last);
        return;
    }
    // Decoders name themselves: `[h264 @ 0x55…] [error] …`, on Windows without the `0x`. Repeats
    // have no name.
    let named = l
        .strip_prefix('[')
        .and_then(|l| l.split_once(']'))
        .and_then(|(name, _)| name.split_once(" @ "))
        .is_some_and(|(_, at)| {
            let at = at.strip_prefix("0x").unwrap_or(at);
            !at.is_empty() && at.bytes().all(|b| b.is_ascii_hexdigit())
        });
    if named
        && (l.contains("[error]") || l.contains("[fatal]"))
        && matches!(
            ffmpeg::classify_line(l),
            LineClass::Damage | LineClass::Unknown
        )
    {
        out.push(*last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_placed_after_the_last_frame() {
        let (mut last, mut out) = (None, Vec::new());
        for l in [
            "[h264 @ 0x55] [error] error while decoding MB 3 4, bytestream -5",
            "[vist#0:0/h264 @ 0x5b] [info] decoder -> pts:1001 pts_time:0.0417083 pkt_dts:1001",
            "[vist#0:0/h264 @ 0x5b] [info] demuxer -> ist_index:0:0 type:video pkt_pts_time:0.3",
            "[hevc @ 0x55] [error] The cu_qp_delta -66 is outside the valid range [-26, 25].",
            "[mov,mp4 @ 0x55] [info] some information",
            // Windows.
            "[vist#0:0/h264 @ 0000026f1c140880] [info] decoder -> pts:2002 pts_time:0.0834167",
            "[h264 @ 0000026f1c140880] [error] corrupted macroblock 78 41 (total_coeff=-1)",
        ] {
            read_line(l, &mut last, &mut out);
        }
        assert_eq!(out, [None, Some(0.0417083), Some(0.0834167)]);
    }
}
