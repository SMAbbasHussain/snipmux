use crate::time::TimestampUs;
use serde::{Deserialize, Serialize};

/// High-level export delivery presets. `LosslessCopy` performs zero-reencode stream copy
/// (or minimal partial-GOP Smart Cut); quick-share presets transcode cleanly for social platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExportPreset {
    #[default]
    LosslessCopy,
    /// Target <= 10 MB H.264 MP4 sized automatically for Discord / Slack free tier.
    Discord10MB,
    /// High-quality palette-optimized animated GIF (12 fps, <= 640px wide).
    AnimatedGif,
    /// Looping animated WebP (15 fps, <= 720px wide, crisp & tiny).
    AnimatedWebp,
    /// Compact H.265/HEVC MP4 archive with copied audio.
    HevcArchive,
    /// Center-cropped 9:16 vertical 1080×1920 MP4 ready for Shorts / Reels / TikTok.
    Shorts9x16,
}

impl ExportPreset {
    pub const ALL: &'static [Self] = &[
        Self::LosslessCopy,
        Self::Discord10MB,
        Self::AnimatedGif,
        Self::AnimatedWebp,
        Self::HevcArchive,
        Self::Shorts9x16,
    ];

    pub fn short_label(self) -> &'static str {
        match self {
            Self::LosslessCopy => "Lossless",
            Self::Discord10MB => "Discord 10MB",
            Self::AnimatedGif => "GIF",
            Self::AnimatedWebp => "WebP",
            Self::HevcArchive => "H.265",
            Self::Shorts9x16 => "9:16 Shorts",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::LosslessCopy => "Zero video re-encode stream copy (or Smart Cut boundary only).",
            Self::Discord10MB => {
                "Auto-calculates video bitrate to fit cleanly under Discord's 10 MB upload limit."
            }
            Self::AnimatedGif => {
                "Palette-optimized 12 fps animated GIF (max 640px wide, no audio)."
            }
            Self::AnimatedWebp => {
                "Crisp looping 15 fps animated WebP (max 720px wide, smaller than GIF)."
            }
            Self::HevcArchive => "High-efficiency H.265 (CRF 24) MP4 archive with copied audio.",
            Self::Shorts9x16 => {
                "Center-crops video to vertical 9:16 (1080×1920) for YouTube Shorts, Reels, and TikTok."
            }
        }
    }

    /// Fixed file extension enforced by the preset, or `None` when the user's container choice applies.
    pub fn fixed_extension(self) -> Option<&'static str> {
        match self {
            Self::LosslessCopy => None,
            Self::Discord10MB | Self::HevcArchive | Self::Shorts9x16 => Some("mp4"),
            Self::AnimatedGif => Some("gif"),
            Self::AnimatedWebp => Some("webp"),
        }
    }

    pub fn is_image_animation(self) -> bool {
        matches!(self, Self::AnimatedGif | Self::AnimatedWebp)
    }

    pub fn parse_cli(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lossless" | "copy" => Some(Self::LosslessCopy),
            "discord" | "discord10mb" | "10mb" => Some(Self::Discord10MB),
            "gif" => Some(Self::AnimatedGif),
            "webp" => Some(Self::AnimatedWebp),
            "hevc" | "h265" | "x265" => Some(Self::HevcArchive),
            "9x16" | "9:16" | "shorts" | "vertical" => Some(Self::Shorts9x16),
            _ => None,
        }
    }
}

/// Computes the target H.264 video bitrate (in kbps) needed to keep an exported clip
/// comfortably under `target_bytes` given `duration` and `audio_kbps` (0 if silent).
/// Reserves 6% headroom for container muxing overhead and VBV variance.
pub fn compute_target_video_bitrate_kbps(
    target_bytes: u64,
    duration: TimestampUs,
    audio_kbps: u32,
) -> u32 {
    let secs = (duration.0.max(500_000) as f64) / 1_000_000.0;
    let usable_bits = (target_bytes as f64) * 8.0 * 0.94;
    let total_kbps = usable_bits / (secs * 1000.0);
    let video_kbps = (total_kbps - audio_kbps as f64).floor();
    video_kbps.clamp(120.0, 20_000.0) as u32
}

