use crate::theme;
use iced::mouse;
use iced::widget::canvas::{self, Action, Canvas, Frame, Geometry, Path, Stroke, Text};
use iced::{Color, Element, Event, Font, Length, Point, Rectangle, Renderer, Size, Theme};
use media_core::{
    Chapter, CutList, KeyframeIndex, PeakPyramid, SnapMode, SubtitleTrack, TimeRange, TimestampUs,
};
use std::collections::HashSet;
use std::sync::Arc;

const RULER_HEIGHT: f32 = 26.0;
const SUBTITLE_LANE_HEIGHT: f32 = 38.0;
const HANDLE_HIT_PX: f32 = 9.0;
const CUE_HANDLE_HIT_PX: f32 = 7.0;

#[derive(Debug, Clone)]
pub enum TimelineEvent {
    Scrub(TimestampUs),
    BeginSegmentDrag(u64),
    MoveSegmentStart { id: u64, time: TimestampUs },
    MoveSegmentEnd { id: u64, time: TimestampUs },
    SelectCue { id: u64, jump_to: TimestampUs },
    BeginCueDrag { id: u64, jump_to: TimestampUs },
    MoveCueStart { id: u64, time: TimestampUs },
    MoveCueEnd { id: u64, time: TimestampUs },
    Zoom { factor: f64, anchor: TimestampUs },
    Pan { delta_us: i64 },
}

#[derive(Debug, Default)]
pub struct TimelineInteractionState {
    drag: Option<DragKind>,
    last_pan_x: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
enum DragKind {
    Playhead,
    SegmentIn(u64),
    SegmentOut(u64),
    CueStart(u64),
    CueEnd(u64),
    Pan,
}

pub struct TimelineCanvas<'a> {
    pub duration: TimestampUs,
    pub view_start: TimestampUs,
    pub view_end: TimestampUs,
    pub playhead: TimestampUs,
    pub cut_list: &'a CutList,
    pub keyframes: &'a KeyframeIndex,
    pub chapters: &'a [Chapter],
    pub snap_mode: SnapMode,
    pub waveform: Option<&'a Arc<PeakPyramid>>,
    pub subtitles: Option<&'a SubtitleTrack>,
    pub subtitle_issue_ids: &'a HashSet<u64>,
    pub static_cache: &'a canvas::Cache,
}

