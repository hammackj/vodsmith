//! Thumbnails: the media panel's first frames, the candidate frames of an
//! episode, the series layout rendered natively or as a layered Krita
//! document, and the Krita template route.
//!
//! The modules were top-level (`thumbs`, `thumbnail`, `thumbrender`,
//! `thumbkra`, `thumbmake`, `thumbepisode`); `lib.rs` keeps those paths as
//! re-exports.

pub mod candidates;
pub mod episode;
pub mod first_frame;
pub mod kra;
pub mod make;
pub mod render;
