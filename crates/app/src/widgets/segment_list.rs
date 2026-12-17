use crate::icons;
use crate::theme;
use crate::widgets::hint;
use iced::widget::{button, checkbox, column, container, row, rule, scrollable, text, text_input};
use iced::{Alignment, Element, Font, Length};
use media_core::{CutList, CutMode, EffectiveSegment, KeyframeIndex, SilenceConfig, TimestampUs};
use std::collections::HashSet;

const SEGMENT_ROW_HEIGHT: f32 = 64.0;
const SEGMENT_ROW_GAP: f32 = 6.0;
const SEGMENT_VIRTUAL_THRESHOLD: usize = 40;

#[derive(Debug, Clone)]
pub enum SegmentAction {
    Select(u64),
    Toggle(u64),
    Delete(u64),
    MoveUp(u64),
    MoveDown(u64),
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
    DetectScenes,
    TrimBlackFrames,
    SplitByDurationSecs(u64),
    SplitIntoNParts(usize),
    SplitByMaxSizeMb(u64),
    ScrollList { offset_y: f32, viewport_height: f32 },
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    cut_list: &'a CutList,
    keyframes: &'a KeyframeIndex,
    effective: &'a [EffectiveSegment],
    cut_mode: CutMode,
    chapter_count: usize,
    has_video: bool,
    has_waveform: bool,
    detect_busy: bool,
    silence_cfg: SilenceConfig,
    renaming: Option<(u64, &'a str)>,
    scroll_offset_y: f32,
    viewport_height: f32,
    on_action: impl Fn(SegmentAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let enabled_count = effective.len();
    let total_kept_us: i64 = effective.iter().map(|e| e.effective_duration().0).sum();
    let active_id = cut_list.active_segment_id();
    let can_delete = cut_list.segments().len() > 1;
    let warn_ids: HashSet<u64> = if cut_mode != CutMode::SmartCut {
        effective
            .iter()
            .filter(|e| e.requires_keyframe_warning)
            .map(|e| e.source_id)
            .collect()
    } else {
        HashSet::new()
    };

    let header = row![
        text("SEGMENTS")
            .size(10.5)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        container(text("")).width(Length::Fill),
        text(format!(
            "{enabled_count} kept · {}",
            compact_ts(TimestampUs(total_kept_us))
        ))
        .size(11)
        .font(theme::FONT_MONO_MEDIUM)
        .color(theme::ACCENT_TEAL),
    ]
    .align_y(Alignment::Center);

    let mut quick_actions = row![
        hint::tip_bottom(
            button(
                row![
                    icons::icon(icons::SCISSORS, 12.0, theme::TEXT_SECONDARY),
                    text("Split").size(11.5).font(theme::FONT_UI_MEDIUM),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 7])
            .style(theme::ghost_button)
            .on_press(on_action(SegmentAction::SplitAtPlayhead)),
            "Split Clip at Playhead",
            "Divide the clip at the current playhead into two separate clips.",
            Some("S"),
        ),
        hint::tip_bottom(
            button(
                row![
                    icons::icon(icons::PLUS, 12.0, theme::TEXT_SECONDARY),
                    text("Add").size(11.5).font(theme::FONT_UI_MEDIUM),
                ]
                .spacing(3)
                .align_y(Alignment::Center),
            )
            .padding([4, 7])
            .style(theme::ghost_button)
            .on_press(on_action(SegmentAction::AddAtPlayhead)),
            "Add Clip at Playhead",
            "Insert a new 5-second kept clip starting at the current playhead.",
            None,
        ),
        hint::tip_bottom(
            button(text("Invert").size(11.5).font(theme::FONT_UI_MEDIUM))
                .padding([4, 7])
                .style(theme::ghost_button)
                .on_press(on_action(SegmentAction::InvertAll)),
            "Invert Kept / Cut Clips",
            "Flip every kept clip to excluded and every excluded clip to kept.",
            None,
        ),
        hint::tip_bottom(
            button(text("Reset").size(11.5).font(theme::FONT_UI_MEDIUM))
                .padding([4, 7])
                .style(theme::ghost_button)
                .on_press(on_action(SegmentAction::ResetAll)),
            "Reset All Clips",
            "Restore a single full-length clip spanning the entire media file.",
            None,
        ),
    ]
    .spacing(2)
    .align_y(Alignment::Center);

    if chapter_count > 0 {
        quick_actions = quick_actions
            .push(container(text("")).width(Length::Fill))
            .push(hint::tip_left(
                button(
                    row![
                        icons::icon(icons::BOOKMARK, 11.5, theme::ACCENT_TEAL),
                        text(format!("{chapter_count}"))
                            .size(11)
                            .font(theme::FONT_MONO_MEDIUM),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .style(theme::tonal_toggle(true))
                .on_press(on_action(SegmentAction::LoadChapters)),
                "Load Embedded Chapters",
                "Replace clips using the file's built-in chapter markers.",
                None,
            ));
    }

    // Recessed silence auto-cut strip (no nested outer box soup)
    let db_track = container(
        row![
            db_preset_btn(-40.0, silence_cfg.threshold_db, on_action),
            db_preset_btn(-32.0, silence_cfg.threshold_db, on_action),
            db_preset_btn(-24.0, silence_cfg.threshold_db, on_action),
        ]
        .spacing(2),
    )
    .padding(2)
    .style(theme::segmented_track);

    let silence_bar = row![
        icons::icon(icons::WAVEFORM, 13.0, theme::TEXT_MUTED),
        db_track,
        container(text("")).width(Length::Fill),
        hint::tip_left(
            button(text("Auto-Cut").size(11).font(theme::FONT_UI_MEDIUM))
                .padding([4, 10])
                .style(theme::secondary_button)
                .on_press_maybe(has_waveform.then(|| on_action(SegmentAction::AutoSplitSilence))),
            "Auto-Cut Silences",
            "Analyze the audio waveform and automatically remove silent pauses below the selected dB threshold.",
            None,
        ),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let visual_detect_bar = row![
        icons::icon(icons::FILM, 12.5, theme::TEXT_MUTED),
        text(if detect_busy {
            "Analyzing video…"
        } else {
            "Visual Auto-Cut"
        })
        .size(10.5)
        .color(theme::TEXT_MUTED),
        container(text("")).width(Length::Fill),
        hint::tip_left(
            button(text("Scenes").size(10.5).font(theme::FONT_UI_MEDIUM))
                .padding([3, 8])
                .style(theme::secondary_button)
                .on_press_maybe(
                    (has_video && !detect_busy).then(|| on_action(SegmentAction::DetectScenes)),
                ),
            "Auto-Split Scene Changes",
            "Scan video frames for hard visual cuts and split the timeline into per-scene clips.",
            None,
        ),
        hint::tip_left(
            button(text("Trim Black").size(10.5).font(theme::FONT_UI_MEDIUM))
                .padding([3, 8])
                .style(theme::secondary_button)
                .on_press_maybe(
                    (has_video && !detect_busy).then(|| on_action(SegmentAction::TrimBlackFrames)),
                ),
            "Auto-Trim Black Frames",
            "Detect black intros, outros, and dead transitions (>=0.4s) and keep only non-black clips.",
            None,
        ),
    ]
    .spacing(5)
    .align_y(Alignment::Center);

    let chunk_split_bar = row![
        text("Split:")
            .size(10)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        hint::tip_bottom(
            button(text("30s").size(9.5).font(Font::MONOSPACE))
                .padding([2, 5])
                .style(theme::secondary_button)
                .on_press(on_action(SegmentAction::SplitByDurationSecs(30))),
            "Split Every 30 Seconds",
            "Divide the timeline into contiguous 30-second parts (ideal for status/story clips).",
            None,
        ),
        hint::tip_bottom(
            button(text("60s").size(9.5).font(Font::MONOSPACE))
                .padding([2, 5])
                .style(theme::secondary_button)
                .on_press(on_action(SegmentAction::SplitByDurationSecs(60))),
            "Split Every 60 Seconds",
            "Divide the timeline into contiguous 1-minute parts (ideal for Shorts/Reels).",
            None,
        ),
        hint::tip_bottom(
            button(text("5m").size(9.5).font(Font::MONOSPACE))
                .padding([2, 5])
                .style(theme::secondary_button)
                .on_press(on_action(SegmentAction::SplitByDurationSecs(300))),
            "Split Every 5 Minutes",
            "Divide long recordings into contiguous 5-minute chunks.",
            None,
        ),
        hint::tip_bottom(
            button(text("2×").size(9.5).font(Font::MONOSPACE))
                .padding([2, 5])
                .style(theme::secondary_button)
                .on_press(on_action(SegmentAction::SplitIntoNParts(2))),
            "Split Into 2 Equal Parts",
            "Cut the video cleanly into 2 equal-duration halves.",
            None,
        ),
        hint::tip_bottom(
            button(text("4×").size(9.5).font(Font::MONOSPACE))
                .padding([2, 5])
                .style(theme::secondary_button)
                .on_press(on_action(SegmentAction::SplitIntoNParts(4))),
            "Split Into 4 Equal Parts",
            "Cut the video cleanly into 4 equal-duration quarters.",
            None,
        ),
        container(text("")).width(Length::Fill),
        hint::tip_left(
            button(text("<10M").size(9.5).font(Font::MONOSPACE))
                .padding([2, 5])
                .style(theme::secondary_button)
                .on_press(on_action(SegmentAction::SplitByMaxSizeMb(10))),
            "Split Under 10 MB Chunks",
            "Auto-split into equal parts estimated to stay under 10 MB each (Discord/Slack free tier).",
            None,
        ),
        hint::tip_left(
            button(text("<50M").size(9.5).font(Font::MONOSPACE))
                .padding([2, 5])
                .style(theme::secondary_button)
                .on_press(on_action(SegmentAction::SplitByMaxSizeMb(50))),
            "Split Under 50 MB Chunks",
            "Auto-split into equal parts estimated to stay under 50 MB each.",
            None,
        ),
    ]
    .spacing(3)
    .align_y(Alignment::Center);

    let mut list = column![].spacing(SEGMENT_ROW_GAP);
    let all_segs = cut_list.segments();
    let total_segs = all_segs.len();
    let virtualize = total_segs > SEGMENT_VIRTUAL_THRESHOLD;
    let row_stride = SEGMENT_ROW_HEIGHT + SEGMENT_ROW_GAP;
    let (start_idx, end_idx) = if virtualize {
        let vp_h = viewport_height.max(360.0);
        let start = ((scroll_offset_y.max(0.0) / row_stride).floor() as usize)
            .saturating_sub(6)
            .min(total_segs.saturating_sub(1));
        let count = ((vp_h / row_stride).ceil() as usize + 14).max(20);
        (start, (start + count).min(total_segs))
    } else {
        (0, total_segs)
    };

    if virtualize && start_idx > 0 {
        let top_h = (start_idx as f32 * row_stride - SEGMENT_ROW_GAP).max(0.0);
        if top_h > 0.0 {
            list = list.push(container(text("")).height(Length::Fixed(top_h)));
        }
    }

    for (idx, seg) in all_segs[start_idx..end_idx].iter().enumerate() {
        let abs_idx = start_idx + idx;
        let can_move_up = total_segs > 1 && abs_idx > 0;
        let can_move_down = total_segs > 1 && abs_idx + 1 < total_segs;
        let is_active = Some(seg.id) == active_id;
        let warn_keyframe = seg.enabled && warn_ids.contains(&seg.id);
        let smart_edge = seg.enabled
            && cut_mode == CutMode::SmartCut
            && !keyframes.is_empty()
            && !keyframes.is_keyframe(seg.start, media_core::timeline::KEYFRAME_MATCH_TOLERANCE_US);
        let id = seg.id;

        let is_renaming = renaming.is_some_and(|(rid, _)| rid == id);

        let header_line: Element<'a, Message> = if let Some((_, draft)) = renaming
            && is_renaming
        {
            row![
                text_input("Segment name…", draft)
                    .size(12)
                    .padding([4, 7])
                    .style(theme::studio_text_input)
                    .on_input(move |s| on_action(SegmentAction::RenameChanged(s)))
                    .on_submit(on_action(SegmentAction::CommitRename)),
                button(text("Save").size(11).font(theme::FONT_UI_SEMIBOLD))
                    .padding([4, 8])
                    .style(theme::primary_button)
                    .on_press(on_action(SegmentAction::CommitRename)),
                button(icons::icon(icons::CLOSE, 12.0, theme::TEXT_SECONDARY))
                    .padding([5, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(SegmentAction::CancelRename)),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into()
        } else {
            let short_label = truncate_label(&seg.label, 19);
            let mut title_content = row![
                text(short_label)
                    .size(12.5)
                    .font(if is_active {
                        theme::FONT_UI_SEMIBOLD
                    } else {
                        theme::FONT_UI_MEDIUM
                    })
                    .color(if seg.enabled {
                        theme::TEXT_PRIMARY
                    } else {
                        theme::TEXT_MUTED
                    }),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            if warn_keyframe {
                title_content = title_content.push(
                    container(text("MID-GOP").size(9).font(theme::FONT_MONO_SEMIBOLD))
                        .padding([2, 5])
                        .style(theme::micro_badge(theme::ACCENT_AMBER)),
                );
            } else if smart_edge {
                title_content = title_content.push(
                    container(text("SMART").size(9).font(theme::FONT_MONO_SEMIBOLD))
                        .padding([2, 5])
                        .style(theme::micro_badge(theme::ACCENT_ICE)),
                );
            }
            title_content = title_content.push(container(text("")).width(Length::Fill));

            let title_btn = button(title_content)
                .padding([2, 4])
                .width(Length::Fill)
                .style(theme::ghost_button)
                .on_press(on_action(SegmentAction::Select(id)));

            let rename_btn = button(icons::icon(icons::EDIT, 12.0, theme::TEXT_MUTED))
                .padding([4, 5])
                .style(theme::ghost_button)
                .on_press(on_action(SegmentAction::StartRename(id)));

            let mut del_btn = button(icons::icon(
                icons::CLOSE,
                12.5,
                if can_delete {
                    theme::TEXT_MUTED
                } else {
                    theme::TEXT_DISABLED
                },
            ))
            .padding([4, 5])
            .style(theme::ghost_danger_button);
            if can_delete {
                del_btn = del_btn.on_press(on_action(SegmentAction::Delete(id)));
            }

            let mut row_items = row![
                checkbox(seg.enabled)
                    .on_toggle(move |_| on_action(SegmentAction::Toggle(id)))
                    .size(14)
                    .style(theme::studio_checkbox),
                title_btn,
            ]
            .spacing(2)
            .align_y(Alignment::Center);

            if total_segs > 1 {
                row_items = row_items
                    .push(
                        button(text("↑").size(11).font(theme::FONT_MONO_SEMIBOLD).color(
                            if can_move_up {
                                theme::TEXT_SECONDARY
                            } else {
                                theme::TEXT_DISABLED
                            },
                        ))
                        .padding([2, 4])
                        .style(theme::ghost_button)
                        .on_press_maybe(can_move_up.then(|| on_action(SegmentAction::MoveUp(id)))),
                    )
                    .push(
                        button(text("↓").size(11).font(theme::FONT_MONO_SEMIBOLD).color(
                            if can_move_down {
                                theme::TEXT_SECONDARY
                            } else {
                                theme::TEXT_DISABLED
                            },
                        ))
                        .padding([2, 4])
                        .style(theme::ghost_button)
                        .on_press_maybe(
                            can_move_down.then(|| on_action(SegmentAction::MoveDown(id))),
                        ),
                    );
            }

            row_items.push(rename_btn).push(del_btn).into()
        };

        // Clean borderless clickable timecode footer (proper en-dash, right-aligned duration).
        // Routes through `Select(id)` so clicking or double-tapping anywhere on the card
        // selects the clip, jumps to its start, and focuses/frames its duration on double-tap.
        let tc_color = if seg.enabled {
            theme::TEXT_SECONDARY
        } else {
            theme::TEXT_DISABLED
        };
        let dur_secs = seg.duration().as_secs_f64();
        let range_line = button(
            row![
                text(format!(
                    "{} – {}",
                    compact_ts(seg.start),
                    compact_ts(seg.end)
                ))
                .size(10.5)
                .font(Font::MONOSPACE)
                .color(tc_color),
                container(text("")).width(Length::Fill),
                text(format!("{dur_secs:.2}s"))
                    .size(10.5)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_MUTED),
            ]
            .align_y(Alignment::Center),
        )
        .padding([2, 4])
        .width(Length::Fill)
        .style(theme::ghost_button)
        .on_press(on_action(SegmentAction::Select(id)));

        let rail_color = if is_active && seg.enabled {
            theme::ACCENT_TEAL
        } else if seg.enabled {
            theme::ACCENT_TEAL_BORDER
        } else {
            theme::BORDER_SUBTLE
        };

        let rail = container(text(""))
            .width(Length::Fixed(3.0))
            .height(Length::Fixed(if is_renaming { 46.0 } else { 40.0 }))
            .style(theme::accent_rail(rail_color));

        let card_inner = row![
            rail,
            column![header_line, range_line]
                .spacing(4)
                .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut card = container(card_inner)
            .padding([7, 8])
            .width(Length::Fill)
            .style(theme::flat_row_card(is_active, seg.enabled));
        if virtualize && !is_renaming {
            card = card.height(Length::Fixed(SEGMENT_ROW_HEIGHT));
        }

        list = list.push(card);
    }

    if virtualize && end_idx < total_segs {
        let bot_h = ((total_segs - end_idx) as f32 * row_stride - SEGMENT_ROW_GAP).max(0.0);
        if bot_h > 0.0 {
            list = list.push(container(text("")).height(Length::Fixed(bot_h)));
        }
    }

    container(
        column![
            header,
            quick_actions,
            rule::horizontal(1).style(theme::hairline_rule),
            silence_bar,
            visual_detect_bar,
            chunk_split_bar,
            rule::horizontal(1).style(theme::hairline_rule),
            scrollable(list)
                .height(Length::Fill)
                .on_scroll(move |vp| {
                    on_action(SegmentAction::ScrollList {
                        offset_y: vp.absolute_offset().y,
                        viewport_height: vp.bounds().height,
                    })
                })
                .style(theme::studio_scrollable),
        ]
        .spacing(8),
    )
    .padding([10, 12])
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn db_preset_btn<'a, Message: Clone + 'a>(
    db: f32,
    current_db: f32,
    on_action: impl Fn(SegmentAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let active = (db - current_db).abs() < 1.0;
    hint::tip_bottom(
        button(text(format!("{} dB", db as i32)).size(10).font(if active {
            theme::FONT_MONO_SEMIBOLD
        } else {
            Font::MONOSPACE
        }))
        .padding([3, 6])
        .style(theme::segmented_item(active))
        .on_press(on_action(SegmentAction::SetSilenceDb(db))),
        "Silence Threshold",
        "Audio volume below this dB level is treated as silence by Auto-Cut (-24 dB cuts more aggressively than -40 dB).",
        None,
    )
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
