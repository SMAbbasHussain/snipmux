use crate::theme;
use iced::mouse;
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

/// Lightweight vector overlay drawing a 9:16 vertical Shorts/Reels/TikTok safe-zone crop frame
/// centered over the rendered video rectangle (never intercepts pointer events).
pub struct CropGuideOverlay {
    pub video_aspect: f32,
}

impl<Message> canvas::Program<Message> for CropGuideOverlay {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        if bounds.width <= 4.0 || bounds.height <= 4.0 {
            return vec![frame.into_geometry()];
        }

        // Compute the letterboxed video display rect matching VideoViewport's aspect-fit shader.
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

        // 9:16 centered crop box inside the rendered video rectangle.
        let target_aspect = 9.0 / 16.0;
        let (crop_w, crop_h) = if (vid_w / vid_h) > target_aspect {
            (vid_h * target_aspect, vid_h)
        } else {
            (vid_w, vid_w / target_aspect)
        };
        let crop_x = vid_x + (vid_w - crop_w) * 0.5;
        let crop_y = vid_y + (vid_h - crop_h) * 0.5;

        // Shade cropped-out side/top/bottom margins semi-transparently.
        let mask_color = Color::from_rgba(0.02, 0.03, 0.04, 0.62);
        if crop_x > vid_x + 0.5 {
            let side_w = crop_x - vid_x;
            frame.fill_rectangle(
                Point::new(vid_x, vid_y),
                Size::new(side_w, vid_h),
                mask_color,
            );
            frame.fill_rectangle(
                Point::new(crop_x + crop_w, vid_y),
                Size::new(side_w, vid_h),
                mask_color,
            );
        }
        if crop_y > vid_y + 0.5 {
            let bar_h = crop_y - vid_y;
            frame.fill_rectangle(
                Point::new(vid_x, vid_y),
                Size::new(vid_w, bar_h),
                mask_color,
            );
            frame.fill_rectangle(
                Point::new(vid_x, crop_y + crop_h),
                Size::new(vid_w, bar_h),
                mask_color,
            );
        }

        // Crisp outer 9:16 crop border.
        let border = Path::rectangle(Point::new(crop_x, crop_y), Size::new(crop_w, crop_h));
        frame.stroke(
            &border,
            Stroke::default()
                .with_color(Color {
                    a: 0.90,
                    ..theme::ACCENT_TEAL
                })
                .with_width(1.5),
        );

        // Inner Shorts/Reels/TikTok UI safe-zone lines (top 12% status/title, bottom 22% captions/HUD).
        let safe_top = crop_y + crop_h * 0.12;
        let safe_bottom = crop_y + crop_h * 0.78;
        let guide_stroke = Stroke::default()
            .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.24))
            .with_width(1.0);
        frame.stroke(
            &Path::line(
                Point::new(crop_x + 6.0, safe_top),
                Point::new(crop_x + crop_w - 6.0, safe_top),
            ),
            guide_stroke,
        );
        frame.stroke(
            &Path::line(
                Point::new(crop_x + 6.0, safe_bottom),
                Point::new(crop_x + crop_w - 6.0, safe_bottom),
            ),
            guide_stroke,
        );

        // Subtle center vertical axis tick for subject framing.
        let mid_x = crop_x + crop_w * 0.5;
        let mid_y = crop_y + crop_h * 0.5;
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

        // Crisp corner label inside the top-left of the 9:16 box.
        frame.fill_rectangle(
            Point::new(crop_x + 6.0, crop_y + 6.0),
            Size::new(66.0, 16.0),
            Color::from_rgba(0.05, 0.07, 0.10, 0.84),
        );
        frame.fill_text(canvas::Text {
            content: "9:16 SAFE".into(),
            position: Point::new(crop_x + 11.0, crop_y + 9.0),
            color: theme::ACCENT_TEAL,
            size: iced::Pixels(9.5),
            font: theme::FONT_MONO_SEMIBOLD,
            ..canvas::Text::default()
        });

        vec![frame.into_geometry()]
    }
}

pub fn view<'a, Message: 'a>(video_aspect: f32) -> Element<'a, Message> {
    Canvas::new(CropGuideOverlay { video_aspect })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}
