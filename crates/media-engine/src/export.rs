use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use crate::hw_encode::{
    DetectedHwEncoders, HwEncodeBackend, build_av1_encode_args, build_h264_encode_args,
    build_hevc_encode_args, build_prores_encode_args, detect_hw_encoders,
};
use crate::subtitles::{SubtitleExportMode, apply_subtitle_to_clip_with_video_flag, replace_file};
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
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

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

/// Computes bounded worker concurrency so multi-segment exports saturate CPU/NVMe
/// without thrashing disk I/O or exhausting memory.
fn export_parallelism(total_jobs: usize) -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    (cpus / 2).clamp(2, 4).min(total_jobs.max(1))
}

/// Aggregates concurrent per-segment progress into a single smooth, monotonic `ExportProgress` stream.
struct ParallelProgress {
    slots: Vec<AtomicU32>,
    completed: AtomicUsize,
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
        self.emit();
    }

    fn mark_done(&self, idx: usize) {
        if let Some(slot) = self.slots.get(idx) {
            slot.store(10_000, Ordering::Relaxed);
        }
        self.completed.fetch_add(1, Ordering::Relaxed);
        self.emit();
    }

    fn emit(&self) {
        let sum: u64 = self
            .slots
            .iter()
            .map(|s| s.load(Ordering::Relaxed) as u64)
            .sum();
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
/// Independent segments run concurrently with bounded parallelism while preserving deterministic output order.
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
    let has_preset_step = req.export_preset != ExportPreset::LosslessCopy;
    let video_progress_scale = if has_sub_step && has_preset_step {
        0.65f32
    } else if has_sub_step || has_preset_step {
        0.78f32
    } else {
        1.0f32
    };

    // Animated image presets (GIF/WebP) and Audio-Only formats (MP3/WAV/FLAC/M4A) cannot mux raw
    // source streams directly with `-c copy`, so assemble losslessly into temporary `.mkv` clips first.
    let needs_mkv_stage =
        req.export_preset.is_image_animation() || req.export_preset.is_audio_only();
    let mut anim_stage_guard: Option<TempDirGuard> = None;
    let assembly_req = if needs_mkv_stage {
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

    let mut produced_clips = if let Some(plans) = assembly_req.smart_cut_plans.clone() {
        run_smart_cut_export(
            tools,
            &assembly_req,
            &plans,
            video_progress_scale,
            progress_tx.clone(),
            &mut cancel_rx,
        )
        .await?
    } else {
        run_stream_copy_export(
            tools,
            &assembly_req,
            video_progress_scale,
            progress_tx.clone(),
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
    let mut clip_durations: Vec<TimestampUs> = if is_merge {
        vec![TimestampUs(cut_ranges.iter().map(|r| r.duration().0).sum())]
    } else {
        cut_ranges.iter().map(|r| r.duration()).collect()
    };
    if (speed_factor - 1.0).abs() > 0.01 {
        for dur in &mut clip_durations {
            dur.0 = ((dur.0 as f64 / speed_factor).round() as i64).max(100_000);
        }
    }
    let has_video_stream = req
        .smart_cut_hints
        .has_selected_video(&req.selected_streams)
        || req.smart_cut_hints.stream_kinds.is_empty();
    let mut selected_audio_streams: Vec<usize> = req
        .selected_streams
        .iter()
        .copied()
        .filter(|idx| req.smart_cut_hints.stream_kinds.get(idx) == Some(&TrackKind::Audio))
        .collect();
    selected_audio_streams.sort_unstable();
    let has_audio_stream = !selected_audio_streams.is_empty();
    let hw_enc = if req.use_hw_encode {
        detect_hw_encoders(tools).await
    } else if req.export_preset == ExportPreset::CustomTranscode
        && req.transcode.codec == VideoCodecChoice::Av1
    {
        let probed = detect_hw_encoders(tools).await;
        DetectedHwEncoders {
            cpu_av1: probed.cpu_av1,
            ..DetectedHwEncoders::default()
        }
    } else {
        DetectedHwEncoders::default()
    };

    // Apply optional visual freeform crop and/or privacy blur/pixelate masks BEFORE 9:16 crop,
    // subtitle burn-in, and GIF/WebP/Discord transcodes so censored regions stay masked everywhere!
    if !req.video_effects.is_empty() && has_video_stream && !req.export_preset.is_audio_only() {
        let (src_w, src_h) = match (
            req.smart_cut_hints.video_width,
            req.smart_cut_hints.video_height,
        ) {
            (Some(w), Some(h)) if w >= 4 && h >= 4 => (w, h),
            _ => {
                let probed = crate::ffprobe::probe_with_ffprobe(tools, &req.input).await?;
                probed
                    .primary_video_track()
                    .and_then(|v| v.width.zip(v.height))
                    .unwrap_or((1920, 1080))
            }
        };
        if let Some(filter_graph) = build_video_fx_filter_complex(src_w, src_h, &req.video_effects)
        {
            let total = produced_clips.len().max(1);
            for (i, clip_path) in produced_clips.iter().enumerate() {
                let _ = progress_tx.send(ExportProgress {
                    fraction: (video_progress_scale + 0.04 * (i as f32 / total as f32)).min(0.92),
                    current_segment: i + 1,
                    total_segments: total,
                    status: format!("Applying crop & privacy blur ({}/{total})…", i + 1),
                });
                apply_video_effects_filter(
                    tools,
                    clip_path,
                    &filter_graph,
                    hw_enc.h264,
                    &mut cancel_rx,
                )
                .await?;
            }
        }
    }

    // Apply optional speed/timelapse (0.5×–8×) and/or reverse pass BEFORE presets so sped-up
    // and reversed clips flow seamlessly into MP4, GIF, WebP, Discord 10 MB, and 9:16 Shorts!
    if has_speed_or_reverse {
        let total = produced_clips.len().max(1);
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let _ = progress_tx.send(ExportProgress {
                fraction: (video_progress_scale + 0.06 * (i as f32 / total as f32)).min(0.94),
                current_segment: i + 1,
                total_segments: total,
                status: format!("Applying speed / reverse ({}/{total})…", i + 1),
            });
            apply_speed_and_reverse(
                tools,
                clip_path,
                speed_factor,
                req.reverse,
                has_video_stream && !req.export_preset.is_audio_only(),
                has_audio_stream,
                hw_enc.h264,
                &mut cancel_rx,
            )
            .await?;
        }
    }

    // For 9:16 vertical Shorts, crop BEFORE burning captions so ASS text lays out crisply inside 9:16!
    if req.export_preset == ExportPreset::Shorts9x16 {
        if !has_video_stream {
            return Err(MediaEngineError::InvalidExport(
                "9:16 Shorts preset requires a video stream".into(),
            ));
        }
        let total = produced_clips.len().max(1);
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let _ = progress_tx.send(ExportProgress {
                fraction: (video_progress_scale + 0.08 * (i as f32 / total as f32)).min(0.95),
                current_segment: i + 1,
                total_segments: total,
                status: format!("Cropping clip {}/{total} to 9:16 vertical…", i + 1),
            });
            let dur = clip_durations
                .get(i)
                .copied()
                .unwrap_or(TimestampUs::from_millis(1_000));
            apply_export_preset(
                tools,
                clip_path,
                clip_path,
                ExportPreset::Shorts9x16,
                req.shorts_crop_x,
                &req.transcode,
                hw_enc,
                dur,
                has_audio_stream,
                &mut cancel_rx,
            )
            .await?;
        }
    }

    // Apply optional PNG / image logo watermark overlay (after 9:16 crop so corner anchor matches
    // final framing, and before burned-in captions so captions remain crisp on top).
    if let Some(ref wm) = req.watermark
        && has_video_stream
        && !req.export_preset.is_audio_only()
    {
        if !wm.image_path.exists() {
            return Err(MediaEngineError::InvalidExport(format!(
                "watermark image not found: {}",
                wm.image_path.display()
            )));
        }
        let total = produced_clips.len().max(1);
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let _ = progress_tx.send(ExportProgress {
                fraction: (video_progress_scale + 0.09 * (i as f32 / total as f32)).min(0.95),
                current_segment: i + 1,
                total_segments: total,
                status: format!("Compositing watermark ({}/{total})…", i + 1),
            });
            apply_watermark_overlay(tools, clip_path, wm, hw_enc.h264, &mut cancel_rx).await?;
        }
    }

    let mut sidecar_outputs: Vec<PathBuf> = Vec::new();
    // Apply subtitles (Sidecar, SoftMux, or BurnIn with styled/karaoke ASS) before final GIF/WebP/Discord transcode
    // so BurnIn captions automatically appear inside animated GIFs, WebPs, and Discord 10 MB clips!
    let effective_sub_mode = if (req.export_preset.is_image_animation()
        && req.subtitle_export != SubtitleExportMode::BurnIn)
        || (req.export_preset.is_audio_only()
            && !matches!(req.subtitle_export, SubtitleExportMode::Sidecar(_)))
    {
        SubtitleExportMode::None
    } else {
        req.subtitle_export
    };
    if has_sub_step
        && effective_sub_mode != SubtitleExportMode::None
        && let Some(ref sub_track) = req.subtitles
    {
        let remapped = sub_track.remap_for_ranges(&cut_ranges, is_merge);
        let caption_style = req.caption_style;
        let custom_style = req.custom_caption_style.clone();

        if produced_clips.len() == 1 {
            if let Some(remapped_track) = remapped.first() {
                let _ = progress_tx.send(ExportProgress {
                    fraction: (video_progress_scale + 0.08).min(0.92),
                    current_segment: 1,
                    total_segments: 1,
                    status: subtitle_status_label(effective_sub_mode).into(),
                });
                if let Some(sidecar) = apply_subtitle_to_clip_with_video_flag(
                    tools,
                    &produced_clips[0],
                    remapped_track,
                    effective_sub_mode,
                    caption_style,
                    custom_style.as_ref(),
                    has_video_stream,
                    &mut cancel_rx,
                )
                .await?
                {
                    sidecar_outputs.push(sidecar);
                }
            }
        } else {
            let max_workers = export_parallelism(produced_clips.len());
            let sem = Arc::new(Semaphore::new(max_workers));
            let (abort_tx, shared_cancel) = spawn_cancel_bridge(cancel_rx.clone());
            let agg = ParallelProgress::new(
                produced_clips.len(),
                video_progress_scale,
                0.15,
                subtitle_status_label(effective_sub_mode),
                progress_tx.clone(),
            );
            let mut set: JoinSet<Result<(usize, Option<PathBuf>), MediaEngineError>> =
                JoinSet::new();

            for (i, clip_path) in produced_clips.iter().cloned().enumerate() {
                let Some(remapped_track) = remapped.get(i).cloned() else {
                    agg.mark_done(i);
                    continue;
                };
                let permit_sem = sem.clone();
                let tools_c = tools.clone();
                let mut task_cancel = shared_cancel.clone();
                let agg_c = agg.clone();
                let custom_c = custom_style.clone();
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
                        return Err(e);
                    }
                    Err(e) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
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

    // Apply post-subtitle delivery presets (Discord 10 MB, Animated GIF, Animated WebP, H.265 Archive,
    // Custom Transcode workbench, or Lossless with standalone HDR→SDR / fade-in/out filters).
    let run_post_video_preset = matches!(
        req.export_preset,
        ExportPreset::Discord10MB
            | ExportPreset::AnimatedGif
            | ExportPreset::AnimatedWebp
            | ExportPreset::HevcArchive
            | ExportPreset::CustomTranscode
    ) || (req.export_preset == ExportPreset::LosslessCopy
        && req.transcode.has_video_post_filters()
        && has_video_stream);
    if run_post_video_preset {
        if !has_video_stream {
            return Err(MediaEngineError::InvalidExport(format!(
                "{} preset requires a video stream",
                req.export_preset.short_label()
            )));
        }
        let total = produced_clips.len().max(1);
        let mut final_paths = Vec::with_capacity(produced_clips.len());
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let target_path = if req.export_preset.is_image_animation() {
                if produced_clips.len() == 1 {
                    req.output.clone()
                } else {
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
                }
            } else {
                clip_path.clone()
            };
            let _ = progress_tx.send(ExportProgress {
                fraction: (0.86 + 0.10 * (i as f32 / total as f32)).min(0.97),
                current_segment: i + 1,
                total_segments: total,
                status: format!(
                    "Encoding {} ({}/{total})…",
                    if req.export_preset == ExportPreset::LosslessCopy {
                        "HDR/Fades"
                    } else {
                        req.export_preset.short_label()
                    },
                    i + 1
                ),
            });
            let dur = clip_durations
                .get(i)
                .copied()
                .unwrap_or(TimestampUs::from_millis(1_000));
            apply_export_preset(
                tools,
                clip_path,
                &target_path,
                req.export_preset,
                req.shorts_crop_x,
                &req.transcode,
                hw_enc,
                dur,
                has_audio_stream,
                &mut cancel_rx,
            )
            .await?;
            final_paths.push(target_path);
        }
        produced_clips = final_paths;
    }

    // Apply Audio-Only extraction (.mp3 / .wav / .flac / .m4a) OR lossless-video audio mixdown / -14 LUFS loudnorm.
    if let ExportPreset::AudioOnly(audio_fmt) = req.export_preset {
        if !has_audio_stream && !req.smart_cut_hints.stream_kinds.is_empty() {
            return Err(MediaEngineError::InvalidExport(
                "Audio-Only export requires at least one selected audio stream".into(),
            ));
        }
        let audio_plan = build_audio_filter_plan(&selected_audio_streams, &req.audio_options);
        let total = produced_clips.len().max(1);
        let mut final_paths = Vec::with_capacity(produced_clips.len());
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let target_path = if produced_clips.len() == 1 {
                req.output.clone()
            } else {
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
            };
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
                fraction: (0.90 + 0.06 * (i as f32 / total as f32)).min(0.97),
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
    drop(anim_stage_guard);

    // Apply lossless per-stream sync delay (`-itsoffset`), language/title/disposition flags,
    // and external audio/subtitle/video track muxing (skip on GIF/WebP and raw audio-only outputs).
    let has_stream_overrides = req
        .stream_overrides
        .iter()
        .any(|(src_idx, ovr)| req.selected_streams.contains(src_idx) && !ovr.is_empty());
    let has_external_or_stream_mux = !req.export_preset.is_image_animation()
        && !req.export_preset.is_audio_only()
        && (!req.external_tracks.is_empty() || has_stream_overrides);
    if has_external_or_stream_mux {
        let total = produced_clips.len().max(1);
        for (i, clip_path) in produced_clips.iter().enumerate() {
            let _ = progress_tx.send(ExportProgress {
                fraction: (0.95 + 0.02 * (i as f32 / total as f32)).min(0.97),
                current_segment: i + 1,
                total_segments: total,
                status: format!("Muxing external tracks & stream flags ({}/{total})…", i + 1),
            });
            let clip_dur = clip_durations.get(i).copied().unwrap_or(TimestampUs::ZERO);
            apply_stream_overrides_and_external_tracks(
                tools,
                clip_path,
                &req.selected_streams,
                &req.stream_overrides,
                &req.external_tracks,
                req.audio_options.mix_audio_tracks,
                clip_dur,
                &mut cancel_rx,
            )
            .await?;
        }
    }

    // Apply lossless container metadata, display-matrix rotation & chapters (skip on GIF/WebP and raw audio formats).
    let has_meta_step = !req.export_preset.is_image_animation()
        && !req.export_preset.is_audio_only()
        && (req.metadata.has_overrides() || !req.chapters.is_empty());
    if has_meta_step {
        let remapped_chapters = if is_merge && !req.chapters.is_empty() {
            remap_chapters_for_merged_ranges(&req.chapters, &cut_ranges)
        } else {
            Vec::new()
        };
        if req.metadata.has_overrides() || !remapped_chapters.is_empty() {
            let _ = progress_tx.send(ExportProgress {
                fraction: 0.97,
                current_segment: produced_clips.len().max(1),
                total_segments: produced_clips.len().max(1),
                status: "Applying lossless metadata, rotation & chapters…".into(),
            });
            for clip_path in &produced_clips {
                let chs = if is_merge {
                    remapped_chapters.as_slice()
                } else {
                    &[]
                };
                apply_metadata_rotation_and_chapters(
                    tools,
                    clip_path,
                    &req.metadata,
                    chs,
                    has_video_stream,
                    &mut cancel_rx,
                )
                .await?;
            }
        }
    }

    // Optionally embed the playhead frame as a zero-reencode container cover thumbnail (`attached_pic`).
    if let Some(cover_pts) = req.cover_frame_pts
        && has_video_stream
        && !req.export_preset.is_image_animation()
        && !req.export_preset.is_audio_only()
        && let Some(vid_idx) = req
            .selected_streams
            .iter()
            .copied()
            .find(|idx| req.smart_cut_hints.stream_kinds.get(idx) == Some(&TrackKind::Video))
            .or_else(|| {
                req.smart_cut_hints
                    .stream_kinds
                    .is_empty()
                    .then_some(0usize)
            })
    {
        let cover_dir = create_temp_work_dir(&req.output, "cover").await?;
        let _cover_guard = TempDirGuard(cover_dir.clone());
        let cover_jpg = cover_dir.join("cover.jpg");
        crate::snapshot::capture_frame_snapshot(tools, &req.input, vid_idx, cover_pts, &cover_jpg)
            .await?;
        for clip_path in &produced_clips {
            let ext = output_ext(clip_path).to_ascii_lowercase();
            if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "mkv") {
                let _ = progress_tx.send(ExportProgress {
                    fraction: 0.985,
                    current_segment: produced_clips.len().max(1),
                    total_segments: produced_clips.len().max(1),
                    status: "Embedding lossless cover thumbnail…".into(),
                });
                attach_cover_thumbnail(tools, clip_path, &cover_jpg, &mut cancel_rx).await?;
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

async fn apply_watermark_overlay(
    tools: &ToolPaths,
    clip_path: &Path,
    wm: &WatermarkConfig,
    hw_h264: HwEncodeBackend,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let filter_graph = build_watermark_filter_complex(wm);
    let res = run_watermark_overlay_once(
        tools,
        clip_path,
        &wm.image_path,
        &filter_graph,
        hw_h264,
        cancel_rx,
    )
    .await;
    if hw_h264.is_gpu() && matches!(res, Err(MediaEngineError::ProcessFailed { .. })) {
        tracing::warn!(
            gpu = hw_h264.label(),
            "GPU watermark encode failed; transparently retrying on CPU"
        );
        return run_watermark_overlay_once(
            tools,
            clip_path,
            &wm.image_path,
            &filter_graph,
            HwEncodeBackend::Cpu,
            cancel_rx,
        )
        .await;
    }
    res
}

async fn run_watermark_overlay_once(
    tools: &ToolPaths,
    clip_path: &Path,
    wm_path: &Path,
    filter_graph: &str,
    hw_h264: HwEncodeBackend,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(clip_path));
    let enc_args = build_h264_encode_args(hw_h264, 18, None);
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(clip_path)
        .arg("-i")
        .arg(wm_path)
        .args([
            "-filter_complex",
            filter_graph,
            "-map",
            "[vout]",
            "-map",
            "0:a?",
            "-map",
            "0:s?",
        ])
        .args(&enc_args)
        .args(["-c:a", "copy", "-c:s", "copy"]);
    if is_mp4_family(clip_path) {
        cmd.args(["-movflags", "+faststart"]);
    }
    let mut child = cmd
        .arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let status = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };
    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr,
        });
    }
    replace_file(tmp_guard.path(), clip_path).await?;
    tmp_guard.disarm();
    Ok(())
}

