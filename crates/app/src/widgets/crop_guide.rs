use crate::theme;
use iced::mouse;
use iced::widget::canvas::{self, Action, Canvas, Event, Frame, Geometry, Path, Stroke};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};
use std::time::{Duration, Instant};

const DOUBLE_CLICK_MS: u64 = 380;

#[derive(Debug, Clone, Copy)]
pub enum CropGuideEvent {
    /// Horizontal pan offset in `[-1.0, 1.0]` (`-1.0` = left edge, `0.0` = centered, `+1.0` = right edge).
    SetShortsOffset(f32),
}

#[derive(Default)]
pub struct CropGuideState {
    dragging: bool,
    drag_start_x: f32,
    drag_start_offset: f32,
    last_click: Option<Instant>,
}

/// Interactive vector overlay drawing a draggable 9:16 vertical Shorts/Reels/TikTok safe-zone
/// crop frame over the rendered video rectangle. Drag horizontally to pan the subject, or
/// double-click inside the 9:16 frame to snap back to dead center.
pub struct CropGuideOverlay<Message> {
    pub video_aspect: f32,
    pub shorts_offset_x: f32,
    on_event: Box<dyn Fn(CropGuideEvent) -> Message>,
}

impl<Message> CropGuideOverlay<Message> {
    fn compute_rects(&self, bounds: Rectangle) -> (Rectangle, Rectangle) {
        let v_aspect = if self.video_aspect.is_finite() && self.video_aspect > 0.05 {
            self.video_aspect
        } else {
            16.0 / 9.0
        };
        let box_aspect = bounds.width / bounds.height.max(1.0);
        let (vid_w, vid_h) = if box_aspect > v_aspect {
            (bounds.height * v_aspect, bounds.height)
        } else {
            (bounds.width, bounds.width / v_aspect)
        };
        let vid_x = (bounds.width - vid_w) * 0.5;
        let vid_y = (bounds.height - vid_h) * 0.5;
        let vid_rect = Rectangle {
            x: vid_x,
            y: vid_y,
            width: vid_w,
            height: vid_h,
        };

        let target_aspect = 9.0 / 16.0;
        let (crop_w, crop_h) = if (vid_w / vid_h.max(1.0)) > target_aspect {
            (vid_h * target_aspect, vid_h)
        } else {
            (vid_w, vid_w / target_aspect)
        };
        let frac = (0.5 + self.shorts_offset_x.clamp(-1.0, 1.0) * 0.5).clamp(0.0, 1.0);
        let crop_x = vid_x + (vid_w - crop_w) * frac;
        let crop_y = vid_y + (vid_h - crop_h) * 0.5;
        let crop_rect = Rectangle {
            x: crop_x,
            y: crop_y,
            width: crop_w,
            height: crop_h,
        };
        (vid_rect, crop_rect)
    }
}

