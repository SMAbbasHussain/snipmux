use crate::MediaEngineError;
use crate::transcribe::{WhisperModelPreset, default_models_dir};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch};

static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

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

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .user_agent(concat!("SnipMux/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| MediaEngineError::Internal(format!("HTTP client setup failed: {e}")))?;

    let mut response = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            if changed.is_err() || *cancel_rx.borrow() {
                return Err(MediaEngineError::Cancelled);
            }
            return Err(MediaEngineError::Cancelled);
        }
        res = client.get(url).send() => {
            res.map_err(|e| MediaEngineError::Internal(format!("Download request failed: {e}")))?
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
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return Err(MediaEngineError::Cancelled);
                }
                continue;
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

    if final_path.exists() {
        let _ = tokio::fs::remove_file(&final_path).await;
    }
    tokio::fs::rename(&part_path, &final_path).await?;
    part_guard.disarm();

    let _ = progress_tx.send(ModelDownloadProgress {
        downloaded_bytes,
        total_bytes: Some(downloaded_bytes),
        fraction: 1.0,
        status: format!("Verified {filename} (SHA-256 OK)"),
    });

    Ok(final_path)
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
}
