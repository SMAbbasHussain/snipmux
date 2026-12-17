use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use crate::ffprobe::probe_streams_only_ffprobe;
use crate::hw_encode::{HwEncodeBackend, build_h264_encode_args};
use media_core::{
    CaptionStylePreset, CustomCaptionStyle, SubtitleFormat, SubtitleTrack, TrackKind,
};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncReadExt;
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

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Extracts an embedded text subtitle stream (SubRip/ASS/WebVTT/mov_text) from any container
/// into a `SubtitleTrack` via FFmpeg stdout pipe.
pub async fn extract_embedded_subtitle(
    tools: &ToolPaths,
    input: &Path,
    stream_idx: usize,
) -> Result<SubtitleTrack, MediaEngineError> {
    let (_tx, rx) = watch::channel(false);
    extract_embedded_subtitle_cancellable(tools, input, stream_idx, rx).await
}

/// Cancellable variant of [`extract_embedded_subtitle`] draining stdout and stderr concurrently.
pub async fn extract_embedded_subtitle_cancellable(
    tools: &ToolPaths,
    input: &Path,
    stream_idx: usize,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<SubtitleTrack, MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-map", &format!("0:{stream_idx}"), "-f", "srt", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdout_task = child.stdout.take().map(|mut out_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = out_pipe.read_to_end(&mut buf).await;
            buf
        })
    });
    let stderr_task = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = err_pipe.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });

    let mut cancel_open = true;
    let status = loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err(MediaEngineError::Cancelled);
                    }
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            st = child.wait() => break st?,
        }
    };

    let stdout_bytes = match stdout_task {
        Some(h) => h.await.unwrap_or_default(),
        None => Vec::new(),
    };
    let stderr_msg = match stderr_task {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() {
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr_msg,
        });
    }

    let text = String::from_utf8_lossy(&stdout_bytes);
    SubtitleTrack::parse_srt(&text).map_err(|e| MediaEngineError::Parse(e.to_string()))
}

