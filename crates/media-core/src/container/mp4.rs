use crate::container::ContainerError;
use crate::probe::{
    Chapter, ColorSpace, KeyframeIndex, MediaInfo, ProbeSource, TrackInfo, TrackKind,
};
use crate::time::TimestampUs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_MOOV_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Default)]
struct ParsedTrack {
    kind: Option<TrackKind>,
    codec_name: String,
    language: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    sample_rate: Option<u32>,
    channels: Option<u16>,
    timescale: u32,
    duration_ticks: u64,
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    stss: Option<Vec<u32>>,
    edit_media_time: i64,
    edit_empty_delay_movie_ticks: i64,
    color_space: Option<ColorSpace>,
    stsd_raw: Option<Vec<u8>>,
}

pub fn parse_mp4<R: Read + Seek>(
    reader: &mut R,
    path: &Path,
    file_size_bytes: u64,
) -> Result<Option<MediaInfo>, ContainerError> {
    let mut pos: u64 = 0;
    let mut saw_ftyp = false;
    let mut format_name = "mp4".to_string();
    let mut moov_bytes: Option<Vec<u8>> = None;

    while file_size_bytes.saturating_sub(pos) >= 8 {
        reader.seek(SeekFrom::Start(pos))?;
        let mut hdr = [0u8; 8];
        if reader.read_exact(&mut hdr).is_err() {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];

        let (box_size, header_len): (u64, u64) = if size32 == 1 {
            if file_size_bytes.saturating_sub(pos) < 16 {
                break;
            }
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext)?;
            let large = u64::from_be_bytes(ext);
            if large < 16 {
                return Err(ContainerError::Malformed(
                    "invalid 64-bit MP4 box size".into(),
                ));
            }
            (large, 16)
        } else if size32 == 0 {
            (file_size_bytes.saturating_sub(pos), 8)
        } else if size32 < 8 {
            return Err(ContainerError::Malformed("invalid MP4 box size < 8".into()));
        } else {
            (size32 as u64, 8)
        };

        let box_end = pos.saturating_add(box_size).min(file_size_bytes);
        let payload_len = box_end.saturating_sub(pos.saturating_add(header_len));

        match &fourcc {
            b"ftyp" => {
                saw_ftyp = true;
                if payload_len >= 4 {
                    let mut brand = [0u8; 4];
                    if reader.read_exact(&mut brand).is_ok() && &brand == b"qt  " {
                        format_name = "mov".to_string();
                    }
                }
            }
            b"moov" => {
                if payload_len > MAX_MOOV_BYTES {
                    return Ok(None);
                }
                let mut buf = vec![0u8; payload_len as usize];
                reader.read_exact(&mut buf)?;
                moov_bytes = Some(buf);
                if saw_ftyp {
                    break;
                }
            }
            _ => {}
        }

        if box_end <= pos {
            break;
        }
        pos = box_end;
    }

    if !saw_ftyp {
        return Ok(None);
    }
    let Some(moov) = moov_bytes else {
        return Ok(None);
    };

    let mut movie_timescale: u32 = 0;
    let mut movie_duration_ticks: u64 = 0;
    let mut raw_tracks: Vec<ParsedTrack> = Vec::new();
    let mut raw_chapters: Vec<(TimestampUs, String)> = Vec::new();
    let mut has_mvex = false;

    for (fourcc, payload) in iter_boxes(&moov) {
        match &fourcc {
            b"mvhd" => {
                if let Some((ts, dur)) = parse_mvhd(payload) {
                    movie_timescale = ts;
                    movie_duration_ticks = dur;
                }
            }
            b"mvex" => {
                has_mvex = true;
            }
            b"trak" => {
                if let Some(track) = parse_trak(payload) {
                    raw_tracks.push(track);
                }
            }
            b"udta" => {
                for (u_cc, u_payload) in iter_boxes(payload) {
                    if &u_cc == b"chpl" {
                        parse_chpl(u_payload, &mut raw_chapters);
                    }
                }
            }
            _ => {}
        }
    }

    if has_mvex || raw_tracks.is_empty() {
        return Ok(None);
    }

    let movie_duration_us = TimestampUs::from_u64_ticks(movie_duration_ticks, movie_timescale);

    let mut tracks = Vec::with_capacity(raw_tracks.len());
    let mut primary_video_keyframes: Option<Vec<TimestampUs>> = None;
    let mut max_track_duration = movie_duration_us.max(TimestampUs::ZERO);
    let mut has_video = false;
    let mut video_total_samples: u64 = 0;
    let mut video_all_intra_overflow = false;

    for (idx, rt) in raw_tracks.into_iter().enumerate() {
        let kind = rt.kind.unwrap_or(TrackKind::Other);
        let total_samples: u64 = rt
            .stts
            .iter()
            .fold(0u64, |acc, (c, _)| acc.saturating_add(*c as u64));
        let total_ticks: u64 = rt.stts.iter().fold(0u64, |acc, (c, d)| {
            acc.saturating_add((*c as u64).saturating_mul(*d as u64))
        });

        let mut track_dur_us = TimestampUs::from_u64_ticks(rt.duration_ticks, rt.timescale);
        if track_dur_us == TimestampUs::ZERO && total_ticks > 0 && rt.timescale > 0 {
            track_dur_us = TimestampUs::from_u64_ticks(total_ticks, rt.timescale);
        }
        if track_dur_us > max_track_duration {
            max_track_duration = track_dur_us;
        }

        let (fps_num, fps_den) = if kind == TrackKind::Video {
            has_video = true;
            video_total_samples = video_total_samples.saturating_add(total_samples);
            if rt.stss.is_none() && total_samples > 250_000 {
                video_all_intra_overflow = true;
            }

            if primary_video_keyframes.is_none() && total_samples > 0 && rt.timescale > 0 {
                primary_video_keyframes = Some(extract_keyframes(&rt, movie_timescale));
            }
            estimate_fps(total_samples, total_ticks, rt.timescale)
        } else {
            (None, None)
        };

        let codec_name = if rt.codec_name.is_empty() {
            "unknown".to_string()
        } else {
            rt.codec_name
        };

        tracks.push(TrackInfo {
            index: idx,
            kind,
            codec_name,
            language: rt.language,
            title: None,
            width: rt.width,
            height: rt.height,
            fps_num,
            fps_den,
            sample_rate: rt.sample_rate,
            channels: rt.channels,
            bit_rate: None,
            color_space: rt.color_space,
            pix_fmt: None,
            default_selected: matches!(
                kind,
                TrackKind::Video | TrackKind::Audio | TrackKind::Subtitle
            ),
        });
    }

    // Fragmented MP4, all-intra overflow, or empty keyframe index -> fall back to ffprobe.
    let keyframes = KeyframeIndex::from_unsorted(primary_video_keyframes.unwrap_or_default());
    if has_video && (video_total_samples == 0 || video_all_intra_overflow || keyframes.is_empty()) {
        return Ok(None);
    }

    let chapters = finalize_mp4_chapters(raw_chapters, max_track_duration);

    Ok(Some(MediaInfo {
        path: path.to_path_buf(),
        format_name,
        file_size_bytes,
        duration: max_track_duration,
        start_time: TimestampUs::ZERO,
        tracks,
        keyframes,
        chapters,
        probe_source: ProbeSource::PureRustMp4,
        probe_elapsed_us: 0,
    }))
}

