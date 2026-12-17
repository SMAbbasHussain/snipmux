use crate::decoder::compute_even_preview_dims;
use crate::discovery::{ToolPaths, configure_command};
use media_core::TimestampUs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

const MAX_THUMB_WIDTH: u32 = 160;
const MAX_THUMB_HEIGHT: u32 = 96;
/// Videos longer than this threshold switch from single-pass decode to fast keyframe seeking
/// so multi-hour 4K videos finish in ~1–2s instead of decoding every frame on CPU.
const FAST_SEEK_DURATION_SECS: f64 = 12.0;
const MAX_CONCURRENT_THUMB_SEEKS: usize = 3;

/// Single RGBA thumbnail frame extracted for timeline filmstrip & hover preview.
#[derive(Debug, Clone)]
pub struct ThumbnailFrame {
    pub pts: TimestampUs,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

/// Progressive collection of timeline thumbnails sorted by timestamp.
#[derive(Debug, Clone, Default)]
pub struct ThumbnailStrip {
    frames: Vec<ThumbnailFrame>,
    finished: bool,
}

impl ThumbnailStrip {
    pub fn frames(&self) -> &[ThumbnailFrame] {
        &self.frames
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Returns the thumbnail closest in time to `pts` in O(log N).
    pub fn nearest(&self, pts: TimestampUs) -> Option<&ThumbnailFrame> {
        if self.frames.is_empty() {
            return None;
        }
        let idx = self.frames.partition_point(|f| f.pts < pts);
        if idx == 0 {
            Some(&self.frames[0])
        } else if idx >= self.frames.len() {
            self.frames.last()
        } else {
            let prev = &self.frames[idx - 1];
            let next = &self.frames[idx];
            if (pts.0 - prev.pts.0).abs() <= (next.pts.0 - pts.0).abs() {
                Some(prev)
            } else {
                Some(next)
            }
        }
    }
}

/// Computes evenly-spaced thumbnail timestamps spanning the full video duration (including >1h videos).
pub(crate) fn compute_thumbnail_timestamps(duration: TimestampUs) -> Vec<TimestampUs> {
    let dur_secs = duration.as_secs_f64();
    if dur_secs <= 0.05 {
        return Vec::new();
    }
    let target_count = ((dur_secs / 1.5).round() as usize).clamp(6, 36);
    // Leave a tiny safety margin from exact EOF so the final keyframe seek always decodes a frame.
    let max_seek_us = duration.0.saturating_sub(50_000).max(0);
    let step = dur_secs / target_count as f64;
    (0..target_count)
        .map(|i| {
            let t_secs = (i as f64 + 0.5) * step;
            TimestampUs::from_secs_f64(t_secs).clamp(TimestampUs::ZERO, TimestampUs(max_seek_us))
        })
        .collect()
}

/// Spawns a low-overhead background FFmpeg task that extracts up to 36 evenly-spaced RGBA
/// thumbnails for the timeline filmstrip & hover preview, aborting cleanly via `cancel_rx`
/// or when the receiver is dropped.
pub fn spawn_thumbnail_extraction(
    tools: ToolPaths,
    path: PathBuf,
    video_stream_idx: usize,
    src_w: u32,
    src_h: u32,
    duration: TimestampUs,
    mut cancel_rx: watch::Receiver<bool>,
) -> watch::Receiver<Arc<ThumbnailStrip>> {
    let (tx, rx) = watch::channel(Arc::new(ThumbnailStrip::default()));

    let dur_secs = duration.as_secs_f64();
    if dur_secs <= 0.05 || *cancel_rx.borrow() {
        let _ = tx.send(Arc::new(ThumbnailStrip {
            frames: Vec::new(),
            finished: true,
        }));
        return rx;
    }

    let (thumb_w, thumb_h) =
        compute_even_preview_dims(src_w, src_h, MAX_THUMB_WIDTH, MAX_THUMB_HEIGHT);
    let timestamps = compute_thumbnail_timestamps(duration);
    if timestamps.is_empty() {
        let _ = tx.send(Arc::new(ThumbnailStrip {
            frames: Vec::new(),
            finished: true,
        }));
        return rx;
    }

    tokio::spawn(async move {
        if *cancel_rx.borrow() || tx.is_closed() {
            return;
        }

        if dur_secs > FAST_SEEK_DURATION_SECS {
            extract_thumbnails_fast_seek(
                tools,
                path,
                video_stream_idx,
                thumb_w,
                thumb_h,
                timestamps,
                tx,
                cancel_rx,
            )
            .await;
        } else {
            extract_thumbnails_single_pass(
                tools,
                path,
                video_stream_idx,
                thumb_w,
                thumb_h,
                duration,
                timestamps.len(),
                tx,
                &mut cancel_rx,
            )
            .await;
        }
    });

    rx
}

#[allow(clippy::too_many_arguments)]
async fn extract_thumbnails_single_pass(
    tools: ToolPaths,
    path: PathBuf,
    video_stream_idx: usize,
    thumb_w: u32,
    thumb_h: u32,
    duration: TimestampUs,
    target_count: usize,
    tx: watch::Sender<Arc<ThumbnailStrip>>,
    cancel_rx: &mut watch::Receiver<bool>,
) {
    let dur_secs = duration.as_secs_f64().max(0.05);
    let sample_fps = (target_count as f64 / dur_secs).clamp(1e-5, 4.0);
    let step_us = (1_000_000.0 / sample_fps).round() as i64;
    let frame_bytes = (thumb_w as usize) * (thumb_h as usize) * 4;
    let map_spec = format!("0:{video_stream_idx}");
    let vf = format!("fps={sample_fps:.6},scale={thumb_w}:{thumb_h}:flags=fast_bilinear");

    let mut frames: Vec<ThumbnailFrame> = Vec::with_capacity(target_count);
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-threads",
        "2",
        "-probesize",
        "4194304",
        "-analyzeduration",
        "2000000",
        "-i",
    ])
    .arg(&path)
    .args([
        "-map",
        &map_spec,
        "-an",
        "-sn",
        "-dn",
        "-vf",
        &vf,
        "-frames:v",
        &target_count.to_string(),
        "-pix_fmt",
        "rgba",
        "-f",
        "rawvideo",
        "pipe:1",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    let Ok(mut child) = cmd.spawn() else {
        let _ = tx.send(Arc::new(ThumbnailStrip {
            frames,
            finished: true,
        }));
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = tx.send(Arc::new(ThumbnailStrip {
            frames,
            finished: true,
        }));
        return;
    };

    let mut buf = vec![0u8; frame_bytes];
    let mut filled: usize = 0;
    let mut idx: i64 = 0;
    let mut cancel_open = true;

    // Use cancellation-safe incremental `read(&mut buf[filled..])` rather than `read_exact`
    // so non-cancel `cancel_rx` wakeups never corrupt frame byte alignment.
    loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        drop(stdout);
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return;
                    }
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            _ = tx.closed() => {
                drop(stdout);
                let _ = child.kill().await;
                let _ = child.wait().await;
                return;
            }
            res = stdout.read(&mut buf[filled..]) => {
                match res {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        filled += n;
                        if filled == frame_bytes {
                            filled = 0;
                            let pts = TimestampUs(idx.saturating_mul(step_us))
                                .clamp(TimestampUs::ZERO, duration);
                            idx += 1;
                            frames.push(ThumbnailFrame {
                                pts,
                                width: thumb_w,
                                height: thumb_h,
                                rgba: Arc::from(buf.as_slice()),
                            });
                            if frames.len().is_multiple_of(4) && !tx.is_closed() {
                                let _ = tx.send(Arc::new(ThumbnailStrip {
                                    frames: frames.clone(),
                                    finished: false,
                                }));
                            }
                            if frames.len() >= target_count {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    drop(stdout);
    let _ = child.kill().await;
    let _ = child.wait().await;
    let _ = tx.send(Arc::new(ThumbnailStrip {
        frames,
        finished: true,
    }));
}

#[allow(clippy::too_many_arguments)]
async fn extract_thumbnails_fast_seek(
    tools: ToolPaths,
    path: PathBuf,
    video_stream_idx: usize,
    thumb_w: u32,
    thumb_h: u32,
    timestamps: Vec<TimestampUs>,
    tx: watch::Sender<Arc<ThumbnailStrip>>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let total = timestamps.len();
    let frame_bytes = (thumb_w as usize) * (thumb_h as usize) * 4;
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_THUMB_SEEKS));
    let mut set: JoinSet<Option<ThumbnailFrame>> = JoinSet::new();

    for pts in timestamps {
        let sem_c = sem.clone();
        let tools_c = tools.clone();
        let path_c = path.clone();
        let mut crx = cancel_rx.clone();

        set.spawn(async move {
            let Ok(_permit) = sem_c.acquire_owned().await else {
                return None;
            };
            if *crx.borrow() {
                return None;
            }
            // Fast keyframe seek decodes 1 single keyframe per thumbnail (100x faster on 4K/long files).
            if let Some(rgba) = seek_single_thumbnail(
                &tools_c,
                &path_c,
                video_stream_idx,
                pts,
                thumb_w,
                thumb_h,
                frame_bytes,
                true,
                &mut crx,
            )
            .await
            {
                return Some(ThumbnailFrame {
                    pts,
                    width: thumb_w,
                    height: thumb_h,
                    rgba,
                });
            }
            if *crx.borrow() {
                return None;
            }
            // Fallback without `-noaccurate_seek` if near container end or keyframe-sparse stream.
            seek_single_thumbnail(
                &tools_c,
                &path_c,
                video_stream_idx,
                pts,
                thumb_w,
                thumb_h,
                frame_bytes,
                false,
                &mut crx,
            )
            .await
            .map(|rgba| ThumbnailFrame {
                pts,
                width: thumb_w,
                height: thumb_h,
                rgba,
            })
        });
    }

    let mut frames: Vec<ThumbnailFrame> = Vec::with_capacity(total);
    let mut cancel_open = true;

    loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        set.abort_all();
                        while set.join_next().await.is_some() {}
                        return;
                    }
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            _ = tx.closed() => {
                set.abort_all();
                while set.join_next().await.is_some() {}
                return;
            }
            joined = set.join_next() => {
                match joined {
                    None => break,
                    Some(Ok(Some(frame))) => {
                        // Maintain strict PTS sort order so `ThumbnailStrip::nearest` stays O(log N) valid.
                        let pos = frames.partition_point(|f| f.pts <= frame.pts);
                        frames.insert(pos, frame);
                        if frames.len().is_multiple_of(4) && !tx.is_closed() {
                            let _ = tx.send(Arc::new(ThumbnailStrip {
                                frames: frames.clone(),
                                finished: false,
                            }));
                        }
                    }
                    Some(_) => {}
                }
            }
        }
    }

