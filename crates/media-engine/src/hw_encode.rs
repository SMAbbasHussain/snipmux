use crate::discovery::{ToolPaths, configure_command};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

static CACHED_HW_ENCODERS: OnceLock<Mutex<Option<DetectedHwEncoders>>> = OnceLock::new();

fn hw_cache_lock() -> &'static Mutex<Option<DetectedHwEncoders>> {
    CACHED_HW_ENCODERS.get_or_init(|| Mutex::new(None))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HwEncodeBackend {
    Nvenc,
    Qsv,
    Amf,
    VideoToolbox,
    #[default]
    Cpu,
}

impl HwEncodeBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVENC",
            Self::Qsv => "QSV",
            Self::Amf => "AMF",
            Self::VideoToolbox => "VideoToolbox",
            Self::Cpu => "CPU",
        }
    }

    pub fn h264_codec(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::Qsv => "h264_qsv",
            Self::Amf => "h264_amf",
            Self::VideoToolbox => "h264_videotoolbox",
            Self::Cpu => "libx264",
        }
    }

    pub fn hevc_codec(self) -> &'static str {
        match self {
            Self::Nvenc => "hevc_nvenc",
            Self::Qsv => "hevc_qsv",
            Self::Amf => "hevc_amf",
            Self::VideoToolbox => "hevc_videotoolbox",
            Self::Cpu => "libx265",
        }
    }

    pub fn av1_codec(self, cpu_fallback: CpuAv1Encoder) -> &'static str {
        match self {
            Self::Nvenc => "av1_nvenc",
            Self::Qsv => "av1_qsv",
            Self::Amf => "av1_amf",
            Self::VideoToolbox | Self::Cpu => cpu_fallback.codec(),
        }
    }

    pub fn is_gpu(self) -> bool {
        self != Self::Cpu
    }
}

/// Available software AV1 encoder discovered from `ffmpeg -encoders`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuAv1Encoder {
    #[default]
    LibSvtAv1,
    LibAomAv1,
}

impl CpuAv1Encoder {
    pub fn codec(self) -> &'static str {
        match self {
            Self::LibSvtAv1 => "libsvtav1",
            Self::LibAomAv1 => "libaom-av1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DetectedHwEncoders {
    pub h264: HwEncodeBackend,
    pub hevc: HwEncodeBackend,
    pub av1: HwEncodeBackend,
    pub cpu_av1: CpuAv1Encoder,
}

impl DetectedHwEncoders {
    pub fn has_gpu(&self) -> bool {
        self.h264.is_gpu() || self.hevc.is_gpu() || self.av1.is_gpu()
    }

