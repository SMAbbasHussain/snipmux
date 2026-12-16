use media_core::{
    CaptionStylePreset, CutListExportFormat, CutMode, ExportPreset, ProjectFile, SubtitleFormat,
    export_cut_list,
};
use media_engine::{
    BatchJobRequest, BatchOperation, BatchQueueProgress, ExportMode, ExportProgress, ExportRequest,
    SmartCutCodecHints, SubtitleExportMode, ToolPaths, probe_media, run_batch_join,
    run_batch_queue, run_lossless_export,
};
use std::path::PathBuf;
use std::process::ExitCode;
use tokio::sync::{mpsc, watch};

const USAGE: &str = "\
SnipMux Headless CLI — Lossless video cutter, joiner, and cut-list exporter

USAGE:
    snipmux-cli <COMMAND> [OPTIONS]

COMMANDS:
    probe <input> [--json]
        Inspect a media file using SnipMux's native pure-Rust MP4/MKV parser (with ffprobe fallback).

    render <project.snipmux.json> -o <output> [OPTIONS]
        Headlessly render a saved SnipMux project file.
        Options:
          --mode merge|separate                  Output mode (default: merge)
          --preset lossless|discord|gif|webp|hevc|9x16|mp3|wav|flac|m4a
                                                 Delivery preset (default: lossless)
          --subtitles none|srt|vtt|soft|burn     Subtitle export mode (default: none)
          --caption-style broadcast|shorts|karaoke|mono
                                                 Caption style for burn-in (default: broadcast)
          --template <pattern>                   Separate-clip filename pattern (default: {name}_seg{num}_{label})

    join <file1> <file2> [...] -o <output> [--reencode]
        Concatenate multiple media files losslessly (or normalize & re-encode with --reencode).

    batch <file1> <file2> [...] -o <output-dir> [OPTIONS]
        Batch-process multiple files in parallel (remux, quick-share presets, audio extraction, or black-frame trim).
        Options:
          --preset lossless|discord|gif|webp|hevc|9x16|mp3|wav|flac|m4a
          --container mp4|mkv|mov                Target container for lossless remux / trim-black (default: mp4)
          --trim-black                           Auto-trim black intro/outro gaps losslessly
          --normalize-lufs                       Apply -14 LUFS loudness normalization
          --hw-encode                            Use GPU hardware encoder (with CPU fallback)

    export-cutlist <project.snipmux.json> --format edl|youtube|csv|fcpxml [-o <output>]
        Export a saved project's cut list as CMX 3600 EDL, YouTube chapters, CSV, or FCPXML v1.10.
";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        println!("snipmux-cli {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    let res = match args[0].as_str() {
        "probe" => cmd_probe(&args[1..]).await,
        "render" => cmd_render(&args[1..]).await,
        "join" => cmd_join(&args[1..]).await,
        "batch" => cmd_batch(&args[1..]).await,
        "export-cutlist" => cmd_export_cutlist(&args[1..]).await,
        other => Err(format!(
            "unknown subcommand `{other}`. Run `snipmux-cli --help` for usage."
        )),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn cmd_probe(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("Usage: snipmux-cli probe <input> [--json]");
                return Ok(());
            }
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
            s => {
                if input.is_none() {
                    input = Some(PathBuf::from(s));
                } else {
                    return Err(format!("unexpected extra argument `{s}`"));
                }
            }
        }
    }
    let input = input.ok_or("missing <input> media path")?;
    let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;
    let info = probe_media(&tools, &input)
        .await
        .map_err(|e| e.to_string())?;

    if as_json {
        let json = serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?;
        println!("{json}");
    } else {
        println!("File:       {}", info.path.display());
        println!("Format:     {} ({:?})", info.format_name, info.probe_source);
        println!("Duration:   {}", info.duration.format_hms_ms());
        println!("Keyframes:  {}", info.keyframes.len());
        println!("Chapters:   {}", info.chapters.len());
        println!("Streams:");
        for t in &info.tracks {
            let extra = match (t.width, t.height) {
                (Some(w), Some(h)) => format!(" {w}x{h}"),
                _ => match (t.sample_rate, t.channels) {
                    (Some(sr), Some(ch)) => format!(" {sr} Hz {ch}ch"),
                    _ => String::new(),
                },
            };
            println!("  #{:<2} {:?} {}{}", t.index, t.kind, t.codec_name, extra);
        }
    }
    Ok(())
}

