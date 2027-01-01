//! FFmpeg/FFprobe integration and media-file import metadata extraction.
//! This crate owns process invocation and media-device ownership; decoding and rendering
//! are introduced in subsequent playback stages.

#[cfg(target_os = "windows")]
mod windows_gpu;

#[cfg(target_os = "windows")]
mod windows_worker;

#[cfg(all(target_os = "windows", feature = "ffmpeg-native"))]
mod windows_ffmpeg;

#[cfg(all(target_os = "windows", feature = "ffmpeg-native"))]
mod windows_decoder;

#[cfg(all(target_os = "windows", feature = "ffmpeg-native"))]
mod windows_video_processor;

#[cfg(target_os = "windows")]
pub use windows_gpu::{D3D11ContextGuard, MediaGpuDevice};

#[cfg(target_os = "windows")]
pub use windows_worker::{MarshaledVisual, MediaWorker, MediaWorkerEvent, MediaWorkerHandle};

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use easyedit_core::{FrameRate, MediaAsset, MediaKind, MediaStream, MediaStreamKind};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("ffprobe executable was not found at {0}")]
    MissingExecutable(PathBuf),
    #[error("media file does not exist or is not a regular file: {0}")]
    MediaNotFile(PathBuf),
    #[error("failed to start ffprobe: {0}")]
    Start(#[from] io::Error),
    #[error("ffprobe returned an error: {0}")]
    Failed(String),
    #[error("ffprobe process failed: {0}")]
    Process(io::Error),
    #[error("ffprobe exceeded the {0:?} probe timeout")]
    TimedOut(Duration),
    #[error("media probing was cancelled")]
    Cancelled,
    #[error("could not read ffprobe output: {0}")]
    ReadOutput(io::Error),
    #[error("an ffprobe output reader thread panicked")]
    OutputReaderPanicked,
    #[error("could not parse ffprobe output: {0}")]
    InvalidOutput(#[from] serde_json::Error),
    #[error("could not resolve media path {path}: {source}")]
    ResolvePath {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not read media file metadata for {path}: {source}")]
    FileMetadata {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// A cloneable cancellation handle that can be shared with a UI task.
#[derive(Debug, Clone, Default)]
pub struct ProbeCancellation {
    cancelled: Arc<AtomicBool>,
}

impl ProbeCancellation {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone)]
pub struct ProbeOptions {
    pub timeout: Duration,
    pub poll_interval: Duration,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            poll_interval: Duration::from_millis(25),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeResult {
    #[serde(default)]
    pub streams: Vec<ProbeStream>,
    pub format: Option<ProbeFormat>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeStream {
    pub index: Option<u32>,
    pub codec_type: Option<String>,
    pub codec_name: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub avg_frame_rate: Option<String>,
    pub r_frame_rate: Option<String>,
    pub sample_rate: Option<String>,
    pub channels: Option<u16>,
    pub channel_layout: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeFormat {
    pub format_name: Option<String>,
    pub duration: Option<String>,
    pub bit_rate: Option<String>,
}

/// Runs FFprobe with a 30-second default timeout and no cancellation request.
pub fn probe(ffprobe_path: &Path, media_path: &Path) -> Result<ProbeResult, ProbeError> {
    probe_with_options(
        ffprobe_path,
        media_path,
        &ProbeOptions::default(),
        &ProbeCancellation::default(),
    )
}

/// Runs FFprobe with a bounded execution time and cooperative cancellation.
pub fn probe_with_options(
    ffprobe_path: &Path,
    media_path: &Path,
    options: &ProbeOptions,
    cancellation: &ProbeCancellation,
) -> Result<ProbeResult, ProbeError> {
    if !ffprobe_path.is_file() {
        return Err(ProbeError::MissingExecutable(ffprobe_path.to_path_buf()));
    }
    if !media_path.is_file() {
        return Err(ProbeError::MediaNotFile(media_path.to_path_buf()));
    }

    if cancellation.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }

    let mut child = Command::new(ffprobe_path)
        .args([
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-show_entries",
            "format=format_name,duration,bit_rate:stream=index,codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate,sample_rate,channels,channel_layout",
            "-of",
            "json",
        ])
        .arg(media_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let stdout = child.stdout.take().expect("stdout was configured as piped");
    let stderr = child.stderr.take().expect("stderr was configured as piped");
    let stdout_reader = thread::spawn(move || read_all(stdout));
    let stderr_reader = thread::spawn(move || read_all(stderr));
    let started = Instant::now();
    let poll_interval = options.poll_interval.max(Duration::from_millis(1));

    let status = loop {
        if cancellation.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = join_reader(stdout_reader)?;
            let _ = join_reader(stderr_reader)?;
            return Err(ProbeError::Cancelled);
        }

        if started.elapsed() >= options.timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = join_reader(stdout_reader)?;
            let _ = join_reader(stderr_reader)?;
            return Err(ProbeError::TimedOut(options.timeout));
        }

        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(poll_interval),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = join_reader(stdout_reader)?;
                let _ = join_reader(stderr_reader)?;
                return Err(ProbeError::Process(error));
            }
        }
    };

    let stdout = join_reader(stdout_reader)?;
    let stderr = join_reader(stderr_reader)?;
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr).trim().to_owned();
        return Err(ProbeError::Failed(if message.is_empty() {
            format!("process exited with status {status}")
        } else {
            message
        }));
    }

    Ok(serde_json::from_slice(&stdout)?)
}

