use crate::audio::MasterClock;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{ColorSpace, MediaInfo, TimestampUs};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

const MAX_PREVIEW_WIDTH: u32 = 1280;
const MAX_PREVIEW_HEIGHT: u32 = 1280;

/// Globally monotonic frame generation counter across all `VideoDecoderHandle` sessions
/// so switching to a second video of identical dimensions always uploads frame 0 to the GPU.
static GLOBAL_FRAME_GEN: AtomicU64 = AtomicU64::new(1);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HwAccelMode {
    /// Software CPU decoding (lowest cold-start latency on 720p/1080p H.264).
    #[default]
    Off,
    /// Platform GPU decoding (`-hwaccel auto`: D3D11VA / VAAPI / VideoToolbox) for heavy 4K HEVC/AV1,
    /// with automatic CPU fallback if the GPU rejects a codec or pixel format.
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecoderCommand {
    Idle,
    Scrub {
        seq: u64,
        pts: TimestampUs,
    },
    Play {
        seq: u64,
        from: TimestampUs,
        epoch: u64,
    },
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
    requested_scrub_seq: AtomicU64,
    completed_scrub_seq: Arc<AtomicU64>,
    active_workers: Arc<AtomicUsize>,
    peak_active_workers: Arc<AtomicUsize>,
    hw_accel: Arc<AtomicBool>,
    preview_width: u32,
    preview_height: u32,
}

impl VideoDecoderHandle {
    pub fn spawn(tools: ToolPaths, info: &MediaInfo, clock: MasterClock) -> Self {
        let primary_video = info.primary_video_track();
        let video_stream_idx = primary_video.map(|v| v.index);
        let (src_w, src_h, color_space) = primary_video
            .map(|v| {
                (
                    v.width.unwrap_or(640),
                    v.height.unwrap_or(360),
                    v.color_space.unwrap_or(ColorSpace::Bt709),
                )
            })
            .unwrap_or((640, 360, ColorSpace::Bt709));

        let (preview_w, preview_h) =
            compute_even_preview_dims(src_w, src_h, MAX_PREVIEW_WIDTH, MAX_PREVIEW_HEIGHT);
        let fps = info.fps().clamp(1.0, 240.0);
        let duration = info.duration;
        let path = info.path.clone();

        let (cmd_tx, cmd_rx) = watch::channel(DecoderCommand::Idle);
        let (frame_tx, frame_rx) = watch::channel::<Option<Arc<Yuv420Frame>>>(None);
        let completed_scrub_seq = Arc::new(AtomicU64::new(0));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let peak_active_workers = Arc::new(AtomicUsize::new(0));
        let hw_accel = Arc::new(AtomicBool::new(false));

        if let Some(vid_idx) = video_stream_idx {
            tokio::spawn(decoder_actor_loop(
                tools,
                path,
                vid_idx,
                preview_w,
                preview_h,
                fps,
                duration,
                color_space,
                clock,
                cmd_rx,
                frame_tx,
                completed_scrub_seq.clone(),
                active_workers.clone(),
                peak_active_workers.clone(),
                hw_accel.clone(),
            ));
        }

        Self {
            cmd_tx,
            frame_rx,
            seq: AtomicU64::new(1),
            requested_scrub_seq: AtomicU64::new(0),
            completed_scrub_seq,
            active_workers,
            peak_active_workers,
            hw_accel,
            preview_width: preview_w,
            preview_height: preview_h,
        }
    }

    pub fn set_hw_accel(&self, mode: HwAccelMode) {
        self.hw_accel
            .store(mode == HwAccelMode::Auto, Ordering::Relaxed);
    }

    pub fn hw_accel(&self) -> HwAccelMode {
        if self.hw_accel.load(Ordering::Relaxed) {
            HwAccelMode::Auto
        } else {
            HwAccelMode::Off
        }
    }

    pub fn preview_dimensions(&self) -> (u32, u32) {
        (self.preview_width, self.preview_height)
    }

    pub fn request_scrub_frame(&self, pts: TimestampUs) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        self.requested_scrub_seq.store(seq, Ordering::SeqCst);
        let _ = self.cmd_tx.send(DecoderCommand::Scrub { seq, pts });
    }

    pub fn start_playback(&self, from: TimestampUs) {
        self.start_playback_epoch(from, 0);
    }

    pub fn start_playback_epoch(&self, from: TimestampUs, epoch: u64) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let cur_req = self.requested_scrub_seq.load(Ordering::SeqCst);
        self.completed_scrub_seq
            .fetch_max(cur_req, Ordering::SeqCst);
        let _ = self.cmd_tx.send(DecoderCommand::Play { seq, from, epoch });
    }

    pub fn pause(&self) {
        let cur_req = self.requested_scrub_seq.load(Ordering::SeqCst);
        self.completed_scrub_seq
            .fetch_max(cur_req, Ordering::SeqCst);
        let _ = self.cmd_tx.send(DecoderCommand::Idle);
    }

    /// Returns `true` while the most recently requested scrub decode has not yet finished
    /// publishing its frame (or terminating on decode error).
    pub fn has_pending_scrub(&self) -> bool {
        self.requested_scrub_seq.load(Ordering::SeqCst)
            > self.completed_scrub_seq.load(Ordering::SeqCst)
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
    video_stream_idx: usize,
    width: u32,
    height: u32,
    fps: f64,
    duration: TimestampUs,
    color_space: ColorSpace,
    clock: MasterClock,
    mut cmd_rx: watch::Receiver<DecoderCommand>,
    frame_tx: watch::Sender<Option<Arc<Yuv420Frame>>>,
    completed_scrub_seq: Arc<AtomicU64>,
    active_workers: Arc<AtomicUsize>,
    peak_active_workers: Arc<AtomicUsize>,
    hw_accel: Arc<AtomicBool>,
) {
    let frame_step_us = (1_000_000.0 / fps).round() as i64;
    let y_len = (width as usize) * (height as usize);
    let uv_len = ((width / 2) as usize) * ((height / 2) as usize);
    let frame_bytes = y_len + uv_len * 2;
    let map_spec = format!("0:{video_stream_idx}");
    let mut buf = vec![0u8; frame_bytes];

    'actor: loop {
        let cmd = *cmd_rx.borrow_and_update();
        match cmd {
            DecoderCommand::Shutdown => break 'actor,
            DecoderCommand::Idle => {
                if cmd_rx.changed().await.is_err() {
                    break 'actor;
                }
            }
            DecoderCommand::Scrub { seq, pts } => {
                let requested_pts = pts.clamp(TimestampUs::ZERO, duration);
                // Keep seek target slightly before EOF so scrubbing to exact `duration` still decodes the last frame.
                let seek_pts = if duration.0 > frame_step_us && requested_pts >= duration {
                    TimestampUs(duration.0.saturating_sub(frame_step_us).max(0))
                } else {
                    requested_pts
                };
                let _guard = WorkerGuard::enter(active_workers.clone(), &peak_active_workers);
                let use_hw = hw_accel.load(Ordering::Relaxed);
                let mut attempts = if use_hw {
                    [true, false].as_slice()
                } else {
                    [false].as_slice()
                };
                let mut decoded_ok = false;

                while let Some((&try_hw, rest)) = attempts.split_first() {
                    attempts = rest;
                    let mut command = configure_command(&tools.ffmpeg);
                    command.args([
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-probesize",
                        "524288",
                        "-analyzeduration",
                        "500000",
                    ]);
                    if try_hw {
                        command.args(["-hwaccel", "auto"]);
                    }
                    command
                        .args(["-ss", &seek_pts.format_ffmpeg_secs(), "-i"])
                        .arg(&path)
                        .args([
                            "-map",
                            &map_spec,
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
                        continue;
                    };
                    let Some(mut stdout) = child.stdout.take() else {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        continue;
                    };

                    let read_result = tokio::select! {
                        biased;
                        changed = cmd_rx.changed() => {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            if changed.is_err() {
                                break 'actor;
                            }
                            continue 'actor;
                        }
                        res = stdout.read_exact(&mut buf) => {
                            let _ = child.wait().await;
                            res
                        }
                    };

                    if read_result.is_ok() {
                        decoded_ok = true;
                        break;
                    }
                    if try_hw {
                        tracing::warn!("hardware scrub decode failed; falling back to CPU");
                    }
                }

                if !cmd_rx.has_changed().unwrap_or(true) {
                    if decoded_ok {
                        let gen_id = GLOBAL_FRAME_GEN.fetch_add(1, Ordering::Relaxed);
                        let frame = build_yuv_frame(
                            gen_id,
                            width,
                            height,
                            requested_pts,
                            color_space,
                            &buf,
                            y_len,
                            uv_len,
                        );
                        let _ = frame_tx.send(Some(Arc::new(frame)));
                    }
                    // Publish completion strictly AFTER `frame_tx.send` so UI consumers observing
                    // `!has_pending_scrub()` are guaranteed to read the new frame.
                    completed_scrub_seq.fetch_max(seq, Ordering::SeqCst);
                }

                // Wait for next command if none is already pending.
                if !cmd_rx.has_changed().unwrap_or(false) && cmd_rx.changed().await.is_err() {
                    break 'actor;
                }
            }
            DecoderCommand::Play { from, epoch, .. } => {
                let start_pts = from.clamp(TimestampUs::ZERO, duration);
                let _guard = WorkerGuard::enter(active_workers.clone(), &peak_active_workers);
                let try_hw = hw_accel.load(Ordering::Relaxed);

                let mut command = configure_command(&tools.ffmpeg);
                command.args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-probesize",
                    "524288",
                    "-analyzeduration",
                    "500000",
                ]);
                if try_hw {
                    command.args(["-hwaccel", "auto"]);
                }
                command
                    .args(["-ss", &start_pts.format_ffmpeg_secs(), "-i"])
                    .arg(&path)
                    .args([
                        "-map",
                        &map_spec,
                        "-an",
                        "-sn",
                        "-dn",
                        "-vf",
                        &format!("fps={fps:.6},scale={width}:{height}:flags=fast_bilinear"),
                        "-pix_fmt",
                        "yuv420p",
                        "-f",
                        "rawvideo",
                        "pipe:1",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());

                let Ok(mut child) = command.spawn() else {
                    clock.mark_video_ready(epoch);
                    if !cmd_rx.has_changed().unwrap_or(false) && cmd_rx.changed().await.is_err() {
                        break 'actor;
                    }
                    continue 'actor;
                };
                let Some(mut stdout) = child.stdout.take() else {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    clock.mark_video_ready(epoch);
                    continue 'actor;
                };

                let mut frame_index: i64 = 0;
                let mut signaled_ready = false;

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
                        if !signaled_ready {
                            clock.mark_video_ready(epoch);
                        }
                        let _ = child.wait().await;
                        break;
                    }

                    // Release the synchronized A/V start gate on Frame 0 so `MasterClock` starts
                    // at exact `start_pts` with zero dropped startup frames and tight lip-sync.
                    if !signaled_ready {
                        signaled_ready = true;
                        clock.mark_video_ready(epoch);
                        if epoch != 0 {
                            let started = tokio::select! {
                                biased;
                                changed = cmd_rx.changed() => {
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                    if changed.is_err() {
                                        return;
                                    }
                                    continue 'actor;
                                }
                                ok = clock.wait_until_started(epoch, Duration::from_millis(800)) => ok,
                            };
                            if !started {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                continue 'actor;
                            }
                        }
                    }

                    let current_frame_idx = frame_index;
                    let offset_us = ((current_frame_idx as f64 * 1_000_000.0) / fps).round() as i64;
                    let frame_pts = TimestampUs(start_pts.0.saturating_add(offset_us));
                    frame_index += 1;

                    // Always present Frame 0 immediately; pace subsequent frames against MasterClock
                    // scaled by the active playback rate so 0.5x / 1.5x / 2x stay tightly synced.
                    if current_frame_idx > 0 {
                        loop {
                            let clock_pts = clock.current_pts();
                            let rate = clock.rate().max(0.25);
                            let ahead_us = frame_pts.0.saturating_sub(clock_pts.0);
                            if ahead_us <= 2_000 {
                                break;
                            }
                            let wall_wait_us = ((ahead_us as f64) / rate).round() as u64;
                            let wait_dur = Duration::from_micros(wall_wait_us.clamp(500, 100_000));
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
                        }

                        let clock_pts = clock.current_pts();
                        let rate = clock.rate().max(1.0);
                        let drop_threshold = -((frame_step_us as f64 * 3.0 * rate).round() as i64);
                        if frame_pts.0.saturating_sub(clock_pts.0) < drop_threshold {
                            // Drop genuinely late frame to catch up smoothly with audio clock.
                            continue;
                        }
                    }

                    let gen_id = GLOBAL_FRAME_GEN.fetch_add(1, Ordering::Relaxed);
                    let frame = build_yuv_frame(
                        gen_id,
                        width,
                        height,
                        frame_pts,
                        color_space,
                        &buf,
                        y_len,
                        uv_len,
                    );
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

/// Computes even-aligned preview dimensions preserving source aspect ratio up to `(max_w, max_h)`.
pub fn compute_even_preview_dims(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let w = src_w.max(2) as f64;
    let h = src_h.max(2) as f64;
    let scale = (max_w.max(2) as f64 / w)
        .min(max_h.max(2) as f64 / h)
        .min(1.0);
    let scaled_w = (w * scale).round() as u32;
    let scaled_h = (h * scale).round() as u32;
    let even_w = (scaled_w & !1).max(2);
    let even_h = (scaled_h & !1).max(2);
    (even_w, even_h)
}
