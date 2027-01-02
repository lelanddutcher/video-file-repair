//! Streams whose description is lost.
//!
//! Matroska and AVI describe their streams once, at the start of the file: codec, decoder settings,
//! frame rate, sound format. When the start is gone, the packets behind it still say which stream
//! they belong to, and nothing more. A healthy file from the same program has the same description
//! ([`super::Job::clip`]). Without one, much can be read from the packets themselves: most codecs
//! repeat what a decoder needs, and the time from one packet to the next gives a sample rate.
//!
//! What cannot be read from them: the settings of H.264 and HEVC that are stored only in the
//! description, and Vorbis sound. Nothing here guesses at those.

use crate::codec::av1;
use crate::mp4::atom::Atom;
use crate::mp4::synth;
use crate::pipeline::settings::inband_video_in;

use super::audio;
use super::codecs;
use super::intra::Intra;
use super::video;

/// A picture codec by its Matroska id and by its AVI code, with the settings a description would hold.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Picture {
    pub id: &'static str,
    pub fourcc: [u8; 4],
    pub private: Vec<u8>,
}

/// What the picture `b` is, when it holds all that a decoder needs. `b` is one whole packet.
pub(super) fn picture(b: &[u8]) -> Option<Picture> {
    let is = |id, fourcc: &[u8; 4]| {
        Some(Picture {
            id,
            fourcc: *fourcc,
            private: Vec::new(),
        })
    };
    if codecs::jpeg_head(b).is_some() {
        return is("V_MJPEG", b"MJPG");
    }
    if b.starts_with(&[0, 0, 1]) || b.starts_with(&[0, 0, 0, 1]) {
        return start_codes(b);
    }
    if let Some(p) = lengths_fit(b).then(|| units(b)).flatten() {
        return Some(p);
    }
    if has_av1_header(b) {
        return is("V_AV1", b"AV01");
    }
    let size = |s: (u32, u32)| (16..=16_384).contains(&s.0) && (16..=16_384).contains(&s.1);
    if codecs::vp9_head(b).is_some_and(|h| h.key && size(h.size)) {
        return is("V_VP9", b"VP90");
    }
    if codecs::vp8_head(b).flatten().is_some_and(size) {
        return is("V_VP8", b"VP80");
    }
    if let Some(i) = Intra::read(b) {
        return match i.codec {
            super::intra::Codec::ProRes => is("V_PRORES", b"apcn"),
            super::intra::Codec::Dv { .. } => is("", b"dvsd"),
            _ => is("", b"AVdn"),
        };
    }
    // Matroska takes the size and the name off ProRes pictures.
    let mut named = (b.len() as u32 + 8).to_be_bytes().to_vec();
    named.extend_from_slice(b"icpf");
    named.extend_from_slice(&b[..b.len().min(super::intra::HEAD)]);
    let i = Intra::read(&named)?;
    (i.in_order(&named) && b.len() > 1000 && size((i.width, i.height)))
        .then(|| is("V_PRORES", b"apcn"))?
}

/// The codec and the settings of a picture in units with lengths, when it has the settings.
fn units(b: &[u8]) -> Option<Picture> {
    let v = inband_video_in(b)?;
    let config = if v.hevc {
        let rbsp = crate::codec::bits::unescape(&v.sps[0][2..]);
        let (c, d, e) = (v.chroma, v.bit_depth, v.bit_depth_chroma);
        synth::hvcc(&v.vps, &v.sps, &v.pps, &rbsp, c, d, e)
    } else {
        synth::avcc(&v.sps, &v.pps)
    };
    let private = config.as_ref().and_then(Atom::payload)?.to_vec();
    let (id, fourcc) = if v.hevc {
        ("V_MPEGH/ISO/HEVC", *b"HEVC")
    } else {
        ("V_MPEG4/ISO/AVC", *b"H264")
    };
    Some(Picture {
        id,
        fourcc,
        private,
    })
}

