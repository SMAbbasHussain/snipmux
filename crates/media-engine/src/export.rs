use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use crate::subtitles::{SubtitleExportMode, apply_subtitle_to_clip_with_video_flag, replace_file};
use media_core::{
    EffectiveSegment, MediaInfo, SmartCutPlan, SubtitleTrack, TimeRange, TimestampUs, TrackKind,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("temp file path present")
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportMode {
    #[default]
    Merge,
    Separate,
}

#[derive(Debug, Clone, Default)]
pub struct AudioStreamHint {
    pub codec: String,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
}

/// Source stream encoding parameters used ONLY for the tiny leading partial-GOP
/// re-encode in Smart Cut mode so it stitches seamlessly with the stream-copied body.
#[derive(Debug, Clone, Default)]
pub struct SmartCutCodecHints {
    pub video_codec: Option<String>,
    pub pix_fmt: Option<String>,
    pub fps: Option<f64>,
    pub fps_num: Option<u32>,
    pub fps_den: Option<u32>,
    pub audio_codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    /// Per-stream kind lookup (used to detect audio-only selections & subtitle remuxing).
    pub stream_kinds: HashMap<usize, TrackKind>,
    /// Per-audio-stream codec/rate/channel parameters for multi-audio Smart Cut accuracy.
    pub audio_streams: HashMap<usize, AudioStreamHint>,
}

impl SmartCutCodecHints {
    pub fn from_media_info(info: &MediaInfo) -> Self {
        let v = info.primary_video_track();
        let a = info.primary_audio_track();
        let stream_kinds: HashMap<usize, TrackKind> =
            info.tracks.iter().map(|t| (t.index, t.kind)).collect();
        let audio_streams: HashMap<usize, AudioStreamHint> = info
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Audio)
            .map(|t| {
                (
                    t.index,
                    AudioStreamHint {
                        codec: t.codec_name.clone(),
                        sample_rate: t.sample_rate,
                        channels: t.channels,
                    },
                )
            })
            .collect();
        Self {
            video_codec: v.map(|t| t.codec_name.clone()),
            pix_fmt: v.and_then(|t| t.pix_fmt.clone()),
            fps: v.map(|_| info.fps()),
            fps_num: v.and_then(|t| t.fps_num),
            fps_den: v.and_then(|t| t.fps_den),
            audio_codec: a.map(|t| t.codec_name.clone()),
            sample_rate: a.and_then(|t| t.sample_rate),
            channels: a.and_then(|t| t.channels),
            stream_kinds,
            audio_streams,
        }
    }

    pub fn has_selected_video(&self, selected_streams: &[usize]) -> bool {
        if self.stream_kinds.is_empty() {
            return self.video_codec.is_some();
        }
        selected_streams
            .iter()
            .any(|idx| self.stream_kinds.get(idx) == Some(&TrackKind::Video))
    }

    pub fn has_selected_subtitle(&self, selected_streams: &[usize]) -> bool {
        selected_streams
            .iter()
            .any(|idx| self.stream_kinds.get(idx) == Some(&TrackKind::Subtitle))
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
/// Strips Windows `\\?\` verbatim prefixes, normalizes backslashes to `/`, and escapes single quotes as `'\''`.
pub fn format_concat_manifest(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let raw = path.to_string_lossy();
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        let normalized = stripped.replace('\\', "/");
        let escaped = normalized.replace('\'', r"'\''");
        out.push_str("file '");
        out.push_str(&escaped);
        out.push_str("'\n");
    }
    out
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    if let (Some(fa), Some(fb)) = (a.file_name(), b.file_name())
        && fa == fb
    {
        let pa = a
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let pb = b
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let (Ok(cpa), Ok(cpb)) = (std::fs::canonicalize(pa), std::fs::canonicalize(pb)) {
            return cpa == cpb;
        }
    }
    false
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

    if paths_refer_to_same_file(&req.input, &req.output) {
        return Err(MediaEngineError::InvalidExport(
            "output file cannot overwrite the source input file in place; choose a different output filename".into(),
        ));
    }

    if let Some(parent) = req.output.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await?;
    }

    let has_sub_step = req.subtitles.as_ref().is_some_and(|t| !t.is_empty())
        && req.subtitle_export != SubtitleExportMode::None;
    let video_progress_scale = if has_sub_step { 0.88f32 } else { 1.0f32 };

    let produced_clips = if let Some(plans) = req.smart_cut_plans.clone() {
        run_smart_cut_export(
            tools,
            &req,
            &plans,
            video_progress_scale,
            progress_tx.clone(),
            &mut cancel_rx,
        )
        .await?
    } else {
        run_stream_copy_export(
            tools,
            &req,
            video_progress_scale,
            progress_tx.clone(),
            &mut cancel_rx,
        )
        .await?
    };

    // Remap and apply subtitles (Sidecar, SoftMux, or BurnIn) to each produced output clip.
    if has_sub_step && let Some(ref sub_track) = req.subtitles {
        let cut_ranges = extract_export_ranges(&req);
        let is_merge = produced_clips.len() == 1;
        let remapped = sub_track.remap_for_ranges(&cut_ranges, is_merge);
        let mut all_outputs = produced_clips.clone();
        let has_video = req
            .smart_cut_hints
            .has_selected_video(&req.selected_streams)
            || req.smart_cut_hints.stream_kinds.is_empty();

        for (i, clip_path) in produced_clips.iter().enumerate() {
            if let Some(remapped_track) = remapped.get(i) {
                let frac = video_progress_scale
                    + (1.0 - video_progress_scale)
                        * (i as f32 / produced_clips.len().max(1) as f32);
                let _ = progress_tx.send(ExportProgress {
                    fraction: frac.clamp(0.0, 0.99),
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
                if let Some(sidecar) = apply_subtitle_to_clip_with_video_flag(
                    tools,
                    clip_path,
                    remapped_track,
                    req.subtitle_export,
                    has_video,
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

    let total_out = produced_clips.len().max(1);
    let _ = progress_tx.send(ExportProgress {
        fraction: 1.0,
        current_segment: total_out,
        total_segments: total_out,
        status: if req.smart_cut_plans.is_some() {
            if total_out == 1 {
                "Smart Cut export complete".into()
            } else {
                format!("Exported {total_out} Smart Cut clips")
            }
        } else if total_out == 1 {
            "Export complete".into()
        } else {
            format!("Exported {total_out} lossless clips")
        },
    });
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

fn sibling_temp_output(final_output: &Path) -> PathBuf {
    let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let parent = final_output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ext = output_ext(final_output);
    parent.join(format!(".snipmux_out_{}_{uid}.{ext}", std::process::id()))
}

async fn run_stream_copy_export(
    tools: &ToolPaths,
    req: &ExportRequest,
    progress_scale: f32,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if req.segments.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no enabled segments selected for export".into(),
        ));
    }

    let total_segments = req.segments.len();

    // Fast path: 1 segment -> write to sibling temp file and swap atomically so cancellations
    // never leave a corrupted partial output file.
    if total_segments == 1 {
        let seg = &req.segments[0];
        let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&req.output));
        run_single_segment_cut(
            tools,
            &req.input,
            tmp_guard.path(),
            seg.effective_start,
            seg.effective_duration(),
            &req.selected_streams,
            &req.smart_cut_hints,
            true,
            (0, 1, 0.0, progress_scale),
            &progress_tx,
            cancel_rx,
        )
        .await?;
        replace_file(tmp_guard.path(), &req.output).await?;
        tmp_guard.disarm();
        return Ok(vec![req.output.clone()]);
    }

    match req.mode {
        ExportMode::Separate => {
            let mut outputs = Vec::with_capacity(total_segments);
            for (idx, seg) in req.segments.iter().enumerate() {
                let seg_path = build_segment_output_path(&req.output, idx + 1, &seg.label);
                if paths_refer_to_same_file(&req.input, &seg_path) {
                    return Err(MediaEngineError::InvalidExport(
                        "segment output path would overwrite source input file".into(),
                    ));
                }
                let base_frac = (idx as f32 / total_segments as f32) * progress_scale;
                let span_frac = progress_scale / total_segments as f32;
                let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&seg_path));
                run_single_segment_cut(
                    tools,
                    &req.input,
                    tmp_guard.path(),
                    seg.effective_start,
                    seg.effective_duration(),
                    &req.selected_streams,
                    &req.smart_cut_hints,
                    true,
                    (idx, total_segments, base_frac, span_frac),
                    &progress_tx,
                    cancel_rx,
                )
                .await?;
                replace_file(tmp_guard.path(), &seg_path).await?;
                tmp_guard.disarm();
                outputs.push(seg_path);
            }
            Ok(outputs)
        }
        ExportMode::Merge => {
            let temp_dir = create_temp_work_dir(&req.output, "merge").await?;
            let _temp_guard = TempDirGuard(temp_dir.clone());
            let ext = output_ext(&req.output);

            let mut part_paths = Vec::with_capacity(total_segments);
            let cut_weight = 0.80f32 * progress_scale;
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
                    &req.smart_cut_hints,
                    false,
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

            let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&req.output));
            concat_parts(
                tools,
                &temp_dir,
                &part_paths,
                tmp_guard.path(),
                true,
                TimestampUs(total_dur_us),
                cut_weight,
                progress_scale - cut_weight,
                &progress_tx,
                cancel_rx,
            )
            .await?;
            replace_file(tmp_guard.path(), &req.output).await?;
            tmp_guard.disarm();
            Ok(vec![req.output.clone()])
        }
    }
}

