use iced::widget::{
    button, checkbox, container, progress_bar, rule, scrollable, slider, text_input,
};
use iced::{Background, Border, Color, Font, Shadow, Theme, Vector, font};

// ============================================================================
// SnipMux Precision Darkroom Surface Ramp (strictly neutral charcoal/obsidian)
// Zero blue-slate mud so color grading & video frames stay perceptually true.
// ============================================================================

/// Deepest recessed well: video letterbox backdrop, timeline track bed, segmented wells.
pub const SURFACE_VOID: Color = Color::from_rgb(0.035, 0.037, 0.043); // #09090B
/// Primary application canvas & inspector background.
pub const SURFACE_BASE: Color = Color::from_rgb(0.059, 0.063, 0.071); // #0F1012
/// Top chrome, transport deck, and elevated list rows.
pub const SURFACE_RAISED: Color = Color::from_rgb(0.086, 0.094, 0.110); // #16181C
/// Interactive buttons, active segmented pills, and input fields.
pub const SURFACE_CONTROL: Color = Color::from_rgb(0.118, 0.125, 0.149); // #1E2026
/// Tactile hover surface step.
pub const SURFACE_HOVER: Color = Color::from_rgb(0.153, 0.165, 0.196); // #272A32

// Structural hairline & border scale
pub const BORDER_HAIRLINE: Color = Color::from_rgb(0.133, 0.145, 0.173); // #22252C
pub const BORDER_SUBTLE: Color = Color::from_rgb(0.173, 0.188, 0.227); // #2C303A
pub const BORDER_FOCUS: Color = Color::from_rgb(0.247, 0.271, 0.329); // #3F4554

// Disciplined Semantic Accent Hierarchy (Zero violet / zero rainbow soup)
/// Primary studio action, active kept range & selection indicator.
pub const ACCENT_TEAL: Color = Color::from_rgb(0.125, 0.780, 0.710); // #20C7B5
pub const ACCENT_TEAL_BRIGHT: Color = Color::from_rgb(0.200, 0.855, 0.784);
pub const ACCENT_TEAL_PRESSED: Color = Color::from_rgb(0.094, 0.655, 0.596);
pub const ACCENT_TEAL_TINT: Color = Color::from_rgba(0.125, 0.780, 0.710, 0.13);
pub const ACCENT_TEAL_BORDER: Color = Color::from_rgba(0.125, 0.780, 0.710, 0.42);

/// Secondary technical info (Smart Cut partial-GOP tag, audio stream tag, subtitle cue base).
pub const ACCENT_ICE: Color = Color::from_rgb(0.329, 0.678, 0.898); // #54ADE5
/// Keyframe markers & subtitle lint warnings only.
pub const ACCENT_AMBER: Color = Color::from_rgb(0.922, 0.659, 0.137); // #EBA823
/// Playhead razor & destructive hover actions only.
pub const ACCENT_RAZOR: Color = Color::from_rgb(0.918, 0.298, 0.345); // #EA4C58

// Crisp neutral typography scale (high contrast, zero washout)
pub const TEXT_PRIMARY: Color = Color::from_rgb(0.937, 0.945, 0.961); // #EFF1F5
pub const TEXT_SECONDARY: Color = Color::from_rgb(0.686, 0.710, 0.757); // #AFB5C1
pub const TEXT_MUTED: Color = Color::from_rgb(0.478, 0.502, 0.553); // #7A808D
pub const TEXT_DISABLED: Color = Color::from_rgb(0.329, 0.349, 0.392); // #545964
pub const TEXT_ON_ACCENT: Color = Color::from_rgb(0.031, 0.055, 0.059); // #080E0F

// Typography font helpers
pub const FONT_UI_MEDIUM: Font = Font {
    weight: font::Weight::Medium,
    ..Font::DEFAULT
};

pub const FONT_UI_SEMIBOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..Font::DEFAULT
};

pub const FONT_MONO_MEDIUM: Font = Font {
    weight: font::Weight::Medium,
    ..Font::MONOSPACE
};

