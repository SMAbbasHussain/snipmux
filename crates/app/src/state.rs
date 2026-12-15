use crate::theme;
use crate::widgets::export_modal::{self, ExportModalAction, ExportPhase};
use crate::widgets::segment_list::{self, SegmentAction};
use crate::widgets::timeline_canvas::{TimelineCanvas, TimelineEvent};
use crate::widgets::track_panel;
use crate::widgets::video_viewport::VideoViewport;
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::{button, column, container, row, stack, text};
use iced::{Alignment, Element, Event, Font, Length, Subscription, Task, window};
use media_core::{CutList, MediaInfo, PeakPyramid, ProbeSource, SnapMode, TimestampUs};
use media_engine::{
    AudioPlayer, ExportMode, ExportProgress, ExportRequest, MasterClock, ToolPaths,
    VideoDecoderHandle, Yuv420Frame, probe_media, run_lossless_export, spawn_waveform_extraction,
};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

const MIN_TIMELINE_VIEW_US: i64 = 500_000; // 0.5s max zoom-in

#[derive(Debug, Clone)]
pub enum Message {
    OpenFileDialog,
    OpenPath(PathBuf),
    MediaProbed(Result<MediaInfo, String>),
    Tick,
    TogglePlayPause,
    Seek(TimestampUs),
    StepFrames(i64),
    StepKeyframe(i32),
    SetInAtPlayhead,
    SetOutAtPlayhead,
    CycleSnapMode,
    Undo,
    Redo,
    ZoomFit,
    ZoomBy(f64),
    ToggleStream(usize),
    Timeline(TimelineEvent),
    Segment(SegmentAction),
    OpenExportModal,
    ExportModal(ExportModalAction),
    ExportDestinationPicked(Option<PathBuf>),
    ExportFinished(Result<Vec<PathBuf>, String>),
    GlobalEvent(Event),
}

struct LoadedSession {
    info: MediaInfo,
    cut_list: CutList,
    selected_streams: BTreeSet<usize>,
    playhead: TimestampUs,
    view_start: TimestampUs,
    view_end: TimestampUs,
    playing: bool,
    clock: MasterClock,
    audio: AudioPlayer,
    decoder: VideoDecoderHandle,
    latest_frame: Option<Arc<Yuv420Frame>>,
    waveform_rx: Option<watch::Receiver<Arc<PeakPyramid>>>,
    waveform_cancel: Option<watch::Sender<bool>>,
    latest_waveform: Option<Arc<PeakPyramid>>,
}

impl Drop for LoadedSession {
    fn drop(&mut self) {
        self.audio.pause();
        if let Some(tx) = self.waveform_cancel.take() {
            let _ = tx.send(true);
        }
    }
}

pub struct AppState {
    tools: Option<ToolPaths>,
    tool_error: Option<String>,
    loading_path: Option<PathBuf>,
    status_message: Option<String>,
    snap_mode: SnapMode,
    session: Option<LoadedSession>,
    export_open: bool,
    export_mode: ExportMode,
    export_container: String,
    export_phase: ExportPhase,
    export_progress_rx: Option<mpsc::UnboundedReceiver<ExportProgress>>,
    export_cancel_tx: Option<watch::Sender<bool>>,
}

impl AppState {
    pub fn boot(initial_path: Option<PathBuf>) -> (Self, Task<Message>) {
        let (tools, tool_error) = match ToolPaths::discover(None) {
            Ok(t) => (Some(t), None),
            Err(e) => (None, Some(e.to_string())),
        };

        let state = Self {
            tools,
            tool_error,
            loading_path: None,
            status_message: None,
            snap_mode: SnapMode::PreviousKeyframe,
            session: None,
            export_open: false,
            export_mode: ExportMode::Merge,
            export_container: "mp4".to_string(),
            export_phase: ExportPhase::Ready,
            export_progress_rx: None,
            export_cancel_tx: None,
        };

        let task = match initial_path {
            Some(p) => Task::done(Message::OpenPath(p)),
            None => Task::none(),
        };
        (state, task)
    }

