use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{SubtitleFormat, SubtitleTrack};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

static SUB_TEMP_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleExportMode {
    #[default]
    None,
    /// Writes a standalone remapped `.srt` / `.vtt` / `.ass` file beside each exported clip.
    Sidecar(SubtitleFormat),
    /// Losslessly muxes remapped subtitles into the exported container (`-c:v copy -c:a copy`).
    SoftMux,
    /// Burns remapped ASS subtitles into the video stream (video re-encode, audio stream copy).
    BurnIn,
}

/// Extracts an embedded text subtitle stream (SubRip/ASS/WebVTT/mov_text) from any container
/// into a `SubtitleTrack` via FFmpeg stdout pipe.
pub async fn extract_embedded_subtitle(
    tools: &ToolPaths,
    input: &Path,
    stream_idx: usize,
) -> Result<SubtitleTrack, MediaEngineError> {
    let out = configure_command(&tools.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-map", &format!("0:{stream_idx}"), "-f", "srt", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;

    if !out.status.success() {
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }

    let text = String::from_utf8_lossy(&out.stdout);
    SubtitleTrack::parse_srt(&text).map_err(|e| MediaEngineError::Parse(e.to_string()))
}

/// Escapes a filesystem path for FFmpeg's `ass='<path>'` / `subtitles='<path>'` filtergraph syntax,
/// handling Windows drive colons (`C:` -> `C\:`), backslashes, single quotes, and brackets.
pub fn escape_ffmpeg_filter_path(path: &Path) -> String {
    let forward = path.to_string_lossy().replace('\\', "/");
    let mut escaped = String::with_capacity(forward.len() + 16);
    for ch in forward.chars() {
        match ch {
            ':' => escaped.push_str(r"\:"),
            '\'' => escaped.push_str(r"\\\'"),
            '[' => escaped.push_str(r"\["),
            ']' => escaped.push_str(r"\]"),
            ',' => escaped.push_str(r"\,"),
            ';' => escaped.push_str(r"\;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Applies the requested subtitle export mode (Sidecar, SoftMux, or BurnIn) to an exported clip.
/// Returns any additional created sidecar path (if `Sidecar`).
pub async fn apply_subtitle_to_clip(
    tools: &ToolPaths,
    video_path: &Path,
    track: &SubtitleTrack,
    mode: SubtitleExportMode,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Option<PathBuf>, MediaEngineError> {
    if track.is_empty() || mode == SubtitleExportMode::None {
        return Ok(None);
    }
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    match mode {
        SubtitleExportMode::None => Ok(None),
        SubtitleExportMode::Sidecar(fmt) => {
            let sidecar_path = video_path.with_extension(fmt.extension());
            let body = track.serialize(fmt);
            tokio::fs::write(&sidecar_path, body.as_bytes()).await?;
            Ok(Some(sidecar_path))
        }
        SubtitleExportMode::SoftMux => {
            soft_mux_subtitle(tools, video_path, track, cancel_rx).await?;
            Ok(None)
        }
        SubtitleExportMode::BurnIn => {
            burn_in_subtitle(tools, video_path, track, cancel_rx).await?;
            Ok(None)
        }
    }
}

async fn soft_mux_subtitle(
    tools: &ToolPaths,
    video_path: &Path,
    track: &SubtitleTrack,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let uid = SUB_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let parent = video_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ext = video_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mkv")
        .to_ascii_lowercase();

    let (sub_fmt, sub_codec) = match ext.as_str() {
        "mp4" | "mov" | "m4v" => (SubtitleFormat::Srt, "mov_text"),
        "webm" => (SubtitleFormat::Vtt, "webvtt"),
        _ => (SubtitleFormat::Srt, "srt"),
    };

    let tmp_sub = parent.join(format!(
        ".snipmux_sub_{}_{uid}.{}",
        std::process::id(),
        sub_fmt.extension()
    ));
    let tmp_out = parent.join(format!(".snipmux_mux_{}_{uid}.{ext}", std::process::id()));

    tokio::fs::write(&tmp_sub, track.serialize(sub_fmt).as_bytes()).await?;

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video_path)
        .arg("-i")
        .arg(&tmp_sub)
        .args([
            "-map", "0:v?", "-map", "0:a?", "-map", "1:0", "-c:v", "copy", "-c:a", "copy", "-c:s",
            sub_codec,
        ]);
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(&tmp_out)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let res = run_cancellable(cmd, cancel_rx).await;
    let _ = tokio::fs::remove_file(&tmp_sub).await;

    match res {
        Ok(()) => {
            replace_file(&tmp_out, video_path).await?;
            Ok(())
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_out).await;
            Err(e)
        }
    }
}

async fn burn_in_subtitle(
    tools: &ToolPaths,
    video_path: &Path,
    track: &SubtitleTrack,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let uid = SUB_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let parent = video_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ext = video_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4")
        .to_ascii_lowercase();

    // Place temporary ASS file in `std::env::temp_dir()` with a clean ASCII name so FFmpeg libass
    // avoids exotic filename quirks, while ALSO testing full filter-path escaping on Windows drive colons.
    let tmp_ass =
        std::env::temp_dir().join(format!("snipmux_burn_{}_{uid}.ass", std::process::id()));
    let tmp_out = parent.join(format!(".snipmux_burn_{}_{uid}.{ext}", std::process::id()));

    tokio::fs::write(&tmp_ass, track.to_ass().as_bytes()).await?;
    let escaped = escape_ffmpeg_filter_path(&tmp_ass);
    let vf = format!("ass='{escaped}'");

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video_path)
        .args([
            "-vf", &vf, "-c:v", "libx264", "-crf", "18", "-preset", "fast", "-pix_fmt", "yuv420p",
            "-c:a", "copy",
        ]);
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(&tmp_out)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let res = run_cancellable(cmd, cancel_rx).await;
    let _ = tokio::fs::remove_file(&tmp_ass).await;

    match res {
        Ok(()) => {
            replace_file(&tmp_out, video_path).await?;
            Ok(())
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_out).await;
            Err(e)
        }
    }
}

async fn run_cancellable(
    mut cmd: tokio::process::Command,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let mut child = cmd.spawn()?;
    let mut stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut s = String::new();
        if let Some(ref mut err) = stderr {
            use tokio::io::AsyncReadExt;
            let _ = err.read_to_string(&mut s).await;
        }
        s
    });

    let status = tokio::select! {
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        st = child.wait() => st?
    };

    let err_msg = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: err_msg.trim().to_string(),
        });
    }
    Ok(())
}

async fn replace_file(src: &Path, dst: &Path) -> Result<(), MediaEngineError> {
    if tokio::fs::rename(src, dst).await.is_ok() {
        return Ok(());
    }
    // Windows does not overwrite existing files with `rename` across certain filesystems.
    let _ = tokio::fs::remove_file(dst).await;
    tokio::fs::rename(src, dst).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_ffmpeg_filter_path_windows_and_specials() {
        let p = Path::new(r"C:\Users\O'Brien\[test]\sub,1;2.ass");
        assert_eq!(
            escape_ffmpeg_filter_path(p),
            r"C\:/Users/O\\\'Brien/\[test\]/sub\,1\;2.ass"
        );
    }
}