async fn apply_video_effects_filter(
    tools: &ToolPaths,
    clip_path: &Path,
    filter_complex: &str,
    backend: HwEncodeBackend,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let res =
        run_video_effects_filter_once(tools, clip_path, filter_complex, backend, cancel_rx).await;
    if backend.is_gpu() && matches!(res, Err(MediaEngineError::ProcessFailed { .. })) {
        tracing::warn!(
            backend = backend.label(),
            "GPU video FX encode failed; transparently retrying with CPU libx264"
        );
        return run_video_effects_filter_once(
            tools,
            clip_path,
            filter_complex,
            HwEncodeBackend::Cpu,
            cancel_rx,
        )
        .await;
    }
    res
}

async fn run_video_effects_filter_once(
    tools: &ToolPaths,
    clip_path: &Path,
    filter_complex: &str,
    backend: HwEncodeBackend,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(clip_path));
    let mut cmd = configure_command(&tools.ffmpeg);
    let enc_args = build_h264_encode_args(backend, 18, None);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(clip_path)
        .args([
            "-filter_complex",
            filter_complex,
            "-map",
            "[vfx]",
            "-map",
            "0:a?",
            "-map",
            "0:s?",
        ])
        .args(&enc_args)
        .args(["-c:a", "copy", "-c:s", "copy"]);
    if is_mp4_family(clip_path) {
        cmd.args(["-movflags", "+faststart"]);
    }
    let mut child = cmd
        .arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let status = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };
    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr,
        });
    }
    replace_file(tmp_guard.path(), clip_path).await?;
    tmp_guard.disarm();
    Ok(())
}

