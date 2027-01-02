//! MP4 (ISO base media file format) reading and writing from the shared engine (`canon-dat`),
//! plus the index remux and one index for fragmented files.

pub use canon_dat::mp4::*;

pub mod flatten;
pub mod mend;
pub mod remux;
