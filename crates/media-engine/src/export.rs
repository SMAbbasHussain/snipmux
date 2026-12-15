use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use crate::subtitles::{SubtitleExportMode, apply_subtitle_to_clip};
use media_core::{
    EffectiveSegment, MediaInfo, SmartCutPlan, SubtitleTrack, TimeRange, TimestampUs,
};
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

/// Source stream encoding parameters used ONLY for the tiny leading partial-GOP
/// re-encode in Smart Cut mode so it stitches seamlessly with the stream-copied body.
#[derive(Debug, Clone, Default)]
pub struct SmartCutCodecHints {
    pub video_codec: Option<String>,
    pub fps: Option<f64>,
    pub audio_codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
}

impl SmartCutCodecHints {
    pub fn from_media_info(info: &MediaInfo) -> Self {
        let v = info.primary_video_track();
        let a = info.primary_audio_track();
        Self {
            video_codec: v.map(|t| t.codec_name.clone()),
            fps: v.map(|_| info.fps()),
            audio_codec: a.map(|t| t.codec_name.clone()),
            sample_rate: a.and_then(|t| t.sample_rate),
            channels: a.and_then(|t| t.channels),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub input: PathBuf,
    /// For `ExportMode::Merge` or single-segment export: exact output file path.
    /// For multi-segment `ExportMode::Separate`: output file template (e.g. `dir/clip.mp4` -> `dir/clip_seg01.mp4`).
    pub output: PathBuf,
    pub segments: Vec<EffectiveSegment>,
    /// When `Some`, executes frame-accurate Smart Cut (re-encoding ONLY partial leading GOPs and
    /// stream-copying the rest) instead of pure `-c copy` keyframe-snapped cutting.
    pub smart_cut_plans: Option<Vec<SmartCutPlan>>,
    pub smart_cut_hints: SmartCutCodecHints,
    pub selected_streams: Vec<usize>,
    pub mode: ExportMode,
    /// Optional edited/transcribed subtitle track remapped automatically to match exported cuts.
    pub subtitles: Option<SubtitleTrack>,
    pub subtitle_export: SubtitleExportMode,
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

/// Executes lossless (`-c copy`) or frame-accurate Smart Cut export in single, separate, or merged mode.
pub async fn run_lossless_export(
    tools: &ToolPaths,
    req: ExportRequest,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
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

    let produced_clips = if let Some(plans) = req.smart_cut_plans.clone() {
        run_smart_cut_export(tools, &req, &plans, progress_tx.clone(), &mut cancel_rx).await?
    } else {
        run_stream_copy_export(tools, &req, progress_tx.clone(), &mut cancel_rx).await?
    };

    // Remap and apply subtitles (Sidecar, SoftMux, or BurnIn) to each produced output clip.
    if let Some(ref sub_track) = req.subtitles
        && req.subtitle_export != SubtitleExportMode::None
        && !sub_track.is_empty()
    {
        let cut_ranges = extract_export_ranges(&req);
        let is_merge = produced_clips.len() == 1;
        let remapped = sub_track.remap_for_ranges(&cut_ranges, is_merge);
        let mut all_outputs = produced_clips.clone();

        for (i, clip_path) in produced_clips.iter().enumerate() {
            if let Some(remapped_track) = remapped.get(i) {
                let _ = progress_tx.send(ExportProgress {
                    fraction: 0.96,
                    current_segment: i + 1,
                    total_segments: produced_clips.len(),
                    status: match req.subtitle_export {
                        SubtitleExportMode::Sidecar(_) => {
                            "Writing remapped subtitle sidecar...".into()
                        }
                        SubtitleExportMode::SoftMux => "Soft-muxing subtitles losslessly...".into(),
                        SubtitleExportMode::BurnIn => "Burning subtitles into video...".into(),
                        SubtitleExportMode::None => String::new(),
                    },
                });
                if let Some(sidecar) = apply_subtitle_to_clip(
                    tools,
                    clip_path,
                    remapped_track,
                    req.subtitle_export,
                    &mut cancel_rx,
                )
                .await?
                {
                    all_outputs.push(sidecar);
                }
            }
        }
        let _ = progress_tx.send(ExportProgress {
            fraction: 1.0,
            current_segment: produced_clips.len(),
            total_segments: produced_clips.len(),
            status: "Export with subtitles complete".into(),
        });
        return Ok(all_outputs);
    }

    Ok(produced_clips)
}

fn extract_export_ranges(req: &ExportRequest) -> Vec<TimeRange> {
    if let Some(ref plans) = req.smart_cut_plans {
        plans
            .iter()
            .filter_map(|p| match (p.leading_reencode, p.stream_copy_body) {
                (Some(a), Some(b)) => TimeRange::new(a.start, b.end),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            })
            .collect()
    } else {
        req.segments
            .iter()
            .filter_map(|s| TimeRange::new(s.effective_start, s.effective_end))
            .collect()
    }
}

async fn run_stream_copy_export(
    tools: &ToolPaths,
    req: &ExportRequest,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if req.segments.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no enabled segments selected for export".into(),
        ));
    }