impl<'a> TimelineCanvas<'a> {
    pub fn view<Message>(
        self,
        on_event: impl Fn(TimelineEvent) -> Message + 'static,
    ) -> Element<'a, Message>
    where
        Message: 'static,
    {
        Canvas::new(TimelineProgram {
            data: self,
            on_event: Box::new(on_event),
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn time_to_x(&self, t: TimestampUs, width: f32) -> f32 {
        let span = (self.view_end.0 - self.view_start.0).max(1) as f64;
        let frac = (t.0 - self.view_start.0) as f64 / span;
        (frac * width as f64) as f32
    }

    fn x_to_time(&self, x: f32, width: f32) -> TimestampUs {
        let span = (self.view_end.0 - self.view_start.0).max(1) as f64;
        let frac = (x / width.max(1.0)).clamp(0.0, 1.0) as f64;
        let us = self.view_start.0 + (frac * span).round() as i64;
        TimestampUs(us).clamp(TimestampUs::ZERO, self.duration.max(TimestampUs::ZERO))
    }

    fn has_subtitle_lane(&self) -> bool {
        self.subtitles.is_some_and(|t| !t.is_empty())
    }

    fn subtitle_lane_top(&self, height: f32) -> f32 {
        if self.has_subtitle_lane() {
            (height - SUBTITLE_LANE_HEIGHT).max(RULER_HEIGHT + 24.0)
        } else {
            height
        }
    }

    fn hit_test_cue_handle(&self, pos: Point, width: f32, height: f32) -> Option<DragKind> {
        let track = self.subtitles?;
        if track.is_empty() {
            return None;
        }
        let sub_top = self.subtitle_lane_top(height);
        if pos.y < sub_top {
            return None;
        }
        let active_id = track.active_cue_id();
        let visible = track.cues_in_window(self.view_start, self.view_end);
        let ordered = visible
            .iter()
            .filter(|c| Some(c.id) == active_id)
            .chain(visible.iter().filter(|c| Some(c.id) != active_id));
        for cue in ordered {
            if cue.end < self.view_start || cue.start > self.view_end {
                continue;
            }
            let x0 = self.time_to_x(cue.start, width);
            let x1 = self.time_to_x(cue.end, width);
            let d0 = if (0.0..=width).contains(&x0) {
                (pos.x - x0).abs()
            } else {
                f32::INFINITY
            };
            let d1 = if (0.0..=width).contains(&x1) {
                (pos.x - x1).abs()
            } else {
                f32::INFINITY
            };
            if d0 <= CUE_HANDLE_HIT_PX || d1 <= CUE_HANDLE_HIT_PX {
                return Some(if d0 <= d1 {
                    DragKind::CueStart(cue.id)
                } else {
                    DragKind::CueEnd(cue.id)
                });
            }
        }
        None
    }

    fn hit_test_cue_body(&self, pos: Point, width: f32, height: f32) -> Option<(u64, TimestampUs)> {
        let track = self.subtitles?;
        if track.is_empty() {
            return None;
        }
        let sub_top = self.subtitle_lane_top(height);
        if pos.y < sub_top {
            return None;
        }
        for cue in track.cues_in_window(self.view_start, self.view_end) {
            if cue.end < self.view_start || cue.start > self.view_end {
                continue;
            }
            let x0 = self.time_to_x(cue.start, width);
            let x1 = self.time_to_x(cue.end, width);
            if pos.x >= x0 && pos.x <= x1 {
                return Some((cue.id, cue.start));
            }
        }
        None
    }

    fn hit_test_handle(&self, pos: Point, width: f32, height: f32) -> Option<DragKind> {
        if pos.y < RULER_HEIGHT || pos.y >= self.subtitle_lane_top(height) {
            return None;
        }
        // Prefer active enabled segment handles first; ignore hidden handles on disabled segments.
        let active_id = self.cut_list.active_segment_id();
        let ordered = self
            .cut_list
            .segments()
            .iter()
            .filter(|s| s.enabled && Some(s.id) == active_id)
            .chain(
                self.cut_list
                    .segments()
                    .iter()
                    .filter(|s| s.enabled && Some(s.id) != active_id),
            );
        for seg in ordered {
            let x_in = self.time_to_x(seg.start, width);
            let x_out = self.time_to_x(seg.end, width);
            let d_in = if (0.0..=width).contains(&x_in) {
                (pos.x - x_in).abs()
            } else {
                f32::INFINITY
            };
            let d_out = if (0.0..=width).contains(&x_out) {
                (pos.x - x_out).abs()
            } else {
                f32::INFINITY
            };
            if d_in <= HANDLE_HIT_PX || d_out <= HANDLE_HIT_PX {
                return Some(if d_in <= d_out {
                    DragKind::SegmentIn(seg.id)
                } else {
                    DragKind::SegmentOut(seg.id)
                });
            }
        }
        None
    }
}

struct TimelineProgram<'a, Message> {
    data: TimelineCanvas<'a>,
    on_event: Box<dyn Fn(TimelineEvent) -> Message>,
}

impl<Message> canvas::Program<Message> for TimelineProgram<'_, Message> {
    type State = TimelineInteractionState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        if let Event::Window(iced::window::Event::Unfocused) = event {
            state.drag = None;
            state.last_pan_x = None;
            return None;
        }
        let Event::Mouse(mouse_event) = event else {
            return None;
        };

        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let pos = cursor.position_in(bounds)?;
                if let Some(cue_drag) =
                    self.data
                        .hit_test_cue_handle(pos, bounds.width, bounds.height)
                {
                    state.drag = Some(cue_drag);
                    let (id, is_end) = match cue_drag {
                        DragKind::CueStart(id) => (id, false),
                        DragKind::CueEnd(id) => (id, true),
                        _ => unreachable!(),
                    };
                    let jump_to = self
                        .data
                        .subtitles
                        .and_then(|t| t.cues().iter().find(|c| c.id == id))
                        .map(|c| if is_end { c.end } else { c.start })
                        .unwrap_or(self.data.playhead);
                    return Some(
                        Action::publish((self.on_event)(TimelineEvent::BeginCueDrag {
                            id,
                            jump_to,
                        }))
                        .and_capture(),
                    );
                }
                if let Some((cue_id, cue_start)) =
                    self.data
                        .hit_test_cue_body(pos, bounds.width, bounds.height)
                {
                    return Some(
                        Action::publish((self.on_event)(TimelineEvent::SelectCue {
                            id: cue_id,
                            jump_to: cue_start,
                        }))
                        .and_capture(),
                    );
                }
                if let Some(handle_drag) =
                    self.data.hit_test_handle(pos, bounds.width, bounds.height)
                {
                    state.drag = Some(handle_drag);
                    let id = match handle_drag {
                        DragKind::SegmentIn(id) | DragKind::SegmentOut(id) => id,
                        _ => unreachable!(),
                    };
                    return Some(
                        Action::publish((self.on_event)(TimelineEvent::BeginSegmentDrag(id)))
                            .and_capture(),
                    );
                }
                state.drag = Some(DragKind::Playhead);
                let t = self.data.x_to_time(pos.x, bounds.width);
                Some(Action::publish((self.on_event)(TimelineEvent::Scrub(t))).and_capture())
            }
            mouse::Event::ButtonPressed(mouse::Button::Middle) => {
                let pos = cursor.position_in(bounds)?;
                state.drag = Some(DragKind::Pan);
                state.last_pan_x = Some(pos.x);
                Some(Action::capture())
            }
            mouse::Event::ButtonReleased(mouse::Button::Left | mouse::Button::Middle) => {
                if state.drag.is_some() {
                    state.drag = None;
                    state.last_pan_x = None;
                    return Some(Action::capture());
                }
                None
            }
            mouse::Event::CursorMoved { .. } => {
                let drag = state.drag?;
                let pos = cursor.position()?;
                let local_x = (pos.x - bounds.x).clamp(0.0, bounds.width);
                match drag {
                    DragKind::Playhead => {
                        let t = self.data.x_to_time(local_x, bounds.width);
                        Some(
                            Action::publish((self.on_event)(TimelineEvent::Scrub(t))).and_capture(),
                        )
                    }
                    DragKind::SegmentIn(id) => {
                        let t = self.data.x_to_time(local_x, bounds.width);
                        Some(
                            Action::publish((self.on_event)(TimelineEvent::MoveSegmentStart {
                                id,
                                time: t,
                            }))
                            .and_capture(),
                        )
                    }
                    DragKind::SegmentOut(id) => {
                        let t = self.data.x_to_time(local_x, bounds.width);
                        Some(
                            Action::publish((self.on_event)(TimelineEvent::MoveSegmentEnd {
                                id,
                                time: t,
                            }))
                            .and_capture(),
                        )
                    }
                    DragKind::CueStart(id) => {
                        let t = self.data.x_to_time(local_x, bounds.width);
                        Some(
                            Action::publish((self.on_event)(TimelineEvent::MoveCueStart {
                                id,
                                time: t,
                            }))
                            .and_capture(),
                        )
                    }
                    DragKind::CueEnd(id) => {
                        let t = self.data.x_to_time(local_x, bounds.width);
                        Some(
                            Action::publish((self.on_event)(TimelineEvent::MoveCueEnd {
                                id,
                                time: t,
                            }))
                            .and_capture(),
                        )
                    }
                    DragKind::Pan => {
                        let raw_x = pos.x - bounds.x;
                        let prev = state.last_pan_x.unwrap_or(raw_x);
                        let dx = raw_x - prev;
                        state.last_pan_x = Some(raw_x);
                        let span = (self.data.view_end.0 - self.data.view_start.0).max(1) as f64;
                        let delta_us =
                            (-(dx as f64) / bounds.width.max(1.0) as f64 * span).round() as i64;
                        Some(
                            Action::publish((self.on_event)(TimelineEvent::Pan { delta_us }))
                                .and_capture(),
                        )
                    }
                }
            }
            mouse::Event::WheelScrolled { delta } => {
                let pos = cursor.position_in(bounds)?;
                let (dx, dy) = match *delta {
                    mouse::ScrollDelta::Lines { x, y } => (x, y),
                    mouse::ScrollDelta::Pixels { x, y } => (x / 40.0, y / 40.0),
                };
                if dx.abs() > dy.abs() && dx.abs() > 0.01 {
                    let span = (self.data.view_end.0 - self.data.view_start.0).max(1) as f64;
                    let delta_us = (-dx as f64 * 0.12 * span).round() as i64;
                    return Some(
                        Action::publish((self.on_event)(TimelineEvent::Pan { delta_us }))
                            .and_capture(),
                    );
                }
                if dy.abs() > 0.01 {
                    let factor = if dy > 0.0 { 0.78 } else { 1.28 };
                    let anchor = self.data.x_to_time(pos.x, bounds.width);
                    return Some(
                        Action::publish((self.on_event)(TimelineEvent::Zoom { factor, anchor }))
                            .and_capture(),
                    );
                }
                None
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let w = bounds.width;
        let h = bounds.height;
        let track_top = RULER_HEIGHT;
        let sub_top = self.data.subtitle_lane_top(h);
        let track_h = (sub_top - track_top).max(1.0);

        // Layer 1 (Cached): background, ruler, 1,600-bar waveform, segments, keyframes, chapters,
        // and subtitle cue lane. Reused directly across 60fps playback and playhead scrubbing;
        // `canvas::Cache` auto-invalidates on resize and is cleared by `LoadedSession` on data edits.
        let static_geo = self
            .data
            .static_cache
            .draw(renderer, bounds.size(), |frame| {
                // Background
                frame.fill_rectangle(Point::ORIGIN, bounds.size(), theme::BG_CANVAS);
                frame.fill_rectangle(Point::ORIGIN, Size::new(w, RULER_HEIGHT), theme::BG_PANEL);

                // Ruler border
                frame.stroke(
                    &Path::line(Point::new(0.0, track_top), Point::new(w, track_top)),
                    Stroke::default()
                        .with_color(theme::BORDER_SUBTLE)
                        .with_width(1.0),
                );

                let span_us = (self.data.view_end.0 - self.data.view_start.0).max(1);

                // 1. Adaptive Time Ruler Ticks
                draw_ruler(frame, &self.data, w, span_us);

                // 2. Audio Waveform (Multi-LOD PeakPyramid)
                if let Some(pyramid) = self.data.waveform
                    && let Some(range) = TimeRange::new(self.data.view_start, self.data.view_end)
                {
                    let cols = (w.round() as usize).clamp(16, 1600);
                    let peaks = pyramid.query_peaks(range, cols);
                    let col_w = w / cols as f32;
                    let mid_y = track_top + track_h * 0.54;
                    let max_amp = track_h * 0.36;

                    // Subtle waveform center axis
                    frame.stroke(
                        &Path::line(Point::new(0.0, mid_y), Point::new(w, mid_y)),
                        Stroke::default()
                            .with_color(Color::from_rgba(0.22, 0.28, 0.36, 0.45))
                            .with_width(1.0),
                    );

                    let bar_color = Color::from_rgba(0.22, 0.74, 0.97, 0.55);
                    for (i, b) in peaks.iter().enumerate() {
                        let top = mid_y - b.max_f32() * max_amp;
                        let bot = mid_y - b.min_f32() * max_amp;
                        let bar_h = (bot - top).max(1.0);
                        frame.fill_rectangle(
                            Point::new(i as f32 * col_w, top),
                            Size::new((col_w - 0.35).max(1.0), bar_h),
                            bar_color,
                        );
                    }
                }

                // 3. Segments (Keep vs Cut shading + Draggable In/Out Handles)
                let effective = self
                    .data
                    .cut_list
                    .effective_cut_ranges(self.data.keyframes, self.data.snap_mode);
                let active_id = self.data.cut_list.active_segment_id();

                for seg in self.data.cut_list.segments() {
                    let x0 = self.data.time_to_x(seg.start, w).clamp(0.0, w);
                    let x1 = self.data.time_to_x(seg.end, w).clamp(0.0, w);
                    if x1 <= x0 {
                        continue;
                    }
                    let is_active = Some(seg.id) == active_id;

                    let fill = if seg.enabled {
                        if is_active {
                            Color::from_rgba(0.176, 0.831, 0.749, 0.16)
                        } else {
                            Color::from_rgba(0.176, 0.831, 0.749, 0.08)
                        }
                    } else {
                        Color::from_rgba(0.03, 0.04, 0.06, 0.62)
                    };

                    frame.fill_rectangle(
                        Point::new(x0, track_top + 1.0),
                        Size::new(x1 - x0, track_h - 2.0),
                        fill,
                    );

                    if seg.enabled {
                        let edge_color = if is_active {
                            theme::ACCENT_CYAN
                        } else {
                            Color::from_rgba(0.176, 0.831, 0.749, 0.55)
                        };
                        // Top keep rail
                        frame.fill_rectangle(
                            Point::new(x0, track_top + 1.0),
                            Size::new(x1 - x0, if is_active { 3.5 } else { 2.0 }),
                            edge_color,
                        );

                        // In/Out grab handles
                        let handle_w = if is_active { 4.5 } else { 2.5 };
                        frame.fill_rectangle(
                            Point::new(x0, track_top + 1.0),
                            Size::new(handle_w, track_h - 2.0),
                            edge_color,
                        );
                        frame.fill_rectangle(
                            Point::new((x1 - handle_w).max(x0), track_top + 1.0),
                            Size::new(handle_w, track_h - 2.0),
                            edge_color,
                        );

                        // Segment label chip if wide enough
                        if x1 - x0 > 72.0 {
                            frame.fill_text(Text {
                                content: seg.label.clone(),
                                position: Point::new(x0 + 9.0, track_top + 8.0),
                                color: if is_active {
                                    theme::TEXT_PRIMARY
                                } else {
                                    theme::TEXT_MUTED
                                },
                                size: 11.0.into(),
                                font: Font::DEFAULT,
                                ..Text::default()
                            });
                        }

                        // Draw amber snapped-keyframe guide if Previous/NearestKeyframe shifted the in-point.
                        if let Some(eff) = effective.iter().find(|e| e.source_id == seg.id)
                            && eff.snapped_delta_us != 0
                        {
                            let snap_x = self.data.time_to_x(eff.effective_start, w).clamp(0.0, w);
                            frame.stroke(
                                &Path::line(
                                    Point::new(snap_x, track_top),
                                    Point::new(snap_x, sub_top),
                                ),
                                Stroke::default()
                                    .with_color(Color::from_rgba(0.961, 0.620, 0.043, 0.75))
                                    .with_width(1.5),
                            );
                        }
                    }
                }

                // 4. Keyframe Amber Tick Markers, Chapter Markers & Subtitle Cue Lane
                draw_keyframes(frame, &self.data, w, track_top);
                draw_chapters(frame, &self.data, w, track_top, sub_top);
                if let Some(sub_track) = self.data.subtitles
                    && !sub_track.is_empty()
                {
                    draw_subtitle_lane(frame, &self.data, sub_track, w, sub_top, h);
                }
            });

        // Layer 2 (Dynamic overlay): hover crosshair + razor coral playhead only (~6 primitives).
        let mut overlay = Frame::new(renderer, bounds.size());

        // 5. Hover Cursor Hairline & Timecode (anchored above the subtitle lane so cues stay unobstructed)
        if let Some(pos) = cursor.position_in(bounds) {
            let hover_t = self.data.x_to_time(pos.x, w);
            overlay.stroke(
                &Path::line(Point::new(pos.x, track_top), Point::new(pos.x, h)),
                Stroke::default()
                    .with_color(Color::from_rgba(0.90, 0.93, 0.96, 0.25))
                    .with_width(1.0),
            );
            let label = hover_t.format_hms_ms();
            let tooltip_w = 94.0;
            let tooltip_y = (sub_top - 20.0).max(track_top + 2.0);
            let text_x = if pos.x + tooltip_w + 6.0 > w {
                (pos.x - tooltip_w - 4.0).max(4.0)
            } else {
                pos.x + 6.0
            };
            overlay.fill_rectangle(
                Point::new(text_x - 3.0, tooltip_y),
                Size::new(tooltip_w, 16.0),
                Color::from_rgba(0.07, 0.09, 0.12, 0.88),
            );
            overlay.fill_text(Text {
                content: label,
                position: Point::new(text_x, tooltip_y + 2.0),
                color: theme::TEXT_PRIMARY,
                size: 10.5.into(),
                font: Font::MONOSPACE,
                ..Text::default()
            });
        }

        // 6. Razor Coral Playhead
        let ph_x = self.data.time_to_x(self.data.playhead, w);
        if ph_x >= -2.0 && ph_x <= w + 2.0 {
            overlay.stroke(
                &Path::line(Point::new(ph_x, 0.0), Point::new(ph_x, h)),
                Stroke::default()
                    .with_color(theme::ACCENT_CORAL)
                    .with_width(2.0),
            );
            // Playhead top cap triangle
            let cap = Path::new(|b| {
                b.move_to(Point::new(ph_x - 6.0, 0.0));
                b.line_to(Point::new(ph_x + 6.0, 0.0));
                b.line_to(Point::new(ph_x + 6.0, 7.0));
                b.line_to(Point::new(ph_x, 13.0));
                b.line_to(Point::new(ph_x - 6.0, 7.0));
                b.close();
            });
            overlay.fill(&cap, theme::ACCENT_CORAL);
        }

        vec![static_geo, overlay.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if let Some(drag) = state.drag {
            return match drag {
                DragKind::SegmentIn(_)
                | DragKind::SegmentOut(_)
                | DragKind::CueStart(_)
                | DragKind::CueEnd(_) => mouse::Interaction::ResizingHorizontally,
                DragKind::Pan => mouse::Interaction::Grabbing,
                DragKind::Playhead => mouse::Interaction::Grabbing,
            };
        }
        if let Some(pos) = cursor.position_in(bounds) {
            if self
                .data
                .hit_test_cue_handle(pos, bounds.width, bounds.height)
                .is_some()
                || self
                    .data
                    .hit_test_handle(pos, bounds.width, bounds.height)
                    .is_some()
            {
                return mouse::Interaction::ResizingHorizontally;
            }
            return mouse::Interaction::Pointer;
        }
        mouse::Interaction::default()
    }
}

fn draw_ruler(frame: &mut Frame, data: &TimelineCanvas<'_>, w: f32, span_us: i64) {
    let target_ticks = (w / 110.0).max(2.0) as f64;
    let raw_step = span_us as f64 / target_ticks;
    let nice_steps_us: &[i64] = &[
        100_000,
        250_000,
        500_000,
        1_000_000,
        2_000_000,
        5_000_000,
        10_000_000,
        15_000_000,
        30_000_000,
        60_000_000,
        120_000_000,
        300_000_000,
        600_000_000,
        1_800_000_000,
        3_600_000_000,
    ];
    let step = nice_steps_us
        .iter()
        .copied()
        .find(|&s| s as f64 >= raw_step)
        .unwrap_or(3_600_000_000);

    let first_tick = ((data.view_start.0 + step - 1) / step) * step;
    let mut t = first_tick.max(0);
    while t <= data.view_end.0 {
        let x = data.time_to_x(TimestampUs(t), w);
        frame.stroke(
            &Path::line(
                Point::new(x, RULER_HEIGHT - 8.0),
                Point::new(x, RULER_HEIGHT),
            ),
            Stroke::default()
                .with_color(theme::BORDER_STRONG)
                .with_width(1.0),
        );
        frame.fill_text(Text {
            content: format_ruler_label(TimestampUs(t), step < 1_000_000),
            position: Point::new(x + 4.0, 5.0),
            color: theme::TEXT_MUTED,
            size: 10.5.into(),
            font: Font::MONOSPACE,
            ..Text::default()
        });
        t = t.saturating_add(step);
    }
}

fn draw_keyframes(frame: &mut Frame, data: &TimelineCanvas<'_>, w: f32, track_top: f32) {
    let kfs = data.keyframes.as_slice();
    if kfs.is_empty() {
        return;
    }
    let start_idx = kfs.partition_point(|&t| t < data.view_start);
    let end_idx = kfs.partition_point(|&t| t <= data.view_end);
    let visible_count = end_idx.saturating_sub(start_idx);
    if visible_count == 0 {
        return;
    }
    // Avoid overdraw if zoomed out across thousands of keyframes; stride cleanly.
    let stride = (visible_count / 240).max(1);
    let color = Color::from_rgba(0.961, 0.620, 0.043, 0.82);

    for &kf in kfs[start_idx..end_idx].iter().step_by(stride) {
        let x = data.time_to_x(kf, w);
        frame.fill_rectangle(
            Point::new(x - 1.0, track_top + 1.0),
            Size::new(2.0, 8.0),
            color,
        );
    }
}

fn draw_chapters(frame: &mut Frame, data: &TimelineCanvas<'_>, w: f32, track_top: f32, h: f32) {
    if data.chapters.is_empty() {
        return;
    }
    let marker_color = Color::from_rgba(0.655, 0.545, 0.980, 0.72); // subtle violet
    for ch in data.chapters {
        if ch.start < data.view_start || ch.start > data.view_end {
            continue;
        }
        let x = data.time_to_x(ch.start, w);
        frame.stroke(
            &Path::line(Point::new(x, track_top), Point::new(x, h)),
            Stroke::default().with_color(marker_color).with_width(1.2),
        );
        if x + 48.0 < w {
            frame.fill_text(Text {
                content: ch.title.clone(),
                position: Point::new(x + 4.0, track_top + 22.0),
                color: Color::from_rgba(0.769, 0.710, 0.992, 0.85),
                size: 10.0.into(),
                font: Font::DEFAULT,
                ..Text::default()
            });
        }
    }
}

fn draw_subtitle_lane(
    frame: &mut Frame,
    data: &TimelineCanvas<'_>,
    track: &SubtitleTrack,
    w: f32,
    sub_top: f32,
    h: f32,
) {
    let lane_h = (h - sub_top).max(1.0);
    frame.fill_rectangle(
        Point::new(0.0, sub_top),
        Size::new(w, lane_h),
        Color::from_rgb(0.042, 0.052, 0.068),
    );
    frame.stroke(
        &Path::line(Point::new(0.0, sub_top), Point::new(w, sub_top)),
        Stroke::default()
            .with_color(theme::BORDER_SUBTLE)
            .with_width(1.0),
    );

    let active_id = track.active_cue_id();
    let pad_y = 5.0;
    let pill_h = (lane_h - pad_y * 2.0).max(10.0);

    for cue in track.cues_in_window(data.view_start, data.view_end) {
        if cue.end < data.view_start || cue.start > data.view_end {
            continue;
        }
        let x0 = data.time_to_x(cue.start, w).clamp(0.0, w);
        let x1 = data.time_to_x(cue.end, w).clamp(0.0, w);
        let pill_w = (x1 - x0).max(2.0);
        let is_active = Some(cue.id) == active_id;
        let has_issue = data.subtitle_issue_ids.contains(&cue.id);

        let fill = if is_active {
            Color::from_rgba(0.220, 0.741, 0.973, 0.30)
        } else if has_issue {
            Color::from_rgba(0.961, 0.620, 0.043, 0.22)
        } else {
            Color::from_rgba(0.220, 0.741, 0.973, 0.14)
        };
        let border = if has_issue {
            theme::ACCENT_AMBER
        } else if is_active {
            theme::ACCENT_CYAN
        } else {
            Color::from_rgba(0.220, 0.741, 0.973, 0.65)
        };

        frame.fill_rectangle(
            Point::new(x0, sub_top + pad_y),
            Size::new(pill_w, pill_h),
            fill,
        );
        // Left & right draggable edge bars
        let handle_w: f32 = if is_active { 3.5 } else { 2.0 };
        frame.fill_rectangle(
            Point::new(x0, sub_top + pad_y),
            Size::new(handle_w.min(pill_w), pill_h),
            border,
        );
        if pill_w > handle_w * 2.0 {
            frame.fill_rectangle(
                Point::new(x1 - handle_w, sub_top + pad_y),
                Size::new(handle_w, pill_h),
                border,
            );
        }
        frame.stroke(
            &Path::rectangle(Point::new(x0, sub_top + pad_y), Size::new(pill_w, pill_h)),
            Stroke::default().with_color(border).with_width(1.0),
        );

        if pill_w > 34.0 {
            let max_chars = ((pill_w - 12.0) / 6.2).floor().max(1.0) as usize;
            let flat = cue.text.replace('\n', " ");
            let label: String = if flat.chars().count() > max_chars {
                flat.chars()
                    .take(max_chars.saturating_sub(1))
                    .collect::<String>()
                    + "…"
            } else {
                flat
            };
            frame.fill_text(Text {
                content: label,
                position: Point::new(x0 + 6.0, sub_top + pad_y + 6.0),
                color: if is_active {
                    Color::WHITE
                } else {
                    theme::TEXT_PRIMARY
                },
                size: 10.5.into(),
                font: Font::DEFAULT,
                ..Text::default()
            });
        }
    }

    // Subtle "SUB" tag on the far left of the lane
    frame.fill_rectangle(
        Point::new(3.0, sub_top + 2.0),
        Size::new(26.0, 12.0),
        Color::from_rgba(0.06, 0.08, 0.11, 0.85),
    );
    frame.fill_text(Text {
        content: "SUB".to_string(),
        position: Point::new(6.0, sub_top + 3.0),
        color: theme::ACCENT_BLUE,
        size: 8.5.into(),
        font: Font::MONOSPACE,
        ..Text::default()
    });
}

fn format_ruler_label(t: TimestampUs, show_ms: bool) -> String {
    let total_ms = (t.0.max(0)) / 1_000;
    let ms = total_ms % 1_000;
    let total_secs = total_ms / 1_000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    let tenths = ms / 100;
    if hours > 0 && show_ms {
        format!("{hours:02}:{mins:02}:{secs:02}.{tenths}")
    } else if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else if show_ms {
        format!("{mins:02}:{secs:02}.{tenths}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}
