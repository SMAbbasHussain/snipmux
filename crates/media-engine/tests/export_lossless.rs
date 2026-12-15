use media_core::{CutList, SnapMode, TimestampUs};
use media_engine::{
    ExportMode, ExportRequest, ToolPaths, format_concat_manifest, probe_media, probe_with_ffprobe,
    run_lossless_export,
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
        selected_streams: vec![0],
        mode: ExportMode::Merge,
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
        selected_streams: info.default_selected_streams(),
        mode: ExportMode::Merge,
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
        selected_streams: info.default_selected_streams(),
        mode: ExportMode::Merge,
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