async fn cmd_render(args: &[String]) -> Result<(), String> {
    let mut project_path: Option<PathBuf> = None;
    let mut output_path: Option<PathBuf> = None;
    let mut mode = ExportMode::Merge;
    let mut preset = ExportPreset::LosslessCopy;
    let mut sub_mode = SubtitleExportMode::None;
    let mut caption_style = CaptionStylePreset::BroadcastClean;
    let mut filename_template = media_core::DEFAULT_FILENAME_TEMPLATE.to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            "-o" | "--output" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after -o/--output")?;
                output_path = Some(PathBuf::from(val));
            }
            "--mode" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --mode")?;
                mode = match val.to_ascii_lowercase().as_str() {
                    "merge" => ExportMode::Merge,
                    "separate" => ExportMode::Separate,
                    other => return Err(format!("invalid --mode `{other}` (use merge|separate)")),
                };
            }
            "--preset" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --preset")?;
                preset = ExportPreset::parse_cli(val).ok_or_else(|| {
                    format!(
                        "invalid --preset `{val}` (use lossless|discord|gif|webp|hevc|9x16|mp3|wav|flac|m4a)"
                    )
                })?;
            }
            "--subtitles" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --subtitles")?;
                sub_mode = match val.to_ascii_lowercase().as_str() {
                    "none" | "off" => SubtitleExportMode::None,
                    "srt" => SubtitleExportMode::Sidecar(SubtitleFormat::Srt),
                    "vtt" => SubtitleExportMode::Sidecar(SubtitleFormat::Vtt),
                    "soft" | "softmux" => SubtitleExportMode::SoftMux,
                    "burn" | "burnin" => SubtitleExportMode::BurnIn,
                    other => {
                        return Err(format!(
                            "invalid --subtitles `{other}` (use none|srt|vtt|soft|burn)"
                        ));
                    }
                };
            }
            "--caption-style" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --caption-style")?;
                caption_style = match val.to_ascii_lowercase().as_str() {
                    "broadcast" => CaptionStylePreset::BroadcastClean,
                    "shorts" | "yellow" => CaptionStylePreset::ShortsBoldYellow,
                    "karaoke" => CaptionStylePreset::KaraokeHighlight,
                    "mono" => CaptionStylePreset::MinimalMono,
                    other => {
                        return Err(format!(
                            "invalid --caption-style `{other}` (use broadcast|shorts|karaoke|mono)"
                        ));
                    }
                };
            }
            "--template" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --template")?;
                filename_template = val.clone();
            }
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
            s => {
                if project_path.is_none() {
                    project_path = Some(PathBuf::from(s));
                } else {
                    return Err(format!("unexpected extra argument `{s}`"));
                }
            }
        }
        i += 1;
    }

    let project_path = project_path.ok_or("missing <project.snipmux.json> path")?;
    let output_path = output_path.ok_or("missing required -o <output> path")?;

    let raw = std::fs::read_to_string(&project_path)
        .map_err(|e| format!("failed to read project {}: {e}", project_path.display()))?;
    let mut project = ProjectFile::from_json(&raw).map_err(|e| format!("invalid project: {e}"))?;

    let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;
    let info = probe_media(&tools, &project.media_path)
        .await
        .map_err(|e| e.to_string())?;
    project.cut_list.sanitize_for_duration(info.duration);

    let (segments, smart_cut_plans) = match project.cut_mode {
        CutMode::KeyframeSnap(snap) => (
            project.cut_list.effective_cut_ranges(&info.keyframes, snap),
            None,
        ),
        CutMode::SmartCut => (
            Vec::new(),
            Some(project.cut_list.smart_cut_plans(&info.keyframes)),
        ),
    };
    let selected_streams = if project.selected_streams.is_empty() {
        info.default_selected_streams()
    } else {
        project.selected_streams.clone()
    };

    let (tx, mut rx) = mpsc::unbounded_channel::<ExportProgress>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let drain_task = tokio::spawn(async move {
        let mut last_status = String::new();
        while let Some(prog) = rx.recv().await {
            if prog.status != last_status {
                eprintln!("[{:>3.0}%] {}", prog.fraction * 100.0, prog.status);
                last_status = prog.status;
            }
        }
    });

    let req = ExportRequest {
        input: info.path.clone(),
        output: output_path,
        segments,
        smart_cut_plans,
        smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
        selected_streams,
        mode,
        subtitles: project.subtitles,
        subtitle_export: sub_mode,
        caption_style,
        export_preset: preset,
        metadata: project.metadata,
        chapters: project.chapters,
        filename_template,
        external_tracks: project.external_tracks,
        stream_overrides: project.stream_overrides,
        ..ExportRequest::default()
    };

    let outputs = run_lossless_export(&tools, req, tx, cancel_rx)
        .await
        .map_err(|e| e.to_string())?;
    let _ = drain_task.await;
    for path in outputs {
        println!("{}", path.display());
    }
    Ok(())
}