async fn apply_audio_only_export(
    tools: &ToolPaths,
    input_path: &Path,
    output_path: &Path,
    format: AudioExportFormat,
    audio_plan: Option<&AudioFilterPlan>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input_path)
        .args(["-vn", "-sn"]);

    if let Some(plan) = audio_plan {
        cmd.args(["-filter_complex", &plan.filter_complex]);
        if let Some(first_pad) = plan.output_pads.first() {
            cmd.args(["-map", first_pad]);
        }
    } else {
        cmd.args(["-map", "0:a:0"]);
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

    let mut child = cmd
        .arg(output_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let status = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };
    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr,
        });
    }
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

    let mut child = cmd
        .arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let status = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };
    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr,
        });
    }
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
            parts.push(format!("setpts=PTS/{speed:.4}"));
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

#[allow(clippy::too_many_arguments)]
async fn apply_speed_and_reverse(
    tools: &ToolPaths,
    clip_path: &Path,
    speed_factor: f64,
    reverse: bool,
    has_video: bool,
    has_audio: bool,
    backend: HwEncodeBackend,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let res = run_speed_and_reverse_once(
        tools,
        clip_path,
        speed_factor,
        reverse,
        has_video,
        has_audio,
        backend,
        cancel_rx,
    )
    .await;
    if backend.is_gpu() && matches!(res, Err(MediaEngineError::ProcessFailed { .. })) {
        tracing::warn!(
            backend = backend.label(),
            "GPU speed/reverse encode failed; transparently retrying with CPU libx264"
        );
        return run_speed_and_reverse_once(
            tools,
            clip_path,
            speed_factor,
            reverse,
            has_video,
            has_audio,
            HwEncodeBackend::Cpu,
            cancel_rx,
        )
        .await;
    }
    res
}

