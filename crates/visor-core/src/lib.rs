//! Platform-agnostic types and logic shared by every Visor crate.

pub mod clock;
pub mod config;
pub mod edit;
pub mod layout;
pub mod library;
pub mod media;
pub mod project;
pub mod still;
pub mod time;
pub mod transcript;

pub use clock::MediaClock;
pub use config::{AudioConfig, CaptureTarget, RecordingConfig, Rect};
pub use edit::{EditList, Range, Removed, Speed};
pub use layout::{Layout, Segment};
pub use media::{AudioBuffer, PixelFormat, Plane, PlaneData, VideoFrame};
pub use project::{
    Addition, Blur, CameraOverlay, Chapter, Marker, Part, Project, Take, Track, TrackKind, Tracks,
    VoicePiece, Voiceover,
};
pub use transcript::Transcript;

/// Microseconds. Every timestamp and duration in Visor uses this unit.
pub type Micros = u64;