    pub fn title(&self) -> String {
        if let Some(ref sess) = self.session {
            let name = sess
                .info
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Untitled");
            format!("SnipMux — {name}")
        } else {
            "SnipMux — Pure-Rust Lossless Video Trimmer".to_string()
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let events = iced::event::listen().map(Message::GlobalEvent);
        if self.session.is_some() || matches!(self.export_phase, ExportPhase::Running(_)) {
            let tick = iced::time::every(Duration::from_millis(16)).map(|_| Message::Tick);
            Subscription::batch([events, tick])
        } else {
            events
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenFileDialog => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_title("Open Video or Audio File")
                        .add_filter(
                            "Media Files",
                            &[
                                "mp4", "mkv", "mov", "webm", "ts", "m2ts", "avi", "m4v", "flv",
                                "mp3", "wav", "flac",
                            ],
                        )
                        .pick_file()
                        .await
                        .map(|h| h.path().to_path_buf())
                },
                |opt| match opt {
                    Some(p) => Message::OpenPath(p),
                    None => Message::Tick,
                },
            ),

            Message::OpenPath(path) => {
                let Some(tools) = self.tools.clone() else {
                    self.status_message = Some(
                        self.tool_error
                            .clone()
                            .unwrap_or_else(|| "FFmpeg/ffprobe not found".into()),
                    );
                    return Task::none();
                };
                self.loading_path = Some(path.clone());
                self.status_message = Some(format!("Indexing {}...", path.display()));
                self.export_open = false;
                Task::perform(
                    async move { probe_media(&tools, &path).await.map_err(|e| e.to_string()) },
                    Message::MediaProbed,
                )
            }

            Message::MediaProbed(Ok(info)) => {
                self.loading_path = None;
                let source_label = match info.probe_source {
                    ProbeSource::PureRustMp4 => "Pure-Rust MP4",
                    ProbeSource::PureRustMkv => "Pure-Rust MKV",
                    ProbeSource::Ffprobe => "ffprobe",
                };
                tracing::info!(
                    path = %info.path.display(),
                    probe_ms = info.probe_elapsed_us as f64 / 1000.0,
                    source = source_label,
                    keyframes = info.keyframes.len(),
                    "opened media file"
                );
                self.status_message = Some(format!(
                    "Indexed in {:.2} ms ({source_label}) · {} keyframes",
                    info.probe_elapsed_us as f64 / 1000.0,
                    info.keyframes.len()
                ));

                // Default export container matches source container when supported.
                let ext = info
                    .path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "mp4".into());
                self.export_container = if export_modal::CONTAINERS.contains(&ext.as_str()) {
                    ext
                } else {
                    "mkv".into()
                };

                let selected_streams: BTreeSet<usize> =
                    info.default_selected_streams().into_iter().collect();
                let duration = info.duration;
                let cut_list = CutList::new(duration);
                let clock = MasterClock::new();
                let audio = AudioPlayer::new(clock.clone());

                let tools = self.tools.clone().expect("tools checked before probe");
                let decoder = VideoDecoderHandle::spawn(tools.clone(), &info, clock.clone());
                decoder.request_scrub_frame(TimestampUs::ZERO);

                let (waveform_rx, waveform_cancel) = match info.primary_audio_track() {
                    Some(aud) => {
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        let rx = spawn_waveform_extraction(
                            tools,
                            info.path.clone(),
                            aud.index,
                            duration,
                            cancel_rx,
                        );
                        (Some(rx), Some(cancel_tx))
                    }
                    None => (None, None),
                };

                self.session = Some(LoadedSession {
                    info,
                    cut_list,
                    selected_streams,
                    playhead: TimestampUs::ZERO,
                    view_start: TimestampUs::ZERO,
                    view_end: TimestampUs(duration.0.max(1)),
                    playing: false,
                    clock,
                    audio,
                    decoder,
                    latest_frame: None,
                    waveform_rx,
                    waveform_cancel,
                    latest_waveform: None,
                });
                Task::none()
            }

            Message::MediaProbed(Err(err)) => {
                self.loading_path = None;
                self.status_message = Some(format!("Failed to open media: {err}"));
                Task::none()
            }

            Message::Tick => {
                if let Some(ref mut sess) = self.session {
                    if let Some(frame) = sess.decoder.latest_frame() {
                        let is_newer = sess
                            .latest_frame
                            .as_ref()
                            .is_none_or(|cur| frame.generation != cur.generation);
                        if is_newer {
                            sess.latest_frame = Some(frame);
                        }
                    }
                    if let Some(ref rx) = sess.waveform_rx {
                        sess.latest_waveform = Some(rx.borrow().clone());
                    }
                    if sess.playing {
                        let now_pts = sess.clock.current_pts();
                        if now_pts >= sess.info.duration {
                            sess.audio.pause();
                            sess.decoder.pause();
                            sess.playing = false;
                            sess.playhead = sess.info.duration;
                        } else {
                            sess.playhead = now_pts;
                        }
                    }
                }
                if let Some(ref mut rx) = self.export_progress_rx {
                    while let Ok(prog) = rx.try_recv() {
                        if matches!(self.export_phase, ExportPhase::Running(_)) {
                            self.export_phase = ExportPhase::Running(prog);
                        }
                    }
                }
                Task::none()
            }

