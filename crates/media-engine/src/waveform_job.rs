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
        let mut leftover_len: usize = 0;
        let mut samples = Vec::<f32>::with_capacity(8_192);
        let mut last_publish = Instant::now();
        let mut read_err = false;

        loop {
            tokio::select! {
                biased;
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        drop(stdout);
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return;
                    }
                }
                _ = tx.closed() => {
                    drop(stdout);
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return;
                }
                read_res = stdout.read(&mut raw[leftover_len..]) => {
                    match read_res {
                        Ok(0) => break,
                        Err(_) => {
                            read_err = true;
                            break;
                        }
                        Ok(n) => {
                            let total = leftover_len + n;
                            let usable = (total / 4) * 4;

                            samples.clear();
                            for &chunk in raw[..usable].as_chunks::<4>().0 {
                                samples.push(f32::from_le_bytes(chunk));
                            }

                            let rem = total - usable;
                            if rem > 0 {
                                raw.copy_within(usable..total, 0);
                            }
                            leftover_len = rem;

                            pyramid.push_pcm_chunk(&samples);

                            let buckets = pyramid.level_len(0);
                            let publish_interval = if buckets < 1_000 {
                                Duration::from_millis(80)
                            } else if buckets < 10_000 {
                                Duration::from_millis(160)
                            } else if buckets < 100_000 {
                                Duration::from_millis(350)
                            } else {
                                Duration::from_millis(600)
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

        drop(stdout);
        if read_err {
            let _ = child.kill().await;
        }
        let _ = child.wait().await;
        pyramid.finish();
        let _ = tx.send(Arc::new(pyramid));
    });

    rx
}
