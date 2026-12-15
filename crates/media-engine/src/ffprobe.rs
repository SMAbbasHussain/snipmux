use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{
    Chapter, ColorSpace, KeyframeIndex, MediaInfo, ProbeSource, TimestampUs, TrackInfo, TrackKind,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Instant;

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    format: Option<FfprobeFormat>,
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    #[serde(default)]
    chapters: Vec<FfprobeChapter>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    format_name: Option<String>,
    duration: Option<String>,
    start_time: Option<String>,
    size: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct FfprobeDisposition {
    #[serde(default)]
    attached_pic: u8,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    index: usize,
    codec_type: Option<String>,
    codec_name: Option<String>,
    pix_fmt: Option<String>,
    duration: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    sample_rate: Option<String>,
    channels: Option<u16>,
    bit_rate: Option<String>,
    color_space: Option<String>,
    #[serde(default)]
    disposition: FfprobeDisposition,
    #[serde(default)]
    tags: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct FfprobeChapter {
    start_time: Option<String>,
    end_time: Option<String>,
    #[serde(default)]
    tags: HashMap<String, String>,
}

/// Full metadata + packet-level keyframe probe via `ffprobe` (used for containers without a
/// pure-Rust fast index, such as MPEG-TS, AVI, fragmented MP4, or MKV without `Cues`).
pub async fn probe_with_ffprobe(
    tools: &ToolPaths,
    path: &Path,
) -> Result<MediaInfo, MediaEngineError> {
    let started = Instant::now();

    let meta_out = configure_command(&tools.ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-show_chapters",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;

    if !meta_out.status.success() {
        let stderr = String::from_utf8_lossy(&meta_out.stderr).trim().to_string();
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffprobe",
            message: stderr,
        });
    }

    let parsed: FfprobeOutput = serde_json::from_slice(&meta_out.stdout)
        .map_err(|e| MediaEngineError::Parse(format!("ffprobe JSON parse failed: {e}")))?;

    let fmt = parsed.format.as_ref();
    let format_name = fmt
        .and_then(|f| f.format_name.clone())
        .unwrap_or_else(|| "unknown".into());
    // Only shift timestamps against positive container start_time (avoid shifting t=0 keyframes
    // forward when AAC audio pre-roll yields a negative format.start_time like -0.021s).
    let raw_start_time = fmt
        .and_then(|f| f.start_time.as_deref())
        .and_then(parse_secs_opt)
        .unwrap_or(TimestampUs::ZERO);
    let start_time = raw_start_time.max(TimestampUs::ZERO);

    let mut duration = fmt
        .and_then(|f| f.duration.as_deref())
        .and_then(parse_secs_opt)
        .unwrap_or(TimestampUs::ZERO);
    let file_size_bytes = match fmt
        .and_then(|f| f.size.as_deref())
        .and_then(|s| s.parse::<u64>().ok())
    {
        Some(sz) => sz,
        None => tokio::fs::metadata(path)
            .await
            .map(|m| m.len())
            .unwrap_or(0),
    };

    let mut stream_max_duration = TimestampUs::ZERO;
    let tracks: Vec<TrackInfo> = parsed
        .streams
        .into_iter()
        .map(|s| {
            let is_attached_pic = s.disposition.attached_pic != 0;
            let kind = if is_attached_pic {
                TrackKind::Other
            } else {
                match s.codec_type.as_deref() {
                    Some("video") => TrackKind::Video,
                    Some("audio") => TrackKind::Audio,
                    Some("subtitle") => TrackKind::Subtitle,
                    Some("data") => TrackKind::Data,
                    _ => TrackKind::Other,
                }
            };
            if let Some(d) = s.duration.as_deref().and_then(parse_secs_opt).or_else(|| {
                s.tags
                    .get("DURATION")
                    .or_else(|| s.tags.get("duration"))
                    .and_then(|t| TimestampUs::parse_hms_ms(t).ok())
            }) && d > stream_max_duration
            {
                stream_max_duration = d;
            }
            let (fps_num, fps_den) = if kind == TrackKind::Video {
                s.avg_frame_rate
                    .as_deref()
                    .and_then(parse_rational)
                    .or_else(|| s.r_frame_rate.as_deref().and_then(parse_rational))
                    .map(|(n, d)| (Some(n), Some(d)))
                    .unwrap_or((None, None))
            } else {
                (None, None)
            };
            let color_space = s.color_space.as_deref().map(|cs| {
                let lc = cs.to_ascii_lowercase();
                if lc.contains("601") || lc.contains("470") || lc.contains("170m") {
                    ColorSpace::Bt601
                } else if lc.contains("2020") {
                    ColorSpace::Bt2020
                } else {
                    ColorSpace::Bt709
                }
            });
            let language = s
                .tags
                .get("language")
                .or_else(|| s.tags.get("LANGUAGE"))
                .filter(|v| v.as_str() != "und")
                .cloned();
            let title = s.tags.get("title").or_else(|| s.tags.get("TITLE")).cloned();
            TrackInfo {
                index: s.index,
                kind,
                codec_name: s.codec_name.unwrap_or_else(|| "unknown".into()),
                language,
                title,
                width: s.width,
                height: s.height,
                fps_num,
                fps_den,
                sample_rate: s.sample_rate.and_then(|v| v.parse().ok()),
                channels: s.channels,
                bit_rate: s.bit_rate.and_then(|v| v.parse().ok()),
                color_space,
                pix_fmt: s.pix_fmt,
                default_selected: matches!(
                    kind,
                    TrackKind::Video | TrackKind::Audio | TrackKind::Subtitle
                ),
            }
        })
        .collect();

    if duration <= TimestampUs::ZERO && stream_max_duration > TimestampUs::ZERO {
        duration = stream_max_duration;
    }

    let chapters: Vec<Chapter> = parsed
        .chapters
        .into_iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let s = c.start_time.as_deref().and_then(parse_secs_opt)?;
            let e = c.end_time.as_deref().and_then(parse_secs_opt)?;
            let title = c
                .tags
                .get("title")
                .or_else(|| c.tags.get("TITLE"))
                .cloned()
                .unwrap_or_else(|| format!("Chapter {}", i + 1));
            Some(Chapter {
                title,
                start: s.normalize_against(start_time),
                end: e.normalize_against(start_time),
            })
        })
        .collect();

    let primary_video_idx = tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video)
        .map(|t| t.index);
    let keyframes = if let Some(vid_idx) = primary_video_idx {
        probe_keyframes_packets(tools, path, vid_idx, start_time).await?
    } else {
        KeyframeIndex::default()
    };

    if duration <= TimestampUs::ZERO
        && let Some(&last_kf) = keyframes.as_slice().last()
    {
        duration = last_kf;
    }

    Ok(MediaInfo {
        path: path.to_path_buf(),
        format_name,
        file_size_bytes,
        duration,
        start_time,
        tracks,
        keyframes,
        chapters,
        probe_source: ProbeSource::Ffprobe,
        probe_elapsed_us: started.elapsed().as_micros() as u64,
    })
}

