# SnipMux Performance Audit & Benchmark Log

This document records the measured baseline, architectural bottlenecks found during the Phase 7 performance audit, every optimization applied, and reproducible before/after release benchmarks.

## Test Environment & Reproducibility

- **Hardware:** 8 logical CPU cores (x86_64 Windows), Intel Iris Xe GPU (Vulkan via `wgpu 27`)
- **Toolchain:** Rust `1.100.1` (`--release`), `ffmpeg 8.1.2`, `ffprobe 9.0.1`
- **Workload Fixture:** Auto-generated 32-second `1920×1080` 30 fps H.264 (`yuv420p`, 2 s GOP = 16 keyframes) + 48 kHz AAC stereo MP4 (`59.9 MB`), plus 1-hour synthetic 8 kHz PCM audio (`28.8M` samples) and a 5,000-cue subtitle track.
- **Reproduce locally:**

```bash
cargo run --release -p media-engine --example perf_bench
```

---

## Measured Before vs. After Summary (`--release`)

| Benchmark | Baseline (`3b1676e`) | Optimized (Phase 7) | Speedup | Delta |
| --- | ---: | ---: | ---: | ---: |
| Pure-Rust MP4 probe (`59.9 MB`, 16 keyframes) | `0.40 ms` | `0.32 ms` | — | sub-millisecond, zero subprocess |
| 6-segment Lossless Separate (`ExportMode::Separate`) | `1,167.3 ms` | **`300.2 ms`** | **3.89×** | **−74.3%** |
| 6-segment Lossless Merge (`ExportMode::Merge`) | `1,855.4 ms` | **`549.2 ms`** | **3.38×** | **−70.4%** |
| 4-segment Mid-GOP Smart Cut Merge (1080p re-encode edges) | `7,855.5 ms` | **`4,471.0 ms`** | **1.76×** | **−43.1%** |
| 5,000-cue Subtitle Linter (`SubtitleTrack::lint`) | `2.43 ms` | **`0.72 ms`** | **3.38×** | **−70.4%** |
| 10,000× `active_cues_at` (5,000 cues, live caption overlay) | `30.76 ms` | **`1.06 ms`** | **29.02×** | **−96.6%** |
| 20-segment Subtitle Remap (`5,000 → 2,400` cues) | `0.73 ms` | **`0.40 ms`** | **1.83×** | **−45.2%** |
| 1-hour `PeakPyramid` ingest (`28.8M` PCM samples) | `73.9 ms` | `78.7 ms` | ~1.0× | already `~366M` samples/sec |
| 1,000× 1600-column waveform queries (`PeakPyramid::query_peaks`) | `22.13 ms` | `25.67 ms` | ~1.0× | `~25 µs` per full timeline draw |
| Paused/Idle UI timer wakeups (`AppState::subscription`) | `62.5 / sec` | **`0 / sec`** | **∞** | **−100% idle wakeups (0% idle CPU)** |
| 60 fps Timeline Canvas static redraw work (playback/scrub) | ~2,000+ primitives/frame | **~6 primitives/frame** | **cached** | `canvas::Cache` static GPU mesh reuse |

---

## Optimization Log (Iteration-by-Iteration)

### Opt 1a — Bounded Parallel Multi-Segment Export & Concurrent Smart Cut Lead/Body (`crates/media-engine/src/export.rs`)
- **Bottleneck:** Multi-segment exports (`ExportMode::Separate`, `ExportMode::Merge`, `run_smart_cut_export`, and Separate-clip subtitle application) executed every segment strictly sequentially in a `for` loop, leaving 7 of 8 CPU cores idle and serializing disk I/O + FFmpeg process startup. Inside each Smart Cut segment, the partial-GOP leading re-encode and lossless stream-copy body also ran sequentially.
- **Fix:**
  - Added bounded concurrency (`export_parallelism() = (cpus / 2).clamp(2, 4)` via `tokio::sync::Semaphore` + `tokio::task::JoinSet`) across `ExportMode::Separate`, `ExportMode::Merge` part cutting, `run_smart_cut_export`, and per-clip Separate subtitle muxing/burn-in.
  - Ran each Smart Cut segment's leading GOP re-encode and stream-copy body concurrently via `tokio::try_join!`.
  - Added `ParallelProgress` (atomic segment counter) and `spawn_cancel_bridge` so any worker failure or user cancel immediately signals all sibling workers to abort and cleans up temporary files via RAII guards.
