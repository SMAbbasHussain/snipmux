use crate::theme;
use iced::mouse;
use iced::widget::canvas::{self, Action, Canvas, Frame, Geometry, Image, Path, Stroke, Text};
use iced::widget::image;
use iced::{Color, Element, Event, Font, Length, Point, Rectangle, Renderer, Size, Theme};
use media_core::{
    Chapter, CutList, KeyframeIndex, PeakPyramid, SnapMode, SubtitleTrack, TimeRange, TimestampUs,
};
use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

const RULER_HEIGHT: f32 = 28.0;
const SUBTITLE_LANE_HEIGHT: f32 = 52.0;
const SUBTITLE_HEADER_HEIGHT: f32 = 16.0;
const HANDLE_HIT_PX: f32 = 9.0;
const CUE_HANDLE_HIT_PX: f32 = 7.0;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);
const DOUBLE_CLICK_SLOP_PX: f32 = 10.0;

#[derive(Debug, Clone)]
pub enum TimelineEvent {
    Scrub(TimestampUs),
    ClickTrack {
        time: TimestampUs,
        segment_id: Option<u64>,
    },
    FocusSegment(u64),
    BeginSegmentDrag(u64),
    MoveSegmentStart {
        id: u64,
        time: TimestampUs,
    },
    MoveSegmentEnd {
        id: u64,
        time: TimestampUs,
    },
    SelectCue {
        id: u64,
        jump_to: TimestampUs,
    },
    BeginCueDrag {
        id: u64,
        jump_to: TimestampUs,
    },
    MoveCueStart {
        id: u64,
        time: TimestampUs,
    },
    MoveCueEnd {
        id: u64,
        time: TimestampUs,
    },
    Zoom {
        factor: f64,
        anchor: TimestampUs,
    },
    Pan {
        delta_us: i64,
    },
}

