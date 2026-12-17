use crate::icons;
use crate::theme;
use crate::widgets::export_modal::{CONTAINERS, ExportPhase};
use crate::widgets::hint;
use iced::widget::{
    button, checkbox, column, container, opaque, progress_bar, row, rule, scrollable, text,
};
use iced::{Alignment, Element, Font, Length, Padding};
use media_core::{JoinCompatibility, JoinItem};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum JoinModalAction {
    AddFilesDialog,
    MoveUp(usize),
    MoveDown(usize),
    Remove(usize),
    ClearAll,
    SetContainer(String),
    ToggleReencode(bool),
    StartJoin,
    CancelJoin,
    Close,
    OpenOutputFolder(PathBuf),
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    items: &'a [JoinItem],
    compat: &'a JoinCompatibility,
    container_ext: &str,
    reencode: bool,
    probing_count: usize,
    phase: &'a ExportPhase,
    on_action: impl Fn(JoinModalAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let is_running = matches!(phase, ExportPhase::Running(_) | ExportPhase::Cancelling);

    let badge = if items.len() < 2 {
        ("ADD >= 2 CLIPS", theme::TEXT_MUTED)
    } else if reencode {
        ("NORMALIZE & RE-ENCODE", theme::ACCENT_ICE)
    } else if compat.lossless_compatible {
        ("100% LOSSLESS COPY", theme::ACCENT_TEAL)
    } else {
        ("MISMATCH DETECTED", theme::ACCENT_AMBER)
    };

    let close_x = button(icons::icon(
        icons::CLOSE,
        14.0,
        if is_running {
            theme::TEXT_DISABLED
        } else {
            theme::TEXT_MUTED
        },
    ))
    .padding([5, 6])
    .style(theme::ghost_button)
    .on_press_maybe((!is_running).then(|| on_action(JoinModalAction::Close)));

    let title_row = row![
        text("Batch Join / Lossless Merge")
            .size(16.5)
            .font(theme::FONT_UI_SEMIBOLD)
            .color(theme::TEXT_PRIMARY),
        container(text(badge.0).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
            .padding([3, 7])
            .style(theme::micro_badge(badge.1)),
        container(text("")).width(Length::Fill),
        close_x,
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let summary = text(format!(
        "{} file(s) queued · {} total{}",
        items.len(),
        compat.total_duration.format_hms_ms(),
        if probing_count > 0 {
            format!(" · indexing {probing_count}…")
        } else {
            String::new()
        }
    ))
    .size(11.5)
    .font(Font::MONOSPACE)
    .color(theme::TEXT_MUTED);

    let queue_toolbar = row![
        hint::tip_top(
            button(
                row![
                    icons::icon(icons::PLUS, 12.0, theme::TEXT_ON_ACCENT),
                    text("Add Files…").size(11.5).font(theme::FONT_UI_SEMIBOLD),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 11])
            .style(theme::primary_button)
            .on_press_maybe((!is_running).then(|| on_action(JoinModalAction::AddFilesDialog))),
            "Add Media Files",
            "Pick two or more clips to append to the sequential merge queue.",
            None,
        ),
        container(text("")).width(Length::Fill),
        button(text("Clear Queue").size(11).font(theme::FONT_UI_MEDIUM))
            .padding([4, 9])
            .style(theme::ghost_danger_button)
            .on_press_maybe(
                (!is_running && !items.is_empty()).then(|| on_action(JoinModalAction::ClearAll)),
            ),
    ]
    .align_y(Alignment::Center);

    let mut queue_col = column![].spacing(5);
    if items.is_empty() {
        queue_col = queue_col.push(
            container(
                text("Click 'Add Files…' to queue multiple clips in order. Matching clips merge instantaneously with zero re-encoding.")
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
            )
            .padding(14)
            .width(Length::Fill)
            .style(theme::surface_card),
        );
    } else {
        let len = items.len();
        for (i, item) in items.iter().enumerate() {
            let mut specs = Vec::new();
            if let Some(ref vc) = item.video_codec {
                specs.push(vc.to_ascii_uppercase());
            }
            if let Some((w, h)) = item.resolution {
                specs.push(format!("{w}×{h}"));
            }
            if let Some(ref ac) = item.audio_codec {
                specs.push(ac.to_ascii_uppercase());
            }
            specs.push(item.duration.format_hms_ms());

            let item_row = container(
                row![
                    text(format!("#{}", i + 1))
                        .size(11)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(theme::ACCENT_TEAL)
                        .width(Length::Fixed(24.0)),
                    column![
                        text(item.display_name())
                            .size(12)
                            .font(theme::FONT_UI_MEDIUM)
                            .color(theme::TEXT_PRIMARY),
                        text(specs.join(" · "))
                            .size(10)
                            .font(Font::MONOSPACE)
                            .color(theme::TEXT_MUTED),
                    ]
                    .spacing(1)
                    .width(Length::Fill),
                    button(text("↑").size(11).font(Font::MONOSPACE))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press_maybe(
                            (!is_running && i > 0).then(|| on_action(JoinModalAction::MoveUp(i))),
                        ),
                    button(text("↓").size(11).font(Font::MONOSPACE))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press_maybe(
                            (!is_running && i + 1 < len)
                                .then(|| on_action(JoinModalAction::MoveDown(i))),
                        ),
                    button(icons::icon(icons::CLOSE, 12.0, theme::TEXT_MUTED))
                        .padding([4, 5])
                        .style(theme::ghost_danger_button)
                        .on_press_maybe(
                            (!is_running).then(|| on_action(JoinModalAction::Remove(i)))
                        ),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([6, 8])
            .width(Length::Fill)
            .style(theme::flat_row_card(false, true));
            queue_col = queue_col.push(item_row);
        }
    }

    let mut body = column![
        column![title_row, summary].spacing(4),
        rule::horizontal(1).style(theme::hairline_rule),
        queue_toolbar,
        container(
            scrollable(container(queue_col).padding(Padding {
                top: 0.0,
                right: 10.0,
                bottom: 0.0,
                left: 0.0,
            }))
            .height(Length::Shrink)
            .style(theme::studio_scrollable),
        )
        .max_height(190),
    ]
    .spacing(10);

    if items.len() >= 2 && !compat.lossless_compatible && !reencode {
        let mut preview_warns: Vec<String> = compat.warnings.iter().take(3).cloned().collect();
        if compat.warnings.len() > 3 {
            preview_warns.push(format!("(+{} more mismatches)", compat.warnings.len() - 3));
        }
        body = body.push(
            container(
                column![
                    text("Stream parameters differ across clips — enable 'Normalize & Re-Encode' below for guaranteed playback:")
                        .size(11)
                        .font(theme::FONT_UI_MEDIUM)
                        .color(theme::ACCENT_AMBER),
                    text(preview_warns.join("\n"))
                        .size(10)
                        .font(Font::MONOSPACE)
                        .color(theme::TEXT_SECONDARY),
                ]
                .spacing(4),
            )
            .padding([8, 10])
            .width(Length::Fill)
            .style(theme::callout_banner(theme::ACCENT_AMBER)),
        );
    }

    let mut container_btns = row![].spacing(2);
    for &ext in CONTAINERS {
        let active = container_ext == ext;
        let ext_owned = ext.to_string();
        container_btns = container_btns.push(
            button(text(format!(".{ext}")).size(11).font(if active {
                theme::FONT_MONO_SEMIBOLD
            } else {
                Font::MONOSPACE
            }))
            .padding([4, 10])
            .style(theme::segmented_item(active))
            .on_press_maybe(
                (!is_running).then(|| on_action(JoinModalAction::SetContainer(ext_owned))),
            ),
        );
    }

    let options_row = row![
        text("Container")
            .size(11.5)
            .font(theme::FONT_UI_MEDIUM)
            .color(theme::TEXT_SECONDARY),
        container(container_btns)
            .padding(2)
            .style(theme::segmented_track),
        container(text("")).width(Length::Fill),
        checkbox(reencode)
            .label("Normalize & Re-Encode")
            .on_toggle_maybe(
                (!is_running).then_some(move |v| on_action(JoinModalAction::ToggleReencode(v)))
            )
            .size(14)
            .text_size(11.5)
            .style(theme::studio_checkbox),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    body = body.push(options_row);

    match phase {
        ExportPhase::Ready => {}
        ExportPhase::Running(prog) => {
            let frac = if prog.fraction.is_finite() {
                prog.fraction.clamp(0.0, 1.0)
            } else {
                0.0
            };
            body = body.push(
                column![
                    progress_bar(0.0..=1.0, frac)
                        .girth(7)
                        .style(theme::studio_progress_bar),
                    row![
                        text(&prog.status)
                            .size(11)
                            .color(theme::TEXT_SECONDARY)
                            .width(Length::Fill),
                        text(format!("{:.0}%", frac * 100.0))
                            .size(11)
                            .font(theme::FONT_MONO_SEMIBOLD)
                            .color(theme::ACCENT_TEAL),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                ]
                .spacing(5),
            );
        }
        ExportPhase::Cancelling => {
            body = body.push(
                container(
                    text("Cancelling batch join…")
                        .size(11)
                        .color(theme::ACCENT_AMBER),
                )
                .padding([6, 9])
                .width(Length::Fill)
                .style(theme::callout_banner(theme::ACCENT_AMBER)),
            );
        }
        ExportPhase::Done(paths) => {
            let first = paths.first().cloned();
            let msg = first
                .as_ref()
                .map(|p| format!("Merged output: {}", p.display()))
                .unwrap_or_else(|| "Batch join completed.".into());
            let mut done_col = column![
                text(msg)
                    .size(11)
                    .font(Font::MONOSPACE)
                    .color(theme::ACCENT_TEAL),
            ]
            .spacing(6);
            if let Some(p) = first
                && let Some(dir) = p.parent()
            {
                done_col = done_col.push(
                    button(
                        text("Open Output Folder")
                            .size(11)
                            .font(theme::FONT_UI_MEDIUM),
                    )
                    .padding([5, 10])
                    .style(theme::secondary_button)
                    .on_press(on_action(JoinModalAction::OpenOutputFolder(
                        dir.to_path_buf(),
                    ))),
                );
            }
            body = body.push(
                container(done_col)
                    .padding(9)
                    .width(Length::Fill)
                    .style(theme::callout_banner(theme::ACCENT_TEAL)),
            );
        }
        ExportPhase::Failed(err) => {
            body = body.push(
                container(
                    text(format!("Batch join failed: {err}"))
                        .size(11)
                        .color(theme::ACCENT_RAZOR),
                )
                .padding(9)
                .width(Length::Fill)
                .style(theme::callout_banner(theme::ACCENT_RAZOR)),
            );
        }
    }

    let can_start = items.len() >= 2 && probing_count == 0 && !is_running;
    let footer = match phase {
        ExportPhase::Running(_) => row![
            container(text("")).width(Length::Fill),
            button(text("Cancel Join").size(12).font(theme::FONT_UI_MEDIUM))
                .padding([7, 16])
                .style(theme::danger_button)
                .on_press(on_action(JoinModalAction::CancelJoin)),
        ]
        .align_y(Alignment::Center),
        ExportPhase::Cancelling => row![
            container(text("")).width(Length::Fill),
            button(text("Cancelling…").size(12).font(theme::FONT_UI_MEDIUM))
                .padding([7, 16])
                .style(theme::danger_button),
        ]
        .align_y(Alignment::Center),
        _ => row![
            container(text("")).width(Length::Fill),
            button(text("Close").size(12).font(theme::FONT_UI_MEDIUM))
                .padding([7, 16])
                .style(theme::ghost_button)
                .on_press(on_action(JoinModalAction::Close)),
            button(
                text("Choose Output & Merge")
                    .size(12)
                    .font(theme::FONT_UI_SEMIBOLD),
            )
            .padding([7, 18])
            .style(theme::primary_button)
            .on_press_maybe(can_start.then(|| on_action(JoinModalAction::StartJoin))),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    };

    let scrollable_body = container(
        scrollable(container(body).padding(Padding {
            top: 0.0,
            right: 12.0,
            bottom: 0.0,
            left: 0.0,
        }))
        .height(Length::Shrink)
        .style(theme::studio_scrollable),
    )
    .max_height(420);

    let card = container(
        column![
            scrollable_body,
            rule::horizontal(1).style(theme::hairline_rule),
            footer,
        ]
        .spacing(14),
    )
    .padding(22)
    .width(600)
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
