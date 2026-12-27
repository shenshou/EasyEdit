//! FFmpeg command-line integration boundary.
//! The first milestone uses a colocated ffprobe executable; decoding and export are separate follow-ups.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("ffprobe executable was not found at {0}")]
    MissingExecutable(PathBuf),
    #[error("failed to start ffprobe: {0}")]
    Start(#[from] std::io::Error),
    #[error("ffprobe returned an error: {0}")]
    Failed(String),
    #[error("could not parse ffprobe output: {0}")]
    InvalidOutput(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeResult {
    #[serde(default)]
    pub streams: Vec<ProbeStream>,
    pub format: Option<ProbeFormat>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeStream {
    pub codec_type: Option<String>,
    pub codec_name: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub r_frame_rate: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeFormat {
    pub format_name: Option<String>,
    pub duration: Option<String>,
}

/// Runs the bundled FFprobe executable against a media file and parses its JSON response.
pub fn probe(ffprobe_path: &Path, media_path: &Path) -> Result<ProbeResult, ProbeError> {
    if !ffprobe_path.is_file() {
        return Err(ProbeError::MissingExecutable(ffprobe_path.to_path_buf()));
    }

    let output = Command::new(ffprobe_path)
        .args([
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-show_entries",
            "format=format_name,duration:stream=codec_type,codec_name,width,height,r_frame_rate",
            "-of",
            "json",
        ])
        .arg(media_path)
        .output()?;

    if !output.status.success() {
        return Err(ProbeError::Failed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }

    Ok(serde_json::from_slice(&output.stdout)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_video_stream_and_format_metadata() {
        let json = r#"{
            "streams": [{
                "codec_type": "video",
                "codec_name": "h264",
                "width": 1920,
                "height": 1080,
                "r_frame_rate": "30000/1001"
            }],
            "format": {
                "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
                "duration": "12.500000"
            }
        }"#;

        let result: ProbeResult = serde_json::from_str(json).unwrap();
        assert_eq!(result.streams.len(), 1);
        assert_eq!(result.streams[0].codec_name.as_deref(), Some("h264"));
        assert_eq!(result.streams[0].width, Some(1920));
        assert_eq!(
            result
                .format
                .as_ref()
                .and_then(|format| format.duration.as_deref()),
            Some("12.500000")
        );
    }

    #[test]
    fn parses_empty_probe_response_without_streams() {
        let result: ProbeResult = serde_json::from_str(r#"{"format": null}"#).unwrap();
        assert!(result.streams.is_empty());
        assert!(result.format.is_none());
    }
}
