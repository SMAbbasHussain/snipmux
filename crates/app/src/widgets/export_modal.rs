use crate::theme;
use iced::widget::{button, column, container, opaque, progress_bar, row, scrollable, text};
use iced::{Alignment, Element, Font, Length};
use media_core::{CutMode, EffectiveSegment, SubtitleFormat, TimestampUs};
use media_engine::{ExportMode, ExportProgress, SubtitleExportMode};
use std::path::PathBuf;

pub const CONTAINERS: &[&str] = &["mp4", "mkv", "mov", "webm"];

#[derive(Debug, Clone)]
pub enum ExportModalAction {
    SetMode(ExportMode),
    SetContainer(String),
    SetSubtitleExport(SubtitleExportMode),
    StartExport,
    CancelExport,
    Close,
    OpenOutputFolder(PathBuf),
}

#[derive(Debug, Clone)]
pub enum ExportPhase {
    Ready,
    Running(ExportProgress),
    Cancelling,
    Done(Vec<PathBuf>),
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    segments: &[EffectiveSegment],
    cut_mode: CutMode,
    smart_reencode_edges: usize,
    stream_count: usize,
    has_video_stream: bool,
    mode: ExportMode,
    container_ext: &str,
    has_subtitles: bool,
    subtitle_mode: SubtitleExportMode,
    phase: &'a ExportPhase,
    on_action: impl Fn(ExportModalAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let total_us: i64 = segments.iter().map(|s| s.effective_duration().0).sum();
    let has_keyframe_warning =
        cut_mode != CutMode::SmartCut && segments.iter().any(|s| s.requires_keyframe_warning);
    let is_running = matches!(phase, ExportPhase::Running(_) | ExportPhase::Cancelling);
    let is_burn_in = has_subtitles && subtitle_mode == SubtitleExportMode::BurnIn;

    let (title_label, badge_text, badge_color) = if is_burn_in {
        (
            "Burn-In Subtitle Export",
            "VIDEO RE-ENCODE · AUDIO COPY".to_string(),
            theme::ACCENT_BLUE,
        )
    } else {
        match cut_mode {
            CutMode::SmartCut if smart_reencode_edges > 0 => (
                "Smart Cut Export",
                format!("SMART CUT · {smart_reencode_edges} PARTIAL GOP"),
                theme::ACCENT_BLUE,
            ),
            CutMode::SmartCut => (
                "Smart Cut Export",
                "100% STREAM COPY (ALIGNED)".to_string(),
                theme::ACCENT_CYAN,
            ),
            CutMode::KeyframeSnap(_) => (
                "Lossless Export (-c copy)",
                "ZERO RE-ENCODE".to_string(),
                theme::ACCENT_CYAN,
            ),
        }
    };

    let title_row = row![
        text(title_label).size(17).color(theme::TEXT_PRIMARY),
        container(text(badge_text).size(10).font(Font::MONOSPACE))
            .padding([3, 7])
            .style(theme::pill_badge(badge_color)),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let summary = text(format!(
        "{} segment(s) · {} total · {} stream(s) mapped",
        segments.len(),
        TimestampUs(total_us).format_hms_ms(),
        stream_count
    ))
    .size(12)
    .font(Font::MONOSPACE)
    .color(theme::TEXT_MUTED);

    let mut body = column![title_row, summary].spacing(10);

    if has_keyframe_warning {
        body = body.push(
            container(
                text("Warning: One or more segments start between keyframes (Exact mode). Stream copy may freeze briefly until the next IDR keyframe. Switch to Previous Keyframe snap or Smart Cut for instant clean playback.")
                    .size(11.0)
                    .color(theme::ACCENT_AMBER),
            )
            .padding(8)
            .width(Length::Fill)
            .style(theme::pill_badge(theme::ACCENT_AMBER)),
        );
    }

    // Export mode toggle
    let mode_row = row![
        text("Multi-segment:").size(12).color(theme::TEXT_MUTED),
        button(text("Merge into 1 file").size(11.5))
            .padding([5, 11])
            .style(theme::active_pill_button(mode == ExportMode::Merge))
            .on_press_maybe(
                (!is_running).then(|| on_action(ExportModalAction::SetMode(ExportMode::Merge)))
            ),
        button(text("Separate clips").size(11.5))
            .padding([5, 11])
            .style(theme::active_pill_button(mode == ExportMode::Separate))
            .on_press_maybe(
                (!is_running).then(|| on_action(ExportModalAction::SetMode(ExportMode::Separate)))
            ),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    // Container format selector
    let mut container_row = row![text("Container:").size(12).color(theme::TEXT_MUTED)]
        .spacing(8)
        .align_y(Alignment::Center);
    for &ext in CONTAINERS {
        let ext_owned = ext.to_string();
        container_row = container_row.push(
            button(text(format!(".{ext}")).size(11.5).font(Font::MONOSPACE))
                .padding([5, 10])
                .style(theme::active_pill_button(container_ext == ext))
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::SetContainer(ext_owned))),
                ),
        );
    }

    body = body.push(mode_row).push(container_row);

