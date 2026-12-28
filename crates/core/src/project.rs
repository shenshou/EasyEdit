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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaStreamKind {
    Video,
    Audio,
    Subtitle,
    Data,
    Attachment,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRate {
    pub numerator: u32,
    pub denominator: u32,
}

impl FrameRate {
    pub fn as_f64(self) -> Option<f64> {
        (self.denominator != 0).then_some(self.numerator as f64 / self.denominator as f64)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaStream {
    pub index: Option<u32>,
    pub kind: MediaStreamKind,
    pub codec_name: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<FrameRate>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub channel_layout: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaAsset {
    pub id: Uuid,
    pub path: String,
    pub kind: MediaKind,
    pub duration_ms: Option<u64>,
    pub display_name: String,
    #[serde(default)]
    pub file_size_bytes: Option<u64>,
    #[serde(default)]
    pub container_format: Option<String>,
    #[serde(default)]
    pub bit_rate_bps: Option<u64>,
    #[serde(default)]
    pub streams: Vec<MediaStream>,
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

    /// Returns an existing asset when the same path has already been imported.
    /// Windows paths are compared case-insensitively; other platforms use
    /// their native case-sensitive comparison.
    pub fn find_media_by_path(&self, path: &str) -> Option<&MediaAsset> {
        self.media
            .iter()
            .find(|asset| paths_equal(&asset.path, path))
    }

    /// Adds an asset unless its normalized path is already present.
    /// Returns the existing asset for duplicate imports.
    pub fn add_media(&mut self, asset: MediaAsset) -> &MediaAsset {
        if let Some(index) = self
            .media
            .iter()
            .position(|existing| paths_equal(&existing.path, &asset.path))
        {
            return &self.media[index];
        }
        self.media.push(asset);
        self.media.last().expect("asset was just inserted")
    }
}

#[cfg(windows)]
fn paths_equal(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

#[cfg(not(windows))]
fn paths_equal(left: &str, right: &str) -> bool {
    left == right
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_asset(path: &str) -> MediaAsset {
        MediaAsset {
            id: Uuid::new_v4(),
            path: path.to_owned(),
            kind: MediaKind::Video,
            duration_ms: Some(1_000),
            display_name: "sample.mp4".to_owned(),
            file_size_bytes: Some(128),
            container_format: Some("mp4".to_owned()),
            bit_rate_bps: None,
            streams: Vec::new(),
        }
    }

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

    #[test]
    fn project_does_not_insert_the_same_media_path_twice() {
        let mut project = Project::new("Import test");
        let first_id = project
            .add_media(sample_asset("C:/Media/clip.mp4"))
            .id
            .to_string();
        let duplicate_id = project
            .add_media(sample_asset("C:/Media/clip.mp4"))
            .id
            .to_string();

        assert_eq!(project.media.len(), 1);
        assert_eq!(duplicate_id, first_id);
    }

    #[test]
    fn older_media_asset_documents_default_new_metadata_fields() {
        let json = r#"{ "id":"00000000-0000-0000-0000-000000000001","path":"C:\\Media\\clip.mp4","kind":"video","duration_ms":1000,"display_name":"clip.mp4" }"#;
        let asset: MediaAsset = serde_json::from_str(json).unwrap();
        assert_eq!(asset.file_size_bytes, None);
        assert_eq!(asset.container_format, None);
        assert_eq!(asset.bit_rate_bps, None);
        assert!(asset.streams.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn project_media_path_matching_is_case_insensitive_on_windows() {
        let mut project = Project::new("Import test");
        project.add_media(sample_asset(r"C:\Media\Clip.mp4"));
        assert!(project.find_media_by_path(r"c:\media\clip.MP4").is_some());
    }
}