pub const FONT_MONO_SEMIBOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..Font::MONOSPACE
};

pub fn studio_theme() -> Theme {
    Theme::custom(
        "SnipMux Studio".to_string(),
        iced::theme::Palette {
            background: SURFACE_BASE,
            text: TEXT_PRIMARY,
            primary: ACCENT_TEAL,
            success: ACCENT_TEAL,
            warning: ACCENT_AMBER,
            danger: ACCENT_RAZOR,
        },
    )
}

// ============================================================================
// Containers & Structural Surfaces (max 2 levels deep; hairlines over boxes!)
// ============================================================================

pub fn app_shell(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_BASE)),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn top_chrome(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_RAISED)),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn menu_bar_surface(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_BASE)),
        text_color: Some(TEXT_SECONDARY),
        ..Default::default()
    }
}

pub fn menu_dropdown(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_RAISED)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_FOCUS,
            width: 1.0,
            radius: 7.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.60),
            offset: Vector::new(0.0, 10.0),
            blur_radius: 26.0,
        },
        ..Default::default()
    }
}

pub fn tooltip_card(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_RAISED)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_FOCUS,
            width: 1.0,
            radius: 6.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.58),
            offset: Vector::new(0.0, 6.0),
            blur_radius: 18.0,
        },
        ..Default::default()
    }
}

pub fn kbd_badge(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_VOID)),
        text_color: Some(ACCENT_TEAL),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

pub fn status_footer(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_BASE)),
        text_color: Some(TEXT_MUTED),
        ..Default::default()
    }
}

pub fn video_well(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_VOID)),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn transport_deck(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_RAISED)),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn inspector_pane(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_BASE)),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

/// Recessed trough for segmented controls (tabs, dB presets, cut modes, Whisper models).
pub fn segmented_track(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_VOID)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

/// Clean flat elevated row / card inside inspector (single layer, subtle border).
pub fn flat_row_card(active: bool, enabled: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| {
        let (bg, border_color) = if active {
            (SURFACE_CONTROL, BORDER_FOCUS)
        } else if enabled {
            (SURFACE_RAISED, BORDER_HAIRLINE)
        } else {
            (Color::from_rgba(0.086, 0.094, 0.110, 0.45), BORDER_HAIRLINE)
        };
        container::Style {
            background: Some(Background::Color(bg)),
            text_color: Some(if enabled { TEXT_PRIMARY } else { TEXT_MUTED }),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        }
    }
}

/// Left accent rail inside active/enabled segment cards.
pub fn accent_rail(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(color)),
        border: Border {
            radius: 2.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Subtle elevated callout strip (inspector section or drop zone).
pub fn surface_card(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_RAISED)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

pub fn welcome_drop_zone(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_RAISED)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.35),
            offset: Vector::new(0.0, 12.0),
            blur_radius: 32.0,
        },
        ..Default::default()
    }
}

/// Studio broadcast subtitle pill over video (clean translucent obsidian, zero neon border!).
pub fn caption_pill(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(
            0.035, 0.039, 0.047, 0.84,
        ))),
        text_color: Some(Color::WHITE),
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.12),
            width: 1.0,
            radius: 6.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 14.0,
        },
        ..Default::default()
    }
}

/// Subtle micro-tag pill (Smart, Mid-GOP, VID, AUD, SUB, issue badge).
pub fn micro_badge(accent: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(Color { a: 0.13, ..accent })),
        text_color: Some(accent),
        border: Border {
            color: Color { a: 0.28, ..accent },
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

pub fn callout_banner(accent: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(Color { a: 0.10, ..accent })),
        text_color: Some(accent),
        border: Border {
            color: Color { a: 0.28, ..accent },
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

pub fn modal_backdrop(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.02, 0.02, 0.03, 0.76))),
        ..Default::default()
    }
}

pub fn modal_card(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(SURFACE_RAISED)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 10.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.65),
            offset: Vector::new(0.0, 20.0),
            blur_radius: 48.0,
        },
        ..Default::default()
    }
}

