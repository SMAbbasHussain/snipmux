use iced::widget::svg::{self, Handle, Svg};
use iced::{Color, Length, Theme};
use std::sync::LazyLock;

/// Zero-cost identifier for a built-in vector icon backed by a cached [`svg::Handle`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct IconId(usize);

/// Renders a crisp, resolution-independent vector icon tinted to `color`.
///
/// Uses a pre-hashed, lazily cached [`svg::Handle`] so per-frame `view()` calls perform
/// only a cheap `Arc::clone` with zero SVG byte hashing or heap allocations.
pub fn icon<'a>(id: IconId, size: f32, color: Color) -> Svg<'a, Theme> {
    svg::Svg::new(CACHED_HANDLES[id.0].clone())
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(color) })
}

macro_rules! define_icons {
    ($($name:ident = $svg:expr;)+) => {
        define_icons!(@consts 0usize; $($name,)+);
        const RAW_SVGS: &[&[u8]] = &[$($svg),+];
        static CACHED_HANDLES: LazyLock<Vec<Handle>> = LazyLock::new(|| {
            RAW_SVGS
                .iter()
                .map(|&bytes| Handle::from_memory(bytes))
                .collect()
        });
    };
    (@consts $idx:expr;) => {};
    (@consts $idx:expr; $head:ident, $($tail:ident,)*) => {
        pub const $head: IconId = IconId($idx);
        define_icons!(@consts $idx + 1usize; $($tail,)*);
    };
}

define_icons! {
    BRAND_MARK = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none">
  <rect x="2.5" y="4.5" width="7.5" height="15" rx="2" stroke="currentColor" stroke-width="2"/>
  <rect x="14" y="4.5" width="7.5" height="15" rx="2" stroke="currentColor" stroke-width="2" stroke-opacity="0.55"/>
  <line x1="12" y1="2" x2="12" y2="22" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"/>
</svg>"##;

    PLAY = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor">
  <path d="M7.5 4.8a1 1 0 0 1 1.52-.85l11.2 7.2a1 1 0 0 1 0 1.7l-11.2 7.2A1 1 0 0 1 7.5 19.2V4.8z"/>
</svg>"##;

    PAUSE = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor">
  <rect x="6" y="4.5" width="4.2" height="15" rx="1.2"/>
  <rect x="13.8" y="4.5" width="4.2" height="15" rx="1.2"/>
</svg>"##;

    PREV_KF = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="6" y1="5" x2="6" y2="19"/>
  <polygon points="18 5 9 12 18 19 18 5" fill="currentColor"/>
</svg>"##;

    NEXT_KF = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="18" y1="5" x2="18" y2="19"/>
  <polygon points="6 5 15 12 6 19 6 5" fill="currentColor"/>
</svg>"##;

    STEP_BACK = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="15 18 9 12 15 6"/>
</svg>"##;

    STEP_FWD = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="9 18 15 12 9 6"/>
</svg>"##;

    SCISSORS = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <circle cx="6" cy="6" r="3"/>
  <circle cx="6" cy="18" r="3"/>
  <line x1="20" y1="4" x2="8.12" y2="15.88"/>
  <line x1="14.47" y1="14.48" x2="20" y2="20"/>
  <line x1="8.12" y1="8.12" x2="12" y2="12"/>
</svg>"##;

    MARK_IN = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M10 4H6v16h4"/>
  <line x1="13" y1="12" x2="20" y2="12"/>
  <polyline points="16 8 12 12 16 16"/>
</svg>"##;

    MARK_OUT = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M14 4h4v16h-4"/>
  <line x1="4" y1="12" x2="11" y2="12"/>
  <polyline points="8 8 12 12 8 16"/>
</svg>"##;

    FOLDER_OPEN = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/>
</svg>"##;

    SAVE = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2z"/>
  <polyline points="17 21 17 13 7 13 7 21"/>
  <polyline points="7 3 7 8 15 8"/>
</svg>"##;

    UNDO = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="9 14 4 9 9 4"/>
  <path d="M20 20v-7a4 4 0 0 0-4-4H4"/>
</svg>"##;

    REDO = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polyline points="15 14 20 9 15 4"/>
  <path d="M4 20v-7a4 4 0 0 1 4-4h12"/>
</svg>"##;

    EXPORT = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/>
  <polyline points="17 8 12 3 7 8"/>
  <line x1="12" y1="3" x2="12" y2="15"/>
</svg>"##;

    EDIT = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M12 20h9"/>
  <path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5z"/>
</svg>"##;

    CLOSE = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="18" y1="6" x2="6" y2="18"/>
  <line x1="6" y1="6" x2="18" y2="18"/>
</svg>"##;

    PLUS = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="12" y1="5" x2="12" y2="19"/>
  <line x1="5" y1="12" x2="19" y2="12"/>
</svg>"##;

    MINUS = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="5" y1="12" x2="19" y2="12"/>
</svg>"##;

    FILM = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round">
  <rect x="2.5" y="3.5" width="19" height="17" rx="2.5"/>
  <line x1="7" y1="3.5" x2="7" y2="20.5"/>
  <line x1="17" y1="3.5" x2="17" y2="20.5"/>
  <line x1="2.5" y1="9" x2="7" y2="9"/>
  <line x1="2.5" y1="15" x2="7" y2="15"/>
  <line x1="17" y1="9" x2="21.5" y2="9"/>
  <line x1="17" y1="15" x2="21.5" y2="15"/>
</svg>"##;

    BOOKMARK = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M19 21l-7-5-7 5V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z"/>
</svg>"##;

    WAVEFORM = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <line x1="4" y1="10" x2="4" y2="14"/>
  <line x1="8" y1="6" x2="8" y2="18"/>
  <line x1="12" y1="3" x2="12" y2="21"/>
  <line x1="16" y1="7" x2="16" y2="17"/>
  <line x1="20" y1="10" x2="20" y2="14"/>
</svg>"##;

    CAPTIONS = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <rect x="2.5" y="4.5" width="19" height="15" rx="2.5"/>
  <line x1="6.5" y1="11" x2="11.5" y2="11"/>
  <line x1="13.5" y1="11" x2="17.5" y2="11"/>
  <line x1="6.5" y1="15" x2="14" y2="15"/>
</svg>"##;

    MIC = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <rect x="9" y="2.5" width="6" height="11" rx="3"/>
  <path d="M5 10.5a7 7 0 0 0 14 0"/>
  <line x1="12" y1="17.5" x2="12" y2="21.5"/>
</svg>"##;

    VOLUME_HIGH = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/>
  <path d="M15.5 8.5a5 5 0 0 1 0 7"/>
  <path d="M19 5a9.5 9.5 0 0 1 0 14"/>
</svg>"##;

    VOLUME_MUTE = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/>
  <line x1="22" y1="9" x2="16" y2="15"/>
  <line x1="16" y1="9" x2="22" y2="15"/>
</svg>"##;

    CAMERA = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z"/>
  <circle cx="12" cy="13" r="4"/>
</svg>"##;
}