    if has_subtitles {
        let sub_options: &[(&str, SubtitleExportMode, bool)] = &[
            ("Off", SubtitleExportMode::None, true),
            (
                ".srt",
                SubtitleExportMode::Sidecar(SubtitleFormat::Srt),
                true,
            ),
            (
                ".vtt",
                SubtitleExportMode::Sidecar(SubtitleFormat::Vtt),
                true,
            ),
            ("Soft-Mux", SubtitleExportMode::SoftMux, true),
            ("Burn-In", SubtitleExportMode::BurnIn, has_video_stream),
        ];
        let mut sub_row = row![text("Subtitles:").size(12).color(theme::TEXT_MUTED)]
            .spacing(6)
            .align_y(Alignment::Center);
        for &(label, opt, enabled) in sub_options {
            sub_row = sub_row.push(
                button(text(label).size(11.0).font(Font::MONOSPACE))
                    .padding([5, 9])
                    .style(theme::active_pill_button(subtitle_mode == opt))
                    .on_press_maybe(
                        (!is_running && enabled)
                            .then(|| on_action(ExportModalAction::SetSubtitleExport(opt))),
                    ),
            );
        }
        body = body.push(sub_row);
        if subtitle_mode == SubtitleExportMode::BurnIn {
            body = body.push(
                container(
                    text("Burn-In hardcodes remapped ASS captions into video pixels (re-encodes video, stream-copies audio).")
                        .size(11.0)
                        .color(theme::ACCENT_BLUE),
                )
                .padding(8)
                .width(Length::Fill)
                .style(theme::pill_badge(theme::ACCENT_BLUE)),
            );
        }
    }

    match phase {
        ExportPhase::Ready => {}
        ExportPhase::Running(prog) => {
            body = body.push(
                column![
                    progress_bar(0.0..=1.0, prog.fraction).girth(8),
                    row![
                        text(&prog.status).size(12).color(theme::TEXT_PRIMARY),
                        text(format!("{:.0}%", prog.fraction * 100.0))
                            .size(12)
                            .font(Font::MONOSPACE)
                            .color(theme::ACCENT_CYAN),
                    ]
                    .spacing(10),
                ]
                .spacing(6),
            );
        }
        ExportPhase::Cancelling => {
            body = body.push(
                container(
                    text("Cancelling export and cleaning up temporary files...")
                        .size(12)
                        .color(theme::ACCENT_AMBER),
                )
                .padding(8)
                .width(Length::Fill)
                .style(theme::pill_badge(theme::ACCENT_AMBER)),
            );
        }
        ExportPhase::Done(paths) => {
            let first = paths.first().cloned();
            let label = match paths.as_slice() {
                [] => "Export completed.".to_string(),
                [single] => format!("Saved: {}", single.display()),
                [head, ..] => format!(
                    "Saved {} files to {}",
                    paths.len(),
                    head.parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                ),
            };
            let mut done_col = column![
                text(label)
                    .size(11.5)
                    .font(Font::MONOSPACE)
                    .color(theme::ACCENT_CYAN),
            ]
            .spacing(8);
            if let Some(p) = first
                && let Some(dir) = p.parent()
            {
                done_col = done_col.push(
                    button(text("Open Output Folder").size(11.5))
                        .padding([6, 12])
                        .style(theme::secondary_button)
                        .on_press(on_action(ExportModalAction::OpenOutputFolder(
                            dir.to_path_buf(),
                        ))),
                );
            }
            body = body.push(
                container(done_col)
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::pill_badge(theme::ACCENT_CYAN)),
            );
        }
        ExportPhase::Failed(err) => {
            body = body.push(
                container(
                    text(format!("Export failed: {err}"))
                        .size(11.5)
                        .color(theme::ACCENT_CORAL),
                )
                .padding(10)
                .width(Length::Fill)
                .style(theme::pill_badge(theme::ACCENT_CORAL)),
            );
        }
    }

    let footer = match phase {
        ExportPhase::Running(_) => row![
            button(text("Cancel Export").size(12))
                .padding([8, 16])
                .style(theme::danger_button)
                .on_press(on_action(ExportModalAction::CancelExport)),
        ]
        .spacing(10),
        ExportPhase::Cancelling => row![
            button(text("Cancelling...").size(12))
                .padding([8, 16])
                .style(theme::danger_button),
        ]
        .spacing(10),
        _ => {
            let can_start = !segments.is_empty() && stream_count > 0;
            row![
                button(text("Close").size(12))
                    .padding([8, 16])
                    .style(theme::secondary_button)
                    .on_press(on_action(ExportModalAction::Close)),
                button(text("Choose Output & Export").size(12))
                    .padding([8, 18])
                    .style(theme::primary_button)
                    .on_press_maybe(can_start.then(|| on_action(ExportModalAction::StartExport))),
            ]
            .spacing(10)
        }
    };

    let scrollable_body = container(scrollable(body).height(Length::Shrink)).max_height(360);

    let card = container(column![scrollable_body, footer].spacing(14))
        .padding(20)
        .width(530)
        .style(theme::modal_card);

    opaque(
        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(theme::modal_backdrop),
    )
}
