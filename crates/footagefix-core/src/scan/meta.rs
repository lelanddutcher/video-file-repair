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
    if data.len() < 32 {
        return false;
    }
    // Called at every frame position of long audio: no allocation, and most positions fail
    // on the first pair.
    let v = |i: usize| u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    let (a, b) = (v(0), v(4));
    if b != a.wrapping_add(1) && b != a {
        return false;
    }
    let mut vals = [0u32; 8];
    for (i, x) in vals.iter_mut().enumerate() {
        *x = v(4 * i);
    }
    counting(&vals) == 7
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

/// What a Canon `repi` group header at the start of `data` declares: sample type, header length,
/// the size of each sample (0 when the header lists them) and the number of samples.
pub fn repi_group(data: &[u8]) -> Option<([u8; 4], usize, u32, u32)> {
    let len = repi_header(data)?;
    let u = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    Some(([data[8], data[9], data[10], data[11]], len, u(12), u(16)))
}

/// Length of a header that belongs to no track at the start of `data`: a Canon `repi`
/// group header, a QuickTime `wide` placeholder box (8 bytes), or a box written into the
/// middle of the media data:
///
/// - `hoov`/`moov` holding an `mvhd`, `moof` holding an `mfhd`: iPhones write a provisional
///   movie header (`hoov`) and fragment headers every few seconds, so that a recording cut
///   short can be recovered; the whole box is skipped.
/// - `free`/`skip`: padding; the whole box is skipped.
/// - `mdat`: the header of a following media data box (8 or 16 bytes); its payload is
///   scanned.
///
pub fn container_header(data: &[u8]) -> Option<usize> {
    if data.get(..8) == Some(b"\0\0\0\x08wide") {
        return Some(8);
    }
    if let Some(h) = data.get(..8) {
        let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        match &h[4..8] {
            b"hoov" | b"moov"
                if data.get(12..16) == Some(b"mvhd") && (24..64 << 20).contains(&size) =>
            {
                return Some(size);
            }
            b"moof" if data.get(12..16) == Some(b"mfhd") && (24..64 << 20).contains(&size) => {
                return Some(size);
            }
            b"free" | b"skip" if (8..64 << 20).contains(&size) => return Some(size),
            b"mdat" if size == 1 => return Some(16),
            b"mdat" if size == 0 || size >= 16 => return Some(8),
            _ => {}
        }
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

/// Reads a protobuf varint at `pos`: the value and the position after it.
fn varint(d: &[u8], pos: usize) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for k in 0..10 {
        let b = *d.get(pos + k)?;
        v |= ((b & 0x7f) as u64) << (7 * k);
        if b & 0x80 == 0 {
            return Some((v, pos + k + 1));
        }
    }
    None
}

/// The end of the protobuf field at `pos` in `d` and its wire type, when the field is well
/// formed (field number 1 or more, a known wire type, the value inside `d`).
fn proto_field(d: &[u8], pos: usize) -> Option<(usize, u8)> {
    let (key, p) = varint(d, pos)?;
    let (field, wire) = (key >> 3, (key & 7) as u8);
    if field == 0 || field > 1 << 20 {
        return None;
    }
    let end = match wire {
        0 => varint(d, p)?.1,
        1 => p + 8,
        2 => {
            let (len, q) = varint(d, p)?;
            q.checked_add(usize::try_from(len).ok()?)?
        }
        5 => p + 4,
        _ => return None,
    };
    (end <= d.len()).then_some((end, wire))
}

/// True when `d` is exactly a sequence of well-formed protobuf fields.
pub fn proto_message(d: &[u8]) -> bool {
    let mut pos = 0usize;
    let mut n = 0u32;
    while pos < d.len() {
        match proto_field(d, pos) {
            Some((e, _)) => pos = e,
            None => return false,
        }
        n += 1;
        if n > 1 << 16 {
            return false;
        }
    }
    n > 0
}

/// One top-level field of a DJI protobuf metadata record (`djmd`, `dbgi`) at `pos`: a
/// length-delimited field with a one-byte key (field 1 to 15) whose content is itself a
/// protobuf message of at least 2 bytes. Returns its end.
///
/// Video (a length prefix starting `00`) and AAC (`00`-`01` mono, `20`-`21` stereo) can never
/// start one: their first byte reads as field 0 or as another wire type.
fn dji_record_field(d: &[u8], pos: usize) -> Option<usize> {
    let key = *d.get(pos)?;
    if key & 7 != 2 || key >> 3 == 0 || key & 0x80 != 0 {
        return None;
    }
    let (len, p) = varint(d, pos + 1)?;
    let end = p.checked_add(usize::try_from(len).ok()?)?;
    if len < 2 || end > d.len() || !proto_message(&d[p..end]) {
        return None;
    }
    Some(end)
}

/// Ends (relative to the start of `data`) of the run of DJI protobuf record fields at the
/// start of `data`, at most `max` of them. Records of the `djmd` and `dbgi` tracks are written
/// back to back and are both sequences of such fields; where one ends and the next begins
/// is one of these field ends.
pub fn dji_record_ends(data: &[u8], max: usize) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut pos = 0usize;
    while ends.len() < max {
        match dji_record_field(data, pos) {
            Some(e) => {
                ends.push(e);
                pos = e;
            }
            None => break,
        }
    }
    ends
}

