use crate::time::{TimeRange, TimestampUs};
use serde::{Deserialize, Serialize};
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
    /// when available, or falling back to proportional character-weighted progress.
    pub fn active_word_index_at(&self, playhead: TimestampUs) -> Option<usize> {
        if !self.words.is_empty() {
            if playhead < self.words[0].start {
                return Some(0);
            }
            let mut active = 0usize;
            for (i, w) in self.words.iter().enumerate() {
                if playhead >= w.start {
                    active = i;
                } else {
                    break;
                }
            }
            return Some(active);
        }
        let clean = strip_markup_tags(&self.text);
        let words: Vec<&str> = clean.split_whitespace().collect();
        if words.is_empty() {
            return None;
        }
        let dur = self.duration().0.max(1) as f64;
        let frac = ((playhead.0 - self.start.0) as f64 / dur).clamp(0.0, 0.9999);
        Some(((frac * words.len() as f64) as usize).min(words.len() - 1))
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
struct SubtitleSnapshot {
    cues: Vec<SubtitleCue>,
    active_cue_id: Option<u64>,
    next_id: u64,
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
    undo_stack: Vec<SubtitleSnapshot>,
    #[serde(skip)]
    redo_stack: Vec<SubtitleSnapshot>,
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
            undo_stack: Vec::new(),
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

    /// Returns all cues visible at `playhead` in O(log N + k) time using sorted cue starts
    /// and the cached maximum cue duration (exact even with overlapping multi-speaker cues).
    pub fn active_cues_at(&self, playhead: TimestampUs) -> Vec<&SubtitleCue> {
        self.cues_in_window(playhead, playhead)
            .iter()
            .filter(|c| c.start <= playhead && playhead < c.end)
            .collect()
    }

    fn snapshot(&self, action_label: &'static str) -> SubtitleSnapshot {
        SubtitleSnapshot {
            cues: self.cues.clone(),
            active_cue_id: self.active_cue_id,
            next_id: self.next_id,
            action_label,
        }
    }

    fn push_undo_labeled(&mut self, label: &'static str) {
        if self.undo_stack.len() >= MAX_SUBTITLE_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.snapshot(label));
        self.redo_stack.clear();
    }

    /// Saves a single explicit undo checkpoint (used before starting a continuous timeline cue drag).
    pub fn push_undo_checkpoint(&mut self) {
        self.push_undo_labeled("Drag Cue Timing");
    }

    pub fn undo_label(&self) -> Option<&'static str> {
        self.undo_stack.last().map(|s| s.action_label)
    }

    pub fn redo_label(&self) -> Option<&'static str> {
        self.redo_stack.last().map(|s| s.action_label)
    }

    /// Undoably clears all cues from this track.
    pub fn clear(&mut self) {
        if self.cues.is_empty() {
            return;
        }
        self.push_undo_labeled("Clear Subtitles");
        self.cues.clear();
        self.active_cue_id = None;
        self.max_cue_duration_us = 0;
    }

    /// Sanitizes cues, ordering, and `next_id` after deserialization from external JSON.
    pub fn sanitize(&mut self) {
        self.cues.retain(|c| c.start.0 >= 0 && c.end > c.start);
        self.sort_cues();
        let max_id = self.cues.iter().map(|c| c.id).max().unwrap_or(0);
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

    fn restore(&mut self, snap: SubtitleSnapshot) {
        self.cues = snap.cues;
        self.active_cue_id = snap.active_cue_id;
        self.next_id = snap.next_id;
        self.recompute_max_duration();
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_stack.pop() {
            let label = prev.action_label;
            let cur = self.snapshot(label);
            self.redo_stack.push(cur);
            self.restore(prev);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_stack.pop() {
            let label = next.action_label;
            let cur = self.snapshot(label);
            self.undo_stack.push(cur);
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

    fn sort_cues(&mut self) {
        self.cues.sort_by_key(|c| (c.start, c.end, c.id));
        self.recompute_max_duration();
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
        self.push_undo_labeled("Add Cue");
        let id = self.next_id;
        self.next_id += 1;
        self.cues.push(SubtitleCue {
            id,
            start: s,
            end: e,
            text: text.into(),
            style: None,
            words: Vec::new(),
            translation: None,
        });
        self.sort_cues();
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
        self.push_undo_labeled("Edit Cue Text");
        self.cues[idx].text = new_text;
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
            self.push_undo_labeled("Edit Cue Timing");
        }
        self.cues[idx].start = s;
        self.cues[idx].end = e;
        self.sort_cues();
        Ok(())
    }

    pub fn delete_cue(&mut self, cue_id: u64) -> Result<(), SubtitleError> {
        let idx = self
            .cues
            .iter()
            .position(|c| c.id == cue_id)
            .ok_or(SubtitleError::CueNotFound(cue_id))?;
        self.push_undo_labeled("Delete Cue");
        let removed = self.cues.remove(idx);
        if removed.duration().0 >= self.max_cue_duration_us {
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

    /// Splits a cue at `split_at`, dividing its text near the midpoint word boundary.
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

        let (left_text, right_text) = split_text_near_middle(&cue.text);
        let orig_end = cue.end;
        let orig_style = cue.style.clone();
        let (left_words, right_words): (Vec<WordTiming>, Vec<WordTiming>) =
            cue.words.iter().cloned().partition(|w| w.start < split_at);
        let orig_translation = cue.translation.clone();

        self.push_undo_labeled("Split Cue");
        let new_id = self.next_id;
        self.next_id += 1;

        self.cues[idx].end = split_at;
        self.cues[idx].text = left_text;
        self.cues[idx].words = left_words;
        self.cues.insert(
            idx + 1,
            SubtitleCue {
                id: new_id,
                start: split_at,
                end: orig_end,
                text: right_text,
                style: orig_style,
                words: right_words,
                translation: orig_translation.filter(|t| !t.trim().is_empty()),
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
        self.push_undo_labeled("Merge Cues");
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
        cur.words.extend(next.words);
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
        self.push_undo_labeled("Shift All Cues");
        for cue in &mut self.cues {
            let dur = cue.duration().0.max(1_000);
            let max_start = i64::MAX.saturating_sub(dur);
            let new_start = cue.start.0.saturating_add(delta_us).clamp(0, max_start);
            let actual_delta = new_start.saturating_sub(cue.start.0);
            let new_end = new_start.saturating_add(dur);
            cue.start = TimestampUs(new_start);
            cue.end = TimestampUs(new_end);
            for w in &mut cue.words {
                w.start = TimestampUs(w.start.0.saturating_add(actual_delta).max(0));
                w.end = TimestampUs(w.end.0.saturating_add(actual_delta).max(w.start.0 + 1_000));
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
        self.push_undo_labeled("Edit Translation");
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
            for oc in &other.cues {
                let s = cue.start.max(oc.start);
                let e = cue.end.min(oc.end);
                let ov = e.0 - s.0;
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
        self.push_undo_labeled("Import Translations");
        for (cue, trans) in self.cues.iter_mut().zip(matched) {
            if let Some(t) = trans {
                cue.translation = Some(t);
            }
        }
        count
    }

    /// Re-wraps overly long or >2-line cues into at most 2 balanced lines (`<= max_chars_per_line`,
    /// preferring punctuation breaks near the midpoint) in a single undoable edit.
    pub fn auto_balance_lines(&mut self, max_chars_per_line: usize) -> usize {
        let limit = max_chars_per_line.max(16);
        let mut updates: Vec<Option<String>> = Vec::with_capacity(self.cues.len());
        let mut changed = 0usize;
        for cue in &self.cues {
            let balanced = balance_cue_lines(&cue.text, limit);
            if balanced != cue.text {
                changed += 1;
                updates.push(Some(balanced));
            } else {
                updates.push(None);
            }
        }
        if changed == 0 {
            return 0;
        }
        self.push_undo_labeled("Auto-Balance Lines");
        for (cue, upd) in self.cues.iter_mut().zip(updates) {
            if let Some(next) = upd {
                cue.text = next;
            }
        }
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
                new_cues.push(cloned);
            } else {
                new_cues.push(cue.clone());
            }
        }
        if changed == 0 {
            return 0;
        }
        self.push_undo_labeled("Strip HI Tags");
        self.cues = new_cues;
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
        let orig_span = orig_b.0 - orig_a.0;
        let target_span = target_b.0 - target_a.0;
        if self.cues.is_empty() || orig_span <= 0 || target_span <= 0 {
            return false;
        }
        let scale = target_span as f64 / orig_span as f64;
        if !scale.is_finite() || !(0.2..=5.0).contains(&scale) {
            return false;
        }
        let map_ts = |t: TimestampUs| -> TimestampUs {
            let mapped = target_a.0 as f64 + (t.0 - orig_a.0) as f64 * scale;
            TimestampUs(mapped.round().max(0.0) as i64)
        };
        self.push_undo_labeled("Point-Sync Subtitles");
        for cue in &mut self.cues {
            let new_start = map_ts(cue.start);
            let new_end = map_ts(cue.end).max(TimestampUs(new_start.0 + 10_000));
            cue.start = new_start;
            cue.end = new_end;
            for w in &mut cue.words {
                let ws = map_ts(w.start);
                let we = map_ts(w.end).max(TimestampUs(ws.0 + 1_000));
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
        self.push_undo_labeled("Convert Subtitle FPS");
        for cue in &mut self.cues {
            let new_start = TimestampUs(((cue.start.0 as f64) * scale).round().max(0.0) as i64);
            let new_end = TimestampUs(((cue.end.0 as f64) * scale).round().max(0.0) as i64)
                .max(TimestampUs(new_start.0 + 10_000));
            cue.start = new_start;
            cue.end = new_end;
            for w in &mut cue.words {
                let ws = TimestampUs(((w.start.0 as f64) * scale).round().max(0.0) as i64);
                let we = TimestampUs(((w.end.0 as f64) * scale).round().max(0.0) as i64)
                    .max(TimestampUs(ws.0 + 1_000));
                w.start = ws;
                w.end = we;
            }
        }
        self.sort_cues();
        true
    }

    /// Automatically resolves overlapping cue timings cleanly in a single undoable operation.
    pub fn fix_overlaps(&mut self) -> usize {
        if self.cues.len() < 2 {
            return 0;
        }
        let mut sorted = self.cues.clone();
        sorted.sort_by_key(|c| (c.start, c.end, c.id));
        let mut fixed = 0usize;
        for i in 0..sorted.len() - 1 {
            let next_start = sorted[i + 1].start;
            if sorted[i].end > next_start {
                if next_start > sorted[i].start {
                    sorted[i].end = next_start;
                } else {
                    // Identical start timestamps: split the shared window evenly so `end == next.start`
                    // and both cues stay strictly positive-duration without overlap.
                    let combined_end = sorted[i].end.max(sorted[i + 1].end);
                    let span = combined_end.0.saturating_sub(sorted[i].start.0);
                    let mid = TimestampUs(sorted[i].start.0.saturating_add((span / 2).max(1_000)));
                    sorted[i].end = mid;
                    sorted[i + 1].start = mid;
                    if sorted[i + 1].end <= mid {
                        sorted[i + 1].end = TimestampUs(mid.0.saturating_add(1_000));
                    }
                }
                fixed += 1;
            }
        }
        if fixed > 0 {
            self.push_undo_labeled("Fix Overlaps");
            sorted.sort_by_key(|c| (c.start, c.end, c.id));
            self.cues = sorted;
            self.recompute_max_duration();
        }
        fixed
    }

    /// Returns cue IDs matching `query` case-insensitively (empty query returns all cue IDs).
    pub fn search_cue_ids(&self, query: &str) -> Vec<u64> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return self.cues.iter().map(|c| c.id).collect();
        }
        self.cues
            .iter()
            .filter(|c| {
                c.text.to_lowercase().contains(&needle)
                    || strip_markup_tags(&c.text).to_lowercase().contains(&needle)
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
        let mut updated: Vec<Option<String>> = Vec::with_capacity(self.cues.len());
        let mut total_count = 0usize;
        for cue in &self.cues {
            let (next, count) = replace_occurrences(&cue.text, find, replace, case_sensitive);
            if count > 0 {
                total_count += count;
                updated.push(Some(next));
            } else {
                updated.push(None);
            }
        }
        if total_count == 0 {
            return 0;
        }
        self.push_undo_labeled("Replace Text");
        for (cue, maybe_new) in self.cues.iter_mut().zip(updated) {
            if let Some(new_text) = maybe_new {
                cue.text = new_text;
            }
        }
        total_count
    }

    /// Removes multiple cues by ID in a single undoable edit, returning how many were deleted.
    pub fn delete_cues(&mut self, ids: &[u64]) -> usize {
        if ids.is_empty() || self.cues.is_empty() {
            return 0;
        }
        let before = self.cues.len();
        let any_match = self.cues.iter().any(|c| ids.contains(&c.id));
        if !any_match {
            return 0;
        }
        self.push_undo_labeled("Delete Cues");
        self.cues.retain(|c| !ids.contains(&c.id));
        if self
            .active_cue_id
            .is_some_and(|aid| !self.cues.iter().any(|c| c.id == aid))
        {
            self.active_cue_id = self.cues.first().map(|c| c.id);
        }
        self.recompute_max_duration();
        before - self.cues.len()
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
                        // Coalesce seamless continuation of the same cue across adjacent kept ranges.
                        if let Some(&(_, prev_idx)) =
                            last_source_ids.iter().find(|&&(src_id, idx)| {
                                src_id == cue.id && out.cues[idx].end == new_start
                            })
                        {
                            out.cues[prev_idx].end = new_end;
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

        for lines in split_blank_line_blocks(&cleaned) {
            let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
                continue;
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
        }
        track.sort_cues();
        track.active_cue_id = track.cues.first().map(|c| c.id);
        Ok(track)
    }

    /// Parses `whisper-cli --output-json-full` (`-ojf`) JSON into a [`SubtitleTrack`] with true
    /// per-word [`WordTiming`] spans for exact karaoke sweep & word-level highlighting.
    pub fn parse_whisper_json(content: &str) -> Result<Self, SubtitleError> {
        let root: serde_json::Value = serde_json::from_str(content.trim_start_matches('\u{FEFF}'))
            .map_err(|e| SubtitleError::Parse(format!("invalid whisper JSON: {e}")))?;
        let segments = root
            .get("transcription")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                SubtitleError::Parse("whisper JSON missing `transcription` array".into())
            })?;

        let mut track = Self::new(SubtitleFormat::Srt);
        for seg in segments {
            let raw_text = seg
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if raw_text.is_empty() || raw_text.eq_ignore_ascii_case("[BLANK_AUDIO]") {
                continue;
            }
            let from_ms = seg
                .pointer("/offsets/from")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .max(0);
            let to_ms = seg
                .pointer("/offsets/to")
                .and_then(|v| v.as_i64())
                .unwrap_or(from_ms + 100)
                .max(from_ms + 10);
            let start = TimestampUs::from_millis(from_ms);
            let end = TimestampUs::from_millis(to_ms);

            // Reassemble BPE subword tokens into clean whole words with accurate start/end times.
            let mut words: Vec<WordTiming> = Vec::new();
            if let Some(tokens) = seg.get("tokens").and_then(|v| v.as_array()) {
                for tok in tokens {
                    let tok_text = tok.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let trimmed = tok_text.trim();
                    if trimmed.is_empty() || (trimmed.starts_with('[') && trimmed.ends_with(']')) {
                        continue;
                    }
                    let t_from = tok
                        .pointer("/offsets/from")
                        .and_then(|v| v.as_i64())
                        .map(TimestampUs::from_millis)
                        .unwrap_or(start)
                        .clamp(start, end);
                    let t_to = tok
                        .pointer("/offsets/to")
                        .and_then(|v| v.as_i64())
                        .map(TimestampUs::from_millis)
                        .unwrap_or(t_from)
                        .clamp(t_from, end);

                    let starts_new_word =
                        tok_text.starts_with(char::is_whitespace) || words.is_empty();
                    if starts_new_word {
                        words.push(WordTiming {
                            start: t_from,
                            end: t_to.max(TimestampUs(t_from.0 + 10_000)),
                            text: trimmed.to_string(),
                        });
                    } else if let Some(prev) = words.last_mut() {
                        prev.text.push_str(trimmed);
                        prev.end = prev.end.max(t_to);
                    }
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

        for lines in split_blank_line_blocks(&cleaned) {
            let first = lines[0].trim();
            if is_vtt_non_cue_header(first) {
                continue;
            }
            let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
                continue;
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
        }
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
                if let Some(title) = line.strip_prefix("Title:") {
                    let t = title.trim();
                    if !t.is_empty() {
                        track.title = Some(t.to_string());
                    }
                }
                continue;
            }

            if let Some(fmt_rest) = line.strip_prefix("Format:") {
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

            if let Some(rest) = line.strip_prefix("Dialogue:") {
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
                    .replace(r"\h", " ");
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
        let mut out = String::new();
        for (i, cue) in self.cues.iter().enumerate() {
            let mut body = sanitize_block_cue_text(&cue.text);
            if let Some(ref tr) = cue.translation
                && !tr.trim().is_empty()
            {
                body.push('\n');
                body.push_str(&sanitize_block_cue_text(tr));
            }
            out.push_str(&format!(
                "{}\n{} --> {}\n{}\n\n",
                i + 1,
                format_srt_ts(cue.start),
                format_srt_ts(cue.end),
                body
            ));
        }
        out
    }

    pub fn to_vtt(&self) -> String {
        let mut out = String::from("WEBVTT\n\n");
        for cue in &self.cues {
            let mut body = sanitize_block_cue_text(&cue.text);
            if let Some(ref tr) = cue.translation
                && !tr.trim().is_empty()
            {
                body.push('\n');
                body.push_str(&sanitize_block_cue_text(tr));
            }
            out.push_str(&format!(
                "{} --> {}\n{}\n\n",
                format_vtt_ts(cue.start),
                format_vtt_ts(cue.end),
                body
            ));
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

        let secondary_style_line = if self.has_translations() {
            "\nStyle: Secondary,Arial,40,&H00E5AD54,&H00FFFFFF,&H0010141A,&H90000000,0,0,0,0,100,100,0,0,1,2.0,1,2,40,40,18,1"
        } else {
            ""
        };

        let mut out = format!(
            "[Script Info]\n\
             Title: {title}\n\
             ScriptType: v4.00+\n\
             WrapStyle: 0\n\
             ScaledBorderAndShadow: yes\n\
             PlayResX: 1920\n\
             PlayResY: 1080\n\n\
             [V4+ Styles]\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
             {style_line}{secondary_style_line}\n\n\
             [Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
        );
        for cue in &self.cues {
            let style = if preset == CaptionStylePreset::BroadcastClean {
                cue.style
                    .as_deref()
                    .map(|s| s.replace([',', '\r', '\n'], ""))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Default".to_string())
            } else {
                "Default".to_string()
            };
            let normalized = cue.text.replace("\r\n", "\n").replace('\r', "\n");
            let rendered = match preset {
                CaptionStylePreset::ShortsBoldYellow => strip_markup_tags(&normalized)
                    .to_uppercase()
                    .replace('\n', r"\N"),
                CaptionStylePreset::KaraokeHighlight => {
                    if !cue.words.is_empty() {
                        build_karaoke_ass_from_words(cue)
                    } else {
                        build_karaoke_ass_text(&strip_markup_tags(&normalized), cue.duration())
                    }
                }
                CaptionStylePreset::BroadcastClean
                | CaptionStylePreset::MinimalMono
                | CaptionStylePreset::Custom => normalized.replace('\n', r"\N"),
            };
            out.push_str(&format!(
                "Dialogue: 0,{},{},{},,0,0,0,,{}\n",
                format_ass_ts(cue.start),
                format_ass_ts(cue.end),
                style,
                rendered
            ));
            if let Some(ref tr) = cue.translation
                && !tr.trim().is_empty()
            {
                let tr_norm = tr
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', r"\N");
                out.push_str(&format!(
                    "Dialogue: 0,{},{},Secondary,,0,0,0,,{}\n",
                    format_ass_ts(cue.start),
                    format_ass_ts(cue.end),
                    tr_norm
                ));
            }
        }
        out
    }
}

/// Builds exact ASS `{\kf<cs>}` karaoke tags directly from Whisper word-level timestamps,
/// inserting silent `{\k<gap>}` waits during inter-word pauses.
fn build_karaoke_ass_from_words(cue: &SubtitleCue) -> String {
    let mut parts = Vec::with_capacity(cue.words.len());
    let mut cursor_us = cue.start.0;
    for w in &cue.words {
        let gap_us = w.start.0.saturating_sub(cursor_us);
        if gap_us >= 20_000 {
            let gap_cs = ((gap_us + 5_000) / 10_000).max(1);
            parts.push(format!("{{\\k{gap_cs}}}"));
        }
        let dur_us = w.end.0.saturating_sub(w.start.0).max(20_000);
        let dur_cs = ((dur_us + 5_000) / 10_000).max(1);
        parts.push(format!("{{\\kf{dur_cs}}}{}", w.text));
        cursor_us = w.end.0.max(cursor_us);
    }
    parts.join(" ")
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

/// Strips hearing-impaired / SDH bracketed/parenthesized sound cues (`[MUSIC]`, `(sighs)`) and
/// music-note spans (`♪ ... ♪`), collapsing residual whitespace.
fn strip_hi_annotations(raw: &str) -> String {
    let mut out_lines = Vec::new();
    for line in raw.replace("\r\n", "\n").lines() {
        let trimmed = line.trim();
        // Drop pure musical-note lines (`♪ ... ♪`)
        if trimmed.starts_with('♪') && trimmed.ends_with('♪') {
            continue;
        }
        let mut buf = String::with_capacity(trimmed.len());
        let mut bracket_depth = 0usize;
        let mut paren_depth = 0usize;
        for ch in trimmed.chars() {
            match ch {
                '[' => bracket_depth += 1,
                ']' => bracket_depth = bracket_depth.saturating_sub(1),
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                '♪' | '♫' => {}
                _ if bracket_depth == 0 && paren_depth == 0 => buf.push(ch),
                _ => {}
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
    let total_cs = ((cue_duration.0.max(10_000) + 5_000) / 10_000) as usize;
    let lines: Vec<Vec<&str>> = text
        .split('\n')
        .map(|l| l.split_whitespace().collect())
        .collect();
    let total_words: usize = lines.iter().map(Vec::len).sum();
    if total_words == 0 {
        return text.replace('\n', r"\N");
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
                let proportional = (total_cs * weights[word_idx] / weight_sum).max(1);
                let max_allowed = remaining_cs.saturating_sub(words_left - 1).max(1);
                proportional.min(max_allowed)
            };
            remaining_cs = remaining_cs.saturating_sub(cs);
            word_idx += 1;
            parts.push(format!("{{\\kf{cs}}}{word}"));
        }
        rendered_lines.push(parts.join(" "));
    }
    rendered_lines.join(r"\N")
}

fn normalize_newlines(content: &str) -> String {
    content
        .trim_start_matches('\u{FEFF}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn split_blank_line_blocks(cleaned: &str) -> Vec<Vec<&str>> {
    let mut blocks = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for raw in cleaned.split('\n') {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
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

fn sanitize_block_cue_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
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

fn format_srt_ts(t: TimestampUs) -> String {
    t.format_hms_ms().replace('.', ",")
}

fn format_vtt_ts(t: TimestampUs) -> String {
    t.format_hms_ms()
}

fn format_ass_ts(t: TimestampUs) -> String {
    let abs_cs = (t.0.max(0)) / 10_000;
    let cs = abs_cs % 100;
    let total_secs = abs_cs / 100;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    format!("{hours}:{mins:02}:{secs:02}.{cs:02}")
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

/// Returns `true` when the entire cue consists of verbal filler words/hesitations
/// (never matching normal dialogue sentences that merely contain words like "like").
pub fn is_filler_text(raw: &str) -> bool {
    let stripped = strip_markup_tags(raw);
    let cleaned: String = stripped
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let phrase = words.join(" ");
    if matches!(
        phrase.as_str(),
        "um" | "umm"
            | "uh"
            | "uhh"
            | "uhm"
            | "erm"
            | "er"
            | "ah"
            | "ahh"
            | "hmm"
            | "hm"
            | "mm"
            | "mmm"
            | "mhm"
            | "uh huh"
            | "you know"
            | "i mean"
            | "like"
    ) {
        return true;
    }
    words.iter().all(|w| {
        matches!(
            *w,
            "um" | "umm"
                | "uh"
                | "uhh"
                | "uhm"
                | "erm"
                | "er"
                | "ah"
                | "ahh"
                | "hmm"
                | "hm"
                | "mm"
                | "mmm"
                | "mhm"
        )
    })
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

fn replace_occurrences(
    haystack: &str,
    find: &str,
    replace: &str,
    case_sensitive: bool,
) -> (String, usize) {
    if find.is_empty() {
        return (haystack.to_string(), 0);
    }
    if case_sensitive {
        let count = haystack.matches(find).count();
        if count == 0 {
            return (haystack.to_string(), 0);
        }
        return (haystack.replace(find, replace), count);
    }
    // Unicode-safe case-insensitive replacement without ever slicing mid-UTF-8 char.
    let needle_chars: Vec<char> = find.to_lowercase().chars().collect();
    if needle_chars.is_empty() {
        return (haystack.to_string(), 0);
    }
    let src_chars: Vec<char> = haystack.chars().collect();
    let mut out = String::with_capacity(haystack.len());
    let mut count = 0usize;
    let mut i = 0usize;
    while i < src_chars.len() {
        let mut matched = true;
        if i + needle_chars.len() <= src_chars.len() {
            for (k, &nc) in needle_chars.iter().enumerate() {
                let mut lower_iter = src_chars[i + k].to_lowercase();
                if lower_iter.next() != Some(nc) || lower_iter.next().is_some() {
                    matched = false;
                    break;
                }
            }
        } else {
            matched = false;
        }
        if matched {
            out.push_str(replace);
            count += 1;
            i += needle_chars.len();
        } else {
            out.push(src_chars[i]);
            i += 1;
        }
    }
    (out, count)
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
}
