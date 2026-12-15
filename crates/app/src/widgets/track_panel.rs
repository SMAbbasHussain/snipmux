use crate::theme;
use iced::widget::{checkbox, column, container, row, scrollable, text};
use iced::{Alignment, Element, Font, Length};
use media_core::{TrackInfo, TrackKind};
use std::collections::BTreeSet;

pub fn view<'a, Message: Clone + 'a>(
    tracks: &'a [TrackInfo],
    selected: &'a BTreeSet<usize>,
    on_toggle: impl Fn(usize) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let header = row![
        text("STREAMS").size(11).color(theme::TEXT_MUTED),
        text(format!("{}/{}", selected.len(), tracks.len()))
            .size(11)
            .font(Font::MONOSPACE)
            .color(theme::ACCENT_CYAN),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut body = column![header].spacing(8);
    if selected.is_empty() {
        body = body.push(
            container(
                text("No streams selected — enable at least one stream to export.")
                    .size(11)
                    .color(theme::ACCENT_AMBER),
            )
            .padding([5, 8])
            .width(Length::Fill)
            .style(theme::pill_badge(theme::ACCENT_AMBER)),
        );
    }

    let mut list = column![].spacing(6);
    for t in tracks {
        let is_selected = selected.contains(&t.index);
        let (kind_tag, badge_color) = match t.kind {
            TrackKind::Video => ("VID", theme::ACCENT_CYAN),
            TrackKind::Audio => ("AUD", theme::ACCENT_BLUE),
            TrackKind::Subtitle => ("SUB", theme::ACCENT_AMBER),
            TrackKind::Data => ("DAT", theme::TEXT_MUTED),
            TrackKind::Other => ("OTH", theme::TEXT_MUTED),
        };

        let mut details = vec![t.codec_name.to_ascii_uppercase()];
        if let (Some(w), Some(h)) = (t.width, t.height) {
            details.push(format!("{w}x{h}"));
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

        let badge = container(text(kind_tag).size(10).font(Font::MONOSPACE))
            .padding([2, 5])
            .style(theme::pill_badge(badge_color));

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
        let row_widget = container(
            row![
                checkbox(is_selected)
                    .on_toggle(move |_| on_toggle(idx))
                    .size(15),
                badge,
                info_col,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([6, 8])
        .width(Length::Fill)
        .style(theme::panel_card);

        list = list.push(row_widget);
    }

    body = body.push(scrollable(list).height(Length::Fill));

    container(body)
        .padding(10)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::panel_card)
        .into()
}
