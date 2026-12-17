use crate::theme;
use iced::mouse;
use iced::widget::canvas::{self, Action, Canvas, Event, Frame, Geometry, Path, Stroke};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};
use media_core::{BlurStyle, NormalizedRect, VideoEffects};
use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

const DOUBLE_CLICK_MS: u64 = 380;
const DOUBLE_CLICK_SLOP_PX: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportOverlayMode {
    #[default]
    Off,
    Guide9x16,
    FreeCrop,
    PrivacyBlur,
}

#[derive(Debug, Clone, Copy)]
pub enum CropGuideEvent {
    /// Horizontal pan offset in `[-1.0, 1.0]` (`-1.0` = left edge, `0.0` = centered, `+1.0` = right edge).
    SetShortsOffset(f32),
    /// Sets or clears the normalized freeform crop box.
    SetFreeCrop(Option<NormalizedRect>),
    /// Appends a new privacy blur / pixelate box over the rendered video frame.
    AddBlurRegion(NormalizedRect),
}

#[derive(Default)]
pub struct CropGuideState {
    dragging_9x16: bool,
    drag_start_x: f32,
    drag_start_offset: f32,
    drawing_box: Option<(Point, Point)>,
    last_click: Option<(Instant, Point, ViewportOverlayMode)>,
    last_mode: ViewportOverlayMode,
    static_cache: canvas::Cache,
    last_cache_key: Cell<Option<u64>>,
}

/// Interactive vector overlay supporting:
/// - Draggable 9:16 vertical Shorts/Reels/TikTok safe-zone crop frame
/// - Drag-to-draw freeform video crop box
/// - Drag-to-draw privacy blur / pixelate censorship regions
pub struct CropGuideOverlay<'a, Message> {
    pub mode: ViewportOverlayMode,
    pub video_aspect: f32,
    pub shorts_offset_x: f32,
    pub effects: &'a VideoEffects,
    on_event: Box<dyn Fn(CropGuideEvent) -> Message>,
}

impl<Message> CropGuideOverlay<'_, Message> {
    fn video_rect(&self, bounds: Rectangle) -> Rectangle {
        if bounds.width <= 1.0 || bounds.height <= 1.0 {
            return Rectangle::default();
        }
        let v_aspect = if self.video_aspect.is_finite() && self.video_aspect > 0.05 {
            self.video_aspect
        } else {
            16.0 / 9.0
        };
        let box_aspect = bounds.width / bounds.height;
        let (vid_w, vid_h) = if box_aspect > v_aspect {
            (bounds.height * v_aspect, bounds.height)
        } else {
            (bounds.width, bounds.width / v_aspect)
        };
        let vid_x = (bounds.width - vid_w) * 0.5;
        let vid_y = (bounds.height - vid_h) * 0.5;
        Rectangle {
            x: vid_x,
            y: vid_y,
            width: vid_w,
            height: vid_h,
        }
    }

    fn static_cache_key(&self, dragging_9x16: bool) -> u64 {
        let mut h = DefaultHasher::new();
        (self.mode as u8).hash(&mut h);
        self.video_aspect.to_bits().hash(&mut h);
        self.shorts_offset_x.to_bits().hash(&mut h);
        dragging_9x16.hash(&mut h);
        if let Some(c) = self.effects.crop {
            true.hash(&mut h);
            c.x.to_bits().hash(&mut h);
            c.y.to_bits().hash(&mut h);
            c.w.to_bits().hash(&mut h);
            c.h.to_bits().hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        self.effects.blur_regions.len().hash(&mut h);
        for r in &self.effects.blur_regions {
            (r.style as u8).hash(&mut h);
            r.strength.hash(&mut h);
            r.rect.x.to_bits().hash(&mut h);
            r.rect.y.to_bits().hash(&mut h);
            r.rect.w.to_bits().hash(&mut h);
            r.rect.h.to_bits().hash(&mut h);
        }
        h.finish()
    }

    fn shorts_crop_rect(&self, vid: Rectangle) -> Rectangle {
        let target_aspect = 9.0 / 16.0;
        let (crop_w, crop_h) = if (vid.width / vid.height.max(1.0)) > target_aspect {
            (vid.height * target_aspect, vid.height)
        } else {
            (vid.width, vid.width / target_aspect)
        };
        let frac = (0.5 + self.shorts_offset_x.clamp(-1.0, 1.0) * 0.5).clamp(0.0, 1.0);
        let crop_x = vid.x + (vid.width - crop_w) * frac;
        let crop_y = vid.y + (vid.height - crop_h) * 0.5;
        Rectangle {
            x: crop_x,
            y: crop_y,
            width: crop_w,
            height: crop_h,
        }
    }

    fn point_to_norm(p: Point, vid: Rectangle) -> (f32, f32) {
        let nx = ((p.x - vid.x) / vid.width.max(1.0)).clamp(0.0, 1.0);
        let ny = ((p.y - vid.y) / vid.height.max(1.0)).clamp(0.0, 1.0);
        (nx, ny)
    }

    fn norm_to_rect(r: NormalizedRect, vid: Rectangle) -> Rectangle {
        Rectangle {
            x: vid.x + r.x * vid.width,
            y: vid.y + r.y * vid.height,
            width: r.w * vid.width,
            height: r.h * vid.height,
        }
    }
}

