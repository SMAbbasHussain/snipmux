use crate::MediaEngineError;
use crate::discovery::ToolPaths;
use crate::export::{
    ExportMode, ExportProgress, ExportRequest, SmartCutCodecHints, paths_refer_to_same_file,
    run_lossless_export_with_parallelism,
};
use crate::probe_pipeline::probe_media;
use crate::scene::detect_black_frames_cancellable;
use crate::subtitles::SubtitleExportMode;
use media_core::{
    AudioProcessingOptions, CutList, ExportPreset, SnapMode, TimestampUs, non_silent_ranges,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchOperation {
    /// Lossless `-c copy` container remux (e.g. OBS `.mkv` -> `.mp4`).
    Remux { container: String },
    /// Apply any delivery preset (Discord 10 MB, 9:16 Shorts, H.265, GIF, WebP, Audio MP3/WAV/FLAC/M4A).
    Preset {
        preset: ExportPreset,
        normalize_lufs: bool,
        use_hw_encode: bool,
    },
    /// Detect black intro/outro gaps (>= 0.4s) and losslessly trim each file.
    AutoTrimBlack { container: String },
}

impl BatchOperation {
    pub fn output_extension(&self) -> &str {
        match self {
            Self::Remux { container } | Self::AutoTrimBlack { container } => container.as_str(),
            Self::Preset { preset, .. } => preset.fixed_extension().unwrap_or("mp4"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Remux { container } => format!("Remux (.{container})"),
            Self::Preset { preset, .. } => preset.short_label().to_string(),
            Self::AutoTrimBlack { container } => format!("Auto-Trim Black (.{container})"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BatchJobRequest {
    pub inputs: Vec<PathBuf>,
    pub output_dir: PathBuf,
    pub operation: BatchOperation,
}

#[derive(Debug, Clone)]
pub struct BatchItemResult {
    pub input: PathBuf,
    pub output: Result<PathBuf, String>,
}

#[derive(Debug, Clone)]
pub struct BatchQueueProgress {
    pub completed: usize,
    pub total: usize,
    pub current_file: String,
    pub fraction: f32,
}

fn normalized_path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    #[cfg(windows)]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

/// Resolves deterministic, collision-free output paths for all batch items before spawning workers,
/// avoiding both Windows case-insensitive self-overwrite and same-stem collisions across folders.
fn plan_batch_output_paths(
    inputs: &[PathBuf],
    output_dir: &Path,
    ext: &str,
    suffix: &str,
) -> Vec<PathBuf> {
    let mut claimed: HashSet<String> = HashSet::with_capacity(inputs.len());
    let mut planned = Vec::with_capacity(inputs.len());

    for input in inputs {
        let stem = input
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("clip");

        let mut candidate = output_dir.join(format!("{stem}{suffix}.{ext}"));
        if paths_refer_to_same_file(&candidate, input) {
            candidate = output_dir.join(format!("{stem}{suffix}_snipmux.{ext}"));
        }

        let mut counter = 2usize;
        while !claimed.insert(normalized_path_key(&candidate))
            || paths_refer_to_same_file(&candidate, input)
        {
            candidate = output_dir.join(format!("{stem}{suffix}_{counter}.{ext}"));
            counter += 1;
        }
        planned.push(candidate);
    }

    planned
}

/// Processes a queue of media files with bounded concurrency (1–3 workers), returning per-file
/// results in deterministic input order so one bad file never aborts the entire batch.
pub async fn run_batch_queue(
    tools: &ToolPaths,
    req: BatchJobRequest,
    progress_tx: mpsc::UnboundedSender<BatchQueueProgress>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<BatchItemResult>, MediaEngineError> {
    if req.inputs.is_empty() {
        return Err(MediaEngineError::InvalidExport(
            "batch queue is empty".into(),
        ));
    }
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    tokio::fs::create_dir_all(&req.output_dir).await?;

    let total = req.inputs.len();
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let max_workers = (cpus / 2).clamp(1, 3).min(total);
    // Avoid nested parallelism oversubscription (batch workers x segment workers).
    let per_item_parallelism = (cpus / max_workers).clamp(1, 2);
    let sem = Arc::new(Semaphore::new(max_workers));
    let completed = Arc::new(AtomicUsize::new(0));

    let suffix = match req.operation {
        BatchOperation::AutoTrimBlack { .. } => "_trimmed",
        BatchOperation::Remux { .. } | BatchOperation::Preset { .. } => "",
    };
    let ext = req.operation.output_extension();
    let planned_outputs = plan_batch_output_paths(&req.inputs, &req.output_dir, ext, suffix);

    let _ = progress_tx.send(BatchQueueProgress {
        completed: 0,
        total,
        current_file: format!("Starting batch ({total} file(s))…"),
        fraction: 0.0,
    });

    let mut set: JoinSet<(usize, BatchItemResult)> = JoinSet::new();
    for (idx, (input_path, out_path)) in req.inputs.into_iter().zip(planned_outputs).enumerate() {
        let tools_c = tools.clone();
        let op = req.operation.clone();
        let sem_c = sem.clone();
        let done_c = completed.clone();
        let ptx = progress_tx.clone();
        let mut crx = cancel_rx.clone();

        set.spawn(async move {
            let acq = sem_c.acquire_owned();
            tokio::pin!(acq);
            let mut cancel_open = true;
            let permit = loop {
                tokio::select! {
                    biased;
                    changed = crx.changed(), if cancel_open => {
                        match changed {
                            Ok(()) if *crx.borrow() => {
                                return (
                                    idx,
                                    BatchItemResult {
                                        input: input_path,
                                        output: Err("cancelled".into()),
                                    },
                                );
                            }
                            Ok(()) => {}
                            Err(_) => cancel_open = false,
                        }
                    }
                    res = &mut acq => break res,
                }
            };
            let Ok(_permit) = permit else {
                return (
                    idx,
                    BatchItemResult {
                        input: input_path,
                        output: Err("cancelled".into()),
                    },
                );
            };
            if *crx.borrow() {
                return (
                    idx,
                    BatchItemResult {
                        input: input_path,
                        output: Err("cancelled".into()),
                    },
                );
            }
            let fname = input_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("media")
                .to_string();
            let cur_done = done_c.load(Ordering::Relaxed);
            let _ = ptx.send(BatchQueueProgress {
                completed: cur_done,
                total,
                current_file: format!("Processing {fname} ({}/{total})…", cur_done + 1),
                fraction: (cur_done as f32 / total as f32).clamp(0.0, 0.99),
            });

            let res = process_single_batch_item(
                &tools_c,
                &input_path,
                out_path,
                &op,
                per_item_parallelism,
                crx,
            )
            .await;
            let now_done = done_c.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = ptx.send(BatchQueueProgress {
                completed: now_done,
                total,
                current_file: format!("Finished {fname} ({now_done}/{total})"),
                fraction: (now_done as f32 / total as f32).clamp(0.0, 1.0),
            });
            (
                idx,
                BatchItemResult {
                    input: input_path,
                    output: res.map_err(|e| e.to_string()),
                },
            )
        });
    }

    let mut ordered: Vec<Option<BatchItemResult>> = vec![None; total];
    while let Some(joined) = set.join_next().await {
        if let Ok((idx, item)) = joined {
            ordered[idx] = Some(item);
        }
    }

    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }

    Ok(ordered.into_iter().flatten().collect())
}

async fn process_single_batch_item(
    tools: &ToolPaths,
    input: &Path,
    out_path: PathBuf,
    operation: &BatchOperation,
    max_parallelism: usize,
    cancel_rx: watch::Receiver<bool>,
) -> Result<PathBuf, MediaEngineError> {
    if *cancel_rx.borrow() {
        return Err(MediaEngineError::Cancelled);
    }
    let info = probe_media(tools, input).await?;
    let mut cuts = CutList::new(info.duration);

    let (preset, audio_options, use_hw_encode) = match operation {
        BatchOperation::Remux { .. } => (
            ExportPreset::LosslessCopy,
            AudioProcessingOptions::default(),
            false,
        ),
        BatchOperation::Preset {
            preset,
            normalize_lufs,
            use_hw_encode,
        } => (
            *preset,
            AudioProcessingOptions {
                normalize_lufs: *normalize_lufs,
                ..Default::default()
            },
            *use_hw_encode,
        ),
        BatchOperation::AutoTrimBlack { .. } => {
            if let Some(vid) = info.primary_video_track() {
                // `pix_th = 0.10` is FFmpeg's true black luminance threshold (not picture ratio `0.98`).
                let blacks = detect_black_frames_cancellable(
                    tools,
                    input,
                    vid.index,
                    0.4,
                    0.10,
                    cancel_rx.clone(),
                )
                .await?;
                if !blacks.is_empty() {
                    let keeps = non_silent_ranges(&blacks, info.duration, TimestampUs::ZERO);
                    if !keeps.is_empty() {
                        let labeled: Vec<_> = keeps
                            .into_iter()
                            .enumerate()
                            .map(|(i, r)| (r, format!("Clip {}", i + 1)))
                            .collect();
                        let _ = cuts.replace_with_ranges(&labeled);
                    }
                }
            }
            (
                ExportPreset::LosslessCopy,
                AudioProcessingOptions::default(),
                false,
            )
        }
    };

    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);
    let (ptx, _prx) = mpsc::unbounded_channel::<ExportProgress>();
    let req = ExportRequest {
        input: input.to_path_buf(),
        output: out_path.clone(),
        segments: eff,
        smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
        selected_streams: info.default_selected_streams(),
        mode: ExportMode::Merge,
        subtitle_export: SubtitleExportMode::None,
        export_preset: preset,
        audio_options,
        use_hw_encode,
        ..ExportRequest::default()
    };

    let outs =
        run_lossless_export_with_parallelism(tools, req, ptx, cancel_rx, Some(max_parallelism))
            .await?;
    Ok(outs.into_iter().next().unwrap_or(out_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_core::AudioExportFormat;
    use std::process::Command;

    #[test]
    fn test_plan_batch_output_paths_deduplicates_stems_and_guards_overwrite() {
        let dir = std::env::temp_dir().join(format!("snipmux_batch_plan_{}", std::process::id()));
        let sub_a = dir.join("cam_a");
        let sub_b = dir.join("cam_b");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&sub_b).unwrap();

        let in_a = sub_a.join("Clip.MP4");
        let in_b = sub_b.join("clip.mp4");
        std::fs::write(&in_a, b"a").unwrap();
        std::fs::write(&in_b, b"b").unwrap();

        // Two files with colliding stems into one output dir must receive distinct outputs.
        let planned = plan_batch_output_paths(&[in_a.clone(), in_b.clone()], &dir, "mp4", "");
        assert_eq!(planned.len(), 2);
        assert_ne!(
            normalized_path_key(&planned[0]),
            normalized_path_key(&planned[1]),
            "colliding stems must be deduplicated"
        );

        // Output dir == input's parent with case-differing extension must not overwrite input on Windows.
        let same_dir = plan_batch_output_paths(std::slice::from_ref(&in_a), &sub_a, "mp4", "");
        assert!(!paths_refer_to_same_file(&same_dir[0], &in_a));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_batch_queue_remux_audio_and_auto_trim_black_preserves_dark_scenes() {
        let tools = ToolPaths::discover(None).expect("ffmpeg must be installed");
        let dir = std::env::temp_dir().join(format!("snipmux_batch_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let in1 = dir.join("clip1.mp4");
        let in2 = dir.join("clip2.mp4");
        for (p, freq) in [(&in1, "440"), (&in2, "660")] {
            let st = Command::new(&tools.ffmpeg)
                .args([
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=25:duration=2",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("sine=frequency={freq}:duration=2"),
                    "-c:v",
                    "libx264",
                    "-g",
                    "25",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    p.to_str().unwrap(),
                ])
                .status()
                .unwrap();
            assert!(st.success());
        }

        // Dark-gray clip (~30% luma) after 0.6s pure black intro: `pix_th=0.10` must trim ONLY
        // the black intro and keep the dark-gray body (old buggy `0.98` deleted the whole dark scene!).
        let dark_clip = dir.join("dark_scene.mp4");
        let st_dark = Command::new(&tools.ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=320x180:d=1.0:r=25",
                "-f",
                "lavfi",
                "-i",
                "color=c=0x484848:s=320x180:d=2.0:r=25",
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0[v]",
                "-map",
                "[v]",
                "-c:v",
                "libx264",
                "-g",
                "25",
                "-keyint_min",
                "25",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                dark_clip.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(st_dark.success());

        // 1. Batch Remux MP4 -> MKV
        let remux_dir = dir.join("out_mkv");
        let (tx, _rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let res = run_batch_queue(
            &tools,
            BatchJobRequest {
                inputs: vec![in1.clone(), in2.clone()],
                output_dir: remux_dir.clone(),
                operation: BatchOperation::Remux {
                    container: "mkv".into(),
                },
            },
            tx,
            crx,
        )
        .await
        .unwrap();
        assert_eq!(res.len(), 2);
        assert!(res[0].output.as_ref().unwrap().is_file());
        assert!(res[1].output.as_ref().unwrap().is_file());
        assert_eq!(
            res[0].output.as_ref().unwrap().file_name().unwrap(),
            "clip1.mkv"
        );

        // 2. Batch Audio-Only WAV extraction
        let wav_dir = dir.join("out_wav");
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let (_ctx2, crx2) = watch::channel(false);
        let res2 = run_batch_queue(
            &tools,
            BatchJobRequest {
                inputs: vec![in1, in2],
                output_dir: wav_dir,
                operation: BatchOperation::Preset {
                    preset: ExportPreset::AudioOnly(AudioExportFormat::Wav),
                    normalize_lufs: false,
                    use_hw_encode: false,
                },
            },
            tx2,
            crx2,
        )
        .await
        .unwrap();
        assert_eq!(res2.len(), 2);
        assert!(res2[0].output.as_ref().unwrap().is_file());
        assert!(res2[1].output.as_ref().unwrap().is_file());

        // 3. AutoTrimBlack trims the 1s black intro while keeping the 2s dark-gray body (~2.0s).
        let trim_dir = dir.join("out_trim");
        let (tx3, _rx3) = mpsc::unbounded_channel();
        let (_ctx3, crx3) = watch::channel(false);
        let res3 = run_batch_queue(
            &tools,
            BatchJobRequest {
                inputs: vec![dark_clip],
                output_dir: trim_dir,
                operation: BatchOperation::AutoTrimBlack {
                    container: "mp4".into(),
                },
            },
            tx3,
            crx3,
        )
        .await
        .unwrap();
        let trimmed = res3[0].output.as_ref().unwrap();
        let trimmed_info = probe_media(&tools, trimmed).await.unwrap();
        assert!(
            trimmed_info.duration.as_secs_f64() >= 1.5
                && trimmed_info.duration.as_secs_f64() <= 2.4,
            "AutoTrimBlack should trim 1s black intro and preserve 2s dark scene, got {:.2}s",
            trimmed_info.duration.as_secs_f64()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
