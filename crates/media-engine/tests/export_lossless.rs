use media_core::{CutList, SnapMode, TimestampUs};
use media_engine::{
    ExportMode, ExportRequest, SmartCutCodecHints, SubtitleExportMode, ToolPaths,
    format_concat_manifest, probe_media, probe_with_ffprobe, run_lossless_export,
};
use std::path::PathBuf;
use std::process::Command;
use tokio::sync::{mpsc, watch};

#[test]
fn test_concat_manifest_escaping_windows_and_unicode() {
    let paths = vec![
        PathBuf::from(r"C:\Users\O'Brien\Videos\café clip (1).mp4"),
        PathBuf::from("/home/user/don't stop/part 2.mkv"),
    ];
    let manifest = format_concat_manifest(&paths);
    let lines: Vec<&str> = manifest.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0],
        r"file 'C:/Users/O'\''Brien/Videos/café clip (1).mp4'"
    );
    assert_eq!(lines[1], r"file '/home/user/don'\''t stop/part 2.mkv'");
}

#[tokio::test]
async fn test_lossless_single_cut_zero_reencode() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_export_single");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("input_6s.mp4");
    let output = dir.join("cut_2s_to_5s.mp4");

    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=6:size=320x180:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6:sample_rate=48000",
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-keyint_min",
            "30",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let mut cuts = CutList::new(info.duration);
    let seg_id = cuts.segments()[0].id;
    cuts.set_in_point(seg_id, TimestampUs::from_micros(2_000_000))
        .unwrap();
    cuts.set_out_point(seg_id, TimestampUs::from_micros(5_000_000))
        .unwrap();
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    // Strip audio stream by selecting only stream 0 (video).
    let req = ExportRequest {
        input: input.clone(),
        output: output.clone(),
        segments: eff,
        smart_cut_plans: None,
        smart_cut_hints: SmartCutCodecHints::default(),
        selected_streams: vec![0],
        mode: ExportMode::Merge,
        subtitles: None,
        subtitle_export: SubtitleExportMode::None,
        caption_style: Default::default(),
        export_preset: Default::default(),
        metadata: Default::default(),
        chapters: Vec::new(),
        ..ExportRequest::default()
    };

    let exported = run_lossless_export(&tools, req, tx, cancel_rx)
        .await
        .unwrap();
    assert_eq!(exported, vec![output.clone()]);

    let mut saw_done = false;
    while let Ok(p) = rx.try_recv() {
        if p.fraction >= 1.0 {
            saw_done = true;
        }
    }
    assert!(saw_done);

    let out_info = probe_with_ffprobe(&tools, &output).await.unwrap();
    assert_eq!(out_info.tracks.len(), 1, "only video stream should remain");
    assert_eq!(out_info.tracks[0].codec_name, "h264");
    assert!(
        (out_info.duration.as_secs_f64() - 3.0).abs() < 0.35,
        "expected ~3s cut, got {}s",
        out_info.duration.as_secs_f64()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_lossless_multi_segment_merge_with_tricky_filename() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux O'Brien café merge");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("source clip (1).mp4");
    let output = dir.join("merged O'Brien's cut.mp4");

    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=6:size=320x180:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6:sample_rate=48000",
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-keyint_min",
            "30",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let mut cuts = CutList::new(info.duration);
    // Keep [0s..2s] and [4s..6s], drop middle [2s..4s].
    let mid_id = cuts.split_at(TimestampUs::from_micros(2_000_000)).unwrap();
    let _tail_id = cuts.split_at(TimestampUs::from_micros(4_000_000)).unwrap();
    cuts.toggle_segment(mid_id).unwrap();

    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);
    assert_eq!(eff.len(), 2);

    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let req = ExportRequest {
        input,
        output: output.clone(),
        segments: eff,
        smart_cut_plans: None,
        smart_cut_hints: SmartCutCodecHints::default(),
        selected_streams: info.default_selected_streams(),
        mode: ExportMode::Merge,
        subtitles: None,
        subtitle_export: SubtitleExportMode::None,
        caption_style: Default::default(),
        export_preset: Default::default(),
        metadata: Default::default(),
        chapters: Vec::new(),
        ..ExportRequest::default()
    };

    let exported = run_lossless_export(&tools, req, tx, cancel_rx)
        .await
        .unwrap();
    assert_eq!(exported, vec![output.clone()]);

    let merged_info = probe_with_ffprobe(&tools, &output).await.unwrap();
    assert!(
        (merged_info.duration.as_secs_f64() - 4.0).abs() < 0.45,
        "expected ~4s merged output, got {}s",
        merged_info.duration.as_secs_f64()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_shifted_start_time_cut_alignment() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_shifted_pts");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // MPEG-TS routinely carries non-zero start_time (e.g., 10s+ broadcast/OBS PTS offset).
    let input = dir.join("shifted_10s.ts");
    let output = dir.join("cut_from_shifted.mkv");

    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=5:size=320x180:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=5:sample_rate=48000",
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-keyint_min",
            "30",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            "-output_ts_offset",
            "10",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    // MPEG-TS goes through the ffprobe fallback and must normalize keyframes to 0-based timeline.
    let info = probe_media(&tools, &input).await.unwrap();
    assert!(
        info.start_time.as_secs_f64() >= 9.0,
        "expected shifted start_time >= 9s, got {}s",
        info.start_time.as_secs_f64()
    );
    assert!(!info.keyframes.is_empty());
    assert!(
        info.keyframes.as_slice()[0].as_secs_f64() < 0.5,
        "first keyframe must be normalized near 0s, got {}s",
        info.keyframes.as_slice()[0].as_secs_f64()
    );

    let mut cuts = CutList::new(info.duration);
    let seg_id = cuts.segments()[0].id;
    // Set in-point slightly after the ~1.02s keyframe so PreviousKeyframe snaps to ~1.02s (not 0.02s).
    cuts.set_in_point(seg_id, TimestampUs::from_micros(1_150_000))
        .unwrap();
    cuts.set_out_point(seg_id, TimestampUs::from_micros(4_000_000))
        .unwrap();
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);
    let expected_secs = eff[0].effective_duration().as_secs_f64();
    assert!(
        (eff[0].effective_start.as_secs_f64() - 1.0).abs() < 0.15,
        "expected PreviousKeyframe snap near 1.0s, got {}s",
        eff[0].effective_start.as_secs_f64()
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let req = ExportRequest {
        input,
        output: output.clone(),
        segments: eff,
        smart_cut_plans: None,
        smart_cut_hints: SmartCutCodecHints::default(),
        selected_streams: info.default_selected_streams(),
        mode: ExportMode::Merge,
        subtitles: None,
        subtitle_export: SubtitleExportMode::None,
        caption_style: Default::default(),
        export_preset: Default::default(),
        metadata: Default::default(),
        chapters: Vec::new(),
        ..ExportRequest::default()
    };

    run_lossless_export(&tools, req, tx, cancel_rx)
        .await
        .unwrap();

    let out_info = probe_with_ffprobe(&tools, &output).await.unwrap();
    // MPEG-TS muxes ~0.4s of audio pre-roll before the target video keyframe to preserve A/V sync;
    // verify the exported video starts on a keyframe, contains ~3 GOPs (~3s), and is not empty/shifted.
    assert!(
        out_info.duration.as_secs_f64() >= expected_secs - 0.35
            && out_info.duration.as_secs_f64() <= expected_secs + 0.75,
        "expected ~{expected_secs:.2}s cut (+ TS audio pre-roll) from shifted MPEG-TS, got {:.2}s",
        out_info.duration.as_secs_f64()
    );
    assert!(
        out_info.keyframes.len() >= 3,
        "expected >= 3 video keyframes in ~3s 1s-GOP cut, got {}",
        out_info.keyframes.len()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_smart_cut_mid_gop_frame_accurate_and_decodable() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_smart_cut_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 6-second 30fps video with 2-second GOPs (keyframes at 0.0s, 2.0s, 4.0s).
    let input = dir.join("gop2s.mp4");
    let output = dir.join("smart_cut_out.mp4");

    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=6:size=320x180:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6:sample_rate=48000",
            "-c:v",
            "libx264",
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
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &input).await.unwrap();
    assert_eq!(
        info.keyframes.len(),
        3,
        "expected 3 keyframes at 0s, 2s, 4s"
    );

    // Request a mid-GOP cut [0.700s .. 4.500s] -> 3.800s duration!
    // (PreviousKeyframe would snap to 0.0s -> 4.5s; Smart Cut must re-encode ONLY [0.7..2.0s] and copy [2.0..4.5s]!)
    let mut cuts = CutList::new(info.duration);
    let seg_id = cuts.segments()[0].id;
    cuts.set_in_point(seg_id, TimestampUs::from_micros(700_000))
        .unwrap();
    cuts.set_out_point(seg_id, TimestampUs::from_micros(4_500_000))
        .unwrap();

    let plans = cuts.smart_cut_plans(&info.keyframes);
    assert_eq!(plans.len(), 1);
    assert!(!plans[0].is_pure_stream_copy());
    assert!(plans[0].leading_reencode.is_some());
    assert!(plans[0].stream_copy_body.is_some());

    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let req = ExportRequest {
        input,
        output: output.clone(),
        segments: Vec::new(),
        smart_cut_plans: Some(plans),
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
    };

    run_lossless_export(&tools, req, tx, cancel_rx)
        .await
        .unwrap();

    let out_info = probe_with_ffprobe(&tools, &output).await.unwrap();
    assert!(
        (out_info.duration.as_secs_f64() - 3.8).abs() < 0.25,
        "Smart Cut must yield frame-accurate ~3.80s (not 4.5s snapped), got {:.3}s",
        out_info.duration.as_secs_f64()
    );

    // Verify full bitstream decodability with zero FFmpeg errors.
    let decode_verify = Command::new(&tools.ffmpeg)
        .args([
            "-v",
            "error",
            "-i",
            output.to_str().unwrap(),
            "-f",
            "null",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        decode_verify.status.success(),
        "Smart Cut output failed decode check: {}",
        String::from_utf8_lossy(&decode_verify.stderr)
    );
    assert!(
        decode_verify.stderr.is_empty(),
        "Smart Cut output produced decode warnings/errors: {}",
        String::from_utf8_lossy(&decode_verify.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_export_rejects_same_input_output_and_handles_relative_merge_path() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_audit_export_rel");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("src.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=4:size=160x90:rate=25",
            "-c:v",
            "libx264",
            "-g",
            "25",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());
    let orig_size = std::fs::metadata(&input).unwrap().len();
    let info = probe_media(&tools, &input).await.unwrap();

    let mut cuts = CutList::new(info.duration);
    cuts.split_at(TimestampUs::from_micros(2_000_000)).unwrap();
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    // 1. Output == Input must be rejected immediately without truncating source!
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_ctx, crx) = watch::channel(false);
    let err = run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: input.clone(),
            segments: eff.clone(),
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
    .unwrap_err();
    assert!(
        err.to_string().contains("overwrite"),
        "expected overwrite guard error, got: {err}"
    );
    assert_eq!(std::fs::metadata(&input).unwrap().len(), orig_size);

    // 2. Relative output path in ExportMode::Merge must succeed cleanly (no doubled concat path)!
    let rel_name = format!("snipmux_rel_merge_test_{}.mp4", std::process::id());
    let rel_output = PathBuf::from(&rel_name);
    let _ = std::fs::remove_file(&rel_output);
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_ctx2, crx2) = watch::channel(false);
    let outs = run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: rel_output.clone(),
            segments: eff,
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
        tx2,
        crx2,
    )
    .await
    .unwrap();
    assert_eq!(outs.len(), 1);
    assert!(rel_output.is_file());
    let _ = std::fs::remove_file(&rel_output);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_batch_join_lossless_three_clips() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_test_batch_join");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut inputs = Vec::new();
    for (idx, color) in ["red", "green", "blue"].iter().enumerate() {
        let path = dir.join(format!("part_{idx}.mp4"));
        let st = Command::new(&tools.ffmpeg)
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={color}:s=320x180:d=1.5:r=30"),
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency={}:duration=1.5", 330 + idx * 110),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "30",
                "-c:a",
                "aac",
                path.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(st.success());
        inputs.push(path);
    }

    let output = dir.join("joined.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let saved =
        media_engine::run_batch_join(&tools, &inputs, &output, false, None, true, tx, cancel_rx)
            .await
            .unwrap();

    assert_eq!(saved, output);
    let info = probe_with_ffprobe(&tools, &output).await.unwrap();
    assert!(
        (info.duration.as_secs_f64() - 4.5).abs() < 0.35,
        "joined 3 x 1.5s clips should be ~4.5s, got {:.3}s",
        info.duration.as_secs_f64()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_lossless_rotation_metadata_and_chapters_export() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_test_meta_rot_chap");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("src.mp4");
    let output = dir.join("out_rot_chap.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=4:size=320x180:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cuts = CutList::new(info.duration);
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    let mut chapters = Vec::new();
    media_core::add_chapter_marker(
        &mut chapters,
        TimestampUs::from_millis(2_000),
        info.duration,
        "Part Two",
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let req = ExportRequest {
        input,
        output: output.clone(),
        segments: eff,
        smart_cut_plans: None,
        smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
        selected_streams: info.default_selected_streams(),
        mode: ExportMode::Merge,
        subtitles: None,
        subtitle_export: SubtitleExportMode::None,
        caption_style: Default::default(),
        export_preset: Default::default(),
        metadata: media_core::ContainerMetadata {
            title: "SnipMux Rotated Demo".into(),
            artist: String::new(),
            comment: String::new(),
            rotation: media_core::Rotation::Deg90,
        },
        chapters,
        ..ExportRequest::default()
    };
    run_lossless_export(&tools, req, tx, cancel_rx)
        .await
        .unwrap();

    // Verify rotation display matrix via ffprobe.
    let rot_out = Command::new(&tools.ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream_side_data=rotation",
            "-of",
            "default=nw=1:nk=1",
            output.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let rot_str = String::from_utf8_lossy(&rot_out.stdout);
    assert!(
        rot_str.trim().contains("90"),
        "expected 90-degree rotation side-data, got `{rot_str}`"
    );

    // Verify chapters round-tripped into the MP4 container!
    let probed_out = probe_with_ffprobe(&tools, &output).await.unwrap();
    assert_eq!(probed_out.chapters.len(), 2);
    assert_eq!(probed_out.chapters[1].title, "Part Two");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_export_presets_gif_discord_and_shorts_9x16_with_karaoke() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe required");
    let dir = std::env::temp_dir().join(format!("snipmux_presets_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("landscape.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cuts = CutList::new(info.duration);
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    // 1. Animated GIF preset -> authentic GIF89a binary!
    let gif_out = dir.join("clip.gif");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: gif_out.clone(),
            segments: eff.clone(),
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: None,
            subtitle_export: SubtitleExportMode::None,
            caption_style: media_core::CaptionStylePreset::BroadcastClean,
            export_preset: media_core::ExportPreset::AnimatedGif,
            metadata: media_core::ContainerMetadata::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let gif_bytes = std::fs::read(&gif_out).unwrap();
    assert!(gif_bytes.starts_with(b"GIF89a"), "expected GIF89a header");

    // 2. Discord 10 MB preset -> valid MP4 cleanly under 10 MB!
    let discord_out = dir.join("discord.mp4");
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_c2, crx2) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: discord_out.clone(),
            segments: eff.clone(),
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: None,
            subtitle_export: SubtitleExportMode::None,
            caption_style: media_core::CaptionStylePreset::BroadcastClean,
            export_preset: media_core::ExportPreset::Discord10MB,
            metadata: media_core::ContainerMetadata::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx2,
        crx2,
    )
    .await
    .unwrap();
    let discord_size = std::fs::metadata(&discord_out).unwrap().len();
    assert!(discord_size > 1_000 && discord_size < 10_000_000);

    // 3. 9:16 Vertical Shorts + Karaoke ASS Burn-In -> 1080×1920 portrait MP4!
    let mut sub = media_core::SubtitleTrack::new(media_core::SubtitleFormat::Srt);
    sub.add_cue(
        TimestampUs::from_millis(100),
        TimestampUs::from_millis(1_800),
        "Fast Rust Video Cutter",
    )
    .unwrap();
    let shorts_out = dir.join("shorts.mp4");
    let (tx3, _rx3) = mpsc::unbounded_channel();
    let (_c3, crx3) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: shorts_out.clone(),
            segments: eff,
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: Some(sub),
            subtitle_export: SubtitleExportMode::BurnIn,
            caption_style: media_core::CaptionStylePreset::KaraokeHighlight,
            export_preset: media_core::ExportPreset::Shorts9x16,
            shorts_crop_x: 0.65,
            metadata: media_core::ContainerMetadata::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx3,
        crx3,
    )
    .await
    .unwrap();
    let shorts_info = probe_with_ffprobe(&tools, &shorts_out).await.unwrap();
    let v = shorts_info.primary_video_track().unwrap();
    assert_eq!(v.width, Some(1080));
    assert_eq!(v.height, Some(1920));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_reordered_nonlinear_merge_and_custom_filename_template() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_reorder_template_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("source.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let mut cuts = CutList::new(info.duration);
    let seg2 = cuts.split_at(TimestampUs::from_millis(2_000)).unwrap();
    let seg3 = cuts.split_at(TimestampUs::from_millis(4_000)).unwrap();
    cuts.rename_segment(1, "Intro").unwrap();
    cuts.rename_segment(seg3, "Finale").unwrap();
    // Disable middle [2s..4s] and move Finale [4s..6s] ABOVE Intro [0s..2s] for non-linear assembly!
    cuts.toggle_segment(seg2).unwrap();
    assert!(cuts.move_segment_up(seg3));
    assert!(cuts.move_segment_up(seg3));

    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);
    assert_eq!(eff.len(), 2);
    assert_eq!(eff[0].label, "Finale");
    assert_eq!(eff[1].label, "Intro");

    // 1. Non-linear merge stitches Finale + Intro cleanly (~4s total).
    let merged_out = dir.join("nonlinear_merged.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: merged_out.clone(),
            segments: eff.clone(),
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let merged_info = probe_with_ffprobe(&tools, &merged_out).await.unwrap();
    assert!(
        (merged_info.duration.as_secs_f64() - 4.0).abs() < 0.45,
        "expected ~4s non-linear merged clip, got {:.2}s",
        merged_info.duration.as_secs_f64()
    );

    // 2. Separate export respects custom filename template tokens `{num}-{label}_{start}-{end}`!
    let sep_template_path = dir.join("highlight.mp4");
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_c2, crx2) = watch::channel(false);
    let sep_outs = run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: sep_template_path,
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Separate,
            filename_template: "{num}-{label}_{start}_to_{end}".to_string(),
            ..ExportRequest::default()
        },
        tx2,
        crx2,
    )
    .await
    .unwrap();
    assert_eq!(sep_outs.len(), 2);
    let n1 = sep_outs[0].file_name().unwrap().to_str().unwrap();
    let n2 = sep_outs[1].file_name().unwrap().to_str().unwrap();
    assert_eq!(n1, "01-Finale_00m04s_to_00m06s.mp4");
    assert_eq!(n2, "02-Intro_00m00s_to_00m02s.mp4");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_freeform_crop_and_privacy_blur_pixelate_export() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_video_fx_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("source_640x360.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cuts = CutList::new(info.duration);
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    let out = dir.join("cropped_blurred.mp4");
    let fx = media_core::VideoEffects {
        crop: media_core::NormalizedRect::new(0.25, 0.25, 0.5, 0.5), // 320x180
        blur_regions: vec![
            media_core::BlurRegion {
                rect: media_core::NormalizedRect::new(0.30, 0.30, 0.15, 0.15).unwrap(),
                style: media_core::BlurStyle::Gaussian,
                strength: 12,
            },
            media_core::BlurRegion {
                rect: media_core::NormalizedRect::new(0.50, 0.45, 0.15, 0.15).unwrap(),
                style: media_core::BlurStyle::Pixelate,
                strength: 12,
            },
        ],
    };
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: out.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            video_effects: fx,
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();

    let out_info = probe_with_ffprobe(&tools, &out).await.unwrap();
    let v = out_info.primary_video_track().unwrap();
    assert_eq!(v.width, Some(320));
    assert_eq!(v.height, Some(180));
    assert!(out_info.primary_audio_track().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_audio_only_export_amix_mixdown_and_loudnorm() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_audio_fx_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Create a 2-second test clip with 1 video + 2 distinct audio tracks (simulating OBS Mic + Desktop).
    let input = dir.join("dual_audio.mp4");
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
            "sine=frequency=440:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=2",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-map",
            "2:a:0",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let audio_ids: Vec<usize> = info
        .tracks
        .iter()
        .filter(|t| t.kind == media_core::TrackKind::Audio)
        .map(|t| t.index)
        .collect();
    assert_eq!(audio_ids.len(), 2);

    let cuts = CutList::new(info.duration);
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    // 1. Audio-Only WAV + FLAC extraction with multi-track mixdown + -14 LUFS loudnorm!
    let mut audio_opts = media_core::AudioProcessingOptions {
        mix_audio_tracks: true,
        normalize_lufs: true,
        target_lufs: -14.0,
        ..Default::default()
    };
    audio_opts.track_gains_db.insert(audio_ids[0], 3.0);
    audio_opts.track_gains_db.insert(audio_ids[1], -6.0);

    let flac_out = dir.join("podcast.flac");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: flac_out.clone(),
            segments: eff.clone(),
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            export_preset: media_core::ExportPreset::AudioOnly(media_core::AudioExportFormat::Flac),
            audio_options: audio_opts.clone(),
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let flac_info = probe_with_ffprobe(&tools, &flac_out).await.unwrap();
    assert!(flac_info.primary_video_track().is_none());
    assert_eq!(flac_info.primary_audio_track().unwrap().codec_name, "flac");

    // 2. Lossless-video MP4 with 2-track `amix` mixdown into 1 normalized audio track!
    let mixed_mp4 = dir.join("mixed_video.mp4");
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_c2, crx2) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: mixed_mp4.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            export_preset: media_core::ExportPreset::LosslessCopy,
            audio_options: audio_opts,
            ..ExportRequest::default()
        },
        tx2,
        crx2,
    )
    .await
    .unwrap();
    let mixed_info = probe_with_ffprobe(&tools, &mixed_mp4).await.unwrap();
    assert!(mixed_info.primary_video_track().is_some());
    let out_audio_tracks: Vec<_> = mixed_info
        .tracks
        .iter()
        .filter(|t| t.kind == media_core::TrackKind::Audio)
        .collect();
    assert_eq!(
        out_audio_tracks.len(),
        1,
        "2-track amix mixdown must produce exactly 1 combined stereo audio stream"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_hw_encode_auto_detection_and_transparent_fallback() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_hw_enc_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("hw_src.mp4");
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
            "sine=frequency=440:duration=2",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cuts = CutList::new(info.duration);
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    // Export Discord 10 MB with `use_hw_encode: true` (uses GPU if verified, falls back cleanly to CPU otherwise).
    let out = dir.join("hw_discord.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: out.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            export_preset: media_core::ExportPreset::Discord10MB,
            use_hw_encode: true,
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();

    let out_info = probe_with_ffprobe(&tools, &out).await.unwrap();
    assert!(out_info.primary_video_track().is_some());
    assert!((out_info.duration.as_secs_f64() - 2.0).abs() < 0.4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_speed_timelapse_reverse_and_attached_cover_thumbnail() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_speed_cover_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("src_4s.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cuts = CutList::new(info.duration);
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    // 1. 2x Timelapse + Reverse -> ~2.0s valid playable output!
    let speed_out = dir.join("timelapse_rev.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: speed_out.clone(),
            segments: eff.clone(),
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            speed_factor: 2.0,
            reverse: true,
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let speed_info = probe_with_ffprobe(&tools, &speed_out).await.unwrap();
    assert!(
        (speed_info.duration.as_secs_f64() - 2.0).abs() < 0.45,
        "2x speed on 4s clip should be ~2s, got {:.2}s",
        speed_info.duration.as_secs_f64()
    );

    // 2. Zero-reencode lossless cut + embedded cover thumbnail (`attached_pic`)!
    let cover_out = dir.join("with_cover.mp4");
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_c2, crx2) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: cover_out.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            cover_frame_pts: Some(TimestampUs::from_millis(1_500)),
            ..ExportRequest::default()
        },
        tx2,
        crx2,
    )
    .await
    .unwrap();
    let cover_info = probe_with_ffprobe(&tools, &cover_out).await.unwrap();
    let has_mjpeg_cover = cover_info
        .tracks
        .iter()
        .any(|t| t.kind == media_core::TrackKind::Other && t.codec_name == "mjpeg");
    assert!(
        has_mjpeg_cover,
        "expected embedded mjpeg attached_pic cover track in MP4, got: {:?}",
        cover_info.tracks
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_external_tracks_stream_delay_flags_and_demux_all() {
    let tools = ToolPaths::discover(None).expect("ffmpeg + ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_ext_tracks_demux_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("base.mkv");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    // Create an external audio commentary file (AAC M4A) and an external SRT subtitle file.
    let ext_audio = dir.join("commentary.m4a");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=660:duration=6",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
        ])
        .arg(&ext_audio)
        .status()
        .expect("ffmpeg failed generating external audio");
    assert!(status.success());

    let ext_sub = dir.join("bonus.srt");
    std::fs::write(&ext_sub, "1\n00:00:00,200 --> 00:00:02,000\nBonus track!\n").unwrap();

    let info = probe_media(&tools, &input).await.unwrap();
    let cut = CutList::new(info.duration);
    let eff = cut.effective_cut_ranges(&info.keyframes, SnapMode::Exact);

    let mut stream_overrides = std::collections::BTreeMap::new();
    stream_overrides.insert(
        1usize,
        media_core::StreamMetadataOverride {
            title: "Original Stereo".into(),
            language: "eng".into(),
            delay_ms: 150,
            is_default: Some(true),
            is_forced: None,
        },
    );

    let mut ext_aud = media_core::ExternalTrack::from_path(ext_audio);
    ext_aud.language = "jpn".into();
    ext_aud.title = "Director Commentary".into();
    ext_aud.delay_ms = 50;

    let mut ext_srt = media_core::ExternalTrack::from_path(ext_sub);
    ext_srt.language = "spa".into();
    ext_srt.title = "Spanish Forced".into();
    ext_srt.is_forced = true;

    let out_mkv = dir.join("muxed_out.mkv");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: out_mkv.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            external_tracks: vec![ext_aud, ext_srt],
            stream_overrides,
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();

    let out_info = probe_with_ffprobe(&tools, &out_mkv).await.unwrap();
    assert_eq!(
        out_info.tracks.len(),
        4,
        "expected 1 video + 2 audio + 1 subtitle stream, got: {:?}",
        out_info.tracks
    );
    assert_eq!(out_info.tracks[1].language.as_deref(), Some("eng"));
    assert_eq!(out_info.tracks[1].title.as_deref(), Some("Original Stereo"));
    assert_eq!(out_info.tracks[2].kind, media_core::TrackKind::Audio);
    assert_eq!(out_info.tracks[2].language.as_deref(), Some("jpn"));
    assert_eq!(
        out_info.tracks[2].title.as_deref(),
        Some("Director Commentary")
    );
    assert_eq!(out_info.tracks[3].kind, media_core::TrackKind::Subtitle);
    assert_eq!(out_info.tracks[3].language.as_deref(), Some("spa"));

    // Verify Demux All Tracks extracts all 4 streams cleanly into individual files!
    let demux_dir = dir.join("demuxed");
    let (_dc, mut dcrx) = watch::channel(false);
    let demuxed = media_engine::demux_all_tracks(&tools, &out_info, &demux_dir, &mut dcrx)
        .await
        .unwrap();
    assert_eq!(demuxed.len(), 4);
    for p in &demuxed {
        assert!(p.exists(), "missing demuxed track {}", p.display());
        assert!(std::fs::metadata(p).unwrap().len() > 0);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_custom_transcode_scale_hdr_to_sdr_fades_and_voice_denoise() {
    let tools = ToolPaths::discover(None).expect("ffmpeg + ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_custom_transcode_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("src_1080.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=25:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cut = CutList::new(info.duration);
    let eff = cut.effective_cut_ranges(&info.keyframes, SnapMode::Exact);

    // 1. Custom transcode with H.264 CRF 24 + 480p max height + HDR->SDR tone-map + 300ms fades + voice denoise!
    let custom_out = dir.join("custom_hdr_fade.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: custom_out.clone(),
            segments: eff.clone(),
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            export_preset: media_core::ExportPreset::CustomTranscode,
            transcode: media_core::TranscodeOptions {
                codec: media_core::VideoCodecChoice::H264,
                crf: 24,
                target_bitrate_mbps: 0,
                resolution: media_core::ResolutionScale::P480,
                hdr_to_sdr: true,
                fade_in_ms: 300,
                fade_out_ms: 300,
            },
            audio_options: media_core::AudioProcessingOptions {
                voice_denoise: true,
                ..Default::default()
            },
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();

    let out_info = probe_with_ffprobe(&tools, &custom_out).await.unwrap();
    assert!(out_info.primary_video_track().is_some());
    assert!(out_info.primary_audio_track().is_some());
    assert!((out_info.duration.as_secs_f64() - 3.0).abs() < 0.45);

    // 2. ProRes 422 editing intermediate into `.mov` container.
    let prores_out = dir.join("intermediate.mov");
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_c2, crx2) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: prores_out.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            export_preset: media_core::ExportPreset::CustomTranscode,
            transcode: media_core::TranscodeOptions {
                codec: media_core::VideoCodecChoice::ProRes422,
                ..Default::default()
            },
            ..ExportRequest::default()
        },
        tx2,
        crx2,
    )
    .await
    .unwrap();
    let prores_info = probe_with_ffprobe(&tools, &prores_out).await.unwrap();
    assert_eq!(
        prores_info
            .primary_video_track()
            .map(|t| t.codec_name.as_str()),
        Some("prores")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_custom_caption_style_burn_in_and_png_watermark_overlay() {
    let tools = ToolPaths::discover(None).expect("ffmpeg + ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_custom_cap_wm_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let input = dir.join("clip.mp4");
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
            "sine=frequency=440:duration=2",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    // Generate a tiny real PNG logo image via FFmpeg.
    let logo_png = dir.join("logo.png");
    let st_logo = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=cyan:s=64x32:d=0.1",
            "-frames:v",
            "1",
            logo_png.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st_logo.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cut = CutList::new(info.duration);
    let eff = cut.effective_cut_ranges(&info.keyframes, SnapMode::Exact);

    let mut subs = media_core::SubtitleTrack::new(media_core::SubtitleFormat::Srt);
    subs.add_cue(
        TimestampUs::from_millis(100),
        TimestampUs::from_millis(1_800),
        "Custom Styled Caption",
    )
    .unwrap();

    let out_mp4 = dir.join("branded_captioned.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: out_mp4.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: Some(subs),
            subtitle_export: media_engine::SubtitleExportMode::BurnIn,
            caption_style: media_core::CaptionStylePreset::Custom,
            custom_caption_style: Some(media_core::CustomCaptionStyle {
                font_name: "Arial".into(),
                font_size: 64,
                primary_rgb: [36, 218, 198],
                outline_rgb: [10, 10, 10],
                outline_width: 3,
                bold: true,
                background_box: true,
                position: media_core::CaptionPosition::Top,
                margin_v: 60,
            }),
            watermark: Some(media_core::WatermarkConfig {
                image_path: logo_png,
                corner: media_core::WatermarkCorner::BottomRight,
                scale_pct: 18,
                opacity: 0.8,
                margin_px: 14,
            }),
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();

    let out_info = probe_with_ffprobe(&tools, &out_mp4).await.unwrap();
    assert!(out_info.primary_video_track().is_some());
    assert!(out_info.primary_audio_track().is_some());
    assert!((out_info.duration.as_secs_f64() - 2.0).abs() < 0.4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_audio_only_sidecar_subtitles_survive_and_soft_mux_preserves_existing_sub_metadata() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_sidecar_and_multisub_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Build an MKV with video, audio, and an existing English subtitle stream #0.
    let sub0_srt = dir.join("orig_en.srt");
    std::fs::write(
        &sub0_srt,
        "1\n00:00:00,200 --> 00:00:01,800\nOriginal English\n\n",
    )
    .unwrap();
    let input = dir.join("with_sub0.mkv");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=2:size=320x180:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2:sample_rate=48000",
            "-i",
            sub0_srt.to_str().unwrap(),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-map",
            "2:0",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-c:s",
            "srt",
            "-metadata:s:s:0",
            "language=eng",
            "-metadata:s:s:0",
            "title=Original Track",
            input.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    let info = probe_media(&tools, &input).await.unwrap();
    let cuts = CutList::new(info.duration);
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    let mut extra_sub = media_core::SubtitleTrack::new(media_core::SubtitleFormat::Srt);
    extra_sub.language = Some("jpn".into());
    extra_sub.title = Some("Japanese Added".into());
    extra_sub
        .add_cue(
            TimestampUs::from_millis(100),
            TimestampUs::from_millis(1_500),
            "Konnichiwa",
        )
        .unwrap();

    // 1. AudioOnly (.wav) + Sidecar (.srt): sidecar must land next to `out.wav` and NOT be deleted!
    let out_wav = dir.join("audio_out.wav");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, crx) = watch::channel(false);
    let outs = run_lossless_export(
        &tools,
        ExportRequest {
            input: input.clone(),
            output: out_wav.clone(),
            segments: eff.clone(),
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: Some(extra_sub.clone()),
            subtitle_export: SubtitleExportMode::Sidecar(media_core::SubtitleFormat::Srt),
            export_preset: media_core::ExportPreset::AudioOnly(media_core::AudioExportFormat::Wav),
            ..ExportRequest::default()
        },
        tx,
        crx,
    )
    .await
    .unwrap();
    let expected_sidecar = out_wav.with_extension("srt");
    assert!(out_wav.is_file(), "WAV audio output must exist");
    assert!(
        expected_sidecar.is_file(),
        "sidecar subtitle beside AudioOnly output must NOT be deleted with stage dir (got {outs:?})"
    );
    assert!(outs.contains(&expected_sidecar));

    // 2. SoftMux onto MKV that ALREADY has subtitle #0: must preserve #0 metadata and tag #1 as jpn!
    let out_mkv = dir.join("two_subs.mkv");
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_c2, crx2) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input,
            output: out_mkv.clone(),
            segments: eff,
            smart_cut_hints: SmartCutCodecHints::from_media_info(&info),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: Some(extra_sub),
            subtitle_export: SubtitleExportMode::SoftMux,
            ..ExportRequest::default()
        },
        tx2,
        crx2,
    )
    .await
    .unwrap();

    let out_info = probe_with_ffprobe(&tools, &out_mkv).await.unwrap();
    let subs: Vec<_> = out_info
        .tracks
        .iter()
        .filter(|t| t.kind == media_core::TrackKind::Subtitle)
        .collect();
    assert_eq!(
        subs.len(),
        2,
        "expected 2 subtitle tracks (orig + soft-muxed)"
    );
    assert_eq!(subs[0].language.as_deref(), Some("eng"));
    assert_eq!(subs[0].title.as_deref(), Some("Original Track"));
    assert_eq!(subs[1].language.as_deref(), Some("jpn"));
    assert_eq!(subs[1].title.as_deref(), Some("Japanese Added"));

    let _ = std::fs::remove_dir_all(&dir);
}
