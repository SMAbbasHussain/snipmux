#[cfg(feature = "audio")]
use crate::discovery::{ToolPaths, configure_command};
#[cfg(feature = "audio")]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use media_core::TimestampUs;
#[cfg(feature = "audio")]
use std::path::PathBuf;
#[cfg(feature = "audio")]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "audio")]
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(feature = "audio")]
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
#[cfg(feature = "audio")]
use tokio::sync::watch;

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
        if !rate.is_finite() {
            return;
        }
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
/// Returns `None` at `1.0x` (or non-finite input) so normal playback runs with zero extra filter overhead.
pub fn build_atempo_filter(rate: f64) -> Option<String> {
    if !rate.is_finite() {
        return None;
    }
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

/// Zero-unsafe, lock-free fixed-capacity SPSC ring buffer for real-time audio callbacks.
///
/// Safety / concurrency invariant:
/// - Only the single async FFmpeg feeder holding `producer_lock` mutates `write_pos`, `floor_pos`,
///   and writes into `slots`.
/// - Only the single OS `cpal` render callback thread mutates `read_pos` and reads `slots`.
/// - `write_pos.wrapping_sub(read_pos) <= slots.len()` is preserved on every push, guaranteeing
///   `floor_pos` always lies cleanly in `[read_pos, write_pos]`.
/// - The consumer always reads/skips whole interleaved frames (`feed_channels` samples) so stereo
///   L/R alignment can never invert on partial reads or underruns.
#[cfg(feature = "audio")]
struct SpscAudioRing {
    slots: Box<[AtomicU32]>,
    mask: usize,
    write_pos: AtomicUsize,
    read_pos: AtomicUsize,
    floor_pos: AtomicUsize,
    /// Counts audio frames emitted as silence during a mid-playback underrun so delayed PCM frames
    /// arriving afterward are skipped to restore tight A/V lip-sync automatically.
    underrun_frames: AtomicU64,
}

#[cfg(feature = "audio")]
impl SpscAudioRing {
    fn new(min_capacity: usize) -> Self {
        let cap = min_capacity.max(16_384).next_power_of_two();
        let slots: Vec<AtomicU32> = (0..cap).map(|_| AtomicU32::new(0)).collect();
        Self {
            slots: slots.into_boxed_slice(),
            mask: cap - 1,
            write_pos: AtomicUsize::new(0),
            read_pos: AtomicUsize::new(0),
            floor_pos: AtomicUsize::new(0),
            underrun_frames: AtomicU64::new(0),
        }
    }

    fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Marks all previously written samples as stale for a new playback session.
    /// Must only be called by the serialized producer.
    fn flush_for_new_playback(&self) {
        let w = self.write_pos.load(Ordering::Relaxed);
        self.floor_pos.store(w, Ordering::Release);
        self.underrun_frames.store(0, Ordering::Release);
    }

    /// Returns how many samples can be pushed right now while respecting both physical ring size
    /// and the logical `max_buffered` cap.
    fn available_to_push(&self, max_buffered: usize) -> usize {
        let cap = self.slots.len();
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        let floor = self.floor_pos.load(Ordering::Acquire);
        let physical_used = w.wrapping_sub(r);
        let physical_free = cap.saturating_sub(physical_used);
        let logical_used = if floor.wrapping_sub(r) <= cap {
            w.wrapping_sub(floor)
        } else {
            physical_used
        };
        let logical_free = max_buffered.saturating_sub(logical_used);
        physical_free.min(logical_free)
    }

    /// Pushes interleaved little-endian `f32` PCM bytes (already aligned to `4 * channels`).
    /// Returns the number of `f32` samples written.
    fn push_le_f32_bytes(&self, bytes: &[u8], max_samples: usize) -> usize {
        let count = (bytes.len() / 4).min(max_samples);
        if count == 0 {
            return 0;
        }
        let mut w = self.write_pos.load(Ordering::Relaxed);
        for &chunk in bytes[..count * 4].as_chunks::<4>().0 {
            let bits = u32::from_le_bytes(chunk);
            // Scrub any NaN/Inf sample before entering the OS audio mixer.
            let val = f32::from_bits(bits);
            let safe_bits = if val.is_finite() { bits } else { 0 };
            self.slots[w & self.mask].store(safe_bits, Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
        count
    }

    /// Consumer-side helper: advances `read_pos` to `floor_pos` if a new playback flushed older samples.
    fn sync_floor(&self) -> usize {
        let mut r = self.read_pos.load(Ordering::Relaxed);
        let floor = self.floor_pos.load(Ordering::Acquire);
        let diff = floor.wrapping_sub(r);
        if diff > 0 && diff <= self.slots.len() {
            r = floor;
            self.read_pos.store(r, Ordering::Release);
        }
        r
    }

    /// Consumer-side lock-free frame reader. Always pops complete `feed_channels`-wide frames,
    /// applies underrun catch-up skipping to prevent permanent A/V drift, and calls `write_sample`
    /// for each output channel slot.
    fn pop_output_frames<F>(
        &self,
        out_frames: usize,
        out_channels: usize,
        feed_channels: usize,
        max_catchup_frames: u64,
        mut write_frame: F,
    ) where
        F: FnMut(usize, &[f32]),
    {
        let mut r = self.sync_floor();
        let w = self.write_pos.load(Ordering::Acquire);
        let mut avail_frames = w.wrapping_sub(r) / feed_channels;

        // If a prior disk/CPU stall caused silence frames to be output while MasterClock kept running,
        // skip the matching number of delayed frames so audio snaps right back into A/V lip-sync.
        let missed = self.underrun_frames.load(Ordering::Relaxed);
        if missed > 0 && avail_frames > 0 {
            let skip = (missed as usize).min(avail_frames);
            r = r.wrapping_add(skip * feed_channels);
            avail_frames -= skip;
            self.underrun_frames
                .fetch_sub(skip as u64, Ordering::Relaxed);
        }

        let to_read = out_frames.min(avail_frames);
        let mut frame_buf = [0.0f32; 2];
        let copy_ch = feed_channels.min(frame_buf.len()).min(out_channels);

        for frame_idx in 0..to_read {
            for ch in 0..feed_channels {
                let s = f32::from_bits(self.slots[r & self.mask].load(Ordering::Relaxed));
                r = r.wrapping_add(1);
                if let Some(slot) = frame_buf.get_mut(ch) {
                    *slot = s;
                }
            }
            write_frame(frame_idx, &frame_buf[..copy_ch]);
        }

        if to_read < out_frames {
            let short = (out_frames - to_read) as u64;
            let prev = self.underrun_frames.load(Ordering::Relaxed);
            let next = prev.saturating_add(short).min(max_catchup_frames);
            self.underrun_frames.store(next, Ordering::Relaxed);
            let zeros = [0.0f32; 2];
            for frame_idx in to_read..out_frames {
                write_frame(frame_idx, &zeros[..copy_ch]);
            }
        }

        self.read_pos.store(r, Ordering::Release);
    }
}

/// Real-time `cpal` audio playback backed by an async FFmpeg PCM feeder pipe and a lock-free SPSC ring.
/// Gracefully degrades to silent wall-clock playback if no audio output device is available.
#[cfg(feature = "audio")]
pub struct AudioPlayer {
    clock: MasterClock,
    ring: Arc<SpscAudioRing>,
    producer_lock: Arc<tokio::sync::Mutex<()>>,
    playback_gen: Arc<AtomicU64>,
    volume_bits: Arc<AtomicU32>,
    stream_errored: Arc<AtomicBool>,
    silent_mode: bool,
    gain: f32,
    muted: bool,
    sample_rate: u32,
    feed_channels: u16,
    stream: Option<cpal::Stream>,
    cancel_tx: Option<watch::Sender<bool>>,
}

#[cfg(feature = "audio")]
static CPAL_INIT_LOCK: Mutex<()> = Mutex::new(());

#[cfg(feature = "audio")]
impl AudioPlayer {
    pub fn new(clock: MasterClock) -> Self {
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let stream_errored = Arc::new(AtomicBool::new(false));
        let (stream, ring, sample_rate, feed_channels) = init_cpal_output(
            volume_bits.clone(),
            clock.running_flag(),
            stream_errored.clone(),
        );

        Self {
            clock,
            ring,
            producer_lock: Arc::new(tokio::sync::Mutex::new(())),
            playback_gen: Arc::new(AtomicU64::new(1)),
            volume_bits,
            stream_errored,
            silent_mode: false,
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
            ring: Arc::new(SpscAudioRing::new(16_384)),
            producer_lock: Arc::new(tokio::sync::Mutex::new(())),
            playback_gen: Arc::new(AtomicU64::new(1)),
            volume_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            stream_errored: Arc::new(AtomicBool::new(false)),
            silent_mode: true,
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
        if !volume.is_finite() {
            return;
        }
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

    fn reinit_output_stream(&mut self) {
        if self.silent_mode {
            return;
        }
        self.stream = None;
        self.stream_errored.store(false, Ordering::Release);
        let (stream, ring, sample_rate, feed_channels) = init_cpal_output(
            self.volume_bits.clone(),
            self.clock.running_flag(),
            self.stream_errored.clone(),
        );
        self.stream = stream;
        self.ring = ring;
        self.sample_rate = sample_rate;
        self.feed_channels = feed_channels;
        self.producer_lock = Arc::new(tokio::sync::Mutex::new(()));
    }

    pub fn play_from(
        &mut self,
        tools: ToolPaths,
        path: PathBuf,
        audio_stream_idx: Option<usize>,
        from: TimestampUs,
    ) {
        if !self.silent_mode
            && (self.stream.is_none() || self.stream_errored.load(Ordering::Acquire))
        {
            self.reinit_output_stream();
        }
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

        let Some(stream_idx) = audio_stream_idx else {
            self.clock.mark_audio_ready(epoch);
            return;
        };

        // Recover automatically if the OS output device was unplugged/invalidated since last playback.
        if !self.silent_mode
            && (self.stream.is_none() || self.stream_errored.swap(false, Ordering::AcqRel))
        {
            self.reinit_output_stream();
        }

        let started_ok = match self.stream.as_ref() {
            Some(s) => match s.play() {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!("cpal stream.play() failed ({err}); re-initializing output");
                    self.reinit_output_stream();
                    self.stream
                        .as_ref()
                        .is_some_and(|new_s| new_s.play().is_ok())
                }
            },
            None => false,
        };
        if !started_ok {
            // Degrade cleanly to silent wall-clock playback without spawning an orphaned FFmpeg feeder.
            self.stream = None;
            self.clock.mark_audio_ready(epoch);
            return;
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.cancel_tx = Some(cancel_tx);

        let ring = self.ring.clone();
        let producer_lock = self.producer_lock.clone();
        let playback_gen = self.playback_gen.clone();
        let clock = self.clock.clone();
        let sample_rate = self.sample_rate;
        let channels = self.feed_channels.max(1);
        let atempo_filter = build_atempo_filter(self.clock.rate());
        // Cap buffered audio to ~0.75s with a safe minimum floor so low sample rates never deadlock.
        let max_samples = ((sample_rate as usize) * (channels as usize) * 3 / 4)
            .max(8_192)
            .min(ring.capacity());
        let frame_bytes = 4 * (channels as usize);

        tokio::spawn(async move {
            let mut signaled_ready = false;

            // Serialize producer access to the SPSC ring so any previous cancelled feeder exits first.
            let _prod_guard = tokio::select! {
                biased;
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        clock.mark_audio_ready(epoch);
                        return;
                    }
                    producer_lock.lock().await
                }
                g = producer_lock.lock() => g,
            };
            if *cancel_rx.borrow() || playback_gen.load(Ordering::SeqCst) != my_gen {
                clock.mark_audio_ready(epoch);
                return;
            }
            ring.flush_for_new_playback();

            let mut cmd = configure_command(&tools.ffmpeg);
            cmd.args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-probesize",
                "4194304",
                "-analyzeduration",
                "2000000",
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
            let mut leftover_len: usize = 0;
            let mut read_err = false;
            let mut cancel_open = true;

            'feed: loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed(), if cancel_open => {
                        match changed {
                            Ok(()) if *cancel_rx.borrow() => {
                                let _ = child.kill().await;
                                break 'feed;
                            }
                            Ok(()) => {}
                            Err(_) => cancel_open = false,
                        }
                    }
                    read_res = stdout.read(&mut raw[leftover_len..]) => {
                        match read_res {
                            Ok(0) => break 'feed,
                            Err(_) => {
                                read_err = true;
                                break 'feed;
                            }
                            Ok(n) => {
                                let total = leftover_len + n;
                                // Strictly align to whole interleaved frames (`4 * channels` bytes)
                                // so stereo Left/Right channels can never drift or invert.
                                let usable = (total / frame_bytes) * frame_bytes;
                                let mut offset = 0usize;

                                while offset < usable {
                                    if *cancel_rx.borrow()
                                        || playback_gen.load(Ordering::SeqCst) != my_gen
                                    {
                                        let _ = child.kill().await;
                                        break 'feed;
                                    }
                                    let avail_samples =
                                        (ring.available_to_push(max_samples) / channels as usize)
                                            * channels as usize;
                                    if avail_samples == 0 {
                                        tokio::select! {
                                            biased;
                                            changed = cancel_rx.changed(), if cancel_open => {
                                                match changed {
                                                    Ok(()) if *cancel_rx.borrow() => {
                                                        let _ = child.kill().await;
                                                        break 'feed;
                                                    }
                                                    Ok(()) => {}
                                                    Err(_) => cancel_open = false,
                                                }
                                            }
                                            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                                        }
                                        continue;
                                    }

                                    let pushed = ring.push_le_f32_bytes(
                                        &raw[offset..usable],
                                        avail_samples,
                                    );
                                    offset += pushed * 4;
                                    if !signaled_ready && pushed > 0 {
                                        signaled_ready = true;
                                        clock.mark_audio_ready(epoch);
                                    }
                                }

                                let rem = total - usable;
                                if rem > 0 {
                                    raw.copy_within(usable..total, 0);
                                }
                                leftover_len = rem;
                            }
                        }
                    }
                }
            }
            if !signaled_ready {
                clock.mark_audio_ready(epoch);
            }
            drop(stdout);
            if read_err {
                let _ = child.kill().await;
            }
            let _ = child.wait().await;
        });
    }

    pub fn pause(&mut self) -> TimestampUs {
        self.playback_gen.fetch_add(1, Ordering::SeqCst);
        self.stop_feeder();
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
}

#[cfg(feature = "audio")]
impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.playback_gen.fetch_add(1, Ordering::SeqCst);
        self.stop_feeder();
        if let Some(ref s) = self.stream {
            let _ = s.pause();
        }
    }
}

