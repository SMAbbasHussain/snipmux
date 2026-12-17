use crate::{MediaInfo, TimestampUs};
use std::path::PathBuf;

/// Summary of one queued media file inside the multi-file batch joiner.
#[derive(Debug, Clone)]
pub struct JoinItem {
    pub path: PathBuf,
    pub duration: TimestampUs,
    pub video_codec: Option<String>,
    pub resolution: Option<(u32, u32)>,
    pub pix_fmt: Option<String>,
    pub audio_codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
}

impl JoinItem {
    pub fn from_media_info(info: &MediaInfo) -> Self {
        let vid = info.primary_video_track();
        let aud = info.primary_audio_track();
        Self {
            path: info.path.clone(),
            duration: info.duration,
            video_codec: vid.map(|v| v.codec_name.clone()),
            resolution: vid.and_then(|v| Some((v.width?, v.height?))),
            pix_fmt: vid.and_then(|v| v.pix_fmt.clone()),
            audio_codec: aud.map(|a| a.codec_name.clone()),
            sample_rate: aud.and_then(|a| a.sample_rate),
            channels: aud.and_then(|a| a.channels),
        }
    }

    pub fn display_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("clip")
            .to_string()
    }
}

/// Result of checking whether queued files can be concatenated with instant zero-reencode copy.
#[derive(Debug, Clone)]
pub struct JoinCompatibility {
    pub lossless_compatible: bool,
    pub warnings: Vec<String>,
    pub total_duration: TimestampUs,
}

/// Validates stream-copy concat compatibility across all queued items relative to item #1.
pub fn validate_join_compatibility(items: &[JoinItem]) -> JoinCompatibility {
    let total_us: i64 = items
        .iter()
        .fold(0i64, |acc, i| acc.saturating_add(i.duration.0.max(0)));
    let total_duration = TimestampUs(total_us);
    if items.len() < 2 {
        return JoinCompatibility {
            lossless_compatible: true,
            warnings: Vec::new(),
            total_duration,
        };
    }

    let first = &items[0];
    let mut warnings = Vec::new();
    for (idx, item) in items.iter().enumerate().skip(1) {
        let n = idx + 1;
        if item.video_codec != first.video_codec {
            warnings.push(format!(
                "Clip #{n} video codec ({}) differs from #1 ({})",
                item.video_codec.as_deref().unwrap_or("none"),
                first.video_codec.as_deref().unwrap_or("none"),
            ));
        }
        if item.resolution != first.resolution {
            warnings.push(format!(
                "Clip #{n} resolution ({}) differs from #1 ({})",
                fmt_res(item.resolution),
                fmt_res(first.resolution),
            ));
        }
        if item.pix_fmt.is_some() && first.pix_fmt.is_some() && item.pix_fmt != first.pix_fmt {
            warnings.push(format!(
                "Clip #{n} pixel format ({}) differs from #1 ({})",
                item.pix_fmt.as_deref().unwrap_or("?"),
                first.pix_fmt.as_deref().unwrap_or("?"),
            ));
        }
        if item.audio_codec != first.audio_codec {
            warnings.push(format!(
                "Clip #{n} audio codec ({}) differs from #1 ({})",
                item.audio_codec.as_deref().unwrap_or("none"),
                first.audio_codec.as_deref().unwrap_or("none"),
            ));
        }
        if item.sample_rate.is_some()
            && first.sample_rate.is_some()
            && item.sample_rate != first.sample_rate
        {
            warnings.push(format!(
                "Clip #{n} audio sample rate ({} Hz) differs from #1 ({} Hz)",
                item.sample_rate.unwrap_or(0),
                first.sample_rate.unwrap_or(0),
            ));
        }
        if item.channels.is_some() && first.channels.is_some() && item.channels != first.channels {
            warnings.push(format!(
                "Clip #{n} audio channels ({}) differs from #1 ({})",
                item.channels.unwrap_or(0),
                first.channels.unwrap_or(0),
            ));
        }
    }

    JoinCompatibility {
        lossless_compatible: warnings.is_empty(),
        warnings,
        total_duration,
    }
}

fn fmt_res(res: Option<(u32, u32)>) -> String {
    match res {
        Some((w, h)) => format!("{w}x{h}"),
        None => "none".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_item(name: &str, codec: &str, res: (u32, u32), sr: u32) -> JoinItem {
        JoinItem {
            path: PathBuf::from(name),
            duration: TimestampUs::from_millis(2_000),
            video_codec: Some(codec.into()),
            resolution: Some(res),
            pix_fmt: Some("yuv420p".into()),
            audio_codec: Some("aac".into()),
            sample_rate: Some(sr),
            channels: Some(2),
        }
    }

    #[test]
    fn test_join_compatibility_matching_and_mismatch() {
        let a = mk_item("a.mp4", "h264", (1920, 1080), 48_000);
        let b = mk_item("b.mp4", "h264", (1920, 1080), 48_000);
        let ok = validate_join_compatibility(&[a.clone(), b]);
        assert!(ok.lossless_compatible);
        assert!(ok.warnings.is_empty());
        assert_eq!(ok.total_duration, TimestampUs::from_millis(4_000));

        let c = mk_item("c.mp4", "hevc", (1280, 720), 44_100);
        let bad = validate_join_compatibility(&[a.clone(), c]);
        assert!(!bad.lossless_compatible);
        assert!(bad.warnings.len() >= 3);

        // Channel mismatch (mono vs stereo) must disable lossless copy compatibility.
        let mut mono = mk_item("mono.mp4", "h264", (1920, 1080), 48_000);
        mono.channels = Some(1);
        let ch_mismatch = validate_join_compatibility(&[a, mono]);
        assert!(!ch_mismatch.lossless_compatible);
        assert!(
            ch_mismatch
                .warnings
                .iter()
                .any(|w| w.contains("audio channels"))
        );

        // Extreme durations saturate cleanly without overflow.
        let mut huge1 = mk_item("h1.mp4", "h264", (1920, 1080), 48_000);
        huge1.duration = TimestampUs(i64::MAX - 10);
        let mut huge2 = mk_item("h2.mp4", "h264", (1920, 1080), 48_000);
        huge2.duration = TimestampUs(1_000);
        let sat = validate_join_compatibility(&[huge1, huge2]);
        assert_eq!(sat.total_duration, TimestampUs(i64::MAX));
    }
}
