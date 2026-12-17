use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use crate::ffprobe::probe_streams_only_ffprobe;
use crate::hw_encode::{
    CpuAv1Encoder, DetectedHwEncoders, HwEncodeBackend, build_av1_encode_args,
    build_h264_encode_args, build_hevc_encode_args_with_bitrate, build_prores_encode_args,
    detect_hw_encoders,
};
use crate::subtitles::{
    SubtitleExportMode, apply_subtitle_to_clip_with_video_flag, escape_ffmpeg_filter_path,
    replace_file,
};
use media_core::{
    AudioExportFormat, AudioFilterPlan, AudioProcessingOptions, CaptionStylePreset, Chapter,
    ContainerMetadata, CustomCaptionStyle, DEFAULT_FILENAME_TEMPLATE, EffectiveSegment,
    ExportPreset, ExternalTrack, ExternalTrackKind, MediaInfo, Rotation, SmartCutPlan,
    StreamMetadataOverride, SubtitleTrack, TimeRange, TimestampUs, TrackKind, TranscodeOptions,
    VideoCodecChoice, VideoEffects, WatermarkConfig, build_audio_fade_filter,
    build_audio_filter_plan, build_video_fx_filter_complex, build_video_transcode_filter,
    build_watermark_filter_complex, compute_target_video_bitrate_kbps, demux_extension_for_track,
    format_segment_filename, remap_chapters_for_merged_ranges, serialize_ffmetadata,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn disarm(&mut self) {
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

/// Computes bounded worker concurrency so multi-segment exports saturate CPU/NVMe
/// without thrashing disk I/O or exhausting memory.
fn export_parallelism(total_jobs: usize, cap_override: Option<usize>) -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let default_max = (cpus / 2).clamp(2, 4);
    let cap = cap_override.unwrap_or(default_max).max(1);
    cap.min(total_jobs.max(1))
}

/// Aggregates concurrent per-segment progress into a smooth, monotonic, throttled `ExportProgress` stream.
struct ParallelProgress {
    slots: Vec<AtomicU32>,
    completed: AtomicUsize,
    started: Instant,
    last_emit_ms: AtomicU64,
    last_permille: AtomicU32,
    base_frac: f32,
    span_frac: f32,
    total: usize,
    label: &'static str,
    tx: mpsc::UnboundedSender<ExportProgress>,
}

impl ParallelProgress {
    fn new(
        total: usize,
        base_frac: f32,
        span_frac: f32,
        label: &'static str,
        tx: mpsc::UnboundedSender<ExportProgress>,
    ) -> Arc<Self> {
        let mut slots = Vec::with_capacity(total);
        for _ in 0..total {
            slots.push(AtomicU32::new(0));
        }
        Arc::new(Self {
            slots,
            completed: AtomicUsize::new(0),
            started: Instant::now(),
            last_emit_ms: AtomicU64::new(0),
            last_permille: AtomicU32::new(0),
            base_frac,
            span_frac,
            total: total.max(1),
            label,
            tx,
        })
    }

    fn update(&self, idx: usize, local_frac: f32) {
        if let Some(slot) = self.slots.get(idx) {
            let permille = (local_frac.clamp(0.0, 1.0) * 10_000.0).round() as u32;
            slot.fetch_max(permille, Ordering::Relaxed);
        }
        self.emit(false);
    }

    fn mark_done(&self, idx: usize) {
        if let Some(slot) = self.slots.get(idx) {
            slot.store(10_000, Ordering::Relaxed);
        }
        self.completed.fetch_add(1, Ordering::Relaxed);
        self.emit(true);
    }

    fn emit(&self, force: bool) {
        let sum: u64 = self
            .slots
            .iter()
            .map(|s| s.load(Ordering::Relaxed) as u64)
            .sum();
        let avg_permille = (sum / self.total as u64) as u32;
        let now_ms = self.started.elapsed().as_millis() as u64;
        if !force {
            let prev_ms = self.last_emit_ms.load(Ordering::Relaxed);
            let prev_p = self.last_permille.load(Ordering::Relaxed);
            if now_ms.saturating_sub(prev_ms) < 50 && avg_permille.abs_diff(prev_p) < 50 {
                return;
            }
        }
        self.last_emit_ms.store(now_ms, Ordering::Relaxed);
        self.last_permille.store(avg_permille, Ordering::Relaxed);

        let avg = sum as f32 / (self.total as f32 * 10_000.0);
        let done = self.completed.load(Ordering::Relaxed);
        let cur = (done + 1).min(self.total);
        let _ = self.tx.send(ExportProgress {
            fraction: (self.base_frac + avg * self.span_frac).clamp(0.0, 0.999),
            current_segment: cur,
            total_segments: self.total,
            status: format!("{} ({done}/{} done)...", self.label, self.total),
        });
    }
}

/// Links external caller cancellation with an internal abort trigger so if any parallel worker fails,
/// all sibling workers are signalled to terminate immediately.
fn spawn_cancel_bridge(
    mut external: watch::Receiver<bool>,
) -> (watch::Sender<bool>, watch::Receiver<bool>) {
    let initial = *external.borrow();
    let (tx, rx) = watch::channel(initial);
    if !initial {
        let tx_clone = tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = tx_clone.closed() => break,
                    changed = external.changed() => {
                        match changed {
                            Ok(()) if *external.borrow() => {
                                let _ = tx_clone.send(true);
                                break;
                            }
                            Ok(()) => {}
                            Err(_) => break,
                        }
                    }
                }
            }
        });
    }
    (tx, rx)
}

/// Shared cancellable FFmpeg execution helper draining stderr concurrently.
/// Handles sender drops and spurious `false` notifications cleanly without falsely aborting
/// or losing cancellation capability.
pub(crate) async fn run_ffmpeg_cancellable(
    mut cmd: tokio::process::Command,
    default_err: &str,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let mut child = cmd.spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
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
            res = child.wait() => break res?,
        }
    };

    let stderr = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };
    if !status.success() {
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: if stderr.is_empty() {
                default_err.to_string()
            } else {
                stderr
            },
        });
    }
    Ok(())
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
    pub video_width: Option<u32>,
    pub video_height: Option<u32>,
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
            video_width: v.and_then(|t| t.width),
            video_height: v.and_then(|t| t.height),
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
    /// Visual style preset applied when `subtitle_export == SubtitleExportMode::BurnIn`.
    pub caption_style: CaptionStylePreset,
    /// Delivery preset (`LosslessCopy` = zero re-encode; others transcode for Discord/GIF/WebP/H.265/9:16).
    pub export_preset: ExportPreset,
    /// Optional lossless container tags & header display-matrix rotation (zero re-encode).
    pub metadata: ContainerMetadata,
    /// Optional chapter markers (in source timeline coordinates; remapped for merged exports).
    pub chapters: Vec<Chapter>,
    /// Custom naming template for `ExportMode::Separate` (`{name}`, `{num}`, `{label}`, `{start}`, `{end}`).
    pub filename_template: String,
    /// Horizontal pan offset in `[-1.0, 1.0]` for `ExportPreset::Shorts9x16` (`-1.0` = left, `0.0` = center, `+1.0` = right).
    pub shorts_crop_x: f32,
    /// Optional visual freeform crop box and/or privacy blur/pixelate regions.
    pub video_effects: VideoEffects,
    /// Optional multi-track audio mixdown (`amix`), per-track dB gains, and `-14 LUFS` normalization.
    pub audio_options: AudioProcessingOptions,
    /// When true, uses verified GPU hardware encoding (NVENC / QSV / AMF / VideoToolbox) for
    /// transcoding steps with transparent CPU fallback if the GPU encoder declines.
    pub use_hw_encode: bool,
    /// Playback speed multiplier (`0.5`..=`8.0`; `1.0` = normal lossless speed).
    pub speed_factor: f64,
    /// When true, reverses video & audio playback direction (`reverse` / `areverse`).
    pub reverse: bool,
    /// Optional source playhead timestamp whose frame is embedded losslessly as container cover art (`attached_pic`).
    pub cover_frame_pts: Option<TimestampUs>,
    /// External audio, subtitle, or video files to mux losslessly into exported outputs.
    pub external_tracks: Vec<ExternalTrack>,
    /// Per-source-stream metadata, disposition (`default`/`forced`), and sync delay (`±ms`) overrides,
    /// keyed by source stream index (`TrackInfo::index`).
    pub stream_overrides: BTreeMap<usize, StreamMetadataOverride>,
    /// Custom transcode codec/CRF/bitrate/resolution, HDR→SDR tone-map, and video/audio fade options.
    pub transcode: TranscodeOptions,
    /// Optional custom caption style used when `caption_style == CaptionStylePreset::Custom`.
    pub custom_caption_style: Option<CustomCaptionStyle>,
    /// Optional PNG / image logo watermark composited over exported video.
    pub watermark: Option<WatermarkConfig>,
}