fn iter_boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        if data.len() < 8 {
            return None;
        }
        let size32 = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
        let fourcc = [data[4], data[5], data[6], data[7]];
        let (box_size, header_len): (usize, usize) = if size32 == 1 {
            if data.len() < 16 {
                return None;
            }
            let large = u64::from_be_bytes([
                data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15],
            ]);
            let large_usize = usize::try_from(large).ok()?;
            if large_usize < 16 {
                return None;
            }
            (large_usize.min(data.len()), 16)
        } else if size32 == 0 {
            (data.len(), 8)
        } else if (size32 as usize) < 8 {
            return None;
        } else {
            ((size32 as usize).min(data.len()), 8)
        };

        let payload = &data[header_len..box_size];
        data = &data[box_size..];
        Some((fourcc, payload))
    })
}

fn parse_mvhd(data: &[u8]) -> Option<(u32, u64)> {
    let version = *data.first()?;
    if version == 0 && data.len() >= 20 {
        let ts = u32::from_be_bytes(data[12..16].try_into().ok()?);
        let raw = u32::from_be_bytes(data[16..20].try_into().ok()?);
        let dur = if raw == u32::MAX { 0 } else { raw as u64 };
        Some((ts, dur))
    } else if version == 1 && data.len() >= 32 {
        let ts = u32::from_be_bytes(data[20..24].try_into().ok()?);
        let raw = u64::from_be_bytes(data[24..32].try_into().ok()?);
        let dur = if raw == u64::MAX { 0 } else { raw };
        Some((ts, dur))
    } else {
        None
    }
}

