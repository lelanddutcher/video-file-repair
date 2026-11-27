//! Recognizing audio and metadata samples that carry no frame syntax of their own:
//! uncompressed PCM (by its statistics), timecode counters, GoPro GPMF records, Sony `rtmd`
//! and Apple `mebx` items (by their signatures).

/// True when the bytes look like uncompressed audio rather than compressed video.
///
/// Compressed video is close to uniformly random. Audio is not: neighbouring samples of the
/// same channel are close to each other (the signal is smooth), and quiet passages keep the
/// high byte near zero. Loud noise-like audio can fail this test; callers treat a failure as
/// "unknown", not as proof of video. Both byte orders and 16/24-bit samples are tried.
pub fn pcm_like(data: &[u8], frame_bytes: u32) -> bool {
    let fb = frame_bytes.max(1) as usize;
    if data.len() < fb * 16 {
        return true;
    }
    let widths: &[usize] = match fb {
        _ if fb % 2 == 0 && fb % 3 == 0 => &[2, 3],
        _ if fb % 3 == 0 => &[3],
        _ if fb % 2 == 0 => &[2],
        _ => return true,
    };
    for &width in widths {
        let channels = fb / width;
        for big in [true, false] {
            if smooth(data, fb, width, channels, big) {
                return true;
            }
        }
    }
    false
}

fn smooth(data: &[u8], fb: usize, width: usize, channels: usize, big: bool) -> bool {
    let frames = data.len() / fb;
    let value = |f: usize, c: usize| -> i32 {
        let s = &data[f * fb + c * width..f * fb + (c + 1) * width];
        let (hi, lo) = if big {
            (s[0], s[1])
        } else {
            (s[width - 1], s[width - 2])
        };
        i16::from_be_bytes([hi, lo]) as i32
    };
    let mut abs = 0u64;
    let mut diff = 0u64;
    let mut small = 0u64;
    let mut n = 0u64;
    for c in 0..channels {
        let mut prev = value(0, c);
        for f in 1..frames {
            let v = value(f, c);
            abs += v.unsigned_abs() as u64;
            diff += (v - prev).unsigned_abs() as u64;
            if v.unsigned_abs() < 2048 {
                small += 1;
            }
            prev = v;
            n += 1;
        }
    }
    if n == 0 {
        return true;
    }
    let (abs, diff) = (abs as f64 / n as f64, diff as f64 / n as f64);
    diff < 0.6 * abs + 64.0 || small * 2 > n
}

/// True when `k` timecode samples (big-endian u32 frame counters) count up by one.
pub fn tmcd_run(data: &[u8]) -> bool {
    let vals: Vec<u32> = data
        .chunks_exact(4)
        .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    vals.len() >= 2 && counting(&vals) == vals.len() - 1
}

/// How many steps from the start of `vals` count up: by one each, or (a timecode slower
/// than the video, as 29.97 on 59.94) by one every second value. Needs at least one rise.
pub fn counting(vals: &[u32]) -> usize {
    let one = vals
        .windows(2)
        .take_while(|w| w[1] == w[0].wrapping_add(1))
        .count();
    if one > 0 {
        return one;
    }
    let mut n = 0;
    for (i, w) in vals.windows(2).enumerate() {
        let step = if i % 2 == 0 { 0 } else { 1 };
        if w[1] != w[0].wrapping_add(step) {
            break;
        }
        n += 1;
    }
    if n >= 2 { n } else { 0 }
}

/// True when `data` starts with eight big-endian counters that count up by one (a run of
/// timecode samples).
pub fn counters_at(data: &[u8]) -> bool {
    data.len() >= 32 && tmcd_run(&data[..32])
}

fn gpmf_key_ok(k: &[u8]) -> bool {
    k.len() == 4
        && k.iter()
            .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
}

fn gpmf_type_ok(t: u8) -> bool {
    t == 0 || b"bBcdfFGjJlLqQsSU?".contains(&t)
}

/// Length of one GPMF KLV item at the start of `data` (header + payload padded to 4 bytes),
/// when the header is valid. `data` must hold at least the 8-byte header.
pub fn gpmf_item_len(data: &[u8]) -> Option<u64> {
    if data.len() < 8 || !gpmf_key_ok(&data[..4]) || !gpmf_type_ok(data[4]) {
        return None;
    }
    let size = data[5] as u64;
    let repeat = u16::from_be_bytes([data[6], data[7]]) as u64;
    let payload = size * repeat;
    Some(8 + payload.div_ceil(4) * 4)
}

/// True when `data` starts a GoPro `DEVC` record whose first child is also a valid item.
pub fn gpmd_start(data: &[u8]) -> bool {
    data.len() >= 16
        && &data[..4] == b"DEVC"
        && data[4] == 0
        && gpmf_item_len(data).is_some()
        && gpmf_item_len(&data[8..]).is_some()
}

