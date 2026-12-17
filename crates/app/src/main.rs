#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod icons;
mod state;
mod theme;
mod widgets;

use iced::{Size, window};
use state::AppState;
use std::path::PathBuf;

fn main() -> iced::Result {
    let default_filter = if cfg!(debug_assertions) {
        "info"
    } else {
        "warn"
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter)),
        )
        .init();

    let initial_path: Option<PathBuf> = std::env::args_os().nth(1).map(PathBuf::from);

    iced::application(
        move || AppState::boot(initial_path.clone()),
        AppState::update,
        AppState::view,
    )
    .title(AppState::title)
    .subscription(AppState::subscription)
    .theme(theme::studio_theme())
    .window(window::Settings {
        size: Size::new(1220.0, 740.0),
        min_size: Some(Size::new(880.0, 540.0)),
        exit_on_close_request: false,
        ..window::Settings::default()
    })
    .run()
}