            Message::TogglePlayPause => {
                let Some(tools) = self.tools.clone() else {
                    return Task::none();
                };
                if let Some(ref mut sess) = self.session {
                    if sess.playing {
                        sess.playhead = sess.audio.pause();
                        sess.decoder.pause();
                        sess.playing = false;
                    } else {
                        let start = if sess.playhead >= sess.info.duration {
                            TimestampUs::ZERO
                        } else {
                            sess.playhead
                        };
                        let aud_idx = sess.info.primary_audio_track().map(|a| a.index);
                        sess.audio
                            .play_from(tools, sess.info.path.clone(), aud_idx, start);
                        sess.decoder.start_playback(start);
                        sess.playing = true;
                    }
                }
                Task::none()
            }

            Message::Seek(t) => {
                self.seek_to(t);
                Task::none()
            }

            Message::StepFrames(delta) => {
                if let Some(ref sess) = self.session {
                    let frame_us = (1_000_000.0 / sess.info.fps().max(1.0)).round() as i64;
                    let target = TimestampUs(sess.playhead.0.saturating_add(delta * frame_us))
                        .clamp(TimestampUs::ZERO, sess.info.duration);
                    self.seek_to(target);
                }
                Task::none()
            }

            Message::StepKeyframe(dir) => {
                if let Some(ref sess) = self.session {
                    let target = if dir < 0 {
                        sess.info.keyframes.prev_strict(sess.playhead)
                    } else {
                        sess.info.keyframes.next_strict(sess.playhead)
                    };
                    if let Some(kf) = target {
                        self.seek_to(kf);
                    }
                }
                Task::none()
            }

            Message::SetInAtPlayhead => {
                if let Some(ref mut sess) = self.session
                    && let Some(id) = sess.cut_list.active_segment_id()
                {
                    if let Err(e) = sess.cut_list.set_in_point(id, sess.playhead) {
                        self.status_message = Some(e.to_string());
                    }
                }
                Task::none()
            }

            Message::SetOutAtPlayhead => {
                if let Some(ref mut sess) = self.session
                    && let Some(id) = sess.cut_list.active_segment_id()
                {
                    if let Err(e) = sess.cut_list.set_out_point(id, sess.playhead) {
                        self.status_message = Some(e.to_string());
                    }
                }
                Task::none()
            }

            Message::CycleSnapMode => {
                self.snap_mode = match self.snap_mode {
                    SnapMode::PreviousKeyframe => SnapMode::NearestKeyframe,
                    SnapMode::NearestKeyframe => SnapMode::Exact,
                    SnapMode::Exact => SnapMode::PreviousKeyframe,
                };
                Task::none()
            }

            Message::Undo => {
                if let Some(ref mut sess) = self.session {
                    sess.cut_list.undo();
                }
                Task::none()
            }

            Message::Redo => {
                if let Some(ref mut sess) = self.session {
                    sess.cut_list.redo();
                }
                Task::none()
            }

            Message::ZoomFit => {
                if let Some(ref mut sess) = self.session {
                    sess.view_start = TimestampUs::ZERO;
                    sess.view_end = TimestampUs(sess.info.duration.0.max(1));
                }
                Task::none()
            }

            Message::ZoomBy(factor) => {
                if let Some(ref sess) = self.session {
                    let anchor = sess.playhead;
                    self.zoom_around(factor, anchor);
                }
                Task::none()
            }

            Message::ToggleStream(idx) => {
                if let Some(ref mut sess) = self.session {
                    if !sess.selected_streams.remove(&idx) {
                        sess.selected_streams.insert(idx);
                    }
                }
                Task::none()
            }

