use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command, is_executable_file};
use media_core::SubtitleTrack;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};

static TRANSCRIBE_COUNTER: AtomicU64 = AtomicU64::new(1);
const MAX_WHISPER_STDERR_LINE_BYTES: usize = 4_096;

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WhisperModelPreset {
    TinyEn,
    #[default]
    BaseEn,
    Small,
    Medium,
}

impl WhisperModelPreset {
    pub const ALL: &'static [Self] = &[Self::TinyEn, Self::BaseEn, Self::Small, Self::Medium];

    pub fn label(self) -> &'static str {
        match self {
            Self::TinyEn => "tiny.en (~75 MB)",
            Self::BaseEn => "base.en (~142 MB)",
            Self::Small => "small (~466 MB, multi-lang)",
            Self::Medium => "medium (~1.5 GB, high accuracy)",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::TinyEn => "ggml-tiny.en.bin",
            Self::BaseEn => "ggml-base.en.bin",
            Self::Small => "ggml-small.bin",
            Self::Medium => "ggml-medium.bin",
        }
    }

    pub fn download_url(self) -> &'static str {
        match self {
            Self::TinyEn => {
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en.bin"
            }
            Self::BaseEn => {
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin"
            }
            Self::Small => {
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin"
            }
            Self::Medium => {
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-medium.bin"
            }
        }
    }

    pub fn expected_sha256(self) -> &'static str {
        match self {
            Self::TinyEn => "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f",
            Self::BaseEn => "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002",
            Self::Small => "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
            Self::Medium => "6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208",
        }
    }

    pub fn expected_size_bytes(self) -> u64 {
        match self {
            Self::TinyEn => 77_704_715,
            Self::BaseEn => 147_964_211,
            Self::Small => 487_601_967,
            Self::Medium => 1_533_763_059,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TranscribeRequest {
    pub input: PathBuf,
    pub audio_stream_idx: usize,
    pub model_path: PathBuf,
    /// ISO language code (e.g. `"en"`, `"auto"`, `"es"`, `"ja"`).
    pub language: String,
    pub use_gpu: bool,
    /// Optional explicit path to `whisper-cli` executable (otherwise auto-discovered).
    pub whisper_cli_override: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct TranscribeProgress {
    pub fraction: f32,
    pub status: String,
}

/// Platform-standard local directory where Whisper GGML `.bin` models are cached.
pub fn default_models_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local).join("snipmux").join("models");
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg).join("snipmux").join("models");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("snipmux")
                .join("models");
        }
    }
    std::env::temp_dir().join("snipmux_models")
}

/// Platform-standard local directory where managed `whisper-cli` binaries are installed.
pub fn default_whisper_bin_dir() -> PathBuf {
    default_models_dir().join("bin")
}

/// Scans `default_models_dir()` for any already-downloaded GGML Whisper `.bin` models.
pub fn discover_local_models() -> Vec<(Option<WhisperModelPreset>, PathBuf)> {
    let dir = default_models_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
        {
            let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let preset = WhisperModelPreset::ALL
                .iter()
                .copied()
                .find(|m| m.filename().eq_ignore_ascii_case(fname));
            found.push((preset, p));
        }
    }
    found
}