impl<Message> canvas::Program<Message> for CropGuideOverlay<'_, Message> {
    type State = CropGuideState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        if state.last_mode != self.mode {
            let had_active = state.dragging_9x16 || state.drawing_box.is_some();
            state.dragging_9x16 = false;
            state.drawing_box = None;
            state.last_click = None;
            state.last_mode = self.mode;
            if had_active {
                state.static_cache.clear();
            }
        }
        if let Event::Window(iced::window::Event::Unfocused) = event {
            let had_active = state.dragging_9x16 || state.drawing_box.is_some();
            state.dragging_9x16 = false;
            state.drawing_box = None;
            state.last_click = None;
            if had_active {
                state.static_cache.clear();
                return Some(Action::request_redraw());
            }
            return None;
        }
        let vid = self.video_rect(bounds);

        match self.mode {
            ViewportOverlayMode::Off => None,
            ViewportOverlayMode::Guide9x16 => {
                let crop_rect = self.shorts_crop_rect(vid);
                let slack_x = (vid.width - crop_rect.width).max(0.0);
                if slack_x <= 2.0 {
                    state.dragging_9x16 = false;
                    return None;
                }
                match event {
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                        if let Some(pos) = cursor.position_in(bounds)
                            && crop_rect.contains(pos)
                        {
                            let now = Instant::now();
                            if state
                                .last_click
                                .is_some_and(|(prev_at, prev_pos, prev_mode)| {
                                    prev_mode == ViewportOverlayMode::Guide9x16
                                        && now.duration_since(prev_at)
                                            <= Duration::from_millis(DOUBLE_CLICK_MS)
                                        && (pos.x - prev_pos.x).abs() <= DOUBLE_CLICK_SLOP_PX
                                        && (pos.y - prev_pos.y).abs() <= DOUBLE_CLICK_SLOP_PX
                                })
                            {
                                state.last_click = None;
                                state.dragging_9x16 = false;
                                return Some(
                                    Action::publish((self.on_event)(
                                        CropGuideEvent::SetShortsOffset(0.0),
                                    ))
                                    .and_capture(),
                                );
                            }
                            state.last_click = Some((now, pos, ViewportOverlayMode::Guide9x16));
                            state.dragging_9x16 = true;
                            state.drag_start_x = pos.x;
                            state.drag_start_offset = self.shorts_offset_x.clamp(-1.0, 1.0);
                            return Some(Action::request_redraw().and_capture());
                        }
                        None
                    }
                    Event::Mouse(mouse::Event::CursorMoved { .. }) if state.dragging_9x16 => {
                        let pos = cursor.position_from(bounds.position())?;
                        if (pos.x - state.drag_start_x).abs() > DOUBLE_CLICK_SLOP_PX {
                            state.last_click = None;
                        }
                        let delta_offset = (pos.x - state.drag_start_x) / (slack_x * 0.5);
                        let next = (state.drag_start_offset + delta_offset).clamp(-1.0, 1.0);
                        let snapped = if next.abs() < 0.02 { 0.0 } else { next };
                        Some(
                            Action::publish((self.on_event)(CropGuideEvent::SetShortsOffset(
                                snapped,
                            )))
                            .and_capture(),
                        )
                    }
                    Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                        if state.dragging_9x16 =>
                    {
                        state.dragging_9x16 = false;
                        Some(Action::request_redraw().and_capture())
                    }
                    _ => None,
                }
            }
            ViewportOverlayMode::FreeCrop | ViewportOverlayMode::PrivacyBlur => match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                    if let Some(pos) = cursor.position_in(bounds)
                        && vid.contains(pos)
                    {
                        let now = Instant::now();
                        if self.mode == ViewportOverlayMode::FreeCrop
                            && state
                                .last_click
                                .is_some_and(|(prev_at, prev_pos, prev_mode)| {
                                    prev_mode == ViewportOverlayMode::FreeCrop
                                        && now.duration_since(prev_at)
                                            <= Duration::from_millis(DOUBLE_CLICK_MS)
                                        && (pos.x - prev_pos.x).abs() <= DOUBLE_CLICK_SLOP_PX
                                        && (pos.y - prev_pos.y).abs() <= DOUBLE_CLICK_SLOP_PX
                                })
                        {
                            state.last_click = None;
                            state.drawing_box = None;
                            return Some(
                                Action::publish((self.on_event)(CropGuideEvent::SetFreeCrop(None)))
                                    .and_capture(),
                            );
                        }
                        state.last_click = if self.mode == ViewportOverlayMode::FreeCrop {
                            Some((now, pos, ViewportOverlayMode::FreeCrop))
                        } else {
                            None
                        };
                        state.drawing_box = Some((pos, pos));
                        return Some(Action::request_redraw().and_capture());
                    }
                    None
                }
                Event::Mouse(mouse::Event::CursorMoved { .. }) if state.drawing_box.is_some() => {
                    let pos = cursor.position_from(bounds.position())?;
                    if let Some((start, _)) = state.drawing_box {
                        if (pos.x - start.x).abs() > DOUBLE_CLICK_SLOP_PX
                            || (pos.y - start.y).abs() > DOUBLE_CLICK_SLOP_PX
                        {
                            state.last_click = None;
                        }
                        state.drawing_box = Some((start, pos));
                    }
                    Some(Action::request_redraw().and_capture())
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                    if state.drawing_box.is_some() =>
                {
                    if let Some((p0, p1)) = state.drawing_box.take() {
                        let (x0, y0) = Self::point_to_norm(p0, vid);
                        let (x1, y1) = Self::point_to_norm(p1, vid);
                        if let Some(rect) = NormalizedRect::new(x0, y0, x1 - x0, y1 - y0) {
                            let ev = if self.mode == ViewportOverlayMode::FreeCrop {
                                CropGuideEvent::SetFreeCrop(Some(rect))
                            } else {
                                CropGuideEvent::AddBlurRegion(rect)
                            };
                            return Some(Action::publish((self.on_event)(ev)).and_capture());
                        }
                    }
                    Some(Action::request_redraw().and_capture())
                }
                _ => None,
            },
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let vid = self.video_rect(bounds);
        match self.mode {
            ViewportOverlayMode::Off => mouse::Interaction::None,
            ViewportOverlayMode::Guide9x16 => {
                if state.dragging_9x16 {
                    return mouse::Interaction::Grabbing;
                }
                let crop = self.shorts_crop_rect(vid);
                if (vid.width - crop.width) > 2.0
                    && cursor.position_in(bounds).is_some_and(|p| crop.contains(p))
                {
                    mouse::Interaction::Grab
                } else {
                    mouse::Interaction::None
                }
            }
            ViewportOverlayMode::FreeCrop | ViewportOverlayMode::PrivacyBlur => {
                if cursor.position_in(bounds).is_some_and(|p| vid.contains(p)) {
                    mouse::Interaction::Crosshair
                } else {
                    mouse::Interaction::None
                }
            }
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        if bounds.width <= 4.0 || bounds.height <= 4.0 {
            return Vec::new();
        }

        let vid = self.video_rect(bounds);
        let cache_key = self.static_cache_key(state.dragging_9x16);
        if state.last_cache_key.get() != Some(cache_key) {
            state.static_cache.clear();
            state.last_cache_key.set(Some(cache_key));
        }

        let static_geo = state.static_cache.draw(renderer, bounds.size(), |frame| {
            let mask_color = Color::from_rgba(0.02, 0.03, 0.04, 0.62);

            // 1. Always render active privacy blur / pixelate masks whenever present so user sees censored areas live.
            for (idx, region) in self.effects.blur_regions.iter().enumerate() {
                let r = Self::norm_to_rect(region.rect, vid);
                let fill = match region.style {
                    BlurStyle::Gaussian => Color::from_rgba(0.14, 0.17, 0.22, 0.72),
                    BlurStyle::Pixelate => Color::from_rgba(0.18, 0.14, 0.10, 0.76),
                };
                frame.fill_rectangle(Point::new(r.x, r.y), Size::new(r.width, r.height), fill);
                // Batched pixel grid inside Pixelate regions (1 Path per region instead of per-line allocations).
                if region.style == BlurStyle::Pixelate && r.width >= 16.0 && r.height >= 16.0 {
                    let step = 8.0f32;
                    let grid_path = Path::new(|b| {
                        let mut gx = r.x + step;
                        while gx < r.x + r.width {
                            b.move_to(Point::new(gx, r.y));
                            b.line_to(Point::new(gx, r.y + r.height));
                            gx += step;
                        }
                        let mut gy = r.y + step;
                        while gy < r.y + r.height {
                            b.move_to(Point::new(r.x, gy));
                            b.line_to(Point::new(r.x + r.width, gy));
                            gy += step;
                        }
                    });
                    frame.stroke(
                        &grid_path,
                        Stroke::default()
                            .with_color(Color::from_rgba(1.0, 0.76, 0.24, 0.22))
                            .with_width(1.0),
                    );
                }
                frame.stroke_rectangle(
                    Point::new(r.x, r.y),
                    Size::new(r.width, r.height),
                    Stroke::default()
                        .with_color(theme::ACCENT_AMBER)
                        .with_width(1.5),
                );
                if r.width >= 44.0 && r.height >= 18.0 {
                    let tag = format!("{} #{}", region.style.label().to_uppercase(), idx + 1);
                    frame.fill_text(canvas::Text {
                        content: tag,
                        position: Point::new(r.x + 5.0, r.y + 4.0),
                        color: theme::ACCENT_AMBER,
                        size: iced::Pixels(9.0),
                        font: theme::FONT_MONO_SEMIBOLD,
                        ..canvas::Text::default()
                    });
                }
            }

            // 2. Render freeform crop box whenever present (unless 9:16 guide is explicitly covering it).
            if self.mode != ViewportOverlayMode::Guide9x16
                && let Some(crop_norm) = self.effects.crop
            {
                let cr = Self::norm_to_rect(crop_norm, vid);
                draw_outer_mask(frame, vid, cr, mask_color);
                frame.stroke_rectangle(
                    Point::new(cr.x, cr.y),
                    Size::new(cr.width, cr.height),
                    Stroke::default()
                        .with_color(theme::ACCENT_ICE)
                        .with_width(1.75),
                );
                if cr.width >= 96.0 && cr.height >= 22.0 {
                    let badge = format!(
                        "CROP {}%×{}%",
                        (crop_norm.w * 100.0).round() as u32,
                        (crop_norm.h * 100.0).round() as u32
                    );
                    frame.fill_rectangle(
                        Point::new(cr.x + 5.0, cr.y + 5.0),
                        Size::new(92.0, 15.0),
                        Color::from_rgba(0.05, 0.07, 0.10, 0.86),
                    );
                    frame.fill_text(canvas::Text {
                        content: badge,
                        position: Point::new(cr.x + 9.0, cr.y + 7.5),
                        color: theme::ACCENT_ICE,
                        size: iced::Pixels(9.0),
                        font: theme::FONT_MONO_SEMIBOLD,
                        ..canvas::Text::default()
                    });
                }
            }

            // 4. Mode hint pill when FreeCrop or PrivacyBlur is active.
            if matches!(
                self.mode,
                ViewportOverlayMode::FreeCrop | ViewportOverlayMode::PrivacyBlur
            ) && vid.width >= 160.0
                && vid.height >= 40.0
            {
                let (hint_text, hint_color) = if self.mode == ViewportOverlayMode::FreeCrop {
                    (
                        "CROP MODE — Drag box on video (2× click to reset)",
                        theme::ACCENT_ICE,
                    )
                } else {
                    (
                        "BLUR MODE — Drag over faces / secrets to redact",
                        theme::ACCENT_AMBER,
                    )
                };
                let max_pill_w = (vid.width - 12.0).max(40.0);
                let ideal_w = hint_text.chars().count() as f32 * 5.7 + 16.0;
                let w = ideal_w.min(max_pill_w);
                let display_hint = if ideal_w > max_pill_w {
                    let max_chars = ((max_pill_w - 16.0) / 5.7).floor().max(1.0) as usize;
                    let mut s: String = hint_text
                        .chars()
                        .take(max_chars.saturating_sub(1))
                        .collect();
                    s.push('…');
                    s
                } else {
                    hint_text.to_string()
                };
                let hx = vid.x + (vid.width - w) * 0.5;
                let hy = vid.y + 8.0;
                frame.fill_rectangle(
                    Point::new(hx, hy),
                    Size::new(w, 18.0),
                    Color::from_rgba(0.05, 0.07, 0.10, 0.88),
                );
                frame.fill_text(canvas::Text {
                    content: display_hint,
                    position: Point::new(hx + 8.0, hy + 4.0),
                    color: hint_color,
                    size: iced::Pixels(9.5),
                    font: theme::FONT_MONO_SEMIBOLD,
                    ..canvas::Text::default()
                });
            }

            // 5. Render draggable 9:16 vertical Shorts/Reels/TikTok guide when in Guide9x16 mode.
            if self.mode == ViewportOverlayMode::Guide9x16 {
                let crop = self.shorts_crop_rect(vid);
                draw_outer_mask(frame, vid, crop, mask_color);

                frame.stroke_rectangle(
                    Point::new(crop.x, crop.y),
                    Size::new(crop.width, crop.height),
                    Stroke::default()
                        .with_color(Color {
                            a: if state.dragging_9x16 { 1.0 } else { 0.90 },
                            ..theme::ACCENT_TEAL
                        })
                        .with_width(if state.dragging_9x16 { 2.0 } else { 1.5 }),
                );

                let safe_top = crop.y + crop.height * 0.12;
                let safe_bottom = crop.y + crop.height * 0.78;
                let mid_x = crop.x + crop.width * 0.5;
                let mid_y = crop.y + crop.height * 0.5;
                let guides = Path::new(|b| {
                    b.move_to(Point::new(crop.x + 6.0, safe_top));
                    b.line_to(Point::new(crop.x + crop.width - 6.0, safe_top));
                    b.move_to(Point::new(crop.x + 6.0, safe_bottom));
                    b.line_to(Point::new(crop.x + crop.width - 6.0, safe_bottom));
                    b.move_to(Point::new(mid_x - 8.0, mid_y));
                    b.line_to(Point::new(mid_x + 8.0, mid_y));
                    b.move_to(Point::new(mid_x, mid_y - 8.0));
                    b.line_to(Point::new(mid_x, mid_y + 8.0));
                });
                frame.stroke(
                    &guides,
                    Stroke::default()
                        .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.24))
                        .with_width(1.0),
                );

                let off_pct = (self.shorts_offset_x.clamp(-1.0, 1.0) * 100.0).round() as i32;
                let badge_label = if off_pct == 0 {
                    "9:16 SAFE".to_string()
                } else {
                    format!("9:16 {off_pct:+}%")
                };
                let badge_w = (badge_label.chars().count() as f32 * 6.2 + 12.0).max(66.0);
                frame.fill_rectangle(
                    Point::new(crop.x + 6.0, crop.y + 6.0),
                    Size::new(badge_w, 16.0),
                    Color::from_rgba(0.05, 0.07, 0.10, 0.86),
                );
                frame.fill_text(canvas::Text {
                    content: badge_label,
                    position: Point::new(crop.x + 11.0, crop.y + 9.0),
                    color: theme::ACCENT_TEAL,
                    size: iced::Pixels(9.5),
                    font: theme::FONT_MONO_SEMIBOLD,
                    ..canvas::Text::default()
                });

                if (vid.width - crop.width) > 2.0 && crop.width >= 110.0 {
                    let hint_label = if off_pct == 0 {
                        "◄ DRAG PAN ►"
                    } else {
                        "◄ PAN · 2x CENTER ►"
                    };
                    let pill_w =
                        (hint_label.chars().count() as f32 * 5.6 + 12.0).min(crop.width - 12.0);
                    let pill_x = crop.x + (crop.width - pill_w) * 0.5;
                    let pill_y = crop.y + crop.height - 22.0;
                    frame.fill_rectangle(
                        Point::new(pill_x, pill_y),
                        Size::new(pill_w, 15.0),
                        Color::from_rgba(0.05, 0.07, 0.10, 0.80),
                    );
                    frame.fill_text(canvas::Text {
                        content: hint_label.into(),
                        position: Point::new(pill_x + 6.0, pill_y + 2.5),
                        color: Color::from_rgba(0.88, 0.92, 0.96, 0.85),
                        size: iced::Pixels(8.5),
                        font: theme::FONT_MONO_MEDIUM,
                        ..canvas::Text::default()
                    });
                }
            }
        });

        // 3. Render live drag-in-progress rubber-band box dynamically only during FreeCrop / PrivacyBlur drag.
        if matches!(
            self.mode,
            ViewportOverlayMode::FreeCrop | ViewportOverlayMode::PrivacyBlur
        ) && let Some((p0, p1)) = state.drawing_box
        {
            let (x0, y0) = Self::point_to_norm(p0, vid);
            let (x1, y1) = Self::point_to_norm(p1, vid);
            if let Some(norm) = NormalizedRect::new(x0, y0, x1 - x0, y1 - y0) {
                let mut dynamic = Frame::new(renderer, bounds.size());
                let dr = Self::norm_to_rect(norm, vid);
                let color = if self.mode == ViewportOverlayMode::FreeCrop {
                    theme::ACCENT_ICE
                } else {
                    theme::ACCENT_AMBER
                };
                dynamic.fill_rectangle(
                    Point::new(dr.x, dr.y),
                    Size::new(dr.width, dr.height),
                    Color { a: 0.18, ..color },
                );
                dynamic.stroke_rectangle(
                    Point::new(dr.x, dr.y),
                    Size::new(dr.width, dr.height),
                    Stroke::default().with_color(color).with_width(2.0),
                );
                return vec![static_geo, dynamic.into_geometry()];
            }
        }

        vec![static_geo]
    }
}