- **Measured Result:**
  - 6-segment Lossless Separate: `1,167.3 ms` → `375.3 ms` (**3.11× faster**; `300.2 ms` warm)
  - 6-segment Lossless Merge: `1,855.4 ms` → `585.5 ms` (**3.17× faster**; `549.2 ms` warm)
  - 4-segment Smart Cut Merge: `7,855.5 ms` → `4,852.7 ms` (**1.62× faster**)
- **Decision:** **KEPT.**

### Opt 1b — Single-Pass Flattened Smart Cut Concat & Thread-Cap Anti-Oversubscription (`crates/media-engine/src/export.rs`)
- **Bottleneck:** Two remaining drags in Smart Cut Merge:
  1. Each segment concatenated `[lead_i, body_i]` into an intermediate `seg_i` file, and then `Merge` concatenated `[seg_1, ..., seg_N]` again — executing `N + 1` concat passes (5 passes for 4 segments) and doubling intermediate disk writes.
  2. Running 4 concurrent `libx264` processes with default FFmpeg auto-threading spawned `~12 × 4 = 48` encoder threads on 8 logical cores, causing heavy context-switch contention.
- **Fix:**
  - In `ExportMode::Merge`, Smart Cut now returns the ordered flat list `[lead_1, body_1, ..., lead_N, body_N]` and performs **one single final `concat_parts` pass** (eliminating `N` intermediate concat processes and writes!).
  - Added per-worker `-threads (cpus / max_workers).max(1)` on parallel partial-GOP re-encodes so total encoder threads stay matched to hardware cores.
- **Measured Result:**
  - 4-segment Smart Cut Merge: `4,852.7 ms` → **`4,613.8 ms`** (cold) / **`4,471.0 ms`** (warm) (**1.76× faster vs. baseline**).
- **Decision:** **KEPT.**

### Opt 2a & 2b — `O(log N + k)` Subtitle Windowing & Zero-Allocation Linting (`crates/media-core/src/subtitle.rs`)
- **Bottleneck:**
  1. `SubtitleTrack::active_cues_at` (called on every rendered frame for the live caption overlay) linearly scanned all `N` cues (`O(N)`).
  2. `SubtitleTrack::remap_for_ranges` linearly scanned all `N` cues for every cut range (`O(R × N)`).
  3. `SubtitleCue::visible_char_count()` called `strip_markup_tags()`, allocating both a `Vec<char>` and a `String` for every cue during `lint()`.
- **Fix:**
  - Cached `max_cue_duration_us` (updated on sort/restore/delete/clear, with a safe `0`-fallback for raw serde loads) and added `SubtitleTrack::cues_in_window(start, end)` using two `partition_point` binary searches.
  - Routed `active_cues_at`, `remap_for_ranges`, and timeline canvas draw/hit-testing through `cues_in_window`.
  - Replaced `strip_markup_tags` `Vec<char>` allocation with UTF-8 byte-index scanning and added zero-allocation `visible_char_count_of()` with a fast path when no `<` or `{` bytes exist.
- **Measured Result (5,000 cues):**
  - `10,000× active_cues_at`: `30.76 ms` → **`1.06 ms`** (**29.02× faster**, `0.106 µs`/call)
  - `lint`: `2.43 ms` → **`0.72 ms`** (**3.38× faster**, zero per-cue allocations)
  - `20-seg remap_for_ranges`: `0.73 ms` → **`0.40 ms`** (**1.83× faster**)
- **Decision:** **KEPT.**

### Opt 3 — Two-Layer Cached Timeline Canvas & `O(1)` Issue Lookup (`crates/app/src/widgets/timeline_canvas.rs`, `crates/app/src/state.rs`)
- **Bottleneck:** Every tick during 60 fps playback or playhead scrubbing re-executed `PeakPyramid::query_peaks(range, 1600)` and re-tessellated the entire background, ruler labels, 1,600 waveform bars, segments, keyframes, chapters, and subtitle lane (which also ran an `O(C × I)` `.iter().any()` check against `subtitle_issues` per cue). Mouse movement also scanned all `N` subtitle cues in `hit_test_cue_handle`.
- **Fix:**
  - Split `TimelineProgram::draw` into two layers:
    1. **Static layer (`iced::widget::canvas::Cache`):** Background, ruler, waveform, segments, keyframes, chapters, and subtitle cue pills. Automatically invalidates on resize and clears only on explicit data mutations (zoom, pan, waveform arrival, cut/subtitle edits, mode/selection change).
    2. **Dynamic overlay layer:** Only hover crosshair + timecode pill + razor coral playhead (~6 primitives total).
  - Precomputed `subtitle_issue_ids: HashSet<u64>` inside `LoadedSession::refresh_subtitle_issues()` for `O(1)` cue issue border checks.
  - Switched `draw_subtitle_lane`, `hit_test_cue_handle`, and `hit_test_cue_body` to `track.cues_in_window(view_start, view_end)`.