#[derive(Default)]
pub struct TimelineInteractionState {
    drag: Option<DragKind>,
    last_pan_x: Option<f32>,
    last_click: Option<(Instant, Point, Option<u64>)>,
    was_hovered: bool,
    filmstrip_cache: canvas::Cache,
    filmstrip_key: Cell<Option<u64>>,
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

pub struct TimelineThumbnail {
    pub pts: TimestampUs,
    pub width: u32,
    pub height: u32,
    pub handle: image::Handle,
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
    pub thumbnails: &'a [TimelineThumbnail],
    pub show_thumbnails: bool,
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
        if pos.y < sub_top + SUBTITLE_HEADER_HEIGHT {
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
        if pos.y < sub_top + SUBTITLE_HEADER_HEIGHT {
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
            let x1 = self.time_to_x(cue.end, width).max(x0 + 2.0);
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
        // Prefer active enabled segment handles first; skip off-screen and disabled segments.
        let active_id = self.cut_list.active_segment_id();
        let ordered = self
            .cut_list
            .segments()
            .iter()
            .filter(|s| {
                s.enabled
                    && Some(s.id) == active_id
                    && s.end >= self.view_start
                    && s.start <= self.view_end
            })
            .chain(self.cut_list.segments().iter().filter(|s| {
                s.enabled
                    && Some(s.id) != active_id
                    && s.end >= self.view_start
                    && s.start <= self.view_end
            }));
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

    fn filmstrip_cache_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.view_start.0.hash(&mut h);
        self.view_end.0.hash(&mut h);
        self.show_thumbnails.hash(&mut h);
        self.has_subtitle_lane().hash(&mut h);
        self.thumbnails.len().hash(&mut h);
        if let Some(first) = self.thumbnails.first() {
            first.pts.0.hash(&mut h);
            first.width.hash(&mut h);
            first.height.hash(&mut h);
            first.handle.id().hash(&mut h);
        }
        if let Some(last) = self.thumbnails.last() {
            last.pts.0.hash(&mut h);
            last.handle.id().hash(&mut h);
        }
        h.finish()
    }

    fn hit_test_segment(&self, t: TimestampUs) -> Option<u64> {
        let segments = self.cut_list.segments();
        // Prefer enabled segments containing `t` (half-open `[start, end)` first so split seams
        // pick the clip starting at the seam), then inclusive boundary, then disabled segments.
        segments
            .iter()
            .find(|s| s.enabled && t >= s.start && t < s.end)
            .or_else(|| {
                segments
                    .iter()
                    .find(|s| s.enabled && t >= s.start && t <= s.end)
            })
            .or_else(|| {
                segments
                    .iter()
                    .find(|s| !s.enabled && t >= s.start && t < s.end)
            })
            .or_else(|| {
                segments
                    .iter()
                    .find(|s| !s.enabled && t >= s.start && t <= s.end)
            })
            .map(|s| s.id)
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
            let had_state = state.drag.is_some() || state.was_hovered;
            state.drag = None;
            state.last_pan_x = None;
            state.last_click = None;
            state.was_hovered = false;
            return had_state.then(Action::request_redraw);
        }
        let Event::Mouse(mouse_event) = event else {
            return None;
        };

        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                if state.drag.is_some() {
                    return None;
                }
                let pos = cursor.position_in(bounds)?;
                if let Some(cue_drag) =
                    self.data
                        .hit_test_cue_handle(pos, bounds.width, bounds.height)
                {
                    state.last_click = None;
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
                    state.last_click = None;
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
                    state.last_click = None;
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

                let t = self.data.x_to_time(pos.x, bounds.width);
                let in_main_track =
                    pos.y >= RULER_HEIGHT && pos.y < self.data.subtitle_lane_top(bounds.height);
                if in_main_track {
                    let hit_seg = self.data.hit_test_segment(t);
                    if let Some(seg_id) = hit_seg
                        && let Some((prev_at, prev_pos, Some(prev_id))) = state.last_click
                        && prev_id == seg_id
                        && prev_at.elapsed() <= DOUBLE_CLICK_WINDOW
                        && (pos.x - prev_pos.x).abs() <= DOUBLE_CLICK_SLOP_PX
                        && (pos.y - prev_pos.y).abs() <= DOUBLE_CLICK_SLOP_PX
                    {
                        state.last_click = None;
                        state.drag = None;
                        return Some(
                            Action::publish((self.on_event)(TimelineEvent::FocusSegment(seg_id)))
                                .and_capture(),
                        );
                    }
                    state.last_click = Some((Instant::now(), pos, hit_seg));
                    state.drag = Some(DragKind::Playhead);
                    return Some(
                        Action::publish((self.on_event)(TimelineEvent::ClickTrack {
                            time: t,
                            segment_id: hit_seg,
                        }))
                        .and_capture(),
                    );
                }

                state.last_click = None;
                state.drag = Some(DragKind::Playhead);
                Some(Action::publish((self.on_event)(TimelineEvent::Scrub(t))).and_capture())
            }
            mouse::Event::ButtonPressed(mouse::Button::Middle) => {
                if state.drag.is_some() {
                    return None;
                }
                let pos = cursor.position_in(bounds)?;
                state.drag = Some(DragKind::Pan);
                state.last_pan_x = Some(pos.x);
                Some(Action::capture())
            }
            mouse::Event::ButtonReleased(btn) => {
                let matches_drag = matches!(
                    (btn, state.drag),
                    (mouse::Button::Middle, Some(DragKind::Pan))
                        | (
                            mouse::Button::Left,
                            Some(
                                DragKind::Playhead
                                    | DragKind::SegmentIn(_)
                                    | DragKind::SegmentOut(_)
                                    | DragKind::CueStart(_)
                                    | DragKind::CueEnd(_),
                            ),
                        )
                );
                if matches_drag {
                    state.drag = None;
                    state.last_pan_x = None;
                    return Some(Action::request_redraw().and_capture());
                }
                None
            }
            mouse::Event::CursorLeft => {
                if state.was_hovered {
                    state.was_hovered = false;
                    return Some(Action::request_redraw());
                }
                None
            }
            mouse::Event::CursorMoved { .. } => {
                let Some(drag) = state.drag else {
                    let hovered = cursor.position_in(bounds).is_some();
                    if hovered || state.was_hovered {
                        state.was_hovered = hovered;
                        return Some(Action::request_redraw());
                    }
                    return None;
                };
                let pos = cursor.position()?;
                let local_x = (pos.x - bounds.x).clamp(0.0, bounds.width);
                match drag {
                    DragKind::Playhead => {
                        if let Some((_, prev_pos, _)) = state.last_click
                            && ((local_x - prev_pos.x).abs() > DOUBLE_CLICK_SLOP_PX
                                || ((pos.y - bounds.y) - prev_pos.y).abs() > DOUBLE_CLICK_SLOP_PX)
                        {
                            state.last_click = None;
                        }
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
                    let factor = 0.78_f64.powf(dy.clamp(-3.0, 3.0) as f64);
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
        state: &Self::State,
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

        // Layer 0 (Cached): Recessed darkroom bed + subtle background filmstrip strip rendered
        // strictly UNDERNEATH waveform/segments/cut-out veil (iced_wgpu draws meshes before images
        // inside a single Geometry, so keeping filmstrip in Layer 0 guarantees true background z-order).
        let filmstrip_key = self.data.filmstrip_cache_key();
        if state.filmstrip_key.get() != Some(filmstrip_key) {
            state.filmstrip_cache.clear();
            state.filmstrip_key.set(Some(filmstrip_key));
        }
        let bg_geo = state
            .filmstrip_cache
            .draw(renderer, bounds.size(), |frame| {
                frame.fill_rectangle(Point::ORIGIN, bounds.size(), theme::SURFACE_VOID);
                if self.data.show_thumbnails && !self.data.thumbnails.is_empty() && track_h > 24.0 {
                    let first = &self.data.thumbnails[0];
                    let aspect =
                        (first.width.max(1) as f32 / first.height.max(1) as f32).clamp(0.5, 3.0);
                    let tile_h = (track_h - 2.0).max(16.0);
                    let tile_w = (tile_h * aspect).clamp(48.0, 220.0);
                    let mut tx = 0.0f32;
                    while tx < w {
                        let center_t = self.data.x_to_time((tx + tile_w * 0.5).min(w), w);
                        if let Some(thumb) = nearest_thumbnail(self.data.thumbnails, center_t) {
                            // Draw at native tile_w so the canvas clip_bounds trims the right edge
                            // cleanly without squashing the final tile's aspect ratio.
                            frame.draw_image(
                                Rectangle::new(
                                    Point::new(tx, track_top + 1.0),
                                    Size::new(tile_w, tile_h),
                                ),
                                Image::new(&thumb.handle).opacity(0.20_f32),
                            );
                        }
                        tx += tile_w;
                    }
                }
            });

        // Layer 1 (Cached): raised ruler, dual-tone waveform, segments, keyframes, chapters,
        // and subtitle cue lane. Reused directly across 60fps playback and playhead scrubbing.
        let static_geo = self
            .data
            .static_cache
            .draw(renderer, bounds.size(), |frame| {
                // Raised ruler header
                frame.fill_rectangle(
                    Point::ORIGIN,
                    Size::new(w, RULER_HEIGHT),
                    theme::SURFACE_RAISED,
                );

                // Ruler bottom hairline
                frame.stroke(
                    &Path::line(Point::new(0.0, track_top), Point::new(w, track_top)),
                    Stroke::default()
                        .with_color(theme::BORDER_HAIRLINE)
                        .with_width(1.0),
                );

                let span_us = (self.data.view_end.0 - self.data.view_start.0).max(1);

                // 1. Adaptive Time Ruler (major + minor sub-ticks)
                draw_ruler(frame, &self.data, w, span_us);

                // Precompute sorted, merged enabled segment pixel spans for O(cols + S) dual-tone waveform coloring.
                let mut raw_spans: Vec<(f32, f32)> = self
                    .data
                    .cut_list
                    .segments()
                    .iter()
                    .filter(|s| {
                        s.enabled && s.end >= self.data.view_start && s.start <= self.data.view_end
                    })
                    .map(|s| {
                        (
                            self.data.time_to_x(s.start, w).clamp(0.0, w),
                            self.data.time_to_x(s.end, w).clamp(0.0, w),
                        )
                    })
                    .filter(|(a, b)| b > a)
                    .collect();
                raw_spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let mut enabled_spans: Vec<(f32, f32)> = Vec::with_capacity(raw_spans.len());
                for (a, b) in raw_spans {
                    if let Some(last) = enabled_spans.last_mut()
                        && a <= last.1
                    {
                        last.1 = last.1.max(b);
                    } else {
                        enabled_spans.push((a, b));
                    }
                }

                // 2. Dual-Tone Audio Waveform (Multi-LOD PeakPyramid: vibrant inside kept ranges, muted in cut-outs)
                if let Some(pyramid) = self.data.waveform
                    && let Some(range) = TimeRange::new(self.data.view_start, self.data.view_end)
                {
                    let cols = (w.round() as usize).clamp(16, 1600);
                    let peaks = pyramid.query_peaks(range, cols);
                    let col_w = w / cols as f32;
                    let mid_y = track_top + track_h * 0.52;
                    let max_amp = track_h * 0.36;

                    // Subtle zero-crossing axis
                    frame.stroke(
                        &Path::line(Point::new(0.0, mid_y), Point::new(w, mid_y)),
                        Stroke::default()
                            .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.06))
                            .with_width(1.0),
                    );

                    let kept_outer = Color::from_rgba(0.125, 0.780, 0.710, 0.56);
                    let kept_core = Color::from_rgba(0.450, 0.910, 0.860, 0.32);
                    let cut_bar = Color::from_rgba(0.478, 0.502, 0.553, 0.24);
                    let bar_w = (col_w - 0.35).max(1.0);
                    let mut span_idx = 0usize;

                    for (i, b) in peaks.iter().enumerate() {
                        let x = i as f32 * col_w;
                        let cx = x + col_w * 0.5;
                        while span_idx < enabled_spans.len() && enabled_spans[span_idx].1 < cx {
                            span_idx += 1;
                        }
                        let is_kept = span_idx < enabled_spans.len()
                            && cx >= enabled_spans[span_idx].0
                            && cx <= enabled_spans[span_idx].1;
                        let top = mid_y - b.max_f32() * max_amp;
                        let bot = mid_y - b.min_f32() * max_amp;
                        let bar_h = (bot - top).max(1.0);
                        frame.fill_rectangle(
                            Point::new(x, top),
                            Size::new(bar_w, bar_h),
                            if is_kept { kept_outer } else { cut_bar },
                        );
                        if is_kept && bar_h > 4.0 {
                            let core_top = mid_y - b.max_f32() * max_amp * 0.52;
                            let core_bot = mid_y - b.min_f32() * max_amp * 0.52;
                            let core_h = (core_bot - core_top).max(1.0);
                            frame.fill_rectangle(
                                Point::new(x, core_top),
                                Size::new(bar_w, core_h),
                                kept_core,
                            );
                        }
                    }
                }

                // 3. Segments (Keep vs Cut shading, tactile trim handles & backed label pills)
                let effective = self
                    .data
                    .cut_list
                    .effective_cut_ranges(self.data.keyframes, self.data.snap_mode);
                let snapped_starts: HashMap<u64, TimestampUs> = effective
                    .iter()
                    .filter(|e| e.snapped_delta_us != 0)
                    .map(|e| (e.source_id, e.effective_start))
                    .collect();
                let active_id = self.data.cut_list.active_segment_id();

                for seg in self.data.cut_list.segments() {
                    let raw_x0 = self.data.time_to_x(seg.start, w);
                    let raw_x1 = self.data.time_to_x(seg.end, w);
                    if raw_x1 <= 0.0 || raw_x0 >= w {
                        continue;
                    }
                    let x0 = raw_x0.clamp(0.0, w);
                    let x1 = raw_x1.clamp(0.0, w);
                    if x1 <= x0 {
                        continue;
                    }
                    let seg_w = x1 - x0;
                    let is_active = Some(seg.id) == active_id;
                    let left_in_view = (0.0..=w).contains(&raw_x0);
                    let right_in_view = (0.0..=w).contains(&raw_x1);

                    if seg.enabled {
                        let fill = if is_active {
                            Color::from_rgba(0.125, 0.780, 0.710, 0.11)
                        } else {
                            Color::from_rgba(0.125, 0.780, 0.710, 0.045)
                        };
                        frame.fill_rectangle(
                            Point::new(x0, track_top + 1.0),
                            Size::new(seg_w, track_h - 2.0),
                            fill,
                        );

                        let edge_color = if is_active {
                            theme::ACCENT_TEAL
                        } else {
                            Color::from_rgba(0.125, 0.780, 0.710, 0.45)
                        };
                        // Precision top keep rail
                        frame.fill_rectangle(
                            Point::new(x0, track_top + 1.0),
                            Size::new(seg_w, if is_active { 2.5 } else { 1.5 }),
                            edge_color,
                        );

                        // Left / right trim grab rails (drawn only when actual handle lies in viewport)
                        let handle_w: f32 = if is_active { 4.0 } else { 2.0 };
                        if left_in_view {
                            frame.fill_rectangle(
                                Point::new(x0, track_top + 1.0),
                                Size::new(handle_w.min(seg_w), track_h - 2.0),
                                edge_color,
                            );
                        }
                        if right_in_view {
                            frame.fill_rectangle(
                                Point::new((x1 - handle_w).max(x0), track_top + 1.0),
                                Size::new(handle_w.min(seg_w), track_h - 2.0),
                                edge_color,
                            );
                        }

                        // Subtle grip pips on active segment handles that are actually in view
                        if is_active && seg_w > 18.0 {
                            let mid = track_top + track_h * 0.5;
                            for dy in [-6.0f32, 0.0, 6.0] {
                                if left_in_view {
                                    frame.fill_rectangle(
                                        Point::new(x0 + 1.2, mid + dy - 1.0),
                                        Size::new(1.6, 2.0),
                                        theme::TEXT_ON_ACCENT,
                                    );
                                }
                                if right_in_view {
                                    frame.fill_rectangle(
                                        Point::new((x1 - handle_w).max(x0) + 1.2, mid + dy - 1.0),
                                        Size::new(1.6, 2.0),
                                        theme::TEXT_ON_ACCENT,
                                    );
                                }
                            }
                        }

                        // Translucent pill-backed segment label so text stays legible over loud peaks
                        if seg_w > 64.0 {
                            let max_chars = ((seg_w - 22.0) / 6.6).floor().max(1.0) as usize;
                            let label = truncate_canvas_text(&seg.label, max_chars);
                            let chip_w = ((label.chars().count() as f32) * 6.4 + 12.0)
                                .min(seg_w - 14.0)
                                .max(24.0);
                            frame.fill_rectangle(
                                Point::new(x0 + 7.0, track_top + 7.0),
                                Size::new(chip_w, 17.0),
                                Color::from_rgba(0.059, 0.063, 0.071, 0.82),
                            );
                            frame.fill_text(Text {
                                content: label,
                                position: Point::new(x0 + 12.0, track_top + 9.0),
                                color: if is_active {
                                    theme::TEXT_PRIMARY
                                } else {
                                    theme::TEXT_SECONDARY
                                },
                                size: 10.5.into(),
                                font: if is_active {
                                    theme::FONT_UI_SEMIBOLD
                                } else {
                                    theme::FONT_UI_MEDIUM
                                },
                                ..Text::default()
                            });
                        }

                        // Amber snapped-keyframe guide when Previous/NearestKeyframe shifted the in-point
                        if let Some(&eff_start) = snapped_starts.get(&seg.id) {
                            let snap_raw = self.data.time_to_x(eff_start, w);
                            if (0.0..=w).contains(&snap_raw) {
                                frame.stroke(
                                    &Path::line(
                                        Point::new(snap_raw, track_top),
                                        Point::new(snap_raw, sub_top),
                                    ),
                                    Stroke::default()
                                        .with_color(Color::from_rgba(0.922, 0.659, 0.137, 0.72))
                                        .with_width(1.5),
                                );
                            }
                        }
                    } else {
                        // Cut-out / disabled region: recessed dark veil + single batched diagonal hatch Path
                        frame.fill_rectangle(
                            Point::new(x0, track_top + 1.0),
                            Size::new(seg_w, track_h - 2.0),
                            Color::from_rgba(0.024, 0.026, 0.031, 0.62),
                        );
                        let hatch_step = 18.0;
                        let hatch_path = Path::new(|b| {
                            let mut hx = x0 - track_h;
                            while hx < x1 {
                                let ax = hx.max(x0);
                                let ay = track_top + 1.0 + (ax - hx);
                                let bx = (hx + track_h - 2.0).min(x1);
                                let by = track_top + 1.0 + (bx - hx);
                                if bx > ax && by > ay {
                                    b.move_to(Point::new(ax, ay));
                                    b.line_to(Point::new(bx, by));
                                }
                                hx += hatch_step;
                            }
                        });
                        frame.stroke(
                            &hatch_path,
                            Stroke::default()
                                .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.028))
                                .with_width(1.0),
                        );
                    }
                }

                // 4. Keyframe Amber Diamonds, Platinum Chapter Markers & Subtitle Cue Lane
                draw_keyframes(frame, &self.data, w, track_top);
                draw_chapters(frame, &self.data, w, track_top, sub_top);
                if let Some(sub_track) = self.data.subtitles
                    && !sub_track.is_empty()
                {
                    draw_subtitle_lane(frame, &self.data, sub_track, w, sub_top, h);
                }
            });

