use crate::discovery::{ToolPaths, configure_command};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use media_core::TimestampUs;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

/// Thread-safe monotonic playback clock shared by audio playback, video pacing, and the UI playhead.
/// Uses a single mutex-protected state so `seek`, `play_from`, `pause`, and `current_pts` never
/// observe torn multi-field transitions.
#[derive(Debug, Clone)]
pub struct MasterClock {
    state: Arc<Mutex<ClockState>>,
}

#[derive(Debug, Clone, Copy)]
struct ClockState {
    base_pts_us: i64,
    playing: bool,
    started_at: Option<Instant>,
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
            })),
        }
    }

    pub fn seek(&self, pts: TimestampUs) {
        if let Ok(mut guard) = self.state.lock() {
            guard.base_pts_us = pts.0.max(0);
            if guard.playing {
                guard.started_at = Some(Instant::now());
            }
        }
    }

    pub fn play_from(&self, pts: TimestampUs) {
        if let Ok(mut guard) = self.state.lock() {
            guard.base_pts_us = pts.0.max(0);
            guard.started_at = Some(Instant::now());
            guard.playing = true;
        }
    }

    pub fn pause(&self) -> TimestampUs {
        if let Ok(mut guard) = self.state.lock() {
            let now_pts = Self::compute_pts(&guard);
            guard.playing = false;
            guard.base_pts_us = now_pts.0;
            guard.started_at = None;
            now_pts
        } else {
            TimestampUs::ZERO
        }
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
            .map(|t| t.elapsed().as_micros().min(i64::MAX as u128) as i64)
            .unwrap_or(0);
        TimestampUs(st.base_pts_us.saturating_add(elapsed_us))
    }
}

/// Real-time `cpal` audio playback backed by an async FFmpeg PCM feeder pipe.
/// Gracefully degrades to silent wall-clock playback if no audio output device is available.
pub struct AudioPlayer {
    clock: MasterClock,
    buffer: Arc<Mutex<VecDeque<f32>>>,
    playback_gen: Arc<AtomicU64>,
    volume_bits: Arc<AtomicU32>,
    sample_rate: u32,
    feed_channels: u16,
    stream: Option<cpal::Stream>,
    cancel_tx: Option<watch::Sender<bool>>,
}

impl AudioPlayer {
    pub fn new(clock: MasterClock) -> Self {
        let buffer: Arc<Mutex<VecDeque<f32>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(65_536)));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let (stream, sample_rate, feed_channels) =
            init_cpal_output(buffer.clone(), volume_bits.clone());

        Self {
            clock,
            buffer,
            playback_gen: Arc::new(AtomicU64::new(1)),
            volume_bits,
            sample_rate,
            feed_channels,
            stream,
            cancel_tx: None,
        }
    }

    pub fn clock(&self) -> &MasterClock {
        &self.clock
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
    }

    pub fn play_from(
        &mut self,
        tools: ToolPaths,
        path: PathBuf,
        audio_stream_idx: Option<usize>,
        from: TimestampUs,
    ) {
        self.stop_feeder();
        let my_gen = self.playback_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.clear_buffer();
        self.clock.play_from(from);

        let Some(stream_idx) = audio_stream_idx else {
            return;
        };
        if let Some(ref s) = self.stream {
            let _ = s.play();
        } else {
            return;
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.cancel_tx = Some(cancel_tx);

        let buffer = self.buffer.clone();
        let playback_gen = self.playback_gen.clone();
        let sample_rate = self.sample_rate;
        let channels = self.feed_channels;
        // Cap ring buffer to ~0.75 seconds of audio to prevent unbounded RAM usage.
        let max_samples = (sample_rate as usize) * (channels as usize) * 3 / 4;

        tokio::spawn(async move {
            let mut cmd = configure_command(&tools.ffmpeg);
            cmd.args([
                "-hide_banner",
                "-loglevel",
                "error",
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
                "-f",
                "f32le",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

            let Ok(mut child) = cmd.spawn() else {
                tracing::warn!("failed to spawn ffmpeg audio feeder");
                return;
            };
            let Some(mut stdout) = child.stdout.take() else {
                let _ = child.kill().await;
                let _ = child.wait().await;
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
                                }
                            }
                        }
                    }
                }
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
) -> Option<cpal::Stream> {
    let out_channels = (config.channels as usize).max(1);
    let err_fn = |err| tracing::warn!("cpal output stream error: {err}");

    match sample_format {
        cpal::SampleFormat::F32 => device
            .build_output_stream(
                config,
                move |data: &mut [f32], _| {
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
) -> (Option<cpal::Stream>, u32, u16) {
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
        )
    });

    // Keep stream paused until playback starts to avoid burning idle audio callbacks.
    if let Some(ref s) = stream {
        let _ = s.pause();
    }
    (stream, sample_rate, feed_channels)
}
