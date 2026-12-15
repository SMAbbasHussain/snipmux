# Contributing to SnipMux

Thank you for your interest in contributing to **SnipMux**! Whether you are fixing a container parser edge case, adding a new protocol/codec helper, improving the `iced` GPU UI, or helping build Phase 2 (Subtitle Editor + local Vulkan `whisper-rs`), contributions are welcome.

## Development Setup

SnipMux intentionally requires **zero C `libav*` dev headers, zero `vcpkg`, and zero `clang`** for standard builds.

### Prerequisites
- **Rust** `1.85+` (`rustup`, `cargo`, `clippy`, `rustfmt`)
- **`ffmpeg` & `ffprobe`** available on `PATH` (used by runtime media workers and integration tests)
- **Windows:** Visual Studio Build Tools (`VCTools` / MSVC linker)
- **Linux (Ubuntu/Debian):**
  ```bash
  sudo apt-get update && sudo apt-get install -y \
    pkg-config ffmpeg libasound2-dev libgtk-3-dev \
    libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev
  ```

### Workspace Layout
- `crates/media-core`: Pure-Rust domain logic (zero UI, zero async, zero C bindings). Keep this crate fast, deterministic, and thoroughly unit-tested.
- `crates/media-engine`: Async FFmpeg/ffprobe worker orchestration, coalesced YUV420p decoder, progressive waveform extraction, `cpal` audio playback, and lossless `-c copy` export.
- `crates/app`: Pure-Rust `iced 0.14` (`wgpu`) GPU desktop application.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for deeper design notes.

## Before Opening a Pull Request

Run the full local quality gate before pushing:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Guidelines
- **Integer timestamps only:** Use `TimestampUs(i64)` in `media-core` and `media-engine`; avoid floating-point math for timeline state or export arguments.
- **No leaked subprocesses:** Every spawned `ffmpeg`/`ffprobe` process must go through `media_engine::discovery::configure_command` (`kill_on_drop(true)` + `CREATE_NO_WINDOW` on Windows).
- **Test real failure modes:** Container parser and exporter PRs should include focused tests (synthetic fixtures or small FFmpeg-generated clips in `std::env::temp_dir()`).
- **Conventional Commits:** Prefix commit messages with `feat:`, `fix:`, `perf:`, `docs:`, `refactor:`, `test:`, or `chore:`.

## Licensing

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in SnipMux is dual-licensed under **MIT OR Apache-2.0**, without any additional terms or conditions.
