use crate::theme;
use iced::widget::{button, checkbox, column, container, row, scrollable, text};
use iced::{Alignment, Element, Font, Length};
use media_core::{CutList, KeyframeIndex, SnapMode, TimestampUs};

#[derive(Debug, Clone)]
pub enum SegmentAction {
    Select(u64),
    Toggle(u64),
    Delete(u64),
    JumpTo(TimestampUs),
    SplitAtPlayhead,
    ResetAll,
}

pub fn view<'a, Message: Clone + 'a>(
    cut_list: &'a CutList,
    keyframes: &'a KeyframeIndex,
    snap_mode: SnapMode,
    on_action: impl Fn(SegmentAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let effective = cut_list.effective_cut_ranges(keyframes, snap_mode);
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

    let quick_actions = row![
        button(text("Split (S)").size(11.5))
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(on_action(SegmentAction::SplitAtPlayhead)),
        button(text("Reset").size(11.5))
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(on_action(SegmentAction::ResetAll)),
    ]
    .spacing(6);

    let mut list = column![].spacing(6);
    for seg in cut_list.segments() {
        let is_active = Some(seg.id) == active_id;
        let eff = effective.iter().find(|e| e.source_id == seg.id);
        let warn_keyframe = eff.is_some_and(|e| e.requires_keyframe_warning);
        let id = seg.id;
        let seg_start = seg.start;

        let mut top_row = row![
            checkbox(seg.enabled)
                .on_toggle(move |_| on_action(SegmentAction::Toggle(id)))
                .size(15),
            button(text(&seg.label).size(12))
                .padding([2, 6])
                .style(theme::active_pill_button(is_active))
                .on_press(on_action(SegmentAction::Select(id))),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if warn_keyframe {
            top_row = top_row.push(
                container(text("MID-GOP").size(9.5).font(Font::MONOSPACE))
                    .padding([1, 4])
                    .style(theme::pill_badge(theme::ACCENT_AMBER)),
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
                "{} -> {}  ({})",
                seg.start.format_hms_ms(),
                seg.end.format_hms_ms(),
                seg.duration().format_hms_ms()
            ))
            .size(10.5)
            .font(Font::MONOSPACE)
            .color(if seg.enabled {
                theme::TEXT_MUTED
            } else {
                Color::from_rgba(0.55, 0.58, 0.62, 0.45)
            }),
        )
        .padding([2, 2])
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
            scrollable(list).height(Length::Fill),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .height(Length::Fill)
    .style(theme::panel_card)
    .into()
}

use iced::Color;
