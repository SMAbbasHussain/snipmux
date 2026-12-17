use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use crate::export::{
    ExportProgress, TempFileGuard, format_concat_manifest, is_mp4_family, output_ext,
    paths_refer_to_same_file, run_ffmpeg_cancellable, sibling_temp_output,
};
use crate::subtitles::replace_file;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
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
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    // Use canonical / Windows-verbatim-safe comparison so joining into any input file is always blocked.
    for inp in inputs {
        if paths_refer_to_same_file(inp, output) {
            return Err(MediaEngineError::InvalidExport(
                "Output path cannot overwrite one of the input files.".into(),
            ));
        }
    }

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await?;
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

    let _manifest_guard: Option<TempFileGuard>;
    let mut tmp_out_guard = TempFileGuard::new(sibling_temp_output(output));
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
        let guard = TempFileGuard::new(manifest_path);

        cmd.args(["-f", "concat", "-safe", "0", "-i"])
            .arg(guard.path())
            .args(["-c", "copy"]);
        _manifest_guard = Some(guard);
    } else {
        _manifest_guard = None;
        let (tw, th) = target_resolution.unwrap_or((1920, 1080));
        let tw = (tw & !1).max(2);
        let th = (th & !1).max(2);
        for inp in inputs {
            cmd.arg("-i").arg(inp);
        }
        let mut fc = String::new();
        for i in 0..inputs.len() {
            // Select primary `:v:0` / `:a:0` explicitly (ignores attached cover art) and reset
            // per-input PTS to 0 so non-zero start_time clips concatenate without A/V drift.
            fc.push_str(&format!(
                "[{i}:v:0]scale={tw}:{th}:force_original_aspect_ratio=decrease,pad={tw}:{th}:(ow-iw)/2:(oh-ih)/2,setsar=1,setpts=PTS-STARTPTS,format=yuv420p[v{i}];"
            ));
            if has_audio {
                fc.push_str(&format!(
                    "[{i}:a:0]aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,asetpts=PTS-STARTPTS[a{i}];"
                ));
            }
        }
        for i in 0..inputs.len() {
            fc.push_str(&format!("[v{i}]"));
            if has_audio {
                fc.push_str(&format!("[a{i}]"));
            }
        }
        let is_webm = output_ext(output).eq_ignore_ascii_case("webm");
        if has_audio {
            fc.push_str(&format!("concat=n={}:v=1:a=1[vout][aout]", inputs.len()));
            cmd.args(["-filter_complex", &fc, "-map", "[vout]", "-map", "[aout]"]);
        } else {
            fc.push_str(&format!("concat=n={}:v=1:a=0[vout]", inputs.len()));
            cmd.args(["-filter_complex", &fc, "-map", "[vout]"]);
        }
        if is_webm {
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
            ]);
            if has_audio {
                cmd.args(["-c:a", "libopus", "-b:a", "160k"]);
            }
        } else {
            cmd.args(["-c:v", "libx264", "-crf", "18", "-preset", "veryfast"]);
            if has_audio {
                cmd.args(["-c:a", "aac", "-b:a", "192k"]);
            }
        }
    }

    if is_mp4_family(output) {
        cmd.args(["-movflags", "+faststart"]);
    }

    cmd.arg(tmp_out_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    run_ffmpeg_cancellable(cmd, "batch join failed", &mut cancel_rx).await?;
    replace_file(tmp_out_guard.path(), output).await?;
    tmp_out_guard.disarm();

    let _ = progress_tx.send(ExportProgress {
        fraction: 1.0,
        current_segment: total,
        total_segments: total,
        status: format!("Joined {total} files successfully."),
    });
    Ok(output.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_batch_join_rejects_same_file_overwrite_on_all_platforms() {
        let dir = std::env::temp_dir().join(format!("snipmux_join_guard_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("InputClip.mp4");
        let b = dir.join("OtherClip.mp4");
        std::fs::write(&a, b"dummy").unwrap();
        std::fs::write(&b, b"dummy").unwrap();

        let tools = ToolPaths {
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        // Exact same path must be rejected before spawning FFmpeg.
        let err = run_batch_join(
            &tools,
            &[a.clone(), b.clone()],
            &a,
            false,
            None,
            false,
            tx,
            crx,
        )
        .await
        .expect_err("must reject overwriting input file");
        assert!(err.to_string().contains("overwrite"));

        // On Windows, case-differing alias of the same file must also be rejected!
        #[cfg(windows)]
        {
            let a_lower = dir.join("inputclip.mp4");
            let (tx2, _rx2) = mpsc::unbounded_channel();
            let (_ctx2, crx2) = watch::channel(false);
            let err2 = run_batch_join(
                &tools,
                &[a.clone(), b.clone()],
                &a_lower,
                false,
                None,
                false,
                tx2,
                crx2,
            )
            .await
            .expect_err("Windows case-insensitive alias must be rejected");
            assert!(err2.to_string().contains("overwrite"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