#[allow(clippy::too_many_arguments)]
async fn run_speed_and_reverse_once(
    tools: &ToolPaths,
    clip_path: &Path,
    speed_factor: f64,
    reverse: bool,
    has_video: bool,
    has_audio: bool,
    backend: HwEncodeBackend,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let (vf, af) = build_speed_reverse_filters(speed_factor, reverse, has_video, has_audio);
    if vf.is_none() && af.is_none() {
        return Ok(());
    }
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(clip_path));
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(clip_path);
    if has_video {
        cmd.args(["-map", "0:v:0"]);
    }
    if has_audio {
        cmd.args(["-map", "0:a?"]);
    }
    if let Some(ref v_filter) = vf {
        let enc_args = build_h264_encode_args(backend, 19, None);
        cmd.args(["-vf", v_filter]).args(&enc_args);
    } else if has_video {
        cmd.args(["-c:v", "copy"]);
    }
    if let Some(ref a_filter) = af {
        cmd.args(["-af", a_filter]);
        let ext = output_ext(clip_path).to_ascii_lowercase();
        if ext == "webm" {
            cmd.args(["-c:a", "libopus", "-b:a", "160k"]);
        } else {
            cmd.args(["-c:a", "aac", "-b:a", "192k"]);
        }
    } else if has_audio {
        cmd.args(["-c:a", "copy"]);
    }
    if is_mp4_family(clip_path) {
        cmd.args(["-movflags", "+faststart"]);
    }

    let mut child = cmd
        .arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let status = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };
    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr,
        });
    }
    replace_file(tmp_guard.path(), clip_path).await?;
    tmp_guard.disarm();
    Ok(())
}

/// Embeds a JPEG cover image into an MP4/MOV/M4V (`attached_pic` stream) or MKV (`-attach`)
/// container with zero video or audio re-encoding (`-c copy`).
async fn attach_cover_thumbnail(
    tools: &ToolPaths,
    clip_path: &Path,
    cover_jpg: &Path,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(clip_path));
    let ext = output_ext(clip_path).to_ascii_lowercase();
    let mut cmd = configure_command(&tools.ffmpeg);
    if ext == "mkv" {
        cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(clip_path)
            .args(["-map", "0", "-c", "copy", "-attach"])
            .arg(cover_jpg)
            .args([
                "-metadata:s:t",
                "mimetype=image/jpeg",
                "-metadata:s:t",
                "filename=cover.jpg",
            ]);
    } else {
        cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(clip_path)
            .arg("-i")
            .arg(cover_jpg)
            .args([
                "-map",
                "0",
                "-map",
                "1:v:0",
                "-c",
                "copy",
                "-c:v:1",
                "mjpeg",
                "-disposition:v:1",
                "attached_pic",
                "-movflags",
                "+faststart",
            ]);
    }

    let mut child = cmd
        .arg(tmp_guard.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let status = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };
    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr,
        });
    }
    replace_file(tmp_guard.path(), clip_path).await?;
    tmp_guard.disarm();
    Ok(())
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

