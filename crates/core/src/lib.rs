//! Domain model shared by the editor's UI, timeline, playlist and export layers.

pub mod project;

pub use project::{
    Clip, FrameRate, MediaAsset, MediaKind, MediaStream, MediaStreamKind, Project, ProjectId,
    Track, TrackKind,
};
