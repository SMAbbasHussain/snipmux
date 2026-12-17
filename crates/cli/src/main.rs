use media_core::{
    AudioProcessingOptions, CaptionStylePreset, CutListExportFormat, CutMode, ExportPreset,
    MediaInfo, ProjectFile, ResolutionScale, SubtitleFormat, TranscodeOptions, VideoCodecChoice,
    export_cut_list, probe_fast,
};
use media_engine::{
    BatchJobRequest, BatchOperation, BatchQueueProgress, ExportMode, ExportProgress, ExportRequest,
    SmartCutCodecHints, SubtitleExportMode, ToolPaths, probe_media, probe_streams_only_ffprobe,
    run_batch_join, run_batch_queue, run_lossless_export,
};
use std::path::{Path, PathBuf};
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
          --preset lossless|discord|gif|webp|hevc|9x16|custom|av1|prores|mp3|wav|flac|m4a
                                                 Delivery preset (default: lossless)
          --codec h264|hevc|av1|prores           Target codec for custom transcode
          --crf <14..36>                         Quality CRF for custom transcode (default: 20)
          --bitrate <mbps>                       Target bitrate in Mbps (0 = CRF mode)
          --resolution source|2160p|1080p|720p|480p
                                                 Max output height for custom transcode
          --hdr-to-sdr                           Apply HDR10/PQ -> Rec.709 SDR tone mapping
          --fade-in <ms>                         Video & audio fade-in duration in ms
          --fade-out <ms>                        Video & audio fade-out duration in ms
          --speed <0.25..8.0>                    Playback speed multiplier (default: 1.0)
          --reverse                              Reverse video and audio playback
          --shorts-crop-x <-1.0..1.0>            Horizontal pan offset for 9:16 Shorts
          --normalize-lufs                       Apply -14 LUFS loudness normalization
          --hw-encode                            Use GPU hardware encoder (with CPU fallback)
          --subtitles none|srt|vtt|ass|soft|burn Subtitle export mode (default: none)
          --caption-style broadcast|shorts|karaoke|mono
                                                 Caption style for burn-in (default: broadcast)
          --template <pattern>                   Separate-clip filename pattern (default: {name}_seg{num}_{label})

    join <file1> <file2> [...] -o <output> [--reencode]
        Concatenate multiple media files losslessly (or normalize & re-encode with --reencode).

    batch <file1> <file2> [...] -o <output-dir> [OPTIONS]
        Batch-process multiple files in parallel (remux, quick-share presets, audio extraction, or black-frame trim).
        Options:
          --preset lossless|discord|gif|webp|hevc|9x16|mp3|wav|flac|m4a
          --container mp4|mkv|mov|webm           Target container for lossless remux / trim-black (default: mp4)
          --trim-black                           Auto-trim black gaps losslessly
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

/// Creates a cancellation channel wired to `Ctrl+C` (`SIGINT`) for CLI render/join/batch jobs.
fn spawn_ctrl_c_cancel() -> (watch::Sender<bool>, watch::Receiver<bool>) {
    let (tx, rx) = watch::channel(false);
    let tx_sig = tx.clone();
    tokio::spawn(async move {
        tokio::select! {
            res = tokio::signal::ctrl_c() => {
                if res.is_ok() {
                    eprintln!("Cancellation requested (Ctrl+C); stopping FFmpeg...");
                    let _ = tx_sig.send(true);
                }
            }
            _ = tx_sig.closed() => {}
        }
    });
    (tx, rx)
}

/// Probes media using pure-Rust `probe_fast` first WITHOUT requiring `ffmpeg`/`ffprobe` on PATH;
/// only discovers external tools if the container needs `ffprobe` fallback.
async fn probe_fast_or_ffprobe(path: &Path) -> Result<MediaInfo, String> {
    let owned = path.to_path_buf();
    let fast = tokio::task::spawn_blocking(move || probe_fast(&owned))
        .await
        .map_err(|e| format!("probe task panicked: {e}"))?;
    match fast {
        Ok(Some(info))
            if info.duration.0 > 0
                && (info.primary_video_track().is_none() || !info.keyframes.is_empty()) =>
        {
            Ok(info)
        }
        Err(media_core::ContainerError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("I/O error: {err}"))
        }
        _ => {
            let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;
            probe_media(&tools, path).await.map_err(|e| e.to_string())
        }
    }
}