fn draw_outer_mask(frame: &mut Frame, vid: Rectangle, inner: Rectangle, color: Color) {
    let left_w = (inner.x - vid.x).max(0.0);
    if left_w > 0.5 {
        frame.fill_rectangle(
            Point::new(vid.x, vid.y),
            Size::new(left_w, vid.height),
            color,
        );
    }
    let right_x = inner.x + inner.width;
    let right_w = ((vid.x + vid.width) - right_x).max(0.0);
    if right_w > 0.5 {
        frame.fill_rectangle(
            Point::new(right_x, vid.y),
            Size::new(right_w, vid.height),
            color,
        );
    }
    let top_h = (inner.y - vid.y).max(0.0);
    if top_h > 0.5 {
        frame.fill_rectangle(
            Point::new(inner.x, vid.y),
            Size::new(inner.width, top_h),
            color,
        );
    }
    let bot_y = inner.y + inner.height;
    let bot_h = ((vid.y + vid.height) - bot_y).max(0.0);
    if bot_h > 0.5 {
        frame.fill_rectangle(
            Point::new(inner.x, bot_y),
            Size::new(inner.width, bot_h),
            color,
        );
    }
}

pub fn view<'a, Message: 'static>(
    mode: ViewportOverlayMode,
    video_aspect: f32,
    shorts_offset_x: f32,
    effects: &'a VideoEffects,
    on_event: impl Fn(CropGuideEvent) -> Message + 'static,
) -> Element<'a, Message> {
    Canvas::new(CropGuideOverlay {
        mode,
        video_aspect,
        shorts_offset_x,
        effects,
        on_event: Box::new(on_event),
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}