#[allow(clippy::too_many_arguments)]
async fn apply_export_preset(
    tools: &ToolPaths,
    input_path: &Path,
    output_path: &Path,
    preset: ExportPreset,
    shorts_crop_x: f32,
    transcode: &TranscodeOptions,
    hw_enc: DetectedHwEncoders,
    duration: TimestampUs,
    has_audio: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let res = run_export_preset_once(
        tools,
        input_path,
        output_path,
        preset,
        shorts_crop_x,
        transcode,
        hw_enc,
        duration,
        has_audio,
        cancel_rx,
    )
    .await;
    if hw_enc.has_gpu() && matches!(res, Err(MediaEngineError::ProcessFailed { .. })) {
        tracing::warn!(
            preset = preset.short_label(),
            gpu = %hw_enc.summary_badge(),
            "GPU hardware preset encode failed; transparently retrying on CPU"
        );
        return run_export_preset_once(
            tools,
            input_path,
            output_path,
            preset,
            shorts_crop_x,
            transcode,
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
async fn run_export_preset_once(
    tools: &ToolPaths,
    input_path: &Path,
    output_path: &Path,
    preset: ExportPreset,
    shorts_crop_x: f32,
    transcode: &TranscodeOptions,
    hw_enc: DetectedHwEncoders,
    duration: TimestampUs,
    has_audio: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let in_place = paths_refer_to_same_file(input_path, output_path);
    let mut tmp_guard = TempFileGuard::new(sibling_temp_output(output_path));
    let dest = if in_place {
        tmp_guard.path()
    } else {
        output_path
    };

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input_path);

    let extra_vf =
        build_video_transcode_filter(transcode, preset == ExportPreset::CustomTranscode, duration);
    let extra_af = if has_audio {
        build_audio_fade_filter(transcode.fade_in_ms, transcode.fade_out_ms, duration)
    } else {
        None
    };
    let mp4_out = is_mp4_family(dest);

    match preset {
        ExportPreset::LosslessCopy => {
            if !transcode.has_video_post_filters() {
                return Ok(());
            }
            cmd.args(["-map", "0:v:0", "-map", "0:a?", "-map", "0:s?"]);
            if let Some(ref vf) = extra_vf {
                cmd.args(["-vf", vf]);
            }
            let enc_args = build_h264_encode_args(hw_enc.h264, 18, None);
            cmd.args(&enc_args);
            if let Some(ref af) = extra_af {
                cmd.args(["-af", af, "-c:a", "aac", "-b:a", "192k"]);
            } else {
                cmd.args(["-c:a", "copy"]);
            }
            cmd.args(["-c:s", "copy"]);
            if mp4_out {
                cmd.args(["-movflags", "+faststart"]);
            }
        }
        ExportPreset::CustomTranscode => {
            cmd.args(["-map", "0:v:0", "-map", "0:a?", "-map", "0:s?"]);
            if let Some(ref vf) = extra_vf {
                cmd.args(["-vf", vf]);
            }
            let kbps = transcode.target_bitrate_kbps();
            let enc_args = match transcode.codec {
                VideoCodecChoice::H264 => build_h264_encode_args(hw_enc.h264, transcode.crf, kbps),
                VideoCodecChoice::Hevc => build_hevc_encode_args(hw_enc.hevc, transcode.crf),
                VideoCodecChoice::Av1 => {
                    build_av1_encode_args(hw_enc.av1, hw_enc.cpu_av1, transcode.crf, kbps)
                }
                VideoCodecChoice::ProRes422 => build_prores_encode_args(),
            };
            cmd.args(&enc_args);
            if let Some(ref af) = extra_af {
                if transcode.codec == VideoCodecChoice::ProRes422 {
                    cmd.args(["-af", af, "-c:a", "pcm_s16le"]);
                } else {
                    cmd.args(["-af", af, "-c:a", "aac", "-b:a", "192k"]);
                }
            } else {
                cmd.args(["-c:a", "copy"]);
            }
            cmd.args(["-c:s", "copy"]);
            if mp4_out {
                cmd.args(["-movflags", "+faststart"]);
            }
        }
        ExportPreset::Discord10MB => {
            let audio_kbps = if has_audio { 96 } else { 0 };
            let video_kbps = compute_target_video_bitrate_kbps(9_500_000, duration, audio_kbps);
            cmd.args(["-map", "0:v:0", "-map", "0:a?"]);
            let mut vfs = Vec::new();
            if let Some(ref ef) = extra_vf {
                vfs.push(ef.clone());
            }
            if video_kbps < 900 {
                vfs.push("scale='min(1280,iw)':-2:flags=lanczos".to_string());
            }
            if !vfs.is_empty() {
                cmd.args(["-vf", &vfs.join(",")]);
            }
            let enc_args = build_h264_encode_args(hw_enc.h264, 23, Some(video_kbps));
            cmd.args(&enc_args);
            if has_audio {
                if let Some(ref af) = extra_af {
                    cmd.args(["-af", af]);
                }
                cmd.args(["-c:a", "aac", "-b:a", "96k", "-ac", "2"]);
            }
            cmd.args(["-movflags", "+faststart"]);
        }
        ExportPreset::AnimatedGif => {
            let prefix = extra_vf.map(|f| format!("{f},")).unwrap_or_default();
            cmd.args([
                "-an",
                "-sn",
                "-vf",
                &format!("{prefix}fps=12,scale='min(640,iw)':-1:flags=lanczos,split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3"),
                "-loop",
                "0",
            ]);
        }
        ExportPreset::AnimatedWebp => {
            let prefix = extra_vf.map(|f| format!("{f},")).unwrap_or_default();
            cmd.args([
                "-an",
                "-sn",
                "-vf",
                &format!("{prefix}fps=15,scale='min(720,iw)':-1:flags=lanczos"),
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
        ExportPreset::HevcArchive => {
            let enc_args = build_hevc_encode_args(hw_enc.hevc, 24);
            cmd.args(["-map", "0:v:0", "-map", "0:a?", "-map", "0:s?"]);
            if let Some(ref vf) = extra_vf {
                cmd.args(["-vf", vf]);
            }
            cmd.args(&enc_args);
            if let Some(ref af) = extra_af {
                cmd.args(["-af", af, "-c:a", "aac", "-b:a", "192k"]);
            } else {
                cmd.args(["-c:a", "copy"]);
            }
            cmd.args(["-c:s", "copy", "-movflags", "+faststart"]);
        }
        ExportPreset::Shorts9x16 => {
            let base_vf = build_shorts_9x16_filter(shorts_crop_x);
            let vf = match extra_vf {
                Some(ef) => format!("{ef},{base_vf}"),
                None => base_vf,
            };
            let enc_args = build_h264_encode_args(hw_enc.h264, 19, None);
            cmd.args(["-map", "0:v:0", "-map", "0:a?", "-vf", &vf])
                .args(&enc_args);
            if let Some(ref af) = extra_af {
                cmd.args(["-af", af, "-c:a", "aac", "-b:a", "192k"]);
            } else {
                cmd.args(["-c:a", "copy"]);
            }
            cmd.args(["-movflags", "+faststart"]);
        }
        ExportPreset::AudioOnly(_) => return Ok(()),
    }

    let mut child = cmd
        .arg(dest)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });

    let status = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };

    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: if stderr.is_empty() {
                format!("{} transcode failed", preset.short_label())
            } else {
                stderr
            },
        });
    }

    if in_place {
        replace_file(tmp_guard.path(), output_path).await?;
    }
    tmp_guard.disarm();
    Ok(())
}