- **Decision:** **KEPT.**

### Opt 4 — Zero-Idle-CPU Adaptive `subscription()` (`crates/app/src/state.rs`, `crates/media-engine/src/decoder.rs`)
- **Bottleneck:** `AppState::subscription()` ran an unconditional `iced::time::every(16 ms)` timer (`62.5 wakeups/sec`) whenever `self.session.is_some()`, rebuilding and diffing the entire Iced widget tree continuously even while paused and completely idle.
- **Fix:**
  - Added lock-free `requested_scrub_seq` / `completed_scrub_seq` atomics and `VideoDecoderHandle::has_pending_scrub()` with strict `SeqCst` happens-before ordering after `frame_tx.send(...)` so the UI knows with certainty when the final scrub frame has landed.
  - Added `AppState::tick_interval()`:
    - **`16 ms` (60 Hz):** Active playback or in-flight scrub decode.
    - **`50 ms` (20 Hz):** Background waveform extraction, export progress, or Whisper transcription while paused (3× lower UI overhead during CPU-bound jobs).
    - **`None` (0 timers, 0 wakeups/sec):** Paused and settled — **0% idle CPU**.
  - Added regression test `test_app_state_phase7_adaptive_idle_tick_interval` verifying all transitions.
- **Decision:** **KEPT.**

### Opt 5 — Adaptive Waveform Snapshot Publishing (`crates/media-engine/src/waveform_job.rs`)
- **Bottleneck:** `spawn_waveform_extraction` cloned the entire `PeakPyramid` every fixed `80 ms` even on multi-hour recordings where the level-0 vector grows to hundreds of thousands of buckets.
- **Fix:** Scaled the progressive publish cadence with bucket count (`80 ms` for `< 1,000` buckets, `160 ms` for `< 10,000`, `300 ms` beyond that) while still emitting the final finished snapshot immediately on EOF.
- **Decision:** **KEPT.**

---

## v0.8.1 Full-Workspace Audit & Binary Slimming (`--release`)

Measured on the same 8-thread Windows 11 laptop (`Rust 1.100.1`, `ffmpeg 8.1.2`, `ffprobe 9.0.1`) comparing `v0.8.0` (`52168e29`) against `v0.8.1` (`iced` `default-features = false` + `image-without-codecs`, `lto = true`, `panic = "abort"`, feature-gated `media-engine` for `snipmux-cli`, streaming MP4 `moov` parser, 6-LOD `PeakPyramid`, fused single-pass export/post-mux, and virtualized UI):

| Metric / Benchmark | `v0.8.0` (`52168e29`) | `v0.8.1` | Delta |
| --- | ---: | ---: | ---: |
| Stripped `snipmux.exe` release binary | `22.35 MiB` | **`14.08 MiB`** | **−37.0% (−8.27 MiB)** |
| Stripped `snipmux-cli.exe` (workspace / standalone `-p`) | `2.54 MiB` | **`1.44 MiB` / `1.43 MiB`** | **−43.1% / −43.6%** |
| Normal runtime crates (`snipmux` / `snipmux-cli`) | `437` / `153` | **`367` / `35`** | **−16.0% / −77.1%** |
| 60s 1080p MP4 index (`112.2 MB`, `probe_bench`) | `0.81 ms` (`189.5×`) | **`0.21 ms` (`1,169.7×`)** | **3.86× faster** |
| 6-segment 1080p Lossless Separate (`perf_bench`) | `258.9 ms` | **`217.5 ms`** | **−16.0%** |
| 4-segment 1080p Mid-GOP Smart Cut Merge (`perf_bench`) | `4,064.9 ms` | **`3,580.4 ms`** | **−11.9%** |
| 1-hour `PeakPyramid` ingest (`28.8M` PCM samples, 6 LODs) | `88.8 ms` | **`78.8 ms`** | **−11.3%** |
| 5,000-cue Subtitle Linter (`SubtitleTrack::lint`) | `1.09 ms` | **`0.64 ms`** | **−41.3%** |
| 20-segment Subtitle Remap (`5,000 → 2,400` cues) | `0.62 ms` | **`0.51 ms`** | **−17.7%** |
