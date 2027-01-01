//! `footagefix-core` repairs broken camera video: MP4 and MOV files whose index (`moov`) is
//! missing or cut short, interrupted Canon `.DAT` recordings, and recordings left on a card
//! image.
//!
//! # Background
//!
//! A camera, phone or drone writes the media (`mdat`) while it records and the index (`moov`,
//! where every frame is) when it stops. If the battery dies or the card errors, the index is
//! missing or incomplete and players cannot open the file. The media itself is usually
//! intact.
//!
//! [`pipeline::fix`] diagnoses a file and tries each repair strategy that applies:
//!
//! - `remux`: the index is there but lists data past the end of the file; it is cut to fit.
//! - `canon_repi` and `builtin_profile`: Canon cameras write a small recovery index into the
//!   media stream itself (`repi` headers, [`repi`]); see [`repair`]. This engine is the crate
//!   `canon-dat`, shared with DATfix, a Canon `.DAT` repair tool.
//! - `generic_scan`: no index at all. [`scan`] finds every frame and audio packet in the
//!   bytes, and a healthy clip from the same camera supplies the codec settings.
//! - `card_carve`: recordings still on a card image ([`carve`]).
//!
//! The best candidate is kept ([`pipeline::score`]).
//!
//! # Entry points
//!
//! - [`inspect::inspect`] summarizes a `.DAT` without a reference.
//! - [`repair::repair`] writes a repaired MP4. It reports progress through a callback so a GUI
//!   can show a progress bar.
//! - [`repair::choose_reference`] picks a compatible reference from a folder.
//! - [`pipeline::fix`] is the general entry point: diagnose any video, try every repair
//!   strategy that applies, keep the best result ([`diagnose::diagnose`] alone explains a file).
//! - [`carve::scan`] finds recordings in a raw card image (0-byte, deleted or missing `.DAT`).
//!
//! Every program calls [`init`] before anything else: it tells the shared engine which app it
//! runs in.
//!
//! The input file is only ever opened for reading.

pub mod bank;
pub mod codec;
pub mod container;
pub mod diagnose;
pub mod ffmpeg;
pub mod moved;
pub mod mp4;
pub mod pipeline;
pub mod playability;
pub mod scan;
pub mod share;

// The Canon engine and the MP4 code, shared with DATfix. Changes to it are made in
// `lelanddutcher/dat-file-repair` (`docs/dev/canon-dat.md` there).
pub use canon_dat::{
    Error, FourCC, Reason, Result, UserMessage, carve, error, fourcc, host, hybrid, inspect,
    layout, mapping, profile, read_at, repair, repi, select, timeline, timing, volume,
};

/// The name, links and ffmpeg lookup the shared engine uses in this app.
pub const HOST: host::Host = host::Host {
    name: "FootageFix",
    slug: "footagefix",
    issues_url: concat!(env!("CARGO_PKG_REPOSITORY"), "/issues"),
    layout_issue_url: concat!(
        env!("CARGO_PKG_REPOSITORY"),
        "/issues/new?template=unreadable-recording.yml"
    ),
    use_anyway: "If you are sure this clip was recorded on the same camera in the same \
         mode, use it anyway: footagefix fix --reference <clip> --use-anyway. FootageFix still \
         checks every frame against the clip, and the score drops if the sound and picture \
         lengths disagree.",
    use_anyway_report: "If you are sure one of these clips was recorded on the same \
         camera in the same mode, use it anyway: footagefix fix --reference <clip> --use-anyway. \
         FootageFix still checks every frame against it. Please also report this (Copy details, \
         then a GitHub issue) so FootageFix can learn this mode.",
    find_ffmpeg: ffmpeg::ffmpeg_path,
};

/// Names this app to the shared engine. Every program, and every test that uses the engine
/// directly, calls it before anything else; without it messages say "DATfix" and temporary
/// files end in `.datfix-partial`. [`diagnose`] and [`pipeline`] call it too. Calling it again
/// does nothing.
///
/// # Panics
///
/// When the engine was already used under another name.
pub fn init() {
    host::set(HOST).expect("footagefix_core::init() must run before the engine is used");
}
