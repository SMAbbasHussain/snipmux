use crate::discovery::{ToolPaths, configure_command};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use media_core::TimestampUs;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{Notify, watch};

/// Thread-safe monotonic playback clock shared by audio playback, video pacing, and the UI playhead.
/// Uses a single mutex-protected state so `seek`, `arm_playback`, `play_from`, `pause`, and
/// `current_pts` never observe torn multi-field transitions, and holds playback at `from` until
/// both video frame 0 and initial audio PCM are decoded so startup never drops leading frames.
#[derive(Debug, Clone)]
pub struct MasterClock {
    state: Arc<Mutex<ClockState>>,
    is_running: Arc<AtomicBool>,
    ready_notify: Arc<Notify>,
}

#[derive(Debug, Clone, Copy)]
struct ClockState {
    base_pts_us: i64,
    playing: bool,
    started_at: Option<Instant>,
    playback_epoch: u64,
    waiting_video: bool,
    waiting_audio: bool,
    rate: f64,
}

impl Default for MasterClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MasterClock {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ClockState {
                base_pts_us: 0,
                playing: false,
                started_at: None,
                playback_epoch: 0,
                waiting_video: false,
                waiting_audio: false,
                rate: 1.0,
            })),
            is_running: Arc::new(AtomicBool::new(false)),
            ready_notify: Arc::new(Notify::new()),
        }
    }

    pub fn running_flag(&self) -> Arc<AtomicBool> {
        self.is_running.clone()
    }

    pub fn rate(&self) -> f64 {
        self.state.lock().map(|g| g.rate).unwrap_or(1.0)
    }

    pub fn set_rate(&self, rate: f64) {
        let clamped = rate.clamp(0.25, 4.0);
        if let Ok(mut guard) = self.state.lock() {
            let now_pts = Self::compute_pts(&guard);
            guard.base_pts_us = now_pts.0;
            if guard.playing {
                guard.started_at = Some(Instant::now());
            }
            guard.rate = clamped;
        }
    }

    pub fn seek(&self, pts: TimestampUs) {
        if let Ok(mut guard) = self.state.lock() {
            guard.playback_epoch = guard.playback_epoch.saturating_add(1);
            guard.base_pts_us = pts.0.max(0);
            guard.waiting_video = false;
            guard.waiting_audio = false;
            if guard.playing {
                guard.started_at = Some(Instant::now());
            } else {
                self.is_running.store(false, Ordering::Release);
            }
        }
        self.ready_notify.notify_waiters();
    }

    /// Arms a synchronized playback start at `pts`. The clock holds at `pts` (does not advance)
    /// until every awaited media side signals readiness via `mark_video_ready` / `mark_audio_ready`.
    pub fn arm_playback(&self, pts: TimestampUs, wait_video: bool, wait_audio: bool) -> u64 {
        let epoch = if let Ok(mut guard) = self.state.lock() {
            guard.playback_epoch = guard.playback_epoch.saturating_add(1);
            guard.base_pts_us = pts.0.max(0);
            if !wait_video && !wait_audio {
                guard.waiting_video = false;
                guard.waiting_audio = false;
                guard.playing = true;
                guard.started_at = Some(Instant::now());
                self.is_running.store(true, Ordering::Release);
            } else {
                guard.waiting_video = wait_video;
                guard.waiting_audio = wait_audio;
                guard.playing = false;
                guard.started_at = None;
                self.is_running.store(false, Ordering::Release);
            }
            guard.playback_epoch
        } else {
            0
        };
        self.ready_notify.notify_waiters();
        epoch
    }

    pub fn mark_video_ready(&self, epoch: u64) {
        let mut released = false;
        if let Ok(mut guard) = self.state.lock()
            && guard.playback_epoch == epoch
        {
            guard.waiting_video = false;
            if !guard.waiting_audio && !guard.playing {
                guard.playing = true;
                guard.started_at = Some(Instant::now());
                self.is_running.store(true, Ordering::Release);
                released = true;
            }
        }
        if released {
            self.ready_notify.notify_waiters();
        }
    }

    pub fn mark_audio_ready(&self, epoch: u64) {
        let mut released = false;
        if let Ok(mut guard) = self.state.lock()
            && guard.playback_epoch == epoch
        {
            guard.waiting_audio = false;
            if !guard.waiting_video && !guard.playing {
                guard.playing = true;
                guard.started_at = Some(Instant::now());
                self.is_running.store(true, Ordering::Release);
                released = true;
            }
        }
        if released {
            self.ready_notify.notify_waiters();
        }
    }

    /// Waits until armed playback `epoch` begins, returning `false` if superseded/paused.
    /// Forces playback start after `timeout` so a stalled peer stream can never deadlock.
    pub async fn wait_until_started(&self, epoch: u64, timeout: Duration) -> bool {
        if epoch == 0 {
            return true;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.ready_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let Ok(guard) = self.state.lock() else {
                    return false;
                };
                if guard.playback_epoch != epoch {
                    return false;
                }
                if guard.playing {
                    return true;
                }
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                let mut released = false;
                let mut should_continue = false;
                if let Ok(mut guard) = self.state.lock()
                    && guard.playback_epoch == epoch
                {
                    if !guard.playing {
                        guard.waiting_video = false;
                        guard.waiting_audio = false;
                        guard.playing = true;
                        guard.started_at = Some(Instant::now());
                        self.is_running.store(true, Ordering::Release);
                        released = true;
                    }
                    should_continue = true;
                }
                if released {
                    self.ready_notify.notify_waiters();
                }
                return should_continue;
            };
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(remaining) => {}
            }
        }
    }

    pub fn play_from(&self, pts: TimestampUs) {
        if let Ok(mut guard) = self.state.lock() {
            guard.playback_epoch = guard.playback_epoch.saturating_add(1);
            guard.base_pts_us = pts.0.max(0);
            guard.started_at = Some(Instant::now());
            guard.waiting_video = false;
            guard.waiting_audio = false;
            guard.playing = true;
            self.is_running.store(true, Ordering::Release);
        }
        self.ready_notify.notify_waiters();
    }

    pub fn pause(&self) -> TimestampUs {
        let now_pts = if let Ok(mut guard) = self.state.lock() {
            let now_pts = Self::compute_pts(&guard);
            guard.playback_epoch = guard.playback_epoch.saturating_add(1);
            guard.playing = false;
            guard.waiting_video = false;
            guard.waiting_audio = false;
            guard.base_pts_us = now_pts.0;
            guard.started_at = None;
            self.is_running.store(false, Ordering::Release);
            now_pts
        } else {
            TimestampUs::ZERO
        };
        self.ready_notify.notify_waiters();
        now_pts
    }

    pub fn is_playing(&self) -> bool {
        self.state.lock().map(|g| g.playing).unwrap_or(false)
    }

    pub fn current_pts(&self) -> TimestampUs {
        self.state
            .lock()
            .map(|g| Self::compute_pts(&g))
            .unwrap_or(TimestampUs::ZERO)
    }

    fn compute_pts(st: &ClockState) -> TimestampUs {
        if !st.playing {
            return TimestampUs(st.base_pts_us);
        }
        let elapsed_us = st
            .started_at
            .map(|t| {
                let scaled = (t.elapsed().as_secs_f64() * 1_000_000.0 * st.rate).round();
                scaled.clamp(0.0, i64::MAX as f64) as i64
            })
            .unwrap_or(0);
        TimestampUs(st.base_pts_us.saturating_add(elapsed_us))
    }
}

