use crate::container::ContainerError;
use crate::probe::{
    Chapter, ColorSpace, KeyframeIndex, MediaInfo, ProbeSource, TrackInfo, TrackKind,
};
use crate::time::TimestampUs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_LEAF_BOX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SMALL_BOX_BYTES: u64 = 2 * 1024 * 1024;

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
    ctts: Vec<(u32, i64)>,
    stss: Option<Vec<u32>>,
    edit_media_time: i64,
    edit_empty_delay_movie_ticks: i64,
    color_space: Option<ColorSpace>,
    stsd_raw: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct MoovParseState {
    movie_timescale: u32,
    movie_duration_ticks: u64,
    raw_tracks: Vec<ParsedTrack>,
    raw_chapters: Vec<(TimestampUs, String)>,
    has_mvex: bool,
    has_primary_video: bool,
}

fn read_be_u16(data: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn read_be_u32(data: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_be_i32(data: &[u8], off: usize) -> Option<i32> {
    let bytes: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(i32::from_be_bytes(bytes))
}

fn read_be_u64(data: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = data.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn read_be_i64(data: &[u8], off: usize) -> Option<i64> {
    let bytes: [u8; 8] = data.get(off..off + 8)?.try_into().ok()?;
    Some(i64::from_be_bytes(bytes))
}

fn read_be_f64(data: &[u8], off: usize) -> Option<f64> {
    let bytes: [u8; 8] = data.get(off..off + 8)?.try_into().ok()?;
    Some(f64::from_be_bytes(bytes))
}

/// Seeks `reader` from `cur_pos` to `target`, keeping `BufReader`'s internal buffer hot
/// on forward skips by using `SeekFrom::Current` instead of `SeekFrom::Start`.
fn seek_to<R: Seek>(reader: &mut R, cur_pos: &mut u64, target: u64) -> Result<(), ContainerError> {
    if *cur_pos == target {
        return Ok(());
    }
    if target > *cur_pos {
        let delta = target - *cur_pos;
        if delta <= i64::MAX as u64 {
            reader.seek(SeekFrom::Current(delta as i64))?;
            *cur_pos = target;
            return Ok(());
        }
    }
    reader.seek(SeekFrom::Start(target))?;
    *cur_pos = target;
    Ok(())
}

/// Reads an MP4 box header at `*cur_pos` bounded by `limit`.
/// Returns `Ok(Some((fourcc, payload_start, box_end)))` and advances `*cur_pos` to `payload_start`.
fn read_box_header<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    limit: u64,
) -> Result<Option<([u8; 4], u64, u64)>, ContainerError> {
    let pos = *cur_pos;
    if limit.saturating_sub(pos) < 8 {
        return Ok(None);
    }
    let mut hdr = [0u8; 8];
    if reader.read_exact(&mut hdr).is_err() {
        return Ok(None);
    }
    *cur_pos = pos.saturating_add(8);

    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];

    let (box_size, header_len): (u64, u64) = if size32 == 1 {
        if limit.saturating_sub(pos) < 16 {
            return Ok(None);
        }
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext)?;
        *cur_pos = pos.saturating_add(16);
        let large = u64::from_be_bytes(ext);
        if large < 16 {
            return Err(ContainerError::Malformed(
                "invalid 64-bit MP4 box size".into(),
            ));
        }
        (large, 16)
    } else if size32 == 0 {
        (limit.saturating_sub(pos), 8)
    } else if size32 < 8 {
        return Err(ContainerError::Malformed("invalid MP4 box size < 8".into()));
    } else {
        (size32 as u64, 8)
    };

    let payload_start = pos.saturating_add(header_len);
    let box_end = pos.saturating_add(box_size).min(limit);
    if box_end < payload_start {
        return Ok(None);
    }
    Ok(Some((fourcc, payload_start, box_end)))
}

