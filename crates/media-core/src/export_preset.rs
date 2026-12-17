use crate::time::TimestampUs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Target format for Audio-Only extraction exports (`-vn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AudioExportFormat {
    #[default]
    Mp3,
    Wav,
    Flac,
    M4a,
}

impl AudioExportFormat {
    pub const ALL: &'static [Self] = &[Self::Mp3, Self::Wav, Self::Flac, Self::M4a];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::M4a => "m4a",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3",
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::M4a => "M4A",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Mp3 => "Extract audio only as high-quality VBR MP3 (~190 kbps).",
            Self::Wav => "Extract uncompressed 16-bit PCM WAV for DAWs and podcast editing.",
            Self::Flac => "Extract bit-exact lossless compressed FLAC audio.",
            Self::M4a => "Extract AAC 192 kbps audio in an Apple/web-ready M4A container.",
        }
    }
}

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
    /// Custom transcode workbench (H.264 / H.265 / AV1 / ProRes, CRF/bitrate, resolution scale, HDR→SDR, fades).
    CustomTranscode,
    /// Audio-only extraction (`.mp3`, `.wav`, `.flac`, `.m4a`) with video stripped.
    AudioOnly(AudioExportFormat),
}

impl ExportPreset {
    pub const ALL: &'static [Self] = &[
        Self::LosslessCopy,
        Self::Discord10MB,
        Self::AnimatedGif,
        Self::AnimatedWebp,
        Self::HevcArchive,
        Self::Shorts9x16,
        Self::CustomTranscode,
    ];

    pub fn short_label(self) -> &'static str {
        match self {
            Self::LosslessCopy => "Lossless",
            Self::Discord10MB => "Discord 10MB",
            Self::AnimatedGif => "GIF",
            Self::AnimatedWebp => "WebP",
            Self::HevcArchive => "H.265",
            Self::Shorts9x16 => "9:16 Shorts",
            Self::CustomTranscode => "Custom",
            Self::AudioOnly(AudioExportFormat::Mp3) => "Audio MP3",
            Self::AudioOnly(AudioExportFormat::Wav) => "Audio WAV",
            Self::AudioOnly(AudioExportFormat::Flac) => "Audio FLAC",
            Self::AudioOnly(AudioExportFormat::M4a) => "Audio M4A",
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
            Self::CustomTranscode => {
                "Custom codec (H.264/H.265/AV1/ProRes), CRF/bitrate, resolution scale, HDR→SDR tone-map, and fades."
            }
            Self::AudioOnly(fmt) => fmt.description(),
        }
    }

    /// Fixed file extension enforced by the preset, or `None` when the user's container choice applies.
    pub fn fixed_extension(self) -> Option<&'static str> {
        match self {
            Self::LosslessCopy | Self::CustomTranscode => None,
            Self::Discord10MB | Self::HevcArchive | Self::Shorts9x16 => Some("mp4"),
            Self::AnimatedGif => Some("gif"),
            Self::AnimatedWebp => Some("webp"),
            Self::AudioOnly(fmt) => Some(fmt.extension()),
        }
    }

    pub fn is_image_animation(self) -> bool {
        matches!(self, Self::AnimatedGif | Self::AnimatedWebp)
    }

    pub fn is_audio_only(self) -> bool {
        matches!(self, Self::AudioOnly(_))
    }

    pub fn parse_cli(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lossless" | "copy" => Some(Self::LosslessCopy),
            "discord" | "discord10mb" | "10mb" => Some(Self::Discord10MB),
            "gif" => Some(Self::AnimatedGif),
            "webp" => Some(Self::AnimatedWebp),
            "hevc" | "h265" | "x265" => Some(Self::HevcArchive),
            "9x16" | "9:16" | "shorts" | "vertical" => Some(Self::Shorts9x16),
            "custom" | "transcode" | "av1" | "prores" => Some(Self::CustomTranscode),
            "mp3" | "audio-mp3" => Some(Self::AudioOnly(AudioExportFormat::Mp3)),
            "wav" | "audio-wav" => Some(Self::AudioOnly(AudioExportFormat::Wav)),
            "flac" | "audio-flac" => Some(Self::AudioOnly(AudioExportFormat::Flac)),
            "m4a" | "audio-m4a" => Some(Self::AudioOnly(AudioExportFormat::M4a)),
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
            Some(est.max(4096))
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
        ExportPreset::CustomTranscode => {
            let est = lossless_est
                .map(|b| ((b as f64) * 0.72).round() as u64)
                .unwrap_or_else(|| (kept_secs * 500_000.0).round() as u64);
            Some(est.max(8192))
        }
        ExportPreset::AudioOnly(AudioExportFormat::Mp3 | AudioExportFormat::M4a) => {
            Some((kept_secs * 24_000.0).round().max(2048.0) as u64)
        }
        ExportPreset::AudioOnly(AudioExportFormat::Flac) => {
            Some((kept_secs * 110_000.0).round().max(4096.0) as u64)
        }
        ExportPreset::AudioOnly(AudioExportFormat::Wav) => {
            Some((kept_secs * 192_000.0).round().max(4096.0) as u64)
        }
    }
}

/// Target video codec for [`ExportPreset::CustomTranscode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VideoCodecChoice {
    #[default]
    H264,
    Hevc,
    Av1,
    ProRes422,
}

impl VideoCodecChoice {
    pub const ALL: &'static [Self] = &[Self::H264, Self::Hevc, Self::Av1, Self::ProRes422];

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "H.265",
            Self::Av1 => "AV1",
            Self::ProRes422 => "ProRes",
        }
    }

    pub fn preferred_container(self) -> &'static str {
        match self {
            Self::ProRes422 => "mov",
            Self::Av1 => "mkv",
            Self::H264 | Self::Hevc => "mp4",
        }
    }
}

