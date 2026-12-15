use crate::discovery::{ToolPaths, configure_command};
use media_core::{PeakPyramid, TimestampUs, WAVEFORM_SAMPLE_RATE};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

/// Spawns a background FFmpeg audio PCM extraction task that incrementally updates a
/// multi-resolution `PeakPyramid`, publishing snapshots over a `watch` channel for 120fps UI drawing.
pub fn spawn_waveform_extraction(
    tools: ToolPaths,
    path: PathBuf,
    audio_stream_idx: usize,
    expected_duration: TimestampUs,
    mut cancel_rx: watch::Receiver<bool>,
) -> watch::Receiver<Arc<PeakPyramid>> {
    let initial = Arc::new(PeakPyramid::new(expected_duration));
    let (tx, rx) = watch::channel(initial);

    tokio::spawn(async move {
        if *cancel_rx.borrow() || tx.is_closed() {
            return;
        }
        let mut pyramid = PeakPyramid::new(expected_duration);
        let mut cmd = configure_command(&tools.ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(&path)
            .args([
                "-map",
                &format!("0:{audio_stream_idx}"),
                "-vn",
                "-sn",
                "-dn",
                "-ac",
                "1",
                "-ar",
                &WAVEFORM_SAMPLE_RATE.to_string(),
                "-f",
                "f32le",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let Ok(mut child) = cmd.spawn() else {
            pyramid.finish();
            let _ = tx.send(Arc::new(pyramid));
            return;
        };

        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            pyramid.finish();
            let _ = tx.send(Arc::new(pyramid));
            return;
        };

        let mut raw = vec![0u8; 32_768];
        let mut combined = Vec::<u8>::with_capacity(32_772);
        let mut leftover = Vec::<u8>::with_capacity(4);
        let mut samples = Vec::<f32>::with_capacity(8_192);
        let mut last_publish = Instant::now();

        loop {
            tokio::select! {
                biased;
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return;
                    }
                }
                _ = tx.closed() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return;
                }
                read_res = stdout.read(&mut raw) => {
                    match read_res {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            combined.clear();
                            combined.extend_from_slice(&leftover);
                            combined.extend_from_slice(&raw[..n]);
                            leftover.clear();

                            let usable = (combined.len() / 4) * 4;
                            if usable < combined.len() {
                                leftover.extend_from_slice(&combined[usable..]);
                            }

                            samples.clear();
                            for chunk in combined[..usable].chunks_exact(4) {
                                samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
                            }
                            pyramid.push_pcm_chunk(&samples);

                            let buckets = pyramid.level_len(0);
                            let publish_interval = if buckets < 1_000 {
                                Duration::from_millis(80)
                            } else if buckets < 10_000 {
                                Duration::from_millis(160)
                            } else {
                                Duration::from_millis(300)
                            };
                            if last_publish.elapsed() >= publish_interval && !tx.is_closed() {
                                let _ = tx.send(Arc::new(pyramid.clone()));
                                last_publish = Instant::now();
                            }
                        }
                    }
                }
            }
        }

        let _ = child.wait().await;
        pyramid.finish();
        let _ = tx.send(Arc::new(pyramid));
    });

    rx
}