/// The codec of a stream with start codes, when its settings are in `b`.
fn start_codes(b: &[u8]) -> Option<Picture> {
    let d = |codec, sample| codecs::Described {
        codec,
        private: &[],
        size: (0, 0),
        rate: 0,
        channels: 0,
        bits: 0,
        sample,
    };
    [
        ("V_MPEG2", b"MPG2"),
        ("V_MPEG4/ISO/ASP", b"FMP4"),
        ("V_MPEGH/ISO/HEVC", b"HEVC"),
        ("V_MPEG4/ISO/AVC", b"H264"),
    ]
    .into_iter()
    .find(|(id, _)| {
        let first = match *id {
            "V_MPEG2" => unit(b, |h| h == 0xb3),
            "V_MPEG4/ISO/ASP" => unit(b, |h| (0x20..=0x2f).contains(&h)),
            "V_MPEGH/ISO/HEVC" => unit(b, |h| h == 0x42),
            _ => unit(b, |h| h & 0x9f == 7 && h & 0x60 != 0),
        };
        first
            && codecs::matroska_video(&d(id, b)).is_some_and(|v| {
                let f = v.facts();
                (16..=16_384).contains(&f.width) && (16..=16_384).contains(&f.height)
            })
    })
    .map(|(id, fourcc)| Picture {
        id,
        fourcc: *fourcc,
        private: Vec::new(),
    })
}

/// Whether a unit behind a start code begins with such a byte.
fn unit(b: &[u8], is: impl Fn(u8) -> bool) -> bool {
    memchr::memmem::find_iter(b, &[0, 0, 1]).any(|i| b.get(i + 3).is_some_and(|&h| is(h)))
}

fn has_av1_header(b: &[u8]) -> bool {
    let mut at = 0;
    while let Some(h) = b.get(at..).and_then(av1::obu_header) {
        let from = at + h.header_len;
        let Some(to) = from.checked_add(h.payload_len as usize) else {
            return false;
        };
        match h.obu_type {
            2 if at == 0 && h.payload_len == 0 => {}
            av1::OBU_SEQUENCE_HEADER => {
                return b.get(from..to).is_some_and(|p| {
                    av1::parse_sequence_header(p).is_ok_and(|s| s.max_width >= 16)
                });
            }
            _ => return false,
        }
        at = to;
    }
    false
}

/// Whether `b` is a row of units with 4-byte lengths that end exactly at its end, as H.264 and HEVC are
/// stored. Says nothing about the settings.
pub(super) fn lengths_fit(b: &[u8]) -> bool {
    b.len() > 6 && b[4] & 0x80 == 0 && codecs::restart(b, 4).1
}

/// Whether a picture of a healthy file's stream can be `b`: pictures of H.264 and HEVC are in the
/// same form, and pictures that describe themselves are of the same codec.
pub(super) fn same_kind(b: &[u8], id: &str, private: &[u8]) -> bool {
    match id {
        "V_MPEG4/ISO/AVC" | "V_MPEGH/ISO/HEVC" if !private.is_empty() && private[0] <= 1 => {
            let hevc = id == "V_MPEGH/ISO/HEVC";
            lengths_fit(b) && reads_as(b, hevc)
        }
        // The pictures of some streams show only their form; the settings are in the description.
        "V_MPEG4/ISO/ASP" => unit(b, |h| h == 0xb6),
        "V_MPEG4/ISO/AVC" | "V_MPEGH/ISO/HEVC" | "V_MPEG2" => unit(b, |_| true),
        "V_MS/VFW/FOURCC" => !b.is_empty(),
        _ => picture(b).is_some_and(|p| p.id == id),
    }
}

/// Whether every unit of a picture has a legal header of the codec.
fn reads_as(b: &[u8], hevc: bool) -> bool {
    let mut at = 0;
    while let Some(h) = b.get(at..at + 6) {
        let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        let ok = if hevc {
            h[4] & 0x81 == 0 && h[5] & 7 != 0 && h[5] >> 3 == 0
        } else {
            matches!(h[4] & 31, 1..=20) && h[4] & 0x80 == 0
        };
        if !ok {
            return false;
        }
        at += 4 + n;
    }
    true
}

/// "H.264" or "HEVC" for a stream in their form whose settings are gone.
pub(super) fn unit_codec(b: &[u8]) -> Option<video::Codec> {
    if !lengths_fit(b) {
        return None;
    }
    // Legal HEVC headers are rarer, so they say more.
    if reads_as(b, true) {
        Some(video::Codec::Hevc)
    } else if reads_as(b, false) {
        Some(video::Codec::Avc)
    } else {
        None
    }
}

