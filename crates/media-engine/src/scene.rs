use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{TimeRange, TimestampUs};
use std::path::Path;
use std::process::Stdio;

/// Detects black-screen intervals (intros, transitions, dead gaps) via FFmpeg `blackdetect`.
pub async fn detect_black_frames(
    tools: &ToolPaths,
    input: &Path,
    video_stream_idx: usize,
    min_duration_secs: f64,
    pix_threshold: f64,
) -> Result<Vec<TimeRange>, MediaEngineError> {
    let map_spec = format!("0:{video_stream_idx}");
    let vf = format!(
        "blackdetect=d={:.3}:pix_th={:.3}",
        min_duration_secs.clamp(0.05, 30.0),
        pix_threshold.clamp(0.01, 0.5)
    );

    let out = configure_command(&tools.ffmpeg)
        .args(["-hide_banner", "-loglevel", "info", "-i"])
        .arg(input)
        .args([
            "-map", &map_spec, "-an", "-sn", "-dn", "-vf", &vf, "-f", "null", "-",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr
                .lines()
                .last()
                .unwrap_or("black frame detection failed")
                .to_string(),
        });
    }

    let stderr = String::from_utf8_lossy(&out.stderr);
    Ok(parse_blackdetect_stderr(&stderr))
}

/// Detects hard visual scene changes via FFmpeg `select='gt(scene,threshold)',showinfo`.
pub async fn detect_scene_changes(
    tools: &ToolPaths,
    input: &Path,
    video_stream_idx: usize,
    threshold: f64,
) -> Result<Vec<TimestampUs>, MediaEngineError> {
    let map_spec = format!("0:{video_stream_idx}");
    let vf = format!(
        "select='gt(scene,{:.3})',showinfo",
        threshold.clamp(0.05, 0.95)
    );

    let out = configure_command(&tools.ffmpeg)
        .args(["-hide_banner", "-loglevel", "info", "-i"])
        .arg(input)
        .args([
            "-map",
            &map_spec,
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &vf,
            "-fps_mode",
            "vfr",
            "-f",
            "null",
            "-",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: stderr
                .lines()
                .last()
                .unwrap_or("scene change detection failed")
                .to_string(),
        });
    }

    let stderr = String::from_utf8_lossy(&out.stderr);
    Ok(parse_scene_showinfo_stderr(&stderr))
}

/// Converts sorted scene-cut split timestamps into contiguous clip ranges respecting `min_clip`.
pub fn ranges_from_split_points(
    cuts: &[TimestampUs],
    duration: TimestampUs,
    min_clip: TimestampUs,
) -> Vec<TimeRange> {
    if duration <= TimestampUs::ZERO {
        return Vec::new();
    }
    let mut sorted: Vec<TimestampUs> = cuts
        .iter()
        .copied()
        .filter(|&t| t > TimestampUs::ZERO && t < duration)
        .collect();
    sorted.sort();
    sorted.dedup();

    let mut boundaries = vec![TimestampUs::ZERO];
    for t in sorted {
        let prev = *boundaries.last().unwrap_or(&TimestampUs::ZERO);
        if t.0 - prev.0 >= min_clip.0 && duration.0 - t.0 >= min_clip.0 {
            boundaries.push(t);
        }
    }
    boundaries.push(duration);

    boundaries
        .windows(2)
        .filter_map(|w| TimeRange::new(w[0], w[1]))
        .collect()
}

pub fn parse_blackdetect_stderr(stderr: &str) -> Vec<TimeRange> {
    let mut out = Vec::new();
    for line in stderr.lines() {
        if !line.contains("black_start:") {
            continue;
        }
        let start = extract_kv_f64(line, "black_start:");
        let end = extract_kv_f64(line, "black_end:");
        if let (Some(s), Some(e)) = (start, end)
            && e > s
            && let Some(r) =
                TimeRange::new(TimestampUs::from_secs_f64(s), TimestampUs::from_secs_f64(e))
        {
            out.push(r);
        }
    }
    out
}

pub fn parse_scene_showinfo_stderr(stderr: &str) -> Vec<TimestampUs> {
    let mut out = Vec::new();
    for line in stderr.lines() {
        if !line.contains("pts_time:") {
            continue;
        }
        if let Some(secs) = extract_kv_f64(line, "pts_time:")
            && secs > 0.0
        {
            out.push(TimestampUs::from_secs_f64(secs));
        }
    }
    out.sort();
    out.dedup();
    out
}

fn extract_kv_f64(line: &str, key: &str) -> Option<f64> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    let token = rest.split_whitespace().next()?;
    token.parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_blackdetect_and_scene_stderr() {
        let black_log = "\
[blackdetect @ 000001] black_start:0 black_end:1.25 black_duration:1.25\n\
[blackdetect @ 000001] black_start:4.500 black_end:5.100 black_duration:0.600\n";
        let ranges = parse_blackdetect_stderr(black_log);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].start, TimestampUs::ZERO);
        assert_eq!(ranges[0].end, TimestampUs::from_millis(1_250));
        assert_eq!(ranges[1].start, TimestampUs::from_millis(4_500));
        assert_eq!(ranges[1].end, TimestampUs::from_millis(5_100));

        let scene_log = "\
[Parsed_showinfo_1 @ 0x1] n:   0 pts:  30720 pts_time:2.000000 fmt:yuv420p\n\
[Parsed_showinfo_1 @ 0x1] n:   1 pts:  61440 pts_time:4.500000 fmt:yuv420p\n";
        let cuts = parse_scene_showinfo_stderr(scene_log);
        assert_eq!(
            cuts,
            vec![
                TimestampUs::from_millis(2_000),
                TimestampUs::from_millis(4_500)
            ]
        );

        let clips = ranges_from_split_points(
            &cuts,
            TimestampUs::from_millis(7_000),
            TimestampUs::from_millis(500),
        );
        assert_eq!(clips.len(), 3);
        assert_eq!(clips[0].end, TimestampUs::from_millis(2_000));
        assert_eq!(clips[1].end, TimestampUs::from_millis(4_500));
        assert_eq!(clips[2].end, TimestampUs::from_millis(7_000));
    }
}