async fn probe_keyframes_packets(
    tools: &ToolPaths,
    path: &Path,
    video_stream_idx: usize,
    start_time: TimestampUs,
) -> Result<KeyframeIndex, MediaEngineError> {
    let stream_sel = video_stream_idx.to_string();
    let out = configure_command(&tools.ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            &stream_sel,
            "-show_entries",
            "packet=pts_time,dts_time,flags",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;

    if !out.status.success() {
        return Ok(KeyframeIndex::default());
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut kfs = Vec::new();
    for line in text.lines() {
        let mut parts = line.split(',');
        let pts_str = parts.next().unwrap_or("");
        let dts_str = parts.next().unwrap_or("");
        let flags = parts.next().unwrap_or("");
        if !flags.contains('K') {
            continue;
        }
        let raw_ts = parse_secs_opt(pts_str).or_else(|| parse_secs_opt(dts_str));
        if let Some(ts) = raw_ts {
            kfs.push(ts.normalize_against(start_time));
        }
    }
    Ok(KeyframeIndex::from_unsorted(kfs))
}

fn parse_secs_opt(s: &str) -> Option<TimestampUs> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "N/A" {
        return None;
    }
    let val = trimmed.parse::<f64>().ok()?;
    if !val.is_finite() {
        return None;
    }
    Some(TimestampUs::from_secs_f64(val))
}

fn parse_rational(s: &str) -> Option<(u32, u32)> {
    let (n, d) = s.trim().split_once('/')?;
    let num: u32 = n.parse().ok()?;
    let den: u32 = d.parse().ok()?;
    if num > 0 && den > 0 {
        Some((num, den))
    } else {
        None
    }
}
