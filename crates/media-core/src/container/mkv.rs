use crate::container::ContainerError;
use crate::probe::{
    Chapter, ColorSpace, KeyframeIndex, MediaInfo, ProbeSource, TrackInfo, TrackKind,
};
use crate::time::TimestampUs;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOC_TYPE: u32 = 0x4282;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_SEEK: u32 = 0x4DBB;
const ID_SEEK_ID: u32 = 0x53AB;
const ID_SEEK_POS: u32 = 0x53AC;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const ID_DURATION: u32 = 0x4489;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_LANGUAGE: u32 = 0x0022_B59C;
const ID_LANGUAGE_BCP47: u32 = 0x0022_B59D;
const ID_NAME: u32 = 0x536E;
const ID_DEFAULT_DURATION: u32 = 0x0023_E383;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_COLOUR: u32 = 0x55B0;
const ID_MATRIX_COEFFICIENTS: u32 = 0x55B1;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQ: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_TRACK: u32 = 0xF7;
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_EDITION_ENTRY: u32 = 0x45B9;
const ID_CHAPTER_ATOM: u32 = 0xB6;
const ID_CHAPTER_TIME_START: u32 = 0x91;
const ID_CHAPTER_TIME_END: u32 = 0x92;
const ID_CHAPTER_DISPLAY: u32 = 0x80;
const ID_CHAP_STRING: u32 = 0x85;
const ID_CLUSTER: u32 = 0x1F43_B675;

const MAX_METADATA_ELEM_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SEEK_TARGETS: usize = 512;

#[derive(Debug, Default)]
struct MkvState {
    format_name: String,
    timestamp_scale_ns: u64,
    duration_ticks: Option<f64>,
    tracks: Vec<(u64, TrackInfo)>,
    /// Flat `(cue_time_ticks, optional_track_number)` entries avoiding per-CuePoint `Vec` allocs.
    cue_points: Vec<(u64, Option<u64>)>,
    raw_chapters: Vec<(TimestampUs, Option<TimestampUs>, String)>,
    seek_targets: Vec<(u32, u64)>, // (element_id, relative_offset_in_segment)
    seen_info: bool,
    seen_tracks: bool,
    seen_cues: bool,
    seen_chapters: bool,
}