    let total_segments = req.segments.len();

    // Fast path: 1 segment -> direct lossless `-c copy` straight to final path.
    if total_segments == 1 {
        let seg = &req.segments[0];
        run_single_segment_cut(
            tools,
            &req.input,
            &req.output,
            seg.effective_start,
            seg.effective_duration(),
            &req.selected_streams,
            (0, 1, 0.0, 1.0),
            &progress_tx,
            cancel_rx,
        )
        .await?;
        let _ = progress_tx.send(ExportProgress {
            fraction: 1.0,
            current_segment: 1,
            total_segments: 1,
            status: "Export complete".into(),
        });
        return Ok(vec![req.output.clone()]);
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
                    seg.effective_start,
                    seg.effective_duration(),
                    &req.selected_streams,
                    (idx, total_segments, base_frac, span_frac),
                    &progress_tx,
                    cancel_rx,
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
            let temp_dir = create_temp_work_dir(&req.output, "merge").await?;
            let ext = output_ext(&req.output);

            let result = async {
                let mut part_paths = Vec::with_capacity(total_segments);
                let cut_weight = 0.80f32;
                for (idx, seg) in req.segments.iter().enumerate() {
                    let part_path = temp_dir.join(format!("part_{:04}.{ext}", idx + 1));
                    let base_frac = (idx as f32 / total_segments as f32) * cut_weight;
                    let span_frac = cut_weight / total_segments as f32;
                    run_single_segment_cut(
                        tools,
                        &req.input,
                        &part_path,
                        seg.effective_start,
                        seg.effective_duration(),
                        &req.selected_streams,
                        (idx, total_segments, base_frac, span_frac),
                        &progress_tx,
                        cancel_rx,
                    )
                    .await?;
                    part_paths.push(part_path);
                }

                let total_dur_us: i64 = req
                    .segments
                    .iter()
                    .map(|s| s.effective_duration().0.max(1))
                    .sum();

                concat_parts(
                    tools,
                    &temp_dir,
                    &part_paths,
                    &req.output,
                    TimestampUs(total_dur_us),
                    cut_weight,
                    1.0 - cut_weight,
                    &progress_tx,
                    cancel_rx,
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

            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            result
        }
    }
}

async fn run_smart_cut_export(
    tools: &ToolPaths,
    req: &ExportRequest,
    plans: &[SmartCutPlan],
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if plans.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no enabled segments selected for Smart Cut".into(),
        ));
    }

    let temp_dir = create_temp_work_dir(&req.output, "smartcut").await?;
    let ext = output_ext(&req.output);
    let total = plans.len();

    let result = async {
        let mut produced_segments = Vec::with_capacity(total);
        let seg_weight = if total > 1 && req.mode == ExportMode::Merge {
            0.85f32
        } else {
            1.0f32
        };

        for (idx, plan) in plans.iter().enumerate() {
            let base = (idx as f32 / total as f32) * seg_weight;
            let span = seg_weight / total as f32;

            let seg_dest = if total == 1 {
                req.output.clone()
            } else if req.mode == ExportMode::Separate {
                build_segment_output_path(&req.output, idx + 1, &plan.label)
            } else {
                temp_dir.join(format!("smart_seg_{:04}.{ext}", idx + 1))
            };

            match (plan.leading_reencode, plan.stream_copy_body) {
                (None, Some(body)) => {
                    // Already keyframe aligned -> 100% pure lossless `-c copy`!
                    run_single_segment_cut(
                        tools,
                        &req.input,
                        &seg_dest,
                        body.start,
                        body.duration(),
                        &req.selected_streams,
                        (idx, total, base, span),
                        &progress_tx,
                        cancel_rx,
                    )
                    .await?;
                }
                (Some(lead), None) => {
                    // Entire short clip lies inside a single GOP -> frame-accurate partial re-encode.
                    run_partial_gop_reencode(
                        tools,
                        &req.input,
                        &seg_dest,
                        lead,
                        &req.selected_streams,
                        &req.smart_cut_hints,
                        (idx, total, base, span),
                        &progress_tx,
                        cancel_rx,
                    )
                    .await?;
                }
                (Some(lead), Some(body)) => {
                    // Smart Cut: re-encode ONLY the leading partial GOP, stream-copy the rest, concat!
                    let lead_path = temp_dir.join(format!("seg_{:04}_lead.{ext}", idx + 1));
                    let body_path = temp_dir.join(format!("seg_{:04}_body.{ext}", idx + 1));

                    run_partial_gop_reencode(
                        tools,
                        &req.input,
                        &lead_path,
                        lead,
                        &req.selected_streams,
                        &req.smart_cut_hints,
                        (idx, total, base, span * 0.45),
                        &progress_tx,
                        cancel_rx,
                    )
                    .await?;

                    run_single_segment_cut(
                        tools,
                        &req.input,
                        &body_path,
                        body.start,
                        body.duration(),
                        &req.selected_streams,
                        (idx, total, base + span * 0.45, span * 0.40),
                        &progress_tx,
                        cancel_rx,
                    )
                    .await?;

                    concat_parts(
                        tools,
                        &temp_dir,
                        &[lead_path, body_path],
                        &seg_dest,
                        plan.total_duration(),
                        base + span * 0.85,
                        span * 0.15,
                        &progress_tx,
                        cancel_rx,
                    )
                    .await?;
                }
                (None, None) => {
                    return Err(MediaEngineError::InvalidExport(
                        "empty Smart Cut segment".into(),
                    ));
                }
            }

            produced_segments.push(seg_dest);
        }

        if total > 1 && req.mode == ExportMode::Merge {
            let total_dur_us: i64 = plans.iter().map(|p| p.total_duration().0.max(1)).sum();
            concat_parts(
                tools,
                &temp_dir,
                &produced_segments,
                &req.output,
                TimestampUs(total_dur_us),
                seg_weight,
                1.0 - seg_weight,
                &progress_tx,
                cancel_rx,
            )
            .await?;
            let _ = progress_tx.send(ExportProgress {
                fraction: 1.0,
                current_segment: total,
                total_segments: total,
                status: "Smart Cut merged export complete".into(),
            });
            Ok(vec![req.output.clone()])
        } else {
            let _ = progress_tx.send(ExportProgress {
                fraction: 1.0,
                current_segment: total,
                total_segments: total,
                status: if total == 1 {
                    "Smart Cut export complete".into()
                } else {
                    format!("Exported {total} Smart Cut clips")
                },
            });
            Ok(produced_segments)
        }
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_partial_gop_reencode(
    tools: &ToolPaths,
    input: &Path,
    output: &Path,
    range: TimeRange,
    selected_streams: &[usize],
    hints: &SmartCutCodecHints,
    progress_window: (usize, usize, f32, f32),
    progress_tx: &mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let (seg_idx, total_segments, base_frac, span_frac) = progress_window;
    let dur = range.duration();
    if dur.0 <= 0 {
        return Err(MediaEngineError::InvalidExport(
            "Smart Cut partial GOP duration must be positive".into(),
        ));
    }

    // Two-stage frame-accurate seek: fast coarse input seek 3s before target + accurate post-input seek.
    let preseek_margin = TimestampUs::from_micros(3_000_000);
    let fast_seek = TimestampUs(range.start.0.saturating_sub(preseek_margin.0).max(0));
    let fine_seek = TimestampUs(range.start.0.saturating_sub(fast_seek.0));

    let v_encoder = map_video_encoder(hints.video_codec.as_deref());
    let a_encoder = map_audio_encoder(hints.audio_codec.as_deref());

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"]);
    if fast_seek.0 > 0 {
        cmd.args(["-ss", &fast_seek.format_ffmpeg_secs()]);
    }
    cmd.arg("-i").arg(input);
    if fine_seek.0 > 0 {
        cmd.args(["-ss", &fine_seek.format_ffmpeg_secs()]);
    }
    cmd.args(["-t", &dur.format_ffmpeg_secs()]);

    for &stream_idx in selected_streams {
        cmd.args(["-map", &format!("0:{stream_idx}")]);
    }

    cmd.args(["-c:v", v_encoder, "-pix_fmt", "yuv420p"]);
    if v_encoder == "libx264" || v_encoder == "libx265" {
        cmd.args(["-crf", "16", "-preset", "fast"]);
    }
    if let Some(fps) = hints.fps
        && fps.is_finite()
        && fps > 0.0
    {
        cmd.args(["-r", &format!("{fps:.3}")]);
    }

    cmd.args(["-c:a", a_encoder]);
    if matches!(a_encoder, "aac" | "libopus" | "libmp3lame") {
        cmd.args(["-b:a", "192k"]);
    }
    if let Some(sr) = hints.sample_rate {
        cmd.args(["-ar", &sr.to_string()]);
    }
    if let Some(ch) = hints.channels {
        cmd.args(["-ac", &ch.to_string()]);
    }
    cmd.args([
        "-c:s",
        "copy",
        "-avoid_negative_ts",
        "make_zero",
        "-progress",
        "pipe:1",
    ]);
    cmd.arg(output);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    run_ffmpeg_with_progress(
        cmd,
        dur,
        move |local_frac| ExportProgress {
            fraction: (base_frac + local_frac * span_frac).clamp(0.0, 0.999),
            current_segment: seg_idx + 1,
            total_segments,
            status: format!(
                "Smart Cut: re-encoding leading GOP {}/{total_segments}...",
                seg_idx + 1
            ),
        },
        progress_tx,
        cancel_rx,
    )
    .await
}

fn map_video_encoder(codec: Option<&str>) -> &'static str {
    match codec.unwrap_or("h264") {
        "hevc" | "h265" => "libx265",
        "vp9" => "libvpx-vp9",
        "vp8" => "libvpx",
        "mpeg4" => "mpeg4",
        _ => "libx264",
    }
}

