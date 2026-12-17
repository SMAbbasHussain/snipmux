use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{TimeRange, TimestampUs};
use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;

/// Detects black-screen intervals (intros, transitions, dead gaps) via FFmpeg `blackdetect`.
pub async fn detect_black_frames(
    tools: &ToolPaths,
    input: &Path,
    video_stream_idx: usize,
    min_duration_secs: f64,
    pix_threshold: f64,
) -> Result<Vec<TimeRange>, MediaEngineError> {
    let (_tx, rx) = watch::channel(false);
    detect_black_frames_cancellable(
        tools,
        input,
        video_stream_idx,
        min_duration_secs,
        pix_threshold,
        rx,
    )
    .await
}

/// Cancellable, downscaled, streaming black-frame detector via FFmpeg `blackdetect`.
pub async fn detect_black_frames_cancellable(
    tools: &ToolPaths,
    input: &Path,
    video_stream_idx: usize,
    min_duration_secs: f64,
    pix_threshold: f64,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<TimeRange>, MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let safe_min_dur = if min_duration_secs.is_finite() {
        min_duration_secs.clamp(0.05, 30.0)
    } else {
        0.4
    };
    let safe_pix_th = if pix_threshold.is_finite() {
        pix_threshold.clamp(0.01, 0.5)
    } else {
        0.10
    };
    let map_spec = format!("0:{video_stream_idx}");
    let vf = format!(
        "scale='min(320,iw)':-2:flags=fast_bilinear,blackdetect=d={safe_min_dur:.3}:pix_th={safe_pix_th:.3}"
    );

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "info", "-i"])
        .arg(input)
        .args([
            "-map", &map_spec, "-an", "-sn", "-dn", "-vf", &vf, "-f", "null", "-",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut ranges = Vec::new();
    stream_ffmpeg_stderr_lines(
        cmd,
        &mut cancel_rx,
        "black frame detection failed",
        |line| {
            if let Some(r) = parse_blackdetect_line(line) {
                ranges.push(r);
            }
        },
    )
    .await?;

    Ok(ranges)
}

/// Detects hard visual scene changes via FFmpeg `select='gt(scene,threshold)',showinfo`.
pub async fn detect_scene_changes(
    tools: &ToolPaths,
    input: &Path,
    video_stream_idx: usize,
    threshold: f64,
) -> Result<Vec<TimestampUs>, MediaEngineError> {
    let (_tx, rx) = watch::channel(false);
    detect_scenes_cancellable(tools, input, video_stream_idx, threshold, rx).await
}

/// Cancellable, downscaled, streaming scene-change detector via FFmpeg `select` + `showinfo`.
pub async fn detect_scenes_cancellable(
    tools: &ToolPaths,
    input: &Path,
    video_stream_idx: usize,
    threshold: f64,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<TimestampUs>, MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let safe_th = if threshold.is_finite() {
        threshold.clamp(0.05, 0.95)
    } else {
        0.30
    };
    let map_spec = format!("0:{video_stream_idx}");
    let vf = format!(
        "scale='min(320,iw)':-2:flags=fast_bilinear,select='gt(scene,{safe_th:.3})',showinfo"
    );

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "info", "-i"])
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
        .stderr(Stdio::piped());

    let mut cuts = Vec::new();
    stream_ffmpeg_stderr_lines(
        cmd,
        &mut cancel_rx,
        "scene change detection failed",
        |line| {
            if let Some(ts) = parse_scene_showinfo_line(line) {
                cuts.push(ts);
            }
        },
    )
    .await?;

    cuts.sort();
    cuts.dedup();
    Ok(cuts)
}

