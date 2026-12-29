//! Turns what's said in a recording into text, offline.
//!
//! [`models`] has the speech models: files downloaded once, when the user
//! asks to, and the only thing Visor gets from the internet besides its
//! updates. [`Speech`] hears words in sound, and [`transcribe`] goes over a
//! project with it. A crate of its own because whisper.cpp takes `cmake`
//! and a while to build.

mod engine;
mod lines;
pub mod models;
mod packs;
mod transcribe;

pub use engine::{Language, Speech, languages};
pub use lines::Said;
pub use models::Model;
pub use transcribe::{Heard, transcribe};
