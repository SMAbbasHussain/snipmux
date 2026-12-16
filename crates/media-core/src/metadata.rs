use crate::{Chapter, EffectiveSegment, TimeRange, TimestampUs};
use serde::{Deserialize, Serialize};

/// Lossless header-only display-matrix rotation (zero video re-encoding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub const ALL: &'static [Rotation] = &[
        Rotation::Deg0,
        Rotation::Deg90,
        Rotation::Deg180,
        Rotation::Deg270,
    ];

    pub fn degrees(self) -> i32 {
        match self {
            Rotation::Deg0 => 0,
            Rotation::Deg90 => 90,
            Rotation::Deg180 => 180,
            Rotation::Deg270 => 270,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Rotation::Deg0 => "0°",
            Rotation::Deg90 => "90°",
            Rotation::Deg180 => "180°",
            Rotation::Deg270 => "270°",
        }
    }

    pub fn next_cw(self) -> Self {
        match self {
            Rotation::Deg0 => Rotation::Deg90,
            Rotation::Deg90 => Rotation::Deg180,
            Rotation::Deg180 => Rotation::Deg270,
            Rotation::Deg270 => Rotation::Deg0,
        }
    }
}

/// Optional lossless container tags and display rotation applied during export.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerMetadata {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub rotation: Rotation,
}

impl ContainerMetadata {
    pub fn has_text_tags(&self) -> bool {
        !self.title.trim().is_empty()
            || !self.artist.trim().is_empty()
            || !self.comment.trim().is_empty()
    }

    pub fn has_overrides(&self) -> bool {
        self.has_text_tags() || self.rotation != Rotation::Deg0
    }
}

/// Escapes special characters required by FFmpeg's `FFMETADATA1` format (`\`, `=`, `;`, `#`, newline).
pub fn escape_ffmetadata_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '\\' | '=' | ';' | '#' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => {
                out.push('\\');
                out.push('\n');
            }
            '\r' => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Serializes global tags and chapter markers into FFmpeg `FFMETADATA1` format.
pub fn serialize_ffmetadata(metadata: &ContainerMetadata, chapters: &[Chapter]) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    if !metadata.title.trim().is_empty() {
        out.push_str(&format!(
            "title={}\n",
            escape_ffmetadata_value(metadata.title.trim())
        ));
    }
    if !metadata.artist.trim().is_empty() {
        out.push_str(&format!(
            "artist={}\n",
            escape_ffmetadata_value(metadata.artist.trim())
        ));
    }
    if !metadata.comment.trim().is_empty() {
        out.push_str(&format!(
            "comment={}\n",
            escape_ffmetadata_value(metadata.comment.trim())
        ));
    }

    for ch in chapters {
        if ch.end <= ch.start {
            continue;
        }
        let start_ms = (ch.start.0.max(0)) / 1_000;
        let end_ms = (ch.end.0.max(0)) / 1_000;
        if end_ms <= start_ms {
            continue;
        }
        out.push_str("\n[CHAPTER]\n");
        out.push_str("TIMEBASE=1/1000\n");
        out.push_str(&format!("START={start_ms}\n"));
        out.push_str(&format!("END={end_ms}\n"));
        out.push_str(&format!("title={}\n", escape_ffmetadata_value(&ch.title)));
    }
    out
}

/// Inserts a new chapter marker at `at`, splitting the enclosing chapter (or creating initial
/// chapters spanning `[0, duration]`) so chapters remain contiguous and sorted.
pub fn add_chapter_marker(
    chapters: &mut Vec<Chapter>,
    at: TimestampUs,
    duration: TimestampUs,
    title: impl Into<String>,
) {
    if duration <= TimestampUs::ZERO {
        return;
    }
    let pt = at.clamp(TimestampUs::ZERO, duration);
    let mut starts: Vec<(TimestampUs, String)> = chapters
        .iter()
        .map(|c| (c.start.clamp(TimestampUs::ZERO, duration), c.title.clone()))
        .collect();

    if starts.is_empty() && pt > TimestampUs::ZERO {
        starts.push((TimestampUs::ZERO, "Chapter 1".into()));
    }
    let label = title.into();
    let label = if label.trim().is_empty() {
        format!("Chapter {}", starts.len() + 1)
    } else {
        label
    };
    if let Some(existing) = starts.iter_mut().find(|(s, _)| (s.0 - pt.0).abs() < 10_000) {
        existing.1 = label;
    } else {
        starts.push((pt, label));
    }
    starts.sort_by_key(|(s, _)| *s);

    let mut rebuilt = Vec::with_capacity(starts.len());
    for i in 0..starts.len() {
        let start = starts[i].0;
        let end = starts.get(i + 1).map(|(s, _)| *s).unwrap_or(duration);
        if end > start {
            rebuilt.push(Chapter {
                title: starts[i].1.clone(),
                start,
                end,
            });
        }
    }
    *chapters = rebuilt;
}