/// Output resolution downscale target (never upscales smaller sources; guarantees even dimensions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ResolutionScale {
    #[default]
    Source,
    P2160,
    P1080,
    P720,
    P480,
}

impl ResolutionScale {
    pub const ALL: &'static [Self] = &[
        Self::Source,
        Self::P2160,
        Self::P1080,
        Self::P720,
        Self::P480,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::P2160 => "4K",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
            Self::P480 => "480p",
        }
    }

    pub fn max_height(self) -> Option<u32> {
        match self {
            Self::Source => None,
            Self::P2160 => Some(2160),
            Self::P1080 => Some(1080),
            Self::P720 => Some(720),
            Self::P480 => Some(480),
        }
    }

    pub fn filter_expr(self) -> Option<String> {
        self.max_height()
            .map(|h| format!("scale=-2:'max(2,trunc(min({h},ih)/2)*2)':flags=lanczos"))
    }
}

/// Custom transcode, color tone-mapping, and fade options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscodeOptions {
    pub codec: VideoCodecChoice,
    /// Quality CRF (`14..=36`; lower = higher quality; default `20`).
    pub crf: u32,
    /// Explicit target bitrate in Mbps (`0` = use CRF mode).
    pub target_bitrate_mbps: u32,
    pub resolution: ResolutionScale,
    /// Converts HDR10/PQ Rec.2020 footage into SDR Rec.709 via `zscale` + Hable `tonemap`.
    pub hdr_to_sdr: bool,
    /// Video & audio fade-in duration in milliseconds (`0` = disabled).
    pub fade_in_ms: u32,
    /// Video & audio fade-out duration in milliseconds (`0` = disabled).
    pub fade_out_ms: u32,
}

impl Default for TranscodeOptions {
    fn default() -> Self {
        Self {
            codec: VideoCodecChoice::H264,
            crf: 20,
            target_bitrate_mbps: 0,
            resolution: ResolutionScale::Source,
            hdr_to_sdr: false,
            fade_in_ms: 0,
            fade_out_ms: 0,
        }
    }
}

impl TranscodeOptions {
    pub fn has_video_post_filters(&self) -> bool {
        self.hdr_to_sdr || self.fade_in_ms > 0 || self.fade_out_ms > 0
    }

