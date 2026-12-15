# Changelog

All notable changes to **SnipMux** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.0] - 2026-12-16

### Added
- **Native Subtitle Core (`media-core::subtitle`):** Pure-Rust SRT, WebVTT, and ASS/SSA parser and serializer, `O(log N + k)` `cues_in_window` / `active_cues_at`, zero-allocation CPS/overlap/duration/line-count linter, automatic overlap resolver, undoable cue edits (add, edit, drag timing, split, merge, shift, clear), and cut-synchronized subtitle remapping with seamless adjacent-segment coalescing.
- **Subtitle Extraction, Export & Offline Whisper AI (`media-engine`):** Embedded text subtitle stream extraction, cut-remapped Sidecar (`.srt`/`.vtt`), container-aware Soft-Mux (`mov_text`/`webvtt`/`srt`/`ass`), and Burn-In (libass filter with cross-platform path escaping), plus offline transcription via `whisper-cli` (`whisper.cpp`) and optional `--features whisper` / `--features whisper-vulkan` (`whisper-rs`).
- **Subtitle Workbench UI (`snipmux`):** 3-tab right sidebar (`Cuts` / `Subs` / `Streams`), dedicated Subtitle Cue Lane directly below the waveform with draggable start/end edge handles and lint borders, live bottom-center video caption overlay, active cue inspector with focus guards, context-aware Undo/Redo, drag-and-drop `.srt`/`.vtt`/`.ass` loading, and subtitle mode selector in the Export Modal.
- **Performance Benchmark Suite:** Added `crates/media-engine/examples/perf_bench.rs` and [docs/PERF.md](docs/PERF.md) tracking before/after release benchmarks.

### Changed & Optimized
- **Parallel Multi-Segment & Smart Cut Export:** Added bounded parallel segment execution (`Separate`, `Merge`, `SmartCut`, and separate-clip subtitle muxing), concurrent `tokio::try_join!` for Smart Cut lead re-encode + stream-copy body, single-pass flattened Smart Cut merge concat, and per-worker `-threads` capping — yielding **3.89× faster** lossless Separate, **3.38× faster** lossless Merge, and **1.76× faster** 1080p Smart Cut Merge.
- **2-Layer Cached Timeline Canvas:** Split timeline drawing into a GPU-cached static layer (`iced::widget::canvas::Cache`) and a ~6-primitive dynamic overlay (hover crosshair + playhead) with `O(1)` `HashSet<u64>` issue lookup and `O(log N)` visible cue windowing.
- **Zero-Idle-CPU Adaptive Polling:** Added lock-free scrub completion tracking (`VideoDecoderHandle::has_pending_scrub`) and adaptive `AppState::tick_interval` (`16 ms` playback/scrub, `50 ms` background progress, `None` when idle), reducing paused CPU time to **0.0 ms / 2.5 s** (0 wakeups/sec).
- **Adaptive Waveform Snapshot Publishing:** Scaled `PeakPyramid` publish cadence (`80 ms` → `160 ms` → `300 ms`) for multi-hour recordings.

### Fixed (Full-App 3-Crate Audit)
- **Container & Domain Hardening (`media-core`):** Fixed MP4 `u64 as i64` wrap, `stts` overflow, fragmented `mvex`/empty `stss` fallback, `minf`-before-`hdlr` `stsd` deferral, `ctts` shift, and `chpl` v1 count; bounded MKV EBML allocations and `SeekHead` jumps; fixed 5 ms keyframe-past-end Smart Cut bug, `PeakPyramid` negative-time smearing, `ProjectFile` v1 `snap_mode` preservation & UTF-8 BOM tolerance, and `strip_markup_tags` unmatched `<3` handling.
- **Engine & Playback Hardening (`media-engine`):** Fixed `decoder.rs` `watch::Receiver::changed()` command-drop race, globally monotonic frame generations, VFR playback `fps` pacing, and EOF scrub clamping; fixed `audio.rs` atomic `MasterClock`, surround-channel fallback, `I32`/`F64` samples, and idle stream pause; fixed `escape_ffmpeg_filter_path` single-quote escaping, WebM Burn-In, safe backup-swap file replacement, `input == output` guard, and `cancel_open` spin guard.
- **UI & Shader Hardening (`app`):** Fixed `yuv_shader.wgsl` sRGB target double-gamma washout (`target_is_srgb` + `srgb_to_linear`), WGSL `textureSampleLevel` uniformity, and BT.2020 matrix; fixed `NudgeCueStart`/`NudgeCueEnd` clamp panics, stale async job callback races via monotonic job/session IDs, modal click bleed-through (`iced::widget::opaque`), single-undo continuous timeline drags, and `880×540` narrow-viewport responsiveness.

## [0.2.0] - 2026-12-16

### Added
- **Frame-Accurate Smart Cut (`CutMode::SmartCut`):** Re-encodes only the leading partial GOP before the first keyframe (matching source codec, pixel format, FPS, and audio hints) while stream-copying the remaining segment body losslessly.
- **Silence Auto-Cut:** Detects silence intervals directly from the `PeakPyramid` (`-40 dB` / `-32 dB` / `-24 dB`) and splits non-silent speech ranges with configurable padding.
- **MP4 `chpl` & MKV Chapters:** Extracts container chapters in pure Rust, renders violet chapter markers on the timeline, and supports one-click loading of chapters as editable segments.
- **Project Persistence & Inline Editing:** Added `.snipmux.json` v2 project save/load (preserving `CutMode`, segments, selected streams, export container, and subtitles), inline segment renaming with keyboard shortcut focus guards, and drag-and-drop project opening.

## [0.1.0] - 2026-12-16

### Added
- **Pure-Rust 3-crate workspace** (`media-core`, `media-engine`, `snipmux`) targeting Windows and Linux with zero C `libav*` build dependencies.
- **Instant Pure-Rust Container Parsers:** Zero-scan MP4/ISOBMFF (`moov`/`stss`/`stts`/`ctts`/`elst`, 64-bit `largesize` boxes, EOF `moov`) and MKV/WebM (`SeekHead`/`Info`/`Tracks`/`Chapters`/`Cues`) keyframe indexers, with transparent `ffprobe` fallback for MPEG-TS, AVI, fragmented MP4, and unindexed MKV.
- **Integer Microsecond Timeline & Keyframe Engine:** `TimestampUs(i64)` with `start_time` PTS normalization, undoable `CutList`, segment invariants, JSON `ProjectFile`, and `PreviousKeyframe` / `NearestKeyframe` / `Exact` snap modes with mid-GOP warnings.
- **Multi-Resolution Audio Waveform:** 4-level min/max `PeakPyramid` (`10ms`–`640ms` LODs) populated progressively in the background.
- **Lossless `-c copy` Export Engine:** Single cut, multi-segment separate clips, and multi-segment concat merge with Windows/Linux/Unicode/quote-safe manifest escaping, per-stream mapping, live progress bar, and instant cancellation.
- **Coalesced YUV420p Video Decoder & Synced Audio:** Latest-wins single-worker `ffmpeg` scrubber (`peak_active_workers <= 1`) paired with a `cpal` real-time `MasterClock`.
- **Pure-Rust `iced 0.14` (`wgpu`) GPU Studio UI:** Custom WGSL BT.709/BT.601 YUV420p video viewport shader, 120fps cursor-anchored zoom/pan timeline canvas, keyframe markers, draggable segment handles, track selector, segment sidebar, export modal, drag-and-drop file open, and NLE keyboard shortcuts.
- **Probe Benchmark:** Runnable `probe_bench` example demonstrating ~3,696x faster MP4 and ~1,076x faster MKV indexing over `ffprobe`.
