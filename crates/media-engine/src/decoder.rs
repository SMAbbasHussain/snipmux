use crate::audio::MasterClock;
use crate::discovery::{ToolPaths, configure_command};
use media_core::{ColorSpace, MediaInfo, TimestampUs};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout};
use tokio::sync::watch;

const MAX_PREVIEW_WIDTH: u32 = 1280;
const MAX_PREVIEW_HEIGHT: u32 = 1280;
/// Cap decoded preview cache RAM at ~48 MB (16..=64 frames depending on preview resolution).
const MAX_FRAME_CACHE_BYTES: usize = 48 * 1024 * 1024;
/// Maximum forward frame distance served from an already-open warm scrub pipe before respawning.
const MAX_WARM_PIPE_FORWARD_FRAMES: i64 = 16;
/// Idle timeout before auto-closing the warm scrub pipe so idle CPU stays strictly 0.0%.
const WARM_PIPE_IDLE_TIMEOUT: Duration = Duration::from_millis(1_200);

/// Globally monotonic frame generation counter across all `VideoDecoderHandle` sessions
/// so switching to a second video of identical dimensions always uploads frame 0 to the GPU.
static GLOBAL_FRAME_GEN: AtomicU64 = AtomicU64::new(1);

/// Hardware-ready planar YUV420p frame stored in a single contiguous `Arc<[u8]>` buffer
/// (`[Y | U | V]`) for minimal heap allocation and zero-CPU GPU color conversion in `wgpu`.
#[derive(Debug, Clone)]
pub struct Yuv420Frame {
    pub width: u32,
    pub height: u32,
    pub pts: TimestampUs,
    pub data: Arc<[u8]>,
    pub y_len: usize,
    pub u_len: usize,
    pub color_space: ColorSpace,
    pub is_full_range: bool,
    pub generation: u64,
}

impl Yuv420Frame {
    /// Bounds-safe luminance (Y) plane slice.
    pub fn y_plane(&self) -> &[u8] {
        self.data.get(..self.y_len).unwrap_or(&[])
    }

    /// Bounds-safe chroma-blue (U/Cb) plane slice.
    pub fn u_plane(&self) -> &[u8] {
        let end = self.y_len.saturating_add(self.u_len);
        self.data.get(self.y_len..end).unwrap_or(&[])
    }

    /// Bounds-safe chroma-red (V/Cr) plane slice.
    pub fn v_plane(&self) -> &[u8] {
        let start = self.y_len.saturating_add(self.u_len);
        let end = start.saturating_add(self.u_len);
        self.data.get(start..end).unwrap_or(&[])
    }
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
    pub cache_hits: u64,
    pub warm_pipe_hits: u64,
    pub cold_spawns: u64,
}

/// Bounded in-memory LRU cache of decoded preview YUV420p frames keyed by quantized frame index.
/// Returning a cached frame reuses its contiguous `Arc<[u8]>` with zero pixel copies.
struct ScrubFrameCache {
    max_entries: usize,
    entries: VecDeque<(i64, Arc<Yuv420Frame>)>,
}

impl ScrubFrameCache {
    fn new(frame_bytes: usize) -> Self {
        let max_entries = (MAX_FRAME_CACHE_BYTES / frame_bytes.max(1)).clamp(16, 64);
        Self {
            max_entries,
            entries: VecDeque::with_capacity(max_entries),
        }
    }

    fn get(&mut self, frame_idx: i64) -> Option<Arc<Yuv420Frame>> {
        let pos = self.entries.iter().position(|(k, _)| *k == frame_idx)?;
        let (k, frame) = self.entries.remove(pos)?;
        self.entries.push_back((k, frame.clone()));
        Some(frame)
    }

    fn insert(&mut self, frame_idx: i64, frame: Arc<Yuv420Frame>) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == frame_idx) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back((frame_idx, frame));
    }
}