    pub fn has_fades(&self) -> bool {
        self.fade_in_ms > 0 || self.fade_out_ms > 0
    }

    pub fn target_bitrate_kbps(&self) -> Option<u32> {
        (self.target_bitrate_mbps > 0).then(|| self.target_bitrate_mbps.clamp(1, 100) * 1000)
    }
}

/// Builds the FFmpeg `-vf` filter chain for HDR→SDR tone-mapping, resolution scaling, and
/// video fade-in/fade-out. Returns `None` if no video filters are needed.
pub fn build_video_transcode_filter(
    opts: &TranscodeOptions,
    include_scale: bool,
    clip_duration: TimestampUs,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if opts.hdr_to_sdr {
        // Stamp BT.2020/PQ frame properties before `zscale` so untagged or HDR10 streams always
        // have a valid libzimg colorspace path through Hable tone-mapping into Rec.709 SDR.
        parts.push(
            "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
                .to_string(),
        );
    }
    if include_scale && let Some(sc) = opts.resolution.filter_expr() {
        parts.push(sc);
    }
    let dur_s = clip_duration.as_secs_f64();
    if dur_s > 0.002 {
        if opts.fade_in_ms > 0 {
            let d = ((opts.fade_in_ms as f64) / 1000.0)
                .min(dur_s * 0.49)
                .max(0.001);
            parts.push(format!("fade=t=in:st=0:d={d:.3}"));
        }
        if opts.fade_out_ms > 0 {
            let d = ((opts.fade_out_ms as f64) / 1000.0)
                .min(dur_s * 0.49)
                .max(0.001);
            let st = (dur_s - d).max(0.0);
            parts.push(format!("fade=t=out:st={st:.3}:d={d:.3}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(","))
    }
}

/// Builds an FFmpeg audio fade filter chain (`afade`) for `fade_in_ms` / `fade_out_ms`.
pub fn build_audio_fade_filter(
    fade_in_ms: u32,
    fade_out_ms: u32,
    clip_duration: TimestampUs,
) -> Option<String> {
    let dur_s = clip_duration.as_secs_f64();
    if dur_s <= 0.002 {
        return None;
    }
    let mut parts = Vec::new();
    if fade_in_ms > 0 {
        let d = ((fade_in_ms as f64) / 1000.0).min(dur_s * 0.49).max(0.001);
        parts.push(format!("afade=t=in:st=0:d={d:.3}"));
    }
    if fade_out_ms > 0 {
        let d = ((fade_out_ms as f64) / 1000.0).min(dur_s * 0.49).max(0.001);
        let st = (dur_s - d).max(0.0);
        parts.push(format!("afade=t=out:st={st:.3}:d={d:.3}"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(","))
    }
}

/// Optional audio export processing: multi-track mixdown (`amix`), per-track dB gain,
/// voice noise reduction (`highpass` + `afftdn`), and EBU R128 loudness normalization (`-14 LUFS`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioProcessingOptions {
    pub mix_audio_tracks: bool,
    pub track_gains_db: BTreeMap<usize, f32>,
    pub voice_denoise: bool,
    pub normalize_lufs: bool,
    pub target_lufs: f32,
}

impl Default for AudioProcessingOptions {
    fn default() -> Self {
        Self {
            mix_audio_tracks: false,
            track_gains_db: BTreeMap::new(),
            voice_denoise: false,
            normalize_lufs: false,
            target_lufs: -14.0,
        }
    }
}

impl AudioProcessingOptions {
    pub fn gain_for_stream(&self, stream_idx: usize) -> f32 {
        self.track_gains_db
            .get(&stream_idx)
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(-24.0, 12.0)
    }

    pub fn is_active(&self, selected_audio_streams: &[usize]) -> bool {
        if selected_audio_streams.is_empty() {
            return false;
        }
        let has_mix = self.mix_audio_tracks && selected_audio_streams.len() >= 2;
        let has_gain = selected_audio_streams
            .iter()
            .any(|&idx| self.gain_for_stream(idx).abs() >= 0.05);
        has_mix || has_gain || self.voice_denoise || self.normalize_lufs
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFilterPlan {
    pub filter_complex: String,
    pub output_pads: Vec<String>,
}

/// Builds an FFmpeg `-filter_complex` audio graph over positional audio tracks `0:a:0..N`
/// (expecting input `0` to contain only the selected audio streams in order matching
/// `selected_audio_source_indices`, used to look up per-stream gains).
pub fn build_audio_filter_plan(
    selected_audio_source_indices: &[usize],
    opts: &AudioProcessingOptions,
) -> Option<AudioFilterPlan> {
    if !opts.is_active(selected_audio_source_indices) {
        return None;
    }
    let target = if opts.target_lufs.is_finite() && opts.target_lufs < -1.0 {
        opts.target_lufs.clamp(-24.0, -8.0)
    } else {
        -14.0
    };
    let mut stages: Vec<String> = Vec::new();
    let count = selected_audio_source_indices.len();

    if opts.mix_audio_tracks && count >= 2 {
        let mut mix_inputs = String::new();
        for (pos, &src_idx) in selected_audio_source_indices.iter().enumerate() {
            let gain = opts.gain_for_stream(src_idx);
            let pad = format!("ag{pos}");
            let mut pre: Vec<String> = Vec::new();
            if opts.voice_denoise {
                pre.push("highpass=f=80,afftdn=nf=-25".to_string());
            }
            if gain.abs() >= 0.05 {
                pre.push(format!("volume={gain:.1}dB"));
            }
            if pre.is_empty() {
                stages.push(format!("[0:a:{pos}]anull[{pad}]"));
            } else {
                stages.push(format!("[0:a:{pos}]{}[{pad}]", pre.join(",")));
            }
            mix_inputs.push_str(&format!("[{pad}]"));
        }
        if opts.normalize_lufs {
            stages.push(format!(
                "{mix_inputs}amix=inputs={count}:duration=longest:dropout_transition=0:normalize=0,loudnorm=I={target:.1}:TP=-1.5:LRA=11,aresample=48000,asetnsamples=n=4096:p=0[aout0]"
            ));
        } else {
            stages.push(format!(
                "{mix_inputs}amix=inputs={count}:duration=longest:dropout_transition=0:normalize=0,alimiter=limit=0.98[aout0]"
            ));
        }
        return Some(AudioFilterPlan {
            filter_complex: stages.join(";"),
            output_pads: vec!["[aout0]".to_string()],
        });
    }

    let mut pads = Vec::with_capacity(count);
    for (pos, &src_idx) in selected_audio_source_indices.iter().enumerate() {
        let gain = opts.gain_for_stream(src_idx);
        let mut chain: Vec<String> = Vec::new();
        if opts.voice_denoise {
            chain.push("highpass=f=80,afftdn=nf=-25".to_string());
        }
        if gain.abs() >= 0.05 {
            chain.push(format!("volume={gain:.1}dB"));
        }
        if opts.normalize_lufs {
            chain.push(format!(
                "loudnorm=I={target:.1}:TP=-1.5:LRA=11,aresample=48000,asetnsamples=n=4096:p=0"
            ));
        }
        if chain.is_empty() {
            chain.push("anull".to_string());
        }
        let out_pad = format!("aout{pos}");
        stages.push(format!("[0:a:{pos}]{}[{out_pad}]", chain.join(",")));
        pads.push(format!("[{out_pad}]"));
    }

    Some(AudioFilterPlan {
        filter_complex: stages.join(";"),
        output_pads: pads,
    })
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

        // Long 30-minute clip hits the 120 kbps video floor and must honestly report > 10 MB.
        let discord_long = estimate_export_bytes(
            Some(500 * 1024 * 1024),
            TimestampUs::from_millis(1_800_000),
            TimestampUs::from_millis(1_800_000),
            ExportPreset::Discord10MB,
        )
        .unwrap();
        assert!(discord_long > 10_000_000);

        assert_eq!(format_bytes_human(512), "512 B");
        assert_eq!(format_bytes_human(512 * 1024), "512 KB");
        assert_eq!(format_bytes_human(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(format_bytes_human(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn test_audio_only_presets_and_amix_loudnorm_filter_plan() {
        assert_eq!(
            ExportPreset::parse_cli("mp3"),
            Some(ExportPreset::AudioOnly(AudioExportFormat::Mp3))
        );
        assert_eq!(
            ExportPreset::parse_cli("flac"),
            Some(ExportPreset::AudioOnly(AudioExportFormat::Flac))
        );
        assert_eq!(
            ExportPreset::AudioOnly(AudioExportFormat::Wav).fixed_extension(),
            Some("wav")
        );

        let mut opts = AudioProcessingOptions {
            mix_audio_tracks: true,
            normalize_lufs: true,
            target_lufs: -14.0,
            ..Default::default()
        };
        opts.track_gains_db.insert(1, 3.0);
        opts.track_gains_db.insert(2, -6.0);

        let plan = build_audio_filter_plan(&[1, 2], &opts).unwrap();
        assert_eq!(plan.output_pads, vec!["[aout0]"]);
        assert!(plan.filter_complex.contains("volume=3.0dB"));
        assert!(plan.filter_complex.contains("volume=-6.0dB"));
        assert!(plan.filter_complex.contains("amix=inputs=2"));
        assert!(plan.filter_complex.contains("loudnorm=I=-14.0"));
        assert!(plan.filter_complex.contains("aresample=48000"));
        assert!(plan.filter_complex.contains("asetnsamples=n=4096:p=0"));

        // Without mixdown, two audio tracks preserve separate output pads.
        opts.mix_audio_tracks = false;
        let split_plan = build_audio_filter_plan(&[1, 2], &opts).unwrap();
        assert_eq!(split_plan.output_pads, vec!["[aout0]", "[aout1]"]);

        // Voice denoise activates audio filter graph even without mixdown or loudnorm.
        let dn = AudioProcessingOptions {
            voice_denoise: true,
            ..Default::default()
        };
        let dn_plan = build_audio_filter_plan(&[1], &dn).unwrap();
        assert!(
            dn_plan
                .filter_complex
                .contains("highpass=f=80,afftdn=nf=-25")
        );
    }

    #[test]
    fn test_custom_transcode_hdr_scale_and_fade_filters() {
        let opts = TranscodeOptions {
            codec: VideoCodecChoice::Av1,
            crf: 26,
            target_bitrate_mbps: 0,
            resolution: ResolutionScale::P720,
            hdr_to_sdr: true,
            fade_in_ms: 500,
            fade_out_ms: 500,
        };
        let vf =
            build_video_transcode_filter(&opts, true, TimestampUs::from_millis(4_000)).unwrap();
        assert!(vf.contains("tonemap=hable"));
        assert!(vf.contains("scale=-2:'max(2,trunc(min(720,ih)/2)*2)'"));
        assert!(vf.contains("fade=t=in:st=0:d=0.500"));
        assert!(vf.contains("fade=t=out:st=3.500:d=0.500"));

        // Short 50ms clip keeps fade-out start strictly inside (0, 0.050s).
        let short_vf =
            build_video_transcode_filter(&opts, false, TimestampUs::from_millis(50)).unwrap();
        let out_st: f64 = short_vf
            .split("fade=t=out:st=")
            .nth(1)
            .unwrap()
            .split(':')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            out_st > 0.0 && out_st < 0.050,
            "got out_st={out_st} in {short_vf}"
        );

        let af = build_audio_fade_filter(500, 500, TimestampUs::from_millis(4_000)).unwrap();
        assert!(af.contains("afade=t=in:st=0:d=0.500"));
        assert!(af.contains("afade=t=out:st=3.500:d=0.500"));
        assert_eq!(
            ExportPreset::parse_cli("custom"),
            Some(ExportPreset::CustomTranscode)
        );
    }
}