fn parse_trak(data: &[u8]) -> Option<ParsedTrack> {
    let mut track = ParsedTrack::default();
    for (fourcc, payload) in iter_boxes(data) {
        match &fourcc {
            b"tkhd" => parse_tkhd(payload, &mut track),
            b"edts" => {
                for (c_cc, c_payload) in iter_boxes(payload) {
                    if &c_cc == b"elst" {
                        parse_elst(c_payload, &mut track);
                    }
                }
            }
            b"mdia" => parse_mdia(payload, &mut track),
            _ => {}
        }
    }
    if track.kind.is_some() {
        Some(track)
    } else {
        None
    }
}

fn parse_tkhd(data: &[u8], track: &mut ParsedTrack) {
    let Some(&version) = data.first() else {
        return;
    };
    let (w_off, h_off) = if version == 0 { (76, 80) } else { (88, 92) };
    if data.len() >= h_off + 4 {
        let w = u32::from_be_bytes(data[w_off..w_off + 4].try_into().unwrap()) >> 16;
        let h = u32::from_be_bytes(data[h_off..h_off + 4].try_into().unwrap()) >> 16;
        if w > 0 && h > 0 {
            track.width = Some(w);
            track.height = Some(h);
        }
    }
}

fn parse_elst(data: &[u8], track: &mut ParsedTrack) {
    if data.len() < 8 {
        return;
    }
    let version = data[0];
    let count = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
    let mut off = 8usize;
    for _ in 0..count.min(32) {
        let (seg_dur, media_time) = if version == 1 {
            if off + 20 > data.len() {
                break;
            }
            let sd = u64::from_be_bytes(data[off..off + 8].try_into().unwrap()).min(i64::MAX as u64)
                as i64;
            let mt = i64::from_be_bytes(data[off + 8..off + 16].try_into().unwrap());
            off += 20;
            (sd, mt)
        } else {
            if off + 12 > data.len() {
                break;
            }
            let sd = u32::from_be_bytes(data[off..off + 4].try_into().unwrap()) as i64;
            let mt = i32::from_be_bytes(data[off + 4..off + 8].try_into().unwrap()) as i64;
            off += 12;
            (sd, mt)
        };
        if media_time == -1 {
            track.edit_empty_delay_movie_ticks =
                track.edit_empty_delay_movie_ticks.saturating_add(seg_dur);
        } else {
            track.edit_media_time = media_time;
            break;
        }
    }
}

fn parse_mdia(data: &[u8], track: &mut ParsedTrack) {
    for (fourcc, payload) in iter_boxes(data) {
        match &fourcc {
            b"mdhd" => parse_mdhd(payload, track),
            b"hdlr" => {
                if payload.len() >= 12 {
                    track.kind = Some(match &payload[8..12] {
                        b"vide" => TrackKind::Video,
                        b"soun" => TrackKind::Audio,
                        b"sbtl" | b"text" | b"subt" => TrackKind::Subtitle,
                        b"tmcd" | b"meta" => TrackKind::Data,
                        _ => TrackKind::Other,
                    });
                }
            }
            b"minf" => {
                for (m_cc, m_payload) in iter_boxes(payload) {
                    if &m_cc == b"stbl" {
                        parse_stbl(m_payload, track);
                    }
                }
            }
            _ => {}
        }
    }
    // Interpret `stsd` after the full `mdia` scan so box order (`minf` before `hdlr`) never loses metadata.
    if let Some(stsd_bytes) = track.stsd_raw.take() {
        parse_stsd(&stsd_bytes, track);
    }
}