pub fn parse_mkv<R: Read + Seek>(
    reader: &mut R,
    path: &Path,
    file_size_bytes: u64,
) -> Result<Option<MediaInfo>, ContainerError> {
    let mut state = MkvState {
        format_name: "matroska".to_string(),
        timestamp_scale_ns: 1_000_000,
        ..Default::default()
    };

    reader.seek(SeekFrom::Start(0))?;
    let Some((ebml_id, ebml_size)) = read_element_header(reader, file_size_bytes)? else {
        return Ok(None);
    };
    if ebml_id != ID_EBML {
        return Ok(None);
    }
    let Some(ebml_len) = ebml_size else {
        return Ok(None);
    };
    let ebml_remaining = file_size_bytes.saturating_sub(reader.stream_position()?);
    if ebml_len > MAX_METADATA_ELEM_BYTES || ebml_len > ebml_remaining {
        return Ok(None);
    }
    let mut ebml_buf = vec![0u8; ebml_len as usize];
    reader.read_exact(&mut ebml_buf)?;
    for (id, payload) in iter_ebml_slice(&ebml_buf) {
        if id == ID_DOC_TYPE {
            let dt = String::from_utf8_lossy(payload)
                .trim_end_matches('\0')
                .to_string();
            if dt == "webm" {
                state.format_name = "webm".to_string();
            } else if dt != "matroska" {
                return Ok(None);
            }
        }
    }

    // Locate the Segment element.
    let seg_header = loop {
        let pos = reader.stream_position()?;
        if pos >= file_size_bytes {
            return Ok(None);
        }
        let Some((id, size)) = read_element_header(reader, file_size_bytes)? else {
            return Ok(None);
        };
        if id == ID_SEGMENT {
            break (reader.stream_position()?, size);
        }
        match size {
            Some(s) => {
                let cur = reader.stream_position()?;
                let skip = s.min(file_size_bytes.saturating_sub(cur));
                if skip > 0 && skip <= i64::MAX as u64 {
                    reader.seek(SeekFrom::Current(skip as i64))?;
                } else if skip > 0 {
                    reader.seek(SeekFrom::Start(file_size_bytes))?;
                }
            }
            None => return Ok(None),
        }
    };

    let segment_data_offset = seg_header.0;
    let segment_end = seg_header
        .1
        .map(|s| segment_data_offset.saturating_add(s).min(file_size_bytes))
        .unwrap_or(file_size_bytes);

    let mut visited_offsets = HashSet::new();

    // Linear scan only the header region before the first Cluster.
    loop {
        let elem_pos = reader.stream_position()?;
        if elem_pos >= segment_end {
            break;
        }
        let Some((id, size_opt)) = read_element_header(reader, segment_end)? else {
            break;
        };
        if id == ID_CLUSTER {
            // Never linearly scan gigabytes of clusters; jump via SeekHead below.
            break;
        }
        let Some(size) = size_opt else {
            break;
        };
        let elem_data_pos = reader.stream_position()?;
        let remaining = segment_end.saturating_sub(elem_data_pos);
        let next_pos = elem_data_pos.saturating_add(size).min(segment_end);

        visited_offsets.insert(elem_pos.saturating_sub(segment_data_offset));
        if matches!(
            id,
            ID_SEEK_HEAD | ID_INFO | ID_TRACKS | ID_CUES | ID_CHAPTERS
        ) && size <= MAX_METADATA_ELEM_BYTES
            && size <= remaining
        {
            let mut buf = vec![0u8; size as usize];
            reader.read_exact(&mut buf)?;
            handle_segment_element(id, &buf, &mut state);
        } else {
            let skip = next_pos.saturating_sub(elem_data_pos);
            if skip > 0 && skip <= i64::MAX as u64 {
                reader.seek(SeekFrom::Current(skip as i64))?;
            } else {
                reader.seek(SeekFrom::Start(next_pos))?;
            }
        }
    }

    // Follow SeekHead pointers directly to any missing metadata or EOF Cues.
    let mut idx = 0usize;
    while idx < state.seek_targets.len() {
        let (target_id, rel_pos) = state.seek_targets[idx];
        idx += 1;

        let needed = match target_id {
            ID_SEEK_HEAD => true,
            ID_INFO => !state.seen_info,
            ID_TRACKS => !state.seen_tracks,
            ID_CUES => !state.seen_cues,
            ID_CHAPTERS => !state.seen_chapters,
            _ => false,
        };
        if !needed || !visited_offsets.insert(rel_pos) {
            continue;
        }

        let abs_pos = segment_data_offset.saturating_add(rel_pos);
        if abs_pos >= segment_end {
            continue;
        }
        reader.seek(SeekFrom::Start(abs_pos))?;
        let Some((found_id, size_opt)) = read_element_header(reader, segment_end)? else {
            continue;
        };
        if found_id != target_id {
            continue;
        }
        let Some(size) = size_opt else {
            continue;
        };
        let remaining = segment_end.saturating_sub(reader.stream_position()?);
        if size > MAX_METADATA_ELEM_BYTES || size > remaining {
            continue;
        }
        let mut buf = vec![0u8; size as usize];
        if reader.read_exact(&mut buf).is_ok() {
            handle_segment_element(found_id, &buf, &mut state);
        }
    }

    if state.tracks.is_empty() {
        return Ok(None);
    }

    let primary_video_track_num = state
        .tracks
        .iter()
        .find(|(_, t)| t.kind == TrackKind::Video)
        .map(|(num, _)| *num);

    // If a video track exists, we require Cues for instant keyframe indexing;
    // otherwise return Ok(None) so ffprobe scans packets.
    if primary_video_track_num.is_some() && state.cue_points.is_empty() {
        return Ok(None);
    }

    let mut kf_pts: Vec<TimestampUs> = Vec::with_capacity(state.cue_points.len());
    for &(cue_time, cue_track) in &state.cue_points {
        let matches_primary = match (primary_video_track_num, cue_track) {
            (Some(vid_num), Some(tn)) => tn == vid_num,
            (Some(_), None) | (None, _) => true,
        };
        if matches_primary {
            let us = ((cue_time as u128) * (state.timestamp_scale_ns as u128)) / 1_000;
            kf_pts.push(TimestampUs(us.min(i64::MAX as u128) as i64));
        }
    }

    if primary_video_track_num.is_some() && kf_pts.is_empty() {
        return Ok(None);
    }

    // Require a valid positive Info.Duration; otherwise fall back to ffprobe so we never
    // silently truncate the final GOP or report 0s on audio-only/live-muxed MKV/WebM files.
    let duration = match state.duration_ticks {
        Some(ticks) if ticks.is_finite() && ticks > 0.0 => {
            let us = (ticks * (state.timestamp_scale_ns as f64) / 1_000.0).round();
            let clamped = us.clamp(0.0, i64::MAX as f64) as i64;
            if clamped <= 0 {
                return Ok(None);
            }
            TimestampUs(clamped)
        }
        _ => return Ok(None),
    };
    let keyframes = KeyframeIndex::from_unsorted(kf_pts);

    let chapters = finalize_mkv_chapters(state.raw_chapters, duration);

    let tracks: Vec<TrackInfo> = state
        .tracks
        .into_iter()
        .enumerate()
        .map(|(i, (_, mut t))| {
            t.index = i;
            t
        })
        .collect();

    Ok(Some(MediaInfo {
        path: path.to_path_buf(),
        format_name: state.format_name,
        file_size_bytes,
        duration,
        start_time: TimestampUs::ZERO,
        tracks,
        keyframes,
        chapters,
        probe_source: ProbeSource::PureRustMkv,
        probe_elapsed_us: 0,
    }))
}

