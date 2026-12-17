use media_core::container::mkv::parse_mkv;
use media_core::container::mp4::parse_mp4;
use media_core::container::probe_fast;
use media_core::{ColorSpace, ProbeSource, TimestampUs, TrackKind};
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_box_largesize(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (16 + payload.len()) as u64;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn test_mp4_moov_at_eof_and_64bit_largesize() {
    // Build minimal valid MP4 with:
    // 1. ftyp
    // 2. 64-bit largesize mdat (size == 1)
    // 3. moov at EOF containing mvhd + video trak (stts: 120 frames @ 1000/30000s, stss: frames 1, 61)
    let ftyp = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00isommp41");
    let mdat = mp4_box_largesize(b"mdat", &[0xAAu8; 64]);

    // mvhd v0: 4(ver+flags) + 4(ctime) + 4(mtime) + 4(timescale=1000) + 4(duration=4000) + rest
    let mut mvhd_payload = vec![0u8; 100];
    mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd_payload[16..20].copy_from_slice(&4000u32.to_be_bytes());
    let mvhd = mp4_box(b"mvhd", &mvhd_payload);

    // tkhd v0: width=1920<<16 at offset 76, height=1080<<16 at offset 80
    let mut tkhd_payload = vec![0u8; 84];
    tkhd_payload[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
    tkhd_payload[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
    let tkhd = mp4_box(b"tkhd", &tkhd_payload);

    // mdhd v0: timescale=30000 at 12..16, duration=120000 at 16..20, lang='eng' at 20..22
    let mut mdhd_payload = vec![0u8; 24];
    mdhd_payload[12..16].copy_from_slice(&30_000u32.to_be_bytes());
    mdhd_payload[16..20].copy_from_slice(&120_000u32.to_be_bytes());
    let eng: u16 =
        (((b'e' - 0x60) as u16) << 10) | (((b'n' - 0x60) as u16) << 5) | ((b'g' - 0x60) as u16);
    mdhd_payload[20..22].copy_from_slice(&eng.to_be_bytes());
    let mdhd = mp4_box(b"mdhd", &mdhd_payload);

    // hdlr: handler_type='vide' at offset 8..12
    let mut hdlr_payload = vec![0u8; 25];
    hdlr_payload[8..12].copy_from_slice(b"vide");
    let hdlr = mp4_box(b"hdlr", &hdlr_payload);

    // stsd: 4(ver+flags) + 4(entry_count=1) + VisualSampleEntry('avc1')
    let mut avc1_payload = vec![0u8; 78];
    avc1_payload[24..26].copy_from_slice(&1920u16.to_be_bytes());
    avc1_payload[26..28].copy_from_slice(&1080u16.to_be_bytes());
    let avc1 = mp4_box(b"avc1", &avc1_payload);
    let mut stsd_payload = vec![0u8; 8];
    stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&avc1);
    let stsd = mp4_box(b"stsd", &stsd_payload);

    // stts: 1 entry -> 120 samples * 1000 ticks (30 fps, 4.0s)
    let mut stts_payload = vec![0u8; 16];
    stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stts_payload[8..12].copy_from_slice(&120u32.to_be_bytes());
    stts_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let stts = mp4_box(b"stts", &stts_payload);

    // stss: keyframes at sample 1 (0.0s) and sample 61 (2.0s)
    let mut stss_payload = vec![0u8; 16];
    stss_payload[4..8].copy_from_slice(&2u32.to_be_bytes());
    stss_payload[8..12].copy_from_slice(&1u32.to_be_bytes());
    stss_payload[12..16].copy_from_slice(&61u32.to_be_bytes());
    let stss = mp4_box(b"stss", &stss_payload);

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&stsd);
    stbl_payload.extend_from_slice(&stts);
    stbl_payload.extend_from_slice(&stss);
    let stbl = mp4_box(b"stbl", &stbl_payload);
    let minf = mp4_box(b"minf", &stbl);

    let mut mdia_payload = Vec::new();
    mdia_payload.extend_from_slice(&mdhd);
    mdia_payload.extend_from_slice(&hdlr);
    mdia_payload.extend_from_slice(&minf);
    let mdia = mp4_box(b"mdia", &mdia_payload);

    let mut trak_payload = Vec::new();
    trak_payload.extend_from_slice(&tkhd);
    trak_payload.extend_from_slice(&mdia);
    let trak = mp4_box(b"trak", &trak_payload);

    let mut moov_payload = Vec::new();
    moov_payload.extend_from_slice(&mvhd);
    moov_payload.extend_from_slice(&trak);
    let moov = mp4_box(b"moov", &moov_payload);

    let mut bytes = Vec::new();
    bytes.extend_from_slice(&ftyp);
    bytes.extend_from_slice(&mdat);
    bytes.extend_from_slice(&moov);

    let len = bytes.len() as u64;
    let mut cursor = Cursor::new(bytes);
    let info = parse_mp4(&mut cursor, Path::new("synthetic.mp4"), len)
        .unwrap()
        .expect("synthetic MP4 should parse");

    assert_eq!(info.probe_source, ProbeSource::PureRustMp4);
    assert_eq!(info.duration, TimestampUs::from_micros(4_000_000));
    assert_eq!(info.tracks.len(), 1);
    assert_eq!(info.tracks[0].kind, TrackKind::Video);
    assert_eq!(info.tracks[0].codec_name, "h264");
    assert_eq!(info.tracks[0].width, Some(1920));
    assert_eq!(info.tracks[0].height, Some(1080));
    assert_eq!(info.tracks[0].language.as_deref(), Some("eng"));
    assert_eq!(
        info.keyframes.as_slice(),
        &[TimestampUs::ZERO, TimestampUs::from_micros(2_000_000)]
    );
}

#[test]
fn test_mp4_real_ffmpeg_clip_matches_ffprobe() {
    let dir = std::env::temp_dir().join("snipmux_test_mp4");
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("sample_4s.mp4");

    let status = Command::new("ffmpeg")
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
            "sine=frequency=440:duration=4:sample_rate=48000",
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
            "-b:a",
            "128k",
            clip.to_str().unwrap(),
        ])
        .status()
        .expect("ffmpeg must be available for integration test");
    assert!(status.success());

    let info = probe_fast(&clip)
        .unwrap()
        .expect("real MP4 should parse via pure-Rust parser");
    assert_eq!(info.probe_source, ProbeSource::PureRustMp4);
    assert!((info.duration.as_secs_f64() - 4.0).abs() < 0.15);
    assert!(info.primary_video_track().is_some());
    assert!(info.primary_audio_track().is_some());
    assert_eq!(info.primary_video_track().unwrap().codec_name, "h264");
    assert_eq!(info.primary_video_track().unwrap().width, Some(320));
    assert_eq!(info.primary_video_track().unwrap().height, Some(180));
    // 4 seconds at 30fps with -g 30 -> 4 keyframes at 0s, 1s, 2s, 3s.
    assert_eq!(info.keyframes.len(), 4);
    assert_eq!(info.keyframes.as_slice()[0], TimestampUs::ZERO);
    assert!((info.keyframes.as_slice()[1].as_secs_f64() - 1.0).abs() < 0.05);
    assert!((info.keyframes.as_slice()[2].as_secs_f64() - 2.0).abs() < 0.05);
    assert!((info.keyframes.as_slice()[3].as_secs_f64() - 3.0).abs() < 0.05);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mkv_cues_extraction_and_missing_cues_fallback() {
    let dir = std::env::temp_dir().join("snipmux_test_mkv");
    std::fs::create_dir_all(&dir).unwrap();
    let with_cues = dir.join("with_cues.mkv");
    let no_cues = dir.join("no_cues.mkv");

    // Standard FFmpeg MKV includes SeekHead + Cues at EOF.
    let status = Command::new("ffmpeg")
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
            "sine=frequency=440:duration=4:sample_rate=48000",
            "-c:v",
            "libx264",
            "-g",
            "60",
            "-keyint_min",
            "60",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            with_cues.to_str().unwrap(),
        ])
        .status()
        .expect("ffmpeg must be available");
    assert!(status.success());

    let info = probe_fast(&with_cues)
        .unwrap()
        .expect("MKV with Cues should parse via pure-Rust parser");
    assert_eq!(info.probe_source, ProbeSource::PureRustMkv);
    assert!((info.duration.as_secs_f64() - 4.0).abs() < 0.15);
    assert_eq!(info.primary_video_track().unwrap().codec_name, "h264");
    assert_eq!(info.primary_video_track().unwrap().width, Some(320));
    assert_eq!(info.primary_video_track().unwrap().height, Some(180));
    assert!(info.keyframes.len() >= 2);
    assert_eq!(info.keyframes.as_slice()[0], TimestampUs::ZERO);

    // Live-streamed MKV (`-live 1`) omits Cues -> must return Ok(None) to trigger ffprobe fallback.
    let status_live = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=160x90:rate=30",
            "-c:v",
            "libx264",
            "-live",
            "1",
            no_cues.to_str().unwrap(),
        ])
        .status()
        .expect("ffmpeg must be available");
    assert!(status_live.success());

    let fallback = probe_fast(&no_cues).unwrap();
    assert!(
        fallback.is_none(),
        "MKV missing Cues must return Ok(None) for ffprobe fallback"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mp4_and_mkv_chapter_extraction() {
    let dir = std::env::temp_dir().join("snipmux_test_chapters");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let meta_file = dir.join("chapters.txt");
    std::fs::write(
        &meta_file,
        ";FFMETADATA1\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=Opening\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=4000\ntitle=Climax\n",
    )
    .unwrap();

    let mp4 = dir.join("with_chapters.mp4");
    let mkv = dir.join("with_chapters.mkv");

    let st_mp4 = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=4:size=160x90:rate=30",
            "-i",
            meta_file.to_str().unwrap(),
            "-map_metadata",
            "1",
            "-c:v",
            "libx264",
            "-g",
            "30",
            mp4.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st_mp4.success());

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
        .unwrap();
    assert!(st_mkv.success());

    let mp4_info = probe_fast(&mp4).unwrap().expect("mp4 with chapters");
    assert_eq!(mp4_info.chapters.len(), 2);
    assert_eq!(mp4_info.chapters[0].title, "Opening");
    assert_eq!(mp4_info.chapters[1].title, "Climax");
    assert!((mp4_info.chapters[1].start.as_secs_f64() - 2.0).abs() < 0.05);

    let mkv_info = probe_fast(&mkv).unwrap().expect("mkv with chapters");
    assert_eq!(mkv_info.chapters.len(), 2);
    assert_eq!(mkv_info.chapters[0].title, "Opening");
    assert_eq!(mkv_info.chapters[1].title, "Climax");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mp4_edit_list_skips_pre_edit_keyframe_and_nonzero_first_sync() {
    let ftyp = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00isommp41");

    // mvhd v0: timescale=1000, duration=4000
    let mut mvhd_payload = vec![0u8; 100];
    mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd_payload[16..20].copy_from_slice(&4000u32.to_be_bytes());
    let mvhd = mp4_box(b"mvhd", &mvhd_payload);

    let mut tkhd_payload = vec![0u8; 84];
    tkhd_payload[76..80].copy_from_slice(&(1280u32 << 16).to_be_bytes());
    tkhd_payload[80..84].copy_from_slice(&(720u32 << 16).to_be_bytes());
    let tkhd = mp4_box(b"tkhd", &tkhd_payload);

    // elst v0: 1 entry -> segment_duration=3000, media_time=30000 (1.0s at track timescale 30000)
    let mut elst_payload = vec![0u8; 20];
    elst_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    elst_payload[8..12].copy_from_slice(&3000u32.to_be_bytes());
    elst_payload[12..16].copy_from_slice(&30_000i32.to_be_bytes());
    let edts = mp4_box(b"edts", &mp4_box(b"elst", &elst_payload));

    let mut mdhd_payload = vec![0u8; 24];
    mdhd_payload[12..16].copy_from_slice(&30_000u32.to_be_bytes());
    mdhd_payload[16..20].copy_from_slice(&120_000u32.to_be_bytes());
    let mdhd = mp4_box(b"mdhd", &mdhd_payload);

    let mut hdlr_payload = vec![0u8; 25];
    hdlr_payload[8..12].copy_from_slice(b"vide");
    let hdlr = mp4_box(b"hdlr", &hdlr_payload);

    let mut avc1_payload = vec![0u8; 78];
    avc1_payload[24..26].copy_from_slice(&1280u16.to_be_bytes());
    avc1_payload[26..28].copy_from_slice(&720u16.to_be_bytes());
    let avc1 = mp4_box(b"avc1", &avc1_payload);
    let mut stsd_payload = vec![0u8; 8];
    stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&avc1);
    let stsd = mp4_box(b"stsd", &stsd_payload);

    // stts: 120 samples * 1000 ticks (4.0s @ 30fps)
    let mut stts_payload = vec![0u8; 16];
    stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stts_payload[8..12].copy_from_slice(&120u32.to_be_bytes());
    stts_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let stts = mp4_box(b"stts", &stts_payload);

    // stss: sample 1 (raw_pts=0s < edit_media_time=1s -> must be skipped!) and sample 61 (raw_pts=2s -> shifted=1s)
    let mut stss_payload = vec![0u8; 16];
    stss_payload[4..8].copy_from_slice(&2u32.to_be_bytes());
    stss_payload[8..12].copy_from_slice(&1u32.to_be_bytes());
    stss_payload[12..16].copy_from_slice(&61u32.to_be_bytes());
    let stss = mp4_box(b"stss", &stss_payload);

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&stsd);
    stbl_payload.extend_from_slice(&stts);
    stbl_payload.extend_from_slice(&stss);
    let stbl = mp4_box(b"stbl", &stbl_payload);
    let minf = mp4_box(b"minf", &stbl);

    let mut mdia_payload = Vec::new();
    mdia_payload.extend_from_slice(&mdhd);
    mdia_payload.extend_from_slice(&hdlr);
    mdia_payload.extend_from_slice(&minf);
    let mdia = mp4_box(b"mdia", &mdia_payload);

    let mut trak_payload = Vec::new();
    trak_payload.extend_from_slice(&tkhd);
    trak_payload.extend_from_slice(&edts);
    trak_payload.extend_from_slice(&mdia);
    let trak = mp4_box(b"trak", &trak_payload);

    let mut moov_payload = Vec::new();
    moov_payload.extend_from_slice(&mvhd);
    moov_payload.extend_from_slice(&trak);
    let moov = mp4_box(b"moov", &moov_payload);

    let mut bytes = Vec::new();
    bytes.extend_from_slice(&ftyp);
    bytes.extend_from_slice(&moov);

    let len = bytes.len() as u64;
    let info = parse_mp4(&mut Cursor::new(bytes), Path::new("edited.mp4"), len)
        .unwrap()
        .expect("edited MP4 should parse");
    // Pre-edit keyframe at raw_pts=0s must NOT become a phantom t=0 keyframe!
    assert_eq!(
        info.keyframes.as_slice(),
        &[TimestampUs::from_millis(1_000)]
    );

    // Without edit list, if first sync sample is sample 31 (1.0s), it must stay at 1.0s (not shifted to 0.0s).
    let mut stss2_payload = vec![0u8; 16];
    stss2_payload[4..8].copy_from_slice(&2u32.to_be_bytes());
    stss2_payload[8..12].copy_from_slice(&31u32.to_be_bytes());
    stss2_payload[12..16].copy_from_slice(&61u32.to_be_bytes());
    let mut stbl2 = Vec::new();
    stbl2.extend_from_slice(&stsd);
    stbl2.extend_from_slice(&stts);
    stbl2.extend_from_slice(&mp4_box(b"stss", &stss2_payload));
    let mut mdia2 = Vec::new();
    mdia2.extend_from_slice(&mdhd);
    mdia2.extend_from_slice(&hdlr);
    mdia2.extend_from_slice(&mp4_box(b"minf", &mp4_box(b"stbl", &stbl2)));
    let mut trak2 = Vec::new();
    trak2.extend_from_slice(&tkhd);
    trak2.extend_from_slice(&mp4_box(b"mdia", &mdia2));
    let mut moov2 = Vec::new();
    moov2.extend_from_slice(&mvhd);
    moov2.extend_from_slice(&mp4_box(b"trak", &trak2));
    let mut bytes2 = Vec::new();
    bytes2.extend_from_slice(&ftyp);
    bytes2.extend_from_slice(&mp4_box(b"moov", &moov2));
    let len2 = bytes2.len() as u64;
    let info2 = parse_mp4(&mut Cursor::new(bytes2), Path::new("open_gop.mp4"), len2)
        .unwrap()
        .expect("open-GOP MP4 should parse");
    assert_eq!(
        info2.keyframes.as_slice(),
        &[
            TimestampUs::from_millis(1_000),
            TimestampUs::from_millis(2_000)
        ]
    );
}

