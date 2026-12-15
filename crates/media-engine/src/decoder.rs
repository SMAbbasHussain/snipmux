use crate::audio::MasterClock;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{ColorSpace, MediaInfo, TimestampUs};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

const MAX_PREVIEW_WIDTH: u32 = 1280;

/// Hardware-ready planar YUV420p frame for zero-CPU GPU color conversion in `wgpu`.
#[derive(Debug, Clone)]
pub struct Yuv420Frame {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub pts: TimestampUs,
    pub color_space: ColorSpace,
    pub y: Arc<[u8]>,
    pub u: Arc<[u8]>,
    pub v: Arc<[u8]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecoderCommand {
    Idle,
    Scrub { seq: u64, pts: TimestampUs },
    Play { seq: u64, from: TimestampUs },
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct DecoderStats {
    pub active_workers: usize,
    pub peak_active_workers: usize,
}

/// Coalesced, latest-wins YUV420p video decoder handle.
/// Guarantees at most 1 active `ffmpeg` decode worker at any instant, aborts stale scrubs
/// immediately, and terminates child processes cleanly on drop.
pub struct VideoDecoderHandle {
    cmd_tx: watch::Sender<DecoderCommand>,
    frame_rx: watch::Receiver<Option<Arc<Yuv420Frame>>>,
    seq: AtomicU64,
    active_workers: Arc<AtomicUsize>,
    peak_active_workers: Arc<AtomicUsize>,
    preview_width: u32,
    preview_height: u32,
}

impl VideoDecoderHandle {
    pub fn spawn(tools: ToolPaths, info: &MediaInfo, clock: MasterClock) -> Self {
        let (src_w, src_h, color_space) = info
            .primary_video_track()
            .map(|v| {
                (
                    v.width.unwrap_or(640),
                    v.height.unwrap_or(360),
                    v.color_space.unwrap_or(ColorSpace::Bt709),
                )
            })
            .unwrap_or((640, 360, ColorSpace::Bt709));

        let (preview_w, preview_h) = compute_even_preview_dims(src_w, src_h, MAX_PREVIEW_WIDTH);
        let fps = info.fps().clamp(1.0, 240.0);
        let duration = info.duration;
        let path = info.path.clone();

        let (cmd_tx, cmd_rx) = watch::channel(DecoderCommand::Idle);
        let (frame_tx, frame_rx) = watch::channel::<Option<Arc<Yuv420Frame>>>(None);
        let active_workers = Arc::new(AtomicUsize::new(0));
        let peak_active_workers = Arc::new(AtomicUsize::new(0));

        tokio::spawn(decoder_actor_loop(
            tools,
            path,
            preview_w,
            preview_h,
            fps,
            duration,
            color_space,
            clock,
            cmd_rx,
            frame_tx,
            active_workers.clone(),
            peak_active_workers.clone(),
        ));

        Self {
            cmd_tx,
            frame_rx,
            seq: AtomicU64::new(1),
            active_workers,
            peak_active_workers,
            preview_width: preview_w,
            preview_height: preview_h,
        }
    }

    pub fn preview_dimensions(&self) -> (u32, u32) {
        (self.preview_width, self.preview_height)
    }

    pub fn request_scrub_frame(&self, pts: TimestampUs) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(DecoderCommand::Scrub { seq, pts });
    }

    pub fn start_playback(&self, from: TimestampUs) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmd_tx.send(DecoderCommand::Play { seq, from });
    }

    pub fn pause(&self) {
        let _ = self.cmd_tx.send(DecoderCommand::Idle);
    }

    pub fn latest_frame(&self) -> Option<Arc<Yuv420Frame>> {
        self.frame_rx.borrow().clone()
    }

    pub fn frame_receiver(&self) -> watch::Receiver<Option<Arc<Yuv420Frame>>> {
        self.frame_rx.clone()
    }

    pub fn stats(&self) -> DecoderStats {
        DecoderStats {
            active_workers: self.active_workers.load(Ordering::SeqCst),
            peak_active_workers: self.peak_active_workers.load(Ordering::SeqCst),
        }
    }
}

