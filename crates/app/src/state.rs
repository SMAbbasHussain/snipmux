use crate::icons;
use crate::theme;
use crate::widgets::batch_modal::{self, BatchModalAction, BatchPhase};
use crate::widgets::crop_guide::{self, ViewportOverlayMode};
use crate::widgets::export_modal::{self, ExportModalAction, ExportPhase};
use crate::widgets::hint;
use crate::widgets::join_modal::{self, JoinModalAction};
use crate::widgets::menu_bar::{self, MenuCommand, MenuContext, TopMenu};
use crate::widgets::segment_list::{self, SegmentAction};
use crate::widgets::subtitle_panel::{
    self, ModelDownloadPhase, SubtitleAction, SubtitlePanelCache, TranscribePhase,
};
use crate::widgets::timeline_canvas::{TimelineCanvas, TimelineEvent, TimelineThumbnail};
use crate::widgets::track_panel::{self, StreamAction};
use crate::widgets::video_viewport::VideoViewport;
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::{
    button, canvas, column, container, image, rich_text, row, rule, slider, span, stack, text,
};
use iced::{Alignment, Color, Element, Event, Font, Length, Padding, Subscription, Task, window};
use media_core::{
    AppPreferences, AudioProcessingOptions, BlurRegion, BlurStyle, CaptionPosition,
    CaptionStylePreset, Chapter, ContainerMetadata, CustomCaptionStyle, CutList,
    CutListExportFormat, CutMode, EffectiveSegment, ExportPreset, ExternalTrack, JoinCompatibility,
    JoinItem, MAX_RECENT_FILES, MediaInfo, PeakPyramid, PreviewCutsAction, ProbeSource,
    ProjectFile, SilenceConfig, SmartCutPlan, SnapMode, StreamMetadataOverride, SubtitleFormat,
    SubtitleIssue, SubtitleLintConfig, SubtitleTrack, TimeRange, TimestampUs, TrackKind,
    TranscodeOptions, VideoEffects, WatermarkConfig, add_chapter_marker, chapters_from_segments,
    default_autosave_path, detect_silences_from_pyramid, estimate_export_bytes, export_cut_list,
    next_common_language, non_silent_ranges, strip_markup_tags, validate_join_compatibility,
};
use media_engine::{
    AudioPlayer, BatchItemResult, BatchJobRequest, BatchOperation, BatchQueueProgress,
    DetectedHwEncoders, ExportMode, ExportProgress, ExportRequest, HwAccelMode, MasterClock,
    ModelDownloadProgress, SmartCutCodecHints, SubtitleExportMode, ThumbnailStrip, ToolPaths,
    TranscribeProgress, TranscribeRequest, VideoDecoderHandle, WhisperModelPreset, Yuv420Frame,
    build_ffmpeg_command_preview, capture_frame_snapshot, default_snapshot_filename,
    demux_all_tracks, detect_black_frames_cancellable, detect_hw_encoders,
    detect_scenes_cancellable, discover_local_models, discover_whisper_cli,
    download_whisper_preset, extract_embedded_subtitle_cancellable, install_whisper_cli,
    probe_media, ranges_from_split_points, run_batch_join, run_batch_queue, run_lossless_export,
    run_whisper_transcription, spawn_thumbnail_extraction, spawn_waveform_extraction,
};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

const MIN_TIMELINE_VIEW_US: i64 = 500_000; // 0.5s max zoom-in
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);
const PLAYBACK_RATES: &[f64] = &[0.5, 1.0, 1.5, 2.0];
const WHISPER_LANGUAGES: &[&str] = &["en", "auto", "es", "fr", "de", "ja", "zh"];
const MAX_UNIFIED_UNDO: usize = 200;
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(450);
const PREFS_DEBOUNCE: Duration = Duration::from_millis(400);
const SUBTITLE_DRAG_LINT_THROTTLE: Duration = Duration::from_millis(120);
const DEFAULT_STATUS_TEXT: &str =
    "Ready — drop MP4, MKV, MOV, WebM, TS, .snipmux.json, or .srt/.vtt/.ass";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarTab {
    #[default]
    Segments,
    Subtitles,
    Streams,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UndoDomain {
    CutList,
    Subtitles,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WhisperDownloadKind {
    Model(WhisperModelPreset),
    Cli,
}

#[derive(Debug, Clone)]
pub struct ExportSnapshot {
    pub session_id: u64,
    pub cut_mode: CutMode,
    pub export_mode: ExportMode,
    pub export_preset: ExportPreset,
    pub export_container: String,
    pub filename_template: String,
    pub subtitle_export: SubtitleExportMode,
    pub caption_style: CaptionStylePreset,
    pub custom_caption_style: CustomCaptionStyle,
    pub watermark: Option<WatermarkConfig>,
    pub shorts_crop_x: f32,
    pub video_effects: VideoEffects,
    pub audio_options: AudioProcessingOptions,
    pub use_hw_encode: bool,
    pub speed_factor: f64,
    pub reverse: bool,
    pub cover_frame_pts: Option<TimestampUs>,
    pub metadata: ContainerMetadata,
    pub external_tracks: Vec<ExternalTrack>,
    pub stream_overrides: BTreeMap<usize, StreamMetadataOverride>,
    pub transcode: TranscodeOptions,
    pub segments: Vec<EffectiveSegment>,
    pub smart_cut_plans: Option<Vec<SmartCutPlan>>,
    pub selected_streams: Vec<usize>,
    pub subtitles: Option<SubtitleTrack>,
    pub chapters: Vec<Chapter>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Noop,
    DialogCancelled,
    StartupProbeFinished {
        whisper_cli_available: bool,
        local_models: Vec<(Option<WhisperModelPreset>, PathBuf)>,
        recoverable_autosave: Option<(PathBuf, PathBuf)>,
    },
    FlushAutosave(u64),
    FlushPrefs(u64),
    FlushSubtitleLint(u64, u64),
    OpenFileDialog,
    OpenPath(PathBuf),
    ClearRecentFiles,
    RecoverAutosave,
    DiscardAutosave,
    SaveProjectDialog,
    SaveProjectTo(u64, Option<PathBuf>),
    ProjectSaved(u64, Result<PathBuf, String>),
    SaveSnapshotDialog,
    SaveSnapshotTo(u64, TimestampUs, Option<PathBuf>),
    SnapshotFinished(u64, Result<PathBuf, String>),
    ExportCutListDialog(CutListExportFormat),
    ExportCutListTo(u64, CutListExportFormat, Option<PathBuf>),
    CutListExported(u64, CutListExportFormat, Result<PathBuf, String>),
    LoadProjectDialog,
    LoadProjectFrom(Option<PathBuf>),
    ProjectLoaded(Result<Box<ProjectFile>, String>),
    MediaProbed(u64, Result<MediaInfo, String>),
    HwEncodersDetected(DetectedHwEncoders),
    Tick,
    TogglePlayPause,
    TogglePreviewCutsOnly,
    ToggleMute,
    ToggleHwAccel,
    SetVolume(f32),
    SetPlaybackRate(f64),
    CyclePlaybackRate,
    ShuttleReverse,
    ShuttleForward,
    Seek(TimestampUs),
    StepFrames(i64),
    StepKeyframe(i32),
    SetInAtPlayhead,
    SetOutAtPlayhead,
    CycleCutMode,
    SetCutMode(CutMode),
    Undo,
    Redo,
    ZoomFit,
    ZoomBy(f64),
    ToggleTimelineThumbnails,
    ToggleVerticalGuide,
    SetOverlayMode(ViewportOverlayMode),
    CycleBlurStyle,
    ClearVideoEffects,
    CropGuide(crop_guide::CropGuideEvent),
    Stream(StreamAction),
    ExternalTrackPicked(u64, Option<PathBuf>),
    DemuxDirPicked(u64, Option<PathBuf>),
    DemuxFinished(u64, u64, Result<Vec<PathBuf>, String>),
    SelectSidebarTab(SidebarTab),
    Timeline(TimelineEvent),
    Segment(SegmentAction),
    SceneDetectFinished(u64, Result<Vec<TimestampUs>, String>),
    BlackDetectFinished(u64, Result<Vec<TimeRange>, String>),
    Subtitle(SubtitleAction),
    SubtitleFilePicked(u64, Option<PathBuf>),
    SubtitleFileLoaded(u64, PathBuf, Result<SubtitleTrack, String>),
    TranslationFilePicked(u64, Option<PathBuf>),
    TranslationFileLoaded(u64, PathBuf, Result<SubtitleTrack, String>),
    SubtitleExportPicked(u64, Option<PathBuf>, SubtitleFormat),
    SubtitleExported(u64, Result<PathBuf, String>),
    EmbeddedSubtitleExtracted(u64, Result<SubtitleTrack, String>),
    WhisperModelPicked(Option<PathBuf>),
    WhisperModelDownloadFinished(u64, WhisperModelPreset, Result<PathBuf, String>),
    WhisperCliInstallFinished(u64, Result<PathBuf, String>),
    TranscribeFinished(u64, Result<SubtitleTrack, String>),
    OpenExportModal,
    ExportModal(ExportModalAction),
    WatermarkImagePicked(Option<PathBuf>),
    ExportDestinationPicked(Box<ExportSnapshot>, Option<PathBuf>),
    ExportFinished(u64, Result<Vec<PathBuf>, String>),
    OpenJoinModal,
    JoinModal(JoinModalAction),
    JoinFilesPicked(Option<Vec<PathBuf>>),
    #[cfg(test)]
    JoinItemProbed(u64, Result<MediaInfo, String>),
    JoinBatchProbed(u64, Vec<Result<MediaInfo, String>>),
    JoinDestinationPicked(u64, Option<PathBuf>),
    JoinFinished(u64, Result<PathBuf, String>),
    OpenBatchModal,
    BatchModal(BatchModalAction),
    BatchFilesPicked(Option<Vec<PathBuf>>),
    BatchOutputDirPicked(u64, Option<PathBuf>),
    BatchFinished(u64, PathBuf, Result<Vec<BatchItemResult>, String>),
    MenuToggle(TopMenu),
    MenuHover(TopMenu),
    MenuClose,
    MenuExec(MenuCommand),
    CloseMedia,
    OpenShortcutsModal,
    CloseShortcutsModal,
    FileDropped(PathBuf),
    KeyPressed(Key, Modifiers),
    WindowCloseRequested,
}

#[derive(Default)]
struct LiveCaptionCache {
    cue_ids: Vec<u64>,
    active_word_indices: Vec<Option<usize>>,
    style: CaptionStylePreset,
    subtitle_rev: u64,
    cues: Vec<LiveCaptionCue>,
    combined_text: String,
    combined_upper: String,
    combined_translation: String,
}

struct LoadedSession {
    info: MediaInfo,
    specs_summary: String,
    show_hours: bool,
    duration_label: String,
    cut_list: CutList,
    cached_effective_segments: Vec<EffectiveSegment>,
    cached_smart_edges: usize,
    cached_ffmpeg_cmd: String,
    chapters: Vec<Chapter>,
    subtitles: Option<SubtitleTrack>,
    subtitle_rev: u64,
    subtitle_issues: Vec<SubtitleIssue>,
    subtitle_issue_ids: HashSet<u64>,
    subtitle_filler_count: usize,
    subtitle_has_word_timings: bool,
    subtitle_has_translations: bool,
    subtitle_search_matches: Option<HashSet<u64>>,
    last_subtitle_lint: Option<Instant>,
    subtitle_lint_gen: u64,
    subtitle_scroll_y: f32,
    subtitle_viewport_h: f32,
    segment_scroll_y: f32,
    segment_viewport_h: f32,
    live_caption_cache: LiveCaptionCache,
    undo_history: VecDeque<UndoDomain>,
    redo_history: VecDeque<UndoDomain>,
    selected_streams: BTreeSet<usize>,
    external_tracks: Vec<ExternalTrack>,
    stream_overrides: BTreeMap<usize, StreamMetadataOverride>,
    active_audio_stream: Option<usize>,
    playhead: TimestampUs,
    view_start: TimestampUs,
    view_end: TimestampUs,
    playing: bool,
    awaiting_scrub_frame: bool,
    clock: MasterClock,
    audio: AudioPlayer,
    decoder: Option<VideoDecoderHandle>,
    latest_frame: Option<Arc<Yuv420Frame>>,
    waveform_rx: Option<watch::Receiver<Arc<PeakPyramid>>>,
    waveform_cancel: Option<watch::Sender<bool>>,
    latest_waveform: Option<Arc<PeakPyramid>>,
    thumb_rx: Option<watch::Receiver<Arc<ThumbnailStrip>>>,
    thumb_cancel: Option<watch::Sender<bool>>,
    thumbnails: Vec<TimelineThumbnail>,
    timeline_cache: canvas::Cache,
}

impl LoadedSession {
    fn invalidate_timeline_cache(&self) {
        self.timeline_cache.clear();
    }

    fn record_undo(&mut self, domain: UndoDomain) {
        if self.undo_history.len() >= MAX_UNIFIED_UNDO {
            self.undo_history.pop_front();
        }
        self.undo_history.push_back(domain);
        self.redo_history.clear();
    }

    fn reset_subtitle_undo_history(&mut self) {
        let filter_stack = |stack: &mut VecDeque<UndoDomain>| {
            let mut next = VecDeque::with_capacity(stack.len());
            while let Some(d) = stack.pop_front() {
                match d {
                    UndoDomain::CutList => next.push_back(UndoDomain::CutList),
                    UndoDomain::Both => next.push_back(UndoDomain::CutList),
                    UndoDomain::Subtitles => {}
                }
            }
            *stack = next;
        };
        filter_stack(&mut self.undo_history);
        filter_stack(&mut self.redo_history);
    }

    fn refresh_cut_cache(&mut self, cut_mode: CutMode) {
        let snap = match cut_mode {
            CutMode::KeyframeSnap(s) => s,
            CutMode::SmartCut => SnapMode::Exact,
        };
        self.cached_effective_segments = self
            .cut_list
            .effective_cut_ranges(&self.info.keyframes, snap);
        self.cached_smart_edges = if cut_mode == CutMode::SmartCut {
            self.cut_list
                .smart_cut_plans(&self.info.keyframes)
                .iter()
                .filter(|p| p.leading_reencode.is_some())
                .count()
        } else {
            0
        };
        self.invalidate_timeline_cache();
    }

    fn refresh_subtitle_metadata(&mut self, search_open: bool, search_query: &str) {
        self.subtitle_rev = self.subtitle_rev.saturating_add(1);
        if let Some(ref sub) = self.subtitles {
            self.subtitle_filler_count = sub.count_filler_cues();
            self.subtitle_has_word_timings = sub.cues().iter().any(|c| !c.words.is_empty());
            self.subtitle_has_translations = sub
                .cues()
                .iter()
                .any(|c| c.translation.as_ref().is_some_and(|t| !t.trim().is_empty()));
        } else {
            self.subtitle_filler_count = 0;
            self.subtitle_has_word_timings = false;
            self.subtitle_has_translations = false;
        }
        self.refresh_subtitle_search_matches(search_open, search_query);
    }

    fn refresh_subtitle_search_matches(&mut self, search_open: bool, search_query: &str) {
        self.subtitle_search_matches = if search_open
            && !search_query.trim().is_empty()
            && let Some(ref sub) = self.subtitles
        {
            Some(sub.search_cue_ids(search_query).into_iter().collect())
        } else {
            None
        };
    }

    fn refresh_subtitle_issues(&mut self) {
        self.subtitle_issues = self
            .subtitles
            .as_ref()
            .map(|t| t.lint(SubtitleLintConfig::default()))
            .unwrap_or_default();
        self.subtitle_issue_ids = self.subtitle_issues.iter().map(|i| i.cue_id).collect();
        self.last_subtitle_lint = Some(Instant::now());
        self.invalidate_timeline_cache();
    }

    fn refresh_live_captions(&mut self, style: CaptionStylePreset) {
        let Some(ref sub) = self.subtitles else {
            if !self.live_caption_cache.cues.is_empty() {
                self.live_caption_cache = LiveCaptionCache::default();
            }
            return;
        };
        let is_karaoke = style == CaptionStylePreset::KaraokeHighlight;
        let mut ids: Vec<u64> = Vec::new();
        let mut word_idxs: Vec<Option<usize>> = Vec::new();
        for c in sub.active_cues_iter_at(self.playhead) {
            ids.push(c.id);
            if is_karaoke {
                word_idxs.push(c.active_word_index_at(self.playhead));
            }
        }
        if self.live_caption_cache.subtitle_rev == self.subtitle_rev
            && self.live_caption_cache.style == style
            && self.live_caption_cache.cue_ids == ids
            && (!is_karaoke || self.live_caption_cache.active_word_indices == word_idxs)
        {
            return;
        }

        let mut cues = Vec::with_capacity(ids.len());
        let mut combined_text = String::new();
        let mut combined_translation = String::new();
        for c in sub.active_cues_iter_at(self.playhead) {
            let cleaned = strip_markup_tags(&c.text);
            if cleaned.trim().is_empty() {
                continue;
            }
            if !combined_text.is_empty() {
                combined_text.push('\n');
            }
            combined_text.push_str(&cleaned);

            let words: Vec<String> = if is_karaoke {
                if !c.words.is_empty() {
                    c.words.iter().map(|w| w.text.clone()).collect()
                } else {
                    cleaned.split_whitespace().map(str::to_string).collect()
                }
            } else {
                Vec::new()
            };
            let active_word_idx = is_karaoke
                .then(|| c.active_word_index_at(self.playhead))
                .flatten();
            let translation = c
                .translation
                .as_deref()
                .map(strip_markup_tags)
                .filter(|s| !s.trim().is_empty());
            if let Some(ref tr) = translation {
                if !combined_translation.is_empty() {
                    combined_translation.push('\n');
                }
                combined_translation.push_str(tr);
            }
            cues.push(LiveCaptionCue {
                words,
                active_word_idx,
            });
        }
        let combined_upper = if style == CaptionStylePreset::ShortsBoldYellow {
            combined_text.to_uppercase()
        } else {
            String::new()
        };
        self.live_caption_cache = LiveCaptionCache {
            cue_ids: ids,
            active_word_indices: word_idxs,
            style,
            subtitle_rev: self.subtitle_rev,
            cues,
            combined_text,
            combined_upper,
            combined_translation,
        };
    }

    fn has_selected_video(&self) -> bool {
        self.info
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Video && self.selected_streams.contains(&t.index))
    }

    fn text_subtitle_stream(&self) -> Option<usize> {
        self.info
            .tracks
            .iter()
            .find(|t| {
                t.kind == TrackKind::Subtitle
                    && !matches!(
                        t.codec_name.to_ascii_lowercase().as_str(),
                        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub"
                    )
            })
            .map(|t| t.index)
    }
}

impl Drop for LoadedSession {
    fn drop(&mut self) {
        self.audio.pause();
        if let Some(tx) = self.waveform_cancel.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.thumb_cancel.take() {
            let _ = tx.send(true);
        }
    }
}

fn build_specs_summary(info: &MediaInfo) -> String {
    let mut specs = Vec::with_capacity(4);
    if let Some(v) = info.primary_video_track() {
        specs.push(v.codec_name.to_ascii_uppercase());
        if let (Some(w), Some(h)) = (v.width, v.height) {
            specs.push(format!("{w}×{h}"));
        }
        let fps = info.fps();
        if fps.is_finite() && fps > 0.0 {
            specs.push(format!("{fps:.2} fps"));
        }
    } else if let Some(a) = info.primary_audio_track() {
        specs.push(a.codec_name.to_ascii_uppercase());
        if let Some(sr) = a.sample_rate {
            specs.push(format!("{:.1} kHz", sr as f64 / 1000.0));
        }
    }
    let src_tag = match info.probe_source {
        ProbeSource::PureRustMp4 => "MP4 Native",
        ProbeSource::PureRustMkv => "MKV Native",
        ProbeSource::Ffprobe => "ffprobe",
    };
    specs.push(src_tag.to_string());
    specs.join(" · ")
}

fn format_tc_short(t: TimestampUs, show_hours: bool) -> String {
    let full = t.format_hms_ms();
    if show_hours {
        full
    } else {
        full.strip_prefix("00:").unwrap_or(&full).to_string()
    }
}

fn sanitize_status_text(raw: &str) -> String {
    let single_line = raw.replace(['\r', '\n'], " ");
    if single_line.chars().count() > 110 {
        let mut s: String = single_line.chars().take(108).collect();
        s.push('…');
        s
    } else {
        single_line
    }
}

pub struct AppState {
    tools: Option<ToolPaths>,
    tool_error: Option<String>,
    open_seq: u64,
    session_id: u64,
    export_job_id: u64,
    transcribe_job_id: u64,
    extract_sub_job_id: u64,
    extract_sub_cancel_tx: Option<watch::Sender<bool>>,
    detect_job_id: u64,
    detect_busy: bool,
    detect_cancel_tx: Option<watch::Sender<bool>>,
    demux_job_id: u64,
    demux_cancel_tx: Option<watch::Sender<bool>>,
    export_dialog_open: bool,
    file_dialog_open: bool,
    loading_path: Option<PathBuf>,
    pending_project: Option<(u64, ProjectFile)>,
    status_message: Option<String>,
    sanitized_status: String,
    autosave_gen: u64,
    autosave_dirty: bool,
    prefs_gen: u64,
    prefs_dirty: bool,
    cut_mode: CutMode,
    silence_cfg: SilenceConfig,
    volume: f32,
    muted: bool,
    playback_rate: f64,
    preview_cuts_only: bool,
    hw_accel: HwAccelMode,
    hw_encode: bool,
    detected_hw_encoders: DetectedHwEncoders,
    detected_hw_badge: Option<String>,
    show_timeline_thumbnails: bool,
    show_vertical_guide: bool,
    overlay_mode: ViewportOverlayMode,
    shorts_crop_x: f32,
    video_effects: VideoEffects,
    audio_options: AudioProcessingOptions,
    transcode_options: TranscodeOptions,
    blur_style: BlurStyle,
    sidebar_tab: SidebarTab,
    open_menu: Option<TopMenu>,
    shortcuts_open: bool,
    renaming_segment: Option<(u64, String)>,
    renaming_stream: Option<(usize, String)>,
    demux_busy: bool,
    last_segment_click: Option<(u64, Instant)>,
    editing_cue: Option<(u64, String)>,
    editing_translation: Option<(u64, String)>,
    bilingual_mode: bool,
    sync_panel_open: bool,
    sync_point_a: Option<(TimestampUs, TimestampUs)>,
    sync_point_b: Option<(TimestampUs, TimestampUs)>,
    subtitle_search_open: bool,
    subtitle_search_query: String,
    subtitle_replace_query: String,
    session: Option<LoadedSession>,
    export_open: bool,
    export_mode: ExportMode,
    export_preset: ExportPreset,
    export_container: String,
    filename_template: String,
    recent_files: Vec<PathBuf>,
    recoverable_autosave: Option<(PathBuf, PathBuf)>,
    export_metadata: ContainerMetadata,
    export_write_chapters: bool,
    export_speed_factor: f64,
    export_reverse: bool,
    export_embed_cover: bool,
    subtitle_export: SubtitleExportMode,
    caption_style: CaptionStylePreset,
    custom_caption_style: CustomCaptionStyle,
    watermark: Option<WatermarkConfig>,
    ffmpeg_cmd_open: bool,
    export_phase: ExportPhase,
    export_progress_rx: Option<mpsc::UnboundedReceiver<ExportProgress>>,
    export_cancel_tx: Option<watch::Sender<bool>>,
    join_open: bool,
    join_job_id: u64,
    join_probe_seq: u64,
    join_probing_count: usize,
    join_items: Vec<JoinItem>,
    join_compat: JoinCompatibility,
    join_container: String,
    join_reencode: bool,
    join_phase: ExportPhase,
    join_progress_rx: Option<mpsc::UnboundedReceiver<ExportProgress>>,
    join_cancel_tx: Option<watch::Sender<bool>>,
    batch_open: bool,
    batch_job_id: u64,
    batch_files: Vec<PathBuf>,
    batch_operation: BatchOperation,
    batch_normalize_lufs: bool,
    batch_use_hw_encode: bool,
    batch_phase: BatchPhase,
    batch_progress_rx: Option<mpsc::UnboundedReceiver<BatchQueueProgress>>,
    batch_cancel_tx: Option<watch::Sender<bool>>,
    whisper_expanded: bool,
    whisper_cli_available: bool,
    whisper_preset: WhisperModelPreset,
    whisper_language: String,
    whisper_use_gpu: bool,
    local_whisper_models: Vec<(Option<WhisperModelPreset>, PathBuf)>,
    whisper_model_path: Option<PathBuf>,
    model_download_job_id: u64,
    model_download_kind: Option<WhisperDownloadKind>,
    model_download_phase: ModelDownloadPhase,
    model_download_progress_rx: Option<mpsc::UnboundedReceiver<ModelDownloadProgress>>,
    model_download_cancel_tx: Option<watch::Sender<bool>>,
    transcribe_phase: TranscribePhase,
    transcribe_progress_rx: Option<mpsc::UnboundedReceiver<TranscribeProgress>>,
    transcribe_cancel_tx: Option<watch::Sender<bool>>,
}

impl Drop for AppState {
    fn drop(&mut self) {
        if self.prefs_dirty {
            self.write_prefs_sync();
            self.prefs_dirty = false;
        }
        if self.autosave_dirty {
            self.write_autosave_sync();
            self.autosave_dirty = false;
        }
        if let Some(tx) = self.export_cancel_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.join_cancel_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.batch_cancel_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.transcribe_cancel_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.model_download_cancel_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.demux_cancel_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.detect_cancel_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.extract_sub_cancel_tx.take() {
            let _ = tx.send(true);
        }
    }
}

fn find_model_in_cache(
    models: &[(Option<WhisperModelPreset>, PathBuf)],
    preset: WhisperModelPreset,
) -> Option<PathBuf> {
    models
        .iter()
        .find(|(p, _)| *p == Some(preset))
        .map(|(_, path)| path.clone())
}

impl AppState {
    pub fn boot(initial_path: Option<PathBuf>) -> (Self, Task<Message>) {
        let (tools, tool_error) = match ToolPaths::discover(None) {
            Ok(t) => (Some(t), None),
            Err(e) => (None, Some(e.to_string())),
        };

        let prefs = if cfg!(test) {
            AppPreferences::default()
        } else {
            AppPreferences::load_default()
        };

        let default_preset = WhisperModelPreset::default();
        let initial_sanitized =
            sanitize_status_text(tool_error.as_deref().unwrap_or(DEFAULT_STATUS_TEXT));
        let mut state = Self {
            tools,
            tool_error,
            open_seq: 0,
            session_id: 0,
            export_job_id: 0,
            transcribe_job_id: 0,
            extract_sub_job_id: 0,
            extract_sub_cancel_tx: None,
            detect_job_id: 0,
            detect_busy: false,
            detect_cancel_tx: None,
            demux_job_id: 0,
            demux_cancel_tx: None,
            export_dialog_open: false,
            file_dialog_open: false,
            loading_path: None,
            pending_project: None,
            status_message: None,
            sanitized_status: initial_sanitized,
            autosave_gen: 0,
            autosave_dirty: false,
            prefs_gen: 0,
            prefs_dirty: false,
            cut_mode: prefs.cut_mode,
            silence_cfg: SilenceConfig::default(),
            volume: prefs.volume,
            muted: prefs.muted,
            playback_rate: 1.0,
            preview_cuts_only: prefs.preview_cuts_only,
            hw_accel: if prefs.hw_decode {
                HwAccelMode::Auto
            } else {
                HwAccelMode::Off
            },
            hw_encode: prefs.hw_encode,
            detected_hw_encoders: DetectedHwEncoders::default(),
            detected_hw_badge: cfg!(test).then(|| "CPU".to_string()),
            show_timeline_thumbnails: prefs.show_timeline_thumbnails,
            show_vertical_guide: false,
            overlay_mode: ViewportOverlayMode::Off,
            shorts_crop_x: 0.0,
            video_effects: VideoEffects::default(),
            audio_options: AudioProcessingOptions::default(),
            transcode_options: TranscodeOptions::default(),
            blur_style: BlurStyle::Gaussian,
            sidebar_tab: SidebarTab::Segments,
            open_menu: None,
            shortcuts_open: false,
            renaming_segment: None,
            renaming_stream: None,
            demux_busy: false,
            last_segment_click: None,
            editing_cue: None,
            editing_translation: None,
            bilingual_mode: false,
            sync_panel_open: false,
            sync_point_a: None,
            sync_point_b: None,
            subtitle_search_open: false,
            subtitle_search_query: String::new(),
            subtitle_replace_query: String::new(),
            session: None,
            export_open: false,
            export_mode: ExportMode::Merge,
            export_preset: ExportPreset::LosslessCopy,
            export_container: prefs.export_container,
            filename_template: prefs.filename_template,
            recent_files: prefs.recent_files,
            recoverable_autosave: None,
            export_metadata: ContainerMetadata::default(),
            export_write_chapters: true,
            export_speed_factor: 1.0,
            export_reverse: false,
            export_embed_cover: false,
            subtitle_export: SubtitleExportMode::None,
            caption_style: prefs.caption_style,
            custom_caption_style: CustomCaptionStyle::default(),
            watermark: None,
            ffmpeg_cmd_open: false,
            export_phase: ExportPhase::Ready,
            export_progress_rx: None,
            export_cancel_tx: None,
            join_open: false,
            join_job_id: 0,
            join_probe_seq: 0,
            join_probing_count: 0,
            join_items: Vec::new(),
            join_compat: validate_join_compatibility(&[]),
            join_container: "mp4".to_string(),
            join_reencode: false,
            join_phase: ExportPhase::Ready,
            join_progress_rx: None,
            join_cancel_tx: None,
            batch_open: false,
            batch_job_id: 0,
            batch_files: Vec::new(),
            batch_operation: BatchOperation::Remux {
                container: "mp4".into(),
            },
            batch_normalize_lufs: false,
            batch_use_hw_encode: prefs.hw_encode,
            batch_phase: BatchPhase::Ready,
            batch_progress_rx: None,
            batch_cancel_tx: None,
            whisper_expanded: true,
            whisper_cli_available: cfg!(test),
            whisper_preset: default_preset,
            whisper_language: prefs.whisper_language,
            whisper_use_gpu: prefs.whisper_use_gpu,
            local_whisper_models: Vec::new(),
            whisper_model_path: None,
            model_download_job_id: 0,
            model_download_kind: None,
            model_download_phase: ModelDownloadPhase::Idle,
            model_download_progress_rx: None,
            model_download_cancel_tx: None,
            transcribe_phase: TranscribePhase::Idle,
            transcribe_progress_rx: None,
            transcribe_cancel_tx: None,
        };

        let open_task = match initial_path {
            Some(p)
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json")) =>
            {
                Task::done(Message::LoadProjectFrom(Some(p)))
            }
            Some(p) if SubtitleFormat::from_path(&p).is_some() => {
                state.set_status(
                    "Open a video first, then drop or import a subtitle file (.srt/.vtt/.ass).",
                );
                Task::none()
            }
            Some(p) => Task::done(Message::OpenPath(p)),
            None => Task::none(),
        };
        let hw_probe_task = if cfg!(test) {
            Task::none()
        } else if let Some(tools) = state.tools.clone() {
            Task::perform(
                async move { detect_hw_encoders(&tools).await },
                Message::HwEncodersDetected,
            )
        } else {
            Task::none()
        };
        let startup_probe_task = if cfg!(test) {
            Task::none()
        } else {
            Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        let whisper_cli_available = discover_whisper_cli(None).is_some();
                        let local_models = discover_local_models();
                        let auto_path = default_autosave_path();
                        let recoverable_autosave = std::fs::read_to_string(&auto_path)
                            .ok()
                            .and_then(|raw| ProjectFile::from_json(&raw).ok())
                            .filter(|proj| proj.media_path.exists())
                            .map(|proj| (auto_path, proj.media_path));
                        (whisper_cli_available, local_models, recoverable_autosave)
                    })
                    .await
                    .unwrap_or_default()
                },
                |(whisper_cli_available, local_models, recoverable_autosave)| {
                    Message::StartupProbeFinished {
                        whisper_cli_available,
                        local_models,
                        recoverable_autosave,
                    }
                },
            )
        };
        (
            state,
            Task::batch([open_task, hw_probe_task, startup_probe_task]),
        )
    }

    pub fn title(&self) -> String {
        if let Some(ref sess) = self.session {
            let name = sess
                .info
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Untitled");
            format!("SnipMux — {name}")
        } else {
            "SnipMux — Pure-Rust Lossless Video Trimmer".to_string()
        }
    }

    /// Adaptive UI polling interval to achieve 0% idle CPU when paused and settled:
    /// - 60 Hz (`16 ms`) during active playback or pending scrub decode.
    /// - 20 Hz (`50 ms`) when only background waveform/export/transcription progress is running.
    /// - `None` (0 timers, 0 wakeups/sec) when idle.
    pub fn tick_interval(&self) -> Option<Duration> {
        let needs_fast_tick = self.session.as_ref().is_some_and(|s| {
            s.playing
                || s.awaiting_scrub_frame
                || s.decoder.as_ref().is_some_and(|d| d.has_pending_scrub())
        });
        if needs_fast_tick {
            return Some(Duration::from_millis(16));
        }
        let has_bg_work = self
            .session
            .as_ref()
            .is_some_and(|s| s.waveform_rx.is_some() || s.thumb_rx.is_some())
            || matches!(self.export_phase, ExportPhase::Running(_))
            || matches!(self.join_phase, ExportPhase::Running(_))
            || matches!(self.batch_phase, BatchPhase::Running(_))
            || matches!(self.transcribe_phase, TranscribePhase::Running(_))
            || matches!(
                self.model_download_phase,
                ModelDownloadPhase::Downloading(_)
            );
        if has_bg_work {
            Some(Duration::from_millis(50))
        } else {
            None
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let events = iced::event::listen_with(|event, status, _window| match event {
            Event::Window(window::Event::FileDropped(path)) => Some(Message::FileDropped(path)),
            Event::Window(window::Event::CloseRequested) => Some(Message::WindowCloseRequested),
            Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. })
                if status == iced::event::Status::Ignored =>
            {
                Some(Message::KeyPressed(key, modifiers))
            }
            _ => None,
        });
        if let Some(interval) = self.tick_interval() {
            let tick = iced::time::every(interval).map(|_| Message::Tick);
            Subscription::batch([events, tick])
        } else {
            events
        }
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        self.sanitized_status = sanitize_status_text(&text);
        self.status_message = Some(text);
    }

    fn effective_snap_mode(&self) -> SnapMode {
        match self.cut_mode {
            CutMode::KeyframeSnap(s) => s,
            CutMode::SmartCut => SnapMode::Exact,
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Noop => Task::none(),

            Message::DialogCancelled => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::StartupProbeFinished {
                whisper_cli_available,
                local_models,
                recoverable_autosave,
            } => {
                self.whisper_cli_available = whisper_cli_available;
                self.local_whisper_models = local_models;
                if self.whisper_model_path.is_none() {
                    self.whisper_model_path =
                        find_model_in_cache(&self.local_whisper_models, self.whisper_preset);
                }
                if self.session.is_none() && self.loading_path.is_none() {
                    self.recoverable_autosave = recoverable_autosave;
                }
                Task::none()
            }

            Message::FlushAutosave(rev) => {
                if rev == self.autosave_gen && self.autosave_dirty {
                    self.autosave_dirty = false;
                    return self.spawn_autosave_task();
                }
                Task::none()
            }

            Message::FlushPrefs(rev) => {
                if rev == self.prefs_gen && self.prefs_dirty {
                    self.prefs_dirty = false;
                    return self.spawn_prefs_save_task();
                }
                Task::none()
            }

            Message::FlushSubtitleLint(sid, rev) => {
                if sid == self.session_id
                    && let Some(ref mut sess) = self.session
                    && sess.subtitle_lint_gen == rev
                {
                    sess.refresh_subtitle_issues();
                }
                Task::none()
            }

            Message::OpenFileDialog => {
                if self.file_dialog_open {
                    return Task::none();
                }
                self.file_dialog_open = true;
                Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Open Video or Audio File")
                            .add_filter(
                                "Media Files",
                                &[
                                    "mp4", "mkv", "mov", "webm", "ts", "m2ts", "avi", "m4v", "flv",
                                    "mp3", "wav", "flac",
                                ],
                            )
                            .pick_file()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    |opt| match opt {
                        Some(p) => Message::OpenPath(p),
                        None => Message::DialogCancelled,
                    },
                )
            }

            Message::SaveProjectDialog => {
                if self.file_dialog_open {
                    return Task::none();
                }
                let Some(ref sess) = self.session else {
                    return Task::none();
                };
                self.file_dialog_open = true;
                let sid = self.session_id;
                let stem = sess
                    .info
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("project");
                let default_name = format!("{stem}.snipmux.json");
                let default_dir = sess.info.path.parent().map(PathBuf::from);
                Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Save SnipMux Project")
                            .set_file_name(&default_name)
                            .add_filter("SnipMux Project", &["json"]);
                        if let Some(d) = default_dir {
                            dlg = dlg.set_directory(d);
                        }
                        dlg.save_file().await.map(|h| h.path().to_path_buf())
                    },
                    move |opt| Message::SaveProjectTo(sid, opt),
                )
            }

            Message::SaveProjectTo(_, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::SaveSnapshotDialog => {
                if self.file_dialog_open {
                    return Task::none();
                }
                let Some(ref sess) = self.session else {
                    return Task::none();
                };
                if sess.info.primary_video_track().is_none() {
                    self.set_status("Snapshots require a video stream.");
                    return Task::none();
                }
                self.file_dialog_open = true;
                let sid = self.session_id;
                let pts = sess.playhead;
                let default_name = default_snapshot_filename(&sess.info.path, pts, "png");
                let default_dir = sess.info.path.parent().map(PathBuf::from);
                Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Save Full-Resolution Frame Snapshot")
                            .set_file_name(&default_name)
                            .add_filter("PNG Image", &["png"])
                            .add_filter("JPEG Image", &["jpg", "jpeg"])
                            .add_filter("WebP Image", &["webp"]);
                        if let Some(d) = default_dir {
                            dlg = dlg.set_directory(d);
                        }
                        dlg.save_file().await.map(|h| h.path().to_path_buf())
                    },
                    move |opt| Message::SaveSnapshotTo(sid, pts, opt),
                )
            }

            Message::SaveSnapshotTo(_, _, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::SaveSnapshotTo(sid, pts, Some(dest)) => {
                self.file_dialog_open = false;
                if sid != self.session_id {
                    return Task::none();
                }
                let (Some(tools), Some(sess)) = (self.tools.clone(), self.session.as_ref()) else {
                    return Task::none();
                };
                let Some(vid) = sess.info.primary_video_track() else {
                    return Task::none();
                };
                let input = sess.info.path.clone();
                let vid_idx = vid.index;
                self.set_status(format!(
                    "Capturing full-res frame at {}…",
                    pts.format_hms_ms()
                ));
                Task::perform(
                    async move {
                        capture_frame_snapshot(&tools, &input, vid_idx, pts, &dest)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |res| Message::SnapshotFinished(sid, res),
                )
            }

            Message::SnapshotFinished(sid, res) => {
                if sid != self.session_id {
                    return Task::none();
                }
                match res {
                    Ok(path) => {
                        self.set_status(format!("Saved frame snapshot: {}", path.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("Snapshot failed: {err}"));
                    }
                }
                Task::none()
            }

            Message::SaveProjectTo(sid, Some(dest)) => {
                self.file_dialog_open = false;
                if sid != self.session_id {
                    return Task::none();
                }
                let Some(project) = self.build_project_snapshot() else {
                    return Task::none();
                };
                if cfg!(test) {
                    match project.to_json_pretty() {
                        Ok(json) => match std::fs::write(&dest, json) {
                            Ok(()) => {
                                self.clear_autosave_file();
                                self.set_status(format!("Saved project: {}", dest.display()));
                            }
                            Err(e) => {
                                self.set_status(format!("Failed to write project: {e}"));
                            }
                        },
                        Err(e) => {
                            self.set_status(format!("Failed to serialize project: {e}"));
                        }
                    }
                    Task::none()
                } else {
                    Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || {
                                let json = project
                                    .to_json_pretty()
                                    .map_err(|e| format!("Failed to serialize project: {e}"))?;
                                std::fs::write(&dest, json)
                                    .map_err(|e| format!("Failed to write project: {e}"))?;
                                Ok(dest)
                            })
                            .await
                            .unwrap_or_else(|e| Err(format!("Save task failed: {e}")))
                        },
                        move |res| Message::ProjectSaved(sid, res),
                    )
                }
            }

            Message::ProjectSaved(sid, res) => {
                if sid != self.session_id {
                    return Task::none();
                }
                match res {
                    Ok(path) => {
                        self.clear_autosave_file();
                        self.set_status(format!("Saved project: {}", path.display()));
                    }
                    Err(err) => self.set_status(err),
                }
                Task::none()
            }

            Message::ExportCutListDialog(fmt) => {
                if self.file_dialog_open {
                    return Task::none();
                }
                let Some(ref sess) = self.session else {
                    return Task::none();
                };
                self.file_dialog_open = true;
                let sid = self.session_id;
                let default_name = format!(
                    "{}_cutlist.{}",
                    sess.info
                        .path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("snipmux"),
                    fmt.extension()
                );
                let ext = fmt.extension();
                let filter_name = fmt.filter_name();
                let start_dir = sess.info.path.parent().map(PathBuf::from);
                Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title(format!("Export {}", fmt.label()))
                            .set_file_name(default_name)
                            .add_filter(filter_name, &[ext]);
                        if let Some(dir) = start_dir {
                            dlg = dlg.set_directory(dir);
                        }
                        dlg.save_file().await.map(|h| h.path().to_path_buf())
                    },
                    move |opt| Message::ExportCutListTo(sid, fmt, opt),
                )
            }

            Message::ExportCutListTo(_, _, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::ExportCutListTo(sid, fmt, Some(dest)) => {
                self.file_dialog_open = false;
                if sid == self.session_id
                    && let Some(ref sess) = self.session
                {
                    let body =
                        export_cut_list(fmt, &sess.info, sess.cut_list.segments(), &sess.chapters);
                    if cfg!(test) {
                        match std::fs::write(&dest, body.as_bytes()) {
                            Ok(()) => {
                                self.set_status(format!(
                                    "Exported {} to {}",
                                    fmt.label(),
                                    dest.display()
                                ));
                            }
                            Err(e) => {
                                self.set_status(format!("Failed to export {}: {e}", fmt.label()));
                            }
                        }
                        return Task::none();
                    }
                    return Task::perform(
                        async move {
                            tokio::fs::write(&dest, body.as_bytes())
                                .await
                                .map(|()| dest)
                                .map_err(|e| e.to_string())
                        },
                        move |res| Message::CutListExported(sid, fmt, res),
                    );
                }
                Task::none()
            }

            Message::CutListExported(sid, fmt, res) => {
                if sid != self.session_id {
                    return Task::none();
                }
                match res {
                    Ok(dest) => {
                        self.set_status(format!("Exported {} to {}", fmt.label(), dest.display()));
                    }
                    Err(e) => {
                        self.set_status(format!("Failed to export {}: {e}", fmt.label()));
                    }
                }
                Task::none()
            }

            Message::LoadProjectDialog => {
                if self.file_dialog_open {
                    return Task::none();
                }
                self.file_dialog_open = true;
                Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Open SnipMux Project")
                            .add_filter("SnipMux Project", &["json"])
                            .pick_file()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    Message::LoadProjectFrom,
                )
            }

            Message::LoadProjectFrom(None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::LoadProjectFrom(Some(path)) => {
                self.file_dialog_open = false;
                if cfg!(test) {
                    match std::fs::read_to_string(&path) {
                        Ok(raw) => match ProjectFile::from_json(&raw) {
                            Ok(proj) => {
                                let media_path = proj.media_path.clone();
                                self.open_path_internal(media_path, Some(proj))
                            }
                            Err(e) => {
                                self.set_status(format!("Invalid project JSON: {e}"));
                                Task::none()
                            }
                        },
                        Err(e) => {
                            self.set_status(format!("Failed to read project: {e}"));
                            Task::none()
                        }
                    }
                } else {
                    Task::perform(
                        async move {
                            let raw = tokio::fs::read_to_string(&path)
                                .await
                                .map_err(|e| format!("Failed to read project: {e}"))?;
                            ProjectFile::from_json(&raw)
                                .map(Box::new)
                                .map_err(|e| format!("Invalid project JSON: {e}"))
                        },
                        Message::ProjectLoaded,
                    )
                }
            }

            Message::ProjectLoaded(res) => match res {
                Ok(proj) => {
                    let media_path = proj.media_path.clone();
                    self.open_path_internal(media_path, Some(*proj))
                }
                Err(e) => {
                    self.set_status(e);
                    Task::none()
                }
            },

            Message::OpenPath(path) => {
                self.file_dialog_open = false;
                self.open_path_internal(path, None)
            }

            Message::ClearRecentFiles => {
                self.recent_files.clear();
                self.set_status("Cleared recent files list");
                self.schedule_prefs_save()
            }

            Message::RecoverAutosave => {
                if let Some((autosave_path, _)) = self.recoverable_autosave.take() {
                    self.update(Message::LoadProjectFrom(Some(autosave_path)))
                } else {
                    Task::none()
                }
            }

            Message::DiscardAutosave => {
                self.clear_autosave_file();
                self.set_status("Discarded previous unsaved session");
                Task::none()
            }

            Message::MediaProbed(seq, Ok(mut info)) => {
                if seq != self.open_seq {
                    return Task::none();
                }
                let Some(tools) = self.tools.clone() else {
                    self.loading_path = None;
                    self.pending_project = None;
                    self.set_status("FFmpeg/ffprobe not available.");
                    return Task::none();
                };
                info.duration = info.duration.max(TimestampUs::ZERO);
                self.loading_path = None;
                self.session_id = self.session_id.saturating_add(1);
                self.cancel_session_jobs();
                let has_video = info.primary_video_track().is_some();
                self.reset_session_scoped_state(has_video);

                let source_label = match info.probe_source {
                    ProbeSource::PureRustMp4 => "Pure-Rust MP4",
                    ProbeSource::PureRustMkv => "Pure-Rust MKV",
                    ProbeSource::Ffprobe => "ffprobe",
                };
                tracing::info!(
                    path = %info.path.display(),
                    probe_ms = info.probe_elapsed_us as f64 / 1000.0,
                    source = source_label,
                    keyframes = info.keyframes.len(),
                    chapters = info.chapters.len(),
                    "opened media file"
                );
                self.set_status(format!(
                    "Indexed in {:.2} ms ({source_label}) · {} keyframes{}",
                    info.probe_elapsed_us as f64 / 1000.0,
                    info.keyframes.len(),
                    if info.chapters.is_empty() {
                        String::new()
                    } else {
                        format!(" · {} chapters", info.chapters.len())
                    }
                ));

                // Default export container matches source container when supported.
                let ext = info
                    .path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "mp4".into());
                self.export_container = if export_modal::CONTAINERS.contains(&ext.as_str()) {
                    ext
                } else {
                    "mkv".into()
                };

                let mut selected_streams: BTreeSet<usize> =
                    info.default_selected_streams().into_iter().collect();
                let duration = info.duration.max(TimestampUs(1));
                let mut cut_list = CutList::new(duration);
                let mut chapters = info.chapters.clone();
                let mut restored_subtitles: Option<SubtitleTrack> = None;
                let mut restored_external_tracks: Vec<ExternalTrack> = Vec::new();
                let mut restored_stream_overrides: BTreeMap<usize, StreamMetadataOverride> =
                    BTreeMap::new();

                // Restore pending `.snipmux.json` project state paired with this exact open sequence.
                if let Some((proj_seq, proj)) = self.pending_project.take()
                    && proj_seq == seq
                {
                    cut_list = proj.cut_list;
                    cut_list.sanitize_for_duration(duration);
                    restored_subtitles = proj.subtitles;
                    self.export_metadata = proj.metadata;
                    restored_external_tracks = proj.external_tracks;
                    restored_stream_overrides = proj.stream_overrides;
                    if !proj.chapters.is_empty() {
                        chapters = proj.chapters;
                    }
                    self.cut_mode = proj.cut_mode;
                    if let Some(c) = proj.export_container
                        && export_modal::CONTAINERS.contains(&c.as_str())
                    {
                        self.export_container = c;
                    }
                    let valid_stream_ids: BTreeSet<usize> =
                        info.tracks.iter().map(|t| t.index).collect();
                    let restored: BTreeSet<usize> = proj
                        .selected_streams
                        .into_iter()
                        .filter(|id| valid_stream_ids.contains(id))
                        .collect();
                    if !restored.is_empty() {
                        selected_streams = restored;
                    }
                    if restored_subtitles.as_ref().is_some_and(|t| !t.is_empty()) {
                        self.subtitle_export = SubtitleExportMode::SoftMux;
                        self.whisper_expanded = false;
                    }
                    self.set_status(format!(
                        "Restored project ({} segments{}) · {:.2} ms ({source_label})",
                        cut_list.segments().len(),
                        restored_subtitles
                            .as_ref()
                            .map(|t| format!(", {} cues", t.len()))
                            .unwrap_or_default(),
                        info.probe_elapsed_us as f64 / 1000.0,
                    ));
                } else {
                    self.whisper_expanded = true;
                }

                // Explicitly drop previous session (audio stream + decoder + waveform worker) BEFORE
                // opening the new `cpal::Stream` so exclusive audio backends never collide!
                self.session = None;
                self.recoverable_autosave = None;

                let clock = MasterClock::new();
                clock.set_rate(self.playback_rate);
                let mut audio = if cfg!(test) {
                    AudioPlayer::new_silent(clock.clone())
                } else {
                    AudioPlayer::new(clock.clone())
                };
                audio.set_volume(self.volume);
                audio.set_muted(self.muted);

                let decoder = if has_video {
                    let dec = VideoDecoderHandle::spawn(tools.clone(), &info, clock.clone());
                    dec.set_hw_accel(self.hw_accel);
                    dec.request_scrub_frame(TimestampUs::ZERO);
                    Some(dec)
                } else {
                    None
                };
                let awaiting_scrub_frame = decoder.is_some();

                let active_audio_stream = info.primary_audio_track().map(|a| a.index);
                let (waveform_rx, waveform_cancel) = match active_audio_stream {
                    Some(aud_idx) => {
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        let rx = spawn_waveform_extraction(
                            tools.clone(),
                            info.path.clone(),
                            aud_idx,
                            duration,
                            cancel_rx,
                        );
                        (Some(rx), Some(cancel_tx))
                    }
                    None => (None, None),
                };

                // Lazy thumbnail extraction: only spawn FFmpeg thumbnails when enabled.
                let (thumb_rx, thumb_cancel) = if cfg!(test) || !self.show_timeline_thumbnails {
                    (None, None)
                } else if let Some(vid) = info.primary_video_track() {
                    let (cancel_tx, cancel_rx) = watch::channel(false);
                    let rx = spawn_thumbnail_extraction(
                        tools,
                        info.path.clone(),
                        vid.index,
                        vid.width.unwrap_or(640),
                        vid.height.unwrap_or(360),
                        duration,
                        cancel_rx,
                    );
                    (Some(rx), Some(cancel_tx))
                } else {
                    (None, None)
                };

                let specs_summary = build_specs_summary(&info);
                let show_hours = info.duration.0 >= 3_600_000_000;
                let duration_label = format!("/ {}", format_tc_short(info.duration, show_hours));
                let opened_path = info.path.clone();

                let mut sess = LoadedSession {
                    info,
                    specs_summary,
                    show_hours,
                    duration_label,
                    cut_list,
                    cached_effective_segments: Vec::new(),
                    cached_smart_edges: 0,
                    cached_ffmpeg_cmd: String::new(),
                    chapters,
                    subtitles: restored_subtitles,
                    subtitle_rev: 0,
                    subtitle_issues: Vec::new(),
                    subtitle_issue_ids: HashSet::new(),
                    subtitle_filler_count: 0,
                    subtitle_has_word_timings: false,
                    subtitle_has_translations: false,
                    subtitle_search_matches: None,
                    last_subtitle_lint: None,
                    subtitle_lint_gen: 0,
                    subtitle_scroll_y: 0.0,
                    subtitle_viewport_h: 0.0,
                    segment_scroll_y: 0.0,
                    segment_viewport_h: 0.0,
                    live_caption_cache: LiveCaptionCache::default(),
                    undo_history: VecDeque::new(),
                    redo_history: VecDeque::new(),
                    selected_streams,
                    external_tracks: restored_external_tracks,
                    stream_overrides: restored_stream_overrides,
                    active_audio_stream,
                    playhead: TimestampUs::ZERO,
                    view_start: TimestampUs::ZERO,
                    view_end: TimestampUs(duration.0.max(1)),
                    playing: false,
                    awaiting_scrub_frame,
                    clock,
                    audio,
                    decoder,
                    latest_frame: None,
                    waveform_rx,
                    waveform_cancel,
                    latest_waveform: None,
                    thumb_rx,
                    thumb_cancel,
                    thumbnails: Vec::new(),
                    timeline_cache: canvas::Cache::new(),
                };
                sess.refresh_cut_cache(self.cut_mode);
                sess.refresh_subtitle_metadata(
                    self.subtitle_search_open,
                    &self.subtitle_search_query,
                );
                sess.refresh_subtitle_issues();
                sess.refresh_live_captions(self.caption_style);
                self.session = Some(sess);
                self.record_recent_file(opened_path)
            }

            Message::MediaProbed(seq, Err(err)) => {
                if seq != self.open_seq {
                    return Task::none();
                }
                self.loading_path = None;
                self.pending_project = None;
                self.set_status(format!("Failed to open media: {err}"));
                Task::none()
            }

            Message::HwEncodersDetected(detected) => {
                self.detected_hw_encoders = detected;
                self.detected_hw_badge = Some(detected.summary_badge());
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }

            Message::Tick => {
                if let Some(ref mut sess) = self.session {
                    if let Some(ref dec) = sess.decoder {
                        // Observe scrub settle BEFORE reading `latest_frame()` so the SeqCst
                        // happens-before chain guarantees we never clear `awaiting_scrub_frame`
                        // before picking up the final decoded frame.
                        let settled = !dec.has_pending_scrub();
                        if let Some(frame) = dec.latest_frame() {
                            let is_newer = sess
                                .latest_frame
                                .as_ref()
                                .is_none_or(|cur| frame.generation != cur.generation);
                            if is_newer {
                                sess.latest_frame = Some(frame);
                            }
                        }
                        if sess.awaiting_scrub_frame && settled {
                            sess.awaiting_scrub_frame = false;
                        }
                    } else {
                        sess.awaiting_scrub_frame = false;
                    }
                    if let Some(ref mut rx) = sess.waveform_rx {
                        match rx.has_changed() {
                            Ok(true) => {
                                let latest = rx.borrow_and_update().clone();
                                let done = latest.is_finished();
                                sess.latest_waveform = Some(latest);
                                sess.invalidate_timeline_cache();
                                if done {
                                    sess.waveform_rx = None;
                                }
                            }
                            Ok(false) => {
                                if sess.latest_waveform.is_none() {
                                    let initial = rx.borrow().clone();
                                    if initial.is_finished() || initial.level_len(0) > 0 {
                                        let done = initial.is_finished();
                                        sess.latest_waveform = Some(initial);
                                        sess.invalidate_timeline_cache();
                                        if done {
                                            sess.waveform_rx = None;
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                // Worker finished and dropped its sender: take final snapshot and stop polling.
                                let final_wf = rx.borrow().clone();
                                if final_wf.level_len(0) > 0 || final_wf.is_finished() {
                                    sess.latest_waveform = Some(final_wf);
                                    sess.invalidate_timeline_cache();
                                }
                                sess.waveform_rx = None;
                            }
                        }
                    }
                    if let Some(ref mut rx) = sess.thumb_rx {
                        let sync_thumbs =
                            |strip: &ThumbnailStrip, dest: &mut Vec<TimelineThumbnail>| {
                                let existing = dest.len();
                                if strip.len() > existing {
                                    for f in &strip.frames()[existing..] {
                                        dest.push(TimelineThumbnail {
                                            pts: f.pts,
                                            width: f.width,
                                            height: f.height,
                                            handle: image::Handle::from_rgba(
                                                f.width,
                                                f.height,
                                                f.rgba.to_vec(),
                                            ),
                                        });
                                    }
                                    true
                                } else {
                                    false
                                }
                            };
                        match rx.has_changed() {
                            Ok(true) => {
                                let strip = rx.borrow_and_update().clone();
                                if sync_thumbs(&strip, &mut sess.thumbnails) {
                                    sess.invalidate_timeline_cache();
                                }
                                if strip.is_finished() {
                                    sess.thumb_rx = None;
                                }
                            }
                            Ok(false) => {
                                if sess.thumbnails.is_empty() {
                                    let strip = rx.borrow().clone();
                                    if sync_thumbs(&strip, &mut sess.thumbnails) {
                                        sess.invalidate_timeline_cache();
                                    }
                                    if strip.is_finished() {
                                        sess.thumb_rx = None;
                                    }
                                }
                            }
                            Err(_) => {
                                let strip = rx.borrow().clone();
                                if sync_thumbs(&strip, &mut sess.thumbnails) {
                                    sess.invalidate_timeline_cache();
                                }
                                sess.thumb_rx = None;
                            }
                        }
                    }
                    let mut preview_jump_to: Option<TimestampUs> = None;
                    if sess.playing {
                        let now_pts = sess.clock.current_pts();
                        if now_pts >= sess.info.duration {
                            sess.audio.pause();
                            if let Some(ref dec) = sess.decoder {
                                dec.pause();
                            }
                            sess.playing = false;
                            sess.awaiting_scrub_frame = false;
                            sess.playhead = sess.info.duration;
                        } else if self.preview_cuts_only {
                            match sess.cut_list.preview_kept_target(now_pts) {
                                PreviewCutsAction::KeepPlaying => {
                                    sess.playhead = now_pts;
                                }
                                PreviewCutsAction::JumpTo(target) => {
                                    sess.playhead = target;
                                    preview_jump_to = Some(target);
                                }
                                PreviewCutsAction::StopAtEnd(end_pts) => {
                                    sess.audio.pause();
                                    if let Some(ref dec) = sess.decoder {
                                        dec.pause();
                                    }
                                    sess.playing = false;
                                    sess.awaiting_scrub_frame = false;
                                    sess.playhead = end_pts;
                                }
                            }
                        } else {
                            sess.playhead = now_pts;
                        }
                        sess.refresh_live_captions(self.caption_style);
                    }
                    if let Some(jump_target) = preview_jump_to {
                        self.start_playback_from(jump_target);
                    }
                }
                if let Some(ref mut rx) = self.export_progress_rx {
                    while let Ok(prog) = rx.try_recv() {
                        if matches!(self.export_phase, ExportPhase::Running(_)) {
                            self.export_phase = ExportPhase::Running(prog);
                        }
                    }
                }
                if let Some(ref mut rx) = self.join_progress_rx {
                    while let Ok(prog) = rx.try_recv() {
                        if matches!(self.join_phase, ExportPhase::Running(_)) {
                            self.join_phase = ExportPhase::Running(prog);
                        }
                    }
                }
                if let Some(ref mut rx) = self.batch_progress_rx {
                    while let Ok(prog) = rx.try_recv() {
                        if matches!(self.batch_phase, BatchPhase::Running(_)) {
                            self.batch_phase = BatchPhase::Running(prog);
                        }
                    }
                }
                if let Some(ref mut rx) = self.transcribe_progress_rx {
                    while let Ok(prog) = rx.try_recv() {
                        if matches!(self.transcribe_phase, TranscribePhase::Running(_)) {
                            self.transcribe_phase = TranscribePhase::Running(prog);
                        }
                    }
                }
                if let Some(ref mut rx) = self.model_download_progress_rx {
                    while let Ok(prog) = rx.try_recv() {
                        if matches!(
                            self.model_download_phase,
                            ModelDownloadPhase::Downloading(_)
                        ) {
                            self.model_download_phase = ModelDownloadPhase::Downloading(prog);
                        }
                    }
                }
                Task::none()
            }

            Message::TogglePlayPause => {
                if self.session.as_ref().is_some_and(|s| s.playing) {
                    self.pause_playback();
                } else {
                    self.play_from_current_playhead();
                }
                Task::none()
            }

            Message::TogglePreviewCutsOnly => {
                self.preview_cuts_only = !self.preview_cuts_only;
                self.set_status(if self.preview_cuts_only {
                    "Preview Cuts Only ON — playback skips cut-out segments automatically"
                } else {
                    "Preview Cuts Only OFF — normal full-timeline playback"
                });
                self.schedule_prefs_save()
            }

            Message::ToggleMute => {
                self.muted = !self.muted;
                if let Some(ref mut sess) = self.session {
                    sess.audio.set_muted(self.muted);
                }
                self.schedule_prefs_save()
            }

            Message::ToggleHwAccel => {
                self.hw_accel = match self.hw_accel {
                    HwAccelMode::Off => HwAccelMode::Auto,
                    HwAccelMode::Auto => HwAccelMode::Off,
                };
                if let Some(ref sess) = self.session
                    && let Some(ref dec) = sess.decoder
                {
                    dec.set_hw_accel(self.hw_accel);
                }
                self.set_status(match self.hw_accel {
                    HwAccelMode::Auto => {
                        "Hardware decode enabled (D3D11VA / VAAPI / VideoToolbox for 4K HEVC/AV1)."
                    }
                    HwAccelMode::Off => "Hardware decode disabled (low-latency CPU decode active).",
                });
                self.schedule_prefs_save()
            }

            Message::SetVolume(vol) => {
                if !vol.is_finite() {
                    return Task::none();
                }
                self.volume = vol.clamp(0.0, 1.0);
                if self.volume > 0.01 && self.muted {
                    self.muted = false;
                }
                if let Some(ref mut sess) = self.session {
                    sess.audio.set_volume(self.volume);
                    sess.audio.set_muted(self.muted);
                }
                self.schedule_prefs_save()
            }

            Message::SetPlaybackRate(rate) => {
                self.apply_playback_rate(rate);
                Task::none()
            }

            Message::CyclePlaybackRate => {
                let idx = PLAYBACK_RATES
                    .iter()
                    .position(|&r| (r - self.playback_rate).abs() < 0.05)
                    .unwrap_or(1);
                let next = PLAYBACK_RATES[(idx + 1) % PLAYBACK_RATES.len()];
                self.apply_playback_rate(next);
                Task::none()
            }

            Message::ShuttleReverse => {
                if let Some(ref sess) = self.session {
                    if sess.playing {
                        if let Some(prev) = PLAYBACK_RATES
                            .iter()
                            .rev()
                            .copied()
                            .find(|&r| r < self.playback_rate - 0.05)
                        {
                            self.apply_playback_rate(prev);
                        } else {
                            let target =
                                TimestampUs(sess.playhead.0.saturating_sub(1_000_000).max(0));
                            self.seek_to(target);
                        }
                    } else {
                        let target = TimestampUs(sess.playhead.0.saturating_sub(500_000).max(0));
                        self.seek_to(target);
                    }
                }
                Task::none()
            }

            Message::ShuttleForward => {
                if let Some(ref sess) = self.session {
                    if sess.playing {
                        if let Some(next) = PLAYBACK_RATES
                            .iter()
                            .copied()
                            .find(|&r| r > self.playback_rate + 0.05)
                        {
                            self.apply_playback_rate(next);
                        }
                    } else {
                        self.play_from_current_playhead();
                    }
                }
                Task::none()
            }

            Message::Seek(t) => {
                self.seek_to(t);
                Task::none()
            }

            Message::StepFrames(delta) => {
                if let Some(ref sess) = self.session {
                    let fps = sess.info.fps();
                    let safe_fps = if fps.is_finite() && fps > 0.0 {
                        fps.clamp(1.0, 240.0)
                    } else {
                        30.0
                    };
                    let frame_us = (1_000_000.0 / safe_fps).round() as i64;
                    let target = TimestampUs(
                        sess.playhead
                            .0
                            .saturating_add(delta.saturating_mul(frame_us)),
                    )
                    .clamp(TimestampUs::ZERO, sess.info.duration.max(TimestampUs::ZERO));
                    self.seek_to(target);
                }
                Task::none()
            }

            Message::StepKeyframe(dir) => {
                if let Some(ref sess) = self.session {
                    let target = if dir < 0 {
                        sess.info.keyframes.prev_strict(sess.playhead)
                    } else {
                        sess.info.keyframes.next_strict(sess.playhead)
                    };
                    if let Some(kf) = target {
                        self.seek_to(kf);
                    }
                }
                Task::none()
            }

            Message::SetInAtPlayhead => {
                let mut mutated = false;
                let cut_mode = self.cut_mode;
                if let Some(ref mut sess) = self.session
                    && let Some(id) = sess.cut_list.active_segment_id()
                {
                    let prev_start = sess
                        .cut_list
                        .segments()
                        .iter()
                        .find(|s| s.id == id)
                        .map(|s| s.start);
                    match sess.cut_list.set_in_point(id, sess.playhead) {
                        Ok(()) => {
                            if prev_start != Some(sess.playhead) {
                                sess.record_undo(UndoDomain::CutList);
                                sess.refresh_cut_cache(cut_mode);
                                mutated = true;
                            }
                        }
                        Err(e) => self.set_status(e.to_string()),
                    }
                }
                if mutated {
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::SetOutAtPlayhead => {
                let mut mutated = false;
                let cut_mode = self.cut_mode;
                if let Some(ref mut sess) = self.session
                    && let Some(id) = sess.cut_list.active_segment_id()
                {
                    let prev_end = sess
                        .cut_list
                        .segments()
                        .iter()
                        .find(|s| s.id == id)
                        .map(|s| s.end);
                    match sess.cut_list.set_out_point(id, sess.playhead) {
                        Ok(()) => {
                            if prev_end != Some(sess.playhead) {
                                sess.record_undo(UndoDomain::CutList);
                                sess.refresh_cut_cache(cut_mode);
                                mutated = true;
                            }
                        }
                        Err(e) => self.set_status(e.to_string()),
                    }
                }
                if mutated {
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::CycleCutMode => {
                self.cut_mode = match self.cut_mode {
                    CutMode::KeyframeSnap(SnapMode::PreviousKeyframe) => {
                        CutMode::KeyframeSnap(SnapMode::NearestKeyframe)
                    }
                    CutMode::KeyframeSnap(SnapMode::NearestKeyframe) => {
                        CutMode::KeyframeSnap(SnapMode::Exact)
                    }
                    CutMode::KeyframeSnap(SnapMode::Exact) => CutMode::SmartCut,
                    CutMode::SmartCut => CutMode::KeyframeSnap(SnapMode::PreviousKeyframe),
                };
                if let Some(ref mut sess) = self.session {
                    sess.refresh_cut_cache(self.cut_mode);
                }
                self.refresh_ffmpeg_cmd_preview_if_open();
                self.schedule_prefs_save()
            }

            Message::SetCutMode(mode) => {
                if self.cut_mode != mode {
                    self.cut_mode = mode;
                    if let Some(ref mut sess) = self.session {
                        sess.refresh_cut_cache(self.cut_mode);
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_prefs_save();
                }
                Task::none()
            }

            Message::Undo => {
                let mut changed = false;
                let cut_mode = self.cut_mode;
                let caption_style = self.caption_style;
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let mut undo_msg: Option<String> = None;

                if let Some(ref mut sess) = self.session {
                    let domain = sess.undo_history.pop_back().or_else(|| {
                        if self.sidebar_tab == SidebarTab::Subtitles
                            && sess
                                .subtitles
                                .as_ref()
                                .is_some_and(|s| s.undo_label().is_some())
                        {
                            Some(UndoDomain::Subtitles)
                        } else if sess.cut_list.undo_label().is_some() {
                            Some(UndoDomain::CutList)
                        } else if sess
                            .subtitles
                            .as_ref()
                            .is_some_and(|s| s.undo_label().is_some())
                        {
                            Some(UndoDomain::Subtitles)
                        } else {
                            None
                        }
                    });
                    if let Some(dom) = domain {
                        match dom {
                            UndoDomain::CutList => {
                                let label = sess.cut_list.undo_label();
                                if sess.cut_list.undo() {
                                    sess.redo_history.push_back(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    changed = true;
                                    if let Some(l) = label {
                                        undo_msg = Some(format!("Undid: {l}"));
                                    }
                                }
                            }
                            UndoDomain::Subtitles => {
                                if let Some(ref mut sub) = sess.subtitles {
                                    let label = sub.undo_label();
                                    if sub.undo() {
                                        sess.redo_history.push_back(UndoDomain::Subtitles);
                                        sess.refresh_subtitle_metadata(search_open, &search_query);
                                        sess.refresh_subtitle_issues();
                                        sess.refresh_live_captions(caption_style);
                                        changed = true;
                                        if let Some(l) = label {
                                            undo_msg = Some(format!("Undid: {l}"));
                                        }
                                    }
                                }
                            }
                            UndoDomain::Both => {
                                let cut_label = sess.cut_list.undo_label();
                                let cut_ok = sess.cut_list.undo();
                                let sub_ok =
                                    sess.subtitles.as_mut().is_some_and(SubtitleTrack::undo);
                                if cut_ok || sub_ok {
                                    let redo_dom = match (cut_ok, sub_ok) {
                                        (true, true) => UndoDomain::Both,
                                        (true, false) => UndoDomain::CutList,
                                        (false, true) => UndoDomain::Subtitles,
                                        (false, false) => unreachable!(),
                                    };
                                    sess.redo_history.push_back(redo_dom);
                                    if cut_ok {
                                        sess.refresh_cut_cache(cut_mode);
                                    }
                                    if sub_ok {
                                        sess.refresh_subtitle_metadata(search_open, &search_query);
                                        sess.refresh_subtitle_issues();
                                        sess.refresh_live_captions(caption_style);
                                    }
                                    changed = true;
                                    if let Some(l) = cut_label {
                                        undo_msg = Some(format!("Undid: {l}"));
                                    }
                                }
                            }
                        }
                    }
                }
                if changed {
                    self.clear_inline_editors();
                    if let Some(m) = undo_msg {
                        self.set_status(m);
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::Redo => {
                let mut changed = false;
                let cut_mode = self.cut_mode;
                let caption_style = self.caption_style;
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let mut redo_msg: Option<String> = None;

                if let Some(ref mut sess) = self.session {
                    let domain = sess.redo_history.pop_back().or_else(|| {
                        if self.sidebar_tab == SidebarTab::Subtitles
                            && sess
                                .subtitles
                                .as_ref()
                                .is_some_and(|s| s.redo_label().is_some())
                        {
                            Some(UndoDomain::Subtitles)
                        } else if sess.cut_list.redo_label().is_some() {
                            Some(UndoDomain::CutList)
                        } else if sess
                            .subtitles
                            .as_ref()
                            .is_some_and(|s| s.redo_label().is_some())
                        {
                            Some(UndoDomain::Subtitles)
                        } else {
                            None
                        }
                    });
                    if let Some(dom) = domain {
                        match dom {
                            UndoDomain::CutList => {
                                let label = sess.cut_list.redo_label();
                                if sess.cut_list.redo() {
                                    sess.undo_history.push_back(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    changed = true;
                                    if let Some(l) = label {
                                        redo_msg = Some(format!("Redid: {l}"));
                                    }
                                }
                            }
                            UndoDomain::Subtitles => {
                                if let Some(ref mut sub) = sess.subtitles {
                                    let label = sub.redo_label();
                                    if sub.redo() {
                                        sess.undo_history.push_back(UndoDomain::Subtitles);
                                        sess.refresh_subtitle_metadata(search_open, &search_query);
                                        sess.refresh_subtitle_issues();
                                        sess.refresh_live_captions(caption_style);
                                        changed = true;
                                        if let Some(l) = label {
                                            redo_msg = Some(format!("Redid: {l}"));
                                        }
                                    }
                                }
                            }
                            UndoDomain::Both => {
                                let cut_label = sess.cut_list.redo_label();
                                let cut_ok = sess.cut_list.redo();
                                let sub_ok =
                                    sess.subtitles.as_mut().is_some_and(SubtitleTrack::redo);
                                if cut_ok || sub_ok {
                                    let undo_dom = match (cut_ok, sub_ok) {
                                        (true, true) => UndoDomain::Both,
                                        (true, false) => UndoDomain::CutList,
                                        (false, true) => UndoDomain::Subtitles,
                                        (false, false) => unreachable!(),
                                    };
                                    sess.undo_history.push_back(undo_dom);
                                    if cut_ok {
                                        sess.refresh_cut_cache(cut_mode);
                                    }
                                    if sub_ok {
                                        sess.refresh_subtitle_metadata(search_open, &search_query);
                                        sess.refresh_subtitle_issues();
                                        sess.refresh_live_captions(caption_style);
                                    }
                                    changed = true;
                                    if let Some(l) = cut_label {
                                        redo_msg = Some(format!("Redid: {l}"));
                                    }
                                }
                            }
                        }
                    }
                }
                if changed {
                    self.clear_inline_editors();
                    if let Some(m) = redo_msg {
                        self.set_status(m);
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::ZoomFit => {
                if let Some(ref mut sess) = self.session {
                    sess.view_start = TimestampUs::ZERO;
                    sess.view_end = TimestampUs(sess.info.duration.0.max(1));
                    sess.invalidate_timeline_cache();
                }
                Task::none()
            }

            Message::ZoomBy(factor) => {
                if let Some(ref sess) = self.session {
                    let anchor = sess.playhead;
                    self.zoom_around(factor, anchor);
                }
                Task::none()
            }

            Message::ToggleTimelineThumbnails => {
                self.show_timeline_thumbnails = !self.show_timeline_thumbnails;
                if let Some(ref mut sess) = self.session {
                    if self.show_timeline_thumbnails {
                        if !cfg!(test)
                            && sess.thumbnails.is_empty()
                            && sess.thumb_rx.is_none()
                            && let (Some(tools), Some(vid)) =
                                (self.tools.clone(), sess.info.primary_video_track())
                        {
                            let (cancel_tx, cancel_rx) = watch::channel(false);
                            let rx = spawn_thumbnail_extraction(
                                tools,
                                sess.info.path.clone(),
                                vid.index,
                                vid.width.unwrap_or(640),
                                vid.height.unwrap_or(360),
                                sess.info.duration.max(TimestampUs(1)),
                                cancel_rx,
                            );
                            sess.thumb_rx = Some(rx);
                            sess.thumb_cancel = Some(cancel_tx);
                        }
                    } else {
                        if let Some(tx) = sess.thumb_cancel.take() {
                            let _ = tx.send(true);
                        }
                        sess.thumb_rx = None;
                        sess.thumbnails.clear();
                    }
                    sess.invalidate_timeline_cache();
                }
                self.schedule_prefs_save()
            }

            Message::ToggleVerticalGuide => {
                if self.overlay_mode == ViewportOverlayMode::Guide9x16 {
                    self.overlay_mode = ViewportOverlayMode::Off;
                    self.show_vertical_guide = false;
                    self.set_status("9:16 Shorts safe-zone guide hidden");
                } else {
                    self.overlay_mode = ViewportOverlayMode::Guide9x16;
                    self.show_vertical_guide = true;
                    self.set_status(
                        "9:16 Shorts safe-zone guide ON — drag horizontally on video to pan crop (double-click to center)",
                    );
                }
                Task::none()
            }

            Message::SetOverlayMode(mode) => {
                if self.overlay_mode == mode {
                    self.overlay_mode = ViewportOverlayMode::Off;
                    self.show_vertical_guide = false;
                } else {
                    self.overlay_mode = mode;
                    self.show_vertical_guide = mode == ViewportOverlayMode::Guide9x16;
                    self.set_status(match mode {
                        ViewportOverlayMode::Off => "Viewport overlay hidden".into(),
                        ViewportOverlayMode::Guide9x16 => {
                            "9:16 guide ON — drag left/right to reframe portrait Shorts".into()
                        }
                        ViewportOverlayMode::FreeCrop => {
                            "Freeform Crop ON — drag a crop box on the video (double-click to clear)"
                                .into()
                        }
                        ViewportOverlayMode::PrivacyBlur => format!(
                            "Privacy {} ON — drag boxes over faces/text to redact",
                            self.blur_style.label()
                        ),
                    });
                }
                Task::none()
            }

            Message::CycleBlurStyle => {
                self.blur_style = self.blur_style.toggle();
                for reg in &mut self.video_effects.blur_regions {
                    reg.style = self.blur_style;
                }
                self.refresh_ffmpeg_cmd_preview_if_open();
                self.set_status(format!(
                    "Privacy redaction style switched to {}",
                    self.blur_style.label()
                ));
                Task::none()
            }

            Message::ClearVideoEffects => {
                self.video_effects.clear();
                self.refresh_ffmpeg_cmd_preview_if_open();
                self.set_status("Cleared visual crop and privacy blur regions");
                Task::none()
            }

            Message::CropGuide(ev) => {
                match ev {
                    crop_guide::CropGuideEvent::SetShortsOffset(off) => {
                        self.shorts_crop_x = if off.is_finite() {
                            off.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        };
                    }
                    crop_guide::CropGuideEvent::SetFreeCrop(crop) => {
                        self.video_effects.crop = crop;
                        self.set_status(if let Some(c) = crop {
                            format!(
                                "Set visual crop box ({}% × {}% of frame)",
                                (c.w * 100.0).round() as u32,
                                (c.h * 100.0).round() as u32
                            )
                        } else {
                            "Cleared visual crop box".into()
                        });
                    }
                    crop_guide::CropGuideEvent::AddBlurRegion(rect) => {
                        self.video_effects.blur_regions.push(BlurRegion {
                            rect,
                            style: self.blur_style,
                            strength: 14,
                        });
                        self.set_status(format!(
                            "Added privacy {} mask #{}",
                            self.blur_style.label().to_lowercase(),
                            self.video_effects.blur_regions.len()
                        ));
                    }
                }
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }

            Message::Stream(action) => match action {
                StreamAction::ToggleExport(idx) => {
                    if let Some(ref mut sess) = self.session
                        && !sess.selected_streams.remove(&idx)
                    {
                        sess.selected_streams.insert(idx);
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.schedule_autosave()
                }
                StreamAction::SetPreviewAudio(idx) => {
                    self.switch_preview_audio_stream(idx);
                    Task::none()
                }
                StreamAction::AdjustAudioGain(idx, delta_db) => {
                    if !delta_db.is_finite() {
                        return Task::none();
                    }
                    let cur = self.audio_options.gain_for_stream(idx);
                    let next = (cur + delta_db).clamp(-18.0, 12.0);
                    if next.abs() < 0.05 {
                        self.audio_options.track_gains_db.remove(&idx);
                    } else {
                        self.audio_options.track_gains_db.insert(idx, next);
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.set_status(format!(
                        "Audio track #{idx} export gain set to {:+.0} dB",
                        next
                    ));
                    Task::none()
                }
                StreamAction::AdjustDelayMs(idx, delta_ms) => {
                    let mut msg = None;
                    if let Some(ref mut sess) = self.session {
                        let entry = sess.stream_overrides.entry(idx).or_default();
                        entry.delay_ms =
                            StreamMetadataOverride::clamp_delay_ms(entry.delay_ms + delta_ms);
                        let cur = entry.delay_ms;
                        if entry.is_empty() {
                            sess.stream_overrides.remove(&idx);
                        }
                        msg = Some(format!("Track #{idx} lossless sync offset: {cur:+} ms"));
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::ResetDelayMs(idx) => {
                    let mut changed = false;
                    if let Some(ref mut sess) = self.session
                        && let Some(entry) = sess.stream_overrides.get_mut(&idx)
                    {
                        entry.delay_ms = 0;
                        if entry.is_empty() {
                            sess.stream_overrides.remove(&idx);
                        }
                        changed = true;
                    }
                    if changed {
                        self.set_status(format!("Track #{idx} sync offset reset to 0 ms"));
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::CycleLanguage(idx) => {
                    let mut msg = None;
                    if let Some(ref mut sess) = self.session {
                        let entry = sess.stream_overrides.entry(idx).or_default();
                        let next = next_common_language(&entry.language);
                        let label = if next.is_empty() {
                            "source default".to_string()
                        } else {
                            next.to_ascii_uppercase()
                        };
                        entry.language = next;
                        if entry.is_empty() {
                            sess.stream_overrides.remove(&idx);
                        }
                        msg = Some(format!("Track #{idx} language tag set to {label}"));
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::ToggleDefaultFlag(idx) => {
                    let mut msg = None;
                    if let Some(ref mut sess) = self.session {
                        let entry = sess.stream_overrides.entry(idx).or_default();
                        entry.is_default = match entry.is_default {
                            Some(true) => None,
                            _ => Some(true),
                        };
                        let on = entry.is_default == Some(true);
                        if entry.is_empty() {
                            sess.stream_overrides.remove(&idx);
                        }
                        msg = Some(format!(
                            "Track #{idx} default disposition {}",
                            if on { "ON (+default)" } else { "cleared" }
                        ));
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::ToggleForcedFlag(idx) => {
                    let mut msg = None;
                    if let Some(ref mut sess) = self.session {
                        let entry = sess.stream_overrides.entry(idx).or_default();
                        entry.is_forced = match entry.is_forced {
                            Some(true) => None,
                            _ => Some(true),
                        };
                        let on = entry.is_forced == Some(true);
                        if entry.is_empty() {
                            sess.stream_overrides.remove(&idx);
                        }
                        msg = Some(format!(
                            "Track #{idx} forced disposition {}",
                            if on { "ON (+forced)" } else { "cleared" }
                        ));
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::BeginRenameTrack(idx) => {
                    if let Some(ref sess) = self.session {
                        let existing = sess
                            .stream_overrides
                            .get(&idx)
                            .map(|o| o.title.clone())
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                sess.info
                                    .tracks
                                    .iter()
                                    .find(|t| t.index == idx)
                                    .and_then(|t| t.title.clone())
                            })
                            .unwrap_or_default();
                        self.clear_inline_editors();
                        self.renaming_stream = Some((idx, existing));
                    }
                    Task::none()
                }
                StreamAction::RenameTrackInput(val) => {
                    if let Some((_, ref mut draft)) = self.renaming_stream {
                        *draft = val;
                    }
                    Task::none()
                }
                StreamAction::CommitRenameTrack => {
                    let mut msg = None;
                    if let Some((idx, draft)) = self.renaming_stream.take()
                        && let Some(ref mut sess) = self.session
                    {
                        let entry = sess.stream_overrides.entry(idx).or_default();
                        entry.title = draft.trim().to_string();
                        let shown = entry.title.clone();
                        if entry.is_empty() {
                            sess.stream_overrides.remove(&idx);
                        }
                        msg = Some(if shown.is_empty() {
                            format!("Cleared custom title for track #{idx}")
                        } else {
                            format!("Track #{idx} title set to \"{shown}\"")
                        });
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::CancelRenameTrack => {
                    self.renaming_stream = None;
                    Task::none()
                }
                StreamAction::AddExternalTrack => {
                    if self.file_dialog_open {
                        return Task::none();
                    }
                    let Some(ref sess) = self.session else {
                        return Task::none();
                    };
                    self.file_dialog_open = true;
                    let sid = self.session_id;
                    let dir = sess.info.path.parent().map(PathBuf::from);
                    Task::perform(
                        async move {
                            let mut dlg = rfd::AsyncFileDialog::new()
                                .set_title("Attach External Audio, Subtitle, or Video Track")
                                .add_filter(
                                    "Audio / Subtitles / Video",
                                    &[
                                        "wav", "mp3", "aac", "m4a", "flac", "opus", "ogg", "ac3",
                                        "srt", "vtt", "ass", "ssa", "mp4", "mkv", "mov", "webm",
                                    ],
                                );
                            if let Some(d) = dir {
                                dlg = dlg.set_directory(d);
                            }
                            dlg.pick_file().await.map(|h| h.path().to_path_buf())
                        },
                        move |opt| Message::ExternalTrackPicked(sid, opt),
                    )
                }
                StreamAction::RemoveExternalTrack(ext_idx) => {
                    let mut msg = None;
                    if let Some(ref mut sess) = self.session
                        && ext_idx < sess.external_tracks.len()
                    {
                        let removed = sess.external_tracks.remove(ext_idx);
                        msg = Some(format!(
                            "Removed external track: {}",
                            removed.display_name()
                        ));
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::AdjustExternalDelayMs(ext_idx, delta_ms) => {
                    let mut msg = None;
                    if let Some(ref mut sess) = self.session
                        && let Some(ext) = sess.external_tracks.get_mut(ext_idx)
                    {
                        ext.delay_ms =
                            StreamMetadataOverride::clamp_delay_ms(ext.delay_ms + delta_ms);
                        msg = Some(format!(
                            "External track \"{}\" sync offset: {:+} ms",
                            ext.display_name(),
                            ext.delay_ms
                        ));
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::ResetExternalDelayMs(ext_idx) => {
                    let mut msg = None;
                    if let Some(ref mut sess) = self.session
                        && let Some(ext) = sess.external_tracks.get_mut(ext_idx)
                    {
                        ext.delay_ms = 0;
                        msg = Some(format!(
                            "External track \"{}\" sync offset reset to 0 ms",
                            ext.display_name()
                        ));
                    }
                    if let Some(m) = msg {
                        self.set_status(m);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::CycleExternalLanguage(ext_idx) => {
                    if let Some(ref mut sess) = self.session
                        && let Some(ext) = sess.external_tracks.get_mut(ext_idx)
                    {
                        ext.language = next_common_language(&ext.language);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::ToggleExternalDefault(ext_idx) => {
                    if let Some(ref mut sess) = self.session
                        && let Some(ext) = sess.external_tracks.get_mut(ext_idx)
                    {
                        ext.is_default = !ext.is_default;
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::ToggleExternalForced(ext_idx) => {
                    if let Some(ref mut sess) = self.session
                        && let Some(ext) = sess.external_tracks.get_mut(ext_idx)
                    {
                        ext.is_forced = !ext.is_forced;
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        return self.schedule_autosave();
                    }
                    Task::none()
                }
                StreamAction::DemuxAllTracks => {
                    if self.demux_busy || self.file_dialog_open {
                        return Task::none();
                    }
                    let Some(ref sess) = self.session else {
                        return Task::none();
                    };
                    self.file_dialog_open = true;
                    let sid = self.session_id;
                    let dir = sess.info.path.parent().map(PathBuf::from);
                    Task::perform(
                        async move {
                            let mut dlg = rfd::AsyncFileDialog::new()
                                .set_title("Choose Folder to Demux All Tracks Losslessly");
                            if let Some(d) = dir {
                                dlg = dlg.set_directory(d);
                            }
                            dlg.pick_folder().await.map(|h| h.path().to_path_buf())
                        },
                        move |opt| Message::DemuxDirPicked(sid, opt),
                    )
                }
            },

            Message::ExternalTrackPicked(sid, Some(path)) => {
                self.file_dialog_open = false;
                if sid != self.session_id {
                    return Task::none();
                }
                let mut msg = None;
                if let Some(ref mut sess) = self.session {
                    let ext = ExternalTrack::from_path(path);
                    let name = ext.display_name();
                    let badge = ext.kind.badge();
                    sess.external_tracks.push(ext);
                    self.sidebar_tab = SidebarTab::Streams;
                    msg = Some(format!(
                        "Attached {badge} track \"{name}\" — will mux losslessly on export"
                    ));
                }
                if let Some(m) = msg {
                    self.set_status(m);
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::ExternalTrackPicked(_, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::DemuxDirPicked(sid, Some(out_dir)) => {
                self.file_dialog_open = false;
                if sid != self.session_id || self.demux_busy {
                    return Task::none();
                }
                let (Some(tools), Some(sess)) = (self.tools.clone(), self.session.as_ref()) else {
                    return Task::none();
                };
                let info = sess.info.clone();
                self.demux_job_id = self.demux_job_id.saturating_add(1);
                let job_id = self.demux_job_id;
                if let Some(tx) = self.demux_cancel_tx.take() {
                    let _ = tx.send(true);
                }
                let (cancel_tx, mut cancel_rx) = watch::channel(false);
                self.demux_cancel_tx = Some(cancel_tx);
                self.demux_busy = true;
                self.set_status("Demuxing all tracks losslessly…");
                Task::perform(
                    async move {
                        demux_all_tracks(&tools, &info, &out_dir, &mut cancel_rx)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |res| Message::DemuxFinished(sid, job_id, res),
                )
            }

            Message::DemuxDirPicked(_, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::DemuxFinished(sid, job_id, res) => {
                if sid != self.session_id || job_id != self.demux_job_id {
                    return Task::none();
                }
                self.demux_busy = false;
                self.demux_cancel_tx = None;
                match res {
                    Ok(files) => {
                        self.set_status(format!(
                            "Demuxed {} tracks losslessly to {}",
                            files.len(),
                            files
                                .first()
                                .and_then(|p| p.parent())
                                .map(|p| p.display().to_string())
                                .unwrap_or_default()
                        ));
                    }
                    Err(err) => {
                        self.set_status(format!("Demux failed: {err}"));
                    }
                }
                Task::none()
            }

            Message::SelectSidebarTab(tab) => {
                self.sidebar_tab = tab;
                self.clear_inline_editors();
                Task::none()
            }

            Message::Timeline(ev) => {
                let mut tasks: Vec<Task<Message>> = Vec::new();
                match ev {
                    TimelineEvent::Scrub(t) => {
                        self.clear_inline_editors();
                        self.last_segment_click = None;
                        self.seek_to(t);
                    }
                    TimelineEvent::ClickTrack { time, segment_id } => {
                        self.clear_inline_editors();
                        self.last_segment_click = None;
                        if let Some(id) = segment_id
                            && let Some(ref mut sess) = self.session
                            && sess.cut_list.set_active_segment(id).is_ok()
                        {
                            sess.invalidate_timeline_cache();
                        }
                        self.seek_to(time);
                    }
                    TimelineEvent::FocusSegment(id) => {
                        self.clear_inline_editors();
                        self.last_segment_click = None;
                        self.focus_segment_duration(id);
                    }
                    TimelineEvent::BeginSegmentDrag(id) => {
                        self.clear_inline_editors();
                        if let Some(ref mut sess) = self.session {
                            let _ = sess.cut_list.set_active_segment(id);
                            sess.cut_list.push_undo_checkpoint();
                            sess.record_undo(UndoDomain::CutList);
                            sess.invalidate_timeline_cache();
                        }
                    }
                    TimelineEvent::MoveSegmentStart { id, time } => {
                        let mut target = None;
                        let cut_mode = self.cut_mode;
                        if let Some(ref mut sess) = self.session
                            && let Some(cur_end) = sess
                                .cut_list
                                .segments()
                                .iter()
                                .find(|s| s.id == id)
                                .map(|s| s.end)
                        {
                            let min_gap = 50_000i64.min(cur_end.0.saturating_sub(1).max(0));
                            let max_start = cur_end.0.saturating_sub(min_gap).max(0);
                            let clamped = TimestampUs(time.0.clamp(0, max_start));
                            if clamped < cur_end
                                && sess.cut_list.set_in_point_no_undo(id, clamped).is_ok()
                            {
                                sess.refresh_cut_cache(cut_mode);
                                target = Some(clamped);
                            }
                        }
                        if let Some(t) = target {
                            self.seek_to(t);
                            tasks.push(self.schedule_autosave());
                        }
                    }
                    TimelineEvent::MoveSegmentEnd { id, time } => {
                        let mut target = None;
                        let cut_mode = self.cut_mode;
                        if let Some(ref mut sess) = self.session {
                            let dur = sess.info.duration.0.max(1);
                            if let Some(cur_start) = sess
                                .cut_list
                                .segments()
                                .iter()
                                .find(|s| s.id == id)
                                .map(|s| s.start)
                            {
                                let min_end = cur_start.0.saturating_add(50_000).min(dur);
                                let clamped = TimestampUs(time.0.clamp(min_end.min(dur), dur));
                                if clamped > cur_start
                                    && sess.cut_list.set_out_point_no_undo(id, clamped).is_ok()
                                {
                                    sess.refresh_cut_cache(cut_mode);
                                    target = Some(clamped);
                                }
                            }
                        }
                        if let Some(t) = target {
                            self.seek_to(t);
                            tasks.push(self.schedule_autosave());
                        }
                    }
                    TimelineEvent::SelectCue { id, jump_to } => {
                        if let Some(ref mut sess) = self.session
                            && let Some(ref mut sub) = sess.subtitles
                        {
                            sub.set_active_cue(Some(id));
                            sess.invalidate_timeline_cache();
                            self.clear_inline_editors();
                            self.sidebar_tab = SidebarTab::Subtitles;
                        }
                        self.seek_to(jump_to);
                    }
                    TimelineEvent::BeginCueDrag { id, jump_to } => {
                        if let Some(ref mut sess) = self.session
                            && let Some(ref mut sub) = sess.subtitles
                        {
                            sub.set_active_cue(Some(id));
                            sub.push_undo_checkpoint();
                            sess.record_undo(UndoDomain::Subtitles);
                            sess.invalidate_timeline_cache();
                            self.clear_inline_editors();
                            self.sidebar_tab = SidebarTab::Subtitles;
                        }
                        self.seek_to(jump_to);
                    }
                    TimelineEvent::MoveCueStart { id, time } => {
                        let mut moved_to = None;
                        let mut deferred_lint = None;
                        let caption_style = self.caption_style;
                        let sid = self.session_id;
                        if let Some(ref mut sess) = self.session
                            && let Some(ref mut sub) = sess.subtitles
                            && let Some(cur_end) =
                                sub.cues().iter().find(|c| c.id == id).map(|c| c.end)
                        {
                            let min_gap = 50_000i64.min(cur_end.0.saturating_sub(1).max(0));
                            let max_start = cur_end.0.saturating_sub(min_gap).max(0);
                            let clamped = TimestampUs(time.0.clamp(0, max_start));
                            if clamped < cur_end
                                && sub.set_cue_timing_no_undo(id, clamped, cur_end).is_ok()
                            {
                                let cue_count = sub.len();
                                sess.subtitle_rev = sess.subtitle_rev.saturating_add(1);
                                let should_lint_now = cue_count <= 200
                                    || sess
                                        .last_subtitle_lint
                                        .is_none_or(|t| t.elapsed() >= SUBTITLE_DRAG_LINT_THROTTLE);
                                if should_lint_now {
                                    sess.refresh_subtitle_issues();
                                } else {
                                    sess.subtitle_lint_gen =
                                        sess.subtitle_lint_gen.saturating_add(1);
                                    deferred_lint = Some((sid, sess.subtitle_lint_gen));
                                    sess.invalidate_timeline_cache();
                                }
                                sess.refresh_live_captions(caption_style);
                                moved_to = Some(clamped);
                            }
                        }
                        if let Some((lint_sid, lint_gen)) = deferred_lint {
                            tasks.push(Task::perform(
                                async {
                                    tokio::time::sleep(Duration::from_millis(150)).await;
                                },
                                move |()| Message::FlushSubtitleLint(lint_sid, lint_gen),
                            ));
                        }
                        if let Some(t) = moved_to {
                            self.seek_to(t);
                            tasks.push(self.schedule_autosave());
                        }
                    }
                    TimelineEvent::MoveCueEnd { id, time } => {
                        let mut moved_to = None;
                        let mut deferred_lint = None;
                        let caption_style = self.caption_style;
                        let sid = self.session_id;
                        if let Some(ref mut sess) = self.session {
                            let dur = sess.info.duration.0.max(1);
                            if let Some(ref mut sub) = sess.subtitles
                                && let Some(cur_start) =
                                    sub.cues().iter().find(|c| c.id == id).map(|c| c.start)
                            {
                                let min_end = cur_start.0.saturating_add(50_000);
                                let upper = dur.max(min_end);
                                let clamped = TimestampUs(time.0.clamp(min_end, upper));
                                if clamped > cur_start
                                    && sub.set_cue_timing_no_undo(id, cur_start, clamped).is_ok()
                                {
                                    let cue_count = sub.len();
                                    sess.subtitle_rev = sess.subtitle_rev.saturating_add(1);
                                    let should_lint_now = cue_count <= 200
                                        || sess.last_subtitle_lint.is_none_or(|t| {
                                            t.elapsed() >= SUBTITLE_DRAG_LINT_THROTTLE
                                        });
                                    if should_lint_now {
                                        sess.refresh_subtitle_issues();
                                    } else {
                                        sess.subtitle_lint_gen =
                                            sess.subtitle_lint_gen.saturating_add(1);
                                        deferred_lint = Some((sid, sess.subtitle_lint_gen));
                                        sess.invalidate_timeline_cache();
                                    }
                                    sess.refresh_live_captions(caption_style);
                                    moved_to = Some(clamped);
                                }
                            }
                        }
                        if let Some((lint_sid, lint_gen)) = deferred_lint {
                            tasks.push(Task::perform(
                                async {
                                    tokio::time::sleep(Duration::from_millis(150)).await;
                                },
                                move |()| Message::FlushSubtitleLint(lint_sid, lint_gen),
                            ));
                        }
                        if let Some(t) = moved_to {
                            self.seek_to(t);
                            tasks.push(self.schedule_autosave());
                        }
                    }
                    TimelineEvent::Zoom { factor, anchor } => self.zoom_around(factor, anchor),
                    TimelineEvent::Pan { delta_us } => self.pan_by(delta_us),
                }
                if tasks.is_empty() {
                    Task::none()
                } else {
                    Task::batch(tasks)
                }
            }

            Message::Segment(action) => {
                let mut mutated = false;
                let cut_mode = self.cut_mode;
                match action {
                    SegmentAction::ScrollList {
                        offset_y,
                        viewport_height,
                    } => {
                        if let Some(ref mut sess) = self.session {
                            sess.segment_scroll_y = offset_y.max(0.0);
                            sess.segment_viewport_h = viewport_height.max(0.0);
                        }
                        return Task::none();
                    }
                    SegmentAction::SetSilenceDb(db) => {
                        self.silence_cfg.threshold_db = db;
                    }
                    SegmentAction::MoveUp(id) => {
                        if let Some(ref mut sess) = self.session
                            && sess.cut_list.move_segment_up(id)
                        {
                            sess.record_undo(UndoDomain::CutList);
                            sess.refresh_cut_cache(cut_mode);
                            mutated = true;
                            self.set_status("Moved clip earlier in export order");
                        }
                    }
                    SegmentAction::MoveDown(id) => {
                        if let Some(ref mut sess) = self.session
                            && sess.cut_list.move_segment_down(id)
                        {
                            sess.record_undo(UndoDomain::CutList);
                            sess.refresh_cut_cache(cut_mode);
                            mutated = true;
                            self.set_status("Moved clip later in export order");
                        }
                    }
                    SegmentAction::StartRename(id) => {
                        if let Some(ref sess) = self.session
                            && let Some(seg) = sess.cut_list.segments().iter().find(|s| s.id == id)
                        {
                            let label = seg.label.clone();
                            self.clear_inline_editors();
                            self.renaming_segment = Some((id, label));
                        }
                    }
                    SegmentAction::RenameChanged(draft) => {
                        if let Some((_, ref mut cur)) = self.renaming_segment {
                            *cur = draft;
                        }
                    }
                    SegmentAction::CommitRename => {
                        if let Some((id, label)) = self.renaming_segment.take()
                            && let Some(ref mut sess) = self.session
                        {
                            let prev_label = sess
                                .cut_list
                                .segments()
                                .iter()
                                .find(|s| s.id == id)
                                .map(|s| s.label.clone());
                            let trimmed = label.trim().to_string();
                            if sess.cut_list.rename_segment(id, label).is_ok() {
                                if prev_label.as_deref() != Some(trimmed.as_str()) {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                } else {
                                    sess.invalidate_timeline_cache();
                                }
                            }
                        }
                    }
                    SegmentAction::CancelRename => {
                        self.renaming_segment = None;
                    }
                    SegmentAction::AutoSplitSilence => {
                        let mut status_out = None;
                        if let Some(ref mut sess) = self.session
                            && let Some(ref wf) = sess.latest_waveform
                        {
                            let silences = detect_silences_from_pyramid(
                                wf,
                                sess.info.duration,
                                self.silence_cfg,
                            );
                            if silences.is_empty() {
                                status_out = Some(format!(
                                    "No silences found below {} dB",
                                    self.silence_cfg.threshold_db as i32
                                ));
                            } else {
                                let keeps = non_silent_ranges(
                                    &silences,
                                    sess.info.duration,
                                    self.silence_cfg.padding,
                                );
                                let labeled: Vec<_> = keeps
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, r)| (r, format!("Clip {}", i + 1)))
                                    .collect();
                                match sess.cut_list.replace_with_ranges(&labeled) {
                                    Ok(()) => {
                                        sess.record_undo(UndoDomain::CutList);
                                        sess.refresh_cut_cache(cut_mode);
                                        mutated = true;
                                        status_out = Some(format!(
                                            "Auto-cut removed {} silence gap(s) -> {} clip(s)",
                                            silences.len(),
                                            labeled.len()
                                        ));
                                    }
                                    Err(e) => {
                                        status_out = Some(e.to_string());
                                    }
                                }
                            }
                        }
                        if mutated {
                            self.clear_inline_editors();
                            self.last_segment_click = None;
                        }
                        if let Some(m) = status_out {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::DetectScenes => {
                        if self.detect_busy {
                            return Task::none();
                        }
                        let (Some(tools), Some(sess)) = (self.tools.clone(), self.session.as_ref())
                        else {
                            return Task::none();
                        };
                        let Some(vid) = sess.info.primary_video_track() else {
                            self.set_status("Scene detection requires a video stream.");
                            return Task::none();
                        };
                        self.detect_job_id = self.detect_job_id.saturating_add(1);
                        let job_id = self.detect_job_id;
                        if let Some(tx) = self.detect_cancel_tx.take() {
                            let _ = tx.send(true);
                        }
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        self.detect_cancel_tx = Some(cancel_tx);
                        self.detect_busy = true;
                        let input = sess.info.path.clone();
                        let vid_idx = vid.index;
                        self.set_status("Scanning video for scene changes…");
                        return Task::perform(
                            async move {
                                detect_scenes_cancellable(&tools, &input, vid_idx, 0.30, cancel_rx)
                                    .await
                                    .map_err(|e| e.to_string())
                            },
                            move |res| Message::SceneDetectFinished(job_id, res),
                        );
                    }
                    SegmentAction::TrimBlackFrames => {
                        if self.detect_busy {
                            return Task::none();
                        }
                        let (Some(tools), Some(sess)) = (self.tools.clone(), self.session.as_ref())
                        else {
                            return Task::none();
                        };
                        let Some(vid) = sess.info.primary_video_track() else {
                            self.set_status("Black-frame detection requires a video stream.");
                            return Task::none();
                        };
                        self.detect_job_id = self.detect_job_id.saturating_add(1);
                        let job_id = self.detect_job_id;
                        if let Some(tx) = self.detect_cancel_tx.take() {
                            let _ = tx.send(true);
                        }
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        self.detect_cancel_tx = Some(cancel_tx);
                        self.detect_busy = true;
                        let input = sess.info.path.clone();
                        let vid_idx = vid.index;
                        self.set_status("Scanning video for black frames…");
                        return Task::perform(
                            async move {
                                detect_black_frames_cancellable(
                                    &tools, &input, vid_idx, 0.40, 0.10, cancel_rx,
                                )
                                .await
                                .map_err(|e| e.to_string())
                            },
                            move |res| Message::BlackDetectFinished(job_id, res),
                        );
                    }
                    SegmentAction::SplitByDurationSecs(secs) => {
                        let mut status_out = None;
                        if let Some(ref mut sess) = self.session {
                            let chunk =
                                TimestampUs::from_millis((secs as i64).saturating_mul(1_000));
                            match sess.cut_list.split_by_fixed_duration(chunk) {
                                Ok(n) => {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                    status_out = Some(format!(
                                        "Split timeline into {n} chunk(s) of {secs}s (Ctrl+Z to undo)"
                                    ));
                                }
                                Err(e) => {
                                    status_out = Some(e.to_string());
                                }
                            }
                        }
                        if mutated {
                            self.clear_inline_editors();
                        }
                        if let Some(m) = status_out {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::SplitIntoNParts(count) => {
                        let mut status_out = None;
                        if let Some(ref mut sess) = self.session {
                            match sess.cut_list.split_into_n_parts(count) {
                                Ok(n) => {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                    status_out = Some(format!(
                                        "Split timeline into {n} equal part(s) (Ctrl+Z to undo)"
                                    ));
                                }
                                Err(e) => {
                                    status_out = Some(e.to_string());
                                }
                            }
                        }
                        if mutated {
                            self.clear_inline_editors();
                        }
                        if let Some(m) = status_out {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::SplitByMaxSizeMb(max_mb) => {
                        let mut status_out = None;
                        if let Some(ref mut sess) = self.session {
                            let bytes = sess.info.file_size_bytes;
                            match sess.cut_list.split_by_max_size_mb(bytes, max_mb) {
                                Ok(n) => {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                    status_out = Some(format!(
                                        "Split timeline into {n} part(s) targeting <{max_mb} MB each (Ctrl+Z to undo)"
                                    ));
                                }
                                Err(e) => {
                                    status_out = Some(e.to_string());
                                }
                            }
                        }
                        if mutated {
                            self.clear_inline_editors();
                        }
                        if let Some(m) = status_out {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::Select(id) => {
                        self.clear_inline_editors();
                        let is_double_tap =
                            self.last_segment_click.is_some_and(|(prev_id, prev_at)| {
                                prev_id == id && prev_at.elapsed() <= DOUBLE_CLICK_WINDOW
                            });
                        if is_double_tap {
                            self.last_segment_click = None;
                            self.focus_segment_duration(id);
                        } else {
                            let target = if let Some(ref mut sess) = self.session
                                && sess.cut_list.set_active_segment(id).is_ok()
                            {
                                sess.invalidate_timeline_cache();
                                sess.cut_list
                                    .segments()
                                    .iter()
                                    .find(|s| s.id == id)
                                    .map(|s| s.start)
                            } else {
                                None
                            };
                            if let Some(seg_start) = target {
                                self.last_segment_click = Some((id, Instant::now()));
                                self.seek_to(seg_start);
                                self.ensure_time_visible(seg_start);
                            }
                        }
                    }
                    SegmentAction::Toggle(id) => {
                        if let Some(ref mut sess) = self.session
                            && sess.cut_list.toggle_segment(id).is_ok()
                        {
                            sess.record_undo(UndoDomain::CutList);
                            sess.refresh_cut_cache(cut_mode);
                            mutated = true;
                        }
                    }
                    SegmentAction::Delete(id) => {
                        let mut err_msg = None;
                        if let Some(ref mut sess) = self.session {
                            match sess.cut_list.delete_segment(id) {
                                Ok(()) => {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                }
                                Err(e) => err_msg = Some(e.to_string()),
                            }
                        }
                        if mutated {
                            self.last_segment_click = None;
                            if self
                                .renaming_segment
                                .as_ref()
                                .is_some_and(|(rid, _)| *rid == id)
                            {
                                self.renaming_segment = None;
                            }
                        }
                        if let Some(m) = err_msg {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::SplitAtPlayhead => {
                        let mut err_msg = None;
                        if let Some(ref mut sess) = self.session {
                            match sess.cut_list.split_at(sess.playhead) {
                                Ok(_) => {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                }
                                Err(e) => err_msg = Some(e.to_string()),
                            }
                        }
                        if let Some(m) = err_msg {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::AddAtPlayhead => {
                        let mut err_msg = None;
                        if let Some(ref mut sess) = self.session {
                            let dur = sess.info.duration.max(TimestampUs::ZERO);
                            let default_len = TimestampUs::from_micros(5_000_000);
                            let start = sess.playhead.clamp(TimestampUs::ZERO, dur);
                            let end = (start + default_len).clamp(TimestampUs::ZERO, dur);
                            let (s, e) = if end > start {
                                (start, end)
                            } else {
                                (
                                    start
                                        .saturating_sub(default_len)
                                        .clamp(TimestampUs::ZERO, start),
                                    dur,
                                )
                            };
                            match sess.cut_list.add_segment(s, e, "") {
                                Ok(_) => {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                }
                                Err(err) => err_msg = Some(err.to_string()),
                            }
                        }
                        if let Some(m) = err_msg {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::InvertAll => {
                        if let Some(ref mut sess) = self.session {
                            sess.cut_list.invert_enabled();
                            sess.record_undo(UndoDomain::CutList);
                            sess.refresh_cut_cache(cut_mode);
                            mutated = true;
                        }
                    }
                    SegmentAction::LoadChapters => {
                        let mut status_out = None;
                        if let Some(ref mut sess) = self.session {
                            let count = sess.chapters.len();
                            match sess.cut_list.load_from_chapters(&sess.chapters) {
                                Ok(()) => {
                                    sess.record_undo(UndoDomain::CutList);
                                    sess.refresh_cut_cache(cut_mode);
                                    mutated = true;
                                    status_out =
                                        Some(format!("Loaded {count} chapter(s) as segments"));
                                }
                                Err(e) => status_out = Some(e.to_string()),
                            }
                        }
                        if mutated {
                            self.clear_inline_editors();
                            self.last_segment_click = None;
                        }
                        if let Some(m) = status_out {
                            self.set_status(m);
                        }
                    }
                    SegmentAction::ResetAll => {
                        if let Some(ref mut sess) = self.session {
                            let segs = sess.cut_list.segments();
                            let dur = sess.cut_list.duration();
                            let already_default = segs.len() == 1
                                && segs[0].start == TimestampUs::ZERO
                                && segs[0].end == dur
                                && segs[0].enabled
                                && segs[0].label == "Segment 1";
                            if !already_default {
                                sess.cut_list.reset();
                                sess.record_undo(UndoDomain::CutList);
                                sess.refresh_cut_cache(cut_mode);
                                mutated = true;
                            }
                        }
                        if mutated {
                            self.clear_inline_editors();
                            self.last_segment_click = None;
                        }
                    }
                }
                if mutated {
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::SceneDetectFinished(job_id, res) => {
                if job_id != self.detect_job_id {
                    return Task::none();
                }
                self.detect_busy = false;
                self.detect_cancel_tx = None;
                let mut mutated = false;
                let mut status_out = None;
                let cut_mode = self.cut_mode;
                match res {
                    Ok(cuts) => {
                        if let Some(ref mut sess) = self.session {
                            let ranges = ranges_from_split_points(
                                &cuts,
                                sess.info.duration,
                                TimestampUs::from_millis(500),
                            );
                            if ranges.len() <= 1 {
                                status_out = Some("No distinct scene changes detected.".into());
                            } else {
                                let labeled: Vec<_> = ranges
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, r)| (r, format!("Scene {}", i + 1)))
                                    .collect();
                                match sess.cut_list.replace_with_ranges(&labeled) {
                                    Ok(()) => {
                                        sess.record_undo(UndoDomain::CutList);
                                        sess.refresh_cut_cache(cut_mode);
                                        mutated = true;
                                        status_out = Some(format!(
                                            "Detected {} scene(s) (Ctrl+Z to undo)",
                                            labeled.len()
                                        ));
                                    }
                                    Err(e) => status_out = Some(e.to_string()),
                                }
                            }
                        }
                    }
                    Err(e) => status_out = Some(format!("Scene detection failed: {e}")),
                }
                if let Some(m) = status_out {
                    self.set_status(m);
                }
                if mutated {
                    self.clear_inline_editors();
                    self.last_segment_click = None;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::BlackDetectFinished(job_id, res) => {
                if job_id != self.detect_job_id {
                    return Task::none();
                }
                self.detect_busy = false;
                self.detect_cancel_tx = None;
                let mut mutated = false;
                let mut status_out = None;
                let cut_mode = self.cut_mode;
                match res {
                    Ok(blacks) => {
                        if let Some(ref mut sess) = self.session {
                            if blacks.is_empty() {
                                status_out = Some("No black-frame gaps (>=0.4s) detected.".into());
                            } else {
                                let keeps = non_silent_ranges(
                                    &blacks,
                                    sess.info.duration,
                                    TimestampUs::ZERO,
                                );
                                if keeps.is_empty() {
                                    status_out = Some(
                                        "Entire video appears black — kept existing clips.".into(),
                                    );
                                } else {
                                    let labeled: Vec<_> = keeps
                                        .into_iter()
                                        .enumerate()
                                        .map(|(i, r)| (r, format!("Clip {}", i + 1)))
                                        .collect();
                                    match sess.cut_list.replace_with_ranges(&labeled) {
                                        Ok(()) => {
                                            sess.record_undo(UndoDomain::CutList);
                                            sess.refresh_cut_cache(cut_mode);
                                            mutated = true;
                                            status_out = Some(format!(
                                                "Trimmed {} black gap(s) -> {} clip(s) (Ctrl+Z to undo)",
                                                blacks.len(),
                                                labeled.len()
                                            ));
                                        }
                                        Err(e) => status_out = Some(e.to_string()),
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        status_out = Some(format!("Black-frame detection failed: {e}"));
                    }
                }
                if let Some(m) = status_out {
                    self.set_status(m);
                }
                if mutated {
                    self.clear_inline_editors();
                    self.last_segment_click = None;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }

            Message::Subtitle(action) => self.handle_subtitle_action(action),

            Message::SubtitleFilePicked(_, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::TranslationFilePicked(sid, Some(path)) => {
                self.file_dialog_open = false;
                if sid != self.session_id {
                    return Task::none();
                }
                if self
                    .session
                    .as_ref()
                    .and_then(|s| s.subtitles.as_ref())
                    .is_none()
                {
                    return Task::none();
                }
                if cfg!(test) {
                    let res = std::fs::read_to_string(&path)
                        .map_err(|e| format!("Failed to read translation file: {e}"))
                        .and_then(|raw| {
                            SubtitleTrack::parse_auto(&raw, Some(&path))
                                .map_err(|e| format!("Failed to parse translation file: {e}"))
                        });
                    return self.update(Message::TranslationFileLoaded(sid, path, res));
                }
                Task::perform(
                    async move {
                        let res = tokio::fs::read_to_string(&path)
                            .await
                            .map_err(|e| format!("Failed to read translation file: {e}"))
                            .and_then(|raw| {
                                SubtitleTrack::parse_auto(&raw, Some(&path))
                                    .map_err(|e| format!("Failed to parse translation file: {e}"))
                            });
                        (path, res)
                    },
                    move |(p, res)| Message::TranslationFileLoaded(sid, p, res),
                )
            }

            Message::TranslationFileLoaded(sid, path, res) => {
                if sid != self.session_id {
                    return Task::none();
                }
                match res {
                    Ok(other) => {
                        let mut matched = 0usize;
                        let search_open = self.subtitle_search_open;
                        let search_query = self.subtitle_search_query.clone();
                        let caption_style = self.caption_style;
                        if let Some(ref mut sess) = self.session
                            && let Some(ref mut sub) = sess.subtitles
                        {
                            matched = sub.import_translations_from(&other);
                            if matched > 0 {
                                sess.record_undo(UndoDomain::Subtitles);
                            }
                            sess.refresh_subtitle_metadata(search_open, &search_query);
                            sess.refresh_live_captions(caption_style);
                        }
                        self.bilingual_mode = true;
                        self.set_status(format!(
                            "Imported {matched} bilingual translation(s) from {}",
                            path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
                        ));
                        self.schedule_autosave()
                    }
                    Err(e) => {
                        self.set_status(e);
                        Task::none()
                    }
                }
            }

            Message::TranslationFilePicked(_, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::SubtitleFilePicked(sid, Some(path)) => {
                self.file_dialog_open = false;
                if sid == self.session_id {
                    return self.load_subtitle_file(path);
                }
                Task::none()
            }

            Message::SubtitleFileLoaded(sid, path, res) => {
                if sid != self.session_id {
                    return Task::none();
                }
                match res {
                    Ok(track) => {
                        let count = track.len();
                        let fmt = track.format.extension().to_ascii_uppercase();
                        let fname = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("subtitles");
                        let msg = format!("Loaded {count} {fmt} cue(s) from {fname}");
                        self.apply_loaded_subtitles(track, msg)
                    }
                    Err(e) => {
                        self.set_status(e);
                        Task::none()
                    }
                }
            }

            Message::SubtitleExportPicked(_, None, _) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::SubtitleExportPicked(sid, Some(dest), fmt) => {
                self.file_dialog_open = false;
                if sid == self.session_id
                    && let Some(ref sess) = self.session
                    && let Some(ref sub) = sess.subtitles
                {
                    let body = sub.serialize(fmt);
                    if cfg!(test) {
                        match std::fs::write(&dest, body.as_bytes()) {
                            Ok(()) => {
                                self.set_status(format!("Exported subtitles: {}", dest.display()));
                            }
                            Err(e) => {
                                self.set_status(format!("Failed to export subtitles: {e}"));
                            }
                        }
                        return Task::none();
                    }
                    return Task::perform(
                        async move {
                            tokio::fs::write(&dest, body.as_bytes())
                                .await
                                .map(|()| dest)
                                .map_err(|e| e.to_string())
                        },
                        move |res| Message::SubtitleExported(sid, res),
                    );
                }
                Task::none()
            }

            Message::SubtitleExported(sid, res) => {
                if sid != self.session_id {
                    return Task::none();
                }
                match res {
                    Ok(dest) => {
                        self.set_status(format!("Exported subtitles: {}", dest.display()));
                    }
                    Err(e) => {
                        self.set_status(format!("Failed to export subtitles: {e}"));
                    }
                }
                Task::none()
            }

            Message::EmbeddedSubtitleExtracted(job_id, res) => {
                if job_id != self.extract_sub_job_id {
                    return Task::none();
                }
                self.extract_sub_cancel_tx = None;
                match res {
                    Ok(track) => {
                        let count = track.len();
                        let msg = format!("Extracted {count} embedded subtitle cue(s)");
                        self.apply_loaded_subtitles(track, msg)
                    }
                    Err(err) => {
                        self.set_status(format!("Embedded subtitle extraction failed: {err}"));
                        Task::none()
                    }
                }
            }

            Message::WhisperModelPicked(None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::WhisperModelPicked(Some(path)) => {
                self.file_dialog_open = false;
                self.whisper_model_path = Some(path.clone());
                if matches!(
                    self.model_download_kind,
                    Some(WhisperDownloadKind::Model(_))
                ) {
                    self.model_download_job_id = self.model_download_job_id.saturating_add(1);
                    if let Some(tx) = self.model_download_cancel_tx.take() {
                        let _ = tx.send(true);
                    }
                    self.model_download_progress_rx = None;
                    self.model_download_kind = None;
                    self.model_download_phase = ModelDownloadPhase::Idle;
                } else if !matches!(
                    self.model_download_phase,
                    ModelDownloadPhase::Downloading(_)
                ) {
                    self.model_download_phase = ModelDownloadPhase::Idle;
                }
                self.set_status(format!(
                    "Selected Whisper model: {}",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("model.bin")
                ));
                Task::none()
            }

            Message::WhisperModelDownloadFinished(job_id, preset, res) => {
                if job_id != self.model_download_job_id {
                    return Task::none();
                }
                self.model_download_cancel_tx = None;
                self.model_download_progress_rx = None;
                self.model_download_kind = None;
                match res {
                    Ok(path) => {
                        self.model_download_phase = ModelDownloadPhase::Idle;
                        self.local_whisper_models
                            .retain(|(p, _)| *p != Some(preset));
                        self.local_whisper_models.push((Some(preset), path.clone()));
                        if preset == self.whisper_preset {
                            self.whisper_model_path = Some(path.clone());
                        }
                        self.set_status(format!(
                            "Downloaded & verified Whisper model: {}",
                            path.file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("model.bin")
                        ));
                    }
                    Err(err) => {
                        if err.contains("cancelled") {
                            self.model_download_phase = ModelDownloadPhase::Idle;
                            self.set_status("Whisper model download cancelled");
                        } else {
                            self.model_download_phase = ModelDownloadPhase::Error(err.clone());
                            self.whisper_expanded = true;
                            self.set_status(format!("Whisper model download failed: {err}"));
                        }
                    }
                }
                Task::none()
            }

            Message::WhisperCliInstallFinished(job_id, res) => {
                if job_id != self.model_download_job_id {
                    return Task::none();
                }
                self.model_download_cancel_tx = None;
                self.model_download_progress_rx = None;
                self.model_download_kind = None;
                match res {
                    Ok(path) => {
                        self.model_download_phase = ModelDownloadPhase::Idle;
                        self.whisper_cli_available = true;
                        self.set_status(format!(
                            "Installed whisper-cli engine: {}",
                            path.display()
                        ));
                    }
                    Err(err) => {
                        if err.contains("cancelled") {
                            self.model_download_phase = ModelDownloadPhase::Idle;
                            self.set_status("whisper-cli install cancelled");
                        } else {
                            self.model_download_phase = ModelDownloadPhase::Error(err.clone());
                            self.whisper_expanded = true;
                            self.set_status(format!("whisper-cli install failed: {err}"));
                        }
                    }
                }
                Task::none()
            }

            Message::TranscribeFinished(job_id, res) => {
                if job_id != self.transcribe_job_id {
                    return Task::none();
                }
                self.transcribe_cancel_tx = None;
                self.transcribe_progress_rx = None;
                match res {
                    Ok(track) => {
                        let count = track.len();
                        self.transcribe_phase = TranscribePhase::Idle;
                        let msg = format!("Whisper generated {count} subtitle cue(s)");
                        self.apply_loaded_subtitles(track, msg)
                    }
                    Err(err) => {
                        self.transcribe_phase = TranscribePhase::Error(err.clone());
                        self.whisper_expanded = true;
                        self.set_status(format!("Transcription failed: {err}"));
                        Task::none()
                    }
                }
            }

            Message::OpenExportModal => {
                if self.has_blocking_modal_job_except_export() {
                    return Task::none();
                }
                self.open_menu = None;
                self.shortcuts_open = false;
                self.join_open = false;
                self.batch_open = false;
                if self.session.is_some() {
                    self.pause_playback();
                    if let Some(ref sess) = self.session
                        && !sess.has_selected_video()
                        && self.subtitle_export == SubtitleExportMode::BurnIn
                    {
                        self.subtitle_export = SubtitleExportMode::Sidecar(SubtitleFormat::Srt);
                    }
                    self.export_open = true;
                    if !matches!(
                        self.export_phase,
                        ExportPhase::Running(_) | ExportPhase::Cancelling
                    ) {
                        self.export_phase = ExportPhase::Ready;
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                }
                Task::none()
            }

            Message::ExportModal(action) => match action {
                ExportModalAction::SetMode(m) => {
                    self.export_mode = m;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::SetPreset(preset) => {
                    self.export_preset = preset;
                    if let Some(ext) = preset.fixed_extension() {
                        self.export_container = ext.to_string();
                    } else if !export_modal::CONTAINERS.contains(&self.export_container.as_str()) {
                        self.export_container = "mp4".to_string();
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::SetContainer(ext) => {
                    self.export_container = ext;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.schedule_prefs_save()
                }
                ExportModalAction::SetFilenameTemplate(tpl) => {
                    self.filename_template = tpl;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.schedule_prefs_save()
                }
                ExportModalAction::SetSubtitleExport(sub_mode) => {
                    self.subtitle_export = sub_mode;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::SetCaptionStyle(style) => {
                    self.caption_style = style;
                    if let Some(ref mut sess) = self.session {
                        sess.refresh_live_captions(style);
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.schedule_prefs_save()
                }
                ExportModalAction::SetRotation(rot) => {
                    self.export_metadata.rotation = rot;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.schedule_autosave()
                }
                ExportModalAction::SetMetadataTitle(title) => {
                    self.export_metadata.title = title;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.schedule_autosave()
                }
                ExportModalAction::ToggleWriteChapters(enabled) => {
                    self.export_write_chapters = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::ToggleMixAudioTracks(enabled) => {
                    self.audio_options.mix_audio_tracks = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::ToggleVoiceDenoise(enabled) => {
                    self.audio_options.voice_denoise = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::ToggleNormalizeLufs(enabled) => {
                    self.audio_options.normalize_lufs = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::ToggleHwEncode(enabled) => {
                    self.hw_encode = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.schedule_prefs_save()
                }
                ExportModalAction::SetTranscodeCodec(codec) => {
                    self.transcode_options.codec = codec;
                    if self.export_preset == ExportPreset::CustomTranscode {
                        self.export_container = codec.preferred_container().to_string();
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::AdjustTranscodeCrf(delta) => {
                    let next = (self.transcode_options.crf as i32 + delta).clamp(14, 36) as u32;
                    self.transcode_options.crf = next;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::AdjustTranscodeBitrateMbps(delta) => {
                    let next = (self.transcode_options.target_bitrate_mbps as i32 + delta)
                        .clamp(0, 60) as u32;
                    self.transcode_options.target_bitrate_mbps = next;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::SetResolutionScale(res) => {
                    self.transcode_options.resolution = res;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::ToggleHdrToSdr(enabled) => {
                    self.transcode_options.hdr_to_sdr = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::SetFadeDurationMs(ms) => {
                    self.transcode_options.fade_in_ms = ms;
                    self.transcode_options.fade_out_ms = ms;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::SetSpeedFactor(rate) => {
                    if rate.is_finite() {
                        self.export_speed_factor = rate.clamp(0.25, 8.0);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                    }
                    Task::none()
                }
                ExportModalAction::ToggleReverse(enabled) => {
                    self.export_reverse = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::ToggleEmbedCoverFrame(enabled) => {
                    self.export_embed_cover = enabled;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::PickWatermarkImage => {
                    if self.file_dialog_open {
                        return Task::none();
                    }
                    self.file_dialog_open = true;
                    let dir = self
                        .session
                        .as_ref()
                        .and_then(|s| s.info.path.parent().map(PathBuf::from));
                    Task::perform(
                        async move {
                            let mut dlg = rfd::AsyncFileDialog::new()
                                .set_title("Choose PNG / Logo Watermark Image")
                                .add_filter("Images", &["png", "webp", "jpg", "jpeg"]);
                            if let Some(d) = dir {
                                dlg = dlg.set_directory(d);
                            }
                            dlg.pick_file().await.map(|h| h.path().to_path_buf())
                        },
                        Message::WatermarkImagePicked,
                    )
                }
                ExportModalAction::ClearWatermark => {
                    self.watermark = None;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    self.set_status("Cleared watermark overlay");
                    Task::none()
                }
                ExportModalAction::SetWatermarkCorner(corner) => {
                    if let Some(ref mut wm) = self.watermark {
                        wm.corner = corner;
                        self.refresh_ffmpeg_cmd_preview_if_open();
                    }
                    Task::none()
                }
                ExportModalAction::AdjustWatermarkScale(delta) => {
                    if let Some(ref mut wm) = self.watermark {
                        wm.scale_pct = (wm.scale_pct as i16 + delta).clamp(6, 40) as u8;
                        self.refresh_ffmpeg_cmd_preview_if_open();
                    }
                    Task::none()
                }
                ExportModalAction::AdjustWatermarkOpacity(delta) => {
                    if delta.is_finite()
                        && let Some(ref mut wm) = self.watermark
                    {
                        wm.opacity = (wm.opacity + delta).clamp(0.15, 1.0);
                        self.refresh_ffmpeg_cmd_preview_if_open();
                    }
                    Task::none()
                }
                ExportModalAction::ToggleFfmpegCommandDrawer => {
                    self.ffmpeg_cmd_open = !self.ffmpeg_cmd_open;
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    Task::none()
                }
                ExportModalAction::CopyFfmpegCommand(cmd_text) => {
                    self.set_status("Copied FFmpeg command to clipboard");
                    iced::clipboard::write(cmd_text)
                }
                ExportModalAction::Close => {
                    if !matches!(
                        self.export_phase,
                        ExportPhase::Running(_) | ExportPhase::Cancelling
                    ) {
                        self.export_open = false;
                    }
                    Task::none()
                }
                ExportModalAction::CancelExport => {
                    if let Some(tx) = self.export_cancel_tx.take() {
                        let _ = tx.send(true);
                        self.export_phase = ExportPhase::Cancelling;
                    }
                    Task::none()
                }
                ExportModalAction::OpenOutputFolder(dir) => {
                    open_folder_in_os(&dir);
                    Task::none()
                }
                ExportModalAction::StartExport => {
                    if self.export_dialog_open
                        || self.file_dialog_open
                        || matches!(
                            self.export_phase,
                            ExportPhase::Running(_) | ExportPhase::Cancelling
                        )
                    {
                        return Task::none();
                    }
                    let Some(ref sess) = self.session else {
                        return Task::none();
                    };
                    self.export_dialog_open = true;
                    let effective_ext = self
                        .export_preset
                        .fixed_extension()
                        .unwrap_or(self.export_container.as_str())
                        .to_string();
                    let (segments, smart_cut_plans) = match self.cut_mode {
                        CutMode::KeyframeSnap(_) => (sess.cached_effective_segments.clone(), None),
                        CutMode::SmartCut => (
                            Vec::new(),
                            Some(sess.cut_list.smart_cut_plans(&sess.info.keyframes)),
                        ),
                    };
                    let subtitles = sess
                        .subtitles
                        .as_ref()
                        .filter(|t| !t.is_empty())
                        .map(SubtitleTrack::clone_without_history);
                    let chapters = if self.export_write_chapters {
                        sess.chapters.clone()
                    } else {
                        Vec::new()
                    };
                    let snapshot = ExportSnapshot {
                        session_id: self.session_id,
                        cut_mode: self.cut_mode,
                        export_mode: self.export_mode,
                        export_preset: self.export_preset,
                        export_container: effective_ext,
                        filename_template: self.filename_template.clone(),
                        subtitle_export: self.subtitle_export,
                        caption_style: self.caption_style,
                        custom_caption_style: self.custom_caption_style.clone(),
                        watermark: self.watermark.clone(),
                        shorts_crop_x: self.shorts_crop_x,
                        video_effects: self.video_effects.clone(),
                        audio_options: self.audio_options.clone(),
                        use_hw_encode: self.hw_encode,
                        speed_factor: self.export_speed_factor,
                        reverse: self.export_reverse,
                        cover_frame_pts: self.export_embed_cover.then_some(sess.playhead),
                        metadata: self.export_metadata.clone(),
                        external_tracks: sess.external_tracks.clone(),
                        stream_overrides: sess.stream_overrides.clone(),
                        transcode: self.transcode_options.clone(),
                        segments,
                        smart_cut_plans,
                        selected_streams: sess.selected_streams.iter().copied().collect(),
                        subtitles,
                        chapters,
                    };
                    let stem = sess
                        .info
                        .path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("clip");
                    let ext = snapshot.export_container.clone();
                    let default_name = format!("{stem}_snipmux.{ext}");
                    let default_dir = sess.info.path.parent().map(PathBuf::from);

                    Task::perform(
                        async move {
                            let mut dlg = rfd::AsyncFileDialog::new()
                                .set_title("Save Lossless Export")
                                .set_file_name(&default_name)
                                .add_filter("Media Container", &[ext.as_str()]);
                            if let Some(d) = default_dir {
                                dlg = dlg.set_directory(d);
                            }
                            dlg.save_file().await.map(|h| h.path().to_path_buf())
                        },
                        move |opt| Message::ExportDestinationPicked(Box::new(snapshot), opt),
                    )
                }
            },

            Message::WatermarkImagePicked(Some(path)) => {
                self.file_dialog_open = false;
                let wm = WatermarkConfig::from_path(path);
                self.set_status(format!(
                    "Watermark attached: {} ({}%, {:.0}% opacity)",
                    wm.display_name(),
                    wm.scale_pct,
                    wm.opacity * 100.0
                ));
                self.watermark = Some(wm);
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }

            Message::WatermarkImagePicked(None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::ExportDestinationPicked(_, None) => {
                self.export_dialog_open = false;
                Task::none()
            }

            Message::ExportDestinationPicked(snapshot, Some(mut dest)) => {
                let snapshot = *snapshot;
                self.export_dialog_open = false;
                if snapshot.session_id != self.session_id
                    || matches!(
                        self.export_phase,
                        ExportPhase::Running(_) | ExportPhase::Cancelling
                    )
                {
                    return Task::none();
                }
                let (Some(tools), Some(sess)) = (self.tools.clone(), self.session.as_ref()) else {
                    return Task::none();
                };
                if dest.extension().is_none() {
                    dest.set_extension(&snapshot.export_container);
                }
                let total_segs = match snapshot.smart_cut_plans.as_ref() {
                    Some(plans) => plans.len(),
                    None => snapshot.segments.len(),
                };
                let has_subtitles = snapshot.subtitles.as_ref().is_some_and(|t| !t.is_empty());

                self.export_job_id = self.export_job_id.saturating_add(1);
                let job_id = self.export_job_id;
                let (prog_tx, prog_rx) = mpsc::unbounded_channel();
                let (cancel_tx, cancel_rx) = watch::channel(false);

                self.export_progress_rx = Some(prog_rx);
                self.export_cancel_tx = Some(cancel_tx);
                self.export_phase = ExportPhase::Running(ExportProgress {
                    fraction: 0.0,
                    current_segment: 1,
                    total_segments: total_segs.max(1),
                    status: if snapshot.cut_mode == CutMode::SmartCut {
                        "Starting Smart Cut export...".into()
                    } else {
                        "Starting lossless stream copy...".into()
                    },
                });

                let req = ExportRequest {
                    input: sess.info.path.clone(),
                    output: dest,
                    segments: snapshot.segments,
                    smart_cut_plans: snapshot.smart_cut_plans,
                    smart_cut_hints: SmartCutCodecHints::from_media_info(&sess.info),
                    selected_streams: snapshot.selected_streams,
                    mode: snapshot.export_mode,
                    subtitles: snapshot.subtitles,
                    subtitle_export: if has_subtitles {
                        snapshot.subtitle_export
                    } else {
                        SubtitleExportMode::None
                    },
                    caption_style: snapshot.caption_style,
                    export_preset: snapshot.export_preset,
                    metadata: snapshot.metadata,
                    chapters: snapshot.chapters,
                    filename_template: snapshot.filename_template,
                    shorts_crop_x: snapshot.shorts_crop_x,
                    video_effects: snapshot.video_effects,
                    audio_options: snapshot.audio_options,
                    use_hw_encode: snapshot.use_hw_encode,
                    speed_factor: snapshot.speed_factor,
                    reverse: snapshot.reverse,
                    cover_frame_pts: snapshot.cover_frame_pts,
                    external_tracks: snapshot.external_tracks,
                    stream_overrides: snapshot.stream_overrides,
                    transcode: snapshot.transcode,
                    custom_caption_style: (snapshot.caption_style == CaptionStylePreset::Custom)
                        .then_some(snapshot.custom_caption_style),
                    watermark: snapshot.watermark,
                };

                Task::perform(
                    async move {
                        run_lossless_export(&tools, req, prog_tx, cancel_rx)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |res| Message::ExportFinished(job_id, res),
                )
            }

            Message::ExportFinished(job_id, res) => {
                if job_id != self.export_job_id {
                    return Task::none();
                }
                self.export_cancel_tx = None;
                self.export_progress_rx = None;
                match res {
                    Ok(paths) => {
                        self.export_phase = ExportPhase::Done(paths);
                    }
                    Err(err) => {
                        self.export_phase = ExportPhase::Failed(err);
                    }
                }
                Task::none()
            }

            Message::OpenJoinModal => {
                if self.has_blocking_modal_job_except_join() {
                    return Task::none();
                }
                self.open_menu = None;
                self.shortcuts_open = false;
                self.export_open = false;
                self.batch_open = false;
                self.join_open = true;
                if !matches!(
                    self.join_phase,
                    ExportPhase::Running(_) | ExportPhase::Cancelling
                ) {
                    self.join_phase = ExportPhase::Ready;
                }
                Task::none()
            }

            Message::JoinModal(action) => match action {
                JoinModalAction::AddFilesDialog => {
                    if self.file_dialog_open {
                        return Task::none();
                    }
                    self.file_dialog_open = true;
                    Task::perform(
                        async {
                            rfd::AsyncFileDialog::new()
                                .set_title("Add Media Files to Batch Join Queue")
                                .add_filter(
                                    "Media Files",
                                    &[
                                        "mp4", "mkv", "mov", "webm", "ts", "m2ts", "avi", "m4v",
                                        "mp3", "wav", "flac",
                                    ],
                                )
                                .pick_files()
                                .await
                                .map(|list| {
                                    list.into_iter().map(|h| h.path().to_path_buf()).collect()
                                })
                        },
                        Message::JoinFilesPicked,
                    )
                }
                JoinModalAction::MoveUp(idx) => {
                    if idx > 0 && idx < self.join_items.len() {
                        self.join_items.swap(idx, idx - 1);
                        self.join_compat = validate_join_compatibility(&self.join_items);
                    }
                    Task::none()
                }
                JoinModalAction::MoveDown(idx) => {
                    if idx + 1 < self.join_items.len() {
                        self.join_items.swap(idx, idx + 1);
                        self.join_compat = validate_join_compatibility(&self.join_items);
                    }
                    Task::none()
                }
                JoinModalAction::Remove(idx) => {
                    if idx < self.join_items.len() {
                        self.join_items.remove(idx);
                        self.join_compat = validate_join_compatibility(&self.join_items);
                    }
                    Task::none()
                }
                JoinModalAction::ClearAll => {
                    self.join_items.clear();
                    self.join_compat = validate_join_compatibility(&self.join_items);
                    self.join_probe_seq = self.join_probe_seq.saturating_add(1);
                    self.join_probing_count = 0;
                    Task::none()
                }
                JoinModalAction::SetContainer(ext) => {
                    self.join_container = ext;
                    Task::none()
                }
                JoinModalAction::ToggleReencode(v) => {
                    self.join_reencode = v;
                    Task::none()
                }
                JoinModalAction::CancelJoin => {
                    if let Some(tx) = self.join_cancel_tx.take() {
                        let _ = tx.send(true);
                        self.join_phase = ExportPhase::Cancelling;
                    }
                    Task::none()
                }
                JoinModalAction::OpenOutputFolder(dir) => {
                    open_folder_in_os(&dir);
                    Task::none()
                }
                JoinModalAction::Close => {
                    if !matches!(
                        self.join_phase,
                        ExportPhase::Running(_) | ExportPhase::Cancelling
                    ) {
                        self.join_open = false;
                    }
                    Task::none()
                }
                JoinModalAction::StartJoin => {
                    if self.file_dialog_open
                        || self.join_probing_count > 0
                        || self.join_items.len() < 2
                        || matches!(
                            self.join_phase,
                            ExportPhase::Running(_) | ExportPhase::Cancelling
                        )
                    {
                        return Task::none();
                    }
                    self.file_dialog_open = true;
                    self.join_job_id = self.join_job_id.saturating_add(1);
                    let job_id = self.join_job_id;
                    let ext = self.join_container.clone();
                    let default_name = format!("joined_snipmux.{ext}");
                    let default_dir = self
                        .join_items
                        .first()
                        .and_then(|i| i.path.parent().map(PathBuf::from));
                    Task::perform(
                        async move {
                            let mut dlg = rfd::AsyncFileDialog::new()
                                .set_title("Save Joined Media File")
                                .set_file_name(&default_name)
                                .add_filter("Media Container", &[ext.as_str()]);
                            if let Some(d) = default_dir {
                                dlg = dlg.set_directory(d);
                            }
                            dlg.save_file().await.map(|h| h.path().to_path_buf())
                        },
                        move |opt| Message::JoinDestinationPicked(job_id, opt),
                    )
                }
            },

            Message::JoinFilesPicked(None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::JoinFilesPicked(Some(paths)) => {
                self.file_dialog_open = false;
                if paths.is_empty() {
                    return Task::none();
                }
                let Some(tools) = self.tools.clone() else {
                    self.set_status("FFmpeg/ffprobe not found.");
                    return Task::none();
                };
                let seq = self.join_probe_seq;
                self.join_probing_count = self.join_probing_count.saturating_add(paths.len());
                Task::perform(
                    async move {
                        let sem = Arc::new(Semaphore::new(4));
                        let mut set: JoinSet<(usize, Result<MediaInfo, String>)> = JoinSet::new();
                        for (idx, path) in paths.into_iter().enumerate() {
                            let sem_c = Arc::clone(&sem);
                            let t = tools.clone();
                            set.spawn(async move {
                                let _permit = sem_c.acquire_owned().await;
                                let res = probe_media(&t, &path).await.map_err(|e| e.to_string());
                                (idx, res)
                            });
                        }
                        let mut indexed = Vec::new();
                        while let Some(joined) = set.join_next().await {
                            if let Ok(pair) = joined {
                                indexed.push(pair);
                            }
                        }
                        indexed.sort_by_key(|(idx, _)| *idx);
                        indexed.into_iter().map(|(_, res)| res).collect()
                    },
                    move |results| Message::JoinBatchProbed(seq, results),
                )
            }

            #[cfg(test)]
            Message::JoinItemProbed(seq, res) => {
                if seq != self.join_probe_seq {
                    return Task::none();
                }
                self.join_probing_count = self.join_probing_count.saturating_sub(1);
                match res {
                    Ok(info) => {
                        self.join_items.push(JoinItem::from_media_info(&info));
                        self.join_compat = validate_join_compatibility(&self.join_items);
                    }
                    Err(e) => {
                        self.set_status(format!("Failed to index file for join: {e}"));
                    }
                }
                Task::none()
            }

            Message::JoinBatchProbed(seq, results) => {
                if seq != self.join_probe_seq {
                    return Task::none();
                }
                self.join_probing_count = self.join_probing_count.saturating_sub(results.len());
                let mut first_err: Option<String> = None;
                let mut added = false;
                for res in results {
                    match res {
                        Ok(info) => {
                            self.join_items.push(JoinItem::from_media_info(&info));
                            added = true;
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                if added {
                    self.join_compat = validate_join_compatibility(&self.join_items);
                }
                if let Some(e) = first_err {
                    self.set_status(format!("Failed to index file for join: {e}"));
                }
                Task::none()
            }

            Message::JoinDestinationPicked(_, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::JoinDestinationPicked(job_id, Some(mut dest)) => {
                self.file_dialog_open = false;
                if job_id != self.join_job_id
                    || self.join_probing_count > 0
                    || self.join_items.len() < 2
                    || matches!(
                        self.join_phase,
                        ExportPhase::Running(_) | ExportPhase::Cancelling
                    )
                {
                    return Task::none();
                }
                let Some(tools) = self.tools.clone() else {
                    return Task::none();
                };
                if dest.extension().is_none() {
                    dest.set_extension(&self.join_container);
                }
                let inputs: Vec<PathBuf> = self.join_items.iter().map(|i| i.path.clone()).collect();
                let target_res = self.join_items.first().and_then(|i| i.resolution);
                let has_audio = self.join_items.iter().all(|i| i.audio_codec.is_some());
                let reencode = self.join_reencode;
                let total = inputs.len();

                let (prog_tx, prog_rx) = mpsc::unbounded_channel();
                let (cancel_tx, cancel_rx) = watch::channel(false);
                self.join_progress_rx = Some(prog_rx);
                self.join_cancel_tx = Some(cancel_tx);
                self.join_phase = ExportPhase::Running(ExportProgress {
                    fraction: 0.05,
                    current_segment: 1,
                    total_segments: total,
                    status: format!("Joining {total} files…"),
                });

                Task::perform(
                    async move {
                        run_batch_join(
                            &tools, &inputs, &dest, reencode, target_res, has_audio, prog_tx,
                            cancel_rx,
                        )
                        .await
                        .map_err(|e| e.to_string())
                    },
                    move |res| Message::JoinFinished(job_id, res),
                )
            }

            Message::JoinFinished(job_id, res) => {
                if job_id != self.join_job_id {
                    return Task::none();
                }
                self.join_cancel_tx = None;
                self.join_progress_rx = None;
                match res {
                    Ok(path) => {
                        self.join_phase = ExportPhase::Done(vec![path]);
                    }
                    Err(e) => {
                        self.join_phase = ExportPhase::Failed(e);
                    }
                }
                Task::none()
            }

            Message::OpenBatchModal => {
                if self.has_blocking_modal_job_except_batch() {
                    return Task::none();
                }
                self.open_menu = None;
                self.shortcuts_open = false;
                self.export_open = false;
                self.join_open = false;
                self.batch_open = true;
                if !matches!(
                    self.batch_phase,
                    BatchPhase::Running(_) | BatchPhase::Cancelling
                ) {
                    self.batch_phase = BatchPhase::Ready;
                }
                Task::none()
            }

            Message::BatchModal(action) => match action {
                BatchModalAction::AddFilesDialog => {
                    if self.file_dialog_open {
                        return Task::none();
                    }
                    self.file_dialog_open = true;
                    Task::perform(
                        async {
                            rfd::AsyncFileDialog::new()
                                .set_title("Add Media Files to Batch Queue")
                                .add_filter(
                                    "Media Files",
                                    &[
                                        "mp4", "mkv", "mov", "webm", "ts", "m2ts", "avi", "m4v",
                                        "flv", "mp3", "wav", "flac",
                                    ],
                                )
                                .pick_files()
                                .await
                                .map(|handles| {
                                    handles
                                        .into_iter()
                                        .map(|h| h.path().to_path_buf())
                                        .collect()
                                })
                        },
                        Message::BatchFilesPicked,
                    )
                }
                BatchModalAction::RemoveFile(idx) => {
                    if idx < self.batch_files.len() {
                        self.batch_files.remove(idx);
                    }
                    Task::none()
                }
                BatchModalAction::ClearFiles => {
                    self.batch_files.clear();
                    Task::none()
                }
                BatchModalAction::SetOperation(op) => {
                    self.batch_operation = op;
                    Task::none()
                }
                BatchModalAction::ToggleNormalizeLufs(v) => {
                    self.batch_normalize_lufs = v;
                    if let BatchOperation::Preset {
                        ref mut normalize_lufs,
                        ..
                    } = self.batch_operation
                    {
                        *normalize_lufs = v;
                    }
                    Task::none()
                }
                BatchModalAction::ToggleHwEncode(v) => {
                    self.batch_use_hw_encode = v;
                    if let BatchOperation::Preset {
                        ref mut use_hw_encode,
                        ..
                    } = self.batch_operation
                    {
                        *use_hw_encode = v;
                    }
                    Task::none()
                }
                BatchModalAction::StartBatch => {
                    if self.file_dialog_open
                        || self.batch_files.is_empty()
                        || matches!(
                            self.batch_phase,
                            BatchPhase::Running(_) | BatchPhase::Cancelling
                        )
                    {
                        return Task::none();
                    }
                    self.file_dialog_open = true;
                    self.batch_job_id = self.batch_job_id.saturating_add(1);
                    let job_id = self.batch_job_id;
                    let start_dir = self
                        .batch_files
                        .first()
                        .and_then(|p| p.parent())
                        .map(PathBuf::from);
                    Task::perform(
                        async move {
                            let mut dlg = rfd::AsyncFileDialog::new()
                                .set_title("Choose Output Folder for Batch Queue");
                            if let Some(d) = start_dir {
                                dlg = dlg.set_directory(d);
                            }
                            dlg.pick_folder().await.map(|h| h.path().to_path_buf())
                        },
                        move |opt| Message::BatchOutputDirPicked(job_id, opt),
                    )
                }
                BatchModalAction::CancelBatch => {
                    if let Some(tx) = self.batch_cancel_tx.take() {
                        let _ = tx.send(true);
                        self.batch_phase = BatchPhase::Cancelling;
                    }
                    Task::none()
                }
                BatchModalAction::Close => {
                    if !matches!(
                        self.batch_phase,
                        BatchPhase::Running(_) | BatchPhase::Cancelling
                    ) {
                        self.batch_open = false;
                    }
                    Task::none()
                }
                BatchModalAction::OpenOutputFolder(dir) => {
                    open_folder_in_os(&dir);
                    Task::none()
                }
            },

            Message::BatchFilesPicked(None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::BatchFilesPicked(Some(paths)) => {
                self.file_dialog_open = false;
                let mut seen: HashSet<PathBuf> = self.batch_files.iter().cloned().collect();
                for p in paths {
                    if seen.insert(p.clone()) {
                        self.batch_files.push(p);
                    }
                }
                Task::none()
            }

            Message::BatchOutputDirPicked(_, None) => {
                self.file_dialog_open = false;
                Task::none()
            }

            Message::BatchOutputDirPicked(job_id, Some(out_dir)) => {
                self.file_dialog_open = false;
                if job_id != self.batch_job_id
                    || self.batch_files.is_empty()
                    || matches!(
                        self.batch_phase,
                        BatchPhase::Running(_) | BatchPhase::Cancelling
                    )
                {
                    return Task::none();
                }
                let Some(tools) = self.tools.clone() else {
                    self.batch_phase = BatchPhase::Failed("FFmpeg/ffprobe not available".into());
                    return Task::none();
                };
                let (ptx, prx) = mpsc::unbounded_channel();
                let (ctx, crx) = watch::channel(false);
                self.batch_progress_rx = Some(prx);
                self.batch_cancel_tx = Some(ctx);
                let total = self.batch_files.len().max(1);
                self.batch_phase = BatchPhase::Running(BatchQueueProgress {
                    completed: 0,
                    total,
                    current_file: format!("Starting batch ({total} file(s))…"),
                    fraction: 0.0,
                });
                let mut op = self.batch_operation.clone();
                if let BatchOperation::Preset {
                    ref mut normalize_lufs,
                    ref mut use_hw_encode,
                    ..
                } = op
                {
                    *normalize_lufs = self.batch_normalize_lufs;
                    *use_hw_encode = self.batch_use_hw_encode;
                }
                let req = BatchJobRequest {
                    inputs: self.batch_files.clone(),
                    output_dir: out_dir.clone(),
                    operation: op,
                };
                Task::perform(
                    async move {
                        let res = run_batch_queue(&tools, req, ptx, crx)
                            .await
                            .map_err(|e| e.to_string());
                        (out_dir, res)
                    },
                    move |(dir, res)| Message::BatchFinished(job_id, dir, res),
                )
            }

            Message::BatchFinished(job_id, out_dir, res) => {
                if job_id != self.batch_job_id {
                    return Task::none();
                }
                self.batch_cancel_tx = None;
                self.batch_progress_rx = None;
                match res {
                    Ok(results) => {
                        self.batch_phase = BatchPhase::Done {
                            output_dir: out_dir,
                            results,
                        };
                    }
                    Err(e) => {
                        self.batch_phase = BatchPhase::Failed(e);
                    }
                }
                Task::none()
            }

            Message::MenuToggle(menu) => {
                if self.open_menu == Some(menu) {
                    self.open_menu = None;
                } else {
                    self.open_menu = Some(menu);
                }
                Task::none()
            }

            Message::MenuHover(menu) => {
                if self.open_menu.is_some() {
                    self.open_menu = Some(menu);
                }
                Task::none()
            }

            Message::MenuClose => {
                self.open_menu = None;
                Task::none()
            }

            Message::MenuExec(cmd) => {
                self.open_menu = None;
                match cmd {
                    MenuCommand::OpenMedia => self.update(Message::OpenFileDialog),
                    MenuCommand::OpenRecent(path) => self.update(Message::OpenPath(path)),
                    MenuCommand::ClearRecent => self.update(Message::ClearRecentFiles),
                    MenuCommand::LoadProject => self.update(Message::LoadProjectDialog),
                    MenuCommand::SaveProject => self.update(Message::SaveProjectDialog),
                    MenuCommand::SaveSnapshot => self.update(Message::SaveSnapshotDialog),
                    MenuCommand::ExportCutList(fmt) => {
                        self.update(Message::ExportCutListDialog(fmt))
                    }
                    MenuCommand::OpenBatchJoin => self.update(Message::OpenJoinModal),
                    MenuCommand::OpenBatchQueue => self.update(Message::OpenBatchModal),
                    MenuCommand::AddExternalTrack => {
                        self.update(Message::Stream(StreamAction::AddExternalTrack))
                    }
                    MenuCommand::DemuxAllTracks => {
                        self.update(Message::Stream(StreamAction::DemuxAllTracks))
                    }
                    MenuCommand::Export => self.update(Message::OpenExportModal),
                    MenuCommand::CloseMedia => self.update(Message::CloseMedia),
                    MenuCommand::Undo => self.update(Message::Undo),
                    MenuCommand::Redo => self.update(Message::Redo),
                    MenuCommand::SetIn => self.update(Message::SetInAtPlayhead),
                    MenuCommand::SetOut => self.update(Message::SetOutAtPlayhead),
                    MenuCommand::SplitAtPlayhead => {
                        self.update(Message::Segment(SegmentAction::SplitAtPlayhead))
                    }
                    MenuCommand::AddClipAtPlayhead => {
                        self.update(Message::Segment(SegmentAction::AddAtPlayhead))
                    }
                    MenuCommand::InvertClips => {
                        self.update(Message::Segment(SegmentAction::InvertAll))
                    }
                    MenuCommand::AutoCutSilences => {
                        self.update(Message::Segment(SegmentAction::AutoSplitSilence))
                    }
                    MenuCommand::DetectScenes => {
                        self.update(Message::Segment(SegmentAction::DetectScenes))
                    }
                    MenuCommand::TrimBlackFrames => {
                        self.update(Message::Segment(SegmentAction::TrimBlackFrames))
                    }
                    MenuCommand::SplitByDurationSecs(secs) => {
                        self.update(Message::Segment(SegmentAction::SplitByDurationSecs(secs)))
                    }
                    MenuCommand::SplitIntoNParts(n) => {
                        self.update(Message::Segment(SegmentAction::SplitIntoNParts(n)))
                    }
                    MenuCommand::SplitByMaxSizeMb(mb) => {
                        self.update(Message::Segment(SegmentAction::SplitByMaxSizeMb(mb)))
                    }
                    MenuCommand::LoadChapters => {
                        self.update(Message::Segment(SegmentAction::LoadChapters))
                    }
                    MenuCommand::AddChapterAtPlayhead => {
                        let mut msg = None;
                        if let Some(ref mut sess) = self.session {
                            let idx = sess.chapters.len() + 1;
                            let ph = sess.playhead;
                            let dur = sess.info.duration;
                            add_chapter_marker(
                                &mut sess.chapters,
                                ph,
                                dur,
                                format!("Chapter {idx}"),
                            );
                            sess.invalidate_timeline_cache();
                            msg = Some(format!(
                                "Added chapter marker at {} ({} total)",
                                ph.format_hms_ms(),
                                sess.chapters.len()
                            ));
                        }
                        if let Some(m) = msg {
                            self.set_status(m);
                            self.refresh_ffmpeg_cmd_preview_if_open();
                            return self.schedule_autosave();
                        }
                        Task::none()
                    }
                    MenuCommand::ChaptersFromClips => {
                        let mut msg = None;
                        if let Some(ref mut sess) = self.session {
                            let generated = chapters_from_segments(&sess.cached_effective_segments);
                            let count = generated.len();
                            sess.chapters = generated;
                            sess.invalidate_timeline_cache();
                            msg = Some(format!(
                                "Generated {count} chapter marker(s) from kept clips"
                            ));
                        }
                        if let Some(m) = msg {
                            self.set_status(m);
                            self.refresh_ffmpeg_cmd_preview_if_open();
                            return self.schedule_autosave();
                        }
                        Task::none()
                    }
                    MenuCommand::ClearChapters => {
                        let mut cleared = false;
                        if let Some(ref mut sess) = self.session {
                            sess.chapters.clear();
                            sess.invalidate_timeline_cache();
                            cleared = true;
                        }
                        if cleared {
                            self.set_status("Cleared all chapter markers");
                            self.refresh_ffmpeg_cmd_preview_if_open();
                            return self.schedule_autosave();
                        }
                        Task::none()
                    }
                    MenuCommand::RotateLosslessCw => {
                        self.export_metadata.rotation = self.export_metadata.rotation.next_cw();
                        self.set_status(format!(
                            "Lossless export rotation set to {}",
                            self.export_metadata.rotation.label()
                        ));
                        self.refresh_ffmpeg_cmd_preview_if_open();
                        self.schedule_autosave()
                    }
                    MenuCommand::ResetClips => {
                        self.update(Message::Segment(SegmentAction::ResetAll))
                    }
                    MenuCommand::SetCutMode(mode) => self.update(Message::SetCutMode(mode)),
                    MenuCommand::CycleCutMode => self.update(Message::CycleCutMode),
                    MenuCommand::TogglePlayPause => self.update(Message::TogglePlayPause),
                    MenuCommand::TogglePreviewCutsOnly => {
                        self.update(Message::TogglePreviewCutsOnly)
                    }
                    MenuCommand::ToggleMute => self.update(Message::ToggleMute),
                    MenuCommand::ToggleHwAccel => self.update(Message::ToggleHwAccel),
                    MenuCommand::SetPlaybackRate(r) => self.update(Message::SetPlaybackRate(r)),
                    MenuCommand::StepFrame(d) => self.update(Message::StepFrames(d)),
                    MenuCommand::StepKeyframe(d) => self.update(Message::StepKeyframe(d)),
                    MenuCommand::JumpToStart => self.update(Message::Seek(TimestampUs::ZERO)),
                    MenuCommand::JumpToEnd => {
                        if let Some(dur) = self.session.as_ref().map(|s| s.info.duration) {
                            self.update(Message::Seek(dur))
                        } else {
                            Task::none()
                        }
                    }
                    MenuCommand::ImportSubtitles => {
                        self.update(Message::Subtitle(SubtitleAction::ImportFileDialog))
                    }
                    MenuCommand::AddSubtitleCue => {
                        self.sidebar_tab = SidebarTab::Subtitles;
                        self.update(Message::Subtitle(SubtitleAction::AddCueAtPlayhead))
                    }
                    MenuCommand::ExtractEmbeddedSubtitles(idx) => {
                        self.sidebar_tab = SidebarTab::Subtitles;
                        self.update(Message::Subtitle(SubtitleAction::ExtractEmbedded(idx)))
                    }
                    MenuCommand::FixSubtitleOverlaps => {
                        self.update(Message::Subtitle(SubtitleAction::FixOverlaps))
                    }
                    MenuCommand::JumpToNextSubtitleIssue => {
                        self.sidebar_tab = SidebarTab::Subtitles;
                        self.update(Message::Subtitle(SubtitleAction::JumpToNextIssue))
                    }
                    MenuCommand::CutFillerCues => {
                        self.sidebar_tab = SidebarTab::Subtitles;
                        self.update(Message::Subtitle(SubtitleAction::CutFillerCues))
                    }
                    MenuCommand::KeepSpokenRanges => {
                        self.sidebar_tab = SidebarTab::Subtitles;
                        self.update(Message::Subtitle(SubtitleAction::KeepSpokenRanges))
                    }
                    MenuCommand::ExportSubtitles(fmt) => {
                        self.update(Message::Subtitle(SubtitleAction::ExportSidecarDialog(fmt)))
                    }
                    MenuCommand::ClearSubtitles => {
                        self.update(Message::Subtitle(SubtitleAction::ClearTrack))
                    }
                    MenuCommand::ZoomIn => self.update(Message::ZoomBy(0.75)),
                    MenuCommand::ZoomOut => self.update(Message::ZoomBy(1.33)),
                    MenuCommand::ZoomFit => self.update(Message::ZoomFit),
                    MenuCommand::ToggleTimelineThumbnails => {
                        self.update(Message::ToggleTimelineThumbnails)
                    }
                    MenuCommand::ToggleVerticalGuide => self.update(Message::ToggleVerticalGuide),
                    MenuCommand::SelectSidebarTab(tab) => {
                        self.update(Message::SelectSidebarTab(tab))
                    }
                    MenuCommand::OpenShortcutsModal => self.update(Message::OpenShortcutsModal),
                }
            }

            Message::CloseMedia => {
                self.open_menu = None;
                self.open_seq = self.open_seq.saturating_add(1);
                self.session_id = self.session_id.saturating_add(1);
                self.loading_path = None;
                self.pending_project = None;
                self.export_open = false;
                self.export_dialog_open = false;
                self.cancel_session_jobs();
                self.reset_session_scoped_state(false);
                self.session = None;
                self.clear_autosave_file();
                self.set_status("Closed media — drop or open a new file.");
                Task::none()
            }

            Message::OpenShortcutsModal => {
                self.open_menu = None;
                self.shortcuts_open = true;
                Task::none()
            }

            Message::CloseShortcutsModal => {
                self.shortcuts_open = false;
                Task::none()
            }

            Message::FileDropped(path) => {
                if self.batch_open {
                    if !matches!(
                        self.batch_phase,
                        BatchPhase::Running(_) | BatchPhase::Cancelling
                    ) {
                        return self.update(Message::BatchFilesPicked(Some(vec![path])));
                    }
                    return Task::none();
                }
                if self.join_open {
                    if !matches!(
                        self.join_phase,
                        ExportPhase::Running(_) | ExportPhase::Cancelling
                    ) {
                        return self.update(Message::JoinFilesPicked(Some(vec![path])));
                    }
                    return Task::none();
                }
                if self.export_open
                    || matches!(
                        self.export_phase,
                        ExportPhase::Running(_) | ExportPhase::Cancelling
                    )
                    || matches!(self.transcribe_phase, TranscribePhase::Running(_))
                    || self.detect_busy
                    || self.demux_busy
                {
                    return Task::none();
                }
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                {
                    self.update(Message::LoadProjectFrom(Some(path)))
                } else if SubtitleFormat::from_path(&path).is_some() {
                    if self.session.is_some() {
                        self.load_subtitle_file(path)
                    } else {
                        self.set_status("Open a video first before dropping a subtitle file.");
                        Task::none()
                    }
                } else {
                    self.update(Message::OpenPath(path))
                }
            }

            Message::KeyPressed(key, modifiers) => self.handle_shortcut(key, modifiers),

            Message::WindowCloseRequested => {
                if self.prefs_dirty {
                    self.write_prefs_sync();
                    self.prefs_dirty = false;
                }
                if self.autosave_dirty {
                    self.write_autosave_sync();
                    self.autosave_dirty = false;
                }
                self.cancel_all_jobs();
                self.session = None;
                iced::exit()
            }
        }
    }

    fn open_path_internal(&mut self, path: PathBuf, project: Option<ProjectFile>) -> Task<Message> {
        let Some(tools) = self.tools.clone() else {
            let msg = self
                .tool_error
                .clone()
                .unwrap_or_else(|| "FFmpeg/ffprobe not found".into());
            self.set_status(msg);
            return Task::none();
        };

        self.open_seq = self.open_seq.saturating_add(1);
        let seq = self.open_seq;
        self.pending_project = project.map(|p| (seq, p));
        self.loading_path = Some(path.clone());
        self.set_status(format!("Indexing {}...", path.display()));
        self.open_menu = None;
        self.shortcuts_open = false;
        self.clear_inline_editors();
        self.last_segment_click = None;

        // Pause currently playing audio while probing; preserve active background jobs until
        // `MediaProbed(Ok)` succeeds so dropping a non-media/corrupt file never kills work.
        self.pause_playback();

        Task::perform(
            async move { probe_media(&tools, &path).await.map_err(|e| e.to_string()) },
            move |res| Message::MediaProbed(seq, res),
        )
    }

    fn load_subtitle_file(&mut self, path: PathBuf) -> Task<Message> {
        if self.session.is_none() {
            return Task::none();
        }
        let sid = self.session_id;
        if cfg!(test) {
            let res = std::fs::read_to_string(&path)
                .map_err(|e| format!("Failed to read subtitle file: {e}"))
                .and_then(|raw| {
                    SubtitleTrack::parse_auto(&raw, Some(&path))
                        .map_err(|e| format!("Failed to parse subtitle file: {e}"))
                });
            return self.update(Message::SubtitleFileLoaded(sid, path, res));
        }
        Task::perform(
            async move {
                let res = tokio::fs::read_to_string(&path)
                    .await
                    .map_err(|e| format!("Failed to read subtitle file: {e}"))
                    .and_then(|raw| {
                        SubtitleTrack::parse_auto(&raw, Some(&path))
                            .map_err(|e| format!("Failed to parse subtitle file: {e}"))
                    });
                (path, res)
            },
            move |(p, res)| Message::SubtitleFileLoaded(sid, p, res),
        )
    }

    fn apply_loaded_subtitles(&mut self, track: SubtitleTrack, status: String) -> Task<Message> {
        self.clear_inline_editors();
        self.clear_subtitle_search();
        let caption_style = self.caption_style;
        if let Some(ref mut sess) = self.session {
            sess.subtitles = Some(track);
            sess.reset_subtitle_undo_history();
            sess.subtitle_scroll_y = 0.0;
            sess.refresh_subtitle_metadata(false, "");
            sess.refresh_subtitle_issues();
            sess.refresh_live_captions(caption_style);
            if self.subtitle_export == SubtitleExportMode::None {
                self.subtitle_export = SubtitleExportMode::SoftMux;
            }
            self.sidebar_tab = SidebarTab::Subtitles;
            self.whisper_expanded = false;
        }
        self.set_status(status);
        self.refresh_ffmpeg_cmd_preview_if_open();
        self.schedule_autosave()
    }

    fn handle_subtitle_action(&mut self, action: SubtitleAction) -> Task<Message> {
        match action {
            SubtitleAction::ScrollCueList {
                offset_y,
                viewport_height,
            } => {
                if let Some(ref mut sess) = self.session {
                    sess.subtitle_scroll_y = offset_y.max(0.0);
                    if viewport_height > 0.0 {
                        sess.subtitle_viewport_h = viewport_height;
                    }
                }
                Task::none()
            }
            SubtitleAction::ImportFileDialog => {
                if self.file_dialog_open || self.export_dialog_open {
                    return Task::none();
                }
                self.file_dialog_open = true;
                let sid = self.session_id;
                Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Import Subtitle File")
                            .add_filter("Subtitle Files", &["srt", "vtt", "ass", "ssa"])
                            .pick_file()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    move |opt| Message::SubtitleFilePicked(sid, opt),
                )
            }
            SubtitleAction::ExtractEmbedded(stream_idx) => {
                let (Some(tools), Some(sess)) = (self.tools.clone(), self.session.as_ref()) else {
                    return Task::none();
                };
                self.extract_sub_job_id = self.extract_sub_job_id.saturating_add(1);
                let job_id = self.extract_sub_job_id;
                if let Some(tx) = self.extract_sub_cancel_tx.take() {
                    let _ = tx.send(true);
                }
                let (cancel_tx, cancel_rx) = watch::channel(false);
                self.extract_sub_cancel_tx = Some(cancel_tx);
                let input = sess.info.path.clone();
                self.set_status(format!("Extracting subtitle stream #{stream_idx}..."));
                Task::perform(
                    async move {
                        extract_embedded_subtitle_cancellable(&tools, &input, stream_idx, cancel_rx)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |res| Message::EmbeddedSubtitleExtracted(job_id, res),
                )
            }
            SubtitleAction::ExportSidecarDialog(fmt) => {
                if self.file_dialog_open || self.export_dialog_open {
                    return Task::none();
                }
                let Some(ref sess) = self.session else {
                    return Task::none();
                };
                self.file_dialog_open = true;
                let sid = self.session_id;
                let stem = sess
                    .info
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("subtitles");
                let ext = fmt.extension().to_string();
                let default_name = format!("{stem}.{ext}");
                let default_dir = sess.info.path.parent().map(PathBuf::from);
                Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Save Subtitle File")
                            .set_file_name(&default_name)
                            .add_filter("Subtitle", &[ext.as_str()]);
                        if let Some(d) = default_dir {
                            dlg = dlg.set_directory(d);
                        }
                        dlg.save_file().await.map(|h| h.path().to_path_buf())
                    },
                    move |p| Message::SubtitleExportPicked(sid, p, fmt),
                )
            }
            SubtitleAction::AddCueAtPlayhead => {
                let mut added = false;
                let mut err_msg: Option<String> = None;
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                if let Some(ref mut sess) = self.session {
                    let duration = sess.info.duration.max(TimestampUs::ZERO);
                    let default_len = TimestampUs::from_millis(2_500);
                    let start = sess.playhead.clamp(TimestampUs::ZERO, duration);
                    let end = (start + default_len).clamp(TimestampUs::ZERO, duration);
                    let (s, e) = if end > start {
                        (start, end)
                    } else {
                        (
                            start
                                .saturating_sub(default_len)
                                .clamp(TimestampUs::ZERO, start),
                            duration,
                        )
                    };
                    if e <= s {
                        err_msg = Some("Cannot add cue: media duration is zero.".into());
                    } else {
                        let track = sess
                            .subtitles
                            .get_or_insert_with(|| SubtitleTrack::new(SubtitleFormat::Srt));
                        match track.add_cue(s, e, "New subtitle") {
                            Ok(_) => {
                                sess.record_undo(UndoDomain::Subtitles);
                                sess.refresh_subtitle_metadata(search_open, &search_query);
                                sess.refresh_subtitle_issues();
                                sess.refresh_live_captions(caption_style);
                                added = true;
                            }
                            Err(err) => err_msg = Some(err.to_string()),
                        }
                    }
                }
                if let Some(msg) = err_msg {
                    self.set_status(msg);
                    return Task::none();
                }
                if added {
                    self.clear_inline_editors();
                    self.whisper_expanded = false;
                    if self.subtitle_export == SubtitleExportMode::None {
                        self.subtitle_export = SubtitleExportMode::SoftMux;
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::ClearTrack => {
                let caption_style = self.caption_style;
                let mut cleared = false;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                    && !sub.is_empty()
                {
                    sub.clear();
                    sess.record_undo(UndoDomain::Subtitles);
                    sess.refresh_subtitle_metadata(false, "");
                    sess.refresh_subtitle_issues();
                    sess.refresh_live_captions(caption_style);
                    cleared = true;
                }
                if cleared {
                    self.clear_inline_editors();
                    self.clear_subtitle_search();
                    self.whisper_expanded = true;
                    self.set_status("Cleared subtitles (Ctrl+Z to undo)");
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::JumpToCue(id, t) => {
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    sub.set_active_cue(Some(id));
                    sess.invalidate_timeline_cache();
                }
                self.clear_inline_editors();
                self.seek_to(t);
                Task::none()
            }
            SubtitleAction::StartEditCue(id) => {
                if let Some(ref sess) = self.session
                    && let Some(ref sub) = sess.subtitles
                    && let Some(cue) = sub.cues().iter().find(|c| c.id == id)
                {
                    self.editing_translation = None;
                    self.editing_cue = Some((id, cue.text.replace('\n', r"\n")));
                }
                Task::none()
            }
            SubtitleAction::EditCueDraftChanged(draft) => {
                if let Some((_, ref mut cur)) = self.editing_cue {
                    *cur = draft;
                }
                Task::none()
            }
            SubtitleAction::CommitCueEdit => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                let mut err_msg: Option<String> = None;
                if let Some((id, draft)) = self.editing_cue.take()
                    && let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    let unescaped = draft.replace(r"\n", "\n");
                    let will_change = sub
                        .cues()
                        .iter()
                        .find(|c| c.id == id)
                        .is_some_and(|c| c.text != unescaped);
                    match sub.update_cue_text(id, unescaped) {
                        Ok(()) => {
                            if will_change {
                                sess.record_undo(UndoDomain::Subtitles);
                                sess.refresh_subtitle_metadata(search_open, &search_query);
                                sess.refresh_subtitle_issues();
                                sess.refresh_live_captions(caption_style);
                                changed = true;
                            }
                        }
                        Err(e) => err_msg = Some(e.to_string()),
                    }
                }
                if let Some(msg) = err_msg {
                    self.set_status(msg);
                }
                if changed {
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::CancelCueEdit => {
                self.editing_cue = None;
                Task::none()
            }
            SubtitleAction::NudgeCueStart { id, delta_us } => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                    && let Some(cue) = sub.cues().iter().find(|c| c.id == id).cloned()
                {
                    let min_gap = 50_000i64.min(cue.end.0.saturating_sub(1).max(0));
                    let max_start = cue.end.0.saturating_sub(min_gap).max(0);
                    let new_start =
                        TimestampUs(cue.start.0.saturating_add(delta_us).clamp(0, max_start));
                    if new_start < cue.end
                        && new_start != cue.start
                        && sub.set_cue_timing(id, new_start, cue.end).is_ok()
                    {
                        sess.record_undo(UndoDomain::Subtitles);
                        sess.refresh_subtitle_metadata(search_open, &search_query);
                        sess.refresh_subtitle_issues();
                        sess.refresh_live_captions(caption_style);
                        changed = true;
                    }
                }
                if changed {
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::NudgeCueEnd { id, delta_us } => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                if let Some(ref mut sess) = self.session {
                    let duration = sess.info.duration.0.max(1);
                    if let Some(ref mut sub) = sess.subtitles
                        && let Some(cue) = sub.cues().iter().find(|c| c.id == id).cloned()
                    {
                        let min_end = cue.start.0.saturating_add(50_000);
                        let upper = duration.max(cue.end.0).max(min_end);
                        let new_end =
                            TimestampUs(cue.end.0.saturating_add(delta_us).clamp(min_end, upper));
                        if new_end > cue.start
                            && new_end != cue.end
                            && sub.set_cue_timing(id, cue.start, new_end).is_ok()
                        {
                            sess.record_undo(UndoDomain::Subtitles);
                            sess.refresh_subtitle_metadata(search_open, &search_query);
                            sess.refresh_subtitle_issues();
                            sess.refresh_live_captions(caption_style);
                            changed = true;
                        }
                    }
                }
                if changed {
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::SetCueStartToPlayhead(id) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                let mut err_msg: Option<String> = None;
                if let Some(ref mut sess) = self.session {
                    let ph = sess.playhead;
                    if let Some(ref mut sub) = sess.subtitles
                        && let Some(cue) = sub.cues().iter().find(|c| c.id == id).cloned()
                    {
                        let will_change = ph.0.max(0) != cue.start.0;
                        match sub.set_cue_timing(id, ph, cue.end) {
                            Ok(()) => {
                                if will_change {
                                    sess.record_undo(UndoDomain::Subtitles);
                                    sess.refresh_subtitle_metadata(search_open, &search_query);
                                    sess.refresh_subtitle_issues();
                                    sess.refresh_live_captions(caption_style);
                                    changed = true;
                                }
                            }
                            Err(e) => err_msg = Some(e.to_string()),
                        }
                    }
                }
                if let Some(msg) = err_msg {
                    self.set_status(msg);
                }
                if changed {
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::SetCueEndToPlayhead(id) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                let mut err_msg: Option<String> = None;
                if let Some(ref mut sess) = self.session {
                    let ph = sess.playhead;
                    if let Some(ref mut sub) = sess.subtitles
                        && let Some(cue) = sub.cues().iter().find(|c| c.id == id).cloned()
                    {
                        let will_change = ph.0.max(0) != cue.end.0;
                        match sub.set_cue_timing(id, cue.start, ph) {
                            Ok(()) => {
                                if will_change {
                                    sess.record_undo(UndoDomain::Subtitles);
                                    sess.refresh_subtitle_metadata(search_open, &search_query);
                                    sess.refresh_subtitle_issues();
                                    sess.refresh_live_captions(caption_style);
                                    changed = true;
                                }
                            }
                            Err(e) => err_msg = Some(e.to_string()),
                        }
                    }
                }
                if let Some(msg) = err_msg {
                    self.set_status(msg);
                }
                if changed {
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::SplitCueAtPlayhead(id) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                let mut err_msg: Option<String> = None;
                if let Some(ref mut sess) = self.session {
                    let ph = sess.playhead;
                    if let Some(ref mut sub) = sess.subtitles
                        && let Some(cue) = sub.cues().iter().find(|c| c.id == id).cloned()
                    {
                        let split_pt = if ph > cue.start && ph < cue.end {
                            ph
                        } else {
                            TimestampUs(cue.start.0 + (cue.end.0 - cue.start.0) / 2)
                        };
                        match sub.split_cue_at(id, split_pt) {
                            Ok(_) => {
                                sess.record_undo(UndoDomain::Subtitles);
                                sess.refresh_subtitle_metadata(search_open, &search_query);
                                sess.refresh_subtitle_issues();
                                sess.refresh_live_captions(caption_style);
                                changed = true;
                            }
                            Err(e) => err_msg = Some(e.to_string()),
                        }
                    }
                }
                if let Some(msg) = err_msg {
                    self.set_status(msg);
                }
                if changed {
                    self.clear_inline_editors();
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::MergeCueWithNext(id) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                let mut err_msg: Option<String> = None;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    match sub.merge_with_next(id) {
                        Ok(()) => {
                            sess.record_undo(UndoDomain::Subtitles);
                            sess.refresh_subtitle_metadata(search_open, &search_query);
                            sess.refresh_subtitle_issues();
                            sess.refresh_live_captions(caption_style);
                            changed = true;
                        }
                        Err(e) => err_msg = Some(e.to_string()),
                    }
                }
                if let Some(msg) = err_msg {
                    self.set_status(msg);
                }
                if changed {
                    self.clear_inline_editors();
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::DeleteCue(id) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                let mut now_empty = false;
                let mut err_msg: Option<String> = None;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    match sub.delete_cue(id) {
                        Ok(()) => {
                            now_empty = sub.is_empty();
                            sess.record_undo(UndoDomain::Subtitles);
                            sess.refresh_subtitle_metadata(
                                search_open && !now_empty,
                                &search_query,
                            );
                            sess.refresh_subtitle_issues();
                            sess.refresh_live_captions(caption_style);
                            changed = true;
                        }
                        Err(e) => err_msg = Some(e.to_string()),
                    }
                }
                if let Some(msg) = err_msg {
                    self.set_status(msg);
                }
                if changed {
                    if self.editing_cue.as_ref().is_some_and(|(eid, _)| *eid == id) {
                        self.editing_cue = None;
                    }
                    if self
                        .editing_translation
                        .as_ref()
                        .is_some_and(|(eid, _)| *eid == id)
                    {
                        self.editing_translation = None;
                    }
                    if now_empty {
                        self.clear_subtitle_search();
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::CutCueFromVideo(id) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let cut_mode = self.cut_mode;
                let mut changed = false;
                let mut now_empty = false;
                let mut status: Option<String> = None;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                    && let Some(range) = sub
                        .cues()
                        .iter()
                        .find(|c| c.id == id)
                        .and_then(|c| TimeRange::new(c.start, c.end))
                {
                    let carved = sess.cut_list.exclude_ranges(&[range]);
                    if carved > 0 {
                        let deleted = sub.delete_cue(id).is_ok();
                        now_empty = sub.is_empty();
                        sess.record_undo(if deleted {
                            UndoDomain::Both
                        } else {
                            UndoDomain::CutList
                        });
                        sess.refresh_cut_cache(cut_mode);
                        sess.refresh_subtitle_metadata(search_open && !now_empty, &search_query);
                        sess.refresh_subtitle_issues();
                        sess.refresh_live_captions(caption_style);
                        changed = true;
                        status = Some(
                            "Cut spoken cue from lossless video timeline (Ctrl+Z to undo)".into(),
                        );
                    } else {
                        status =
                            Some("Cannot cut cue: entire video timeline would become empty".into());
                    }
                }
                if let Some(msg) = status {
                    self.set_status(msg);
                }
                if changed {
                    if self.editing_cue.as_ref().is_some_and(|(eid, _)| *eid == id) {
                        self.editing_cue = None;
                    }
                    if self
                        .editing_translation
                        .as_ref()
                        .is_some_and(|(eid, _)| *eid == id)
                    {
                        self.editing_translation = None;
                    }
                    if now_empty {
                        self.clear_subtitle_search();
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::CutFillerCues => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let cut_mode = self.cut_mode;
                let mut changed = false;
                let mut now_empty = false;
                let mut filler_ids: Vec<u64> = Vec::new();
                let mut status: Option<String> = None;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    filler_ids = sub.find_filler_cue_ids();
                    if filler_ids.is_empty() {
                        status = Some("No verbal filler cues detected".into());
                    } else {
                        let ranges: Vec<TimeRange> = sub
                            .cues()
                            .iter()
                            .filter(|c| filler_ids.contains(&c.id))
                            .filter_map(|c| TimeRange::new(c.start, c.end))
                            .collect();
                        let carved = sess.cut_list.exclude_ranges(&ranges);
                        let removed = sub.delete_cues(&filler_ids);
                        now_empty = sub.is_empty();
                        if carved > 0 && removed > 0 {
                            sess.record_undo(UndoDomain::Both);
                        } else if carved > 0 {
                            sess.record_undo(UndoDomain::CutList);
                        } else if removed > 0 {
                            sess.record_undo(UndoDomain::Subtitles);
                        }
                        if carved > 0 {
                            sess.refresh_cut_cache(cut_mode);
                        }
                        if removed > 0 {
                            sess.refresh_subtitle_metadata(
                                search_open && !now_empty,
                                &search_query,
                            );
                            sess.refresh_subtitle_issues();
                            sess.refresh_live_captions(caption_style);
                        }
                        changed = carved > 0 || removed > 0;
                        status = Some(if carved > 0 {
                            format!(
                                "Removed {removed} filler cue(s) and cut them from video ({carved} segment edit(s))"
                            )
                        } else {
                            format!("Removed {removed} filler cue(s)")
                        });
                    }
                }
                if let Some(msg) = status {
                    self.set_status(msg);
                }
                if changed {
                    if self
                        .editing_cue
                        .as_ref()
                        .is_some_and(|(eid, _)| filler_ids.contains(eid))
                    {
                        self.editing_cue = None;
                    }
                    if self
                        .editing_translation
                        .as_ref()
                        .is_some_and(|(eid, _)| filler_ids.contains(eid))
                    {
                        self.editing_translation = None;
                    }
                    if now_empty {
                        self.clear_subtitle_search();
                    }
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::KeepSpokenRanges => {
                let cut_mode = self.cut_mode;
                let mut changed = false;
                let mut status: Option<String> = None;
                if let Some(ref mut sess) = self.session
                    && let Some(ref sub) = sess.subtitles
                {
                    let ranges =
                        sub.spoken_ranges(TimestampUs::from_millis(150), sess.info.duration);
                    if ranges.is_empty() {
                        status = Some("No spoken dialogue cues available to build clips".into());
                    } else {
                        let labeled: Vec<(TimeRange, String)> = ranges
                            .into_iter()
                            .enumerate()
                            .map(|(i, r)| (r, format!("Spoken {}", i + 1)))
                            .collect();
                        let count = labeled.len();
                        match sess.cut_list.replace_with_ranges(&labeled) {
                            Err(e) => status = Some(e.to_string()),
                            Ok(()) => {
                                sess.record_undo(UndoDomain::CutList);
                                sess.refresh_cut_cache(cut_mode);
                                changed = true;
                                status = Some(format!(
                                    "Created {count} lossless clip(s) around spoken dialogue (±150 ms)"
                                ));
                            }
                        }
                    }
                }
                if let Some(msg) = status {
                    self.set_status(msg);
                }
                if changed {
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::SetCaptionStyle(style) => {
                self.caption_style = style;
                if let Some(ref mut sess) = self.session {
                    sess.refresh_live_captions(style);
                }
                self.set_status(format!("Caption style set to {}", style.label()));
                self.refresh_ffmpeg_cmd_preview_if_open();
                self.schedule_prefs_save()
            }
            SubtitleAction::CycleCustomCaptionFont => {
                self.custom_caption_style.font_name = self.custom_caption_style.next_font();
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }
            SubtitleAction::AdjustCustomCaptionSize(delta) => {
                let next =
                    (self.custom_caption_style.font_size as i16 + delta).clamp(34, 96) as u16;
                self.custom_caption_style.font_size = next;
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }
            SubtitleAction::SetCustomCaptionColor(rgb) => {
                self.custom_caption_style.primary_rgb = rgb;
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }
            SubtitleAction::SetCustomCaptionPosition(pos) => {
                self.custom_caption_style.position = pos;
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }
            SubtitleAction::ToggleCustomCaptionBold => {
                self.custom_caption_style.bold = !self.custom_caption_style.bold;
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }
            SubtitleAction::ToggleCustomCaptionBox => {
                self.custom_caption_style.background_box =
                    !self.custom_caption_style.background_box;
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }
            SubtitleAction::AdjustCustomCaptionOutline(delta) => {
                let next =
                    (self.custom_caption_style.outline_width as i8 + delta).clamp(0, 8) as u8;
                self.custom_caption_style.outline_width = next;
                self.refresh_ffmpeg_cmd_preview_if_open();
                Task::none()
            }
            SubtitleAction::ToggleSearchBar => {
                self.subtitle_search_open = !self.subtitle_search_open;
                if !self.subtitle_search_open {
                    self.subtitle_search_query.clear();
                    self.subtitle_replace_query.clear();
                }
                if let Some(ref mut sess) = self.session {
                    sess.refresh_subtitle_search_matches(
                        self.subtitle_search_open,
                        &self.subtitle_search_query,
                    );
                    sess.subtitle_scroll_y = 0.0;
                }
                Task::none()
            }
            SubtitleAction::SearchQueryChanged(q) => {
                self.subtitle_search_query = q;
                if let Some(ref mut sess) = self.session {
                    sess.refresh_subtitle_search_matches(
                        self.subtitle_search_open,
                        &self.subtitle_search_query,
                    );
                    sess.subtitle_scroll_y = 0.0;
                }
                Task::none()
            }
            SubtitleAction::ReplaceQueryChanged(r) => {
                self.subtitle_replace_query = r;
                Task::none()
            }
            SubtitleAction::ReplaceAllMatches => {
                let find = self.subtitle_search_query.clone();
                let repl = self.subtitle_replace_query.clone();
                let search_open = self.subtitle_search_open;
                let caption_style = self.caption_style;
                let mut replaced = 0usize;
                let mut ran = false;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    ran = true;
                    replaced = sub.find_and_replace_all(&find, &repl, false);
                    if replaced > 0 {
                        sess.record_undo(UndoDomain::Subtitles);
                        sess.refresh_subtitle_metadata(search_open, &find);
                        sess.refresh_subtitle_issues();
                        sess.refresh_live_captions(caption_style);
                    }
                }
                if replaced > 0 {
                    self.clear_inline_editors();
                    self.set_status(format!(
                        "Replaced {replaced} occurrence(s) across transcript (Ctrl+Z to undo)"
                    ));
                    return self.schedule_autosave();
                } else if ran {
                    self.set_status(format!("No matches found for \"{find}\""));
                }
                Task::none()
            }
            SubtitleAction::ToggleBilingualMode => {
                self.bilingual_mode = !self.bilingual_mode;
                if !self.bilingual_mode {
                    self.editing_translation = None;
                }
                self.set_status(if self.bilingual_mode {
                    "Bilingual subtitle mode ON — edit or import secondary translations"
                } else {
                    "Bilingual subtitle editor collapsed"
                });
                Task::none()
            }
            SubtitleAction::ImportTranslationDialog => {
                if self.file_dialog_open || self.export_dialog_open {
                    return Task::none();
                }
                let Some(ref sess) = self.session else {
                    return Task::none();
                };
                self.file_dialog_open = true;
                let sid = self.session_id;
                let dir = sess.info.path.parent().map(PathBuf::from);
                Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Import Bilingual Translation Subtitle (.srt / .vtt / .ass)")
                            .add_filter("Subtitles", &["srt", "vtt", "ass", "ssa"]);
                        if let Some(d) = dir {
                            dlg = dlg.set_directory(d);
                        }
                        dlg.pick_file().await.map(|h| h.path().to_path_buf())
                    },
                    move |opt| Message::TranslationFilePicked(sid, opt),
                )
            }
            SubtitleAction::StartEditTranslation(id) => {
                if let Some(ref sess) = self.session
                    && let Some(ref sub) = sess.subtitles
                    && let Some(cue) = sub.cues().iter().find(|c| c.id == id)
                {
                    self.editing_cue = None;
                    self.editing_translation =
                        Some((id, cue.translation.clone().unwrap_or_default()));
                }
                Task::none()
            }
            SubtitleAction::EditTranslationDraftChanged(val) => {
                if let Some((_, ref mut draft)) = self.editing_translation {
                    *draft = val;
                }
                Task::none()
            }
            SubtitleAction::CommitTranslationEdit => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut changed = false;
                if let Some((id, draft)) = self.editing_translation.take()
                    && let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    let trimmed = draft.trim();
                    let cleaned = (!trimmed.is_empty()).then(|| trimmed.to_string());
                    let will_change = sub
                        .cues()
                        .iter()
                        .find(|c| c.id == id)
                        .is_some_and(|c| c.translation != cleaned);
                    if sub.update_cue_translation(id, Some(draft)).is_ok() && will_change {
                        sess.record_undo(UndoDomain::Subtitles);
                        sess.refresh_subtitle_metadata(search_open, &search_query);
                        sess.refresh_live_captions(caption_style);
                        changed = true;
                    }
                }
                if changed {
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::CancelTranslationEdit => {
                self.editing_translation = None;
                Task::none()
            }
            SubtitleAction::AutoBalanceLines => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut balanced = 0usize;
                let mut ran = false;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    ran = true;
                    balanced = sub.auto_balance_lines(42);
                    if balanced > 0 {
                        sess.record_undo(UndoDomain::Subtitles);
                        sess.refresh_subtitle_metadata(search_open, &search_query);
                        sess.refresh_subtitle_issues();
                        sess.refresh_live_captions(caption_style);
                    }
                }
                if balanced > 0 {
                    self.clear_inline_editors();
                    self.set_status(format!(
                        "Auto-balanced {balanced} subtitle cue(s) to <=42 chars/line"
                    ));
                    return self.schedule_autosave();
                } else if ran {
                    self.set_status("All subtitle lines are already cleanly balanced");
                }
                Task::none()
            }
            SubtitleAction::StripHearingImpaired => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut stripped = 0usize;
                let mut now_empty = false;
                let mut ran = false;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    ran = true;
                    stripped = sub.strip_hearing_impaired();
                    if stripped > 0 {
                        now_empty = sub.is_empty();
                        sess.record_undo(UndoDomain::Subtitles);
                        sess.refresh_subtitle_metadata(search_open && !now_empty, &search_query);
                        sess.refresh_subtitle_issues();
                        sess.refresh_live_captions(caption_style);
                    }
                }
                if stripped > 0 {
                    self.clear_inline_editors();
                    if now_empty {
                        self.clear_subtitle_search();
                    }
                    self.set_status(format!(
                        "Stripped hearing-impaired tags across {stripped} cue(s)"
                    ));
                    self.refresh_ffmpeg_cmd_preview_if_open();
                    return self.schedule_autosave();
                } else if ran {
                    self.set_status("No [MUSIC] / (SDH) hearing-impaired annotations found");
                }
                Task::none()
            }
            SubtitleAction::ToggleSyncPanel => {
                self.sync_panel_open = !self.sync_panel_open;
                Task::none()
            }
            SubtitleAction::ConvertFpsDrift(src, dst) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut converted = false;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                    && sub.convert_fps_drift(src, dst)
                {
                    sess.record_undo(UndoDomain::Subtitles);
                    sess.refresh_subtitle_metadata(search_open, &search_query);
                    sess.refresh_subtitle_issues();
                    sess.refresh_live_captions(caption_style);
                    converted = true;
                }
                if converted {
                    self.set_status(format!(
                        "Converted subtitle timing drift ({src:.3} → {dst:.3} fps)"
                    ));
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::MarkSyncPointA => {
                let mut status: Option<String> = None;
                if let Some(ref sess) = self.session
                    && let Some(ref sub) = sess.subtitles
                    && let Some(cue) = sub.active_cue()
                {
                    self.sync_point_a = Some((cue.start, sess.playhead));
                    status = Some(format!(
                        "Marked Sync Point A: cue {} → playhead {}",
                        cue.start.format_hms_ms(),
                        sess.playhead.format_hms_ms()
                    ));
                }
                if let Some(msg) = status {
                    self.set_status(msg);
                }
                Task::none()
            }
            SubtitleAction::MarkSyncPointB => {
                let mut status: Option<String> = None;
                if let Some(ref sess) = self.session
                    && let Some(ref sub) = sess.subtitles
                    && let Some(cue) = sub.active_cue()
                {
                    self.sync_point_b = Some((cue.start, sess.playhead));
                    status = Some(format!(
                        "Marked Sync Point B: cue {} → playhead {}",
                        cue.start.format_hms_ms(),
                        sess.playhead.format_hms_ms()
                    ));
                }
                if let Some(msg) = status {
                    self.set_status(msg);
                }
                Task::none()
            }
            SubtitleAction::ApplyPointSync => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut applied = false;
                let mut attempted = false;
                if let (Some((orig_a, tgt_a)), Some((orig_b, tgt_b))) =
                    (self.sync_point_a, self.sync_point_b)
                    && let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    attempted = true;
                    if sub.point_sync(orig_a, tgt_a, orig_b, tgt_b) {
                        sess.record_undo(UndoDomain::Subtitles);
                        sess.refresh_subtitle_metadata(search_open, &search_query);
                        sess.refresh_subtitle_issues();
                        sess.refresh_live_captions(caption_style);
                        applied = true;
                    }
                }
                if applied {
                    self.sync_point_a = None;
                    self.sync_point_b = None;
                    self.set_status("Applied 2-point linear subtitle sync (Ctrl+Z to undo)");
                    return self.schedule_autosave();
                } else if attempted {
                    self.set_status(
                        "2-Point Sync requires Point B to be strictly later than Point A",
                    );
                }
                Task::none()
            }
            SubtitleAction::ClearSyncPoints => {
                self.sync_point_a = None;
                self.sync_point_b = None;
                Task::none()
            }
            SubtitleAction::ShiftAll(delta_us) => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut shifted = false;
                if delta_us != 0
                    && let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                    && !sub.is_empty()
                {
                    sub.shift_all(delta_us);
                    sess.record_undo(UndoDomain::Subtitles);
                    sess.refresh_subtitle_metadata(search_open, &search_query);
                    sess.refresh_subtitle_issues();
                    sess.refresh_live_captions(caption_style);
                    shifted = true;
                }
                if shifted {
                    return self.schedule_autosave();
                }
                Task::none()
            }
            SubtitleAction::FixOverlaps => {
                let search_open = self.subtitle_search_open;
                let search_query = self.subtitle_search_query.clone();
                let caption_style = self.caption_style;
                let mut fixed = 0usize;
                let mut ran = false;
                if let Some(ref mut sess) = self.session
                    && let Some(ref mut sub) = sess.subtitles
                {
                    ran = true;
                    fixed = sub.fix_overlaps();
                    if fixed > 0 {
                        sess.record_undo(UndoDomain::Subtitles);
                        sess.refresh_subtitle_metadata(search_open, &search_query);
                        sess.refresh_subtitle_issues();
                        sess.refresh_live_captions(caption_style);
                    }
                }
                if fixed > 0 {
                    self.set_status(format!("Fixed {fixed} overlapping subtitle cue(s)"));
                    return self.schedule_autosave();
                } else if ran {
                    self.set_status("No overlapping subtitle cues found");
                }
                Task::none()
            }
            SubtitleAction::JumpToNextIssue => {
                let target = if let Some(ref mut sess) = self.session
                    && !sess.subtitle_issues.is_empty()
                {
                    // Collect unique issue cue IDs in chronological timeline order in O(M).
                    let mut seen: HashSet<u64> = HashSet::with_capacity(sess.subtitle_issues.len());
                    let issue_cue_ids: Vec<u64> = sess
                        .subtitle_issues
                        .iter()
                        .filter_map(|i| seen.insert(i.cue_id).then_some(i.cue_id))
                        .collect();
                    let cur_id = sess.subtitles.as_ref().and_then(|s| s.active_cue_id());
                    let next_cue_id = match cur_id
                        .and_then(|cid| issue_cue_ids.iter().position(|&id| id == cid))
                    {
                        Some(pos) => issue_cue_ids[(pos + 1) % issue_cue_ids.len()],
                        None => issue_cue_ids[0],
                    };
                    let detail = sess
                        .subtitle_issues
                        .iter()
                        .find(|i| i.cue_id == next_cue_id)
                        .map(|i| subtitle_panel::format_issue_summary(&i.kind));

                    if let Some(ref mut sub) = sess.subtitles {
                        sub.set_active_cue(Some(next_cue_id));
                        let start = sub
                            .cues()
                            .iter()
                            .find(|c| c.id == next_cue_id)
                            .map(|c| c.start);
                        sess.invalidate_timeline_cache();
                        start.map(|t| (t, detail))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((t, detail)) = target {
                    self.clear_inline_editors();
                    self.seek_to(t);
                    if let Some(msg) = detail {
                        self.set_status(format!("Subtitle issue: {msg}"));
                    }
                }
                Task::none()
            }
            SubtitleAction::ToggleWhisperPanel => {
                self.whisper_expanded = !self.whisper_expanded;
                if !self.whisper_expanded {
                    if matches!(self.model_download_phase, ModelDownloadPhase::Error(_)) {
                        self.model_download_phase = ModelDownloadPhase::Idle;
                    }
                    if matches!(self.transcribe_phase, TranscribePhase::Error(_)) {
                        self.transcribe_phase = TranscribePhase::Idle;
                    }
                }
                Task::none()
            }
            SubtitleAction::SetWhisperPreset(preset) => {
                self.whisper_preset = preset;
                self.whisper_model_path = find_model_in_cache(&self.local_whisper_models, preset);
                if !matches!(
                    self.model_download_phase,
                    ModelDownloadPhase::Downloading(_)
                ) {
                    self.model_download_phase = ModelDownloadPhase::Idle;
                }
                Task::none()
            }
            SubtitleAction::CycleWhisperLanguage => {
                let idx = WHISPER_LANGUAGES
                    .iter()
                    .position(|&l| l == self.whisper_language)
                    .unwrap_or(0);
                self.whisper_language =
                    WHISPER_LANGUAGES[(idx + 1) % WHISPER_LANGUAGES.len()].to_string();
                self.schedule_prefs_save()
            }
            SubtitleAction::ToggleWhisperGpu => {
                self.whisper_use_gpu = !self.whisper_use_gpu;
                self.schedule_prefs_save()
            }
            SubtitleAction::PickWhisperModelFile => {
                if self.file_dialog_open || self.export_dialog_open {
                    return Task::none();
                }
                self.file_dialog_open = true;
                Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Select Local Whisper GGML Model (.bin)")
                            .add_filter("GGML Whisper Model", &["bin"])
                            .pick_file()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    Message::WhisperModelPicked,
                )
            }
            SubtitleAction::DownloadWhisperModel => {
                if matches!(
                    self.model_download_phase,
                    ModelDownloadPhase::Downloading(_)
                ) {
                    return Task::none();
                }
                self.model_download_job_id = self.model_download_job_id.saturating_add(1);
                let job_id = self.model_download_job_id;
                if let Some(tx) = self.model_download_cancel_tx.take() {
                    let _ = tx.send(true);
                }
                let preset = self.whisper_preset;
                let (prog_tx, prog_rx) = mpsc::unbounded_channel();
                let (cancel_tx, cancel_rx) = watch::channel(false);
                self.model_download_progress_rx = Some(prog_rx);
                self.model_download_cancel_tx = Some(cancel_tx);
                self.model_download_kind = Some(WhisperDownloadKind::Model(preset));
                self.model_download_phase =
                    ModelDownloadPhase::Downloading(ModelDownloadProgress {
                        downloaded_bytes: 0,
                        total_bytes: Some(preset.expected_size_bytes()),
                        fraction: 0.0,
                        status: format!("Starting download of {}…", preset.filename()),
                    });
                Task::perform(
                    async move {
                        download_whisper_preset(preset, prog_tx, cancel_rx)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |res| Message::WhisperModelDownloadFinished(job_id, preset, res),
                )
            }
            SubtitleAction::InstallWhisperCli => {
                if matches!(
                    self.model_download_phase,
                    ModelDownloadPhase::Downloading(_)
                ) {
                    return Task::none();
                }
                self.model_download_job_id = self.model_download_job_id.saturating_add(1);
                let job_id = self.model_download_job_id;
                if let Some(tx) = self.model_download_cancel_tx.take() {
                    let _ = tx.send(true);
                }
                let (prog_tx, prog_rx) = mpsc::unbounded_channel();
                let (cancel_tx, cancel_rx) = watch::channel(false);
                self.model_download_progress_rx = Some(prog_rx);
                self.model_download_cancel_tx = Some(cancel_tx);
                self.model_download_kind = Some(WhisperDownloadKind::Cli);
                self.model_download_phase =
                    ModelDownloadPhase::Downloading(ModelDownloadProgress {
                        downloaded_bytes: 0,
                        total_bytes: None,
                        fraction: 0.0,
                        status: "Installing whisper-cli engine…".into(),
                    });
                Task::perform(
                    async move {
                        install_whisper_cli(prog_tx, cancel_rx)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |res| Message::WhisperCliInstallFinished(job_id, res),
                )
            }
            SubtitleAction::CancelWhisperDownload => {
                self.model_download_job_id = self.model_download_job_id.saturating_add(1);
                if let Some(tx) = self.model_download_cancel_tx.take() {
                    let _ = tx.send(true);
                }
                self.model_download_progress_rx = None;
                self.model_download_phase = ModelDownloadPhase::Idle;
                let msg = match self.model_download_kind.take() {
                    Some(WhisperDownloadKind::Cli) => "whisper-cli install cancelled",
                    _ => "Whisper model download cancelled",
                };
                self.set_status(msg);
                Task::none()
            }
            SubtitleAction::StartTranscribe => {
                let (Some(tools), Some(sess), Some(model_path)) = (
                    self.tools.clone(),
                    self.session.as_ref(),
                    self.whisper_model_path.clone(),
                ) else {
                    return Task::none();
                };
                let Some(aud_idx) = sess
                    .active_audio_stream
                    .or_else(|| sess.info.primary_audio_track().map(|a| a.index))
                else {
                    self.whisper_expanded = true;
                    self.transcribe_phase =
                        TranscribePhase::Error("Media file has no audio stream.".into());
                    return Task::none();
                };
                self.transcribe_job_id = self.transcribe_job_id.saturating_add(1);
                let job_id = self.transcribe_job_id;
                if let Some(tx) = self.transcribe_cancel_tx.take() {
                    let _ = tx.send(true);
                }
                let (prog_tx, prog_rx) = mpsc::unbounded_channel();
                let (cancel_tx, cancel_rx) = watch::channel(false);
                self.transcribe_progress_rx = Some(prog_rx);
                self.transcribe_cancel_tx = Some(cancel_tx);
                self.transcribe_phase = TranscribePhase::Running(TranscribeProgress {
                    fraction: 0.0,
                    status: "Starting offline Whisper transcription...".into(),
                });

                let req = TranscribeRequest {
                    input: sess.info.path.clone(),
                    audio_stream_idx: aud_idx,
                    model_path,
                    language: self.whisper_language.clone(),
                    use_gpu: self.whisper_use_gpu,
                    whisper_cli_override: None,
                };
                Task::perform(
                    async move {
                        run_whisper_transcription(&tools, req, prog_tx, cancel_rx)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |res| Message::TranscribeFinished(job_id, res),
                )
            }
            SubtitleAction::CancelTranscribe => {
                self.transcribe_job_id = self.transcribe_job_id.saturating_add(1);
                if let Some(tx) = self.transcribe_cancel_tx.take() {
                    let _ = tx.send(true);
                }
                self.transcribe_progress_rx = None;
                self.transcribe_phase = TranscribePhase::Idle;
                self.set_status("Transcription cancelled");
                Task::none()
            }
        }
    }

    fn is_typing_in_input(&self) -> bool {
        self.renaming_segment.is_some()
            || self.renaming_stream.is_some()
            || self.editing_cue.is_some()
            || self.editing_translation.is_some()
            || (self.sidebar_tab == SidebarTab::Subtitles
                && self.subtitle_search_open
                && self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.subtitles.as_ref().is_some_and(|t| !t.is_empty())))
    }

    fn handle_shortcut(&mut self, key: Key, modifiers: Modifiers) -> Task<Message> {
        if modifiers.alt() {
            return Task::none();
        }
        if self.open_menu.is_some() {
            if key == Key::Named(Named::Escape) {
                self.open_menu = None;
                return Task::none();
            }
            self.open_menu = None;
        }
        if self.shortcuts_open {
            if key == Key::Named(Named::Escape) || key == Key::Named(Named::F1) {
                self.shortcuts_open = false;
            }
            return Task::none();
        }
        if self.export_open {
            if key == Key::Named(Named::Escape) {
                return self.update(Message::ExportModal(ExportModalAction::Close));
            }
            return Task::none();
        }
        if self.join_open {
            if key == Key::Named(Named::Escape) {
                return self.update(Message::JoinModal(JoinModalAction::Close));
            }
            return Task::none();
        }
        if self.batch_open {
            if key == Key::Named(Named::Escape) {
                return self.update(Message::BatchModal(BatchModalAction::Close));
            }
            return Task::none();
        }
        if key == Key::Named(Named::F1) {
            return self.update(Message::OpenShortcutsModal);
        }

        // Never hijack typing inside inline text fields!
        if self.is_typing_in_input() {
            if key == Key::Named(Named::Escape) {
                if self.renaming_stream.is_some() {
                    return self.update(Message::Stream(StreamAction::CancelRenameTrack));
                }
                if self.editing_translation.is_some() {
                    return self.update(Message::Subtitle(SubtitleAction::CancelTranslationEdit));
                }
                if self.editing_cue.is_some() {
                    return self.update(Message::Subtitle(SubtitleAction::CancelCueEdit));
                }
                if self.subtitle_search_open {
                    return self.update(Message::Subtitle(SubtitleAction::ToggleSearchBar));
                }
                return self.update(Message::Segment(SegmentAction::CancelRename));
            }
            return Task::none();
        }

        let ctrl = modifiers.command() || modifiers.control();
        match key {
            Key::Named(Named::Space) => self.update(Message::TogglePlayPause),
            Key::Named(Named::Home) => self.update(Message::Seek(TimestampUs::ZERO)),
            Key::Named(Named::End) => {
                if let Some(dur) = self.session.as_ref().map(|s| s.info.duration) {
                    self.update(Message::Seek(dur))
                } else {
                    Task::none()
                }
            }
            Key::Named(Named::ArrowLeft) => {
                if modifiers.shift() {
                    self.update(Message::StepKeyframe(-1))
                } else {
                    self.update(Message::StepFrames(-1))
                }
            }
            Key::Named(Named::ArrowRight) => {
                if modifiers.shift() {
                    self.update(Message::StepKeyframe(1))
                } else {
                    self.update(Message::StepFrames(1))
                }
            }
            Key::Named(Named::Tab) => {
                let target = if let Some(ref mut sess) = self.session {
                    let delta = if modifiers.shift() { -1 } else { 1 };
                    let start = sess.cut_list.step_active_segment(delta);
                    if start.is_some() {
                        sess.invalidate_timeline_cache();
                    }
                    start
                } else {
                    None
                };
                if let Some(t) = target {
                    self.seek_to(t);
                    self.ensure_time_visible(t);
                }
                Task::none()
            }
            Key::Named(Named::Delete | Named::Backspace) => {
                if let Some(aid) = self
                    .session
                    .as_ref()
                    .and_then(|s| s.cut_list.active_segment_id())
                {
                    if modifiers.shift() {
                        self.update(Message::Segment(SegmentAction::Delete(aid)))
                    } else {
                        self.update(Message::Segment(SegmentAction::Toggle(aid)))
                    }
                } else {
                    Task::none()
                }
            }
            Key::Character(ref c) => match c.to_ascii_lowercase().as_str() {
                "o" if ctrl && modifiers.shift() => self.update(Message::LoadProjectDialog),
                "o" if ctrl => self.update(Message::OpenFileDialog),
                "s" if ctrl && modifiers.shift() => self.update(Message::SaveSnapshotDialog),
                "s" if ctrl => self.update(Message::SaveProjectDialog),
                "e" if ctrl => self.update(Message::OpenExportModal),
                "f" if ctrl => {
                    if let Some(ref mut sess) = self.session
                        && sess.subtitles.as_ref().is_some_and(|t| !t.is_empty())
                    {
                        self.sidebar_tab = SidebarTab::Subtitles;
                        self.subtitle_search_open = true;
                        sess.refresh_subtitle_search_matches(true, &self.subtitle_search_query);
                        sess.subtitle_scroll_y = 0.0;
                    }
                    Task::none()
                }
                "z" if ctrl && modifiers.shift() => self.update(Message::Redo),
                "z" if ctrl => self.update(Message::Undo),
                "y" if ctrl => self.update(Message::Redo),
                "i" if !ctrl => self.update(Message::SetInAtPlayhead),
                "o" if !ctrl => self.update(Message::SetOutAtPlayhead),
                "s" if !ctrl => self.update(Message::Segment(SegmentAction::SplitAtPlayhead)),
                "m" if !ctrl => self.update(Message::CycleCutMode),
                "p" if !ctrl => self.update(Message::TogglePreviewCutsOnly),
                "j" if !ctrl => self.update(Message::ShuttleReverse),
                "k" if !ctrl => self.update(Message::TogglePlayPause),
                "l" if !ctrl => self.update(Message::ShuttleForward),
                "g" if !ctrl => {
                    if self.session.as_ref().is_some_and(|s| s.decoder.is_some()) {
                        self.update(Message::ToggleVerticalGuide)
                    } else {
                        Task::none()
                    }
                }
                "1" if !ctrl => self.update(Message::SelectSidebarTab(SidebarTab::Segments)),
                "2" if !ctrl => self.update(Message::SelectSidebarTab(SidebarTab::Subtitles)),
                "3" if !ctrl => self.update(Message::SelectSidebarTab(SidebarTab::Streams)),
                "=" | "+" => self.update(Message::ZoomBy(0.75)),
                "-" => self.update(Message::ZoomBy(1.33)),
                "0" => self.update(Message::ZoomFit),
                _ => Task::none(),
            },
            _ => Task::none(),
        }
    }

    fn clear_inline_editors(&mut self) {
        self.renaming_segment = None;
        self.renaming_stream = None;
        self.editing_cue = None;
        self.editing_translation = None;
    }

    fn clear_subtitle_search(&mut self) {
        self.subtitle_search_open = false;
        self.subtitle_search_query.clear();
        self.subtitle_replace_query.clear();
        if let Some(ref mut sess) = self.session {
            sess.subtitle_search_matches = None;
            sess.subtitle_scroll_y = 0.0;
        }
    }

    fn cancel_session_jobs(&mut self) {
        if let Some(tx) = self.export_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.export_job_id = self.export_job_id.saturating_add(1);
        self.export_progress_rx = None;
        self.export_phase = ExportPhase::Ready;

        if let Some(tx) = self.transcribe_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.transcribe_job_id = self.transcribe_job_id.saturating_add(1);
        self.transcribe_progress_rx = None;
        self.transcribe_phase = TranscribePhase::Idle;

        if let Some(tx) = self.extract_sub_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.extract_sub_job_id = self.extract_sub_job_id.saturating_add(1);

        if let Some(tx) = self.detect_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.detect_job_id = self.detect_job_id.saturating_add(1);
        self.detect_busy = false;

        if let Some(tx) = self.demux_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.demux_job_id = self.demux_job_id.saturating_add(1);
        self.demux_busy = false;
    }

    fn cancel_all_jobs(&mut self) {
        self.cancel_session_jobs();
        if let Some(tx) = self.join_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.join_job_id = self.join_job_id.saturating_add(1);
        self.join_progress_rx = None;

        if let Some(tx) = self.batch_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.batch_job_id = self.batch_job_id.saturating_add(1);
        self.batch_progress_rx = None;

        if let Some(tx) = self.model_download_cancel_tx.take() {
            let _ = tx.send(true);
        }
        self.model_download_job_id = self.model_download_job_id.saturating_add(1);
        self.model_download_progress_rx = None;
        self.model_download_kind = None;
    }

    fn reset_session_scoped_state(&mut self, has_video: bool) {
        self.clear_inline_editors();
        self.clear_subtitle_search();
        self.bilingual_mode = false;
        self.sync_panel_open = false;
        self.sync_point_a = None;
        self.sync_point_b = None;
        self.shorts_crop_x = 0.5;
        self.video_effects.clear();
        self.audio_options = AudioProcessingOptions::default();
        self.transcode_options = TranscodeOptions::default();
        self.export_preset = ExportPreset::LosslessCopy;
        self.watermark = None;
        self.export_metadata = ContainerMetadata::default();
        self.export_write_chapters = true;
        self.export_speed_factor = 1.0;
        self.export_reverse = false;
        self.export_embed_cover = false;
        self.subtitle_export = SubtitleExportMode::None;
        self.export_open = false;
        self.ffmpeg_cmd_open = false;
        self.last_segment_click = None;
        if !has_video || self.overlay_mode != ViewportOverlayMode::Off {
            self.overlay_mode = ViewportOverlayMode::Off;
            self.show_vertical_guide = false;
        }
    }

    fn has_blocking_modal_job_except_export(&self) -> bool {
        matches!(
            self.join_phase,
            ExportPhase::Running(_) | ExportPhase::Cancelling
        ) || matches!(
            self.batch_phase,
            BatchPhase::Running(_) | BatchPhase::Cancelling
        )
    }

    fn has_blocking_modal_job_except_join(&self) -> bool {
        matches!(
            self.export_phase,
            ExportPhase::Running(_) | ExportPhase::Cancelling
        ) || matches!(
            self.batch_phase,
            BatchPhase::Running(_) | BatchPhase::Cancelling
        )
    }

    fn has_blocking_modal_job_except_batch(&self) -> bool {
        matches!(
            self.export_phase,
            ExportPhase::Running(_) | ExportPhase::Cancelling
        ) || matches!(
            self.join_phase,
            ExportPhase::Running(_) | ExportPhase::Cancelling
        )
    }

    fn play_from_current_playhead(&mut self) {
        let Some(ref sess) = self.session else {
            return;
        };
        let duration = sess.info.duration;
        let mut start = if sess.playhead >= duration && duration > TimestampUs::ZERO {
            TimestampUs::ZERO
        } else {
            sess.playhead
        };
        if self.preview_cuts_only {
            match sess.cut_list.preview_kept_target(start) {
                PreviewCutsAction::KeepPlaying => {}
                PreviewCutsAction::JumpTo(t) => start = t,
                PreviewCutsAction::StopAtEnd(_) => {
                    if let Some(first) = sess.cut_list.first_kept_start() {
                        start = first;
                    } else {
                        self.set_status("No kept clips enabled to preview.");
                        return;
                    }
                }
            }
        }
        self.start_playback_from(start);
    }

    fn pause_playback(&mut self) {
        let caption_style = self.caption_style;
        if let Some(ref mut sess) = self.session
            && sess.playing
        {
            sess.playhead = sess.audio.pause();
            if let Some(ref dec) = sess.decoder {
                dec.pause();
            }
            sess.playing = false;
            sess.awaiting_scrub_frame = false;
            sess.refresh_live_captions(caption_style);
        }
    }

    fn start_playback_from(&mut self, start: TimestampUs) {
        let Some(tools) = self.tools.clone() else {
            return;
        };
        let caption_style = self.caption_style;
        if let Some(ref mut sess) = self.session {
            let clamped = start.clamp(TimestampUs::ZERO, sess.info.duration.max(TimestampUs::ZERO));
            sess.clock.set_rate(self.playback_rate);
            sess.audio.set_volume(self.volume);
            sess.audio.set_muted(self.muted);
            let has_video = sess.decoder.is_some();
            let aud_idx = sess
                .active_audio_stream
                .or_else(|| sess.info.primary_audio_track().map(|a| a.index));
            let has_audio = aud_idx.is_some() && sess.audio.has_output_stream();
            let epoch = sess.clock.arm_playback(clamped, has_video, has_audio);
            sess.audio
                .play_from_epoch(tools, sess.info.path.clone(), aud_idx, clamped, epoch);
            if let Some(ref dec) = sess.decoder {
                dec.start_playback_epoch(clamped, epoch);
            }
            sess.playhead = clamped;
            sess.playing = true;
            sess.awaiting_scrub_frame = false;
            sess.refresh_live_captions(caption_style);
        }
    }

    fn switch_preview_audio_stream(&mut self, idx: usize) {
        let is_valid_audio = self.session.as_ref().is_some_and(|s| {
            s.info
                .tracks
                .iter()
                .any(|t| t.index == idx && t.kind == TrackKind::Audio)
        });
        if !is_valid_audio {
            return;
        }
        let already_active = self
            .session
            .as_ref()
            .is_some_and(|s| s.active_audio_stream == Some(idx));
        if already_active {
            return;
        }
        let was_playing = self.session.as_ref().is_some_and(|s| s.playing);
        if was_playing {
            self.pause_playback();
        }
        if let Some(ref mut sess) = self.session {
            sess.active_audio_stream = Some(idx);
            if let Some(tx) = sess.waveform_cancel.take() {
                let _ = tx.send(true);
            }
            sess.latest_waveform = None;
            if let Some(tools) = self.tools.clone() {
                let (cancel_tx, cancel_rx) = watch::channel(false);
                let rx = spawn_waveform_extraction(
                    tools,
                    sess.info.path.clone(),
                    idx,
                    sess.info.duration,
                    cancel_rx,
                );
                sess.waveform_rx = Some(rx);
                sess.waveform_cancel = Some(cancel_tx);
            }
            sess.invalidate_timeline_cache();
        }
        if was_playing && let Some(pos) = self.session.as_ref().map(|s| s.playhead) {
            self.start_playback_from(pos);
        }
        self.set_status(format!(
            "Monitoring audio stream #{idx} (waveform & loudness updated)"
        ));
    }

    fn apply_playback_rate(&mut self, rate: f64) {
        if !rate.is_finite() {
            return;
        }
        let clamped = rate.clamp(0.25, 4.0);
        self.playback_rate = clamped;
        let was_playing = self.session.as_ref().is_some_and(|s| s.playing);
        if was_playing {
            self.pause_playback();
            if let Some(pos) = self.session.as_ref().map(|s| s.playhead) {
                self.start_playback_from(pos);
            }
        } else if let Some(ref sess) = self.session {
            sess.clock.set_rate(clamped);
        }
    }

    fn seek_to(&mut self, target: TimestampUs) {
        let caption_style = self.caption_style;
        if let Some(ref mut sess) = self.session {
            let clamped =
                target.clamp(TimestampUs::ZERO, sess.info.duration.max(TimestampUs::ZERO));
            if sess.playing {
                sess.audio.pause();
                sess.playing = false;
            }
            sess.playhead = clamped;
            sess.clock.seek(clamped);
            if let Some(ref dec) = sess.decoder {
                dec.request_scrub_frame(clamped);
                sess.awaiting_scrub_frame = true;
            }
            sess.refresh_live_captions(caption_style);
        }
    }

    fn zoom_around(&mut self, factor: f64, anchor: TimestampUs) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        if let Some(ref mut sess) = self.session {
            let total = sess.info.duration.0.max(1);
            let cur_span = (sess.view_end.0 - sess.view_start.0).max(1) as f64;
            let min_span = MIN_TIMELINE_VIEW_US.min(total) as f64;
            let new_span = (cur_span * factor).clamp(min_span, total as f64);
            let anchor_frac = ((anchor.0 - sess.view_start.0) as f64 / cur_span).clamp(0.0, 1.0);
            let mut new_start = (anchor.0 as f64 - anchor_frac * new_span).round() as i64;
            let mut new_end = new_start + new_span.round() as i64;
            if new_start < 0 {
                new_end = (new_end - new_start).min(total);
                new_start = 0;
            }
            if new_end > total {
                new_start = (new_start - (new_end - total)).max(0);
                new_end = total;
            }
            sess.view_start = TimestampUs(new_start);
            sess.view_end = TimestampUs(new_end.max(new_start + 1));
            sess.invalidate_timeline_cache();
        }
    }

    fn pan_by(&mut self, delta_us: i64) {
        if let Some(ref mut sess) = self.session {
            let total = sess.info.duration.0.max(1);
            let span = sess.view_end.0 - sess.view_start.0;
            let new_start =
                (sess.view_start.0.saturating_add(delta_us)).clamp(0, (total - span).max(0));
            sess.view_start = TimestampUs(new_start);
            sess.view_end = TimestampUs((new_start + span).min(total));
            sess.invalidate_timeline_cache();
        }
    }

    fn ensure_time_visible(&mut self, t: TimestampUs) {
        if let Some(ref mut sess) = self.session {
            let total = sess.info.duration.0.max(1);
            let span = (sess.view_end.0 - sess.view_start.0).clamp(1, total);
            if span >= total || (t >= sess.view_start && t <= sess.view_end) {
                return;
            }
            let half = span / 2;
            let new_start = t.0.saturating_sub(half).clamp(0, (total - span).max(0));
            sess.view_start = TimestampUs(new_start);
            sess.view_end = TimestampUs((new_start + span).min(total));
            sess.invalidate_timeline_cache();
        }
    }

    fn focus_segment_duration(&mut self, id: u64) {
        let seg_range = if let Some(ref mut sess) = self.session
            && sess.cut_list.set_active_segment(id).is_ok()
        {
            sess.cut_list
                .segments()
                .iter()
                .find(|s| s.id == id)
                .map(|s| (s.start, s.end, sess.playhead, sess.playing))
        } else {
            None
        };
        let Some((seg_start, seg_end, cur_playhead, was_playing)) = seg_range else {
            return;
        };

        // Jump playhead to the clip start; if Tap 1 of a sidebar double-tap already kicked off
        // a paused seek to this exact timestamp, keep that scrub decode running uninterrupted.
        if was_playing || cur_playhead != seg_start {
            self.seek_to(seg_start);
        }

        if let Some(ref mut sess) = self.session {
            let total = sess.info.duration.0.max(1);
            let seg_len = (seg_end.0 - seg_start.0).max(1);
            let min_span = MIN_TIMELINE_VIEW_US.min(total);
            let pad = ((seg_len as f64) * 0.06).round() as i64;
            let desired_span =
                (seg_len.saturating_add(pad.saturating_mul(2))).clamp(min_span, total);
            let center = seg_start.0.saturating_add(seg_len / 2);
            let new_start = center
                .saturating_sub(desired_span / 2)
                .clamp(0, (total - desired_span).max(0));
            let new_end = (new_start.saturating_add(desired_span)).min(total);
            sess.view_start = TimestampUs(new_start);
            sess.view_end = TimestampUs(new_end.max(new_start + 1));
            sess.invalidate_timeline_cache();
        }
    }

    fn build_prefs(&self) -> AppPreferences {
        AppPreferences {
            volume: self.volume,
            muted: self.muted,
            cut_mode: self.cut_mode,
            preview_cuts_only: self.preview_cuts_only,
            hw_decode: self.hw_accel == HwAccelMode::Auto,
            hw_encode: self.hw_encode,
            show_timeline_thumbnails: self.show_timeline_thumbnails,
            export_container: self.export_container.clone(),
            caption_style: self.caption_style,
            whisper_language: self.whisper_language.clone(),
            whisper_use_gpu: self.whisper_use_gpu,
            filename_template: self.filename_template.clone(),
            recent_files: self.recent_files.clone(),
        }
    }

    fn write_prefs_sync(&self) {
        if cfg!(test) {
            return;
        }
        let _ = self.build_prefs().save_default();
    }

    fn schedule_prefs_save(&mut self) -> Task<Message> {
        if cfg!(test) {
            return Task::none();
        }
        self.prefs_dirty = true;
        self.prefs_gen = self.prefs_gen.saturating_add(1);
        let rev = self.prefs_gen;
        Task::perform(
            async move {
                tokio::time::sleep(PREFS_DEBOUNCE).await;
                rev
            },
            Message::FlushPrefs,
        )
    }

    fn spawn_prefs_save_task(&self) -> Task<Message> {
        if cfg!(test) {
            return Task::none();
        }
        let prefs = self.build_prefs();
        Task::perform(
            async move {
                let _ = tokio::task::spawn_blocking(move || prefs.save_default()).await;
            },
            |()| Message::Noop,
        )
    }

    fn record_recent_file(&mut self, path: PathBuf) -> Task<Message> {
        if path.as_os_str().is_empty() {
            return Task::none();
        }
        self.recent_files.retain(|existing| {
            #[cfg(windows)]
            {
                !existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
            }
            #[cfg(not(windows))]
            {
                existing != &path
            }
        });
        self.recent_files.insert(0, path);
        self.recent_files.truncate(MAX_RECENT_FILES);
        self.schedule_prefs_save()
    }

    fn build_project_snapshot(&self) -> Option<ProjectFile> {
        let sess = self.session.as_ref()?;
        Some(ProjectFile {
            version: ProjectFile::CURRENT_VERSION,
            media_path: sess.info.path.clone(),
            snap_mode: self.effective_snap_mode(),
            cut_mode: self.cut_mode,
            export_container: Some(self.export_container.clone()),
            selected_streams: sess.selected_streams.iter().copied().collect(),
            cut_list: sess.cut_list.clone(),
            subtitles: sess
                .subtitles
                .as_ref()
                .map(SubtitleTrack::clone_without_history),
            metadata: self.export_metadata.clone(),
            chapters: sess.chapters.clone(),
            external_tracks: sess.external_tracks.clone(),
            stream_overrides: sess.stream_overrides.clone(),
        })
    }

    fn write_autosave_sync(&self) {
        if cfg!(test) {
            return;
        }
        let Some(project) = self.build_project_snapshot() else {
            return;
        };
        write_project_atomic(&default_autosave_path(), &project);
    }

    fn schedule_autosave(&mut self) -> Task<Message> {
        if cfg!(test) || self.session.is_none() {
            return Task::none();
        }
        self.autosave_dirty = true;
        self.autosave_gen = self.autosave_gen.saturating_add(1);
        let rev = self.autosave_gen;
        Task::perform(
            async move {
                tokio::time::sleep(AUTOSAVE_DEBOUNCE).await;
                rev
            },
            Message::FlushAutosave,
        )
    }

    fn spawn_autosave_task(&self) -> Task<Message> {
        if cfg!(test) {
            return Task::none();
        }
        let Some(project) = self.build_project_snapshot() else {
            return Task::none();
        };
        Task::perform(
            async move {
                let _ = tokio::task::spawn_blocking(move || {
                    write_project_atomic(&default_autosave_path(), &project);
                })
                .await;
            },
            |()| Message::Noop,
        )
    }

    fn clear_autosave_file(&mut self) {
        self.recoverable_autosave = None;
        self.autosave_dirty = false;
        self.autosave_gen = self.autosave_gen.saturating_add(1);
        if cfg!(test) {
            return;
        }
        let _ = std::fs::remove_file(default_autosave_path());
    }

    fn refresh_ffmpeg_cmd_preview_if_open(&mut self) {
        if !self.export_open || !self.ffmpeg_cmd_open {
            return;
        }
        let Some(ref mut sess) = self.session else {
            return;
        };
        let has_subtitles = sess.subtitles.as_ref().is_some_and(|t| !t.is_empty());
        let source_stem = sess
            .info
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("clip");
        let ext = self
            .export_preset
            .fixed_extension()
            .unwrap_or(self.export_container.as_str());
        let preview_out = sess
            .info
            .path
            .with_file_name(format!("{source_stem}_snipmux.{ext}"));
        let preview_smart = (self.cut_mode == CutMode::SmartCut)
            .then(|| sess.cut_list.smart_cut_plans(&sess.info.keyframes));
        // `build_ffmpeg_command_preview` only inspects whether subtitles are non-empty,
        // so pass a 1-cue placeholder instead of cloning thousands of cues or undo history.
        let placeholder_sub = has_subtitles.then(|| {
            let mut t = SubtitleTrack::new(
                sess.subtitles
                    .as_ref()
                    .map_or(SubtitleFormat::Srt, |s| s.format),
            );
            let _ = t.add_cue(
                TimestampUs::ZERO,
                TimestampUs::from_millis(1_000),
                "preview",
            );
            t
        });
        let preview_req = ExportRequest {
            input: sess.info.path.clone(),
            output: preview_out,
            segments: sess.cached_effective_segments.clone(),
            smart_cut_plans: preview_smart,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&sess.info),
            selected_streams: sess.selected_streams.iter().copied().collect(),
            mode: self.export_mode,
            subtitles: placeholder_sub,
            subtitle_export: if has_subtitles {
                self.subtitle_export
            } else {
                SubtitleExportMode::None
            },
            caption_style: self.caption_style,
            export_preset: self.export_preset,
            metadata: self.export_metadata.clone(),
            chapters: if self.export_write_chapters {
                sess.chapters.clone()
            } else {
                Vec::new()
            },
            filename_template: self.filename_template.clone(),
            shorts_crop_x: self.shorts_crop_x,
            video_effects: self.video_effects.clone(),
            audio_options: self.audio_options.clone(),
            use_hw_encode: self.hw_encode,
            speed_factor: self.export_speed_factor,
            reverse: self.export_reverse,
            cover_frame_pts: self.export_embed_cover.then_some(sess.playhead),
            external_tracks: sess.external_tracks.clone(),
            stream_overrides: sess.stream_overrides.clone(),
            transcode: self.transcode_options.clone(),
            custom_caption_style: (self.caption_style == CaptionStylePreset::Custom)
                .then(|| self.custom_caption_style.clone()),
            watermark: self.watermark.clone(),
        };
        sess.cached_ffmpeg_cmd =
            build_ffmpeg_command_preview(&preview_req, self.detected_hw_encoders);
    }

    fn undo_redo_labels(&self) -> (Option<&'static str>, Option<&'static str>) {
        let Some(sess) = self.session.as_ref() else {
            return (None, None);
        };
        let undo_label = match sess.undo_history.back().copied() {
            Some(UndoDomain::CutList) => sess.cut_list.undo_label(),
            Some(UndoDomain::Subtitles) => sess.subtitles.as_ref().and_then(|s| s.undo_label()),
            Some(UndoDomain::Both) => sess
                .cut_list
                .undo_label()
                .or_else(|| sess.subtitles.as_ref().and_then(|s| s.undo_label())),
            None => {
                let is_sub_tab =
                    self.sidebar_tab == SidebarTab::Subtitles && sess.subtitles.is_some();
                if is_sub_tab {
                    sess.subtitles
                        .as_ref()
                        .and_then(|s| s.undo_label())
                        .or_else(|| sess.cut_list.undo_label())
                } else {
                    sess.cut_list
                        .undo_label()
                        .or_else(|| sess.subtitles.as_ref().and_then(|s| s.undo_label()))
                }
            }
        };
        let redo_label = match sess.redo_history.back().copied() {
            Some(UndoDomain::CutList) => sess.cut_list.redo_label(),
            Some(UndoDomain::Subtitles) => sess.subtitles.as_ref().and_then(|s| s.redo_label()),
            Some(UndoDomain::Both) => sess
                .cut_list
                .redo_label()
                .or_else(|| sess.subtitles.as_ref().and_then(|s| s.redo_label())),
            None => {
                let is_sub_tab =
                    self.sidebar_tab == SidebarTab::Subtitles && sess.subtitles.is_some();
                if is_sub_tab {
                    sess.subtitles
                        .as_ref()
                        .and_then(|s| s.redo_label())
                        .or_else(|| sess.cut_list.redo_label())
                } else {
                    sess.cut_list
                        .redo_label()
                        .or_else(|| sess.subtitles.as_ref().and_then(|s| s.redo_label()))
                }
            }
        };
        (undo_label, redo_label)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let top_menu = menu_bar::view_bar(
            self.open_menu,
            Message::MenuToggle,
            Message::MenuHover,
            Message::OpenShortcutsModal,
        );
        let top_bar = self.view_top_bar();
        let main_content: Element<'_, Message> = match &self.session {
            None => self.view_welcome_screen(),
            Some(sess) => self.view_workspace(sess),
        };
        let status_bar = self.view_status_bar();

        let base = container(
            column![
                top_menu,
                rule::horizontal(1).style(theme::hairline_rule),
                top_bar,
                rule::horizontal(1).style(theme::hairline_rule),
                main_content,
                rule::horizontal(1).style(theme::hairline_rule),
                status_bar,
            ]
            .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::app_shell);

        let mut layers: Vec<Element<'_, Message>> = vec![base.into()];

        if self.open_menu.is_some() {
            let (undo_label, redo_label) = self.undo_redo_labels();
            let menu_ctx = MenuContext {
                has_session: self.session.is_some(),
                has_video: self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.info.primary_video_track().is_some()),
                has_waveform: self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.latest_waveform.is_some()),
                chapter_count: self.session.as_ref().map_or(0, |s| s.chapters.len()),
                has_subtitles: self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.subtitles.as_ref().is_some_and(|t| !t.is_empty())),
                embedded_sub_stream: self.session.as_ref().and_then(|s| s.text_subtitle_stream()),
                subtitle_issue_count: self.session.as_ref().map_or(0, |s| s.subtitle_issues.len()),
                can_undo: undo_label.is_some(),
                can_redo: redo_label.is_some(),
                undo_label,
                redo_label,
                playing: self.session.as_ref().is_some_and(|s| s.playing),
                preview_cuts_only: self.preview_cuts_only,
                muted: self.muted,
                hw_accel_enabled: self.hw_accel == HwAccelMode::Auto,
                playback_rate: self.playback_rate,
                cut_mode: self.cut_mode,
                sidebar_tab: self.sidebar_tab,
                show_thumbnails: self.show_timeline_thumbnails,
                show_vertical_guide: self.show_vertical_guide,
                detect_busy: self.detect_busy,
                demux_busy: self.demux_busy,
                recent_files: &self.recent_files,
                open_menu: self.open_menu,
            };
            if let Some(dropdown) =
                menu_bar::view_dropdown_overlay(menu_ctx, Message::MenuExec, Message::MenuClose)
            {
                layers.push(dropdown);
            }
        }

        if self.shortcuts_open {
            layers.push(menu_bar::view_shortcuts_modal(Message::CloseShortcutsModal));
        }

        if self.join_open {
            layers.push(join_modal::view(
                &self.join_items,
                &self.join_compat,
                &self.join_container,
                self.join_reencode,
                self.join_probing_count,
                &self.join_phase,
                Message::JoinModal,
            ));
        }

        if self.batch_open {
            layers.push(batch_modal::view(
                &self.batch_files,
                &self.batch_operation,
                self.batch_normalize_lufs,
                self.batch_use_hw_encode,
                &self.batch_phase,
                Message::BatchModal,
            ));
        }

        if self.export_open
            && let Some(ref sess) = self.session
        {
            let eff = &sess.cached_effective_segments;
            let smart_edges = sess.cached_smart_edges;
            let has_subtitles = sess.subtitles.as_ref().is_some_and(|t| !t.is_empty());
            let kept_us: i64 = eff.iter().map(|s| s.effective_duration().0).sum();
            let estimated_bytes = estimate_export_bytes(
                (sess.info.file_size_bytes > 0).then_some(sess.info.file_size_bytes),
                sess.info.duration,
                TimestampUs(kept_us),
                self.export_preset,
            );
            let source_stem = sess
                .info
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("clip");
            let selected_audio_count = sess
                .info
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Audio && sess.selected_streams.contains(&t.index))
                .count();
            let ffmpeg_preview = self
                .ffmpeg_cmd_open
                .then_some(sess.cached_ffmpeg_cmd.as_str());

            let modal = export_modal::view(
                eff,
                self.cut_mode,
                smart_edges,
                sess.selected_streams.len() + sess.external_tracks.len(),
                selected_audio_count,
                sess.has_selected_video(),
                self.export_mode,
                self.export_preset,
                &self.export_container,
                source_stem,
                &self.filename_template,
                estimated_bytes,
                has_subtitles,
                self.subtitle_export,
                self.caption_style,
                &self.export_metadata,
                sess.chapters.len(),
                self.export_write_chapters,
                !self.video_effects.is_empty(),
                &self.audio_options,
                &self.transcode_options,
                self.hw_encode,
                self.detected_hw_badge.as_deref(),
                self.export_speed_factor,
                self.export_reverse,
                self.export_embed_cover,
                self.watermark.as_ref(),
                self.ffmpeg_cmd_open,
                ffmpeg_preview,
                &self.export_phase,
                Message::ExportModal,
            );
            layers.push(modal);
        }

        if layers.len() == 1 {
            layers.pop().expect("at least base layer")
        } else {
            stack(layers).into()
        }
    }

    fn view_status_bar(&self) -> Element<'_, Message> {
        const DEFAULT_STATUS: &str =
            "Ready — drop MP4, MKV, MOV, WebM, TS, .snipmux.json, or .srt/.vtt/.ass";
        let display_status: &str =
            if self.status_message.is_some() && !self.sanitized_status.is_empty() {
                &self.sanitized_status
            } else if let Some(ref raw) = self.status_message {
                raw.as_str()
            } else if let Some(ref err) = self.tool_error {
                err.as_str()
            } else {
                DEFAULT_STATUS
            };

        let status_dot = container(text(""))
            .width(Length::Fixed(6.0))
            .height(Length::Fixed(6.0))
            .style(theme::accent_rail(if self.tool_error.is_some() {
                theme::ACCENT_RAZOR
            } else if self.loading_path.is_some() {
                theme::ACCENT_AMBER
            } else if self.session.is_some() {
                theme::ACCENT_TEAL
            } else {
                theme::TEXT_MUTED
            }));

        let mut bar = row![
            status_dot,
            text(display_status)
                .size(11)
                .color(if self.tool_error.is_some() {
                    theme::ACCENT_RAZOR
                } else {
                    theme::TEXT_MUTED
                }),
            container(text("")).width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        if let Some(ref sess) = self.session {
            if let Some(stats) = sess
                .latest_waveform
                .as_ref()
                .map(|w| w.loudness_stats())
                .filter(|st| st.sample_count > 0 && !st.is_silent())
            {
                let meter_label = format!(
                    "{:.1} LUFS · {:.1} dB",
                    stats.integrated_lufs, stats.peak_dbfs
                );
                let mut meter_row = row![
                    text(meter_label)
                        .size(10.5)
                        .font(theme::FONT_MONO_MEDIUM)
                        .color(if stats.is_clipping() {
                            theme::ACCENT_AMBER
                        } else {
                            theme::TEXT_SECONDARY
                        }),
                ]
                .spacing(5)
                .align_y(Alignment::Center);
                if stats.is_clipping() {
                    meter_row = meter_row.push(
                        container(text("CLIP").size(8.5).font(theme::FONT_MONO_SEMIBOLD))
                            .padding([1, 4])
                            .style(theme::micro_badge(theme::ACCENT_AMBER)),
                    );
                }
                bar = bar.push(hint::tip_top(
                    meter_row,
                    "Audio Loudness Meter",
                    "Integrated LUFS and sample peak dBFS for the active audio track. Switch tracks in the Streams inspector.",
                    None,
                ));
                bar = bar.push(text("·").size(10.5).color(theme::BORDER_SUBTLE));
            }

            bar = bar.push(
                text(&sess.specs_summary)
                    .size(10.5)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_MUTED),
            );
        }

        container(bar)
            .padding([5, 14])
            .width(Length::Fill)
            .style(theme::status_footer)
            .into()
    }

    fn view_top_bar(&self) -> Element<'_, Message> {
        let brand = row![
            icons::icon(icons::BRAND_MARK, 18.0, theme::ACCENT_TEAL),
            text("SnipMux")
                .size(14)
                .font(theme::FONT_UI_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let open_btn = hint::tip_bottom(
            button(
                row![
                    icons::icon(icons::FOLDER_OPEN, 13.5, theme::TEXT_SECONDARY),
                    text("Open").size(12).font(theme::FONT_UI_MEDIUM),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([5, 9])
            .style(theme::ghost_button)
            .on_press(Message::OpenFileDialog),
            "Open Media File",
            "Open a video or audio file (MP4, MKV, MOV, WebM, TS, MP3, WAV, FLAC).",
            Some("Ctrl+O"),
        );

        let save_color = if self.session.is_some() {
            theme::TEXT_SECONDARY
        } else {
            theme::TEXT_DISABLED
        };
        let proj_save_btn = hint::tip_bottom(
            button(
                row![
                    icons::icon(icons::SAVE, 13.0, save_color),
                    text("Save").size(12).font(theme::FONT_UI_MEDIUM),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 9])
            .style(theme::ghost_button)
            .on_press_maybe(self.session.is_some().then_some(Message::SaveProjectDialog)),
            "Save Project",
            "Save your clips, cut mode, stream selection, and subtitles to a .snipmux.json file.",
            Some("Ctrl+S"),
        );

        let proj_load_btn = hint::tip_bottom(
            button(text("Load").size(12).font(theme::FONT_UI_MEDIUM))
                .padding([5, 8])
                .style(theme::ghost_button)
                .on_press(Message::LoadProjectDialog),
            "Load Project",
            "Restore a previously saved .snipmux.json editing session.",
            Some("Ctrl+Shift+O"),
        );

        // Direct 4-way segmented cut-mode control (one click to switch between Keyframe Snap & Smart Cut).
        let mode_options: &[(&str, CutMode, &str, &str)] = &[
            (
                "Prev KF",
                CutMode::KeyframeSnap(SnapMode::PreviousKeyframe),
                "Previous Keyframe Snap (Lossless)",
                "Instant zero-reencode cut snapped back to the previous IDR keyframe so playback starts cleanly.",
            ),
            (
                "Nearest",
                CutMode::KeyframeSnap(SnapMode::NearestKeyframe),
                "Nearest Keyframe Snap (Lossless)",
                "Instant zero-reencode cut snapped to the closest IDR keyframe to each clip start.",
            ),
            (
                "Exact",
                CutMode::KeyframeSnap(SnapMode::Exact),
                "Exact Stream Copy",
                "Cuts at the exact timestamp without re-encoding (may freeze briefly until the next keyframe).",
            ),
            (
                "Smart Cut",
                CutMode::SmartCut,
                "Smart Cut (Frame-Accurate)",
                "Re-encodes only the tiny leading partial GOP for exact cuts and stream-copies the rest losslessly.",
            ),
        ];
        let mut mode_row = row![].spacing(2).align_y(Alignment::Center);
        for &(label, mode, tip_title, tip_desc) in mode_options {
            let active = self.cut_mode == mode;
            mode_row = mode_row.push(hint::tip_bottom(
                button(text(label).size(11.5).font(if active {
                    theme::FONT_UI_SEMIBOLD
                } else {
                    theme::FONT_UI_MEDIUM
                }))
                .padding([4, 9])
                .style(move |t, s| {
                    if active && mode == CutMode::SmartCut {
                        theme::tonal_toggle(true)(t, s)
                    } else {
                        theme::segmented_item(active)(t, s)
                    }
                })
                .on_press(Message::SetCutMode(mode)),
                tip_title,
                tip_desc,
                Some("M"),
            ));
        }
        let mode_switcher = container(mode_row).padding(2).style(theme::segmented_track);

        let (undo_label, redo_label) = self.undo_redo_labels();
        let can_undo = undo_label.is_some();
        let can_redo = redo_label.is_some();

        let undo_btn = hint::tip_bottom(
            button(icons::icon(
                icons::UNDO,
                14.0,
                if can_undo {
                    theme::TEXT_SECONDARY
                } else {
                    theme::TEXT_DISABLED
                },
            ))
            .padding([6, 7])
            .style(theme::ghost_button)
            .on_press_maybe(can_undo.then_some(Message::Undo)),
            undo_label
                .map(|l| format!("Undo: {l}"))
                .unwrap_or_else(|| "Undo".to_string()),
            "Revert the last clip or subtitle edit.",
            Some("Ctrl+Z"),
        );

        let redo_btn = hint::tip_bottom(
            button(icons::icon(
                icons::REDO,
                14.0,
                if can_redo {
                    theme::TEXT_SECONDARY
                } else {
                    theme::TEXT_DISABLED
                },
            ))
            .padding([6, 7])
            .style(theme::ghost_button)
            .on_press_maybe(can_redo.then_some(Message::Redo)),
            redo_label
                .map(|l| format!("Redo: {l}"))
                .unwrap_or_else(|| "Redo".to_string()),
            "Re-apply the last undone edit.",
            Some("Ctrl+Y"),
        );

        let export_icon_color = if self.session.is_some() {
            theme::TEXT_ON_ACCENT
        } else {
            theme::TEXT_MUTED
        };
        let export_btn = hint::tip_bottom(
            button(
                row![
                    icons::icon(icons::EXPORT, 13.5, export_icon_color),
                    text("Export").size(12).font(theme::FONT_UI_SEMIBOLD),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([6, 14])
            .style(theme::primary_button)
            .on_press_maybe(self.session.is_some().then_some(Message::OpenExportModal)),
            "Export Media",
            "Export kept clips losslessly (or Smart Cut) with container, stream, and subtitle options.",
            Some("Ctrl+E"),
        );

        let vsep_a = container(rule::vertical(1).style(theme::inset_rule)).height(20);
        let vsep_b = container(rule::vertical(1).style(theme::inset_rule)).height(20);

        container(
            row![
                brand,
                vsep_a,
                row![open_btn, proj_save_btn, proj_load_btn]
                    .spacing(2)
                    .align_y(Alignment::Center),
                container(text("")).width(Length::Fill),
                mode_switcher,
                vsep_b,
                row![undo_btn, redo_btn]
                    .spacing(2)
                    .align_y(Alignment::Center),
                container(text("")).width(Length::Fill),
                export_btn,
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([7, 14])
        .width(Length::Fill)
        .style(theme::top_chrome)
        .into()
    }

    fn view_welcome_screen(&self) -> Element<'_, Message> {
        let mut drop_content = column![
            container(icons::icon(icons::FILM, 26.0, theme::ACCENT_TEAL))
                .padding(12)
                .style(theme::micro_badge(theme::ACCENT_TEAL)),
            column![
                text("Drop a media file to begin")
                    .size(16)
                    .font(theme::FONT_UI_SEMIBOLD)
                    .color(theme::TEXT_PRIMARY),
                text("Or open a video, audio track, .snipmux.json project, or .srt / .vtt / .ass subtitle file.")
                    .size(12.5)
                    .color(theme::TEXT_MUTED),
            ]
            .spacing(5)
            .align_x(Alignment::Center),
            row![
                button(
                    row![
                        icons::icon(icons::FOLDER_OPEN, 14.0, theme::TEXT_ON_ACCENT),
                        text("Open Media").size(13).font(theme::FONT_UI_SEMIBOLD),
                    ]
                    .spacing(7)
                    .align_y(Alignment::Center),
                )
                .padding([9, 20])
                .style(theme::primary_button)
                .on_press(Message::OpenFileDialog),
                button(text("Load Project").size(13).font(theme::FONT_UI_MEDIUM))
                    .padding([9, 18])
                    .style(theme::secondary_button)
                    .on_press(Message::LoadProjectDialog),
                button(text("Batch Join").size(13).font(theme::FONT_UI_MEDIUM))
                    .padding([9, 16])
                    .style(theme::secondary_button)
                    .on_press(Message::OpenJoinModal),
                button(text("Batch Queue").size(13).font(theme::FONT_UI_MEDIUM))
                    .padding([9, 16])
                    .style(theme::secondary_button)
                    .on_press(Message::OpenBatchModal),
            ]
            .spacing(10),
        ]
        .spacing(16)
        .align_x(Alignment::Center);

        if let Some(ref loading) = self.loading_path {
            drop_content = drop_content.push(
                text(format!("Indexing {}…", loading.display()))
                    .size(12)
                    .font(Font::MONOSPACE)
                    .color(theme::ACCENT_AMBER),
            );
        }

        if let Some(ref err) = self.tool_error {
            drop_content = drop_content.push(
                container(text(err).size(11.5).color(theme::ACCENT_RAZOR))
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(theme::callout_banner(theme::ACCENT_RAZOR)),
            );
        }

        let spec_col = |kicker: &'static str, detail: &'static str| {
            column![
                text(kicker)
                    .size(10)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::TEXT_MUTED),
                text(detail)
                    .size(11.5)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_SECONDARY),
            ]
            .spacing(4)
            .width(Length::Fill)
        };

        let specs_strip = row![
            spec_col("CONTAINERS", "MP4 · MKV · MOV · WebM · TS"),
            spec_col("SUBTITLES & PROJECTS", "SRT · VTT · ASS · JSON"),
            spec_col("EDIT SHORTCUTS", "Space · I / O · S · Ctrl+E"),
        ]
        .spacing(20)
        .width(Length::Fill);

        let mut hero = column![
            column![
                row![
                    icons::icon(icons::BRAND_MARK, 28.0, theme::ACCENT_TEAL),
                    text("SnipMux")
                        .size(28)
                        .font(theme::FONT_UI_SEMIBOLD)
                        .color(theme::TEXT_PRIMARY),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                text("Lossless stream-copy trimmer, frame-accurate Smart Cutter & offline subtitle studio.")
                    .size(13.5)
                    .color(theme::TEXT_SECONDARY),
            ]
            .spacing(8)
            .align_x(Alignment::Center),
        ]
        .spacing(18)
        .max_width(640)
        .align_x(Alignment::Center);

        if let Some((_, ref media_path)) = self.recoverable_autosave {
            let fname = media_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("previous project");
            let recovery_banner = container(
                row![
                    column![
                        text("Unsaved session found")
                            .size(12)
                            .font(theme::FONT_UI_SEMIBOLD)
                            .color(theme::ACCENT_AMBER),
                        text(format!("Restore edits for {fname}"))
                            .size(11)
                            .color(theme::TEXT_SECONDARY),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(text("Recover").size(11.5).font(theme::FONT_UI_SEMIBOLD))
                        .padding([6, 12])
                        .style(theme::primary_button)
                        .on_press(Message::RecoverAutosave),
                    button(text("Discard").size(11.5).font(theme::FONT_UI_MEDIUM))
                        .padding([6, 10])
                        .style(theme::ghost_button)
                        .on_press(Message::DiscardAutosave),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([10, 14])
            .width(Length::Fill)
            .style(theme::callout_banner(theme::ACCENT_AMBER));
            hero = hero.push(recovery_banner);
        }

        hero = hero.push(
            container(drop_content)
                .padding([30, 34])
                .width(Length::Fill)
                .style(theme::welcome_drop_zone),
        );

        if !self.recent_files.is_empty() {
            let mut recent_row = row![
                text("RECENT")
                    .size(10)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::TEXT_MUTED),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            for path in self.recent_files.iter().take(4) {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("media");
                let short = if name.chars().count() > 22 {
                    format!("{}…", name.chars().take(21).collect::<String>())
                } else {
                    name.to_string()
                };
                recent_row = recent_row.push(hint::tip_bottom(
                    button(text(short).size(11).font(Font::MONOSPACE))
                        .padding([4, 9])
                        .style(theme::secondary_button)
                        .on_press(Message::OpenPath(path.clone())),
                    name,
                    path.display().to_string(),
                    None,
                ));
            }
            recent_row = recent_row
                .push(container(text("")).width(Length::Fill))
                .push(
                    button(text("Clear").size(10.5))
                        .padding([3, 7])
                        .style(theme::ghost_button)
                        .on_press(Message::ClearRecentFiles),
                );
            hero = hero.push(recent_row.width(Length::Fill));
        }

        hero = hero
            .push(rule::horizontal(1).style(theme::hairline_rule))
            .push(specs_strip);

        container(hero)
            .padding(32)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
    }

    fn view_workspace<'a>(&'a self, sess: &'a LoadedSession) -> Element<'a, Message> {
        let has_video = sess.decoder.is_some();
        let video: Element<'a, Message> = if has_video {
            VideoViewport::view(sess.latest_frame.clone(), Message::TogglePlayPause)
        } else {
            let fname = sess
                .info
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Audio Track");
            container(
                column![
                    container(icons::icon(icons::WAVEFORM, 24.0, theme::ACCENT_TEAL))
                        .padding(12)
                        .style(theme::micro_badge(theme::ACCENT_TEAL)),
                    text("AUDIO TRACK")
                        .size(10.5)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(theme::TEXT_MUTED),
                    text(fname)
                        .size(18)
                        .font(theme::FONT_UI_SEMIBOLD)
                        .color(theme::TEXT_PRIMARY),
                    text("Press Space to play or pause and trim directly on the waveform below.")
                        .size(12)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
        };

        // Layer interactive crop/blur/9:16 overlay and live WYSIWYG captions cleanly over video.
        let mut vp_layers: Vec<Element<'a, Message>> = vec![video];
        let show_overlay =
            self.overlay_mode != ViewportOverlayMode::Off || !self.video_effects.is_empty();
        if has_video && show_overlay {
            let vid_aspect = sess
                .latest_frame
                .as_ref()
                .filter(|f| f.width > 0 && f.height > 0)
                .map(|f| f.width as f32 / f.height as f32)
                .or_else(|| {
                    sess.info
                        .primary_video_track()
                        .and_then(|v| v.width.zip(v.height))
                        .filter(|&(w, h)| w > 0 && h > 0)
                        .map(|(w, h)| w as f32 / h as f32)
                })
                .unwrap_or(16.0 / 9.0);
            vp_layers.push(crop_guide::view(
                self.overlay_mode,
                vid_aspect,
                self.shorts_crop_x,
                &self.video_effects,
                Message::CropGuide,
            ));
        }
        if !sess.live_caption_cache.cues.is_empty() {
            let caption_box: Element<'a, Message> = render_wysiwyg_caption(
                &sess.live_caption_cache,
                self.caption_style,
                &self.custom_caption_style,
            );
            let valign = if self.caption_style == CaptionStylePreset::Custom {
                match self.custom_caption_style.position {
                    CaptionPosition::Top => Alignment::Start,
                    CaptionPosition::Middle => Alignment::Center,
                    CaptionPosition::Bottom => Alignment::End,
                }
            } else {
                Alignment::End
            };
            let caption_overlay = container(caption_box)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(valign)
                .padding(Padding {
                    top: 20.0,
                    right: 28.0,
                    bottom: 24.0,
                    left: 28.0,
                });
            vp_layers.push(caption_overlay.into());
        }
        if let Some(ref wm) = self.watermark
            && has_video
        {
            let (ax, ay) = match wm.corner {
                media_core::WatermarkCorner::TopLeft => (Alignment::Start, Alignment::Start),
                media_core::WatermarkCorner::TopRight => (Alignment::End, Alignment::Start),
                media_core::WatermarkCorner::BottomLeft => (Alignment::Start, Alignment::End),
                media_core::WatermarkCorner::BottomRight => (Alignment::End, Alignment::End),
                media_core::WatermarkCorner::Center => (Alignment::Center, Alignment::Center),
            };
            let wm_badge = container(
                text(format!("WM · {}", wm.display_name()))
                    .size(10)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::ACCENT_TEAL),
            )
            .padding([3, 7])
            .style(theme::caption_pill);
            vp_layers.push(
                container(wm_badge)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(ax)
                    .align_y(ay)
                    .padding(14)
                    .into(),
            );
        }
        let viewport_content: Element<'a, Message> = if vp_layers.len() == 1 {
            vp_layers.pop().expect("video layer")
        } else {
            stack(vp_layers).into()
        };

        let viewport_box = container(viewport_content)
            .width(Length::Fill)
            .height(Length::FillPortion(3))
            .style(theme::video_well);

        // --- NLE Transport Deck (3 balanced zones: Timecode | Playback & Cut | Zoom) ---
        let mut tc_zone = row![
            text(format_tc_short(sess.playhead, sess.show_hours))
                .size(12)
                .font(theme::FONT_MONO_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            text(&sess.duration_label)
                .size(11)
                .font(Font::MONOSPACE)
                .color(theme::TEXT_MUTED),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        if has_video {
            let is_on_kf = sess.info.keyframes.is_keyframe(
                sess.playhead,
                media_core::timeline::KEYFRAME_MATCH_TOLERANCE_US,
            );
            let kf_badge = if is_on_kf {
                hint::tip_top(
                    container(text("KF").size(9).font(theme::FONT_MONO_SEMIBOLD))
                        .padding([1, 4])
                        .style(theme::micro_badge(theme::ACCENT_AMBER)),
                    "On IDR Keyframe",
                    "The playhead is on a keyframe — safe for instant, zero-reencode lossless cuts.",
                    None,
                )
            } else {
                hint::tip_top(
                    container(text("INT").size(9).font(Font::MONOSPACE))
                        .padding([1, 4])
                        .style(theme::micro_badge(theme::TEXT_MUTED)),
                    "Inter-Frame (Between Keyframes)",
                    "Use Prev KF snap for instant lossless cuts, or Smart Cut for exact frame-accurate cuts.",
                    None,
                )
            };
            tc_zone = tc_zone.push(kf_badge);
        }

        let play_btn = hint::tip_top(
            button(
                row![
                    icons::icon(
                        if sess.playing {
                            icons::PAUSE
                        } else {
                            icons::PLAY
                        },
                        12.0,
                        theme::TEXT_ON_ACCENT,
                    ),
                    text(if sess.playing { "Pause" } else { "Play" })
                        .size(11.5)
                        .font(theme::FONT_UI_SEMIBOLD),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 10])
            .style(theme::primary_button)
            .on_press(Message::TogglePlayPause),
            "Play / Pause",
            "Start or pause synchronized video and audio playback from the playhead.",
            Some("Space"),
        );

        let mut playback_cluster = row![].spacing(1).align_y(Alignment::Center);
        if has_video {
            playback_cluster = playback_cluster
                .push(hint::tip_top(
                    button(icons::icon(icons::PREV_KF, 13.0, theme::TEXT_SECONDARY))
                        .padding([5, 5])
                        .style(theme::ghost_button)
                        .on_press(Message::StepKeyframe(-1)),
                    "Previous Keyframe",
                    "Jump backward to the previous IDR keyframe.",
                    Some("Shift+←"),
                ))
                .push(hint::tip_top(
                    button(icons::icon(icons::STEP_BACK, 13.5, theme::TEXT_SECONDARY))
                        .padding([5, 4])
                        .style(theme::ghost_button)
                        .on_press(Message::StepFrames(-1)),
                    "Step Back 1 Frame",
                    "Move the playhead backward by one video frame.",
                    Some("←"),
                ));
        }
        playback_cluster = playback_cluster.push(play_btn);
        if has_video {
            playback_cluster = playback_cluster
                .push(hint::tip_top(
                    button(icons::icon(icons::STEP_FWD, 13.5, theme::TEXT_SECONDARY))
                        .padding([5, 4])
                        .style(theme::ghost_button)
                        .on_press(Message::StepFrames(1)),
                    "Step Forward 1 Frame",
                    "Move the playhead forward by one video frame.",
                    Some("→"),
                ))
                .push(hint::tip_top(
                    button(icons::icon(icons::NEXT_KF, 13.0, theme::TEXT_SECONDARY))
                        .padding([5, 5])
                        .style(theme::ghost_button)
                        .on_press(Message::StepKeyframe(1)),
                    "Next Keyframe",
                    "Jump forward to the next IDR keyframe.",
                    Some("Shift+→"),
                ));
        }

        let mut edit_cluster = row![
            hint::tip_top(
                button(
                    row![
                        icons::icon(icons::MARK_IN, 12.5, theme::TEXT_SECONDARY),
                        text("In").size(11).font(theme::FONT_UI_MEDIUM),
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center),
                )
                .padding([4, 6])
                .style(theme::ghost_button)
                .on_press(Message::SetInAtPlayhead),
                "Set Clip In Point",
                "Move the active clip's start boundary to the current playhead.",
                Some("I"),
            ),
            hint::tip_top(
                button(
                    row![
                        icons::icon(icons::MARK_OUT, 12.5, theme::TEXT_SECONDARY),
                        text("Out").size(11).font(theme::FONT_UI_MEDIUM),
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center),
                )
                .padding([4, 6])
                .style(theme::ghost_button)
                .on_press(Message::SetOutAtPlayhead),
                "Set Clip Out Point",
                "Move the active clip's end boundary to the current playhead.",
                Some("O"),
            ),
            hint::tip_top(
                button(
                    row![
                        icons::icon(icons::SCISSORS, 12.5, theme::TEXT_SECONDARY),
                        text("Split").size(11).font(theme::FONT_UI_MEDIUM),
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center),
                )
                .padding([4, 6])
                .style(theme::ghost_button)
                .on_press(Message::Segment(SegmentAction::SplitAtPlayhead)),
                "Split Clip at Playhead",
                "Cut the clip at the current playhead into two separate segments.",
                Some("S"),
            ),
        ]
        .spacing(1)
        .align_y(Alignment::Center);

        if has_video {
            edit_cluster = edit_cluster.push(hint::tip_top(
                button(icons::icon(icons::CAMERA, 13.0, theme::TEXT_SECONDARY))
                    .padding([5, 6])
                    .style(theme::ghost_button)
                    .on_press(Message::SaveSnapshotDialog),
                "Save Frame Snapshot",
                "Export the current frame at full native resolution as PNG, JPEG, or WebP.",
                Some("Ctrl+Shift+S"),
            ));
        }

        let zoom_cluster = container(
            row![
                hint::tip_top(
                    button(icons::icon(icons::MINUS, 11.5, theme::TEXT_SECONDARY))
                        .padding([4, 5])
                        .style(theme::segmented_item(false))
                        .on_press(Message::ZoomBy(1.33)),
                    "Zoom Out Timeline",
                    "Show a wider range of the timeline (or scroll mouse wheel down).",
                    Some("-"),
                ),
                hint::tip_top(
                    button(text("Fit").size(10.5).font(theme::FONT_UI_MEDIUM))
                        .padding([4, 6])
                        .style(theme::segmented_item(false))
                        .on_press(Message::ZoomFit),
                    "Zoom to Fit",
                    "Reset the timeline viewport to show the entire media duration.",
                    Some("0"),
                ),
                hint::tip_top(
                    button(icons::icon(icons::PLUS, 11.5, theme::TEXT_SECONDARY))
                        .padding([4, 5])
                        .style(theme::segmented_item(false))
                        .on_press(Message::ZoomBy(0.75)),
                    "Zoom In Timeline",
                    "Magnify the timeline around the playhead (or scroll mouse wheel up).",
                    Some("+"),
                ),
            ]
            .spacing(1)
            .align_y(Alignment::Center),
        )
        .padding(2)
        .style(theme::segmented_track);

        let speed_label = if (self.playback_rate - 1.0).abs() < 0.05 {
            "1×".to_string()
        } else if (self.playback_rate - 2.0).abs() < 0.05 {
            "2×".to_string()
        } else {
            format!("{:.1}×", self.playback_rate)
        };
        let speed_active = (self.playback_rate - 1.0).abs() >= 0.05;
        let speed_btn = hint::tip_top(
            button(text(speed_label).size(10.5).font(theme::FONT_MONO_SEMIBOLD))
                .padding([4, 7])
                .style(theme::tonal_toggle(speed_active))
                .on_press(Message::CyclePlaybackRate),
            "Playback Speed",
            "Click to cycle preview speed (0.5×, 1×, 1.5×, 2×), or use J / K / L shuttle keys.",
            Some("J / L"),
        );

        let effective_vol = if self.muted { 0.0 } else { self.volume };
        let mute_btn = hint::tip_top(
            button(icons::icon(
                if self.muted || self.volume <= 0.01 {
                    icons::VOLUME_MUTE
                } else {
                    icons::VOLUME_HIGH
                },
                13.5,
                if self.muted {
                    theme::ACCENT_RAZOR
                } else {
                    theme::TEXT_SECONDARY
                },
            ))
            .padding([4, 5])
            .style(theme::ghost_button)
            .on_press(Message::ToggleMute),
            "Mute / Unmute Audio",
            "Toggle preview audio output without affecting exported audio streams.",
            None,
        );

        let vol_slider = hint::tip_top(
            slider(0.0..=1.0, effective_vol, Message::SetVolume)
                .step(0.05_f32)
                .width(Length::Fixed(54.0))
                .style(theme::studio_slider),
            "Preview Volume",
            "Adjust monitoring playback volume (does not alter exported lossless audio).",
            None,
        );

        let guide_9x16_btn = hint::tip_top(
            button(text("9:16").size(10.5).font(theme::FONT_MONO_SEMIBOLD))
                .padding([3, 6])
                .style(theme::tonal_toggle(
                    self.overlay_mode == ViewportOverlayMode::Guide9x16,
                ))
                .on_press_maybe(has_video.then_some(Message::ToggleVerticalGuide)),
            "9:16 Shorts Safe-Zone Guide",
            "Toggle draggable vertical 9:16 crop overlay and Shorts/Reels/TikTok safe margins.",
            Some("G"),
        );

        let free_crop_btn = hint::tip_top(
            button(
                text(if self.video_effects.crop.is_some() {
                    "Crop*"
                } else {
                    "Crop"
                })
                .size(10.5)
                .font(theme::FONT_UI_MEDIUM),
            )
            .padding([3, 6])
            .style(theme::tonal_toggle(
                self.overlay_mode == ViewportOverlayMode::FreeCrop
                    || self.video_effects.crop.is_some(),
            ))
            .on_press_maybe(
                has_video.then_some(Message::SetOverlayMode(ViewportOverlayMode::FreeCrop)),
            ),
            "Visual Freeform Crop",
            "Drag any rectangular crop area directly on the video preview (double-click to clear).",
            None,
        );

        let blur_count = self.video_effects.blur_regions.len();
        let blur_label = if blur_count > 0 {
            format!("{} ({blur_count})", self.blur_style.label())
        } else {
            self.blur_style.label().to_string()
        };
        let privacy_blur_btn = hint::tip_top(
            button(text(blur_label).size(10.5).font(theme::FONT_UI_MEDIUM))
                .padding([3, 6])
                .style(theme::tonal_toggle(
                    self.overlay_mode == ViewportOverlayMode::PrivacyBlur || blur_count > 0,
                ))
                .on_press_maybe(
                    has_video.then_some(Message::SetOverlayMode(ViewportOverlayMode::PrivacyBlur)),
                ),
            "Privacy Blur / Pixelate Tool",
            "Drag boxes over faces, plates, or API keys on the video preview to redact them on export.",
            None,
        );

        let audio_speed_cluster = row![speed_btn, mute_btn, vol_slider]
            .spacing(5)
            .align_y(Alignment::Center);

        // Tier 1: Playback & Monitoring Transport Deck (always fits comfortably down to 880px width!)
        let transport = container(
            row![
                tc_zone,
                container(text("")).width(Length::Fill),
                playback_cluster,
                container(text("")).width(Length::Fill),
                audio_speed_cluster,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .width(Length::Fill)
        .style(theme::transport_deck);

        // Tier 2: Timeline Edit, Snapshot, Preview Cuts, Visual FX & Zoom Sub-Bar (zero clipping at any DPI!)
        let preview_cuts_btn = hint::tip_top(
            button(text("Preview").size(10.5).font(theme::FONT_UI_MEDIUM))
                .padding([3, 6])
                .style(theme::tonal_toggle(self.preview_cuts_only))
                .on_press(Message::TogglePreviewCutsOnly),
            "Preview Kept Clips Only",
            "Automatically jump over disabled/cut-out segments during live playback to preview your final edit.",
            Some("P"),
        );
        let sub_sep = container(rule::vertical(1).style(theme::inset_rule)).height(16);
        let mut tier2_row = row![
            edit_cluster,
            container(text("")).width(Length::Fill),
            preview_cuts_btn,
            guide_9x16_btn,
            free_crop_btn,
            privacy_blur_btn,
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        if self.overlay_mode == ViewportOverlayMode::PrivacyBlur || blur_count > 0 {
            tier2_row = tier2_row.push(hint::tip_top(
                button(
                    text(match self.blur_style {
                        BlurStyle::Gaussian => "Mosaic",
                        BlurStyle::Pixelate => "Smooth",
                    })
                    .size(10)
                    .font(theme::FONT_MONO_MEDIUM),
                )
                .padding([3, 5])
                .style(theme::ghost_button)
                .on_press(Message::CycleBlurStyle),
                "Switch Blur / Pixelate Style",
                "Toggle redaction regions between smooth Gaussian blur and sharp mosaic pixelation.",
                None,
            ));
        }
        if !self.video_effects.is_empty() {
            tier2_row = tier2_row.push(hint::tip_top(
                button(text("×FX").size(10).font(theme::FONT_MONO_SEMIBOLD))
                    .padding([3, 5])
                    .style(theme::ghost_danger_button)
                    .on_press(Message::ClearVideoEffects),
                "Clear Crop & Blur Masks",
                "Remove active visual crop box and all privacy blur regions.",
                None,
            ));
        }
        tier2_row = tier2_row.push(sub_sep).push(zoom_cluster);
        let timeline_toolbar = container(tier2_row)
            .padding([4, 12])
            .width(Length::Fill)
            .style(theme::menu_bar_surface);

        let has_non_empty_subs = sess.subtitles.as_ref().is_some_and(|t| !t.is_empty());
        let timeline_height = if has_non_empty_subs { 222 } else { 172 };
        let timeline = container(
            TimelineCanvas {
                duration: sess.info.duration,
                view_start: sess.view_start,
                view_end: sess.view_end,
                playhead: sess.playhead,
                cut_list: &sess.cut_list,
                keyframes: &sess.info.keyframes,
                chapters: &sess.chapters,
                snap_mode: self.effective_snap_mode(),
                waveform: sess.latest_waveform.as_ref(),
                thumbnails: &sess.thumbnails,
                show_thumbnails: self.show_timeline_thumbnails,
                subtitles: sess.subtitles.as_ref(),
                subtitle_issue_ids: &sess.subtitle_issue_ids,
                static_cache: &sess.timeline_cache,
            }
            .view(Message::Timeline),
        )
        .width(Length::Fill)
        .height(timeline_height)
        .style(theme::video_well);

        let left_stage = column![
            viewport_box,
            rule::horizontal(1).style(theme::hairline_rule),
            transport,
            rule::horizontal(1).style(theme::hairline_rule),
            timeline_toolbar,
            rule::horizontal(1).style(theme::hairline_rule),
            timeline,
        ]
        .width(Length::Fill)
        .height(Length::Fill);

        // --- Right Studio Inspector Pane (Flush, 326px, Segmented Tabs) ---
        let renaming_ref = self
            .renaming_segment
            .as_ref()
            .map(|(id, s)| (*id, s.as_str()));
        let editing_cue_ref = self.editing_cue.as_ref().map(|(id, s)| (*id, s.as_str()));
        let sub_count = sess.subtitles.as_ref().map_or(0, SubtitleTrack::len);
        let embedded_sub_stream = sess.text_subtitle_stream();

        let tab_btn =
            |label: String, tab: SidebarTab, tip_title: &'static str, tip_desc: &'static str| {
                let active = self.sidebar_tab == tab;
                hint::tip_bottom(
                    button(
                        text(label)
                            .size(11.5)
                            .font(if active {
                                theme::FONT_UI_SEMIBOLD
                            } else {
                                theme::FONT_UI_MEDIUM
                            })
                            .align_x(Alignment::Center)
                            .width(Length::Fill),
                    )
                    .padding([5, 6])
                    .width(Length::Fill)
                    .style(theme::segmented_item(active))
                    .on_press(Message::SelectSidebarTab(tab)),
                    tip_title,
                    tip_desc,
                    None,
                )
            };

        let tab_bar = container(
            container(
                row![
                    tab_btn(
                        format!("Segments ({})", sess.cut_list.segments().len()),
                        SidebarTab::Segments,
                        "Segments Inspector",
                        "Manage kept/cut clips, rename segments, load chapters, or auto-cut silences.",
                    ),
                    tab_btn(
                        format!("Subtitles ({sub_count})"),
                        SidebarTab::Subtitles,
                        "Subtitles Workbench",
                        "Import, edit, lint, or generate offline Whisper AI captions.",
                    ),
                    tab_btn(
                        format!(
                            "Streams ({})",
                            sess.info.tracks.len() + sess.external_tracks.len()
                        ),
                        SidebarTab::Streams,
                        "Streams Selector",
                        "Choose streams, attach external tracks, adjust sync delay/language/flags, or demux all tracks.",
                    ),
                ]
                .spacing(2),
            )
            .padding(2)
            .width(Length::Fill)
            .style(theme::segmented_track),
        )
        .padding([10, 12]);

        let tab_body: Element<'a, Message> = match self.sidebar_tab {
            SidebarTab::Segments => segment_list::view(
                &sess.cut_list,
                &sess.info.keyframes,
                &sess.cached_effective_segments,
                self.cut_mode,
                sess.chapters.len(),
                has_video,
                sess.latest_waveform.is_some(),
                self.detect_busy,
                self.silence_cfg,
                renaming_ref,
                sess.segment_scroll_y,
                sess.segment_viewport_h,
                Message::Segment,
            ),
            SidebarTab::Subtitles => subtitle_panel::view(
                sess.subtitles.as_ref(),
                &sess.subtitle_issues,
                &sess.subtitle_issue_ids,
                SubtitlePanelCache {
                    filler_count: sess.subtitle_filler_count,
                    has_word_timings: sess.subtitle_has_word_timings,
                    has_translations: sess.subtitle_has_translations,
                    matching_ids: sess.subtitle_search_matches.as_ref(),
                    scroll_offset_y: sess.subtitle_scroll_y,
                    viewport_height: sess.subtitle_viewport_h,
                },
                embedded_sub_stream,
                sess.info.primary_audio_track().is_some(),
                editing_cue_ref,
                self.editing_translation
                    .as_ref()
                    .map(|(id, s)| (*id, s.as_str())),
                self.bilingual_mode,
                self.sync_panel_open,
                self.sync_point_a,
                self.sync_point_b,
                self.caption_style,
                &self.custom_caption_style,
                self.subtitle_search_open,
                &self.subtitle_search_query,
                &self.subtitle_replace_query,
                self.whisper_expanded,
                self.whisper_cli_available,
                self.whisper_preset,
                &self.whisper_language,
                self.whisper_use_gpu,
                self.whisper_model_path.as_deref(),
                &self.model_download_phase,
                &self.transcribe_phase,
                Message::Subtitle,
            ),
            SidebarTab::Streams => track_panel::view(
                &sess.info.tracks,
                &sess.selected_streams,
                sess.active_audio_stream,
                &self.audio_options.track_gains_db,
                &sess.stream_overrides,
                &sess.external_tracks,
                self.renaming_stream
                    .as_ref()
                    .map(|(idx, s)| (*idx, s.as_str())),
                self.demux_busy,
                sess.active_audio_stream.map(|_| {
                    sess.latest_waveform
                        .as_ref()
                        .map_or(media_core::PeakStats::SILENT, |w| w.loudness_stats())
                }),
                Message::Stream,
            ),
        };

        let right_sidebar = container(
            column![
                tab_bar,
                rule::horizontal(1).style(theme::hairline_rule),
                container(tab_body).height(Length::Fill),
            ]
            .height(Length::Fill),
        )
        .width(314)
        .height(Length::Fill)
        .style(theme::inspector_pane);

        row![
            left_stage,
            rule::vertical(1).style(theme::hairline_rule),
            right_sidebar,
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}

struct LiveCaptionCue {
    words: Vec<String>,
    active_word_idx: Option<usize>,
}

fn render_wysiwyg_caption<'a, Message: 'a>(
    cache: &'a LiveCaptionCache,
    style: CaptionStylePreset,
    custom: &CustomCaptionStyle,
) -> Element<'a, Message> {
    let primary: Element<'a, Message> = match style {
        CaptionStylePreset::BroadcastClean => container(
            text(&cache.combined_text)
                .size(15.5)
                .font(theme::FONT_UI_MEDIUM)
                .color(Color::WHITE)
                .align_x(Alignment::Center),
        )
        .padding([7, 16])
        .style(theme::caption_pill)
        .into(),
        CaptionStylePreset::ShortsBoldYellow => {
            let gold = Color::from_rgb(1.0, 0.90, 0.14);
            container(
                text(&cache.combined_upper)
                    .size(18.0)
                    .font(theme::FONT_UI_SEMIBOLD)
                    .color(gold)
                    .align_x(Alignment::Center),
            )
            .padding([8, 18])
            .style(|_t| container::Style {
                background: Some(iced::Background::Color(Color::from_rgba(
                    0.02, 0.02, 0.03, 0.88,
                ))),
                border: iced::Border {
                    color: Color::from_rgba(1.0, 0.90, 0.14, 0.45),
                    width: 1.5,
                    radius: 8.0.into(),
                },
                ..Default::default()
            })
            .into()
        }
        CaptionStylePreset::KaraokeHighlight => {
            let gold = Color::from_rgb(1.0, 0.90, 0.14);
            let upcoming = Color::from_rgba(0.92, 0.95, 0.98, 0.58);
            let mut spans_vec: Vec<iced::widget::text::Span<'a, ()>> = Vec::new();
            for (ci, cue) in cache.cues.iter().enumerate() {
                if ci > 0 {
                    spans_vec.push(span("\n"));
                }
                let active_idx = cue.active_word_idx.unwrap_or(0);
                for (wi, word) in cue.words.iter().enumerate() {
                    let color = if wi == active_idx {
                        gold
                    } else if wi < active_idx {
                        Color::WHITE
                    } else {
                        upcoming
                    };
                    let font = if wi == active_idx {
                        theme::FONT_UI_SEMIBOLD
                    } else {
                        theme::FONT_UI_MEDIUM
                    };
                    spans_vec.push(span(word.as_str()).color(color).font(font));
                    if wi + 1 < cue.words.len() {
                        spans_vec.push(span(" ").color(color).font(font));
                    }
                }
            }
            container(rich_text(spans_vec).size(17.5).align_x(Alignment::Center))
                .padding([8, 18])
                .style(|_t| container::Style {
                    background: Some(iced::Background::Color(Color::from_rgba(
                        0.03, 0.04, 0.06, 0.86,
                    ))),
                    border: iced::Border {
                        color: Color::from_rgba(1.0, 1.0, 1.0, 0.14),
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                    ..Default::default()
                })
                .into()
        }
        CaptionStylePreset::MinimalMono => container(
            text(&cache.combined_text)
                .size(13.5)
                .font(theme::FONT_MONO_MEDIUM)
                .color(Color::from_rgb(0.91, 0.96, 0.99))
                .align_x(Alignment::Center),
        )
        .padding([6, 14])
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(Color::from_rgba(
                0.05, 0.06, 0.08, 0.92,
            ))),
            border: iced::Border {
                color: Color::from_rgba(0.24, 0.80, 0.72, 0.40),
                width: 1.0,
                radius: 4.0.into(),
            },
            ..Default::default()
        })
        .into(),
        CaptionStylePreset::Custom => {
            let [r, g, b] = custom.primary_rgb;
            let text_color = Color::from_rgb8(r, g, b);
            let preview_size = (custom.font_size as f32 * 0.27).clamp(11.0, 26.0);
            let font = if custom.font_name.eq_ignore_ascii_case("Consolas") {
                if custom.bold {
                    theme::FONT_MONO_SEMIBOLD
                } else {
                    theme::FONT_MONO_MEDIUM
                }
            } else if custom.bold {
                theme::FONT_UI_SEMIBOLD
            } else {
                theme::FONT_UI_MEDIUM
            };
            let has_box = custom.background_box;
            let outline_w = (custom.outline_width as f32 * 0.35).clamp(0.0, 2.5);
            container(
                text(&cache.combined_text)
                    .size(preview_size)
                    .font(font)
                    .color(text_color)
                    .align_x(Alignment::Center),
            )
            .padding(if has_box { [7, 16] } else { [4, 12] })
            .style(move |_t| container::Style {
                background: Some(iced::Background::Color(Color::from_rgba(
                    0.03,
                    0.04,
                    0.06,
                    if has_box { 0.86 } else { 0.56 },
                ))),
                border: iced::Border {
                    color: Color::from_rgba(
                        r as f32 / 255.0,
                        g as f32 / 255.0,
                        b as f32 / 255.0,
                        if has_box { 0.35 } else { 0.16 },
                    ),
                    width: outline_w,
                    radius: if has_box { 6.0 } else { 4.0 }.into(),
                },
                ..Default::default()
            })
            .into()
        }
    };
    if cache.combined_translation.is_empty() {
        return primary;
    }
    let secondary = container(
        text(&cache.combined_translation)
            .size(13.0)
            .font(theme::FONT_UI_MEDIUM)
            .color(theme::ACCENT_ICE)
            .align_x(Alignment::Center),
    )
    .padding([4, 12])
    .style(theme::caption_pill);
    column![primary, secondary]
        .spacing(4)
        .align_x(Alignment::Center)
        .into()
}

fn write_project_atomic(path: &std::path::Path, project: &ProjectFile) {
    let Ok(json) = project.to_json_pretty() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let pid = std::process::id();
    let tmp = path.with_extension(format!("json.{pid}.tmp"));
    if std::fs::write(&tmp, json.as_bytes()).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let bak = path.with_extension(format!("json.{pid}.bak"));
        let _ = std::fs::remove_file(&bak);
        let moved_old = std::fs::rename(path, &bak).is_ok();
        if std::fs::rename(&tmp, path).is_ok() {
            if moved_old {
                let _ = std::fs::remove_file(&bak);
            }
        } else if moved_old {
            let _ = std::fs::rename(&bak, path);
        }
        let _ = std::fs::remove_file(&tmp);
    }
}

fn open_folder_in_os(dir: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(mut child) = std::process::Command::new("xdg-open").arg(dir).spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(mut child) = std::process::Command::new("open").arg(dir).spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_core::{Chapter, KeyframeIndex, TrackInfo, TrackKind};

    fn sample_media_info() -> MediaInfo {
        MediaInfo {
            path: PathBuf::from("demo.mp4"),
            format_name: "mp4".into(),
            file_size_bytes: 1_000_000,
            duration: TimestampUs::from_micros(10_000_000),
            start_time: TimestampUs::ZERO,
            tracks: vec![
                TrackInfo {
                    index: 0,
                    kind: TrackKind::Video,
                    codec_name: "h264".into(),
                    language: None,
                    title: None,
                    width: Some(1920),
                    height: Some(1080),
                    fps_num: Some(30),
                    fps_den: Some(1),
                    sample_rate: None,
                    channels: None,
                    bit_rate: None,
                    color_space: None,
                    pix_fmt: None,
                    default_selected: true,
                },
                TrackInfo {
                    index: 1,
                    kind: TrackKind::Audio,
                    codec_name: "aac".into(),
                    language: Some("eng".into()),
                    title: None,
                    width: None,
                    height: None,
                    fps_num: None,
                    fps_den: None,
                    sample_rate: Some(48_000),
                    channels: Some(2),
                    bit_rate: None,
                    color_space: None,
                    pix_fmt: None,
                    default_selected: true,
                },
            ],
            keyframes: KeyframeIndex::from_unsorted(vec![
                TimestampUs::ZERO,
                TimestampUs::from_micros(2_000_000),
                TimestampUs::from_micros(4_000_000),
                TimestampUs::from_micros(6_000_000),
                TimestampUs::from_micros(8_000_000),
            ]),
            chapters: vec![
                Chapter {
                    title: "Intro".into(),
                    start: TimestampUs::ZERO,
                    end: TimestampUs::from_micros(4_000_000),
                },
                Chapter {
                    title: "Body".into(),
                    start: TimestampUs::from_micros(4_000_000),
                    end: TimestampUs::from_micros(10_000_000),
                },
            ],
            probe_source: ProbeSource::PureRustMp4,
            probe_elapsed_us: 1_200,
        }
    }

    #[tokio::test]
    async fn test_app_state_v02_smart_cut_chapters_rename_and_project_roundtrip() {
        let (mut app, _) = AppState::boot(None);
        assert!(app.tools.is_some());

        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));
        assert!(app.session.is_some());

        // Cycle CutMode through Nearest -> Exact -> SmartCut.
        let _ = app.update(Message::CycleCutMode);
        assert_eq!(
            app.cut_mode,
            CutMode::KeyframeSnap(SnapMode::NearestKeyframe)
        );
        let _ = app.update(Message::CycleCutMode);
        assert_eq!(app.cut_mode, CutMode::KeyframeSnap(SnapMode::Exact));
        let _ = app.update(Message::CycleCutMode);
        assert_eq!(app.cut_mode, CutMode::SmartCut);

        // Load chapters as segments.
        let _ = app.update(Message::Segment(SegmentAction::LoadChapters));
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);
        assert_eq!(
            app.session.as_ref().unwrap().cut_list.segments()[0].label,
            "Intro"
        );

        // Start inline rename: global single-key 's' shortcut must NOT split while typing!
        let first_id = app.session.as_ref().unwrap().cut_list.segments()[0].id;
        let _ = app.update(Message::Segment(SegmentAction::StartRename(first_id)));
        assert!(app.is_typing_in_input());
        let _ = app.update(Message::Seek(TimestampUs::from_micros(2_000_000)));
        let _ = app.handle_shortcut(Key::Character("s".into()), Modifiers::empty());
        assert_eq!(
            app.session.as_ref().unwrap().cut_list.segments().len(),
            2,
            "shortcut 's' must be suppressed while renaming"
        );
        let _ = app.update(Message::Segment(SegmentAction::RenameChanged(
            "Cold Open".into(),
        )));
        let _ = app.update(Message::Segment(SegmentAction::CommitRename));
        assert!(!app.is_typing_in_input());
        assert_eq!(
            app.session.as_ref().unwrap().cut_list.segments()[0].label,
            "Cold Open"
        );

        // Save project JSON and verify reload restores CutMode + renamed segments.
        let proj_file = std::env::temp_dir().join("snipmux_state_test.snipmux.json");
        let sid = app.session_id;
        let _ = app.update(Message::SaveProjectTo(sid, Some(proj_file.clone())));
        assert!(proj_file.is_file());
        let parsed = ProjectFile::from_json(&std::fs::read_to_string(&proj_file).unwrap()).unwrap();
        assert_eq!(parsed.cut_mode, CutMode::SmartCut);
        assert_eq!(parsed.cut_list.segments()[0].label, "Cold Open");
        let _ = std::fs::remove_file(&proj_file);
    }

    #[tokio::test]
    async fn test_app_state_v03_subtitle_workbench_focus_guard_undo_and_project_roundtrip() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));

        // Add a cue at playhead 1.0s and switch to Subtitles tab.
        let _ = app.update(Message::Seek(TimestampUs::from_millis(1_000)));
        let _ = app.update(Message::SelectSidebarTab(SidebarTab::Subtitles));
        let _ = app.update(Message::Subtitle(SubtitleAction::AddCueAtPlayhead));
        assert_eq!(app.subtitle_export, SubtitleExportMode::SoftMux);

        let cue_id = {
            let sub = app.session.as_ref().unwrap().subtitles.as_ref().unwrap();
            assert_eq!(sub.len(), 1);
            sub.cues()[0].id
        };

        // Start editing cue text: single-key shortcuts ('s', Space) must NOT fire!
        let _ = app.update(Message::Subtitle(SubtitleAction::StartEditCue(cue_id)));
        assert!(app.is_typing_in_input());
        let _ = app.handle_shortcut(Key::Named(Named::Space), Modifiers::empty());
        assert!(
            !app.session.as_ref().unwrap().playing,
            "Space must not toggle playback while editing subtitle text"
        );

        let _ = app.update(Message::Subtitle(SubtitleAction::EditCueDraftChanged(
            r"Hello\nPure Rust".into(),
        )));
        let _ = app.update(Message::Subtitle(SubtitleAction::CommitCueEdit));
        assert!(!app.is_typing_in_input());
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .cues()[0]
                .text,
            "Hello\nPure Rust"
        );

        // Verify live caption lookup at 2.0s returns the edited cue.
        let active = app
            .session
            .as_ref()
            .unwrap()
            .subtitles
            .as_ref()
            .unwrap()
            .active_cues_at(TimestampUs::from_millis(2_000));
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].text, "Hello\nPure Rust");

        // Split cue at playhead (2.0s) -> 2 cues; Undo on Subtitles tab restores 1 cue!
        let _ = app.update(Message::Seek(TimestampUs::from_millis(2_000)));
        let _ = app.update(Message::Subtitle(SubtitleAction::SplitCueAtPlayhead(
            cue_id,
        )));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        let _ = app.update(Message::Undo);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            1
        );
        let _ = app.update(Message::Redo);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );

        // Dragging a cue handle updates timing & triggers issue refresh.
        let first_id = app
            .session
            .as_ref()
            .unwrap()
            .subtitles
            .as_ref()
            .unwrap()
            .cues()[0]
            .id;
        let _ = app.update(Message::Timeline(TimelineEvent::MoveCueEnd {
            id: first_id,
            time: TimestampUs::from_millis(2_500), // overlaps cue #2 starting at 2.0s
        }));
        assert!(
            !app.session.as_ref().unwrap().subtitle_issues.is_empty(),
            "overlapping cue move should report a lint issue"
        );
        let _ = app.update(Message::Subtitle(SubtitleAction::FixOverlaps));
        let has_overlap = app
            .session
            .as_ref()
            .unwrap()
            .subtitle_issues
            .iter()
            .any(|i| matches!(i.kind, media_core::SubtitleIssueKind::Overlap { .. }));
        assert!(!has_overlap);

        // Export modal subtitle mode selector works.
        let _ = app.update(Message::ExportModal(ExportModalAction::SetSubtitleExport(
            SubtitleExportMode::BurnIn,
        )));
        assert_eq!(app.subtitle_export, SubtitleExportMode::BurnIn);

        // Project JSON save preserves subtitles!
        let proj_file = std::env::temp_dir().join("snipmux_v03_sub_test.snipmux.json");
        let sid = app.session_id;
        let _ = app.update(Message::SaveProjectTo(sid, Some(proj_file.clone())));
        let parsed = ProjectFile::from_json(&std::fs::read_to_string(&proj_file).unwrap()).unwrap();
        assert_eq!(parsed.subtitles.as_ref().unwrap().len(), 2);
        let _ = std::fs::remove_file(&proj_file);
    }

    #[tokio::test]
    async fn test_app_state_phase6_audit_regressions() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));
        let sid_1 = app.session_id;

        // 1. Stale MediaProbed from an older sequence is ignored and cannot overwrite current session.
        let mut stale_info = sample_media_info();
        stale_info.path = PathBuf::from("stale_old.mp4");
        app.open_seq = 5;
        let _ = app.update(Message::MediaProbed(4, Ok(stale_info)));
        assert_eq!(app.session_id, sid_1);
        assert_eq!(
            app.session.as_ref().unwrap().info.path,
            PathBuf::from("demo.mp4")
        );

        // 2. NudgeCueStart & NudgeCueEnd on ultra-short (<50ms) and near-EOF cues must NOT panic!
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        let short_id = track
            .add_cue(
                TimestampUs::from_millis(0),
                TimestampUs::from_millis(20),
                "Tiny",
            )
            .unwrap();
        let eof_id = track
            .add_cue(
                TimestampUs::from_millis(9_980),
                TimestampUs::from_millis(10_000),
                "EOF",
            )
            .unwrap();
        app.session.as_mut().unwrap().subtitles = Some(track);
        app.session.as_mut().unwrap().refresh_subtitle_issues();
        let _ = app.update(Message::Subtitle(SubtitleAction::NudgeCueStart {
            id: short_id,
            delta_us: -100_000,
        }));
        let _ = app.update(Message::Subtitle(SubtitleAction::NudgeCueEnd {
            id: eof_id,
            delta_us: 100_000,
        }));

        // 3. JumpToNextIssue iterates in chronological timeline order even when IDs are out of order!
        let mut unordered = SubtitleTrack::new(SubtitleFormat::Srt);
        let later_id = unordered
            .add_cue(
                TimestampUs::from_millis(5_000),
                TimestampUs::from_millis(5_100), // TooShort
                "Later",
            )
            .unwrap();
        let earlier_id = unordered
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(1_100), // TooShort, added second -> higher ID!
                "Earlier",
            )
            .unwrap();
        assert!(earlier_id > later_id);
        unordered.set_active_cue(Some(earlier_id));
        app.session.as_mut().unwrap().subtitles = Some(unordered);
        app.session.as_mut().unwrap().refresh_subtitle_issues();
        let _ = app.update(Message::Subtitle(SubtitleAction::JumpToNextIssue));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .active_cue_id(),
            Some(later_id),
            "JumpToNextIssue must advance to later timeline cue even if its numeric ID is smaller"
        );

        // 4. Continuous drag records exactly 1 undo checkpoint!
        let seg_id = app.session.as_ref().unwrap().cut_list.segments()[0].id;
        let _ = app.update(Message::Timeline(TimelineEvent::BeginSegmentDrag(seg_id)));
        for ms in (500..=3000).step_by(100) {
            let _ = app.update(Message::Timeline(TimelineEvent::MoveSegmentStart {
                id: seg_id,
                time: TimestampUs::from_millis(ms),
            }));
        }
        app.sidebar_tab = SidebarTab::Segments;
        let _ = app.update(Message::Undo);
        assert_eq!(
            app.session.as_ref().unwrap().cut_list.segments()[0].start,
            TimestampUs::ZERO,
            "single Undo must revert the entire continuous drag"
        );

        // 5. ClearTrack is undoable on the Subtitles tab!
        app.sidebar_tab = SidebarTab::Subtitles;
        let _ = app.update(Message::Subtitle(SubtitleAction::ClearTrack));
        assert!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .is_empty()
        );
        let _ = app.update(Message::Undo);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );

        // 6. Alt modifier must not fire editor shortcuts!
        let _ = app.update(Message::Seek(TimestampUs::from_millis(5_000)));
        let _ = app.handle_shortcut(Key::Character("s".into()), Modifiers::ALT);
        assert_eq!(
            app.session.as_ref().unwrap().cut_list.segments().len(),
            1,
            "Alt+S must not split timeline"
        );

        // 7. Stale TranscribeFinished from an older job_id is ignored!
        app.transcribe_job_id = 9;
        let _ = app.update(Message::TranscribeFinished(
            8,
            Ok(SubtitleTrack::new(SubtitleFormat::Srt)),
        ));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn test_app_state_phase7_adaptive_idle_tick_interval() {
        let (mut app, _) = AppState::boot(None);
        // Welcome screen with no session -> 0 timers / 0 wakeups/sec.
        assert_eq!(app.tick_interval(), None);

        // Open a video: initially awaiting frame 0 -> 60 Hz fast tick (16 ms).
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));
        assert_eq!(app.tick_interval(), Some(Duration::from_millis(16)));

        // Once scrub settles and waveform completes, paused session drops to 0 timers (0% idle CPU)!
        if let Some(ref mut sess) = app.session {
            if let Some(ref dec) = sess.decoder {
                dec.pause();
            }
            sess.waveform_rx = None;
        }
        let _ = app.update(Message::Tick);
        assert_eq!(
            app.tick_interval(),
            None,
            "paused & settled session must run zero idle timers"
        );

        // Seeking re-activates fast 16 ms tick until scrub completes.
        let _ = app.update(Message::Seek(TimestampUs::from_millis(2_000)));
        assert_eq!(app.tick_interval(), Some(Duration::from_millis(16)));
        if let Some(ref mut sess) = app.session
            && let Some(ref dec) = sess.decoder
        {
            dec.pause();
        }
        let _ = app.update(Message::Tick);
        assert_eq!(app.tick_interval(), None);

        // Background export while paused runs at lighter 20 Hz (50 ms), then drops back to None.
        app.export_phase = ExportPhase::Running(ExportProgress {
            fraction: 0.5,
            current_segment: 1,
            total_segments: 2,
            status: "Copying...".into(),
        });
        assert_eq!(app.tick_interval(), Some(Duration::from_millis(50)));
        app.export_phase = ExportPhase::Ready;
        assert_eq!(app.tick_interval(), None);
    }

    #[tokio::test]
    async fn test_app_state_clip_click_and_double_tap_focus_duration() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));

        // Create 3 clips: [0s..3s], [3s..6s], [6s..10s].
        let _ = app.update(Message::Seek(TimestampUs::from_millis(3_000)));
        let _ = app.update(Message::Segment(SegmentAction::SplitAtPlayhead));
        let _ = app.update(Message::Seek(TimestampUs::from_millis(6_000)));
        let _ = app.update(Message::Segment(SegmentAction::SplitAtPlayhead));

        let (id1, id2, id3) = {
            let segs = app.session.as_ref().unwrap().cut_list.segments();
            assert_eq!(segs.len(), 3);
            (segs[0].id, segs[1].id, segs[2].id)
        };

        // Single-clicking each clip in sequence ALWAYS selects it AND jumps playhead to its start.
        let _ = app.update(Message::Segment(SegmentAction::Select(id2)));
        {
            let sess = app.session.as_ref().unwrap();
            assert_eq!(sess.cut_list.active_segment_id(), Some(id2));
            assert_eq!(sess.playhead, TimestampUs::from_millis(3_000));
        }

        let _ = app.update(Message::Segment(SegmentAction::Select(id3)));
        {
            let sess = app.session.as_ref().unwrap();
            assert_eq!(sess.cut_list.active_segment_id(), Some(id3));
            assert_eq!(sess.playhead, TimestampUs::from_millis(6_000));
        }

        let _ = app.update(Message::Segment(SegmentAction::Select(id1)));
        {
            let sess = app.session.as_ref().unwrap();
            assert_eq!(sess.cut_list.active_segment_id(), Some(id1));
            assert_eq!(sess.playhead, TimestampUs::ZERO);
        }

        // Double-tapping Clip 2 selects it, jumps to 3s, and frames its [3s..6s] duration.
        let _ = app.update(Message::Segment(SegmentAction::Select(id2)));
        let _ = app.update(Message::Segment(SegmentAction::Select(id2)));
        {
            let sess = app.session.as_ref().unwrap();
            assert_eq!(sess.cut_list.active_segment_id(), Some(id2));
            assert_eq!(sess.playhead, TimestampUs::from_millis(3_000));
            assert!(sess.view_start <= TimestampUs::from_millis(3_000));
            assert!(sess.view_end >= TimestampUs::from_millis(6_000));
            assert!(
                sess.view_end.0 - sess.view_start.0 < 4_000_000,
                "expected timeline view to zoom tightly around Clip 2 duration, got {}..{}",
                sess.view_start.0,
                sess.view_end.0
            );
        }

        // Double-tapping Clip 3 right afterward ALSO jumps to 6s and frames [6s..10s]!
        let _ = app.update(Message::Segment(SegmentAction::Select(id3)));
        let _ = app.update(Message::Segment(SegmentAction::Select(id3)));
        {
            let sess = app.session.as_ref().unwrap();
            assert_eq!(sess.cut_list.active_segment_id(), Some(id3));
            assert_eq!(sess.playhead, TimestampUs::from_millis(6_000));
            assert!(sess.view_start <= TimestampUs::from_millis(6_000));
            assert_eq!(sess.view_end, TimestampUs::from_millis(10_000));
            assert!(
                sess.view_end.0 - sess.view_start.0 < 5_000_000,
                "expected timeline view to frame Clip 3 duration, got {}..{}",
                sess.view_start.0,
                sess.view_end.0
            );
        }

        // Timeline click + double-tap FocusSegment on Clip 1 selects, jumps to 0s, and frames [0s..3s].
        let _ = app.update(Message::Timeline(TimelineEvent::ClickTrack {
            time: TimestampUs::from_millis(1_500),
            segment_id: Some(id1),
        }));
        {
            let sess = app.session.as_ref().unwrap();
            assert_eq!(sess.cut_list.active_segment_id(), Some(id1));
            assert_eq!(sess.playhead, TimestampUs::from_millis(1_500));
        }
        let _ = app.update(Message::Timeline(TimelineEvent::FocusSegment(id1)));
        {
            let sess = app.session.as_ref().unwrap();
            assert_eq!(sess.cut_list.active_segment_id(), Some(id1));
            assert_eq!(sess.playhead, TimestampUs::ZERO);
            assert_eq!(sess.view_start, TimestampUs::ZERO);
            assert!(sess.view_end >= TimestampUs::from_millis(3_000));
            assert!(sess.view_end < TimestampUs::from_millis(4_000));
        }
    }

    #[tokio::test]
    async fn test_app_state_menu_bar_dropdowns_and_shortcuts_modal() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));

        // Toggle File menu open, hover-switch to Mode, then toggle closed via Escape.
        let _ = app.update(Message::MenuToggle(TopMenu::File));
        assert_eq!(app.open_menu, Some(TopMenu::File));
        let _ = app.update(Message::MenuHover(TopMenu::Mode));
        assert_eq!(app.open_menu, Some(TopMenu::Mode));
        let _ = app.handle_shortcut(Key::Named(Named::Escape), Modifiers::empty());
        assert_eq!(app.open_menu, None);

        // Hovering a menu header while no menu is open must NOT unexpectedly pop open a dropdown.
        let _ = app.update(Message::MenuHover(TopMenu::Edit));
        assert_eq!(app.open_menu, None);

        // Executing a dropdown command applies the action AND closes the open menu.
        let _ = app.update(Message::MenuToggle(TopMenu::Mode));
        let _ = app.update(Message::MenuExec(MenuCommand::SetCutMode(
            CutMode::SmartCut,
        )));
        assert_eq!(app.open_menu, None);
        assert_eq!(app.cut_mode, CutMode::SmartCut);

        // F1 opens the shortcuts guide modal, Escape closes it.
        let _ = app.handle_shortcut(Key::Named(Named::F1), Modifiers::empty());
        assert!(app.shortcuts_open);
        let _ = app.handle_shortcut(Key::Named(Named::Escape), Modifiers::empty());
        assert!(!app.shortcuts_open);

        // File -> Close Current Media clears the active session cleanly back to Welcome screen.
        let _ = app.update(Message::MenuExec(MenuCommand::CloseMedia));
        assert!(app.session.is_none());
    }

    #[tokio::test]
    async fn test_app_state_volume_mute_speed_and_jkl_shuttle() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));

        // Volume & mute toggle
        let _ = app.update(Message::SetVolume(0.45));
        assert!((app.volume - 0.45).abs() < 0.001);
        assert!(!app.muted);
        let _ = app.update(Message::ToggleMute);
        assert!(app.muted);
        let _ = app.update(Message::SetVolume(0.7));
        assert!(!app.muted, "raising volume should unmute automatically");

        // Cycle playback speed: 1.0 -> 1.5 -> 2.0 -> 0.5 -> 1.0
        assert!((app.playback_rate - 1.0).abs() < 0.001);
        let _ = app.update(Message::CyclePlaybackRate);
        assert!((app.playback_rate - 1.5).abs() < 0.001);
        assert!((app.session.as_ref().unwrap().clock.rate() - 1.5).abs() < 0.001);
        let _ = app.update(Message::SetPlaybackRate(1.0));
        assert!((app.playback_rate - 1.0).abs() < 0.001);

        // J / K / L shuttle shortcuts:
        // L starts playback -> L steps up to 1.5x -> J steps back down to 1.0x -> K pauses!
        let _ = app.handle_shortcut(Key::Character("l".into()), Modifiers::empty());
        assert!(app.session.as_ref().unwrap().playing);
        let _ = app.handle_shortcut(Key::Character("l".into()), Modifiers::empty());
        assert!((app.playback_rate - 1.5).abs() < 0.001);
        let _ = app.handle_shortcut(Key::Character("j".into()), Modifiers::empty());
        assert!((app.playback_rate - 1.0).abs() < 0.001);
        let _ = app.handle_shortcut(Key::Character("k".into()), Modifiers::empty());
        assert!(!app.session.as_ref().unwrap().playing);

        // Pressing J while paused steps backward by 500ms.
        let _ = app.update(Message::Seek(TimestampUs::from_millis(3_000)));
        let _ = app.handle_shortcut(Key::Character("j".into()), Modifiers::empty());
        assert_eq!(
            app.session.as_ref().unwrap().playhead,
            TimestampUs::from_millis(2_500)
        );
    }

    #[tokio::test]
    async fn test_app_state_batch_join_queue_reorder_and_modal() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::OpenJoinModal);
        assert!(app.join_open);

        let mut info1 = sample_media_info();
        info1.path = PathBuf::from("part1.mp4");
        let mut info2 = sample_media_info();
        info2.path = PathBuf::from("part2.mp4");

        app.join_probing_count = 2;
        let _ = app.update(Message::JoinItemProbed(0, Ok(info1)));
        let _ = app.update(Message::JoinItemProbed(0, Ok(info2)));
        assert_eq!(app.join_probing_count, 0);
        assert_eq!(app.join_items.len(), 2);
        assert_eq!(app.join_items[0].display_name(), "part1.mp4");

        // Reorder MoveUp swaps items cleanly.
        let _ = app.update(Message::JoinModal(JoinModalAction::MoveUp(1)));
        assert_eq!(app.join_items[0].display_name(), "part2.mp4");

        // Escape closes modal cleanly.
        let _ = app.handle_shortcut(Key::Named(Named::Escape), Modifiers::empty());
        assert!(!app.join_open);
    }

    #[tokio::test]
    async fn test_app_state_multitrack_audio_monitor_switching() {
        let (mut app, _) = AppState::boot(None);
        let mut info = sample_media_info();
        let mut second_audio = info.tracks[1].clone();
        second_audio.index = 2;
        second_audio.language = Some("jpn".into());
        second_audio.title = Some("Game Audio".into());
        info.tracks.push(second_audio);
        let _ = app.update(Message::MediaProbed(0, Ok(info)));

        // Defaults to primary audio stream #1.
        assert_eq!(app.session.as_ref().unwrap().active_audio_stream, Some(1));
        assert!(app.session.as_ref().unwrap().selected_streams.contains(&2));

        // Switching preview monitor to audio stream #2 updates active_audio_stream without dropping export selection.
        let _ = app.update(Message::Stream(StreamAction::SetPreviewAudio(2)));
        assert_eq!(app.session.as_ref().unwrap().active_audio_stream, Some(2));
        assert!(app.session.as_ref().unwrap().selected_streams.contains(&1));
        assert!(app.session.as_ref().unwrap().selected_streams.contains(&2));

        // Ignoring non-audio stream #0 keeps active audio stream unchanged.
        let _ = app.update(Message::Stream(StreamAction::SetPreviewAudio(0)));
        assert_eq!(app.session.as_ref().unwrap().active_audio_stream, Some(2));

        // Export mapping checkbox still toggles independently of preview monitor.
        let _ = app.update(Message::Stream(StreamAction::ToggleExport(1)));
        assert!(!app.session.as_ref().unwrap().selected_streams.contains(&1));
    }

    #[tokio::test]
    async fn test_app_state_export_cut_list_to_disk() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));
        let sid = app.session_id;
        let out_path =
            std::env::temp_dir().join(format!("snipmux_cutlist_test_{}.edl", std::process::id()));
        let _ = app.update(Message::ExportCutListTo(
            sid,
            CutListExportFormat::Edl,
            Some(out_path.clone()),
        ));
        let content = std::fs::read_to_string(&out_path).expect("EDL file written");
        assert!(content.contains("TITLE: demo"));
        assert!(content.contains("001  AX"));
        let _ = std::fs::remove_file(&out_path);
    }

    #[tokio::test]
    async fn test_app_state_transcript_driven_text_editing() {
        let (mut app, _) = AppState::boot(None);
        let _ = app.update(Message::MediaProbed(0, Ok(sample_media_info())));

        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        let c1 = track
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(2_500),
                "Hello world",
            )
            .unwrap();
        let _c2 = track
            .add_cue(
                TimestampUs::from_millis(3_000),
                TimestampUs::from_millis(3_500),
                "Um...",
            )
            .unwrap();
        let c3 = track
            .add_cue(
                TimestampUs::from_millis(5_000),
                TimestampUs::from_millis(6_500),
                "Bad take delete me",
            )
            .unwrap();
        let _c4 = track
            .add_cue(
                TimestampUs::from_millis(7_500),
                TimestampUs::from_millis(9_000),
                "Good ending",
            )
            .unwrap();
        app.session.as_mut().unwrap().subtitles = Some(track);
        app.session.as_mut().unwrap().refresh_subtitle_issues();

        // 1. Cut Fillers removes "Um..." cue and carves [3.0s, 3.5s] out of the video timeline.
        let _ = app.update(Message::Subtitle(SubtitleAction::CutFillerCues));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);

        // 2. Cut Cue From Video removes c3 and carves [5.0s, 6.5s] out of the video timeline.
        let _ = app.update(Message::Subtitle(SubtitleAction::CutCueFromVideo(c3)));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 3);

        // 3. Keep Spoken Dialogue Only builds clips strictly around c1 and c4 (±150ms).
        let _ = app.update(Message::Subtitle(SubtitleAction::KeepSpokenRanges));
        let segs = app.session.as_ref().unwrap().cut_list.segments();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].start, TimestampUs::from_millis(850));
        assert_eq!(segs[0].end, TimestampUs::from_millis(2_650));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .cues()[0]
                .id,
            c1
        );

        // 4. NLE navigation shortcuts: G toggles 9:16 guide, 1/2/3 switch sidebar tabs, guarded when typing.
        assert!(!app.show_vertical_guide);
        let _ = app.handle_shortcut(Key::Character("g".into()), Modifiers::empty());
        assert!(app.show_vertical_guide);
        let _ = app.handle_shortcut(Key::Character("3".into()), Modifiers::empty());
        assert_eq!(app.sidebar_tab, SidebarTab::Streams);
        let _ = app.handle_shortcut(Key::Character("2".into()), Modifiers::empty());
        assert_eq!(app.sidebar_tab, SidebarTab::Subtitles);
        let _ = app.handle_shortcut(Key::Character("1".into()), Modifiers::empty());
        assert_eq!(app.sidebar_tab, SidebarTab::Segments);

        // Guarded during inline text editing so typing "g" or "3" never steals focus.
        app.editing_cue = Some((c1, "draft".into()));
        let _ = app.handle_shortcut(Key::Character("3".into()), Modifiers::empty());
        assert_eq!(app.sidebar_tab, SidebarTab::Segments);
        app.editing_cue = None;

        // 5. Preview Cuts Only (`P`), `Tab`, `Delete`, and named Undo/Redo labels.
        assert!(!app.preview_cuts_only);
        let _ = app.handle_shortcut(Key::Character("p".into()), Modifiers::empty());
        assert!(app.preview_cuts_only);
        let _ = app.handle_shortcut(Key::Named(Named::Tab), Modifiers::empty());
        let active_before = app
            .session
            .as_ref()
            .unwrap()
            .cut_list
            .active_segment_id()
            .unwrap();
        let _ = app.handle_shortcut(Key::Named(Named::Delete), Modifiers::empty());
        assert!(
            !app.session
                .as_ref()
                .unwrap()
                .cut_list
                .segments()
                .iter()
                .find(|s| s.id == active_before)
                .unwrap()
                .enabled
        );
        assert_eq!(app.undo_redo_labels().0, Some("Toggle Clip"));
        let _ = app.update(Message::Undo);
        assert_eq!(app.undo_redo_labels().1, Some("Toggle Clip"));
    }

    #[tokio::test]
    async fn test_app_state_recent_files_and_autosave_banner() {
        let (mut app, _) = AppState::boot(None);
        app.recoverable_autosave = Some((
            PathBuf::from("autosave.snipmux.json"),
            PathBuf::from("crash_clip.mp4"),
        ));
        assert!(app.recoverable_autosave.is_some());

        // Discarding clears recovery banner.
        let _ = app.update(Message::DiscardAutosave);
        assert!(app.recoverable_autosave.is_none());

        // Probing two media files populates recent_files in MRU order and deduplicates repeats.
        let mut info_a = sample_media_info();
        info_a.path = PathBuf::from("clip_a.mp4");
        let _ = app.update(Message::MediaProbed(0, Ok(info_a.clone())));
        assert_eq!(app.recent_files, vec![PathBuf::from("clip_a.mp4")]);

        let mut info_b = sample_media_info();
        info_b.path = PathBuf::from("clip_b.mp4");
        let _ = app.update(Message::MediaProbed(0, Ok(info_b)));
        assert_eq!(
            app.recent_files,
            vec![PathBuf::from("clip_b.mp4"), PathBuf::from("clip_a.mp4")]
        );

        let _ = app.update(Message::MediaProbed(0, Ok(info_a)));
        assert_eq!(
            app.recent_files,
            vec![PathBuf::from("clip_a.mp4"), PathBuf::from("clip_b.mp4")]
        );

        // Clear Recent Files empties the MRU list.
        let _ = app.update(Message::MenuExec(MenuCommand::ClearRecent));
        assert!(app.recent_files.is_empty());

        // Non-linear clip reordering via MoveUp / MoveDown + named Undo label.
        let _ = app.update(Message::Seek(TimestampUs::from_millis(4_000)));
        let _ = app.update(Message::Segment(SegmentAction::SplitAtPlayhead));
        let seg2 = app.session.as_ref().unwrap().cut_list.segments()[1].id;
        let _ = app.update(Message::Segment(SegmentAction::MoveUp(seg2)));
        assert_eq!(
            app.session.as_ref().unwrap().cut_list.segments()[0].id,
            seg2
        );
        assert_eq!(app.undo_redo_labels().0, Some("Reorder Clip"));
        let _ = app.update(Message::Undo);
        assert_eq!(
            app.session.as_ref().unwrap().cut_list.segments()[1].id,
            seg2
        );

        // Draggable 9:16 horizontal reframe clamping & live caption style switching.
        let _ = app.update(Message::CropGuide(
            crop_guide::CropGuideEvent::SetShortsOffset(0.65),
        ));
        assert!((app.shorts_crop_x - 0.65).abs() < 0.001);
        let _ = app.update(Message::CropGuide(
            crop_guide::CropGuideEvent::SetShortsOffset(-5.0),
        ));
        assert!((app.shorts_crop_x - (-1.0)).abs() < 0.001);
        let _ = app.update(Message::Subtitle(SubtitleAction::SetCaptionStyle(
            CaptionStylePreset::KaraokeHighlight,
        )));
        assert_eq!(app.caption_style, CaptionStylePreset::KaraokeHighlight);

        // Transcript Find & Replace + keyboard focus guard + undo.
        let mut sub = SubtitleTrack::new(SubtitleFormat::Srt);
        sub.add_cue(
            TimestampUs::from_millis(0),
            TimestampUs::from_millis(2_000),
            "Hello rustaceans",
        )
        .unwrap();
        app.session.as_mut().unwrap().subtitles = Some(sub);
        let _ = app.update(Message::SelectSidebarTab(SidebarTab::Subtitles));
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleSearchBar));
        assert!(app.is_typing_in_input());
        let _ = app.update(Message::Subtitle(SubtitleAction::SearchQueryChanged(
            "rustaceans".into(),
        )));
        let _ = app.update(Message::Subtitle(SubtitleAction::ReplaceQueryChanged(
            "Rust devs".into(),
        )));
        let _ = app.update(Message::Subtitle(SubtitleAction::ReplaceAllMatches));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .cues()[0]
                .text,
            "Hello Rust devs"
        );
        assert_eq!(app.undo_redo_labels().0, Some("Replace Text"));
        // Escape exits search bar cleanly.
        let _ = app.handle_shortcut(Key::Named(Named::Escape), Modifiers::empty());
        assert!(!app.subtitle_search_open);

        // Visual Freeform Crop & Privacy Blur/Pixelate overlay state.
        let _ = app.update(Message::SetOverlayMode(ViewportOverlayMode::FreeCrop));
        assert_eq!(app.overlay_mode, ViewportOverlayMode::FreeCrop);
        let crop_rect = media_core::NormalizedRect::new(0.1, 0.1, 0.8, 0.8).unwrap();
        let _ = app.update(Message::CropGuide(crop_guide::CropGuideEvent::SetFreeCrop(
            Some(crop_rect),
        )));
        assert_eq!(app.video_effects.crop, Some(crop_rect));
        let _ = app.update(Message::CropGuide(
            crop_guide::CropGuideEvent::AddBlurRegion(
                media_core::NormalizedRect::new(0.2, 0.2, 0.2, 0.2).unwrap(),
            ),
        ));
        assert_eq!(app.video_effects.blur_regions.len(), 1);
        let _ = app.update(Message::CycleBlurStyle);
        assert_eq!(app.video_effects.blur_regions[0].style, BlurStyle::Pixelate);
        let _ = app.update(Message::ClearVideoEffects);
        assert!(app.video_effects.is_empty());

        // Audio gain adjustment, mixdown toggle, -14 LUFS loudness norm, and Audio-Only preset.
        let _ = app.update(Message::Stream(StreamAction::AdjustAudioGain(1, 3.0)));
        assert!((app.audio_options.gain_for_stream(1) - 3.0).abs() < 0.01);
        let _ = app.update(Message::ExportModal(
            ExportModalAction::ToggleMixAudioTracks(true),
        ));
        let _ = app.update(Message::ExportModal(
            ExportModalAction::ToggleNormalizeLufs(true),
        ));
        assert!(app.audio_options.mix_audio_tracks);
        assert!(app.audio_options.normalize_lufs);
        let _ = app.update(Message::ExportModal(ExportModalAction::SetPreset(
            ExportPreset::AudioOnly(media_core::AudioExportFormat::Mp3),
        )));
        assert_eq!(app.export_container, "mp3");

        // GPU hardware encode toggle persists cleanly on AppState.
        let _ = app.update(Message::ExportModal(ExportModalAction::ToggleHwEncode(
            true,
        )));
        assert!(app.hw_encode);

        // Speed/timelapse, reverse, and lossless cover art toggle.
        let _ = app.update(Message::ExportModal(ExportModalAction::SetSpeedFactor(4.0)));
        let _ = app.update(Message::ExportModal(ExportModalAction::ToggleReverse(true)));
        let _ = app.update(Message::ExportModal(
            ExportModalAction::ToggleEmbedCoverFrame(true),
        ));
        assert!((app.export_speed_factor - 4.0).abs() < 0.01);
        assert!(app.export_reverse);
        assert!(app.export_embed_cover);

        // Batch Folder Queue modal open/add/remove/Escape close.
        let _ = app.update(Message::OpenBatchModal);
        assert!(app.batch_open);
        let _ = app.update(Message::BatchFilesPicked(Some(vec![
            PathBuf::from("a.mp4"),
            PathBuf::from("b.mp4"),
        ])));
        assert_eq!(app.batch_files.len(), 2);
        let _ = app.update(Message::BatchModal(BatchModalAction::RemoveFile(0)));
        assert_eq!(app.batch_files, vec![PathBuf::from("b.mp4")]);
        let _ = app.handle_shortcut(Key::Named(Named::Escape), Modifiers::empty());
        assert!(!app.batch_open);

        // External track muxing, per-stream delay/language/title/disposition overrides.
        let sid = app.session_id;
        let _ = app.update(Message::ExternalTrackPicked(
            sid,
            Some(PathBuf::from("commentary.wav")),
        ));
        assert_eq!(app.session.as_ref().unwrap().external_tracks.len(), 1);
        let _ = app.update(Message::Stream(StreamAction::AdjustExternalDelayMs(0, 150)));
        let _ = app.update(Message::Stream(StreamAction::CycleExternalLanguage(0)));
        let _ = app.update(Message::Stream(StreamAction::ToggleExternalDefault(0)));
        let ext = &app.session.as_ref().unwrap().external_tracks[0];
        assert_eq!(ext.delay_ms, 150);
        assert_eq!(ext.language, "eng");
        assert!(ext.is_default);

        let _ = app.update(Message::Stream(StreamAction::AdjustDelayMs(1, -100)));
        let _ = app.update(Message::Stream(StreamAction::CycleLanguage(1)));
        let _ = app.update(Message::Stream(StreamAction::ToggleForcedFlag(1)));
        let _ = app.update(Message::Stream(StreamAction::BeginRenameTrack(1)));
        assert!(app.is_typing_in_input());
        let _ = app.update(Message::Stream(StreamAction::RenameTrackInput(
            "Main Mic".into(),
        )));
        let _ = app.update(Message::Stream(StreamAction::CommitRenameTrack));
        let ovr = app
            .session
            .as_ref()
            .unwrap()
            .stream_overrides
            .get(&1)
            .unwrap();
        assert_eq!(ovr.delay_ms, -100);
        assert_eq!(ovr.language, "eng");
        assert_eq!(ovr.is_forced, Some(true));
        assert_eq!(ovr.title, "Main Mic");

        // Bilingual subtitle editing, Auto-Balance, Strip HI, and FPS/2-Point Sync.
        let cue_id = app
            .session
            .as_ref()
            .unwrap()
            .subtitles
            .as_ref()
            .unwrap()
            .cues()[0]
            .id;
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleBilingualMode));
        assert!(app.bilingual_mode);
        let _ = app.update(Message::Subtitle(SubtitleAction::StartEditTranslation(
            cue_id,
        )));
        assert!(app.is_typing_in_input());
        let _ = app.update(Message::Subtitle(
            SubtitleAction::EditTranslationDraftChanged("Hola Rustaceans".into()),
        ));
        let _ = app.update(Message::Subtitle(SubtitleAction::CommitTranslationEdit));
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .cues()[0]
                .translation
                .as_deref(),
            Some("Hola Rustaceans")
        );
        let _ = app.update(Message::Subtitle(SubtitleAction::AutoBalanceLines));
        let _ = app.update(Message::Subtitle(SubtitleAction::StripHearingImpaired));
        let _ = app.update(Message::Subtitle(SubtitleAction::ConvertFpsDrift(
            25.0, 23.976,
        )));

        // Custom transcode workbench options (AV1, CRF, 720p, HDR->SDR, fades, voice denoise).
        let _ = app.update(Message::ExportModal(ExportModalAction::SetPreset(
            ExportPreset::CustomTranscode,
        )));
        let _ = app.update(Message::ExportModal(ExportModalAction::SetTranscodeCodec(
            media_core::VideoCodecChoice::Av1,
        )));
        let _ = app.update(Message::ExportModal(ExportModalAction::AdjustTranscodeCrf(
            4,
        )));
        let _ = app.update(Message::ExportModal(ExportModalAction::SetResolutionScale(
            media_core::ResolutionScale::P720,
        )));
        let _ = app.update(Message::ExportModal(ExportModalAction::ToggleHdrToSdr(
            true,
        )));
        let _ = app.update(Message::ExportModal(ExportModalAction::SetFadeDurationMs(
            500,
        )));
        let _ = app.update(Message::ExportModal(ExportModalAction::ToggleVoiceDenoise(
            true,
        )));
        assert_eq!(
            app.transcode_options.codec,
            media_core::VideoCodecChoice::Av1
        );
        assert_eq!(app.transcode_options.crf, 24);
        assert_eq!(
            app.transcode_options.resolution,
            media_core::ResolutionScale::P720
        );
        assert!(app.transcode_options.hdr_to_sdr);
        assert_eq!(app.transcode_options.fade_in_ms, 500);
        assert!(app.audio_options.voice_denoise);

        // Custom caption style editor & PNG watermark overlay state.
        let _ = app.update(Message::Subtitle(SubtitleAction::SetCaptionStyle(
            CaptionStylePreset::Custom,
        )));
        let _ = app.update(Message::Subtitle(SubtitleAction::CycleCustomCaptionFont));
        let _ = app.update(Message::Subtitle(SubtitleAction::AdjustCustomCaptionSize(
            8,
        )));
        let _ = app.update(Message::Subtitle(SubtitleAction::SetCustomCaptionPosition(
            CaptionPosition::Top,
        )));
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleCustomCaptionBox));
        assert_eq!(app.custom_caption_style.font_name, "Segoe UI");
        assert_eq!(app.custom_caption_style.font_size, 68);
        assert_eq!(app.custom_caption_style.position, CaptionPosition::Top);
        assert!(app.custom_caption_style.background_box);

        let _ = app.update(Message::WatermarkImagePicked(Some(PathBuf::from(
            "logo.png",
        ))));
        let _ = app.update(Message::ExportModal(ExportModalAction::SetWatermarkCorner(
            media_core::WatermarkCorner::TopLeft,
        )));
        let _ = app.update(Message::ExportModal(
            ExportModalAction::AdjustWatermarkScale(4),
        ));
        let wm = app.watermark.as_ref().unwrap();
        assert_eq!(wm.corner, media_core::WatermarkCorner::TopLeft);
        assert_eq!(wm.scale_pct, 20);
        let _ = app.update(Message::ExportModal(ExportModalAction::ClearWatermark));
        assert!(app.watermark.is_none());

        // Auto-split chunks & FFmpeg command inspector drawer.
        let _ = app.update(Message::Segment(SegmentAction::SplitIntoNParts(4)));
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 4);
        let _ = app.update(Message::Segment(SegmentAction::SplitByDurationSecs(5)));
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);
        let _ = app.update(Message::ExportModal(
            ExportModalAction::ToggleFfmpegCommandDrawer,
        ));
        assert!(app.ffmpeg_cmd_open);
    }

    #[tokio::test]
    async fn test_unified_chronological_undo_redo_across_domains() {
        let mut app = AppState::boot(None).0;
        let seq = app.open_seq;
        let _ = app.update(Message::MediaProbed(seq, Ok(sample_media_info())));

        let mut sub = SubtitleTrack::new(SubtitleFormat::Srt);
        let id1 = sub
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(2_500),
                "Hello world",
            )
            .unwrap();
        let _id2 = sub
            .add_cue(
                TimestampUs::from_millis(4_000),
                TimestampUs::from_millis(5_000),
                "um",
            )
            .unwrap();
        let _id3 = sub
            .add_cue(
                TimestampUs::from_millis(6_000),
                TimestampUs::from_millis(8_000),
                "Goodbye world",
            )
            .unwrap();
        {
            let sess = app.session.as_mut().unwrap();
            sess.subtitles = Some(sub);
            sess.refresh_subtitle_metadata(false, "");
            sess.refresh_subtitle_issues();
        }
        let _ = app.update(Message::SelectSidebarTab(SidebarTab::Subtitles));

        // 1) CutCueFromVideo modifies BOTH cut_list and subtitles; single Undo reverts BOTH.
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 1);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            3
        );
        let _ = app.update(Message::Subtitle(SubtitleAction::CutCueFromVideo(id1)));
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        let _ = app.update(Message::Undo);
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 1);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            3
        );
        let _ = app.update(Message::Redo);
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        let _ = app.update(Message::Undo);
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 1);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            3
        );

        // 2) CutFillerCues modifies BOTH cut_list and subtitles; single Undo reverts BOTH.
        let _ = app.update(Message::Subtitle(SubtitleAction::CutFillerCues));
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        let _ = app.update(Message::Undo);
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 1);
        assert_eq!(
            app.session
                .as_ref()
                .unwrap()
                .subtitles
                .as_ref()
                .unwrap()
                .len(),
            3
        );

        // 3) KeepSpokenRanges while on Subtitles tab modifies CutList; Undo reverts CutList.
        let _ = app.update(Message::Subtitle(SubtitleAction::KeepSpokenRanges));
        assert!(app.session.as_ref().unwrap().cut_list.segments().len() > 1);
        let _ = app.update(Message::Undo);
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 1);
    }

    #[tokio::test]
    async fn test_inline_editor_and_search_shortcut_deadlock_regressions() {
        let mut app = AppState::boot(None).0;
        let seq = app.open_seq;
        let _ = app.update(Message::MediaProbed(seq, Ok(sample_media_info())));

        let mut sub = SubtitleTrack::new(SubtitleFormat::Srt);
        let cue_id = sub
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(3_000),
                "Only cue",
            )
            .unwrap();
        {
            let sess = app.session.as_mut().unwrap();
            sess.subtitles = Some(sub);
            sess.refresh_subtitle_metadata(false, "");
        }

        // Open search bar on Subtitles tab -> typing mode active.
        let _ = app.update(Message::SelectSidebarTab(SidebarTab::Subtitles));
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleSearchBar));
        assert!(app.is_typing_in_input());

        // Clearing track closes search bar so shortcuts are never deadlocked.
        let _ = app.update(Message::Subtitle(SubtitleAction::ClearTrack));
        assert!(!app.subtitle_search_open);
        assert!(!app.is_typing_in_input());

        // Undo brings cue back; opening search and deleting the last cue also clears search.
        let _ = app.update(Message::Undo);
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleSearchBar));
        assert!(app.is_typing_in_input());
        let _ = app.update(Message::Subtitle(SubtitleAction::DeleteCue(cue_id)));
        assert!(!app.subtitle_search_open);
        assert!(!app.is_typing_in_input());

        // Translation inline edit is cleared on JumpToCue and SelectSidebarTab.
        let _ = app.update(Message::Undo);
        let _ = app.update(Message::Subtitle(SubtitleAction::StartEditTranslation(
            cue_id,
        )));
        assert!(app.editing_translation.is_some());
        assert!(app.is_typing_in_input());
        let _ = app.update(Message::Subtitle(SubtitleAction::JumpToCue(
            cue_id,
            TimestampUs::from_millis(1_000),
        )));
        assert!(app.editing_translation.is_none());
        assert!(!app.is_typing_in_input());

        let _ = app.update(Message::Subtitle(SubtitleAction::StartEditTranslation(
            cue_id,
        )));
        let _ = app.update(Message::SelectSidebarTab(SidebarTab::Segments));
        assert!(app.editing_translation.is_none());
        assert!(!app.is_typing_in_input());
    }

    #[tokio::test]
    async fn test_session_scoped_state_reset_on_new_file_and_close_media() {
        let mut app = AppState::boot(None).0;
        let seq = app.open_seq;
        let _ = app.update(Message::MediaProbed(seq, Ok(sample_media_info())));

        // Dirty every session-scoped field.
        let _ = app.update(Message::ExportModal(ExportModalAction::SetPreset(
            ExportPreset::Discord10MB,
        )));
        let _ = app.update(Message::WatermarkImagePicked(Some(PathBuf::from(
            "watermark.png",
        ))));
        let _ = app.update(Message::ExportModal(
            ExportModalAction::ToggleMixAudioTracks(true),
        ));
        let _ = app.update(Message::ExportModal(ExportModalAction::ToggleVoiceDenoise(
            true,
        )));
        let _ = app.update(Message::ExportModal(
            ExportModalAction::ToggleNormalizeLufs(true),
        ));
        let _ = app.update(Message::ExportModal(ExportModalAction::SetMetadataTitle(
            "Old Video".into(),
        )));
        let _ = app.update(Message::ExportModal(ExportModalAction::SetSpeedFactor(2.0)));
        let _ = app.update(Message::ExportModal(ExportModalAction::ToggleReverse(true)));
        let _ = app.update(Message::ExportModal(
            ExportModalAction::ToggleEmbedCoverFrame(true),
        ));
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleBilingualMode));
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleSyncPanel));
        let _ = app.update(Message::ToggleVerticalGuide);
        assert!(app.show_vertical_guide);
        assert_eq!(app.overlay_mode, ViewportOverlayMode::Guide9x16);

        // Open an audio-only file -> all session-scoped state must reset cleanly.
        let mut audio_only = sample_media_info();
        audio_only.path = PathBuf::from("podcast.wav");
        audio_only.tracks.retain(|t| t.kind == TrackKind::Audio);
        let seq2 = app.open_seq;
        let _ = app.update(Message::MediaProbed(seq2, Ok(audio_only)));

        assert_eq!(app.export_preset, ExportPreset::LosslessCopy);
        assert!(app.watermark.is_none());
        assert!(!app.audio_options.mix_audio_tracks);
        assert!(!app.audio_options.voice_denoise);
        assert!(!app.audio_options.normalize_lufs);
        assert!(app.export_metadata.title.is_empty());
        assert!((app.export_speed_factor - 1.0).abs() < 1e-6);
        assert!(!app.export_reverse);
        assert!(!app.export_embed_cover);
        assert!(!app.bilingual_mode);
        assert!(!app.sync_panel_open);
        assert!(!app.show_vertical_guide);
        assert_eq!(app.overlay_mode, ViewportOverlayMode::Off);

        // Dirty again and verify CloseMedia also resets everything.
        let _ = app.update(Message::WatermarkImagePicked(Some(PathBuf::from(
            "logo.png",
        ))));
        let _ = app.update(Message::CloseMedia);
        assert!(app.session.is_none());
        assert!(app.watermark.is_none());
        assert_eq!(app.export_preset, ExportPreset::LosslessCopy);
    }

    #[tokio::test]
    async fn test_stale_async_guards_edge_cases_and_idle_tick() {
        let mut app = AppState::boot(None).0;
        let seq = app.open_seq;
        let _ = app.update(Message::MediaProbed(seq, Ok(sample_media_info())));

        // 1) Stale DemuxFinished from an older session_id or job_id must not clear demux_busy.
        let active_sid = app.session_id;
        app.demux_busy = true;
        app.demux_job_id = 5;
        let _ = app.update(Message::DemuxFinished(
            active_sid.saturating_sub(1),
            5,
            Ok(vec![]),
        ));
        assert!(app.demux_busy);
        let _ = app.update(Message::DemuxFinished(active_sid, 4, Ok(vec![])));
        assert!(app.demux_busy);
        let _ = app.update(Message::DemuxFinished(active_sid, 5, Ok(vec![])));
        assert!(!app.demux_busy);

        // 2) WhisperModelDownloadFinished for old preset does not overwrite active preset's model path.
        app.whisper_preset = WhisperModelPreset::Small;
        app.whisper_model_path = None;
        let job_id = app.model_download_job_id;
        let _ = app.update(Message::WhisperModelDownloadFinished(
            job_id,
            WhisperModelPreset::TinyEn,
            Ok(PathBuf::from("ggml-tiny.en.bin")),
        ));
        assert!(app.whisper_model_path.is_none());
        // Switching to TinyEn picks up the cached path without disk scanning.
        let _ = app.update(Message::Subtitle(SubtitleAction::SetWhisperPreset(
            WhisperModelPreset::TinyEn,
        )));
        assert_eq!(
            app.whisper_model_path,
            Some(PathBuf::from("ggml-tiny.en.bin"))
        );

        // 3) Collapsing Whisper panel clears sticky error states.
        app.whisper_expanded = true;
        app.model_download_phase = ModelDownloadPhase::Error("network error".into());
        app.transcribe_phase = TranscribePhase::Error("no audio".into());
        let _ = app.update(Message::Subtitle(SubtitleAction::ToggleWhisperPanel));
        assert!(!app.whisper_expanded);
        assert!(matches!(app.model_download_phase, ModelDownloadPhase::Idle));
        assert!(matches!(app.transcribe_phase, TranscribePhase::Idle));

        // 4) BatchOutputDirPicked with empty batch_files is ignored; JoinModal StartJoin blocked while probing.
        app.batch_files.clear();
        let bjob = app.batch_job_id;
        let _ = app.update(Message::BatchOutputDirPicked(
            bjob,
            Some(PathBuf::from("out")),
        ));
        assert!(matches!(app.batch_phase, BatchPhase::Ready));

        app.join_probing_count = 1;
        let _ = app.update(Message::JoinModal(JoinModalAction::StartJoin));
        assert!(!app.file_dialog_open);
        app.join_probing_count = 0;

        // 5) Modal mutual exclusion while export is running.
        app.export_open = true;
        app.export_phase = ExportPhase::Running(ExportProgress {
            current_segment: 1,
            total_segments: 1,
            fraction: 0.5,
            status: "exporting".into(),
        });
        let _ = app.update(Message::OpenJoinModal);
        assert!(!app.join_open);
        let _ = app.update(Message::OpenBatchModal);
        assert!(!app.batch_open);

        // 6) Cancelling phase does not spin a 20 Hz polling timer (once scrub/bg channels settle).
        if let Some(ref mut sess) = app.session {
            sess.awaiting_scrub_frame = false;
            sess.decoder = None;
            sess.waveform_rx = None;
            sess.thumb_rx = None;
        }
        assert_eq!(app.tick_interval(), Some(Duration::from_millis(50)));
        app.export_phase = ExportPhase::Cancelling;
        assert_eq!(app.tick_interval(), None);
        app.export_phase = ExportPhase::Ready;

        // 7) Non-finite floats never poison AppState.
        let prev_vol = app.volume;
        let _ = app.update(Message::SetVolume(f32::NAN));
        assert_eq!(app.volume, prev_vol);
        let prev_rate = app.playback_rate;
        let _ = app.update(Message::SetPlaybackRate(f64::NAN));
        assert_eq!(app.playback_rate, prev_rate);
        let prev_speed = app.export_speed_factor;
        let _ = app.update(Message::ExportModal(ExportModalAction::SetSpeedFactor(
            f64::INFINITY,
        )));
        assert_eq!(app.export_speed_factor, prev_speed);

        // 8) Zero/negative duration AddAtPlayhead does not panic.
        let mut zero_info = sample_media_info();
        zero_info.duration = TimestampUs::from_micros(-500);
        let seq3 = app.open_seq;
        let _ = app.update(Message::MediaProbed(seq3, Ok(zero_info)));
        assert_eq!(
            app.session.as_ref().unwrap().info.duration,
            TimestampUs::ZERO
        );
        let _ = app.update(Message::Segment(SegmentAction::AddAtPlayhead));
    }
}
