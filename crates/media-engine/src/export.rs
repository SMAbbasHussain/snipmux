use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{EffectiveSegment, TimestampUs};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportMode {
    #[default]
    Merge,
    Separate,
}

#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub input: PathBuf,
    /// For `ExportMode::Merge` or single-segment export: exact output file path.
    /// For multi-segment `ExportMode::Separate`: output file template (e.g. `dir/clip.mp4` -> `dir/clip_seg01.mp4`).
    pub output: PathBuf,
    pub segments: Vec<EffectiveSegment>,
    pub selected_streams: Vec<usize>,
    pub mode: ExportMode,
}

#[derive(Debug, Clone)]
pub struct ExportProgress {
    pub fraction: f32,
    pub current_segment: usize,
    pub total_segments: usize,
    pub status: String,
}

/// Formats an FFmpeg concat demuxer manifest safely for Windows, Linux, spaces, quotes, and Unicode.
/// Backslashes are normalized to `/` and single quotes are escaped as `'\''`.
pub fn format_concat_manifest(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let normalized = path.to_string_lossy().replace('\\', "/");
        let escaped = normalized.replace('\'', r"'\''");
        out.push_str("file '");
        out.push_str(&escaped);
        out.push_str("'\n");
    }
    out
}

/// Executes lossless (`-c copy`) single cut, multi-segment separate export, or multi-segment concat merge.
pub async fn run_lossless_export(
    tools: &ToolPaths,
    req: ExportRequest,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if req.segments.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no enabled segments selected for export".into(),
        ));
    }
    if req.selected_streams.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no streams selected for export".into(),
        ));
    }

    if let Some(parent) = req.output.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await?;
    }

    let total_segments = req.segments.len();

    // Fast path: 1 segment -> direct lossless `-c copy` straight to final path.
    if total_segments == 1 {
        let seg = &req.segments[0];
        run_single_segment_cut(
            tools,
            &req.input,
            &req.output,
            seg,
            &req.selected_streams,
            (0, 1, 0.0, 1.0),
            &progress_tx,
            &mut cancel_rx,
        )
        .await?;
        let _ = progress_tx.send(ExportProgress {
            fraction: 1.0,
            current_segment: 1,
            total_segments: 1,
            status: "Export complete".into(),
        });
        return Ok(vec![req.output]);
    }

    match req.mode {
        ExportMode::Separate => {
            let mut outputs = Vec::with_capacity(total_segments);
            for (idx, seg) in req.segments.iter().enumerate() {
                let seg_path = build_segment_output_path(&req.output, idx + 1, &seg.label);
                let base_frac = idx as f32 / total_segments as f32;
                let span_frac = 1.0 / total_segments as f32;
                run_single_segment_cut(
                    tools,
                    &req.input,
                    &seg_path,
                    seg,
                    &req.selected_streams,
                    (idx, total_segments, base_frac, span_frac),
                    &progress_tx,
                    &mut cancel_rx,
                )
                .await?;
                outputs.push(seg_path);
            }
            let _ = progress_tx.send(ExportProgress {
                fraction: 1.0,
                current_segment: total_segments,
                total_segments,
                status: format!("Exported {total_segments} lossless clips"),
            });
            Ok(outputs)
        }
        ExportMode::Merge => {
            let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let temp_dir = req
                .output
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!(".snipmux_merge_{}_{uid}", std::process::id()));
            tokio::fs::create_dir_all(&temp_dir).await?;

            let ext = req
                .output
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("mkv");

            let result = async {
                let mut part_paths = Vec::with_capacity(total_segments);
                // Cutting segments accounts for 80% of progress, concat merge 20%.
                let cut_weight = 0.80f32;
                for (idx, seg) in req.segments.iter().enumerate() {
                    let part_path = temp_dir.join(format!("part_{:04}.{ext}", idx + 1));
                    let base_frac = (idx as f32 / total_segments as f32) * cut_weight;
                    let span_frac = cut_weight / total_segments as f32;
                    run_single_segment_cut(
                        tools,
                        &req.input,
                        &part_path,
                        seg,
                        &req.selected_streams,
                        (idx, total_segments, base_frac, span_frac),
                        &progress_tx,
                        &mut cancel_rx,
                    )
                    .await?;
                    part_paths.push(part_path);
                }

                let manifest_path = temp_dir.join("concat_list.txt");
                let manifest = format_concat_manifest(&part_paths);
                tokio::fs::write(&manifest_path, manifest.as_bytes()).await?;

                let total_dur_us: i64 = req
                    .segments
                    .iter()
                    .map(|s| s.effective_duration().0.max(1))
                    .sum();

                let _ = progress_tx.send(ExportProgress {
                    fraction: cut_weight,
                    current_segment: total_segments,
                    total_segments,
                    status: "Merging segments losslessly...".into(),
                });

                run_concat_merge(
                    tools,
                    &manifest_path,
                    &req.output,
                    TimestampUs(total_dur_us),
                    cut_weight,
                    1.0 - cut_weight,
                    &progress_tx,
                    &mut cancel_rx,
                )
                .await?;

                let _ = progress_tx.send(ExportProgress {
                    fraction: 1.0,
                    current_segment: total_segments,
                    total_segments,
                    status: "Merged export complete".into(),
                });
                Ok(vec![req.output.clone()])
            }
            .await;

            // Always clean up temporary part files even on cancellation or error.
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            result
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_single_segment_cut(
    tools: &ToolPaths,
    input: &Path,
    output: &Path,
    seg: &EffectiveSegment,
    selected_streams: &[usize],
    progress_window: (usize, usize, f32, f32),
    progress_tx: &mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let (seg_idx, total_segments, base_frac, span_frac) = progress_window;
    let dur = seg.effective_duration();
    if dur.0 <= 0 {
        return Err(MediaEngineError::InvalidExport(
            "segment duration must be positive".into(),
        ));
    }

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"]);
    // Input-side `-ss` seeks cleanly relative to the file's logical start (`start_time`).
    cmd.args(["-ss", &seg.effective_start.format_ffmpeg_secs()]);
    cmd.arg("-i").arg(input);
    cmd.args(["-t", &dur.format_ffmpeg_secs()]);

    for &stream_idx in selected_streams {
        cmd.args(["-map", &format!("0:{stream_idx}")]);
    }
    cmd.args([
        "-c",
        "copy",
        "-avoid_negative_ts",
        "make_zero",
        "-progress",
        "pipe:1",
    ]);
    if output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v"))
    {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(output);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    run_ffmpeg_with_progress(
        cmd,
        dur,
        move |local_frac| ExportProgress {
            fraction: (base_frac + local_frac * span_frac).clamp(0.0, 0.999),
            current_segment: seg_idx + 1,
            total_segments,
            status: format!("Cutting segment {}/{total_segments}...", seg_idx + 1),
        },
        progress_tx,
        cancel_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_concat_merge(
    tools: &ToolPaths,
    manifest_path: &Path,
    output: &Path,
    total_dur: TimestampUs,
    base_frac: f32,
    span_frac: f32,
    progress_tx: &mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostats",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
    ])
    .arg(manifest_path)
    .args(["-map", "0", "-c", "copy", "-progress", "pipe:1"]);

    if output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v"))
    {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(output);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    run_ffmpeg_with_progress(
        cmd,
        total_dur,
        move |local_frac| ExportProgress {
            fraction: (base_frac + local_frac * span_frac).clamp(0.0, 0.999),
            current_segment: 1,
            total_segments: 1,
            status: "Merging segments losslessly...".into(),
        },
        progress_tx,
        cancel_rx,
    )
    .await
}

async fn run_ffmpeg_with_progress<F>(
    mut cmd: tokio::process::Command,
    expected_dur: TimestampUs,
    make_progress: F,
    progress_tx: &mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError>
where
    F: Fn(f32) -> ExportProgress,
{
    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| MediaEngineError::Internal("ffmpeg stdout not piped".into()))?;
    let mut stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(ref mut err) = stderr {
            use tokio::io::AsyncReadExt;
            let _ = err.read_to_string(&mut buf).await;
        }
        buf
    });

    let mut lines = BufReader::new(stdout).lines();
    let expected_us = expected_dur.0.max(1) as f32;

    loop {
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_ok() && *cancel_rx.borrow() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(MediaEngineError::Cancelled);
                }
            }
            line_res = lines.next_line() => {
                match line_res? {
                    Some(line) => {
                        if let Some(val) = line.strip_prefix("out_time_us=")
                            && let Ok(us) = val.trim().parse::<i64>()
                        {
                            let frac = (us.max(0) as f32 / expected_us).clamp(0.0, 1.0);
                            let _ = progress_tx.send(make_progress(frac));
                        }
                    }
                    None => break,
                }
            }
        }
    }

    let status = child.wait().await?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr_text.trim().to_string(),
        });
    }
    Ok(())
}

fn build_segment_output_path(template: &Path, number: usize, label: &str) -> PathBuf {
    let parent = template.parent().unwrap_or_else(|| Path::new("."));
    let stem = template
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let ext = template
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4");
    let clean_label: String = label
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let suffix = if clean_label.is_empty() || clean_label == format!("Segment_{number}") {
        format!("seg{number:02}")
    } else {
        format!("seg{number:02}_{clean_label}")
    };
    parent.join(format!("{stem}_{suffix}.{ext}"))
}