    pub fn summary_badge(&self) -> String {
        if self.h264.is_gpu() {
            self.h264.label().to_string()
        } else if self.hevc.is_gpu() {
            self.hevc.label().to_string()
        } else if self.av1.is_gpu() {
            self.av1.label().to_string()
        } else {
            "CPU".to_string()
        }
    }
}

/// Probes & 1-frame-validates available GPU H.264 / HEVC / AV1 hardware encoders via FFmpeg,
/// serializing concurrent callers and caching verified results process-wide without permanently
/// poisoning the cache on transient timeouts.
pub async fn detect_hw_encoders(tools: &ToolPaths) -> DetectedHwEncoders {
    let mut guard = hw_cache_lock().lock().await;
    if let Some(cached) = *guard {
        return cached;
    }
    let Some(detected) = probe_hw_encoders_uncached(tools).await else {
        // Transient `ffmpeg -encoders` failure/timeout: fall back to CPU for this call without
        // permanently poisoning the process-wide cache.
        return DetectedHwEncoders::default();
    };
    *guard = Some(detected);
    detected
}

async fn probe_hw_encoders_uncached(tools: &ToolPaths) -> Option<DetectedHwEncoders> {
    let mut list_cmd = configure_command(&tools.ffmpeg);
    list_cmd
        .args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let encoder_list = match tokio::time::timeout(Duration::from_secs(4), list_cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => return None,
    };

    let cpu_av1 = if encoder_list.contains("libsvtav1") {
        CpuAv1Encoder::LibSvtAv1
    } else {
        CpuAv1Encoder::LibAomAv1
    };

    let candidates: &[HwEncodeBackend] = if cfg!(target_os = "macos") {
        &[HwEncodeBackend::VideoToolbox]
    } else if cfg!(windows) {
        &[
            HwEncodeBackend::Nvenc,
            HwEncodeBackend::Qsv,
            HwEncodeBackend::Amf,
        ]
    } else {
        &[HwEncodeBackend::Nvenc, HwEncodeBackend::Qsv]
    };

    // Probe vendor backends concurrently (typically 1x latency instead of up to 9x sequential).
    // If a vendor's H.264 probe fails (GPU/driver absent), skip its HEVC/AV1 probes immediately.
    let mut set: JoinSet<(usize, HwEncodeBackend, bool, bool, bool)> = JoinSet::new();
    for (priority, &backend) in candidates.iter().enumerate() {
        let tools_c = tools.clone();
        let has_h264 = encoder_list.contains(backend.h264_codec());
        let has_hevc = encoder_list.contains(backend.hevc_codec());
        let has_av1 = backend != HwEncodeBackend::VideoToolbox
            && encoder_list.contains(backend.av1_codec(cpu_av1));

        set.spawn(async move {
            let h264_ok = if has_h264 {
                validate_single_frame_encoder(&tools_c, backend.h264_codec()).await
            } else {
                false
            };
            if !h264_ok {
                return (priority, backend, false, false, false);
            }
            let (hevc_ok, av1_ok) = tokio::join!(
                async {
                    if has_hevc {
                        validate_single_frame_encoder(&tools_c, backend.hevc_codec()).await
                    } else {
                        false
                    }
                },
                async {
                    if has_av1 {
                        validate_single_frame_encoder(&tools_c, backend.av1_codec(cpu_av1)).await
                    } else {
                        false
                    }
                }
            );
            (priority, backend, h264_ok, hevc_ok, av1_ok)
        });
    }

    let mut results: Vec<(usize, HwEncodeBackend, bool, bool, bool)> =
        Vec::with_capacity(candidates.len());
    while let Some(joined) = set.join_next().await {
        if let Ok(item) = joined {
            results.push(item);
        }
    }
    results.sort_by_key(|(prio, ..)| *prio);

    let h264 = results
        .iter()
        .find(|(_, _, ok, _, _)| *ok)
        .map(|(_, b, ..)| *b)
        .unwrap_or(HwEncodeBackend::Cpu);
    let hevc = results
        .iter()
        .find(|(_, _, _, ok, _)| *ok)
        .map(|(_, b, ..)| *b)
        .unwrap_or(HwEncodeBackend::Cpu);
    let av1 = results
        .iter()
        .find(|(_, _, _, _, ok)| *ok)
        .map(|(_, b, ..)| *b)
        .unwrap_or(HwEncodeBackend::Cpu);

    let res = DetectedHwEncoders {
        h264,
        hevc,
        av1,
        cpu_av1,
    };
    tracing::info!(
        h264 = res.h264.h264_codec(),
        hevc = res.hevc.hevc_codec(),
        av1 = res.av1.av1_codec(res.cpu_av1),
        "probed hardware video encoders"
    );
    Some(res)
}

async fn validate_single_frame_encoder(tools: &ToolPaths, codec: &str) -> bool {
    let mut cmd = configure_command(&tools.ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=black:s=256x144:d=0.1:r=25",
        "-frames:v",
        "1",
        "-pix_fmt",
        "yuv420p",
        "-c:v",
        codec,
        "-f",
        "null",
        "-",
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    matches!(
        tokio::time::timeout(Duration::from_secs(3), cmd.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

fn videotoolbox_quality_from_crf(crf: u32) -> String {
    // VideoToolbox `-q:v` scales 1..=100 where higher = higher quality (inverse of CRF).
    100u32
        .saturating_sub(crf.saturating_mul(2))
        .clamp(35, 85)
        .to_string()
}

/// Generates FFmpeg video encoder arguments for H.264 on either a verified GPU backend or CPU `libx264`.
pub fn build_h264_encode_args(
    backend: HwEncodeBackend,
    crf: u32,
    target_bitrate_kbps: Option<u32>,
) -> Vec<String> {
    let mut args = vec!["-c:v".to_string(), backend.h264_codec().to_string()];
    if let Some(kbps) = target_bitrate_kbps {
        let max_kbps = (kbps * 11 / 10).max(kbps + 32);
        let buf_kbps = kbps * 2;
        match backend {
            HwEncodeBackend::Nvenc => args.extend(["-preset".into(), "p4".into()]),
            HwEncodeBackend::Qsv => args.extend(["-preset".into(), "fast".into()]),
            HwEncodeBackend::Amf => args.extend(["-quality".into(), "balanced".into()]),
            HwEncodeBackend::VideoToolbox => {}
            HwEncodeBackend::Cpu => args.extend(["-preset".into(), "fast".into()]),
        }
        args.extend([
            "-b:v".into(),
            format!("{kbps}k"),
            "-maxrate".into(),
            format!("{max_kbps}k"),
            "-bufsize".into(),
            format!("{buf_kbps}k"),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ]);
        return args;
    }

    let clamped = crf.clamp(14, 34);
    let q = clamped.to_string();
    match backend {
        HwEncodeBackend::Nvenc => {
            // NVENC CQ requires `-rc vbr -b:v 0`; without it FFmpeg defaults to a ~2 Mbps bitrate cap.
            args.extend([
                "-preset".into(),
                "p4".into(),
                "-rc".into(),
                "vbr".into(),
                "-cq".into(),
                q,
                "-b:v".into(),
                "0".into(),
            ]);
        }
        HwEncodeBackend::Qsv => {
            args.extend(["-preset".into(), "fast".into(), "-global_quality".into(), q]);
        }
        HwEncodeBackend::Amf => {
            args.extend([
                "-quality".into(),
                "balanced".into(),
                "-rc".into(),
                "cqp".into(),
                "-qp_i".into(),
                q.clone(),
                "-qp_p".into(),
                q,
            ]);
        }
        HwEncodeBackend::VideoToolbox => {
            args.extend(["-q:v".into(), videotoolbox_quality_from_crf(clamped)]);
        }
        HwEncodeBackend::Cpu => {
            args.extend(["-crf".into(), q, "-preset".into(), "fast".into()]);
        }
    }
    args.extend(["-pix_fmt".into(), "yuv420p".into()]);
    args
}

/// Generates FFmpeg video encoder arguments for HEVC/H.265 on a verified GPU backend or CPU `libx265`.
pub fn build_hevc_encode_args(backend: HwEncodeBackend, crf: u32) -> Vec<String> {
    build_hevc_encode_args_with_bitrate(backend, crf, None)
}

/// Generates FFmpeg video encoder arguments for HEVC/H.265 with optional explicit target bitrate.
pub fn build_hevc_encode_args_with_bitrate(
    backend: HwEncodeBackend,
    crf: u32,
    target_bitrate_kbps: Option<u32>,
) -> Vec<String> {
    let mut args = vec!["-c:v".to_string(), backend.hevc_codec().to_string()];
    if let Some(kbps) = target_bitrate_kbps {
        let max_kbps = (kbps * 11 / 10).max(kbps + 32);
        let buf_kbps = kbps * 2;
        match backend {
            HwEncodeBackend::Nvenc => args.extend(["-preset".into(), "p4".into()]),
            HwEncodeBackend::Qsv => args.extend(["-preset".into(), "fast".into()]),
            HwEncodeBackend::Amf => args.extend(["-quality".into(), "balanced".into()]),
            HwEncodeBackend::VideoToolbox => {}
            HwEncodeBackend::Cpu => args.extend(["-preset".into(), "fast".into()]),
        }
        args.extend([
            "-b:v".into(),
            format!("{kbps}k"),
            "-maxrate".into(),
            format!("{max_kbps}k"),
            "-bufsize".into(),
            format!("{buf_kbps}k"),
            "-tag:v".into(),
            "hvc1".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ]);
        return args;
    }

    let clamped = crf.clamp(16, 36);
    let q = clamped.to_string();
    match backend {
        HwEncodeBackend::Nvenc => {
            args.extend([
                "-preset".into(),
                "p4".into(),
                "-rc".into(),
                "vbr".into(),
                "-cq".into(),
                q,
                "-b:v".into(),
                "0".into(),
            ]);
        }
        HwEncodeBackend::Qsv => {
            args.extend(["-preset".into(), "fast".into(), "-global_quality".into(), q]);
        }
        HwEncodeBackend::Amf => {
            args.extend([
                "-quality".into(),
                "balanced".into(),
                "-rc".into(),
                "cqp".into(),
                "-qp_i".into(),
                q.clone(),
                "-qp_p".into(),
                q,
            ]);
        }
        HwEncodeBackend::VideoToolbox => {
            args.extend(["-q:v".into(), videotoolbox_quality_from_crf(clamped)]);
        }
        HwEncodeBackend::Cpu => {
            args.extend(["-crf".into(), q, "-preset".into(), "fast".into()]);
        }
    }
    args.extend([
        "-tag:v".into(),
        "hvc1".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
    ]);
    args
}

/// Generates FFmpeg video encoder arguments for AV1 on GPU (`av1_nvenc`/`av1_qsv`/`av1_amf`)
/// or CPU (`libsvtav1` / `libaom-av1`).
pub fn build_av1_encode_args(
    backend: HwEncodeBackend,
    cpu_fallback: CpuAv1Encoder,
    crf: u32,
    target_bitrate_kbps: Option<u32>,
) -> Vec<String> {
    let codec = backend.av1_codec(cpu_fallback);
    let mut args = vec!["-c:v".to_string(), codec.to_string()];
    if let Some(kbps) = target_bitrate_kbps {
        let max_kbps = (kbps * 11 / 10).max(kbps + 32);
        let buf_kbps = kbps * 2;
        match backend {
            HwEncodeBackend::Nvenc => args.extend(["-preset".into(), "p4".into()]),
            HwEncodeBackend::Qsv => args.extend(["-preset".into(), "fast".into()]),
            HwEncodeBackend::Amf => args.extend(["-quality".into(), "balanced".into()]),
            HwEncodeBackend::VideoToolbox | HwEncodeBackend::Cpu => match cpu_fallback {
                CpuAv1Encoder::LibSvtAv1 => args.extend(["-preset".into(), "8".into()]),
                CpuAv1Encoder::LibAomAv1 => {
                    args.extend(["-cpu-used".into(), "8".into(), "-row-mt".into(), "1".into()])
                }
            },
        }
        args.extend([
            "-b:v".into(),
            format!("{kbps}k"),
            "-maxrate".into(),
            format!("{max_kbps}k"),
            "-bufsize".into(),
            format!("{buf_kbps}k"),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ]);
        return args;
    }

    let q = crf.clamp(18, 42).to_string();
    match backend {
        HwEncodeBackend::Nvenc => args.extend([
            "-preset".into(),
            "p4".into(),
            "-rc".into(),
            "vbr".into(),
            "-cq".into(),
            q,
            "-b:v".into(),
            "0".into(),
        ]),
        HwEncodeBackend::Qsv => {
            args.extend(["-preset".into(), "fast".into(), "-global_quality".into(), q])
        }
        HwEncodeBackend::Amf => args.extend([
            "-quality".into(),
            "balanced".into(),
            "-rc".into(),
            "cqp".into(),
            "-qp_i".into(),
            q.clone(),
            "-qp_p".into(),
            q,
        ]),
        HwEncodeBackend::VideoToolbox | HwEncodeBackend::Cpu => match cpu_fallback {
            CpuAv1Encoder::LibSvtAv1 => {
                args.extend(["-crf".into(), q, "-preset".into(), "8".into()])
            }
            CpuAv1Encoder::LibAomAv1 => args.extend([
                "-crf".into(),
                q,
                "-b:v".into(),
                "0".into(),
                "-cpu-used".into(),
                "8".into(),
                "-row-mt".into(),
                "1".into(),
            ]),
        },
    }
    args.extend(["-pix_fmt".into(), "yuv420p".into()]);
    args
}

/// Generates FFmpeg video encoder arguments for Apple ProRes 422 (editing intermediate).
pub fn build_prores_encode_args() -> Vec<String> {
    vec![
        "-c:v".into(),
        "prores_ks".into(),
        "-profile:v".into(),
        "2".into(),
        "-vendor".into(),
        "apl0".into(),
        "-pix_fmt".into(),
        "yuv422p10le".into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hw_encode_arg_builders_for_all_backends() {
        let nv = build_h264_encode_args(HwEncodeBackend::Nvenc, 19, None);
        assert!(nv.contains(&"h264_nvenc".to_string()));
        assert!(nv.contains(&"-rc".to_string()));
        assert!(nv.contains(&"vbr".to_string()));
        assert!(nv.contains(&"-cq".to_string()));
        assert!(nv.contains(&"-b:v".to_string()));

        let qsv = build_h264_encode_args(HwEncodeBackend::Qsv, 19, Some(2_500));
        assert!(qsv.contains(&"h264_qsv".to_string()));
        assert!(qsv.contains(&"2500k".to_string()));

        let amf = build_hevc_encode_args(HwEncodeBackend::Amf, 24);
        assert!(amf.contains(&"hevc_amf".to_string()));
        assert!(amf.contains(&"hvc1".to_string()));

        let hevc_br = build_hevc_encode_args_with_bitrate(HwEncodeBackend::Cpu, 24, Some(4_000));
        assert!(hevc_br.contains(&"libx265".to_string()));
        assert!(hevc_br.contains(&"4000k".to_string()));
        assert!(!hevc_br.contains(&"-crf".to_string()));

        let vt_hi = build_h264_encode_args(HwEncodeBackend::VideoToolbox, 16, None);
        let vt_lo = build_h264_encode_args(HwEncodeBackend::VideoToolbox, 32, None);
        assert_ne!(vt_hi, vt_lo, "VideoToolbox must reflect requested CRF");

        let av1_only = DetectedHwEncoders {
            av1: HwEncodeBackend::Nvenc,
            ..Default::default()
        };
        assert_eq!(av1_only.summary_badge(), "NVENC");

        let cpu = build_hevc_encode_args(HwEncodeBackend::Cpu, 24);
        assert!(cpu.contains(&"libx265".to_string()));
        assert!(cpu.contains(&"-crf".to_string()));
    }

    #[tokio::test]
    async fn test_detect_hw_encoders_returns_valid_codecs() {
        let tools = ToolPaths::discover(None).expect("ffmpeg must be installed");
        let detected = detect_hw_encoders(&tools).await;
        assert!(!detected.h264.h264_codec().is_empty());
        assert!(!detected.hevc.hevc_codec().is_empty());
        assert!(!detected.summary_badge().is_empty());
        // Second call hits cache instantaneously.
        let cached = detect_hw_encoders(&tools).await;
        assert_eq!(detected, cached);
    }
}
