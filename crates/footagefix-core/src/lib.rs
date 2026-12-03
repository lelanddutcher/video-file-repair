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
//!   media stream itself (`repi` headers, [`repi`]). This code began as DATfix, a Canon
//!   `.DAT` repair tool; see [`repair`].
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
//! The input file is only ever opened for reading.

pub mod bank;
pub mod carve;
pub mod codec;
pub mod diagnose;
pub mod error;
pub mod ffmpeg;
pub mod fourcc;
pub mod hybrid;
pub mod inspect;
pub mod layout;
pub mod mapping;
pub mod mp4;
pub mod pipeline;
pub mod playability;
pub mod profile;
pub mod read_at;
pub mod repair;
pub mod repi;
pub mod scan;
pub mod select;
pub mod timeline;
pub mod timing;
pub mod volume;

pub use error::{Error, Reason, Result, UserMessage};
pub use fourcc::FourCC;