impl Default for ExportRequest {
    fn default() -> Self {
        Self {
            input: PathBuf::new(),
            output: PathBuf::new(),
            segments: Vec::new(),
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::default(),
            selected_streams: Vec::new(),
            mode: ExportMode::Merge,
            subtitles: None,
            subtitle_export: SubtitleExportMode::None,
            caption_style: CaptionStylePreset::default(),
            export_preset: ExportPreset::default(),
            metadata: ContainerMetadata::default(),
            chapters: Vec::new(),
            filename_template: DEFAULT_FILENAME_TEMPLATE.to_string(),
            shorts_crop_x: 0.0,
            video_effects: VideoEffects::default(),
            audio_options: AudioProcessingOptions::default(),
            use_hw_encode: false,
            speed_factor: 1.0,
            reverse: false,
            cover_frame_pts: None,
            external_tracks: Vec::new(),
            stream_overrides: BTreeMap::new(),
            transcode: TranscodeOptions::default(),
            custom_caption_style: None,
            watermark: None,
        }
    }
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

pub(crate) fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    if let (Some(fa), Some(fb)) = (a.file_name(), b.file_name()) {
        let names_match = {
            #[cfg(windows)]
            {
                fa.to_string_lossy()
                    .eq_ignore_ascii_case(&fb.to_string_lossy())
            }
            #[cfg(not(windows))]
            {
                fa == fb
            }
        };
        if names_match {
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
    }
    false
}

/// Executes lossless (`-c copy`) or frame-accurate Smart Cut export in single, separate, or merged mode.
/// Independent segments run concurrently with bounded parallelism while preserving deterministic output order.
pub async fn run_lossless_export(
    tools: &ToolPaths,
    req: ExportRequest,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    run_lossless_export_with_parallelism(tools, req, progress_tx, cancel_rx, None).await
}

pub(crate) async fn run_lossless_export_with_parallelism(
    tools: &ToolPaths,
    req: ExportRequest,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    mut cancel_rx: watch::Receiver<bool>,
    max_parallelism: Option<usize>,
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

    // Populate stream hints via fast header-only ffprobe if caller passed default empty stream_kinds.
    let effective_hints = if req.smart_cut_hints.stream_kinds.is_empty() {
        if let Ok(probed) = probe_streams_only_ffprobe(tools, &req.input).await {
            let mut merged = SmartCutCodecHints::from_media_info(&probed);
            if req.smart_cut_hints.video_codec.is_some() {
                merged.video_codec = req.smart_cut_hints.video_codec.clone();
            }
            if req.smart_cut_hints.video_width.is_some() {
                merged.video_width = req.smart_cut_hints.video_width;
            }
            if req.smart_cut_hints.video_height.is_some() {
                merged.video_height = req.smart_cut_hints.video_height;
            }
            merged
        } else {
            req.smart_cut_hints.clone()
        }
    } else {
        req.smart_cut_hints.clone()
    };

    let has_sub_step = req.subtitles.as_ref().is_some_and(|t| !t.is_empty())
        && req.subtitle_export != SubtitleExportMode::None;
    let has_preset_step = req.export_preset != ExportPreset::LosslessCopy;
    let video_progress_scale = if has_sub_step && has_preset_step {
        0.65f32
    } else if has_sub_step || has_preset_step {
        0.78f32
    } else {
        1.0f32
    };

    let hw_enc = if req.use_hw_encode {
        detect_hw_encoders(tools).await
    } else if (req.export_preset == ExportPreset::CustomTranscode
        && req.transcode.codec == VideoCodecChoice::Av1)
        || (req.smart_cut_plans.is_some()
            && effective_hints
                .video_codec
                .as_deref()
                .is_some_and(|c| matches!(c.to_ascii_lowercase().as_str(), "av1" | "av01")))
    {
        let probed = detect_hw_encoders(tools).await;
        DetectedHwEncoders {
            cpu_av1: probed.cpu_av1,
            ..DetectedHwEncoders::default()
        }
    } else {
        DetectedHwEncoders::default()
    };

    // Animated image presets (GIF/WebP) and Audio-Only formats (MP3/WAV/FLAC/M4A) cannot mux raw
    // source streams directly with `-c copy`, so assemble losslessly into temporary `.mkv` clips first.
    let needs_mkv_stage =
        req.export_preset.is_image_animation() || req.export_preset.is_audio_only();
    let mut anim_stage_guard: Option<TempDirGuard> = None;
    let mut assembly_req = if needs_mkv_stage {
        let stage_dir = create_temp_work_dir(&req.output, "stage").await?;
        let stem = req
            .output
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("clip");
        let staged_out = stage_dir.join(format!("{stem}.mkv"));
        anim_stage_guard = Some(TempDirGuard(stage_dir));
        let mut r = req.clone();
        r.output = staged_out;
        r
    } else {
        req.clone()
    };
    assembly_req.smart_cut_hints = effective_hints.clone();

    let mut produced_clips = if let Some(plans) = assembly_req.smart_cut_plans.clone() {
        run_smart_cut_export(
            tools,
            &assembly_req,
            &plans,
            hw_enc.cpu_av1,
            video_progress_scale,
            progress_tx.clone(),
            max_parallelism,
            &mut cancel_rx,
        )
        .await?
    } else {
        run_stream_copy_export(
            tools,
            &assembly_req,
            video_progress_scale,
            progress_tx.clone(),
            max_parallelism,
            &mut cancel_rx,
        )
        .await?
    };

    let cut_ranges = extract_export_ranges(&req);
    let is_merge = produced_clips.len() == 1;
    let speed_factor = if req.speed_factor.is_finite() {
        req.speed_factor.clamp(0.25, 8.0)
    } else {
        1.0
    };
    let has_speed_or_reverse = (speed_factor - 1.0).abs() > 0.01 || req.reverse;
    let orig_clip_durations: Vec<TimestampUs> = if is_merge {
        vec![TimestampUs(cut_ranges.iter().map(|r| r.duration().0).sum())]
    } else {
        cut_ranges.iter().map(|r| r.duration()).collect()
    };
    let mut clip_durations = orig_clip_durations.clone();
    if (speed_factor - 1.0).abs() > 0.01 {
        for dur in &mut clip_durations {
            dur.0 = ((dur.0 as f64 / speed_factor).round() as i64).max(100_000);
        }
    }

    let has_video_stream = effective_hints.has_selected_video(&req.selected_streams)
        || effective_hints.stream_kinds.is_empty();
    // Preserve exact positional order of `req.selected_streams` (do NOT sort_unstable!).
    let selected_audio_streams: Vec<usize> = req
        .selected_streams
        .iter()
        .copied()
        .filter(|idx| effective_hints.stream_kinds.get(idx) == Some(&TrackKind::Audio))
        .collect();
    let has_audio_stream = !selected_audio_streams.is_empty();

    // Pre-validate watermark and video-requiring presets up front before encoding.
    if let Some(ref wm) = req.watermark
        && has_video_stream
        && !req.export_preset.is_audio_only()
        && !wm.image_path.exists()
    {
        return Err(MediaEngineError::InvalidExport(format!(
            "watermark image not found: {}",
            wm.image_path.display()
        )));
    }
    if matches!(
        req.export_preset,
        ExportPreset::Shorts9x16
            | ExportPreset::Discord10MB
            | ExportPreset::AnimatedGif
            | ExportPreset::AnimatedWebp
            | ExportPreset::HevcArchive
            | ExportPreset::CustomTranscode
    ) && !has_video_stream
    {
        return Err(MediaEngineError::InvalidExport(format!(
            "{} preset requires a video stream",
            req.export_preset.short_label()
        )));
    }

    let effective_sub_mode = if (req.export_preset.is_image_animation()
        && req.subtitle_export != SubtitleExportMode::BurnIn)
        || (req.export_preset.is_audio_only()
            && !matches!(req.subtitle_export, SubtitleExportMode::Sidecar(_)))
    {
        SubtitleExportMode::None
    } else {
        req.subtitle_export
    };

    if effective_sub_mode == SubtitleExportMode::BurnIn && !has_video_stream {
        return Err(MediaEngineError::InvalidExport(
            "cannot burn subtitles into an output with no video stream".into(),
        ));
    }

    // Remap subtitles once and scale/reverse timestamps if speed/reverse is active so captions stay synced.
    let remapped_subs: Vec<SubtitleTrack> = if has_sub_step
        && effective_sub_mode != SubtitleExportMode::None
        && let Some(ref sub_track) = req.subtitles
    {
        sub_track
            .remap_for_ranges(&cut_ranges, is_merge)
            .into_iter()
            .enumerate()
            .map(|(i, track)| {
                let orig_dur = orig_clip_durations
                    .get(i)
                    .copied()
                    .unwrap_or(TimestampUs::ZERO);
                adjust_subtitle_for_speed_reverse(&track, orig_dur, speed_factor, req.reverse)
            })
            .collect()
    } else {
        Vec::new()
    };

    // Resolve optional freeform crop / blur filtergraph once using fast header-only probe if needed.
    let video_fx_graph: Option<String> = if !req.video_effects.is_empty()
        && has_video_stream
        && !req.export_preset.is_audio_only()
    {
        let (src_w, src_h) = match (effective_hints.video_width, effective_hints.video_height) {
            (Some(w), Some(h)) if w >= 4 && h >= 4 => (w, h),
            _ => {
                let probed = probe_streams_only_ffprobe(tools, &req.input).await?;
                probed
                    .primary_video_track()
                    .and_then(|v| v.width.zip(v.height))
                    .unwrap_or((1920, 1080))
            }
        };
        build_video_fx_filter_complex(src_w, src_h, &req.video_effects)
    } else {
        None
    };

    // Determine whether the unified single-pass video render pipeline needs to run.
    let has_burn_in = effective_sub_mode == SubtitleExportMode::BurnIn
        && remapped_subs.iter().any(|t| !t.is_empty());
    let has_video_preset = matches!(
        req.export_preset,
        ExportPreset::Shorts9x16
            | ExportPreset::Discord10MB
            | ExportPreset::AnimatedGif
            | ExportPreset::AnimatedWebp
            | ExportPreset::HevcArchive
            | ExportPreset::CustomTranscode
    ) || (req.export_preset == ExportPreset::LosslessCopy
        && req.transcode.has_video_post_filters()
        && has_video_stream);
    let has_unified_video_pass = !req.export_preset.is_audio_only()
        && has_video_stream
        && (video_fx_graph.is_some()
            || has_speed_or_reverse
            || req.watermark.is_some()
            || has_burn_in
            || has_video_preset);

    // Pre-compute final target paths for staged presets (`AnimatedGif`, `AnimatedWebp`, `AudioOnly`).
    let staged_final_paths: Vec<PathBuf> = if needs_mkv_stage {
        if produced_clips.len() == 1 {
            vec![req.output.clone()]
        } else {
            let raw: Vec<PathBuf> = (0..produced_clips.len())
                .map(|i| {
                    let label = req
                        .smart_cut_plans
                        .as_ref()
                        .and_then(|p| p.get(i))
                        .map(|p| p.label.as_str())
                        .or_else(|| req.segments.get(i).map(|s| s.label.as_str()))
                        .unwrap_or("");
                    let (start, end) = cut_ranges
                        .get(i)
                        .map(|r| (r.start, r.end))
                        .unwrap_or((TimestampUs::ZERO, TimestampUs::ZERO));
                    build_segment_output_path(
                        &req.output,
                        &req.filename_template,
                        i + 1,
                        label,
                        start,
                        end,
                    )
                })
                .collect();
            deduplicate_output_paths(raw)
        }
    } else {
        produced_clips.clone()
    };

    // Unified single-pass video filtergraph + encode (collapses up to 6 sequential lossy encodes
    // into 1 single encode pass: FX -> Speed/Reverse -> 9:16 -> Watermark -> BurnIn -> Preset/Fades!).
    if has_unified_video_pass {
        let total = produced_clips.len().max(1);
        let mut final_paths = Vec::with_capacity(produced_clips.len());
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let target_path = if req.export_preset.is_image_animation() {
                staged_final_paths
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| req.output.clone())
            } else {
                clip_path.clone()
            };
            let dur = clip_durations
                .get(i)
                .copied()
                .unwrap_or(TimestampUs::from_millis(1_000));
            let burn_sub = if effective_sub_mode == SubtitleExportMode::BurnIn {
                remapped_subs.get(i).filter(|t| !t.is_empty())
            } else {
                None
            };
            let _ = progress_tx.send(ExportProgress {
                fraction: (video_progress_scale + 0.14 * (i as f32 / total as f32)).min(0.95),
                current_segment: i + 1,
                total_segments: total,
                status: format!(
                    "Rendering {} ({}/{total})…",
                    if req.export_preset == ExportPreset::LosslessCopy {
                        "video filters"
                    } else {
                        req.export_preset.short_label()
                    },
                    i + 1
                ),
            });
            apply_unified_video_render(
                tools,
                clip_path,
                &target_path,
                &req,
                video_fx_graph.as_deref(),
                speed_factor,
                burn_sub,
                hw_enc,
                dur,
                has_audio_stream,
                &mut cancel_rx,
            )
            .await?;
            final_paths.push(target_path);
        }
        produced_clips = final_paths;
    } else if !req.export_preset.is_audio_only()
        && !has_video_stream
        && has_speed_or_reverse
        && has_audio_stream
    {
        // Pure audio container (no video stream) with speed/reverse enabled.
        let total = produced_clips.len().max(1);
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let _ = progress_tx.send(ExportProgress {
                fraction: (video_progress_scale + 0.10 * (i as f32 / total as f32)).min(0.94),
                current_segment: i + 1,
                total_segments: total,
                status: format!("Applying audio speed / reverse ({}/{total})…", i + 1),
            });
            apply_audio_speed_reverse(tools, clip_path, speed_factor, req.reverse, &mut cancel_rx)
                .await?;
        }
    }

    // Apply Audio-Only extraction (.mp3 / .wav / .flac / .m4a) OR lossless-video audio mixdown / -14 LUFS loudnorm.
    if let ExportPreset::AudioOnly(audio_fmt) = req.export_preset {
        if !has_audio_stream && !effective_hints.stream_kinds.is_empty() {
            return Err(MediaEngineError::InvalidExport(
                "Audio-Only export requires at least one selected audio stream".into(),
            ));
        }
        let audio_plan = build_audio_filter_plan(&selected_audio_streams, &req.audio_options);
        let (_, spd_af) = build_speed_reverse_filters(speed_factor, req.reverse, false, true);
        let total = produced_clips.len().max(1);
        let mut final_paths = Vec::with_capacity(produced_clips.len());
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let target_path = staged_final_paths
                .get(i)
                .cloned()
                .unwrap_or_else(|| req.output.clone());
            let _ = progress_tx.send(ExportProgress {
                fraction: (0.86 + 0.12 * (i as f32 / total as f32)).min(0.98),
                current_segment: i + 1,
                total_segments: total,
                status: format!(
                    "Extracting {} audio ({}/{total})…",
                    audio_fmt.label(),
                    i + 1
                ),
            });
            apply_audio_only_export(
                tools,
                clip_path,
                &target_path,
                audio_fmt,
                audio_plan.as_ref(),
                spd_af.as_deref(),
                &mut cancel_rx,
            )
            .await?;
            final_paths.push(target_path);
        }
        produced_clips = final_paths;
    } else if !req.export_preset.is_image_animation()
        && let Some(audio_plan) =
            build_audio_filter_plan(&selected_audio_streams, &req.audio_options)
    {
        let total = produced_clips.len().max(1);
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let _ = progress_tx.send(ExportProgress {
                fraction: (0.90 + 0.05 * (i as f32 / total as f32)).min(0.96),
                current_segment: i + 1,
                total_segments: total,
                status: format!("Processing audio mixdown / loudness ({}/{total})…", i + 1),
            });
            apply_audio_processing_filter(
                tools,
                clip_path,
                &audio_plan,
                has_video_stream,
                &mut cancel_rx,
            )
            .await?;
        }
    }

    // Drop the `.mkv` stage directory AFTER final `.gif`/`.webp`/audio files are written,
    // and BEFORE writing sidecar subtitles so AudioOnly + Sidecar files are placed beside
    // the real final outputs and never deleted!
    drop(anim_stage_guard);

    // Apply Sidecar or SoftMux subtitles (BurnIn already ran inside the unified single-pass render).
    let mut sidecar_outputs: Vec<PathBuf> = Vec::new();
    if !remapped_subs.is_empty()
        && matches!(
            effective_sub_mode,
            SubtitleExportMode::Sidecar(_) | SubtitleExportMode::SoftMux
        )
    {
        if produced_clips.len() == 1 {
            if let Some(remapped_track) = remapped_subs.first() {
                let _ = progress_tx.send(ExportProgress {
                    fraction: 0.94,
                    current_segment: 1,
                    total_segments: 1,
                    status: subtitle_status_label(effective_sub_mode).into(),
                });
                if let Some(sidecar) = apply_subtitle_to_clip_with_video_flag(
                    tools,
                    &produced_clips[0],
                    remapped_track,
                    effective_sub_mode,
                    req.caption_style,
                    req.custom_caption_style.as_ref(),
                    hw_enc.h264,
                    has_video_stream,
                    &mut cancel_rx,
                )
                .await?
                {
                    sidecar_outputs.push(sidecar);
                }
            }
        } else {
            let max_workers = export_parallelism(produced_clips.len(), max_parallelism);
            let sem = Arc::new(Semaphore::new(max_workers));
            let (abort_tx, shared_cancel) = spawn_cancel_bridge(cancel_rx.clone());
            let agg = ParallelProgress::new(
                produced_clips.len(),
                0.92,
                0.04,
                subtitle_status_label(effective_sub_mode),
                progress_tx.clone(),
            );
            let mut set: JoinSet<Result<(usize, Option<PathBuf>), MediaEngineError>> =
                JoinSet::new();

            for (i, clip_path) in produced_clips.iter().cloned().enumerate() {
                let Some(remapped_track) = remapped_subs.get(i).cloned() else {
                    agg.mark_done(i);
                    continue;
                };
                let permit_sem = sem.clone();
                let tools_c = tools.clone();
                let mut task_cancel = shared_cancel.clone();
                let agg_c = agg.clone();
                let custom_c = req.custom_caption_style.clone();
                let caption_style = req.caption_style;
                let hw_h264 = hw_enc.h264;
                set.spawn(async move {
                    let _permit = permit_sem
                        .acquire_owned()
                        .await
                        .map_err(|_| MediaEngineError::Cancelled)?;
                    let sidecar = apply_subtitle_to_clip_with_video_flag(
                        &tools_c,
                        &clip_path,
                        &remapped_track,
                        effective_sub_mode,
                        caption_style,
                        custom_c.as_ref(),
                        hw_h264,
                        has_video_stream,
                        &mut task_cancel,
                    )
                    .await?;
                    agg_c.mark_done(i);
                    Ok((i, sidecar))
                });
            }

            let mut sidecars: Vec<Option<PathBuf>> = vec![None; produced_clips.len()];
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok(Ok((i, sidecar))) => {
                        sidecars[i] = sidecar;
                    }
                    Ok(Err(e)) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        return Err(e);
                    }
                    Err(e) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        return Err(MediaEngineError::Internal(format!(
                            "subtitle task panicked: {e}"
                        )));
                    }
                }
            }
            for sc in sidecars.into_iter().flatten() {
                sidecar_outputs.push(sc);
            }
        }
    }

    // Collapse ALL lossless post-mux features (stream overrides, external tracks, metadata,
    // display-matrix rotation, chapters, and cover art) into ONE single `-c copy` remux pass!
    if !req.export_preset.is_image_animation() && !req.export_preset.is_audio_only() {
        let has_stream_overrides = req
            .stream_overrides
            .iter()
            .any(|(src_idx, ovr)| req.selected_streams.contains(src_idx) && !ovr.is_empty());
        let has_external_tracks = !req.external_tracks.is_empty();
        let remapped_chapters = if is_merge && !req.chapters.is_empty() {
            let base = remap_chapters_for_merged_ranges(&req.chapters, &cut_ranges);
            let orig_total = orig_clip_durations
                .first()
                .copied()
                .unwrap_or(TimestampUs::ZERO);
            adjust_chapters_for_speed_reverse(&base, orig_total, speed_factor, req.reverse)
        } else {
            Vec::new()
        };
        let has_meta_or_chapters = req.metadata.has_overrides() || !remapped_chapters.is_empty();

        // Capture cover JPEG once if requested and any output container supports cover art.
        let mut _cover_dir_guard: Option<TempDirGuard> = None;
        let cover_jpg_path: Option<PathBuf> = if let Some(cover_pts) = req.cover_frame_pts
            && has_video_stream
            && produced_clips.iter().any(|p| supports_cover_art(p))
            && let Some(vid_idx) = req
                .selected_streams
                .iter()
                .copied()
                .find(|idx| effective_hints.stream_kinds.get(idx) == Some(&TrackKind::Video))
                .or_else(|| effective_hints.stream_kinds.is_empty().then_some(0usize))
        {
            let cover_dir = create_temp_work_dir(&req.output, "cover").await?;
            let cover_jpg = cover_dir.join("cover.jpg");
            _cover_dir_guard = Some(TempDirGuard(cover_dir));
            crate::snapshot::capture_frame_snapshot(
                tools, &req.input, vid_idx, cover_pts, &cover_jpg,
            )
            .await?;
            Some(cover_jpg)
        } else {
            None
        };

        let needs_post_mux = has_stream_overrides
            || has_external_tracks
            || has_meta_or_chapters
            || cover_jpg_path.is_some();

        if needs_post_mux {
            let total = produced_clips.len().max(1);
            for (i, clip_path) in produced_clips.iter().enumerate() {
                let clip_cover = cover_jpg_path
                    .as_deref()
                    .filter(|_| supports_cover_art(clip_path));
                if !has_stream_overrides
                    && !has_external_tracks
                    && !has_meta_or_chapters
                    && clip_cover.is_none()
                {
                    continue;
                }
                let _ = progress_tx.send(ExportProgress {
                    fraction: (0.96 + 0.03 * (i as f32 / total as f32)).min(0.99),
                    current_segment: i + 1,
                    total_segments: total,
                    status: format!("Applying lossless container mux ({}/{total})…", i + 1),
                });
                let clip_dur = clip_durations.get(i).copied().unwrap_or(TimestampUs::ZERO);
                let chs = if is_merge {
                    remapped_chapters.as_slice()
                } else {
                    &[]
                };
                apply_lossless_post_mux(
                    tools,
                    clip_path,
                    &req.selected_streams,
                    &effective_hints.stream_kinds,
                    &req.stream_overrides,
                    &req.external_tracks,
                    req.audio_options.mix_audio_tracks,
                    clip_dur,
                    &req.metadata,
                    chs,
                    has_video_stream,
                    clip_cover,
                    &mut cancel_rx,
                )
                .await?;
            }
        }
    }

    let mut all_outputs = produced_clips;
    all_outputs.extend(sidecar_outputs);
    let total_out = all_outputs.len().max(1);
    let _ = progress_tx.send(ExportProgress {
        fraction: 1.0,
        current_segment: total_out,
        total_segments: total_out,
        status: if req.export_preset != ExportPreset::LosslessCopy {
            format!("{} export complete", req.export_preset.short_label())
        } else if has_sub_step {
            "Export with subtitles complete".into()
        } else if req.smart_cut_plans.is_some() {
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
    Ok(all_outputs)
}

fn supports_cover_art(path: &Path) -> bool {
    matches!(
        output_ext(path).to_ascii_lowercase().as_str(),
        "mp4" | "mov" | "m4v" | "mkv"
    )
}

fn adjust_subtitle_for_speed_reverse(
    track: &SubtitleTrack,
    orig_dur: TimestampUs,
    speed_factor: f64,
    reverse: bool,
) -> SubtitleTrack {
    let change_speed = (speed_factor - 1.0).abs() > 0.01;
    if !change_speed && !reverse {
        return track.clone();
    }
    if !reverse {
        let mut out = track.clone_without_history();
        out.convert_fps_drift(1.0, speed_factor);
        return out;
    }

    // Reverse cue timings against `orig_dur`, then scale by `1 / speed_factor`.
    let dur_us = orig_dur.0.max(0);
    let inv_speed = 1.0 / speed_factor;
    let mut out = SubtitleTrack::new(track.format);
    out.title = track.title.clone();
    out.language = track.language.clone();
    for cue in track.cues() {
        let rev_start = dur_us.saturating_sub(cue.end.0).max(0);
        let rev_end = dur_us.saturating_sub(cue.start.0).max(rev_start + 10_000);
        let new_start = TimestampUs(((rev_start as f64) * inv_speed).round().max(0.0) as i64);
        let new_end = TimestampUs(
            ((rev_end as f64) * inv_speed)
                .round()
                .max((new_start.0 + 10_000) as f64) as i64,
        );
        if let Ok(new_id) = out.add_cue(new_start, new_end, &cue.text)
            && let Some(ref tr) = cue.translation
        {
            let _ = out.update_cue_translation(new_id, Some(tr.clone()));
        }
    }
    out
}

fn adjust_chapters_for_speed_reverse(
    chapters: &[Chapter],
    orig_dur: TimestampUs,
    speed_factor: f64,
    reverse: bool,
) -> Vec<Chapter> {
    let change_speed = (speed_factor - 1.0).abs() > 0.01;
    if (!change_speed && !reverse) || chapters.is_empty() {
        return chapters.to_vec();
    }
    let dur_us = orig_dur.0.max(0);
    let inv_speed = 1.0 / speed_factor;
    let mut out: Vec<Chapter> = chapters
        .iter()
        .filter_map(|ch| {
            let (s0, e0) = if reverse {
                (
                    dur_us.saturating_sub(ch.end.0).max(0),
                    dur_us.saturating_sub(ch.start.0).max(0),
                )
            } else {
                (ch.start.0.max(0), ch.end.0.max(0))
            };
            let ns = TimestampUs(((s0 as f64) * inv_speed).round().max(0.0) as i64);
            let ne = TimestampUs(((e0 as f64) * inv_speed).round().max(0.0) as i64);
            (ne > ns).then(|| Chapter {
                title: ch.title.clone(),
                start: ns,
                end: ne,
            })
        })
        .collect();
    out.sort_by_key(|c| c.start);
    out
}

fn build_container_h264_or_vp9_args(
    dest: &Path,
    backend: HwEncodeBackend,
    crf: u32,
    target_bitrate_kbps: Option<u32>,
) -> Vec<String> {
    if output_ext(dest).eq_ignore_ascii_case("webm") {
        let mut args = vec!["-c:v".into(), "libvpx-vp9".into()];
        if let Some(kbps) = target_bitrate_kbps {
            args.extend(["-b:v".into(), format!("{kbps}k")]);
        } else {
            args.extend([
                "-crf".into(),
                crf.clamp(18, 36).to_string(),
                "-b:v".into(),
                "0".into(),
            ]);
        }
        args.extend([
            "-deadline".into(),
            "good".into(),
            "-cpu-used".into(),
            "4".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ]);
        args
    } else {
        build_h264_encode_args(backend, crf, target_bitrate_kbps)
    }
}

fn build_container_audio_args(dest: &Path, is_prores: bool, bitrate: &str) -> Vec<String> {
    if is_prores {
        vec!["-c:a".into(), "pcm_s16le".into()]
    } else if output_ext(dest).eq_ignore_ascii_case("webm") {
        vec![
            "-c:a".into(),
            "libopus".into(),
            "-b:a".into(),
            bitrate.into(),
        ]
    } else {
        vec!["-c:a".into(), "aac".into(), "-b:a".into(), bitrate.into()]
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_unified_video_render(
    tools: &ToolPaths,
    input_path: &Path,
    output_path: &Path,
    req: &ExportRequest,
    video_fx_graph: Option<&str>,
    speed_factor: f64,
    burn_sub: Option<&SubtitleTrack>,
    hw_enc: DetectedHwEncoders,
    duration: TimestampUs,
    has_audio: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let res = run_unified_video_render_once(
        tools,
        input_path,
        output_path,
        req,
        video_fx_graph,
        speed_factor,
        burn_sub,
        hw_enc,
        duration,
        has_audio,
        cancel_rx,
    )
    .await;
    if hw_enc.has_gpu() && matches!(res, Err(MediaEngineError::ProcessFailed { .. })) {
        tracing::warn!(
            preset = req.export_preset.short_label(),
            gpu = %hw_enc.summary_badge(),
            "GPU hardware video render failed; transparently retrying on CPU"
        );
        return run_unified_video_render_once(
            tools,
            input_path,
            output_path,
            req,
            video_fx_graph,
            speed_factor,
            burn_sub,
            DetectedHwEncoders {
                cpu_av1: hw_enc.cpu_av1,
                ..DetectedHwEncoders::default()
            },
            duration,
            has_audio,
            cancel_rx,
        )
        .await;
    }
    res
}

#[allow(clippy::too_many_arguments)]
async fn run_unified_video_render_once(
    tools: &ToolPaths,
    input_path: &Path,
    output_path: &Path,
    req: &ExportRequest,
    video_fx_graph: Option<&str>,
    speed_factor: f64,
    burn_sub: Option<&SubtitleTrack>,
    hw_enc: DetectedHwEncoders,
    duration: TimestampUs,
    has_audio: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    // Always write to a sibling temp file first so cancellation/failure never leaves a corrupt output.
    let mut tmp_out_guard = TempFileGuard::new(sibling_temp_output(output_path));
    let dest = tmp_out_guard.path();
    let preset = req.export_preset;
    let is_anim = preset.is_image_animation();

    let mut tmp_ass_guard: Option<TempFileGuard> = None;
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input_path);

    if let Some(ref wm) = req.watermark {
        cmd.arg("-i").arg(&wm.image_path);
    }

    // Build single unified `-filter_complex` chain over `[0:v:0]` in exact visual order:
    // 1) Freeform crop / privacy blur -> 2) Speed/Reverse -> 3) 9:16 Shorts -> 4) Watermark
    // -> 5) Burn-in ASS captions -> 6) HDR->SDR / scale / fades -> 7) Preset tail (Discord/GIF/WebP).
    let mut stages: Vec<String> = Vec::new();
    let mut cur_v = "0:v:0".to_string();

    if let Some(fx) = video_fx_graph {
        stages.push(fx.to_string());
        cur_v = "vfx".to_string();
    }

    let (spd_vf, spd_af) = build_speed_reverse_filters(speed_factor, req.reverse, true, has_audio);
    if let Some(ref vf) = spd_vf {
        stages.push(format!("[{cur_v}]{vf}[vspd]"));
        cur_v = "vspd".to_string();
    }

    if preset == ExportPreset::Shorts9x16 {
        let shorts_vf = build_shorts_9x16_filter(req.shorts_crop_x);
        stages.push(format!("[{cur_v}]{shorts_vf}[v916]"));
        cur_v = "v916".to_string();
    }

    if let Some(ref wm) = req.watermark {
        let wm_fg = build_watermark_filter_complex(wm)
            .replacen("[0:v]", &format!("[{cur_v}]"), 1)
            .replacen("[vout]", "[vwm]", 1);
        stages.push(wm_fg);
        cur_v = "vwm".to_string();
    }

    if let Some(sub_track) = burn_sub {
        let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ass_path =
            std::env::temp_dir().join(format!("snipmux_burn_{}_{uid}.ass", std::process::id()));
        tokio::fs::write(
            &ass_path,
            sub_track
                .to_styled_ass_with_custom(req.caption_style, req.custom_caption_style.as_ref())
                .as_bytes(),
        )
        .await?;
        let escaped = escape_ffmpeg_filter_path(&ass_path);
        tmp_ass_guard = Some(TempFileGuard::new(ass_path));
        stages.push(format!("[{cur_v}]ass=filename='{escaped}'[vsub]"));
        cur_v = "vsub".to_string();
    }

    let extra_vf = build_video_transcode_filter(
        &req.transcode,
        preset == ExportPreset::CustomTranscode,
        duration,
    );
    if let Some(ref ef) = extra_vf {
        stages.push(format!("[{cur_v}]{ef}[vpost]"));
        cur_v = "vpost".to_string();
    }

    let discord_video_kbps = if preset == ExportPreset::Discord10MB {
        let audio_kbps = if has_audio { 96 } else { 0 };
        Some(compute_target_video_bitrate_kbps(
            9_500_000, duration, audio_kbps,
        ))
    } else {
        None
    };

    if let Some(kbps) = discord_video_kbps
        && kbps < 900
    {
        stages.push(format!(
            "[{cur_v}]scale='min(1280,iw)':-2:flags=lanczos[vdisc]"
        ));
        cur_v = "vdisc".to_string();
    }

    if preset == ExportPreset::AnimatedWebp {
        stages.push(format!(
            "[{cur_v}]fps=15,scale='min(720,iw)':-1:flags=lanczos[vwebp]"
        ));
        cur_v = "vwebp".to_string();
    } else if preset == ExportPreset::AnimatedGif {
        stages.push(format!(
            "[{cur_v}]fps=12,scale='min(640,iw)':-1:flags=lanczos,split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3[vgif]"
        ));
        cur_v = "vgif".to_string();
    }

    if !stages.is_empty() {
        let fc = stages.join(";");
        cmd.args(["-filter_complex", &fc, "-map", &format!("[{cur_v}]")]);
    } else {
        cmd.args(["-map", "0:v:0"]);
    }

    // Stream mapping for audio & subtitles
    if is_anim {
        cmd.args(["-an", "-sn"]);
    } else {
        if has_audio {
            cmd.args(["-map", "0:a?"]);
        }
        if burn_sub.is_some() {
            cmd.arg("-sn");
        } else if !matches!(preset, ExportPreset::Discord10MB | ExportPreset::Shorts9x16) {
            cmd.args(["-map", "0:s?"]);
        }
    }

    // Video encoder selection
    match preset {
        ExportPreset::AnimatedGif => {
            cmd.args(["-loop", "0"]);
        }
        ExportPreset::AnimatedWebp => {
            cmd.args([
                "-c:v",
                "libwebp",
                "-lossless",
                "0",
                "-q:v",
                "75",
                "-loop",
                "0",
                "-preset",
                "default",
            ]);
        }
        ExportPreset::Discord10MB => {
            let kbps = discord_video_kbps.unwrap_or(1_500);
            let enc_args = build_container_h264_or_vp9_args(dest, hw_enc.h264, 23, Some(kbps));
            cmd.args(&enc_args);
        }
        ExportPreset::HevcArchive => {
            let enc_args = build_hevc_encode_args_with_bitrate(hw_enc.hevc, 24, None);
            cmd.args(&enc_args);
        }
        ExportPreset::Shorts9x16 => {
            let enc_args = build_container_h264_or_vp9_args(dest, hw_enc.h264, 19, None);
            cmd.args(&enc_args);
        }
        ExportPreset::CustomTranscode => {
            let kbps = req.transcode.target_bitrate_kbps();
            let enc_args = match req.transcode.codec {
                VideoCodecChoice::H264 => {
                    build_container_h264_or_vp9_args(dest, hw_enc.h264, req.transcode.crf, kbps)
                }
                VideoCodecChoice::Hevc => {
                    build_hevc_encode_args_with_bitrate(hw_enc.hevc, req.transcode.crf, kbps)
                }
                VideoCodecChoice::Av1 => {
                    build_av1_encode_args(hw_enc.av1, hw_enc.cpu_av1, req.transcode.crf, kbps)
                }
                VideoCodecChoice::ProRes422 => build_prores_encode_args(),
            };
            cmd.args(&enc_args);
        }
        ExportPreset::LosslessCopy => {
            let enc_args = build_container_h264_or_vp9_args(dest, hw_enc.h264, 18, None);
            cmd.args(&enc_args);
        }
        ExportPreset::AudioOnly(_) => return Ok(()),
    }

    // Audio encoder & filter selection (combines speed/reverse + fades in the same pass)
    if !is_anim {
        let extra_af = if has_audio {
            build_audio_fade_filter(
                req.transcode.fade_in_ms,
                req.transcode.fade_out_ms,
                duration,
            )
        } else {
            None
        };
        let combined_af = match (spd_af, extra_af) {
            (Some(a), Some(b)) => Some(format!("{a},{b}")),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        if preset == ExportPreset::Discord10MB {
            if has_audio {
                if let Some(ref af) = combined_af {
                    cmd.args(["-af", af]);
                }
                cmd.args(["-c:a", "aac", "-b:a", "96k", "-ac", "2"]);
            }
        } else if let Some(ref af) = combined_af {
            let is_prores = preset == ExportPreset::CustomTranscode
                && req.transcode.codec == VideoCodecChoice::ProRes422;
            cmd.args(["-af", af])
                .args(build_container_audio_args(dest, is_prores, "192k"));
        } else if has_audio {
            cmd.args(["-c:a", "copy"]);
        }

        if burn_sub.is_none()
            && !matches!(preset, ExportPreset::Discord10MB | ExportPreset::Shorts9x16)
        {
            cmd.args(["-c:s", "copy"]);
        }
        if is_mp4_family(dest) {
            cmd.args(["-movflags", "+faststart"]);
        }
    }

    cmd.arg(dest).stdout(Stdio::null()).stderr(Stdio::piped());

    run_ffmpeg_cancellable(cmd, "video render pass failed", cancel_rx).await?;
    drop(tmp_ass_guard);
    replace_file(tmp_out_guard.path(), output_path).await?;
    tmp_out_guard.disarm();
    Ok(())
}

async fn apply_audio_only_export(
    tools: &ToolPaths,
    input_path: &Path,
    output_path: &Path,
    format: AudioExportFormat,
    audio_plan: Option<&AudioFilterPlan>,
    speed_reverse_af: Option<&str>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(output_path));
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input_path)
        .args(["-vn", "-sn"]);

    if let Some(plan) = audio_plan {
        if let Some(spd_af) = speed_reverse_af
            && let Some(first_pad) = plan.output_pads.first()
        {
            let chained = format!("{};{first_pad}{spd_af}[aout_spd]", plan.filter_complex);
            cmd.args(["-filter_complex", &chained, "-map", "[aout_spd]"]);
        } else {
            cmd.args(["-filter_complex", &plan.filter_complex]);
            if let Some(first_pad) = plan.output_pads.first() {
                cmd.args(["-map", first_pad]);
            }
        }
    } else {
        cmd.args(["-map", "0:a:0"]);
        if let Some(spd_af) = speed_reverse_af {
            cmd.args(["-af", spd_af]);
        }
    }

    match format {
        AudioExportFormat::Mp3 => {
            cmd.args(["-c:a", "libmp3lame", "-q:a", "2"]);
        }
        AudioExportFormat::Wav => {
            cmd.args(["-c:a", "pcm_s16le"]);
        }
        AudioExportFormat::Flac => {
            cmd.args([
                "-c:a",
                "flac",
                "-compression_level",
                "5",
                "-frame_size",
                "4096",
            ]);
        }
        AudioExportFormat::M4a => {
            cmd.args(["-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"]);
        }
    }

    cmd.arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    run_ffmpeg_cancellable(cmd, "audio-only export failed", cancel_rx).await?;
    replace_file(tmp_guard.path(), output_path).await?;
    tmp_guard.disarm();
    Ok(())
}

async fn apply_audio_speed_reverse(
    tools: &ToolPaths,
    clip_path: &Path,
    speed_factor: f64,
    reverse: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let (_, Some(af)) = build_speed_reverse_filters(speed_factor, reverse, false, true) else {
        return Ok(());
    };
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(clip_path));
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(clip_path)
        .args(["-map", "0:a?", "-af", &af])
        .args(build_container_audio_args(clip_path, false, "192k"));
    if is_mp4_family(clip_path) {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    run_ffmpeg_cancellable(cmd, "audio speed/reverse failed", cancel_rx).await?;
    replace_file(tmp_guard.path(), clip_path).await?;
    tmp_guard.disarm();
    Ok(())
}

async fn apply_audio_processing_filter(
    tools: &ToolPaths,
    clip_path: &Path,
    plan: &AudioFilterPlan,
    has_video: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(clip_path));
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(clip_path)
        .args(["-filter_complex", &plan.filter_complex]);

    if has_video {
        cmd.args(["-map", "0:v:0"]);
    }
    for pad in &plan.output_pads {
        cmd.args(["-map", pad]);
    }
    cmd.args(["-map", "0:s?"]);
    if has_video {
        cmd.args(["-c:v", "copy"]);
    }
    let ext = output_ext(clip_path).to_ascii_lowercase();
    if ext == "webm" {
        cmd.args(["-c:a", "libopus", "-b:a", "160k"]);
    } else {
        cmd.args(["-c:a", "aac", "-b:a", "192k"]);
    }
    cmd.args(["-c:s", "copy"]);
    if is_mp4_family(clip_path) {
        cmd.args(["-movflags", "+faststart"]);
    }

    cmd.arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    run_ffmpeg_cancellable(cmd, "audio processing filter failed", cancel_rx).await?;
    replace_file(tmp_guard.path(), clip_path).await?;
    tmp_guard.disarm();
    Ok(())
}

/// Builds FFmpeg video (`-vf`) and audio (`-af`) filter strings for speed/timelapse (`0.25×–8×`)
/// and/or playback reversal (`reverse` / `areverse`), safely chaining `atempo` stages in `[0.5, 2.0]`.
pub fn build_speed_reverse_filters(
    speed_factor: f64,
    reverse: bool,
    has_video: bool,
    has_audio: bool,
) -> (Option<String>, Option<String>) {
    let speed = if speed_factor.is_finite() {
        speed_factor.clamp(0.25, 8.0)
    } else {
        1.0
    };
    let change_speed = (speed - 1.0).abs() > 0.01;
    let vf = if has_video && (change_speed || reverse) {
        let mut parts = Vec::new();
        if change_speed {
            parts.push(format!("setpts=(PTS-STARTPTS)/{speed:.4}"));
        }
        if reverse {
            parts.push("reverse".to_string());
        }
        Some(parts.join(","))
    } else {
        None
    };

    let af = if has_audio && (change_speed || reverse) {
        let mut parts = Vec::new();
        if change_speed {
            let mut rem = speed;
            while rem > 2.0 + 1e-4 {
                parts.push("atempo=2.0".to_string());
                rem /= 2.0;
            }
            while rem < 0.5 - 1e-4 {
                parts.push("atempo=0.5".to_string());
                rem /= 0.5;
            }
            parts.push(format!("atempo={rem:.4}"));
        }
        if reverse {
            parts.push("areverse".to_string());
        }
        Some(parts.join(","))
    } else {
        None
    };
    (vf, af)
}

/// Builds the FFmpeg `-vf` filtergraph for vertical 9:16 Shorts/Reels/TikTok reframing,
/// applying normalized horizontal offset `offset_x` in `[-1.0, 1.0]` (`0.0` = centered).
pub fn build_shorts_9x16_filter(offset_x: f32) -> String {
    let clamped = if offset_x.is_finite() {
        offset_x.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let frac = (0.5 + clamped * 0.5).clamp(0.0, 1.0);
    format!(
        "crop='min(iw,ih*9/16)':'min(ih,iw*16/9)':'(iw-ow)*{frac:.4}':'(ih-oh)/2',scale=1080:1920:force_original_aspect_ratio=decrease,pad=1080:1920:(ow-iw)/2:(oh-ih)/2,setsar=1"
    )
}

/// Formats an FFmpeg `-disposition` flag string from optional `default`/`forced` overrides.
fn format_disposition_arg(is_default: Option<bool>, is_forced: Option<bool>) -> Option<String> {
    let mut parts = String::new();
    match is_default {
        Some(true) => parts.push_str("+default"),
        Some(false) => parts.push_str("-default"),
        None => {}
    }
    match is_forced {
        Some(true) => parts.push_str("+forced"),
        Some(false) => parts.push_str("-forced"),
        None => {}
    }
    if parts.is_empty() { None } else { Some(parts) }
}

/// Unified single-pass lossless `-c copy` post-mux combining:
/// - per-stream sync offsets (`-itsoffset`), track language/title metadata, and `default`/`forced` dispositions,
/// - external audio/subtitle/video files,
/// - global container tags, display-matrix rotation, and chapter markers (`FFMETADATA1`),
/// - container cover art thumbnail (`attached_pic` / MKV `-attach`).
#[allow(clippy::too_many_arguments)]
async fn apply_lossless_post_mux(
    tools: &ToolPaths,
    clip_path: &Path,
    selected_streams: &[usize],
    source_stream_kinds: &HashMap<usize, TrackKind>,
    stream_overrides: &BTreeMap<usize, StreamMetadataOverride>,
    external_tracks: &[ExternalTrack],
    audio_was_mixed: bool,
    clip_duration: TimestampUs,
    metadata: &ContainerMetadata,
    chapters: &[Chapter],
    has_video: bool,
    cover_jpg: Option<&Path>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    for ext in external_tracks {
        if !ext.path.exists() {
            return Err(MediaEngineError::InvalidExport(format!(
                "external track file not found: {}",
                ext.path.display()
            )));
        }
    }

    let has_stream_overrides = stream_overrides
        .iter()
        .any(|(src_idx, ovr)| selected_streams.contains(src_idx) && !ovr.is_empty());
    let ext_lc = output_ext(clip_path).to_ascii_lowercase();
    let mp4_target = is_mp4_family(clip_path);
    let is_mkv = ext_lc == "mkv";
    let is_webm = ext_lc == "webm";
    let need_ffmeta = metadata.has_text_tags() || !chapters.is_empty();
    let need_rotation = has_video && metadata.rotation != Rotation::Deg0;

    let mut tmp_out = TempFileGuard::new(sibling_temp_output(clip_path));
    let mut meta_guard: Option<TempFileGuard> = None;

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);

    // Fast path when only metadata / rotation / chapters / MKV cover art are requested (no stream probe needed!).
    if !has_stream_overrides && external_tracks.is_empty() && (cover_jpg.is_none() || is_mkv) {
        if need_rotation {
            cmd.args([
                "-display_rotation:v:0",
                &metadata.rotation.degrees().to_string(),
            ]);
        }
        cmd.arg("-i").arg(clip_path);

        if need_ffmeta {
            let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let meta_path = std::env::temp_dir()
                .join(format!("snipmux_ffmeta_{}_{uid}.txt", std::process::id()));
            let body = serialize_ffmetadata(metadata, chapters);
            tokio::fs::write(&meta_path, body.as_bytes()).await?;
            cmd.arg("-i").arg(&meta_path);
            meta_guard = Some(TempFileGuard::new(meta_path));
        }

        cmd.args(["-map", "0"]);
        if need_ffmeta {
            cmd.args(["-map_metadata", "1"]);
            if !chapters.is_empty() {
                cmd.args(["-map_chapters", "1"]);
            }
        }
        cmd.args(["-c", "copy"]);
        if let Some(cover) = cover_jpg
            && is_mkv
        {
            cmd.arg("-attach").arg(cover).args([
                "-metadata:s:t",
                "mimetype=image/jpeg",
                "-metadata:s:t",
                "filename=cover.jpg",
            ]);
        }
        if mp4_target {
            cmd.args(["-movflags", "+faststart"]);
        }

        cmd.arg(tmp_out.path())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        run_ffmpeg_cancellable(cmd, "lossless container remux failed", cancel_rx).await?;
        drop(meta_guard);
        replace_file(tmp_out.path(), clip_path).await?;
        tmp_out.disarm();
        return Ok(());
    }

    // Header-only stream probe (never scans packets!) to resolve exact stream mapping.
    let probed = probe_streams_only_ffprobe(tools, clip_path).await?;

    if need_rotation {
        cmd.args([
            "-display_rotation:v:0",
            &metadata.rotation.degrees().to_string(),
        ]);
    }
    cmd.arg("-i").arg(clip_path);
    let mut next_input_idx: usize = 1;

    // Group selected source streams by `TrackKind` so overrides match surviving clip streams accurately
    // even when audio came before video or earlier passes reordered/dropped streams!
    let selected_by_kind = |kind: TrackKind| -> Vec<usize> {
        selected_streams
            .iter()
            .copied()
            .filter(|idx| source_stream_kinds.get(idx) == Some(&kind))
            .collect()
    };
    let sel_videos = selected_by_kind(TrackKind::Video);
    let sel_audios = selected_by_kind(TrackKind::Audio);
    let sel_subs = selected_by_kind(TrackKind::Subtitle);

    struct StreamPlan {
        map_input_idx: usize,
        map_spec: String,
        is_video: bool,
        codec_override: Option<&'static str>,
        title: String,
        language: String,
        is_default: Option<bool>,
        is_forced: Option<bool>,
    }

    let mut plans: Vec<StreamPlan> =
        Vec::with_capacity(probed.tracks.len() + external_tracks.len());
    let mut vid_seen = 0usize;
    let mut aud_seen = 0usize;
    let mut sub_seen = 0usize;

    for (clip_idx, track) in probed.tracks.iter().enumerate() {
        let matched_src_idx: Option<usize> = match track.kind {
            TrackKind::Video => {
                let s = sel_videos.get(vid_seen).copied();
                vid_seen += 1;
                s
            }
            TrackKind::Audio => {
                let s = if audio_was_mixed {
                    None
                } else {
                    sel_audios.get(aud_seen).copied()
                };
                aud_seen += 1;
                s
            }
            TrackKind::Subtitle => {
                let s = sel_subs.get(sub_seen).copied();
                sub_seen += 1;
                s
            }
            TrackKind::Data | TrackKind::Other => {
                if source_stream_kinds.is_empty() {
                    selected_streams.get(clip_idx).copied()
                } else {
                    None
                }
            }
        };

        let ovr = matched_src_idx.and_then(|src_idx| stream_overrides.get(&src_idx));
        let map_input_idx = if let Some(o) = ovr
            && o.delay_ms != 0
        {
            let secs = StreamMetadataOverride::clamp_delay_ms(o.delay_ms) as f64 / 1_000.0;
            cmd.args(["-itsoffset", &format!("{secs:.3}")]);
            if need_rotation && track.kind == TrackKind::Video {
                cmd.args([
                    "-display_rotation:v:0",
                    &metadata.rotation.degrees().to_string(),
                ]);
            }
            cmd.arg("-i").arg(clip_path);
            let idx = next_input_idx;
            next_input_idx += 1;
            idx
        } else {
            0
        };

        plans.push(StreamPlan {
            map_input_idx,
            map_spec: clip_idx.to_string(),
            is_video: track.kind == TrackKind::Video,
            codec_override: None,
            title: ovr.map(|o| o.title.trim().to_string()).unwrap_or_default(),
            language: ovr
                .map(|o| o.language.trim().to_ascii_lowercase())
                .unwrap_or_default(),
            is_default: ovr.and_then(|o| o.is_default),
            is_forced: ovr.and_then(|o| o.is_forced),
        });
    }

    for ext in external_tracks {
        let clamped_delay_ms = StreamMetadataOverride::clamp_delay_ms(ext.delay_ms);
        if clamped_delay_ms != 0 {
            let secs = clamped_delay_ms as f64 / 1_000.0;
            cmd.args(["-itsoffset", &format!("{secs:.3}")]);
        }
        // Bound external audio length to the exported clip duration (accounting for positive delay so
        // delayed background audio doesn't extend output duration beyond `clip_duration`).
        if ext.kind == ExternalTrackKind::Audio && clip_duration > TimestampUs::ZERO {
            let pos_delay_us = clamped_delay_ms.max(0).saturating_mul(1_000);
            let remaining_us = clip_duration.0.saturating_sub(pos_delay_us).max(100_000);
            cmd.args([
                "-t",
                &format!("{:.6}", TimestampUs(remaining_us).as_secs_f64()),
            ]);
        }
        cmd.arg("-i").arg(&ext.path);
        let in_idx = next_input_idx;
        next_input_idx += 1;

        let ext_file_ext = output_ext(&ext.path).to_ascii_lowercase();
        let codec_override = match ext.kind {
            ExternalTrackKind::Subtitle if mp4_target => Some("mov_text"),
            ExternalTrackKind::Subtitle if is_webm => Some("webvtt"),
            ExternalTrackKind::Audio
                if mp4_target
                    && matches!(ext_file_ext.as_str(), "wav" | "ogg" | "opus" | "aiff") =>
            {
                Some("aac")
            }
            ExternalTrackKind::Audio
                if is_webm && !matches!(ext_file_ext.as_str(), "opus" | "ogg" | "webm") =>
            {
                Some("libopus")
            }
            _ => None,
        };

        plans.push(StreamPlan {
            map_input_idx: in_idx,
            map_spec: ext.kind.map_spec().to_string(),
            is_video: ext.kind == ExternalTrackKind::Video,
            codec_override,
            title: ext.title.trim().to_string(),
            language: ext.language.trim().to_ascii_lowercase(),
            is_default: ext.is_default.then_some(true),
            is_forced: ext.is_forced.then_some(true),
        });
    }

    let meta_input_idx = if need_ffmeta {
        let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let meta_path =
            std::env::temp_dir().join(format!("snipmux_ffmeta_{}_{uid}.txt", std::process::id()));
        let body = serialize_ffmetadata(metadata, chapters);
        tokio::fs::write(&meta_path, body.as_bytes()).await?;
        cmd.arg("-i").arg(&meta_path);
        meta_guard = Some(TempFileGuard::new(meta_path));
        let idx = next_input_idx;
        next_input_idx += 1;
        Some(idx)
    } else {
        None
    };

    let mp4_cover_input_idx = if let Some(cover) = cover_jpg
        && !is_mkv
    {
        cmd.arg("-i").arg(cover);
        let idx = next_input_idx;
        next_input_idx += 1;
        Some(idx)
    } else {
        None
    };
    let _ = next_input_idx;

    for plan in &plans {
        cmd.args(["-map", &format!("{}:{}", plan.map_input_idx, plan.map_spec)]);
    }
    let out_video_count = plans.iter().filter(|p| p.is_video).count();
    if let Some(cover_in) = mp4_cover_input_idx {
        cmd.args(["-map", &format!("{cover_in}:v:0")]);
    }
    if let Some(meta_in) = meta_input_idx {
        cmd.args(["-map_metadata", &meta_in.to_string()]);
        if !chapters.is_empty() {
            cmd.args(["-map_chapters", &meta_in.to_string()]);
        }
    }

    cmd.args(["-c", "copy"]);
    for (out_idx, plan) in plans.iter().enumerate() {
        if let Some(codec) = plan.codec_override {
            cmd.args([&format!("-c:{out_idx}"), codec]);
            if matches!(codec, "aac" | "libopus") {
                cmd.args([&format!("-b:{out_idx}"), "192k"]);
            }
        }
        if !plan.language.is_empty() {
            cmd.args([
                &format!("-metadata:s:{out_idx}"),
                &format!("language={}", plan.language),
            ]);
        }
        if !plan.title.is_empty() {
            cmd.args([
                &format!("-metadata:s:{out_idx}"),
                &format!("title={}", plan.title),
            ]);
        }
        if let Some(disp) = format_disposition_arg(plan.is_default, plan.is_forced) {
            cmd.args([&format!("-disposition:{out_idx}"), &disp]);
        }
    }

    if mp4_cover_input_idx.is_some() {
        cmd.args([
            &format!("-c:v:{out_video_count}"),
            "mjpeg",
            &format!("-disposition:v:{out_video_count}"),
            "attached_pic",
        ]);
    } else if let Some(cover) = cover_jpg
        && is_mkv
    {
        cmd.arg("-attach").arg(cover).args([
            "-metadata:s:t",
            "mimetype=image/jpeg",
            "-metadata:s:t",
            "filename=cover.jpg",
        ]);
    }

    if mp4_target {
        cmd.args(["-movflags", "+faststart"]);
    }

    cmd.arg(tmp_out.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    run_ffmpeg_cancellable(cmd, "lossless stream/external-track mux failed", cancel_rx).await?;
    drop(meta_guard);
    replace_file(tmp_out.path(), clip_path).await?;
    tmp_out.disarm();
    Ok(())
}

/// Losslessly demuxes every video, audio, and subtitle stream from `info` into individual files
/// inside `output_dir` using `-c copy` (converting MP4 `mov_text` to `.srt` automatically).
pub async fn demux_all_tracks(
    tools: &ToolPaths,
    info: &MediaInfo,
    output_dir: &Path,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    let demuxable: Vec<_> = info
        .tracks
        .iter()
        .filter(|t| {
            matches!(
                t.kind,
                TrackKind::Video | TrackKind::Audio | TrackKind::Subtitle
            )
        })
        .collect();
    if demuxable.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no video, audio, or subtitle tracks found to demux".into(),
        ));
    }
    tokio::fs::create_dir_all(output_dir).await?;

    let stem = info
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let mut outputs = Vec::with_capacity(demuxable.len());

    for track in demuxable {
        if *cancel_rx.borrow() {
            return Err(MediaEngineError::Cancelled);
        }
        let kind_label = match track.kind {
            TrackKind::Video => "video",
            TrackKind::Audio => "audio",
            TrackKind::Subtitle => "sub",
            TrackKind::Data | TrackKind::Other => "data",
        };
        let lang_suffix = track
            .language
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric()))
            .map(|l| format!("_{}", l.to_ascii_lowercase()))
            .unwrap_or_default();
        let codec_lower = track.codec_name.to_ascii_lowercase();
        let is_mp4_text_sub = track.kind == TrackKind::Subtitle
            && matches!(codec_lower.as_str(), "mov_text" | "tx3g" | "text");
        let ext = if is_mp4_text_sub {
            "srt"
        } else {
            demux_extension_for_track(track.kind, &track.codec_name)
        };
        let out_path = output_dir.join(format!(
            "{stem}_track{:02}_{kind_label}{lang_suffix}.{ext}",
            track.index
        ));

        let mut cmd = configure_command(&tools.ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
            .arg("-i")
            .arg(&info.path)
            .args(["-map", &format!("0:{}", track.index)]);

        if is_mp4_text_sub {
            cmd.args(["-c:s", "srt"]);
        } else {
            cmd.args(["-c", "copy"]);
        }
        if matches!(ext, "mp4" | "m4a" | "mov") {
            cmd.args(["-movflags", "+faststart"]);
        }

        let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&out_path));
        cmd.arg(tmp_guard.path())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let fallback_err = format!("failed to demux track #{}", track.index);
        run_ffmpeg_cancellable(cmd, &fallback_err, cancel_rx).await?;
        replace_file(tmp_guard.path(), &out_path).await?;
        tmp_guard.disarm();
        outputs.push(out_path);
    }

    Ok(outputs)
}