    let _ = tx.send(Arc::new(ThumbnailStrip {
        frames,
        finished: true,
    }));
}

#[allow(clippy::too_many_arguments)]
async fn seek_single_thumbnail(
    tools: &ToolPaths,
    path: &Path,
    video_stream_idx: usize,
    pts: TimestampUs,
    thumb_w: u32,
    thumb_h: u32,
    frame_bytes: usize,
    fast_keyframe_seek: bool,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Option<Arc<[u8]>> {
    if *cancel_rx.borrow() {
        return None;
    }

    let map_spec = format!("0:{video_stream_idx}");
    let vf = format!("scale={thumb_w}:{thumb_h}:flags=fast_bilinear");
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-threads",
        "2",
        "-probesize",
        "4194304",
        "-analyzeduration",
        "2000000",
        "-ss",
        &pts.format_ffmpeg_secs(),
    ]);
    if fast_keyframe_seek {
        cmd.arg("-noaccurate_seek");
    }
    cmd.arg("-i")
        .arg(path)
        .args([
            "-map",
            &map_spec,
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-vf",
            &vf,
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let mut buf = vec![0u8; frame_bytes];
    let mut filled = 0usize;
    let mut cancel_open = true;

    while filled < frame_bytes {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        drop(stdout);
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return None;
                    }
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            res = stdout.read(&mut buf[filled..]) => {
                match res {
                    Ok(0) | Err(_) => break,
                    Ok(n) => filled += n,
                }
            }
        }
    }

    drop(stdout);
    let _ = child.kill().await;
    let _ = child.wait().await;
    if filled == frame_bytes {
        Some(Arc::from(buf.as_slice()))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_thumbnail_timestamps_covers_multi_hour_video() {
        let four_hours = TimestampUs::from_micros(4 * 3_600 * 1_000_000);
        let ts = compute_thumbnail_timestamps(four_hours);
        assert_eq!(ts.len(), 36);
        assert!(ts.first().unwrap().as_secs_f64() < 300.0);
        assert!(
            ts.last().unwrap().as_secs_f64() > 3.5 * 3600.0,
            "last thumbnail on a 4-hour video must cover past 3.5h, got {:.1}s",
            ts.last().unwrap().as_secs_f64()
        );
        for w in ts.windows(2) {
            assert!(
                w[1] > w[0],
                "thumbnail timestamps must be strictly monotonic"
            );
        }
    }
}