async fn apply_metadata_rotation_and_chapters(
    tools: &ToolPaths,
    clip_path: &Path,
    metadata: &ContainerMetadata,
    chapters: &[Chapter],
    has_video: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    let mut tmp_out = TempFileGuard::new(sibling_temp_output(clip_path));
    let mut meta_guard: Option<TempFileGuard> = None;

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if has_video && metadata.rotation != Rotation::Deg0 {
        cmd.args([
            "-display_rotation:v:0",
            &metadata.rotation.degrees().to_string(),
        ]);
    }
    cmd.arg("-i").arg(clip_path);

    let need_ffmeta = metadata.has_text_tags() || !chapters.is_empty();
    if need_ffmeta {
        let uid = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let meta_path =
            std::env::temp_dir().join(format!("snipmux_ffmeta_{}_{uid}.txt", std::process::id()));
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
    let ext = output_ext(clip_path);
    if matches!(ext, "mp4" | "mov" | "m4v") {
        cmd.args(["-movflags", "+faststart"]);
    }

    let mut child = cmd
        .arg(tmp_out.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });

    let status = tokio::select! {
        biased;
        _ = cancel_rx.changed() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            drop(meta_guard);
            return Err(MediaEngineError::Cancelled);
        }
        res = child.wait() => res?,
    };
    drop(meta_guard);

    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: if stderr.is_empty() {
                "lossless metadata/rotation remux failed".into()
            } else {
                stderr
            },
        });
    }

    replace_file(tmp_out.path(), clip_path).await?;
    tmp_out.disarm();
    Ok(())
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

