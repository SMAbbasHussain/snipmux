use crate::theme;
use iced::widget::{button, column, container, progress_bar, row, scrollable, text, text_input};
use iced::{Alignment, Color, Element, Font, Length};
use media_core::{SubtitleFormat, SubtitleIssue, SubtitleIssueKind, SubtitleTrack, TimestampUs};
use media_engine::{TranscribeProgress, WhisperModelPreset};
use std::path::Path;

#[derive(Debug, Clone)]
pub enum SubtitleAction {
    ImportFileDialog,
    ExtractEmbedded(usize),
    ExportSidecarDialog(SubtitleFormat),
    AddCueAtPlayhead,
    ClearTrack,
    JumpToCue(u64, TimestampUs),
    StartEditCue(u64),
    EditCueDraftChanged(String),
    CommitCueEdit,
    CancelCueEdit,
    NudgeCueStart { id: u64, delta_us: i64 },
    NudgeCueEnd { id: u64, delta_us: i64 },
    SetCueStartToPlayhead(u64),
    SetCueEndToPlayhead(u64),
    SplitCueAtPlayhead(u64),
    MergeCueWithNext(u64),
    DeleteCue(u64),
    ShiftAll(i64),
    FixOverlaps,
    JumpToNextIssue,
    ToggleWhisperPanel,
    SetWhisperPreset(WhisperModelPreset),
    CycleWhisperLanguage,
    ToggleWhisperGpu,
    PickWhisperModelFile,
    StartTranscribe,
    CancelTranscribe,
}

#[derive(Debug, Clone, Default)]
pub enum TranscribePhase {
    #[default]
    Idle,
    Running(TranscribeProgress),
    Error(String),
}