            Message::Timeline(ev) => {
                match ev {
                    TimelineEvent::Scrub(t) => self.seek_to(t),
                    TimelineEvent::SelectSegment(id) => {
                        if let Some(ref mut sess) = self.session {
                            let _ = sess.cut_list.set_active_segment(id);
                        }
                    }
                    TimelineEvent::MoveSegmentStart { id, time } => {
                        if let Some(ref mut sess) = self.session
                            && sess.cut_list.set_in_point(id, time).is_ok()
                        {
                            self.seek_to(time);
                        }
                    }
                    TimelineEvent::MoveSegmentEnd { id, time } => {
                        if let Some(ref mut sess) = self.session
                            && sess.cut_list.set_out_point(id, time).is_ok()
                        {
                            self.seek_to(time);
                        }
                    }
                    TimelineEvent::Zoom { factor, anchor } => self.zoom_around(factor, anchor),
                    TimelineEvent::Pan { delta_us } => self.pan_by(delta_us),
                }
                Task::none()
            }

            Message::Segment(action) => {
                if let Some(ref mut sess) = self.session {
                    match action {
                        SegmentAction::Select(id) => {
                            let _ = sess.cut_list.set_active_segment(id);
                        }
                        SegmentAction::Toggle(id) => {
                            let _ = sess.cut_list.toggle_segment(id);
                        }
                        SegmentAction::Delete(id) => {
                            if let Err(e) = sess.cut_list.delete_segment(id) {
                                self.status_message = Some(e.to_string());
                            }
                        }
                        SegmentAction::JumpTo(t) => {
                            self.seek_to(t);
                        }
                        SegmentAction::SplitAtPlayhead => {
                            if let Err(e) = sess.cut_list.split_at(sess.playhead) {
                                self.status_message = Some(e.to_string());
                            }
                        }
                        SegmentAction::ResetAll => {
                            sess.cut_list.reset();
                        }
                    }
                }
                Task::none()
            }

            Message::OpenExportModal => {
                if self.session.is_some() {
                    if let Some(ref mut sess) = self.session
                        && sess.playing
                    {
                        sess.playhead = sess.audio.pause();
                        sess.decoder.pause();
                        sess.playing = false;
                    }
                    self.export_open = true;
                    if !matches!(self.export_phase, ExportPhase::Running(_)) {
                        self.export_phase = ExportPhase::Ready;
                    }
                }
                Task::none()
            }

            Message::ExportModal(action) => match action {
                ExportModalAction::SetMode(m) => {
                    self.export_mode = m;
                    Task::none()
                }
                ExportModalAction::SetContainer(ext) => {
                    self.export_container = ext;
                    Task::none()
                }
                ExportModalAction::Close => {
                    if !matches!(self.export_phase, ExportPhase::Running(_)) {
                        self.export_open = false;
                    }
                    Task::none()
                }
                ExportModalAction::CancelExport => {
                    if let Some(tx) = self.export_cancel_tx.take() {
                        let _ = tx.send(true);
                    }
                    Task::none()
                }
                ExportModalAction::OpenOutputFolder(dir) => {
                    open_folder_in_os(&dir);
                    Task::none()
                }
                ExportModalAction::StartExport => {
                    let Some(ref sess) = self.session else {
                        return Task::none();
                    };
                    let stem = sess
                        .info
                        .path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("clip");
                    let ext = self.export_container.clone();
                    let default_name = format!("{stem}_snipmux.{ext}");
                    let default_dir = sess.info.path.parent().map(PathBuf::from);

                    Task::perform(
                        async move {
                            let mut dlg = rfd::AsyncFileDialog::new()
                                .set_title("Save Lossless Export")
                                .set_file_name(&default_name)
                                .add_filter("Media Container", &[ext.as_str()]);
                            if let Some(d) = default_dir {
                                dlg = dlg.set_directory(d);
                            }
                            dlg.save_file().await.map(|h| h.path().to_path_buf())
                        },
                        Message::ExportDestinationPicked,
                    )
                }
            },

            Message::ExportDestinationPicked(None) => Task::none(),

