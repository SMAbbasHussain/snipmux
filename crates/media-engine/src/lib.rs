//! Async media execution engine for SnipMux: FFmpeg/ffprobe discovery,
//! hybrid probing, YUV420p frame decoding, audio playback, and lossless export.

pub mod audio;
pub mod decoder;
pub mod discovery;
pub mod export;
pub mod ffprobe;
pub mod probe_pipeline;
pub mod waveform_job;

pub use audio::{AudioPlayer, MasterClock};
pub use decoder::{DecoderStats, VideoDecoderHandle, Yuv420Frame, compute_even_preview_dims};
pub use discovery::ToolPaths;
pub use export::{
    ExportMode, ExportProgress, ExportRequest, SmartCutCodecHints, format_concat_manifest,
    run_lossless_export,
};
pub use ffprobe::probe_with_ffprobe;
pub use probe_pipeline::probe_media;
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