fn parse_mdhd(data: &[u8], track: &mut ParsedTrack) {
    let Some(&version) = data.first() else {
        return;
    };
    if version == 0 && data.len() >= 22 {
        track.timescale = u32::from_be_bytes(data[12..16].try_into().unwrap());
        let raw = u32::from_be_bytes(data[16..20].try_into().unwrap());
        track.duration_ticks = if raw == u32::MAX { 0 } else { raw as u64 };
        track.language = decode_iso639_lang(u16::from_be_bytes(data[20..22].try_into().unwrap()));
    } else if version == 1 && data.len() >= 34 {
        track.timescale = u32::from_be_bytes(data[20..24].try_into().unwrap());
        let raw = u64::from_be_bytes(data[24..32].try_into().unwrap());
        track.duration_ticks = if raw == u64::MAX { 0 } else { raw };
        track.language = decode_iso639_lang(u16::from_be_bytes(data[32..34].try_into().unwrap()));
    }
}

fn decode_iso639_lang(packed: u16) -> Option<String> {
    let c1 = (((packed >> 10) & 0x1F) as u8) + 0x60;
    let c2 = (((packed >> 5) & 0x1F) as u8) + 0x60;
    let c3 = ((packed & 0x1F) as u8) + 0x60;
    if c1.is_ascii_lowercase() && c2.is_ascii_lowercase() && c3.is_ascii_lowercase() {
        let s = String::from_utf8(vec![c1, c2, c3]).ok()?;
        if s == "und" { None } else { Some(s) }
    } else {
        None
    }
}

fn parse_stbl(data: &[u8], track: &mut ParsedTrack) {
    for (fourcc, payload) in iter_boxes(data) {
        match &fourcc {
            b"stsd" => track.stsd_raw = Some(payload.to_vec()),
            b"stts" => parse_stts(payload, track),
            b"ctts" => parse_ctts(payload, track),
            b"stss" => parse_stss(payload, track),
            _ => {}
        }
    }
}

fn parse_stsd(data: &[u8], track: &mut ParsedTrack) {
    if data.len() < 16 {
        return;
    }
    let count = u32::from_be_bytes(data[4..8].try_into().unwrap());
    if count == 0 {
        return;
    }
    if let Some((fourcc, entry_payload)) = iter_boxes(&data[8..]).next() {
        track.codec_name = map_mp4_fourcc(&fourcc);
        if track.kind == Some(TrackKind::Video) && entry_payload.len() >= 28 {
            let w = u16::from_be_bytes(entry_payload[24..26].try_into().unwrap()) as u32;
            let h = u16::from_be_bytes(entry_payload[26..28].try_into().unwrap()) as u32;
            if w > 0 && h > 0 {
                track.width = Some(w);
                track.height = Some(h);
            }
            if entry_payload.len() > 78 {
                for (sub_cc, sub_payload) in iter_boxes(&entry_payload[78..]) {
                    if &sub_cc == b"colr"
                        && sub_payload.len() >= 10
                        && (&sub_payload[0..4] == b"nclx" || &sub_payload[0..4] == b"nclc")
                    {
                        let matrix = u16::from_be_bytes(sub_payload[8..10].try_into().unwrap());
                        track.color_space = Some(match matrix {
                            5 | 6 => ColorSpace::Bt601,
                            9 | 10 => ColorSpace::Bt2020,
                            _ => ColorSpace::Bt709,
                        });
                    }
                }
            }
        } else if track.kind == Some(TrackKind::Audio) && entry_payload.len() >= 28 {
            let channels = u16::from_be_bytes(entry_payload[16..18].try_into().unwrap());
            let sr = u32::from_be_bytes(entry_payload[24..28].try_into().unwrap()) >> 16;
            if channels > 0 {
                track.channels = Some(channels);
            }
            if sr > 0 {
                track.sample_rate = Some(sr);
            }
        }
    }
}