/// A sound format as a description would give it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sound {
    pub id: &'static str,
    pub private: Vec<u8>,
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
}

/// A track that nothing tells the format of.
pub(super) const UNNAMED: &str = "track whose format was named only at the lost start";

/// Fewer frames than this do not prove a format.
const ENOUGH: usize = 8;

/// What the sound is, from a row of its frames and the usual time from one to the next in seconds.
pub(super) fn sound(frames: &[&[u8]], step: f64) -> Option<Sound> {
    use audio::Codec::*;
    if frames.len() < ENOUGH || frames.iter().any(|f| f.is_empty()) {
        return None;
    }
    let nearly_all = |ok: &dyn Fn(&[u8]) -> bool| {
        frames.iter().filter(|f| ok(f)).count() * 10 >= frames.len() * 9
    };
    let plain = |id, rate, channels| Sound {
        id,
        private: Vec::new(),
        rate,
        channels,
        bits: 0,
    };
    // Frames that name their format.
    for (codec, id) in [(Ac3, "A_AC3"), (Eac3, "A_EAC3"), (Mpeg(0), "A_MPEG/L3")] {
        if nearly_all(&|f| audio::frame(codec, f).is_some_and(|h| h.0 == f.len())) {
            let f = frames.iter().find_map(|f| audio::frame(codec, f))?.1;
            return Some(plain(id, f.rate, f.channels));
        }
    }
    if nearly_all(&|f| codecs::flac_samples(f).is_some()) {
        return frames.iter().find_map(|f| flac(f));
    }
    // Opus: the first byte says how long a frame lasts and how it is coded.
    let near = |a: f64| (step / a - 1.0).abs() < 0.02;
    let first = frames[frames.len() / 2][0];
    if nearly_all(&|f| {
        f[0] & 4 == first & 4 && codecs::opus_samples(f).is_some_and(|n| near(n as f64 / 48_000.0))
    }) {
        let channels = 1 + (first >> 2 & 1);
        let mut p = b"OpusHead\x01".to_vec();
        p.push(channels);
        // What encoders say of their start; it was at the lost start.
        p.extend_from_slice(&312u16.to_le_bytes());
        p.extend_from_slice(&48_000u32.to_le_bytes());
        p.extend_from_slice(&[0, 0, 0]);
        return Some(Sound {
            private: p,
            ..plain("A_OPUS", 48_000, channels as u16)
        });
    }
    // AAC: a frame starts with its channels (one or a pair) and ends with a mark of three ones, then
    // zeros to the end of the byte. It holds 1024 samples.
    // Sound with more than two channels starts with a single one too, and needs more bytes.
    const MOST_OF_ONE: usize = 400;
    let small = frames.iter().map(|f| f.len()).sum::<usize>() <= MOST_OF_ONE * frames.len();
    let one = |f: &[u8]| f[0] >> 5 == 0 && small;
    let pair = |f: &[u8]| f[0] >> 5 == 1;
    if nearly_all(&|f| f.len() > 5 && ends_as_aac(f)) {
        let channels = if nearly_all(&pair) {
            2
        } else if nearly_all(&one) {
            1
        } else {
            0
        };
        let rate = [
            48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 96_000, 88_200,
        ]
        .into_iter()
        .find(|&r| near(1024.0 / r as f64));
        if let (Some(rate), 1..) = (rate, channels) {
            return Some(plain("A_AAC", rate, channels));
        }
    }
    // Uncompressed: the same number of bytes in the same time.
    let bytes = frames.iter().map(|f| f.len()).sum::<usize>() as f64 / frames.len() as f64;
    let all: Vec<u8> = frames
        .iter()
        .take(64)
        .flat_map(|f| f.iter().copied())
        .collect();
    pcm(bytes / step, &all).map(|(rate, channels, bits)| Sound {
        bits,
        ..plain("A_PCM/INT/LIT", rate, channels)
    })
}

