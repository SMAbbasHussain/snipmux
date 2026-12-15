use crate::theme;
use iced::widget::{button, column, container, progress_bar, row, text};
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
    Done(Vec<PathBuf>),
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    segments: &[EffectiveSegment],
    cut_mode: CutMode,
    smart_reencode_edges: usize,
    stream_count: usize,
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
    let is_running = matches!(phase, ExportPhase::Running(_));

    let (title_label, badge_text, badge_color) = match cut_mode {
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
    };

    let title_row = row![
        text(title_label).size(18).color(theme::TEXT_PRIMARY),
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
    .size(12.5)
    .font(Font::MONOSPACE)
    .color(theme::TEXT_MUTED);

    let mut body = column![title_row, summary].spacing(12);

    if has_keyframe_warning {
        body = body.push(
            container(
                text("Warning: One or more segments start between keyframes (Exact mode). Stream copy may freeze briefly until the next IDR keyframe. Switch to Previous Keyframe snap for instant clean playback.")
                    .size(11.5)
                    .color(theme::ACCENT_AMBER),
            )
            .padding(10)
            .width(Length::Fill)
            .style(theme::pill_badge(theme::ACCENT_AMBER)),
        );
    }

    // Export mode toggle
    let mode_row = row![
        text("Multi-segment:").size(12).color(theme::TEXT_MUTED),
        button(text("Merge into 1 file").size(12))
            .padding([6, 12])
            .style(theme::active_pill_button(mode == ExportMode::Merge))
            .on_press_maybe(
                (!is_running).then(|| on_action(ExportModalAction::SetMode(ExportMode::Merge)))
            ),
        button(text("Separate clips").size(12))
            .padding([6, 12])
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
            button(text(format!(".{ext}")).size(12).font(Font::MONOSPACE))
                .padding([5, 11])
                .style(theme::active_pill_button(container_ext == ext))
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::SetContainer(ext_owned))),
                ),
        );
    }

    body = body.push(mode_row).push(container_row);

    if has_subtitles {
        let sub_options: &[(&str, SubtitleExportMode)] = &[
            ("Off", SubtitleExportMode::None),
            (".srt", SubtitleExportMode::Sidecar(SubtitleFormat::Srt)),
            (".vtt", SubtitleExportMode::Sidecar(SubtitleFormat::Vtt)),
            ("Soft-Mux", SubtitleExportMode::SoftMux),
            ("Burn-In", SubtitleExportMode::BurnIn),
        ];
        let mut sub_row = row![text("Subtitles:").size(12).color(theme::TEXT_MUTED)]
            .spacing(6)
            .align_y(Alignment::Center);
        for &(label, opt) in sub_options {
            sub_row = sub_row.push(
                button(text(label).size(11.5).font(Font::MONOSPACE))
                    .padding([5, 9])
                    .style(theme::active_pill_button(subtitle_mode == opt))
                    .on_press_maybe(
                        (!is_running).then(|| on_action(ExportModalAction::SetSubtitleExport(opt))),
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
        ExportPhase::Done(paths) => {
            let first = paths.first().cloned();
            let label = if paths.len() == 1 {
                format!("Saved: {}", paths[0].display())
            } else {
                format!(
                    "Saved {} files to {}",
                    paths.len(),
                    paths[0]
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                )
            };
            let mut done_col = column![
                text(label)
                    .size(12)
                    .font(Font::MONOSPACE)
                    .color(theme::ACCENT_CYAN),
            ]
            .spacing(8);
            if let Some(p) = first
                && let Some(dir) = p.parent()
            {
                done_col = done_col.push(
                    button(text("Open Output Folder").size(12))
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
                        .size(12)
                        .color(theme::ACCENT_CORAL),
                )
                .padding(10)
                .width(Length::Fill)
                .style(theme::pill_badge(theme::ACCENT_CORAL)),
            );
        }
    }

    let footer = if is_running {
        row![
            button(text("Cancel Export").size(12.5))
                .padding([8, 16])
                .style(theme::danger_button)
                .on_press(on_action(ExportModalAction::CancelExport)),
        ]
        .spacing(10)
    } else {
        let can_start = !segments.is_empty() && stream_count > 0;
        row![
            button(text("Close").size(12.5))
                .padding([8, 16])
                .style(theme::secondary_button)
                .on_press(on_action(ExportModalAction::Close)),
            button(text("Choose Output & Export").size(12.5))
                .padding([8, 18])
                .style(theme::primary_button)
                .on_press_maybe(can_start.then(|| on_action(ExportModalAction::StartExport))),
        ]
        .spacing(10)
    };

    let card = container(column![body, footer].spacing(18))
        .padding(22)
        .width(540)
        .style(theme::modal_card);

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(theme::modal_backdrop)
        .into()
}
