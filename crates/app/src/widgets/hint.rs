use crate::theme;
use iced::widget::{column, container, row, text, tooltip};
use iced::{Alignment, Element, Length};
use std::time::Duration;

const TOOLTIP_DELAY: Duration = Duration::from_millis(260);

/// Wraps any interactive element with a darkroom studio tooltip displaying a title,
/// an optional right-aligned keyboard shortcut pill, and a concise plain-English description.
pub fn tip<'a, Message: 'a>(
    target: impl Into<Element<'a, Message>>,
    title: impl text::IntoFragment<'a>,
    description: impl text::IntoFragment<'a>,
    shortcut: Option<&'a str>,
    position: tooltip::Position,
) -> Element<'a, Message> {
    let mut header = row![
        text(title)
            .size(11.5)
            .font(theme::FONT_UI_SEMIBOLD)
            .color(theme::TEXT_PRIMARY),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    if let Some(key) = shortcut {
        header = header.push(container(text("")).width(Length::Fill)).push(
            container(
                text(key)
                    .size(9.5)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::ACCENT_TEAL),
            )
            .padding([1, 5])
            .style(theme::kbd_badge),
        );
    }

    let body = container(
        column![
            header,
            text(description).size(11).color(theme::TEXT_SECONDARY),
        ]
        .spacing(3),
    )
    .max_width(272);

    tooltip(target, body, position)
        .gap(6.0)
        .padding(8.0)
        .delay(TOOLTIP_DELAY)
        .snap_within_viewport(true)
        .style(theme::tooltip_card)
        .into()
}

pub fn tip_bottom<'a, Message: 'a>(
    target: impl Into<Element<'a, Message>>,
    title: impl text::IntoFragment<'a>,
    description: impl text::IntoFragment<'a>,
    shortcut: Option<&'a str>,
) -> Element<'a, Message> {
    tip(
        target,
        title,
        description,
        shortcut,
        tooltip::Position::Bottom,
    )
}

pub fn tip_top<'a, Message: 'a>(
    target: impl Into<Element<'a, Message>>,
    title: impl text::IntoFragment<'a>,
    description: impl text::IntoFragment<'a>,
    shortcut: Option<&'a str>,
) -> Element<'a, Message> {
    tip(target, title, description, shortcut, tooltip::Position::Top)
}

pub fn tip_left<'a, Message: 'a>(
    target: impl Into<Element<'a, Message>>,
    title: impl text::IntoFragment<'a>,
    description: impl text::IntoFragment<'a>,
    shortcut: Option<&'a str>,
) -> Element<'a, Message> {
    tip(
        target,
        title,
        description,
        shortcut,
        tooltip::Position::Left,
    )
}
