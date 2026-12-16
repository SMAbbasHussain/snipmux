use crate::theme;
use crate::widgets::hint;
use iced::widget::{button, checkbox, column, container, row, rule, scrollable, text};
use iced::{Alignment, Element, Font, Length};
use media_core::{PeakStats, TrackInfo, TrackKind};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub enum StreamAction {
    ToggleExport(usize),
    SetPreviewAudio(usize),
    AdjustAudioGain(usize, f32),
}

pub fn view<'a, Message: Clone + 'a>(
    tracks: &'a [TrackInfo],
    selected: &'a BTreeSet<usize>,
    active_audio_stream: Option<usize>,
    audio_gains: &'a BTreeMap<usize, f32>,
    loudness: Option<PeakStats>,
    on_action: impl Fn(StreamAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let header = row![
        text("STREAMS")
            .size(10.5)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        container(text("")).width(Length::Fill),
        text(format!("{} / {} mapped", selected.len(), tracks.len()))
            .size(11)
            .font(theme::FONT_MONO_MEDIUM)
            .color(theme::ACCENT_TEAL),
    ]
    .align_y(Alignment::Center);

    let mut body = column![header, rule::horizontal(1).style(theme::hairline_rule)].spacing(8);

    if let Some(stats) = loudness {
        let summary_text = if stats.sample_count == 0 {
            "Analyzing active audio loudness…".to_string()
        } else if stats.is_silent() {
            "Silent track · -96.0 LUFS".to_string()
        } else {
            format!(
                "Integrated {:.1} LUFS · Peak {:.1} dBFS",
                stats.integrated_lufs, stats.peak_dbfs
            )
        };
        let mut meter_row = row![
            text(summary_text)
                .size(10.5)
                .font(theme::FONT_MONO_MEDIUM)
                .color(if stats.is_clipping() {
                    theme::ACCENT_AMBER
                } else {
                    theme::TEXT_SECONDARY
                }),
            container(text("")).width(Length::Fill),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if stats.is_clipping() {
            meter_row = meter_row.push(
                container(text("CLIP").size(9.0).font(theme::FONT_MONO_SEMIBOLD))
                    .padding([1, 5])
                    .style(theme::micro_badge(theme::ACCENT_AMBER)),
            );
        }

        body = body.push(hint::tip_left(
            container(meter_row)
                .padding([6, 9])
                .width(Length::Fill)
                .style(theme::flat_row_card(false, false)),
            "Audio Loudness Telemetry",
            "Live integrated LUFS and sample peak dBFS computed from the active monitored audio track. CLIP warns when samples hit 0 dBFS.",
            None,
        ));
    }

    if selected.is_empty() {
        body = body.push(
            container(
                text("No streams selected — enable at least one stream to export.")
                    .size(11)
                    .color(theme::ACCENT_AMBER),
            )
            .padding([6, 9])
            .width(Length::Fill)
            .style(theme::callout_banner(theme::ACCENT_AMBER)),
        );
    }

    let audio_track_count = tracks.iter().filter(|t| t.kind == TrackKind::Audio).count();

    let mut list = column![].spacing(6);
    for t in tracks {
        let is_selected = selected.contains(&t.index);
        let is_monitored_audio = t.kind == TrackKind::Audio && active_audio_stream == Some(t.index);
        let (kind_tag, badge_color) = match t.kind {
            TrackKind::Video => ("VID", theme::ACCENT_TEAL),
            TrackKind::Audio => ("AUD", theme::ACCENT_ICE),
            TrackKind::Subtitle => ("SUB", theme::ACCENT_AMBER),
            TrackKind::Data => ("DAT", theme::TEXT_MUTED),
            TrackKind::Other => ("OTH", theme::TEXT_MUTED),
        };

        let mut details = vec![t.codec_name.to_ascii_uppercase()];
        if let (Some(w), Some(h)) = (t.width, t.height) {
            details.push(format!("{w}×{h}"));
        }
        if let (Some(n), Some(d)) = (t.fps_num, t.fps_den)
            && d > 0
        {
            details.push(format!("{:.2} fps", n as f64 / d as f64));
        }
        if let Some(sr) = t.sample_rate {
            details.push(format!("{:.1} kHz", sr as f64 / 1000.0));
        }
        if let Some(ch) = t.channels {
            details.push(format!("{ch}ch"));
        }
        if let Some(ref lang) = t.language {
            details.push(lang.to_ascii_uppercase());
        }

        let badge = container(text(kind_tag).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
            .padding([2, 5])
            .style(theme::micro_badge(badge_color));

        let mut info_col = column![
            text(format!("#{}  {}", t.index, details.join(" · ")))
                .size(11.5)
                .font(Font::MONOSPACE)
                .color(if is_selected {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_MUTED
                }),
        ]
        .spacing(2)
        .width(Length::Fill);

        if let Some(ref track_title) = t.title
            && !track_title.trim().is_empty()
        {
            info_col = info_col.push(text(track_title).size(10.5).color(theme::TEXT_MUTED));
        }

        let idx = t.index;
        let mut inner_row = row![
            checkbox(is_selected)
                .on_toggle(move |_| on_action(StreamAction::ToggleExport(idx)))
                .size(14)
                .style(theme::studio_checkbox),
            badge,
            info_col,
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        if t.kind == TrackKind::Audio && audio_track_count > 1 {
            let monitor_btn = hint::tip_left(
                button(
                    text(if is_monitored_audio {
                        "Active"
                    } else {
                        "Listen"
                    })
                    .size(10)
                    .font(theme::FONT_MONO_SEMIBOLD),
                )
                .padding([3, 7])
                .style(theme::tonal_toggle(is_monitored_audio))
                .on_press(on_action(StreamAction::SetPreviewAudio(idx))),
                "Monitor Audio Track",
                "Switch live playback audio, timeline waveform, loudness meter, and Whisper transcription to this audio stream.",
                None,
            );
            inner_row = inner_row.push(monitor_btn);
        }

        let mut card_col = column![inner_row].spacing(5);
        if t.kind == TrackKind::Audio && is_selected {
            let cur_gain = audio_gains.get(&idx).copied().unwrap_or(0.0);
            let gain_label = if cur_gain.abs() < 0.05 {
                "0 dB".to_string()
            } else {
                format!("{:+.0} dB", cur_gain)
            };
            let gain_row = row![
                text("Export Gain").size(10).color(theme::TEXT_MUTED),
                container(text("")).width(Length::Fill),
                button(text("−3").size(9.5).font(Font::MONOSPACE))
                    .padding([2, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(StreamAction::AdjustAudioGain(idx, -3.0))),
                text(gain_label)
                    .size(10)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(if cur_gain.abs() >= 0.05 {
                        theme::ACCENT_TEAL
                    } else {
                        theme::TEXT_SECONDARY
                    }),
                button(text("+3").size(9.5).font(Font::MONOSPACE))
                    .padding([2, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(StreamAction::AdjustAudioGain(idx, 3.0))),
            ]
            .spacing(5)
            .align_y(Alignment::Center);
            card_col = card_col.push(gain_row);
        }

        let row_widget = hint::tip_left(
            container(card_col)
                .padding([8, 10])
                .width(Length::Fill)
                .style(theme::flat_row_card(is_monitored_audio, is_selected)),
            "Toggle Stream Mapping",
            "Checked tracks are stream-copied losslessly into the exported file; unchecked tracks are stripped.",
            None,
        );

        list = list.push(row_widget);
    }

    body = body.push(
        scrollable(list)
            .height(Length::Fill)
            .style(theme::studio_scrollable),
    );

    container(body)
        .padding([10, 12])
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}
