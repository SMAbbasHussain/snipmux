# Changelog

All notable changes to **SnipMux** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.8.1] - 2026-12-17

### Added
- **CLI Feature Parity & Graceful `Ctrl+C` Cancellation (`snipmux-cli`):** Added `--subtitles ass`, `--hw-encode`, `--normalize-lufs`, `--speed`, `--reverse`, `--shorts-crop-x`, `--codec`, `--crf`, `--bitrate`, `--resolution`, `--hdr-to-sdr`, `--fade-in`, `--fade-out`, `--` argument delimiter, conflict validation, and `tokio::signal::ctrl_c()` cancellation across `render`, `join`, and `batch`.
- **Lean Cargo Feature Gates (`media-engine`):** Gated `cpal` playback behind `audio` and `reqwest`/`flate2`/`sha2` behind `model-download` (`default = ["audio", "model-download"]`), allowing `snipmux-cli` to build with `default-features = false` (dropping 118 transitive runtime crates, −77.1%).
- **19 New Regression Tests:** Expanded workspace test coverage from 100 to **119 tests** covering unified cross-domain undo/redo, inline-editor/search focus guards, session reset hygiene, lock-free SPSC audio alignment, ZIP CRC/size safety, `AutoTrimBlack`, Windows same-file overwrite protection, MP4 edit-list & MKV missing-duration handling, and multi-subtitle Soft-Mux.

### Changed & Optimized
- **−37.0% GUI & −43.6% CLI Binary Footprint (`Cargo.toml`):** Switched `iced 0.14` to `default-features = false` + `image-without-codecs` (eliminating ~100 unused image codec crates including `rav1e`, `exr`, `tiff`, `rayon`, plus `iced_tiny_skia`/`softbuffer`), enabled fat `lto = true` and `panic = "abort"`, moved `tokio/net` to `media-engine` `[dev-dependencies]`, and updated workspace MSRV to Rust `1.88`. Stripped release `snipmux.exe` dropped from **22.35 MiB → 14.08 MiB** and `snipmux-cli.exe` dropped from **2.54 MiB → 1.44 MiB** (`1.43 MiB` standalone).
- **Fused Single-Pass Export & Post-Mux Pipeline (`media-engine`):** Collapsed multi-stage video FX/speed/reframe/watermark/burn-in/transcode passes into a single unified `-filter_complex` + encode pass, fused lossless stream-override/external-track/metadata/chapter/cover-art steps into one `-c copy` post-mux pass, added GPU `HwEncodeBackend` support to subtitle burn-in, and parallelized hardware encoder vendor probing (3–9× faster cold probe).
- **Streaming MP4 Indexing, 6-LOD Waveforms & Compact Subtitle Undo (`media-core`):** Rewrote MP4 `moov` parser to stream directly while skipping unused `stsz`/`stco`/`co64`/`stsc` tables (**0.81 ms → 0.21 ms**, 3.86× faster on 60s 1080p MP4; zero `.unwrap()` calls); expanded `PeakPyramid` to **6 LOD levels** (`10 ms–10.24 s`) with SIMD-friendly chunked ingest; replaced full-track subtitle undo snapshots with compact delta commands in a `VecDeque`; and made playback hot paths (`preview_kept_target`, `active_cues_iter_at`, `count_filler_cues`) zero-allocation.
- **Fast Keyframe-Seeking Thumbnails, Single-Alloc YUV Frames & Lock-Free Audio (`media-engine`):** Added fast bounded concurrent keyframe-seeking thumbnail extraction for longer videos, pre-downscaled scene/black detection (`320px` width, 5–15× faster), packed `Yuv420Frame` into a single contiguous `Arc<[u8]>` with capped preview `-threads`, and replaced `Mutex<VecDeque<f32>>` with a zero-unsafe lock-free SPSC ring buffer (`SpscAudioRing`) with underrun catch-up.
- **Virtualized Lists, Zero-Alloc Icons/Tooltips & Filtered Event Subscriptions (`app`):** Virtualized `subtitle_panel` and `segment_list`, cached all 27 SVG icon handles via `LazyLock`, switched `hint::tip` to `IntoFragment`, filtered global Iced subscriptions with `listen_with` (zero mouse-move wakeups), cached derived session/export/caption metadata, debounced async prefs/autosave I/O, made timeline thumbnails lazy, and added `windows_subsystem = "windows"` + release `"warn"` default log level.

### Fixed (Full-Workspace 4-Crate Audit)
- **Media Engine & CLI (`media-engine`, `cli`):** Fixed Windows `\\?\` same-file overwrite bypass in `join.rs`, `AutoTrimBlack` passing `pix_threshold = 0.98` instead of `0.10`, audio stereo L/R swap & callback dropouts, broken `cancel_rx.changed()` loops across 12 call sites, `AudioOnly` + `Sidecar` subtitle deletion, playback GPU-to-CPU decode fallback, multi-subtitle `SoftMux` metadata indexing, ZIP bomb / missing CRC-32 / traversal guards and GitHub host allowlist in `model_manager.rs`, and `.webm` / NVENC CQ / VideoToolbox CRF edge cases.
- **Core Domain & Parsers (`media-core`):** Fixed `scale2ref` watermark aspect distortion (`ow/dar`), stale `cue.words` across subtitle edits/splits/remaps, `fix_overlaps` multi-cue teleportation, ASS `{}` escaping & sub-10 ms centisecond floor, MKV missing-`Duration` final-GOP truncation & `Colour` matrix parsing, MP4 `elst` phantom keyframes & sample-0 PTS baseline, `JoinCompatibility` audio channel mismatch check, even-height scaling, and UNC/extended-path FCPXML URLs.
- **App State, Widgets & WGSL Shader (`app`):** Fixed unified chronological undo/redo across CutList & Subtitles, inline-editor/search keyboard shortcut deadlocks, incomplete session resets on file switch/close, async job race conditions & cancellation leaks, blind paused `crop_guide` dragging, `timeline_canvas` hover redraws & filmstrip z-order, full-range (`yuvj420p`) YUV rendering + left-sited chroma alignment in `yuv_shader.wgsl`, Whisper panel hide/busy guards, honest Export Modal re-encode indicators, and window-close autosave/prefs flush.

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