fn map_audio_encoder(codec: Option<&str>) -> &'static str {
    match codec.unwrap_or("aac") {
        "opus" => "libopus",
        "mp3" => "libmp3lame",
        "flac" => "flac",
        "vorbis" => "libvorbis",
        _ => "aac",
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_single_segment_cut(
    tools: &ToolPaths,
    input: &Path,
    output: &Path,
    start: TimestampUs,
    dur: TimestampUs,
    selected_streams: &[usize],
    progress_window: (usize, usize, f32, f32),
    progress_tx: &mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let (seg_idx, total_segments, base_frac, span_frac) = progress_window;
    if dur.0 <= 0 {
        return Err(MediaEngineError::InvalidExport(
            "segment duration must be positive".into(),
        ));
    }

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"]);
    cmd.args(["-ss", &start.format_ffmpeg_secs()]);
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
    if is_mp4_family(output) {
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
            status: format!("Stream-copying segment {}/{total_segments}...", seg_idx + 1),
        },
        progress_tx,
        cancel_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn concat_parts(
    tools: &ToolPaths,
    temp_dir: &Path,
    part_paths: &[PathBuf],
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

    let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let manifest_path = temp_dir.join(format!("concat_list_{uid}.txt"));
    let manifest = format_concat_manifest(part_paths);
    tokio::fs::write(&manifest_path, manifest.as_bytes()).await?;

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
    .arg(&manifest_path)
    .args(["-map", "0", "-c", "copy", "-progress", "pipe:1"]);

    if is_mp4_family(output) {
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

async fn create_temp_work_dir(output: &Path, tag: &str) -> Result<PathBuf, MediaEngineError> {
    let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".snipmux_{tag}_{}_{uid}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await?;
    Ok(temp_dir)
}

fn output_ext(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("mkv")
}

fn is_mp4_family(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v"))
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
