//! Async media execution engine for SnipMux: FFmpeg/ffprobe discovery,
//! hybrid probing, YUV420p frame decoding, audio playback, Smart Cut/lossless export,
//! subtitle muxing/burn-in, and offline Whisper AI transcription.

pub mod audio;
pub mod batch_queue;
pub mod decoder;
pub mod discovery;
pub mod export;
pub mod ffprobe;
pub mod hw_encode;
pub mod join;
pub mod model_manager;
pub mod probe_pipeline;
pub mod scene;
pub mod snapshot;
pub mod subtitles;
pub mod thumbnails;
pub mod transcribe;
pub mod waveform_job;

pub use audio::{AudioPlayer, MasterClock};
pub use batch_queue::{
    BatchItemResult, BatchJobRequest, BatchOperation, BatchQueueProgress, run_batch_queue,
};
pub use decoder::{
    DecoderStats, HwAccelMode, VideoDecoderHandle, Yuv420Frame, compute_even_preview_dims,
};
pub use discovery::ToolPaths;
pub use export::{
    ExportMode, ExportProgress, ExportRequest, SmartCutCodecHints, build_ffmpeg_command_preview,
    demux_all_tracks, format_concat_manifest, run_lossless_export,
};
pub use ffprobe::probe_with_ffprobe;
pub use hw_encode::{
    CpuAv1Encoder, DetectedHwEncoders, HwEncodeBackend, build_av1_encode_args,
    build_h264_encode_args, build_hevc_encode_args, build_prores_encode_args, detect_hw_encoders,
};
pub use join::run_batch_join;
pub use model_manager::{
    ModelDownloadProgress, download_whisper_model, download_whisper_preset, install_whisper_cli,
    install_whisper_cli_from_zip_url,
};
pub use probe_pipeline::probe_media;
pub use scene::{detect_black_frames, detect_scene_changes, ranges_from_split_points};
pub use snapshot::{capture_frame_snapshot, default_snapshot_filename};
pub use subtitles::{
    SubtitleExportMode, apply_subtitle_to_clip, escape_ffmpeg_filter_path,
    extract_embedded_subtitle,
};
pub use thumbnails::{ThumbnailFrame, ThumbnailStrip, spawn_thumbnail_extraction};
pub use transcribe::{
    TranscribeProgress, TranscribeRequest, WhisperModelPreset, default_models_dir,
    default_whisper_bin_dir, discover_local_models, discover_whisper_cli, extract_whisper_wav_16k,
    run_whisper_transcription,
};
pub use waveform_job::spawn_waveform_extraction;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum MediaEngineError {
    #[error("required media tool `{0}` not found on PATH or standard directories")]
    ToolNotFound(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{tool} failed: {message}")]
    ProcessFailed { tool: &'static str, message: String },
    #[error("failed to parse media output: {0}")]
    Parse(String),
    #[error("invalid export request: {0}")]
    InvalidExport(String),
    #[error("operation cancelled by user")]
    Cancelled,
    #[error("internal media engine error: {0}")]
    Internal(String),
}
