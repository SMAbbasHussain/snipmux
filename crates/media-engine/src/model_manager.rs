use crate::MediaEngineError;
use crate::subtitles::replace_file;
use crate::transcribe::{
    WhisperModelPreset, default_models_dir, default_whisper_bin_dir, discover_whisper_cli,
};
use flate2::Crc;
use flate2::read::DeflateDecoder;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch};

static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(1);
static SHARED_HTTP_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();

/// Hard caps on ZIP extraction to prevent zip-bomb OOM crashes.
const MAX_ZIP_ENTRY_BYTES: usize = 128 * 1024 * 1024;
const MAX_ZIP_TOTAL_BYTES: usize = 256 * 1024 * 1024;

fn shared_http_client() -> Result<&'static reqwest::Client, MediaEngineError> {
    match SHARED_HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .user_agent(concat!("SnipMux/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("HTTP client setup failed: {e}"))
    }) {
        Ok(client) => Ok(client),
        Err(msg) => Err(MediaEngineError::Internal(msg.clone())),
    }
}

#[derive(Debug, Clone)]
pub struct ModelDownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub fraction: f32,
    pub status: String,
}

struct PartFileGuard {
    path: PathBuf,
    armed: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn format_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn validate_safe_filename(filename: &str) -> Result<&str, MediaEngineError> {
    let trimmed = filename.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains('\0')
    {
        return Err(MediaEngineError::InvalidExport(format!(
            "unsafe download filename `{filename}`"
        )));
    }
    Ok(trimmed)
}

fn is_allowed_whisper_release_url(url: &str) -> bool {
    url.starts_with("https://github.com/ggml-org/whisper.cpp/")
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://release-assets.githubusercontent.com/")
}

/// Downloads a Whisper GGML model preset into `default_models_dir()` with streaming progress,
/// instant cancellation, atomic `.part` swap, and full SHA-256 verification.
pub async fn download_whisper_preset(
    preset: WhisperModelPreset,
    progress_tx: mpsc::UnboundedSender<ModelDownloadProgress>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<PathBuf, MediaEngineError> {
    let dest_dir = default_models_dir();
    download_whisper_model(
        preset.download_url(),
        &dest_dir,
        preset.filename(),
        Some(preset.expected_sha256()),
        Some(preset.expected_size_bytes()),
        progress_tx,
        cancel_rx,
    )
    .await
}

/// Downloads a model file from `url` into `dest_dir/filename`, computing SHA-256 on the fly
/// and atomically renaming from `.part` only after integrity verification succeeds.
pub async fn download_whisper_model(
    url: &str,
    dest_dir: &Path,
    filename: &str,
    expected_sha256: Option<&str>,
    expected_size: Option<u64>,
    progress_tx: mpsc::UnboundedSender<ModelDownloadProgress>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<PathBuf, MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let filename = validate_safe_filename(filename)?;

    tokio::fs::create_dir_all(dest_dir).await?;
    let final_path = dest_dir.join(filename);
    let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let part_path = dest_dir.join(format!("{filename}.{}_{seq}.part", std::process::id()));
    let mut part_guard = PartFileGuard::new(part_path.clone());

    let _ = progress_tx.send(ModelDownloadProgress {
        downloaded_bytes: 0,
        total_bytes: expected_size,
        fraction: 0.0,
        status: format!("Connecting to download {filename}…"),
    });

    let client = shared_http_client()?;
    let mut cancel_open = true;

    let send_fut = client.get(url).send();
    tokio::pin!(send_fut);
    let mut response = loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => return Err(MediaEngineError::Cancelled),
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            res = &mut send_fut => {
                break res.map_err(|e| MediaEngineError::Internal(format!("Download request failed: {e}")))?;
            }
        }
    };

    if !response.status().is_success() {
        return Err(MediaEngineError::Internal(format!(
            "Download server returned HTTP {}",
            response.status()
        )));
    }

    let total_bytes = response.content_length().or(expected_size);
    let mut file = tokio::fs::File::create(&part_path).await?;
    let mut hasher = Sha256::new();
    let mut downloaded_bytes: u64 = 0;
    let mut last_emit = Instant::now();