/// True when `data` starts a GoPro `fdsc` record: `GP`, a small type, a flag byte of zero,
/// then the size of the sample that follows (big-endian, non-zero, below 64 MiB).
pub fn fdsc_record(data: &[u8]) -> Option<u32> {
    if data.len() < 16 || &data[..2] != b"GP" || data[2] > 0x0f {
        return None;
    }
    let size = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    (size > 0 && size < 64 << 20).then_some(size)
}

/// Length of a Canon `repi` group header at the start of `data` (little-endian fields:
/// magic, u24 header length, flag 0x83, type, fixed size, count, then sizes when the fixed
/// size is 0). The samples follow it; the header itself belongs to no track.
pub fn repi_header(data: &[u8]) -> Option<usize> {
    let h = data.get(..20)?;
    if &h[..4] != b"repi" || h[7] != 0x83 {
        return None;
    }
    let len = u32::from_le_bytes([h[4], h[5], h[6], 0]) as usize;
    let fixed = u32::from_le_bytes([h[12], h[13], h[14], h[15]]);
    let n = u32::from_le_bytes([h[16], h[17], h[18], h[19]]) as usize;
    let want = if fixed != 0 { 20 } else { 20 + 4 * n };
    (n > 0 && n < 1 << 20 && len == want).then_some(len)
}

/// Length of a header that belongs to no track at the start of `data`: a Canon `repi`
/// group header, or a QuickTime `wide` placeholder box (8 bytes).
pub fn container_header(data: &[u8]) -> Option<usize> {
    if data.get(..8) == Some(b"\0\0\0\x08wide") {
        return Some(8);
    }
    repi_header(data)
}

/// Sony real-time metadata samples start with these bytes.
pub const RTMD_PREFIX: [u8; 4] = [0x00, 0x1c, 0x01, 0x00];

/// True when `data` is a sequence of `mebx` items (`size`, local key id, value) that fills
/// it exactly.
pub fn mebx_ok(data: &[u8]) -> bool {
    let mut pos = 0usize;
    let mut items = 0;
    while pos < data.len() {
        let Some(h) = data.get(pos..pos + 8) else {
            return false;
        };
        let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        let key = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
        if size < 8 || key == 0 || key > 4096 {
            return false;
        }
        pos += size;
        items += 1;
        if items > 4096 {
            return false;
        }
    }
    pos == data.len() && items > 0
}

/// Length of the `mebx` sample at the start of `data`: items (`size`, local key id, value)
/// with declared keys (and the declared value size, where the type fixes one), until a key
/// repeats (the next sample) or the bytes stop being items. `None` when no item fits.
pub fn mebx_sample_len(data: &[u8], keys: &[(u32, Option<u32>)]) -> Option<usize> {
    // An empty sample: one bare item header with key 0.
    if data.get(..8) == Some(&[0, 0, 0, 8, 0, 0, 0, 0]) {
        return Some(8);
    }
    let mut pos = 0usize;
    let mut seen: Vec<u32> = Vec::new();
    while let Some(h) = data.get(pos..pos + 8) {
        let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        let key = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
        let known = if keys.is_empty() {
            key != 0 && key <= 4096
        } else {
            keys.iter()
                .any(|&(k, fixed)| k == key && fixed.is_none_or(|f| size == 8 + f as usize))
        };
        if !(8..=1 << 20).contains(&size)
            || !known
            || seen.contains(&key)
            || pos + size > data.len()
        {
            break;
        }
        seen.push(key);
        pos += size;
    }
    (pos > 0).then_some(pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_is_pcm_and_noise_is_not() {
        let mut pcm = Vec::new();
        for i in 0..4096 {
            let v = ((i as f64 * 0.05).sin() * 12000.0) as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        assert!(pcm_like(&pcm, 4));
        let mut x = 0x1234_5678u32;
        let noise: Vec<u8> = (0..16384)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        assert!(!pcm_like(&noise, 4));
        assert!(!pcm_like(&noise, 6));
    }

    #[test]
    fn signatures() {
        let mut t = Vec::new();
        for v in 100u32..130 {
            t.extend_from_slice(&v.to_be_bytes());
        }
        assert!(tmcd_run(&t));
        t[7] ^= 1;
        assert!(!tmcd_run(&t));
        let devc = b"DEVC\0\x04\x00\x03DVID\x4c\x04\x00\x01\0\0\0\x01";
        assert!(gpmd_start(devc));
        assert_eq!(gpmf_item_len(devc), Some(20));
        assert!(mebx_ok(&[0, 0, 0, 9, 0, 0, 0, 1, 7]));
    }
}
