use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use media_core::TimestampUs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Generates a filesystem-safe default snapshot filename such as `demo_00-01-250.png`.
pub fn default_snapshot_filename(input: &Path, pts: TimestampUs, ext: &str) -> String {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("frame");
    let ts = pts.format_hms_ms().replace([':', '.'], "-");
    let clean_ext = ext.trim_start_matches('.');
    format!("{stem}_{ts}.{clean_ext}")
}

/// Captures a single full-resolution video frame at `pts` into `output` (`.png`, `.jpg`, `.webp`).
pub async fn capture_frame_snapshot(
    tools: &ToolPaths,
    input: &Path,
    video_stream_idx: usize,
    pts: TimestampUs,
    output: &Path,
) -> Result<PathBuf, MediaEngineError> {
    let mut dest = output.to_path_buf();
    let ext = dest
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let ext = match ext.as_deref() {
        Some("png" | "jpg" | "jpeg" | "webp") => ext.unwrap(),
        _ => {
            dest.set_extension("png");
            "png".to_string()
        }
    };

    let map_spec = format!("0:{video_stream_idx}");
    let seek_secs = pts
        .clamp(TimestampUs::ZERO, TimestampUs(i64::MAX))
        .format_ffmpeg_secs();

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-ss",
        &seek_secs,
        "-i",
    ])
    .arg(input)
    .args(["-map", &map_spec, "-an", "-sn", "-dn", "-frames:v", "1"]);

    match ext.as_str() {
        "jpg" | "jpeg" => {
            cmd.args(["-q:v", "2"]);
        }
        "webp" => {
            cmd.args(["-q:v", "90"]);
        }
        _ => {}
    }

    let out = cmd
        .arg(&dest)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: if stderr.is_empty() {
                "snapshot capture failed".into()
            } else {
                stderr
            },
        });
    }

    let meta = tokio::fs::metadata(&dest).await?;
    if meta.len() == 0 {
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: "snapshot capture produced an empty file".into(),
        });
    }

    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_snapshot_filename() {
        let name = default_snapshot_filename(
            Path::new("clips/demo_clip.mp4"),
            TimestampUs::from_millis(65_250),
            "png",
        );
        assert_eq!(name, "demo_clip_00-01-05-250.png");
    }
}
