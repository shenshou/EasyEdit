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

pub fn probe(ffprobe_path: &Path, media_path: &Path) -> Result<ProbeResult, ProbeError> {
    if !ffprobe_path.is_file() {
        return Err(ProbeError::MissingExecutable(ffprobe_path.to_path_buf()));
    }

    let output = Command::new(ffprobe_path)
        .args([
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