/// Builds a valid FFmpeg `atempo` filter chain for any rate in `[0.25, 4.0]`.
/// Returns `None` at `1.0x` so normal playback runs with zero extra filter overhead.
pub fn build_atempo_filter(rate: f64) -> Option<String> {
    let mut r = rate.clamp(0.25, 4.0);
    if (r - 1.0).abs() < 0.005 {
        return None;
    }
    let mut stages = Vec::new();
    while r > 2.0 + 1e-6 {
        stages.push("atempo=2.0".to_string());
        r /= 2.0;
    }
    while r < 0.5 - 1e-6 {
        stages.push("atempo=0.5".to_string());
        r /= 0.5;
    }
    stages.push(format!("atempo={r:.3}"));
    Some(stages.join(","))
}

/// Real-time `cpal` audio playback backed by an async FFmpeg PCM feeder pipe.
/// Gracefully degrades to silent wall-clock playback if no audio output device is available.
pub struct AudioPlayer {
    clock: MasterClock,
    buffer: Arc<Mutex<VecDeque<f32>>>,
    playback_gen: Arc<AtomicU64>,
    volume_bits: Arc<AtomicU32>,
    gain: f32,
    muted: bool,
    sample_rate: u32,
    feed_channels: u16,
    stream: Option<cpal::Stream>,
    cancel_tx: Option<watch::Sender<bool>>,
}

