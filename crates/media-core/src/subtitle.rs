use crate::time::{TimeRange, TimestampUs};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use thiserror::Error;

const MAX_SUBTITLE_UNDO: usize = 200;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SubtitleError {
    #[error("subtitle cue {0} not found")]
    CueNotFound(u64),
    #[error("invalid cue timing: start ({start}) must be strictly less than end ({end})")]
    InvalidTiming {
        start: TimestampUs,
        end: TimestampUs,
    },
    #[error("failed to parse subtitle file: {0}")]
    Parse(String),
    #[error("cannot split cue {0} at {1}: split point must fall strictly inside the cue")]
    InvalidSplitPoint(u64, TimestampUs),
    #[error("no next cue available to merge with cue {0}")]
    NoNextCueToMerge(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CaptionPosition {
    Top,
    Middle,
    #[default]
    Bottom,
}

impl CaptionPosition {
    pub const ALL: &'static [Self] = &[Self::Top, Self::Middle, Self::Bottom];

    pub fn label(self) -> &'static str {
        match self {
            Self::Top => "Top",
            Self::Middle => "Mid",
            Self::Bottom => "Bot",
        }
    }

    pub fn ass_alignment(self) -> u8 {
        match self {
            Self::Top => 8,
            Self::Middle => 5,
            Self::Bottom => 2,
        }
    }
}

/// User-editable ASS & WYSIWYG caption style configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomCaptionStyle {
    pub font_name: String,
    /// ASS font size in 1080p coordinates (`34..=96`, default `60`).
    pub font_size: u16,
    /// Primary text RGB color (`[R, G, B]`).
    pub primary_rgb: [u8; 3],
    /// Outline / border RGB color (`[R, G, B]`).
    pub outline_rgb: [u8; 3],
    /// Outline thickness (`0..=8`, default `3`).
    pub outline_width: u8,
    pub bold: bool,
    /// Uses ASS `BorderStyle=3` translucent pill box when true.
    pub background_box: bool,
    pub position: CaptionPosition,
    /// Vertical safe margin in 1080p pixels (`20..=260`, default `64`).
    pub margin_v: u16,
}

impl Default for CustomCaptionStyle {
    fn default() -> Self {
        Self {
            font_name: "Arial".to_string(),
            font_size: 60,
            primary_rgb: [255, 255, 255],
            outline_rgb: [12, 14, 18],
            outline_width: 3,
            bold: true,
            background_box: false,
            position: CaptionPosition::Bottom,
            margin_v: 64,
        }
    }
}

