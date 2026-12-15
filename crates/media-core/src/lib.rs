//! Pure-Rust media domain core for SnipMux: timestamps, container indexing,
//! lossless cut lists, and multi-resolution audio waveforms.

pub mod container;
pub mod probe;
pub mod time;
pub mod timeline;
pub mod waveform;

pub use container::{ContainerError, probe_fast};
pub use probe::{Chapter, ColorSpace, KeyframeIndex, MediaInfo, ProbeSource, TrackInfo, TrackKind};
pub use time::{TimeParseError, TimeRange, TimestampUs, US_PER_MS, US_PER_SEC};
pub use timeline::{CutList, EffectiveSegment, ProjectFile, Segment, SnapMode, TimelineError};
pub use waveform::{PeakBucket, PeakPyramid, WAVEFORM_SAMPLE_RATE};