fn ebml_vint_size(len: usize) -> Vec<u8> {
    if len < 0x7F {
        vec![0x80 | (len as u8)]
    } else {
        vec![0x40 | ((len >> 8) as u8), (len & 0xFF) as u8]
    }
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 2 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_vint_size(payload.len()));
    out.extend_from_slice(payload);
    out
}

#[test]
fn test_mkv_missing_duration_falls_back_and_parses_colour_matrix() {
    let ebml = ebml_elem(
        &[0x1A, 0x45, 0xDF, 0xA3],
        &ebml_elem(&[0x42, 0x82], b"matroska"),
    );

    // Video track with Colour -> MatrixCoefficients = 9 (BT.2020)
    let colour = ebml_elem(&[0x55, 0xB0], &ebml_elem(&[0x55, 0xB1], &[9u8]));
    let mut video = Vec::new();
    video.extend_from_slice(&ebml_elem(&[0xB0], &1920u16.to_be_bytes()));
    video.extend_from_slice(&ebml_elem(&[0xBA], &1080u16.to_be_bytes()));
    video.extend_from_slice(&colour);
    let mut track_entry = Vec::new();
    track_entry.extend_from_slice(&ebml_elem(&[0xD7], &[1u8]));
    track_entry.extend_from_slice(&ebml_elem(&[0x83], &[1u8]));
    track_entry.extend_from_slice(&ebml_elem(&[0x86], b"V_MPEGH/ISO/HEVC"));
    track_entry.extend_from_slice(&ebml_elem(&[0xE0], &video));
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track_entry));

    // Cues with one keyframe at 0ms for track 1
    let cue_pos = ebml_elem(&[0xB7], &ebml_elem(&[0xF7], &[1u8]));
    let mut cue_pt = Vec::new();
    cue_pt.extend_from_slice(&ebml_elem(&[0xB3], &[0u8]));
    cue_pt.extend_from_slice(&cue_pos);
    let cues = ebml_elem(&[0x1C, 0x53, 0xBB, 0x6B], &ebml_elem(&[0xBB], &cue_pt));

    // Case 1: Missing Info.Duration -> must return Ok(None) for ffprobe fallback.
    let mut seg_no_dur_payload = Vec::new();
    seg_no_dur_payload.extend_from_slice(&ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &[]));
    seg_no_dur_payload.extend_from_slice(&tracks);
    seg_no_dur_payload.extend_from_slice(&cues);
    let mut bytes_no_dur = ebml.clone();
    bytes_no_dur.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_no_dur_payload));
    let len_no_dur = bytes_no_dur.len() as u64;
    assert!(
        parse_mkv(
            &mut Cursor::new(bytes_no_dur),
            Path::new("live.mkv"),
            len_no_dur
        )
        .unwrap()
        .is_none(),
        "MKV missing Duration must return Ok(None) instead of truncating to last keyframe"
    );

    // Case 2: Valid Duration (5000.0 ms) -> parses cleanly with BT.2020 color_space!
    let info_elem = ebml_elem(
        &[0x15, 0x49, 0xA9, 0x66],
        &ebml_elem(&[0x44, 0x89], &5000.0f32.to_be_bytes()),
    );
    let mut seg_ok_payload = Vec::new();
    seg_ok_payload.extend_from_slice(&info_elem);
    seg_ok_payload.extend_from_slice(&tracks);
    seg_ok_payload.extend_from_slice(&cues);
    let mut bytes_ok = ebml;
    bytes_ok.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_ok_payload));
    let len_ok = bytes_ok.len() as u64;
    let parsed = parse_mkv(&mut Cursor::new(bytes_ok), Path::new("hdr.mkv"), len_ok)
        .unwrap()
        .expect("MKV with Duration and Cues should parse");
    assert_eq!(parsed.duration, TimestampUs::from_millis(5_000));
    assert_eq!(
        parsed.primary_video_track().unwrap().color_space,
        Some(ColorSpace::Bt2020)
    );
}