impl CustomCaptionStyle {
    pub const FONTS: &'static [&'static str] =
        &["Arial", "Segoe UI", "Impact", "Consolas", "Georgia"];

    pub const COLOR_SWATCHES: &'static [(&'static str, [u8; 3])] = &[
        ("White", [255, 255, 255]),
        ("Gold", [255, 230, 36]),
        ("Teal", [36, 218, 198]),
        ("Coral", [255, 112, 118]),
        ("Ice", [110, 196, 255]),
    ];

    pub fn next_font(&self) -> String {
        let idx = Self::FONTS
            .iter()
            .position(|&f| f.eq_ignore_ascii_case(&self.font_name))
            .map(|i| (i + 1) % Self::FONTS.len())
            .unwrap_or(0);
        Self::FONTS[idx].to_string()
    }

    pub fn to_ass_style_line(&self) -> String {
        let font = self
            .font_name
            .replace([',', '\r', '\n'], "")
            .trim()
            .to_string();
        let font = if font.is_empty() { "Arial" } else { &font };
        let size = self.font_size.clamp(34, 96);
        let [pr, pg, pb] = self.primary_rgb;
        let [or, og, ob] = self.outline_rgb;
        // ASS colors are `&HAABBGGRR` (little-endian BGR with leading alpha).
        let primary_ass = format!("&H00{pb:02X}{pg:02X}{pr:02X}");
        let outline_ass = if self.background_box {
            format!("&H90{ob:02X}{og:02X}{or:02X}")
        } else {
            format!("&H00{ob:02X}{og:02X}{or:02X}")
        };
        let back_ass = format!("&H90{ob:02X}{og:02X}{or:02X}");
        let bold = if self.bold { -1 } else { 0 };
        let border_style = if self.background_box { 3 } else { 1 };
        let outline = if self.background_box {
            (self.outline_width.max(4) as f32).min(12.0)
        } else {
            self.outline_width.min(8) as f32
        };
        let shadow = if self.background_box { 0.0 } else { 1.5 };
        let align = self.position.ass_alignment();
        let mv = self.margin_v.clamp(20, 260);
        format!(
            "Style: Default,{font},{size},{primary_ass},&H00FFFFFF,{outline_ass},{back_ass},{bold},0,0,0,100,100,0,0,{border_style},{outline:.1},{shadow:.1},{align},48,48,{mv},1"
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CaptionStylePreset {
    #[default]
    BroadcastClean,
    /// Large uppercase bold yellow with thick stroke & elevated Shorts/Reels safe margin.
    ShortsBoldYellow,
    /// Word-by-word animated `\kf` karaoke highlight fill (teal/yellow active sweep).
    KaraokeHighlight,
    /// Clean monospace translucent dark pill box ideal for coding tutorials & demos.
    MinimalMono,
    /// User-customized font, size, color, outline, box, and vertical position.
    Custom,
}

impl CaptionStylePreset {
    pub const ALL: &'static [Self] = &[
        Self::BroadcastClean,
        Self::ShortsBoldYellow,
        Self::KaraokeHighlight,
        Self::MinimalMono,
        Self::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::BroadcastClean => "Broadcast",
            Self::ShortsBoldYellow => "Shorts Yellow",
            Self::KaraokeHighlight => "Karaoke",
            Self::MinimalMono => "Mono Box",
            Self::Custom => "Custom",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::BroadcastClean => "Clean white broadcast captions with subtle dark outline.",
            Self::ShortsBoldYellow => {
                "Bold uppercase gold-yellow captions with thick outline positioned in Shorts/Reels safe area."
            }
            Self::KaraokeHighlight => {
                "Word-by-word animated ASS karaoke highlight sweep across each spoken line."
            }
            Self::MinimalMono => {
                "Monospace white text on a crisp dark translucent pill background."
            }
            Self::Custom => {
                "Custom font, size, color, outline thickness, background box, and Top/Mid/Bottom alignment."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SubtitleFormat {
    #[default]
    Srt,
    Vtt,
    Ass,
}

impl SubtitleFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Vtt => "vtt",
            Self::Ass => "ass",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "srt" => Some(Self::Srt),
            "vtt" => Some(Self::Vtt),
            "ass" | "ssa" => Some(Self::Ass),
            _ => None,
        }
    }

    pub fn detect(content: &str, path: Option<&Path>) -> Self {
        if let Some(p) = path
            && let Some(fmt) = Self::from_path(p)
        {
            return fmt;
        }
        let cleaned = content.trim_start_matches('\u{FEFF}').trim_start();
        if cleaned.starts_with("WEBVTT") {
            Self::Vtt
        } else if cleaned.contains("[Script Info]") || cleaned.contains("[Events]") {
            Self::Ass
        } else {
            Self::Srt
        }
    }
}

/// Exact word-level timestamp produced by Whisper (`-ojf`) or manual alignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WordTiming {
    pub start: TimestampUs,
    pub end: TimestampUs,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleCue {
    pub id: u64,
    pub start: TimestampUs,
    pub end: TimestampUs,
    pub text: String,
    #[serde(default)]
    pub style: Option<String>,
    /// Optional per-word timings from Whisper (`--output-json-full`) for exact karaoke sync.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<WordTiming>,
    /// Optional secondary language translation line for bilingual editing & dual-track export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
}

impl SubtitleCue {
    pub const fn duration(&self) -> TimestampUs {
        TimestampUs(self.end.0.saturating_sub(self.start.0))
    }

    /// Returns the active spoken word index at `playhead` using exact Whisper word timings
    /// when available, or falling back to proportional word progress.
    /// Returns `None` when `playhead` falls outside `[self.start, self.end)`.
    pub fn active_word_index_at(&self, playhead: TimestampUs) -> Option<usize> {
        if playhead < self.start || playhead >= self.end {
            return None;
        }
        if !self.words.is_empty() {
            if playhead < self.words[0].start {
                return Some(0);
            }
            let idx = self.words.partition_point(|w| w.start <= playhead);
            return Some(idx.saturating_sub(1));
        }
        let word_count = visible_word_count_of(&self.text);
        if word_count == 0 {
            return None;
        }
        let dur = self.duration().0.max(1) as f64;
        let frac = (playhead.0.saturating_sub(self.start.0) as f64 / dur).clamp(0.0, 0.9999);
        Some(((frac * word_count as f64) as usize).min(word_count - 1))
    }

    /// Visible character count ignoring HTML (`<i>`) and ASS override (`{\an8}`) tags and newlines.
    pub fn visible_char_count(&self) -> usize {
        visible_char_count_of(&self.text)
    }

    /// Characters per second (CPS) reading speed metric.
    pub fn cps(&self) -> f32 {
        let chars = self.visible_char_count();
        if chars == 0 {
            return 0.0;
        }
        let secs = self.duration().as_secs_f64();
        if secs <= 0.001 {
            return f32::INFINITY;
        }
        (chars as f64 / secs) as f32
    }

    pub fn line_count(&self) -> usize {
        if self.text.trim().is_empty() {
            0
        } else {
            self.text.lines().count()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SubtitleLintConfig {
    pub max_cps: f32,
    pub min_duration: TimestampUs,
    pub max_duration: TimestampUs,
    pub max_lines: usize,
}

impl Default for SubtitleLintConfig {
    fn default() -> Self {
        Self {
            max_cps: 20.0,
            min_duration: TimestampUs::from_millis(500),
            max_duration: TimestampUs::from_millis(7_000),
            max_lines: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SubtitleIssueKind {
    InvalidTiming,
    EmptyText,
    Overlap { next_cue_id: u64, overlap_us: i64 },
    HighCps { cps: f32 },
    TooShort { duration: TimestampUs },
    TooLong { duration: TimestampUs },
    TooManyLines { lines: usize },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleIssue {
    pub cue_id: u64,
    pub kind: SubtitleIssueKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SubtitleUndoOp {
    /// Restores a single modified cue in-place (text, timing, translation).
    ReplaceCue { prev: SubtitleCue },
    /// Removes a newly added cue (undo of `add_cue` / redo of `delete_cue`).
    RemoveAdded { cue_id: u64 },
    /// Re-inserts a deleted cue (undo of `delete_cue` / redo of `add_cue`).
    RestoreDeleted { cue: SubtitleCue },
    /// Replaces two cues with one original cue (undo of `split_cue_at` / redo of `merge_with_next`).
    ReplaceTwoWithOne {
        remove_ids: [u64; 2],
        insert: SubtitleCue,
    },
    /// Replaces one cue with two original cues (undo of `merge_with_next` / redo of `split_cue_at`).
    ReplaceOneWithTwo {
        remove_id: u64,
        insert: [SubtitleCue; 2],
    },
    /// Restores text + word timings for only the subset of cues modified by a bulk text edit.
    RestoreTexts {
        entries: Vec<(u64, String, Vec<WordTiming>)>,
    },
    /// Restores translations for only the subset of cues modified by translation import.
    RestoreTranslations { entries: Vec<(u64, Option<String>)> },
    /// Full cue list snapshot for global/structural transforms or pre-drag checkpoints.
    FullSnapshot { cues: Vec<SubtitleCue> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SubtitleUndoEntry {
    op: SubtitleUndoOp,
    prev_active_cue_id: Option<u64>,
    prev_next_id: u64,
    action_label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub format: SubtitleFormat,
    pub title: Option<String>,
    pub language: Option<String>,
    cues: Vec<SubtitleCue>,
    active_cue_id: Option<u64>,
    next_id: u64,
    #[serde(skip)]
    max_cue_duration_us: i64,
    #[serde(skip)]
    undo_stack: VecDeque<SubtitleUndoEntry>,
    #[serde(skip)]
    redo_stack: Vec<SubtitleUndoEntry>,
}

impl Default for SubtitleTrack {
    fn default() -> Self {
        Self::new(SubtitleFormat::Srt)
    }
}

impl SubtitleTrack {
    pub fn new(format: SubtitleFormat) -> Self {
        Self {
            format,
            title: None,
            language: None,
            cues: Vec::new(),
            active_cue_id: None,
            next_id: 1,
            max_cue_duration_us: 0,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Clones cues and track metadata without copying undo/redo history stacks.
    pub fn clone_without_history(&self) -> Self {
        Self {
            format: self.format,
            title: self.title.clone(),
            language: self.language.clone(),
            cues: self.cues.clone(),
            active_cue_id: self.active_cue_id,
            next_id: self.next_id,
            max_cue_duration_us: self.max_cue_duration_us,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn cues(&self) -> &[SubtitleCue] {
        &self.cues
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn active_cue_id(&self) -> Option<u64> {
        self.active_cue_id
    }

    pub fn active_cue(&self) -> Option<&SubtitleCue> {
        let id = self.active_cue_id?;
        self.cues.iter().find(|c| c.id == id)
    }

    pub fn set_active_cue(&mut self, id: Option<u64>) {
        self.active_cue_id = id;
    }

    /// Returns a tight slice of cues that may overlap `[start, end]` in O(log N) time
    /// using sorted cue starts and the cached maximum cue duration.
    pub fn cues_in_window(&self, start: TimestampUs, end: TimestampUs) -> &[SubtitleCue] {
        if self.cues.is_empty() || end < start {
            return &[];
        }
        let end_idx = self.cues.partition_point(|c| c.start <= end);
        if end_idx == 0 {
            return &[];
        }
        let start_idx = if self.max_cue_duration_us > 0 {
            let lower = TimestampUs(start.0.saturating_sub(self.max_cue_duration_us));
            self.cues[..end_idx].partition_point(|c| c.start < lower)
        } else {
            0
        };
        &self.cues[start_idx..end_idx]
    }

    /// Zero-allocation iterator over all cues visible at `playhead` in O(log N + k) time.
    pub fn active_cues_iter_at(&self, playhead: TimestampUs) -> impl Iterator<Item = &SubtitleCue> {
        self.cues_in_window(playhead, playhead)
            .iter()
            .filter(move |c| c.start <= playhead && playhead < c.end)
    }

    /// Returns all cues visible at `playhead` in O(log N + k) time using sorted cue starts
    /// and the cached maximum cue duration (exact even with overlapping multi-speaker cues).
    pub fn active_cues_at(&self, playhead: TimestampUs) -> Vec<&SubtitleCue> {
        self.active_cues_iter_at(playhead).collect()
    }

    fn push_undo_op(&mut self, op: SubtitleUndoOp, action_label: &'static str) {
        self.push_undo_entry(SubtitleUndoEntry {
            op,
            prev_active_cue_id: self.active_cue_id,
            prev_next_id: self.next_id,
            action_label,
        });
    }

    fn push_undo_entry(&mut self, entry: SubtitleUndoEntry) {
        if self.undo_stack.len() >= MAX_SUBTITLE_UNDO {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(entry);
        self.redo_stack.clear();
    }

    fn push_full_undo_labeled(&mut self, label: &'static str) {
        let cues = self.cues.clone();
        self.push_undo_op(SubtitleUndoOp::FullSnapshot { cues }, label);
    }

    /// Saves a single explicit undo checkpoint (used before starting a continuous timeline cue drag).
    pub fn push_undo_checkpoint(&mut self) {
        self.push_full_undo_labeled("Drag Cue Timing");
    }

    pub fn undo_label(&self) -> Option<&'static str> {
        self.undo_stack.back().map(|s| s.action_label)
    }

    pub fn redo_label(&self) -> Option<&'static str> {
        self.redo_stack.last().map(|s| s.action_label)
    }

    /// Undoably clears all cues from this track.
    pub fn clear(&mut self) {
        if self.cues.is_empty() {
            return;
        }
        let prev_active = self.active_cue_id;
        let prev_next = self.next_id;
        let old_cues = std::mem::take(&mut self.cues);
        self.push_undo_entry(SubtitleUndoEntry {
            op: SubtitleUndoOp::FullSnapshot { cues: old_cues },
            prev_active_cue_id: prev_active,
            prev_next_id: prev_next,
            action_label: "Clear Subtitles",
        });
        self.active_cue_id = None;
        self.max_cue_duration_us = 0;
    }

    /// Sanitizes cues, ordering, duplicate IDs, word bounds, and `next_id` after deserialization.
    pub fn sanitize(&mut self) {
        self.cues.retain(|c| c.start.0 >= 0 && c.end > c.start);
        let mut max_id = self.cues.iter().map(|c| c.id).max().unwrap_or(0);
        let mut seen = HashSet::with_capacity(self.cues.len());
        for cue in &mut self.cues {
            if cue.id == 0 || !seen.insert(cue.id) {
                max_id = max_id.saturating_add(1).max(1);
                cue.id = max_id;
                seen.insert(cue.id);
            }
            clamp_words_to_bounds(&mut cue.words, cue.start, cue.end);
        }
        self.sort_cues();
        self.next_id = self.next_id.max(max_id.saturating_add(1)).max(1);
        if self
            .active_cue_id
            .is_none_or(|aid| !self.cues.iter().any(|c| c.id == aid))
        {
            self.active_cue_id = self.cues.first().map(|c| c.id);
        }
    }

    fn recompute_max_duration(&mut self) {
        self.max_cue_duration_us = self
            .cues
            .iter()
            .map(|c| c.duration().0.max(0))
            .max()
            .unwrap_or(0);
    }

    fn insert_cue_sorted(&mut self, cue: SubtitleCue) {
        let key = (cue.start, cue.end, cue.id);
        let dur = cue.duration().0.max(0);
        let pos = self.cues.partition_point(|c| (c.start, c.end, c.id) <= key);
        self.cues.insert(pos, cue);
        if dur > self.max_cue_duration_us {
            self.max_cue_duration_us = dur;
        }
    }

    fn apply_undo_entry(&mut self, entry: SubtitleUndoEntry) -> SubtitleUndoEntry {
        let cur_active = self.active_cue_id;
        let cur_next = self.next_id;
        let label = entry.action_label;

        let inverse_op = match entry.op {
            SubtitleUndoOp::ReplaceCue { prev } => {
                if let Some(idx) = self.cues.iter().position(|c| c.id == prev.id) {
                    let old_dur = self.cues[idx].duration().0.max(0);
                    let new_dur = prev.duration().0.max(0);
                    let current = std::mem::replace(&mut self.cues[idx], prev);
                    self.reposition_if_unsorted(idx);
                    if new_dur > self.max_cue_duration_us {
                        self.max_cue_duration_us = new_dur;
                    } else if old_dur >= self.max_cue_duration_us && new_dur < old_dur {
                        self.recompute_max_duration();
                    }
                    SubtitleUndoOp::ReplaceCue { prev: current }
                } else {
                    let fallback = self.cues.clone();
                    self.insert_cue_sorted(prev);
                    SubtitleUndoOp::FullSnapshot { cues: fallback }
                }
            }
            SubtitleUndoOp::RemoveAdded { cue_id } => {
                if let Some(idx) = self.cues.iter().position(|c| c.id == cue_id) {
                    let removed = self.cues.remove(idx);
                    if removed.duration().0 >= self.max_cue_duration_us {
                        self.recompute_max_duration();
                    }
                    SubtitleUndoOp::RestoreDeleted { cue: removed }
                } else {
                    SubtitleUndoOp::FullSnapshot {
                        cues: self.cues.clone(),
                    }
                }
            }
            SubtitleUndoOp::RestoreDeleted { cue } => {
                let cue_id = cue.id;
                self.insert_cue_sorted(cue);
                SubtitleUndoOp::RemoveAdded { cue_id }
            }
            SubtitleUndoOp::ReplaceTwoWithOne { remove_ids, insert } => {
                let mut removed: Vec<SubtitleCue> = Vec::with_capacity(2);
                for rid in remove_ids {
                    if let Some(idx) = self.cues.iter().position(|c| c.id == rid) {
                        removed.push(self.cues.remove(idx));
                    }
                }
                let insert_id = insert.id;
                self.insert_cue_sorted(insert);
                self.recompute_max_duration();
                if removed.len() == 2 {
                    let mut it = removed.into_iter();
                    let first = it.next().unwrap();
                    let second = it.next().unwrap();
                    SubtitleUndoOp::ReplaceOneWithTwo {
                        remove_id: insert_id,
                        insert: [first, second],
                    }
                } else {
                    SubtitleUndoOp::FullSnapshot {
                        cues: self.cues.clone(),
                    }
                }
            }
            SubtitleUndoOp::ReplaceOneWithTwo { remove_id, insert } => {
                let removed = self
                    .cues
                    .iter()
                    .position(|c| c.id == remove_id)
                    .map(|idx| self.cues.remove(idx));
                let [c0, c1] = insert;
                let ids = [c0.id, c1.id];
                self.insert_cue_sorted(c0);
                self.insert_cue_sorted(c1);
                self.recompute_max_duration();
                if let Some(orig) = removed {
                    SubtitleUndoOp::ReplaceTwoWithOne {
                        remove_ids: ids,
                        insert: orig,
                    }
                } else {
                    SubtitleUndoOp::FullSnapshot {
                        cues: self.cues.clone(),
                    }
                }
            }
            SubtitleUndoOp::RestoreTexts { entries } => {
                let mut inv = Vec::with_capacity(entries.len());
                for (cid, prev_text, prev_words) in entries {
                    if let Some(cue) = self.cues.iter_mut().find(|c| c.id == cid) {
                        let cur_text = std::mem::replace(&mut cue.text, prev_text);
                        let cur_words = std::mem::replace(&mut cue.words, prev_words);
                        inv.push((cid, cur_text, cur_words));
                    }
                }
                SubtitleUndoOp::RestoreTexts { entries: inv }
            }
            SubtitleUndoOp::RestoreTranslations { entries } => {
                let mut inv = Vec::with_capacity(entries.len());
                for (cid, prev_tr) in entries {
                    if let Some(cue) = self.cues.iter_mut().find(|c| c.id == cid) {
                        let cur_tr = std::mem::replace(&mut cue.translation, prev_tr);
                        inv.push((cid, cur_tr));
                    }
                }
                SubtitleUndoOp::RestoreTranslations { entries: inv }
            }
            SubtitleUndoOp::FullSnapshot { cues } => {
                let prev = std::mem::replace(&mut self.cues, cues);
                self.recompute_max_duration();
                SubtitleUndoOp::FullSnapshot { cues: prev }
            }
        };

        self.active_cue_id = entry.prev_active_cue_id;
        self.next_id = entry.prev_next_id;

        SubtitleUndoEntry {
            op: inverse_op,
            prev_active_cue_id: cur_active,
            prev_next_id: cur_next,
            action_label: label,
        }
    }

    pub fn undo(&mut self) -> bool {
        if let Some(entry) = self.undo_stack.pop_back() {
            let redo_entry = self.apply_undo_entry(entry);
            self.redo_stack.push(redo_entry);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(entry) = self.redo_stack.pop() {
            let undo_entry = self.apply_undo_entry(entry);
            self.undo_stack.push_back(undo_entry);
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

    fn sort_cues(&mut self) {
        self.cues.sort_by_key(|c| (c.start, c.end, c.id));
        self.recompute_max_duration();
    }

    fn reposition_if_unsorted(&mut self, idx: usize) {
        let key = (self.cues[idx].start, self.cues[idx].end, self.cues[idx].id);
        let left_ok = idx == 0
            || (
                self.cues[idx - 1].start,
                self.cues[idx - 1].end,
                self.cues[idx - 1].id,
            ) <= key;
        let right_ok = idx + 1 >= self.cues.len()
            || key
                <= (
                    self.cues[idx + 1].start,
                    self.cues[idx + 1].end,
                    self.cues[idx + 1].id,
                );
        if !left_ok || !right_ok {
            let cue = self.cues.remove(idx);
            let pos = self.cues.partition_point(|c| (c.start, c.end, c.id) <= key);
            self.cues.insert(pos, cue);
        }
    }

    pub fn add_cue(
        &mut self,
        start: TimestampUs,
        end: TimestampUs,
        text: impl Into<String>,
    ) -> Result<u64, SubtitleError> {
        let s = TimestampUs(start.0.max(0));
        let e = TimestampUs(end.0.max(0));
        if e <= s {
            return Err(SubtitleError::InvalidTiming { start: s, end: e });
        }
        let id = self.next_id;
        self.push_undo_op(SubtitleUndoOp::RemoveAdded { cue_id: id }, "Add Cue");
        self.next_id += 1;
        self.insert_cue_sorted(SubtitleCue {
            id,
            start: s,
            end: e,
            text: text.into(),
            style: None,
            words: Vec::new(),
            translation: None,
        });
        self.active_cue_id = Some(id);
        Ok(id)
    }

    pub fn update_cue_text(
        &mut self,
        cue_id: u64,
        text: impl Into<String>,
    ) -> Result<(), SubtitleError> {
        let idx = self
            .cues
            .iter()
            .position(|c| c.id == cue_id)
            .ok_or(SubtitleError::CueNotFound(cue_id))?;
        let new_text = text.into();
        if self.cues[idx].text == new_text {
            return Ok(());
        }
        let prev = self.cues[idx].clone();
        self.push_undo_op(SubtitleUndoOp::ReplaceCue { prev }, "Edit Cue Text");
        self.cues[idx].text = new_text;
        // Invalidate stale word timings so karaoke exports & preview reflect the edited text.
        self.cues[idx].words.clear();
        Ok(())
    }

    pub fn set_cue_timing(
        &mut self,
        cue_id: u64,
        start: TimestampUs,
        end: TimestampUs,
    ) -> Result<(), SubtitleError> {
        self.set_cue_timing_inner(cue_id, start, end, true)
    }

    /// Updates cue timing without recording an undo snapshot (for smooth dragging after `push_undo_checkpoint`).
    pub fn set_cue_timing_no_undo(
        &mut self,
        cue_id: u64,
        start: TimestampUs,
        end: TimestampUs,
    ) -> Result<(), SubtitleError> {
        self.set_cue_timing_inner(cue_id, start, end, false)
    }

    fn set_cue_timing_inner(
        &mut self,
        cue_id: u64,
        start: TimestampUs,
        end: TimestampUs,
        record_undo: bool,
    ) -> Result<(), SubtitleError> {
        let s = TimestampUs(start.0.max(0));
        let e = TimestampUs(end.0.max(0));
        if e <= s {
            return Err(SubtitleError::InvalidTiming { start: s, end: e });
        }
        let idx = self
            .cues
            .iter()
            .position(|c| c.id == cue_id)
            .ok_or(SubtitleError::CueNotFound(cue_id))?;
        if self.cues[idx].start == s && self.cues[idx].end == e {
            return Ok(());
        }
        if record_undo {
            let prev = self.cues[idx].clone();
            self.push_undo_op(SubtitleUndoOp::ReplaceCue { prev }, "Edit Cue Timing");
        }
        let old_start = self.cues[idx].start;
        let old_end = self.cues[idx].end;
        let old_dur = old_end.0.saturating_sub(old_start.0).max(0);
        let new_dur = e.0.saturating_sub(s.0).max(0);

        self.cues[idx].start = s;
        self.cues[idx].end = e;
        if !self.cues[idx].words.is_empty() {
            remap_words_linearly(&mut self.cues[idx].words, old_start, old_end, s, e);
        }
        self.reposition_if_unsorted(idx);
        if new_dur > self.max_cue_duration_us {
            self.max_cue_duration_us = new_dur;
        } else if old_dur >= self.max_cue_duration_us && new_dur < old_dur {
            self.recompute_max_duration();
        }
        Ok(())
    }

    pub fn delete_cue(&mut self, cue_id: u64) -> Result<(), SubtitleError> {
        let idx = self
            .cues
            .iter()
            .position(|c| c.id == cue_id)
            .ok_or(SubtitleError::CueNotFound(cue_id))?;
        let prev_active = self.active_cue_id;
        let prev_next = self.next_id;
        let removed = self.cues.remove(idx);
        let removed_dur = removed.duration().0;
        self.push_undo_entry(SubtitleUndoEntry {
            op: SubtitleUndoOp::RestoreDeleted { cue: removed },
            prev_active_cue_id: prev_active,
            prev_next_id: prev_next,
            action_label: "Delete Cue",
        });
        if removed_dur >= self.max_cue_duration_us {
            self.recompute_max_duration();
        }
        if self.active_cue_id == Some(cue_id) {
            self.active_cue_id = self
                .cues
                .get(idx.min(self.cues.len().saturating_sub(1)))
                .map(|c| c.id);
        }
        Ok(())
    }

    /// Splits a cue at `split_at`, dividing its text near the split point (by word timings when
    /// available, otherwise near the midpoint word boundary).
    pub fn split_cue_at(
        &mut self,
        cue_id: u64,
        split_at: TimestampUs,
    ) -> Result<u64, SubtitleError> {
        let idx = self
            .cues
            .iter()
            .position(|c| c.id == cue_id)
            .ok_or(SubtitleError::CueNotFound(cue_id))?;
        let cue = &self.cues[idx];
        if split_at <= cue.start || split_at >= cue.end {
            return Err(SubtitleError::InvalidSplitPoint(cue_id, split_at));
        }

        let orig_cue = cue.clone();
        let orig_end = cue.end;
        let orig_style = cue.style.clone();

        let (left_text, right_text, left_words, right_words) = if !cue.words.is_empty() {
            let mut lw: Vec<WordTiming> = Vec::new();
            let mut rw: Vec<WordTiming> = Vec::new();
            for w in &cue.words {
                if w.start < split_at {
                    let mut c = w.clone();
                    c.end = c.end.min(split_at).max(c.start);
                    lw.push(c);
                } else {
                    let mut c = w.clone();
                    c.start = c.start.max(split_at).min(orig_end);
                    c.end = c.end.max(c.start).min(orig_end);
                    rw.push(c);
                }
            }
            if !lw.is_empty() && !rw.is_empty() {
                let lt = lw
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let rt = rw
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                (lt, rt, lw, rw)
            } else {
                // Split landed before the first word or after the last: keep text split clean
                // and drop stale word timings so text and karaoke never desync.
                let (lt, rt) = split_text_near_middle(&cue.text);
                (lt, rt, Vec::new(), Vec::new())
            }
        } else {
            let (lt, rt) = split_text_near_middle(&cue.text);
            (lt, rt, Vec::new(), Vec::new())
        };

        let (left_translation, right_translation) = match cue.translation.as_deref() {
            Some(tr) if !tr.trim().is_empty() => {
                let (lt, rt) = split_translation_near_middle(tr);
                (lt, rt)
            }
            _ => (None, None),
        };

        let new_id = self.next_id;
        self.push_undo_op(
            SubtitleUndoOp::ReplaceTwoWithOne {
                remove_ids: [cue_id, new_id],
                insert: orig_cue,
            },
            "Split Cue",
        );
        self.next_id += 1;

        self.cues[idx].end = split_at;
        self.cues[idx].text = left_text;
        self.cues[idx].words = left_words;
        self.cues[idx].translation = left_translation;
        self.cues.insert(
            idx + 1,
            SubtitleCue {
                id: new_id,
                start: split_at,
                end: orig_end,
                text: right_text,
                style: orig_style,
                words: right_words,
                translation: right_translation,
            },
        );
        self.sort_cues();
        self.active_cue_id = Some(new_id);
        Ok(new_id)
    }

    /// Merges `cue_id` with the immediately following cue.
    pub fn merge_with_next(&mut self, cue_id: u64) -> Result<(), SubtitleError> {
        let idx = self
            .cues
            .iter()
            .position(|c| c.id == cue_id)
            .ok_or(SubtitleError::CueNotFound(cue_id))?;
        if idx + 1 >= self.cues.len() {
            return Err(SubtitleError::NoNextCueToMerge(cue_id));
        }
        let orig_cur = self.cues[idx].clone();
        let orig_next = self.cues[idx + 1].clone();
        self.push_undo_op(
            SubtitleUndoOp::ReplaceOneWithTwo {
                remove_id: cue_id,
                insert: [orig_cur, orig_next],
            },
            "Merge Cues",
        );
        let next = self.cues.remove(idx + 1);
        let cur = &mut self.cues[idx];
        cur.end = cur.end.max(next.end);
        if !next.text.trim().is_empty() {
            if cur.text.trim().is_empty() {
                cur.text = next.text;
            } else {
                cur.text = format!("{}\n{}", cur.text.trim_end(), next.text.trim_start());
            }
        }
        // Only keep word timings if both cues carried them (or one had no words/text).
        if !cur.words.is_empty() && !next.words.is_empty() {
            cur.words.extend(next.words);
        } else if cur.words.is_empty() && next.words.is_empty() {
            // stays empty
        } else {
            cur.words.clear();
        }
        if let Some(nt) = next.translation.filter(|s| !s.trim().is_empty()) {
            match cur.translation.as_mut() {
                Some(ct) if !ct.trim().is_empty() => {
                    *ct = format!("{}\n{}", ct.trim_end(), nt.trim_start());
                }
                _ => cur.translation = Some(nt),
            }
        }
        if self.active_cue_id == Some(next.id) {
            self.active_cue_id = Some(cue_id);
        }
        self.sort_cues();
        Ok(())
    }

    /// Shifts every cue by `delta_us`, clamping to `>= 0` while preserving cue duration.
    pub fn shift_all(&mut self, delta_us: i64) {
        if delta_us == 0 || self.cues.is_empty() {
            return;
        }
        self.push_full_undo_labeled("Shift All Cues");
        for cue in &mut self.cues {
            let dur = cue.duration().0.max(1_000);
            let max_start = i64::MAX.saturating_sub(dur);
            let new_start = cue.start.0.saturating_add(delta_us).clamp(0, max_start);
            let actual_delta = new_start.saturating_sub(cue.start.0);
            let new_end = new_start.saturating_add(dur);
            cue.start = TimestampUs(new_start);
            cue.end = TimestampUs(new_end);
            for w in &mut cue.words {
                let ws = w
                    .start
                    .0
                    .saturating_add(actual_delta)
                    .clamp(new_start, new_end);
                let we = w
                    .end
                    .0
                    .saturating_add(actual_delta)
                    .max(ws.saturating_add(1_000))
                    .min(new_end)
                    .max(ws);
                w.start = TimestampUs(ws);
                w.end = TimestampUs(we);
            }
        }
        self.sort_cues();
    }

    /// Updates or clears the bilingual translation line for `cue_id`.
    pub fn update_cue_translation(
        &mut self,
        cue_id: u64,
        translation: Option<String>,
    ) -> Result<(), SubtitleError> {
        let idx = self
            .cues
            .iter()
            .position(|c| c.id == cue_id)
            .ok_or(SubtitleError::CueNotFound(cue_id))?;
        let cleaned = translation.and_then(|s| {
            let trimmed = s.trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        });
        if self.cues[idx].translation == cleaned {
            return Ok(());
        }
        let prev = self.cues[idx].clone();
        self.push_undo_op(SubtitleUndoOp::ReplaceCue { prev }, "Edit Translation");
        self.cues[idx].translation = cleaned;
        Ok(())
    }

    /// Returns true if any cue carries a bilingual translation string.
    pub fn has_translations(&self) -> bool {
        self.cues.iter().any(|c| {
            c.translation
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
        })
    }

    /// Aligns cues from a secondary subtitle track into `cue.translation` (by max temporal overlap,
    /// falling back to 1-to-1 order when cue counts match) in a single undoable edit.
    pub fn import_translations_from(&mut self, other: &SubtitleTrack) -> usize {
        if self.cues.is_empty() || other.cues.is_empty() {
            return 0;
        }
        let mut matched: Vec<Option<String>> = vec![None; self.cues.len()];
        let mut count = 0usize;
        for (i, cue) in self.cues.iter().enumerate() {
            let mut best_overlap: i64 = 0;
            let mut best_text: Option<&str> = None;
            for oc in other.cues_in_window(cue.start, cue.end) {
                let s = cue.start.max(oc.start);
                let e = cue.end.min(oc.end);
                let ov = e.0.saturating_sub(s.0);
                if ov > best_overlap {
                    best_overlap = ov;
                    best_text = Some(oc.text.trim());
                }
            }
            if best_text.is_none() && self.cues.len() == other.cues.len() {
                best_text = Some(other.cues[i].text.trim());
            }
            if let Some(txt) = best_text
                && !txt.is_empty()
            {
                matched[i] = Some(txt.to_string());
                count += 1;
            }
        }
        if count == 0 {
            return 0;
        }
        let mut undo_entries: Vec<(u64, Option<String>)> = Vec::with_capacity(count);
        for (cue, trans) in self.cues.iter_mut().zip(matched) {
            if let Some(t) = trans {
                let prev = cue.translation.replace(t);
                undo_entries.push((cue.id, prev));
            }
        }
        self.push_undo_op(
            SubtitleUndoOp::RestoreTranslations {
                entries: undo_entries,
            },
            "Import Translations",
        );
        count
    }

    /// Re-wraps overly long or >2-line cues into at most 2 balanced lines (`<= max_chars_per_line`,
    /// preferring punctuation breaks near the midpoint) in a single undoable edit.
    pub fn auto_balance_lines(&mut self, max_chars_per_line: usize) -> usize {
        let limit = max_chars_per_line.max(16);
        let mut undo_entries: Vec<(u64, String, Vec<WordTiming>)> = Vec::new();
        for cue in &mut self.cues {
            let balanced = balance_cue_lines(&cue.text, limit);
            if balanced != cue.text {
                let prev_text = std::mem::replace(&mut cue.text, balanced);
                let prev_words = cue.words.clone();
                undo_entries.push((cue.id, prev_text, prev_words));
            }
        }
        let changed = undo_entries.len();
        if changed == 0 {
            return 0;
        }
        self.push_undo_op(
            SubtitleUndoOp::RestoreTexts {
                entries: undo_entries,
            },
            "Auto-Balance Lines",
        );
        changed
    }

    /// Strips hearing-impaired / SDH annotations (`[MUSIC]`, `(sighs)`, `♪ ... ♪`) and removes
    /// cues that become empty in a single undoable edit. Returns `(modified_or_removed_count)`.
    pub fn strip_hearing_impaired(&mut self) -> usize {
        if self.cues.is_empty() {
            return 0;
        }
        let mut new_cues = Vec::with_capacity(self.cues.len());
        let mut changed = 0usize;
        for cue in &self.cues {
            let cleaned = strip_hi_annotations(&cue.text);
            if cleaned.is_empty() {
                changed += 1;
                continue;
            }
            if cleaned != cue.text {
                changed += 1;
                let mut cloned = cue.clone();
                cloned.text = cleaned;
                // Text changed: clear stale word timings so karaoke exports match cleaned text.
                cloned.words.clear();
                new_cues.push(cloned);
            } else {
                new_cues.push(cue.clone());
            }
        }
        if changed == 0 {
            return 0;
        }
        let prev_active = self.active_cue_id;
        let prev_next = self.next_id;
        let old_cues = std::mem::replace(&mut self.cues, new_cues);
        self.push_undo_entry(SubtitleUndoEntry {
            op: SubtitleUndoOp::FullSnapshot { cues: old_cues },
            prev_active_cue_id: prev_active,
            prev_next_id: prev_next,
            action_label: "Strip HI Tags",
        });
        if self
            .active_cue_id
            .is_some_and(|aid| !self.cues.iter().any(|c| c.id == aid))
        {
            self.active_cue_id = self.cues.first().map(|c| c.id);
        }
        self.recompute_max_duration();
        changed
    }

    /// Applies a 2-point linear time stretch + shift across every cue and word timing
    /// (`orig_a -> target_a`, `orig_b -> target_b`) to correct progressive drift.
    pub fn point_sync(
        &mut self,
        orig_a: TimestampUs,
        target_a: TimestampUs,
        orig_b: TimestampUs,
        target_b: TimestampUs,
    ) -> bool {
        let orig_span = orig_b.0.saturating_sub(orig_a.0);
        let target_span = target_b.0.saturating_sub(target_a.0);
        if self.cues.is_empty() || orig_span <= 0 || target_span <= 0 {
            return false;
        }
        let scale = target_span as f64 / orig_span as f64;
        if !scale.is_finite() || !(0.2..=5.0).contains(&scale) {
            return false;
        }
        let map_ts = |t: TimestampUs| -> TimestampUs {
            let delta = t.0.saturating_sub(orig_a.0) as f64;
            let mapped = target_a.0 as f64 + delta * scale;
            TimestampUs(mapped.round().clamp(0.0, (i64::MAX - 10_000) as f64) as i64)
        };
        self.push_full_undo_labeled("Point-Sync Subtitles");
        for cue in &mut self.cues {
            let new_start = map_ts(cue.start);
            let new_end = map_ts(cue.end).max(TimestampUs(new_start.0.saturating_add(10_000)));
            cue.start = new_start;
            cue.end = new_end;
            for w in &mut cue.words {
                let ws = map_ts(w.start).clamp(new_start, new_end);
                let we = map_ts(w.end)
                    .max(TimestampUs(ws.0.saturating_add(1_000)))
                    .clamp(ws, new_end);
                w.start = ws;
                w.end = we;
            }
        }
        self.sort_cues();
        true
    }

    /// Converts subtitle timestamps between frame rates (e.g. `23.976 -> 25.0` PAL speedup or
    /// `25.0 -> 23.976` NTSC slowdown) in a single undoable edit.
    pub fn convert_fps_drift(&mut self, src_fps: f64, dst_fps: f64) -> bool {
        if self.cues.is_empty()
            || !src_fps.is_finite()
            || !dst_fps.is_finite()
            || src_fps <= 0.0
            || dst_fps <= 0.0
            || (src_fps - dst_fps).abs() < 1e-6
        {
            return false;
        }
        let scale = src_fps / dst_fps;
        let max_safe = (i64::MAX - 10_000) as f64;
        self.push_full_undo_labeled("Convert Subtitle FPS");
        for cue in &mut self.cues {
            let new_start =
                TimestampUs(((cue.start.0 as f64) * scale).round().clamp(0.0, max_safe) as i64);
            let new_end =
                TimestampUs(((cue.end.0 as f64) * scale).round().clamp(0.0, max_safe) as i64)
                    .max(TimestampUs(new_start.0.saturating_add(10_000)));
            cue.start = new_start;
            cue.end = new_end;
            for w in &mut cue.words {
                let ws =
                    TimestampUs(((w.start.0 as f64) * scale).round().clamp(0.0, max_safe) as i64)
                        .clamp(new_start, new_end);
                let we =
                    TimestampUs(((w.end.0 as f64) * scale).round().clamp(0.0, max_safe) as i64)
                        .max(TimestampUs(ws.0.saturating_add(1_000)))
                        .clamp(ws, new_end);
                w.start = ws;
                w.end = we;
            }
        }
        self.sort_cues();
        true
    }

    /// Automatically resolves overlapping cue timings cleanly (including 3+ identical-start runs)
    /// in a single undoable operation.
    pub fn fix_overlaps(&mut self) -> usize {
        if self.cues.len() < 2 {
            return 0;
        }
        let mut sorted = self.cues.clone();
        sorted.sort_by_key(|c| (c.start, c.end, c.id));
        let mut fixed = 0usize;
        let max_passes = sorted.len().saturating_add(2);

        for _ in 0..max_passes {
            let mut pass_changes = 0usize;
            let len = sorted.len();
            let mut i = 0usize;
            while i + 1 < len {
                // First resolve any run of cues sharing the exact same start timestamp.
                let group_start = sorted[i].start;
                let mut j = i + 1;
                while j < len && sorted[j].start == group_start {
                    j += 1;
                }
                if j - i > 1 {
                    let k = (j - i) as i64;
                    let max_group_end = sorted[i..j]
                        .iter()
                        .map(|c| c.end)
                        .max()
                        .unwrap_or(group_start);
                    // Subdivide up to the next distinct cue start (when available) so equal-start
                    // cues never leap past subsequent cues.
                    let window_end = if j < len && sorted[j].start > group_start {
                        sorted[j].start.min(max_group_end)
                    } else {
                        max_group_end
                    };
                    let span = window_end.0.saturating_sub(group_start.0);
                    let slot = (span / k).max(1_000);
                    for (offset, cue) in sorted[i..j].iter_mut().enumerate() {
                        let s = TimestampUs(
                            group_start
                                .0
                                .saturating_add(slot.saturating_mul(offset as i64)),
                        );
                        let e = if offset + 1 == (j - i) && window_end.0 > s.0 {
                            window_end
                        } else {
                            TimestampUs(s.0.saturating_add(slot))
                        };
                        if cue.start != s || cue.end != e {
                            cue.start = s;
                            cue.end = e;
                            clamp_words_to_bounds(&mut cue.words, cue.start, cue.end);
                        }
                    }
                    let group_fixes = j - i - 1;
                    fixed += group_fixes;
                    pass_changes += group_fixes;
                    i = j;
                    continue;
                }

                // Strictly ascending starts: trim cue[i].end to cue[i + 1].start if overlapping.
                let next_start = sorted[i + 1].start;
                if sorted[i].end > next_start {
                    sorted[i].end = next_start;
                    let (s, e) = (sorted[i].start, sorted[i].end);
                    clamp_words_to_bounds(&mut sorted[i].words, s, e);
                    fixed += 1;
                    pass_changes += 1;
                }
                i += 1;
            }

            if pass_changes == 0 {
                break;
            }
            sorted.sort_by_key(|c| (c.start, c.end, c.id));
        }

        if fixed > 0 {
            let prev_active = self.active_cue_id;
            let prev_next = self.next_id;
            let old_cues = std::mem::replace(&mut self.cues, sorted);
            self.push_undo_entry(SubtitleUndoEntry {
                op: SubtitleUndoOp::FullSnapshot { cues: old_cues },
                prev_active_cue_id: prev_active,
                prev_next_id: prev_next,
                action_label: "Fix Overlaps",
            });
            self.recompute_max_duration();
        }
        fixed
    }

    /// Returns cue IDs matching `query` case-insensitively (empty query returns all cue IDs).
    pub fn search_cue_ids(&self, query: &str) -> Vec<u64> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.cues.iter().map(|c| c.id).collect();
        }
        if trimmed.is_ascii() {
            let needle_bytes: Vec<u8> = trimmed.bytes().map(|b| b.to_ascii_lowercase()).collect();
            return self
                .cues
                .iter()
                .filter(|c| {
                    if contains_ascii_ci(c.text.as_bytes(), &needle_bytes) {
                        return true;
                    }
                    if c.text.as_bytes().iter().any(|&b| b == b'<' || b == b'{') {
                        let stripped = strip_markup_tags(&c.text);
                        return contains_ascii_ci(stripped.as_bytes(), &needle_bytes);
                    }
                    false
                })
                .map(|c| c.id)
                .collect();
        }
        let needle = trimmed.to_lowercase();
        self.cues
            .iter()
            .filter(|c| {
                if c.text.to_lowercase().contains(&needle) {
                    return true;
                }
                if c.text.as_bytes().iter().any(|&b| b == b'<' || b == b'{') {
                    return strip_markup_tags(&c.text).to_lowercase().contains(&needle);
                }
                false
            })
            .map(|c| c.id)
            .collect()
    }

    /// Replaces all occurrences of `find` with `replace` across every cue in a single undoable
    /// `"Replace Text"` edit. Returns total number of replacements performed.
    pub fn find_and_replace_all(
        &mut self,
        find: &str,
        replace: &str,
        case_sensitive: bool,
    ) -> usize {
        if find.is_empty() || self.cues.is_empty() {
            return 0;
        }
        let prepared = PreparedNeedle::new(find, case_sensitive);
        let mut undo_entries: Vec<(u64, String, Vec<WordTiming>)> = Vec::new();
        let mut total_count = 0usize;
        for cue in &mut self.cues {
            if let Some((next, count)) = prepared.replace_in(&cue.text, replace) {
                total_count += count;
                let prev_text = std::mem::replace(&mut cue.text, next);
                let prev_words = std::mem::take(&mut cue.words);
                undo_entries.push((cue.id, prev_text, prev_words));
            }
        }
        if total_count == 0 {
            return 0;
        }
        self.push_undo_op(
            SubtitleUndoOp::RestoreTexts {
                entries: undo_entries,
            },
            "Replace Text",
        );
        total_count
    }

    /// Removes multiple cues by ID in a single undoable edit, returning how many were deleted.
    pub fn delete_cues(&mut self, ids: &[u64]) -> usize {
        if ids.is_empty() || self.cues.is_empty() {
            return 0;
        }
        let id_set: Option<HashSet<u64>> = (ids.len() > 8).then(|| ids.iter().copied().collect());
        let is_deleted = |id: u64| match &id_set {
            Some(set) => set.contains(&id),
            None => ids.contains(&id),
        };
        if !self.cues.iter().any(|c| is_deleted(c.id)) {
            return 0;
        }
        let before = self.cues.len();
        self.push_full_undo_labeled("Delete Cues");
        self.cues.retain(|c| !is_deleted(c.id));
        if self
            .active_cue_id
            .is_some_and(|aid| !self.cues.iter().any(|c| c.id == aid))
        {
            self.active_cue_id = self.cues.first().map(|c| c.id);
        }
        self.recompute_max_duration();
        before - self.cues.len()
    }

    /// Zero-allocation count of cues consisting solely of verbal filler hesitations.
    pub fn count_filler_cues(&self) -> usize {
        self.cues.iter().filter(|c| is_filler_text(&c.text)).count()
    }

    /// Returns cue IDs whose entire spoken text consists of verbal filler hesitations
    /// (e.g., `"um"`, `"uh"`, `"erm"`, `"hmm"`, `"you know"`, `"like"`).
    pub fn find_filler_cue_ids(&self) -> Vec<u64> {
        self.cues
            .iter()
            .filter(|c| is_filler_text(&c.text))
            .map(|c| c.id)
            .collect()
    }

    /// Merges all non-empty subtitle cues (padded by `pad` and clamped to `media_duration`)
    /// into chronological kept ranges for instant "Keep Spoken Dialogue Only" podcast jump-cuts.
    pub fn spoken_ranges(&self, pad: TimestampUs, media_duration: TimestampUs) -> Vec<TimeRange> {
        let dur = TimestampUs(media_duration.0.max(0));
        let pad_us = pad.0.max(0);
        let mut raw: Vec<TimeRange> = self
            .cues
            .iter()
            .filter(|c| !strip_markup_tags(&c.text).trim().is_empty())
            .filter_map(|c| {
                let s = TimestampUs(c.start.0.saturating_sub(pad_us)).clamp(TimestampUs::ZERO, dur);
                let e = TimestampUs(c.end.0.saturating_add(pad_us)).clamp(TimestampUs::ZERO, dur);
                TimeRange::new(s, e)
            })
            .collect();
        raw.sort_by_key(|r| (r.start, r.end));
        let mut merged: Vec<TimeRange> = Vec::with_capacity(raw.len());
        for r in raw {
            if let Some(last) = merged.last_mut()
                && r.start <= last.end
            {
                if r.end > last.end {
                    last.end = r.end;
                }
            } else {
                merged.push(r);
            }
        }
        merged
    }

    /// Runs the CPS, overlap, duration, and line-count subtitle linter.
    pub fn lint(&self, cfg: SubtitleLintConfig) -> Vec<SubtitleIssue> {
        let mut issues = Vec::new();
        for (i, cue) in self.cues.iter().enumerate() {
            if cue.end <= cue.start {
                issues.push(SubtitleIssue {
                    cue_id: cue.id,
                    kind: SubtitleIssueKind::InvalidTiming,
                });
                continue;
            }
            if cue.text.trim().is_empty() {
                issues.push(SubtitleIssue {
                    cue_id: cue.id,
                    kind: SubtitleIssueKind::EmptyText,
                });
            }
            let dur = cue.duration();
            if dur < cfg.min_duration {
                issues.push(SubtitleIssue {
                    cue_id: cue.id,
                    kind: SubtitleIssueKind::TooShort { duration: dur },
                });
            }
            if dur > cfg.max_duration {
                issues.push(SubtitleIssue {
                    cue_id: cue.id,
                    kind: SubtitleIssueKind::TooLong { duration: dur },
                });
            }
            let cps = cue.cps();
            if cps > cfg.max_cps {
                issues.push(SubtitleIssue {
                    cue_id: cue.id,
                    kind: SubtitleIssueKind::HighCps { cps },
                });
            }
            let lines = cue.line_count();
            if lines > cfg.max_lines {
                issues.push(SubtitleIssue {
                    cue_id: cue.id,
                    kind: SubtitleIssueKind::TooManyLines { lines },
                });
            }
            for next in &self.cues[i + 1..] {
                if next.start >= cue.end {
                    break;
                }
                issues.push(SubtitleIssue {
                    cue_id: cue.id,
                    kind: SubtitleIssueKind::Overlap {
                        next_cue_id: next.id,
                        overlap_us: cue.end.0.saturating_sub(next.start.0),
                    },
                });
            }
        }
        issues
    }

    /// Remaps and clips cues to match exported cut segments:
    /// - `merge == true`: returns a single `SubtitleTrack` shifted onto the contiguous merged timeline.
    /// - `merge == false`: returns one 0-based `SubtitleTrack` per segment (for Separate clip exports).
    pub fn remap_for_ranges(&self, ranges: &[TimeRange], merge: bool) -> Vec<SubtitleTrack> {
        if ranges.is_empty() {
            return Vec::new();
        }

        if merge {
            let mut out = SubtitleTrack::new(self.format);
            out.title = self.title.clone();
            out.language = self.language.clone();
            let mut offset_us: i64 = 0;
            let mut last_source_ids: Vec<(u64, usize)> = Vec::new();

            for range in ranges {
                if range.end <= range.start {
                    continue;
                }
                let mut next_source_ids: Vec<(u64, usize)> = Vec::new();
                for cue in self.cues_in_window(range.start, range.end) {
                    let clipped_start = cue.start.max(range.start);
                    let clipped_end = cue.end.min(range.end);
                    if clipped_end > clipped_start {
                        let new_start = TimestampUs(
                            offset_us.saturating_add(clipped_start.0.saturating_sub(range.start.0)),
                        );
                        let new_end = TimestampUs(
                            offset_us.saturating_add(clipped_end.0.saturating_sub(range.start.0)),
                        );
                        // Coalesce seamless continuation of the same cue across adjacent kept ranges,
                        // including its remapped word timings.
                        if let Some(&(_, prev_idx)) =
                            last_source_ids.iter().find(|&&(src_id, idx)| {
                                src_id == cue.id && out.cues[idx].end == new_start
                            })
                        {
                            out.cues[prev_idx].end = new_end;
                            let extra_words = remap_words_for_range(&cue.words, *range, offset_us);
                            for w in extra_words {
                                if let Some(last_w) = out.cues[prev_idx].words.last_mut()
                                    && last_w.text == w.text
                                    && last_w.end == w.start
                                {
                                    last_w.end = w.end;
                                } else {
                                    out.cues[prev_idx].words.push(w);
                                }
                            }
                            next_source_ids.push((cue.id, prev_idx));
                        } else {
                            let id = out.next_id;
                            out.next_id += 1;
                            let idx = out.cues.len();
                            let remapped_words =
                                remap_words_for_range(&cue.words, *range, offset_us);
                            out.cues.push(SubtitleCue {
                                id,
                                start: new_start,
                                end: new_end,
                                text: cue.text.clone(),
                                style: cue.style.clone(),
                                words: remapped_words,
                                translation: cue.translation.clone(),
                            });
                            next_source_ids.push((cue.id, idx));
                        }
                    }
                }
                last_source_ids = next_source_ids;
                offset_us = offset_us.saturating_add(range.duration().0);
            }
            out.sort_cues();
            out.active_cue_id = out.cues.first().map(|c| c.id);
            vec![out]
        } else {
            ranges
                .iter()
                .map(|range| {
                    let mut out = SubtitleTrack::new(self.format);
                    out.title = self.title.clone();
                    out.language = self.language.clone();
                    if range.end <= range.start {
                        return out;
                    }
                    for cue in self.cues_in_window(range.start, range.end) {
                        let clipped_start = cue.start.max(range.start);
                        let clipped_end = cue.end.min(range.end);
                        if clipped_end > clipped_start {
                            let new_start =
                                TimestampUs(clipped_start.0.saturating_sub(range.start.0));
                            let new_end = TimestampUs(clipped_end.0.saturating_sub(range.start.0));
                            let id = out.next_id;
                            out.next_id += 1;
                            let remapped_words = remap_words_for_range(&cue.words, *range, 0);
                            out.cues.push(SubtitleCue {
                                id,
                                start: new_start,
                                end: new_end,
                                text: cue.text.clone(),
                                style: cue.style.clone(),
                                words: remapped_words,
                                translation: cue.translation.clone(),
                            });
                        }
                    }
                    out.sort_cues();
                    out.active_cue_id = out.cues.first().map(|c| c.id);
                    out
                })
                .collect()
        }
    }

    pub fn parse_auto(content: &str, path: Option<&Path>) -> Result<Self, SubtitleError> {
        let fmt = SubtitleFormat::detect(content, path);
        match fmt {
            SubtitleFormat::Srt => Self::parse_srt(content),
            SubtitleFormat::Vtt => Self::parse_vtt(content),
            SubtitleFormat::Ass => Self::parse_ass(content),
        }
    }

    pub fn parse_srt(content: &str) -> Result<Self, SubtitleError> {
        let cleaned = normalize_newlines(content);
        let mut track = Self::new(SubtitleFormat::Srt);

        for_each_blank_line_block(&cleaned, |lines| {
            let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
                return Ok(());
            };
            let (start, end) = parse_arrow_timestamps(lines[arrow_idx])?;
            let text = lines[arrow_idx + 1..].join("\n");
            if start >= TimestampUs::ZERO && end > start {
                let id = track.next_id;
                track.next_id += 1;
                track.cues.push(SubtitleCue {
                    id,
                    start,
                    end,
                    text,
                    style: None,
                    words: Vec::new(),
                    translation: None,
                });
            }
            Ok(())
        })?;
        track.sort_cues();
        track.active_cue_id = track.cues.first().map(|c| c.id);
        Ok(track)
    }

    /// Parses `whisper-cli --output-json-full` (`-ojf`) JSON into a [`SubtitleTrack`] with true
    /// per-word [`WordTiming`] spans for exact karaoke sweep & word-level highlighting.
    pub fn parse_whisper_json(content: &str) -> Result<Self, SubtitleError> {
        #[derive(Deserialize)]
        struct WhisperOffsets {
            #[serde(default)]
            from: Option<i64>,
            #[serde(default)]
            to: Option<i64>,
        }
        #[derive(Deserialize)]
        struct WhisperToken {
            #[serde(default)]
            text: String,
            #[serde(default)]
            offsets: Option<WhisperOffsets>,
        }
        #[derive(Deserialize)]
        struct WhisperSegment {
            #[serde(default)]
            text: String,
            #[serde(default)]
            offsets: Option<WhisperOffsets>,
            #[serde(default)]
            tokens: Vec<WhisperToken>,
        }
        #[derive(Deserialize)]
        struct WhisperRoot {
            transcription: Option<Vec<WhisperSegment>>,
        }

        let root: WhisperRoot = serde_json::from_str(content.trim_start_matches('\u{FEFF}'))
            .map_err(|e| SubtitleError::Parse(format!("invalid whisper JSON: {e}")))?;
        let segments = root.transcription.ok_or_else(|| {
            SubtitleError::Parse("whisper JSON missing `transcription` array".into())
        })?;

        let mut track = Self::new(SubtitleFormat::Srt);
        track.cues.reserve(segments.len());
        for seg in segments {
            let raw_text = seg.text.trim();
            if raw_text.is_empty() || raw_text.eq_ignore_ascii_case("[BLANK_AUDIO]") {
                continue;
            }
            let from_ms = seg
                .offsets
                .as_ref()
                .and_then(|o| o.from)
                .unwrap_or(0)
                .max(0);
            let to_ms = seg
                .offsets
                .as_ref()
                .and_then(|o| o.to)
                .unwrap_or_else(|| from_ms.saturating_add(100))
                .max(from_ms.saturating_add(10));
            let start = TimestampUs::from_millis(from_ms);
            let end = TimestampUs::from_millis(to_ms);

            // Reassemble BPE subword tokens into clean whole words with accurate start/end times.
            let mut words: Vec<WordTiming> = Vec::new();
            for tok in &seg.tokens {
                let tok_text = tok.text.as_str();
                let trimmed = tok_text.trim();
                if trimmed.is_empty() || (trimmed.starts_with('[') && trimmed.ends_with(']')) {
                    continue;
                }
                let t_from = tok
                    .offsets
                    .as_ref()
                    .and_then(|o| o.from)
                    .map(TimestampUs::from_millis)
                    .unwrap_or(start)
                    .clamp(start, end);
                let t_to = tok
                    .offsets
                    .as_ref()
                    .and_then(|o| o.to)
                    .map(TimestampUs::from_millis)
                    .unwrap_or(t_from)
                    .clamp(t_from, end);

                let starts_new_word = tok_text.starts_with(char::is_whitespace) || words.is_empty();
                if starts_new_word {
                    let w_end = t_to
                        .max(TimestampUs(t_from.0.saturating_add(10_000)))
                        .min(end)
                        .max(t_from);
                    words.push(WordTiming {
                        start: t_from,
                        end: w_end,
                        text: trimmed.to_string(),
                    });
                } else if let Some(prev) = words.last_mut() {
                    prev.text.push_str(trimmed);
                    prev.end = prev.end.max(t_to).min(end);
                }
            }

            let id = track.next_id;
            track.next_id += 1;
            track.cues.push(SubtitleCue {
                id,
                start,
                end,
                text: raw_text.to_string(),
                style: None,
                words,
                translation: None,
            });
        }
        track.sort_cues();
        track.active_cue_id = track.cues.first().map(|c| c.id);
        Ok(track)
    }

    pub fn parse_vtt(content: &str) -> Result<Self, SubtitleError> {
        let cleaned = normalize_newlines(content);
        let mut track = Self::new(SubtitleFormat::Vtt);

        for_each_blank_line_block(&cleaned, |lines| {
            let first = lines[0].trim();
            if is_vtt_non_cue_header(first) {
                return Ok(());
            }
            let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
                return Ok(());
            };
            let (start, end) = parse_arrow_timestamps(lines[arrow_idx])?;
            let text = lines[arrow_idx + 1..].join("\n");
            if start >= TimestampUs::ZERO && end > start {
                let id = track.next_id;
                track.next_id += 1;
                track.cues.push(SubtitleCue {
                    id,
                    start,
                    end,
                    text,
                    style: None,
                    words: Vec::new(),
                    translation: None,
                });
            }
            Ok(())
        })?;
        track.sort_cues();
        track.active_cue_id = track.cues.first().map(|c| c.id);
        Ok(track)
    }

    pub fn parse_ass(content: &str) -> Result<Self, SubtitleError> {
        let cleaned = normalize_newlines(content);
        let mut track = Self::new(SubtitleFormat::Ass);

        let mut in_events = false;
        let mut start_col: Option<usize> = Some(1);
        let mut end_col: Option<usize> = Some(2);
        let mut style_col: Option<usize> = Some(3);
        let mut text_col: Option<usize> = Some(9);
        let mut total_cols = 10usize;

        for raw_line in cleaned.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') {
                in_events = line.eq_ignore_ascii_case("[Events]");
                continue;
            }
            if !in_events {
                if let Some(title) = strip_prefix_ascii_ci(line, "Title:") {
                    let t = title.trim();
                    if !t.is_empty() {
                        track.title = Some(t.to_string());
                    }
                }
                continue;
            }

            if let Some(fmt_rest) = strip_prefix_ascii_ci(line, "Format:") {
                let cols: Vec<String> = fmt_rest
                    .split(',')
                    .map(|c| c.trim().to_ascii_lowercase())
                    .collect();
                total_cols = cols.len();
                start_col = None;
                end_col = None;
                style_col = None;
                text_col = None;
                for (i, c) in cols.iter().enumerate() {
                    match c.as_str() {
                        "start" => start_col = Some(i),
                        "end" => end_col = Some(i),
                        "style" => style_col = Some(i),
                        "text" => text_col = Some(i),
                        _ => {}
                    }
                }
                continue;
            }

            if let Some(rest) = strip_prefix_ascii_ci(line, "Dialogue:") {
                let (Some(sc), Some(ec), Some(tc)) = (start_col, end_col, text_col) else {
                    continue;
                };
                let fields: Vec<&str> = rest.splitn(total_cols.max(tc + 1), ',').collect();
                if fields.len() <= tc || fields.len() <= sc || fields.len() <= ec {
                    continue;
                }
                let Ok(start) = parse_ass_timestamp(fields[sc].trim()) else {
                    continue;
                };
                let Ok(end) = parse_ass_timestamp(fields[ec].trim()) else {
                    continue;
                };
                let style = style_col
                    .and_then(|idx| fields.get(idx))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let text = fields[tc]
                    .replace(r"\N", "\n")
                    .replace(r"\n", "\n")
                    .replace(r"\h", " ")
                    .replace(r"\{", "{");
                if start >= TimestampUs::ZERO && end > start {
                    let id = track.next_id;
                    track.next_id += 1;
                    track.cues.push(SubtitleCue {
                        id,
                        start,
                        end,
                        text,
                        style,
                        words: Vec::new(),
                        translation: None,
                    });
                }
            }
        }

        track.sort_cues();
        track.active_cue_id = track.cues.first().map(|c| c.id);
        Ok(track)
    }

    pub fn serialize(&self, format: SubtitleFormat) -> String {
        match format {
            SubtitleFormat::Srt => self.to_srt(),
            SubtitleFormat::Vtt => self.to_vtt(),
            SubtitleFormat::Ass => self.to_ass(),
        }
    }

    pub fn to_srt(&self) -> String {
        let mut out = String::with_capacity(self.cues.len() * 80);
        for (i, cue) in self.cues.iter().enumerate() {
            let start = TimestampUs(cue.start.0.max(0));
            let end = TimestampUs(cue.end.0.max(start.0));
            let _ = writeln!(out, "{}", i + 1);
            let _ = start.write_hms_ms(&mut out, ',');
            out.push_str(" --> ");
            let _ = end.write_hms_ms(&mut out, ',');
            out.push('\n');
            write_sanitized_block_text(&mut out, &cue.text, false);
            if let Some(ref tr) = cue.translation
                && !tr.trim().is_empty()
            {
                out.push('\n');
                write_sanitized_block_text(&mut out, tr, false);
            }
            out.push_str("\n\n");
        }
        out
    }

    pub fn to_vtt(&self) -> String {
        let mut out = String::with_capacity(8 + self.cues.len() * 72);
        out.push_str("WEBVTT\n\n");
        for cue in &self.cues {
            let start = TimestampUs(cue.start.0.max(0));
            let end = TimestampUs(cue.end.0.max(start.0));
            let _ = start.write_hms_ms(&mut out, '.');
            out.push_str(" --> ");
            let _ = end.write_hms_ms(&mut out, '.');
            out.push('\n');
            write_sanitized_block_text(&mut out, &cue.text, true);
            if let Some(ref tr) = cue.translation
                && !tr.trim().is_empty()
            {
                out.push('\n');
                write_sanitized_block_text(&mut out, tr, true);
            }
            out.push_str("\n\n");
        }
        out
    }

    pub fn to_ass(&self) -> String {
        self.to_styled_ass(CaptionStylePreset::BroadcastClean)
    }

    /// Serializes the subtitle track into an ASS v4.00+ script styled with `preset`.
    /// When `KaraokeHighlight` is selected, distributes `{\kf<cs>}` word-level sweep tags
    /// (using exact Whisper word timings when present, or proportional fallback).
    pub fn to_styled_ass(&self, preset: CaptionStylePreset) -> String {
        self.to_styled_ass_with_custom(preset, None)
    }

    /// Serializes the subtitle track into an ASS v4.00+ script using `preset` and an optional
    /// [`CustomCaptionStyle`] when `preset == CaptionStylePreset::Custom`.
    pub fn to_styled_ass_with_custom(
        &self,
        preset: CaptionStylePreset,
        custom: Option<&CustomCaptionStyle>,
    ) -> String {
        let title = self
            .title
            .as_deref()
            .unwrap_or("SnipMux Subtitles")
            .replace(['\r', '\n'], " ");
        let owned_custom;
        let style_line: &str = match preset {
            CaptionStylePreset::BroadcastClean => {
                "Style: Default,Arial,54,&H00FFFFFF,&H000000FF,&H0010141A,&H80000000,-1,0,0,0,100,100,0,0,1,2.5,1,2,40,40,48,1"
            }
            CaptionStylePreset::ShortsBoldYellow => {
                // Vivid gold-yellow (&H0000EAFF in ASS AABBGGRR), thick outline, elevated MarginV=140
                "Style: Default,Arial,74,&H0000EAFF,&H00FFFFFF,&H00000000,&H96000000,-1,0,0,0,100,100,0.5,0,1,5.0,2,2,60,60,140,1"
            }
            CaptionStylePreset::KaraokeHighlight => {
                // Active highlight color = PrimaryColour (yellow &H0000EAFF),
                // Pre-spoken color = SecondaryColour (crisp white &H00FFFFFF) so \kf sweeps smoothly!
                "Style: Default,Arial,70,&H0000EAFF,&H00FFFFFF,&H00080A0E,&H96000000,-1,0,0,0,100,100,0.5,0,1,4.5,1.5,2,60,60,130,1"
            }
            CaptionStylePreset::MinimalMono => {
                // BorderStyle=3 opaque/translucent box around monospace text
                "Style: Default,Consolas,46,&H00F4F6F9,&H00B0B8C4,&H900B0F14,&H900B0F14,0,0,0,0,100,100,0,0,3,10.0,0,2,50,50,54,1"
            }
            CaptionStylePreset::Custom => {
                let fallback = CustomCaptionStyle::default();
                owned_custom = custom.unwrap_or(&fallback).to_ass_style_line();
                &owned_custom
            }
        };

        let mut extra_style_lines = String::new();
        if preset == CaptionStylePreset::BroadcastClean {
            // Emit any referenced non-Default cue styles so `[V4+ Styles]` stays 100% valid ASS.
            let mut seen_styles: HashSet<String> = HashSet::new();
            seen_styles.insert("Default".to_string());
            seen_styles.insert("Secondary".to_string());
            if let Some(style_body) = style_line.strip_prefix("Style: Default,") {
                for cue in &self.cues {
                    if let Some(raw_style) = cue.style.as_deref() {
                        let cleaned = raw_style.replace([',', '\r', '\n'], "");
                        let cleaned = cleaned.trim();
                        if !cleaned.is_empty() && seen_styles.insert(cleaned.to_string()) {
                            let _ = write!(extra_style_lines, "\nStyle: {cleaned},{style_body}");
                        }
                    }
                }
            }
        }

        let secondary_style_line = if self.has_translations() {
            "\nStyle: Secondary,Arial,40,&H00E5AD54,&H00FFFFFF,&H0010141A,&H90000000,0,0,0,0,100,100,0,0,1,2.0,1,2,40,40,18,1"
        } else {
            ""
        };

        let mut out = String::with_capacity(512 + self.cues.len() * 110);
        let _ = write!(
            out,
            "[Script Info]\n\
             Title: {title}\n\
             ScriptType: v4.00+\n\
             WrapStyle: 0\n\
             ScaledBorderAndShadow: yes\n\
             PlayResX: 1920\n\
             PlayResY: 1080\n\n\
             [V4+ Styles]\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
             {style_line}{extra_style_lines}{secondary_style_line}\n\n\
             [Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
        );
        for cue in &self.cues {
            let style: Cow<'_, str> = if preset == CaptionStylePreset::BroadcastClean {
                cue.style
                    .as_deref()
                    .map(|s| s.replace([',', '\r', '\n'], ""))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(Cow::Owned)
                    .unwrap_or(Cow::Borrowed("Default"))
            } else {
                Cow::Borrowed("Default")
            };
            // Prevent centisecond truncation from collapsing valid sub-10ms cues into Start == End.
            let start_cs = cue.start.0.max(0) / 10_000;
            let end_cs = if cue.end > cue.start {
                (cue.end.0.max(0) / 10_000).max(start_cs.saturating_add(1))
            } else {
                start_cs
            };
            let normalized = normalize_newlines(&cue.text);
            let rendered = match preset {
                CaptionStylePreset::ShortsBoldYellow => escape_ass_braces(
                    &strip_markup_tags(&normalized)
                        .to_uppercase()
                        .replace('\n', r"\N"),
                ),
                CaptionStylePreset::KaraokeHighlight => {
                    if !cue.words.is_empty() {
                        build_karaoke_ass_from_words(cue)
                    } else {
                        build_karaoke_ass_text(&strip_markup_tags(&normalized), cue.duration())
                    }
                }
                CaptionStylePreset::MinimalMono => {
                    escape_ass_braces(&normalized.replace('\n', r"\N"))
                }
                CaptionStylePreset::BroadcastClean | CaptionStylePreset::Custom => {
                    normalized.replace('\n', r"\N")
                }
            };
            out.push_str("Dialogue: 0,");
            let _ = write_ass_cs(&mut out, start_cs);
            out.push(',');
            let _ = write_ass_cs(&mut out, end_cs);
            let _ = writeln!(out, ",{style},,0,0,0,,{rendered}");
            if let Some(ref tr) = cue.translation
                && !tr.trim().is_empty()
            {
                let tr_norm = normalize_newlines(tr).replace('\n', r"\N");
                let tr_safe = if matches!(
                    preset,
                    CaptionStylePreset::MinimalMono
                        | CaptionStylePreset::KaraokeHighlight
                        | CaptionStylePreset::ShortsBoldYellow
                ) {
                    escape_ass_braces(&tr_norm)
                } else {
                    tr_norm
                };
                out.push_str("Dialogue: 0,");
                let _ = write_ass_cs(&mut out, start_cs);
                out.push(',');
                let _ = write_ass_cs(&mut out, end_cs);
                let _ = writeln!(out, ",Secondary,,0,0,0,,{tr_safe}");
            }
        }
        out
    }
}

fn escape_ass_braces(s: &str) -> String {
    if !s.contains('{') {
        return s.to_string();
    }
    s.replace('{', r"\{")
}

/// Builds exact ASS `{\kf<cs>}` karaoke tags directly from Whisper word-level timestamps,
/// inserting silent `{\k<gap>}` waits during inter-word pauses.
fn build_karaoke_ass_from_words(cue: &SubtitleCue) -> String {
    let mut parts = Vec::with_capacity(cue.words.len());
    let mut cursor_us = cue.start.0;
    for w in &cue.words {
        let gap_us = w.start.0.saturating_sub(cursor_us);
        if gap_us >= 20_000 {
            let gap_cs = (gap_us.saturating_add(5_000) / 10_000).max(1);
            parts.push(format!("{{\\k{gap_cs}}}"));
        }
        let dur_us = w.end.0.saturating_sub(w.start.0).max(20_000);
        let dur_cs = (dur_us.saturating_add(5_000) / 10_000).max(1);
        let clean_word = escape_ass_braces(&w.text.replace("\r\n", " ").replace(['\r', '\n'], " "));
        parts.push(format!("{{\\kf{dur_cs}}}{clean_word}"));
        cursor_us = w.end.0.max(cursor_us);
    }
    parts.join(" ")
}

fn clamp_words_to_bounds(words: &mut [WordTiming], start: TimestampUs, end: TimestampUs) {
    for w in words {
        w.start = w.start.clamp(start, end);
        w.end = w.end.clamp(w.start, end);
    }
}

fn remap_words_linearly(
    words: &mut [WordTiming],
    old_start: TimestampUs,
    old_end: TimestampUs,
    new_start: TimestampUs,
    new_end: TimestampUs,
) {
    let old_span = old_end.0.saturating_sub(old_start.0);
    let new_span = new_end.0.saturating_sub(new_start.0);
    if old_span <= 0 || new_span <= 0 {
        clamp_words_to_bounds(words, new_start, new_end);
        return;
    }
    if old_span == new_span {
        let delta = new_start.0.saturating_sub(old_start.0);
        for w in words {
            w.start = TimestampUs(w.start.0.saturating_add(delta)).clamp(new_start, new_end);
            w.end = TimestampUs(w.end.0.saturating_add(delta)).clamp(w.start, new_end);
        }
        return;
    }
    let scale = new_span as f64 / old_span as f64;
    for w in words {
        let s = new_start.0 as f64 + (w.start.0.saturating_sub(old_start.0) as f64) * scale;
        let e = new_start.0 as f64 + (w.end.0.saturating_sub(old_start.0) as f64) * scale;
        let ws = TimestampUs(s.round().clamp(new_start.0 as f64, new_end.0 as f64) as i64);
        let we = TimestampUs(e.round().clamp(ws.0 as f64, new_end.0 as f64) as i64);
        w.start = ws;
        w.end = we;
    }
}

fn remap_words_for_range(
    words: &[WordTiming],
    range: TimeRange,
    offset_us: i64,
) -> Vec<WordTiming> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for w in words {
        let cs = w.start.max(range.start);
        let ce = w.end.min(range.end);
        if ce > cs {
            out.push(WordTiming {
                start: TimestampUs(offset_us.saturating_add(cs.0.saturating_sub(range.start.0))),
                end: TimestampUs(offset_us.saturating_add(ce.0.saturating_sub(range.start.0))),
                text: w.text.clone(),
            });
        }
    }
    out
}

/// Balances cue text into at most 2 readable lines (`<= max_chars` when possible), preferring
/// punctuation boundaries near the midpoint.
fn balance_cue_lines(raw: &str, max_chars: usize) -> String {
    let collapsed = raw
        .replace("\r\n", "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let words: Vec<&str> = collapsed.split(' ').collect();
    if words.len() < 2 {
        return collapsed;
    }
    let total_len = collapsed.chars().count();
    let half = total_len / 2;

    let mut best_split = 1usize;
    let mut best_score = usize::MAX;
    let mut left_len = 0usize;
    for (i, word) in words.iter().enumerate().take(words.len() - 1) {
        if i > 0 {
            left_len += 1;
        }
        left_len += word.chars().count();
        let right_len = total_len.saturating_sub(left_len + 1);
        let imbalance = left_len.abs_diff(right_len);
        let overflow_penalty =
            left_len.saturating_sub(max_chars) * 8 + right_len.saturating_sub(max_chars) * 8;
        let punct_bonus = if word.ends_with(['.', '?', '!', ',', ';', ':']) {
            0
        } else {
            6
        };
        let dist_from_half = left_len.abs_diff(half);
        let score = imbalance + overflow_penalty + punct_bonus + dist_from_half / 2;
        if score < best_score {
            best_score = score;
            best_split = i + 1;
        }
    }
    format!(
        "{}\n{}",
        words[..best_split].join(" "),
        words[best_split..].join(" ")
    )
}

/// Strips hearing-impaired / SDH matched bracketed/parenthesized sound cues (`[MUSIC]`, `(sighs)`,
/// including multi-line `[...\n...]`) and music-note spans (`♪ ... ♪`), preserving unmatched
/// delimiters such as `:(` and collapsing residual whitespace.
fn strip_hi_annotations(raw: &str) -> String {
    let normalized = normalize_newlines(raw);
    let chars: Vec<char> = normalized.chars().collect();
    let mut stripped = String::with_capacity(normalized.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '[' || ch == '(' {
            let close = if ch == '[' { ']' } else { ')' };
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < chars.len() && depth > 0 {
                if chars[j] == ch {
                    depth += 1;
                } else if chars[j] == close {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 {
                // Preserve a space boundary if the span straddled a newline or adjacent words.
                if chars[i..j].contains(&'\n') {
                    stripped.push('\n');
                } else {
                    stripped.push(' ');
                }
                i = j;
                continue;
            }
            // Unmatched delimiter (e.g., `:(`) -> emit literally.
            stripped.push(ch);
            i += 1;
        } else {
            stripped.push(ch);
            i += 1;
        }
    }

    let mut out_lines = Vec::new();
    for line in stripped.lines() {
        let trimmed = line.trim();
        // Drop pure musical-note lines (`♪ ... ♪`)
        if trimmed.starts_with('♪') && trimmed.ends_with('♪') {
            continue;
        }
        let mut buf = String::with_capacity(trimmed.len());
        for ch in trimmed.chars() {
            if ch != '♪' && ch != '♫' {
                buf.push(ch);
            }
        }
        let cleaned = buf.split_whitespace().collect::<Vec<_>>().join(" ");
        if !cleaned.is_empty() {
            out_lines.push(cleaned);
        }
    }
    out_lines.join("\n")
}

/// Distributes ASS `{\kf<cs>}` karaoke fill durations across every spoken word proportionally
/// to character length so the total centiseconds match `cue_duration`.
fn build_karaoke_ass_text(text: &str, cue_duration: TimestampUs) -> String {
    let total_cs = (cue_duration.0.max(10_000).saturating_add(5_000) / 10_000) as usize;
    let lines: Vec<Vec<&str>> = text
        .split('\n')
        .map(|l| l.split_whitespace().collect())
        .collect();
    let total_words: usize = lines.iter().map(Vec::len).sum();
    if total_words == 0 {
        return escape_ass_braces(&text.replace('\n', r"\N"));
    }
    let weights: Vec<usize> = lines
        .iter()
        .flat_map(|l| l.iter())
        .map(|w| w.chars().count().max(1))
        .collect();
    let weight_sum: usize = weights.iter().sum::<usize>().max(1);

    let mut remaining_cs = total_cs.max(total_words);
    let mut word_idx = 0usize;
    let mut rendered_lines = Vec::with_capacity(lines.len());

    for line_words in lines {
        let mut parts = Vec::with_capacity(line_words.len());
        for word in line_words {
            let words_left = total_words - word_idx;
            let cs = if words_left <= 1 {
                remaining_cs.max(1)
            } else {
                let proportional = ((total_cs as u128 * weights[word_idx] as u128)
                    / weight_sum as u128)
                    .clamp(1, usize::MAX as u128) as usize;
                let max_allowed = remaining_cs.saturating_sub(words_left - 1).max(1);
                proportional.min(max_allowed)
            };
            remaining_cs = remaining_cs.saturating_sub(cs);
            word_idx += 1;
            let safe_word = escape_ass_braces(word);
            parts.push(format!("{{\\kf{cs}}}{safe_word}"));
        }
        rendered_lines.push(parts.join(" "));
    }
    rendered_lines.join(r"\N")
}

fn normalize_newlines(content: &str) -> Cow<'_, str> {
    let trimmed = content.trim_start_matches('\u{FEFF}');
    if !trimmed.contains('\r') {
        Cow::Borrowed(trimmed)
    } else {
        Cow::Owned(trimmed.replace("\r\n", "\n").replace('\r', "\n"))
    }
}

fn for_each_blank_line_block<'a>(
    cleaned: &'a str,
    mut f: impl FnMut(&[&'a str]) -> Result<(), SubtitleError>,
) -> Result<(), SubtitleError> {
    let mut current: Vec<&'a str> = Vec::with_capacity(6);
    for raw in cleaned.split('\n') {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if !current.is_empty() {
                f(&current)?;
                current.clear();
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        f(&current)?;
    }
    Ok(())
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn is_vtt_non_cue_header(first_line: &str) -> bool {
    let matches_kw = |kw: &str| {
        first_line == kw
            || first_line
                .strip_prefix(kw)
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\t'))
    };
    matches_kw("WEBVTT") || matches_kw("NOTE") || matches_kw("STYLE") || matches_kw("REGION")
}

fn write_sanitized_block_text(out: &mut String, text: &str, escape_vtt_arrow: bool) {
    let mut first = true;
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r').trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if !first {
            out.push('\n');
        }
        first = false;
        if escape_vtt_arrow && line.contains("-->") {
            out.push_str(&line.replace("-->", "--&gt;"));
        } else {
            out.push_str(line);
        }
    }
}

fn parse_arrow_timestamps(line: &str) -> Result<(TimestampUs, TimestampUs), SubtitleError> {
    let (lhs, rhs) = line
        .split_once("-->")
        .ok_or_else(|| SubtitleError::Parse(format!("missing `-->` in `{line}`")))?;
    let start_tok = lhs.trim();
    // Ignore optional VTT cue settings after the end timestamp (e.g. `align:start line:90%`).
    let end_tok = rhs.split_whitespace().next().unwrap_or("").trim();
    let start = TimestampUs::parse_hms_ms(start_tok)
        .map_err(|e| SubtitleError::Parse(format!("bad start `{start_tok}`: {e}")))?;
    let end = TimestampUs::parse_hms_ms(end_tok)
        .map_err(|e| SubtitleError::Parse(format!("bad end `{end_tok}`: {e}")))?;
    if start < TimestampUs::ZERO || end < TimestampUs::ZERO {
        return Err(SubtitleError::Parse(format!(
            "negative subtitle timestamp in `{line}`"
        )));
    }
    Ok((start, end))
}

fn parse_ass_timestamp(tok: &str) -> Result<TimestampUs, SubtitleError> {
    // ASS format: H:MM:SS.cc (centiseconds)
    let ts = TimestampUs::parse_hms_ms(tok)
        .map_err(|e| SubtitleError::Parse(format!("bad ASS timestamp `{tok}`: {e}")))?;
    if ts < TimestampUs::ZERO {
        return Err(SubtitleError::Parse(format!(
            "negative ASS timestamp `{tok}`"
        )));
    }
    Ok(ts)
}

fn write_ass_cs(out: &mut String, abs_cs: i64) -> std::fmt::Result {
    let cs = abs_cs % 100;
    let total_secs = abs_cs / 100;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    write!(out, "{hours}:{mins:02}:{secs:02}.{cs:02}")
}

/// Zero-allocation visible character count matching `strip_markup_tags` while excluding newlines.
fn visible_char_count_of(s: &str) -> usize {
    if !s.as_bytes().iter().any(|&b| b == b'<' || b == b'{') {
        return s.chars().filter(|&c| c != '\n' && c != '\r').count();
    }
    let bytes = s.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = s[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if ch == '<' || ch == '{' {
            let close = if ch == '<' { b'>' } else { b'}' };
            let open = bytes[i];
            if let Some(rel) = bytes[i + 1..].iter().position(|&b| b == close || b == open)
                && bytes[i + 1 + rel] == close
            {
                i += rel + 2;
                continue;
            }
        }
        if ch != '\n' && ch != '\r' {
            count += 1;
        }
        i += ch_len;
    }
    count
}

/// Zero-allocation visible word count matching `strip_markup_tags(s).split_whitespace().count()`.
fn visible_word_count_of(s: &str) -> usize {
    if !s.as_bytes().iter().any(|&b| b == b'<' || b == b'{') {
        return s.split_whitespace().count();
    }
    let bytes = s.as_bytes();
    let mut count = 0usize;
    let mut in_word = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = s[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if ch == '<' || ch == '{' {
            let close = if ch == '<' { b'>' } else { b'}' };
            let open = bytes[i];
            if let Some(rel) = bytes[i + 1..].iter().position(|&b| b == close || b == open)
                && bytes[i + 1 + rel] == close
            {
                i += rel + 2;
                continue;
            }
        }
        if ch.is_whitespace() {
            in_word = false;
        } else if !in_word {
            count += 1;
            in_word = true;
        }
        i += ch_len;
    }
    count
}

fn is_hesitation_word(w: &[u8]) -> bool {
    matches!(
        w,
        b"um"
            | b"umm"
            | b"uh"
            | b"uhh"
            | b"uhm"
            | b"erm"
            | b"er"
            | b"ah"
            | b"ahh"
            | b"hmm"
            | b"hm"
            | b"mm"
            | b"mmm"
            | b"mhm"
    )
}

/// Zero-allocation check returning `true` when the entire cue consists of verbal filler words/hesitations
/// (never matching normal dialogue sentences that merely contain words like "like").
pub fn is_filler_text(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let has_markup = bytes.iter().any(|&b| b == b'<' || b == b'{');

    let mut word_count = 0usize;
    let mut all_hesitations = true;
    let mut first = [0u8; 8];
    let mut first_len = 0usize;
    let mut second = [0u8; 8];
    let mut second_len = 0usize;

    let mut cur = [0u8; 8];
    let mut cur_len = 0usize;
    let mut cur_too_long = false;

    let mut commit_word = |cur: &[u8; 8], cur_len: &mut usize, cur_too_long: &mut bool| -> bool {
        if *cur_len == 0 && !*cur_too_long {
            return true;
        }
        if *cur_too_long || *cur_len > 4 {
            return false;
        }
        let slice = &cur[..*cur_len];
        if !is_hesitation_word(slice) {
            all_hesitations = false;
        }
        if word_count == 0 {
            first[..*cur_len].copy_from_slice(slice);
            first_len = *cur_len;
        } else if word_count == 1 {
            second[..*cur_len].copy_from_slice(slice);
            second_len = *cur_len;
        }
        word_count += 1;
        *cur_len = 0;
        *cur_too_long = false;
        !(word_count > 2 && !all_hesitations)
    };

    let mut i = 0usize;
    while i < bytes.len() {
        let ch = raw[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if has_markup && (ch == '<' || ch == '{') {
            let close = if ch == '<' { b'>' } else { b'}' };
            let open = bytes[i];
            if let Some(rel) = bytes[i + 1..].iter().position(|&b| b == close || b == open)
                && bytes[i + 1 + rel] == close
            {
                i += rel + 2;
                continue;
            }
        }
        if ch.is_alphanumeric() {
            if !ch.is_ascii() {
                return false;
            }
            if cur_len < cur.len() {
                cur[cur_len] = (ch as u8).to_ascii_lowercase();
                cur_len += 1;
            } else {
                cur_too_long = true;
            }
        } else if !commit_word(&cur, &mut cur_len, &mut cur_too_long) {
            return false;
        }
        i += ch_len;
    }
    if !commit_word(&cur, &mut cur_len, &mut cur_too_long) {
        return false;
    }

    if word_count == 0 {
        return false;
    }
    if all_hesitations {
        return true;
    }
    match word_count {
        1 => &first[..first_len] == b"like",
        2 => {
            let w1 = &first[..first_len];
            let w2 = &second[..second_len];
            (w1 == b"uh" && w2 == b"huh")
                || (w1 == b"you" && w2 == b"know")
                || (w1 == b"i" && w2 == b"mean")
        }
        _ => false,
    }
}

/// Strips well-formed HTML (`<i>...</i>`) and ASS override (`{\an8}`) markup tags while preserving
/// literal unmatched characters such as `"I <3 Rust"` or `"a < b"`.
pub fn strip_markup_tags(s: &str) -> String {
    if !s.as_bytes().iter().any(|&b| b == b'<' || b == b'{') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = s[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if ch == '<' || ch == '{' {
            let close = if ch == '<' { b'>' } else { b'}' };
            let open = bytes[i];
            if let Some(rel) = bytes[i + 1..].iter().position(|&b| b == close || b == open)
                && bytes[i + 1 + rel] == close
            {
                i += rel + 2;
                continue;
            }
        }
        out.push(ch);
        i += ch_len;
    }
    out
}

fn contains_ascii_ci(haystack: &[u8], lower_needle: &[u8]) -> bool {
    if lower_needle.is_empty() {
        return true;
    }
    if lower_needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(lower_needle.len()).any(|win| {
        win.iter()
            .zip(lower_needle.iter())
            .all(|(&h, &n)| h.to_ascii_lowercase() == n)
    })
}

enum PreparedNeedle<'a> {
    CaseSensitive(&'a str),
    AsciiCaseInsensitive(Vec<u8>),
    UnicodeCaseInsensitive(Vec<char>),
}

impl<'a> PreparedNeedle<'a> {
    fn new(find: &'a str, case_sensitive: bool) -> Self {
        if case_sensitive {
            Self::CaseSensitive(find)
        } else if find.is_ascii() {
            Self::AsciiCaseInsensitive(find.bytes().map(|b| b.to_ascii_lowercase()).collect())
        } else {
            Self::UnicodeCaseInsensitive(find.to_lowercase().chars().collect())
        }
    }

    fn replace_in(&self, haystack: &str, replace: &str) -> Option<(String, usize)> {
        match self {
            Self::CaseSensitive(find) => {
                if find.is_empty() {
                    return None;
                }
                let count = haystack.matches(find).count();
                if count == 0 {
                    None
                } else {
                    Some((haystack.replace(find, replace), count))
                }
            }
            Self::AsciiCaseInsensitive(needle) => {
                if needle.is_empty() || needle.len() > haystack.len() {
                    return None;
                }
                let bytes = haystack.as_bytes();
                let nlen = needle.len();
                let mut i = 0usize;
                let mut first_match: Option<usize> = None;
                while i + nlen <= bytes.len() {
                    if bytes[i..i + nlen]
                        .iter()
                        .zip(needle.iter())
                        .all(|(&h, &n)| h.to_ascii_lowercase() == n)
                    {
                        first_match = Some(i);
                        break;
                    }
                    i += 1;
                }
                let start = first_match?;
                let mut out = String::with_capacity(haystack.len());
                out.push_str(&haystack[..start]);
                out.push_str(replace);
                let mut count = 1usize;
                let mut pos = start + nlen;
                let mut scan = pos;
                while scan + nlen <= bytes.len() {
                    if bytes[scan..scan + nlen]
                        .iter()
                        .zip(needle.iter())
                        .all(|(&h, &n)| h.to_ascii_lowercase() == n)
                    {
                        out.push_str(&haystack[pos..scan]);
                        out.push_str(replace);
                        count += 1;
                        scan += nlen;
                        pos = scan;
                    } else {
                        scan += 1;
                    }
                }
                out.push_str(&haystack[pos..]);
                Some((out, count))
            }
            Self::UnicodeCaseInsensitive(needle_chars) => {
                if needle_chars.is_empty() {
                    return None;
                }
                // Flatten each source char's full Unicode `.to_lowercase()` expansion while tracking
                // original UTF-8 byte spans so multi-char expansions (e.g. `İ` -> `i\u{307}`) match.
                let mut folded: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
                for (byte_idx, ch) in haystack.char_indices() {
                    let end_byte = byte_idx + ch.len_utf8();
                    for lc in ch.to_lowercase() {
                        folded.push((lc, byte_idx, end_byte));
                    }
                }
                let nlen = needle_chars.len();
                if nlen > folded.len() {
                    return None;
                }
                let mut out: Option<String> = None;
                let mut last_byte = 0usize;
                let mut count = 0usize;
                let mut i = 0usize;
                while i + nlen <= folded.len() {
                    // Only start/end a match on original source-char boundaries.
                    let starts_at_boundary = i == 0 || folded[i - 1].1 != folded[i].1;
                    let ends_at_boundary =
                        i + nlen == folded.len() || folded[i + nlen - 1].2 != folded[i + nlen].2;
                    if starts_at_boundary
                        && ends_at_boundary
                        && folded[i..i + nlen]
                            .iter()
                            .zip(needle_chars.iter())
                            .all(|(&(fc, _, _), &nc)| fc == nc)
                    {
                        let match_start = folded[i].1;
                        let match_end = folded[i + nlen - 1].2;
                        let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
                        buf.push_str(&haystack[last_byte..match_start]);
                        buf.push_str(replace);
                        last_byte = match_end;
                        count += 1;
                        i += nlen;
                    } else {
                        i += 1;
                    }
                }
                if let Some(mut buf) = out {
                    buf.push_str(&haystack[last_byte..]);
                    Some((buf, count))
                } else {
                    None
                }
            }
        }
    }
}

fn split_text_near_middle(text: &str) -> (String, String) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    if let Some((a, b)) = trimmed.split_once('\n') {
        return (a.trim().to_string(), b.trim().to_string());
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() <= 1 {
        return (trimmed.to_string(), trimmed.to_string());
    }
    let mid = words.len() / 2;
    (words[..mid].join(" "), words[mid..].join(" "))
}

fn split_translation_near_middle(tr: &str) -> (Option<String>, Option<String>) {
    let trimmed = tr.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    if let Some((a, b)) = trimmed.split_once('\n') {
        let la = a.trim();
        let rb = b.trim();
        return (
            (!la.is_empty()).then(|| la.to_string()),
            (!rb.is_empty()).then(|| rb.to_string()),
        );
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() <= 1 {
        // Don't duplicate single-word translation onto both halves.
        return (Some(trimmed.to_string()), None);
    }
    let mid = words.len() / 2;
    (Some(words[..mid].join(" ")), Some(words[mid..].join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_srt_vtt_ass_roundtrip_parsers_and_serializers() {
        let srt = "\u{FEFF}1\r\n00:00:01,250 --> 00:00:03,500\r\nHello <i>world</i>!\r\nSecond line\r\n\r\n2\r\n00:00:04,000 --> 00:00:06,100\r\nNext cue\r\n";
        let track = SubtitleTrack::parse_auto(srt, None).unwrap();
        assert_eq!(track.format, SubtitleFormat::Srt);
        assert_eq!(track.len(), 2);
        assert_eq!(track.cues()[0].start, TimestampUs::from_millis(1_250));
        assert_eq!(track.cues()[0].end, TimestampUs::from_millis(3_500));
        assert_eq!(track.cues()[0].text, "Hello <i>world</i>!\nSecond line");
        assert_eq!(track.cues()[0].visible_char_count(), 23); // "Hello world!" (12) + "Second line" (11)

        // Round-trip through VTT
        let vtt_str = track.to_vtt();
        let from_vtt = SubtitleTrack::parse_auto(&vtt_str, None).unwrap();
        assert_eq!(from_vtt.format, SubtitleFormat::Vtt);
        assert_eq!(from_vtt.len(), 2);
        assert_eq!(from_vtt.cues()[0].text, track.cues()[0].text);

        // Round-trip through ASS
        let ass_str = track.to_ass();
        let from_ass = SubtitleTrack::parse_auto(&ass_str, None).unwrap();
        assert_eq!(from_ass.format, SubtitleFormat::Ass);
        assert_eq!(from_ass.len(), 2);
        assert_eq!(from_ass.cues()[0].text, track.cues()[0].text);
        assert_eq!(from_ass.cues()[1].start, TimestampUs::from_millis(4_000));
    }

    #[test]
    fn test_subtitle_linter_and_auto_fix_overlaps() {
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        // Fast CPS (>20 CPS) + overlapping with cue 2 + 3 lines
        let id1 = track
            .add_cue(
                TimestampUs::from_millis(0),
                TimestampUs::from_millis(1_200),
                "Line one is very long indeed\nLine two\nLine three",
            )
            .unwrap();
        let _id2 = track
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(1_300), // TooShort (<500ms)
                "Hi",
            )
            .unwrap();

        let issues = track.lint(SubtitleLintConfig::default());
        assert!(
            issues
                .iter()
                .any(|i| i.cue_id == id1 && matches!(i.kind, SubtitleIssueKind::HighCps { .. }))
        );
        assert!(
            issues.iter().any(|i| i.cue_id == id1
                && matches!(i.kind, SubtitleIssueKind::TooManyLines { lines: 3 }))
        );
        assert!(
            issues
                .iter()
                .any(|i| i.cue_id == id1 && matches!(i.kind, SubtitleIssueKind::Overlap { .. }))
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i.kind, SubtitleIssueKind::TooShort { .. }))
        );

        let fixed = track.fix_overlaps();
        assert_eq!(fixed, 1);
        assert_eq!(track.cues()[0].end, TimestampUs::from_millis(1_000));
        assert!(track.undo());
        assert_eq!(track.cues()[0].end, TimestampUs::from_millis(1_200));
    }

    #[test]
    fn test_subtitle_remap_for_merged_and_separate_cuts() {
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        // Cue 1: [0.5s .. 2.5s] -> straddles end of seg 1 [0s..2s] -> clipped to [0.5s..2.0s]
        track
            .add_cue(
                TimestampUs::from_millis(500),
                TimestampUs::from_millis(2_500),
                "First",
            )
            .unwrap();
        // Cue 2: [2.5s .. 3.5s] -> completely inside cut-out gap [2s..4s] -> dropped!
        track
            .add_cue(
                TimestampUs::from_millis(2_500),
                TimestampUs::from_millis(3_500),
                "Dropped",
            )
            .unwrap();
        // Cue 3: [4.5s .. 5.5s] -> inside seg 2 [4s..6s] -> shifted to [2.5s..3.5s] in merged output!
        track
            .add_cue(
                TimestampUs::from_millis(4_500),
                TimestampUs::from_millis(5_500),
                "Second",
            )
            .unwrap();

        let ranges = vec![
            TimeRange::new(TimestampUs::ZERO, TimestampUs::from_millis(2_000)).unwrap(),
            TimeRange::new(
                TimestampUs::from_millis(4_000),
                TimestampUs::from_millis(6_000),
            )
            .unwrap(),
        ];

        let merged = track.remap_for_ranges(&ranges, true);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].len(), 2);
        assert_eq!(merged[0].cues()[0].text, "First");
        assert_eq!(merged[0].cues()[0].start, TimestampUs::from_millis(500));
        assert_eq!(merged[0].cues()[0].end, TimestampUs::from_millis(2_000));
        assert_eq!(merged[0].cues()[1].text, "Second");
        assert_eq!(merged[0].cues()[1].start, TimestampUs::from_millis(2_500));
        assert_eq!(merged[0].cues()[1].end, TimestampUs::from_millis(3_500));

        let separate = track.remap_for_ranges(&ranges, false);
        assert_eq!(separate.len(), 2);
        assert_eq!(separate[0].cues()[0].start, TimestampUs::from_millis(500));
        assert_eq!(separate[0].cues()[0].end, TimestampUs::from_millis(2_000));
        assert_eq!(separate[1].cues()[0].start, TimestampUs::from_millis(500));
        assert_eq!(separate[1].cues()[0].end, TimestampUs::from_millis(1_500));
    }

    #[test]
    fn test_cue_split_merge_shift_and_undo() {
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        let id1 = track
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(5_000),
                "Hello brave new world",
            )
            .unwrap();
        let id2 = track
            .split_cue_at(id1, TimestampUs::from_millis(3_000))
            .unwrap();
        assert_eq!(track.len(), 2);
        assert_eq!(track.cues()[0].text, "Hello brave");
        assert_eq!(track.cues()[1].text, "new world");
        assert_eq!(track.cues()[1].id, id2);

        track.merge_with_next(id1).unwrap();
        assert_eq!(track.len(), 1);
        assert_eq!(track.cues()[0].text, "Hello brave\nnew world");

        track.shift_all(500_000);
        assert_eq!(track.cues()[0].start, TimestampUs::from_millis(1_500));
        assert_eq!(track.cues()[0].end, TimestampUs::from_millis(5_500));

        assert!(track.undo());
        assert_eq!(track.cues()[0].start, TimestampUs::from_millis(1_000));
    }

    #[test]
    fn test_subtitle_audit_edge_cases_identical_start_whitespace_blocks_and_markup() {
        // 1. Whitespace-only separator line + VTT cue named `NOTE_1` + unmatched `<3`
        let vtt = "WEBVTT\n\nNOTE this is a comment\n   \nNOTE_1\n00:00:01.000 --> 00:00:03.000\nI <3 <i>Rust</i>!\n\t\n00:00:04.000 --> 00:00:06.000\nSecond\n";
        let parsed = SubtitleTrack::parse_vtt(vtt).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(strip_markup_tags(&parsed.cues()[0].text), "I <3 Rust!");
        assert_eq!(parsed.cues()[0].visible_char_count(), 10);

        // 2. Identical start overlap -> fix_overlaps eliminates all overlap issues!
        let mut dup = SubtitleTrack::new(SubtitleFormat::Srt);
        dup.add_cue(
            TimestampUs::from_millis(1_000),
            TimestampUs::from_millis(3_000),
            "A",
        )
        .unwrap();
        dup.add_cue(
            TimestampUs::from_millis(1_000),
            TimestampUs::from_millis(4_000),
            "B",
        )
        .unwrap();
        let fixed = dup.fix_overlaps();
        assert_eq!(fixed, 1);
        let overlaps = dup
            .lint(SubtitleLintConfig::default())
            .into_iter()
            .filter(|i| matches!(i.kind, SubtitleIssueKind::Overlap { .. }))
            .count();
        assert_eq!(overlaps, 0);

        // 3. Adjacent merged segments coalesce a straddling cue seamlessly without flickering duplicates!
        let mut straddle = SubtitleTrack::new(SubtitleFormat::Srt);
        straddle
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(4_000),
                "Continuous",
            )
            .unwrap();
        let adj = vec![
            TimeRange::new(TimestampUs::ZERO, TimestampUs::from_millis(2_500)).unwrap(),
            TimeRange::new(
                TimestampUs::from_millis(2_500),
                TimestampUs::from_millis(5_000),
            )
            .unwrap(),
        ];
        let remapped = straddle.remap_for_ranges(&adj, true);
        assert_eq!(remapped[0].len(), 1);
        assert_eq!(remapped[0].cues()[0].start, TimestampUs::from_millis(1_000));
        assert_eq!(remapped[0].cues()[0].end, TimestampUs::from_millis(4_000));
    }

    #[test]
    fn test_filler_detection_batch_delete_and_spoken_ranges() {
        assert!(is_filler_text("Um..."));
        assert!(is_filler_text("<i>Uh, um!</i>"));
        assert!(is_filler_text("You know,"));
        assert!(!is_filler_text("I like Rust programming"));
        assert!(!is_filler_text("Welcome to SnipMux"));

        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        let c1 = track
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(2_500),
                "Hello world",
            )
            .unwrap();
        let c2 = track
            .add_cue(
                TimestampUs::from_millis(3_000),
                TimestampUs::from_millis(3_600),
                "Um...",
            )
            .unwrap();
        let c3 = track
            .add_cue(
                TimestampUs::from_millis(5_000),
                TimestampUs::from_millis(6_500),
                "Great demo",
            )
            .unwrap();
        let fillers = track.find_filler_cue_ids();
        assert_eq!(fillers, vec![c2]);

        let removed = track.delete_cues(&fillers);
        assert_eq!(removed, 1);
        assert_eq!(track.len(), 2);
        assert_eq!(track.cues()[0].id, c1);
        assert_eq!(track.cues()[1].id, c3);

        let spoken = track.spoken_ranges(
            TimestampUs::from_millis(150),
            TimestampUs::from_millis(10_000),
        );
        assert_eq!(spoken.len(), 2);
        assert_eq!(spoken[0].start, TimestampUs::from_millis(850));
        assert_eq!(spoken[0].end, TimestampUs::from_millis(2_650));
        assert_eq!(spoken[1].start, TimestampUs::from_millis(4_850));
        assert_eq!(spoken[1].end, TimestampUs::from_millis(6_650));
    }

    #[test]
    fn test_styled_ass_presets_and_karaoke_tags() {
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        track
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(3_000),
                "Hello Rust\nWorld",
            )
            .unwrap();

        let shorts = track.to_styled_ass(CaptionStylePreset::ShortsBoldYellow);
        assert!(shorts.contains("&H0000EAFF"));
        assert!(shorts.contains(r"HELLO RUST\NWORLD"));

        let karaoke = track.to_styled_ass(CaptionStylePreset::KaraokeHighlight);
        assert!(karaoke.contains(r"{\kf"));
        assert!(karaoke.contains(r"\N"));
        // Verify centisecond durations sum to 200 cs (= 2.0s).
        let sum_cs: usize = karaoke
            .split(r"{\kf")
            .skip(1)
            .map(|part| part.split('}').next().unwrap().parse::<usize>().unwrap())
            .sum();
        assert_eq!(sum_cs, 200);

        let mono = track.to_styled_ass(CaptionStylePreset::MinimalMono);
        assert!(mono.contains("Consolas"));
        assert!(mono.contains(",3,10.0,"));
    }

    #[test]
    fn test_search_and_bulk_find_replace_with_undo() {
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        let c1 = track
            .add_cue(
                TimestampUs::from_millis(0),
                TimestampUs::from_millis(2_000),
                "Welcome to snipmux, the fast SnipMux cutter",
            )
            .unwrap();
        let c2 = track
            .add_cue(
                TimestampUs::from_millis(2_500),
                TimestampUs::from_millis(4_000),
                "Another clip here",
            )
            .unwrap();
        let c3 = track
            .add_cue(
                TimestampUs::from_millis(4_500),
                TimestampUs::from_millis(6_000),
                "Try SNIPMUX today!",
            )
            .unwrap();

        assert_eq!(track.search_cue_ids("snipmux"), vec![c1, c3]);
        assert_eq!(track.search_cue_ids("clip"), vec![c2]);
        assert_eq!(track.search_cue_ids(""), vec![c1, c2, c3]);

        // Case-insensitive bulk find/replace across all cues in a single undoable action.
        let replaced = track.find_and_replace_all("snipmux", "SnipMux Studio", false);
        assert_eq!(replaced, 3);
        assert_eq!(
            track.cues()[0].text,
            "Welcome to SnipMux Studio, the fast SnipMux Studio cutter"
        );
        assert_eq!(track.cues()[2].text, "Try SnipMux Studio today!");
        assert_eq!(track.undo_label(), Some("Replace Text"));

        assert!(track.undo());
        assert_eq!(track.cues()[2].text, "Try SNIPMUX today!");

        // Case-sensitive mode matches exact casing only.
        let exact = track.find_and_replace_all("SNIPMUX", "SnipMux", true);
        assert_eq!(exact, 1);
        assert_eq!(track.cues()[2].text, "Try SnipMux today!");
    }

    #[test]
    fn test_whisper_json_word_timings_and_exact_karaoke_ass() {
        let json = r#"{
            "transcription": [
                {
                    "offsets": { "from": 1000, "to": 3200 },
                    "text": " Hello SnipMux!",
                    "tokens": [
                        { "text": "[_BEG_]", "offsets": { "from": 1000, "to": 1000 } },
                        { "text": " Hello", "offsets": { "from": 1000, "to": 1500 } },
                        { "text": " Snip", "offsets": { "from": 2000, "to": 2600 } },
                        { "text": "Mux", "offsets": { "from": 2600, "to": 3100 } },
                        { "text": "!", "offsets": { "from": 3100, "to": 3200 } }
                    ]
                }
            ]
        }"#;
        let track = SubtitleTrack::parse_whisper_json(json).unwrap();
        assert_eq!(track.len(), 1);
        let cue = &track.cues()[0];
        assert_eq!(cue.words.len(), 2);
        assert_eq!(cue.words[0].text, "Hello");
        assert_eq!(cue.words[0].start, TimestampUs::from_millis(1000));
        assert_eq!(cue.words[0].end, TimestampUs::from_millis(1500));
        assert_eq!(cue.words[1].text, "SnipMux!");
        assert_eq!(cue.words[1].start, TimestampUs::from_millis(2000));
        assert_eq!(cue.words[1].end, TimestampUs::from_millis(3200));

        assert_eq!(
            cue.active_word_index_at(TimestampUs::from_millis(1200)),
            Some(0)
        );
        assert_eq!(
            cue.active_word_index_at(TimestampUs::from_millis(2400)),
            Some(1)
        );

        let ass = track.to_styled_ass(CaptionStylePreset::KaraokeHighlight);
        assert!(ass.contains(r"{\kf50}Hello"));
        assert!(ass.contains(r"{\k50}"));
        assert!(ass.contains(r"{\kf120}SnipMux!"));
    }

    #[test]
    fn test_bilingual_balance_strip_hi_and_point_sync_fps() {
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        let c1 = track
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(4_000),
                "[MUSIC] Welcome everyone to this super fast pure Rust lossless video trimming tutorial today!",
            )
            .unwrap();
        let _c2 = track
            .add_cue(
                TimestampUs::from_millis(5_000),
                TimestampUs::from_millis(7_000),
                "(laughter)",
            )
            .unwrap();
        let c3 = track
            .add_cue(
                TimestampUs::from_millis(10_000),
                TimestampUs::from_millis(12_000),
                "Goodbye now.",
            )
            .unwrap();

        // Strip HI removes [MUSIC] inline and drops pure (laughter) cue.
        assert_eq!(track.strip_hearing_impaired(), 2);
        assert_eq!(track.len(), 2);
        assert!(!track.cues()[0].text.contains("[MUSIC]"));

        // Auto-balance wraps long cue into 2 clean lines.
        assert_eq!(track.auto_balance_lines(42), 1);
        assert_eq!(track.cues()[0].line_count(), 2);

        // Bilingual translation + SRT & ASS dual output.
        let mut trans = SubtitleTrack::new(SubtitleFormat::Srt);
        trans
            .add_cue(
                TimestampUs::from_millis(1_200),
                TimestampUs::from_millis(3_800),
                "¡Bienvenidos todos!",
            )
            .unwrap();
        trans
            .add_cue(
                TimestampUs::from_millis(10_100),
                TimestampUs::from_millis(11_900),
                "Adiós ahora.",
            )
            .unwrap();
        assert_eq!(track.import_translations_from(&trans), 2);
        assert!(track.has_translations());
        assert!(track.to_srt().contains("¡Bienvenidos todos!"));
        let ass = track.to_styled_ass(CaptionStylePreset::BroadcastClean);
        assert!(ass.contains("Style: Secondary,"));
        assert!(ass.contains("Dialogue: 0,0:00:10.00,0:00:12.00,Secondary,,0,0,0,,Adiós ahora."));

        // Update single cue translation directly.
        track
            .update_cue_translation(c3, Some("Hasta luego.".into()))
            .unwrap();
        assert_eq!(track.cues()[1].translation.as_deref(), Some("Hasta luego."));

        // 2-Point sync shifts + stretches linearly (1s->2s, 10s->20s => scale 2.0, offset 0).
        assert!(track.point_sync(
            TimestampUs::from_millis(1_000),
            TimestampUs::from_millis(2_000),
            TimestampUs::from_millis(10_000),
            TimestampUs::from_millis(20_000),
        ));
        assert_eq!(track.cues()[0].start, TimestampUs::from_millis(2_000));
        assert_eq!(track.cues()[1].start, TimestampUs::from_millis(20_000));
        assert!(track.undo());
        assert_eq!(track.cues()[0].start, TimestampUs::from_millis(1_000));

        // FPS drift conversion (25 -> 23.976 stretches slightly).
        assert!(track.convert_fps_drift(25.0, 23.976));
        assert!(track.cues()[1].start > TimestampUs::from_millis(10_400));
        assert_eq!(track.cues()[0].id, c1);

        // Custom caption style emits accurate BGR ASS color, alignment, size, and BorderStyle=3 box.
        let custom = CustomCaptionStyle {
            font_name: "Impact".into(),
            font_size: 72,
            primary_rgb: [36, 218, 198], // Teal -> BGR = C6DA24
            outline_rgb: [0, 0, 0],
            outline_width: 4,
            bold: true,
            background_box: true,
            position: CaptionPosition::Top,
            margin_v: 80,
        };
        let custom_ass = track.to_styled_ass_with_custom(CaptionStylePreset::Custom, Some(&custom));
        assert!(custom_ass.contains("Style: Default,Impact,72,&H00C6DA24,"));
        assert!(custom_ass.contains(",3,4.0,0.0,8,48,48,80,1"));
    }

    #[test]
    fn test_subtitle_phase2_bug_fixes_and_new_apis() {
        // 1. Editing cue text or timing keeps karaoke words in sync (clears stale words on text edit,
        //    rescales words on timing edit, and splits text+words together on split_cue_at).
        let json = r#"{
            "transcription": [{
                "offsets": { "from": 1000, "to": 4000 },
                "text": " Alpha Beta Gamma Delta",
                "tokens": [
                    { "text": " Alpha", "offsets": { "from": 1000, "to": 1600 } },
                    { "text": " Beta", "offsets": { "from": 1700, "to": 2300 } },
                    { "text": " Gamma", "offsets": { "from": 2500, "to": 3100 } },
                    { "text": " Delta", "offsets": { "from": 3200, "to": 4000 } }
                ]
            }]
        }"#;
        let mut track = SubtitleTrack::parse_whisper_json(json).unwrap();
        let id = track.cues()[0].id;
        assert_eq!(track.cues()[0].words.len(), 4);

        // Split at 1800ms: only "Alpha" (<1800) + "Beta" (1700<1800, clamped to 1800) vs "Gamma Delta".
        let right_id = track
            .split_cue_at(id, TimestampUs::from_millis(2_400))
            .unwrap();
        assert_eq!(track.cues()[0].text, "Alpha Beta");
        assert_eq!(track.cues()[0].words.len(), 2);
        assert_eq!(track.cues()[1].id, right_id);
        assert_eq!(track.cues()[1].text, "Gamma Delta");
        assert_eq!(track.cues()[1].words.len(), 2);

        // Undo & redo split using compact delta undo.
        assert!(track.undo());
        assert_eq!(track.len(), 1);
        assert_eq!(track.cues()[0].words.len(), 4);
        assert!(track.redo());
        assert_eq!(track.len(), 2);
        assert!(track.undo());

        // Timing drag rescales words proportionally inside new bounds.
        track
            .set_cue_timing(
                id,
                TimestampUs::from_millis(2_000),
                TimestampUs::from_millis(5_000),
            )
            .unwrap();
        assert_eq!(
            track.cues()[0].words[0].start,
            TimestampUs::from_millis(2_000)
        );
        assert_eq!(
            track.cues()[0].words[3].end,
            TimestampUs::from_millis(5_000)
        );

        // Text edit clears stale Whisper words so karaoke ASS renders the NEW text!
        track.update_cue_text(id, "Edited Hello").unwrap();
        assert!(track.cues()[0].words.is_empty());
        let karaoke_edited = track.to_styled_ass(CaptionStylePreset::KaraokeHighlight);
        assert!(karaoke_edited.contains("Edited"));
        assert!(!karaoke_edited.contains("Alpha"));

        // Undo restores original Whisper words!
        assert!(track.undo());
        assert_eq!(track.cues()[0].words.len(), 4);

        // 2. Coalesced remap_for_ranges preserves second-half word timings.
        let adj = vec![
            TimeRange::new(TimestampUs::ZERO, TimestampUs::from_millis(3_400)).unwrap(),
            TimeRange::new(
                TimestampUs::from_millis(3_400),
                TimestampUs::from_millis(6_000),
            )
            .unwrap(),
        ];
        let merged = track.remap_for_ranges(&adj, true);
        assert_eq!(merged[0].len(), 1);
        assert_eq!(merged[0].cues()[0].words.len(), 4);

        // 3. 3-way overlap with identical starts + nearby cue resolves cleanly with 0 overlaps and no teleport.
        let mut ov = SubtitleTrack::new(SubtitleFormat::Srt);
        ov.add_cue(
            TimestampUs::from_millis(1_000),
            TimestampUs::from_millis(5_000),
            "A",
        )
        .unwrap();
        ov.add_cue(
            TimestampUs::from_millis(1_000),
            TimestampUs::from_millis(5_000),
            "B",
        )
        .unwrap();
        let c3_id = ov
            .add_cue(
                TimestampUs::from_millis(1_500),
                TimestampUs::from_millis(2_000),
                "C",
            )
            .unwrap();
        assert!(ov.fix_overlaps() >= 1);
        let remaining_ov = ov
            .lint(SubtitleLintConfig::default())
            .into_iter()
            .filter(|i| matches!(i.kind, SubtitleIssueKind::Overlap { .. }))
            .count();
        assert_eq!(remaining_ov, 0);
        let c3 = ov.cues().iter().find(|c| c.id == c3_id).unwrap();
        assert_eq!(c3.start, TimestampUs::from_millis(1_500));
        assert_eq!(c3.end, TimestampUs::from_millis(2_000));

        // 4. ASS escaping for braces in MinimalMono, sub-10ms cue centiseconds, case-insensitive parse_ass,
        //    and VTT `-->` escaping.
        let mut code_track = SubtitleTrack::new(SubtitleFormat::Ass);
        code_track
            .add_cue(
                TimestampUs::from_millis(1_000),
                TimestampUs::from_millis(1_005), // 5ms cue
                "fn main() { x --> y }",
            )
            .unwrap();
        let mono_ass = code_track.to_styled_ass(CaptionStylePreset::MinimalMono);
        assert!(mono_ass.contains(r"\{ x --> y }"));
        // Sub-10ms cue must still have End > Start in ASS so round-trip does not drop it.
        let reparsed_ass = SubtitleTrack::parse_ass(&mono_ass.to_lowercase()).unwrap();
        assert_eq!(reparsed_ass.len(), 1);
        assert_eq!(reparsed_ass.cues()[0].text, "fn main() { x --> y }");
        let vtt = code_track.to_vtt();
        assert!(vtt.contains("x --&gt; y"));

        // 5. strip_hi_annotations preserves unmatched `:(` and strips multi-line `[...\n...]`.
        let mut hi = SubtitleTrack::new(SubtitleFormat::Srt);
        hi.add_cue(
            TimestampUs::ZERO,
            TimestampUs::from_millis(2_000),
            "[dramatic music\nplaying] Sad :( face",
        )
        .unwrap();
        assert_eq!(hi.strip_hearing_impaired(), 1);
        assert_eq!(hi.cues()[0].text, "Sad :( face");

        // 6. Unicode case-insensitive replace (`İ` -> `i\u{307}`) works cleanly.
        let mut uni = SubtitleTrack::new(SubtitleFormat::Srt);
        uni.add_cue(
            TimestampUs::ZERO,
            TimestampUs::from_millis(2_000),
            "Welcome to İstanbul!",
        )
        .unwrap();
        assert_eq!(uni.find_and_replace_all("istanbul", "IST", false), 0);
        assert_eq!(uni.find_and_replace_all("İstanbul", "Istanbul", false), 1);
        assert_eq!(uni.cues()[0].text, "Welcome to Istanbul!");

        // 7. New cross-crate APIs: clone_without_history, active_cues_iter_at, count_filler_cues,
        //    and active_word_index_at bounds check.
        assert!(track.can_undo());
        let stripped_clone = track.clone_without_history();
        assert_eq!(stripped_clone.cues(), track.cues());
        assert!(!stripped_clone.can_undo());
        assert!(!stripped_clone.can_redo());
        assert_eq!(
            track
                .active_cues_iter_at(TimestampUs::from_millis(2_500))
                .count(),
            1
        );
        assert_eq!(
            track.cues()[0].active_word_index_at(TimestampUs::from_millis(500)),
            None
        );

        let mut fillers = SubtitleTrack::new(SubtitleFormat::Srt);
        fillers
            .add_cue(TimestampUs::ZERO, TimestampUs::from_millis(500), "Um, uh!")
            .unwrap();
        fillers
            .add_cue(
                TimestampUs::from_millis(600),
                TimestampUs::from_millis(1_200),
                "Hello world",
            )
            .unwrap();
        assert_eq!(fillers.count_filler_cues(), 1);
    }
}