/// Keeps a single FFmpeg preview decoder pipe warm across sequential forward frame steps
/// (`→`, `→`, `→`) so stepping forward costs <1 ms instead of a ~60 ms process spawn.
struct WarmScrubPipe {
    child: Child,
    stdout: ChildStdout,
    next_frame_idx: i64,
    hw_enabled: bool,
    _guard: WorkerGuard,
}

impl WarmScrubPipe {
    async fn close(mut self) {
        drop(self.stdout);
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        drop(self._guard);
    }
}

/// Coalesced, latest-wins YUV420p video decoder handle with bounded LRU frame cache
/// and an idle-auto-reaping warm forward scrub pipe.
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
    cache_hits: Arc<AtomicU64>,
    warm_pipe_hits: Arc<AtomicU64>,
    cold_spawns: Arc<AtomicU64>,
    hw_accel: Arc<AtomicBool>,
    has_video: bool,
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
        let decode_threads: &'static str = if src_w > 1920 || src_h > 1080 {
            "4"
        } else {
            "2"
        };
        let fps = info.fps().clamp(1.0, 240.0);
        let duration = info.duration;
        let path = info.path.clone();

        let (cmd_tx, cmd_rx) = watch::channel(DecoderCommand::Idle);
        let (frame_tx, frame_rx) = watch::channel::<Option<Arc<Yuv420Frame>>>(None);
        let completed_scrub_seq = Arc::new(AtomicU64::new(0));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let peak_active_workers = Arc::new(AtomicUsize::new(0));
        let cache_hits = Arc::new(AtomicU64::new(0));
        let warm_pipe_hits = Arc::new(AtomicU64::new(0));
        let cold_spawns = Arc::new(AtomicU64::new(0));
        let hw_accel = Arc::new(AtomicBool::new(false));
        let has_video = video_stream_idx.is_some();

        if let Some(vid_idx) = video_stream_idx {
            tokio::spawn(decoder_actor_loop(
                tools,
                path,
                vid_idx,
                preview_w,
                preview_h,
                decode_threads,
                fps,
                duration,
                color_space,
                clock,
                cmd_rx,
                frame_tx,
                completed_scrub_seq.clone(),
                active_workers.clone(),
                peak_active_workers.clone(),
                cache_hits.clone(),
                warm_pipe_hits.clone(),
                cold_spawns.clone(),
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
            cache_hits,
            warm_pipe_hits,
            cold_spawns,
            hw_accel,
            has_video,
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
        self.requested_scrub_seq.fetch_max(seq, Ordering::SeqCst);
        if !self.has_video {
            // Audio-only files have no decoder actor; immediately settle so `has_pending_scrub()` never sticks.
            self.completed_scrub_seq.fetch_max(seq, Ordering::SeqCst);
            return;
        }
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
        if !self.has_video {
            return;
        }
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
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            warm_pipe_hits: self.warm_pipe_hits.load(Ordering::Relaxed),
            cold_spawns: self.cold_spawns.load(Ordering::Relaxed),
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

fn quantize_frame_idx(pts: TimestampUs, fps: f64) -> i64 {
    ((pts.0.max(0) as f64) * fps / 1_000_000.0).round() as i64
}

fn publish_cached_frame(
    frame_tx: &watch::Sender<Option<Arc<Yuv420Frame>>>,
    cached: &Arc<Yuv420Frame>,
    requested_pts: TimestampUs,
) {
    let gen_id = GLOBAL_FRAME_GEN.fetch_add(1, Ordering::Relaxed);
    let stamped = Yuv420Frame {
        generation: gen_id,
        width: cached.width,
        height: cached.height,
        pts: requested_pts,
        data: cached.data.clone(),
        y_len: cached.y_len,
        u_len: cached.u_len,
        color_space: cached.color_space,
        is_full_range: cached.is_full_range,
    };
    let _ = frame_tx.send(Some(Arc::new(stamped)));
}

#[allow(clippy::too_many_arguments)]
fn build_preview_command(
    tools: &ToolPaths,
    path: &PathBuf,
    map_spec: &str,
    seek_pts: TimestampUs,
    fps: f64,
    width: u32,
    height: u32,
    decode_threads: &str,
    try_hw: bool,
) -> tokio::process::Command {
    let mut command = configure_command(&tools.ffmpeg);
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-threads",
        decode_threads,
        "-fflags",
        "+nobuffer+fastseek",
        "-flags2",
        "+fast",
        "-probesize",
        "4194304",
        "-analyzeduration",
        "2000000",
    ]);
    if try_hw {
        command.args(["-hwaccel", "auto"]);
    }
    // Normalize preview output range to limited/TV (`out_range=tv`) so full-range `yuvj420p`
    // camera footage renders accurately without crushed shadows even when metadata omits color_range.
    let vf = format!("fps={fps:.6},scale={width}:{height}:flags=fast_bilinear:out_range=tv");
    command
        .args(["-ss", &seek_pts.format_ffmpeg_secs(), "-i"])
        .arg(path)
        .args([
            "-map", map_spec, "-an", "-sn", "-dn", "-vf", &vf, "-pix_fmt", "yuv420p", "-f",
            "rawvideo", "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

#[allow(clippy::too_many_arguments)]
async fn decoder_actor_loop(
    tools: ToolPaths,
    path: PathBuf,
    video_stream_idx: usize,
    width: u32,
    height: u32,
    decode_threads: &'static str,
    fps: f64,
    duration: TimestampUs,
    color_space: ColorSpace,
    clock: MasterClock,
    mut cmd_rx: watch::Receiver<DecoderCommand>,
    frame_tx: watch::Sender<Option<Arc<Yuv420Frame>>>,
    completed_scrub_seq: Arc<AtomicU64>,
    active_workers: Arc<AtomicUsize>,
    peak_active_workers: Arc<AtomicUsize>,
    cache_hits: Arc<AtomicU64>,
    warm_pipe_hits: Arc<AtomicU64>,
    cold_spawns: Arc<AtomicU64>,
    hw_accel: Arc<AtomicBool>,
) {
    let frame_step_us = (1_000_000.0 / fps).round() as i64;
    let y_len = (width as usize) * (height as usize);
    let uv_len = ((width / 2) as usize) * ((height / 2) as usize);
    let frame_bytes = y_len + uv_len * 2;
    let map_spec = format!("0:{video_stream_idx}");
    let mut buf = vec![0u8; frame_bytes];
    let mut frame_cache = ScrubFrameCache::new(frame_bytes);
    let mut warm_pipe: Option<WarmScrubPipe> = None;

    'actor: loop {
        let cmd = *cmd_rx.borrow_and_update();
        match cmd {
            DecoderCommand::Shutdown => {
                if let Some(pipe) = warm_pipe.take() {
                    pipe.close().await;
                }
                break 'actor;
            }
            DecoderCommand::Idle => {
                if let Some(pipe) = warm_pipe.take() {
                    pipe.close().await;
                }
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
                let target_idx = quantize_frame_idx(seek_pts, fps);

                // Fast path 1: instant ~0.05 ms LRU frame cache hit (zero FFmpeg spawn!).
                if let Some(cached) = frame_cache.get(target_idx) {
                    cache_hits.fetch_add(1, Ordering::Relaxed);
                    if !cmd_rx.has_changed().unwrap_or(true) {
                        publish_cached_frame(&frame_tx, &cached, requested_pts);
                        completed_scrub_seq.fetch_max(seq, Ordering::SeqCst);
                    }
                    if !wait_for_next_cmd_or_reap(&mut cmd_rx, &mut warm_pipe).await {
                        break 'actor;
                    }
                    continue 'actor;
                }

                let use_hw = hw_accel.load(Ordering::Relaxed);
                let mut decoded_frame: Option<Arc<Yuv420Frame>> = None;

                // Fast path 2: advance an already-warm forward scrub pipe (<1 ms per frame step!).
                let can_use_warm = warm_pipe.as_ref().is_some_and(|p| {
                    p.hw_enabled == use_hw
                        && target_idx >= p.next_frame_idx
                        && target_idx - p.next_frame_idx <= MAX_WARM_PIPE_FORWARD_FRAMES
                });

                if can_use_warm && let Some(mut pipe) = warm_pipe.take() {
                    let steps = (target_idx - pipe.next_frame_idx + 1) as usize;
                    let mut interrupted_closed: Option<bool> = None;
                    let mut pipe_ok = true;
                    for step_i in 0..steps {
                        let read_res = tokio::select! {
                            biased;
                            changed = cmd_rx.changed() => {
                                interrupted_closed = Some(changed.is_err());
                                break;
                            }
                            res = pipe.stdout.read_exact(&mut buf) => res,
                        };
                        if read_res.is_ok() {
                            let cur_idx = pipe.next_frame_idx;
                            pipe.next_frame_idx += 1;
                            // Always allocate & cache the final target frame and nearby frames;
                            // skip allocating discarded intermediate frames on large forward jumps.
                            let is_target = step_i + 1 == steps;
                            if is_target || steps <= 4 {
                                let cur_pts = TimestampUs(
                                    ((cur_idx as f64 * 1_000_000.0) / fps).round() as i64,
                                );
                                let gen_id = GLOBAL_FRAME_GEN.fetch_add(1, Ordering::Relaxed);
                                let arc_frame = Arc::new(build_yuv_frame(
                                    gen_id,
                                    width,
                                    height,
                                    cur_pts,
                                    color_space,
                                    &buf,
                                    y_len,
                                    uv_len,
                                ));
                                frame_cache.insert(cur_idx, arc_frame.clone());
                                if is_target {
                                    decoded_frame = Some(arc_frame);
                                }
                            }
                        } else {
                            pipe_ok = false;
                            break;
                        }
                    }
                    if let Some(is_closed) = interrupted_closed {
                        pipe.close().await;
                        if is_closed {
                            break 'actor;
                        }
                        continue 'actor;
                    }
                    if pipe_ok && decoded_frame.is_some() {
                        warm_pipe_hits.fetch_add(1, Ordering::Relaxed);
                        warm_pipe = Some(pipe);
                    } else {
                        pipe.close().await;
                        decoded_frame = None;
                    }
                } else if let Some(pipe) = warm_pipe.take() {
                    // Close stale warm pipe BEFORE spawning a new one (`peak_active_workers <= 1`).
                    pipe.close().await;
                }

                // Cold path: spawn a single coalesced warm FFmpeg scrub worker at `seek_pts`.
                if decoded_frame.is_none() {
                    let mut attempts = if use_hw {
                        [true, false].as_slice()
                    } else {
                        [false].as_slice()
                    };

                    while let Some((&try_hw, rest)) = attempts.split_first() {
                        attempts = rest;
                        let guard =
                            WorkerGuard::enter(active_workers.clone(), &peak_active_workers);
                        cold_spawns.fetch_add(1, Ordering::Relaxed);
                        let mut command = build_preview_command(
                            &tools,
                            &path,
                            &map_spec,
                            seek_pts,
                            fps,
                            width,
                            height,
                            decode_threads,
                            try_hw,
                        );

                        let Ok(mut child) = command.spawn() else {
                            drop(guard);
                            continue;
                        };
                        let Some(mut stdout) = child.stdout.take() else {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            drop(guard);
                            continue;
                        };

                        let read_result = tokio::select! {
                            biased;
                            changed = cmd_rx.changed() => {
                                drop(stdout);
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                drop(guard);
                                if changed.is_err() {
                                    break 'actor;
                                }
                                continue 'actor;
                            }
                            res = stdout.read_exact(&mut buf) => res,
                        };

                        if read_result.is_ok() {
                            let gen_id = GLOBAL_FRAME_GEN.fetch_add(1, Ordering::Relaxed);
                            let arc_frame = Arc::new(build_yuv_frame(
                                gen_id,
                                width,
                                height,
                                requested_pts,
                                color_space,
                                &buf,
                                y_len,
                                uv_len,
                            ));
                            frame_cache.insert(target_idx, arc_frame.clone());
                            decoded_frame = Some(arc_frame);
                            warm_pipe = Some(WarmScrubPipe {
                                child,
                                stdout,
                                next_frame_idx: target_idx + 1,
                                hw_enabled: try_hw,
                                _guard: guard,
                            });
                            break;
                        } else {
                            drop(stdout);
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            drop(guard);
                            if try_hw {
                                tracing::warn!("hardware scrub decode failed; falling back to CPU");
                            }
                        }
                    }
                }

                if !cmd_rx.has_changed().unwrap_or(true) {
                    if let Some(frame) = decoded_frame {
                        publish_cached_frame(&frame_tx, &frame, requested_pts);
                    }
                    // Publish completion strictly AFTER `frame_tx.send` so UI consumers observing
                    // `!has_pending_scrub()` are guaranteed to read the new frame.
                    completed_scrub_seq.fetch_max(seq, Ordering::SeqCst);
                }

                if !wait_for_next_cmd_or_reap(&mut cmd_rx, &mut warm_pipe).await {
                    break 'actor;
                }
            }
            DecoderCommand::Play { from, epoch, .. } => {
                // Close any idle warm scrub pipe first so `peak_active_workers <= 1` holds strictly.
                if let Some(pipe) = warm_pipe.take() {
                    pipe.close().await;
                }

                let start_pts = from.clamp(TimestampUs::ZERO, duration);
                let use_hw = hw_accel.load(Ordering::Relaxed);
                let mut attempts = if use_hw {
                    [true, false].as_slice()
                } else {
                    [false].as_slice()
                };
                let mut signaled_ready = false;

                while let Some((&try_hw, rest)) = attempts.split_first() {
                    attempts = rest;
                    let guard = WorkerGuard::enter(active_workers.clone(), &peak_active_workers);
                    let mut command = build_preview_command(
                        &tools,
                        &path,
                        &map_spec,
                        start_pts,
                        fps,
                        width,
                        height,
                        decode_threads,
                        try_hw,
                    );

                    let Ok(mut child) = command.spawn() else {
                        drop(guard);
                        if try_hw {
                            tracing::warn!(
                                "failed to spawn hardware playback decoder; falling back to CPU"
                            );
                            continue;
                        }
                        break;
                    };
                    let Some(mut stdout) = child.stdout.take() else {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        drop(guard);
                        continue;
                    };

                    let mut frame_index: i64 = 0;
                    let mut retry_on_cpu = false;

                    loop {
                        let read_result = tokio::select! {
                            biased;
                            changed = cmd_rx.changed() => {
                                drop(stdout);
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                drop(guard);
                                if changed.is_err() {
                                    return;
                                }
                                continue 'actor;
                            }
                            res = stdout.read_exact(&mut buf) => res
                        };

                        if let Err(err) = read_result {
                            drop(stdout);
                            if err.kind() != std::io::ErrorKind::UnexpectedEof {
                                let _ = child.kill().await;
                            }
                            let _ = child.wait().await;
                            // If GPU decode failed before delivering Frame 0, fall back to CPU automatically!
                            if try_hw && frame_index == 0 {
                                tracing::warn!(
                                    "hardware playback decode failed on frame 0; falling back to CPU"
                                );
                                retry_on_cpu = true;
                            }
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
                                        drop(stdout);
                                        let _ = child.kill().await;
                                        let _ = child.wait().await;
                                        drop(guard);
                                        if changed.is_err() {
                                            return;
                                        }
                                        continue 'actor;
                                    }
                                    ok = clock.wait_until_started(epoch, Duration::from_millis(800)) => ok,
                                };
                                if !started {
                                    drop(stdout);
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                    drop(guard);
                                    continue 'actor;
                                }
                            }
                        }

                        let current_frame_idx = frame_index;
                        let offset_us =
                            ((current_frame_idx as f64 * 1_000_000.0) / fps).round() as i64;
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
                                let wait_dur =
                                    Duration::from_micros(wall_wait_us.clamp(500, 100_000));
                                tokio::select! {
                                    biased;
                                    changed = cmd_rx.changed() => {
                                        drop(stdout);
                                        let _ = child.kill().await;
                                        let _ = child.wait().await;
                                        drop(guard);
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
                            let drop_threshold =
                                -((frame_step_us as f64 * 3.0 * rate).round() as i64);
                            if frame_pts.0.saturating_sub(clock_pts.0) < drop_threshold {
                                // Drop genuinely late frame to catch up smoothly with audio clock.
                                continue;
                            }
                        }

                        let gen_id = GLOBAL_FRAME_GEN.fetch_add(1, Ordering::Relaxed);
                        let arc_frame = Arc::new(build_yuv_frame(
                            gen_id,
                            width,
                            height,
                            frame_pts,
                            color_space,
                            &buf,
                            y_len,
                            uv_len,
                        ));
                        // Throttle playback cache writes (every 2nd frame + Frame 0) to reduce cache churn
                        // while keeping pausing & backward stepping snappy.
                        if current_frame_idx % 2 == 0 {
                            frame_cache
                                .insert(quantize_frame_idx(frame_pts, fps), arc_frame.clone());
                        }
                        let _ = frame_tx.send(Some(arc_frame));
                    }

                    // Release WorkerGuard strictly BEFORE sleeping at post-EOF `cmd_rx.changed()`
                    // so `stats().active_workers` drops cleanly to 0 at EOF.
                    drop(guard);
                    if !retry_on_cpu {
                        break;
                    }
                }

                if !signaled_ready {
                    clock.mark_video_ready(epoch);
                }

                // Wait for next command after EOF unless another command interrupted playback.
                if !cmd_rx.has_changed().unwrap_or(false) && cmd_rx.changed().await.is_err() {
                    break 'actor;
                }
            }
        }
    }
}

/// Waits for the next decoder command, auto-reaping an idle warm scrub pipe after
/// `WARM_PIPE_IDLE_TIMEOUT` so paused sessions hold 0 FFmpeg processes and 0.0% idle CPU.
/// Returns `false` if the command channel closed (shutdown).
async fn wait_for_next_cmd_or_reap(
    cmd_rx: &mut watch::Receiver<DecoderCommand>,
    warm_pipe: &mut Option<WarmScrubPipe>,
) -> bool {
    if cmd_rx.has_changed().unwrap_or(false) {
        return true;
    }
    if warm_pipe.is_some() {
        match tokio::time::timeout(WARM_PIPE_IDLE_TIMEOUT, cmd_rx.changed()).await {
            Ok(Ok(())) => return true,
            Ok(Err(_)) => {
                if let Some(pipe) = warm_pipe.take() {
                    pipe.close().await;
                }
                return false;
            }
            Err(_) => {
                // Idle timeout expired: close warm pipe cleanly and sleep with 0% CPU.
                if let Some(pipe) = warm_pipe.take() {
                    pipe.close().await;
                }
            }
        }
    }
    cmd_rx.changed().await.is_ok()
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
    let total = y_len + uv_len * 2;
    let data: Arc<[u8]> = Arc::from(&buf[..total]);
    Yuv420Frame {
        width,
        height,
        pts,
        data,
        y_len,
        u_len: uv_len,
        color_space,
        is_full_range: false,
        generation,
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
