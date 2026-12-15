use crate::probe::KeyframeIndex;
use crate::time::TimestampUs;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

pub const KEYFRAME_MATCH_TOLERANCE_US: i64 = 5_000;
const MAX_UNDO_HISTORY: usize = 200;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TimelineError {
    #[error("segment {0} not found")]
    SegmentNotFound(u64),
    #[error("invalid segment bounds: start ({start}) must be strictly less than end ({end})")]
    InvalidBounds {
        start: TimestampUs,
        end: TimestampUs,
    },
    #[error("split point {0} does not fall strictly inside any segment")]
    SplitPointNotInsideSegment(TimestampUs),
    #[error("cannot delete the last remaining segment")]
    CannotDeleteLastSegment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SnapMode {
    #[default]
    PreviousKeyframe,
    NearestKeyframe,
    Exact,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub id: u64,
    pub start: TimestampUs,
    pub end: TimestampUs,
    pub label: String,
    pub enabled: bool,
}

impl Segment {
    pub const fn duration(&self) -> TimestampUs {
        TimestampUs(self.end.0.saturating_sub(self.start.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSegment {
    pub source_id: u64,
    pub requested_start: TimestampUs,
    pub requested_end: TimestampUs,
    pub effective_start: TimestampUs,
    pub effective_end: TimestampUs,
    pub snapped_delta_us: i64,
    pub requires_keyframe_warning: bool,
    pub label: String,
}

impl EffectiveSegment {
    pub const fn effective_duration(&self) -> TimestampUs {
        TimestampUs(self.effective_end.0.saturating_sub(self.effective_start.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CutListSnapshot {
    segments: Vec<Segment>,
    active_segment_id: Option<u64>,
    next_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutList {
    duration: TimestampUs,
    segments: Vec<Segment>,
    active_segment_id: Option<u64>,
    next_id: u64,
    #[serde(skip)]
    undo_stack: Vec<CutListSnapshot>,
    #[serde(skip)]
    redo_stack: Vec<CutListSnapshot>,
}

impl CutList {
    pub fn new(duration: TimestampUs) -> Self {
        let clamped_dur = TimestampUs(duration.0.max(1));
        let initial = Segment {
            id: 1,
            start: TimestampUs::ZERO,
            end: clamped_dur,
            label: "Segment 1".to_string(),
            enabled: true,
        };
        Self {
            duration: clamped_dur,
            segments: vec![initial],
            active_segment_id: Some(1),
            next_id: 2,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn duration(&self) -> TimestampUs {
        self.duration
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn active_segment_id(&self) -> Option<u64> {
        self.active_segment_id
    }

    pub fn active_segment(&self) -> Option<&Segment> {
        let id = self.active_segment_id?;
        self.segments.iter().find(|s| s.id == id)
    }

    pub fn set_active_segment(&mut self, id: u64) -> Result<(), TimelineError> {
        if self.segments.iter().any(|s| s.id == id) {
            self.active_segment_id = Some(id);
            Ok(())
        } else {
            Err(TimelineError::SegmentNotFound(id))
        }
    }

    fn snapshot(&self) -> CutListSnapshot {
        CutListSnapshot {
            segments: self.segments.clone(),
            active_segment_id: self.active_segment_id,
            next_id: self.next_id,
        }
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.snapshot());
        self.redo_stack.clear();
    }

    fn restore(&mut self, snap: CutListSnapshot) {
        self.segments = snap.segments;
        self.active_segment_id = snap.active_segment_id;
        self.next_id = snap.next_id;
    }

    pub fn set_in_point(&mut self, segment_id: u64, t: TimestampUs) -> Result<(), TimelineError> {
        let clamped = t.clamp(TimestampUs::ZERO, self.duration);
        let idx = self
            .segments
            .iter()
            .position(|s| s.id == segment_id)
            .ok_or(TimelineError::SegmentNotFound(segment_id))?;
        let end = self.segments[idx].end;
        if clamped >= end {
            return Err(TimelineError::InvalidBounds {
                start: clamped,
                end,
            });
        }
        if self.segments[idx].start == clamped {
            return Ok(());
        }
        self.push_undo();
        self.segments[idx].start = clamped;
        Ok(())
    }

    pub fn set_out_point(&mut self, segment_id: u64, t: TimestampUs) -> Result<(), TimelineError> {
        let clamped = t.clamp(TimestampUs::ZERO, self.duration);
        let idx = self
            .segments
            .iter()
            .position(|s| s.id == segment_id)
            .ok_or(TimelineError::SegmentNotFound(segment_id))?;
        let start = self.segments[idx].start;
        if clamped <= start {
            return Err(TimelineError::InvalidBounds {
                start,
                end: clamped,
            });
        }
        if self.segments[idx].end == clamped {
            return Ok(());
        }
        self.push_undo();
        self.segments[idx].end = clamped;
        Ok(())
    }

    /// Splits whichever segment strictly contains `t` (preferring the active segment if overlapping).
    pub fn split_at(&mut self, t: TimestampUs) -> Result<u64, TimelineError> {
        let idx = self
            .active_segment_id
            .and_then(|aid| {
                self.segments
                    .iter()
                    .position(|s| s.id == aid && s.start < t && t < s.end)
            })
            .or_else(|| self.segments.iter().position(|s| s.start < t && t < s.end))
            .ok_or(TimelineError::SplitPointNotInsideSegment(t))?;

        self.push_undo();
        let right_id = self.next_id;
        self.next_id += 1;

        let orig_end = self.segments[idx].end;
        let orig_enabled = self.segments[idx].enabled;
        self.segments[idx].end = t;

        let right = Segment {
            id: right_id,
            start: t,
            end: orig_end,
            label: format!("Segment {right_id}"),
            enabled: orig_enabled,
        };
        self.segments.insert(idx + 1, right);
        self.active_segment_id = Some(right_id);
        Ok(right_id)
    }

    pub fn add_segment(
        &mut self,
        start: TimestampUs,
        end: TimestampUs,
        label: impl Into<String>,
    ) -> Result<u64, TimelineError> {
        let s = start.clamp(TimestampUs::ZERO, self.duration);
        let e = end.clamp(TimestampUs::ZERO, self.duration);
        if s >= e {
            return Err(TimelineError::InvalidBounds { start: s, end: e });
        }
        self.push_undo();
        let id = self.next_id;
        self.next_id += 1;
        let label_str = label.into();
        let label = if label_str.trim().is_empty() {
            format!("Segment {id}")
        } else {
            label_str
        };
        self.segments.push(Segment {
            id,
            start: s,
            end: e,
            label,
            enabled: true,
        });
        self.segments.sort_by_key(|seg| (seg.start, seg.end));
        self.active_segment_id = Some(id);
        Ok(id)
    }

    pub fn toggle_segment(&mut self, segment_id: u64) -> Result<bool, TimelineError> {
        let idx = self
            .segments
            .iter()
            .position(|s| s.id == segment_id)
            .ok_or(TimelineError::SegmentNotFound(segment_id))?;
        self.push_undo();
        self.segments[idx].enabled = !self.segments[idx].enabled;
        Ok(self.segments[idx].enabled)
    }

    pub fn rename_segment(
        &mut self,
        segment_id: u64,
        label: impl Into<String>,
    ) -> Result<(), TimelineError> {
        let idx = self
            .segments
            .iter()
            .position(|s| s.id == segment_id)
            .ok_or(TimelineError::SegmentNotFound(segment_id))?;
        self.push_undo();
        self.segments[idx].label = label.into();
        Ok(())
    }

    pub fn delete_segment(&mut self, segment_id: u64) -> Result<(), TimelineError> {
        if self.segments.len() <= 1 {
            return Err(TimelineError::CannotDeleteLastSegment);
        }
        let idx = self
            .segments
            .iter()
            .position(|s| s.id == segment_id)
            .ok_or(TimelineError::SegmentNotFound(segment_id))?;
        self.push_undo();
        self.segments.remove(idx);
        if self.active_segment_id == Some(segment_id) {
            self.active_segment_id = self
                .segments
                .get(idx.min(self.segments.len() - 1))
                .map(|s| s.id);
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        self.push_undo();
        self.segments = vec![Segment {
            id: 1,
            start: TimestampUs::ZERO,
            end: self.duration,
            label: "Segment 1".to_string(),
            enabled: true,
        }];
        self.active_segment_id = Some(1);
        self.next_id = 2;
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_stack.pop() {
            let current = self.snapshot();
            self.redo_stack.push(current);
            self.restore(prev);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_stack.pop() {
            let current = self.snapshot();
            self.undo_stack.push(current);
            self.restore(next);
            true
        } else {
            false
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Computes effective lossless export segments for all enabled cuts.
    pub fn effective_cut_ranges(
        &self,
        keyframes: &KeyframeIndex,
        snap: SnapMode,
    ) -> Vec<EffectiveSegment> {
        self.segments
            .iter()
            .filter(|s| s.enabled && s.end > s.start)
            .map(|seg| {
                let effective_start = match snap {
                    SnapMode::PreviousKeyframe => keyframes
                        .nearest_before(seg.start)
                        .unwrap_or(seg.start)
                        .clamp(TimestampUs::ZERO, seg.end),
                    SnapMode::NearestKeyframe => keyframes
                        .nearest(seg.start)
                        .filter(|&kf| kf < seg.end)
                        .or_else(|| keyframes.nearest_before(seg.start))
                        .unwrap_or(seg.start)
                        .clamp(TimestampUs::ZERO, seg.end),
                    SnapMode::Exact => seg.start,
                };

                let snapped_delta_us = effective_start.0.saturating_sub(seg.start.0);
                let requires_keyframe_warning = !keyframes.is_empty()
                    && !keyframes.is_keyframe(effective_start, KEYFRAME_MATCH_TOLERANCE_US);

                EffectiveSegment {
                    source_id: seg.id,
                    requested_start: seg.start,
                    requested_end: seg.end,
                    effective_start,
                    effective_end: seg.end,
                    snapped_delta_us,
                    requires_keyframe_warning,
                    label: seg.label.clone(),
                }
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFile {
    pub version: u32,
    pub media_path: PathBuf,
    pub snap_mode: SnapMode,
    pub selected_streams: Vec<usize>,
    pub cut_list: CutList,
}

impl ProjectFile {
    pub const CURRENT_VERSION: u32 = 1;

    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keyframe_snap_and_unsnapped_warning() {
        let keyframes = KeyframeIndex::from_unsorted(vec![
            TimestampUs::from_micros(4_000_000),
            TimestampUs::from_micros(0),
            TimestampUs::from_micros(2_000_000),
        ]);
        let mut cuts = CutList::new(TimestampUs::from_micros(10_000_000));
        let seg_id = cuts.segments()[0].id;
        cuts.set_in_point(seg_id, TimestampUs::from_micros(3_200_000))
            .unwrap();
        cuts.set_out_point(seg_id, TimestampUs::from_micros(8_000_000))
            .unwrap();

        let prev_snapped = cuts.effective_cut_ranges(&keyframes, SnapMode::PreviousKeyframe);
        assert_eq!(prev_snapped.len(), 1);
        assert_eq!(
            prev_snapped[0].effective_start,
            TimestampUs::from_micros(2_000_000)
        );
        assert_eq!(prev_snapped[0].snapped_delta_us, -1_200_000);
        assert!(!prev_snapped[0].requires_keyframe_warning);

        let nearest = cuts.effective_cut_ranges(&keyframes, SnapMode::NearestKeyframe);
        assert_eq!(
            nearest[0].effective_start,
            TimestampUs::from_micros(4_000_000)
        );
        assert_eq!(nearest[0].snapped_delta_us, 800_000);
        assert!(!nearest[0].requires_keyframe_warning);

        let exact = cuts.effective_cut_ranges(&keyframes, SnapMode::Exact);
        assert_eq!(
            exact[0].effective_start,
            TimestampUs::from_micros(3_200_000)
        );
        assert!(exact[0].requires_keyframe_warning);

        // Moving onto an actual keyframe clears the warning even in Exact mode.
        cuts.set_in_point(seg_id, TimestampUs::from_micros(2_002_000))
            .unwrap();
        let exact_on_kf = cuts.effective_cut_ranges(&keyframes, SnapMode::Exact);
        assert!(!exact_on_kf[0].requires_keyframe_warning);
    }

    #[test]
    fn test_undo_redo_and_segment_invariants() {
        let mut cuts = CutList::new(TimestampUs::from_micros(10_000_000));
        let first_id = cuts.segments()[0].id;

        // Inverted bounds are rejected.
        assert!(matches!(
            cuts.set_in_point(first_id, TimestampUs::from_micros(10_000_000)),
            Err(TimelineError::InvalidBounds { .. })
        ));
        assert!(matches!(
            cuts.set_out_point(first_id, TimestampUs::ZERO),
            Err(TimelineError::InvalidBounds { .. })
        ));

        // Cannot delete the last segment.
        assert_eq!(
            cuts.delete_segment(first_id),
            Err(TimelineError::CannotDeleteLastSegment)
        );

        // Split, toggle, undo, redo.
        let right_id = cuts.split_at(TimestampUs::from_micros(4_000_000)).unwrap();
        assert_eq!(cuts.segments().len(), 2);
        assert_eq!(cuts.segments()[0].end, TimestampUs::from_micros(4_000_000));
        assert_eq!(
            cuts.segments()[1].start,
            TimestampUs::from_micros(4_000_000)
        );

        assert!(!cuts.toggle_segment(right_id).unwrap());
        assert!(!cuts.segments()[1].enabled);

        assert!(cuts.undo());
        assert!(cuts.segments()[1].enabled);
        assert!(cuts.undo());
        assert_eq!(cuts.segments().len(), 1);
        assert!(cuts.redo());
        assert_eq!(cuts.segments().len(), 2);

        // JSON project roundtrip.
        let project = ProjectFile {
            version: ProjectFile::CURRENT_VERSION,
            media_path: PathBuf::from("demo.mp4"),
            snap_mode: SnapMode::PreviousKeyframe,
            selected_streams: vec![0, 1],
            cut_list: cuts.clone(),
        };
        let encoded = project.to_json_pretty().unwrap();
        let decoded = ProjectFile::from_json(&encoded).unwrap();
        assert_eq!(decoded.cut_list.segments(), cuts.segments());
    }
}
