use crate::MediaEngineError;
use crate::discovery::{ToolPaths, configure_command};
use media_core::SubtitleTrack;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};

static TRANSCRIBE_COUNTER: AtomicU64 = AtomicU64::new(1);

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
pub fn discover_whisper_cli(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = override_path
        && p.is_file()
    {
        return Some(p.to_path_buf());
    }
    if let Ok(env_p) = std::env::var("SNIPMUX_WHISPER_CLI") {
        let p = PathBuf::from(env_p);
        if p.is_file() {
            return Some(p);
        }
    }

    let names: &[&str] = if cfg!(windows) {
        &["whisper-cli.exe", "whisper-cpp.exe", "whisper.exe"]
    } else {
        &["whisper-cli", "whisper-cpp", "whisper"]
    };

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for name in names {
                let cand = dir.join(name);
                if cand.is_file() {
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
    let status = tokio::select! {
        changed = cancel_rx.changed() => {
            if changed.is_ok() && *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaEngineError::Cancelled);
            }
            child.wait().await?
        }
        st = child.wait() => st?
    };

    if !status.success() {
        return Err(MediaEngineError::ProcessFailed {
            tool: "ffmpeg",
            message: "failed to extract 16 kHz mono WAV audio for Whisper".into(),
        });
    }
    Ok(())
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

    let uid = TRANSCRIBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_dir =
        std::env::temp_dir().join(format!("snipmux_whisper_{}_{uid}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await?;
    let wav_path = temp_dir.join("audio_16k.wav");

    let _ = progress_tx.send(TranscribeProgress {
        fraction: 0.1,
        status: "Extracting 16 kHz mono audio...".into(),
    });

    let result = async {
        extract_whisper_wav_16k(tools, &req.input, req.audio_stream_idx, &wav_path, &mut cancel_rx)
            .await?;

        #[cfg(feature = "whisper")]
        {
            if req.whisper_cli_override.is_none() {
                return run_in_process_whisper_rs(&wav_path, &req, &progress_tx).await;
            }
        }

        let Some(cli_path) = discover_whisper_cli(req.whisper_cli_override.as_deref()) else {
            return Err(MediaEngineError::InvalidExport(format!(
                "No Whisper engine available. Either place `whisper-cli` (from whisper.cpp) on PATH or next to SnipMux (or set SNIPMUX_WHISPER_CLI), or compile SnipMux with `--features whisper-vulkan`. Models folder: {}",
                default_models_dir().display()
            )));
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

        let mut cmd = configure_command(&cli_path);
        cmd.arg("-m")
            .arg(&req.model_path)
            .arg("-f")
            .arg(&wav_path)
            .args(["-l", &req.language, "-osrt", "-pp", "-of"])
            .arg(&out_prefix);
        if !req.use_gpu {
            cmd.arg("-ng");
        }
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let stderr = child.stderr.take();
        let mut stderr_lines = stderr.map(|s| BufReader::new(s).lines());
        let mut err_tail = String::new();

        if let Some(ref mut lines) = stderr_lines {
            loop {
                tokio::select! {
                    changed = cancel_rx.changed() => {
                        if changed.is_ok() && *cancel_rx.borrow() {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            return Err(MediaEngineError::Cancelled);
                        }
                    }
                    line_res = lines.next_line() => {
                        match line_res? {
                            Some(line) => {
                                if let Some(pct) = parse_whisper_progress_percent(&line) {
                                    let _ = progress_tx.send(TranscribeProgress {
                                        fraction: (0.2 + 0.78 * (pct / 100.0)).clamp(0.2, 0.98),
                                        status: format!("Transcribing locally... {pct:.0}%"),
                                    });
                                } else if !line.trim().is_empty() {
                                    err_tail = line;
                                }
                            }
                            None => break,
                        }
                    }
                }
            }
        }

        let status = child.wait().await?;
        if !status.success() {
            return Err(MediaEngineError::ProcessFailed {
                tool: "whisper-cli",
                message: err_tail,
            });
        }

        let srt_path = temp_dir.join("transcript.srt");
        let srt_content = tokio::fs::read_to_string(&srt_path).await.map_err(|e| {
            MediaEngineError::Parse(format!("whisper-cli did not produce transcript.srt: {e}"))
        })?;
        let mut track = SubtitleTrack::parse_srt(&srt_content)
            .map_err(|e| MediaEngineError::Parse(e.to_string()))?;
        track.language = Some(req.language.clone());
        track.title = Some("Whisper AI Transcript".into());

        let _ = progress_tx.send(TranscribeProgress {
            fraction: 1.0,
            status: format!("Transcribed {} cue(s)", track.len()),
        });
        Ok(track)
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    result
}

#[cfg(feature = "whisper")]
async fn run_in_process_whisper_rs(
    wav_path: &Path,
    req: &TranscribeRequest,
    progress_tx: &mpsc::UnboundedSender<TranscribeProgress>,
) -> Result<SubtitleTrack, MediaEngineError> {
    use media_core::{SubtitleFormat, TimestampUs};
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

    let wav_bytes = tokio::fs::read(wav_path).await?;
    let model_path = req.model_path.clone();
    let language = req.language.clone();
    let use_gpu = req.use_gpu;
    let tx = progress_tx.clone();

    tokio::task::spawn_blocking(move || {
        // Skip 44-byte RIFF/WAVE header; convert s16le PCM to normalized f32.
        let pcm_bytes = wav_bytes.get(44..).unwrap_or(&[]);
        let samples: Vec<f32> = pcm_bytes
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
            .collect();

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

        let _ = tx.send(TranscribeProgress {
            fraction: 0.4,
            status: "Running local Whisper inference...".into(),
        });

        state
            .full(params, &samples)
            .map_err(|e| MediaEngineError::Internal(format!("whisper-rs inference failed: {e}")))?;

        let n = state.full_n_segments().unwrap_or(0);
        let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
        track.language = Some(language);
        track.title = Some("Whisper AI Transcript".into());
        for i in 0..n {
            let text = state.full_get_segment_text(i).unwrap_or_default();
            let t0_cs = state.full_get_segment_t0(i).unwrap_or(0);
            let t1_cs = state.full_get_segment_t1(i).unwrap_or(0);
            let start = TimestampUs((t0_cs * 10_000).max(0));
            let end = TimestampUs((t1_cs * 10_000).max(start.0 + 100_000));
            let _ = track.add_cue(start, end, text.trim());
        }

        let _ = tx.send(TranscribeProgress {
            fraction: 1.0,
            status: format!("Transcribed {} cue(s)", track.len()),
        });
        Ok(track)
    })
    .await
    .map_err(|e| MediaEngineError::Internal(format!("whisper worker panicked: {e}")))?
}

fn parse_whisper_progress_percent(line: &str) -> Option<f32> {
    // Matches `whisper_print_progress_callback: progress =  45%`
    let idx = line.find("progress")?;
    let tail = &line[idx..];
    let eq = tail.find('=')?;
    let after = tail[eq + 1..].trim();
    let num_str = after.strip_suffix('%').unwrap_or(after).trim();
    num_str.parse::<f32>().ok().map(|v| v.clamp(0.0, 100.0))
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
        assert_eq!(parse_whisper_progress_percent("random log line"), None);
    }
}