fn read_all(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    reader.read_to_end(&mut output)?;
    Ok(output)
}

fn join_reader(reader: thread::JoinHandle<io::Result<Vec<u8>>>) -> Result<Vec<u8>, ProbeError> {
    let output = reader
        .join()
        .map_err(|_| ProbeError::OutputReaderPanicked)?
        .map_err(ProbeError::ReadOutput)?;
    Ok(output)
}

/// Inspects a media file and creates a project-ready asset with normalized metadata.
/// The returned path is absolute and canonicalized, making later project relinking explicit.
pub fn import_media(ffprobe_path: &Path, media_path: &Path) -> Result<MediaAsset, ProbeError> {
    import_media_with_options(
        ffprobe_path,
        media_path,
        &ProbeOptions::default(),
        &ProbeCancellation::default(),
    )
}

pub fn import_media_with_options(
    ffprobe_path: &Path,
    media_path: &Path,
    options: &ProbeOptions,
    cancellation: &ProbeCancellation,
) -> Result<MediaAsset, ProbeError> {
    if !media_path.is_file() {
        return Err(ProbeError::MediaNotFile(media_path.to_path_buf()));
    }

    let canonical_path = media_path
        .canonicalize()
        .map_err(|source| ProbeError::ResolvePath {
            path: media_path.to_path_buf(),
            source,
        })?;
    let metadata = fs::metadata(&canonical_path).map_err(|source| ProbeError::FileMetadata {
        path: canonical_path.clone(),
        source,
    })?;
    let probe_result = probe_with_options(ffprobe_path, &canonical_path, options, cancellation)?;
    let display_name = canonical_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| canonical_path.to_string_lossy().into_owned());

    Ok(build_asset(
        canonical_path,
        display_name,
        metadata.len(),
        probe_result,
    ))
}

fn build_asset(
    path: PathBuf,
    display_name: String,
    file_size_bytes: u64,
    probe: ProbeResult,
) -> MediaAsset {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let streams: Vec<MediaStream> = probe
        .streams
        .iter()
        .map(|stream| MediaStream {
            index: stream.index,
            kind: stream_kind(stream.codec_type.as_deref()),
            codec_name: stream.codec_name.clone(),
            width: stream.width,
            height: stream.height,
            frame_rate: stream
                .avg_frame_rate
                .as_deref()
                .and_then(parse_frame_rate)
                .or_else(|| stream.r_frame_rate.as_deref().and_then(parse_frame_rate)),
            sample_rate: stream
                .sample_rate
                .as_deref()
                .and_then(|value| value.parse().ok()),
            channels: stream.channels,
            channel_layout: stream.channel_layout.clone(),
        })
        .collect();

    let has_video = streams
        .iter()
        .any(|stream| stream.kind == MediaStreamKind::Video);
    let has_audio = streams
        .iter()
        .any(|stream| stream.kind == MediaStreamKind::Audio);
    let duration_ms = probe
        .format
        .as_ref()
        .and_then(|value| value.duration.as_deref())
        .and_then(parse_duration_ms);
    let kind = if is_still_image_extension(&extension) && !has_audio && duration_ms.is_none() {
        MediaKind::Image
    } else if has_video {
        MediaKind::Video
    } else if has_audio {
        MediaKind::Audio
    } else {
        MediaKind::Unknown
    };

    let format = probe.format;
    MediaAsset {
        id: Uuid::new_v4(),
        path: path.to_string_lossy().into_owned(),
        kind,
        duration_ms,
        display_name,
        file_size_bytes: Some(file_size_bytes),
        container_format: format.as_ref().and_then(|value| value.format_name.clone()),
        bit_rate_bps: format
            .as_ref()
            .and_then(|value| value.bit_rate.as_deref())
            .and_then(|value| value.parse().ok()),
        streams,
    }
}

fn stream_kind(codec_type: Option<&str>) -> MediaStreamKind {
    match codec_type {
        Some("video") => MediaStreamKind::Video,
        Some("audio") => MediaStreamKind::Audio,
        Some("subtitle") => MediaStreamKind::Subtitle,
        Some("data") => MediaStreamKind::Data,
        Some("attachment") => MediaStreamKind::Attachment,
        _ => MediaStreamKind::Unknown,
    }
}