/// Length of the camera metadata a Pixel phone writes for a frame, at the start of `data`.
///
/// The format is not published; seen in recordings of the Pixel 7 to 10 (sample entry `mett`,
/// `application/meta`). A sample is two or three records with rising numbers, the first 1 or 2:
/// the number, the length of the rest (1 byte), the length of the message (that less 1), and
/// the message, in protobuf form.
pub fn phone_records(data: &[u8]) -> Option<usize> {
    let mut pos = 0;
    let mut records = 0;
    let mut number = *data.first()?;
    if !matches!(number, 1 | 2) {
        return None;
    }
    while records < 8 {
        let Some(&[n, rest, len, key]) = data.get(pos..pos + 4) else {
            break;
        };
        // The first field of a message has a low number and one of four forms.
        let field = (1..16).contains(&(key >> 3)) && matches!(key & 7, 0 | 1 | 2 | 5);
        if n != number || !(8..127).contains(&len) || rest != len + 1 || !field {
            break;
        }
        let end = pos + 3 + len as usize;
        if end > data.len() {
            return None;
        }
        pos = end;
        records += 1;
        number += 1;
    }
    (records >= 2).then_some(pos)
}

/// True when DJI protobuf metadata records start at the start of `data`, strictly: a
/// complete first record (its content parses exactly), then another record (which may be cut
/// by the end of `data`) or the end of `data`. DJI writes `djmd` (~50 bytes) and then `dbgi`
/// (~10 KB), so a real run passes; a chance match inside AAC or video bytes almost never does
/// both.
pub fn dji_records_at(data: &[u8]) -> bool {
    match dji_record_field(data, 0) {
        Some(e) => data.len() - e < 16 || dji_record_start(&data[e..]),
        None => false,
    }
}

/// True when a DJI protobuf metadata record starts at the start of `data`. `data` may end
/// inside the record: then what is there must parse as protobuf fields (a cut
/// length-delimited field is followed into its content), with at least 4 complete fields.
pub fn dji_record_start(data: &[u8]) -> bool {
    if dji_record_field(data, 0).is_some() {
        return true;
    }
    let key = data.first().copied().unwrap_or(0);
    if key & 7 != 2 || key >> 3 == 0 || key & 0x80 != 0 {
        return false;
    }
    let Some((len, p)) = varint(data, 1) else {
        return false;
    };
    // The length is 64 bits of input: compare, never add.
    if len < 2 || len <= (data.len() - p) as u64 {
        return false;
    }
    proto_prefix(&data[p..], 3).is_some_and(|n| n >= 4)
}

/// Complete fields in `d` when it is a valid start of a protobuf message: every field well
/// formed, the last one possibly cut by the end of `d`. A cut length-delimited field is
/// followed into its content, `depth` levels deep. `None` when a field is malformed.
fn proto_prefix(d: &[u8], depth: u32) -> Option<u32> {
    let mut pos = 0usize;
    let mut n = 0u32;
    while pos < d.len() {
        if let Some((e, _)) = proto_field(d, pos) {
            pos = e;
            n += 1;
            continue;
        }
        // Cut here, or malformed.
        let (key, q) = match varint(d, pos) {
            Some(x) => x,
            None => return Some(n),
        };
        if key >> 3 == 0 || !matches!(key & 7, 0 | 1 | 2 | 5) {
            return None;
        }
        if key & 7 == 2 && depth > 0 {
            if let Some((_, r)) = varint(d, q) {
                return proto_prefix(&d[r..], depth - 1).map(|m| n + m);
            }
        }
        return Some(n);
    }
    Some(n)
}