    loop {
        if *cancel_rx.borrow() {
            return Err(MediaEngineError::Cancelled);
        }
        let next_chunk = tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => return Err(MediaEngineError::Cancelled),
                    Ok(()) => continue,
                    Err(_) => {
                        cancel_open = false;
                        continue;
                    }
                }
            }
            chunk = response.chunk() => {
                chunk.map_err(|e| MediaEngineError::Internal(format!("Download stream interrupted: {e}")))?
            }
        };

        let Some(bytes) = next_chunk else {
            break;
        };
        if bytes.is_empty() {
            continue;
        }
        file.write_all(&bytes).await?;
        hasher.update(&bytes);
        downloaded_bytes = downloaded_bytes.saturating_add(bytes.len() as u64);

        if last_emit.elapsed() >= Duration::from_millis(80) {
            let fraction = total_bytes
                .filter(|&tot| tot > 0)
                .map(|tot| (downloaded_bytes as f32 / tot as f32).clamp(0.0, 0.99))
                .unwrap_or(0.0);
            let status = match total_bytes {
                Some(tot) if tot > 0 => format!(
                    "Downloading {filename} ({} / {})",
                    format_mb(downloaded_bytes),
                    format_mb(tot),
                ),
                _ => format!("Downloading {filename} ({})", format_mb(downloaded_bytes)),
            };
            let _ = progress_tx.send(ModelDownloadProgress {
                downloaded_bytes,
                total_bytes,
                fraction,
                status,
            });
            last_emit = Instant::now();
        }
    }

    file.flush().await?;
    drop(file);

    if downloaded_bytes == 0 {
        return Err(MediaEngineError::Internal(
            "Downloaded model file was empty.".into(),
        ));
    }

    let actual_hex = format_hex_lower(&hasher.finalize());
    if let Some(expected) = expected_sha256
        && !actual_hex.eq_ignore_ascii_case(expected.trim())
    {
        return Err(MediaEngineError::Internal(format!(
            "SHA-256 verification failed for {filename} (expected {}, got {actual_hex})",
            expected.trim()
        )));
    }

    replace_file(&part_path, &final_path).await?;
    part_guard.disarm();

    let _ = progress_tx.send(ModelDownloadProgress {
        downloaded_bytes,
        total_bytes: Some(downloaded_bytes),
        fraction: 1.0,
        status: format!("Verified {filename} (SHA-256 OK)"),
    });

    Ok(final_path)
}

const WHISPER_RELEASES_API: &str =
    "https://api.github.com/repos/ggml-org/whisper.cpp/releases/latest";
const WHISPER_WIN_X64_FALLBACK: &str =
    "https://github.com/ggml-org/whisper.cpp/releases/download/v1.7.6/whisper-bin-x64.zip";

