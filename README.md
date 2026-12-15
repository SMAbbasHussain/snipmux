<div align="center">

# SnipMux

**Pure-Rust, zero-Electron GPU lossless video trimmer & remuxer for Windows and Linux.**

[![CI](https://github.com/SMAbbasHussain/snipmux/actions/workflows/ci.yml/badge.svg)](https://github.com/SMAbbasHussain/snipmux/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-2dd4bf.svg)](LICENSE-MIT)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-f59e0b.svg)](https://www.rust-lang.org)
[![Platforms: Windows & Linux](https://img.shields.io/badge/platform-Windows%20%7C%20Linux-38bdf8.svg)](#building-from-source)

*Cut, merge, strip tracks, and remux multi-gigabyte videos without re-encoding or shipping a 250 MB Chromium runtime.*

<br />

<img src="docs/assets/screenshot-main.png" alt="SnipMux pure-Rust GPU lossless video trimmer interface showing Vulkan YUV420p video preview, keyframe markers, and live audio waveform" width="960" />

</div>

---

## Why SnipMux?

Desktop video trimmers typically force an uncomfortable trade-off: **Electron wrappers** that bundle an entire browser just to drive FFmpeg, or **aging legacy GUIs** lacking modern waveform zooming and responsive scrubbing.

**SnipMux** is written from scratch in pure Rust on `iced 0.14` and `wgpu` (Vulkan / DirectX 12):

| Capability | SnipMux (Pure Rust + `wgpu`) | Typical Electron Trimmer | Legacy Native GUI |
|---|---|---|---|
| **Binary Footprint** | **~11.7 MB** native executable | 150–250+ MB Chromium bundle | 30–100 MB |
| **MP4 / MKV Open & Keyframes** | **< 1 ms** pure-Rust zero-scan parser | Spawns `ffprobe` / media scans | Slow full-file index |
| **Video Rendering** | **GPU WGSL YUV420p shader** (`wgpu`) | Browser `<video>` / codec limits | CPU blit / dated UI |
| **Audio Waveform** | **4-level min/max peak pyramid** (120fps zoom) | Canvas / WebAudio bottlenecks | Often absent or static |
| **Build Friction** | **`cargo build`** (zero `vcpkg` / C `libav*` headers) | Node + Electron + native addons | Complex C++/Qt toolchains |

---

## Measured Benchmarks

Measured on a Windows 11 laptop (`Intel Iris Xe` via Vulkan) using the stripped `--release` build (`v0.1.0`):

| Benchmark | SnipMux (Pure Rust) | `ffprobe` Baseline | Result |
|---|---:|---:|---:|
| **60s 1080p MP4** (`112.2 MB`, 30 keyframes) | **0.22 ms** | 825.7 ms | **3,696x faster** |
| **60s 1080p MKV** (`112.1 MB`, 30 keyframes) | **0.17 ms** | 183.3 ms | **1,076x faster** |
| **Stripped release binary** (`snipmux.exe`) | **11.68 MB** | — | Single native executable |
| **Loaded private RAM** (720p video + GPU + waveform) | **~95 MB** | — | Zero browser overhead |
| **Orphan FFmpeg processes** (50x rapid scrub / exit) | **0** | — | `kill_on_drop` + latest-wins actor |

Reproduce the pure-Rust container indexing benchmark locally:

```bash
cargo run --release -p media-core --example probe_bench
```

---

## Features

### Instant Pure-Rust Container Indexing
- **Zero-scan MP4 / MOV (`ISOBMFF`):** Parses `ftyp`, `moov`, `mvhd`, `tkhd`, `mdhd`, `elst`, `stsd`, `stts`, `ctts`, and `stss` directly in safe Rust—jumping cleanly past 64-bit `largesize` `mdat` boxes (>4 GB) and reading `moov` at EOF without scanning video payloads.
- **Zero-scan MKV / WebM (`EBML`):** Follows `SeekHead` pointers directly to `Info`, `Tracks`, `Chapters`, and `Cues` without linearly scanning gigabytes of `Cluster` blocks.
- **Automatic `ffprobe` Fallback:** Transparently falls back for MPEG-TS, AVI, fragmented MP4, or live-streamed MKV files lacking a `Cues` index—while normalizing shifted `start_time` PTS offsets cleanly to a zero-based timeline.

### GPU Video Viewport & 120fps Timeline
- **Hardware YUV420p -> RGB Shader:** Custom WGSL fragment shader (`BT.709` & `BT.601` studio-swing) uploads planar `R8Unorm` textures only when a new decoded frame arrives.
- **Latest-Wins Coalesced Scrubbing:** Dragging the playhead at 60 Hz never spawns FFmpeg process storms—stale seeks are aborted immediately so at most **1** active decode worker runs at any instant.
- **Multi-Resolution Waveform Pyramid:** Background PCM extraction streams progressively into a 4-level min/max peak mipmap (`10ms` / `40ms` / `160ms` / `640ms` LODs), preserving sharp audio transients at every zoom level.
- **Interactive Cut Controls:** Cursor-anchored scroll zoom, middle-drag pan, amber keyframe tick marks, draggable In/Out trim handles, and live hover timecode.

### Keyframe-Aware Lossless Cutting & Remuxing (`-c copy`)
- **Zero Re-Encoding:** Cuts, multi-segment merges (FFmpeg concat demuxer), stream stripping, and container remuxing (`.mp4`, `.mkv`, `.mov`, `.webm`) execute strictly via stream copy.
- **Keyframe Snapping Modes:** Switch between `Previous Keyframe`, `Nearest Keyframe`, and `Exact` (with clear `MID-GOP` warnings if a cut starts between IDR frames).
- **Safe Cross-Platform Paths:** Concat manifests normalize path separators and escape quotes/spaces/Unicode safely across Windows and Linux.
- **Full Undo / Redo & Stream Mapping:** Toggle individual video, audio, and subtitle tracks on or off before export, with real-time progress and instant cancellation.

---

## Quick Start

### Prerequisites
- **Rust** `1.85+` (`rustup`, `cargo`)
- **`ffmpeg` & `ffprobe`** on `PATH` (or placed beside the `snipmux` binary, or configured via `SNIPMUX_FFMPEG` / `SNIPMUX_FFPROBE`)

<details>
<summary><strong>Linux (Ubuntu / Debian) desktop libraries</strong></summary>

```bash
sudo apt-get update && sudo apt-get install -y \
  pkg-config ffmpeg libasound2-dev libgtk-3-dev \
  libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev
```

</details>

<details>
<summary><strong>Windows prerequisites</strong></summary>

- Visual Studio Build Tools (`Desktop development with C++` / MSVC linker)
- FFmpeg (`winget install Gyan.FFmpeg`)

> **OneDrive tip:** If cloning into a OneDrive-synced folder, create a gitignored `.cargo/config.toml` pointing `build.target-dir` outside OneDrive (for example `C:/Users/<you>/AppData/Local/cargo-target/snipmux`) to avoid file locks and multi-GB cloud sync traffic.

</details>

### Building from Source

SnipMux requires **no `vcpkg`, no `clang`, and no C `libav*` development headers**:

```bash
git clone https://github.com/SMAbbasHussain/snipmux.git
cd snipmux

# Run unit + real FFmpeg integration tests
cargo test --workspace

# Build and launch the release app
cargo run --release -p snipmux -- path/to/video.mp4
```

You can also launch `snipmux` without arguments and drag-and-drop any media file directly onto the window.

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Space` | Play / Pause |
| `Left` / `Right` | Step 1 frame backward / forward |
| `Shift + Left` / `Shift + Right` | Jump to previous / next keyframe |
| `Home` / `End` | Jump to start / end of media |
| `I` / `O` | Set active segment In / Out point at playhead |
| `S` | Split segment at playhead |
| `Ctrl + Z` / `Ctrl + Shift + Z` (`Ctrl + Y`) | Undo / Redo |
| `+` / `-` / `0` | Zoom timeline in / out / fit |
| `Mouse Wheel` / `Middle Drag` | Cursor-anchored zoom / horizontal pan |
| `Ctrl + O` | Open media file |
| `Ctrl + E` | Open lossless export modal |
| `Esc` | Close modal |

---

## Architecture

```mermaid
flowchart LR
    File["Media File (MP4 / MKV / MOV / WebM / TS)"] --> Core["media-core (Pure Rust)"]
    Core -->|"Zero-scan MP4/MKV (<1ms)"| Index["MediaInfo + KeyframeIndex + CutList"]
    File -->|"Fallback / Decode / Copy"| Engine["media-engine (Async Tokio)"]
    Engine -->|"Coalesced YUV420p"| GPU["app: WGSL Video Shader (wgpu)"]
    Engine -->|"8 kHz PCM Stream"| Wave["media-core: 4-LOD PeakPyramid"]
    Engine -->|"cpal Audio Clock"| UI["app: Iced 0.14 Studio UI"]
    Index --> UI
    Wave --> UI
    UI -->|"Lossless -c copy / Concat"| Export["Output Clip(s)"]
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for crate boundaries, invariants, and extension points.

---

## Roadmap

- [x] **v0.1 — Pure-Rust Lossless Trimmer & Remuxer:** Zero-scan MP4/MKV keyframe parsers, GPU YUV420p viewport, 120fps waveform timeline, keyframe snapping, multi-segment lossless merge/separate export, Windows + Linux CI.
- [ ] **v0.2 — Smart Cut & Automation:** Frame-accurate partial-GOP re-encoding only on non-keyframe cut edges, silence-based auto-split, chapter export, and project `.snipmux.json` save/load UI.
- [ ] **v0.3 — Subtitle & Offline Vulkan AI Workbench:** Native SRT/VTT/ASS subtitle lane directly beneath the waveform, CPS/overlap linter, and optional `--features whisper-vulkan` offline speech-to-subtitle alignment via `whisper-rs`.

---

## Contributing & Community

Contributions of all sizes—from tricky MP4/MKV edge cases and UI refinements to Phase 2 subtitle tooling—are welcome!

- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR
- Review our [Code of Conduct](CODE_OF_CONDUCT.md) and [Security Policy](SECURITY.md)
- Track release history in [CHANGELOG.md](CHANGELOG.md)

## License

Dual-licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
