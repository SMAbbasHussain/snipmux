use crate::metadata::remap_chapters_for_merged_ranges;
use crate::probe::{Chapter, MediaInfo, TrackKind};
use crate::time::{TimeRange, TimestampUs};
use crate::timeline::Segment;
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CutListExportFormat {
    Edl,
    YouTubeChapters,
    Csv,
    Fcpxml,
}

impl CutListExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Edl => "edl",
            Self::YouTubeChapters => "txt",
            Self::Csv => "csv",
            Self::Fcpxml => "fcpxml",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Edl => "CMX 3600 EDL",
            Self::YouTubeChapters => "YouTube Chapters",
            Self::Csv => "CSV Cut Sheet",
            Self::Fcpxml => "FCPXML (v1.10)",
        }
    }

    pub fn filter_name(self) -> &'static str {
        match self {
            Self::Edl => "CMX 3600 EDL (*.edl)",
            Self::YouTubeChapters => "YouTube Chapters (*.txt)",
            Self::Csv => "CSV Spreadsheet (*.csv)",
            Self::Fcpxml => "Final Cut Pro XML (*.fcpxml)",
        }
    }
}

fn sanitized_fps(fps: f64) -> (f64, u64) {
    if fps.is_finite() && fps >= 1.0 {
        let clamped = fps.clamp(1.0, 240.0);
        (clamped, clamped.round().clamp(1.0, 240.0) as u64)
    } else {
        (30.0, 30)
    }
}

fn ts_to_frames(ts: TimestampUs, actual_fps: f64) -> u64 {
    let clamped_us = ts.0.max(0) as f64;
    ((clamped_us * actual_fps) / 1_000_000.0).round().max(0.0) as u64
}

fn frames_to_smpte_tc(total_frames: u64, nominal_fps: u64) -> String {
    let fps = nominal_fps.max(1);
    let frames = total_frames % fps;
    let total_secs = total_frames / fps;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hrs = total_secs / 3600;
    format!("{hrs:02}:{mins:02}:{secs:02}:{frames:02}")
}

/// Formats a timestamp as non-drop-frame SMPTE `HH:MM:SS:FF`.
pub fn format_smpte_tc(ts: TimestampUs, fps: f64) -> String {
    let (actual_fps, nominal_fps) = sanitized_fps(fps);
    frames_to_smpte_tc(ts_to_frames(ts, actual_fps), nominal_fps)
}

