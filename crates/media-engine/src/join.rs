use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use crate::export::{ExportProgress, format_concat_manifest};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};

/// Joins two or more media files sequentially into `output`.
/// When `reencode` is `false`, uses FFmpeg's zero-reencode concat demuxer (instant & lossless).
/// When `reencode` is `true`, normalizes video/audio streams via the `concat` filter so
/// heterogeneous codecs/resolutions still merge reliably.
#[allow(clippy::too_many_arguments)]
pub async fn run_batch_join(
    tools: &ToolPaths,
    inputs: &[PathBuf],
    output: &Path,
    reencode: bool,
    target_resolution: Option<(u32, u32)>,
    has_audio: bool,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<PathBuf, MediaEngineError> {
    if inputs.len() < 2 {
        return Err(MediaEngineError::InvalidExport(
            "Batch join requires at least 2 media files.".into(),
        ));
    }

    let abs_out = absolutize_path(output)?;
    for inp in inputs {
        if let Ok(abs_in) = std::fs::canonicalize(inp)
            && abs_in == abs_out
        {
            return Err(MediaEngineError::InvalidExport(
                "Output path cannot overwrite one of the input files.".into(),
            ));
        }
    }

    let total = inputs.len();
    let _ = progress_tx.send(ExportProgress {
        fraction: 0.1,
        current_segment: 1,
        total_segments: total,
        status: if reencode {
            format!("Normalizing & joining {total} files…")
        } else {
            format!("Losslessly joining {total} files (stream copy)…")
        },
    });

    let mut manifest_to_cleanup: Option<PathBuf> = None;
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);

    if !reencode {
        let abs_inputs: Vec<PathBuf> = inputs
            .iter()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();
        let manifest_body = format_concat_manifest(&abs_inputs);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let manifest_path =
            std::env::temp_dir().join(format!("snipmux_join_{}_{nonce}.txt", std::process::id()));
        tokio::fs::write(&manifest_path, manifest_body.as_bytes()).await?;
        manifest_to_cleanup = Some(manifest_path.clone());

        cmd.args(["-f", "concat", "-safe", "0", "-i"])
            .arg(&manifest_path)
            .args(["-c", "copy"]);
    } else {
        let (tw, th) = target_resolution.unwrap_or((1920, 1080));
        let tw = (tw & !1).max(2);
        let th = (th & !1).max(2);
        for inp in inputs {
            cmd.arg("-i").arg(inp);
        }
        let mut fc = String::new();
        for i in 0..inputs.len() {
            fc.push_str(&format!(
                "[{i}:v]scale={tw}:{th}:force_original_aspect_ratio=decrease,pad={tw}:{th}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p[v{i}];"
            ));
            if has_audio {
                fc.push_str(&format!(
                    "[{i}:a]aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[a{i}];"
                ));
            }
        }
        for i in 0..inputs.len() {
            fc.push_str(&format!("[v{i}]"));
            if has_audio {
                fc.push_str(&format!("[a{i}]"));
            }
        }
        if has_audio {
            fc.push_str(&format!("concat=n={}:v=1:a=1[vout][aout]", inputs.len()));
            cmd.args([
                "-filter_complex",
                &fc,
                "-map",
                "[vout]",
                "-map",
                "[aout]",
                "-c:v",
                "libx264",
                "-crf",
                "18",
                "-preset",
                "veryfast",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
            ]);
        } else {
            fc.push_str(&format!("concat=n={}:v=1:a=0[vout]", inputs.len()));
            cmd.args([
                "-filter_complex",
                &fc,
                "-map",
                "[vout]",
                "-c:v",
                "libx264",
                "-crf",
                "18",
                "-preset",
                "veryfast",
            ]);
        }
    }

    if output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("mov"))
    {
        cmd.args(["-movflags", "+faststart"]);
    }

    let mut child = cmd
        .arg(output)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = err_pipe.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });

    let res = tokio::select! {
        biased;
        _ = cancel_rx.changed() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = tokio::fs::remove_file(output).await;
            Err(MediaEngineError::Cancelled)
        }
        status = child.wait() => {
            let status = status?;
            let stderr = match stderr_handle {
                Some(h) => h.await.unwrap_or_default(),
                None => String::new(),
            };
            if status.success() {
                let _ = progress_tx.send(ExportProgress {
                    fraction: 1.0,
                    current_segment: total,
                    total_segments: total,
                    status: format!("Joined {total} files successfully."),
                });
                Ok(output.to_path_buf())
            } else {
                Err(MediaEngineError::ProcessFailed {
                    tool: "ffmpeg",
                    message: if stderr.is_empty() {
                        "batch join failed".into()
                    } else {
                        stderr
                    },
                })
            }
        }
    };

    if let Some(m) = manifest_to_cleanup {
        let _ = tokio::fs::remove_file(m).await;
    }

    res
}

fn absolutize_path(p: &Path) -> Result<PathBuf, MediaEngineError> {
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(p))
    }
}
