//! Pure-Rust media domain core for SnipMux: timestamps, container indexing,
//! lossless cut lists, Smart Cut planning, silence detection, subtitles, and waveforms.

pub mod container;
pub mod cutlist_export;
pub mod export_preset;
pub mod joiner;
pub mod metadata;
pub mod prefs;
pub mod probe;
pub mod silence;
pub mod subtitle;
pub mod time;
pub mod timeline;
pub mod video_fx;
pub mod waveform;

pub use container::{ContainerError, probe_fast};
pub use cutlist_export::{
    CutListExportFormat, export_csv, export_cut_list, export_edl, export_fcpxml,
    export_youtube_chapters, format_smpte_tc, format_youtube_ts,
};
pub use export_preset::{
    AudioExportFormat, AudioFilterPlan, AudioProcessingOptions, ExportPreset, ResolutionScale,
    TranscodeOptions, VideoCodecChoice, build_audio_fade_filter, build_audio_filter_plan,
    build_video_transcode_filter, compute_target_video_bitrate_kbps, estimate_export_bytes,
    format_bytes_human,
};
pub use joiner::{JoinCompatibility, JoinItem, validate_join_compatibility};
pub use metadata::{
    COMMON_LANGUAGES, ContainerMetadata, ExternalTrack, ExternalTrackKind, Rotation,
    StreamMetadataOverride, add_chapter_marker, chapters_from_segments, demux_extension_for_track,
    demux_requires_subtitle_transcode, escape_ffmetadata_value, next_common_language,
    remap_chapters_for_merged_ranges, serialize_ffmetadata,
};
pub use prefs::{
    AppPreferences, MAX_RECENT_FILES, default_autosave_path, default_config_dir, default_prefs_path,
};
pub use probe::{Chapter, ColorSpace, KeyframeIndex, MediaInfo, ProbeSource, TrackInfo, TrackKind};
pub use silence::{SilenceConfig, detect_silences_from_pyramid, non_silent_ranges};
pub use subtitle::{
    CaptionPosition, CaptionStylePreset, CustomCaptionStyle, SubtitleCue, SubtitleError,
    SubtitleFormat, SubtitleIssue, SubtitleIssueKind, SubtitleLintConfig, SubtitleTrack,
    WordTiming, is_filler_text, strip_markup_tags,
};
pub use time::{TimeParseError, TimeRange, TimestampUs, US_PER_MS, US_PER_SEC};
pub use timeline::{
    CutList, CutMode, DEFAULT_FILENAME_TEMPLATE, EffectiveSegment, PreviewCutsAction, ProjectFile,
    Segment, SmartCutPlan, SnapMode, TimelineError, format_segment_filename,
    plan_smart_cut_segment,
};
pub use video_fx::{
    BlurRegion, BlurStyle, NormalizedRect, VideoEffects, WatermarkConfig, WatermarkCorner,
    build_video_fx_filter_complex, build_watermark_filter_complex,
};
pub use waveform::{PeakBucket, PeakPyramid, PeakStats, WAVEFORM_SAMPLE_RATE};
