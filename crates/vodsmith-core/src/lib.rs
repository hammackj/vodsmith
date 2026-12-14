//! Timeline model, edit commands, undo journal and project I/O.
//!
//! The project model is the single source of truth and is engine-agnostic:
//! this crate must not depend on GStreamer, egui, axum or tokio.
//!
//! All changes to a [`model::Project`] go through [`edit::EditCommand`].

mod atomic;
pub mod captions;
pub mod censor;
pub mod colour;
pub mod diff;
pub mod ducking;
pub mod edit;
pub mod effect;
pub mod gain;
pub mod gpu;
pub mod io;
pub mod journal;
pub mod lock;
pub mod model;
pub mod outputs;
pub mod overlay;
pub mod query;
pub mod roughcut;
pub mod series;
pub mod session;
pub mod shortvideo;
pub mod textblock;
pub mod thumblayout;
pub mod time;
pub mod trimends;
pub mod zoom;

#[cfg(any(test, feature = "testutil"))]
pub mod testutil;