        // Layer 2 (Dynamic): hover vertical hairline + signal-vermilion razor playhead.
        let mut playhead_layer = Frame::new(renderer, bounds.size());
        let hover_pos = cursor.position_in(bounds);
        if let Some(pos) = hover_pos {
            playhead_layer.stroke(
                &Path::line(Point::new(pos.x, track_top), Point::new(pos.x, h)),
                Stroke::default()
                    .with_color(Color::from_rgba(0.937, 0.945, 0.961, 0.24))
                    .with_width(1.0),
            );
        }

        // 6. Signal-Vermilion Razor Playhead
        let ph_x = self.data.time_to_x(self.data.playhead, w);
        if ph_x >= -2.0 && ph_x <= w + 2.0 {
            playhead_layer.stroke(
                &Path::line(Point::new(ph_x, RULER_HEIGHT), Point::new(ph_x, h)),
                Stroke::default()
                    .with_color(Color::from_rgba(0.918, 0.298, 0.345, 0.22))
                    .with_width(5.0),
            );
            playhead_layer.stroke(
                &Path::line(Point::new(ph_x, 0.0), Point::new(ph_x, h)),
                Stroke::default()
                    .with_color(theme::ACCENT_RAZOR)
                    .with_width(1.5),
            );
            let cap = Path::new(|b| {
                b.move_to(Point::new(ph_x - 5.5, 0.0));
                b.line_to(Point::new(ph_x + 5.5, 0.0));
                b.line_to(Point::new(ph_x + 5.5, 8.0));
                b.line_to(Point::new(ph_x, 14.0));
                b.line_to(Point::new(ph_x - 5.5, 8.0));
                b.close();
            });
            playhead_layer.fill(&cap, theme::ACCENT_RAZOR);
        }