#[cfg(feature = "audio")]
#[allow(clippy::too_many_arguments)]
fn build_stream_for_config(
    device: &cpal::Device,
    sample_format: cpal::SampleFormat,
    config: &cpal::StreamConfig,
    feed_channels: usize,
    ring: Arc<SpscAudioRing>,
    volume_bits: Arc<AtomicU32>,
    clock_running: Arc<AtomicBool>,
    stream_errored: Arc<AtomicBool>,
) -> Option<cpal::Stream> {
    let out_channels = (config.channels as usize).max(1);
    let max_catchup_frames = (config.sample_rate.0 as u64).saturating_mul(2).max(16_000);
    let err_flag = stream_errored;
    let err_fn = move |err| {
        tracing::warn!("cpal output stream error: {err}");
        err_flag.store(true, Ordering::Release);
    };

    match sample_format {
        cpal::SampleFormat::F32 => device
            .build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    if !clock_running.load(Ordering::Acquire) {
                        ring.sync_floor();
                        data.fill(0.0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    let out_frames = data.len() / out_channels;
                    ring.pop_output_frames(
                        out_frames,
                        out_channels,
                        feed_channels,
                        max_catchup_frames,
                        |frame_idx, samples| {
                            let base = frame_idx * out_channels;
                            for ch in 0..out_channels {
                                let s = samples.get(ch).copied().unwrap_or(0.0);
                                data[base + ch] = (s * vol).clamp(-1.0, 1.0);
                            }
                        },
                    );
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
                        ring.sync_floor();
                        data.fill(0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    let out_frames = data.len() / out_channels;
                    ring.pop_output_frames(
                        out_frames,
                        out_channels,
                        feed_channels,
                        max_catchup_frames,
                        |frame_idx, samples| {
                            let base = frame_idx * out_channels;
                            for ch in 0..out_channels {
                                let s = (samples.get(ch).copied().unwrap_or(0.0) * vol)
                                    .clamp(-1.0, 1.0);
                                data[base + ch] = (s * i16::MAX as f32) as i16;
                            }
                        },
                    );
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
                        ring.sync_floor();
                        data.fill(0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    let out_frames = data.len() / out_channels;
                    ring.pop_output_frames(
                        out_frames,
                        out_channels,
                        feed_channels,
                        max_catchup_frames,
                        |frame_idx, samples| {
                            let base = frame_idx * out_channels;
                            for ch in 0..out_channels {
                                let s = (samples.get(ch).copied().unwrap_or(0.0) * vol)
                                    .clamp(-1.0, 1.0);
                                data[base + ch] = (s as f64 * i32::MAX as f64) as i32;
                            }
                        },
                    );
                },
                err_fn,
                None,
            )
            .ok(),
        cpal::SampleFormat::U16 => device
            .build_output_stream(
                config,
                move |data: &mut [u16], _| {
                    const U16_SILENCE: u16 = 0x8000;
                    if !clock_running.load(Ordering::Acquire) {
                        ring.sync_floor();
                        data.fill(U16_SILENCE);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    let out_frames = data.len() / out_channels;
                    ring.pop_output_frames(
                        out_frames,
                        out_channels,
                        feed_channels,
                        max_catchup_frames,
                        |frame_idx, samples| {
                            let base = frame_idx * out_channels;
                            for ch in 0..out_channels {
                                let s = (samples.get(ch).copied().unwrap_or(0.0) * vol)
                                    .clamp(-1.0, 1.0);
                                data[base + ch] =
                                    (U16_SILENCE as f32 + s * i16::MAX as f32).round() as u16;
                            }
                        },
                    );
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
                        ring.sync_floor();
                        data.fill(0.0);
                        return;
                    }
                    let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed)) as f64;
                    let out_frames = data.len() / out_channels;
                    ring.pop_output_frames(
                        out_frames,
                        out_channels,
                        feed_channels,
                        max_catchup_frames,
                        |frame_idx, samples| {
                            let base = frame_idx * out_channels;
                            for ch in 0..out_channels {
                                let s = samples.get(ch).copied().unwrap_or(0.0) as f64;
                                data[base + ch] = (s * vol).clamp(-1.0, 1.0);
                            }
                        },
                    );
                },
                err_fn,
                None,
            )
            .ok(),
        _ => None,
    }
}