async fn cmd_join(args: &[String]) -> Result<(), String> {
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut reencode = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: snipmux-cli join <file1> <file2> [...] -o <output> [--reencode]");
                return Ok(());
            }
            "-o" | "--output" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after -o/--output")?;
                output = Some(PathBuf::from(val));
            }
            "--reencode" => reencode = true,
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
            s => inputs.push(PathBuf::from(s)),
        }
        i += 1;
    }

    if inputs.len() < 2 {
        return Err("join requires at least 2 input files".into());
    }
    let output = output.ok_or("missing required -o <output> path")?;

    let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;
    let first_info = probe_media(&tools, &inputs[0])
        .await
        .map_err(|e| e.to_string())?;
    let target_res = first_info
        .primary_video_track()
        .and_then(|v| v.width.zip(v.height));
    let mut all_have_audio = first_info.primary_audio_track().is_some();
    for p in &inputs[1..] {
        let info = probe_media(&tools, p).await.map_err(|e| e.to_string())?;
        if info.primary_audio_track().is_none() {
            all_have_audio = false;
        }
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<ExportProgress>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let drain_task = tokio::spawn(async move {
        while let Some(prog) = rx.recv().await {
            eprintln!("[{:>3.0}%] {}", prog.fraction * 100.0, prog.status);
        }
    });

    let out_path = run_batch_join(
        &tools,
        &inputs,
        &output,
        reencode,
        target_res,
        all_have_audio,
        tx,
        cancel_rx,
    )
    .await
    .map_err(|e| e.to_string())?;
    let _ = drain_task.await;
    println!("{}", out_path.display());
    Ok(())
}