/// Locates an external `whisper-cli` (`whisper.cpp`) binary if installed.
/// Avoids matching generic Python `openai-whisper`'s `whisper` CLI which has incompatible flags.
pub fn discover_whisper_cli(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = override_path
        && is_executable_file(p)
    {
        return Some(p.to_path_buf());
    }
    if let Ok(env_p) = std::env::var("SNIPMUX_WHISPER_CLI") {
        let p = PathBuf::from(env_p);
        if is_executable_file(&p) {
            return Some(p);
        }
    }

    let names: &[&str] = if cfg!(windows) {
        &["whisper-cli.exe", "whisper-cpp.exe"]
    } else {
        &["whisper-cli", "whisper-cpp"]
    };

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for name in names {
            let cand = dir.join(name);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }

    // Check SnipMux's managed Whisper CLI bin directory (including 1-level nested release folders).
    let bin_dir = default_whisper_bin_dir();
    if bin_dir.is_dir() {
        for name in names {
            let cand = bin_dir.join(name);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
        if let Ok(entries) = std::fs::read_dir(&bin_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    for name in names {
                        let cand = p.join(name);
                        if is_executable_file(&cand) {
                            return Some(cand);
                        }
                    }
                }
            }
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        let dirs: Vec<PathBuf> = std::env::split_paths(&path_os).collect();
        for name in names {
            for dir in &dirs {
                let cand = dir.join(name);
                if is_executable_file(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    None
}

/// Extracts 16 kHz mono 16-bit PCM WAV required by Whisper models.
pub async fn extract_whisper_wav_16k(
    tools: &ToolPaths,
    input: &Path,
    audio_stream_idx: usize,
    dest_wav: &Path,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args([
            "-map",
            &format!("0:{audio_stream_idx}"),
            "-map_metadata",
            "-1",
            "-vn",
            "-sn",
            "-dn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(dest_wav)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let mut stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut s = String::new();
        if let Some(ref mut err) = stderr {
            let _ = err.read_to_string(&mut s).await;
        }
        s
    });

    let mut cancel_open = true;
    let status = loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err(MediaEngineError::Cancelled);
                    }
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            st = child.wait() => break st?,
        }
    };

    let stderr_msg = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let detail = if stderr_msg.trim().is_empty() {
            "failed to extract 16 kHz mono WAV audio for Whisper".to_string()
        } else {
            stderr_msg.trim().to_string()
        };
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: detail,
        });
    }
    Ok(())
}

