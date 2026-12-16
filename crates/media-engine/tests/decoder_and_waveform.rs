use media_core::{TimeRange, TimestampUs};
use media_engine::{
    MasterClock, ToolPaths, VideoDecoderHandle, probe_media, spawn_waveform_extraction,
};
use std::process::Command;
use std::time::Duration;
use tokio::sync::watch;

#[tokio::test]
async fn test_scrub_coalescing_no_process_storm_and_yuv420_planes() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be available");
    let dir = std::env::temp_dir().join("snipmux_test_decoder");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let clip = dir.join("scrub_5s.mp4");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=5:size=320x180:rate=30",
            "-c:v",
            "libx264",
            "-g",
            "30",
            clip.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &clip).await.unwrap();
    let clock = MasterClock::new();
    let decoder = VideoDecoderHandle::spawn(tools, &info, clock);
    let mut rx = decoder.frame_receiver();

    // Fire 50 rapid scrub timestamps in quick succession (simulating 60Hz dragging).
    let mut final_target = TimestampUs::ZERO;
    for i in 1..=50 {
        final_target = TimestampUs::from_millis(i * 80); // ends at 4.000s
        decoder.request_scrub_frame(final_target);
        if i % 10 == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    // Wait for the final target frame to settle.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let frame = loop {
        if let Some(f) = rx.borrow().clone()
            && f.pts == final_target
        {
            break f;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for final coalesced scrub frame (got {:?})",
            rx.borrow().as_ref().map(|f| f.pts)
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
    };

    let stats = decoder.stats();
    assert!(
        stats.peak_active_workers <= 1,
        "coalescing must guarantee at most 1 active ffmpeg worker, observed {}",
        stats.peak_active_workers
    );

    // Verify exact even-aligned YUV420p plane sizes.
    assert_eq!(frame.width % 2, 0);
    assert_eq!(frame.height % 2, 0);
    assert_eq!(frame.y.len(), (frame.width * frame.height) as usize);
    assert_eq!(
        frame.u.len(),
        ((frame.width / 2) * (frame.height / 2)) as usize
    );
    assert_eq!(
        frame.v.len(),
        ((frame.width / 2) * (frame.height / 2)) as usize
    );

    drop(decoder);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_progressive_waveform_extraction_silence_then_tone() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be available");
    let dir = std::env::temp_dir().join("snipmux_test_waveform_job");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1.5s silence followed by 1.5s 440Hz sine tone (3.0s total).
    let clip = dir.join("silence_then_tone.mp4");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=3:size=160x90:rate=15",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=if(gte(t\\,1.5)\\,0.8*sin(2*PI*440*t)\\,0):d=3:s=48000",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            clip.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &clip).await.unwrap();
    let audio_idx = info.primary_audio_track().unwrap().index;
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let mut rx = spawn_waveform_extraction(tools, clip, audio_idx, info.duration, cancel_rx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let pyramid = loop {
        let p = rx.borrow().clone();
        if p.is_finished() {
            break p;
        }
        assert!(tokio::time::Instant::now() < deadline, "waveform timed out");
        let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
    };

    let silent_half = pyramid.query_peaks(
        TimeRange::new(
            TimestampUs::from_millis(200),
            TimestampUs::from_millis(1_200),
        )
        .unwrap(),
        10,
    );
    let tone_half = pyramid.query_peaks(
        TimeRange::new(
            TimestampUs::from_millis(1_800),
            TimestampUs::from_millis(2_800),
        )
        .unwrap(),
        10,
    );

    let max_silent = silent_half
        .iter()
        .map(|b| b.peak_abs_f32())
        .fold(0.0f32, f32::max);
    let max_tone = tone_half
        .iter()
        .map(|b| b.peak_abs_f32())
        .fold(0.0f32, f32::max);

    assert!(
        max_silent < 0.05,
        "first half should be near silent, got {max_silent}"
    );
    assert!(
        max_tone > 0.5,
        "second half should contain loud 440Hz tone, got {max_tone}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_synchronized_playback_start_delivers_frame_zero_immediately() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be available");
    let dir = std::env::temp_dir().join("snipmux_test_sync_playback");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 4s clip with a single 4s GOP so starting at 1.8s requires mid-GOP decode.
    let clip = dir.join("sync_start_4s.mp4");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=4:size=320x180:rate=30",
            "-c:v",
            "libx264",
            "-g",
            "120",
            clip.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &clip).await.unwrap();
    let clock = MasterClock::new();
    let decoder = VideoDecoderHandle::spawn(tools, &info, clock.clone());
    let mut rx = decoder.frame_receiver();

    let start_pts = TimestampUs::from_millis(1_800);
    let epoch = clock.arm_playback(start_pts, true, true);
    assert!(!clock.is_playing());
    assert_eq!(clock.current_pts(), start_pts);

    decoder.start_playback_epoch(start_pts, epoch);

    // Simulate audio preroll completing 60ms after playback is armed.
    let audio_clock = clock.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        audio_clock.mark_audio_ready(epoch);
    });

    // The very first delivered playback frame MUST be Frame 0 (`pts == start_pts`), never dropped!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let first_frame = loop {
        if let Some(f) = rx.borrow().clone() {
            break f;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for synchronized playback Frame 0"
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
    };

    assert_eq!(
        first_frame.pts, start_pts,
        "Frame 0 must not be dropped during playback startup"
    );
    assert!(clock.is_playing());

    // Confirm subsequent frames keep advancing cleanly after Frame 0.
    let second_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let second_frame = loop {
        if let Some(f) = rx.borrow().clone()
            && f.generation > first_frame.generation
        {
            break f;
        }
        assert!(
            tokio::time::Instant::now() < second_deadline,
            "timed out waiting for Frame 1 after synchronized start"
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
    };
    assert!(second_frame.pts > first_frame.pts);

    decoder.pause();
    drop(decoder);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_capture_frame_snapshot_png_and_jpg_native_resolution() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be available");
    let dir = std::env::temp_dir().join("snipmux_test_snapshot");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let clip = dir.join("snap_source.mp4");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=3:size=640x360:rate=30",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            clip.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &clip).await.unwrap();
    let vid_idx = info.primary_video_track().unwrap().index;

    let png_out = dir.join("frame.png");
    let saved_png = media_engine::capture_frame_snapshot(
        &tools,
        &clip,
        vid_idx,
        TimestampUs::from_millis(1_250),
        &png_out,
    )
    .await
    .unwrap();
    let png_bytes = std::fs::read(&saved_png).unwrap();
    assert!(png_bytes.len() > 24);
    assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");
    let w = u32::from_be_bytes(png_bytes[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(png_bytes[20..24].try_into().unwrap());
    assert_eq!(
        (w, h),
        (640, 360),
        "snapshot must preserve native resolution"
    );

    let jpg_out = dir.join("frame.jpg");
    let saved_jpg = media_engine::capture_frame_snapshot(
        &tools,
        &clip,
        vid_idx,
        TimestampUs::from_millis(2_100),
        &jpg_out,
    )
    .await
    .unwrap();
    let jpg_bytes = std::fs::read(&saved_jpg).unwrap();
    assert!(jpg_bytes.len() > 2);
    assert_eq!(&jpg_bytes[..2], &[0xFF, 0xD8]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_progressive_thumbnail_extraction_and_nearest_lookup() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be available");
    let dir = std::env::temp_dir().join("snipmux_test_thumbs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let clip = dir.join("thumbs_6s.mp4");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=6:size=320x180:rate=15",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            clip.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &clip).await.unwrap();
    let vid = info.primary_video_track().unwrap();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let mut rx = media_engine::spawn_thumbnail_extraction(
        tools,
        clip,
        vid.index,
        vid.width.unwrap_or(320),
        vid.height.unwrap_or(180),
        info.duration,
        cancel_rx,
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let strip = loop {
        let cur = rx.borrow().clone();
        if cur.is_finished() {
            break cur;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "thumbnail extraction timed out"
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
    };

    assert!(
        strip.len() >= 4,
        "expected >=4 thumbnails for 6s clip, got {}",
        strip.len()
    );
    for f in strip.frames() {
        assert_eq!(f.rgba.len(), (f.width * f.height * 4) as usize);
    }
    let nearest = strip.nearest(TimestampUs::from_millis(3_000)).unwrap();
    assert!((nearest.pts.0 - 3_000_000).abs() <= 2_000_000);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_detect_black_frames_and_scene_changes() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be available");
    let dir = std::env::temp_dir().join("snipmux_test_scene_black");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1.5s black -> 1.5s bright red -> 1.5s testsrc2 checkerboard (hard scene cut at ~1.5s & ~3.0s).
    let clip = dir.join("black_and_scenes.mp4");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=320x180:d=1.5:r=24",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=320x180:d=1.5:r=24",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:d=1.5:r=24",
            "-filter_complex",
            "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]",
            "-map",
            "[v]",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            clip.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let info = probe_media(&tools, &clip).await.unwrap();
    let vid_idx = info.primary_video_track().unwrap().index;

    let blacks = media_engine::detect_black_frames(&tools, &clip, vid_idx, 0.4, 0.1)
        .await
        .unwrap();
    assert!(
        !blacks.is_empty(),
        "expected black intro [0..1.5s] to be detected"
    );
    assert!(blacks[0].start <= TimestampUs::from_millis(200));
    assert!(blacks[0].end >= TimestampUs::from_millis(1_200));

    let cuts = media_engine::detect_scene_changes(&tools, &clip, vid_idx, 0.25)
        .await
        .unwrap();
    assert!(
        !cuts.is_empty(),
        "expected at least one hard scene change at 1.5s / 3.0s"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