async fn cmd_probe(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut as_json = false;
    let mut positional_only = false;
    for arg in args {
        if !positional_only {
            match arg.as_str() {
                "--" => {
                    positional_only = true;
                    continue;
                }
                "--json" => {
                    as_json = true;
                    continue;
                }
                "-h" | "--help" => {
                    println!("Usage: snipmux-cli probe <input> [--json]");
                    return Ok(());
                }
                s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
                _ => {}
            }
        }
        if input.is_none() {
            input = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected extra argument `{arg}`"));
        }
    }
    let input = input.ok_or("missing <input> media path")?;
    let info = probe_fast_or_ffprobe(&input).await?;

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
    let mut explicit_codec: Option<VideoCodecChoice> = None;
    let mut preset_implied_codec: Option<VideoCodecChoice> = None;
    let mut transcode = TranscodeOptions::default();
    let mut speed_factor = 1.0f64;
    let mut reverse = false;
    let mut shorts_crop_x = 0.0f32;
    let mut normalize_lufs = false;
    let mut use_hw_encode = false;
    let mut sub_mode = SubtitleExportMode::None;
    let mut caption_style = CaptionStylePreset::BroadcastClean;
    let mut filename_template = media_core::DEFAULT_FILENAME_TEMPLATE.to_string();
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        if !positional_only {
            match args[i].as_str() {
                "--" => {
                    positional_only = true;
                    i += 1;
                    continue;
                }
                "-h" | "--help" => {
                    print!("{USAGE}");
                    return Ok(());
                }
                "-o" | "--output" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after -o/--output")?;
                    output_path = Some(PathBuf::from(val));
                    i += 1;
                    continue;
                }
                "--mode" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --mode")?;
                    mode = match val.to_ascii_lowercase().as_str() {
                        "merge" => ExportMode::Merge,
                        "separate" => ExportMode::Separate,
                        other => {
                            return Err(format!("invalid --mode `{other}` (use merge|separate)"));
                        }
                    };
                    i += 1;
                    continue;
                }
                "--preset" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --preset")?;
                    let lc = val.trim().to_ascii_lowercase();
                    preset = ExportPreset::parse_cli(val).ok_or_else(|| {
                        format!(
                            "invalid --preset `{val}` (use lossless|discord|gif|webp|hevc|9x16|custom|av1|prores|mp3|wav|flac|m4a)"
                        )
                    })?;
                    preset_implied_codec = match lc.as_str() {
                        "av1" => Some(VideoCodecChoice::Av1),
                        "prores" => Some(VideoCodecChoice::ProRes422),
                        _ => None,
                    };
                    i += 1;
                    continue;
                }
                "--codec" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --codec")?;
                    explicit_codec = Some(match val.trim().to_ascii_lowercase().as_str() {
                        "h264" | "avc" | "x264" => VideoCodecChoice::H264,
                        "hevc" | "h265" | "x265" => VideoCodecChoice::Hevc,
                        "av1" => VideoCodecChoice::Av1,
                        "prores" | "prores422" => VideoCodecChoice::ProRes422,
                        other => {
                            return Err(format!(
                                "invalid --codec `{other}` (use h264|hevc|av1|prores)"
                            ));
                        }
                    });
                    if preset == ExportPreset::LosslessCopy {
                        preset = ExportPreset::CustomTranscode;
                    }
                    i += 1;
                    continue;
                }
                "--crf" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --crf")?;
                    let crf: u32 = val
                        .parse()
                        .map_err(|_| format!("invalid --crf `{val}` (expected integer 14..=36)"))?;
                    transcode.crf = crf.clamp(14, 36);
                    i += 1;
                    continue;
                }
                "--bitrate" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --bitrate")?;
                    let mbps: u32 = val.parse().map_err(|_| {
                        format!("invalid --bitrate `{val}` (expected integer Mbps)")
                    })?;
                    transcode.target_bitrate_mbps = mbps;
                    i += 1;
                    continue;
                }
                "--resolution" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --resolution")?;
                    transcode.resolution = match val.trim().to_ascii_lowercase().as_str() {
                        "source" | "native" => ResolutionScale::Source,
                        "2160p" | "4k" | "2160" => ResolutionScale::P2160,
                        "1080p" | "1080" => ResolutionScale::P1080,
                        "720p" | "720" => ResolutionScale::P720,
                        "480p" | "480" => ResolutionScale::P480,
                        other => {
                            return Err(format!(
                                "invalid --resolution `{other}` (use source|2160p|1080p|720p|480p)"
                            ));
                        }
                    };
                    i += 1;
                    continue;
                }
                "--hdr-to-sdr" => {
                    transcode.hdr_to_sdr = true;
                    i += 1;
                    continue;
                }
                "--fade-in" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --fade-in")?;
                    transcode.fade_in_ms = val
                        .parse()
                        .map_err(|_| format!("invalid --fade-in `{val}` (expected ms)"))?;
                    i += 1;
                    continue;
                }
                "--fade-out" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --fade-out")?;
                    transcode.fade_out_ms = val
                        .parse()
                        .map_err(|_| format!("invalid --fade-out `{val}` (expected ms)"))?;
                    i += 1;
                    continue;
                }
                "--speed" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --speed")?;
                    let spd: f64 = val
                        .parse()
                        .map_err(|_| format!("invalid --speed `{val}` (expected 0.25..=8.0)"))?;
                    if !spd.is_finite() || !(0.25..=8.0).contains(&spd) {
                        return Err(format!("--speed `{val}` out of range (0.25..=8.0)"));
                    }
                    speed_factor = spd;
                    i += 1;
                    continue;
                }
                "--reverse" => {
                    reverse = true;
                    i += 1;
                    continue;
                }
                "--shorts-crop-x" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --shorts-crop-x")?;
                    let x: f32 = val.parse().map_err(|_| {
                        format!("invalid --shorts-crop-x `{val}` (expected -1.0..=1.0)")
                    })?;
                    if !x.is_finite() {
                        return Err("--shorts-crop-x must be finite".into());
                    }
                    shorts_crop_x = x.clamp(-1.0, 1.0);
                    i += 1;
                    continue;
                }
                "--normalize-lufs" => {
                    normalize_lufs = true;
                    i += 1;
                    continue;
                }
                "--hw-encode" => {
                    use_hw_encode = true;
                    i += 1;
                    continue;
                }
                "--subtitles" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --subtitles")?;
                    sub_mode = match val.to_ascii_lowercase().as_str() {
                        "none" | "off" => SubtitleExportMode::None,
                        "srt" => SubtitleExportMode::Sidecar(SubtitleFormat::Srt),
                        "vtt" => SubtitleExportMode::Sidecar(SubtitleFormat::Vtt),
                        "ass" => SubtitleExportMode::Sidecar(SubtitleFormat::Ass),
                        "soft" | "softmux" => SubtitleExportMode::SoftMux,
                        "burn" | "burnin" => SubtitleExportMode::BurnIn,
                        other => {
                            return Err(format!(
                                "invalid --subtitles `{other}` (use none|srt|vtt|ass|soft|burn)"
                            ));
                        }
                    };
                    i += 1;
                    continue;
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
                    i += 1;
                    continue;
                }
                "--template" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --template")?;
                    filename_template = val.clone();
                    i += 1;
                    continue;
                }
                s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
                _ => {}
            }
        }
        if project_path.is_none() {
            project_path = Some(PathBuf::from(&args[i]));
        } else {
            return Err(format!("unexpected extra argument `{}`", args[i]));
        }
        i += 1;
    }

    if let Some(c) = explicit_codec.or(preset_implied_codec) {
        transcode.codec = c;
    }

    let project_path = project_path.ok_or("missing <project.snipmux.json> path")?;
    let output_path = output_path.ok_or("missing required -o <output> path")?;

    let raw = tokio::fs::read_to_string(&project_path)
        .await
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
    let (_cancel_tx, cancel_rx) = spawn_ctrl_c_cancel();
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
        shorts_crop_x,
        audio_options: AudioProcessingOptions {
            normalize_lufs,
            ..Default::default()
        },
        use_hw_encode,
        speed_factor,
        reverse,
        external_tracks: project.external_tracks,
        stream_overrides: project.stream_overrides,
        transcode,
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
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        if !positional_only {
            match args[i].as_str() {
                "--" => {
                    positional_only = true;
                    i += 1;
                    continue;
                }
                "-h" | "--help" => {
                    println!(
                        "Usage: snipmux-cli join <file1> <file2> [...] -o <output> [--reencode]"
                    );
                    return Ok(());
                }
                "-o" | "--output" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after -o/--output")?;
                    output = Some(PathBuf::from(val));
                    i += 1;
                    continue;
                }
                "--reencode" => {
                    reencode = true;
                    i += 1;
                    continue;
                }
                s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
                _ => {}
            }
        }
        inputs.push(PathBuf::from(&args[i]));
        i += 1;
    }

    if inputs.len() < 2 {
        return Err("join requires at least 2 input files".into());
    }
    let output = output.ok_or("missing required -o <output> path")?;

    let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;

    // Lossless concat demuxer join never uses `target_res` or `all_have_audio` — skip probing completely!
    // For `--reencode`, use fast header-only `probe_streams_only_ffprobe` (zero full-file packet scans).
    let (target_res, all_have_audio) = if reencode {
        let first_info = probe_streams_only_ffprobe(&tools, &inputs[0])
            .await
            .map_err(|e| e.to_string())?;
        let res = first_info
            .primary_video_track()
            .and_then(|v| v.width.zip(v.height));
        let mut audio_ok = first_info.primary_audio_track().is_some();
        for p in &inputs[1..] {
            let info = probe_streams_only_ffprobe(&tools, p)
                .await
                .map_err(|e| e.to_string())?;
            if info.primary_audio_track().is_none() {
                audio_ok = false;
            }
        }
        (res, audio_ok)
    } else {
        (None, true)
    };

    let (tx, mut rx) = mpsc::unbounded_channel::<ExportProgress>();
    let (_cancel_tx, cancel_rx) = spawn_ctrl_c_cancel();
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
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        if !positional_only {
            match args[i].as_str() {
                "--" => {
                    positional_only = true;
                    i += 1;
                    continue;
                }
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
                    i += 1;
                    continue;
                }
                "-o" | "--output" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after -o/--output")?;
                    output_path = Some(PathBuf::from(val));
                    i += 1;
                    continue;
                }
                s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
                _ => {}
            }
        }
        if project_path.is_none() {
            project_path = Some(PathBuf::from(&args[i]));
        } else {
            return Err(format!("unexpected extra argument `{}`", args[i]));
        }
        i += 1;
    }

    let project_path = project_path.ok_or("missing <project.snipmux.json> path")?;
    let raw = tokio::fs::read_to_string(&project_path)
        .await
        .map_err(|e| format!("failed to read project {}: {e}", project_path.display()))?;
    let mut project = ProjectFile::from_json(&raw).map_err(|e| format!("invalid project: {e}"))?;

    let info = probe_fast_or_ffprobe(&project.media_path).await?;
    project.cut_list.sanitize_for_duration(info.duration);

    let body = export_cut_list(
        format,
        &info,
        project.cut_list.segments(),
        &project.chapters,
    );

    if let Some(dest) = output_path {
        tokio::fs::write(&dest, body.as_bytes())
            .await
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
    let mut container_explicit = false;
    let mut trim_black = false;
    let mut normalize_lufs = false;
    let mut use_hw_encode = false;
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        if !positional_only {
            match args[i].as_str() {
                "--" => {
                    positional_only = true;
                    i += 1;
                    continue;
                }
                "-h" | "--help" => {
                    print!("{USAGE}");
                    return Ok(());
                }
                "-o" | "--output" | "--output-dir" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after -o/--output-dir")?;
                    output_dir = Some(PathBuf::from(val));
                    i += 1;
                    continue;
                }
                "--preset" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --preset")?;
                    let parsed = ExportPreset::parse_cli(val).ok_or_else(|| {
                        format!(
                            "invalid --preset `{val}` (use lossless|discord|gif|webp|hevc|9x16|mp3|wav|flac|m4a)"
                        )
                    })?;
                    if parsed == ExportPreset::CustomTranscode {
                        return Err(
                            "`batch --preset` does not support custom transcode options; use `render` for custom codec/CRF/bitrate"
                                .into(),
                        );
                    }
                    preset = Some(parsed);
                    i += 1;
                    continue;
                }
                "--container" => {
                    i += 1;
                    let val = args.get(i).ok_or("missing value after --container")?;
                    let cleaned = val.trim().trim_start_matches('.').to_ascii_lowercase();
                    if cleaned.is_empty() || !cleaned.chars().all(|c| c.is_ascii_alphanumeric()) {
                        return Err(format!(
                            "invalid --container `{val}` (expected alphanumeric extension such as mp4|mkv|mov|webm)"
                        ));
                    }
                    container = cleaned;
                    container_explicit = true;
                    i += 1;
                    continue;
                }
                "--trim-black" => {
                    trim_black = true;
                    i += 1;
                    continue;
                }
                "--normalize-lufs" => {
                    normalize_lufs = true;
                    i += 1;
                    continue;
                }
                "--hw-encode" => {
                    use_hw_encode = true;
                    i += 1;
                    continue;
                }
                s if s.starts_with('-') => return Err(format!("unknown flag `{s}`")),
                _ => {}
            }
        }
        inputs.push(PathBuf::from(&args[i]));
        i += 1;
    }

    if inputs.is_empty() {
        return Err("batch requires at least one input media file".into());
    }
    let output_dir = output_dir.ok_or("missing required -o <output-dir> directory")?;

    if trim_black && (preset.is_some() || normalize_lufs || use_hw_encode) {
        return Err(
            "--trim-black cannot be combined with --preset, --normalize-lufs, or --hw-encode"
                .into(),
        );
    }

    let operation = if trim_black {
        BatchOperation::AutoTrimBlack { container }
    } else if let Some(p) = preset {
        if p == ExportPreset::LosslessCopy && !normalize_lufs {
            BatchOperation::Remux { container }
        } else {
            if container_explicit {
                return Err(format!(
                    "--container `.{container}` cannot override the fixed output container of preset `{}`",
                    p.short_label()
                ));
            }
            BatchOperation::Preset {
                preset: p,
                normalize_lufs,
                use_hw_encode,
            }
        }
    } else if normalize_lufs || use_hw_encode {
        if container_explicit {
            return Err(
                "--container cannot be combined with --normalize-lufs/--hw-encode in batch preset mode"
                    .into(),
            );
        }
        BatchOperation::Preset {
            preset: ExportPreset::LosslessCopy,
            normalize_lufs,
            use_hw_encode,
        }
    } else {
        BatchOperation::Remux { container }
    };

    let tools = ToolPaths::discover(None).map_err(|e| e.to_string())?;
    let (tx, mut rx) = mpsc::unbounded_channel::<BatchQueueProgress>();
    let (_cancel_tx, cancel_rx) = spawn_ctrl_c_cancel();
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
