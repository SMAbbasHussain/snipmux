use crate::time::TimestampUs;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
    Data,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ColorSpace {
    #[default]
    Bt709,
    Bt601,
    Bt2020,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeSource {
    PureRustMp4,
    PureRustMkv,
    Ffprobe,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackInfo {
    pub index: usize,
    pub kind: TrackKind,
    pub codec_name: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps_num: Option<u32>,
    pub fps_den: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub bit_rate: Option<u64>,
    pub color_space: Option<ColorSpace>,
    #[serde(default)]
    pub pix_fmt: Option<String>,
    pub default_selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    pub start: TimestampUs,
    pub end: TimestampUs,
}

/// Sorted, deduplicated 0-based timeline keyframe index.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyframeIndex {
    keyframes_us: Vec<TimestampUs>,
}

impl KeyframeIndex {
    pub fn from_unsorted(mut pts: Vec<TimestampUs>) -> Self {
        pts.sort_unstable();
        pts.dedup();
        Self { keyframes_us: pts }
    }

    pub fn as_slice(&self) -> &[TimestampUs] {
        &self.keyframes_us
    }

    pub fn len(&self) -> usize {
        self.keyframes_us.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keyframes_us.is_empty()
    }

    /// Largest keyframe `<= t`.
    pub fn nearest_before(&self, t: TimestampUs) -> Option<TimestampUs> {
        let idx = self.keyframes_us.partition_point(|&kf| kf <= t);
        idx.checked_sub(1).map(|i| self.keyframes_us[i])
    }

    /// Smallest keyframe `>= t`.
    pub fn nearest_after(&self, t: TimestampUs) -> Option<TimestampUs> {
        let idx = self.keyframes_us.partition_point(|&kf| kf < t);
        self.keyframes_us.get(idx).copied()
    }

    /// Closest keyframe to `t` (ties break toward the earlier keyframe).
    pub fn nearest(&self, t: TimestampUs) -> Option<TimestampUs> {
        match (self.nearest_before(t), self.nearest_after(t)) {
            (Some(before), Some(after)) => {
                let d_before = t.0.abs_diff(before.0);
                let d_after = after.0.abs_diff(t.0);
                if d_before <= d_after {
                    Some(before)
                } else {
                    Some(after)
                }
            }
            (Some(before), None) => Some(before),
            (None, Some(after)) => Some(after),
            (None, None) => None,
        }
    }

    /// Strictly previous keyframe `< t` (for keyboard navigation).
    pub fn prev_strict(&self, t: TimestampUs) -> Option<TimestampUs> {
        let idx = self.keyframes_us.partition_point(|&kf| kf < t);
        idx.checked_sub(1).map(|i| self.keyframes_us[i])
    }

    /// Strictly next keyframe `> t` (for keyboard navigation).
    pub fn next_strict(&self, t: TimestampUs) -> Option<TimestampUs> {
        let idx = self.keyframes_us.partition_point(|&kf| kf <= t);
        self.keyframes_us.get(idx).copied()
    }

    pub fn is_keyframe(&self, t: TimestampUs, tolerance_us: i64) -> bool {
        let tol = tolerance_us.max(0);
        self.nearest(t)
            .is_some_and(|kf| kf.0.abs_diff(t.0) <= tol as u64)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub path: PathBuf,
    pub format_name: String,
    pub file_size_bytes: u64,
    pub duration: TimestampUs,
    pub start_time: TimestampUs,
    pub tracks: Vec<TrackInfo>,
    pub keyframes: KeyframeIndex,
    pub chapters: Vec<Chapter>,
    pub probe_source: ProbeSource,
    pub probe_elapsed_us: u64,
}

impl MediaInfo {
    pub fn primary_video_track(&self) -> Option<&TrackInfo> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Video)
    }

    pub fn primary_audio_track(&self) -> Option<&TrackInfo> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Audio)
    }

    pub fn fps(&self) -> f64 {
        self.primary_video_track()
            .and_then(|v| match (v.fps_num, v.fps_den) {
                (Some(n), Some(d)) if n > 0 && d > 0 => Some(n as f64 / d as f64),
                _ => None,
            })
            .unwrap_or(30.0)
    }

    pub fn default_selected_streams(&self) -> Vec<usize> {
        self.tracks
            .iter()
            .filter(|t| t.default_selected)
            .map(|t| t.index)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keyframe_binary_search_navigation() {
        let idx = KeyframeIndex::from_unsorted(vec![
            TimestampUs::from_micros(6_000_000),
            TimestampUs::from_micros(0),
            TimestampUs::from_micros(2_000_000),
            TimestampUs::from_micros(2_000_000),
        ]);
        assert_eq!(idx.len(), 3);
        assert_eq!(
            idx.nearest_before(TimestampUs::from_micros(2_000_000)),
            Some(TimestampUs::from_micros(2_000_000))
        );
        assert_eq!(
            idx.prev_strict(TimestampUs::from_micros(2_000_000)),
            Some(TimestampUs::ZERO)
        );
        assert_eq!(
            idx.next_strict(TimestampUs::from_micros(2_000_000)),
            Some(TimestampUs::from_micros(6_000_000))
        );
        assert_eq!(idx.next_strict(TimestampUs::from_micros(6_000_000)), None);
        assert!(idx.is_keyframe(TimestampUs::from_micros(2_003_000), 5_000));
        assert!(!idx.is_keyframe(TimestampUs::from_micros(2_500_000), 5_000));
    }
}
