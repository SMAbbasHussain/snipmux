use crate::discovery::{ToolPaths, configure_command};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use media_core::TimestampUs;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

/// Thread-safe monotonic playback clock shared by audio playback, video pacing, and the UI playhead.
#[derive(Debug, Clone)]
pub struct MasterClock {
    inner: Arc<ClockInner>,
}

#[derive(Debug)]
struct ClockInner {
    base_pts_us: AtomicI64,
    playing: AtomicBool,
    started_at: Mutex<Option<Instant>>,
}

impl Default for MasterClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MasterClock {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ClockInner {
                base_pts_us: AtomicI64::new(0),
                playing: AtomicBool::new(false),
                started_at: Mutex::new(None),
            }),
        }
    }

    pub fn seek(&self, pts: TimestampUs) {
        self.inner.base_pts_us.store(pts.0.max(0), Ordering::SeqCst);
        if self.inner.playing.load(Ordering::SeqCst)
            && let Ok(mut guard) = self.inner.started_at.lock()
        {
            *guard = Some(Instant::now());
        }
    }

    pub fn play_from(&self, pts: TimestampUs) {
        self.inner.base_pts_us.store(pts.0.max(0), Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.started_at.lock() {
            *guard = Some(Instant::now());
        }
        self.inner.playing.store(true, Ordering::SeqCst);
    }

    pub fn pause(&self) -> TimestampUs {
        let now_pts = self.current_pts();
        self.inner.playing.store(false, Ordering::SeqCst);
        self.inner.base_pts_us.store(now_pts.0, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.started_at.lock() {
            *guard = None;
        }
        now_pts
    }

    pub fn is_playing(&self) -> bool {
        self.inner.playing.load(Ordering::SeqCst)
    }

    pub fn current_pts(&self) -> TimestampUs {
        let base = self.inner.base_pts_us.load(Ordering::SeqCst);
        if !self.inner.playing.load(Ordering::SeqCst) {
            return TimestampUs(base);
        }
        let elapsed_us = self
            .inner
            .started_at
            .lock()
            .ok()
            .and_then(|g| g.map(|t| t.elapsed().as_micros() as i64))
            .unwrap_or(0);
        TimestampUs(base.saturating_add(elapsed_us))
    }
}

/// Real-time `cpal` audio playback backed by an async FFmpeg PCM feeder pipe.
/// Gracefully degrades to silent wall-clock playback if no audio output device is available.
pub struct AudioPlayer {
    clock: MasterClock,
    buffer: Arc<Mutex<VecDeque<f32>>>,
    volume_bits: Arc<AtomicU32>,
    sample_rate: u32,
    channels: u16,
    _stream: Option<cpal::Stream>,
    cancel_tx: Option<watch::Sender<bool>>,
}

impl AudioPlayer {
    pub fn new(clock: MasterClock) -> Self {
        let buffer: Arc<Mutex<VecDeque<f32>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(65_536)));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let (stream, sample_rate, channels) = init_cpal_output(buffer.clone(), volume_bits.clone());

        Self {
            clock,
            buffer,
            volume_bits,
            sample_rate,
            channels,
            _stream: stream,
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
        self.clear_buffer();
        self.clock.play_from(from);

        let Some(stream_idx) = audio_stream_idx else {
            return;
        };
        if self._stream.is_none() {
            return;
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.cancel_tx = Some(cancel_tx);

        let buffer = self.buffer.clone();
        let sample_rate = self.sample_rate;
        let channels = self.channels;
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
                return;
            };

            let mut raw = vec![0u8; 16_384];
            let mut leftover = Vec::<u8>::with_capacity(4);

            loop {
                tokio::select! {
                    changed = cancel_rx.changed() => {
                        if changed.is_ok() && *cancel_rx.borrow() {
                            let _ = child.kill().await;
                            break;
                        }
                    }
                    read_res = stdout.read(&mut raw) => {
                        match read_res {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let mut combined = Vec::with_capacity(leftover.len() + n);
                                combined.extend_from_slice(&leftover);
                                combined.extend_from_slice(&raw[..n]);
                                leftover.clear();

                                let usable = (combined.len() / 4) * 4;
                                if usable < combined.len() {
                                    leftover.extend_from_slice(&combined[usable..]);
                                }

                                let samples: Vec<f32> = combined[..usable]
                                    .chunks_exact(4)
                                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                                    .collect();

                                // Backpressure if audio buffer is full.
                                loop {
                                    if *cancel_rx.borrow() {
                                        let _ = child.kill().await;
                                        return;
                                    }
                                    let current_len = buffer.lock().map(|b| b.len()).unwrap_or(0);
                                    if current_len + samples.len() <= max_samples {
                                        break;
                                    }
                                    tokio::time::sleep(std::time::Duration::from_millis(12)).await;
                                }

                                if let Ok(mut guard) = buffer.lock() {
                                    guard.extend(samples);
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
        self.stop_feeder();
        self.clear_buffer();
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
        self.stop_feeder();
        self.clear_buffer();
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
    let channels = default_cfg.channels().clamp(1, 2);
    let config = cpal::StreamConfig {
        channels,
        sample_rate: cpal::SampleRate(sample_rate),
        buffer_size: cpal::BufferSize::Default,
    };

    let err_fn = |err| tracing::warn!("cpal output stream error: {err}");

    let stream = match default_cfg.sample_format() {
        cpal::SampleFormat::F32 => device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _| {
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    if let Ok(mut guard) = buffer.try_lock() {
                        for out in data.iter_mut() {
                            *out = guard.pop_front().unwrap_or(0.0) * vol;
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
                &config,
                move |data: &mut [i16], _| {
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    if let Ok(mut guard) = buffer.try_lock() {
                        for out in data.iter_mut() {
                            let s = (guard.pop_front().unwrap_or(0.0) * vol).clamp(-1.0, 1.0);
                            *out = (s * i16::MAX as f32) as i16;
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
                &config,
                move |data: &mut [u16], _| {
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    if let Ok(mut guard) = buffer.try_lock() {
                        for out in data.iter_mut() {
                            let s = (guard.pop_front().unwrap_or(0.0) * vol).clamp(-1.0, 1.0);
                            *out = ((s * 0.5 + 0.5) * u16::MAX as f32) as u16;
                        }
                    } else {
                        data.fill(u16::MAX / 2);
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        _ => None,
    };

    if let Some(ref s) = stream {
        let _ = s.play();
    }
    (stream, sample_rate, channels)
}