async fn stream_ffmpeg_stderr_lines<F>(
    mut cmd: tokio::process::Command,
    cancel_rx: &mut watch::Receiver<bool>,
    default_err: &'static str,
    mut on_line: F,
) -> Result<(), MediaEngineError>
where
    F: FnMut(&str),
{
    let mut child = cmd.spawn()?;
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Err(MediaEngineError::Internal("ffmpeg stderr not piped".into()));
    };

    let mut reader = BufReader::new(stderr);
    let mut raw_line = Vec::<u8>::with_capacity(512);
    let mut tail_lines: VecDeque<String> = VecDeque::with_capacity(8);
    let mut cancel_open = true;

    loop {
        raw_line.clear();
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        drop(reader);
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err(MediaEngineError::Cancelled);
                    }
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            read_res = reader.read_until(b'\n', &mut raw_line) => {
                match read_res? {
                    0 => break,
                    _ => {
                        let text = String::from_utf8_lossy(&raw_line);
                        for seg in text.split(['\r', '\n']) {
                            let trimmed = seg.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            on_line(trimmed);
                            if tail_lines.len() >= 8 {
                                tail_lines.pop_front();
                            }
                            tail_lines.push_back(trimmed.to_string());
                        }
                    }
                }
            }
        }
    }

    drop(reader);
    let status = child.wait().await?;
    if !status.success() {
        let msg = tail_lines
            .back()
            .cloned()
            .unwrap_or_else(|| default_err.to_string());
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: msg,
        });
    }
    Ok(())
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

fn parse_blackdetect_line(line: &str) -> Option<TimeRange> {
    if !line.contains("black_start:") {
        return None;
    }
    let s = extract_kv_f64(line, "black_start:")?;
    let e = extract_kv_f64(line, "black_end:")?;
    if e > s {
        TimeRange::new(TimestampUs::from_secs_f64(s), TimestampUs::from_secs_f64(e))
    } else {
        None
    }
}

fn parse_scene_showinfo_line(line: &str) -> Option<TimestampUs> {
    if !line.contains("pts_time:") {
        return None;
    }
    let secs = extract_kv_f64(line, "pts_time:")?;
    if secs > 0.0 {
        Some(TimestampUs::from_secs_f64(secs))
    } else {
        None
    }
}

pub fn parse_blackdetect_stderr(stderr: &str) -> Vec<TimeRange> {
    stderr.lines().filter_map(parse_blackdetect_line).collect()
}

pub fn parse_scene_showinfo_stderr(stderr: &str) -> Vec<TimestampUs> {
    let mut out: Vec<TimestampUs> = stderr
        .lines()
        .filter_map(parse_scene_showinfo_line)
        .collect();
    out.sort();
    out.dedup();
    out
}

fn extract_kv_f64(line: &str, key: &str) -> Option<f64> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    let token = rest.split_whitespace().next()?;
    let val = token.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_blackdetect_and_scene_stderr() {
        let black_log = "\
[blackdetect @ 000001] black_start:0 black_end:1.25 black_duration:1.25\n\
[blackdetect @ 000001] black_start:4.500 black_end:5.100 black_duration:0.600\n\
[blackdetect @ 000001] black_start:5.0 black_end:inf black_duration:inf\n";
        let ranges = parse_blackdetect_stderr(black_log);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].start, TimestampUs::ZERO);
        assert_eq!(ranges[0].end, TimestampUs::from_millis(1_250));
        assert_eq!(ranges[1].start, TimestampUs::from_millis(4_500));
        assert_eq!(ranges[1].end, TimestampUs::from_millis(5_100));

        let scene_log = "\
[Parsed_showinfo_1 @ 0x1] n:   0 pts:  30720 pts_time:2.000000 fmt:yuv420p\n\
[Parsed_showinfo_1 @ 0x1] n:   1 pts:  61440 pts_time:4.500000 fmt:yuv420p\n\
[Parsed_showinfo_1 @ 0x1] n:   2 pts:  N/A pts_time:inf fmt:yuv420p\n\
[Parsed_showinfo_1 @ 0x1] n:   3 pts:  N/A pts_time:NaN fmt:yuv420p\n";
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