fn subtitle_status_label(mode: SubtitleExportMode) -> &'static str {
    match mode {
        SubtitleExportMode::Sidecar(_) => "Writing remapped subtitle sidecar",
        SubtitleExportMode::SoftMux => "Soft-muxing subtitles losslessly",
        SubtitleExportMode::BurnIn => "Burning subtitles into video",
        SubtitleExportMode::None => "",
    }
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

pub(crate) fn sibling_temp_output(final_output: &Path) -> PathBuf {
    let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let parent = final_output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ext = output_ext(final_output);
    parent.join(format!(".snipmux_out_{}_{uid}.{ext}", std::process::id()))
}

fn deduplicate_output_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen: HashSet<String> = HashSet::with_capacity(paths.len());
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let key_of = |cand: &Path| -> String {
            #[cfg(windows)]
            {
                cand.to_string_lossy().to_ascii_lowercase()
            }
            #[cfg(not(windows))]
            {
                cand.to_string_lossy().into_owned()
            }
        };
        if seen.insert(key_of(&p)) {
            out.push(p);
            continue;
        }
        let parent = p.parent().unwrap_or_else(|| Path::new("."));
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
        let ext = output_ext(&p);
        let mut n = 2usize;
        loop {
            let cand = parent.join(format!("{stem}_{n}.{ext}"));
            if seen.insert(key_of(&cand)) {
                out.push(cand);
                break;
            }
            n += 1;
        }
    }
    out
}