/// Structural 1px hairline rule (horizontal or vertical).
pub fn hairline_rule(_theme: &Theme) -> rule::Style {
    rule::Style {
        color: BORDER_HAIRLINE,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

pub fn inset_rule(_theme: &Theme) -> rule::Style {
    rule::Style {
        color: BORDER_SUBTLE,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Padded(4),
        snap: true,
    }
}

// ============================================================================
// Button System (Consistent Hierarchy: Primary, Secondary, Ghost, Segmented, Danger)
// ============================================================================

/// High-contrast primary CTA (Play, Export, Save, Transcribe).
pub fn primary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, txt) = match status {
        button::Status::Hovered => (ACCENT_TEAL_BRIGHT, TEXT_ON_ACCENT),
        button::Status::Pressed => (ACCENT_TEAL_PRESSED, TEXT_ON_ACCENT),
        button::Status::Disabled => (Color::from_rgba(0.125, 0.780, 0.710, 0.25), TEXT_MUTED),
        button::Status::Active => (ACCENT_TEAL, TEXT_ON_ACCENT),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: txt,
        border: Border {
            radius: 6.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Quiet elevated button for secondary toolbar actions.
pub fn secondary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (SURFACE_HOVER, BORDER_FOCUS, TEXT_PRIMARY),
        button::Status::Pressed => (SURFACE_RAISED, ACCENT_TEAL_BORDER, TEXT_PRIMARY),
        button::Status::Disabled => (
            Color::from_rgba(0.118, 0.125, 0.149, 0.35),
            BORDER_HAIRLINE,
            TEXT_DISABLED,
        ),
        button::Status::Active => (SURFACE_CONTROL, BORDER_SUBTLE, TEXT_PRIMARY),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

/// Borderless ghost button for chrome actions, transport steps, and inline icons.
pub fn ghost_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, text_color) = match status {
        button::Status::Hovered => (Some(Background::Color(SURFACE_HOVER)), TEXT_PRIMARY),
        button::Status::Pressed => (Some(Background::Color(SURFACE_CONTROL)), TEXT_PRIMARY),
        button::Status::Disabled => (None, TEXT_DISABLED),
        button::Status::Active => (None, TEXT_SECONDARY),
    };
    button::Style {
        background: bg,
        text_color,
        border: Border {
            radius: 5.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Top menu bar trigger button (`File`, `Edit`, `Mode`, etc.).
pub fn menu_trigger_button(is_open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let (bg, text_color) = if is_open {
            (Some(Background::Color(SURFACE_CONTROL)), TEXT_PRIMARY)
        } else {
            match status {
                button::Status::Hovered => (Some(Background::Color(SURFACE_HOVER)), TEXT_PRIMARY),
                button::Status::Pressed => (Some(Background::Color(SURFACE_CONTROL)), TEXT_PRIMARY),
                button::Status::Disabled => (None, TEXT_DISABLED),
                button::Status::Active => (None, TEXT_SECONDARY),
            }
        };
        button::Style {
            background: bg,
            text_color,
            border: Border {
                radius: 4.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// Menu item row inside a dropdown menu.
pub fn menu_item_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, text_color) = match status {
        button::Status::Hovered => (Some(Background::Color(SURFACE_HOVER)), TEXT_PRIMARY),
        button::Status::Pressed => (
            Some(Background::Color(ACCENT_TEAL_TINT)),
            ACCENT_TEAL_BRIGHT,
        ),
        button::Status::Disabled => (None, TEXT_DISABLED),
        button::Status::Active => (None, TEXT_PRIMARY),
    };
    button::Style {
        background: bg,
        text_color,
        border: Border {
            radius: 4.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Ghost icon button that stays quiet until hovered, tinting coral only on hover!
pub fn ghost_danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, text_color) = match status {
        button::Status::Hovered => (
            Some(Background::Color(Color::from_rgba(
                0.918, 0.298, 0.345, 0.16,
            ))),
            ACCENT_RAZOR,
        ),
        button::Status::Pressed => (
            Some(Background::Color(Color::from_rgba(
                0.918, 0.298, 0.345, 0.26,
            ))),
            ACCENT_RAZOR,
        ),
        button::Status::Disabled => (None, TEXT_DISABLED),
        button::Status::Active => (None, TEXT_MUTED),
    };
    button::Style {
        background: bg,
        text_color,
        border: Border {
            radius: 5.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Solid tonal danger button for explicit modal cancellation or destructive confirms.
pub fn danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgba(0.918, 0.298, 0.345, 0.24),
        button::Status::Pressed => Color::from_rgba(0.918, 0.298, 0.345, 0.34),
        button::Status::Disabled => Color::from_rgba(0.918, 0.298, 0.345, 0.08),
        button::Status::Active => Color::from_rgba(0.918, 0.298, 0.345, 0.14),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: ACCENT_RAZOR,
        border: Border {
            color: Color::from_rgba(0.918, 0.298, 0.345, 0.36),
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

/// Segmented control item inside a `segmented_track`.
pub fn segmented_item(is_active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        if is_active {
            let bg = match status {
                button::Status::Hovered => SURFACE_HOVER,
                button::Status::Pressed | button::Status::Active => SURFACE_CONTROL,
                button::Status::Disabled => Color::from_rgba(0.118, 0.125, 0.149, 0.45),
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: if matches!(status, button::Status::Disabled) {
                    TEXT_DISABLED
                } else {
                    TEXT_PRIMARY
                },
                border: Border {
                    color: BORDER_SUBTLE,
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            }
        } else {
            let (bg, txt) = match status {
                button::Status::Hovered => (
                    Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.04))),
                    TEXT_PRIMARY,
                ),
                button::Status::Pressed => (
                    Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.07))),
                    TEXT_PRIMARY,
                ),
                button::Status::Disabled => (None, TEXT_DISABLED),
                button::Status::Active => (None, TEXT_MUTED),
            };
            button::Style {
                background: bg,
                text_color: txt,
                border: Border {
                    radius: 5.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }
    }
}

/// Accent-tinted tonal pill for active mode toggles (Smart Cut, GPU, Active issue jump).
pub fn tonal_toggle(is_active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        if is_active {
            let (bg, border, txt) = match status {
                button::Status::Disabled => (
                    Color::from_rgba(0.125, 0.780, 0.710, 0.06),
                    BORDER_HAIRLINE,
                    TEXT_DISABLED,
                ),
                button::Status::Hovered => (
                    Color::from_rgba(0.125, 0.780, 0.710, 0.20),
                    ACCENT_TEAL,
                    ACCENT_TEAL_BRIGHT,
                ),
                button::Status::Pressed | button::Status::Active => {
                    (ACCENT_TEAL_TINT, ACCENT_TEAL_BORDER, ACCENT_TEAL)
                }
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: txt,
                border: Border {
                    color: border,
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            }
        } else {
            secondary_button(theme, status)
        }
    }
}

/// Borderless clickable list item button (used for cue rows & clickable timestamps).
pub fn list_item_button(is_active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let (bg, border_color) = if is_active {
            (SURFACE_CONTROL, ACCENT_TEAL_BORDER)
        } else {
            match status {
                button::Status::Hovered => (SURFACE_HOVER, BORDER_SUBTLE),
                button::Status::Pressed => (SURFACE_CONTROL, BORDER_FOCUS),
                button::Status::Active | button::Status::Disabled => {
                    (SURFACE_RAISED, BORDER_HAIRLINE)
                }
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if is_active {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        }
    }
}

/// Crisp custom-styled studio checkbox.
pub fn studio_checkbox(_theme: &Theme, status: checkbox::Status) -> checkbox::Style {
    let (bg, border_color, icon_color) = match status {
        checkbox::Status::Active { is_checked: true } => (ACCENT_TEAL, ACCENT_TEAL, TEXT_ON_ACCENT),
        checkbox::Status::Hovered { is_checked: true } => {
            (ACCENT_TEAL_BRIGHT, ACCENT_TEAL_BRIGHT, TEXT_ON_ACCENT)
        }
        checkbox::Status::Active { is_checked: false } => (SURFACE_VOID, BORDER_SUBTLE, TEXT_MUTED),
        checkbox::Status::Hovered { is_checked: false } => {
            (SURFACE_CONTROL, BORDER_FOCUS, TEXT_PRIMARY)
        }
        checkbox::Status::Disabled { is_checked } => (
            SURFACE_VOID,
            BORDER_HAIRLINE,
            if is_checked {
                TEXT_MUTED
            } else {
                TEXT_DISABLED
            },
        ),
    };
    checkbox::Style {
        background: Background::Color(bg),
        icon_color,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 4.0.into(),
        },
        text_color: Some(TEXT_PRIMARY),
    }
}

/// Crisp darkroom text input.
pub fn studio_text_input(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let border_color = match status {
        text_input::Status::Focused { .. } => ACCENT_TEAL,
        text_input::Status::Hovered => BORDER_FOCUS,
        text_input::Status::Active => BORDER_SUBTLE,
        text_input::Status::Disabled => BORDER_HAIRLINE,
    };
    text_input::Style {
        background: Background::Color(SURFACE_VOID),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 5.0.into(),
        },
        icon: TEXT_MUTED,
        placeholder: TEXT_MUTED,
        value: TEXT_PRIMARY,
        selection: ACCENT_TEAL_TINT,
    }
}

/// Crisp studio progress bar.
pub fn studio_progress_bar(_theme: &Theme) -> progress_bar::Style {
    progress_bar::Style {
        background: Background::Color(SURFACE_VOID),
        bar: Background::Color(ACCENT_TEAL),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 4.0.into(),
        },
    }
}

/// Precision darkroom slider (used for transport audio volume).
pub fn studio_slider(_theme: &Theme, status: slider::Status) -> slider::Style {
    let handle_bg = match status {
        slider::Status::Hovered | slider::Status::Dragged => ACCENT_TEAL_BRIGHT,
        slider::Status::Active => TEXT_PRIMARY,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (
                Background::Color(ACCENT_TEAL),
                Background::Color(SURFACE_CONTROL),
            ),
            width: 3.5,
            border: Border {
                radius: 2.0.into(),
                ..Default::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 5.5 },
            background: Background::Color(handle_bg),
            border_width: 1.0,
            border_color: SURFACE_VOID,
        },
    }
}

/// Quiet thin scrollbar that stays unobtrusive until hovered.
pub fn studio_scrollable(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut base = scrollable::default(theme, status);
    let v_color = match status {
        scrollable::Status::Hovered {
            is_vertical_scrollbar_hovered: true,
            ..
        }
        | scrollable::Status::Dragged {
            is_vertical_scrollbar_dragged: true,
            ..
        } => BORDER_FOCUS,
        _ => BORDER_SUBTLE,
    };
    let h_color = match status {
        scrollable::Status::Hovered {
            is_horizontal_scrollbar_hovered: true,
            ..
        }
        | scrollable::Status::Dragged {
            is_horizontal_scrollbar_dragged: true,
            ..
        } => BORDER_FOCUS,
        _ => BORDER_SUBTLE,
    };
    base.vertical_rail.background = None;
    base.vertical_rail.border = Border::default();
    base.vertical_rail.scroller.background = Background::Color(v_color);
    base.vertical_rail.scroller.border = Border {
        radius: 3.0.into(),
        ..Default::default()
    };
    base.horizontal_rail.background = None;
    base.horizontal_rail.border = Border::default();
    base.horizontal_rail.scroller.background = Background::Color(h_color);
    base.horizontal_rail.scroller.border = Border {
        radius: 3.0.into(),
        ..Default::default()
    };
    base
}