        // Layer 3 (Dynamic hover tooltip/thumbnail card): rendered ABOVE playhead so razor line never slices through it.
        if let Some(pos) = hover_pos {
            let mut card_layer = Frame::new(renderer, bounds.size());
            let hover_t = self.data.x_to_time(pos.x, w);
            let label = hover_t.format_hms_ms();
            if self.data.show_thumbnails
                && let Some(thumb) = nearest_thumbnail(self.data.thumbnails, hover_t)
                && track_h >= 68.0
            {
                let aspect =
                    (thumb.width.max(1) as f32 / thumb.height.max(1) as f32).clamp(0.5, 2.5);
                let max_img_h = (track_h - 48.0).clamp(36.0, 66.0);
                let mut img_h = max_img_h;
                let mut img_w = img_h * aspect;
                if img_w > 124.0 {
                    img_w = 124.0;
                    img_h = (img_w / aspect).max(32.0);
                }
                let card_w = (img_w + 8.0).max(88.0);
                let card_h = img_h + 22.0;
                let card_x = (pos.x - card_w * 0.5).clamp(4.0, (w - card_w - 4.0).max(4.0));
                let card_y = (track_top + (track_h - card_h) * 0.5).max(track_top + 4.0);
                card_layer.fill_rectangle(
                    Point::new(card_x, card_y),
                    Size::new(card_w, card_h),
                    Color::from_rgb(0.055, 0.062, 0.075),
                );
                card_layer.stroke_rectangle(
                    Point::new(card_x, card_y),
                    Size::new(card_w, card_h),
                    Stroke::default()
                        .with_color(theme::BORDER_FOCUS)
                        .with_width(1.0),
                );
                let img_x = card_x + (card_w - img_w) * 0.5;
                card_layer.draw_image(
                    Rectangle::new(Point::new(img_x, card_y + 4.0), Size::new(img_w, img_h)),
                    Image::new(&thumb.handle),
                );
                card_layer.fill_text(Text {
                    content: label,
                    position: Point::new(
                        card_x + (card_w - 78.0).max(5.0) * 0.5,
                        card_y + img_h + 6.0,
                    ),
                    color: theme::TEXT_PRIMARY,
                    size: 10.5.into(),
                    font: Font::MONOSPACE,
                    ..Text::default()
                });
            } else {
                let tooltip_w = 88.0;
                let tooltip_y = (sub_top - 22.0).max(track_top + 4.0);
                let text_x = if pos.x + tooltip_w + 8.0 > w {
                    (pos.x - tooltip_w - 6.0).max(4.0)
                } else {
                    pos.x + 7.0
                };
                card_layer.fill_rectangle(
                    Point::new(text_x - 4.0, tooltip_y),
                    Size::new(tooltip_w, 18.0),
                    Color::from_rgba(0.086, 0.094, 0.110, 0.94),
                );
                card_layer.stroke_rectangle(
                    Point::new(text_x - 4.0, tooltip_y),
                    Size::new(tooltip_w, 18.0),
                    Stroke::default()
                        .with_color(theme::BORDER_FOCUS)
                        .with_width(1.0),
                );
                card_layer.fill_text(Text {
                    content: label,
                    position: Point::new(text_x + 1.0, tooltip_y + 3.0),
                    color: theme::TEXT_PRIMARY,
                    size: 10.5.into(),
                    font: Font::MONOSPACE,
                    ..Text::default()
                });
            }
            return vec![
                bg_geo,
                static_geo,
                playhead_layer.into_geometry(),
                card_layer.into_geometry(),
            ];
        }