fn handle_segment_element(id: u32, payload: &[u8], state: &mut MkvState) {
    match id {
        ID_SEEK_HEAD => parse_seek_head(payload, state),
        ID_INFO => {
            state.seen_info = true;
            parse_info(payload, state);
        }
        ID_TRACKS => {
            state.seen_tracks = true;
            parse_tracks(payload, state);
        }
        ID_CUES => {
            state.seen_cues = true;
            parse_cues(payload, state);
        }
        ID_CHAPTERS => {
            state.seen_chapters = true;
            parse_chapters(payload, state);
        }
        _ => {}
    }
}

fn parse_seek_head(data: &[u8], state: &mut MkvState) {
    for (id, payload) in iter_ebml_slice(data) {
        if id != ID_SEEK {
            continue;
        }
        let mut seek_id: Option<u32> = None;
        let mut seek_pos: Option<u64> = None;
        for (cid, cpay) in iter_ebml_slice(payload) {
            match cid {
                ID_SEEK_ID => {
                    if !cpay.is_empty() && cpay.len() <= 4 {
                        let mut v = 0u32;
                        for &b in cpay {
                            v = (v << 8) | b as u32;
                        }
                        seek_id = Some(v);
                    }
                }
                ID_SEEK_POS => {
                    seek_pos = read_be_uint(cpay);
                }
                _ => {}
            }
        }
        if let (Some(sid), Some(spos)) = (seek_id, seek_pos)
            && state.seek_targets.len() < MAX_SEEK_TARGETS
        {
            state.seek_targets.push((sid, spos));
        }
    }
}

fn parse_info(data: &[u8], state: &mut MkvState) {
    for (id, payload) in iter_ebml_slice(data) {
        match id {
            ID_TIMESTAMP_SCALE => {
                if let Some(v) = read_be_uint(payload)
                    && v > 0
                {
                    state.timestamp_scale_ns = v;
                }
            }
            ID_DURATION => {
                state.duration_ticks = read_be_float(payload);
            }
            _ => {}
        }
    }
}