/// Generates contiguous merged-timeline chapters directly from exported segments' labels.
pub fn chapters_from_segments(segments: &[EffectiveSegment]) -> Vec<Chapter> {
    let mut out = Vec::with_capacity(segments.len());
    let mut cursor = TimestampUs::ZERO;
    for seg in segments {
        let dur = seg.effective_duration();
        if dur <= TimestampUs::ZERO {
            continue;
        }
        let end = TimestampUs(cursor.0.saturating_add(dur.0));
        out.push(Chapter {
            title: seg.label.clone(),
            start: cursor,
            end,
        });
        cursor = end;
    }
    out
}

/// Remaps source-timeline chapters onto a merged output timeline defined by `cut_ranges`.
pub fn remap_chapters_for_merged_ranges(
    chapters: &[Chapter],
    cut_ranges: &[TimeRange],
) -> Vec<Chapter> {
    let mut out = Vec::new();
    let mut dest_offset = 0i64;
    for range in cut_ranges {
        let r_len = range.duration().0;
        if r_len <= 0 {
            continue;
        }
        for ch in chapters {
            let overlap_start = ch.start.max(range.start);
            let overlap_end = ch.end.min(range.end);
            if overlap_end > overlap_start {
                let new_start = TimestampUs(dest_offset + (overlap_start.0 - range.start.0));
                let new_end = TimestampUs(dest_offset + (overlap_end.0 - range.start.0));
                if let Some(last) = out.last_mut() {
                    let last: &mut Chapter = last;
                    if last.title == ch.title && (last.end.0 - new_start.0).abs() <= 2_000 {
                        last.end = new_end;
                        continue;
                    }
                }
                out.push(Chapter {
                    title: ch.title.clone(),
                    start: new_start,
                    end: new_end,
                });
            }
        }
        dest_offset = dest_offset.saturating_add(r_len);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ffmetadata_escaping_and_chapter_serialization() {
        let meta = ContainerMetadata {
            title: "Demo = #1; Fast\\Cut".into(),
            artist: "SnipMux".into(),
            comment: "Line1\nLine2".into(),
            rotation: Rotation::Deg90,
        };
        let mut chapters = Vec::new();
        let dur = TimestampUs::from_millis(10_000);
        add_chapter_marker(&mut chapters, TimestampUs::from_millis(4_000), dur, "Body");
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].start, TimestampUs::ZERO);
        assert_eq!(chapters[0].end, TimestampUs::from_millis(4_000));
        assert_eq!(chapters[1].title, "Body");
        assert_eq!(chapters[1].end, dur);

        let text = serialize_ffmetadata(&meta, &chapters);
        assert!(text.starts_with(";FFMETADATA1\n"));
        assert!(text.contains(r"title=Demo \= \#1\; Fast\\Cut"));
        assert!(text.contains("START=4000\nEND=10000\ntitle=Body\n"));

        // Remap across a single trimmed range [2s..8s] -> [0s..2s] (Chapter 1) + [2s..6s] (Body).
        let remapped = remap_chapters_for_merged_ranges(
            &chapters,
            &[TimeRange::new(
                TimestampUs::from_millis(2_000),
                TimestampUs::from_millis(8_000),
            )
            .unwrap()],
        );
        assert_eq!(remapped.len(), 2);
        assert_eq!(remapped[0].start, TimestampUs::ZERO);
        assert_eq!(remapped[0].end, TimestampUs::from_millis(2_000));
        assert_eq!(remapped[1].start, TimestampUs::from_millis(2_000));
        assert_eq!(remapped[1].end, TimestampUs::from_millis(6_000));
    }
}
