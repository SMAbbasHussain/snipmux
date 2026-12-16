use media_core::{
    CutList, PeakPyramid, SnapMode, SubtitleFormat, SubtitleLintConfig, SubtitleTrack, TimeRange,
    TimestampUs, WAVEFORM_SAMPLE_RATE,
};
use media_engine::{
    ExportMode, ExportRequest, SmartCutCodecHints, SubtitleExportMode, ToolPaths, probe_media,
    run_lossless_export,
};
use std::process::Command;
use std::time::Instant;
use tokio::sync::{mpsc, watch};

#[tokio::main]
async fn main() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be on PATH");
    let dir = std::env::temp_dir().join("snipmux_perf_bench");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    println!("=== SnipMux Performance Benchmark ===");
    println!(
        "Logical CPUs: {}",
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    );

    // Generate a 32-second 1080p 30fps test video with 2-second GOPs (16 keyframes) + 48kHz stereo audio.
    let src = dir.join("bench_1080p_32s.mp4");
    let t_gen = Instant::now();
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=32:size=1920x1080:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=32:sample_rate=48000",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "60",
            "-keyint_min",
            "60",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            src.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success(), "failed to generate benchmark fixture");
    println!(
        "Generated 1080p 32s fixture ({:.1} MB) in {:.2}s",
        std::fs::metadata(&src).unwrap().len() as f64 / (1024.0 * 1024.0),
        t_gen.elapsed().as_secs_f64()
    );

    let info = probe_media(&tools, &src).await.unwrap();
    println!(
        "[1] Pure-Rust MP4 probe: {:.3} ms ({} keyframes)",
        info.probe_elapsed_us as f64 / 1000.0,
        info.keyframes.len()
    );

    // Build 6 lossless segments (4s each) across the 32s clip.
    let mut lossless_cuts = CutList::new(info.duration);
    let lossless_ranges: Vec<(TimeRange, String)> = (0..6)
        .map(|i| {
            let s = TimestampUs::from_millis(i * 5_000);
            let e = TimestampUs::from_millis(i * 5_000 + 4_000);
            (TimeRange::new(s, e).unwrap(), format!("Clip {}", i + 1))
        })
        .collect();
    lossless_cuts.replace_with_ranges(&lossless_ranges).unwrap();
    let eff_segs = lossless_cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    // Benchmark 2: Multi-segment Lossless Separate (6 clips)
    let out_sep = dir.join("lossless_sep.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_ctx, crx) = watch::channel(false);
    let t0 = Instant::now();
    let sep_files = run_lossless_export(
        &tools,
        ExportRequest {
            input: src.clone(),
            output: out_sep,
            segments: eff_segs.clone(),
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Separate,
            subtitles: None,
            subtitle_export: SubtitleExportMode::None,
            caption_style: Default::default(),
            export_preset: Default::default(),
            metadata: Default::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let sep_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(sep_files.len(), 6);
    println!("[2] 6-segment Lossless Separate: {:.1} ms", sep_ms);

    // Benchmark 3: Multi-segment Lossless Merge (6 clips -> 1 file)
    let out_merge = dir.join("lossless_merge.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_ctx, crx) = watch::channel(false);
    let t0 = Instant::now();
    run_lossless_export(
        &tools,
        ExportRequest {
            input: src.clone(),
            output: out_merge,
            segments: eff_segs,
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: None,
            subtitle_export: SubtitleExportMode::None,
            caption_style: Default::default(),
            export_preset: Default::default(),
            metadata: Default::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let merge_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("[3] 6-segment Lossless Merge:    {:.1} ms", merge_ms);

    // Benchmark 4: 4-segment mid-GOP Smart Cut Merge (1080p partial-GOP re-encodes!)
    let mut smart_cuts = CutList::new(info.duration);
    let smart_ranges: Vec<(TimeRange, String)> = [
        (700, 6_500),
        (8_700, 14_500),
        (16_700, 22_500),
        (24_700, 30_500),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (s, e))| {
        (
            TimeRange::new(TimestampUs::from_millis(s), TimestampUs::from_millis(e)).unwrap(),
            format!("Smart {}", i + 1),
        )
    })
    .collect();
    smart_cuts.replace_with_ranges(&smart_ranges).unwrap();
    let smart_plans = smart_cuts.smart_cut_plans(&info.keyframes);
    let out_smart = dir.join("smart_merge.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_ctx, crx) = watch::channel(false);
    let t0 = Instant::now();
    run_lossless_export(
        &tools,
        ExportRequest {
            input: src.clone(),
            output: out_smart,
            segments: Vec::new(),
            smart_cut_plans: Some(smart_plans),
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: None,
            subtitle_export: SubtitleExportMode::None,
            caption_style: Default::default(),
            export_preset: Default::default(),
            metadata: Default::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let smart_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("[4] 4-segment Smart Cut Merge:   {:.1} ms", smart_ms);

    // Benchmark 5: PeakPyramid 1-hour ingestion + 1,000x 1600-column queries
    let one_hr_us = TimestampUs::from_micros(3_600_000_000);
    let chunk = vec![0.42f32; 8_000]; // 1 second chunks
    let mut pyr = PeakPyramid::new(one_hr_us);
    let t0 = Instant::now();
    for _ in 0..3600 {
        pyr.push_pcm_chunk(&chunk);
    }
    pyr.finish();
    let pyr_ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let full_range = TimeRange::new(TimestampUs::ZERO, one_hr_us).unwrap();
    let t0 = Instant::now();
    let mut checksum: i64 = 0;
    for _ in 0..1000 {
        let cols = pyr.query_peaks(full_range, 1600);
        checksum += cols[0].max as i64;
    }
    let pyr_query_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "[5] PeakPyramid 1hr ingest: {:.1} ms | 1,000x 1600-col queries: {:.2} ms (chk={checksum})",
        pyr_ingest_ms, pyr_query_ms
    );

    // Benchmark 6: SubtitleTrack 5,000 cues lint + active_cues_at x 10,000 + remap across 20 segments
    let mut sub = SubtitleTrack::new(SubtitleFormat::Srt);
    for i in 0..5_000i64 {
        sub.add_cue(
            TimestampUs::from_millis(i * 1_000),
            TimestampUs::from_millis(i * 1_000 + 800),
            "Pure Rust lossless video editing subtitle line.",
        )
        .unwrap();
    }
    let t0 = Instant::now();
    let issues = sub.lint(SubtitleLintConfig::default());
    let lint_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t0 = Instant::now();
    let mut hits = 0usize;
    for i in 0..10_000i64 {
        hits += sub
            .active_cues_at(TimestampUs::from_millis((i * 499) % 5_000_000))
            .len();
    }
    let lookup_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let seg_ranges: Vec<TimeRange> = (0..20)
        .map(|i| {
            TimeRange::new(
                TimestampUs::from_millis(i * 200_000),
                TimestampUs::from_millis(i * 200_000 + 120_000),
            )
            .unwrap()
        })
        .collect();
    let t0 = Instant::now();
    let remapped = sub.remap_for_ranges(&seg_ranges, true);
    let remap_ms = t0.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[6] 5,000-cue Subtitles: lint={:.2} ms ({} issues) | 10k active_cues_at={:.2} ms (hits={hits}) | 20-seg remap={:.2} ms ({} cues)",
        lint_ms,
        issues.len(),
        lookup_ms,
        remap_ms,
        remapped[0].len()
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = WAVEFORM_SAMPLE_RATE;
}
