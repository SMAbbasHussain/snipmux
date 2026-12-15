# SnipMux Architecture

SnipMux is a pure-Rust, zero-Electron lossless video trimmer, Smart Cutter, and offline Subtitle/Whisper AI workbench built for **Windows and Linux** using `iced 0.14` (`wgpu`) and a modular 3-crate Cargo workspace designed to keep core media logic, async FFmpeg/Whisper orchestration, and GPU rendering strictly decoupled.

## Workspace Crates

```text
crates/
├── media-core/    Pure-Rust domain logic (zero UI, zero async, zero C bindings)
├── media-engine/  Async FFmpeg/ffprobe/Whisper worker pool, coalesced decoder, cpal audio clock
└── app/           Pure-Rust Iced 0.14 GPU desktop UI (WGSL shader + 2-layer cached Canvas)
```

### 1. `media-core`
- **`time.rs`**: Integer microsecond `TimestampUs(i64)` and `TimeRange` preventing floating-point drift across hour-long recordings. Normalizes positive container `start_time` offsets cleanly (critical for OBS / MPEG-TS recordings).
- **`container/mp4.rs`**: Zero-scan pure-Rust ISOBMFF parser supporting 32-bit and 64-bit `largesize` boxes (`>4 GB`), EOF `moov`, `mvhd`, `tkhd`, `mdhd`, `elst`, `stsd` (including `minf`-before-`hdlr` deferral), `stts`, `ctts`, `stss`, and `udta/chpl` chapters without reading `mdat`. Detects fragmented `mvex` and empty/overflow `stss` to trigger `ffprobe` fallback.
- **`container/mkv.rs`**: Zero-scan pure-Rust EBML/Matroska/WebM parser reading `SeekHead`, `Info`, `Tracks`, `Chapters` (with missing `ChapterTimeEnd` inference), and `Cues` via bounded `SeekHead` jumps—stopping at the first `Cluster` with strict allocation limits.
- **`timeline.rs`**: Undoable `CutList`, segment invariants, keyframe snapping (`PreviousKeyframe`, `NearestKeyframe`, `Exact`), `CutMode::SmartCut` partial-GOP planner (`SmartCutPlan`), chapter loading, and BOM-tolerant JSON `ProjectFile` v2 serialization (backwards-compatible with v1).
- **`waveform.rs` & `silence.rs`**: 4-level min/max audio `PeakPyramid` (`10ms`, `40ms`, `160ms`, `640ms` LODs from 8 kHz mono PCM) preserving sharp transients across arbitrary zoom ranges in `O(columns)` time, plus dB-threshold silence detection (`detect_silences_from_pyramid` / `non_silent_ranges`).
- **`subtitle.rs`**: Native SRT, WebVTT, and ASS/SSA parser/serializer, cached `max_cue_duration_us` + `O(log N + k)` `cues_in_window` / `active_cues_at`, zero-allocation CPS/overlap/duration/line-count linter, automatic overlap resolver, undoable cue mutations, and cut-synchronized `remap_for_ranges` with seamless adjacent-segment coalescing.

### 2. `media-engine`
- **`discovery.rs`**: Zero-friction binary lookup (explicit override -> `SNIPMUX_FFMPEG` / `SNIPMUX_FFPROBE` env -> exe-adjacent sidecar -> `PATH` -> platform defaults) with Unix executable-bit verification, `CREATE_NO_WINDOW` on Windows, and `kill_on_drop(true)` on every child process.
- **`probe_pipeline.rs` + `ffprobe.rs`**: Instant pure-Rust probe first, automatic `ffprobe` fallback for MPEG-TS, AVI, fragmented MP4, or unindexed MKV (excluding `attached_pic` cover art).
- **`decoder.rs`**: Latest-wins coalesced Tokio actor over a `watch::channel` with globally monotonic `GLOBAL_FRAME_GEN`, lock-free `requested_scrub_seq` / `completed_scrub_seq` settle tracking (`has_pending_scrub`), VFR `fps=...` playback pacing, and EOF scrub clamping. Guarantees at most **1** active decode worker at any instant and streams raw `yuv420p` planes for GPU conversion.
- **`waveform_job.rs`**: Progressive background PCM streamer updating `Arc<PeakPyramid>` with an adaptive publish cadence (`80 ms` → `160 ms` → `300 ms`) as bucket count grows.
- **`audio.rs`**: `cpal` real-time audio playback synchronized via an atomic `Mutex<ClockState>` `MasterClock` with generation-guarded feeder cancellation, surround/sample-format (`F32`/`I16`/`U16`/`I32`/`F64`) support, and stream pausing when idle.
- **`export.rs`**: Bounded parallel (`(cpus / 2).clamp(2, 4)`) multi-segment lossless `-c copy` export (`Separate` & `Merge`) and `CutMode::SmartCut` partial-GOP re-encoding (concurrent `tokio::try_join!` for lead re-encode + stream-copy body, flattened single-pass final concat, per-worker `-threads` anti-oversubscription cap, atomic backup-swap `replace_file`, RAII temp guards, and instant sibling cancellation).
- **`subtitles.rs` & `transcribe.rs`**: Embedded subtitle extraction, cut-remapped Sidecar / Soft-Mux / Burn-In export (with FFmpeg filter-path escaping for Windows drive letters, quotes, and brackets), 16 kHz mono WAV extraction, and offline Whisper transcription via `whisper-cli` or optional `--features whisper` / `--features whisper-vulkan` (`whisper-rs`).

### 3. `app` (`snipmux`)
- **`state.rs`**: Monotonic session/job IDs (`open_seq`, `session_id`, `export_job_id`, `transcribe_job_id`, `extract_sub_job_id`) preventing stale async callbacks, adaptive `tick_interval()` (`16 ms` active playback/scrub, `50 ms` background progress, `None` / 0% idle CPU when settled), focus-guarded keyboard shortcuts, context-aware Undo/Redo, and live bottom-center caption overlay.
- **`widgets/video_viewport.rs` + `yuv_shader.wgsl`**: Custom `iced::widget::shader::Primitive` uploading `Y`, `U`, `V` (`R8Unorm`) textures only when `frame.generation` advances, converting studio-swing `BT.709` / `BT.601` / `BT.2020` YUV420p to display RGB with automatic `srgb_to_linear` encoding when the swapchain target is sRGB.
- **`widgets/timeline_canvas.rs`**: Two-layer `iced::widget::canvas` — static geometry (`canvas::Cache`) for background, ruler, 1,600-bar waveform, segments, keyframe ticks, chapters, and `O(log N)` subtitle cue lane with `O(1)` issue lookup, paired with a lightweight ~6-primitive uncached overlay for hover crosshair and razor playhead.
- **`widgets/segment_list.rs`, `subtitle_panel.rs`, `track_panel.rs`, `export_modal.rs`**: Responsive dark-studio sidebar (`308 px`), inline segment/cue editors, collapsible Whisper AI controls, and `iced::widget::opaque` modal overlay.

## Performance & Benchmarks

See [docs/PERF.md](docs/PERF.md) for full `--release` benchmark methodology, baseline comparisons, and iteration log.