pub fn format_issue_summary(kind: &SubtitleIssueKind) -> String {
    match kind {
        SubtitleIssueKind::InvalidTiming => "Invalid timing (end <= start)".into(),
        SubtitleIssueKind::EmptyText => "Empty subtitle text".into(),
        SubtitleIssueKind::Overlap { overlap_us, .. } => {
            format!("Overlaps next cue by {} ms", overlap_us / 1_000)
        }
        SubtitleIssueKind::HighCps { cps } => format!("Reading speed high ({cps:.1} CPS)"),
        SubtitleIssueKind::TooShort { duration } => {
            format!("Cue too short ({} ms)", duration.0 / 1_000)
        }
        SubtitleIssueKind::TooLong { duration } => {
            format!("Cue too long ({:.1}s)", duration.as_secs_f64())
        }
        SubtitleIssueKind::TooManyLines { lines } => format!("Too many lines ({lines})"),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    track: Option<&'a SubtitleTrack>,
    issues: &'a [SubtitleIssue],
    embedded_sub_stream: Option<usize>,
    has_audio_stream: bool,
    editing_cue: Option<(u64, &'a str)>,
    whisper_expanded: bool,
    whisper_preset: WhisperModelPreset,
    whisper_language: &'a str,
    whisper_use_gpu: bool,
    whisper_model_path: Option<&'a Path>,
    transcribe_phase: &'a TranscribePhase,
    on_action: impl Fn(SubtitleAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let cue_count = track.map_or(0, SubtitleTrack::len);
    let issue_count = issues.len();
    let is_transcribing = matches!(transcribe_phase, TranscribePhase::Running(_));
    let show_whisper_body = whisper_expanded
        || is_transcribing
        || matches!(transcribe_phase, TranscribePhase::Error(_));

    let issue_badge = if issue_count == 0 {
        container(text("0 issues").size(10).font(Font::MONOSPACE))
            .padding([2, 6])
            .style(theme::pill_badge(theme::ACCENT_CYAN))
    } else {
        container(
            text(format!("{issue_count} issue(s)"))
                .size(10)
                .font(Font::MONOSPACE),
        )
        .padding([2, 6])
        .style(theme::pill_badge(theme::ACCENT_AMBER))
    };

    let header = row![
        text("SUBTITLES").size(11).color(theme::TEXT_MUTED),
        text(format!("{cue_count} cue(s)"))
            .size(11)
            .font(Font::MONOSPACE)
            .color(theme::ACCENT_CYAN),
        container(text("")).width(Length::Fill),
        issue_badge,
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let mut io_row = row![
        button(text("Import").size(10))
            .padding([4, 6])
            .style(theme::secondary_button)
            .on_press(on_action(SubtitleAction::ImportFileDialog)),
        button(text("+ Cue").size(10))
            .padding([4, 6])
            .style(theme::secondary_button)
            .on_press(on_action(SubtitleAction::AddCueAtPlayhead)),
    ]
    .spacing(4);

    if let Some(sub_idx) = embedded_sub_stream {
        io_row = io_row.push(
            button(text("Extract").size(10))
                .padding([4, 6])
                .style(theme::active_pill_button(true))
                .on_press(on_action(SubtitleAction::ExtractEmbedded(sub_idx))),
        );
    }

    if cue_count > 0 {
        io_row = io_row
            .push(
                button(text(".srt").size(10).font(Font::MONOSPACE))
                    .padding([4, 6])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::ExportSidecarDialog(
                        SubtitleFormat::Srt,
                    ))),
            )
            .push(
                button(text(".vtt").size(10).font(Font::MONOSPACE))
                    .padding([4, 6])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::ExportSidecarDialog(
                        SubtitleFormat::Vtt,
                    ))),
            )
            .push(
                button(text("Clear").size(10))
                    .padding([4, 6])
                    .style(theme::danger_button)
                    .on_press(on_action(SubtitleAction::ClearTrack)),
            );
    }

    // Collapsible Offline Whisper AI Card (collapses cleanly when cues exist so the cue list has generous height!)
    let whisper_toggle_row = row![
        text("LOCAL WHISPER AI").size(10).color(theme::ACCENT_BLUE),
        container(text("")).width(Length::Fill),
        button(
            text(if show_whisper_body { "Hide" } else { "Show" })
                .size(9.5)
                .font(Font::MONOSPACE)
        )
        .padding([2, 6])
        .style(theme::secondary_button)
        .on_press(on_action(SubtitleAction::ToggleWhisperPanel)),
    ]
    .align_y(Alignment::Center);

    let mut whisper_col = column![whisper_toggle_row].spacing(5);

    if show_whisper_body {
        let mut preset_row = row![].spacing(4);
        for preset in WhisperModelPreset::ALL {
            let short_name = match preset {
                WhisperModelPreset::TinyEn => "tiny",
                WhisperModelPreset::BaseEn => "base",
                WhisperModelPreset::Small => "small",
                WhisperModelPreset::Medium => "med",
            };
            let active = *preset == whisper_preset;
            preset_row = preset_row.push(
                button(text(short_name).size(10).font(Font::MONOSPACE))
                    .padding([3, 6])
                    .style(theme::active_pill_button(active))
                    .on_press_maybe(
                        (!is_transcribing)
                            .then(|| on_action(SubtitleAction::SetWhisperPreset(*preset))),
                    ),
            );
        }

        let model_label = match whisper_model_path {
            Some(p) => p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("model.bin")
                .to_string(),
            None => format!("Missing {} — pick .bin", whisper_preset.filename()),
        };

        let whisper_controls = row![
            button(
                text(format!("Lang: {whisper_language}"))
                    .size(10)
                    .font(Font::MONOSPACE),
            )
            .padding([3, 6])
            .style(theme::secondary_button)
            .on_press_maybe(
                (!is_transcribing).then(|| on_action(SubtitleAction::CycleWhisperLanguage))
            ),
            button(
                text(if whisper_use_gpu { "GPU" } else { "CPU" })
                    .size(10)
                    .font(Font::MONOSPACE),
            )
            .padding([3, 6])
            .style(theme::active_pill_button(whisper_use_gpu))
            .on_press_maybe(
                (!is_transcribing).then(|| on_action(SubtitleAction::ToggleWhisperGpu))
            ),
            button(text("Model...").size(10))
                .padding([3, 6])
                .style(theme::secondary_button)
                .on_press_maybe(
                    (!is_transcribing).then(|| on_action(SubtitleAction::PickWhisperModelFile)),
                ),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        whisper_col = whisper_col.push(preset_row).push(whisper_controls).push(
            text(model_label).size(10).font(Font::MONOSPACE).color(
                if whisper_model_path.is_some() {
                    theme::TEXT_MUTED
                } else {
                    theme::ACCENT_AMBER
                },
            ),
        );

        match transcribe_phase {
            TranscribePhase::Running(prog) => {
                whisper_col = whisper_col
                    .push(progress_bar(0.0..=1.0, prog.fraction).girth(6))
                    .push(
                        row![
                            text(&prog.status).size(10.5).color(theme::TEXT_PRIMARY),
                            container(text("")).width(Length::Fill),
                            button(text("Cancel").size(10))
                                .padding([3, 8])
                                .style(theme::danger_button)
                                .on_press(on_action(SubtitleAction::CancelTranscribe)),
                        ]
                        .align_y(Alignment::Center),
                    );
            }
            TranscribePhase::Error(err) => {
                whisper_col = whisper_col
                    .push(
                        text(err)
                            .size(10)
                            .font(Font::MONOSPACE)
                            .color(theme::ACCENT_CORAL),
                    )
                    .push(
                        button(text("Transcribe Offline").size(11))
                            .padding([5, 10])
                            .width(Length::Fill)
                            .style(theme::primary_button)
                            .on_press_maybe(
                                (has_audio_stream && whisper_model_path.is_some())
                                    .then(|| on_action(SubtitleAction::StartTranscribe)),
                            ),
                    );
            }
            TranscribePhase::Idle => {
                whisper_col = whisper_col.push(
                    button(text("Transcribe Offline").size(11))
                        .padding([5, 10])
                        .width(Length::Fill)
                        .style(theme::primary_button)
                        .on_press_maybe(
                            (has_audio_stream && whisper_model_path.is_some())
                                .then(|| on_action(SubtitleAction::StartTranscribe)),
                        ),
                );
            }
        }
    }

    let whisper_card = container(whisper_col)
        .padding([6, 8])
        .width(Length::Fill)
        .style(theme::panel_card);

    let mut content = column![header, io_row, whisper_card].spacing(6);

    if let Some(sub_track) = track
        && !sub_track.is_empty()
    {
        // Global timing shift + lint auto-fix bar
        let lint_bar = row![
            button(text("-0.1s").size(10).font(Font::MONOSPACE))
                .padding([3, 6])
                .style(theme::secondary_button)
                .on_press(on_action(SubtitleAction::ShiftAll(-100_000))),
            button(text("+0.1s").size(10).font(Font::MONOSPACE))
                .padding([3, 6])
                .style(theme::secondary_button)
                .on_press(on_action(SubtitleAction::ShiftAll(100_000))),
            button(text("Fix Overlaps").size(10))
                .padding([3, 6])
                .style(theme::secondary_button)
                .on_press(on_action(SubtitleAction::FixOverlaps)),
            button(text("Next Issue").size(10))
                .padding([3, 6])
                .style(theme::active_pill_button(issue_count > 0))
                .on_press_maybe(
                    (issue_count > 0).then(|| on_action(SubtitleAction::JumpToNextIssue)),
                ),
        ]
        .spacing(4);
        content = content.push(lint_bar);

        // Active cue inspector
        if let Some(active_cue) = sub_track.active_cue() {
            let cid = active_cue.id;
            let is_last_cue = sub_track.cues().last().is_some_and(|last| last.id == cid);
            let cps = active_cue.cps();
            let cps_label = if cps.is_finite() {
                format!("{cps:.1} CPS")
            } else {
                ">99 CPS".to_string()
            };
            let cps_color = if !cps.is_finite() || cps > 20.0 {
                theme::ACCENT_AMBER
            } else {
                theme::ACCENT_CYAN
            };
            let is_editing = editing_cue.is_some_and(|(eid, _)| eid == cid);

            let cue_header = row![
                text(format!(
                    "{} -> {}",
                    compact_ts(active_cue.start),
                    compact_ts(active_cue.end)
                ))
                .size(10.5)
                .font(Font::MONOSPACE)
                .color(theme::TEXT_PRIMARY),
                container(text("")).width(Length::Fill),
                text(cps_label)
                    .size(10)
                    .font(Font::MONOSPACE)
                    .color(cps_color),
            ]
            .align_y(Alignment::Center);

            let editor_widget: Element<'a, Message> = if let Some((_, draft)) = editing_cue
                && is_editing
            {
                column![
                    text_input("Subtitle text (use \\n for line break)...", draft)
                        .size(11.5)
                        .padding([4, 6])
                        .on_input(move |s| on_action(SubtitleAction::EditCueDraftChanged(s)))
                        .on_submit(on_action(SubtitleAction::CommitCueEdit)),
                    row![
                        button(text("Save (Enter)").size(10))
                            .padding([3, 8])
                            .style(theme::primary_button)
                            .on_press(on_action(SubtitleAction::CommitCueEdit)),
                        button(text("Cancel (Esc)").size(10))
                            .padding([3, 8])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::CancelCueEdit)),
                    ]
                    .spacing(4),
                ]
                .spacing(4)
                .into()
            } else {
                row![
                    text(&active_cue.text)
                        .size(11.5)
                        .color(theme::TEXT_PRIMARY)
                        .width(Length::Fill),
                    button(text("Edit").size(10))
                        .padding([3, 7])
                        .style(theme::secondary_button)
                        .on_press(on_action(SubtitleAction::StartEditCue(cid))),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into()
            };

            let cue_ops = row![
                button(text("In=PH").size(10))
                    .padding([3, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::SetCueStartToPlayhead(cid))),
                button(text("Out=PH").size(10))
                    .padding([3, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::SetCueEndToPlayhead(cid))),
                button(text("Split").size(10))
                    .padding([3, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::SplitCueAtPlayhead(cid))),
                button(text("Merge").size(10))
                    .padding([3, 5])
                    .style(theme::secondary_button)
                    .on_press_maybe(
                        (!is_last_cue).then(|| on_action(SubtitleAction::MergeCueWithNext(cid))),
                    ),
                button(text("×").size(11))
                    .padding([2, 6])
                    .style(theme::danger_button)
                    .on_press(on_action(SubtitleAction::DeleteCue(cid))),
            ]
            .spacing(4);

            let nudge_row = row![
                text("Nudge:").size(9.5).color(theme::TEXT_MUTED),
                button(text("In-").size(9.5).font(Font::MONOSPACE))
                    .padding([2, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::NudgeCueStart {
                        id: cid,
                        delta_us: -100_000,
                    })),
                button(text("In+").size(9.5).font(Font::MONOSPACE))
                    .padding([2, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::NudgeCueStart {
                        id: cid,
                        delta_us: 100_000,
                    })),
                button(text("Out-").size(9.5).font(Font::MONOSPACE))
                    .padding([2, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::NudgeCueEnd {
                        id: cid,
                        delta_us: -100_000,
                    })),
                button(text("Out+").size(9.5).font(Font::MONOSPACE))
                    .padding([2, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::NudgeCueEnd {
                        id: cid,
                        delta_us: 100_000,
                    })),
            ]
            .spacing(4)
            .align_y(Alignment::Center);

            let mut inspector_col =
                column![cue_header, editor_widget, cue_ops, nudge_row].spacing(5);

            // Show specific lint issue details for the active cue.
            let active_issue_texts: Vec<String> = issues
                .iter()
                .filter(|i| i.cue_id == cid)
                .map(|i| format_issue_summary(&i.kind))
                .collect();
            if !active_issue_texts.is_empty() {
                inspector_col = inspector_col.push(
                    container(
                        text(active_issue_texts.join(" · "))
                            .size(9.5)
                            .color(theme::ACCENT_AMBER),
                    )
                    .padding([3, 6])
                    .width(Length::Fill)
                    .style(theme::pill_badge(theme::ACCENT_AMBER)),
                );
            }

            let inspector = container(inspector_col)
                .padding([6, 8])
                .width(Length::Fill)
                .style(theme::panel_card);

            content = content.push(inspector);
        }

        // Scrollable cue list
        let active_id = sub_track.active_cue_id();
        let mut cue_list = column![].spacing(4);
        for (idx, cue) in sub_track.cues().iter().enumerate() {
            let cid = cue.id;
            let cstart = cue.start;
            let is_active = Some(cid) == active_id;
            let has_issue = issues.iter().any(|i| i.cue_id == cid);
            let single_line = cue.text.replace('\n', " / ");
            let preview = if single_line.chars().count() > 38 {
                let mut s: String = single_line.chars().take(36).collect();
                s.push_str("..");
                s
            } else if single_line.is_empty() {
                "(empty cue)".to_string()
            } else {
                single_line
            };

            let mut top = row![
                text(format!("#{}", idx + 1))
                    .size(10)
                    .font(Font::MONOSPACE)
                    .color(if is_active {
                        theme::ACCENT_CYAN
                    } else {
                        theme::TEXT_MUTED
                    }),
                text(format!(
                    "{} -> {}",
                    compact_ts(cue.start),
                    compact_ts(cue.end)
                ))
                .size(10)
                .font(Font::MONOSPACE)
                .color(theme::TEXT_MUTED),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            if has_issue {
                top = top.push(
                    container(text("!").size(9.5).font(Font::MONOSPACE))
                        .padding([0, 4])
                        .style(theme::pill_badge(theme::ACCENT_AMBER)),
                );
            }

            let cue_btn = button(
                column![
                    top,
                    text(preview).size(11).color(if is_active {
                        theme::TEXT_PRIMARY
                    } else {
                        Color::from_rgb(0.78, 0.82, 0.88)
                    }),
                ]
                .spacing(2),
            )
            .padding([5, 7])
            .width(Length::Fill)
            .style(theme::active_pill_button(is_active))
            .on_press(on_action(SubtitleAction::JumpToCue(cid, cstart)));

            cue_list = cue_list.push(cue_btn);
        }

        content = content.push(scrollable(cue_list).height(Length::Fill));
    } else {
        content = content.push(
            container(
                text("Drop an .srt, .vtt, or .ass file, click Extract for embedded captions, click + Cue, or transcribe offline with Whisper.")
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
            )
            .padding(10)
            .width(Length::Fill)
            .style(theme::panel_card),
        );
    }

    container(content)
        .padding(10)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::panel_card)
        .into()
}

fn compact_ts(t: TimestampUs) -> String {
    let full = t.format_hms_ms();
    full.strip_prefix("00:").unwrap_or(&full).to_string()
}
