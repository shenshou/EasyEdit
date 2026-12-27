//! Domain model shared by the editor's UI, timeline, playlist and export layers.

pub mod project;

pub use project::{Clip, MediaAsset, MediaKind, Project, ProjectId, Track, TrackKind};
