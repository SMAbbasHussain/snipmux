use media_core::{CutList, SnapMode, SubtitleFormat, SubtitleTrack, TimestampUs, TrackKind};
use media_engine::{
    ExportMode, ExportRequest, SmartCutCodecHints, SubtitleExportMode, ToolPaths,
    TranscribeRequest, extract_embedded_subtitle, extract_whisper_wav_16k, probe_media,
    probe_with_ffprobe, run_lossless_export, run_whisper_transcription,
};
use std::process::Command;
use tokio::sync::{mpsc, watch};

#[tokio::test]
async fn test_embedded_subtitle_extract_soft_mux_sidecar_and_burn_in() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_sub_export_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let clip_no_sub = dir.join("base.mp4");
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
            clip_no_sub.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let mut track = SubtitleTrack::new(SubtitleFormat::Srt);
    track
        .add_cue(
            TimestampUs::from_millis(200),
            TimestampUs::from_millis(1_800),
            "Intro line",
        )
        .unwrap();
    track
        .add_cue(
            TimestampUs::from_millis(2_300),
            TimestampUs::from_millis(4_500),
            "Main dialogue",
        )
        .unwrap();

    // 1. Cut [2s..5s] and Soft-Mux into MKV -> should contain remapped subtitle stream!
    let info = probe_media(&tools, &clip_no_sub).await.unwrap();
    let mut cuts = CutList::new(info.duration);
    let seg_id = cuts.segments()[0].id;
    cuts.set_in_point(seg_id, TimestampUs::from_millis(2_000))
        .unwrap();
    let eff = cuts.effective_cut_ranges(&info.keyframes, SnapMode::PreviousKeyframe);

    let mkv_out = dir.join("softmux_cut.mkv");
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: clip_no_sub.clone(),
            output: mkv_out.clone(),
            segments: eff.clone(),
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::default(),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: Some(track.clone()),
            subtitle_export: SubtitleExportMode::SoftMux,
            caption_style: Default::default(),
            export_preset: Default::default(),
            metadata: Default::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx,
        cancel_rx,
    )
    .await
    .unwrap();

    let mkv_info = probe_with_ffprobe(&tools, &mkv_out).await.unwrap();
    let sub_stream = mkv_info
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Subtitle)
        .expect("soft-muxed MKV must contain a subtitle track");

    // 2. Extract the embedded subtitle stream back out and verify timestamp remapping ([2.3s..4.5s] -> [0.3s..2.5s])!
    let extracted = extract_embedded_subtitle(&tools, &mkv_out, sub_stream.index)
        .await
        .unwrap();
    assert_eq!(extracted.len(), 1, "only cue inside [2s..5s] should remain");
    assert_eq!(extracted.cues()[0].text, "Main dialogue");
    assert!((extracted.cues()[0].start.as_secs_f64() - 0.3).abs() < 0.1);

    // 3. Sidecar export alongside MP4
    let mp4_sidecar = dir.join("with_sidecar.mp4");
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_cancel_tx2, cancel_rx2) = watch::channel(false);
    let outs = run_lossless_export(
        &tools,
        ExportRequest {
            input: clip_no_sub.clone(),
            output: mp4_sidecar.clone(),
            segments: eff.clone(),
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::default(),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: Some(track.clone()),
            subtitle_export: SubtitleExportMode::Sidecar(SubtitleFormat::Vtt),
            caption_style: Default::default(),
            export_preset: Default::default(),
            metadata: Default::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx2,
        cancel_rx2,
    )
    .await
    .unwrap();
    assert_eq!(outs.len(), 2);
    assert!(mp4_sidecar.with_extension("vtt").is_file());

    // 4. Burn-In (Hardsub) on MP4 (verifies Windows drive-colon ASS filter escaping!)
    let burned_out = dir.join("burned_hardsub.mp4");
    let (tx3, _rx3) = mpsc::unbounded_channel();
    let (_cancel_tx3, cancel_rx3) = watch::channel(false);
    run_lossless_export(
        &tools,
        ExportRequest {
            input: clip_no_sub,
            output: burned_out.clone(),
            segments: eff,
            smart_cut_plans: None,
            smart_cut_hints: SmartCutCodecHints::default(),
            selected_streams: info.default_selected_streams(),
            mode: ExportMode::Merge,
            subtitles: Some(track),
            subtitle_export: SubtitleExportMode::BurnIn,
            caption_style: Default::default(),
            export_preset: Default::default(),
            metadata: Default::default(),
            chapters: Vec::new(),
            ..ExportRequest::default()
        },
        tx3,
        cancel_rx3,
    )
    .await
    .unwrap();
    let burned_info = probe_with_ffprobe(&tools, &burned_out).await.unwrap();
    assert!((burned_info.duration.as_secs_f64() - 3.0).abs() < 0.35);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_whisper_wav_extraction_and_cli_orchestration() {
    let tools = ToolPaths::discover(None).expect("ffmpeg/ffprobe must be installed");
    let dir = std::env::temp_dir().join("snipmux_whisper_orch_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let clip = dir.join("speech_2s.mp4");
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=160x90:rate=15",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2:sample_rate=48000",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            clip.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());

    // Verify 16kHz mono PCM WAV extraction.
    let wav = dir.join("out_16k.wav");
    let (_ctx, mut crx) = watch::channel(false);
    extract_whisper_wav_16k(&tools, &clip, 1, &wav, &mut crx)
        .await
        .unwrap();
    let wav_len = std::fs::metadata(&wav).unwrap().len();
    // 2s * 16000 Hz * 2 bytes + 44 header = ~64044 bytes
    assert!(
        wav_len > 60_000 && wav_len < 70_000,
        "unexpected 16kHz WAV size: {wav_len}"
    );

    // Create a fake model file + fake whisper-cli executable script to verify full end-to-end
    // progress parsing, SRT ingestion, and temp-dir cleanup!
    let fake_model = dir.join("ggml-tiny.en.bin");
    std::fs::write(&fake_model, b"GGML_FAKE").unwrap();

    #[cfg(windows)]
    let fake_cli = {
        let p = dir.join("fake-whisper.cmd");
        std::fs::write(
            &p,
            "@echo off\r\n\
             setlocal enabledelayedexpansion\r\n\
             set OUTPREFIX=\r\n\
             :loop\r\n\
             if \"%~1\"==\"\" goto done\r\n\
             if \"%~1\"==\"-of\" (set OUTPREFIX=%~2& shift& shift& goto loop)\r\n\
             shift\r\n\
             goto loop\r\n\
             :done\r\n\
             echo whisper_print_progress_callback: progress =  50%% 1>&2\r\n\
             echo whisper_print_progress_callback: progress = 100%% 1>&2\r\n\
             (echo 1& echo 00:00:00,100 --^> 00:00:01,800& echo Hello from local Whisper& echo.) > \"%OUTPREFIX%.srt\"\r\n",
        )
        .unwrap();
        p
    };
    #[cfg(not(windows))]
    let fake_cli = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("fake-whisper.sh");
        std::fs::write(
            &p,
            "#!/bin/sh\n\
             OUTPREFIX=''\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = \"-of\" ]; then OUTPREFIX=\"$2\"; shift 2; continue; fi\n\
               shift\n\
             done\n\
             echo 'whisper_print_progress_callback: progress =  50%' >&2\n\
             echo 'whisper_print_progress_callback: progress = 100%' >&2\n\
             printf '1\\n00:00:00,100 --> 00:00:01,800\\nHello from local Whisper\\n\\n' > \"${OUTPREFIX}.srt\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    let (ptx, mut prx) = mpsc::unbounded_channel();
    let (_ctx2, crx2) = watch::channel(false);
    let track = run_whisper_transcription(
        &tools,
        TranscribeRequest {
            input: clip,
            audio_stream_idx: 1,
            model_path: fake_model,
            language: "en".into(),
            use_gpu: true,
            whisper_cli_override: Some(fake_cli),
        },
        ptx,
        crx2,
    )
    .await
    .unwrap();

    assert_eq!(track.len(), 1);
    assert_eq!(track.cues()[0].text, "Hello from local Whisper");
    assert_eq!(track.cues()[0].start, TimestampUs::from_millis(100));

    let mut saw_progress = false;
    while let Ok(p) = prx.try_recv() {
        if p.fraction >= 0.5 {
            saw_progress = true;
        }
    }
    assert!(saw_progress);

    let _ = std::fs::remove_dir_all(&dir);
}
