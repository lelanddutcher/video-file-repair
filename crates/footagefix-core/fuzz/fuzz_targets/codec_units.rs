//! The small parsers the scanner and the diagnosis call on single frames and records. The first
//! byte picks the parser, so the fuzzer reaches each one directly.
#![no_main]

use footagefix_core::codec::{av1, avc, bits, hevc};
use footagefix_core::diagnose::{self, device};
use footagefix_core::fourcc::FourCC;
use footagefix_core::pipeline::settings;
use footagefix_core::scan::{aac, audio, avc_check, entry, meta};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    limits::start();
    let Some((&mode, d)) = data.split_first() else {
        return;
    };
    // Two parts for parsers that need settings and data.
    let cut = d.first().map_or(0, |&n| (n as usize).min(d.len()));
    let (a, b) = d.split_at(cut);
    limits::bounded(data.len(), || match mode % 12 {
        0 => {
            let _ = av1::leb128(d);
            if let Some(h) = av1::obu_header(d) {
                let _ = h.header_len.checked_add(h.payload_len as usize);
            }
            let _ = av1::config_sequence_header(d);
            let _ = av1::trailing_ok(d, d.len());
        }
        1 => {
            if let Ok(seq) = av1::parse_sequence_header(a) {
                let _ = av1::parse_frame_start(b, &seq, av1::OBU_FRAME);
                let _ = av1::parse_frame_start(b, &seq, av1::OBU_FRAME_HEADER);
            }
        }
        2 => {
            let _ = aac::asc_from_esds(d);
            if let Some(cfg) = aac::parse_asc(a) {
                let _ = (cfg.channels(), cfg.max_frame_bytes());
                let _ = aac::check_start(b, &cfg);
            }
        }
        3 => {
            for eac3 in [false, true] {
                let cfg = audio::Ac3Config::from_box(eac3, Some(a));
                let _ = audio::ac3_header(b, &cfg);
            }
            let _ = audio::ac3_crc_ok(d);
        }
        4 => {
            let cfg = audio::OpusConfig::from_dops(Some(a));
            let _ = audio::opus_start(b, &cfg, a);
        }
        5 => {
            let _ = (
                meta::tmcd_run(d),
                meta::counters_at(d),
                meta::gpmf_item_len(d),
                meta::gpmd_start(d),
            );
            let _ = (
                meta::fdsc_record(d),
                meta::repi_header(d),
                meta::container_header(d),
                meta::mebx_ok(d),
            );
            let _ = (
                meta::proto_message(d),
                meta::dji_records_at(d),
                meta::dji_record_start(d),
            );
            for end in meta::dji_record_ends(d, 64) {
                assert!(end <= d.len());
            }
        }
        6 => {
            for n in [1, 2, 3, 4, 6, 8, 12] {
                let _ = meta::pcm_like(d, n);
            }
        }
        7 => {
            let (x, y) = (bits::unescape(a), bits::unescape(b));
            let sps: Vec<_> = avc_check::parse_sps(&x).into_iter().collect();
            let pps: Vec<_> = avc_check::parse_pps(&y).into_iter().collect();
            if let Some((_, slice)) = b.split_first() {
                if !b.is_empty() {
                    let _ = avc_check::parse_slice(b, slice, &sps, &pps);
                }
            }
        }
        8 => {
            let _ = (
                avc::parse_sps(d),
                avc::parse_pps(d),
                hevc::parse_sps(d),
                hevc::parse_pps(d),
            );
        }
        9 => {
            let _ = device::ftyp_brands(d);
            let _ = device::ftyp_signature(d);
            let _ = device::identify(a, b, d);
        }
        10 => {
            if let Some((at, _)) = diagnose::find_frames(d) {
                assert!(at <= d.len());
            }
            let _ = settings::inband_video_in(d);
        }
        _ => {
            let kind = entry::entry_type(d).unwrap_or(FourCC::new(b"avc1"));
            let _ = entry::pcm_frame_bytes(d, kind);
        }
    });
});