/// A made-up sample of a Pixel phone's metadata.
#[cfg(test)]
pub(super) fn phone_sample(seed: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for (number, len) in [(1u8, 90u8), (2, 40), (3, 45)] {
        out.extend([number, len + 1, len, 0x08]);
        out.extend((1..len).map(|i| i.wrapping_mul(37) ^ seed));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_metadata_gives_its_own_length() {
        let sample = phone_sample(7);
        let n = sample.len();
        assert_eq!(phone_records(&sample), Some(n));
        // Whatever follows: a frame, AAC, the next sample.
        for next in [&[0, 1, 0x1b, 0x8e, 2, 1][..], &[0x21, 0x1a, 0x93], &sample] {
            let mut d = sample.clone();
            d.extend_from_slice(next);
            assert_eq!(phone_records(&d), Some(n));
        }
        // One record alone, or one that is cut, is no evidence.
        assert_eq!(phone_records(&sample[..60]), None);
        assert_eq!(phone_records(&sample[..n - 1]), None);
    }

    /// Found by fuzzing (`fuzz/fuzz_targets/codec_units.rs`): a field that claims almost 2^64
    /// bytes overflowed the end position.
    #[test]
    fn a_huge_protobuf_length_is_not_a_crash() {
        let mut d = vec![0x5a];
        d.extend([0xff; 9]);
        d.push(0x01);
        d.extend([0x21, 0xff, 0xff, 0xff]);
        assert!(!dji_record_start(&d));
        assert!(!dji_records_at(&d));
    }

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

    #[test]
    fn boxes_inside_the_media_data() {
        let mut hoov = vec![0, 0, 0x2c, 0x32];
        hoov.extend(b"hoov\0\0\0\x6cmvhd");
        assert_eq!(container_header(&hoov), Some(0x2c32));
        assert_eq!(
            container_header(b"\0\0\x16\xacmoof\0\0\0\x10mfhd\0\0\0\0"),
            Some(0x16ac)
        );
        assert_eq!(
            container_header(b"\0\0\0\x08wide\x01\x2b\xdb\x1fmdat"),
            Some(8)
        );
        assert_eq!(
            container_header(b"\x01\x2b\xdb\x1fmdat\0\0\0\x1f\x06\x05"),
            Some(8)
        );
        assert_eq!(
            container_header(b"\0\0\0\x01mdat\0\0\0\x01\0\0\0\0"),
            Some(16)
        );
        assert_eq!(
            container_header(b"\0\0\x01\0free\0\0\0\0\0\0\0\0"),
            Some(256)
        );
        // A `hoov` without a movie header inside, or an empty `free`, is not a box.
        assert_eq!(container_header(b"\0\0\x2c\x32hoov\0\0\0\x6cmvhx"), None);
        assert_eq!(container_header(b"\0\0\0\x04free\0\0\0\0\0\0\0\0"), None);
    }

    #[test]
    fn dji_protobuf_records() {
        // A djmd-like record: field 3 holding a message (a nested message, a varint, a
        // fixed32 and a packed string).
        let inner = [
            0x0a, 0x04, 0x08, 0x01, 0x10, 0x02, // field 1: { 1: 1, 2: 2 }
            0x18, 0x96, 0x01, // field 3: varint 150
            0x25, 0x00, 0x00, 0x80, 0x3f, // field 4: fixed32 1.0
            0x2a, 0x03, b'a', b'b', b'c', // field 5: "abc"
        ];
        let mut d = vec![0x1a, inner.len() as u8];
        d.extend(inner);
        let djmd = d.len();
        // A dbgi-like record: field 2 holding { 1: 1, 2: fixed32 }.
        d.extend([0x12, 0x07, 0x08, 0x01, 0x15, 0, 0, 0x80, 0x3f]);
        let dbgi = d.len();
        // The next sample: an HEVC frame (length prefix) ends the run.
        d.extend([0x00, 0x02, 0xc0, 0xcd, 0x28, 0x01]);
        assert!(dji_record_start(&d));
        assert_eq!(dji_record_ends(&d, 64), vec![djmd, dbgi]);
        assert!(dji_records_at(&d));
        // One record followed by AAC-like bytes is not a run.
        let mut lone = d[..djmd].to_vec();
        lone.extend([0x21; 32]);
        assert!(dji_record_start(&lone) && !dji_records_at(&lone));
        // AAC frames and NAL length prefixes never start a record.
        for first in [0x00u8, 0x01, 0x20, 0x21, 0x40] {
            assert!(!dji_record_start(&[first, 0x04, 0x08, 0x01, 0x10, 0x02]));
        }
        // A length that runs past the data, or content that is not a message.
        assert!(!dji_record_start(&[0x1a, 0x7f, 0x0a, 0x02]));
        assert!(!dji_record_start(&[0x0a, 0x03, 0x0f, 0xff, 0xff]));
    }
}
