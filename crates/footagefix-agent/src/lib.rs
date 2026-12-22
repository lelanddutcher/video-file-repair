//! Agent mode: an AI agent repairs a folder of videos and never sees a name, a path, a date, a
//! picture, a sound or a byte of them.
//!
//! The design and the threat model are in `docs/design/agent-privacy.md`. In short:
//!
//! - [`wire`] is the only way to build an answer. Its leaves are listed words, rounded whole
//!   numbers, yes/no and random ids. There is no leaf for text made at run time.
//! - [`precision`] rounds the numbers, coarser at [`Level::Strict`].
//! - [`facts`] turns the engine's diagnosis into such an answer.

pub mod facts;
pub mod precision;
pub mod schema;
pub mod vocab;
pub mod wire;

pub use precision::Level;