#[cfg(feature = "audio")]
fn init_cpal_output(
    volume_bits: Arc<AtomicU32>,
    clock_running: Arc<AtomicBool>,
    stream_errored: Arc<AtomicBool>,
) -> (Option<cpal::Stream>, Arc<SpscAudioRing>, u32, u16) {
    let _init_guard = CPAL_INIT_LOCK.lock().ok();
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        return (None, Arc::new(SpscAudioRing::new(16_384)), 48_000, 2);
    };
    let Ok(default_cfg) = device.default_output_config() else {
        return (None, Arc::new(SpscAudioRing::new(16_384)), 48_000, 2);
    };

    let sample_rate = default_cfg.sample_rate().0;
    let feed_channels = default_cfg.channels().clamp(1, 2);
    // Size the SPSC ring to >= 2x the ~0.75s max buffered samples so rapid seek/flushes never stall.
    let target_buf = ((sample_rate as usize) * (feed_channels as usize) * 3 / 2).max(32_768);
    let ring = Arc::new(SpscAudioRing::new(target_buf));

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
        ring.clone(),
        volume_bits.clone(),
        clock_running.clone(),
        stream_errored.clone(),
    )
    .or_else(|| {
        let native_cfg = default_cfg.config();
        build_stream_for_config(
            &device,
            default_cfg.sample_format(),
            &native_cfg,
            feed_channels as usize,
            ring.clone(),
            volume_bits,
            clock_running,
            stream_errored,
        )
    });

    // Keep stream paused until playback starts to avoid burning idle audio callbacks.
    if let Some(ref s) = stream {
        let _ = s.pause();
    }
    (stream, ring, sample_rate, feed_channels)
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
    fn test_build_atempo_filter_chains_valid_ranges_and_guards_nan() {
        assert_eq!(build_atempo_filter(1.0), None);
        assert_eq!(build_atempo_filter(f64::NAN), None);
        assert_eq!(build_atempo_filter(f64::INFINITY), None);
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

    #[cfg(feature = "audio")]
    #[test]
    fn test_spsc_audio_ring_preserves_stereo_alignment_flush_and_underrun_catchup() {
        let ring = SpscAudioRing::new(16_384);
        let to_bytes =
            |vals: &[f32]| -> Vec<u8> { vals.iter().flat_map(|v| v.to_le_bytes()).collect() };

        // Push 3 stereo frames: (L, R) pairs with distinct signs; include a NaN that must be scrubbed to 0.
        let bytes = to_bytes(&[0.25, -0.25, 0.5, -0.5, f32::NAN, -0.75]);
        let pushed = ring.push_le_f32_bytes(&bytes, 100);
        assert_eq!(pushed, 6);

        // Read 4 stereo frames -> 3 real frames + 1 underrun silence frame (no L/R inversion).
        let mut out = [[0.0f32; 2]; 4];
        ring.pop_output_frames(4, 2, 2, 1_000, |idx, s| {
            out[idx] = [s[0], s[1]];
        });
        assert_eq!(out[0], [0.25, -0.25]);
        assert_eq!(out[1], [0.5, -0.5]);
        assert_eq!(out[2], [0.0, -0.75]);
        assert_eq!(out[3], [0.0, 0.0]);

        // Next 2 frames arrive late -> 1st frame is skipped to compensate the 1 underrun frame!
        let late = to_bytes(&[0.11, -0.11, 0.88, -0.88]);
        assert_eq!(ring.push_le_f32_bytes(&late, 100), 4);
        let mut out2 = [[0.0f32; 2]; 1];
        ring.pop_output_frames(1, 2, 2, 1_000, |idx, s| {
            out2[idx] = [s[0], s[1]];
        });
        assert_eq!(out2[0], [0.88, -0.88]);

        // Flush discards stale buffered frames without losing newly pushed frames.
        assert_eq!(ring.push_le_f32_bytes(&to_bytes(&[0.1, 0.2]), 100), 2);
        ring.flush_for_new_playback();
        assert_eq!(ring.push_le_f32_bytes(&to_bytes(&[0.9, -0.9]), 100), 2);
        let mut out3 = [[0.0f32; 2]; 1];
        ring.pop_output_frames(1, 2, 2, 1_000, |idx, s| {
            out3[idx] = [s[0], s[1]];
        });
        assert_eq!(out3[0], [0.9, -0.9]);
    }
}