impl Drop for VideoDecoderHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(DecoderCommand::Shutdown);
    }
}

struct WorkerGuard {
    active: Arc<AtomicUsize>,
}

impl WorkerGuard {
    fn enter(active: Arc<AtomicUsize>, peak: &AtomicUsize) -> Self {
        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        Self { active }
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

#[allow(clippy::too_many_arguments)]
async fn decoder_actor_loop(
    tools: ToolPaths,
    path: PathBuf,
    width: u32,
    height: u32,
    fps: f64,
    duration: TimestampUs,
    color_space: ColorSpace,
    clock: MasterClock,
    mut cmd_rx: watch::Receiver<DecoderCommand>,
    frame_tx: watch::Sender<Option<Arc<Yuv420Frame>>>,
    active_workers: Arc<AtomicUsize>,
    peak_active_workers: Arc<AtomicUsize>,
) {
    let mut generation: u64 = 1;
    let frame_step_us = (1_000_000.0 / fps).round() as i64;
    let y_len = (width as usize) * (height as usize);
    let uv_len = ((width / 2) as usize) * ((height / 2) as usize);
    let frame_bytes = y_len + uv_len * 2;

    'actor: loop {
        let cmd = *cmd_rx.borrow_and_update();
        match cmd {
            DecoderCommand::Shutdown => break 'actor,
            DecoderCommand::Idle => {
                if cmd_rx.changed().await.is_err() {
                    break 'actor;
                }
            }
            DecoderCommand::Scrub { pts, .. } => {
                let clamped_pts = pts.clamp(TimestampUs::ZERO, duration);
                let _guard = WorkerGuard::enter(active_workers.clone(), &peak_active_workers);

                let mut command = configure_command(&tools.ffmpeg);
                command
                    .args([
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-ss",
                        &clamped_pts.format_ffmpeg_secs(),
                        "-i",
                    ])
                    .arg(&path)
                    .args([
                        "-an",
                        "-sn",
                        "-dn",
                        "-frames:v",
                        "1",
                        "-vf",
                        &format!("scale={width}:{height}:flags=fast_bilinear"),
                        "-pix_fmt",
                        "yuv420p",
                        "-f",
                        "rawvideo",
                        "pipe:1",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());

                let Ok(mut child) = command.spawn() else {
                    if !cmd_rx.has_changed().unwrap_or(false) && cmd_rx.changed().await.is_err() {
                        break 'actor;
                    }
                    continue 'actor;
                };
                let Some(mut stdout) = child.stdout.take() else {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    continue 'actor;
                };

                let mut buf = vec![0u8; frame_bytes];
                let read_result = tokio::select! {
                    biased;
                    changed = cmd_rx.changed() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        if changed.is_err() {
                            break 'actor;
                        }
                        // `cmd_rx.changed()` already marked the newer command as seen;
                        // jump straight to the next iteration to execute it immediately!
                        continue 'actor;
                    }
                    res = stdout.read_exact(&mut buf) => {
                        let _ = child.wait().await;
                        res
                    }
                };

                if read_result.is_ok() {
                    // Only publish if no newer command arrived while finishing wait().
                    if !cmd_rx.has_changed().unwrap_or(true) {
                        let frame = build_yuv_frame(
                            generation,
                            width,
                            height,
                            clamped_pts,
                            color_space,
                            &buf,
                            y_len,
                            uv_len,
                        );
                        generation += 1;
                        let _ = frame_tx.send(Some(Arc::new(frame)));
                    }
                }

                // Wait for next command if none is already pending.
                if !cmd_rx.has_changed().unwrap_or(false) && cmd_rx.changed().await.is_err() {
                    break 'actor;
                }
            }
            DecoderCommand::Play { from, .. } => {
                let start_pts = from.clamp(TimestampUs::ZERO, duration);
                let _guard = WorkerGuard::enter(active_workers.clone(), &peak_active_workers);

                let mut command = configure_command(&tools.ffmpeg);
                command
                    .args([
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-ss",
                        &start_pts.format_ffmpeg_secs(),
                        "-i",
                    ])
                    .arg(&path)
                    .args([
                        "-an",
                        "-sn",
                        "-dn",
                        "-vf",
                        &format!("scale={width}:{height}:flags=fast_bilinear"),
                        "-pix_fmt",
                        "yuv420p",
                        "-f",
                        "rawvideo",
                        "pipe:1",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());

                let Ok(mut child) = command.spawn() else {
                    if !cmd_rx.has_changed().unwrap_or(false) && cmd_rx.changed().await.is_err() {
                        break 'actor;
                    }
                    continue 'actor;
                };
                let Some(mut stdout) = child.stdout.take() else {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    continue 'actor;
                };

                let mut buf = vec![0u8; frame_bytes];
                let mut frame_index: i64 = 0;

                loop {
                    let read_result = tokio::select! {
                        biased;
                        changed = cmd_rx.changed() => {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            if changed.is_err() {
                                return;
                            }
                            continue 'actor;
                        }
                        res = stdout.read_exact(&mut buf) => res
                    };

                    if read_result.is_err() {
                        let _ = child.wait().await;
                        break;
                    }

                    let frame_pts = TimestampUs(
                        start_pts
                            .0
                            .saturating_add(frame_index.saturating_mul(frame_step_us)),
                    );
                    frame_index += 1;

                    // Pace video frames against the shared audio master clock.
                    let clock_pts = clock.current_pts();
                    let ahead_us = frame_pts.0.saturating_sub(clock_pts.0);
                    if ahead_us > 2_000 {
                        let wait_dur = Duration::from_micros(ahead_us.min(250_000) as u64);
                        tokio::select! {
                            biased;
                            changed = cmd_rx.changed() => {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                if changed.is_err() {
                                    return;
                                }
                                continue 'actor;
                            }
                            _ = tokio::time::sleep(wait_dur) => {}
                        }
                    } else if ahead_us < -frame_step_us * 2 {
                        // Drop late frame to catch up smoothly with audio clock.
                        continue;
                    }

                    let frame = build_yuv_frame(
                        generation,
                        width,
                        height,
                        frame_pts,
                        color_space,
                        &buf,
                        y_len,
                        uv_len,
                    );
                    generation += 1;
                    let _ = frame_tx.send(Some(Arc::new(frame)));
                }

                // Wait for next command after EOF unless another command interrupted playback.
                if !cmd_rx.has_changed().unwrap_or(false) && cmd_rx.changed().await.is_err() {
                    break 'actor;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_yuv_frame(
    generation: u64,
    width: u32,
    height: u32,
    pts: TimestampUs,
    color_space: ColorSpace,
    buf: &[u8],
    y_len: usize,
    uv_len: usize,
) -> Yuv420Frame {
    let y: Arc<[u8]> = Arc::from(&buf[..y_len]);
    let u: Arc<[u8]> = Arc::from(&buf[y_len..y_len + uv_len]);
    let v: Arc<[u8]> = Arc::from(&buf[y_len + uv_len..y_len + uv_len * 2]);
    Yuv420Frame {
        generation,
        width,
        height,
        pts,
        color_space,
        y,
        u,
        v,
    }
}

/// Computes even-aligned preview dimensions preserving source aspect ratio up to `max_w`.
pub fn compute_even_preview_dims(src_w: u32, src_h: u32, max_w: u32) -> (u32, u32) {
    let w = src_w.max(2);
    let h = src_h.max(2);
    let (scaled_w, scaled_h) = if w > max_w {
        let ratio = max_w as f64 / w as f64;
        (max_w, (h as f64 * ratio).round() as u32)
    } else {
        (w, h)
    };
    let even_w = (scaled_w & !1).max(2);
    let even_h = (scaled_h & !1).max(2);
    (even_w, even_h)
}
