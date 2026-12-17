use crate::metadata::{ContainerMetadata, ExternalTrack, StreamMetadataOverride};
use crate::probe::{Chapter, KeyframeIndex};
use crate::subtitle::SubtitleTrack;
use crate::time::{TimeRange, TimestampUs};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use thiserror::Error;

pub const KEYFRAME_MATCH_TOLERANCE_US: i64 = 5_000;
const MAX_UNDO_HISTORY: usize = 200;
pub const DEFAULT_FILENAME_TEMPLATE: &str = "{name}_seg{num}_{label}";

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

/// Top-level cutting strategy:
/// - `KeyframeSnap`: 100% stream-copy (`-c copy`) aligned according to `SnapMode`.
/// - `SmartCut`: Frame-accurate cutting that re-encodes ONLY the leading partial GOP before the
///   first keyframe and stream-copies the remaining body losslessly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutMode {
    KeyframeSnap(SnapMode),
    SmartCut,
}

impl Default for CutMode {
    fn default() -> Self {
        Self::KeyframeSnap(SnapMode::PreviousKeyframe)
    }
}

/// Exact partial-GOP plan for a single segment under `CutMode::SmartCut`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartCutPlan {
    pub source_id: u64,
    pub label: String,
    /// Optional leading partial GOP `[requested_start .. next_keyframe]` to re-encode.
    /// `None` when `requested_start` already sits on a keyframe (pure 100% stream copy).
    pub leading_reencode: Option<TimeRange>,
    /// Lossless `-c copy` body `[next_keyframe .. requested_end]`.
    /// `None` only when the entire segment fits inside a single GOP before the next keyframe.
    pub stream_copy_body: Option<TimeRange>,
}

impl SmartCutPlan {
    pub fn is_pure_stream_copy(&self) -> bool {
        self.leading_reencode.is_none() && self.stream_copy_body.is_some()
    }

    pub fn total_duration(&self) -> TimestampUs {
        let a = self.leading_reencode.map(|r| r.duration().0).unwrap_or(0);
        let b = self.stream_copy_body.map(|r| r.duration().0).unwrap_or(0);
        TimestampUs(a.saturating_add(b))
    }