            Message::ExportDestinationPicked(Some(dest)) => {
                let (Some(tools), Some(sess)) = (self.tools.clone(), self.session.as_ref()) else {
                    return Task::none();
                };
                let segments = sess
                    .cut_list
                    .effective_cut_ranges(&sess.info.keyframes, self.snap_mode);
                let selected_streams: Vec<usize> = sess.selected_streams.iter().copied().collect();

                let (prog_tx, prog_rx) = mpsc::unbounded_channel();
                let (cancel_tx, cancel_rx) = watch::channel(false);

                self.export_progress_rx = Some(prog_rx);
                self.export_cancel_tx = Some(cancel_tx);
                self.export_phase = ExportPhase::Running(ExportProgress {
                    fraction: 0.0,
                    current_segment: 1,
                    total_segments: segments.len().max(1),
                    status: "Starting lossless stream copy...".into(),
                });

                let req = ExportRequest {
                    input: sess.info.path.clone(),
                    output: dest,
                    segments,
                    selected_streams,
                    mode: self.export_mode,
                };

                Task::perform(
                    async move {
                        run_lossless_export(&tools, req, prog_tx, cancel_rx)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    Message::ExportFinished,
                )
            }

            Message::ExportFinished(res) => {
                self.export_cancel_tx = None;
                self.export_progress_rx = None;
                match res {
                    Ok(paths) => {
                        self.export_phase = ExportPhase::Done(paths);
                    }
                    Err(err) => {
                        self.export_phase = ExportPhase::Failed(err);
                    }
                }
                Task::none()
            }

            Message::GlobalEvent(ev) => match ev {
                Event::Window(window::Event::FileDropped(path)) => {
                    self.update(Message::OpenPath(path))
                }
                Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                    self.handle_shortcut(key, modifiers)
                }
                _ => Task::none(),
            },
        }
    }

    fn handle_shortcut(&mut self, key: Key, modifiers: Modifiers) -> Task<Message> {
        if self.export_open {
            if key == Key::Named(Named::Escape) {
                return self.update(Message::ExportModal(ExportModalAction::Close));
            }
            return Task::none();
        }

        let ctrl = modifiers.command() || modifiers.control();
        match key {
            Key::Named(Named::Space) => self.update(Message::TogglePlayPause),
            Key::Named(Named::Home) => self.update(Message::Seek(TimestampUs::ZERO)),
            Key::Named(Named::End) => {
                if let Some(dur) = self.session.as_ref().map(|s| s.info.duration) {
                    self.update(Message::Seek(dur))
                } else {
                    Task::none()
                }
            }
            Key::Named(Named::ArrowLeft) => {
                if modifiers.shift() {
                    self.update(Message::StepKeyframe(-1))
                } else {
                    self.update(Message::StepFrames(-1))
                }
            }
            Key::Named(Named::ArrowRight) => {
                if modifiers.shift() {
                    self.update(Message::StepKeyframe(1))
                } else {
                    self.update(Message::StepFrames(1))
                }
            }
            Key::Character(ref c) => match c.to_ascii_lowercase().as_str() {
                "o" if ctrl => self.update(Message::OpenFileDialog),
                "e" if ctrl => self.update(Message::OpenExportModal),
                "z" if ctrl && modifiers.shift() => self.update(Message::Redo),
                "z" if ctrl => self.update(Message::Undo),
                "y" if ctrl => self.update(Message::Redo),
                "i" if !ctrl => self.update(Message::SetInAtPlayhead),
                "o" if !ctrl => self.update(Message::SetOutAtPlayhead),
                "s" if !ctrl => self.update(Message::Segment(SegmentAction::SplitAtPlayhead)),
                "=" | "+" => self.update(Message::ZoomBy(0.75)),
                "-" => self.update(Message::ZoomBy(1.33)),
                "0" => self.update(Message::ZoomFit),
                _ => Task::none(),
            },
            _ => Task::none(),
        }
    }

    fn seek_to(&mut self, target: TimestampUs) {
        if let Some(ref mut sess) = self.session {
            let clamped = target.clamp(TimestampUs::ZERO, sess.info.duration);
            if sess.playing {
                sess.audio.pause();
                sess.playing = false;
            }
            sess.playhead = clamped;
            sess.clock.seek(clamped);
            sess.decoder.request_scrub_frame(clamped);
        }
    }

    fn zoom_around(&mut self, factor: f64, anchor: TimestampUs) {
        if let Some(ref mut sess) = self.session {
            let total = sess.info.duration.0.max(1);
            let cur_span = (sess.view_end.0 - sess.view_start.0).max(1) as f64;
            let min_span = MIN_TIMELINE_VIEW_US.min(total) as f64;
            let new_span = (cur_span * factor).clamp(min_span, total as f64);
            let anchor_frac = ((anchor.0 - sess.view_start.0) as f64 / cur_span).clamp(0.0, 1.0);
            let mut new_start = (anchor.0 as f64 - anchor_frac * new_span).round() as i64;
            let mut new_end = new_start + new_span.round() as i64;
            if new_start < 0 {
                new_end = (new_end - new_start).min(total);
                new_start = 0;
            }
            if new_end > total {
                new_start = (new_start - (new_end - total)).max(0);
                new_end = total;
            }
            sess.view_start = TimestampUs(new_start);
            sess.view_end = TimestampUs(new_end.max(new_start + 1));
        }
    }

    fn pan_by(&mut self, delta_us: i64) {
        if let Some(ref mut sess) = self.session {
            let total = sess.info.duration.0.max(1);
            let span = sess.view_end.0 - sess.view_start.0;
            let new_start =
                (sess.view_start.0.saturating_add(delta_us)).clamp(0, (total - span).max(0));
            sess.view_start = TimestampUs(new_start);
            sess.view_end = TimestampUs((new_start + span).min(total));
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let top_bar = self.view_top_bar();
        let main_content: Element<'_, Message> = match &self.session {
            None => self.view_welcome_screen(),
            Some(sess) => self.view_workspace(sess),
        };

        let base = container(column![top_bar, main_content].height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::canvas_backdrop);

        if self.export_open
            && let Some(ref sess) = self.session
        {
            let eff = sess
                .cut_list
                .effective_cut_ranges(&sess.info.keyframes, self.snap_mode);
            let modal = export_modal::view(
                &eff,
                sess.selected_streams.len(),
                self.export_mode,
                &self.export_container,
                &self.export_phase,
                Message::ExportModal,
            );
            stack![base, modal].into()
        } else {
            base.into()
        }
    }

    fn view_top_bar(&self) -> Element<'_, Message> {
        let brand = row![
            text("SNIPMUX")
                .size(14)
                .font(Font::MONOSPACE)
                .color(theme::ACCENT_CYAN),
            container(text("PURE RUST · LOSSLESS").size(9.5).font(Font::MONOSPACE))
                .padding([2, 6])
                .style(theme::pill_badge(theme::ACCENT_BLUE)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let open_btn = button(text("Open File (Ctrl+O)").size(12))
            .padding([6, 12])
            .style(theme::secondary_button)
            .on_press(Message::OpenFileDialog);

        let snap_label = match self.snap_mode {
            SnapMode::PreviousKeyframe => "Snap: Prev Keyframe",
            SnapMode::NearestKeyframe => "Snap: Nearest Keyframe",
            SnapMode::Exact => "Snap: Exact (Mid-GOP)",
        };
        let snap_btn = button(text(snap_label).size(11.5))
            .padding([6, 10])
            .style(theme::active_pill_button(self.snap_mode != SnapMode::Exact))
            .on_press(Message::CycleSnapMode);

        let can_undo = self.session.as_ref().is_some_and(|s| s.cut_list.can_undo());
        let can_redo = self.session.as_ref().is_some_and(|s| s.cut_list.can_redo());

        let undo_btn = button(text("Undo").size(11.5))
            .padding([6, 10])
            .style(theme::secondary_button)
            .on_press_maybe(can_undo.then_some(Message::Undo));
        let redo_btn = button(text("Redo").size(11.5))
            .padding([6, 10])
            .style(theme::secondary_button)
            .on_press_maybe(can_redo.then_some(Message::Redo));

        let export_btn = button(text("Export Lossless (Ctrl+E)").size(12))
            .padding([6, 14])
            .style(theme::primary_button)
            .on_press_maybe(self.session.is_some().then_some(Message::OpenExportModal));

        let status = text(
            self.status_message
                .as_deref()
                .or(self.tool_error.as_deref())
                .unwrap_or("Ready — drop any MP4, MKV, MOV, WebM, or TS file"),
        )
        .size(11.5)
        .font(Font::MONOSPACE)
        .color(if self.tool_error.is_some() {
            theme::ACCENT_CORAL
        } else {
            theme::TEXT_MUTED
        });

        container(
            row![
                brand,
                open_btn,
                snap_btn,
                undo_btn,
                redo_btn,
                container(status).width(Length::Fill).padding([0, 10]),
                export_btn,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .width(Length::Fill)
        .style(theme::toolbar_bar)
        .into()
    }

    fn view_welcome_screen(&self) -> Element<'_, Message> {
        let mut inner = column![
            text("SnipMux").size(34).color(theme::TEXT_PRIMARY),
            text("Pure-Rust GPU Lossless Video Trimmer & Remuxer")
                .size(14)
                .color(theme::ACCENT_CYAN),
            text("Drop any MP4, MKV, MOV, WebM, or MPEG-TS file onto this window — zero re-encoding, instant keyframe indexing.")
                .size(12.5)
                .color(theme::TEXT_MUTED),
            button(text("Open Video File").size(14))
                .padding([10, 22])
                .style(theme::primary_button)
                .on_press(Message::OpenFileDialog),
        ]
        .spacing(14)
        .align_x(Alignment::Center);

        if let Some(ref loading) = self.loading_path {
            inner = inner.push(
                text(format!("Loading {}...", loading.display()))
                    .size(12)
                    .font(Font::MONOSPACE)
                    .color(theme::ACCENT_AMBER),
            );
        }

        if let Some(ref err) = self.tool_error {
            inner = inner.push(
                container(text(err).size(12).color(theme::ACCENT_CORAL))
                    .padding(10)
                    .style(theme::pill_badge(theme::ACCENT_CORAL)),
            );
        }

        container(
            container(inner)
                .padding(36)
                .max_width(580)
                .style(theme::panel_card),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
    }

    fn view_workspace<'a>(&'a self, sess: &'a LoadedSession) -> Element<'a, Message> {
        let video = VideoViewport::view(sess.latest_frame.clone(), Message::TogglePlayPause);

        let is_on_kf = sess.info.keyframes.is_keyframe(sess.playhead, 12_000);
        let kf_badge = if is_on_kf {
            container(text("KEYFRAME").size(10).font(Font::MONOSPACE))
                .padding([2, 6])
                .style(theme::pill_badge(theme::ACCENT_AMBER))
        } else {
            container(text("INTER-FRAME").size(10).font(Font::MONOSPACE))
                .padding([2, 6])
                .style(theme::pill_badge(theme::TEXT_MUTED))
        };

        let hud_top = container(
            container(
                row![
                    text(format!(
                        "{} / {}",
                        sess.playhead.format_hms_ms(),
                        sess.info.duration.format_hms_ms()
                    ))
                    .size(12)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_PRIMARY),
                    kf_badge,
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([5, 9])
            .style(theme::hud_pill),
        )
        .padding(10);

        let viewport_box = container(stack![video, hud_top])
            .width(Length::Fill)
            .height(Length::FillPortion(3))
            .style(theme::panel_card);

        let transport = container(
            row![
                button(
                    text(if sess.playing {
                        "Pause (Space)"
                    } else {
                        "Play (Space)"
                    })
                    .size(12)
                )
                .padding([6, 14])
                .style(theme::primary_button)
                .on_press(Message::TogglePlayPause),
                button(text("« KF").size(11.5).font(Font::MONOSPACE))
                    .padding([6, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::StepKeyframe(-1)),
                button(text("‹ 1f").size(11.5).font(Font::MONOSPACE))
                    .padding([6, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::StepFrames(-1)),
                button(text("1f ›").size(11.5).font(Font::MONOSPACE))
                    .padding([6, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::StepFrames(1)),
                button(text("KF »").size(11.5).font(Font::MONOSPACE))
                    .padding([6, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::StepKeyframe(1)),
                button(text("Set In (I)").size(11.5))
                    .padding([6, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::SetInAtPlayhead),
                button(text("Set Out (O)").size(11.5))
                    .padding([6, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::SetOutAtPlayhead),
                button(text("Split (S)").size(11.5))
                    .padding([6, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::Segment(SegmentAction::SplitAtPlayhead)),
                container(text("")).width(Length::Fill),
                button(text("−").size(13))
                    .padding([4, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::ZoomBy(1.33)),
                button(text("Fit").size(11.5))
                    .padding([6, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::ZoomFit),
                button(text("+").size(13))
                    .padding([4, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::ZoomBy(0.75)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([7, 10])
        .width(Length::Fill)
        .style(theme::panel_card);

        let timeline = container(
            TimelineCanvas {
                duration: sess.info.duration,
                view_start: sess.view_start,
                view_end: sess.view_end,
                playhead: sess.playhead,
                cut_list: &sess.cut_list,
                keyframes: &sess.info.keyframes,
                snap_mode: self.snap_mode,
                waveform: sess.latest_waveform.as_ref(),
            }
            .view(Message::Timeline),
        )
        .width(Length::Fill)
        .height(172)
        .style(theme::panel_card);

        let left_stage = column![viewport_box, transport, timeline]
            .spacing(8)
            .width(Length::FillPortion(3))
            .height(Length::Fill);

        let right_sidebar = column![
            container(segment_list::view(
                &sess.cut_list,
                &sess.info.keyframes,
                self.snap_mode,
                Message::Segment,
            ))
            .height(Length::FillPortion(3)),
            container(track_panel::view(
                &sess.info.tracks,
                &sess.selected_streams,
                Message::ToggleStream,
            ))
            .height(Length::FillPortion(2)),
        ]
        .spacing(8)
        .width(310)
        .height(Length::Fill);

        container(
            row![left_stage, right_sidebar]
                .spacing(8)
                .height(Length::Fill),
        )
        .padding(8)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}

fn open_folder_in_os(dir: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(dir).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_core::{KeyframeIndex, TrackInfo, TrackKind};

    fn sample_media_info() -> MediaInfo {
        MediaInfo {
            path: PathBuf::from("demo.mp4"),
            format_name: "mp4".into(),
            file_size_bytes: 1_000_000,
            duration: TimestampUs::from_micros(10_000_000),
            start_time: TimestampUs::ZERO,
            tracks: vec![
                TrackInfo {
                    index: 0,
                    kind: TrackKind::Video,
                    codec_name: "h264".into(),
                    language: None,
                    title: None,
                    width: Some(1920),
                    height: Some(1080),
                    fps_num: Some(30),
                    fps_den: Some(1),
                    sample_rate: None,
                    channels: None,
                    bit_rate: None,
                    color_space: None,
                    default_selected: true,
                },
                TrackInfo {
                    index: 1,
                    kind: TrackKind::Audio,
                    codec_name: "aac".into(),
                    language: Some("eng".into()),
                    title: None,
                    width: None,
                    height: None,
                    fps_num: None,
                    fps_den: None,
                    sample_rate: Some(48_000),
                    channels: Some(2),
                    bit_rate: None,
                    color_space: None,
                    default_selected: true,
                },
            ],
            keyframes: KeyframeIndex::from_unsorted(vec![
                TimestampUs::ZERO,
                TimestampUs::from_micros(2_000_000),
                TimestampUs::from_micros(4_000_000),
                TimestampUs::from_micros(6_000_000),
                TimestampUs::from_micros(8_000_000),
            ]),
            chapters: Vec::new(),
            probe_source: ProbeSource::PureRustMp4,
            probe_elapsed_us: 1_200,
        }
    }

    #[tokio::test]
    async fn test_app_state_edit_undo_redo_and_export_modal_flow() {
        let (mut app, _) = AppState::boot(None);
        // Ensure tools exist so MediaProbed can spawn decoder safely.
        assert!(app.tools.is_some());

        let _ = app.update(Message::MediaProbed(Ok(sample_media_info())));
        assert!(app.session.is_some());
        assert_eq!(app.title(), "SnipMux — demo.mp4");

        // Scrub to 3s, set in-point, scrub to 7s, split, undo, redo.
        let _ = app.update(Message::Seek(TimestampUs::from_micros(3_000_000)));
        let _ = app.update(Message::SetInAtPlayhead);
        let _ = app.update(Message::Seek(TimestampUs::from_micros(6_000_000)));
        let _ = app.update(Message::Segment(SegmentAction::SplitAtPlayhead));

        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);
        let _ = app.update(Message::Undo);
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 1);
        let _ = app.update(Message::Redo);
        assert_eq!(app.session.as_ref().unwrap().cut_list.segments().len(), 2);

        // Toggle audio stream off, cycle snap mode, open & close export modal.
        let _ = app.update(Message::ToggleStream(1));
        assert!(!app.session.as_ref().unwrap().selected_streams.contains(&1));
        let _ = app.update(Message::CycleSnapMode);
        assert_eq!(app.snap_mode, SnapMode::NearestKeyframe);

        let _ = app.update(Message::OpenExportModal);
        assert!(app.export_open);
        let _ = app.update(Message::ExportModal(ExportModalAction::SetMode(
            ExportMode::Separate,
        )));
        assert_eq!(app.export_mode, ExportMode::Separate);
        let _ = app.update(Message::ExportModal(ExportModalAction::Close));
        assert!(!app.export_open);
    }
}