static CPAL_INIT_LOCK: Mutex<()> = Mutex::new(());

impl AudioPlayer {
    pub fn new(clock: MasterClock) -> Self {
        let buffer: Arc<Mutex<VecDeque<f32>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(65_536)));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let (stream, sample_rate, feed_channels) =
            init_cpal_output(buffer.clone(), volume_bits.clone(), clock.running_flag());

        Self {
            clock,
            buffer,
            playback_gen: Arc::new(AtomicU64::new(1)),
            volume_bits,
            gain: 1.0,
            muted: false,
            sample_rate,
            feed_channels,
            stream,
            cancel_tx: None,
        }
    }

    /// Creates a wall-clock-only player without opening a host audio output device.
    /// Useful for headless unit tests so parallel test threads never race OS audio COM init.
    pub fn new_silent(clock: MasterClock) -> Self {
        Self {
            clock,
            buffer: Arc::new(Mutex::new(VecDeque::new())),
            playback_gen: Arc::new(AtomicU64::new(1)),
            volume_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            gain: 1.0,
            muted: false,
            sample_rate: 48_000,
            feed_channels: 2,
            stream: None,
            cancel_tx: None,
        }
    }

    pub fn clock(&self) -> &MasterClock {
        &self.clock
    }

    pub fn has_output_stream(&self) -> bool {
        self.stream.is_some()
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.gain = volume.clamp(0.0, 1.5);
        self.sync_effective_gain();
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.sync_effective_gain();
    }

    fn sync_effective_gain(&self) {
        let eff = if self.muted { 0.0 } else { self.gain };
        self.volume_bits.store(eff.to_bits(), Ordering::Relaxed);
    }

    pub fn play_from(
        &mut self,
        tools: ToolPaths,
        path: PathBuf,
        audio_stream_idx: Option<usize>,
        from: TimestampUs,
    ) {
        let epoch = self.clock.arm_playback(
            from,
            false,
            audio_stream_idx.is_some() && self.stream.is_some(),
        );
        self.play_from_epoch(tools, path, audio_stream_idx, from, epoch);
    }

    pub fn play_from_epoch(
        &mut self,
        tools: ToolPaths,
        path: PathBuf,
        audio_stream_idx: Option<usize>,
        from: TimestampUs,
        epoch: u64,
    ) {
        self.stop_feeder();
        let my_gen = self.playback_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.clear_buffer();

        let Some(stream_idx) = audio_stream_idx else {
            self.clock.mark_audio_ready(epoch);
            return;
        };
        if let Some(ref s) = self.stream {
            // Stream callback stays silent & preserves prerolled PCM until `MasterClock` releases.
            let _ = s.play();
        } else {
            self.clock.mark_audio_ready(epoch);
            return;
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.cancel_tx = Some(cancel_tx);

        let buffer = self.buffer.clone();
        let playback_gen = self.playback_gen.clone();
        let clock = self.clock.clone();
        let sample_rate = self.sample_rate;
        let channels = self.feed_channels;
        let atempo_filter = build_atempo_filter(self.clock.rate());
        // Cap ring buffer to ~0.75 seconds of audio to prevent unbounded RAM usage.
        let max_samples = (sample_rate as usize) * (channels as usize) * 3 / 4;

        tokio::spawn(async move {
            let mut signaled_ready = false;
            let mut cmd = configure_command(&tools.ffmpeg);
            cmd.args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-probesize",
                "524288",
                "-analyzeduration",
                "500000",
                "-ss",
                &from.format_ffmpeg_secs(),
                "-i",
            ])
            .arg(&path)
            .args([
                "-map",
                &format!("0:{stream_idx}"),
                "-vn",
                "-sn",
                "-dn",
                "-ac",
                &channels.to_string(),
                "-ar",
                &sample_rate.to_string(),
            ]);
            if let Some(ref af) = atempo_filter {
                cmd.args(["-af", af]);
            }
            cmd.args(["-f", "f32le", "pipe:1"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null());

            let Ok(mut child) = cmd.spawn() else {
                tracing::warn!("failed to spawn ffmpeg audio feeder");
                clock.mark_audio_ready(epoch);
                return;
            };
            let Some(mut stdout) = child.stdout.take() else {
                let _ = child.kill().await;
                let _ = child.wait().await;
                clock.mark_audio_ready(epoch);
                return;
            };

            let mut raw = vec![0u8; 16_384];
            let mut combined = Vec::<u8>::with_capacity(16_388);
            let mut leftover = Vec::<u8>::with_capacity(4);
            let mut samples = Vec::<f32>::with_capacity(4_096);

            'feed: loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            let _ = child.kill().await;
                            break 'feed;
                        }
                    }
                    read_res = stdout.read(&mut raw) => {
                        match read_res {
                            Ok(0) | Err(_) => break 'feed,
                            Ok(n) => {
                                combined.clear();
                                combined.extend_from_slice(&leftover);
                                combined.extend_from_slice(&raw[..n]);
                                leftover.clear();

                                let usable = (combined.len() / 4) * 4;
                                if usable < combined.len() {
                                    leftover.extend_from_slice(&combined[usable..]);
                                }

                                samples.clear();
                                for c in combined[..usable].chunks_exact(4) {
                                    samples.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                                }

                                // Backpressure if audio buffer is full; wake immediately on cancel.
                                loop {
                                    if *cancel_rx.borrow()
                                        || playback_gen.load(Ordering::SeqCst) != my_gen
                                    {
                                        let _ = child.kill().await;
                                        break 'feed;
                                    }
                                    let current_len = buffer.lock().map(|b| b.len()).unwrap_or(0);
                                    if current_len + samples.len() <= max_samples {
                                        break;
                                    }
                                    tokio::select! {
                                        biased;
                                        changed = cancel_rx.changed() => {
                                            if changed.is_err() || *cancel_rx.borrow() {
                                                let _ = child.kill().await;
                                                break 'feed;
                                            }
                                        }
                                        _ = tokio::time::sleep(Duration::from_millis(12)) => {}
                                    }
                                }

                                if let Ok(mut guard) = buffer.lock()
                                    && playback_gen.load(Ordering::SeqCst) == my_gen
                                {
                                    guard.extend(samples.iter().copied());
                                    if !signaled_ready && !samples.is_empty() {
                                        signaled_ready = true;
                                        drop(guard);
                                        clock.mark_audio_ready(epoch);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !signaled_ready {
                clock.mark_audio_ready(epoch);
            }
            let _ = child.wait().await;
        });
    }

    pub fn pause(&mut self) -> TimestampUs {
        self.playback_gen.fetch_add(1, Ordering::SeqCst);
        self.stop_feeder();
        self.clear_buffer();
        if let Some(ref s) = self.stream {
            let _ = s.pause();
        }
        self.clock.pause()
    }

    fn stop_feeder(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(true);
        }
    }

    fn clear_buffer(&self) {
        if let Ok(mut guard) = self.buffer.lock() {
            guard.clear();
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.playback_gen.fetch_add(1, Ordering::SeqCst);
        self.stop_feeder();
        self.clear_buffer();
        if let Some(ref s) = self.stream {
            let _ = s.pause();
        }
    }
}

fn pop_frame_sample(guard: &mut VecDeque<f32>, feed_channels: usize, ch: usize) -> f32 {
    if ch < feed_channels {
        guard.pop_front().unwrap_or(0.0)
    } else {
        0.0
    }
}

fn build_stream_for_config(
    device: &cpal::Device,
    sample_format: cpal::SampleFormat,
    config: &cpal::StreamConfig,
    feed_channels: usize,
    buffer: Arc<Mutex<VecDeque<f32>>>,
    volume_bits: Arc<AtomicU32>,
    clock_running: Arc<AtomicBool>,
) -> Option<cpal::Stream> {
    let out_channels = (config.channels as usize).max(1);
    let err_fn = |err| tracing::warn!("cpal output stream error: {err}");

    match sample_format {
        cpal::SampleFormat::F32 => device
            .build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    if !clock_running.load(Ordering::Acquire) {
                        data.fill(0.0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    if let Ok(mut guard) = buffer.try_lock() {
                        for frame in data.chunks_mut(out_channels) {
                            for (ch, out) in frame.iter_mut().enumerate() {
                                let s = pop_frame_sample(&mut guard, feed_channels, ch);
                                *out = (s * vol).clamp(-1.0, 1.0);
                            }
                        }
                    } else {
                        data.fill(0.0);
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        cpal::SampleFormat::I16 => device
            .build_output_stream(
                config,
                move |data: &mut [i16], _| {
                    if !clock_running.load(Ordering::Acquire) {
                        data.fill(0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    if let Ok(mut guard) = buffer.try_lock() {
                        for frame in data.chunks_mut(out_channels) {
                            for (ch, out) in frame.iter_mut().enumerate() {
                                let s = (pop_frame_sample(&mut guard, feed_channels, ch) * vol)
                                    .clamp(-1.0, 1.0);
                                *out = (s * i16::MAX as f32) as i16;
                            }
                        }
                    } else {
                        data.fill(0);
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        cpal::SampleFormat::I32 => device
            .build_output_stream(
                config,
                move |data: &mut [i32], _| {
                    if !clock_running.load(Ordering::Acquire) {
                        data.fill(0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    if let Ok(mut guard) = buffer.try_lock() {
                        for frame in data.chunks_mut(out_channels) {
                            for (ch, out) in frame.iter_mut().enumerate() {
                                let s = (pop_frame_sample(&mut guard, feed_channels, ch) * vol)
                                    .clamp(-1.0, 1.0);
                                *out = (s as f64 * i32::MAX as f64) as i32;
                            }
                        }
                    } else {
                        data.fill(0);
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        cpal::SampleFormat::U16 => device
            .build_output_stream(
                config,
                move |data: &mut [u16], _| {
                    if !clock_running.load(Ordering::Acquire) {
                        data.fill(u16::MAX / 2);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    if let Ok(mut guard) = buffer.try_lock() {
                        for frame in data.chunks_mut(out_channels) {
                            for (ch, out) in frame.iter_mut().enumerate() {
                                let s = (pop_frame_sample(&mut guard, feed_channels, ch) * vol)
                                    .clamp(-1.0, 1.0);
                                *out = ((s * 0.5 + 0.5) * u16::MAX as f32) as u16;
                            }
                        }
                    } else {
                        data.fill(u16::MAX / 2);
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        cpal::SampleFormat::F64 => device
            .build_output_stream(
                config,
                move |data: &mut [f64], _| {
                    if !clock_running.load(Ordering::Acquire) {
                        data.fill(0.0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed)) as f64;
                    if let Ok(mut guard) = buffer.try_lock() {
                        for frame in data.chunks_mut(out_channels) {
                            for (ch, out) in frame.iter_mut().enumerate() {
                                let s = pop_frame_sample(&mut guard, feed_channels, ch) as f64;
                                *out = (s * vol).clamp(-1.0, 1.0);
                            }
                        }
                    } else {
                        data.fill(0.0);
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        _ => None,
    }
}

fn init_cpal_output(
    buffer: Arc<Mutex<VecDeque<f32>>>,
    volume_bits: Arc<AtomicU32>,
    clock_running: Arc<AtomicBool>,
) -> (Option<cpal::Stream>, u32, u16) {
    let _init_guard = CPAL_INIT_LOCK.lock().ok();
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        return (None, 48_000, 2);
    };
    let Ok(default_cfg) = device.default_output_config() else {
        return (None, 48_000, 2);
    };

    let sample_rate = default_cfg.sample_rate().0;
    let feed_channels = default_cfg.channels().clamp(1, 2);
    let stereo_cfg = cpal::StreamConfig {
        channels: feed_channels,
        sample_rate: cpal::SampleRate(sample_rate),
        buffer_size: cpal::BufferSize::Default,
    };

    // Prefer stereo config; fall back to native device channel layout (e.g. 5.1/7.1 WASAPI headsets).
    let stream = build_stream_for_config(
        &device,
        default_cfg.sample_format(),
        &stereo_cfg,
        feed_channels as usize,
        buffer.clone(),
        volume_bits.clone(),
        clock_running.clone(),
    )
    .or_else(|| {
        let native_cfg = default_cfg.config();
        build_stream_for_config(
            &device,
            default_cfg.sample_format(),
            &native_cfg,
            feed_channels as usize,
            buffer,
            volume_bits,
            clock_running,
        )
    });

    // Keep stream paused until playback starts to avoid burning idle audio callbacks.
    if let Some(ref s) = stream {
        let _ = s.pause();
    }
    (stream, sample_rate, feed_channels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_master_clock_prerolled_sync_gate_holds_until_both_ready() {
        let clock = MasterClock::new();
        let start = TimestampUs::from_millis(5_000);
        let epoch = clock.arm_playback(start, true, true);

        // Clock must hold at exact `start` while awaiting FFmpeg preroll.
        assert!(!clock.is_playing());
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(clock.current_pts(), start);

        // Audio ready alone does not start clock until video frame 0 is also ready.
        clock.mark_audio_ready(epoch);
        assert!(!clock.is_playing());
        assert_eq!(clock.current_pts(), start);

        // Once video is also ready, clock releases immediately at `start`!
        clock.mark_video_ready(epoch);
        assert!(clock.is_playing());
        assert!(
            clock
                .wait_until_started(epoch, Duration::from_millis(50))
                .await
        );
        assert!(clock.current_pts() >= start);
    }

    #[tokio::test]
    async fn test_master_clock_playback_rate_scaling_and_continuity() {
        let clock = MasterClock::new();
        clock.set_rate(2.0);
        clock.play_from(TimestampUs::from_millis(1_000));
        tokio::time::sleep(Duration::from_millis(80)).await;
        let after_2x = clock.current_pts();
        assert!(
            after_2x.0 >= 1_120_000,
            "2.0x playback over 80ms should advance >=120ms, got {} us",
            after_2x.0 - 1_000_000
        );

        // Switching to 0.5x mid-playback must remain monotonic (never jump backwards!).
        clock.set_rate(0.5);
        let immediately_after_switch = clock.current_pts();
        assert!(immediately_after_switch >= after_2x);
        tokio::time::sleep(Duration::from_millis(80)).await;
        let after_half = clock.current_pts();
        assert!(after_half > immediately_after_switch);
        assert!(
            after_half.0 - immediately_after_switch.0 < 110_000,
            "0.5x playback over 80ms should advance slowly, got {} us",
            after_half.0 - immediately_after_switch.0
        );
    }

    #[test]
    fn test_build_atempo_filter_chains_valid_ranges() {
        assert_eq!(build_atempo_filter(1.0), None);
        assert_eq!(build_atempo_filter(0.5).as_deref(), Some("atempo=0.500"));
        assert_eq!(build_atempo_filter(1.5).as_deref(), Some("atempo=1.500"));
        assert_eq!(build_atempo_filter(2.0).as_deref(), Some("atempo=2.000"));
        assert_eq!(
            build_atempo_filter(0.25).as_deref(),
            Some("atempo=0.5,atempo=0.500")
        );
        assert_eq!(
            build_atempo_filter(4.0).as_deref(),
            Some("atempo=2.0,atempo=2.000")
        );
    }
}