/// Losslessly applies per-stream sync offsets (`-itsoffset`), track language/title metadata,
/// `default`/`forced` dispositions, and muxes any external audio/subtitle/video files.
#[allow(clippy::too_many_arguments)]
async fn apply_stream_overrides_and_external_tracks(
    tools: &ToolPaths,
    clip_path: &Path,
    selected_streams: &[usize],
    stream_overrides: &BTreeMap<usize, StreamMetadataOverride>,
    external_tracks: &[ExternalTrack],
    audio_was_mixed: bool,
    clip_duration: TimestampUs,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    for ext in external_tracks {
        if !ext.path.exists() {
            return Err(MediaEngineError::InvalidExport(format!(
                "external track file not found: {}",
                ext.path.display()
            )));
        }
    }

    let probed = crate::ffprobe::probe_with_ffprobe(tools, clip_path).await?;
    let clip_stream_count = probed.tracks.len();
    let mut tmp_out = TempFileGuard::new(sibling_temp_output(clip_path));

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);

    // Input 0 is always the base clip without offset.
    cmd.arg("-i").arg(clip_path);
    let mut next_input_idx: usize = 1;

    // Resolve per-stream overrides for clip_path's streams.
    // When audio wasn't mixed down, clip stream `i` maps directly to `selected_streams[i]`
    // (any trailing streams such as soft-muxed subtitles are preserved untouched).
    struct StreamPlan {
        map_input_idx: usize,
        map_spec: String,
        codec_override: Option<&'static str>,
        title: String,
        language: String,
        is_default: Option<bool>,
        is_forced: Option<bool>,
    }

    let mut plans: Vec<StreamPlan> = Vec::with_capacity(clip_stream_count + external_tracks.len());
    for clip_idx in 0..clip_stream_count {
        let ovr = if !audio_was_mixed {
            selected_streams
                .get(clip_idx)
                .and_then(|src_idx| stream_overrides.get(src_idx))
        } else if probed
            .tracks
            .get(clip_idx)
            .is_some_and(|t| t.kind == TrackKind::Video)
        {
            selected_streams
                .first()
                .and_then(|src_idx| stream_overrides.get(src_idx))
        } else {
            None
        };

        let map_input_idx = if let Some(o) = ovr
            && o.delay_ms != 0
        {
            let secs = StreamMetadataOverride::clamp_delay_ms(o.delay_ms) as f64 / 1_000.0;
            cmd.args(["-itsoffset", &format!("{secs:.3}")]);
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
            codec_override: None,
            title: ovr.map(|o| o.title.trim().to_string()).unwrap_or_default(),
            language: ovr
                .map(|o| o.language.trim().to_ascii_lowercase())
                .unwrap_or_default(),
            is_default: ovr.and_then(|o| o.is_default),
            is_forced: ovr.and_then(|o| o.is_forced),
        });
    }

    let mp4_target = is_mp4_family(clip_path);
    for ext in external_tracks {
        if ext.delay_ms != 0 {
            let secs = StreamMetadataOverride::clamp_delay_ms(ext.delay_ms) as f64 / 1_000.0;
            cmd.args(["-itsoffset", &format!("{secs:.3}")]);
        }
        // Bound external audio length to the exported clip duration so background music stops
        // cleanly at clip end without truncating clips when an audio voiceover is shorter.
        if ext.kind == ExternalTrackKind::Audio && clip_duration > TimestampUs::ZERO {
            cmd.args(["-t", &format!("{:.6}", clip_duration.as_secs_f64())]);
        }
        cmd.arg("-i").arg(&ext.path);
        let in_idx = next_input_idx;
        next_input_idx += 1;

        let ext_file_ext = output_ext(&ext.path).to_ascii_lowercase();
        let codec_override = match ext.kind {
            ExternalTrackKind::Subtitle if mp4_target => Some("mov_text"),
            ExternalTrackKind::Audio
                if mp4_target && matches!(ext_file_ext.as_str(), "wav" | "ogg") =>
            {
                Some("aac")
            }
            _ => None,
        };

        plans.push(StreamPlan {
            map_input_idx: in_idx,
            map_spec: ext.kind.map_spec().to_string(),
            codec_override,
            title: ext.title.trim().to_string(),
            language: ext.language.trim().to_ascii_lowercase(),
            is_default: ext.is_default.then_some(true),
            is_forced: ext.is_forced.then_some(true),
        });
    }

    for plan in &plans {
        cmd.args(["-map", &format!("{}:{}", plan.map_input_idx, plan.map_spec)]);
    }
    cmd.args(["-c", "copy"]);
    for (out_idx, plan) in plans.iter().enumerate() {
        if let Some(codec) = plan.codec_override {
            cmd.args([&format!("-c:{out_idx}"), codec]);
            if codec == "aac" {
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

    if mp4_target {
        cmd.args(["-movflags", "+faststart"]);
    }

    let mut child = cmd
        .arg(tmp_out.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });

    let status = tokio::select! {
        biased;
        _ = cancel_rx.changed() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(MediaEngineError::Cancelled);
        }
        res = child.wait() => res?,
    };

    if !status.success() {
        let stderr = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: if stderr.is_empty() {
                "lossless stream/external-track mux failed".into()
            } else {
                stderr
            },
        });
    }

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
        let ext = demux_extension_for_track(track.kind, &track.codec_name);
        let out_path = output_dir.join(format!(
            "{stem}_track{:02}_{kind_label}{lang_suffix}.{ext}",
            track.index
        ));

        let mut cmd = configure_command(&tools.ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
            .arg("-i")
            .arg(&info.path)
            .args(["-map", &format!("0:{}", track.index)]);

        let codec_lower = track.codec_name.to_ascii_lowercase();
        if track.kind == TrackKind::Subtitle
            && matches!(codec_lower.as_str(), "mov_text" | "tx3g" | "text")
        {
            cmd.args(["-c:s", "srt"]);
        } else {
            cmd.args(["-c", "copy"]);
        }
        if matches!(ext, "mp4" | "m4a" | "mov") {
            cmd.args(["-movflags", "+faststart"]);
        }

        let mut child = cmd
            .arg(&out_path)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr_handle = child.stderr.take().map(|mut err_pipe| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let _ = tokio::io::AsyncReadExt::read_to_end(&mut err_pipe, &mut buf).await;
                String::from_utf8_lossy(&buf).trim().to_string()
            })
        });

        let status = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            res = child.wait() => res?,
        };

        if !status.success() {
            let stderr = match stderr_handle {
                Some(h) => h.await.unwrap_or_default(),
                None => String::new(),
            };
            return Err(MediaEngineError::ProcessFailed {
                tool: "ffmpeg",
                message: if stderr.is_empty() {
                    format!("failed to demux track #{}", track.index)
                } else {
                    stderr
                },
            });
        }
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
            let mut seg_paths = Vec::with_capacity(total_segments);
            for (idx, seg) in req.segments.iter().enumerate() {
                let seg_path = build_segment_output_path(
                    &req.output,
                    &req.filename_template,
                    idx + 1,
                    &seg.label,
                    seg.effective_start,
                    seg.effective_end,
                );
                if paths_refer_to_same_file(&req.input, &seg_path) {
                    return Err(MediaEngineError::InvalidExport(
                        "segment output path would overwrite source input file".into(),
                    ));
                }
                seg_paths.push(seg_path);
            }

            let max_workers = export_parallelism(total_segments);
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
                        return Err(e);
                    }
                    Err(e) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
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

            let max_workers = export_parallelism(total_segments);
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
                        return Err(e);
                    }
                    Err(e) => {
                        let _ = abort_tx.send(true);
                        set.abort_all();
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

    // Pre-validate destinations before spawning parallel tasks.
    let mut seg_dests = Vec::with_capacity(total);
    for (idx, plan) in plans.iter().enumerate() {
        let seg_dest = if total == 1 {
            req.output.clone()
        } else if req.mode == ExportMode::Separate {
            let (start, end) = plan.bounds();
            let p = build_segment_output_path(
                &req.output,
                &req.filename_template,
                idx + 1,
                &plan.label,
                start,
                end,
            );
            if paths_refer_to_same_file(&req.input, &p) {
                return Err(MediaEngineError::InvalidExport(
                    "segment output path would overwrite source input file".into(),
                ));
            }
            p
        } else {
            temp_dir.join(format!("smart_seg_{:04}.{ext}", idx + 1))
        };
        seg_dests.push(seg_dest);
    }

    let max_workers = export_parallelism(total);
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
                return Err(e);
            }
            Err(e) => {
                let _ = abort_tx.send(true);
                set.abort_all();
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

    run_ffmpeg_with_progress(cmd, dur, on_progress, cancel_rx).await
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

fn output_ext(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("mkv")
}

fn is_mp4_family(path: &Path) -> bool {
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
            c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '&' | '|' | '$' | '[' | ']')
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

/// Builds a human-readable, copy-pasteable FFmpeg command preview reflecting the exact pipeline
/// steps SnipMux will execute for `req` (lossless stream copy / Smart Cut, FX, watermark,
/// subtitles, delivery preset / custom transcode, audio mix/denoise/loudnorm, external tracks,
/// metadata/rotation, and cover thumbnail).
pub fn build_ffmpeg_command_preview(req: &ExportRequest, hw_enc: DetectedHwEncoders) -> String {
    let mut lines: Vec<String> = Vec::new();
    let input_str = req.input.to_string_lossy().to_string();
    let output_str = req.output.to_string_lossy().to_string();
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
            input_str.clone(),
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
        args.push(output_str.clone());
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

    // Step 2: Optional crop / privacy blur
    if !req.video_effects.is_empty() && has_video && !req.export_preset.is_audio_only() {
        let w = req.smart_cut_hints.video_width.unwrap_or(1920);
        let h = req.smart_cut_hints.video_height.unwrap_or(1080);
        if let Some(fg) = build_video_fx_filter_complex(w, h, &req.video_effects) {
            lines.push("# Step: Freeform Crop / Privacy Blur".into());
            let mut args = vec![
                "-y".into(),
                "-i".into(),
                output_str.clone(),
                "-filter_complex".into(),
                fg,
                "-map".into(),
                "[vfx]".into(),
                "-map".into(),
                "0:a?".into(),
            ];
            args.extend(build_h264_encode_args(
                if req.use_hw_encode {
                    hw_enc.h264
                } else {
                    HwEncodeBackend::Cpu
                },
                18,
                None,
            ));
            args.extend(["-c:a".into(), "copy".into(), output_str.clone()]);
            lines.push(format_cli_line(&args));
        }
    }

    // Step 3: Speed / Reverse
    let speed = if req.speed_factor.is_finite() {
        req.speed_factor.clamp(0.25, 8.0)
    } else {
        1.0
    };
    if ((speed - 1.0).abs() > 0.01 || req.reverse) && !req.export_preset.is_audio_only() {
        let (vf, af) =
            build_speed_reverse_filters(speed, req.reverse, has_video, !selected_audio.is_empty());
        lines.push("# Step: Speed / Timelapse / Reverse".into());
        let mut args = vec!["-y".into(), "-i".into(), output_str.clone()];
        if let Some(v) = vf {
            args.extend(["-vf".into(), v]);
        }
        if let Some(a) = af {
            args.extend(["-af".into(), a]);
        }
        args.push(output_str.clone());
        lines.push(format_cli_line(&args));
    }

    // Step 4: Watermark overlay
    if let Some(ref wm) = req.watermark
        && has_video
        && !req.export_preset.is_audio_only()
    {
        lines.push("# Step: PNG Watermark Overlay".into());
        let args = vec![
            "-y".into(),
            "-i".into(),
            output_str.clone(),
            "-i".into(),
            wm.image_path.to_string_lossy().to_string(),
            "-filter_complex".into(),
            build_watermark_filter_complex(wm),
            "-map".into(),
            "[vout]".into(),
            "-map".into(),
            "0:a?".into(),
            "-c:a".into(),
            "copy".into(),
            output_str.clone(),
        ];
        lines.push(format_cli_line(&args));
    }

    // Step 5: Subtitles
    if req.subtitles.as_ref().is_some_and(|s| !s.is_empty())
        && req.subtitle_export != SubtitleExportMode::None
    {
        lines.push(format!(
            "# Step: Subtitles ({:?}, style={})",
            req.subtitle_export,
            req.caption_style.label()
        ));
    }

    // Step 6: Delivery preset / Custom transcode / HDR->SDR / Fades
    let eff_hw = if req.use_hw_encode {
        hw_enc
    } else {
        DetectedHwEncoders {
            cpu_av1: hw_enc.cpu_av1,
            ..DetectedHwEncoders::default()
        }
    };
    if req.export_preset == ExportPreset::CustomTranscode
        || (req.export_preset == ExportPreset::LosslessCopy
            && req.transcode.has_video_post_filters())
    {
        lines.push(format!(
            "# Step: {} ({}, CRF {}, scale={})",
            if req.export_preset == ExportPreset::CustomTranscode {
                "Custom Transcode"
            } else {
                "HDR->SDR / Fades"
            },
            req.transcode.codec.label(),
            req.transcode.crf,
            req.transcode.resolution.label()
        ));
        let mut args = vec!["-y".into(), "-i".into(), output_str.clone()];
        if let Some(vf) = build_video_transcode_filter(
            &req.transcode,
            req.export_preset == ExportPreset::CustomTranscode,
            total_dur,
        ) {
            args.extend(["-vf".into(), vf]);
        }
        let kbps = req.transcode.target_bitrate_kbps();
        match req.transcode.codec {
            VideoCodecChoice::H264 => {
                args.extend(build_h264_encode_args(eff_hw.h264, req.transcode.crf, kbps))
            }
            VideoCodecChoice::Hevc => {
                args.extend(build_hevc_encode_args(eff_hw.hevc, req.transcode.crf))
            }
            VideoCodecChoice::Av1 => args.extend(build_av1_encode_args(
                eff_hw.av1,
                eff_hw.cpu_av1,
                req.transcode.crf,
                kbps,
            )),
            VideoCodecChoice::ProRes422 => args.extend(build_prores_encode_args()),
        }
        if let Some(af) = build_audio_fade_filter(
            req.transcode.fade_in_ms,
            req.transcode.fade_out_ms,
            total_dur,
        ) {
            args.extend(["-af".into(), af, "-c:a".into(), "aac".into()]);
        } else {
            args.extend(["-c:a".into(), "copy".into()]);
        }
        args.push(output_str.clone());
        lines.push(format_cli_line(&args));
    } else if req.export_preset != ExportPreset::LosslessCopy {
        lines.push(format!(
            "# Step: Preset {} ({})",
            req.export_preset.short_label(),
            req.export_preset.description()
        ));
    }

    // Step 7: Audio mixdown / voice denoise / -14 LUFS
    if let Some(plan) = build_audio_filter_plan(&selected_audio, &req.audio_options) {
        lines.push("# Step: Audio Processing (Mixdown / Denoise / -14 LUFS)".into());
        let args = vec![
            "-y".into(),
            "-i".into(),
            output_str.clone(),
            "-filter_complex".into(),
            plan.filter_complex,
            "-c:v".into(),
            "copy".into(),
            output_str.clone(),
        ];
        lines.push(format_cli_line(&args));
    }

    // Step 8: External tracks, per-stream sync delay & language/disposition flags
    if !req.external_tracks.is_empty() || req.stream_overrides.values().any(|o| !o.is_empty()) {
        lines.push(format!(
            "# Step: Lossless Stream Overrides ({} override(s), {} external track(s))",
            req.stream_overrides.len(),
            req.external_tracks.len()
        ));
        let mut args = vec!["-y".into(), "-i".into(), output_str.clone()];
        for ext in &req.external_tracks {
            if ext.delay_ms != 0 {
                args.extend([
                    "-itsoffset".into(),
                    format!("{:.3}", ext.delay_ms as f64 / 1000.0),
                ]);
            }
            args.extend(["-i".into(), ext.path.to_string_lossy().to_string()]);
        }
        args.extend(["-c".into(), "copy".into(), output_str.clone()]);
        lines.push(format_cli_line(&args));
    }

    // Step 9: Metadata, rotation, chapters & cover art
    if req.metadata.has_overrides() || !req.chapters.is_empty() {
        lines.push(format!(
            "# Step: Lossless Container Tags / Rotation ({}) / {} Chapter(s)",
            req.metadata.rotation.label(),
            req.chapters.len()
        ));
    }
    if req.cover_frame_pts.is_some() {
        lines.push("# Step: Embed Lossless Cover Thumbnail (`attached_pic`)".into());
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
        assert_eq!(vf4.as_deref(), Some("setpts=PTS/4.0000"));
        assert_eq!(af4.as_deref(), Some("atempo=2.0,atempo=2.0000"));

        let (vf_rev, af_rev) = build_speed_reverse_filters(0.5, true, true, true);
        assert_eq!(vf_rev.as_deref(), Some("setpts=PTS/0.5000,reverse"));
        assert_eq!(af_rev.as_deref(), Some("atempo=0.5000,areverse"));
    }

    #[test]
    fn test_ffmpeg_command_preview_reflects_pipeline_options() {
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
        assert!(preview.contains("scale=-2:'min(720,ih)'"));
        assert!(preview.contains("-itsoffset 0.150"));
    }
}
