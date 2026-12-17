use crate::icons;
use crate::theme;
use crate::widgets::hint;
use iced::widget::{
    button, checkbox, column, container, opaque, progress_bar, row, rule, scrollable, text,
};
use iced::{Alignment, Element, Font, Length, Padding};
use media_core::{AudioExportFormat, ExportPreset};
use media_engine::{BatchItemResult, BatchOperation, BatchQueueProgress};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum BatchModalAction {
    AddFilesDialog,
    RemoveFile(usize),
    ClearFiles,
    SetOperation(BatchOperation),
    ToggleNormalizeLufs(bool),
    ToggleHwEncode(bool),
    StartBatch,
    CancelBatch,
    Close,
    OpenOutputFolder(PathBuf),
}

#[derive(Debug, Clone, Default)]
pub enum BatchPhase {
    #[default]
    Ready,
    Running(BatchQueueProgress),
    Cancelling,
    Done {
        output_dir: PathBuf,
        results: Vec<BatchItemResult>,
    },
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    files: &'a [PathBuf],
    operation: &'a BatchOperation,
    normalize_lufs: bool,
    use_hw_encode: bool,
    phase: &'a BatchPhase,
    on_action: impl Fn(BatchModalAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let is_running = matches!(phase, BatchPhase::Running(_) | BatchPhase::Cancelling);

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
    .on_press_maybe((!is_running).then(|| on_action(BatchModalAction::Close)));

    let title_row = row![
        text("Batch Folder Queue Processor")
            .size(16.5)
            .font(theme::FONT_UI_SEMIBOLD)
            .color(theme::TEXT_PRIMARY),
        container(
            text(format!("{} FILES", files.len()))
                .size(9.5)
                .font(theme::FONT_MONO_SEMIBOLD)
        )
        .padding([3, 7])
        .style(theme::micro_badge(theme::ACCENT_TEAL)),
        container(text("")).width(Length::Fill),
        close_x,
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let subtitle = text("Apply lossless remuxing, quick-share presets, audio extraction, or black-frame trimming across an entire batch of files in parallel.")
        .size(11.5)
        .color(theme::TEXT_MUTED);

    let ops: [(&'static str, BatchOperation); 8] = [
        (
            "Remux .mp4",
            BatchOperation::Remux {
                container: "mp4".into(),
            },
        ),
        (
            "Remux .mkv",
            BatchOperation::Remux {
                container: "mkv".into(),
            },
        ),
        (
            "Discord 10MB",
            BatchOperation::Preset {
                preset: ExportPreset::Discord10MB,
                normalize_lufs,
                use_hw_encode,
            },
        ),
        (
            "9:16 Shorts",
            BatchOperation::Preset {
                preset: ExportPreset::Shorts9x16,
                normalize_lufs,
                use_hw_encode,
            },
        ),
        (
            "H.265",
            BatchOperation::Preset {
                preset: ExportPreset::HevcArchive,
                normalize_lufs,
                use_hw_encode,
            },
        ),
        (
            "Audio .mp3",
            BatchOperation::Preset {
                preset: ExportPreset::AudioOnly(AudioExportFormat::Mp3),
                normalize_lufs,
                use_hw_encode,
            },
        ),
        (
            "Audio .wav",
            BatchOperation::Preset {
                preset: ExportPreset::AudioOnly(AudioExportFormat::Wav),
                normalize_lufs,
                use_hw_encode,
            },
        ),
        (
            "Trim Black",
            BatchOperation::AutoTrimBlack {
                container: "mp4".into(),
            },
        ),
    ];

    let mut op_row_a = row![].spacing(3);
    let mut op_row_b = row![].spacing(3);
    for (idx, (lbl, op)) in ops.into_iter().enumerate() {
        let active = match (operation, &op) {
            (BatchOperation::Remux { container: a }, BatchOperation::Remux { container: b }) => {
                a == b
            }
            (BatchOperation::AutoTrimBlack { .. }, BatchOperation::AutoTrimBlack { .. }) => true,
            (
                BatchOperation::Preset { preset: a, .. },
                BatchOperation::Preset { preset: b, .. },
            ) => a == b,
            _ => false,
        };
        let btn = button(text(lbl).size(10.5).font(if active {
            theme::FONT_UI_SEMIBOLD
        } else {
            theme::FONT_UI_MEDIUM
        }))
        .padding([4, 9])
        .style(theme::segmented_item(active))
        .on_press_maybe((!is_running).then(|| on_action(BatchModalAction::SetOperation(op))));
        if idx < 4 {
            op_row_a = op_row_a.push(btn);
        } else {
            op_row_b = op_row_b.push(btn);
        }
    }

    let op_block = column![
        container(op_row_a).padding(2).style(theme::segmented_track),
        container(op_row_b).padding(2).style(theme::segmented_track),
    ]
    .spacing(4);

    let mut body = column![
        column![title_row, subtitle].spacing(4),
        rule::horizontal(1).style(theme::hairline_rule),
        row![
            text("Operation")
                .size(12)
                .font(theme::FONT_UI_MEDIUM)
                .color(theme::TEXT_SECONDARY)
                .width(Length::Fixed(86.0)),
            op_block,
        ]
        .spacing(10)
        .align_y(Alignment::Start),
    ]
    .spacing(12);

    if let BatchOperation::Preset { preset, .. } = operation {
        let mut opts_row = row![
            checkbox(normalize_lufs)
                .label("Normalize −14 LUFS")
                .on_toggle_maybe(
                    (!is_running)
                        .then_some(move |v| on_action(BatchModalAction::ToggleNormalizeLufs(v))),
                )
                .size(14)
                .text_size(11.5)
                .style(theme::studio_checkbox),
        ]
        .spacing(14)
        .align_y(Alignment::Center);
        if !preset.is_audio_only() {
            opts_row = opts_row.push(
                checkbox(use_hw_encode)
                    .label("GPU hardware encode")
                    .on_toggle_maybe(
                        (!is_running)
                            .then_some(move |v| on_action(BatchModalAction::ToggleHwEncode(v))),
                    )
                    .size(14)
                    .text_size(11.5)
                    .style(theme::studio_checkbox),
            );
        }
        body = body.push(
            row![
                text("Options")
                    .size(12)
                    .font(theme::FONT_UI_MEDIUM)
                    .color(theme::TEXT_SECONDARY)
                    .width(Length::Fixed(86.0)),
                opts_row,
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }

    let queue_toolbar = row![
        hint::tip_bottom(
            button(
                row![
                    icons::icon(icons::PLUS, 12.0, theme::TEXT_ON_ACCENT),
                    text("Add Media Files").size(11.5).font(theme::FONT_UI_SEMIBOLD),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 11])
            .style(theme::primary_button)
            .on_press_maybe((!is_running).then(|| on_action(BatchModalAction::AddFilesDialog))),
            "Add Files to Queue",
            "Select multiple video or audio files to process in parallel (or drag & drop files here).",
            None,
        ),
        container(text("")).width(Length::Fill),
        button(text("Clear").size(11).font(theme::FONT_UI_MEDIUM))
            .padding([4, 9])
            .style(theme::ghost_danger_button)
            .on_press_maybe(
                (!is_running && !files.is_empty()).then(|| on_action(BatchModalAction::ClearFiles)),
            ),
    ]
    .align_y(Alignment::Center);
    body = body.push(queue_toolbar);

    let mut list_col = column![].spacing(4);
    if files.is_empty() {
        list_col = list_col.push(
            container(
                text("No files queued yet — click \"Add Media Files\" or drag & drop clips onto this window.")
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
            )
            .padding([18, 12])
            .width(Length::Fill)
            .center_x(Length::Fill),
        );
    } else {
        for (idx, path) in files.iter().enumerate() {
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("media");
            let item_row = row![
                text(format!("#{}", idx + 1))
                    .size(10.5)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::ACCENT_TEAL)
                    .width(Length::Fixed(28.0)),
                text(fname)
                    .size(11.5)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_PRIMARY)
                    .width(Length::Fill),
                button(icons::icon(icons::CLOSE, 11.5, theme::TEXT_MUTED))
                    .padding([3, 5])
                    .style(theme::ghost_danger_button)
                    .on_press_maybe(
                        (!is_running).then(|| on_action(BatchModalAction::RemoveFile(idx))),
                    ),
            ]
            .spacing(6)
            .align_y(Alignment::Center);
            list_col = list_col.push(
                container(item_row)
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(theme::flat_row_card(false, true)),
            );
        }
    }

    body = body.push(
        container(
            scrollable(list_col)
                .height(Length::Fixed(180.0))
                .style(theme::studio_scrollable),
        )
        .padding([4, 6])
        .width(Length::Fill)
        .style(theme::surface_card),
    );

    match phase {
        BatchPhase::Ready => {}
        BatchPhase::Running(prog) => {
            let frac = if prog.fraction.is_finite() {
                prog.fraction.clamp(0.0, 1.0)
            } else {
                0.0
            };
            body = body.push(
                column![
                    progress_bar(0.0..=1.0, frac)
                        .girth(8)
                        .style(theme::studio_progress_bar),
                    row![
                        text(&prog.current_file)
                            .size(11)
                            .font(Font::MONOSPACE)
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
                .spacing(6),
            );
        }
        BatchPhase::Cancelling => {
            body = body.push(
                text("Cancelling remaining batch jobs…")
                    .size(11.5)
                    .color(theme::ACCENT_AMBER),
            );
        }
        BatchPhase::Done {
            output_dir,
            results,
        } => {
            let ok_count = results.iter().filter(|r| r.output.is_ok()).count();
            let err_count = results.len().saturating_sub(ok_count);
            let banner_text = if err_count == 0 {
                format!(
                    "Batch complete: {ok_count} / {} file(s) succeeded",
                    results.len()
                )
            } else {
                format!("Batch finished: {ok_count} succeeded, {err_count} failed")
            };
            let mut done_col = column![
                row![
                    text(banner_text)
                        .size(11.5)
                        .font(theme::FONT_UI_SEMIBOLD)
                        .color(if err_count == 0 {
                            theme::ACCENT_TEAL
                        } else {
                            theme::ACCENT_AMBER
                        })
                        .width(Length::Fill),
                    button(text("Open Folder").size(11).font(theme::FONT_UI_SEMIBOLD))
                        .padding([5, 10])
                        .style(theme::secondary_button)
                        .on_press(on_action(BatchModalAction::OpenOutputFolder(
                            output_dir.clone(),
                        ))),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(5);
            if err_count > 0 {
                let mut err_lines: Vec<String> = results
                    .iter()
                    .filter_map(|r| {
                        let err = r.output.as_ref().err()?;
                        let fname = r
                            .input
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("file");
                        Some(format!("• {fname}: {err}"))
                    })
                    .take(4)
                    .collect();
                if err_count > 4 {
                    err_lines.push(format!("(+{} more failures)", err_count - 4));
                }
                done_col = done_col.push(
                    text(err_lines.join("\n"))
                        .size(10)
                        .font(Font::MONOSPACE)
                        .color(theme::TEXT_SECONDARY),
                );
            }
            body = body.push(
                container(done_col)
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(theme::callout_banner(if err_count == 0 {
                        theme::ACCENT_TEAL
                    } else {
                        theme::ACCENT_AMBER
                    })),
            );
        }
        BatchPhase::Failed(err) => {
            body = body.push(
                container(text(err).size(11).color(theme::ACCENT_RAZOR))
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(theme::callout_banner(theme::ACCENT_RAZOR)),
            );
        }
    }

    let footer = match phase {
        BatchPhase::Running(_) => row![
            container(text("")).width(Length::Fill),
            button(text("Cancel Batch").size(12).font(theme::FONT_UI_SEMIBOLD))
                .padding([7, 14])
                .style(theme::danger_button)
                .on_press(on_action(BatchModalAction::CancelBatch)),
        ],
        BatchPhase::Cancelling => row![
            container(text("")).width(Length::Fill),
            button(text("Cancelling…").size(12).font(theme::FONT_UI_SEMIBOLD))
                .padding([7, 14])
                .style(theme::danger_button),
        ],
        _ => row![
            button(text("Close").size(12).font(theme::FONT_UI_MEDIUM))
                .padding([7, 14])
                .style(theme::secondary_button)
                .on_press(on_action(BatchModalAction::Close)),
            container(text("")).width(Length::Fill),
            button(
                text(format!("Run Batch ({})", operation.label()))
                    .size(12)
                    .font(theme::FONT_UI_SEMIBOLD),
            )
            .padding([7, 16])
            .style(theme::primary_button)
            .on_press_maybe((!files.is_empty()).then(|| on_action(BatchModalAction::StartBatch))),
        ],
    };

    body = body
        .push(rule::horizontal(1).style(theme::hairline_rule))
        .push(footer);

    let card = container(
        scrollable(container(body).padding(Padding {
            top: 0.0,
            right: 12.0,
            bottom: 0.0,
            left: 0.0,
        }))
        .style(theme::studio_scrollable),
    )
    .padding(20)
    .width(Length::Fixed(620.0))
    .max_height(640.0)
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