fn read_box_payload<R: Read>(
    reader: &mut R,
    cur_pos: &mut u64,
    len: u64,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, ContainerError> {
    if len > max_bytes {
        return Ok(None);
    }
    let Ok(n) = usize::try_from(len) else {
        return Ok(None);
    };
    let mut buf = vec![0u8; n];
    reader.read_exact(&mut buf)?;
    *cur_pos = cur_pos.saturating_add(len);
    Ok(Some(buf))
}

pub fn parse_mp4<R: Read + Seek>(
    reader: &mut R,
    path: &Path,
    file_size_bytes: u64,
) -> Result<Option<MediaInfo>, ContainerError> {
    let mut cur_pos = reader.stream_position()?;
    seek_to(reader, &mut cur_pos, 0)?;

    let mut pos: u64 = 0;
    let mut saw_ftyp = false;
    let mut format_name = "mp4".to_string();
    let mut moov_range: Option<(u64, u64)> = None;

    while file_size_bytes.saturating_sub(pos) >= 8 {
        seek_to(reader, &mut cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) =
            read_box_header(reader, &mut cur_pos, file_size_bytes)?
        else {
            break;
        };
        let payload_len = box_end.saturating_sub(payload_start);

        match &fourcc {
            b"ftyp" => {
                saw_ftyp = true;
                if payload_len >= 4 {
                    let mut brand = [0u8; 4];
                    if reader.read_exact(&mut brand).is_ok() {
                        cur_pos = cur_pos.saturating_add(4);
                        if &brand == b"qt  " {
                            format_name = "mov".to_string();
                        }
                    }
                }
                if moov_range.is_some() {
                    break;
                }
            }
            b"moov" => {
                if moov_range.is_none() {
                    moov_range = Some((payload_start, box_end));
                }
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

    let is_legacy_mov = !saw_ftyp
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mov"));
    if !saw_ftyp && !is_legacy_mov {
        return Ok(None);
    }
    if is_legacy_mov {
        format_name = "mov".to_string();
    }
    let Some((moov_start, moov_end)) = moov_range else {
        return Ok(None);
    };

    // Stream directly through `moov`, skipping huge unused tables (`stsz`, `stco`, `co64`, `stsc`).
    let mut state = MoovParseState::default();
    parse_moov_stream(reader, &mut cur_pos, moov_start, moov_end, &mut state)?;

    if state.has_mvex || state.raw_tracks.is_empty() {
        return Ok(None);
    }

    let movie_timescale = state.movie_timescale;
    let movie_duration_us =
        TimestampUs::from_u64_ticks(state.movie_duration_ticks, movie_timescale);

    let mut tracks = Vec::with_capacity(state.raw_tracks.len());
    let mut primary_video_keyframes: Option<Vec<TimestampUs>> = None;
    let mut max_track_duration = movie_duration_us.max(TimestampUs::ZERO);
    let mut has_video = false;
    let mut video_total_samples: u64 = 0;

    for (idx, mut rt) in state.raw_tracks.into_iter().enumerate() {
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
            // Short-circuit immediately on all-intra overflow without allocating 250k keyframes.
            if rt.stss.is_none() && total_samples > 250_000 {
                return Ok(None);
            }

            if primary_video_keyframes.is_none() && total_samples > 0 && rt.timescale > 0 {
                primary_video_keyframes = Some(extract_keyframes(&mut rt, movie_timescale));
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

    // Fragmented MP4 or empty keyframe index -> fall back to ffprobe.
    let keyframes = KeyframeIndex::from_unsorted(primary_video_keyframes.unwrap_or_default());
    if has_video && (video_total_samples == 0 || keyframes.is_empty()) {
        return Ok(None);
    }

    let chapters = finalize_mp4_chapters(state.raw_chapters, max_track_duration);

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

fn parse_moov_stream<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    start: u64,
    end: u64,
    state: &mut MoovParseState,
) -> Result<(), ContainerError> {
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        seek_to(reader, cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, cur_pos, end)? else {
            break;
        };
        let payload_len = box_end.saturating_sub(payload_start);

        match &fourcc {
            b"mvhd" => {
                if let Some(buf) =
                    read_box_payload(reader, cur_pos, payload_len, MAX_SMALL_BOX_BYTES)?
                    && let Some((ts, dur)) = parse_mvhd(&buf)
                {
                    state.movie_timescale = ts;
                    state.movie_duration_ticks = dur;
                }
            }
            b"mvex" => {
                state.has_mvex = true;
                return Ok(());
            }
            b"trak" => {
                if let Some(track) = parse_trak_stream(
                    reader,
                    cur_pos,
                    payload_start,
                    box_end,
                    !state.has_primary_video,
                )? {
                    if track.kind == Some(TrackKind::Video) {
                        state.has_primary_video = true;
                    }
                    state.raw_tracks.push(track);
                }
            }
            b"udta" => {
                parse_udta_stream(
                    reader,
                    cur_pos,
                    payload_start,
                    box_end,
                    &mut state.raw_chapters,
                )?;
            }
            _ => {}
        }

        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    Ok(())
}

fn parse_udta_stream<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    start: u64,
    end: u64,
    chapters: &mut Vec<(TimestampUs, String)>,
) -> Result<(), ContainerError> {
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        seek_to(reader, cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, cur_pos, end)? else {
            break;
        };
        if &fourcc == b"chpl"
            && let Some(buf) = read_box_payload(
                reader,
                cur_pos,
                box_end.saturating_sub(payload_start),
                MAX_SMALL_BOX_BYTES,
            )?
        {
            parse_chpl(&buf, chapters);
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    Ok(())
}

fn parse_trak_stream<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    start: u64,
    end: u64,
    need_primary_video_tables: bool,
) -> Result<Option<ParsedTrack>, ContainerError> {
    let mut track = ParsedTrack::default();
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        seek_to(reader, cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, cur_pos, end)? else {
            break;
        };
        let payload_len = box_end.saturating_sub(payload_start);
        match &fourcc {
            b"tkhd" => {
                if let Some(buf) =
                    read_box_payload(reader, cur_pos, payload_len, MAX_SMALL_BOX_BYTES)?
                {
                    parse_tkhd(&buf, &mut track);
                }
            }
            b"edts" => {
                parse_edts_stream(reader, cur_pos, payload_start, box_end, &mut track)?;
            }
            b"mdia" => {
                parse_mdia_stream(
                    reader,
                    cur_pos,
                    payload_start,
                    box_end,
                    need_primary_video_tables,
                    &mut track,
                )?;
            }
            _ => {}
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    if track.kind.is_some() {
        Ok(Some(track))
    } else {
        Ok(None)
    }
}

fn parse_edts_stream<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    start: u64,
    end: u64,
    track: &mut ParsedTrack,
) -> Result<(), ContainerError> {
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        seek_to(reader, cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, cur_pos, end)? else {
            break;
        };
        if &fourcc == b"elst"
            && let Some(buf) = read_box_payload(
                reader,
                cur_pos,
                box_end.saturating_sub(payload_start),
                MAX_SMALL_BOX_BYTES,
            )?
        {
            parse_elst(&buf, track);
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    Ok(())
}

fn parse_mdia_stream<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    start: u64,
    end: u64,
    need_primary_video_tables: bool,
    track: &mut ParsedTrack,
) -> Result<(), ContainerError> {
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        seek_to(reader, cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, cur_pos, end)? else {
            break;
        };
        let payload_len = box_end.saturating_sub(payload_start);
        match &fourcc {
            b"mdhd" => {
                if let Some(buf) =
                    read_box_payload(reader, cur_pos, payload_len, MAX_SMALL_BOX_BYTES)?
                {
                    parse_mdhd(&buf, track);
                }
            }
            b"hdlr" => {
                if let Some(buf) =
                    read_box_payload(reader, cur_pos, payload_len.min(64), MAX_SMALL_BOX_BYTES)?
                    && buf.len() >= 12
                {
                    track.kind = Some(match &buf[8..12] {
                        b"vide" => TrackKind::Video,
                        b"soun" => TrackKind::Audio,
                        b"sbtl" | b"text" | b"subt" => TrackKind::Subtitle,
                        b"tmcd" | b"meta" => TrackKind::Data,
                        _ => TrackKind::Other,
                    });
                }
            }
            b"minf" => {
                parse_minf_stream(
                    reader,
                    cur_pos,
                    payload_start,
                    box_end,
                    need_primary_video_tables,
                    track,
                )?;
            }
            _ => {}
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    // Interpret deferred `stsd` if `minf` appeared before `hdlr`.
    if let Some(stsd_bytes) = track.stsd_raw.take() {
        parse_stsd(&stsd_bytes, track);
    }
    // Drop unneeded timing tables on non-video tracks if `minf` preceded `hdlr`.
    if track.kind != Some(TrackKind::Video) {
        track.ctts = Vec::new();
        track.stss = None;
    }
    Ok(())
}

fn parse_minf_stream<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    start: u64,
    end: u64,
    need_primary_video_tables: bool,
    track: &mut ParsedTrack,
) -> Result<(), ContainerError> {
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        seek_to(reader, cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, cur_pos, end)? else {
            break;
        };
        if &fourcc == b"stbl" {
            parse_stbl_stream(
                reader,
                cur_pos,
                payload_start,
                box_end,
                need_primary_video_tables,
                track,
            )?;
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    Ok(())
}

fn parse_stbl_stream<R: Read + Seek>(
    reader: &mut R,
    cur_pos: &mut u64,
    start: u64,
    end: u64,
    need_primary_video_tables: bool,
    track: &mut ParsedTrack,
) -> Result<(), ContainerError> {
    let is_known_non_video = matches!(
        track.kind,
        Some(TrackKind::Audio | TrackKind::Subtitle | TrackKind::Data | TrackKind::Other)
    );
    let want_keyframe_tables = need_primary_video_tables && !is_known_non_video;

    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        seek_to(reader, cur_pos, pos)?;
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, cur_pos, end)? else {
            break;
        };
        let payload_len = box_end.saturating_sub(payload_start);
        match &fourcc {
            b"stsd" => {
                if let Some(buf) =
                    read_box_payload(reader, cur_pos, payload_len, MAX_SMALL_BOX_BYTES)?
                {
                    if track.kind.is_some() {
                        parse_stsd(&buf, track);
                    } else {
                        track.stsd_raw = Some(buf);
                    }
                }
            }
            b"stts" => {
                // Skip non-video `stts` when `mdhd` already supplied a valid duration.
                let need_stts = !is_known_non_video || track.duration_ticks == 0;
                if need_stts
                    && let Some(buf) =
                        read_box_payload(reader, cur_pos, payload_len, MAX_LEAF_BOX_BYTES)?
                {
                    parse_stts(&buf, track);
                }
            }
            b"ctts" if want_keyframe_tables => {
                if let Some(buf) =
                    read_box_payload(reader, cur_pos, payload_len, MAX_LEAF_BOX_BYTES)?
                {
                    parse_ctts(&buf, track);
                }
            }
            b"stss" if !is_known_non_video => {
                if let Some(buf) =
                    read_box_payload(reader, cur_pos, payload_len, MAX_LEAF_BOX_BYTES)?
                {
                    parse_stss(&buf, track);
                }
            }
            // Skip `stsz`, `stco`, `co64`, `stsc`, etc. without reading or allocating them.
            _ => {}
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    Ok(())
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
    if version == 0 {
        let ts = read_be_u32(data, 12)?;
        let raw = read_be_u32(data, 16)?;
        let dur = if raw == u32::MAX { 0 } else { raw as u64 };
        Some((ts, dur))
    } else if version == 1 {
        let ts = read_be_u32(data, 20)?;
        let raw = read_be_u64(data, 24)?;
        let dur = if raw == u64::MAX { 0 } else { raw };
        Some((ts, dur))
    } else {
        None
    }
}

fn parse_tkhd(data: &[u8], track: &mut ParsedTrack) {
    let Some(&version) = data.first() else {
        return;
    };
    let (w_off, h_off) = match version {
        0 => (76, 80),
        1 => (88, 92),
        _ => return,
    };
    if let (Some(raw_w), Some(raw_h)) = (read_be_u32(data, w_off), read_be_u32(data, h_off)) {
        let w = raw_w >> 16;
        let h = raw_h >> 16;
        if w > 0 && h > 0 {
            track.width = Some(w);
            track.height = Some(h);
        }
    }
}

fn parse_elst(data: &[u8], track: &mut ParsedTrack) {
    let Some(&version) = data.first() else {
        return;
    };
    if version > 1 {
        return;
    }
    let Some(count) = read_be_u32(data, 4).map(|c| c as usize) else {
        return;
    };
    let mut off = 8usize;
    for _ in 0..count.min(32) {
        let (seg_dur, media_time) = if version == 1 {
            let (Some(raw_sd), Some(mt)) = (read_be_u64(data, off), read_be_i64(data, off + 8))
            else {
                break;
            };
            if off + 20 > data.len() {
                break;
            }
            let sd = raw_sd.min(i64::MAX as u64) as i64;
            off += 20;
            (sd, mt)
        } else {
            let (Some(raw_sd), Some(mt)) = (read_be_u32(data, off), read_be_i32(data, off + 4))
            else {
                break;
            };
            if off + 12 > data.len() {
                break;
            }
            off += 12;
            (raw_sd as i64, mt as i64)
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

fn parse_mdhd(data: &[u8], track: &mut ParsedTrack) {
    let Some(&version) = data.first() else {
        return;
    };
    if version == 0 {
        let (Some(ts), Some(raw), Some(lang)) = (
            read_be_u32(data, 12),
            read_be_u32(data, 16),
            read_be_u16(data, 20),
        ) else {
            return;
        };
        track.timescale = ts;
        track.duration_ticks = if raw == u32::MAX { 0 } else { raw as u64 };
        track.language = decode_iso639_lang(lang);
    } else if version == 1 {
        let (Some(ts), Some(raw), Some(lang)) = (
            read_be_u32(data, 20),
            read_be_u64(data, 24),
            read_be_u16(data, 32),
        ) else {
            return;
        };
        track.timescale = ts;
        track.duration_ticks = if raw == u64::MAX { 0 } else { raw };
        track.language = decode_iso639_lang(lang);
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

fn parse_stsd(data: &[u8], track: &mut ParsedTrack) {
    if data.len() < 16 {
        return;
    }
    let Some(count) = read_be_u32(data, 4) else {
        return;
    };
    if count == 0 {
        return;
    }
    if let Some((fourcc, entry_payload)) = iter_boxes(&data[8..]).next() {
        track.codec_name = map_mp4_fourcc(&fourcc);
        if track.kind == Some(TrackKind::Video) && entry_payload.len() >= 28 {
            if let (Some(w), Some(h)) = (
                read_be_u16(entry_payload, 24).map(u32::from),
                read_be_u16(entry_payload, 26).map(u32::from),
            ) && w > 0
                && h > 0
            {
                track.width = Some(w);
                track.height = Some(h);
            }
            if entry_payload.len() > 78 {
                for (sub_cc, sub_payload) in iter_boxes(&entry_payload[78..]) {
                    if &sub_cc == b"colr"
                        && sub_payload.len() >= 10
                        && (&sub_payload[0..4] == b"nclx" || &sub_payload[0..4] == b"nclc")
                        && let Some(matrix) = read_be_u16(sub_payload, 8)
                    {
                        track.color_space = Some(match matrix {
                            5 | 6 => ColorSpace::Bt601,
                            9 | 10 => ColorSpace::Bt2020,
                            _ => ColorSpace::Bt709,
                        });
                    }
                }
            }
        } else if track.kind == Some(TrackKind::Audio) && entry_payload.len() >= 28 {
            let version = read_be_u16(entry_payload, 8).unwrap_or(0);
            if version == 2 && entry_payload.len() >= 60 {
                // QuickTime SoundSampleDescription v2 stores true IEEE f64 sample rate & u32 channels.
                if let Some(sr_f) = read_be_f64(entry_payload, 48)
                    && sr_f.is_finite()
                    && (1.0..=768_000.0).contains(&sr_f)
                {
                    track.sample_rate = Some(sr_f.round() as u32);
                }
                if let Some(ch) = read_be_u32(entry_payload, 56).and_then(|c| u16::try_from(c).ok())
                    && ch > 0
                {
                    track.channels = Some(ch);
                }
            } else {
                if let Some(channels) = read_be_u16(entry_payload, 16)
                    && channels > 0
                {
                    track.channels = Some(channels);
                }
                if let Some(raw_sr) = read_be_u32(entry_payload, 24) {
                    let sr = raw_sr >> 16;
                    // For high-rate audio (>= 65536 Hz), ISO BMFF 16.16 fixed-point wraps;
                    // prefer `mdhd.timescale` if it is a clean audio rate >= 65536 Hz.
                    if track.timescale >= 65_536
                        && track.timescale <= 768_000
                        && (track.timescale & 0xFFFF) == sr
                    {
                        track.sample_rate = Some(track.timescale);
                    } else if sr > 0 {
                        track.sample_rate = Some(sr);
                    }
                }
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
    let Some(count) = read_be_u32(data, 4).map(|c| c as usize) else {
        return;
    };
    let max_entries = (data.len() - 8) / 8;
    let n = count.min(max_entries);
    track.stts.reserve(n);
    for i in 0..n {
        let off = 8 + i * 8;
        if let (Some(sc), Some(sd)) = (read_be_u32(data, off), read_be_u32(data, off + 4)) {
            track.stts.push((sc, sd));
        }
    }
}

fn parse_ctts(data: &[u8], track: &mut ParsedTrack) {
    let Some(&version) = data.first() else {
        return;
    };
    let Some(count) = read_be_u32(data, 4).map(|c| c as usize) else {
        return;
    };
    let max_entries = (data.len() - 8) / 8;
    let n = count.min(max_entries);
    track.ctts.reserve(n);
    for i in 0..n {
        let off = 8 + i * 8;
        let Some(sc) = read_be_u32(data, off) else {
            break;
        };
        let offset = if version == 0 {
            match read_be_u32(data, off + 4) {
                Some(v) => v as i64,
                None => break,
            }
        } else {
            match read_be_i32(data, off + 4) {
                Some(v) => v as i64,
                None => break,
            }
        };
        track.ctts.push((sc, offset));
    }
}

fn parse_stss(data: &[u8], track: &mut ParsedTrack) {
    let Some(count) = read_be_u32(data, 4).map(|c| c as usize) else {
        return;
    };
    let max_entries = (data.len() - 8) / 4;
    let n = count.min(max_entries);
    let mut sync = Vec::with_capacity(n);
    for i in 0..n {
        let off = 8 + i * 4;
        if let Some(sample_num) = read_be_u32(data, off) {
            sync.push(sample_num);
        }
    }
    track.stss = Some(sync);
}

fn extract_keyframes(track: &mut ParsedTrack, movie_timescale: u32) -> Vec<TimestampUs> {
    let timescale = track.timescale;
    if timescale == 0 || track.stts.is_empty() {
        return Vec::new();
    }

    let delay_us = if track.edit_empty_delay_movie_ticks > 0 && movie_timescale > 0 {
        ticks_to_us(track.edit_empty_delay_movie_ticks, movie_timescale).0
    } else {
        0
    };

    // Sample 0 baseline PTS (dts = 0 + ctts offset of sample 0) so non-zero first keyframe
    // indices never shift the entire keyframe index earlier.
    let sample0_pts_ticks: i64 = track
        .ctts
        .iter()
        .find(|&&(c, _)| c > 0)
        .map(|&(_, off)| off)
        .unwrap_or(0);

    let mut stts_idx = 0usize;
    let mut stts_sample_start: u64 = 0;
    let mut stts_dts_start: i64 = 0;

    let mut ctts_idx = 0usize;
    let mut ctts_sample_start: u64 = 0;

    let mut push_target = |target: u64, keyframes: &mut Vec<TimestampUs>| -> bool {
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
            return false;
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
            track.ctts.get(ctts_idx).map(|(_, off)| *off).unwrap_or(0)
        } else {
            0
        };

        let raw_pts = dts.saturating_add(ctts_offset);
        let shifted = if track.edit_media_time > 0 {
            // Skip keyframes preceding the edit list start instead of fabricating a phantom t=0 keyframe.
            if raw_pts < track.edit_media_time {
                return true;
            }
            raw_pts.saturating_sub(track.edit_media_time)
        } else {
            raw_pts.saturating_sub(sample0_pts_ticks)
        };
        let us = ticks_to_us(shifted.max(0), timescale)
            .0
            .saturating_add(delay_us)
            .max(0);
        keyframes.push(TimestampUs(us));
        true
    };

    if let Some(mut sync) = track.stss.take() {
        sync.sort_unstable();
        sync.dedup();
        let mut keyframes = Vec::with_capacity(sync.len());
        for s in sync {
            let Some(target) = s.checked_sub(1) else {
                continue;
            };
            if !push_target(target as u64, &mut keyframes) {
                break;
            }
        }
        keyframes
    } else {
        let total: u64 = track
            .stts
            .iter()
            .fold(0u64, |acc, (c, _)| acc.saturating_add(*c as u64));
        let count = total.min(250_000);
        let mut keyframes = Vec::with_capacity(count as usize);
        for target in 0..count {
            if !push_target(target, &mut keyframes) {
                break;
            }
        }
        keyframes
    }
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
    if !avg_fps.is_finite() || avg_fps <= 0.0 || avg_fps > 1000.0 {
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
    let Some(&version) = data.first() else {
        return;
    };
    let (count, mut off) = if version == 1 {
        let Some(c) = read_be_u32(data, 5).map(|v| v as usize) else {
            return;
        };
        (c, 9usize)
    } else if version == 0 {
        let Some(&c) = data.get(4) else {
            return;
        };
        (c as usize, 5usize)
    } else {
        return;
    };

    for i in 0..count {
        let Some(ticks_100ns) = read_be_u64(data, off) else {
            break;
        };
        let Some(&title_len_u8) = data.get(off + 8) else {
            break;
        };
        let title_len = title_len_u8 as usize;
        off += 9;
        let Some(title_slice) = data.get(off..off + title_len) else {
            break;
        };
        let title_raw = String::from_utf8_lossy(title_slice)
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
    let len = raw.len();
    let mut chapters = Vec::with_capacity(len);
    for i in 0..len {
        let start = raw[i].0.clamp(TimestampUs::ZERO, total_duration);
        let end = raw
            .get(i + 1)
            .map(|(t, _)| (*t).clamp(start, total_duration))
            .unwrap_or(total_duration);
        if end > start {
            chapters.push(Chapter {
                title: std::mem::take(&mut raw[i].1),
                start,
                end,
            });
        }
    }
    chapters
}
