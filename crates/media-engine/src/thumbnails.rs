use crate::decoder::compute_even_preview_dims;
use crate::discovery::{ToolPaths, configure_command};
use media_core::TimestampUs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

const MAX_THUMB_WIDTH: u32 = 160;
const MAX_THUMB_HEIGHT: u32 = 96;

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

/// Spawns a low-overhead background FFmpeg task that extracts up to 36 evenly-spaced RGBA
/// thumbnails for the timeline filmstrip & hover preview, aborting cleanly via `cancel_rx`.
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
    if dur_secs <= 0.05 {
        let _ = tx.send(Arc::new(ThumbnailStrip {
            frames: Vec::new(),
            finished: true,
        }));
        return rx;
    }

    let (thumb_w, thumb_h) =
        compute_even_preview_dims(src_w, src_h, MAX_THUMB_WIDTH, MAX_THUMB_HEIGHT);
    let target_count = ((dur_secs / 1.5).round() as usize).clamp(6, 36);
    let sample_fps = (target_count as f64 / dur_secs).clamp(0.01, 4.0);
    let step_us = (1_000_000.0 / sample_fps).round() as i64;
    let frame_bytes = (thumb_w as usize) * (thumb_h as usize) * 4;
    let map_spec = format!("0:{video_stream_idx}");
    let vf = format!("fps={sample_fps:.6},scale={thumb_w}:{thumb_h}:flags=fast_bilinear");

    tokio::spawn(async move {
        let mut frames: Vec<ThumbnailFrame> = Vec::with_capacity(target_count);
        let mut cmd = configure_command(&tools.ffmpeg);
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-probesize",
            "524288",
            "-analyzeduration",
            "500000",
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
        let mut idx: i64 = 0;

        loop {
            let read_res = tokio::select! {
                biased;
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return;
                    }
                    continue;
                }
                res = stdout.read_exact(&mut buf) => res
            };

            if read_res.is_err() {
                break;
            }

            let pts = TimestampUs(idx.saturating_mul(step_us)).clamp(TimestampUs::ZERO, duration);
            idx += 1;
            frames.push(ThumbnailFrame {
                pts,
                width: thumb_w,
                height: thumb_h,
                rgba: Arc::from(buf.as_slice()),
            });

            // Publish progressively every 4 frames so filmstrip & hover preview appear immediately.
            if frames.len() % 4 == 0 {
                let _ = tx.send(Arc::new(ThumbnailStrip {
                    frames: frames.clone(),
                    finished: false,
                }));
            }
            if frames.len() >= target_count {
                break;
            }
        }

        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = tx.send(Arc::new(ThumbnailStrip {
            frames,
            finished: true,
        }));
    });

    rx
}