/// Runs `whisper-cli` with streaming `\r`/`\n` stderr progress parsing and full cancellation support.
#[allow(clippy::too_many_arguments)]
async fn run_whisper_cli_streaming(
    cli_path: &Path,
    model_path: &Path,
    wav_path: &Path,
    language: &str,
    out_prefix: &Path,
    use_gpu: bool,
    with_ojf: bool,
    progress_tx: &mpsc::UnboundedSender<TranscribeProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(std::process::ExitStatus, String), MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let mut cmd = configure_command(cli_path);
    cmd.arg("-m").arg(model_path).arg("-f").arg(wav_path);
    if with_ojf {
        cmd.args(["-l", language, "-osrt", "-ojf", "-pp", "-of"]);
    } else {
        cmd.args(["-l", language, "-osrt", "-pp", "-of"]);
    }
    cmd.arg(out_prefix);
    if !use_gpu {
        cmd.arg("-ng");
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let mut err_lines: VecDeque<String> = VecDeque::with_capacity(16);

    let mut process_line = |raw: &[u8]| {
        let trimmed = String::from_utf8_lossy(raw).trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        if let Some(pct) = parse_whisper_progress_percent(&trimmed) {
            let _ = progress_tx.send(TranscribeProgress {
                fraction: (0.2 + 0.78 * (pct / 100.0)).clamp(0.2, 0.98),
                status: format!("Transcribing locally... {pct:.0}%"),
            });
        } else {
            if err_lines.len() >= 15 {
                err_lines.pop_front();
            }
            err_lines.push_back(trimmed);
        }
    };

    if let Some(mut stderr) = child.stderr.take() {
        let mut chunk = [0u8; 1024];
        let mut line_buf = Vec::<u8>::with_capacity(256);
        let mut cancel_open = true;

        loop {
            tokio::select! {
                biased;
                changed = cancel_rx.changed(), if cancel_open => {
                    match changed {
                        Ok(()) if *cancel_rx.borrow() => {
                            drop(stderr);
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            return Err(MediaEngineError::Cancelled);
                        }
                        Ok(()) => {}
                        Err(_) => cancel_open = false,
                    }
                }
                read_res = stderr.read(&mut chunk) => {
                    match read_res? {
                        0 => {
                            if !line_buf.is_empty() {
                                process_line(&line_buf);
                                line_buf.clear();
                            }
                            break;
                        }
                        n => {
                            for &b in &chunk[..n] {
                                if b == b'\n' || b == b'\r' {
                                    if !line_buf.is_empty() {
                                        process_line(&line_buf);
                                        line_buf.clear();
                                    }
                                } else if line_buf.len() < MAX_WHISPER_STDERR_LINE_BYTES {
                                    line_buf.push(b);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let status = child.wait().await?;
    let joined = err_lines.into_iter().collect::<Vec<_>>().join(" | ");
    Ok((status, joined))
}

/// Runs local offline Whisper transcription (via compiled `--features whisper-vulkan` in-process
/// `whisper-rs` when enabled, or auto-discovered `whisper-cli` sidecar binary).
pub async fn run_whisper_transcription(
    tools: &ToolPaths,
    req: TranscribeRequest,
    progress_tx: mpsc::UnboundedSender<TranscribeProgress>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<SubtitleTrack, MediaEngineError> {
    if !req.model_path.is_file() {
        return Err(MediaEngineError::InvalidExport(format!(
            "Whisper GGML model file not found: {} (download a model into {} or select a local .bin file)",
            req.model_path.display(),
            default_models_dir().display()
        )));
    }

    // Verify a Whisper engine is available BEFORE extracting the 16 kHz WAV file!
    let use_in_process = cfg!(feature = "whisper") && req.whisper_cli_override.is_none();
    let cli_path_opt = if use_in_process {
        None
    } else {
        match discover_whisper_cli(req.whisper_cli_override.as_deref()) {
            Some(p) => Some(p),
            None => {
                return Err(MediaEngineError::InvalidExport(format!(
                    "No Whisper engine available. Either place `whisper-cli` (from whisper.cpp) on PATH or next to SnipMux (or set SNIPMUX_WHISPER_CLI), or compile SnipMux with `--features whisper-vulkan`. Models folder: {}",
                    default_models_dir().display()
                )));
            }
        }
    };

    let uid = TRANSCRIBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_dir =
        std::env::temp_dir().join(format!("snipmux_whisper_{}_{uid}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await?;
    let _temp_guard = TempDirGuard(temp_dir.clone());
    let wav_path = temp_dir.join("audio_16k.wav");

    let _ = progress_tx.send(TranscribeProgress {
        fraction: 0.1,
        status: "Extracting 16 kHz mono audio...".into(),
    });

    extract_whisper_wav_16k(
        tools,
        &req.input,
        req.audio_stream_idx,
        &wav_path,
        &mut cancel_rx,
    )
    .await?;

    #[cfg(feature = "whisper")]
    if use_in_process {
        return run_in_process_whisper_rs(&wav_path, &req, &progress_tx, cancel_rx).await;
    }

    let Some(cli_path) = cli_path_opt else {
        return Err(MediaEngineError::Internal(
            "whisper-cli path missing despite non-in-process mode".into(),
        ));
    };
    let language = if req.language.trim().is_empty() {
        "auto"
    } else {
        req.language.trim()
    };

    let out_prefix = temp_dir.join("transcript");
    let _ = progress_tx.send(TranscribeProgress {
        fraction: 0.2,
        status: if req.use_gpu {
            "Transcribing locally with Whisper (GPU)...".into()
        } else {
            "Transcribing locally with Whisper (CPU)...".into()
        },
    });

    let (status, joined) = run_whisper_cli_streaming(
        &cli_path,
        &req.model_path,
        &wav_path,
        language,
        &out_prefix,
        req.use_gpu,
        true,
        &progress_tx,
        &mut cancel_rx,
    )
    .await?;

    if !status.success() {
        // Fallback for older whisper-cli builds that do not recognize `-ojf`,
        // using the exact same cancellable streaming runner so cancel & progress keep working.
        let looks_like_ojf_unsupported = joined.contains("-ojf")
            || (joined.contains("unknown argument") && !joined.contains("-ng"));
        if looks_like_ojf_unsupported {
            let (retry_status, retry_err) = run_whisper_cli_streaming(
                &cli_path,
                &req.model_path,
                &wav_path,
                language,
                &out_prefix,
                req.use_gpu,
                false,
                &progress_tx,
                &mut cancel_rx,
            )
            .await?;
            if !retry_status.success() {
                return Err(MediaEngineError::ProcessFailed {
                    tool: "whisper-cli",
                    message: retry_err,
                });
            }
        } else {
            return Err(MediaEngineError::ProcessFailed {
                tool: "whisper-cli",
                message: joined,
            });
        }
    }

    // Prefer `-ojf` full JSON output (true per-word timings for Karaoke), falling back to `.srt`.
    let json_path = temp_dir.join("transcript.json");
    let mut track = if let Ok(json_content) = tokio::fs::read_to_string(&json_path).await
        && let Ok(parsed) = SubtitleTrack::parse_whisper_json(&json_content)
        && !parsed.is_empty()
    {
        parsed
    } else {
        let srt_path = temp_dir.join("transcript.srt");
        let srt_content = tokio::fs::read_to_string(&srt_path).await.map_err(|e| {
            MediaEngineError::Parse(format!("whisper-cli did not produce transcript.srt: {e}"))
        })?;
        SubtitleTrack::parse_srt(&srt_content)
            .map_err(|e| MediaEngineError::Parse(e.to_string()))?
    };
    track.language = Some(language.to_string());
    track.title = Some("Whisper AI Transcript".into());

    let _ = progress_tx.send(TranscribeProgress {
        fraction: 1.0,
        status: format!("Transcribed {} cue(s)", track.len()),
    });
    Ok(track)
}

/// Extracts exact PCM `data` chunk bytes from a RIFF/WAVE buffer (skipping any `LIST/INFO` chunks).
#[allow(dead_code)]
fn extract_wav_data_chunk(wav_bytes: &[u8]) -> &[u8] {
    if wav_bytes.len() < 12 || &wav_bytes[0..4] != b"RIFF" || &wav_bytes[8..12] != b"WAVE" {
        return wav_bytes.get(44..).unwrap_or(&[]);
    }
    let mut off = 12usize;
    while off + 8 <= wav_bytes.len() {
        let id = &wav_bytes[off..off + 4];
        let size = u32::from_le_bytes([
            wav_bytes[off + 4],
            wav_bytes[off + 5],
            wav_bytes[off + 6],
            wav_bytes[off + 7],
        ]) as usize;
        off += 8;
        let end = off.saturating_add(size).min(wav_bytes.len());
        if id == b"data" {
            return &wav_bytes[off..end];
        }
        // RIFF chunks are word-aligned (2 bytes).
        off = end.saturating_add(size & 1);
    }
    &[]
}

#[cfg(feature = "whisper")]
async fn run_in_process_whisper_rs(
    wav_path: &Path,
    req: &TranscribeRequest,
    progress_tx: &mpsc::UnboundedSender<TranscribeProgress>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<SubtitleTrack, MediaEngineError> {
    use media_core::{SubtitleFormat, TimestampUs};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let wav_bytes = tokio::fs::read(wav_path).await?;
    let model_path = req.model_path.clone();
    let language = if req.language.trim().is_empty() {
        "auto".to_string()
    } else {
        req.language.trim().to_string()
    };
    let use_gpu = req.use_gpu;
    let tx = progress_tx.clone();
    let aborted = Arc::new(AtomicBool::new(*cancel_rx.borrow()));
    let aborted_watcher = aborted.clone();
    let watcher = tokio::spawn(async move {
        while cancel_rx.changed().await.is_ok() {
            if *cancel_rx.borrow() {
                aborted_watcher.store(true, Ordering::Release);
                break;
            }
        }
    });

    let aborted_worker = aborted.clone();
    let res = tokio::task::spawn_blocking(move || {
        let samples: Vec<f32> = {
            let pcm_bytes = extract_wav_data_chunk(&wav_bytes);
            pcm_bytes
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                .collect()
        };
        // Release raw 16-bit WAV buffer before allocating Whisper model tensors (~33-50% RAM savings).
        drop(wav_bytes);

        if aborted_worker.load(Ordering::Acquire) {
            return Err(MediaEngineError::Cancelled);
        }

        let _ = tx.send(TranscribeProgress {
            fraction: 0.25,
            status: "Loading Whisper model into memory...".into(),
        });

        let mut ctx_params = WhisperContextParameters::default();
        ctx_params.use_gpu(use_gpu);
        let ctx =
            WhisperContext::new_with_params(model_path.to_string_lossy().as_ref(), ctx_params)
                .map_err(|e| MediaEngineError::Internal(format!("whisper-rs init failed: {e}")))?;

        let mut state = ctx
            .create_state()
            .map_err(|e| MediaEngineError::Internal(format!("whisper-rs state failed: {e}")))?;

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_translate(false);
        if language != "auto" {
            params.set_language(Some(&language));
        }
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(true);

        let abort_cb_flag = aborted_worker.clone();
        params.set_abort_callback_safe(move || abort_cb_flag.load(Ordering::Acquire));

        let prog_tx = tx.clone();
        params.set_progress_callback_safe(move |pct: i32| {
            let p = (pct as f32).clamp(0.0, 100.0);
            let _ = prog_tx.send(TranscribeProgress {
                fraction: (0.35 + 0.63 * (p / 100.0)).clamp(0.35, 0.98),
                status: format!("Transcribing locally... {p:.0}%"),
            });
        });

        let _ = tx.send(TranscribeProgress {
            fraction: 0.35,
            status: "Running local Whisper inference...".into(),
        });

        let full_res = state.full(params, &samples);
        if aborted_worker.load(Ordering::Acquire) {
            return Err(MediaEngineError::Cancelled);
        }
        full_res
            .map_err(|e| MediaEngineError::Internal(format!("whisper-rs inference failed: {e}")))?;

        let n = state.full_n_segments().unwrap_or(0);
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        track.language = Some(language);
        track.title = Some("Whisper AI Transcript".into());
        for i in 0..n {
            let text = state.full_get_segment_text(i).unwrap_or_default();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let t0_cs = state.full_get_segment_t0(i).unwrap_or(0);
            let t1_cs = state.full_get_segment_t1(i).unwrap_or(0);
            let start = TimestampUs(t0_cs.saturating_mul(10_000).max(0));
            let end = TimestampUs(
                t1_cs
                    .saturating_mul(10_000)
                    .max(start.0.saturating_add(100_000)),
            );
            let _ = track.add_cue(start, end, trimmed);
        }

        let _ = tx.send(TranscribeProgress {
            fraction: 1.0,
            status: format!("Transcribed {} cue(s)", track.len()),
        });
        Ok(track)
    })
    .await
    .map_err(|e| MediaEngineError::Internal(format!("whisper worker panicked: {e}")))?;

    watcher.abort();
    res
}

fn parse_whisper_progress_percent(line: &str) -> Option<f32> {
    // Matches `whisper_print_progress_callback: progress =  45%` (even with trailing text).
    let idx = line.find("progress")?;
    let tail = &line[idx..];
    let eq = tail.find('=')?;
    let after = tail[eq + 1..].trim();
    let num_part = after.split('%').next()?.trim();
    let val = num_part.parse::<f32>().ok()?;
    val.is_finite().then(|| val.clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_whisper_progress_line() {
        assert_eq!(
            parse_whisper_progress_percent("whisper_print_progress_callback: progress =  65%"),
            Some(65.0)
        );
        assert_eq!(
            parse_whisper_progress_percent("progress = 80% (eta 2s)"),
            Some(80.0)
        );
        assert_eq!(parse_whisper_progress_percent("progress = NaN%"), None);
        assert_eq!(parse_whisper_progress_percent("random log line"), None);
    }

    #[test]
    fn test_extract_wav_data_chunk_skips_list_info() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&0u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        // LIST chunk with INFO metadata
        wav.extend_from_slice(b"LIST");
        wav.extend_from_slice(&8u32.to_le_bytes());
        wav.extend_from_slice(b"INFOtest");
        // Actual PCM data chunk
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(extract_wav_data_chunk(&wav), &[1, 2, 3, 4]);
    }
}
