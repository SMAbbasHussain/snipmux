use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Normalized rectangle over a video frame (`x, y, w, h` in `0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NormalizedRect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Option<Self> {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            return None;
        }
        let x1 = x.clamp(0.0, 1.0);
        let y1 = y.clamp(0.0, 1.0);
        let x2 = (x + w).clamp(0.0, 1.0);
        let y2 = (y + h).clamp(0.0, 1.0);
        let (left, right) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
        let (top, bottom) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
        let rw = right - left;
        let rh = bottom - top;
        if rw < 0.02 || rh < 0.02 {
            return None;
        }
        Some(Self {
            x: left,
            y: top,
            w: rw,
            h: rh,
        })
    }

    /// Converts normalized coordinates into even-aligned `(x, y, w, h)` pixel bounds
    /// strictly inside `(src_w, src_h)` for safe `yuv420p` H.264/HEVC encoding.
    pub fn to_even_pixels(&self, src_w: u32, src_h: u32) -> Option<(u32, u32, u32, u32)> {
        if src_w < 4
            || src_h < 4
            || !self.x.is_finite()
            || !self.y.is_finite()
            || !self.w.is_finite()
            || !self.h.is_finite()
        {
            return None;
        }
        let max_w = src_w & !1;
        let max_h = src_h & !1;
        let mut x = ((self.x.clamp(0.0, 1.0) * max_w as f32).round() as u32) & !1;
        let mut y = ((self.y.clamp(0.0, 1.0) * max_h as f32).round() as u32) & !1;
        x = x.min(max_w.saturating_sub(2));
        y = y.min(max_h.saturating_sub(2));

        let avail_w = max_w.saturating_sub(x);
        let avail_h = max_h.saturating_sub(y);
        let w = (((self.w.clamp(0.0, 1.0) * max_w as f32).round() as u32) & !1)
            .clamp(2, avail_w.max(2));
        let h = (((self.h.clamp(0.0, 1.0) * max_h as f32).round() as u32) & !1)
            .clamp(2, avail_h.max(2));
        if w < 2 || h < 2 || x + w > src_w || y + h > src_h {
            return None;
        }
        Some((x, y, w, h))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BlurStyle {
    #[default]
    Gaussian,
    Pixelate,
}

impl BlurStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Gaussian => "Blur",
            Self::Pixelate => "Pixelate",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Gaussian => Self::Pixelate,
            Self::Pixelate => Self::Gaussian,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BlurRegion {
    pub rect: NormalizedRect,
    pub style: BlurStyle,
    /// Blur radius (Gaussian) or mosaic block size (Pixelate), clamped safely during filter build.
    pub strength: u32,
}

/// Optional visual frame processing applied during export: freeform crop box and/or privacy blur masks.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct VideoEffects {
    pub crop: Option<NormalizedRect>,
    pub blur_regions: Vec<BlurRegion>,
}

impl VideoEffects {
    pub fn is_empty(&self) -> bool {
        self.crop.is_none() && self.blur_regions.is_empty()
    }

    pub fn clear(&mut self) {
        self.crop = None;
        self.blur_regions.clear();
    }
}

/// Builds an FFmpeg `-filter_complex` string targeting output pad `[vfx]` for privacy blurs
/// followed by optional freeform cropping, or `None` when no visual effects are active.
pub fn build_video_fx_filter_complex(src_w: u32, src_h: u32, fx: &VideoEffects) -> Option<String> {
    if fx.is_empty() || src_w < 4 || src_h < 4 {
        return None;
    }

    let mut stages: Vec<String> = Vec::new();
    let mut current_pad = "0:v:0".to_string();

    for (idx, region) in fx.blur_regions.iter().enumerate() {
        let Some((rx, ry, rw, rh)) = region.rect.to_even_pixels(src_w, src_h) else {
            continue;
        };
        if rw < 4 || rh < 4 {
            continue;
        }
        let base_pad = format!("vbase{idx}");
        let patch_pad = format!("vpatch{idx}");
        let fx_pad = format!("vblur{idx}");
        let next_pad = format!("vstep{idx}");

        stages.push(format!("[{current_pad}]split=2[{base_pad}][{patch_pad}]"));
        match region.style {
            BlurStyle::Gaussian => {
                // FFmpeg `boxblur` requires radius <= min(chroma_w, chroma_h) / 2 (chroma is half size in yuv420p).
                let max_safe_r = (rw.min(rh) / 4).max(1);
                let radius = region.strength.clamp(2, 24).min(max_safe_r);
                stages.push(format!(
                    "[{patch_pad}]crop={rw}:{rh}:{rx}:{ry},boxblur={radius}:1[{fx_pad}]"
                ));
            }
            BlurStyle::Pixelate => {
                let block = region.strength.clamp(6, 36);
                let pw = (rw / block).max(2);
                let ph = (rh / block).max(2);
                stages.push(format!(
                    "[{patch_pad}]crop={rw}:{rh}:{rx}:{ry},scale={pw}:{ph}:flags=area,scale={rw}:{rh}:flags=neighbor[{fx_pad}]"
                ));
            }
        }
        stages.push(format!(
            "[{base_pad}][{fx_pad}]overlay={rx}:{ry}[{next_pad}]"
        ));
        current_pad = next_pad;
    }

    if let Some(crop) = fx.crop
        && let Some((cx, cy, cw, ch)) = crop.to_even_pixels(src_w, src_h)
    {
        stages.push(format!("[{current_pad}]crop={cw}:{ch}:{cx}:{cy}[vfx]"));
    } else if stages.is_empty() {
        return None;
    } else {
        stages.push(format!("[{current_pad}]null[vfx]"));
    }

    Some(stages.join(";"))
}

/// Anchor corner for a PNG / image watermark overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WatermarkCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
    Center,
}

impl WatermarkCorner {
    pub const ALL: &'static [Self] = &[
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
        Self::Center,
    ];

    pub fn short_label(self) -> &'static str {
        match self {
            Self::TopLeft => "TL",
            Self::TopRight => "TR",
            Self::BottomLeft => "BL",
            Self::BottomRight => "BR",
            Self::Center => "Ctr",
        }
    }
}

fn default_wm_scale() -> u8 {
    16
}

fn default_wm_opacity() -> f32 {
    0.85
}

fn default_wm_margin() -> u16 {
    24
}

/// Optional PNG/image logo watermark composited over exported video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatermarkConfig {
    pub image_path: PathBuf,
    #[serde(default)]
    pub corner: WatermarkCorner,
    /// Watermark width as a percentage of video width (`6..=40`, default `16`).
    #[serde(default = "default_wm_scale")]
    pub scale_pct: u8,
    /// Alpha opacity multiplier (`0.15..=1.0`, default `0.85`).
    #[serde(default = "default_wm_opacity")]
    pub opacity: f32,
    /// Inset from frame edges in pixels (`8..=120`, default `24`).
    #[serde(default = "default_wm_margin")]
    pub margin_px: u16,
}

impl WatermarkConfig {
    pub fn from_path(image_path: PathBuf) -> Self {
        Self {
            image_path,
            corner: WatermarkCorner::BottomRight,
            scale_pct: default_wm_scale(),
            opacity: default_wm_opacity(),
            margin_px: default_wm_margin(),
        }
    }

    pub fn display_name(&self) -> String {
        self.image_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("logo.png")
            .to_string()
    }
}

/// Builds an FFmpeg `-filter_complex` string that composites input `1:v` (PNG/image logo)
/// over base video `0:v` at `[vout]`, scaling proportionally to video width and applying opacity.
pub fn build_watermark_filter_complex(cfg: &WatermarkConfig) -> String {
    let frac = (cfg.scale_pct.clamp(6, 40) as f32) / 100.0;
    let op = if cfg.opacity.is_finite() {
        cfg.opacity.clamp(0.15, 1.0)
    } else {
        0.85
    };
    let m = cfg.margin_px.clamp(8, 120);
    let (ox, oy) = match cfg.corner {
        WatermarkCorner::TopLeft => (format!("{m}"), format!("{m}")),
        WatermarkCorner::TopRight => (format!("W-w-{m}"), format!("{m}")),
        WatermarkCorner::BottomLeft => (format!("{m}"), format!("H-h-{m}")),
        WatermarkCorner::BottomRight => (format!("W-w-{m}"), format!("H-h-{m}")),
        WatermarkCorner::Center => ("(W-w)/2".to_string(), "(H-h)/2".to_string()),
    };
    format!(
        "[1:v]format=rgba,colorchannelmixer=aa={op:.2}[wm_a];[wm_a][0:v]scale2ref=w='max(16,trunc(main_w*{frac:.3}/2)*2)':h='max(2,trunc(ow/dar/2)*2)'[wm_s][base];[base][wm_s]overlay={ox}:{oy}:format=auto[vout]"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalized_rect_even_pixels_and_clamping() {
        let r = NormalizedRect::new(0.1, 0.2, 0.5, 0.5).unwrap();
        let (x, y, w, h) = r.to_even_pixels(1920, 1080).unwrap();
        assert_eq!(x % 2, 0);
        assert_eq!(y % 2, 0);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(x + w <= 1920);
        assert!(y + h <= 1080);

        // Inverted drag coordinates normalize cleanly.
        let rev = NormalizedRect::new(0.8, 0.7, -0.3, -0.2).unwrap();
        assert!((rev.x - 0.5).abs() < 0.001);
        assert!((rev.w - 0.3).abs() < 0.001);

        // Tiny accidental click (< 2% width) is ignored.
        assert!(NormalizedRect::new(0.5, 0.5, 0.005, 0.1).is_none());
    }

    #[test]
    fn test_video_fx_filter_complex_gaussian_pixelate_and_crop() {
        let fx = VideoEffects {
            crop: NormalizedRect::new(0.1, 0.1, 0.8, 0.8),
            blur_regions: vec![
                BlurRegion {
                    rect: NormalizedRect::new(0.05, 0.05, 0.1, 0.1).unwrap(),
                    style: BlurStyle::Gaussian,
                    strength: 20,
                },
                BlurRegion {
                    rect: NormalizedRect::new(0.5, 0.5, 0.2, 0.2).unwrap(),
                    style: BlurStyle::Pixelate,
                    strength: 14,
                },
            ],
        };
        let graph = build_video_fx_filter_complex(640, 360, &fx).unwrap();
        assert!(graph.contains("boxblur="));
        assert!(graph.contains("flags=neighbor"));
        assert!(graph.contains("overlay="));
        assert!(graph.ends_with("[vfx]"));

        // Tiny blur region clamps radius safely so FFmpeg boxblur never overflows chroma plane.
        let tiny_fx = VideoEffects {
            crop: None,
            blur_regions: vec![BlurRegion {
                rect: NormalizedRect::new(0.0, 0.0, 0.05, 0.05).unwrap(),
                style: BlurStyle::Gaussian,
                strength: 24,
            }],
        };
        let tiny_graph = build_video_fx_filter_complex(160, 120, &tiny_fx).unwrap();
        assert!(tiny_graph.contains("boxblur=1:1"));

        // Watermark filtergraph scales proportionally with opacity & corner coordinates.
        let wm = WatermarkConfig {
            image_path: PathBuf::from("brand.png"),
            corner: WatermarkCorner::TopRight,
            scale_pct: 20,
            opacity: 0.75,
            margin_px: 18,
        };
        let wm_graph = build_watermark_filter_complex(&wm);
        assert!(wm_graph.contains("colorchannelmixer=aa=0.75"));
        assert!(wm_graph.contains("main_w*0.200"));
        assert!(wm_graph.contains("ow/dar"));
        assert!(!wm_graph.contains("ow/mdar"));
        assert!(wm_graph.contains("overlay=W-w-18:18:format=auto[vout]"));
    }
}
