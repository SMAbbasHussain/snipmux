<div align="center">

# SnipMux

**Pure-Rust, zero-Electron GPU lossless video trimmer, Smart Cutter & offline Subtitle/Whisper AI workbench for Windows and Linux.**

[![CI](https://github.com/SMAbbasHussain/snipmux/actions/workflows/ci.yml/badge.svg)](https://github.com/SMAbbasHussain/snipmux/actions/workflows/ci.yml)
[![GitHub Release](https://img.shields.io/github/v/release/SMAbbasHussain/snipmux?color=2dd4bf)](https://github.com/SMAbbasHussain/snipmux/releases/latest)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-2dd4bf.svg)](LICENSE-MIT)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-f59e0b.svg)](https://www.rust-lang.org)
[![Platforms: Windows & Linux](https://img.shields.io/badge/platform-Windows%20%7C%20Linux-38bdf8.svg)](#download-prebuilt-binaries)

*Cut, Smart-Cut, auto-trim silences, transcode to AV1/ProRes/H.265/HDR→SDR, edit bilingual SRT/VTT/ASS subtitles, run local Whisper word-level Karaoke, and remux multi-gigabyte videos—without shipping a 250 MB Chromium runtime.*

<br />

<img src="docs/assets/screenshot-main.png" alt="SnipMux v0.8 pure-Rust GPU lossless video trimmer, Smart Cutter, and Subtitle Workbench showing YUV420p video preview, live caption overlay, waveform silence gaps, chapter markers, auto-split chunks, live LUFS meter, and subtitle cue lane" width="960" />

</div>

---

## Why SnipMux?

Desktop video trimmers typically force an uncomfortable trade-off: **Electron wrappers** that bundle an entire Chromium browser just to drive FFmpeg, or **aging legacy GUIs** lacking responsive waveforms, Smart Cut, and integrated subtitle editing.

**SnipMux** is built from scratch in pure Rust on `iced 0.14` and `wgpu` (Vulkan / DirectX 12):

| Capability | SnipMux (Pure Rust + `wgpu`) | Typical Electron Trimmer | Legacy Native GUI |
|---|---|---|---|
| **Binary Footprint** | **~14.1 MiB** single native executable (`1.4 MiB` CLI) | 150–250+ MB Chromium bundle | 30–100 MB |
| **MP4 / MKV Open & Keyframes** | **< 1 ms** pure-Rust zero-scan parser | Spawns `ffprobe` / media scans | Slow full-file index |
| **Idle CPU (Paused Session)** | **0.0%** (0 wakeups/sec + auto-reaping scrub pipe) | Continuous Chromium + renderer ticks | Polled timers |
| **Video Rendering & Scrubbing** | **GPU WGSL YUV420p shader** + warm scrub pipe & 64 MB LRU cache | Browser `<video>` / codec limits | CPU blit / dated UI |
| **Audio Waveform & Timeline** | **6-LOD peak pyramid + 2-layer GPU-cached canvas** | Canvas / WebAudio bottlenecks | Often absent or static |
| **Cutting, Muxing & Transcode** | **Parallel `-c copy`, Smart Cut, external tracks, Demux All, AV1/ProRes/HDR→SDR** | Sequential / experimental | Separate muxer & encoder |
| **Subtitles & Local AI** | **SRT/VTT/ASS, Bilingual, CPS lint & offline Whisper `-ojf` Karaoke** | External tools required | Separate subtitle app |
| **Build Friction** | **`cargo build`** (zero `vcpkg` / C `libav*` headers) | Node + Electron + native addons | Complex C++/Qt toolchains |

---

## Measured Benchmarks

Measured on an 8-thread Windows 11 laptop (`Intel Iris Xe` via Vulkan/DX12) using the stripped `--release` build (`v0.3.0`, see [docs/PERF.md](docs/PERF.md) for full methodology and optimization log):

| Benchmark | Measured Result | Reference / Speedup |
|---|---:|---:|
| **60s 1080p MP4 index** (`112.2 MB`, 30 keyframes) | **0.22 ms** | `825.7 ms` `ffprobe` (**3,696× faster**) |
| **60s 1080p MKV index** (`112.1 MB`, 30 keyframes) | **0.17 ms** | `183.3 ms` `ffprobe` (**1,076× faster**) |
| **6-segment 1080p Lossless Separate export** | **300.2 ms** | `1,167.3 ms` sequential (**3.89× faster**) |
| **6-segment 1080p Lossless Merge export** | **549.2 ms** | `1,855.4 ms` sequential (**3.38× faster**) |
| **4-segment 1080p Mid-GOP Smart Cut Merge** | **4,471.0 ms** | `7,855.5 ms` sequential (**1.76× faster**) |
| **10,000× `active_cues_at` (5,000 cues)** | **1.06 ms** | `30.76 ms` linear scan (**29.0× faster**) |
| **5,000-cue subtitle CPS/overlap lint** | **0.72 ms** | `2.43 ms` baseline (**3.38× faster**, zero-alloc) |
| **Paused/idle CPU (720p video + waveform + subs)** | **0.0 ms / 2.5 s** | **0 wakeups/sec** adaptive subscription |
| **Stripped release binary** (`snipmux.exe`, `v0.8.1`) | **14.08 MiB** (`1.44 MiB` CLI) | −37.0% GUI / −43.1% CLI vs `v0.8.0` (single native exe) |
| **Orphan FFmpeg processes** (rapid scrub / close) | **0** | `kill_on_drop` + latest-wins actor |

Reproduce both benchmarks locally:

```bash
# Pure-Rust MP4/MKV container indexing vs ffprobe
cargo run --release -p media-core --example probe_bench

# Parallel multi-segment export, Smart Cut, PeakPyramid, and 5,000-cue subtitle benchmark
cargo run --release -p media-engine --example perf_bench
```

---

## Features

### Instant Pure-Rust Container Indexing (`media-core`)
- **Zero-scan MP4 / MOV (`ISOBMFF`):** Parses `ftyp`, `moov`, `mvhd`, `tkhd`, `mdhd`, `elst`, `stsd`, `stts`, `ctts`, `stss`, and `udta/chpl` chapters directly in safe Rust—skipping 64-bit `largesize` `mdat` boxes (`>4 GB`) and reading EOF `moov` without touching video payloads.
- **Zero-scan MKV / WebM (`EBML`):** Follows `SeekHead` pointers straight to `Info`, `Tracks`, `Chapters`, and `Cues` with strict allocation guards—stopping before `Cluster` data.
- **Automatic `ffprobe` Fallback:** Transparently handles MPEG-TS, AVI, fragmented MP4 (`mvex`), or live-streamed MKV files lacking `Cues`, normalizing shifted `start_time` PTS offsets to a zero-based integer microsecond timeline.

### GPU Video Viewport & 2-Layer Cached Timeline (`app`)
- **Color-Accurate WGSL YUV420p Shader:** Hardware studio-swing `BT.709`, `BT.601`, and `BT.2020` conversion with automatic sRGB target linearization (`format.is_srgb()`), letterboxed aspect-ratio preservation, toggleable **4K GPU Hardware Decode** (`-hwaccel auto` with CPU fallback), draggable **9:16 Vertical Shorts/Reels Reframe Guide**, and interactive **Freeform Crop & Privacy Blur / Pixelate** masks.
- **Synchronized A/V Playback & Preview Cuts Only:** Prerolled Frame-0 + audio clock sync gate, **Preview Cuts Only** mode (`P`) that jumps seamlessly over cut-out segments live, variable playback speed (`0.5×`–`2.0×`) with pitch-preserving `atempo`, `J/K/L` shuttle controls, preview volume/mute, persistent preferences, `Open Recent`, crash-recovery autosave, and full-resolution frame snapshots (`Ctrl+Shift+S`).
- **Zero-Idle-CPU & Warm Scrub Pipe Architecture:** Adaptive `subscription()` runs at 60 Hz during playback/scrubbing, 20 Hz for background progress bars, and **0 Hz (0% idle CPU)** once paused; a persistent **Warm Forward Scrub Pipe** + bounded **64 MB zero-copy `Arc<[u8]>` LRU frame cache** delivers instant frame stepping forward and backward while auto-reaping idle pipes after 1.2 s.
- **2-Layer Cached Canvas + Hover Filmstrip:** Background, ruler, progressive timeline filmstrip, 1,600-bar `PeakPyramid` waveform, segments, keyframe ticks, chapter markers, and subtitle cues are cached on the GPU (`canvas::Cache`); hovering any point on the timeline pops up an instant framed video thumbnail preview card.
- **Multi-Track Audio Switcher & Live Loudness Meter:** Switch live monitored audio streams on multi-track recordings (updating playback, waveform, and Whisper input on the fly) with live zero-extra-pass **Integrated LUFS**, **Peak dBFS**, and **CLIP** warning telemetry.

### Lossless Cutting, Smart Cut, Batch Join & Automation (`media-engine`)
- **Parallel Multi-Segment `-c copy` Export & Non-Linear Reordering:** Reorder clips (`↑`/`↓`) for non-linear highlight assembly, customize separate-clip filename templates (`{name}_seg{num}_{label}`, `{start}`, `{end}`), inspect live estimated output file size, embed zero-reencode cover art thumbnails (`attached_pic`), apply lossless **display-matrix rotation** (`0°/90°/180°/270°`), and remux to `.mp4`, `.mkv`, `.mov`, or `.webm`.
- **Frame-Accurate Smart Cut & GPU Hardware Encoding:** Re-encodes *only* the leading partial GOP before the next keyframe while stream-copying the remaining body losslessly; auto-detects verified GPU encoders (**NVENC / QSV / AMF / VideoToolbox**) with transparent CPU fallback for transcoding presets, crop/blur FX, and speed/timelapse (`0.5×–8×`) / reverse exports.
- **Audio-Only Extraction, Multi-Track Mixdown & `-14 LUFS` Loudness Norm:** Extract `.mp3`, `.wav`, `.flac`, or `.m4a` in one click, mix multi-track OBS recordings (`amix`) with per-track dB gain steppers, and normalize broadcast loudness to **-14 LUFS** (`loudnorm`).
- **Batch Folder Queue & Multi-File Lossless Joiner:** Drag-and-drop multiple clips to batch remux, auto-trim black frames, or convert to quick-share / audio presets in parallel—or concatenate compatible clips losslessly in the Batch Joiner.
- **External Tracks, Stream Sync & Demux All:** Mux external audio, subtitle, or video files losslessly (`+ External Track`), adjust per-stream `-itsoffset` sync delay (`±ms`), edit track title, ISO 639-2 language tag, and `default`/`forced` dispositions (saved in `.snipmux.json`), or extract every stream losslessly in one click (**Demux All Tracks**).
- **Custom Transcode Workbench, HDR10→SDR & Audio/FX Filters:** Transcode directly to **H.264**, **H.265**, **AV1** (GPU `av1_nvenc`/`av1_qsv`/`av1_amf` or CPU `libsvtav1`/`libaom-av1`), or **ProRes 422** (`.mov`) with CRF/Mbps modes, resolution downscaling (`4K`/`1080p`/`720p`/`480p`), **HDR10→SDR** (`zscale` + Hable `tonemap`), **Video & Audio Fade-In/Out**, **Voice Denoise** (`highpass` + `afftdn`), and scaled alpha **PNG/Logo Watermark Overlays**.
- **Smart Auto-Cut, Auto-Split Chunks & FFmpeg Command Inspector:** One-click **Silence Auto-Cut** directly from the `PeakPyramid` (`-40 dB` / `-32 dB` / `-24 dB`), **Scene-Change Auto-Split** (`gt(scene,0.35)`), **Black-Frame Auto-Trim**, **Auto-Split Chunks** (fixed `30s`/`60s`/`5m`, N equal parts `2×`/`4×`, or `<10M`/`<50M` max size), editable **Chapter Markers**, and a collapsible **Inspect & Copy FFmpeg Command** drawer inside the Export Modal.
- **Quick-Share & Target-Size Presets:** One-click delivery presets alongside lossless copy: **Discord <10 MB** (auto-calculated bitrate), **Animated GIF** (palette-optimized), **Animated WebP**, **H.265 Archive**, and **9:16 Vertical Shorts** (`1080×1920`).
- **Pro NLE Cut-List Exporters:** Export your cut list cleanly to **CMX 3600 EDL** (DaVinci Resolve / Premiere Pro), **FCPXML v1.10**, **YouTube Chapters (`.txt`)**, and **RFC 4180 CSV**.

### Integrated Subtitle Workbench, Text-Driven Editing & Offline Whisper AI
- **Native SRT / VTT / ASS Engine + Live WYSIWYG Preview:** Full parse/serialize round-trip, `O(log N + k)` active cue lookup, live WYSIWYG video caption overlay (Broadcast, Shorts Bold Yellow, word-sweep Karaoke, Minimal Mono), live transcript **Search & Bulk Find/Replace** (`Ctrl+F`), draggable timeline cue lane, inline text editor with focus guards, and named Undo/Redo labels.
- **Transcript-Driven Video Editing (Local Descript-Style):** Click **Cut Video** on any spoken cue to carve that sentence straight out of the lossless video cut list, **Cut Fillers** to strip `"um"`/`"uh"`/`"erm"` hesitations from both transcript and video, or **Keep Spoken** for instant podcast jump-cuts.
- **Custom Caption Styles, Word-Level Karaoke & Bilingual Subtitles:** Parse true Whisper `-ojf` word-level timestamps for exact animated **Karaoke (`\kf`)** and live WYSIWYG word highlighting; switch between **Broadcast**, **Shorts Bold Yellow**, **Karaoke**, **Minimal Mono**, or the full **Custom Caption Style Editor** (font, size `34–96px`, colors, bold, box, outline, `Top`/`Mid`/`Bot` alignment); toggle **Bilingual Subtitle Mode** (`+Trans` aligner + dual-line video preview & ASS/SRT export).
- **Real-Time CPS Linter, Auto-Balance, Strip HI & Sync Tools:** Flags high reading speed (`>20 CPS`), overlaps, empty text, short/long cues, and `>2` lines directly on the timeline and inspector, with one-click **Fix Overlaps**, **Auto-Balance Lines** (`<=42ch`), **Strip HI/SDH** (`[MUSIC]`/`(sighs)`/`♪`), and **FPS Drift (`23.976↔25/24`) + 2-Point Linear Sync**.
- **100% Local Offline Whisper + One-Click Engine & Model Installer:** Built-in 1-click `whisper-cli` installer (pure-Rust ZIP extraction) and streaming GGML model downloader (`tiny.en`, `base.en`, `small`, `medium`) with live progress, cancellation, and verified **SHA-256** checksums—plus optional in-process `--features whisper-vulkan` (`whisper-rs`).

### Headless CLI (`snipmux-cli`)
Automate probing, rendering saved `.snipmux.json` projects, batch joining, and exporting EDL/YouTube/CSV/FCPXML cut lists in scripts and CI:

```bash
snipmux-cli probe video.mp4 --json
snipmux-cli render edit.snipmux.json -o output.mp4 --preset lossless
snipmux-cli render edit.snipmux.json -o short.mp4 --preset 9x16 --subtitles burn --caption-style karaoke
snipmux-cli render edit.snipmux.json -o clips.mp4 --mode separate --template "{num}-{label}_{start}"
snipmux-cli join part1.mp4 part2.mp4 -o combined.mp4
snipmux-cli batch raw1.mkv raw2.mkv -o out_dir --preset discord --normalize-lufs --hw-encode
snipmux-cli export-cutlist edit.snipmux.json --format edl -o timeline.edl
```

---

## Quick Start

### Download Prebuilt Binaries

Grab the latest stripped **Windows** (`.zip`) or **Linux** (`.deb` / `.tar.gz`) binaries + `SHA256SUMS.txt` from **[GitHub Releases](https://github.com/SMAbbasHussain/snipmux/releases/latest)**—no Rust toolchain required:

- **Windows (`x86_64`):** Download `snipmux-v*-windows-x86_64.zip`, extract, and ensure FFmpeg is installed (`winget install Gyan.FFmpeg`) or placed beside `snipmux.exe`.
- **Linux (`x86_64` Debian/Ubuntu):** Install the `.deb` package (`sudo apt install ./snipmux_*_amd64.deb`, which pulls `ffmpeg` automatically) or extract `snipmux-v*-linux-x86_64.tar.gz`.

### Prerequisites (Building from Source)
- **Rust** `1.88+` (`rustup`, `cargo`)
- **`ffmpeg` & `ffprobe`** on `PATH` (or placed beside the `snipmux` binary, or configured via `SNIPMUX_FFMPEG` / `SNIPMUX_FFPROBE`)
- *(Optional, for offline AI subtitles)* `whisper-cli` on `PATH` (or `SNIPMUX_WHISPER_CLI`) plus any local GGML `.bin` model (e.g. `ggml-base.en.bin`)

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

Default builds require **no `vcpkg`, no `clang`, and no C `libav*` development headers**:

```bash
git clone https://github.com/SMAbbasHussain/snipmux.git
cd snipmux

# Run unit + real FFmpeg integration tests
cargo test --workspace

# Build and launch the release app (accepts any video/audio file or .snipmux.json project)
cargo run --release -p snipmux -- path/to/video.mp4
```

Optional in-process Whisper Vulkan GPU feature (requires `cmake` + Vulkan SDK):

```bash
cargo build --release -p media-engine --features whisper-vulkan
```

You can also launch `snipmux` without arguments and drag-and-drop any media file, `.snipmux.json` project, or `.srt`/`.vtt`/`.ass` subtitle file directly onto the window.

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Space` | Play / Pause |
| `P` | Toggle Preview Cuts Only (skip cut-out segments live) |
| `J` / `K` / `L` | Shuttle slower/back · Pause · Faster (up to `2×`) |
| `Left` / `Right` | Step 1 frame backward / forward |
| `Shift + Left` / `Shift + Right` | Jump to previous / next keyframe |
| `Tab` / `Shift + Tab` | Jump to next / previous clip |
| `Del` / `Shift + Del` | Toggle active clip keep/cut · Delete active clip |
| `Home` / `End` | Jump to start / end of media |
| `I` / `O` | Set active segment In / Out point at playhead |
| `S` | Split segment at playhead |
| `M` | Cycle cut mode (`Prev KF` / `Nearest` / `Exact` / `Smart Cut`) |
| `G` | Toggle draggable 9:16 Shorts / Reels reframe guide |
| `Ctrl + F` | Find & bulk-replace inside transcript subtitles |
| `1` / `2` / `3` | Switch Segments / Subtitles / Streams inspector tab |
| `Ctrl + Z` / `Ctrl + Shift + Z` (`Ctrl + Y`) | Named Undo / Redo (Cuts or Subtitles) |
| `+` / `-` / `0` | Zoom timeline in / out / fit |
| `Mouse Wheel` / `Middle Drag` | Cursor-anchored zoom / horizontal pan |
| `Ctrl + O` | Open media file |
| `Ctrl + S` / `Ctrl + Shift + O` | Save / Load `.snipmux.json` project |
| `Ctrl + Shift + S` | Save full-resolution frame snapshot (PNG/JPG/WebP) |
| `Ctrl + E` | Open export dialog (Lossless / Smart Cut / Presets) |
| `F1` / `Esc` | Open Keyboard Shortcuts Guide / Close modal or menu |

---

## Architecture

```mermaid
flowchart LR
    File["Media / .snipmux.json / .srt/.vtt/.ass"] --> Core["media-core (Pure Rust)"]
    Core -->|"Zero-scan MP4/MKV (<1ms)"| Index["MediaInfo + Keyframes + Chapters + CutList"]
    Core -->|"O(log N) SRT/VTT/ASS + Linter"| Subs["SubtitleTrack + SmartCutPlan"]
    File -->|"Fallback / Decode / Parallel Copy"| Engine["media-engine (Async Tokio)"]
    Engine -->|"Coalesced YUV420p"| GPU["app: WGSL Video Shader (wgpu)"]
    Engine -->|"8 kHz PCM Stream"| Wave["media-core: 6-LOD PeakPyramid"]
    Engine -->|"cpal MasterClock"| UI["app: Iced 0.14 (2-Layer Cached Canvas)"]
    Engine -->|"16 kHz WAV -> whisper-cli / whisper-rs"| Subs
    Index --> UI
    Subs --> UI
    Wave --> UI
    UI -->|"Parallel -c copy / Smart Cut / Soft-Mux / Burn-In"| Export["Output Clip(s) + Subtitles"]
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for crate boundaries and invariants, and [docs/PERF.md](docs/PERF.md) for the complete performance audit and benchmark methodology.

---

## Roadmap

- [x] **v0.1 — Pure-Rust Lossless Trimmer & Remuxer:** Zero-scan MP4/MKV keyframe parsers, GPU YUV420p viewport, multi-LOD waveform timeline, keyframe snapping, multi-segment lossless merge/separate export, Windows + Linux CI.
- [x] **v0.2 — Smart Cut & Automation:** Frame-accurate partial-GOP re-encoding only on non-keyframe cut edges, silence-based auto-split, MP4 `chpl` / MKV chapter markers & chapter-to-segment loading, inline segment renaming, and `.snipmux.json` project save/load.
- [x] **v0.3 — Subtitle & Offline Whisper AI Workbench:** Native SRT/VTT/ASS parser/serializer, `O(log N)` live caption overlay, draggable timeline cue lane, real-time CPS/overlap linter, embedded subtitle extraction, cut-synchronized Sidecar/Soft-Mux/Burn-In export, offline `whisper-cli` + optional `--features whisper-vulkan` (`whisper-rs`), full-app audit, and parallel export / zero-idle-CPU performance release.
- [x] **v0.4 — Daily-Driver NLE Polish:** Synchronized A/V playback clock, variable playback speed (`0.5×–2×`), `J/K/L` shuttle, volume/mute, hover tooltips & top dropdown menu bar (`F1` shortcuts), full-res frame snapshots (`Ctrl+Shift+S`), progressive timeline filmstrip & hover thumbnail preview, scene-change & black-frame auto-cut, multi-file lossless Batch Joiner, and 4K hardware decode toggle.
- [x] **v0.5 — Power-User & Pro Interop:** Lossless display-matrix rotation (`0°/90°/180°/270°`), container title & chapter editor, multi-track audio monitor switcher with live LUFS/Peak dBFS loudness meter, CMX 3600 EDL / FCPXML v1.10 / YouTube Chapters / CSV cut-list exporters, and one-click SHA-256 verified Whisper model downloader.
- [x] **v0.6 — Creator & Automation Powerhouse:** Descript-style transcript-driven video cutting (Cut Cue From Video, Cut Fillers, Keep Spoken), Shorts/Reels animated Karaoke (`\kf`) & styled ASS presets, 9:16 vertical safe-zone guide overlay, Quick-Share target-size presets (Discord 10 MB, GIF, WebP, H.265, 9:16 Shorts), and headless `snipmux-cli` workspace binary.
- [x] **v0.7 — Studio Usability & Hardware Acceleration Wave:** Live Preview Cuts Only (`P`), direct clip shortcuts (`Tab`/`Del`), named Undo/Redo labels, persistent settings (`prefs.json`) + `Open Recent` + crash-recovery autosave, non-linear clip reordering + custom separate-clip filename templates + estimated output size, draggable 9:16 reframe + live WYSIWYG caption styles, transcript Search & Find/Replace (`Ctrl+F`) + 1-click `whisper-cli` installer, interactive Freeform Crop & Privacy Blur/Pixelate masks, Audio-Only export (`.mp3`/`.wav`/`.flac`/`.m4a`) + multi-track `amix` gain mixdown + `-14 LUFS` loudness normalization, GPU hardware encoding auto-detection (`NVENC`/`QSV`/`AMF`/`VideoToolbox`) with CPU fallback, clip speed/timelapse (`0.5×–8×`) & reverse + lossless cover thumbnails, Batch Folder Queue processor (GUI + `snipmux-cli batch`), and automated GitHub Releases (`.zip`, `.tar.gz`, `.deb`, SHA-256).
- [x] **v0.8 — Incumbent Parity & Zero-Latency Scrub Wave:** External audio/subtitle/video lossless track muxing, per-stream sync delay (`-itsoffset`), editable track language/title/`default`/`forced` dispositions & one-click lossless **Demux All Tracks**; true Whisper `-ojf` word-level karaoke timestamps, Bilingual Subtitle Mode (`+Trans` + dual-line WYSIWYG & ASS export), Auto-Balance lines (`<=42ch`), Hearing-Impaired (`[MUSIC]`/`(SDH)`) stripping, and 2-Point / FPS drift sync (`23.976↔25/24`); Custom Transcode Workbench (H.264/H.265/AV1/ProRes 422, CRF/Mbps, resolution scaling, HDR10→SDR `zscale`/Hable tone-mapping, video+audio fade-in/out, and `afftdn` voice denoise); Custom Caption Style Editor (font, size, colors, outline, box, Top/Mid/Bot alignment) + PNG Watermark Overlay; Auto-Split chunks (fixed duration, N equal parts, `<10M`/`<50M` max size) + live Inspect & Copy FFmpeg Command drawer; and zero-latency warm forward scrub pipe + bounded 64 MB LRU decoded frame cache.

---

## Contributing & Community

Contributions of all sizes—from tricky container edge cases and codec hints to UI refinements—are welcome!

- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR
- Review our [Code of Conduct](CODE_OF_CONDUCT.md) and [Security Policy](SECURITY.md)
- Track release history in [CHANGELOG.md](CHANGELOG.md)

## License

Dual-licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
