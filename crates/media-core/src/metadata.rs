use crate::{Chapter, EffectiveSegment, TimeRange, TimestampUs, TrackKind};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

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

/// Kind of external media stream muxed losslessly alongside the primary file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExternalTrackKind {
    #[default]
    Audio,
    Subtitle,
    Video,
}

impl ExternalTrackKind {
    pub fn infer_from_path(path: &Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "srt" | "vtt" | "ass" | "ssa" | "sub" => Self::Subtitle,
            "mp4" | "mkv" | "mov" | "webm" | "avi" | "ts" | "m2ts" | "m4v" => Self::Video,
            _ => Self::Audio,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Audio => "EXT AUD",
            Self::Subtitle => "EXT SUB",
            Self::Video => "EXT VID",
        }
    }

    pub fn map_spec(self) -> &'static str {
        match self {
            Self::Audio => "a:0",
            Self::Subtitle => "s:0",
            Self::Video => "v:0",
        }
    }
}

/// An external audio, subtitle, or video file to mux losslessly into exported outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalTrack {
    pub path: PathBuf,
    #[serde(default)]
    pub kind: ExternalTrackKind,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub language: String,
    /// Per-stream sync offset in milliseconds (`-30_000..=30_000`; positive delays playback).
    #[serde(default)]
    pub delay_ms: i64,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_forced: bool,
}

impl ExternalTrack {
    pub fn from_path(path: PathBuf) -> Self {
        let kind = ExternalTrackKind::infer_from_path(&path);
        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("External Track")
            .to_string();
        Self {
            path,
            kind,
            title,
            language: String::new(),
            delay_ms: 0,
            is_default: false,
            is_forced: false,
        }
    }

    pub fn display_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("external")
            .to_string()
    }
}

/// Per-source-stream lossless metadata, disposition, and sync-delay overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamMetadataOverride {
    /// Custom track title (empty = keep original).
    #[serde(default)]
    pub title: String,
    /// ISO 639-2 language tag (e.g. `"eng"`, `"jpn"`; empty = keep original).
    #[serde(default)]
    pub language: String,
    /// Per-stream sync offset in milliseconds (`-30_000..=30_000`) applied via `-itsoffset`.
    #[serde(default)]
    pub delay_ms: i64,
    /// Explicit `default` disposition flag (`None` = unchanged).
    #[serde(default)]
    pub is_default: Option<bool>,
    /// Explicit `forced` disposition flag (`None` = unchanged).
    #[serde(default)]
    pub is_forced: Option<bool>,
}

impl StreamMetadataOverride {
    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty()
            && self.language.trim().is_empty()
            && self.delay_ms == 0
            && self.is_default.is_none()
            && self.is_forced.is_none()
    }

    pub fn clamp_delay_ms(ms: i64) -> i64 {
        ms.clamp(-30_000, 30_000)
    }
}

/// Common ISO 639-2 language tags for quick cycling in the Streams inspector.
pub const COMMON_LANGUAGES: &[&str] = &[
    "", "eng", "jpn", "spa", "fra", "deu", "por", "ita", "zho", "kor", "ara", "hin", "rus", "und",
];

/// Advances to the next ISO 639-2 language code in [`COMMON_LANGUAGES`].
pub fn next_common_language(current: &str) -> String {
    let cur = current.trim().to_ascii_lowercase();
    let idx = COMMON_LANGUAGES
        .iter()
        .position(|&code| code == cur)
        .map(|i| (i + 1) % COMMON_LANGUAGES.len())
        .unwrap_or(1);
    COMMON_LANGUAGES[idx].to_string()
}

/// Picks a clean container/file extension for single-stream demuxing.
/// Note: MP4 `mov_text`/`tx3g` subtitles map to `"srt"` and require `-c:s srt` transcoding
/// (see [`demux_requires_subtitle_transcode`]) because FFmpeg's `srt` muxer rejects `-c copy`.
pub fn demux_extension_for_track(kind: TrackKind, codec_name: &str) -> &'static str {
    let c = codec_name.trim().to_ascii_lowercase();
    match kind {
        TrackKind::Video => match c.as_str() {
            "h264" | "avc1" | "hevc" | "h265" | "hvc1" | "av1" | "av01" => "mp4",
            "vp8" | "vp9" => "webm",
            _ => "mkv",
        },
        TrackKind::Audio => match c.as_str() {
            "aac" => "m4a",
            "mp3" => "mp3",
            "opus" => "opus",
            "vorbis" => "ogg",
            "flac" => "flac",
            "ac3" => "ac3",
            "eac3" => "eac3",
            s if s.starts_with("pcm_") => "wav",
            _ => "mka",
        },
        TrackKind::Subtitle => match c.as_str() {
            "ass" | "ssa" => "ass",
            "webvtt" | "vtt" => "vtt",
            "subrip" | "srt" | "mov_text" | "tx3g" | "text" => "srt",
            "hdmv_pgs_subtitle" | "pgssub" => "sup",
            _ => "mks",
        },
        TrackKind::Data | TrackKind::Other => "bin",
    }
}

