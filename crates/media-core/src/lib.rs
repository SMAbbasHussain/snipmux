//! Pure-Rust media domain core for SnipMux: timestamps, container indexing,
//! lossless cut lists, Smart Cut planning, silence detection, and audio waveforms.

pub mod container;
pub mod probe;
pub mod silence;
pub mod time;
pub mod timeline;
pub mod waveform;

pub use container::{ContainerError, probe_fast};
pub use probe::{Chapter, ColorSpace, KeyframeIndex, MediaInfo, ProbeSource, TrackInfo, TrackKind};
pub use silence::{SilenceConfig, detect_silences_from_pyramid, non_silent_ranges};
pub use time::{TimeParseError, TimeRange, TimestampUs, US_PER_MS, US_PER_SEC};
pub use timeline::{
    CutList, CutMode, EffectiveSegment, ProjectFile, Segment, SmartCutPlan, SnapMode,
    TimelineError, plan_smart_cut_segment,
};
pub use waveform::{PeakBucket, PeakPyramid, WAVEFORM_SAMPLE_RATE};