/// Extracts regular files from a standard ZIP archive (STORE or DEFLATE) safely into `dest_dir`,
/// placing the executable and its sibling shared libraries in the same directory with zip-slip,
/// zip-bomb, overflow, and CRC-32 integrity protection.
fn extract_zip_flat_to_dir(
    zip_bytes: &[u8],
    dest_dir: &Path,
) -> Result<Vec<PathBuf>, MediaEngineError> {
    if zip_bytes.len() < 22 {
        return Err(MediaEngineError::Parse("ZIP archive is too small".into()));
    }
    let search_start = zip_bytes.len().saturating_sub(65_557);
    let eocd_pos = (search_start..=zip_bytes.len() - 22)
        .rev()
        .find(|&i| &zip_bytes[i..i + 4] == b"PK\x05\x06")
        .ok_or_else(|| {
            MediaEngineError::Parse("ZIP end-of-central-directory signature not found".into())
        })?;

    let read_u16 = |off: usize| -> Result<u16, MediaEngineError> {
        let end = off
            .checked_add(2)
            .ok_or_else(|| MediaEngineError::Parse("ZIP header offset overflow".into()))?;
        let slice = zip_bytes
            .get(off..end)
            .ok_or_else(|| MediaEngineError::Parse("truncated ZIP header".into()))?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    };
    let read_u32 = |off: usize| -> Result<u32, MediaEngineError> {
        let end = off
            .checked_add(4)
            .ok_or_else(|| MediaEngineError::Parse("ZIP header offset overflow".into()))?;
        let slice = zip_bytes
            .get(off..end)
            .ok_or_else(|| MediaEngineError::Parse("truncated ZIP header".into()))?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };

    let entry_count = read_u16(eocd_pos + 10)? as usize;
    let cd_offset = read_u32(eocd_pos + 16)? as usize;

    std::fs::create_dir_all(dest_dir)?;
    let mut extracted = Vec::new();
    let mut cursor = cd_offset;
    let mut total_extracted_bytes: usize = 0;

    for _ in 0..entry_count {
        let sig_end = cursor
            .checked_add(4)
            .ok_or_else(|| MediaEngineError::Parse("ZIP central directory overflow".into()))?;
        if zip_bytes.get(cursor..sig_end) != Some(b"PK\x01\x02".as_slice()) {
            return Err(MediaEngineError::Parse(
                "invalid ZIP central directory entry".into(),
            ));
        }
        let method = read_u16(cursor + 10)?;
        let expected_crc = read_u32(cursor + 16)?;
        let comp_size = read_u32(cursor + 20)? as usize;
        let expected_uncomp_size = read_u32(cursor + 24)? as usize;
        let name_len = read_u16(cursor + 28)? as usize;
        let extra_len = read_u16(cursor + 30)? as usize;
        let comment_len = read_u16(cursor + 32)? as usize;
        let local_offset = read_u32(cursor + 42)? as usize;

        let name_start = cursor
            .checked_add(46)
            .ok_or_else(|| MediaEngineError::Parse("ZIP entry offset overflow".into()))?;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| MediaEngineError::Parse("ZIP entry name overflow".into()))?;
        let name_bytes = zip_bytes
            .get(name_start..name_end)
            .ok_or_else(|| MediaEngineError::Parse("truncated ZIP entry name".into()))?;
        let raw_name = String::from_utf8_lossy(name_bytes);

        cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| {
                MediaEngineError::Parse("ZIP central directory cursor overflow".into())
            })?;

        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
            continue;
        }
        let leaf = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim();
        if leaf.is_empty()
            || leaf == "."
            || leaf == ".."
            || leaf.contains(':')
            || leaf.contains('\0')
        {
            continue;
        }

        if expected_uncomp_size > MAX_ZIP_ENTRY_BYTES {
            return Err(MediaEngineError::Parse(format!(
                "ZIP entry `{leaf}` exceeds maximum allowed size ({MAX_ZIP_ENTRY_BYTES} bytes)"
            )));
        }

        let local_sig_end = local_offset
            .checked_add(4)
            .ok_or_else(|| MediaEngineError::Parse("ZIP local header offset overflow".into()))?;
        if zip_bytes.get(local_offset..local_sig_end) != Some(b"PK\x03\x04".as_slice()) {
            return Err(MediaEngineError::Parse(
                "invalid ZIP local file header".into(),
            ));
        }
        let l_name_len = read_u16(local_offset + 26)? as usize;
        let l_extra_len = read_u16(local_offset + 28)? as usize;
        let data_start = local_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(l_name_len))
            .and_then(|v| v.checked_add(l_extra_len))
            .ok_or_else(|| MediaEngineError::Parse("ZIP local data offset overflow".into()))?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| MediaEngineError::Parse("ZIP entry size overflow".into()))?;
        let comp_slice = zip_bytes
            .get(data_start..data_end)
            .ok_or_else(|| MediaEngineError::Parse("truncated ZIP entry payload".into()))?;

        let decoded: Vec<u8> = match method {
            0 => {
                if comp_slice.len() > MAX_ZIP_ENTRY_BYTES {
                    return Err(MediaEngineError::Parse(format!(
                        "ZIP entry `{leaf}` exceeds maximum allowed size"
                    )));
                }
                comp_slice.to_vec()
            }
            8 => {
                let decoder = DeflateDecoder::new(comp_slice);
                let mut limited = decoder.take((MAX_ZIP_ENTRY_BYTES + 1) as u64);
                let mut buf = Vec::with_capacity(expected_uncomp_size.min(1024 * 1024));
                limited.read_to_end(&mut buf)?;
                if buf.len() > MAX_ZIP_ENTRY_BYTES {
                    return Err(MediaEngineError::Parse(format!(
                        "ZIP entry `{leaf}` exceeded decompressed size limit (possible zip bomb)"
                    )));
                }
                buf
            }
            other => {
                return Err(MediaEngineError::Parse(format!(
                    "unsupported ZIP compression method {other} for {leaf}"
                )));
            }
        };

        if decoded.len() != expected_uncomp_size {
            return Err(MediaEngineError::Parse(format!(
                "ZIP entry `{leaf}` size mismatch (expected {expected_uncomp_size}, got {})",
                decoded.len()
            )));
        }

        total_extracted_bytes = total_extracted_bytes
            .checked_add(decoded.len())
            .ok_or_else(|| MediaEngineError::Parse("ZIP total size overflow".into()))?;
        if total_extracted_bytes > MAX_ZIP_TOTAL_BYTES {
            return Err(MediaEngineError::Parse(format!(
                "ZIP archive total extracted size exceeds limit ({MAX_ZIP_TOTAL_BYTES} bytes)"
            )));
        }

        let mut crc = Crc::new();
        crc.update(&decoded);
        let actual_crc = crc.sum();
        if actual_crc != expected_crc {
            return Err(MediaEngineError::Parse(format!(
                "ZIP entry `{leaf}` CRC-32 mismatch (expected {expected_crc:#010x}, got {actual_crc:#010x})"
            )));
        }

        let out_path = dest_dir.join(leaf);
        std::fs::write(&out_path, &decoded)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if matches!(leaf, "whisper-cli" | "whisper-cpp") {
                let _ = std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(0o755));
            }
        }
        extracted.push(out_path);
    }

    Ok(extracted)
}

