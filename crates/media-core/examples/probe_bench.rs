use media_core::probe_fast;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (mp4_path, mkv_path, cleanup_dir) = if args.len() >= 3 {
        (PathBuf::from(&args[1]), PathBuf::from(&args[2]), None)
    } else {
        let dir = std::env::temp_dir().join("snipmux_probe_bench");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp bench dir");
        let mp4 = dir.join("bench_60s_1080p.mp4");
        let mkv = dir.join("bench_60s_1080p.mkv");

        println!("Generating 60s 1080p H.264+AAC benchmark clips via ffmpeg...");
        let st_mp4 = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=60:size=1920x1080:rate=30",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=60:sample_rate=48000",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "60",
                "-c:a",
                "aac",
                mp4.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be on PATH");
        assert!(st_mp4.success(), "ffmpeg failed generating mp4");

        let st_mkv = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-i",
                mp4.to_str().unwrap(),
                "-c",
                "copy",
                mkv.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be on PATH");
        assert!(st_mkv.success(), "ffmpeg failed remuxing mkv");
        (mp4, mkv, Some(dir))
    };

    for (label, path) in [
        ("MP4 (60s 1080p)", &mp4_path),
        ("MKV (60s 1080p)", &mkv_path),
    ] {
        let size_mb = std::fs::metadata(path)
            .map(|m| m.len() as f64 / (1024.0 * 1024.0))
            .unwrap_or(0.0);

        let t0 = Instant::now();
        let fast = probe_fast(path)
            .expect("probe_fast error")
            .expect("expected fast index");
        let fast_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let meta = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(path)
            .output()
            .expect("ffprobe must be on PATH");
        assert!(meta.status.success());
        let pkts = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "packet=pts_time,flags",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()
            .expect("ffprobe packets failed");
        assert!(pkts.status.success());
        let ffprobe_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let speedup = ffprobe_ms / fast_ms.max(0.001);
        println!(
            "{label} ({size_mb:.1} MB, {} keyframes): pure-Rust = {fast_ms:.2} ms | ffprobe = {ffprobe_ms:.1} ms | speedup = {speedup:.1}x",
            fast.keyframes.len()
        );
    }

    if let Some(dir) = cleanup_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}