/// Whether the last bits of a frame are the mark of the end: three ones, then zeros to the end of the byte.
fn ends_as_aac(f: &[u8]) -> bool {
    let last = f.iter().rev().find(|&&b| b != 0);
    last.is_some_and(|&b| (b >> b.trailing_zeros()) & 7 == 7 || b.trailing_zeros() > 5)
}

/// Whether `f` can be a frame of AAC. A frame can also start with data or a filler.
pub(crate) fn may_be_aac(f: &[u8]) -> bool {
    f.first().is_some_and(|b| matches!(b >> 5, 0 | 1 | 4 | 6)) && ends_as_aac(f)
}

/// Sample rate, channels and bits of uncompressed sound with so many bytes in a second.
pub(super) fn pcm(per_second: f64, sample: &[u8]) -> Option<(u32, u16, u16)> {
    let (mono, silent) = (one_channel(sample), sample.iter().all(|&b| b == 0));
    let formats = [
        (48_000, 2, 16),
        (44_100, 2, 16),
        (48_000, 1, 16),
        (44_100, 1, 16),
        (48_000, 2, 24),
        (32_000, 2, 16),
        (32_000, 1, 16),
        (22_050, 1, 16),
        (16_000, 1, 16),
        (11_025, 1, 16),
        (8_000, 1, 16),
    ];
    // Silence does not show its channels; each of these rates has one reading.
    (formats.into_iter()).find(|&(rate, channels, bits)| {
        let n = (rate * channels as u32 * bits as u32 / 8) as f64;
        (per_second / n - 1.0).abs() < 0.01
            && (bits != 16 || silent || mono == (channels == 1) && plain_sound(sample))
    })
}

/// Whether `b` can be uncompressed 16-bit sound. Read as such, packed sound and sound with larger samples
/// is loud noise: each value is far from the ones before it. In sound with 8-bit samples the lower byte is
/// a sample too, close to the ones before it; in loud 16-bit sound it is anything.
pub(super) fn plain_sound(b: &[u8]) -> bool {
    let s: Vec<i32> = b
        .chunks_exact(2)
        .take(200_000)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();
    let mean = |v: &mut dyn Iterator<Item = i32>| {
        let (sum, n) = v.fold((0f64, 0f64), |(a, n), x| (a + x.abs() as f64, n + 1.0));
        sum / n.max(1.0)
    };
    let loud = mean(&mut s.iter().copied());
    let apart = |lag: usize| mean(&mut s.iter().zip(s.iter().skip(lag)).map(|(a, b)| a - b));
    let low = |lag: usize| {
        let pairs = s.iter().zip(s.iter().skip(lag));
        // Around the circle, where the bytes of noise are 64 apart.
        mean(&mut pairs.map(|(a, b)| (a - b) as u8 as i8 as i32))
    };
    // A few samples prove nothing.
    s.len() >= 1000
        && loud < 24_000.0
        && (loud < 4000.0 || apart(1).min(apart(2)) < 1.1 * loud && low(1).min(low(2)) > 32.0)
}

/// Whether 16-bit sound has one channel: then each sample is closer to the next than to the one after
/// it. With two channels mixed, every second one belongs together.
pub(super) fn one_channel(b: &[u8]) -> bool {
    let s: Vec<i32> = b
        .chunks_exact(2)
        .take(200_000)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();
    if s.len() < 1000 {
        return false;
    }
    let far = |from: usize, step: usize, lag: usize| {
        let d = s[from..]
            .iter()
            .step_by(step)
            .zip(s[from + lag..].iter().step_by(step));
        let (sum, n) = d.fold((0f64, 0f64), |(a, n), (x, y)| {
            (a + (x - y).abs() as f64, n + 1.0)
        });
        sum / n.max(1.0)
    };
    let (even, odd, two) = (far(0, 2, 1), far(1, 2, 1), far(0, 1, 2));
    odd < 0.95 * two && even < 0.95 * two && (even - odd).abs() <= 0.1 * odd.max(even)
}

