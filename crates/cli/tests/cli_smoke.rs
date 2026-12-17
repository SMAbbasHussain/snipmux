use media_core::{ContainerMetadata, CutList, CutMode, ProjectFile, SnapMode, TimestampUs};
use media_engine::ToolPaths;
use std::process::Command;

#[test]
fn test_snipmux_cli_probe_export_cutlist_render_and_join() {
    let tools = ToolPaths::discover(None).expect("ffmpeg required for CLI smoke test");
    let cli_bin = env!("CARGO_BIN_EXE_snipmux-cli");
    let dir = std::env::temp_dir().join(format!("snipmux_cli_smoke_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let clip_a = dir.join("clip_a.mp4");
    let clip_b = dir.join("clip_b.mp4");
    for (out, freq) in [(&clip_a, "440"), (&clip_b, "660")] {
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
                out.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(st.success());
    }

    // 1. `snipmux-cli probe <clip_a> --json`
    let probe_out = Command::new(cli_bin)
        .args(["probe", clip_a.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        probe_out.status.success(),
        "probe failed: {}",
        String::from_utf8_lossy(&probe_out.stderr)
    );
    let probe_json = String::from_utf8_lossy(&probe_out.stdout);
    assert!(probe_json.contains("\"codec_name\": \"h264\""));

    // Save a real `.snipmux.json` project file for `export-cutlist` and `render`.
    let mut cuts = CutList::new(TimestampUs::from_millis(2_000));
    cuts.split_at(TimestampUs::from_millis(1_000)).unwrap();
    let project = ProjectFile {
        version: 2,
        media_path: clip_a.clone(),
        cut_mode: CutMode::KeyframeSnap(SnapMode::PreviousKeyframe),
        snap_mode: SnapMode::PreviousKeyframe,
        selected_streams: vec![0, 1],
        export_container: Some("mp4".into()),
        cut_list: cuts,
        subtitles: None,
        metadata: ContainerMetadata::default(),
        chapters: Vec::new(),
        external_tracks: Vec::new(),
        stream_overrides: std::collections::BTreeMap::new(),
    };
    let proj_path = dir.join("demo.snipmux.json");
    std::fs::write(&proj_path, project.to_json_pretty().unwrap()).unwrap();

    // 2. `snipmux-cli export-cutlist <proj> --format edl`
    let edl_out = Command::new(cli_bin)
        .args([
            "export-cutlist",
            proj_path.to_str().unwrap(),
            "--format",
            "edl",
        ])
        .output()
        .unwrap();
    assert!(
        edl_out.status.success(),
        "export-cutlist failed: {}",
        String::from_utf8_lossy(&edl_out.stderr)
    );
    let edl_str = String::from_utf8_lossy(&edl_out.stdout);
    assert!(edl_str.contains("TITLE: clip_a"));
    assert!(edl_str.contains("001  AX"));

    // 3. `snipmux-cli render <proj> -o rendered.gif --preset gif`
    let rendered_gif = dir.join("rendered.gif");
    let render_out = Command::new(cli_bin)
        .args([
            "render",
            proj_path.to_str().unwrap(),
            "-o",
            rendered_gif.to_str().unwrap(),
            "--preset",
            "gif",
        ])
        .output()
        .unwrap();
    assert!(
        render_out.status.success(),
        "render failed: {}",
        String::from_utf8_lossy(&render_out.stderr)
    );
    assert!(std::fs::read(&rendered_gif).unwrap().starts_with(b"GIF89a"));

    // 4. `snipmux-cli join <clip_a> <clip_b> -o joined.mp4`
    let joined_mp4 = dir.join("joined.mp4");
    let join_out = Command::new(cli_bin)
        .args([
            "join",
            clip_a.to_str().unwrap(),
            clip_b.to_str().unwrap(),
            "-o",
            joined_mp4.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        join_out.status.success(),
        "join failed: {}",
        String::from_utf8_lossy(&join_out.stderr)
    );
    assert!(std::fs::metadata(&joined_mp4).unwrap().len() > 2_000);

    // 5. `snipmux-cli batch <clip_a> <clip_b> -o batch_out --preset wav`
    let batch_dir = dir.join("batch_out");
    let batch_out = Command::new(cli_bin)
        .args([
            "batch",
            clip_a.to_str().unwrap(),
            clip_b.to_str().unwrap(),
            "-o",
            batch_dir.to_str().unwrap(),
            "--preset",
            "wav",
        ])
        .output()
        .unwrap();
    assert!(
        batch_out.status.success(),
        "batch failed: {}",
        String::from_utf8_lossy(&batch_out.stderr)
    );
    assert!(batch_dir.join("clip_a.wav").is_file());
    assert!(batch_dir.join("clip_b.wav").is_file());

    // 6. Conflicting `--trim-black` + `--preset` must fail clearly rather than silently dropping flags.
    let conflict_out = Command::new(cli_bin)
        .args([
            "batch",
            clip_a.to_str().unwrap(),
            "-o",
            batch_dir.to_str().unwrap(),
            "--trim-black",
            "--preset",
            "wav",
        ])
        .output()
        .unwrap();
    assert!(!conflict_out.status.success());
    assert!(
        String::from_utf8_lossy(&conflict_out.stderr).contains("cannot be combined"),
        "expected conflict error message"
    );

    // 7. `--` end-of-flags separator works with `probe`.
    let dash_probe = Command::new(cli_bin)
        .args(["probe", "--json", "--", clip_a.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(dash_probe.status.success());

    let _ = std::fs::remove_dir_all(&dir);
}