async fn run_stream_copy_export(
    tools: &ToolPaths,
    req: &ExportRequest,
    progress_scale: f32,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    max_parallelism: Option<usize>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if req.segments.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no enabled segments selected for export".into(),
        ));
    }

    let total_segments = req.segments.len();

    // Fast path: 1 segment -> direct lossless `-c copy` via sibling temp file.
    if total_segments == 1 {
        let seg = &req.segments[0];
        let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&req.output));
        let tx = progress_tx.clone();
        run_single_segment_cut(
            tools,
            &req.input,
            tmp_guard.path(),
            seg.effective_start,
            seg.effective_duration(),
            &req.selected_streams,
            &req.smart_cut_hints,
            true,
            move |local_frac| {
                let _ = tx.send(ExportProgress {
                    fraction: (local_frac * progress_scale).clamp(0.0, 0.999),
                    current_segment: 1,
                    total_segments: 1,
                    status: "Stream-copying segment 1/1...".into(),
                });
            },
            cancel_rx,
        )
        .await?;
        replace_file(tmp_guard.path(), &req.output).await?;
        tmp_guard.disarm();
        return Ok(vec![req.output.clone()]);
    }

    match req.mode {
        ExportMode::Separate => {
            let raw_paths: Vec<PathBuf> = req
                .segments
                .iter()
                .enumerate()
                .map(|(idx, seg)| {
                    build_segment_output_path(
                        &req.output,
                        &req.filename_template,
                        idx + 1,
                        &seg.label,
                        seg.effective_start,
                        seg.effective_end,
                    )
                })
                .collect();
            let seg_paths = deduplicate_output_paths(raw_paths);
            for seg_path in &seg_paths {
                if paths_refer_to_same_file(&req.input, seg_path) {
                    return Err(MediaEngineError::InvalidExport(
                        "segment output path would overwrite source input file".into(),
                    ));
                }
            }

            let max_workers = export_parallelism(total_segments, max_parallelism);
            let sem = Arc::new(Semaphore::new(max_workers));
            let (abort_tx, shared_cancel) = spawn_cancel_bridge(cancel_rx.clone());
            let agg = ParallelProgress::new(
                total_segments,
                0.0,
                progress_scale,
                "Stream-copying segments in parallel",
                progress_tx,
            );
            let mut set: JoinSet<Result<(usize, PathBuf), MediaEngineError>> = JoinSet::new();

            for (idx, (seg, seg_path)) in req.segments.iter().zip(seg_paths).enumerate() {
                let sem_c = sem.clone();
                let tools_c = tools.clone();
                let input_c = req.input.clone();
                let streams_c = req.selected_streams.clone();
                let hints_c = req.smart_cut_hints.clone();
                let start = seg.effective_start;
                let dur = seg.effective_duration();
                let mut task_cancel = shared_cancel.clone();
                let agg_c = agg.clone();

                set.spawn(async move {
                    let _permit = sem_c
                        .acquire_owned()
                        .await
                        .map_err(|_| MediaEngineError::Cancelled)?;
                    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&seg_path));
                    let agg_prog = agg_c.clone();
                    run_single_segment_cut(
                        &tools_c,
                        &input_c,
                        tmp_guard.path(),
                        start,
                        dur,
                        &streams_c,
                        &hints_c,
                        true,
                        move |f| agg_prog.update(idx, f),
                        &mut task_cancel,
                    )
                    .await?;
                    replace_file(tmp_guard.path(), &seg_path).await?;
                    tmp_guard.disarm();
                    agg_c.mark_done(idx);
                    Ok((idx, seg_path))
                });
            }

            let mut outputs: Vec<Option<PathBuf>> = vec![None; total_segments];
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok(Ok((idx, path))) => outputs[idx] = Some(path),
                    Ok(Err(e)) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        return Err(e);
                    }
                    Err(e) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        return Err(MediaEngineError::Internal(format!(
                            "segment export task panicked: {e}"
                        )));
                    }
                }
            }
            Ok(outputs.into_iter().flatten().collect())
        }
        ExportMode::Merge => {
            let temp_dir = create_temp_work_dir(&req.output, "merge").await?;
            let _temp_guard = TempDirGuard(temp_dir.clone());
            let ext = output_ext(&req.output).to_string();
            let cut_weight = 0.80f32 * progress_scale;

            let max_workers = export_parallelism(total_segments, max_parallelism);
            let sem = Arc::new(Semaphore::new(max_workers));
            let (abort_tx, shared_cancel) = spawn_cancel_bridge(cancel_rx.clone());
            let agg = ParallelProgress::new(
                total_segments,
                0.0,
                cut_weight,
                "Stream-copying merge parts in parallel",
                progress_tx.clone(),
            );
            let mut set: JoinSet<Result<(usize, PathBuf), MediaEngineError>> = JoinSet::new();

            for (idx, seg) in req.segments.iter().enumerate() {
                let part_path = temp_dir.join(format!("part_{:04}.{ext}", idx + 1));
                let sem_c = sem.clone();
                let tools_c = tools.clone();
                let input_c = req.input.clone();
                let streams_c = req.selected_streams.clone();
                let hints_c = req.smart_cut_hints.clone();
                let start = seg.effective_start;
                let dur = seg.effective_duration();
                let mut task_cancel = shared_cancel.clone();
                let agg_c = agg.clone();

                set.spawn(async move {
                    let _permit = sem_c
                        .acquire_owned()
                        .await
                        .map_err(|_| MediaEngineError::Cancelled)?;
                    let agg_prog = agg_c.clone();
                    run_single_segment_cut(
                        &tools_c,
                        &input_c,
                        &part_path,
                        start,
                        dur,
                        &streams_c,
                        &hints_c,
                        false,
                        move |f| agg_prog.update(idx, f),
                        &mut task_cancel,
                    )
                    .await?;
                    agg_c.mark_done(idx);
                    Ok((idx, part_path))
                });
            }

            let mut ordered_parts: Vec<Option<PathBuf>> = vec![None; total_segments];
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok(Ok((idx, path))) => ordered_parts[idx] = Some(path),
                    Ok(Err(e)) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        return Err(e);
                    }
                    Err(e) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        return Err(MediaEngineError::Internal(format!(
                            "merge part task panicked: {e}"
                        )));
                    }
                }
            }
            let part_paths: Vec<PathBuf> = ordered_parts.into_iter().flatten().collect();

            let total_dur_us: i64 = req
                .segments
                .iter()
                .map(|s| s.effective_duration().0.max(1))
                .sum();

            let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&req.output));
            let tx_merge = progress_tx.clone();
            let merge_span = progress_scale - cut_weight;
            concat_parts(
                tools,
                &temp_dir,
                &part_paths,
                tmp_guard.path(),
                true,
                TimestampUs(total_dur_us),
                move |local_frac| {
                    let _ = tx_merge.send(ExportProgress {
                        fraction: (cut_weight + local_frac * merge_span).clamp(0.0, 0.999),
                        current_segment: total_segments,
                        total_segments,
                        status: "Merging segments losslessly...".into(),
                    });
                },
                cancel_rx,
            )
            .await?;
            replace_file(tmp_guard.path(), &req.output).await?;
            tmp_guard.disarm();
            Ok(vec![req.output.clone()])
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_smart_cut_export(
    tools: &ToolPaths,
    req: &ExportRequest,
    plans: &[SmartCutPlan],
    cpu_av1: CpuAv1Encoder,
    progress_scale: f32,
    progress_tx: mpsc::UnboundedSender<ExportProgress>,
    max_parallelism: Option<usize>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if plans.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "no enabled segments selected for Smart Cut".into(),
        ));
    }

    let temp_dir = create_temp_work_dir(&req.output, "smartcut").await?;
    let _temp_guard = TempDirGuard(temp_dir.clone());
    let ext = output_ext(&req.output).to_string();
    let total = plans.len();
    let has_video = req
        .smart_cut_hints
        .has_selected_video(&req.selected_streams)
        || req.smart_cut_hints.stream_kinds.is_empty();

    let seg_weight = if total > 1 && req.mode == ExportMode::Merge {
        0.85f32 * progress_scale
    } else {
        progress_scale
    };

    // Pre-validate & deduplicate destinations before spawning parallel tasks.
    let raw_dests: Vec<PathBuf> = plans
        .iter()
        .enumerate()
        .map(|(idx, plan)| {
            if total == 1 {
                req.output.clone()
            } else if req.mode == ExportMode::Separate {
                let (start, end) = plan.bounds();
                build_segment_output_path(
                    &req.output,
                    &req.filename_template,
                    idx + 1,
                    &plan.label,
                    start,
                    end,
                )
            } else {
                temp_dir.join(format!("smart_seg_{:04}.{ext}", idx + 1))
            }
        })
        .collect();
    let seg_dests = if total > 1 && req.mode == ExportMode::Separate {
        deduplicate_output_paths(raw_dests)
    } else {
        raw_dests
    };
    if total > 1 && req.mode == ExportMode::Separate {
        for p in &seg_dests {
            if paths_refer_to_same_file(&req.input, p) {
                return Err(MediaEngineError::InvalidExport(
                    "segment output path would overwrite source input file".into(),
                ));
            }
        }
    }

    let max_workers = export_parallelism(total, max_parallelism);
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let reencode_threads = if max_workers > 1 {
        Some((cpus / max_workers).max(1))
    } else {
        None
    };
    let sem = Arc::new(Semaphore::new(max_workers));
    let (abort_tx, shared_cancel) = spawn_cancel_bridge(cancel_rx.clone());
    let agg = ParallelProgress::new(
        total,
        0.0,
        seg_weight,
        "Smart Cutting segments",
        progress_tx.clone(),
    );
    let is_merge_multi = total > 1 && req.mode == ExportMode::Merge;
    let is_final_dest = !is_merge_multi;
    let mut set: JoinSet<Result<(usize, Vec<PathBuf>), MediaEngineError>> = JoinSet::new();

    for (idx, (plan, seg_dest)) in plans.iter().cloned().zip(seg_dests).enumerate() {
        let sem_c = sem.clone();
        let tools_c = tools.clone();
        let input_c = req.input.clone();
        let streams_c = req.selected_streams.clone();
        let hints_c = req.smart_cut_hints.clone();
        let temp_dir_c = temp_dir.clone();
        let ext_c = ext.clone();
        let mut task_cancel = shared_cancel.clone();
        let agg_c = agg.clone();

        set.spawn(async move {
            let _permit = sem_c
                .acquire_owned()
                .await
                .map_err(|_| MediaEngineError::Cancelled)?;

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

            let produced_parts: Vec<PathBuf> = match (effective_lead, effective_body) {
                (None, Some(body)) => {
                    let agg_p = agg_c.clone();
                    run_single_segment_cut(
                        &tools_c,
                        &input_c,
                        write_target,
                        body.start,
                        body.duration(),
                        &streams_c,
                        &hints_c,
                        is_final_dest,
                        move |f| agg_p.update(idx, f),
                        &mut task_cancel,
                    )
                    .await?;
                    vec![seg_dest.clone()]
                }
                (Some(lead), None) => {
                    let agg_p = agg_c.clone();
                    run_partial_gop_reencode(
                        &tools_c,
                        &input_c,
                        write_target,
                        lead,
                        &streams_c,
                        &hints_c,
                        cpu_av1,
                        is_final_dest,
                        reencode_threads,
                        move |f| agg_p.update(idx, f),
                        &mut task_cancel,
                    )
                    .await?;
                    vec![seg_dest.clone()]
                }
                (Some(lead), Some(body)) => {
                    // Run leading partial-GOP re-encode AND stream-copy body CONCURRENTLY via `try_join!`
                    let lead_path = temp_dir_c.join(format!("seg_{:04}_lead.{ext_c}", idx + 1));
                    let body_path = temp_dir_c.join(format!("seg_{:04}_body.{ext_c}", idx + 1));

                    let body_seek = if body.duration().0 > 2_000 {
                        TimestampUs(body.start.0.saturating_add(500))
                    } else {
                        body.start
                    };
                    let body_dur = TimestampUs(body.end.0.saturating_sub(body_seek.0).max(1));

                    let mut cancel_lead = task_cancel.clone();
                    let mut cancel_body = task_cancel.clone();
                    let agg_lead = agg_c.clone();
                    let agg_body = agg_c.clone();

                    let lead_fut = run_partial_gop_reencode(
                        &tools_c,
                        &input_c,
                        &lead_path,
                        lead,
                        &streams_c,
                        &hints_c,
                        cpu_av1,
                        false,
                        reencode_threads,
                        move |f| agg_lead.update(idx, f * 0.60),
                        &mut cancel_lead,
                    );
                    let body_fut = run_single_segment_cut(
                        &tools_c,
                        &input_c,
                        &body_path,
                        body_seek,
                        body_dur,
                        &streams_c,
                        &hints_c,
                        false,
                        move |f| agg_body.update(idx, 0.60 + f * 0.30),
                        &mut cancel_body,
                    );
                    tokio::try_join!(lead_fut, body_fut)?;

                    if is_merge_multi {
                        // Skip per-segment intermediate concat: feed `[lead_path, body_path]` directly
                        // into the single final merge concat to halve disk I/O!
                        vec![lead_path, body_path]
                    } else {
                        let agg_cat = agg_c.clone();
                        concat_parts(
                            &tools_c,
                            &temp_dir_c,
                            &[lead_path, body_path],
                            write_target,
                            is_final_dest,
                            plan.total_duration(),
                            move |f| agg_cat.update(idx, 0.90 + f * 0.10),
                            &mut task_cancel,
                        )
                        .await?;
                        vec![seg_dest.clone()]
                    }
                }
                (None, None) => {
                    return Err(MediaEngineError::InvalidExport(
                        "empty Smart Cut segment".into(),
                    ));
                }
            };

            if let Some(ref mut tmp) = final_tmp {
                replace_file(tmp.path(), &seg_dest).await?;
                tmp.disarm();
            }
            agg_c.mark_done(idx);
            Ok((idx, produced_parts))
        });
    }

    let mut ordered_parts: Vec<Option<Vec<PathBuf>>> = vec![None; total];
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok((idx, parts))) => ordered_parts[idx] = Some(parts),
            Ok(Err(e)) => {
                let _ = abort_tx.send(true);
                set.abort_all();
                while set.join_next().await.is_some() {}
                return Err(e);
            }
            Err(e) => {
                let _ = abort_tx.send(true);
                set.abort_all();
                while set.join_next().await.is_some() {}
                return Err(MediaEngineError::Internal(format!(
                    "Smart Cut task panicked: {e}"
                )));
            }
        }
    }
    let produced_segments: Vec<PathBuf> = ordered_parts.into_iter().flatten().flatten().collect();

    if is_merge_multi {
        let total_dur_us: i64 = plans.iter().map(|p| p.total_duration().0.max(1)).sum();
        let mut tmp_guard = TempFileGuard::new(sibling_temp_output(&req.output));
        let tx_merge = progress_tx.clone();
        let merge_span = progress_scale - seg_weight;
        concat_parts(
            tools,
            &temp_dir,
            &produced_segments,
            tmp_guard.path(),
            true,
            TimestampUs(total_dur_us),
            move |local_frac| {
                let _ = tx_merge.send(ExportProgress {
                    fraction: (seg_weight + local_frac * merge_span).clamp(0.0, 0.999),
                    current_segment: total,
                    total_segments: total,
                    status: "Merging Smart Cut segments losslessly...".into(),
                });
            },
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
async fn run_partial_gop_reencode<F>(
    tools: &ToolPaths,
    input: &Path,
    output: &Path,
    range: TimeRange,
    selected_streams: &[usize],
    hints: &SmartCutCodecHints,
    cpu_av1: CpuAv1Encoder,
    is_final_output: bool,
    threads: Option<usize>,
    on_progress: F,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError>
where
    F: Fn(f32),
{
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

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

    let v_encoder = map_video_encoder(hints.video_codec.as_deref(), cpu_av1)?;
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
    if let Some(t) = threads {
        cmd.args(["-threads", &t.to_string()]);
    }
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
        "libsvtav1" => {
            cmd.args(["-crf", "24", "-preset", "8"]);
        }
        "libaom-av1" => {
            cmd.args(["-crf", "24", "-b:v", "0", "-cpu-used", "6", "-row-mt", "1"]);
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
        if matches!(a_encoder, "aac" | "libopus" | "libmp3lame" | "ac3" | "eac3") {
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

    run_ffmpeg_with_progress(cmd, dur, on_progress, cancel_rx).await
}

fn map_video_encoder(
    codec: Option<&str>,
    cpu_av1: CpuAv1Encoder,
) -> Result<&'static str, MediaEngineError> {
    let lc = codec.unwrap_or("h264").trim().to_ascii_lowercase();
    match lc.as_str() {
        "h264" | "avc1" => Ok("libx264"),
        "hevc" | "h265" | "hvc1" | "hev1" => Ok("libx265"),
        "vp9" => Ok("libvpx-vp9"),
        "vp8" => Ok("libvpx"),
        "av1" | "av01" => Ok(cpu_av1.codec()),
        "mpeg4" => Ok("mpeg4"),
        "mpeg2video" => Ok("mpeg2video"),
        "prores" => Ok("prores_ks"),
        other => Err(MediaEngineError::InvalidExport(format!(
            "Smart Cut partial GOP re-encode does not yet support video codec `{other}`; switch to Keyframe Snap (-c copy) mode"
        ))),
    }
}

fn map_audio_encoder(codec: Option<&str>) -> &'static str {
    let lc = codec.unwrap_or("aac").trim().to_ascii_lowercase();
    match lc.as_str() {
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
async fn run_single_segment_cut<F>(
    tools: &ToolPaths,
    input: &Path,
    output: &Path,
    start: TimestampUs,
    dur: TimestampUs,
    selected_streams: &[usize],
    hints: &SmartCutCodecHints,
    is_final_output: bool,
    on_progress: F,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError>
where
    F: Fn(f32),
{
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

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

    run_ffmpeg_with_progress(cmd, dur, on_progress, cancel_rx).await
}

#[allow(clippy::too_many_arguments)]
async fn concat_parts<F>(
    tools: &ToolPaths,
    temp_dir: &Path,
    part_paths: &[PathBuf],
    output: &Path,
    is_final_output: bool,
    total_dur: TimestampUs,
    on_progress: F,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError>
where
    F: Fn(f32),
{
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let manifest_path = temp_dir.join(format!("concat_list_{uid}.txt"));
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

    run_ffmpeg_with_progress(cmd, total_dur, on_progress, cancel_rx).await
}

async fn run_ffmpeg_with_progress<F>(
    mut cmd: tokio::process::Command,
    expected_dur: TimestampUs,
    on_progress: F,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError>
where
    F: Fn(f32),
{
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| MediaEngineError::Internal("ffmpeg stdout not piped".into()))?;
    let mut stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(ref mut err) = stderr {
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
                        if let Some(val) = line
                            .strip_prefix("out_time_us=")
                            .or_else(|| line.strip_prefix("out_time_ms="))
                            && let Ok(us) = val.trim().parse::<i64>()
                        {
                            let frac = (us.max(0) as f32 / expected_us).clamp(0.0, 1.0);
                            on_progress(frac);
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

pub(crate) fn output_ext(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("mkv")
}

pub(crate) fn is_mp4_family(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v"))
}

fn build_segment_output_path(
    template_path: &Path,
    filename_template: &str,
    number: usize,
    label: &str,
    start: TimestampUs,
    end: TimestampUs,
) -> PathBuf {
    let parent = template_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = template_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let ext = template_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mkv");
    let filename = format_segment_filename(filename_template, stem, number, label, start, end, ext);
    parent.join(filename)
}

fn quote_cli_arg(arg: &str) -> String {
    if arg.is_empty()
        || arg.chars().any(|c| {
            c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '&' | '|' | '$' | '[' | ']' | '%')
        })
    {
        format!("\"{}\"", arg.replace('"', r#"\""#))
    } else {
        arg.to_string()
    }
}

fn format_cli_line(args: &[String]) -> String {
    let mut out = String::from("ffmpeg");
    for a in args {
        out.push(' ');
        out.push_str(&quote_cli_arg(a));
    }
    out
}

fn preview_stage_path(base_output: &Path, step_idx: usize, is_final: bool) -> String {
    if is_final {
        return base_output.to_string_lossy().to_string();
    }
    let parent = base_output.parent().filter(|p| !p.as_os_str().is_empty());
    let stem = base_output
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let ext = output_ext(base_output);
    let fname = format!("{stem}_step{step_idx}.{ext}");
    match parent {
        Some(p) => p.join(fname).to_string_lossy().to_string(),
        None => fname,
    }
}

/// Builds a human-readable, copy-pasteable FFmpeg command preview reflecting the exact pipeline
/// steps SnipMux will execute for `req` (using distinct stage filenames so commands never pass
/// the same path as both input and output).
pub fn build_ffmpeg_command_preview(req: &ExportRequest, hw_enc: DetectedHwEncoders) -> String {
    let mut lines: Vec<String> = Vec::new();
    let input_str = req.input.to_string_lossy().to_string();
    let cut_ranges = extract_export_ranges(req);
    let total_dur = TimestampUs(cut_ranges.iter().map(|r| r.duration().0).sum());
    let has_video = req
        .smart_cut_hints
        .has_selected_video(&req.selected_streams)
        || req.smart_cut_hints.stream_kinds.is_empty();
    let selected_audio: Vec<usize> = req
        .selected_streams
        .iter()
        .copied()
        .filter(|idx| req.smart_cut_hints.stream_kinds.get(idx) == Some(&TrackKind::Audio))
        .collect();
    let speed = if req.speed_factor.is_finite() {
        req.speed_factor.clamp(0.25, 8.0)
    } else {
        1.0
    };
    let has_speed_or_reverse = (speed - 1.0).abs() > 0.01 || req.reverse;

    let eff_hw = if req.use_hw_encode {
        hw_enc
    } else {
        DetectedHwEncoders {
            cpu_av1: hw_enc.cpu_av1,
            ..DetectedHwEncoders::default()
        }
    };

    let has_video_fx =
        !req.video_effects.is_empty() && has_video && !req.export_preset.is_audio_only();
    let has_watermark = req.watermark.is_some() && has_video && !req.export_preset.is_audio_only();
    let has_burn_in = req.subtitles.as_ref().is_some_and(|s| !s.is_empty())
        && req.subtitle_export == SubtitleExportMode::BurnIn
        && !req.export_preset.is_audio_only();
    let has_video_preset = req.export_preset != ExportPreset::LosslessCopy
        && !req.export_preset.is_audio_only()
        || (req.export_preset == ExportPreset::LosslessCopy
            && req.transcode.has_video_post_filters()
            && has_video);
    let has_unified_video = !req.export_preset.is_audio_only()
        && has_video
        && (has_video_fx
            || has_speed_or_reverse
            || has_watermark
            || has_burn_in
            || has_video_preset);
    let has_audio_step = req.export_preset.is_audio_only()
        || (!req.export_preset.is_image_animation()
            && build_audio_filter_plan(&selected_audio, &req.audio_options).is_some());
    let has_post_mux = !req.export_preset.is_image_animation()
        && !req.export_preset.is_audio_only()
        && (!req.external_tracks.is_empty()
            || req.stream_overrides.values().any(|o| !o.is_empty())
            || req.metadata.has_overrides()
            || !req.chapters.is_empty()
            || req.cover_frame_pts.is_some());

    let total_steps = 1
        + usize::from(has_unified_video)
        + usize::from(has_audio_step)
        + usize::from(has_post_mux);
    let mut step_num = 1usize;
    let mut current_file = preview_stage_path(&req.output, step_num, step_num == total_steps);

    // Step 1: Primary lossless cut / Smart Cut summary
    if let Some(ref plans) = req.smart_cut_plans {
        let reencode_edges = plans
            .iter()
            .filter(|p| p.leading_reencode.is_some())
            .count();
        lines.push(format!(
            "# Step 1: Smart Cut ({} segment(s), {reencode_edges} partial-GOP edge re-encode(s))",
            plans.len()
        ));
    } else {
        lines.push(format!(
            "# Step 1: Lossless Stream Copy ({} segment(s), {:?})",
            req.segments.len(),
            req.mode
        ));
    }
    if let Some(first) = cut_ranges.first() {
        let mut args = vec![
            "-y".into(),
            "-ss".into(),
            format!("{:.6}", first.start.as_secs_f64()),
            "-i".into(),
            input_str,
            "-t".into(),
            format!("{:.6}", first.duration().as_secs_f64()),
        ];
        for s in &req.selected_streams {
            args.push("-map".into());
            args.push(format!("0:{s}"));
        }
        args.extend(["-c".into(), "copy".into()]);
        if is_mp4_family(&req.output) {
            args.extend(["-movflags".into(), "+faststart".into()]);
        }
        args.push(current_file.clone());
        lines.push(format_cli_line(&args));
        if cut_ranges.len() > 1 {
            lines.push(format!(
                "# (+ {} additional segment(s){})",
                cut_ranges.len() - 1,
                if req.mode == ExportMode::Merge {
                    " concatenated via `-f concat -safe 0 -c copy`"
                } else {
                    " written in parallel using filename template"
                }
            ));
        }
    }

    // Step 2: Unified Single-Pass Video Render (FX -> Speed/Reverse -> 9:16 -> Watermark -> Burn-In -> Preset/Transcode)
    if has_unified_video {
        step_num += 1;
        let next_file = preview_stage_path(&req.output, step_num, step_num == total_steps);
        let mut labels: Vec<&str> = Vec::new();
        if has_video_fx {
            labels.push("Crop/Blur");
        }
        if has_speed_or_reverse {
            labels.push("Speed/Reverse");
        }
        if req.export_preset == ExportPreset::Shorts9x16 {
            labels.push("9:16 Shorts");
        }
        if has_watermark {
            labels.push("Watermark");
        }
        if has_burn_in {
            labels.push("Burn-In Subtitles");
        }
        if req.export_preset == ExportPreset::CustomTranscode {
            labels.push("Custom Transcode");
        } else if !matches!(
            req.export_preset,
            ExportPreset::LosslessCopy | ExportPreset::Shorts9x16
        ) {
            labels.push(req.export_preset.short_label());
        } else if req.transcode.has_video_post_filters() {
            labels.push("HDR->SDR / Fades");
        }
        lines.push(format!(
            "# Step {step_num}: Single-Pass Video Render ({})",
            labels.join(" + ")
        ));

        let mut args = vec!["-y".into(), "-i".into(), current_file.clone()];
        if let Some(ref wm) = req.watermark {
            args.extend(["-i".into(), wm.image_path.to_string_lossy().to_string()]);
        }
        let mut fc_parts = Vec::new();
        let mut cur_v = "0:v:0".to_string();
        if has_video_fx {
            let w = req.smart_cut_hints.video_width.unwrap_or(1920);
            let h = req.smart_cut_hints.video_height.unwrap_or(1080);
            if let Some(fg) = build_video_fx_filter_complex(w, h, &req.video_effects) {
                fc_parts.push(fg);
                cur_v = "vfx".into();
            }
        }
        let (spd_vf, spd_af) =
            build_speed_reverse_filters(speed, req.reverse, true, !selected_audio.is_empty());
        if let Some(v) = spd_vf {
            fc_parts.push(format!("[{cur_v}]{v}[vspd]"));
            cur_v = "vspd".into();
        }
        if req.export_preset == ExportPreset::Shorts9x16 {
            fc_parts.push(format!(
                "[{cur_v}]{}[v916]",
                build_shorts_9x16_filter(req.shorts_crop_x)
            ));
            cur_v = "v916".into();
        }
        if let Some(ref wm) = req.watermark {
            fc_parts.push(
                build_watermark_filter_complex(wm)
                    .replacen("[0:v]", &format!("[{cur_v}]"), 1)
                    .replacen("[vout]", "[vwm]", 1),
            );
            cur_v = "vwm".into();
        }
        if has_burn_in {
            fc_parts.push(format!("[{cur_v}]ass=filename='<remapped.ass>'[vsub]"));
            cur_v = "vsub".into();
        }
        if let Some(ef) = build_video_transcode_filter(
            &req.transcode,
            req.export_preset == ExportPreset::CustomTranscode,
            total_dur,
        ) {
            fc_parts.push(format!("[{cur_v}]{ef}[vpost]"));
            cur_v = "vpost".into();
        }
        if !fc_parts.is_empty() {
            args.extend([
                "-filter_complex".into(),
                fc_parts.join(";"),
                "-map".into(),
                format!("[{cur_v}]"),
            ]);
        }
        let kbps = req.transcode.target_bitrate_kbps();
        match req.export_preset {
            ExportPreset::CustomTranscode => match req.transcode.codec {
                VideoCodecChoice::H264 => {
                    args.extend(build_h264_encode_args(eff_hw.h264, req.transcode.crf, kbps))
                }
                VideoCodecChoice::Hevc => args.extend(build_hevc_encode_args_with_bitrate(
                    eff_hw.hevc,
                    req.transcode.crf,
                    kbps,
                )),
                VideoCodecChoice::Av1 => args.extend(build_av1_encode_args(
                    eff_hw.av1,
                    eff_hw.cpu_av1,
                    req.transcode.crf,
                    kbps,
                )),
                VideoCodecChoice::ProRes422 => args.extend(build_prores_encode_args()),
            },
            ExportPreset::HevcArchive => {
                args.extend(build_hevc_encode_args_with_bitrate(eff_hw.hevc, 24, None));
            }
            ExportPreset::AnimatedGif | ExportPreset::AnimatedWebp => {}
            _ => {
                args.extend(build_h264_encode_args(eff_hw.h264, 18, None));
            }
        }
        let extra_af = build_audio_fade_filter(
            req.transcode.fade_in_ms,
            req.transcode.fade_out_ms,
            total_dur,
        );
        if !req.export_preset.is_image_animation() {
            match (spd_af, extra_af) {
                (Some(a), Some(b)) => args.extend([
                    "-af".into(),
                    format!("{a},{b}"),
                    "-c:a".into(),
                    "aac".into(),
                ]),
                (Some(a), None) | (None, Some(a)) => {
                    args.extend(["-af".into(), a, "-c:a".into(), "aac".into()])
                }
                (None, None) => args.extend(["-c:a".into(), "copy".into()]),
            }
        }
        args.push(next_file.clone());
        lines.push(format_cli_line(&args));
        current_file = next_file;
    }

    // Audio-Only extraction OR Audio Processing (Mixdown / Denoise / -14 LUFS)
    if has_audio_step {
        step_num += 1;
        let next_file = preview_stage_path(&req.output, step_num, step_num == total_steps);
        if let ExportPreset::AudioOnly(fmt) = req.export_preset {
            lines.push(format!(
                "# Step {step_num}: Extract {} Audio{}",
                fmt.label(),
                if has_speed_or_reverse {
                    " (+ Speed/Reverse)"
                } else {
                    ""
                }
            ));
            let mut args = vec!["-y".into(), "-i".into(), current_file.clone(), "-vn".into()];
            if let Some(plan) = build_audio_filter_plan(&selected_audio, &req.audio_options) {
                args.extend(["-filter_complex".into(), plan.filter_complex]);
            }
            if let (_, Some(af)) = build_speed_reverse_filters(speed, req.reverse, false, true) {
                args.extend(["-af".into(), af]);
            }
            args.push(next_file.clone());
            lines.push(format_cli_line(&args));
        } else if let Some(plan) = build_audio_filter_plan(&selected_audio, &req.audio_options) {
            lines.push(format!(
                "# Step {step_num}: Audio Processing (Mixdown / Denoise / -14 LUFS)"
            ));
            let args = vec![
                "-y".into(),
                "-i".into(),
                current_file.clone(),
                "-filter_complex".into(),
                plan.filter_complex,
                "-c:v".into(),
                "copy".into(),
                next_file.clone(),
            ];
            lines.push(format_cli_line(&args));
        }
        current_file = next_file;
    }

    // Subtitles (Sidecar / SoftMux)
    if req.subtitles.as_ref().is_some_and(|s| !s.is_empty())
        && matches!(
            req.subtitle_export,
            SubtitleExportMode::Sidecar(_) | SubtitleExportMode::SoftMux
        )
    {
        lines.push(format!(
            "# Subtitles: {:?} (style={})",
            req.subtitle_export,
            req.caption_style.label()
        ));
    }

    // Final unified Lossless Post-Mux (External tracks, stream overrides, metadata, rotation, chapters, cover art)
    if has_post_mux {
        step_num += 1;
        let next_file = preview_stage_path(&req.output, step_num, true);
        lines.push(format!(
            "# Step {step_num}: Single-Pass Lossless Post-Mux ({} override(s), {} external track(s), rot={}, {} chapter(s){})",
            req.stream_overrides.len(),
            req.external_tracks.len(),
            req.metadata.rotation.label(),
            req.chapters.len(),
            if req.cover_frame_pts.is_some() {
                ", cover art"
            } else {
                ""
            }
        ));
        let mut args = vec!["-y".into()];
        if has_video && req.metadata.rotation != Rotation::Deg0 {
            args.extend([
                "-display_rotation:v:0".into(),
                req.metadata.rotation.degrees().to_string(),
            ]);
        }
        args.extend(["-i".into(), current_file]);
        for ext in &req.external_tracks {
            if ext.delay_ms != 0 {
                args.extend([
                    "-itsoffset".into(),
                    format!("{:.3}", ext.delay_ms as f64 / 1000.0),
                ]);
            }
            args.extend(["-i".into(), ext.path.to_string_lossy().to_string()]);
        }
        args.extend(["-c".into(), "copy".into(), next_file]);
        lines.push(format_cli_line(&args));
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shorts_9x16_crop_filter_clamps_offset() {
        assert!(build_shorts_9x16_filter(0.0).contains("'(iw-ow)*0.5000'"));
        assert!(build_shorts_9x16_filter(-1.0).contains("'(iw-ow)*0.0000'"));
        assert!(build_shorts_9x16_filter(1.0).contains("'(iw-ow)*1.0000'"));
        assert!(build_shorts_9x16_filter(99.0).contains("'(iw-ow)*1.0000'"));
        assert!(build_shorts_9x16_filter(f32::NAN).contains("'(iw-ow)*0.5000'"));
    }

    #[test]
    fn test_speed_and_reverse_filter_builder_chains_atempo_safely() {
        assert_eq!(
            build_speed_reverse_filters(1.0, false, true, true),
            (None, None)
        );
        let (vf4, af4) = build_speed_reverse_filters(4.0, false, true, true);
        assert_eq!(vf4.as_deref(), Some("setpts=(PTS-STARTPTS)/4.0000"));
        assert_eq!(af4.as_deref(), Some("atempo=2.0,atempo=2.0000"));

        let (vf_rev, af_rev) = build_speed_reverse_filters(0.5, true, true, true);
        assert_eq!(
            vf_rev.as_deref(),
            Some("setpts=(PTS-STARTPTS)/0.5000,reverse")
        );
        assert_eq!(af_rev.as_deref(), Some("atempo=0.5000,areverse"));
    }

    #[test]
    fn test_ffmpeg_command_preview_reflects_pipeline_options_without_inplace_overwrite() {
        let req = ExportRequest {
            input: PathBuf::from("my clip.mp4"),
            output: PathBuf::from("out.mp4"),
            segments: vec![EffectiveSegment {
                source_id: 1,
                label: "Intro".into(),
                requested_start: TimestampUs::from_millis(1_000),
                requested_end: TimestampUs::from_millis(5_000),
                effective_start: TimestampUs::from_millis(1_000),
                effective_end: TimestampUs::from_millis(5_000),
                snapped_delta_us: 0,
                requires_keyframe_warning: false,
            }],
            selected_streams: vec![0, 1],
            export_preset: ExportPreset::CustomTranscode,
            transcode: media_core::TranscodeOptions {
                codec: media_core::VideoCodecChoice::H264,
                crf: 22,
                resolution: media_core::ResolutionScale::P720,
                hdr_to_sdr: true,
                fade_in_ms: 500,
                fade_out_ms: 500,
                ..Default::default()
            },
            external_tracks: vec![media_core::ExternalTrack {
                path: PathBuf::from("voiceover.m4a"),
                kind: media_core::ExternalTrackKind::Audio,
                title: "VO".into(),
                language: "eng".into(),
                delay_ms: 150,
                is_default: true,
                is_forced: false,
            }],
            ..ExportRequest::default()
        };
        let preview = build_ffmpeg_command_preview(&req, DetectedHwEncoders::default());
        assert!(preview.contains("\"my clip.mp4\""));
        assert!(preview.contains("-c copy"));
        assert!(preview.contains("tonemap=hable"));
        assert!(preview.contains("scale=-2:"));
        assert!(preview.contains("min(720,ih)"));
        assert!(preview.contains("-itsoffset 0.150"));
        // Preview must chain distinct stage paths, never `-i out.mp4 ... out.mp4` on one line!
        for line in preview.lines().filter(|l| l.starts_with("ffmpeg ")) {
            assert!(
                !(line.contains("-i out.mp4") && line.ends_with(" out.mp4")),
                "preview command must not read and write the exact same file in-place: {line}"
            );
        }
    }

    #[test]
    fn test_deduplicate_output_paths_prevents_separate_mode_collisions() {
        let dir = PathBuf::from("exports");
        let deduped = deduplicate_output_paths(vec![
            dir.join("clip_same.mp4"),
            dir.join("clip_same.mp4"),
            dir.join("clip_same.mp4"),
        ]);
        assert_eq!(
            deduped,
            vec![
                dir.join("clip_same.mp4"),
                dir.join("clip_same_2.mp4"),
                dir.join("clip_same_3.mp4"),
            ]
        );
    }

    #[tokio::test]
    async fn test_run_ffmpeg_cancellable_survives_dropped_cancel_sender() {
        // Dropping `cancel_tx` while value is still `false` must NOT falsely cancel the child!
        let (tx, mut rx) = watch::channel(false);
        drop(tx);
        let tools = ToolPaths::discover(None).expect("ffmpeg must be installed");
        let mut cmd = configure_command(&tools.ffmpeg);
        cmd.args(["-version"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        run_ffmpeg_cancellable(cmd, "version check failed", &mut rx)
            .await
            .expect("dropped false cancel sender must not falsely cancel command");
    }
}