fn map_mp4_fourcc(fourcc: &[u8; 4]) -> String {
    match fourcc {
        b"avc1" | b"avc3" => "h264".into(),
        b"hev1" | b"hvc1" => "hevc".into(),
        b"av01" => "av1".into(),
        b"vp09" => "vp9".into(),
        b"vp08" => "vp8".into(),
        b"mp4v" => "mpeg4".into(),
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" => "prores".into(),
        b"mp4a" => "aac".into(),
        b"Opus" => "opus".into(),
        b"fLaC" => "flac".into(),
        b"ac-3" => "ac3".into(),
        b"ec-3" => "eac3".into(),
        b"tx3g" => "mov_text".into(),
        _ => String::from_utf8_lossy(fourcc).trim().to_ascii_lowercase(),
    }
}

fn parse_stts(data: &[u8], track: &mut ParsedTrack) {
    if data.len() < 8 {
        return;
    }
    let count = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
    let max_entries = (data.len() - 8) / 8;
    let n = count.min(max_entries);
    track.stts.reserve(n);
    for i in 0..n {
        let off = 8 + i * 8;
        let sc = u32::from_be_bytes(data[off..off + 4].try_into().unwrap());
        let sd = u32::from_be_bytes(data[off + 4..off + 8].try_into().unwrap());
        track.stts.push((sc, sd));
    }
}

fn parse_ctts(data: &[u8], track: &mut ParsedTrack) {
    if data.len() < 8 {
        return;
    }
    let version = data[0];
    let count = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
    let max_entries = (data.len() - 8) / 8;
    let n = count.min(max_entries);
    track.ctts.reserve(n);
    for i in 0..n {
        let off = 8 + i * 8;
        let sc = u32::from_be_bytes(data[off..off + 4].try_into().unwrap());
        let offset = if version == 0 {
            u32::from_be_bytes(data[off + 4..off + 8].try_into().unwrap()) as i32
        } else {
            i32::from_be_bytes(data[off + 4..off + 8].try_into().unwrap())
        };
        track.ctts.push((sc, offset));
    }
}

fn parse_stss(data: &[u8], track: &mut ParsedTrack) {
    if data.len() < 8 {
        return;
    }
    let count = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
    let max_entries = (data.len() - 8) / 4;
    let n = count.min(max_entries);
    let mut sync = Vec::with_capacity(n);
    for i in 0..n {
        let off = 8 + i * 4;
        sync.push(u32::from_be_bytes(data[off..off + 4].try_into().unwrap()));
    }
    track.stss = Some(sync);
}

fn extract_keyframes(track: &ParsedTrack, movie_timescale: u32) -> Vec<TimestampUs> {
    let timescale = track.timescale;
    if timescale == 0 || track.stts.is_empty() {
        return Vec::new();
    }

    let delay_us = if track.edit_empty_delay_movie_ticks > 0 && movie_timescale > 0 {
        ticks_to_us(track.edit_empty_delay_movie_ticks, movie_timescale).0
    } else {
        0
    };

    // Build sync sample target list (0-based indices). If stss is absent, every sample is a keyframe.
    let target_indices: Vec<u64> = match &track.stss {
        Some(sync) => {
            let mut v: Vec<u64> = sync
                .iter()
                .filter_map(|&s| s.checked_sub(1).map(|i| i as u64))
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        }
        None => {
            let total: u64 = track.stts.iter().map(|(c, _)| *c as u64).sum();
            (0..total.min(250_000)).collect()
        }
    };

    if target_indices.is_empty() {
        return Vec::new();
    }

    let mut stts_idx = 0usize;
    let mut stts_sample_start: u64 = 0;
    let mut stts_dts_start: i64 = 0;

    let mut ctts_idx = 0usize;
    let mut ctts_sample_start: u64 = 0;

    let mut keyframes = Vec::with_capacity(target_indices.len());
    let mut first_pts_ticks: Option<i64> = None;

    for target in target_indices {
        while stts_idx < track.stts.len() {
            let (count, delta) = track.stts[stts_idx];
            let end_sample = stts_sample_start.saturating_add(count as u64);
            if target < end_sample {
                break;
            }
            stts_sample_start = end_sample;
            stts_dts_start =
                stts_dts_start.saturating_add((count as i64).saturating_mul(delta as i64));
            stts_idx += 1;
        }
        if stts_idx >= track.stts.len() {
            break;
        }
        let (_, delta) = track.stts[stts_idx];
        let dts = stts_dts_start
            .saturating_add(((target - stts_sample_start) as i64).saturating_mul(delta as i64));

        let ctts_offset = if !track.ctts.is_empty() {
            while ctts_idx < track.ctts.len() {
                let (count, _) = track.ctts[ctts_idx];
                let end_sample = ctts_sample_start.saturating_add(count as u64);
                if target < end_sample {
                    break;
                }
                ctts_sample_start = end_sample;
                ctts_idx += 1;
            }
            track
                .ctts
                .get(ctts_idx)
                .map(|(_, off)| *off as i64)
                .unwrap_or(0)
        } else {
            0
        };

        let raw_pts = dts.saturating_add(ctts_offset);
        let shifted = if track.edit_media_time > 0 {
            raw_pts.saturating_sub(track.edit_media_time)
        } else {
            let base = *first_pts_ticks.get_or_insert(raw_pts);
            raw_pts.saturating_sub(base)
        };
        let us = ticks_to_us(shifted.max(0), timescale)
            .0
            .saturating_add(delay_us)
            .max(0);
        keyframes.push(TimestampUs(us));
    }

    keyframes
}