async fn run_smart_cut_export(
    tools: &ToolPaths,
    req: &ExportRequest,
    plans: &[SmartCutPlan],
    progress_scale: f32,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if plans.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no enabled segments selected for Smart Cut".into(),
        ));
    }

    let temp_dir = create_temp_work_dir(&req.output, "smartcut").await?;
    let _temp_guard = TempDirGuard(temp_dir.clone());
    let ext = output_ext(&req.output);
    let total = plans.len();
    let has_video = req
        .smart_cut_hints
        .has_selected_video(&req.selected_streams)
        || req.smart_cut_hints.stream_kinds.is_empty();

    let mut produced_segments = Vec::with_capacity(total);
    let seg_weight = if total > 1 && req.mode == ExportMode::Merge {
        0.85f32 * progress_scale
    } else {
        progress_scale
    };

    for (idx, plan) in plans.iter().enumerate() {
        let base = (idx as f32 / total as f32) * seg_weight;
        let span = seg_weight / total as f32;

        let is_final_dest = total == 1 || req.mode == ExportMode::Separate;
        let seg_dest = if total == 1 {
            req.output.clone()
        } else if req.mode == ExportMode::Separate {
            let p = build_segment_output_path(&req.output, idx + 1, &plan.label);
            if paths_refer_to_same_file(&req.input, &p) {
                return Err(MediaEngineError::InvalidExport(
                    "segment output path would overwrite source input file".into(),
                ));
            }
            p
        } else {
            temp_dir.join(format!("smart_seg_{:04}.{ext}", idx + 1))
        };

        // If no video stream is selected (audio-only export), Smart Cut partial-GOP video re-encode
        // is unnecessary — stream-copy the full exact range directly!
        let (effective_lead, effective_body) = if !has_video {
            let combined = match (plan.leading_reencode, plan.stream_copy_body) {
                (Some(a), Some(b)) => TimeRange::new(a.start, b.end),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            (None, combined)
        } else {
            (plan.leading_reencode, plan.stream_copy_body)
        };

        let mut final_tmp =
            is_final_dest.then(|| TempFileGuard::new(sibling_temp_output(&seg_dest)));
        let write_target: &Path = final_tmp
            .as_ref()
            .map(TempFileGuard::path)
            .unwrap_or(&seg_dest);

        match (effective_lead, effective_body) {
            (None, Some(body)) => {
                // Already keyframe aligned (or audio-only) -> 100% pure lossless `-c copy`!
                run_single_segment_cut(
                    tools,
                    &req.input,
                    write_target,
                    body.start,
                    body.duration(),
                    &req.selected_streams,
                    &req.smart_cut_hints,
                    is_final_dest,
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
                    write_target,
                    lead,
                    &req.selected_streams,
                    &req.smart_cut_hints,
                    is_final_dest,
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
                    false,
                    (idx, total, base, span * 0.45),
                    &progress_tx,
                    cancel_rx,
                )
                .await?;

                // Add a tiny +500us epsilon when seeking to `next_kf` so integer-truncated fractional
                // frame timestamps (23.976/29.97 fps) never land 1us before the IDR and jump back a GOP.
                let body_seek = if body.duration().0 > 2_000 {
                    TimestampUs(body.start.0.saturating_add(500))
                } else {
                    body.start
                };
                let body_dur = TimestampUs(body.end.0.saturating_sub(body_seek.0).max(1));

                run_single_segment_cut(
                    tools,
                    &req.input,
                    &body_path,
                    body_seek,
                    body_dur,
                    &req.selected_streams,
                    &req.smart_cut_hints,
                    false,
                    (idx, total, base + span * 0.45, span * 0.40),
                    &progress_tx,
                    cancel_rx,
                )
                .await?;

                concat_parts(
                    tools,
                    &temp_dir,
                    &[lead_path, body_path],
                    write_target,
                    is_final_dest,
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

        if let Some(ref mut tmp) = final_tmp {
            replace_file(tmp.path(), &seg_dest).await?;
            tmp.disarm();
        }
        produced_segments.push(seg_dest);
    }

    if total > 1 && req.mode == ExportMode::Merge {
        let total_dur_us: i64 = plans.iter().map(|p| p.total_duration().0.max(1)).sum();
        let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&req.output));
        concat_parts(
            tools,
            &temp_dir,
            &produced_segments,
            tmp_guard.path(),
            true,
            TimestampUs(total_dur_us),
            seg_weight,
            progress_scale - seg_weight,
            &progress_tx,
            cancel_rx,
        )
        .await?;
        replace_file(tmp_guard.path(), &req.output).await?;
        tmp_guard.disarm();
        Ok(vec![req.output.clone()])
    } else {
        Ok(produced_segments)
    }
}

fn subtitle_codec_for_container(output: &Path) -> &'static str {
    match output_ext(output).to_ascii_lowercase().as_str() {
        "mp4" | "mov" | "m4v" => "mov_text",
        "webm" => "webvtt",
        _ => "copy",
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_partial_gop_reencode(
    tools: &ToolPaths,
    input: &Path,
    output: &Path,
    range: TimeRange,
    selected_streams: &[usize],
    hints: &SmartCutCodecHints,
    is_final_output: bool,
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

    let v_encoder = map_video_encoder(hints.video_codec.as_deref())?;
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

    let pix_fmt = hints.pix_fmt.as_deref().unwrap_or("yuv420p");
    cmd.args(["-c:v", v_encoder, "-pix_fmt", pix_fmt]);
    match v_encoder {
        "libx264" | "libx265" => {
            cmd.args(["-crf", "16", "-preset", "fast"]);
        }
        "libvpx-vp9" => {
            cmd.args([
                "-crf",
                "24",
                "-b:v",
                "0",
                "-deadline",
                "good",
                "-cpu-used",
                "4",
            ]);
        }
        "libaom-av1" => {
            cmd.args(["-crf", "24", "-b:v", "0", "-cpu-used", "6"]);
        }
        _ => {}
    }

    if let (Some(num), Some(den)) = (hints.fps_num, hints.fps_den)
        && num > 0
        && den > 0
    {
        cmd.args(["-r", &format!("{num}/{den}")]);
    } else if let Some(fps) = hints.fps
        && fps.is_finite()
        && fps > 0.0
    {
        cmd.args(["-r", &format!("{fps:.6}")]);
    }

    // Configure per-stream audio encoding so multi-audio clips preserve each track's codec/rate/channels.
    let mapped_audio: Vec<usize> = selected_streams
        .iter()
        .copied()
        .filter(|idx| hints.audio_streams.contains_key(idx))
        .collect();

    if mapped_audio.is_empty() {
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
    } else {
        for (out_a_idx, &stream_idx) in mapped_audio.iter().enumerate() {
            let ah = &hints.audio_streams[&stream_idx];
            let enc = map_audio_encoder(Some(&ah.codec));
            cmd.args([&format!("-c:a:{out_a_idx}"), enc]);
            if matches!(enc, "aac" | "libopus" | "libmp3lame" | "ac3" | "eac3") {
                cmd.args([&format!("-b:a:{out_a_idx}"), "192k"]);
            }
            if let Some(sr) = ah.sample_rate {
                cmd.args([&format!("-ar:a:{out_a_idx}"), &sr.to_string()]);
            }
            if let Some(ch) = ah.channels {
                cmd.args([&format!("-ac:a:{out_a_idx}"), &ch.to_string()]);
            }
        }
    }

    let sub_codec = subtitle_codec_for_container(output);
    cmd.args([
        "-c:s",
        sub_codec,
        "-c:d",
        "copy",
        "-avoid_negative_ts",
        "make_zero",
        "-progress",
        "pipe:1",
    ]);
    if is_final_output && is_mp4_family(output) {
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

fn map_video_encoder(codec: Option<&str>) -> Result<&'static str, MediaEngineError> {
    match codec.unwrap_or("h264") {
        "h264" | "avc1" => Ok("libx264"),
        "hevc" | "h265" => Ok("libx265"),
        "vp9" => Ok("libvpx-vp9"),
        "vp8" => Ok("libvpx"),
        "av1" => Ok("libaom-av1"),
        "mpeg4" => Ok("mpeg4"),
        "mpeg2video" => Ok("mpeg2video"),
        "prores" => Ok("prores_ks"),
        other => Err(MediaEngineError::InvalidExport(format!(
            "Smart Cut partial GOP re-encode does not yet support video codec `{other}`; switch to Keyframe Snap (-c copy) mode"
        ))),
    }
}

fn map_audio_encoder(codec: Option<&str>) -> &'static str {
    match codec.unwrap_or("aac") {
        "opus" => "libopus",
        "mp3" => "libmp3lame",
        "flac" => "flac",
        "vorbis" => "libvorbis",
        "ac3" => "ac3",
        "eac3" => "eac3",
        "alac" => "alac",
        "pcm_s16le" => "pcm_s16le",
        "pcm_s24le" => "pcm_s24le",
        "pcm_f32le" => "pcm_f32le",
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
    hints: &SmartCutCodecHints,
    is_final_output: bool,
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
    cmd.args(["-c", "copy"]);
    if hints.has_selected_subtitle(selected_streams) {
        let sub_codec = subtitle_codec_for_container(output);
        if sub_codec != "copy" {
            cmd.args(["-c:s", sub_codec]);
        }
    }
    cmd.args(["-avoid_negative_ts", "make_zero", "-progress", "pipe:1"]);
    if is_final_output && is_mp4_family(output) {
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
    is_final_output: bool,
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
    // FFmpeg concat resolves relative entries relative to the manifest directory!
    // Strip `temp_dir` prefix so both relative and absolute `req.output` paths work seamlessly.
    let manifest_entries: Vec<PathBuf> = part_paths
        .iter()
        .map(|p| {
            p.strip_prefix(temp_dir)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        })
        .collect();
    let manifest = format_concat_manifest(&manifest_entries);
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

    if is_final_output && is_mp4_family(output) {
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
    let mut cancel_open = true;

    loop {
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
        .unwrap_or("mkv");
    let mut clean_label = String::new();
    let mut prev_underscore = false;
    for ch in label.trim().chars() {
        let mapped = if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            ch
        } else {
            '_'
        };
        if mapped == '_' {
            if !prev_underscore && !clean_label.is_empty() {
                clean_label.push('_');
            }
            prev_underscore = true;
        } else {
            clean_label.push(mapped);
            prev_underscore = false;
        }
        if clean_label.chars().count() >= 64 {
            break;
        }
    }
    let trimmed_label = clean_label.trim_matches('_');
    let suffix = if trimmed_label.is_empty() {
        format!("seg{number:02}")
    } else {
        format!("seg{number:02}_{trimmed_label}")
    };
    parent.join(format!("{stem}_{suffix}.{ext}"))
}