/// Downloads a `whisper-cli` ZIP archive from `url`, extracts its executable + sibling libraries
/// into `dest_dir`, and returns the verified `whisper-cli` executable path.
pub async fn install_whisper_cli_from_zip_url(
    url: &str,
    dest_dir: &Path,
    progress_tx: mpsc::UnboundedSender<ModelDownloadProgress>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<PathBuf, MediaEngineError> {
    let zip_path = download_whisper_model(
        url,
        dest_dir,
        "whisper-cli-bundle.zip",
        None,
        None,
        progress_tx.clone(),
        cancel_rx,
    )
    .await?;

    let _ = progress_tx.send(ModelDownloadProgress {
        downloaded_bytes: 0,
        total_bytes: None,
        fraction: 0.96,
        status: "Extracting whisper-cli binaries…".into(),
    });

    let zip_bytes = tokio::fs::read(&zip_path).await?;
    let _ = tokio::fs::remove_file(&zip_path).await;

    let dest_owned = dest_dir.to_path_buf();
    let extracted =
        tokio::task::spawn_blocking(move || extract_zip_flat_to_dir(&zip_bytes, &dest_owned))
            .await
            .map_err(|e| MediaEngineError::Internal(format!("ZIP extraction panicked: {e}")))??;

    let bin_names: &[&str] = if cfg!(windows) {
        &["whisper-cli.exe", "whisper-cpp.exe"]
    } else {
        &["whisper-cli", "whisper-cpp"]
    };
    let found = extracted
        .into_iter()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| bin_names.iter().any(|b| b.eq_ignore_ascii_case(n)))
        })
        .or_else(|| discover_whisper_cli(None))
        .ok_or_else(|| {
            MediaEngineError::Internal(
                "Downloaded archive did not contain a whisper-cli executable.".into(),
            )
        })?;

    let _ = progress_tx.send(ModelDownloadProgress {
        downloaded_bytes: 1,
        total_bytes: Some(1),
        fraction: 1.0,
        status: format!("Installed whisper-cli: {}", found.display()),
    });
    Ok(found)
}