/// Returns `true` when demuxing this track to [`demux_extension_for_track`] requires transcoding
/// to SubRip (`-c:s srt`) instead of `-c copy`.
pub fn demux_requires_subtitle_transcode(kind: TrackKind, codec_name: &str) -> bool {
    kind == TrackKind::Subtitle
        && matches!(
            codec_name.trim().to_ascii_lowercase().as_str(),
            "mov_text" | "tx3g" | "text"
        )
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
    let mut out = String::with_capacity(64 + chapters.len() * 64);
    out.push_str(";FFMETADATA1\n");
    if !metadata.title.trim().is_empty() {
        let _ = writeln!(
            out,
            "title={}",
            escape_ffmetadata_value(metadata.title.trim())
        );
    }
    if !metadata.artist.trim().is_empty() {
        let _ = writeln!(
            out,
            "artist={}",
            escape_ffmetadata_value(metadata.artist.trim())
        );
    }
    if !metadata.comment.trim().is_empty() {
        let _ = writeln!(
            out,
            "comment={}",
            escape_ffmetadata_value(metadata.comment.trim())
        );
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
        let _ = writeln!(
            out,
            "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={start_ms}\nEND={end_ms}\ntitle={}",
            escape_ffmetadata_value(&ch.title)
        );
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
    if let Some(existing) = starts.iter_mut().find(|(s, _)| s.0.abs_diff(pt.0) < 10_000) {
        existing.1 = label;
    } else {
        starts.push((pt, label));
    }
    starts.sort_by_key(|(s, _)| *s);

    let mut rebuilt = Vec::with_capacity(starts.len());
    let len = starts.len();
    for i in 0..len {
        let start = starts[i].0;
        let end = starts.get(i + 1).map(|(s, _)| *s).unwrap_or(duration);
        if end > start {
            rebuilt.push(Chapter {
                title: std::mem::take(&mut starts[i].1),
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
    if chapters.is_empty() || cut_ranges.is_empty() {
        return Vec::new();
    }
    // Iterate in chronological start order even if caller passed unsorted chapters.
    let mut order: Vec<usize> = (0..chapters.len()).collect();
    let is_sorted = chapters
        .windows(2)
        .all(|w| (w[0].start, w[0].end) <= (w[1].start, w[1].end));
    if !is_sorted {
        order.sort_by_key(|&i| (chapters[i].start, chapters[i].end));
    }

    let mut out = Vec::new();
    let mut dest_offset = 0i64;
    for range in cut_ranges {
        let r_len = range.duration().0;
        if r_len <= 0 {
            continue;
        }
        for &idx in &order {
            let ch = &chapters[idx];
            if ch.end <= ch.start {
                continue;
            }
            let overlap_start = ch.start.max(range.start);
            let overlap_end = ch.end.min(range.end);
            if overlap_end > overlap_start {
                let new_start = TimestampUs(
                    dest_offset.saturating_add(overlap_start.0.saturating_sub(range.start.0)),
                );
                let new_end = TimestampUs(
                    dest_offset.saturating_add(overlap_end.0.saturating_sub(range.start.0)),
                );
                if let Some(last) = out.last_mut() {
                    let last: &mut Chapter = last;
                    if last.title == ch.title && last.end.0.abs_diff(new_start.0) <= 2_000 {
                        last.end = last.end.max(new_end);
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

    #[test]
    fn test_external_track_inference_and_demux_extensions() {
        let aud = ExternalTrack::from_path(PathBuf::from("commentary.wav"));
        assert_eq!(aud.kind, ExternalTrackKind::Audio);
        assert_eq!(aud.title, "commentary");
        let sub = ExternalTrack::from_path(PathBuf::from("captions.srt"));
        assert_eq!(sub.kind, ExternalTrackKind::Subtitle);
        let vid = ExternalTrack::from_path(PathBuf::from("broll.mkv"));
        assert_eq!(vid.kind, ExternalTrackKind::Video);

        assert_eq!(next_common_language(""), "eng");
        assert_eq!(next_common_language("eng"), "jpn");
        assert_eq!(next_common_language("und"), "");

        assert_eq!(demux_extension_for_track(TrackKind::Video, "h264"), "mp4");
        assert_eq!(demux_extension_for_track(TrackKind::Audio, "aac"), "m4a");
        assert_eq!(
            demux_extension_for_track(TrackKind::Audio, "pcm_s16le"),
            "wav"
        );
        assert_eq!(
            demux_extension_for_track(TrackKind::Subtitle, "mov_text"),
            "srt"
        );
        assert!(demux_requires_subtitle_transcode(
            TrackKind::Subtitle,
            "mov_text"
        ));
        assert!(!demux_requires_subtitle_transcode(
            TrackKind::Subtitle,
            "ass"
        ));
        assert_eq!(demux_extension_for_track(TrackKind::Subtitle, "ass"), "ass");
    }

    #[test]
    fn test_remap_chapters_handles_unsorted_and_never_shrinks() {
        let chapters = vec![
            Chapter {
                title: "Second".into(),
                start: TimestampUs::from_millis(5_000),
                end: TimestampUs::from_millis(10_000),
            },
            Chapter {
                title: "First".into(),
                start: TimestampUs::ZERO,
                end: TimestampUs::from_millis(5_000),
            },
        ];
        let remapped = remap_chapters_for_merged_ranges(
            &chapters,
            &[TimeRange::new(TimestampUs::ZERO, TimestampUs::from_millis(10_000)).unwrap()],
        );
        assert_eq!(remapped.len(), 2);
        assert_eq!(remapped[0].title, "First");
        assert_eq!(remapped[0].start, TimestampUs::ZERO);
        assert_eq!(remapped[1].title, "Second");
        assert_eq!(remapped[1].start, TimestampUs::from_millis(5_000));
    }
}