/// Estimates output file size in bytes for the Export Modal summary banner.
pub fn estimate_export_bytes(
    source_file_size: Option<u64>,
    source_duration: TimestampUs,
    kept_duration: TimestampUs,
    preset: ExportPreset,
) -> Option<u64> {
    if kept_duration.0 <= 0 {
        return None;
    }
    let kept_secs = (kept_duration.0 as f64) / 1_000_000.0;
    let lossless_est = source_file_size.and_then(|sz| {
        if source_duration.0 <= 0 || sz == 0 {
            None
        } else {
            let ratio = (kept_duration.0 as f64 / source_duration.0 as f64).clamp(0.0, 4.0);
            Some(((sz as f64) * ratio).round().max(1024.0) as u64)
        }
    });
    match preset {
        ExportPreset::LosslessCopy => lossless_est,
        ExportPreset::Discord10MB => {
            let target = 9_500_000u64;
            let v_kbps = compute_target_video_bitrate_kbps(target, kept_duration, 96) as f64;
            let est = (((v_kbps + 96.0) * 1000.0 / 8.0) * kept_secs).round() as u64;
            Some(est.min(target))
        }
        ExportPreset::AnimatedGif => Some((kept_secs * 480_000.0).round().max(4096.0) as u64),
        ExportPreset::AnimatedWebp => Some((kept_secs * 220_000.0).round().max(2048.0) as u64),
        ExportPreset::HevcArchive => {
            let est = lossless_est
                .map(|b| ((b as f64) * 0.55).round() as u64)
                .unwrap_or_else(|| (kept_secs * 320_000.0).round() as u64);
            Some(est.max(4096))
        }
        ExportPreset::Shorts9x16 => Some((kept_secs * 620_000.0).round().max(8192.0) as u64),
    }
}

/// Formats a byte count cleanly for human UI display (`820 KB`, `9.4 MB`, `1.25 GB`).
pub fn format_bytes_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_target_bitrate_math_for_discord_10mb() {
        // 10-second clip targeting 9.5 MB with 96 kbps audio => plenty of bitrate (~7 Mbps).
        let br_short =
            compute_target_video_bitrate_kbps(9_500_000, TimestampUs::from_millis(10_000), 96);
        assert!(
            (6_800..=7_300).contains(&br_short),
            "10s clip bitrate should be ~7048 kbps, got {br_short}"
        );

        // 120-second clip targeting 9.5 MB with 96 kbps audio => ~500 kbps video.
        let br_long =
            compute_target_video_bitrate_kbps(9_500_000, TimestampUs::from_millis(120_000), 96);
        assert!(
            (450..=560).contains(&br_long),
            "120s clip bitrate should be ~499 kbps, got {br_long}"
        );

        // Ultra-long clip clamps cleanly to safe minimum floor (120 kbps) without underflow.
        let br_huge =
            compute_target_video_bitrate_kbps(9_500_000, TimestampUs::from_millis(3_600_000), 96);
        assert_eq!(br_huge, 120);
    }

    #[test]
    fn test_preset_cli_parsing_and_extensions() {
        assert_eq!(
            ExportPreset::parse_cli("lossless"),
            Some(ExportPreset::LosslessCopy)
        );
        assert_eq!(
            ExportPreset::parse_cli("discord"),
            Some(ExportPreset::Discord10MB)
        );
        assert_eq!(
            ExportPreset::parse_cli("gif"),
            Some(ExportPreset::AnimatedGif)
        );
        assert_eq!(
            ExportPreset::parse_cli("webp"),
            Some(ExportPreset::AnimatedWebp)
        );
        assert_eq!(
            ExportPreset::parse_cli("hevc"),
            Some(ExportPreset::HevcArchive)
        );
        assert_eq!(
            ExportPreset::parse_cli("9:16"),
            Some(ExportPreset::Shorts9x16)
        );
        assert_eq!(ExportPreset::AnimatedGif.fixed_extension(), Some("gif"));
        assert_eq!(ExportPreset::LosslessCopy.fixed_extension(), None);
    }

    #[test]
    fn test_estimate_export_bytes_and_human_formatting() {
        // 50% kept of a 20 MB source -> ~10 MB lossless, ~5.5 MB HEVC, <= 9.5 MB Discord.
        let src_dur = TimestampUs::from_millis(20_000);
        let kept = TimestampUs::from_millis(10_000);
        let lossless = estimate_export_bytes(
            Some(20 * 1024 * 1024),
            src_dur,
            kept,
            ExportPreset::LosslessCopy,
        )
        .unwrap();
        assert_eq!(lossless, 10 * 1024 * 1024);

        let hevc = estimate_export_bytes(
            Some(20 * 1024 * 1024),
            src_dur,
            kept,
            ExportPreset::HevcArchive,
        )
        .unwrap();
        assert!(hevc < lossless);

        let discord = estimate_export_bytes(
            Some(50 * 1024 * 1024),
            src_dur,
            kept,
            ExportPreset::Discord10MB,
        )
        .unwrap();
        assert!(discord <= 9_500_000);

        assert_eq!(format_bytes_human(512), "512 B");
        assert_eq!(format_bytes_human(512 * 1024), "512 KB");
        assert_eq!(format_bytes_human(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(format_bytes_human(2 * 1024 * 1024 * 1024), "2.00 GB");
    }
}
