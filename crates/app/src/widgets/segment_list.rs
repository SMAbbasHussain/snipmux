use crate::theme;
use iced::widget::{button, checkbox, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Color, Element, Font, Length};
use media_core::{CutList, CutMode, KeyframeIndex, SilenceConfig, SnapMode, TimestampUs};

#[derive(Debug, Clone)]
pub enum SegmentAction {
    Select(u64),
    Toggle(u64),
    Delete(u64),
    JumpTo(TimestampUs),
    SplitAtPlayhead,
    AddAtPlayhead,
    InvertAll,
    LoadChapters,
    ResetAll,
    StartRename(u64),
    RenameChanged(String),
    CommitRename,
    CancelRename,
    SetSilenceDb(f32),
    AutoSplitSilence,
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    cut_list: &'a CutList,
    keyframes: &'a KeyframeIndex,
    cut_mode: CutMode,
    chapter_count: usize,
    has_waveform: bool,
    silence_cfg: SilenceConfig,
    renaming: Option<(u64, &'a str)>,
    on_action: impl Fn(SegmentAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let snap_for_preview = match cut_mode {
        CutMode::KeyframeSnap(s) => s,
        CutMode::SmartCut => SnapMode::Exact,
    };
    let effective = cut_list.effective_cut_ranges(keyframes, snap_for_preview);
    let enabled_count = effective.len();
    let total_kept_us: i64 = effective.iter().map(|e| e.effective_duration().0).sum();
    let active_id = cut_list.active_segment_id();
    let can_delete = cut_list.segments().len() > 1;

    let header = row![
        text("SEGMENTS").size(11).color(theme::TEXT_MUTED),
        text(format!(
            "{enabled_count} kept · {}",
            TimestampUs(total_kept_us).format_hms_ms()
        ))
        .size(11)
        .font(Font::MONOSPACE)
        .color(theme::ACCENT_CYAN),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut quick_actions = row![
        button(text("Split").size(11))
            .padding([4, 8])
            .style(theme::secondary_button)
            .on_press(on_action(SegmentAction::SplitAtPlayhead)),
        button(text("+ Add").size(11))
            .padding([4, 8])
            .style(theme::secondary_button)
            .on_press(on_action(SegmentAction::AddAtPlayhead)),
        button(text("Invert").size(11))
            .padding([4, 8])
            .style(theme::secondary_button)
            .on_press(on_action(SegmentAction::InvertAll)),
        button(text("Reset").size(11))
            .padding([4, 8])
            .style(theme::secondary_button)
            .on_press(on_action(SegmentAction::ResetAll)),
    ]
    .spacing(5);

    if chapter_count > 0 {
        quick_actions = quick_actions.push(
            button(text(format!("Ch({chapter_count})")).size(11))
                .padding([4, 8])
                .style(theme::active_pill_button(true))
                .on_press(on_action(SegmentAction::LoadChapters)),
        );
    }

    // Compact pure-Rust silence auto-split controls (instant over PeakPyramid).
    let silence_bar = container(
        row![
            text("Silence:").size(10.5).color(theme::TEXT_MUTED),
            db_preset_btn(-40.0, silence_cfg.threshold_db, on_action),
            db_preset_btn(-32.0, silence_cfg.threshold_db, on_action),
            db_preset_btn(-24.0, silence_cfg.threshold_db, on_action),
            button(text("Auto-Cut").size(10.5))
                .padding([3, 8])
                .style(theme::secondary_button)
                .on_press_maybe(has_waveform.then(|| on_action(SegmentAction::AutoSplitSilence))),
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding([5, 7])
    .width(Length::Fill)
    .style(theme::panel_card);

    let mut list = column![].spacing(6);
    for seg in cut_list.segments() {
        let is_active = Some(seg.id) == active_id;
        let eff = effective.iter().find(|e| e.source_id == seg.id);
        let warn_keyframe =
            cut_mode != CutMode::SmartCut && eff.is_some_and(|e| e.requires_keyframe_warning);
        let smart_edge = cut_mode == CutMode::SmartCut
            && !keyframes.is_empty()
            && !keyframes.is_keyframe(seg.start, media_core::timeline::KEYFRAME_MATCH_TOLERANCE_US);
        let id = seg.id;
        let seg_start = seg.start;

        let is_renaming = renaming.is_some_and(|(rid, _)| rid == id);

        let label_widget: Element<'a, Message> = if let Some((_, draft)) = renaming
            && is_renaming
        {
            row![
                text_input("Segment name...", draft)
                    .size(11.5)
                    .padding([3, 6])
                    .on_input(move |s| on_action(SegmentAction::RenameChanged(s)))
                    .on_submit(on_action(SegmentAction::CommitRename)),
                button(text("OK").size(10))
                    .padding([3, 6])
                    .style(theme::primary_button)
                    .on_press(on_action(SegmentAction::CommitRename)),
                button(text("×").size(10))
                    .padding([3, 6])
                    .style(theme::secondary_button)
                    .on_press(on_action(SegmentAction::CancelRename)),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into()
        } else {
            let short_label = truncate_label(&seg.label, 18);
            row![
                button(text(short_label).size(11.5))
                    .padding([2, 6])
                    .style(theme::active_pill_button(is_active))
                    .on_press(on_action(SegmentAction::Select(id))),
                button(text("Ren").size(9.5))
                    .padding([2, 5])
                    .style(theme::secondary_button)
                    .on_press(on_action(SegmentAction::StartRename(id))),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into()
        };

        let mut top_row = row![
            checkbox(seg.enabled)
                .on_toggle(move |_| on_action(SegmentAction::Toggle(id)))
                .size(15),
            label_widget,
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if warn_keyframe {
            top_row = top_row.push(
                container(text("MID-GOP").size(9.5).font(Font::MONOSPACE))
                    .padding([1, 4])
                    .style(theme::pill_badge(theme::ACCENT_AMBER)),
            );
        } else if smart_edge {
            top_row = top_row.push(
                container(text("SMART").size(9.5).font(Font::MONOSPACE))
                    .padding([1, 4])
                    .style(theme::pill_badge(theme::ACCENT_BLUE)),
            );
        }

        let mut del_btn = button(text("×").size(13))
            .padding([1, 7])
            .style(theme::danger_button);
        if can_delete {
            del_btn = del_btn.on_press(on_action(SegmentAction::Delete(id)));
        }

        let header_line = row![top_row.width(Length::Fill), del_btn].align_y(Alignment::Center);

        let range_line = button(
            text(format!(
                "{} -> {} ({})",
                compact_ts(seg.start),
                compact_ts(seg.end),
                compact_ts(seg.duration())
            ))
            .size(10.0)
            .font(Font::MONOSPACE)
            .color(if seg.enabled {
                theme::TEXT_MUTED
            } else {
                Color::from_rgba(0.55, 0.58, 0.62, 0.45)
            }),
        )
        .padding([2, 4])
        .style(theme::secondary_button)
        .on_press(on_action(SegmentAction::JumpTo(seg_start)));

        let card = container(column![header_line, range_line].spacing(5))
            .padding([7, 8])
            .width(Length::Fill)
            .style(theme::panel_card);

        list = list.push(card);
    }

    container(
        column![
            header,
            quick_actions,
            silence_bar,
            scrollable(list).height(Length::Fill),
        ]
        .spacing(7),
    )
    .padding(10)
    .width(Length::Fill)
    .height(Length::Fill)
    .style(theme::panel_card)
    .into()
}

fn db_preset_btn<'a, Message: Clone + 'a>(
    db: f32,
    current_db: f32,
    on_action: impl Fn(SegmentAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let active = (db - current_db).abs() < 1.0;
    button(
        text(format!("{}dB", db as i32))
            .size(10)
            .font(Font::MONOSPACE),
    )
    .padding([3, 5])
    .style(theme::active_pill_button(active))
    .on_press(on_action(SegmentAction::SetSilenceDb(db)))
    .into()
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn compact_ts(t: TimestampUs) -> String {
    let full = t.format_hms_ms();
    full.strip_prefix("00:").unwrap_or(&full).to_string()
}
