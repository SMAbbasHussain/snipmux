use iced::widget::svg::{self, Handle, Svg};
use iced::{Color, Length, Theme};

/// Renders a crisp, resolution-independent vector icon tinted to `color`.
pub fn icon<'a>(bytes: &'static [u8], size: f32, color: Color) -> Svg<'a, Theme> {
    svg::Svg::new(Handle::from_memory(bytes))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(color) })
}

/// Custom SnipMux brand mark (geometric split-frame aperture + precision razor cut).
pub const BRAND_MARK: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none">
  <rect x="2.5" y="4.5" width="7.5" height="15" rx="2" stroke="currentColor" stroke-width="2"/>
  <rect x="14" y="4.5" width="7.5" height="15" rx="2" stroke="currentColor" stroke-width="2" stroke-opacity="0.55"/>
  <line x1="12" y1="2" x2="12" y2="22" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"/>
</svg>"##;

pub const PLAY: &[u8] =
    br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor">
  <path d="M7.5 4.8a1 1 0 0 1 1.52-.85l11.2 7.2a1 1 0 0 1 0 1.7l-11.2 7.2A1 1 0 0 1 7.5 19.2V4.8z"/>
</svg>"##;

pub const PAUSE: &[u8] =
    br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor">
  <rect x="6" y="4.5" width="4.2" height="15" rx="1.2"/>
  <rect x="13.8" y="4.5" width="4.2" height="15" rx="1.2"/>
</svg>"##;

pub const PREV_KF: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="6" y1="5" x2="6" y2="19"/>
  <polygon points="18 5 9 12 18 19 18 5" fill="currentColor"/>
</svg>"##;

pub const NEXT_KF: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="18" y1="5" x2="18" y2="19"/>
  <polygon points="6 5 15 12 6 19 6 5" fill="currentColor"/>
</svg>"##;

pub const STEP_BACK: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="15 18 9 12 15 6"/>
</svg>"##;

pub const STEP_FWD: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="9 18 15 12 9 6"/>
</svg>"##;

pub const SCISSORS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <circle cx="6" cy="6" r="3"/>
  <circle cx="6" cy="18" r="3"/>
  <line x1="20" y1="4" x2="8.12" y2="15.88"/>
  <line x1="14.47" y1="14.48" x2="20" y2="20"/>
  <line x1="8.12" y1="8.12" x2="12" y2="12"/>
</svg>"##;

pub const MARK_IN: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M10 4H6v16h4"/>
  <line x1="13" y1="12" x2="20" y2="12"/>
  <polyline points="16 8 12 12 16 16"/>
</svg>"##;

pub const MARK_OUT: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M14 4h4v16h-4"/>
  <line x1="4" y1="12" x2="11" y2="12"/>
  <polyline points="8 8 12 12 8 16"/>
</svg>"##;

pub const FOLDER_OPEN: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/>
</svg>"##;

pub const SAVE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2z"/>
  <polyline points="17 21 17 13 7 13 7 21"/>
  <polyline points="7 3 7 8 15 8"/>
</svg>"##;

pub const UNDO: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="9 14 4 9 9 4"/>
  <path d="M20 20v-7a4 4 0 0 0-4-4H4"/>
</svg>"##;

pub const REDO: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="15 14 20 9 15 4"/>
  <path d="M4 20v-7a4 4 0 0 1 4-4h12"/>
</svg>"##;

pub const EXPORT: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/>
  <polyline points="17 8 12 3 7 8"/>
  <line x1="12" y1="3" x2="12" y2="15"/>
</svg>"##;

pub const EDIT: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M12 20h9"/>
  <path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5z"/>
</svg>"##;

pub const CLOSE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="18" y1="6" x2="6" y2="18"/>
  <line x1="6" y1="6" x2="18" y2="18"/>
</svg>"##;

pub const PLUS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="12" y1="5" x2="12" y2="19"/>
  <line x1="5" y1="12" x2="19" y2="12"/>
</svg>"##;

pub const MINUS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="5" y1="12" x2="19" y2="12"/>
</svg>"##;

pub const FILM: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round">
  <rect x="2.5" y="3.5" width="19" height="17" rx="2.5"/>
  <line x1="7" y1="3.5" x2="7" y2="20.5"/>
  <line x1="17" y1="3.5" x2="17" y2="20.5"/>
  <line x1="2.5" y1="9" x2="7" y2="9"/>
  <line x1="2.5" y1="15" x2="7" y2="15"/>
  <line x1="17" y1="9" x2="21.5" y2="9"/>
  <line x1="17" y1="15" x2="21.5" y2="15"/>
</svg>"##;

pub const BOOKMARK: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M19 21l-7-5-7 5V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z"/>
</svg>"##;

pub const WAVEFORM: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="4" y1="10" x2="4" y2="14"/>
  <line x1="8" y1="6" x2="8" y2="18"/>
  <line x1="12" y1="3" x2="12" y2="21"/>
  <line x1="16" y1="7" x2="16" y2="17"/>
  <line x1="20" y1="10" x2="20" y2="14"/>
</svg>"##;

pub const CAPTIONS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <rect x="2.5" y="4.5" width="19" height="15" rx="2.5"/>
  <line x1="6.5" y1="11" x2="11.5" y2="11"/>
  <line x1="13.5" y1="11" x2="17.5" y2="11"/>
  <line x1="6.5" y1="15" x2="14" y2="15"/>
</svg>"##;

pub const MIC: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <rect x="9" y="2.5" width="6" height="11" rx="3"/>
  <path d="M5 10.5a7 7 0 0 0 14 0"/>
  <line x1="12" y1="17.5" x2="12" y2="21.5"/>
</svg>"##;

pub const VOLUME_HIGH: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/>
  <path d="M15.5 8.5a5 5 0 0 1 0 7"/>
  <path d="M19 5a9.5 9.5 0 0 1 0 14"/>
</svg>"##;

pub const VOLUME_MUTE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/>
  <line x1="22" y1="9" x2="16" y2="15"/>
  <line x1="16" y1="9" x2="22" y2="15"/>
</svg>"##;

pub const CAMERA: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z"/>
  <circle cx="12" cy="13" r="4"/>
</svg>"##;