/// Formats a timestamp for YouTube chapter descriptions (`MM:SS` or `HH:MM:SS`).
pub fn format_youtube_ts(ts: TimestampUs, include_hours: bool) -> String {
    let total_secs = (ts.0.max(0) / 1_000_000) as u64;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hrs = total_secs / 3600;
    if include_hours || hrs > 0 {
        format!("{hrs:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

pub fn export_cut_list(
    format: CutListExportFormat,
    info: &MediaInfo,
    segments: &[Segment],
    chapters: &[Chapter],
) -> String {
    match format {
        CutListExportFormat::Edl => export_edl(info, segments),
        CutListExportFormat::YouTubeChapters => export_youtube_chapters(segments, chapters),
        CutListExportFormat::Csv => export_csv(info, segments),
        CutListExportFormat::Fcpxml => export_fcpxml(info, segments, chapters),
    }
}

fn source_filename(info: &MediaInfo) -> String {
    let raw = info.path.to_string_lossy();
    raw.rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("media.mp4")
        .to_string()
}

fn source_title(info: &MediaInfo) -> String {
    let fname = source_filename(info);
    match fname.rsplit_once('.') {
        Some((stem, _)) if !stem.trim().is_empty() => stem.to_string(),
        _ => fname,
    }
}

/// Generates a CMX 3600 Edit Decision List (`.edl`) compatible with DaVinci Resolve,
/// Adobe Premiere Pro, Avid Media Composer, and Kdenlive.
pub fn export_edl(info: &MediaInfo, segments: &[Segment]) -> String {
    let (actual_fps, nominal_fps) = sanitized_fps(info.fps());
    let title = source_title(info).replace(['\r', '\n'], " ");
    let clip_name = source_filename(info).replace(['\r', '\n'], " ");
    let has_video = info.tracks.iter().any(|t| t.kind == TrackKind::Video);
    let has_audio = info.tracks.iter().any(|t| t.kind == TrackKind::Audio);
    let track_code = match (has_video, has_audio) {
        (true, true) => "AA/V",
        (true, false) => "V",
        (false, true) => "AA",
        (false, false) => "V",
    };

    let mut out = String::with_capacity(128 + segments.len() * 140);
    let _ = writeln!(out, "TITLE: {title}");
    out.push_str("FCM: NON-DROP FRAME\n\n");

    let mut rec_cursor_frames: u64 = 0;
    for (idx, seg) in segments
        .iter()
        .filter(|s| s.enabled && s.end > s.start)
        .enumerate()
    {
        let src_in_f = ts_to_frames(seg.start, actual_fps);
        let src_out_f = ts_to_frames(seg.end, actual_fps).max(src_in_f);
        let dur_frames = src_out_f - src_in_f;
        let rec_in_f = rec_cursor_frames;
        let rec_out_f = rec_cursor_frames.saturating_add(dur_frames);
        rec_cursor_frames = rec_out_f;

        let event_num = idx + 1;
        let _ = writeln!(
            out,
            "{event_num:03}  AX       {track_code:<5} C        {} {} {} {}",
            frames_to_smpte_tc(src_in_f, nominal_fps),
            frames_to_smpte_tc(src_out_f, nominal_fps),
            frames_to_smpte_tc(rec_in_f, nominal_fps),
            frames_to_smpte_tc(rec_out_f, nominal_fps),
        );
        let _ = writeln!(out, "* FROM CLIP NAME: {clip_name}");
        let cleaned = seg.label.replace(['\r', '\n'], " ");
        let cleaned = cleaned.trim();
        if !cleaned.is_empty() {
            let _ = writeln!(out, "* COMMENT: {cleaned}");
        }
        out.push('\n');
    }

    out
}

/// Generates YouTube description chapter timestamps (`00:00 Intro`).
/// Uses custom chapter markers remapped across kept segments when present;
/// otherwise builds chapter timestamps from the kept segments themselves.
pub fn export_youtube_chapters(segments: &[Segment], chapters: &[Chapter]) -> String {
    let kept: Vec<&Segment> = segments
        .iter()
        .filter(|s| s.enabled && s.end > s.start)
        .collect();
    let kept_ranges: Vec<TimeRange> = kept
        .iter()
        .filter_map(|s| TimeRange::new(s.start, s.end))
        .collect();
    let total_merged_us: i64 = kept_ranges
        .iter()
        .fold(0i64, |acc, r| acc.saturating_add(r.duration().0));

    let mut lines = Vec::new();
    if !chapters.is_empty() {
        let remapped = if kept_ranges.is_empty() {
            chapters.to_vec()
        } else {
            remap_chapters_for_merged_ranges(chapters, &kept_ranges)
        };
        let max_ch_us = remapped.iter().map(|c| c.start.0.max(0)).max().unwrap_or(0);
        let include_hours = total_merged_us.max(max_ch_us) >= 3_600 * 1_000_000;
        for (i, ch) in remapped.iter().enumerate() {
            let label = ch.title.replace(['\r', '\n'], " ");
            let label = label.trim();
            if label.is_empty() {
                lines.push(format!(
                    "{} Chapter {}",
                    format_youtube_ts(ch.start, include_hours),
                    i + 1
                ));
            } else {
                lines.push(format!(
                    "{} {label}",
                    format_youtube_ts(ch.start, include_hours)
                ));
            }
        }
    } else {
        let include_hours = total_merged_us >= 3_600 * 1_000_000;
        let mut rec_cursor = TimestampUs::ZERO;
        for (i, seg) in kept.iter().enumerate() {
            let cleaned = seg.label.replace(['\r', '\n'], " ");
            let cleaned = cleaned.trim();
            if cleaned.is_empty() {
                lines.push(format!(
                    "{} Clip {}",
                    format_youtube_ts(rec_cursor, include_hours),
                    i + 1
                ));
            } else {
                lines.push(format!(
                    "{} {cleaned}",
                    format_youtube_ts(rec_cursor, include_hours)
                ));
            }
            rec_cursor = TimestampUs(rec_cursor.0.saturating_add(seg.duration().0.max(0)));
        }
    }

    if lines.is_empty() {
        String::new()
    } else {
        let mut s = lines.join("\n");
        s.push('\n');
        s
    }
}

fn escape_csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Generates an RFC 4180 CSV cut sheet including both source and merged timestamps.
pub fn export_csv(info: &MediaInfo, segments: &[Segment]) -> String {
    let fps = info.fps();
    let mut out = String::with_capacity(96 + segments.len() * 96);
    out.push_str(
        "index,label,enabled,start_us,end_us,duration_us,start_tc,end_tc,merged_start_tc\n",
    );
    let mut merged_cursor = TimestampUs::ZERO;
    for (idx, seg) in segments.iter().enumerate() {
        let dur = TimestampUs(seg.duration().0.max(0));
        let merged_tc = if seg.enabled && seg.end > seg.start {
            let tc = format_smpte_tc(merged_cursor, fps);
            merged_cursor = TimestampUs(merged_cursor.0.saturating_add(dur.0));
            tc
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{}",
            idx + 1,
            escape_csv_field(&seg.label),
            seg.enabled,
            seg.start.0,
            seg.end.0,
            dur.0,
            format_smpte_tc(seg.start, fps),
            format_smpte_tc(seg.end, fps),
            merged_tc,
        );
    }
    out
}

fn escape_xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn fcpxml_rational_time(ts: TimestampUs) -> String {
    let us = ts.0.max(0);
    if us == 0 {
        "0s".to_string()
    } else if us % 1_000_000 == 0 {
        format!("{}s", us / 1_000_000)
    } else {
        format!("{us}/1000000s")
    }
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn path_to_file_url(path: &std::path::Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    // Strip Windows extended-length prefixes (`//?/UNC/server/share` or `//?/C:/...`).
    let (prefix, body): (&str, &str) = if let Some(unc) = normalized
        .strip_prefix("//?/UNC/")
        .or_else(|| normalized.strip_prefix("//?/unc/"))
    {
        ("file://", unc)
    } else if let Some(ext) = normalized.strip_prefix("//?/") {
        ("file:///", ext)
    } else if let Some(unc) = normalized.strip_prefix("//") {
        ("file://", unc)
    } else if normalized.starts_with('/') {
        ("file://", normalized.as_str())
    } else {
        ("file:///", normalized.as_str())
    };

    let bytes = body.as_bytes();
    let has_windows_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';

    let mut encoded = String::with_capacity(prefix.len() + body.len() + 16);
    encoded.push_str(prefix);
    for (idx, &byte) in bytes.iter().enumerate() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            b':' if has_windows_drive && idx == 1 => {
                encoded.push(':');
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

/// Generates a Final Cut Pro / DaVinci Resolve FCPXML v1.10 timeline document.
pub fn export_fcpxml(info: &MediaInfo, segments: &[Segment], chapters: &[Chapter]) -> String {
    let title = source_title(info);
    let clip_name = source_filename(info);
    let vid = info.primary_video_track();
    let width = vid.and_then(|v| v.width).unwrap_or(1920);
    let height = vid.and_then(|v| v.height).unwrap_or(1080);
    let frame_dur = match vid.and_then(|v| v.fps_num.zip(v.fps_den)) {
        Some((n, d)) if n > 0 && d > 0 => {
            let g = gcd_u32(n, d);
            format!("{}/{}s", d / g, n / g)
        }
        _ => "1/30s".to_string(),
    };
    let has_video = if vid.is_some() { "1" } else { "0" };
    let has_audio = if info.primary_audio_track().is_some() {
        "1"
    } else {
        "0"
    };

    let kept: Vec<&Segment> = segments
        .iter()
        .filter(|s| s.enabled && s.end > s.start)
        .collect();
    let kept_ranges: Vec<TimeRange> = kept
        .iter()
        .filter_map(|s| TimeRange::new(s.start, s.end))
        .collect();
    let total_merged = TimestampUs(
        kept_ranges
            .iter()
            .fold(0i64, |acc, r| acc.saturating_add(r.duration().0)),
    );
    let remapped_chapters = remap_chapters_for_merged_ranges(chapters, &kept_ranges);

    let mut out = String::with_capacity(640 + kept.len() * 140 + remapped_chapters.len() * 96);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE fcpxml>\n");
    out.push_str("<fcpxml version=\"1.10\">\n");
    out.push_str("  <resources>\n");
    let _ = writeln!(
        out,
        "    <format id=\"r1\" name=\"FFVideoFormatRateUndefined\" frameDuration=\"{frame_dur}\" width=\"{width}\" height=\"{height}\"/>"
    );
    let _ = writeln!(
        out,
        "    <asset id=\"r2\" name=\"{}\" start=\"0s\" duration=\"{}\" hasVideo=\"{has_video}\" hasAudio=\"{has_audio}\" format=\"r1\">",
        escape_xml_attr(&clip_name),
        fcpxml_rational_time(info.duration),
    );
    let _ = writeln!(
        out,
        "      <media-rep kind=\"original-media\" src=\"{}\"/>",
        escape_xml_attr(&path_to_file_url(&info.path)),
    );
    out.push_str("    </asset>\n");
    out.push_str("  </resources>\n");
    out.push_str("  <library>\n");
    out.push_str("    <event name=\"SnipMux\">\n");
    let _ = writeln!(out, "      <project name=\"{}\">", escape_xml_attr(&title));
    let _ = writeln!(
        out,
        "        <sequence format=\"r1\" duration=\"{}\">",
        fcpxml_rational_time(total_merged),
    );
    out.push_str("          <spine>\n");

    let mut offset = TimestampUs::ZERO;
    let mut ch_cursor = 0usize;
    for (idx, seg) in kept.iter().enumerate() {
        let dur = seg.duration();
        let trimmed = seg.label.trim();
        let seg_name = if trimmed.is_empty() {
            format!("{title} Clip {}", idx + 1)
        } else {
            trimmed.to_string()
        };

        // Attach any chapter markers whose merged timestamp lands within this clip (O(S + C)).
        let clip_end_offset = TimestampUs(offset.0.saturating_add(dur.0));
        while ch_cursor < remapped_chapters.len() && remapped_chapters[ch_cursor].start < offset {
            ch_cursor += 1;
        }
        let ch_start_idx = ch_cursor;
        while ch_cursor < remapped_chapters.len()
            && remapped_chapters[ch_cursor].start < clip_end_offset
        {
            ch_cursor += 1;
        }
        let matching_chapters = &remapped_chapters[ch_start_idx..ch_cursor];

        if matching_chapters.is_empty() {
            let _ = writeln!(
                out,
                "            <asset-clip ref=\"r2\" offset=\"{}\" name=\"{}\" start=\"{}\" duration=\"{}\"/>",
                fcpxml_rational_time(offset),
                escape_xml_attr(&seg_name),
                fcpxml_rational_time(seg.start),
                fcpxml_rational_time(dur),
            );
        } else {
            let _ = writeln!(
                out,
                "            <asset-clip ref=\"r2\" offset=\"{}\" name=\"{}\" start=\"{}\" duration=\"{}\">",
                fcpxml_rational_time(offset),
                escape_xml_attr(&seg_name),
                fcpxml_rational_time(seg.start),
                fcpxml_rational_time(dur),
            );
            for ch in matching_chapters {
                let rel_in_clip = TimestampUs(ch.start.0.saturating_sub(offset.0));
                let marker_src_time = TimestampUs(seg.start.0.saturating_add(rel_in_clip.0));
                let _ = writeln!(
                    out,
                    "              <chapter-marker start=\"{}\" duration=\"{frame_dur}\" value=\"{}\"/>",
                    fcpxml_rational_time(marker_src_time),
                    escape_xml_attr(&ch.title),
                );
            }
            out.push_str("            </asset-clip>\n");
        }
        offset = clip_end_offset;
    }

    out.push_str("          </spine>\n");
    out.push_str("        </sequence>\n");
    out.push_str("      </project>\n");
    out.push_str("    </event>\n");
    out.push_str("  </library>\n");
    out.push_str("</fcpxml>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{KeyframeIndex, ProbeSource, TrackInfo};
    use std::path::PathBuf;

    fn sample_info() -> MediaInfo {
        MediaInfo {
            path: PathBuf::from("C:\\Videos\\Demo & Cut.mp4"),
            format_name: "mp4".into(),
            duration: TimestampUs::from_millis(65_000),
            start_time: TimestampUs::ZERO,
            file_size_bytes: 5_000_000,
            tracks: vec![
                TrackInfo {
                    index: 0,
                    kind: TrackKind::Video,
                    codec_name: "h264".into(),
                    width: Some(1920),
                    height: Some(1080),
                    fps_num: Some(30),
                    fps_den: Some(1),
                    sample_rate: None,
                    channels: None,
                    bit_rate: None,
                    language: None,
                    title: None,
                    pix_fmt: Some("yuv420p".into()),
                    color_space: None,
                    default_selected: true,
                },
                TrackInfo {
                    index: 1,
                    kind: TrackKind::Audio,
                    codec_name: "aac".into(),
                    width: None,
                    height: None,
                    fps_num: None,
                    fps_den: None,
                    sample_rate: Some(48_000),
                    channels: Some(2),
                    bit_rate: None,
                    language: Some("eng".into()),
                    title: None,
                    pix_fmt: None,
                    color_space: None,
                    default_selected: true,
                },
            ],
            keyframes: KeyframeIndex::default(),
            chapters: vec![],
            probe_source: ProbeSource::PureRustMp4,
            probe_elapsed_us: 1_000,
        }
    }

    fn sample_segments() -> Vec<Segment> {
        vec![
            Segment {
                id: 1,
                start: TimestampUs::from_millis(2_000),
                end: TimestampUs::from_millis(12_000),
                label: "Intro, \"Cold Open\"".into(),
                enabled: true,
            },
            Segment {
                id: 2,
                start: TimestampUs::from_millis(12_000),
                end: TimestampUs::from_millis(20_000),
                label: "Skip Me".into(),
                enabled: false,
            },
            Segment {
                id: 3,
                start: TimestampUs::from_millis(20_000),
                end: TimestampUs::from_millis(35_500),
                label: "Main Demo & Finale".into(),
                enabled: true,
            },
        ]
    }

    #[test]
    fn test_edl_youtube_csv_and_fcpxml_golden_outputs() {
        let info = sample_info();
        let segs = sample_segments();

        // 1. CMX 3600 EDL
        let edl = export_cut_list(CutListExportFormat::Edl, &info, &segs, &[]);
        assert!(edl.contains("TITLE: Demo & Cut"));
        assert!(edl.contains("FCM: NON-DROP FRAME"));
        assert!(edl.contains(
            "001  AX       AA/V  C        00:00:02:00 00:00:12:00 00:00:00:00 00:00:10:00"
        ));
        assert!(edl.contains(
            "002  AX       AA/V  C        00:00:20:00 00:00:35:15 00:00:10:00 00:00:25:15"
        ));
        assert!(!edl.contains("Skip Me"));

        // 2. YouTube Chapters (derived from kept segments when chapters list is empty)
        let yt = export_cut_list(CutListExportFormat::YouTubeChapters, &info, &segs, &[]);
        assert_eq!(yt, "00:00 Intro, \"Cold Open\"\n00:10 Main Demo & Finale\n");

        // Hour-length YouTube formatting check
        assert_eq!(
            format_youtube_ts(TimestampUs::from_millis(3_665_000), false),
            "01:01:05"
        );

        // 3. CSV with RFC 4180 escaping
        let csv = export_cut_list(CutListExportFormat::Csv, &info, &segs, &[]);
        assert!(csv.starts_with(
            "index,label,enabled,start_us,end_us,duration_us,start_tc,end_tc,merged_start_tc\n"
        ));
        assert!(csv.contains(
            "1,\"Intro, \"\"Cold Open\"\"\",true,2000000,12000000,10000000,00:00:02:00,00:00:12:00,00:00:00:00\n"
        ));
        assert!(
            csv.contains("2,Skip Me,false,12000000,20000000,8000000,00:00:12:00,00:00:20:00,\n")
        );

        // 4. FCPXML v1.10 with proper XML attribute escaping and chapter markers
        let chapters = vec![Chapter {
            start: TimestampUs::from_millis(25_000),
            end: TimestampUs::from_millis(35_500),
            title: "Q&A <Live>".into(),
        }];
        let xml = export_cut_list(CutListExportFormat::Fcpxml, &info, &segs, &chapters);
        assert!(xml.contains("<fcpxml version=\"1.10\">"));
        assert!(xml.contains("frameDuration=\"1/30s\" width=\"1920\" height=\"1080\""));
        assert!(xml.contains("Demo &amp; Cut.mp4"));
        assert!(xml.contains("file:///C:/Videos/Demo%20%26%20Cut.mp4"));
        assert!(xml.contains("name=\"Main Demo &amp; Finale\""));
        assert!(xml.contains(
            "<chapter-marker start=\"25s\" duration=\"1/30s\" value=\"Q&amp;A &lt;Live&gt;\"/>"
        ));
    }

    #[test]
    fn test_file_url_unc_extended_paths_and_edl_frame_accuracy() {
        assert_eq!(
            path_to_file_url(std::path::Path::new(r"\\server\share\Demo Clip.mp4")),
            "file://server/share/Demo%20Clip.mp4"
        );
        assert_eq!(
            path_to_file_url(std::path::Path::new(r"\\?\C:\Videos\clip.mp4")),
            "file:///C:/Videos/clip.mp4"
        );
        assert_eq!(
            path_to_file_url(std::path::Path::new("/tmp/12:00 clip.mp4")),
            "file:///tmp/12%3A00%20clip.mp4"
        );

        // 29.97 fps 1-hour timestamp uses actual 29.97 rate (~107892 frames = 00:59:56:12 NDF), not 01:00:00:00.
        let tc_ntsc = format_smpte_tc(TimestampUs::from_millis(3_600_000), 30_000.0 / 1001.0);
        assert_eq!(tc_ntsc, "00:59:56:12");

        // Sub-frame-boundary consecutive segments must agree on (src_out - src_in) == (rec_out - rec_in).
        let info = sample_info();
        let segs = vec![
            Segment {
                id: 1,
                start: TimestampUs::ZERO,
                end: TimestampUs::from_millis(17),
                label: "A".into(),
                enabled: true,
            },
            Segment {
                id: 2,
                start: TimestampUs::ZERO,
                end: TimestampUs::from_millis(17),
                label: "B".into(),
                enabled: true,
            },
        ];
        let edl = export_edl(&info, &segs);
        assert!(edl.contains("00:00:00:00 00:00:00:01 00:00:00:00 00:00:00:01"));
        assert!(edl.contains("00:00:00:00 00:00:00:01 00:00:00:01 00:00:00:02"));
    }
}