fn parse_duration_ms(value: &str) -> Option<u64> {
    let seconds: f64 = value.parse().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let milliseconds = (seconds * 1_000.0).round();
    (milliseconds <= u64::MAX as f64).then_some(milliseconds as u64)
}

fn parse_frame_rate(value: &str) -> Option<FrameRate> {
    let (numerator, denominator) = value.split_once('/')?;
    let numerator = numerator.parse::<u32>().ok()?;
    let denominator = denominator.parse::<u32>().ok()?;
    (numerator > 0 && denominator > 0).then_some(FrameRate {
        numerator,
        denominator,
    })
}

fn is_still_image_extension(extension: &str) -> bool {
    matches!(
        extension,
        "apng" | "bmp" | "gif" | "jpeg" | "jpg" | "png" | "tif" | "tiff" | "webp"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_probe(streams: &str, format: &str) -> ProbeResult {
        serde_json::from_str(&format!(r#"{{"streams":{streams},"format":{format}}}"#)).unwrap()
    }

    #[test]
    fn parses_video_stream_and_format_metadata() {
        let result = fixture_probe(
            r#"[{"index":0,"codec_type":"video","codec_name":"h264","width":1920,"height":1080,"avg_frame_rate":"30000/1001"}]"#,
            r#"{"format_name":"mov,mp4,m4a","duration":"12.500000","bit_rate":"8000000"}"#,
        );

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
        let result: ProbeResult = serde_json::from_str(r#"{"format":null}"#).unwrap();
        assert!(result.streams.is_empty());
        assert!(result.format.is_none());
    }

    #[test]
    fn parses_rational_frame_rate_without_losing_precision() {
        assert_eq!(
            parse_frame_rate("30000/1001"),
            Some(FrameRate {
                numerator: 30_000,
                denominator: 1_001
            })
        );
        assert_eq!(parse_frame_rate("0/0"), None);
        assert_eq!(parse_frame_rate("N/A"), None);
    }

    #[test]
    fn converts_duration_safely() {
        assert_eq!(parse_duration_ms("12.3456"), Some(12_346));
        assert_eq!(parse_duration_ms("-1"), None);
        assert_eq!(parse_duration_ms("N/A"), None);
        assert_eq!(parse_duration_ms("NaN"), None);
    }

    #[test]
    fn builds_video_asset_with_stream_metadata() {
        let probe = fixture_probe(
            r#"[{"index":0,"codec_type":"video","codec_name":"hevc","width":3840,"height":2160,"avg_frame_rate":"60000/1001"},{"index":1,"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2}]"#,
            r#"{"format_name":"matroska,webm","duration":"60.0","bit_rate":"12000000"}"#,
        );
        let asset = build_asset(
            PathBuf::from("sample.mkv"),
            "sample.mkv".to_owned(),
            90_000,
            probe,
        );

        assert_eq!(asset.kind, MediaKind::Video);
        assert_eq!(asset.duration_ms, Some(60_000));
        assert_eq!(asset.file_size_bytes, Some(90_000));
        assert_eq!(asset.streams.len(), 2);
        assert_eq!(asset.streams[0].width, Some(3840));
        assert_eq!(asset.streams[1].sample_rate, Some(48_000));
        assert_eq!(asset.bit_rate_bps, Some(12_000_000));
    }

    #[test]
    fn classifies_audio_and_still_image_assets() {
        let audio = build_asset(
            PathBuf::from("music.flac"),
            "music.flac".to_owned(),
            10,
            fixture_probe(
                r#"[{"codec_type":"audio","codec_name":"flac","sample_rate":"44100","channels":2}]"#,
                r#"{"duration":"5.0"}"#,
            ),
        );
        let image = build_asset(
            PathBuf::from("cover.png"),
            "cover.png".to_owned(),
            10,
            fixture_probe(
                r#"[{"codec_type":"video","codec_name":"png","width":1200,"height":800}]"#,
                r#"{"format_name":"png_pipe"}"#,
            ),
        );

        assert_eq!(audio.kind, MediaKind::Audio);
        assert_eq!(image.kind, MediaKind::Image);
        assert_eq!(image.duration_ms, None);
    }

    #[test]
    fn animated_gif_with_duration_is_classified_as_video() {
        let gif = build_asset(
            PathBuf::from("animated.gif"),
            "animated.gif".to_owned(),
            10,
            fixture_probe(
                r#"[{"codec_type":"video","codec_name":"gif","width":320,"height":240}]"#,
                r#"{"duration":"2.0"}"#,
            ),
        );
        assert_eq!(gif.kind, MediaKind::Video);
    }

    #[test]
    fn cancellation_handle_can_be_shared_and_triggered() {
        let cancellation = ProbeCancellation::default();
        let shared = cancellation.clone();
        assert!(!shared.is_cancelled());
        cancellation.cancel();
        assert!(shared.is_cancelled());
    }
}