        vec![bg_geo, static_geo, playhead_layer.into_geometry()]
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

fn nearest_thumbnail(thumbs: &[TimelineThumbnail], pts: TimestampUs) -> Option<&TimelineThumbnail> {
    if thumbs.is_empty() {
        return None;
    }
    let idx = thumbs.partition_point(|t| t.pts < pts);
    if idx == 0 {
        Some(&thumbs[0])
    } else if idx >= thumbs.len() {
        thumbs.last()
    } else {
        let prev = &thumbs[idx - 1];
        let next = &thumbs[idx];
        if (pts.0 - prev.pts.0).abs() <= (next.pts.0 - pts.0).abs() {
            Some(prev)
        } else {
            Some(next)
        }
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
    let mut step = nice_steps_us
        .iter()
        .copied()
        .find(|&s| s as f64 >= raw_step)
        .unwrap_or(3_600_000_000);
    while (step as f64) < raw_step {
        match step.checked_mul(2) {
            Some(next) => step = next,
            None => break,
        }
    }

    let first_tick = if data.view_start.0 <= 0 {
        0
    } else {
        data.view_start
            .0
            .saturating_add(step - 1)
            .checked_div(step)
            .unwrap_or(0)
            .saturating_mul(step)
    };
    let minor_step = (step / 4).max(1);
    let mut major_xs: Vec<(f32, i64)> = Vec::new();
    let mut minor_xs: Vec<f32> = Vec::new();
    let mut t = first_tick.saturating_sub(step).max(0);
    while t <= data.view_end.0 {
        if t >= data.view_start.0 {
            let x = data.time_to_x(TimestampUs(t), w);
            major_xs.push((x, t));
        }
        if minor_step < step {
            for k in 1..4 {
                if let Some(mt) = t.checked_add(minor_step.saturating_mul(k))
                    && mt > data.view_start.0
                    && mt <= data.view_end.0
                {
                    minor_xs.push(data.time_to_x(TimestampUs(mt), w));
                }
            }
        }
        let Some(next_t) = t.checked_add(step) else {
            break;
        };
        t = next_t;
    }

    if !major_xs.is_empty() {
        let major_path = Path::new(|b| {
            for &(x, _) in &major_xs {
                b.move_to(Point::new(x, RULER_HEIGHT - 9.0));
                b.line_to(Point::new(x, RULER_HEIGHT));
            }
        });
        frame.stroke(
            &major_path,
            Stroke::default()
                .with_color(theme::BORDER_FOCUS)
                .with_width(1.0),
        );
        for &(x, ts) in &major_xs {
            if x + 38.0 < w {
                frame.fill_text(Text {
                    content: format_ruler_label(TimestampUs(ts), step < 1_000_000),
                    position: Point::new(x + 5.0, 6.0),
                    color: theme::TEXT_MUTED,
                    size: 10.0.into(),
                    font: Font::MONOSPACE,
                    ..Text::default()
                });
            }
        }
    }

    if !minor_xs.is_empty() {
        let minor_path = Path::new(|b| {
            for &mx in &minor_xs {
                b.move_to(Point::new(mx, RULER_HEIGHT - 4.0));
                b.line_to(Point::new(mx, RULER_HEIGHT));
            }
        });
        frame.stroke(
            &minor_path,
            Stroke::default()
                .with_color(theme::BORDER_HAIRLINE)
                .with_width(1.0),
        );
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
    let stride = (visible_count / 240).max(1);
    let color = Color::from_rgba(0.922, 0.659, 0.137, 0.88);
    let cy = track_top + 1.0;
    let r = 3.2;

    // Single batched path for all visible amber keyframe diamonds on the ruler-track seam
    let diamonds = Path::new(|b| {
        for &kf in kfs[start_idx..end_idx].iter().step_by(stride) {
            let x = data.time_to_x(kf, w);
            b.move_to(Point::new(x, cy - r));
            b.line_to(Point::new(x + r, cy));
            b.line_to(Point::new(x, cy + r));
            b.line_to(Point::new(x - r, cy));
            b.close();
        }
    });
    frame.fill(&diamonds, color);
}

fn draw_chapters(frame: &mut Frame, data: &TimelineCanvas<'_>, w: f32, track_top: f32, h: f32) {
    if data.chapters.is_empty() {
        return;
    }
    // Neutral warm platinum chapter markers (zero violet!) with bottom-anchored pills so they never
    // overlap top-anchored segment labels.
    let guide_color = Color::from_rgba(0.86, 0.89, 0.93, 0.22);
    let flag_color = Color::from_rgba(0.86, 0.89, 0.93, 0.78);
    for ch in data.chapters {
        if ch.start < data.view_start || ch.start > data.view_end {
            continue;
        }
        let x = data.time_to_x(ch.start, w);
        frame.stroke(
            &Path::line(Point::new(x, track_top), Point::new(x, h)),
            Stroke::default().with_color(guide_color).with_width(1.0),
        );
        // Tiny platinum flag on the bottom of the ruler
        let flag = Path::new(|b| {
            b.move_to(Point::new(x, track_top - 7.0));
            b.line_to(Point::new(x + 5.5, track_top - 4.0));
            b.line_to(Point::new(x, track_top - 1.0));
            b.close();
        });
        frame.fill(&flag, flag_color);

        if x + 56.0 < w {
            let label = truncate_canvas_text(&ch.title, 20);
            let pill_w = (label.chars().count() as f32 * 5.8 + 10.0).min((w - x - 8.0).max(20.0));
            let pill_y = (h - 20.0).max(track_top + 28.0);
            frame.fill_rectangle(
                Point::new(x + 4.0, pill_y),
                Size::new(pill_w, 15.0),
                Color::from_rgba(0.086, 0.094, 0.110, 0.86),
            );
            frame.fill_text(Text {
                content: label,
                position: Point::new(x + 8.0, pill_y + 2.0),
                color: theme::TEXT_SECONDARY,
                size: 9.5.into(),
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
        theme::SURFACE_BASE,
    );
    frame.stroke(
        &Path::line(Point::new(0.0, sub_top), Point::new(w, sub_top)),
        Stroke::default()
            .with_color(theme::BORDER_HAIRLINE)
            .with_width(1.0),
    );

    let active_id = track.active_cue_id();
    let header_h = 15.0;
    let cue_top = sub_top + header_h + 3.0;
    let pill_h = (lane_h - header_h - 8.0).max(14.0);

    // Clean non-overlapping lane header label above cue blocks
    frame.fill_text(Text {
        content: "SUBTITLES".to_string(),
        position: Point::new(8.0, sub_top + 3.5),
        color: theme::TEXT_MUTED,
        size: 8.5.into(),
        font: theme::FONT_MONO_SEMIBOLD,
        ..Text::default()
    });

    let visible = track.cues_in_window(data.view_start, data.view_end);
    let dense_mode = visible.len() > 200;
    let mut last_bucket: i32 = i32::MIN;

    for cue in visible {
        if cue.end < data.view_start || cue.start > data.view_end {
            continue;
        }
        let raw_x0 = data.time_to_x(cue.start, w);
        let raw_x1 = data.time_to_x(cue.end, w);
        if raw_x1 <= 0.0 || raw_x0 >= w {
            continue;
        }
        let x0 = raw_x0.clamp(0.0, w);
        let x1 = raw_x1.clamp(0.0, w);
        let pill_w = (x1 - x0).max(2.0).min((w - x0).max(0.0));
        if pill_w <= 0.0 {
            continue;
        }
        let is_active = Some(cue.id) == active_id;
        let has_issue = data.subtitle_issue_ids.contains(&cue.id);

        // LOD culling when hundreds/thousands of cues are visible in a zoomed-out timeline:
        // skip overlapping sub-2px cues in the same pixel bucket unless active or flagged with an issue.
        if dense_mode && !is_active && !has_issue && pill_w < 3.0 {
            let bucket = (x0 * 0.5).floor() as i32;
            if bucket == last_bucket {
                continue;
            }
            last_bucket = bucket;
        }

        let fill = if is_active {
            Color::from_rgba(0.125, 0.780, 0.710, 0.17)
        } else {
            theme::SURFACE_RAISED
        };
        let border = if is_active {
            theme::ACCENT_TEAL
        } else {
            theme::BORDER_SUBTLE
        };
        // Sleek left status accent rail communicates active/issue state cleanly without neon orange box soup!
        let status_bar = if has_issue {
            theme::ACCENT_AMBER
        } else if is_active {
            theme::ACCENT_TEAL
        } else {
            theme::ACCENT_ICE
        };

        frame.fill_rectangle(Point::new(x0, cue_top), Size::new(pill_w, pill_h), fill);
        if pill_w >= 3.0 || is_active {
            frame.stroke_rectangle(
                Point::new(x0, cue_top),
                Size::new(pill_w, pill_h),
                Stroke::default().with_color(border).with_width(1.0),
            );
        }

        let left_in_view = (0.0..=w).contains(&raw_x0);
        let right_in_view = (0.0..=w).contains(&raw_x1);
        let handle_w: f32 = if is_active { 3.5 } else { 2.5 };
        if left_in_view || has_issue {
            frame.fill_rectangle(
                Point::new(x0, cue_top),
                Size::new(handle_w.min(pill_w), pill_h),
                status_bar,
            );
        }
        if is_active && right_in_view && pill_w > handle_w * 2.5 {
            frame.fill_rectangle(
                Point::new((x1 - handle_w).max(x0), cue_top),
                Size::new(handle_w, pill_h),
                theme::ACCENT_TEAL,
            );
        }

        if pill_w > 34.0 {
            let max_chars = ((pill_w - 14.0) / 6.2).floor().max(1.0) as usize;
            let flat = cue.text.replace('\n', " ");
            let label = truncate_canvas_text(&flat, max_chars);
            frame.fill_text(Text {
                content: label,
                position: Point::new(x0 + 8.0, cue_top + (pill_h - 13.0) * 0.5),
                color: if is_active {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                },
                size: 10.5.into(),
                font: if is_active {
                    theme::FONT_UI_MEDIUM
                } else {
                    Font::DEFAULT
                },
                ..Text::default()
            });
        }
    }
}

fn truncate_canvas_text(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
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