async fn cmd_export_cutlist(args: &[String]) -> Result<(), String> {
    let mut project_path: Option<PathBuf> = None;
    let mut output_path: Option<PathBuf> = None;
    let mut format = CutListExportFormat::Edl;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: snipmux-cli export-cutlist <project.snipmux.json> --format edl|youtube|csv|fcpxml [-o <output>]"
                );
                return Ok(());
            }
            "--format" | "-f" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --format")?;
                format = match val.to_ascii_lowercase().as_str() {
                    "edl" => CutListExportFormat::Edl,
                    "youtube" | "yt" | "txt" => CutListExportFormat::YouTubeChapters,
                    "csv" => CutListExportFormat::Csv,
                    "fcpxml" | "xml" => CutListExportFormat::Fcpxml,
                    other => {
                        return Err(format!(
                            "invalid --format `{other}` (use edl|youtube|csv|fcpxml)"
                        ));
                    }
                };
            }
            "-o" | "--output" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after -o/--output")?;
                output_path = Some(PathBuf::from(val));
            }
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
            s => {
                if project_path.is_none() {
                    project_path = Some(PathBuf::from(s));
                } else {
                    return Err(format!("unexpected extra argument `{s}`"));
                }
            }
        }
        i += 1;
    }

    let project_path = project_path.ok_or("missing <project.snipmux.json> path")?;
    let raw = std::fs::read_to_string(&project_path)
        .map_err(|e| format!("failed to read project {}: {e}", project_path.display()))?;
    let mut project = ProjectFile::from_json(&raw).map_err(|e| format!("invalid project: {e}"))?;

    let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;
    let info = probe_media(&tools, &project.media_path)
        .await
        .map_err(|e| e.to_string())?;
    project.cut_list.sanitize_for_duration(info.duration);

    let body = export_cut_list(
        format,
        &info,
        project.cut_list.segments(),
        &project.chapters,
    );

    if let Some(dest) = output_path {
        std::fs::write(&dest, body.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", dest.display()))?;
        println!("{}", dest.display());
    } else {
        print!("{body}");
    }
    Ok(())
}

async fn cmd_batch(args: &[String]) -> Result<(), String> {
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut output_dir: Option<PathBuf> = None;
    let mut preset: Option<ExportPreset> = None;
    let mut container = "mp4".to_string();
    let mut trim_black = false;
    let mut normalize_lufs = false;
    let mut use_hw_encode = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            "-o" | "--output" | "--output-dir" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after -o/--output-dir")?;
                output_dir = Some(PathBuf::from(val));
            }
            "--preset" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --preset")?;
                preset = Some(ExportPreset::parse_cli(val).ok_or_else(|| {
                    format!(
                        "invalid --preset `{val}` (use lossless|discord|gif|webp|hevc|9x16|mp3|wav|flac|m4a)"
                    )
                })?);
            }
            "--container" => {
                i += 1;
                let val = args.get(i).ok_or("missing value after --container")?;
                container = val.trim_start_matches('.').to_ascii_lowercase();
            }
            "--trim-black" => trim_black = true,
            "--normalize-lufs" => normalize_lufs = true,
            "--hw-encode" => use_hw_encode = true,
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
            s => inputs.push(PathBuf::from(s)),
        }
        i += 1;
    }

    if inputs.is_empty() {
        return Err("batch requires at least one input media file".into());
    }
    let output_dir = output_dir.ok_or("missing required -o <output-dir> directory")?;
    let operation = if trim_black {
        BatchOperation::AutoTrimBlack { container }
    } else if let Some(p) = preset {
        if p == ExportPreset::LosslessCopy && !normalize_lufs {
            BatchOperation::Remux { container }
        } else {
            BatchOperation::Preset {
                preset: p,
                normalize_lufs,
                use_hw_encode,
            }
        }
    } else {
        BatchOperation::Remux { container }
    };

    let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;
    let (tx, mut rx) = mpsc::unbounded_channel::<BatchQueueProgress>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let drain_task = tokio::spawn(async move {
        while let Some(prog) = rx.recv().await {
            eprintln!("[{:>3.0}%] {}", prog.fraction * 100.0, prog.current_file);
        }
    });

    let results = run_batch_queue(
        &tools,
        BatchJobRequest {
            inputs,
            output_dir,
            operation,
        },
        tx,
        cancel_rx,
    )
    .await
    .map_err(|e| e.to_string())?;
    let _ = drain_task.await;

    let mut failed = 0usize;
    for item in results {
        match item.output {
            Ok(p) => println!("{}", p.display()),
            Err(e) => {
                failed += 1;
                eprintln!("FAILED {}: {e}", item.input.display());
            }
        }
    }
    if failed > 0 {
        Err(format!("{failed} batch item(s) failed"))
    } else {
        Ok(())
    }
}