    pub fn bounds(&self) -> (TimestampUs, TimestampUs) {
        let start = self
            .leading_reencode
            .map(|r| r.start)
            .or_else(|| self.stream_copy_body.map(|r| r.start))
            .unwrap_or(TimestampUs::ZERO);
        let end = self
            .stream_copy_body
            .map(|r| r.end)
            .or_else(|| self.leading_reencode.map(|r| r.end))
            .unwrap_or(start);
        (start, end)
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewCutsAction {
    /// Playhead is inside an enabled segment; keep playing normally.
    KeepPlaying,
    /// Playhead is in a cut-out gap; jump smoothly to the start of the next kept segment.
    JumpTo(TimestampUs),
    /// Playhead reached or passed the end of the final kept segment; pause here.
    StopAtEnd(TimestampUs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CutListSnapshot {
    segments: Vec<Segment>,
    active_segment_id: Option<u64>,
    next_id: u64,
    action_label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutList {
    duration: TimestampUs,
    segments: Vec<Segment>,
    active_segment_id: Option<u64>,
    next_id: u64,
    #[serde(skip)]
    undo_stack: VecDeque<CutListSnapshot>,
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
            undo_stack: VecDeque::new(),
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

    fn snapshot(&self, action_label: &'static str) -> CutListSnapshot {
        CutListSnapshot {
            segments: self.segments.clone(),
            active_segment_id: self.active_segment_id,
            next_id: self.next_id,
            action_label,
        }
    }

    fn push_undo_labeled(&mut self, label: &'static str) {
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(self.snapshot(label));
        self.redo_stack.clear();
    }

    /// Saves a single explicit undo checkpoint (used before starting a continuous timeline handle drag).
    pub fn push_undo_checkpoint(&mut self) {
        self.push_undo_labeled("Drag Clip Edge");
    }

    pub fn undo_label(&self) -> Option<&'static str> {
        self.undo_stack.back().map(|s| s.action_label)
    }

    pub fn redo_label(&self) -> Option<&'static str> {
        self.redo_stack.last().map(|s| s.action_label)
    }

    /// Cycles the active segment forward (`delta > 0`) or backward (`delta < 0`) and returns
    /// its start timestamp so callers can seek directly to it.
    pub fn step_active_segment(&mut self, delta: isize) -> Option<TimestampUs> {
        if self.segments.is_empty() {
            return None;
        }
        let len = self.segments.len() as isize;
        let cur = self
            .active_segment_id
            .and_then(|aid| self.segments.iter().position(|s| s.id == aid))
            .map(|i| i as isize)
            .unwrap_or(0);
        let next = (cur + delta).rem_euclid(len) as usize;
        let seg = &self.segments[next];
        self.active_segment_id = Some(seg.id);
        Some(seg.start)
    }

    /// Evaluates whether playback at `playhead` should keep playing, jump over a disabled gap
    /// to the next kept segment, or pause at the end of the final kept segment.
    /// Zero-allocation O(N) single pass.
    pub fn preview_kept_target(&self, playhead: TimestampUs) -> PreviewCutsAction {
        let mut next_start: Option<TimestampUs> = None;
        let mut max_end: Option<TimestampUs> = None;
        for seg in &self.segments {
            if !seg.enabled || seg.end <= seg.start {
                continue;
            }
            if playhead >= seg.start && playhead < seg.end {
                return PreviewCutsAction::KeepPlaying;
            }
            if seg.start > playhead {
                next_start = Some(match next_start {
                    Some(cur) => cur.min(seg.start),
                    None => seg.start,
                });
            }
            max_end = Some(match max_end {
                Some(cur) => cur.max(seg.end),
                None => seg.end,
            });
        }
        if let Some(target) = next_start {
            PreviewCutsAction::JumpTo(target)
        } else {
            PreviewCutsAction::StopAtEnd(max_end.unwrap_or(playhead))
        }
    }

    /// Returns the earliest start timestamp among enabled segments (for restarting Preview Cuts from EOF).
    pub fn first_kept_start(&self) -> Option<TimestampUs> {
        self.segments
            .iter()
            .filter(|s| s.enabled && s.end > s.start)
            .map(|s| s.start)
            .min()
    }

    fn restore(&mut self, snap: CutListSnapshot) {
        self.segments = snap.segments;
        self.active_segment_id = snap.active_segment_id;
        self.next_id = snap.next_id;
    }

    /// Ensures deserialized or externally loaded `CutList` invariants hold against `media_duration`.
    pub fn sanitize_for_duration(&mut self, media_duration: TimestampUs) {
        let clamped_dur = TimestampUs(media_duration.0.max(1));
        self.duration = clamped_dur;
        self.segments.retain_mut(|seg| {
            seg.start = seg.start.clamp(TimestampUs::ZERO, clamped_dur);
            seg.end = seg.end.clamp(TimestampUs::ZERO, clamped_dur);
            seg.end > seg.start
        });
        if self.segments.is_empty() {
            self.segments.push(Segment {
                id: 1,
                start: TimestampUs::ZERO,
                end: clamped_dur,
                label: "Segment 1".to_string(),
                enabled: true,
            });
            self.active_segment_id = Some(1);
            self.next_id = 2;
        } else {
            // Preserve user-defined segment order for non-linear highlight assembly,
            // while deduplicating any colliding or zero IDs from external JSON.
            let mut max_id = self.segments.iter().map(|s| s.id).max().unwrap_or(0);
            let mut seen = HashSet::with_capacity(self.segments.len());
            for seg in &mut self.segments {
                if seg.id == 0 || !seen.insert(seg.id) {
                    max_id = max_id.saturating_add(1).max(1);
                    seg.id = max_id;
                    seen.insert(seg.id);
                }
            }
            self.next_id = self.next_id.max(max_id.saturating_add(1)).max(1);
            if self
                .active_segment_id
                .is_none_or(|aid| !self.segments.iter().any(|s| s.id == aid))
            {
                self.active_segment_id = self.segments.first().map(|s| s.id);
            }
        }
    }

    pub fn set_in_point(&mut self, segment_id: u64, t: TimestampUs) -> Result<(), TimelineError> {
        self.set_in_point_inner(segment_id, t, true)
    }

    /// Updates segment In point without recording an undo snapshot (for smooth continuous dragging after `push_undo_checkpoint`).
    pub fn set_in_point_no_undo(
        &mut self,
        segment_id: u64,
        t: TimestampUs,
    ) -> Result<(), TimelineError> {
        self.set_in_point_inner(segment_id, t, false)
    }

    fn set_in_point_inner(
        &mut self,
        segment_id: u64,
        t: TimestampUs,
        record_undo: bool,
    ) -> Result<(), TimelineError> {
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
        if record_undo {
            self.push_undo_labeled("Set In Point");
        }
        self.segments[idx].start = clamped;
        Ok(())
    }

    pub fn set_out_point(&mut self, segment_id: u64, t: TimestampUs) -> Result<(), TimelineError> {
        self.set_out_point_inner(segment_id, t, true)
    }

    /// Updates segment Out point without recording an undo snapshot (for smooth continuous dragging after `push_undo_checkpoint`).
    pub fn set_out_point_no_undo(
        &mut self,
        segment_id: u64,
        t: TimestampUs,
    ) -> Result<(), TimelineError> {
        self.set_out_point_inner(segment_id, t, false)
    }

    fn set_out_point_inner(
        &mut self,
        segment_id: u64,
        t: TimestampUs,
        record_undo: bool,
    ) -> Result<(), TimelineError> {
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
        if record_undo {
            self.push_undo_labeled("Set Out Point");
        }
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

        self.push_undo_labeled("Split Clip");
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
        self.push_undo_labeled("Add Clip");
        let id = self.next_id;
        self.next_id += 1;
        let label_str = label.into();
        let label = if label_str.trim().is_empty() {
            format!("Segment {id}")
        } else {
            label_str
        };
        let is_chronological = self
            .segments
            .windows(2)
            .all(|w| (w[0].start, w[0].end) <= (w[1].start, w[1].end));
        let new_seg = Segment {
            id,
            start: s,
            end: e,
            label,
            enabled: true,
        };
        if is_chronological {
            let insert_idx = self
                .segments
                .partition_point(|seg| (seg.start, seg.end) <= (s, e));
            self.segments.insert(insert_idx, new_seg);
        } else {
            // Preserve user's custom non-linear clip order instead of re-sorting everything.
            self.segments.push(new_seg);
        }
        self.active_segment_id = Some(id);
        Ok(id)
    }

    pub fn toggle_segment(&mut self, segment_id: u64) -> Result<bool, TimelineError> {
        let idx = self
            .segments
            .iter()
            .position(|s| s.id == segment_id)
            .ok_or(TimelineError::SegmentNotFound(segment_id))?;
        self.push_undo_labeled("Toggle Clip");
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
        let new_label = label.into();
        if self.segments[idx].label == new_label {
            return Ok(());
        }
        self.push_undo_labeled("Rename Clip");
        self.segments[idx].label = new_label;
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
        self.push_undo_labeled("Delete Clip");
        self.segments.remove(idx);
        if self.active_segment_id == Some(segment_id) {
            self.active_segment_id = self
                .segments
                .get(idx.min(self.segments.len() - 1))
                .map(|s| s.id);
        }
        Ok(())
    }

    /// Reorders a clip earlier (`delta < 0`) or later (`delta > 0`) in the export sequence
    /// for non-linear highlight assembly. Recorded as a single undoable `"Reorder Clip"` edit.
    pub fn move_segment(&mut self, segment_id: u64, delta: isize) -> bool {
        let Some(idx) = self.segments.iter().position(|s| s.id == segment_id) else {
            return false;
        };
        let Some(target) = idx.checked_add_signed(delta) else {
            return false;
        };
        if target >= self.segments.len() || target == idx {
            return false;
        }
        self.push_undo_labeled("Reorder Clip");
        let seg = self.segments.remove(idx);
        self.segments.insert(target, seg);
        self.active_segment_id = Some(segment_id);
        true
    }

    pub fn move_segment_up(&mut self, segment_id: u64) -> bool {
        self.move_segment(segment_id, -1)
    }

    pub fn move_segment_down(&mut self, segment_id: u64) -> bool {
        self.move_segment(segment_id, 1)
    }

    pub fn reset(&mut self) {
        if self.segments.len() == 1
            && self.segments[0].start == TimestampUs::ZERO
            && self.segments[0].end == self.duration
            && self.segments[0].enabled
            && self.segments[0].label == "Segment 1"
        {
            return;
        }
        self.push_undo_labeled("Reset Clips");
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

    /// Inverts enabled/disabled state on every segment (e.g., turn "cut out" marks into "keep").
    pub fn invert_enabled(&mut self) {
        self.push_undo_labeled("Invert Clips");
        for seg in &mut self.segments {
            seg.enabled = !seg.enabled;
        }
    }

    /// Replaces the current segment list with labeled ranges (e.g., from silence detection or chapters)
    /// as a single undoable edit.
    pub fn replace_with_ranges(
        &mut self,
        ranges: &[(TimeRange, String)],
    ) -> Result<(), TimelineError> {
        self.replace_with_ranges_labeled(ranges, "Auto-Cut Clips")
    }

    /// Splits the full timeline `[0, duration]` into contiguous fixed-duration chunks
    /// (clamped to `>= 1s` and at most `200` parts) in a single undoable edit.
    pub fn split_by_fixed_duration(
        &mut self,
        chunk_us: TimestampUs,
    ) -> Result<usize, TimelineError> {
        if self.duration <= TimestampUs::ZERO {
            return Err(TimelineError::InvalidBounds {
                start: TimestampUs::ZERO,
                end: self.duration,
            });
        }
        let step = chunk_us.0.max(1_000_000);
        let mut ranges: Vec<(TimeRange, String)> = Vec::new();
        let mut cursor = 0i64;
        let mut idx = 1usize;
        while cursor < self.duration.0 && idx <= 200 {
            let next = if idx == 200 {
                self.duration.0
            } else {
                cursor.saturating_add(step).min(self.duration.0)
            };
            if let Some(r) = TimeRange::new(TimestampUs(cursor), TimestampUs(next)) {
                ranges.push((r, format!("Part {idx}")));
            }
            cursor = next;
            idx += 1;
        }
        let count = ranges.len();
        self.replace_with_ranges_labeled(&ranges, "Split by Duration")?;
        Ok(count)
    }

    /// Splits the full timeline `[0, duration]` into `count` equal contiguous clips (`2..=100`)
    /// in a single undoable edit.
    pub fn split_into_n_parts(&mut self, count: usize) -> Result<usize, TimelineError> {
        self.split_into_n_parts_labeled(count, "Split Into Equal Parts")
    }

    fn split_into_n_parts_labeled(
        &mut self,
        count: usize,
        undo_label: &'static str,
    ) -> Result<usize, TimelineError> {
        let n = count.clamp(2, 100);
        if self.duration.0 < n as i64 {
            return Err(TimelineError::InvalidBounds {
                start: TimestampUs::ZERO,
                end: self.duration,
            });
        }
        let mut ranges: Vec<(TimeRange, String)> = Vec::with_capacity(n);
        for i in 0..n {
            let s = (self.duration.0 as i128 * i as i128 / n as i128) as i64;
            let e = if i + 1 == n {
                self.duration.0
            } else {
                (self.duration.0 as i128 * (i + 1) as i128 / n as i128) as i64
            };
            if let Some(r) = TimeRange::new(TimestampUs(s), TimestampUs(e)) {
                ranges.push((r, format!("Part {}", i + 1)));
            }
        }
        let produced = ranges.len();
        self.replace_with_ranges_labeled(&ranges, undo_label)?;
        Ok(produced)
    }

    /// Splits the full timeline into roughly equal parts estimated to each stay under `max_mb` MB
    /// (with a 5% container muxing safety margin) in a single undoable edit.
    pub fn split_by_max_size_mb(
        &mut self,
        file_size_bytes: u64,
        max_mb: u64,
    ) -> Result<usize, TimelineError> {
        if self.duration <= TimestampUs::ZERO {
            return Err(TimelineError::InvalidBounds {
                start: TimestampUs::ZERO,
                end: self.duration,
            });
        }
        let target_bytes = ((max_mb.max(1) as u128) * 1024 * 1024 * 95) / 100;
        let parts = if (file_size_bytes as u128) <= target_bytes || target_bytes == 0 {
            1usize
        } else {
            (file_size_bytes as u128)
                .div_ceil(target_bytes)
                .clamp(2, 100) as usize
        };
        if parts <= 1 {
            let full = TimeRange::new(TimestampUs::ZERO, self.duration).ok_or(
                TimelineError::InvalidBounds {
                    start: TimestampUs::ZERO,
                    end: self.duration,
                },
            )?;
            self.replace_with_ranges_labeled(&[(full, "Part 1".into())], "Split by Size")?;
            return Ok(1);
        }
        self.split_into_n_parts_labeled(parts, "Split by Size")
    }

    fn replace_with_ranges_labeled(
        &mut self,
        ranges: &[(TimeRange, String)],
        undo_label: &'static str,
    ) -> Result<(), TimelineError> {
        let mut valid: Vec<(TimeRange, String)> = ranges
            .iter()
            .filter_map(|(r, label)| {
                let s = r.start.clamp(TimestampUs::ZERO, self.duration);
                let e = r.end.clamp(TimestampUs::ZERO, self.duration);
                TimeRange::new(s, e).map(|nr| (nr, label.clone()))
            })
            .collect();
        if valid.is_empty() {
            return Err(TimelineError::InvalidBounds {
                start: TimestampUs::ZERO,
                end: TimestampUs::ZERO,
            });
        }
        valid.sort_by_key(|(r, _)| (r.start, r.end));
        self.push_undo_labeled(undo_label);
        let mut new_segs = Vec::with_capacity(valid.len());
        for (i, (range, raw_label)) in valid.into_iter().enumerate() {
            let id = self.next_id;
            self.next_id += 1;
            let label = if raw_label.trim().is_empty() {
                format!("Segment {}", i + 1)
            } else {
                raw_label
            };
            new_segs.push(Segment {
                id,
                start: range.start,
                end: range.end,
                label,
                enabled: true,
            });
        }
        self.active_segment_id = new_segs.first().map(|s| s.id);
        self.segments = new_segs;
        Ok(())
    }

    /// Replaces segments with media chapters as a single undoable action.
    /// Infers end timestamps for point/unbounded chapters (`end <= start`) from the next chapter or total duration.
    pub fn load_from_chapters(&mut self, chapters: &[Chapter]) -> Result<(), TimelineError> {
        let mut sorted = chapters.to_vec();
        sorted.sort_by_key(|c| c.start);
        let mut pairs: Vec<(TimeRange, String)> = Vec::with_capacity(sorted.len());
        for i in 0..sorted.len() {
            let start = sorted[i].start.clamp(TimestampUs::ZERO, self.duration);
            let fallback_end = sorted
                .get(i + 1)
                .map(|next| next.start.clamp(start, self.duration))
                .unwrap_or(self.duration);
            let raw_end = if sorted[i].end > sorted[i].start {
                sorted[i].end.clamp(start, self.duration)
            } else {
                fallback_end
            };
            if let Some(r) = TimeRange::new(start, raw_end) {
                pairs.push((r, sorted[i].title.clone()));
            }
        }
        self.replace_with_ranges(&pairs)
    }

    /// Carves out every excluded time span from enabled segments as a single undoable edit
    /// (used by Descript-style transcript editing: "Cut Cue From Video" and "Remove Fillers").
    /// Preserves the `CutList` invariant that at least one segment remains.
    /// Returns the number of segment cuts/trims applied.
    pub fn exclude_ranges(&mut self, exclusions: &[TimeRange]) -> usize {
        let mut merged: Vec<TimeRange> = exclusions
            .iter()
            .filter_map(|r| {
                let s = r.start.clamp(TimestampUs::ZERO, self.duration);
                let e = r.end.clamp(TimestampUs::ZERO, self.duration);
                TimeRange::new(s, e)
            })
            .collect();
        if merged.is_empty() {
            return 0;
        }
        merged.sort_by_key(|r| (r.start, r.end));
        let mut coalesced: Vec<TimeRange> = Vec::with_capacity(merged.len());
        for r in merged {
            if let Some(last) = coalesced.last_mut()
                && r.start <= last.end
            {
                if r.end > last.end {
                    last.end = r.end;
                }
            } else {
                coalesced.push(r);
            }
        }

        let mut next_id = self.next_id;
        let mut new_segs = Vec::with_capacity(self.segments.len() + coalesced.len());
        let mut changes = 0usize;

        for seg in &self.segments {
            if !seg.enabled {
                new_segs.push(seg.clone());
                continue;
            }
            let mut cursor = seg.start;
            let mut pieces: Vec<(TimestampUs, TimestampUs)> = Vec::new();
            let mut touched = false;
            let first_ex = coalesced.partition_point(|ex| ex.end <= cursor);
            for ex in &coalesced[first_ex..] {
                if ex.end <= cursor {
                    continue;
                }
                if ex.start >= seg.end {
                    break;
                }
                touched = true;
                if ex.start > cursor {
                    pieces.push((cursor, ex.start.min(seg.end)));
                }
                cursor = cursor.max(ex.end);
                if cursor >= seg.end {
                    break;
                }
            }
            if !touched {
                new_segs.push(seg.clone());
                continue;
            }
            if cursor < seg.end {
                pieces.push((cursor, seg.end));
            }
            changes += 1;
            for (idx, (ps, pe)) in pieces.into_iter().enumerate() {
                if pe <= ps {
                    continue;
                }
                let id = if idx == 0 {
                    seg.id
                } else {
                    let nid = next_id;
                    next_id += 1;
                    nid
                };
                new_segs.push(Segment {
                    id,
                    start: ps,
                    end: pe,
                    label: if idx == 0 {
                        seg.label.clone()
                    } else {
                        format!("Segment {id}")
                    },
                    enabled: true,
                });
            }
        }

        // Preserve invariant: never leave the timeline with zero segments.
        if changes == 0 || new_segs.is_empty() {
            return 0;
        }
        self.push_undo_labeled("Cut Transcript Range");
        self.next_id = next_id;
        self.segments = new_segs;
        if self
            .active_segment_id
            .is_none_or(|aid| !self.segments.iter().any(|s| s.id == aid))
        {
            self.active_segment_id = self.segments.first().map(|s| s.id);
        }
        changes
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_stack.pop_back() {
            let label = prev.action_label;
            let current = self.snapshot(label);
            self.redo_stack.push(current);
            self.restore(prev);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_stack.pop() {
            let label = next.action_label;
            let current = self.snapshot(label);
            self.undo_stack.push_back(current);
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

    /// Computes frame-accurate Smart Cut plans for all enabled segments:
    /// re-encodes ONLY the tiny partial GOP before the first keyframe (`leading_reencode`),
    /// while stream-copying the remaining body (`stream_copy_body`) at zero quality loss.
    pub fn smart_cut_plans(&self, keyframes: &KeyframeIndex) -> Vec<SmartCutPlan> {
        self.segments
            .iter()
            .filter(|s| s.enabled && s.end > s.start)
            .map(|seg| plan_smart_cut_segment(seg, keyframes))
            .collect()
    }
}

pub fn plan_smart_cut_segment(seg: &Segment, keyframes: &KeyframeIndex) -> SmartCutPlan {
    if seg.end <= seg.start {
        return SmartCutPlan {
            source_id: seg.id,
            label: seg.label.clone(),
            leading_reencode: None,
            stream_copy_body: None,
        };
    }
    // No keyframe index available (e.g. audio-only file) -> pure stream copy.
    if keyframes.is_empty() {
        return SmartCutPlan {
            source_id: seg.id,
            label: seg.label.clone(),
            leading_reencode: None,
            stream_copy_body: TimeRange::new(seg.start, seg.end),
        };
    }

    // Check whether an actual keyframe strictly before `seg.end` falls within tolerance of `seg.start`.
    let tol = KEYFRAME_MATCH_TOLERANCE_US as u64;
    let aligned_kf = [
        keyframes.nearest_before(seg.start),
        keyframes.nearest_after(seg.start),
    ]
    .into_iter()
    .flatten()
    .filter(|&kf| kf < seg.end && kf.0.abs_diff(seg.start.0) <= tol)
    .min_by_key(|&kf| kf.0.abs_diff(seg.start.0));

    if let Some(aligned_start) = aligned_kf {
        return SmartCutPlan {
            source_id: seg.id,
            label: seg.label.clone(),
            leading_reencode: None,
            stream_copy_body: TimeRange::new(aligned_start, seg.end),
        };
    }

    // Find the first IDR keyframe strictly after `seg.start`.
    match keyframes.next_strict(seg.start) {
        Some(next_kf) if next_kf < seg.end => SmartCutPlan {
            source_id: seg.id,
            label: seg.label.clone(),
            leading_reencode: TimeRange::new(seg.start, next_kf),
            stream_copy_body: TimeRange::new(next_kf, seg.end),
        },
        _ => {
            // Entire short segment lies inside one GOP before the next keyframe.
            SmartCutPlan {
                source_id: seg.id,
                label: seg.label.clone(),
                leading_reencode: TimeRange::new(seg.start, seg.end),
                stream_copy_body: None,
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFile {
    pub version: u32,
    pub media_path: PathBuf,
    #[serde(default)]
    pub snap_mode: SnapMode,
    #[serde(default)]
    pub cut_mode: CutMode,
    #[serde(default)]
    pub export_container: Option<String>,
    pub selected_streams: Vec<usize>,
    pub cut_list: CutList,
    #[serde(default)]
    pub subtitles: Option<SubtitleTrack>,
    #[serde(default)]
    pub metadata: ContainerMetadata,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_tracks: Vec<ExternalTrack>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stream_overrides: BTreeMap<usize, StreamMetadataOverride>,
}

#[derive(Deserialize)]
struct RawProjectFile {
    version: u32,
    media_path: PathBuf,
    #[serde(default)]
    snap_mode: SnapMode,
    #[serde(default)]
    cut_mode: Option<CutMode>,
    #[serde(default)]
    export_container: Option<String>,
    selected_streams: Vec<usize>,
    cut_list: CutList,
    #[serde(default)]
    subtitles: Option<SubtitleTrack>,
    #[serde(default)]
    metadata: ContainerMetadata,
    #[serde(default)]
    chapters: Vec<Chapter>,
    #[serde(default)]
    external_tracks: Vec<ExternalTrack>,
    #[serde(default)]
    stream_overrides: BTreeMap<usize, StreamMetadataOverride>,
}

impl ProjectFile {
    pub const CURRENT_VERSION: u32 = 2;

    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let raw: RawProjectFile = serde_json::from_str(json.trim_start_matches('\u{FEFF}'))?;
        // Preserve v1 `snap_mode` when `cut_mode` was absent in older project files.
        let cut_mode = raw.cut_mode.unwrap_or(CutMode::KeyframeSnap(raw.snap_mode));
        let mut cut_list = raw.cut_list;
        let dur = cut_list.duration();
        cut_list.sanitize_for_duration(dur);
        let subtitles = raw.subtitles.map(|mut sub| {
            sub.sanitize();
            sub
        });
        Ok(Self {
            version: raw.version,
            media_path: raw.media_path,
            snap_mode: raw.snap_mode,
            cut_mode,
            export_container: raw.export_container,
            selected_streams: raw.selected_streams,
            cut_list,
            subtitles,
            metadata: raw.metadata,
            chapters: raw.chapters,
            external_tracks: raw.external_tracks,
            stream_overrides: raw.stream_overrides,
        })
    }
}

fn sanitize_filename_token(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut prev_underscore = false;
    let mut char_count = 0usize;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            ch
        } else {
            '_'
        };
        if mapped == '_' {
            if !prev_underscore && !out.is_empty() {
                out.push('_');
                char_count += 1;
            }
            prev_underscore = true;
        } else {
            out.push(mapped);
            char_count += 1;
            prev_underscore = false;
        }
        if char_count >= max_chars {
            break;
        }
    }
    out.trim_matches('_').to_string()
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn format_filename_timestamp(t: TimestampUs) -> String {
    let total_secs = t.0.max(0) / 1_000_000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}h{mins:02}m{secs:02}s")
    } else {
        format!("{mins:02}m{secs:02}s")
    }
}

/// Formats a safe output filename for a separate-clip export using tokens:
/// `{name}` (base file stem), `{num}` (zero-padded clip index), `{label}` (clip label),
/// `{start}` (`MMmSSs` or `HHhMMmSSs`), and `{end}`.
pub fn format_segment_filename(
    template: &str,
    stem: &str,
    number: usize,
    label: &str,
    start: TimestampUs,
    end: TimestampUs,
    ext: &str,
) -> String {
    let tpl = if template.trim().is_empty() {
        DEFAULT_FILENAME_TEMPLATE
    } else {
        template.trim()
    };
    let clean_stem = sanitize_filename_token(stem, 80);
    let safe_stem = if clean_stem.is_empty() {
        "clip"
    } else {
        clean_stem.as_str()
    };
    let clean_label = sanitize_filename_token(label, 64);
    let num_str = format!("{number:02}");
    let start_str = format_filename_timestamp(start);
    let end_str = format_filename_timestamp(end);

    let replaced = tpl
        .replace("{name}", safe_stem)
        .replace("{num}", &num_str)
        .replace("{label}", &clean_label)
        .replace("{start}", &start_str)
        .replace("{end}", &end_str);

    let mut safe = sanitize_filename_token(&replaced, 160);
    if safe.is_empty() {
        safe = format!("{safe_stem}_seg{num_str}");
    }
    if is_windows_reserved_stem(&safe) {
        safe = format!("clip_{safe}");
    }
    let clean_ext = sanitize_filename_token(ext, 12);
    let final_ext = if clean_ext.is_empty() {
        "mkv"
    } else {
        clean_ext.as_str()
    };
    format!("{safe}.{final_ext}")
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
            cut_mode: CutMode::SmartCut,
            export_container: Some("mkv".into()),
            selected_streams: vec![0, 1],
            cut_list: cuts.clone(),
            subtitles: None,
            metadata: ContainerMetadata::default(),
            chapters: Vec::new(),
            external_tracks: Vec::new(),
            stream_overrides: BTreeMap::new(),
        };
        let encoded = project.to_json_pretty().unwrap();
        let decoded = ProjectFile::from_json(&encoded).unwrap();
        assert_eq!(decoded.cut_list.segments(), cuts.segments());
        assert_eq!(decoded.cut_mode, CutMode::SmartCut);
    }

    #[test]
    fn test_smart_cut_plans_keyframe_vs_mid_gop_vs_single_gop() {
        let keyframes = KeyframeIndex::from_unsorted(vec![
            TimestampUs::ZERO,
            TimestampUs::from_micros(2_000_000),
            TimestampUs::from_micros(4_000_000),
            TimestampUs::from_micros(6_000_000),
        ]);

        let mut cuts = CutList::new(TimestampUs::from_micros(8_000_000));
        // 1. Aligned to keyframe [0..2s] -> pure stream copy!
        let s1 = cuts.segments()[0].id;
        cuts.set_out_point(s1, TimestampUs::from_micros(2_000_000))
            .unwrap();
        // 2. Mid-GOP start [2.6s..5.5s] -> re-encode [2.6..4.0s] + copy [4.0..5.5s]!
        cuts.add_segment(
            TimestampUs::from_micros(2_600_000),
            TimestampUs::from_micros(5_500_000),
            "MidGOP",
        )
        .unwrap();
        // 3. Tiny single-GOP clip [6.2s..7.5s] (no next keyframe before end) -> re-encode [6.2..7.5s], no copy body!
        cuts.add_segment(
            TimestampUs::from_micros(6_200_000),
            TimestampUs::from_micros(7_500_000),
            "TinyTail",
        )
        .unwrap();

        let plans = cuts.smart_cut_plans(&keyframes);
        assert_eq!(plans.len(), 3);

        assert!(plans[0].is_pure_stream_copy());
        assert_eq!(
            plans[0].stream_copy_body,
            TimeRange::new(TimestampUs::ZERO, TimestampUs::from_micros(2_000_000))
        );

        assert!(!plans[1].is_pure_stream_copy());
        assert_eq!(
            plans[1].leading_reencode,
            TimeRange::new(
                TimestampUs::from_micros(2_600_000),
                TimestampUs::from_micros(4_000_000)
            )
        );
        assert_eq!(
            plans[1].stream_copy_body,
            TimeRange::new(
                TimestampUs::from_micros(4_000_000),
                TimestampUs::from_micros(5_500_000)
            )
        );

        assert_eq!(
            plans[2].leading_reencode,
            TimeRange::new(
                TimestampUs::from_micros(6_200_000),
                TimestampUs::from_micros(7_500_000)
            )
        );
        assert!(plans[2].stream_copy_body.is_none());
    }

    #[test]
    fn test_load_from_chapters_and_invert_undo() {
        let chapters = vec![
            Chapter {
                title: "Intro".into(),
                start: TimestampUs::ZERO,
                end: TimestampUs::from_micros(3_000_000),
            },
            Chapter {
                title: "Main".into(),
                start: TimestampUs::from_micros(3_000_000),
                end: TimestampUs::from_micros(10_000_000),
            },
        ];
        let mut cuts = CutList::new(TimestampUs::from_micros(10_000_000));
        cuts.load_from_chapters(&chapters).unwrap();
        assert_eq!(cuts.segments().len(), 2);
        assert_eq!(cuts.segments()[0].label, "Intro");
        assert_eq!(cuts.segments()[1].label, "Main");

        cuts.invert_enabled();
        assert!(cuts.segments().iter().all(|s| !s.enabled));
        assert!(cuts.undo());
        assert!(cuts.segments().iter().all(|s| s.enabled));
        assert!(cuts.undo());
        assert_eq!(cuts.segments().len(), 1);
    }

    #[test]
    fn test_smart_cut_rejects_mid_gop_stream_copy_near_end_keyframe() {
        let keyframes = KeyframeIndex::from_unsorted(vec![
            TimestampUs::ZERO,
            TimestampUs::from_micros(2_000_000),
        ]);
        // Segment starts 3ms before keyframe 2.0s and ends at 1.999s (BEFORE keyframe 2.0s!).
        // Must NOT produce a pure stream copy starting at non-keyframe 1.997s.
        let seg = Segment {
            id: 1,
            start: TimestampUs::from_micros(1_997_000),
            end: TimestampUs::from_micros(1_999_000),
            label: "Tail".into(),
            enabled: true,
        };
        let plan = plan_smart_cut_segment(&seg, &keyframes);
        assert!(
            plan.leading_reencode.is_some(),
            "segment ending before next keyframe must re-encode instead of mid-GOP stream copy"
        );
        assert!(plan.stream_copy_body.is_none());
    }

    #[test]
    fn test_project_v1_preserves_snap_mode_and_sanitizes_zero_duration() {
        let v1_json = r#"{
            "version": 1,
            "media_path": "demo.mp4",
            "snap_mode": "Exact",
            "selected_streams": [0, 1],
            "cut_list": {
                "duration": 0,
                "segments": [],
                "active_segment_id": null,
                "next_id": 0
            }
        }"#;
        let bom_prefixed = format!("\u{FEFF}{v1_json}");
        let proj = ProjectFile::from_json(&bom_prefixed).unwrap();
        assert_eq!(proj.cut_mode, CutMode::KeyframeSnap(SnapMode::Exact));
        assert!(proj.cut_list.duration().0 >= 1);
        assert_eq!(proj.cut_list.segments().len(), 1);
    }

    #[test]
    fn test_exclude_ranges_carves_middle_edges_and_undoes_cleanly() {
        let mut cuts = CutList::new(TimestampUs::from_millis(10_000));
        // Carve middle [2s, 4s] and trailing [8s, 10s] in one undoable edit.
        let carved = cuts.exclude_ranges(&[
            TimeRange::new(
                TimestampUs::from_millis(2_000),
                TimestampUs::from_millis(4_000),
            )
            .unwrap(),
            TimeRange::new(
                TimestampUs::from_millis(8_000),
                TimestampUs::from_millis(10_000),
            )
            .unwrap(),
        ]);
        assert_eq!(carved, 1);
        assert_eq!(cuts.segments().len(), 2);
        assert_eq!(cuts.segments()[0].start, TimestampUs::ZERO);
        assert_eq!(cuts.segments()[0].end, TimestampUs::from_millis(2_000));
        assert_eq!(cuts.segments()[1].start, TimestampUs::from_millis(4_000));
        assert_eq!(cuts.segments()[1].end, TimestampUs::from_millis(8_000));

        // Trying to exclude the entire timeline is refused to preserve the >=1 segment invariant.
        let full = cuts.exclude_ranges(&[TimeRange::new(
            TimestampUs::ZERO,
            TimestampUs::from_millis(10_000),
        )
        .unwrap()]);
        assert_eq!(full, 0);
        assert_eq!(cuts.segments().len(), 2);

        // Undo restores the original 0..10s segment.
        assert_eq!(cuts.undo_label(), Some("Cut Transcript Range"));
        assert!(cuts.undo());
        assert_eq!(cuts.redo_label(), Some("Cut Transcript Range"));
        assert_eq!(cuts.segments().len(), 1);
        assert_eq!(cuts.segments()[0].end, TimestampUs::from_millis(10_000));
    }

    #[test]
    fn test_preview_kept_target_and_step_active_segment() {
        let mut cuts = CutList::new(TimestampUs::from_millis(10_000));
        let seg2 = cuts.split_at(TimestampUs::from_millis(3_000)).unwrap();
        let seg3 = cuts.split_at(TimestampUs::from_millis(6_000)).unwrap();
        // Disable middle segment [3s..6s] so kept clips are [0..3s] and [6..10s].
        cuts.toggle_segment(seg2).unwrap();

        assert_eq!(
            cuts.preview_kept_target(TimestampUs::from_millis(1_500)),
            PreviewCutsAction::KeepPlaying
        );
        assert_eq!(
            cuts.preview_kept_target(TimestampUs::from_millis(3_000)),
            PreviewCutsAction::JumpTo(TimestampUs::from_millis(6_000))
        );
        assert_eq!(
            cuts.preview_kept_target(TimestampUs::from_millis(4_500)),
            PreviewCutsAction::JumpTo(TimestampUs::from_millis(6_000))
        );
        assert_eq!(
            cuts.preview_kept_target(TimestampUs::from_millis(7_500)),
            PreviewCutsAction::KeepPlaying
        );
        assert_eq!(
            cuts.preview_kept_target(TimestampUs::from_millis(10_000)),
            PreviewCutsAction::StopAtEnd(TimestampUs::from_millis(10_000))
        );

        // Step active segment forward & backward wraps cleanly.
        assert_eq!(cuts.active_segment_id(), Some(seg3));
        assert_eq!(cuts.step_active_segment(1), Some(TimestampUs::ZERO));
        assert_eq!(
            cuts.step_active_segment(-1),
            Some(TimestampUs::from_millis(6_000))
        );
    }

    #[test]
    fn test_reorder_segments_preserves_export_order_and_undoes() {
        let mut cuts = CutList::new(TimestampUs::from_millis(9_000));
        let seg2 = cuts.split_at(TimestampUs::from_millis(3_000)).unwrap();
        let seg3 = cuts.split_at(TimestampUs::from_millis(6_000)).unwrap();
        assert!(!cuts.move_segment_down(seg3));
        assert!(cuts.move_segment_up(seg3));
        assert!(cuts.move_segment_up(seg3));
        assert!(!cuts.move_segment_up(seg3));

        // Segment 3 [6s..9s] is now first in both segments() and effective_cut_ranges()!
        let ids: Vec<u64> = cuts.segments().iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![seg3, 1, seg2]);
        let eff = cuts.effective_cut_ranges(&KeyframeIndex::default(), SnapMode::Exact);
        assert_eq!(eff[0].source_id, seg3);
        assert_eq!(eff[0].effective_start, TimestampUs::from_millis(6_000));
        assert_eq!(eff[1].source_id, 1);

        // sanitize_for_duration preserves non-linear order on project reload.
        cuts.sanitize_for_duration(TimestampUs::from_millis(9_000));
        assert_eq!(cuts.segments()[0].id, seg3);

        // Undo restores previous order cleanly with label "Reorder Clip".
        assert_eq!(cuts.undo_label(), Some("Reorder Clip"));
        assert!(cuts.undo());
        assert_eq!(cuts.segments()[1].id, seg3);
    }

    #[test]
    fn test_format_segment_filename_templates_and_sanitization() {
        let name = format_segment_filename(
            "{name}_seg{num}_{label}",
            "demo",
            2,
            "Epic Clutch: 1v4!",
            TimestampUs::from_millis(12_000),
            TimestampUs::from_millis(34_000),
            "mp4",
        );
        assert_eq!(name, "demo_seg02_Epic_Clutch_1v4.mp4");

        // Empty label collapses cleanly without ugly trailing underscores.
        let empty_lbl = format_segment_filename(
            "{name}_seg{num}_{label}",
            "demo",
            1,
            "   ",
            TimestampUs::ZERO,
            TimestampUs::from_millis(5_000),
            "mkv",
        );
        assert_eq!(empty_lbl, "demo_seg01.mkv");

        // Custom start/end token template with path traversal sanitized away.
        let custom = format_segment_filename(
            "../{num}-{label}_{start}_to_{end}",
            "clip",
            3,
            "Boss Fight",
            TimestampUs::from_millis(65_000),
            TimestampUs::from_millis(125_000),
            "mp4",
        );
        assert_eq!(custom, "03-Boss_Fight_01m05s_to_02m05s.mp4");
        assert!(!custom.contains('/'));
        assert!(!custom.contains(".."));
    }

    #[test]
    fn test_auto_split_by_duration_n_parts_and_max_size_mb() {
        let dur = TimestampUs::from_millis(120_000); // 2 minutes
        let mut cuts = CutList::new(dur);

        // Fixed 45s chunks => 45s, 45s, 30s (3 parts, gapless).
        let n = cuts
            .split_by_fixed_duration(TimestampUs::from_millis(45_000))
            .unwrap();
        assert_eq!(n, 3);
        assert_eq!(cuts.segments()[0].start, TimestampUs::ZERO);
        assert_eq!(cuts.segments()[0].end, TimestampUs::from_millis(45_000));
        assert_eq!(cuts.segments()[2].start, TimestampUs::from_millis(90_000));
        assert_eq!(cuts.segments()[2].end, dur);
        assert_eq!(cuts.undo_label(), Some("Split by Duration"));

        // Split into 4 equal parts (30s each).
        assert_eq!(cuts.split_into_n_parts(4).unwrap(), 4);
        assert_eq!(cuts.segments()[1].start, TimestampUs::from_millis(30_000));
        assert_eq!(cuts.segments()[1].end, TimestampUs::from_millis(60_000));
        assert_eq!(cuts.segments()[3].end, dur);

        // Split 28 MB file into <10 MB chunks (~9.5 MB effective target -> 3 parts).
        assert_eq!(cuts.split_by_max_size_mb(28 * 1024 * 1024, 10).unwrap(), 3);
        assert_eq!(cuts.undo_label(), Some("Split by Size"));
        assert_eq!(cuts.segments().len(), 3);
        assert!(cuts.undo());
        assert_eq!(cuts.segments().len(), 4);
    }

    #[test]
    fn test_nonlinear_add_segment_multi_step_move_dup_ids_and_windows_reserved() {
        let mut cuts = CutList::new(TimestampUs::from_millis(9_000));
        let s2 = cuts.split_at(TimestampUs::from_millis(3_000)).unwrap();
        let s3 = cuts.split_at(TimestampUs::from_millis(6_000)).unwrap();

        // Multi-step move_segment(-2) shifts s3 to index 0, keeping [s3, 1, s2] (NOT swap -> [s3, s2, 1]).
        assert!(cuts.move_segment(s3, -2));
        let ids: Vec<u64> = cuts.segments().iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![s3, 1, s2]);

        // Adding a new segment preserves existing custom non-linear order instead of re-sorting.
        let s4 = cuts
            .add_segment(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(2_000),
                "Highlight",
            )
            .unwrap();
        let ids_after_add: Vec<u64> = cuts.segments().iter().map(|s| s.id).collect();
        assert_eq!(ids_after_add, vec![s3, 1, s2, s4]);

        // Duplicate segment IDs loaded from JSON are deduplicated on sanitize.
        let dup_json = r#"{
            "version": 2,
            "media_path": "demo.mp4",
            "selected_streams": [0],
            "cut_list": {
                "duration": 10000000,
                "segments": [
                    {"id": 5, "start": 0, "end": 5000000, "label": "A", "enabled": true},
                    {"id": 5, "start": 5000000, "end": 10000000, "label": "B", "enabled": true}
                ],
                "active_segment_id": 5,
                "next_id": 6
            }
        }"#;
        let proj = ProjectFile::from_json(dup_json).unwrap();
        assert_ne!(
            proj.cut_list.segments()[0].id,
            proj.cut_list.segments()[1].id
        );

        // Windows reserved device names are safely prefixed.
        let reserved = format_segment_filename(
            "{label}",
            "demo",
            1,
            "CON",
            TimestampUs::ZERO,
            TimestampUs::from_millis(1_000),
            "mp4",
        );
        assert_eq!(reserved, "clip_CON.mp4");

        // Invalid inverted segment in plan_smart_cut_segment produces empty plan.
        let inv = Segment {
            id: 99,
            start: TimestampUs::from_millis(2_002),
            end: TimestampUs::from_millis(2_000),
            label: "Bad".into(),
            enabled: true,
        };
        let kfs = KeyframeIndex::from_unsorted(vec![TimestampUs::from_millis(1_999)]);
        let plan = plan_smart_cut_segment(&inv, &kfs);
        assert!(plan.leading_reencode.is_none());
        assert!(plan.stream_copy_body.is_none());
    }
}
