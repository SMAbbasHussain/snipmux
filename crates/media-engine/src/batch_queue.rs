use crate::MediaEngineError;
use crate::discovery::ToolPaths;
use crate::export::{
    ExportMode, ExportProgress, ExportRequest, SmartCutCodecHints, run_lossless_export,
};
use crate::probe_pipeline::probe_media;
use crate::scene::detect_black_frames;
use crate::subtitles::SubtitleExportMode;
use media_core::{
    AudioProcessingOptions, CutList, ExportPreset, SnapMode, TimestampUs, non_silent_ranges,
};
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

fn batch_output_path(input: &Path, output_dir: &Path, ext: &str, suffix: &str) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("clip");
    let candidate = output_dir.join(format!("{stem}{suffix}.{ext}"));
    // Never overwrite source file in place if output_dir == input's parent and extension matches.
    if candidate == input {
        output_dir.join(format!("{stem}_snipmux.{ext}"))
    } else {
        candidate
    }
}

/// Processes a queue of media files with bounded concurrency (2–3 workers), returning per-file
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
    let sem = Arc::new(Semaphore::new(max_workers));
    let completed = Arc::new(AtomicUsize::new(0));

    let _ = progress_tx.send(BatchQueueProgress {
        completed: 0,
        total,
        current_file: format!("Starting batch ({total} file(s))…"),
        fraction: 0.0,
    });

    let mut set: JoinSet<(usize, BatchItemResult)> = JoinSet::new();
    for (idx, input_path) in req.inputs.into_iter().enumerate() {
        let tools_c = tools.clone();
        let out_dir = req.output_dir.clone();
        let op = req.operation.clone();
        let sem_c = sem.clone();
        let done_c = completed.clone();
        let ptx = progress_tx.clone();
        let crx = cancel_rx.clone();

        set.spawn(async move {
            let Ok(_permit) = sem_c.acquire_owned().await else {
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

            let res = process_single_batch_item(&tools_c, &input_path, &out_dir, &op, crx).await;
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
    output_dir: &Path,
    operation: &BatchOperation,
    cancel_rx: watch::Receiver<bool>,
) -> Result<PathBuf, MediaEngineError> {
    let info = probe_media(tools, input).await?;
    let mut cuts = CutList::new(info.duration);

    let (preset, audio_options, use_hw_encode, suffix) = match operation {
        BatchOperation::Remux { .. } => (
            ExportPreset::LosslessCopy,
            AudioProcessingOptions::default(),
            false,
            "",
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
            "",
        ),
        BatchOperation::AutoTrimBlack { .. } => {
            if let Some(vid) = info.primary_video_track() {
                let blacks = detect_black_frames(tools, input, vid.index, 0.4, 0.98).await?;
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
                "_trimmed",
            )
        }
    };

    let ext = operation.output_extension();
    let out_path = batch_output_path(input, output_dir, ext, suffix);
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

    let outs = run_lossless_export(tools, req, ptx, cancel_rx).await?;
    Ok(outs.into_iter().next().unwrap_or(out_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_core::AudioExportFormat;
    use std::process::Command;

    #[tokio::test]
    async fn test_batch_queue_remux_and_audio_preset_exports() {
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

        let _ = std::fs::remove_dir_all(&dir);
    }
}