/// Escapes a filesystem path for FFmpeg's `ass=filename='<path>'` filtergraph syntax.
/// Handles Windows drive colons (`C:` -> `C\:`), single quotes (`'` -> `'\\\''`),
/// brackets, commas, semicolons, and platform path separators.
pub fn escape_ffmpeg_filter_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    #[cfg(windows)]
    let normalized = stripped.replace('\\', "/");
    #[cfg(not(windows))]
    let normalized = stripped.to_string();

    let mut escaped = String::with_capacity(normalized.len() + 16);
    for ch in normalized.chars() {
        match ch {
            '\\' => escaped.push_str(r"\\"),
            ':' => escaped.push_str(r"\:"),
            // Inside FFmpeg filtergraph `'...'` quoting (`av_get_token`), close the quote,
            // emit an escaped literal quote, and reopen quoting so paths like `O'Brien` survive intact.
            '\'' => escaped.push_str(r"'\\\''"),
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
    apply_subtitle_to_clip_with_video_flag(
        tools,
        video_path,
        track,
        mode,
        CaptionStylePreset::BroadcastClean,
        None,
        HwEncodeBackend::Cpu,
        true,
        cancel_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_subtitle_to_clip_with_video_flag(
    tools: &ToolPaths,
    video_path: &Path,
    track: &SubtitleTrack,
    mode: SubtitleExportMode,
    caption_style: CaptionStylePreset,
    custom_style: Option<&CustomCaptionStyle>,
    hw_h264: HwEncodeBackend,
    has_video: bool,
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
            if !has_video {
                return Err(MediaEngineError::InvalidExport(
                    "cannot burn subtitles into an output with no video stream".into(),
                ));
            }
            burn_in_subtitle(
                tools,
                video_path,
                track,
                caption_style,
                custom_style,
                hw_h264,
                cancel_rx,
            )
            .await?;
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
        "mkv" | "mks" => {
            if track.format == SubtitleFormat::Ass {
                (SubtitleFormat::Ass, "ass")
            } else {
                (SubtitleFormat::Srt, "srt")
            }
        }
        other => {
            return Err(MediaEngineError::InvalidExport(format!(
                "container `.{other}` does not support lossless subtitle Soft-Mux (use .mkv, .mp4, .mov, .webm, or Sidecar export)"
            )));
        }
    };

    // Count existing subtitle streams so the newly muxed stream gets its own codec & metadata index
    // without re-encoding pre-existing (possibly bitmap PGS/VobSub) subtitles or clobbering sub #0 tags.
    let existing_subs = probe_streams_only_ffprobe(tools, video_path)
        .await
        .map(|info| {
            info.tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Subtitle)
                .count()
        })
        .unwrap_or(0);

    let tmp_sub_guard = TempFileGuard::new(parent.join(format!(
        ".snipmux_sub_{}_{uid}.{}",
        std::process::id(),
        sub_fmt.extension()
    )));
    let mut tmp_out_guard =
        TempFileGuard::new(parent.join(format!(".snipmux_mux_{}_{uid}.{ext}", std::process::id())));

    tokio::fs::write(tmp_sub_guard.path(), track.serialize(sub_fmt).as_bytes()).await?;

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video_path)
        .arg("-i")
        .arg(tmp_sub_guard.path())
        .args([
            "-map",
            "0:v?",
            "-map",
            "0:a?",
            "-map",
            "0:s?",
            "-map",
            "1:0",
            "-c:v",
            "copy",
            "-c:a",
            "copy",
            "-c:s",
            "copy",
            &format!("-c:s:{existing_subs}"),
            sub_codec,
        ]);
    if let Some(ref lang) = track.language
        && !lang.trim().is_empty()
    {
        cmd.args([
            &format!("-metadata:s:s:{existing_subs}"),
            &format!("language={}", lang.trim()),
        ]);
    }
    if let Some(ref title) = track.title
        && !title.trim().is_empty()
    {
        cmd.args([
            &format!("-metadata:s:s:{existing_subs}"),
            &format!("title={}", title.trim()),
        ]);
    }
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(tmp_out_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    run_cancellable(cmd, cancel_rx).await?;
    replace_file(tmp_out_guard.path(), video_path).await?;
    tmp_out_guard.disarm();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn burn_in_subtitle(
    tools: &ToolPaths,
    video_path: &Path,
    track: &SubtitleTrack,
    caption_style: CaptionStylePreset,
    custom_style: Option<&CustomCaptionStyle>,
    hw_h264: HwEncodeBackend,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let res = run_burn_in_subtitle_once(
        tools,
        video_path,
        track,
        caption_style,
        custom_style,
        hw_h264,
        cancel_rx,
    )
    .await;
    if hw_h264.is_gpu() && matches!(res, Err(MediaEngineError::ProcessFailed { .. })) {
        tracing::warn!(
            gpu = hw_h264.label(),
            "GPU subtitle burn-in failed; transparently retrying on CPU libx264"
        );
        return run_burn_in_subtitle_once(
            tools,
            video_path,
            track,
            caption_style,
            custom_style,
            HwEncodeBackend::Cpu,
            cancel_rx,
        )
        .await;
    }
    res
}

#[allow(clippy::too_many_arguments)]
async fn run_burn_in_subtitle_once(
    tools: &ToolPaths,
    video_path: &Path,
    track: &SubtitleTrack,
    caption_style: CaptionStylePreset,
    custom_style: Option<&CustomCaptionStyle>,
    hw_h264: HwEncodeBackend,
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

    let tmp_ass_guard = TempFileGuard::new(
        std::env::temp_dir().join(format!("snipmux_burn_{}_{uid}.ass", std::process::id())),
    );
    let mut tmp_out_guard = TempFileGuard::new(
        parent.join(format!(".snipmux_burn_{}_{uid}.{ext}", std::process::id())),
    );

    tokio::fs::write(
        tmp_ass_guard.path(),
        track
            .to_styled_ass_with_custom(caption_style, custom_style)
            .as_bytes(),
    )
    .await?;
    let escaped = escape_ffmpeg_filter_path(tmp_ass_guard.path());
    let vf = format!("ass=filename='{escaped}'");

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video_path)
        .args(["-map", "0:v:0", "-map", "0:a?", "-sn", "-vf", &vf]);

    if ext == "webm" {
        cmd.args([
            "-c:v",
            "libvpx-vp9",
            "-crf",
            "24",
            "-b:v",
            "0",
            "-deadline",
            "good",
            "-cpu-used",
            "4",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "copy",
        ]);
    } else {
        let enc_args = build_h264_encode_args(hw_h264, 18, None);
        cmd.args(&enc_args).args(["-c:a", "copy"]);
    }

    if matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(tmp_out_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    run_cancellable(cmd, cancel_rx).await?;
    replace_file(tmp_out_guard.path(), video_path).await?;
    tmp_out_guard.disarm();
    Ok(())
}

async fn run_cancellable(
    mut cmd: tokio::process::Command,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut child = cmd.spawn()?;
    let mut stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut s = String::new();
        if let Some(ref mut err) = stderr {
            let _ = err.read_to_string(&mut s).await;
        }
        s
    });

    let mut cancel_open = true;
    let status = loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err(MediaEngineError::Cancelled);
                    }
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            st = child.wait() => break st?,
        }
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

/// Safely replaces `dst` with `src` without losing `dst` if Windows locks prevent direct overwrite.
pub(crate) async fn replace_file(src: &Path, dst: &Path) -> Result<(), MediaEngineError> {
    if tokio::fs::rename(src, dst).await.is_ok() {
        return Ok(());
    }
    let uid = SUB_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let backup = dst.with_extension(format!("snipmux_bak_{uid}"));
    let moved_backup = tokio::fs::rename(dst, &backup).await.is_ok();
    match tokio::fs::rename(src, dst).await {
        Ok(()) => {
            if moved_backup {
                let _ = tokio::fs::remove_file(&backup).await;
            }
            Ok(())
        }
        Err(err) => {
            if moved_backup {
                let _ = tokio::fs::rename(&backup, dst).await;
            }
            Err(MediaEngineError::Io(err))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_ffmpeg_filter_path_windows_and_specials() {
        #[cfg(windows)]
        {
            let p = Path::new(r"C:\Users\O'Brien\[test]\sub,1;2.ass");
            assert_eq!(
                escape_ffmpeg_filter_path(p),
                r"C\:/Users/O'\\\''Brien/\[test\]/sub\,1\;2.ass"
            );
        }
        #[cfg(not(windows))]
        {
            let p = Path::new("/tmp/O'Brien/[test]/sub,1;2.ass");
            assert_eq!(
                escape_ffmpeg_filter_path(p),
                r"/tmp/O'\\\''Brien/\[test\]/sub\,1\;2.ass"
            );
        }
    }
}
