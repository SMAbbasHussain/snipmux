use iced::widget::{button, container};
use iced::{Background, Border, Color, Shadow, Theme, Vector};

pub const BG_CANVAS: Color = Color::from_rgb(0.051, 0.059, 0.075); // #0D0F13
pub const BG_PANEL: Color = Color::from_rgb(0.078, 0.094, 0.122); // #14181F
pub const BG_ELEVATED: Color = Color::from_rgb(0.106, 0.129, 0.169); // #1B212B
pub const BG_HOVER: Color = Color::from_rgb(0.145, 0.176, 0.231); // #252D3B
pub const BORDER_SUBTLE: Color = Color::from_rgb(0.153, 0.188, 0.247); // #27303F
pub const BORDER_STRONG: Color = Color::from_rgb(0.220, 0.275, 0.361); // #38465C

pub const ACCENT_CYAN: Color = Color::from_rgb(0.176, 0.831, 0.749); // #2DD4BF
pub const ACCENT_CYAN_DIM: Color = Color::from_rgba(0.176, 0.831, 0.749, 0.16);
pub const ACCENT_BLUE: Color = Color::from_rgb(0.220, 0.741, 0.973); // #38BDF8
pub const ACCENT_AMBER: Color = Color::from_rgb(0.961, 0.620, 0.043); // #F59E0B
pub const ACCENT_CORAL: Color = Color::from_rgb(0.957, 0.247, 0.369); // #F43F5E

pub const TEXT_PRIMARY: Color = Color::from_rgb(0.902, 0.929, 0.953); // #E6EDF3
pub const TEXT_MUTED: Color = Color::from_rgb(0.545, 0.580, 0.620); // #8B949E
pub const TEXT_DARK: Color = Color::from_rgb(0.04, 0.06, 0.08);

pub fn studio_theme() -> Theme {
    Theme::custom(
        "SnipMux Studio".to_string(),
        iced::theme::Palette {
            background: BG_CANVAS,
            text: TEXT_PRIMARY,
            primary: ACCENT_CYAN,
            success: ACCENT_CYAN,
            warning: ACCENT_AMBER,
            danger: ACCENT_CORAL,
        },
    )
}

pub fn canvas_backdrop(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CANVAS)),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn panel_card(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_PANEL)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

pub fn hud_pill(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(
            0.055, 0.067, 0.090, 0.90,
        ))),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_STRONG,
            width: 1.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

pub fn caption_pill(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.03, 0.04, 0.06, 0.86))),
        text_color: Some(Color::WHITE),
        border: Border {
            color: Color::from_rgba(0.176, 0.831, 0.749, 0.35),
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

pub fn toolbar_bar(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_PANEL)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn pill_badge(accent: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(Color { a: 0.14, ..accent })),
        text_color: Some(accent),
        border: Border {
            color: Color { a: 0.35, ..accent },
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

pub fn modal_backdrop(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.02, 0.03, 0.05, 0.78))),
        ..Default::default()
    }
}

pub fn modal_card(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_PANEL)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_STRONG,
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.55),
            offset: Vector::new(0.0, 14.0),
            blur_radius: 36.0,
        },
        ..Default::default()
    }
}

pub fn primary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.25, 0.89, 0.81),
        button::Status::Pressed => Color::from_rgb(0.13, 0.72, 0.65),
        button::Status::Disabled => Color::from_rgba(0.176, 0.831, 0.749, 0.35),
        button::Status::Active => ACCENT_CYAN,
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: TEXT_DARK,
        border: Border {
            radius: 6.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn secondary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border_color) = match status {
        button::Status::Hovered => (BG_HOVER, BORDER_STRONG),
        button::Status::Pressed => (BG_PANEL, ACCENT_CYAN),
        button::Status::Disabled => (Color::from_rgba(0.106, 0.129, 0.169, 0.45), BORDER_SUBTLE),
        button::Status::Active => (BG_ELEVATED, BORDER_SUBTLE),
    };
    let text_color = if matches!(status, button::Status::Disabled) {
        TEXT_MUTED
    } else {
        TEXT_PRIMARY
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

pub fn active_pill_button(is_active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        if is_active {
            let (bg, border, txt) = match status {
                button::Status::Disabled => (
                    Color::from_rgba(0.176, 0.831, 0.749, 0.08),
                    Color::from_rgba(0.176, 0.831, 0.749, 0.35),
                    TEXT_MUTED,
                ),
                button::Status::Hovered => (
                    Color::from_rgba(0.176, 0.831, 0.749, 0.24),
                    ACCENT_CYAN,
                    ACCENT_CYAN,
                ),
                button::Status::Pressed | button::Status::Active => {
                    (ACCENT_CYAN_DIM, ACCENT_CYAN, ACCENT_CYAN)
                }
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: txt,
                border: Border {
                    color: border,
                    width: 1.0,
                    radius: 6.0.into(),
                },
                ..Default::default()
            }
        } else {
            secondary_button(theme, status)
        }
    }
}

pub fn danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgba(0.957, 0.247, 0.369, 0.26),
        button::Status::Pressed => Color::from_rgba(0.957, 0.247, 0.369, 0.36),
        button::Status::Disabled => Color::from_rgba(0.957, 0.247, 0.369, 0.08),
        button::Status::Active => Color::from_rgba(0.957, 0.247, 0.369, 0.16),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: ACCENT_CORAL,
        border: Border {
            color: Color::from_rgba(0.957, 0.247, 0.369, 0.45),
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}