fn estimate_fps(
    total_samples: u64,
    total_ticks: u64,
    timescale: u32,
) -> (Option<u32>, Option<u32>) {
    if total_samples == 0 || total_ticks == 0 || timescale == 0 {
        return (None, None);
    }
    let avg_fps = (total_samples as f64 * timescale as f64) / total_ticks as f64;
    if !avg_fps.is_finite() || avg_fps <= 0.0 {
        return (None, None);
    }
    let num = (avg_fps * 1000.0).round() as u32;
    if num == 0 {
        return (None, None);
    }
    (Some(num), Some(1000))
}

fn ticks_to_us(ticks: i64, timescale: u32) -> TimestampUs {
    if timescale == 0 {
        return TimestampUs::ZERO;
    }
    let us = (ticks as i128 * 1_000_000) / (timescale as i128);
    TimestampUs(us.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

/// Parses Nero MP4 chapter list (`udta -> chpl`, timestamps in 100-nanosecond ticks).
fn parse_chpl(data: &[u8], out: &mut Vec<(TimestampUs, String)>) {
    if data.len() < 5 {
        return;
    }
    let version = data[0];
    let (count, mut off) = if version == 1 {
        if data.len() < 9 {
            return;
        }
        let c = u32::from_be_bytes(data[5..9].try_into().unwrap()) as usize;
        (c, 9usize)
    } else if version == 0 {
        (data[4] as usize, 5usize)
    } else {
        return;
    };

    for i in 0..count {
        if off + 9 > data.len() {
            break;
        }
        let ticks_100ns = u64::from_be_bytes(data[off..off + 8].try_into().unwrap());
        let title_len = data[off + 8] as usize;
        off += 9;
        if off + title_len > data.len() {
            break;
        }
        let title_raw = String::from_utf8_lossy(&data[off..off + title_len])
            .trim_end_matches('\0')
            .to_string();
        off += title_len;
        let title = if title_raw.is_empty() {
            format!("Chapter {}", i + 1)
        } else {
            title_raw
        };
        let us = (ticks_100ns / 10).min(i64::MAX as u64) as i64;
        out.push((TimestampUs(us), title));
    }
}

fn finalize_mp4_chapters(
    mut raw: Vec<(TimestampUs, String)>,
    total_duration: TimestampUs,
) -> Vec<Chapter> {
    if raw.is_empty() || total_duration <= TimestampUs::ZERO {
        return Vec::new();
    }
    raw.sort_by_key(|(t, _)| *t);
    let mut chapters = Vec::with_capacity(raw.len());
    for i in 0..raw.len() {
        let start = raw[i].0.clamp(TimestampUs::ZERO, total_duration);
        let end = raw
            .get(i + 1)
            .map(|(t, _)| (*t).clamp(start, total_duration))
            .unwrap_or(total_duration);
        if end > start {
            chapters.push(Chapter {
                title: raw[i].1.clone(),
                start,
                end,
            });
        }
    }
    chapters
}
