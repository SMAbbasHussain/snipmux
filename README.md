# SnipMux

**Pure-Rust, zero-Electron GPU lossless video trimmer & remuxer for Windows and Linux.**

SnipMux replaces bloated Electron trimmers with a tiny native `iced` + `wgpu` desktop application. It parses MP4 and MKV keyframes directly in pure Rust in **sub-millisecond time** without scanning gigabytes of media payload, renders hardware-converted YUV420p frames on the GPU, draws a 120fps multi-LOD audio waveform timeline, and cuts/merges/remuxes streams strictly via lossless `-c copy` (zero re-encoding).

---

## Measured Performance (v0.1 Release Build on Windows)

| Metric | Measured Result |
|---|---|
| **Stripped release binary size** | **11.68 MB** (no Electron/Chromium runtime) |
| **MP4 keyframe & metadata open** (`60s 1080p`, `112.2 MB`, 30 keyframes) | **0.22 ms** pure-Rust vs `825.7 ms` `ffprobe` (**~3,696x faster**) |
| **MKV keyframe & metadata open** (`60s 1080p`, `112.1 MB`, 30 keyframes) | **0.17 ms** pure-Rust vs `183.3 ms` `ffprobe` (**~1,076x faster**) |
| **Loaded app private RAM** (720p video + Vulkan GPU surface + waveform) | **~95 MB** |
| **Orphan FFmpeg processes on rapid scrub or exit** | **0** (latest-wins coalesced actor + `kill_on_drop`) |

Reproduce the probe benchmark locally:
```bash
cargo run --release -p media-core --example probe_bench
```

---

## Features (v0.1)

- **Instant Pure-Rust Container Indexing:** Zero-scan ISOBMFF (`moov`/`stss`/`stts`/`ctts`/`elst`, including 64-bit `largesize` boxes >4 GB and `moov` at EOF) and EBML/Matroska (`SeekHead`/`Info`/`Tracks`/`Chapters`/`Cues`), with automatic `ffprobe` fallback for MPEG-TS, AVI, fragmented MP4, and unindexed MKV.
- **GPU YUV420p Video Viewport:** Custom WGSL fragment shader (`BT.709` & `BT.601` studio-swing) on `wgpu` (Vulkan / DX12) with zero wasted texture uploads when idle.
- **120fps Interactive Timeline:** Cursor-anchored smooth wheel zoom, middle-drag horizontal pan, 4-level min/max audio waveform peak pyramid, amber keyframe tick marks, draggable in/out segment handles, and live hover timecode.
- **Keyframe-Aware Lossless Cutting & Remuxing (`-c copy`):**
  - Snap modes: `Previous Keyframe`, `Nearest Keyframe`, or `Exact` (with explicit mid-GOP freeze warning).
  - Multi-segment **Merge** (concat demuxer with Windows/Linux/Unicode/quote-safe manifest escaping) or **Separate Clips**.
  - Per-stream track selector (keep/strip video, audio, and subtitle streams) and container remux (`.mp4`, `.mkv`, `.mov`, `.webm`).
  - Full undo/redo history, drag-and-drop file open, and CLI file argument support (`snipmux video.mp4`).

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Space` | Play / Pause |
| `Left` / `Right` | Step 1 frame backward / forward |
| `Shift + Left` / `Shift + Right` | Jump to previous / next keyframe |
| `Home` / `End` | Jump to start / end |
| `I` / `O` | Set active segment In / Out point at playhead |
| `S` | Split segment at playhead |
| `Ctrl + Z` / `Ctrl + Shift + Z` (or `Ctrl + Y`) | Undo / Redo |
| `+` / `-` / `0` | Zoom timeline in / out / fit |
| `Mouse Wheel` / `Middle Drag` | Cursor-anchored zoom / pan |
| `Ctrl + O` | Open media file |
| `Ctrl + E` | Open lossless export modal |
| `Esc` | Close modal |

---

## Building from Source (Zero C-Header Friction)

SnipMux requires **no `vcpkg`, no `clang`, and no C `libav*` development headers** to compile.

### Prerequisites
- Rust stable toolchain (`1.85+`)
- `ffmpeg` and `ffprobe` installed on `PATH` (or placed next to the `snipmux` executable, or pointed to via `SNIPMUX_FFMPEG` / `SNIPMUX_FFPROBE`)
- **Linux:** Vulkan or OpenGL GPU drivers + standard Wayland/X11 desktop libraries

### Build & Run
```bash
# Run full test suite (unit + real FFmpeg integration tests)
cargo test --workspace

# Launch release binary
cargo run --release -p snipmux -- path/to/video.mp4
```

> **Windows + OneDrive Tip:** If you clone into a OneDrive-synced folder, create a gitignored `.cargo/config.toml` setting `[build] target-dir = "C:/Users/<you>/AppData/Local/cargo-target/snipmux"` so multi-GB Cargo build artifacts stay outside OneDrive.

---

## Roadmap

- **v0.2 (Smart Cut & Batch):** Frame-accurate partial-GOP re-encoding only on non-keyframe cut edges, silence-based auto-split, and chapter export.
- **v0.3 (Subtitle & Local Vulkan AI Workbench):** Integrated SRT/VTT/ASS subtitle track on the same timeline canvas, CPS/overlap linter, and optional `--features whisper-vulkan` offline transcription via `whisper-rs`.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the crate layout and design notes.

## License

Dual-licensed under [MIT](LICENSE) or Apache-2.0, at your option.
