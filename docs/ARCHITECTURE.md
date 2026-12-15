# SnipMux Architecture

SnipMux is a pure-Rust, zero-Electron lossless video trimmer and remuxer built for **Windows and Linux** using `iced 0.14` (`wgpu`) and a modular 3-crate Cargo workspace designed to keep core media logic, async FFmpeg orchestration, and GPU rendering strictly decoupled.

## Workspace Crates

```text
crates/
├── media-core/    Pure-Rust domain logic (zero UI, zero async, zero C bindings)
├── media-engine/  Async FFmpeg/ffprobe worker pool, coalesced decoder, cpal audio clock
└── app/           Pure-Rust Iced 0.14 GPU desktop UI (WGSL shader + 120fps Canvas)
```

### 1. `media-core`
- **`time.rs`**: Integer microsecond `TimestampUs(i64)` and `TimeRange` preventing floating-point drift across hour-long recordings. Normalizes raw container PTS against `start_time` (critical for OBS / MPEG-TS recordings with shifted timestamps).
- **`container/mp4.rs`**: Zero-scan pure-Rust ISOBMFF parser supporting 32-bit and 64-bit `largesize` boxes (`>4 GB`), `moov` at EOF, `mvhd`, `tkhd`, `mdhd`, `elst`, `stsd`, `stts`, `ctts`, and `stss` sync-sample keyframe extraction without reading `mdat`.
- **`container/mkv.rs`**: Zero-scan pure-Rust EBML/Matroska/WebM parser reading `SeekHead`, `Info`, `Tracks`, `Chapters`, and `Cues` via direct `SeekHead` jumps—stopping at the first `Cluster` so gigabytes of video payload are never scanned. Returns `Ok(None)` when `Cues` are absent so `media-engine` transparently falls back to `ffprobe`.
- **`timeline.rs`**: Undoable `CutList`, segment invariants, JSON `ProjectFile` serialization, and keyframe snapping (`PreviousKeyframe`, `NearestKeyframe`, `Exact` with explicit mid-GOP warning flags).
- **`waveform.rs`**: 4-level min/max audio `PeakPyramid` (`10ms`, `40ms`, `160ms`, `640ms` LODs from 8 kHz mono PCM) preserving sharp transient spikes across arbitrary zoom ranges in O(screen columns) time.

### 2. `media-engine`
- **`discovery.rs`**: Zero-friction binary lookup (explicit override -> exe-adjacent sidecar -> `SNIPMUX_FFMPEG` env -> `PATH` -> platform defaults) with `CREATE_NO_WINDOW` on Windows and `kill_on_drop(true)` on every child process.
- **`probe_pipeline.rs` + `ffprobe.rs`**: Instant pure-Rust probe first, automatic `ffprobe` fallback for MPEG-TS, AVI, fragmented MP4, or unindexed MKV.
- **`decoder.rs`**: Latest-wins coalesced Tokio actor over a `watch::channel`. Rapid 60 Hz timeline scrubbing interrupts stale seeks immediately so at most **1** active `ffmpeg` frame worker exists at any moment. Streams raw `yuv420p` planes for zero-CPU GPU conversion.
- **`waveform_job.rs`**: Progressive background PCM streamer updating `Arc<PeakPyramid>` every ~80 ms while opening large files.
- **`audio.rs`**: `cpal` real-time audio playback synchronized via an atomic `MasterClock`, degrading cleanly to a silent monotonic clock on headless environments.
- **`export.rs`**: Strictly lossless `-c copy` single-cut, separate multi-clip export, and multi-segment concat merge with Windows/Linux/Unicode/quote-safe concat manifest escaping (`'\''` + forward slashes) and live `-progress pipe:1` streaming + instant cancellation.

### 3. `app` (`snipmux`)
- **`widgets/video_viewport.rs` + `yuv_shader.wgsl`**: Custom `iced::widget::shader::Primitive` uploading `Y`, `U`, `V` (`R8Unorm`) textures only when `frame.generation` advances, converting BT.709 / BT.601 studio-swing YUV420p to RGB with aspect-ratio letterboxing directly on the GPU.
- **`widgets/timeline_canvas.rs`**: Custom `iced::widget::canvas` rendering adaptive time ruler ticks, multi-LOD waveforms, amber keyframe ticks, draggable in/out segment handles, cursor-anchored zoom, middle-drag pan, and razor playhead scrubbing.

## Phase 2 Extension Points (Subtitle Editor + Local Vulkan Whisper AI)
- **`media-core::subtitle`**: Add `Cue`, SRT/VTT/ASS parser/serializer, CPS & overlap validator, and automatic cue time-shifting synchronized to `CutList`.
- **`media-engine::transcribe`**: Feature-gated `--features whisper-vulkan` runner (`whisper-rs`) fed directly from the existing PCM extractor.
- **`app::widgets::timeline_canvas`**: Add a draggable subtitle cue lane directly below the audio waveform lane plus soft-mux / burn-in options in `export_modal.rs`.
