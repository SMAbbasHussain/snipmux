use crate::MediaEngineError;
use crate::discovery::ToolPaths;
use crate::ffprobe::probe_with_ffprobe;
use media_core::{ContainerError, MediaInfo, probe_fast};
use std::path::Path;

/// Hybrid instant media prober:
/// 1. Tries pure-Rust zero-scan MP4/MKV parser (`<5ms` even on multi-GB files).
/// 2. Automatically falls back to `ffprobe` for MPEG-TS, AVI, fragmented MP4, MKV without `Cues`,
///    or any malformed/exotic container.
pub async fn probe_media(tools: &ToolPaths, path: &Path) -> Result<MediaInfo, MediaEngineError> {
    let owned = path.to_path_buf();
    let fast_result = tokio::task::spawn_blocking(move || probe_fast(&owned))
        .await
        .map_err(|e| MediaEngineError::Internal(format!("probe task panicked: {e}")))?;

    match fast_result {
        Ok(Some(info))
            if info.duration.0 > 0
                && (info.primary_video_track().is_none() || !info.keyframes.is_empty()) =>
        {
            Ok(info)
        }
        Err(ContainerError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(MediaEngineError::Io(err))
        }
        Ok(_) | Err(_) => probe_with_ffprobe(tools, path).await,
    }
}