/// The description of a FLAC stream from the header of one frame.
fn flac(b: &[u8]) -> Option<Sound> {
    let samples = codecs::flac_samples(b)?;
    let rate = match b[2] & 15 {
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        _ => return None,
    };
    let channels = match b[3] >> 4 {
        n @ 0..=7 => n as u16 + 1,
        8..=10 => 2,
        _ => return None,
    };
    let bits = match (b[3] >> 1) & 7 {
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return None,
    };
    let mut p = b"fLaC\x80\0\0\x22".to_vec();
    // The shortest and longest block, and the size of frames (not known).
    p.extend_from_slice(&(samples as u16).to_be_bytes());
    p.extend_from_slice(&(samples as u16).to_be_bytes());
    p.extend_from_slice(&[0; 6]);
    let v: u32 = rate << 12 | (channels as u32 - 1) << 9 | (bits as u32 - 1) << 4;
    p.extend_from_slice(&v.to_be_bytes());
    p.resize(8 + 34, 0);
    Some(Sound {
        id: "A_FLAC",
        private: p,
        rate,
        channels,
        bits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_channel_or_two() {
        let wave = |i: usize, f: f64| ((i as f64 * f).sin() * 9000.0) as i16;
        let bytes = |v: Vec<i16>| v.into_iter().flat_map(i16::to_le_bytes).collect::<Vec<_>>();
        let mono = bytes((0..20_000).map(|i| wave(i, 0.05)).collect());
        let stereo = bytes(
            (0..20_000)
                .flat_map(|i| [wave(i, 0.05), wave(i, 0.083)])
                .collect(),
        );
        let twice = bytes((0..20_000).flat_map(|i| [wave(i, 0.05); 2]).collect());
        assert!(one_channel(&mono));
        assert!(!one_channel(&stereo));
        assert!(!one_channel(&twice));
        assert_eq!(pcm(96_000.0, &mono), Some((48_000, 1, 16)));
        assert_eq!(pcm(192_000.0, &stereo), Some((48_000, 2, 16)));
        assert_eq!(pcm(150_000.0, &stereo), None);
    }

    #[test]
    fn silence_and_small_differences() {
        let silence = vec![0u8; 20_000];
        assert_eq!(pcm(96_000.0, &silence), Some((48_000, 1, 16)));
        assert_eq!(pcm(192_000.0, &silence), Some((48_000, 2, 16)));
        // 24-bit sound read as 16-bit is noise.
        let wave = |i: usize| ((i as f64 * 0.05).sin() * 2e6) as i32;
        let deep: Vec<u8> = (0..20_000)
            .flat_map(|i| wave(i).to_le_bytes()[..3].to_vec())
            .collect();
        assert!(!plain_sound(&deep));
        // 5.1 AAC starts with its middle channel alone, as sound with one channel does.
        let frame = |n: usize| {
            let mut f = vec![0x5a; n];
            (f[0], f[n - 1]) = (0x01, 0x0e);
            f
        };
        let sound_of = |n: usize| {
            let frames = vec![frame(n); 20];
            let row: Vec<&[u8]> = frames.iter().map(|f| &f[..]).collect();
            sound(&row, 1024.0 / 48_000.0)
        };
        assert_eq!(
            sound_of(200).map(|s| (s.id, s.channels)),
            Some(("A_AAC", 1))
        );
        assert_eq!(sound_of(900), None);
    }

    #[test]
    fn a_healthy_file_of_another_codec_does_not_fit() {
        assert!(!same_kind(&[], "V_VP9", &[]));
        assert!(!same_kind(&[0x5a; 900], "V_AV1", &[]));
        // An MPEG-4 picture shows its form; its settings are in the description.
        assert!(same_kind(
            &[0, 0, 1, 0xb6, 0x10, 0x20],
            "V_MPEG4/ISO/ASP",
            &[]
        ));
        assert!(!same_kind(&[0x5a; 900], "V_MPEG4/ISO/ASP", &[]));
    }

    #[test]
    fn noise_is_no_stream() {
        let mut x = 88_172_645_463_325_252u64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect()
        };
        for _ in 0..3000 {
            let b = noise(900);
            assert_eq!(picture(&b), None);
            assert!(!lengths_fit(&b));
        }
        let packets: Vec<Vec<u8>> = (0..50).map(|i| noise(300 + i)).collect();
        let row: Vec<&[u8]> = packets.iter().map(|p| &p[..]).collect();
        assert_eq!(sound(&row, 0.0213), None);
        assert_eq!(sound(&row, 0.02), None);
    }
}
