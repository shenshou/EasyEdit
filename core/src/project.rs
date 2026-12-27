use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type ProjectId = Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    Audio,
    Image,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaAsset {
    pub id: Uuid,
    pub path: String,
    pub kind: MediaKind,
    pub duration_ms: Option<u64>,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Clip {
    pub id: Uuid,
    pub media_id: Uuid,
    pub source_in_ms: u64,
    pub source_out_ms: u64,
    pub timeline_start_ms: u64,
}

impl Clip {
    pub fn duration_ms(&self) -> Option<u64> {
        self.source_out_ms.checked_sub(self.source_in_ms)
    }

    pub fn is_valid(&self) -> bool {
        self.source_out_ms > self.source_in_ms
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    pub id: Uuid,
    pub name: String,
    pub kind: TrackKind,
    pub enabled: bool,
    pub clips: Vec<Clip>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub schema_version: u32,
    pub id: ProjectId,
    pub name: String,
    pub media: Vec<MediaAsset>,
    pub tracks: Vec<Track>,
}

impl Project {
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    pub fn new(name: impl Into<String>) -> Self {
        Self {
            schema_version: Self::CURRENT_SCHEMA_VERSION,
            id: Uuid::new_v4(),
            name: name.into(),
            media: Vec::new(),
            tracks: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_duration_rejects_inverted_ranges() {
        let clip = Clip {
            id: Uuid::new_v4(),
            media_id: Uuid::new_v4(),
            source_in_ms: 900,
            source_out_ms: 100,
            timeline_start_ms: 0,
        };
        assert_eq!(clip.duration_ms(), None);
        assert!(!clip.is_valid());
    }

    #[test]
    fn new_project_uses_current_schema() {
        let project = Project::new("Untitled");
        assert_eq!(project.schema_version, Project::CURRENT_SCHEMA_VERSION);
        assert_eq!(project.name, "Untitled");
    }
}
