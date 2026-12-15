# Changelog

All notable changes to **SnipMux** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