impl<Message> canvas::Program<Message> for CropGuideOverlay<Message> {
    type State = CropGuideState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        if let Event::Window(iced::window::Event::Unfocused) = event {
            state.dragging = false;
            return None;
        }
        let (vid_rect, crop_rect) = self.compute_rects(bounds);
        let slack_x = (vid_rect.width - crop_rect.width).max(0.0);
        if slack_x <= 2.0 {
            state.dragging = false;
            return None;
        }

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_in(bounds)
                    && crop_rect.contains(pos)
                {
                    let now = Instant::now();
                    if state.last_click.is_some_and(|prev| {
                        now.duration_since(prev) <= Duration::from_millis(DOUBLE_CLICK_MS)
                    }) {
                        state.last_click = None;
                        state.dragging = false;
                        return Some(
                            Action::publish((self.on_event)(CropGuideEvent::SetShortsOffset(0.0)))
                                .and_capture(),
                        );
                    }
                    state.last_click = Some(now);
                    state.dragging = true;
                    state.drag_start_x = pos.x;
                    state.drag_start_offset = self.shorts_offset_x.clamp(-1.0, 1.0);
                    return Some(Action::capture());
                }
                None
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.dragging => {
                let pos = cursor.position_from(bounds.position())?;
                let delta_offset = (pos.x - state.drag_start_x) / (slack_x * 0.5);
                let next = (state.drag_start_offset + delta_offset).clamp(-1.0, 1.0);
                // Gentle snap detent within ±2% of dead center.
                let snapped = if next.abs() < 0.02 { 0.0 } else { next };
                Some(
                    Action::publish((self.on_event)(CropGuideEvent::SetShortsOffset(snapped)))
                        .and_capture(),
                )
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.dragging => {
                state.dragging = false;
                Some(Action::capture())
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.dragging {
            return mouse::Interaction::Grabbing;
        }
        let (vid_rect, crop_rect) = self.compute_rects(bounds);
        if (vid_rect.width - crop_rect.width) > 2.0
            && cursor
                .position_in(bounds)
                .is_some_and(|p| crop_rect.contains(p))
        {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::None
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
        let mut frame = Frame::new(renderer, bounds.size());
        if bounds.width <= 4.0 || bounds.height <= 4.0 {
            return vec![frame.into_geometry()];
        }

        let (vid, crop) = self.compute_rects(bounds);
        let mask_color = Color::from_rgba(0.02, 0.03, 0.04, 0.62);

        // Left & right cropped margins (independently sized as user pans left/right).
        let left_w = (crop.x - vid.x).max(0.0);
        if left_w > 0.5 {
            frame.fill_rectangle(
                Point::new(vid.x, vid.y),
                Size::new(left_w, vid.height),
                mask_color,
            );
        }
        let right_x = crop.x + crop.width;
        let right_w = ((vid.x + vid.width) - right_x).max(0.0);
        if right_w > 0.5 {
            frame.fill_rectangle(
                Point::new(right_x, vid.y),
                Size::new(right_w, vid.height),
                mask_color,
            );
        }
        let top_h = (crop.y - vid.y).max(0.0);
        if top_h > 0.5 {
            frame.fill_rectangle(
                Point::new(vid.x, vid.y),
                Size::new(vid.width, top_h),
                mask_color,
            );
            frame.fill_rectangle(
                Point::new(vid.x, crop.y + crop.height),
                Size::new(
                    vid.width,
                    ((vid.y + vid.height) - (crop.y + crop.height)).max(0.0),
                ),
                mask_color,
            );
        }

        // Crisp outer 9:16 crop border (brightens slightly while actively dragging).
        let border = Path::rectangle(
            Point::new(crop.x, crop.y),
            Size::new(crop.width, crop.height),
        );
        frame.stroke(
            &border,
            Stroke::default()
                .with_color(Color {
                    a: if state.dragging { 1.0 } else { 0.90 },
                    ..theme::ACCENT_TEAL
                })
                .with_width(if state.dragging { 2.0 } else { 1.5 }),
        );

        // Inner Shorts/Reels/TikTok UI safe-zone lines (top 12% status/title, bottom 22% captions/HUD).
        let safe_top = crop.y + crop.height * 0.12;
        let safe_bottom = crop.y + crop.height * 0.78;
        let guide_stroke = Stroke::default()
            .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.24))
            .with_width(1.0);
        frame.stroke(
            &Path::line(
                Point::new(crop.x + 6.0, safe_top),
                Point::new(crop.x + crop.width - 6.0, safe_top),
            ),
            guide_stroke,
        );
        frame.stroke(
            &Path::line(
                Point::new(crop.x + 6.0, safe_bottom),
                Point::new(crop.x + crop.width - 6.0, safe_bottom),
            ),
            guide_stroke,
        );

        // Subtle center crosshair for subject framing.
        let mid_x = crop.x + crop.width * 0.5;
        let mid_y = crop.y + crop.height * 0.5;
        frame.stroke(
            &Path::line(
                Point::new(mid_x - 8.0, mid_y),
                Point::new(mid_x + 8.0, mid_y),
            ),
            guide_stroke,
        );
        frame.stroke(
            &Path::line(
                Point::new(mid_x, mid_y - 8.0),
                Point::new(mid_x, mid_y + 8.0),
            ),
            guide_stroke,
        );

        // Top-left label badge showing pan percentage when offset != 0.
        let off_pct = (self.shorts_offset_x.clamp(-1.0, 1.0) * 100.0).round() as i32;
        let badge_label = if off_pct == 0 {
            "9:16 SAFE".to_string()
        } else {
            format!("9:16 {off_pct:+}%")
        };
        let badge_w = (badge_label.len() as f32 * 6.2 + 12.0).max(66.0);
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

        // Subtle drag affordance pill at the top center when horizontally pannable.
        if (vid.width - crop.width) > 2.0 && crop.width >= 110.0 {
            let hint_label = if off_pct == 0 {
                "◄ DRAG PAN ►"
            } else {
                "◄ PAN · 2x CENTER ►"
            };
            let pill_w = (hint_label.len() as f32 * 5.6 + 12.0).min(crop.width - 12.0);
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

        vec![frame.into_geometry()]
    }
}

pub fn view<'a, Message: 'static>(
    video_aspect: f32,
    shorts_offset_x: f32,
    on_event: impl Fn(CropGuideEvent) -> Message + 'static,
) -> Element<'a, Message> {
    Canvas::new(CropGuideOverlay {
        video_aspect,
        shorts_offset_x,
        on_event: Box::new(on_event),
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}