/// Resolves the latest official `ggml-org/whisper.cpp` prebuilt release archive for the host OS
/// and installs `whisper-cli` automatically into `default_whisper_bin_dir()`.
pub async fn install_whisper_cli(
    progress_tx: mpsc::UnboundedSender<ModelDownloadProgress>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<PathBuf, MediaEngineError> {
    if !cfg!(windows) {
        return Err(MediaEngineError::Internal(
            "Prebuilt whisper-cli auto-install is currently provided for Windows x64; on Linux/macOS install whisper.cpp via your package manager (e.g. `brew install whisper-cpp`) or set SNIPMUX_WHISPER_CLI.".into(),
        ));
    }
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    let _ = progress_tx.send(ModelDownloadProgress {
        downloaded_bytes: 0,
        total_bytes: None,
        fraction: 0.02,
        status: "Checking latest whisper.cpp release…".into(),
    });

    let client = shared_http_client()?;

    let target_asset = if cfg!(target_arch = "x86") {
        "whisper-bin-Win32.zip"
    } else {
        "whisper-bin-x64.zip"
    };

    let mut cancel_open = true;
    let api_fut = client.get(WHISPER_RELEASES_API).send();
    tokio::pin!(api_fut);
    let api_resp = loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => return Err(MediaEngineError::Cancelled),
                    Ok(()) => {}
                    Err(_) => cancel_open = false,
                }
            }
            res = &mut api_fut => break res,
        }
    };

    let resolved_url = match api_resp {
        Ok(resp) if resp.status().is_success() => resp
            .text()
            .await
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|v| {
                v.get("assets")?.as_array()?.iter().find_map(|a| {
                    let name = a.get("name")?.as_str()?;
                    if name.eq_ignore_ascii_case(target_asset) {
                        a.get("browser_download_url")?
                            .as_str()
                            .filter(|u| is_allowed_whisper_release_url(u))
                            .map(String::from)
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_else(|| WHISPER_WIN_X64_FALLBACK.to_string()),
        _ => WHISPER_WIN_X64_FALLBACK.to_string(),
    };

    let bin_dir = default_whisper_bin_dir();
    install_whisper_cli_from_zip_url(&resolved_url, &bin_dir, progress_tx, cancel_rx).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_local_file_server(payload: Vec<u8>, chunk_delay_ms: u64) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = socket.read(&mut req_buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                if socket.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                for chunk in payload.chunks(4096) {
                    if chunk_delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(chunk_delay_ms)).await;
                    }
                    if socket.write_all(chunk).await.is_err() {
                        break;
                    }
                }
                let _ = socket.shutdown().await;
            }
        });
        format!("http://{addr}/ggml-test.bin")
    }

    #[tokio::test]
    async fn test_whisper_model_download_sha256_verify_and_cancel_cleanup() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "snipmux_model_dl_test_{}_{}",
            std::process::id(),
            DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let payload = vec![0x5Au8; 64 * 1024];
        let mut h = Sha256::new();
        h.update(&payload);
        let good_sha = format_hex_lower(&h.finalize());

        // 1. Valid download passes SHA-256 and atomically creates final file with zero leftover .part files.
        let url_ok = spawn_local_file_server(payload.clone(), 0).await;
        let (ptx, mut prx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let out_path = download_whisper_model(
            &url_ok,
            &tmp_dir,
            "ggml-test.bin",
            Some(&good_sha),
            Some(payload.len() as u64),
            ptx,
            crx,
        )
        .await
        .expect("valid model download should succeed");
        assert_eq!(std::fs::read(&out_path).unwrap(), payload);
        let mut saw_verified = false;
        while let Ok(p) = prx.try_recv() {
            if p.fraction >= 1.0 && p.status.contains("SHA-256 OK") {
                saw_verified = true;
            }
        }
        assert!(saw_verified, "should report final verified progress");

        // 2. Corrupted SHA-256 fails cleanly and cleans up .part file without overwriting/creating target.
        let url_bad = spawn_local_file_server(payload.clone(), 0).await;
        let (ptx2, _prx2) = mpsc::unbounded_channel();
        let (_ctx2, crx2) = watch::channel(false);
        let err = download_whisper_model(
            &url_bad,
            &tmp_dir,
            "ggml-corrupt.bin",
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            Some(payload.len() as u64),
            ptx2,
            crx2,
        )
        .await
        .expect_err("bad SHA-256 must fail");
        assert!(err.to_string().contains("SHA-256 verification failed"));
        assert!(!tmp_dir.join("ggml-corrupt.bin").exists());

        // 3. Cancellation mid-stream returns Cancelled and cleans up .part file.
        let url_cancel = spawn_local_file_server(payload.clone(), 25).await;
        let (ptx3, _prx3) = mpsc::unbounded_channel();
        let (ctx3, crx3) = watch::channel(false);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(35)).await;
            let _ = ctx3.send(true);
        });
        let cancel_res = download_whisper_model(
            &url_cancel,
            &tmp_dir,
            "ggml-cancelled.bin",
            Some(&good_sha),
            Some(payload.len() as u64),
            ptx3,
            crx3,
        )
        .await;
        assert!(matches!(cancel_res, Err(MediaEngineError::Cancelled)));
        assert!(!tmp_dir.join("ggml-cancelled.bin").exists());

        // 4. Path-traversal filenames are rejected immediately.
        let (ptx4, _prx4) = mpsc::unbounded_channel();
        let (_ctx4, crx4) = watch::channel(false);
        let traversal = download_whisper_model(
            "http://127.0.0.1:1/bad",
            &tmp_dir,
            "../escape.bin",
            None,
            None,
            ptx4,
            crx4,
        )
        .await;
        assert!(matches!(traversal, Err(MediaEngineError::InvalidExport(_))));

        // Ensure zero leftover `.part` files remain in `tmp_dir`.
        let leftover_parts: Vec<_> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("part"))
            .collect();
        assert!(
            leftover_parts.is_empty(),
            "leftover .part files found: {leftover_parts:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    fn build_test_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::DeflateEncoder;
        use std::io::Write;

        let mut body = Vec::new();
        let mut cd = Vec::new();
        for &(name, data, deflate) in entries {
            let local_off = body.len() as u32;
            let mut crc_hasher = Crc::new();
            crc_hasher.update(data);
            let crc = crc_hasher.sum();
            let (method, payload): (u16, Vec<u8>) = if deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(data).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, data.to_vec())
            };
            let name_bytes = name.as_bytes();
            // Local file header
            body.extend_from_slice(b"PK\x03\x04");
            body.extend_from_slice(&20u16.to_le_bytes());
            body.extend_from_slice(&0u16.to_le_bytes());
            body.extend_from_slice(&method.to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
            body.extend_from_slice(&crc.to_le_bytes());
            body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            body.extend_from_slice(&0u16.to_le_bytes());
            body.extend_from_slice(name_bytes);
            body.extend_from_slice(&payload);

            // Central directory header
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = body.len() as u32;
        let cd_size = cd.len() as u32;
        body.extend_from_slice(&cd);
        // End of central directory
        body.extend_from_slice(b"PK\x05\x06");
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        body.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        body.extend_from_slice(&cd_size.to_le_bytes());
        body.extend_from_slice(&cd_offset.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body
    }

    #[tokio::test]
    async fn test_install_whisper_cli_extracts_zip_and_cleans_archive() {
        let bin_name = if cfg!(windows) {
            "Release/whisper-cli.exe"
        } else {
            "bin/whisper-cli"
        };
        let zip_payload = build_test_zip(&[
            (bin_name, b"#!/bin/sh\necho fake-whisper\n", true),
            ("Release/ggml-base.dll", b"FAKE_DLL_BYTES", false),
        ]);
        let url = spawn_local_file_server(zip_payload, 0).await;
        let tmp_dir = std::env::temp_dir().join(format!(
            "snipmux_whisper_cli_inst_{}_{}",
            std::process::id(),
            DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        let installed = install_whisper_cli_from_zip_url(&url, &tmp_dir, ptx, crx)
            .await
            .expect("whisper-cli zip install should succeed");
        assert!(installed.is_file());
        assert_eq!(installed.parent(), Some(tmp_dir.as_path()));
        assert!(tmp_dir.join("ggml-base.dll").is_file());
        assert!(!tmp_dir.join("whisper-cli-bundle.zip").exists());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_extract_zip_rejects_corrupted_crc_and_oversized_entry() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "snipmux_zip_sec_test_{}_{}",
            std::process::id(),
            DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed)
        ));

        // 1. Corrupted CRC-32 in central directory must fail.
        let mut bad_crc_zip = build_test_zip(&[("payload.bin", b"hello world", true)]);
        let cd_pos = bad_crc_zip
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .unwrap();
        bad_crc_zip[cd_pos + 16] ^= 0xFF;
        let err = extract_zip_flat_to_dir(&bad_crc_zip, &tmp_dir).unwrap_err();
        assert!(
            err.to_string().contains("CRC-32 mismatch"),
            "unexpected error: {err}"
        );

        // 2. Declared uncompressed size above MAX_ZIP_ENTRY_BYTES (zip bomb header) must fail immediately.
        let mut bomb_zip = build_test_zip(&[("bomb.bin", b"tiny", true)]);
        let cd_pos2 = bomb_zip
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .unwrap();
        let huge = (MAX_ZIP_ENTRY_BYTES as u32) + 1024;
        bomb_zip[cd_pos2 + 24..cd_pos2 + 28].copy_from_slice(&huge.to_le_bytes());
        let err2 = extract_zip_flat_to_dir(&bomb_zip, &tmp_dir).unwrap_err();
        assert!(
            err2.to_string().contains("exceeds maximum allowed size"),
            "unexpected error: {err2}"
        );

        // 3. Allowed release URL host validation.
        assert!(is_allowed_whisper_release_url(WHISPER_WIN_X64_FALLBACK));
        assert!(!is_allowed_whisper_release_url(
            "https://evil.example.com/whisper.zip"
        ));
        assert!(!is_allowed_whisper_release_url(
            "http://github.com/ggml-org/whisper.cpp/x.zip"
        ));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
