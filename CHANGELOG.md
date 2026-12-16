# Changelog

All notable changes to **SnipMux** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.8.0] - 2026-12-16

### Added
- **External Tracks, Sync Delay & Demux All:** Add external audio, subtitle, and video tracks (`+ External Track`), adjust per-stream `-itsoffset` sync delay (`±ms`), edit track title, ISO 639-2 language tag, and `default`/`forced` dispositions (persisted in `.snipmux.json`), and extract every stream losslessly in one click (**Demux All Tracks**).
- **Whisper `-ojf` Word-Level Karaoke & Bilingual Subtitle Suite:** Parse Whisper `-ojf` word-level JSON timestamps for exact animated ASS `\kf` karaoke and live WYSIWYG word sweep (with automatic `-osrt` fallback); added **Bilingual Subtitle Mode** (`+Trans` aligner, inline translation editor, dual-line video preview & dual-style ASS/SRT export), **Auto-Balance Lines** (`<=42ch`), **Strip HI/SDH** (`[MUSIC]`/`(sighs)`/`♪`), and **FPS Drift (`23.976↔25/24`) + 2-Point Linear Sync**.
- **Custom Transcode Workbench & Audio/Color Filters:** Added H.264, H.265, AV1 (GPU `av1_nvenc`/`av1_qsv`/`av1_amf` + CPU `libsvtav1`/`libaom-av1` auto-detection), and ProRes 422 (`.mov`) transcode controls with CRF & Mbps modes, resolution scaling (`4K`/`1080p`/`720p`/`480p`), **HDR10→SDR** (`zscale` + Hable `tonemap`), **Video & Audio Fade-In/Out**, and **Voice Denoise** (`highpass=f=80,afftdn=nf=-25`).
- **Custom Caption Style Editor & PNG Watermark Overlay:** Customize caption font, size (`34–96px`), 5 color swatches, Bold, translucent background box, outline width, and `Top`/`Mid`/`Bot` alignment with live WYSIWYG preview and matching ASS export; overlay scaled alpha PNG/logo watermarks (`scale2ref` + corner/scale/opacity controls).
- **Auto-Split Chunks & FFmpeg Command Inspector:** Split media into fixed durations (`30s`/`60s`/`5m`), N equal parts (`2×`/`4×`), or target file sizes (`<10M`/`<50M`), and inspect or copy the exact generated FFmpeg command live inside the Export Modal.
- **Zero-Latency Warm Scrub Pipe & 64 MB LRU Cache:** Added persistent forward-stepping FFmpeg pipe reuse (`WarmScrubPipe`) paired with a bounded 64 MB zero-copy `Arc<[u8]>` LRU frame cache for instant forward/backward stepping, auto-reaping idle pipes after 1.2 s to preserve `0.0%` idle CPU.

## [0.7.0] - 2026-12-16

### Added
- **Studio Usability & Live Preview Cuts Only (`P`):** Seamless skip over cut-out segments during live playback, `Tab`/`Del` clip navigation, named Undo/Redo labels, persistent user preferences (`prefs.json`), `Open Recent`, and crash-recovery autosave.
- **Non-Linear Assembly & Creative Controls:** Segment reordering (`↑`/`↓`), customizable separate-clip filename templates, live estimated output size, draggable 9:16 reframe pan, interactive Freeform Crop & Privacy Blur/Pixelate masks, clip speed/timelapse (`0.5×–8×`) & reverse, and zero-reencode cover art thumbnails.
- **Hardware Encoding, Audio Mixdown & Batch Queue:** Verified GPU encoder auto-detection (`NVENC`/`QSV`/`AMF`/`VideoToolbox`) with CPU fallback, Audio-Only export (`.mp3`/`.wav`/`.flac`/`.m4a`), multi-track `amix` gain mixdown, `-14 LUFS` loudness normalization, transcript Search & Find/Replace (`Ctrl+F`), 1-click `whisper-cli` installer, Batch Folder Queue (GUI + `snipmux-cli batch`), and automated GitHub Releases (`.zip`, `.tar.gz`, `.deb`, SHA-256).

## [0.6.0] - 2026-12-16

### Added
- **Transcript-Driven Video Editing:** Descript-style **Cut Cue From Video**, **Cut Fillers**, and **Keep Spoken** jump-cut workflows directly from the subtitle transcript.
- **Shorts/Reels Presets & Headless CLI:** Added 9:16 safe-zone guide, animated Karaoke (`\kf`) & styled ASS caption presets, Quick-Share delivery presets (Discord `<10 MB`, GIF, WebP, H.265 Archive, 9:16 Shorts), and the headless `snipmux-cli` workspace binary.

## [0.5.0] - 2026-12-16

### Added
- **Pro NLE Interop & Multi-Track Telemetry:** Lossless display-matrix rotation (`0°/90°/180°/270°`), container title & chapter editor, multi-track audio monitor switcher with live Integrated LUFS / Peak dBFS meter, CMX 3600 EDL / FCPXML v1.10 / YouTube Chapters / CSV cut-list exporters, and one-click SHA-256 verified Whisper model downloader.

## [0.4.0] - 2026-12-16

### Added
- **Daily-Driver Playback & Detection Polish:** Synchronized A/V playback clock, variable playback speed (`0.5×–2×`), `J/K/L` shuttle, volume/mute, hover tooltips & top menu bar (`F1` shortcuts guide), full-res frame snapshots (`Ctrl+Shift+S`), progressive timeline filmstrip & hover thumbnail preview, scene-change & black-frame auto-cut, multi-file lossless Batch Joiner, and toggleable 4K hardware decode.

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