fn parse_tracks(data: &[u8], state: &mut MkvState) {
    for (id, payload) in iter_ebml_slice(data) {
        if id != ID_TRACK_ENTRY {
            continue;
        }
        let mut track_number = 0u64;
        let mut kind = TrackKind::Other;
        let mut codec_name = "unknown".to_string();
        let mut language: Option<String> = None;
        let mut has_bcp47 = false;
        let mut title: Option<String> = None;
        let mut width: Option<u32> = None;
        let mut height: Option<u32> = None;
        let mut color_space: Option<ColorSpace> = None;
        let mut fps_num: Option<u32> = None;
        let mut fps_den: Option<u32> = None;
        let mut sample_rate: Option<u32> = None;
        let mut channels: Option<u16> = None;

        for (cid, cpay) in iter_ebml_slice(payload) {
            match cid {
                ID_TRACK_NUMBER => {
                    track_number = read_be_uint(cpay).unwrap_or(0);
                }
                ID_TRACK_TYPE => {
                    kind = match read_be_uint(cpay).unwrap_or(0) {
                        1 => TrackKind::Video,
                        2 => TrackKind::Audio,
                        17 => TrackKind::Subtitle,
                        _ => TrackKind::Other,
                    };
                }
                ID_CODEC_ID => {
                    let raw = String::from_utf8_lossy(cpay);
                    codec_name = map_mkv_codec_id(raw.trim_end_matches('\0'));
                }
                ID_LANGUAGE_BCP47 => {
                    let s = String::from_utf8_lossy(cpay)
                        .trim_end_matches('\0')
                        .to_string();
                    if !s.is_empty() && s != "und" {
                        language = Some(s);
                        has_bcp47 = true;
                    }
                }
                ID_LANGUAGE => {
                    if !has_bcp47 {
                        let s = String::from_utf8_lossy(cpay)
                            .trim_end_matches('\0')
                            .to_string();
                        if !s.is_empty() && s != "und" {
                            language = Some(s);
                        }
                    }
                }
                ID_NAME => {
                    let s = String::from_utf8_lossy(cpay)
                        .trim_end_matches('\0')
                        .to_string();
                    if !s.is_empty() {
                        title = Some(s);
                    }
                }
                ID_DEFAULT_DURATION => {
                    if let Some(ns) = read_be_uint(cpay)
                        && ns > 0
                    {
                        let fps = 1_000_000_000.0 / ns as f64;
                        if fps.is_finite() && fps > 0.0 && fps < 1000.0 {
                            fps_num = Some((fps * 1000.0).round() as u32);
                            fps_den = Some(1000);
                        }
                    }
                }
                ID_VIDEO => {
                    for (vid, vpay) in iter_ebml_slice(cpay) {
                        match vid {
                            ID_PIXEL_WIDTH => {
                                width = read_be_uint(vpay).and_then(|v| u32::try_from(v).ok());
                            }
                            ID_PIXEL_HEIGHT => {
                                height = read_be_uint(vpay).and_then(|v| u32::try_from(v).ok());
                            }
                            ID_COLOUR => {
                                for (col_id, col_pay) in iter_ebml_slice(vpay) {
                                    if col_id == ID_MATRIX_COEFFICIENTS
                                        && let Some(matrix) = read_be_uint(col_pay)
                                    {
                                        color_space = match matrix {
                                            1 => Some(ColorSpace::Bt709),
                                            5 | 6 => Some(ColorSpace::Bt601),
                                            9 | 10 => Some(ColorSpace::Bt2020),
                                            _ => color_space,
                                        };
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ID_AUDIO => {
                    for (aid, apay) in iter_ebml_slice(cpay) {
                        match aid {
                            ID_SAMPLING_FREQ => {
                                sample_rate = read_be_float(apay)
                                    .filter(|f| f.is_finite() && *f > 0.0 && *f <= 768_000.0)
                                    .map(|f| f.round() as u32)
                                    .filter(|&r| r > 0);
                            }
                            ID_CHANNELS => {
                                channels = read_be_uint(apay).and_then(|v| u16::try_from(v).ok());
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        if kind != TrackKind::Video {
            fps_num = None;
            fps_den = None;
        }

        state.tracks.push((
            track_number,
            TrackInfo {
                index: state.tracks.len(),
                kind,
                codec_name,
                language,
                title,
                width,
                height,
                fps_num,
                fps_den,
                sample_rate,
                channels,
                bit_rate: None,
                color_space,
                pix_fmt: None,
                default_selected: matches!(
                    kind,
                    TrackKind::Video | TrackKind::Audio | TrackKind::Subtitle
                ),
            },
        ));
    }
}

fn parse_cues(data: &[u8], state: &mut MkvState) {
    for (id, payload) in iter_ebml_slice(data) {
        if id != ID_CUE_POINT {
            continue;
        }
        let mut cue_time: Option<u64> = None;
        let before_len = state.cue_points.len();
        let mut saw_track = false;
        for (cid, cpay) in iter_ebml_slice(payload) {
            match cid {
                ID_CUE_TIME => {
                    cue_time = read_be_uint(cpay);
                }
                ID_CUE_TRACK_POSITIONS => {
                    for (pid, ppay) in iter_ebml_slice(cpay) {
                        if pid == ID_CUE_TRACK
                            && let Some(tn) = read_be_uint(ppay)
                        {
                            // Temporarily store 0 for cue_time if CueTrackPositions precedes CueTime;
                            // patched immediately below once CuePoint finishes.
                            state.cue_points.push((cue_time.unwrap_or(0), Some(tn)));
                            saw_track = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(t) = cue_time {
            if saw_track {
                for entry in &mut state.cue_points[before_len..] {
                    entry.0 = t;
                }
            } else {
                state.cue_points.push((t, None));
            }
        } else {
            state.cue_points.truncate(before_len);
        }
    }
}

fn parse_chapters(data: &[u8], state: &mut MkvState) {
    for (id, payload) in iter_ebml_slice(data) {
        if id != ID_EDITION_ENTRY {
            continue;
        }
        for (aid, apay) in iter_ebml_slice(payload) {
            if aid != ID_CHAPTER_ATOM {
                continue;
            }
            let mut start_ns = 0u64;
            let mut end_ns: Option<u64> = None;
            let mut title = String::new();
            for (cid, cpay) in iter_ebml_slice(apay) {
                match cid {
                    ID_CHAPTER_TIME_START => {
                        start_ns = read_be_uint(cpay).unwrap_or(0);
                    }
                    ID_CHAPTER_TIME_END => {
                        end_ns = read_be_uint(cpay).filter(|&v| v > 0);
                    }
                    ID_CHAPTER_DISPLAY => {
                        for (did, dpay) in iter_ebml_slice(cpay) {
                            if did == ID_CHAP_STRING && title.is_empty() {
                                title = String::from_utf8_lossy(dpay)
                                    .trim_end_matches('\0')
                                    .to_string();
                            }
                        }
                    }
                    _ => {}
                }
            }
            let start = TimestampUs((start_ns / 1_000).min(i64::MAX as u64) as i64);
            let end = end_ns.map(|ns| TimestampUs((ns / 1_000).min(i64::MAX as u64) as i64));
            let label = if title.is_empty() {
                format!("Chapter {}", state.raw_chapters.len() + 1)
            } else {
                title
            };
            state.raw_chapters.push((start, end, label));
        }
        // Only use the first EditionEntry to avoid duplicating multi-edition chapters.
        break;
    }
}

fn finalize_mkv_chapters(
    mut raw: Vec<(TimestampUs, Option<TimestampUs>, String)>,
    total_duration: TimestampUs,
) -> Vec<Chapter> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.sort_by_key(|(start, _, _)| *start);
    let mut chapters = Vec::with_capacity(raw.len());
    for i in 0..raw.len() {
        let start = if total_duration > TimestampUs::ZERO {
            raw[i].0.clamp(TimestampUs::ZERO, total_duration)
        } else {
            raw[i].0.max(TimestampUs::ZERO)
        };
        let inferred_end = raw
            .get(i + 1)
            .map(|(next_start, _, _)| *next_start)
            .unwrap_or(total_duration);
        let raw_end = raw[i].1.filter(|&e| e > start).unwrap_or(inferred_end);
        let end = if total_duration > TimestampUs::ZERO {
            raw_end.clamp(start, total_duration)
        } else {
            raw_end.max(start)
        };
        if end > start {
            chapters.push(Chapter {
                title: std::mem::take(&mut raw[i].2),
                start,
                end,
            });
        }
    }
    chapters
}

fn map_mkv_codec_id(codec_id: &str) -> String {
    match codec_id {
        "V_MPEG4/ISO/AVC" => "h264".into(),
        "V_MPEGH/ISO/HEVC" => "hevc".into(),
        "V_AV1" => "av1".into(),
        "V_VP9" => "vp9".into(),
        "V_VP8" => "vp8".into(),
        "V_MPEG2" => "mpeg2video".into(),
        "A_AAC" | "A_AAC/MPEG4/LC" | "A_AAC/MPEG2/LC" => "aac".into(),
        "A_OPUS" => "opus".into(),
        "A_VORBIS" => "vorbis".into(),
        "A_FLAC" => "flac".into(),
        "A_AC3" => "ac3".into(),
        "A_EAC3" => "eac3".into(),
        "A_DTS" => "dts".into(),
        "A_MPEG/L3" => "mp3".into(),
        "S_TEXT/UTF8" => "subrip".into(),
        "S_TEXT/ASS" | "S_TEXT/SSA" => "ass".into(),
        "S_HDMV/PGS" => "hdmv_pgs_subtitle".into(),
        other => other.to_ascii_lowercase(),
    }
}

fn read_element_header<R: Read + Seek>(
    reader: &mut R,
    limit: u64,
) -> Result<Option<(u32, Option<u64>)>, ContainerError> {
    let pos = reader.stream_position()?;
    if pos >= limit {
        return Ok(None);
    }
    let Some(id) = read_vint_id_reader(reader)? else {
        return Ok(None);
    };
    let Some(size) = read_vint_size_reader(reader)? else {
        return Ok(None);
    };
    Ok(Some((id, size)))
}

fn read_vint_id_reader<R: Read>(reader: &mut R) -> Result<Option<u32>, ContainerError> {
    let mut first = [0u8; 1];
    if reader.read(&mut first)? == 0 {
        return Ok(None);
    }
    let lead = first[0].leading_zeros() as usize;
    if lead >= 4 {
        return Ok(None);
    }
    let mut val = first[0] as u32;
    if lead > 0 {
        let mut rest = [0u8; 3];
        if reader.read_exact(&mut rest[..lead]).is_err() {
            return Ok(None);
        }
        for &b in &rest[..lead] {
            val = (val << 8) | b as u32;
        }
    }
    Ok(Some(val))
}

fn read_vint_size_reader<R: Read>(reader: &mut R) -> Result<Option<Option<u64>>, ContainerError> {
    let mut first = [0u8; 1];
    if reader.read(&mut first)? == 0 {
        return Ok(None);
    }
    let lead = first[0].leading_zeros() as usize;
    if lead >= 8 {
        return Ok(None);
    }
    let mask = if lead == 7 { 0 } else { 0xFFu8 >> (lead + 1) };
    let mut val = (first[0] & mask) as u64;
    let mut all_ones = (first[0] & mask) == mask;
    if lead > 0 {
        let mut rest = [0u8; 7];
        if reader.read_exact(&mut rest[..lead]).is_err() {
            return Ok(None);
        }
        for &b in &rest[..lead] {
            if b != 0xFF {
                all_ones = false;
            }
            val = (val << 8) | b as u64;
        }
    }
    if all_ones {
        Ok(Some(None))
    } else {
        Ok(Some(Some(val)))
    }
}

fn iter_ebml_slice(mut data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let (&first_id, rest) = data.split_first()?;
        let id_extra = first_id.leading_zeros() as usize;
        if id_extra >= 4 || rest.len() < id_extra {
            return None;
        }
        let mut id = first_id as u32;
        for &b in &rest[..id_extra] {
            id = (id << 8) | b as u32;
        }
        let after_id = &rest[id_extra..];
        let (&first_sz, sz_rest) = after_id.split_first()?;
        let sz_extra = first_sz.leading_zeros() as usize;
        if sz_extra >= 8 || sz_rest.len() < sz_extra {
            return None;
        }
        let mask = if sz_extra == 7 {
            0
        } else {
            0xFFu8 >> (sz_extra + 1)
        };
        let mut sz = (first_sz & mask) as u64;
        let mut all_ones = (first_sz & mask) == mask;
        for &b in &sz_rest[..sz_extra] {
            if b != 0xFF {
                all_ones = false;
            }
            sz = (sz << 8) | b as u64;
        }
        let body = &sz_rest[sz_extra..];
        if all_ones {
            let payload = body;
            data = &[];
            return Some((id, payload));
        }
        let len = usize::try_from(sz).ok()?.min(body.len());
        let payload = &body[..len];
        data = &body[len..];
        Some((id, payload))
    })
}

fn read_be_uint(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | b as u64;
    }
    Some(v)
}

fn read_be_float(bytes: &[u8]) -> Option<f64> {
    match bytes.len() {
        4 => Some(f32::from_be_bytes(bytes.try_into().ok()?) as f64),
        8 => Some(f64::from_be_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
}
