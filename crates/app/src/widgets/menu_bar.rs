use crate::icons;
use crate::state::SidebarTab;
use crate::theme;
use iced::widget::{
    button, column, container, mouse_area, opaque, row, rule, scrollable, stack, text,
};
use iced::{Alignment, Element, Font, Length, Padding};
use media_core::{CutListExportFormat, CutMode, SnapMode, SubtitleFormat};
use std::path::PathBuf;

pub const MENU_BAR_HEIGHT: f32 = 28.0;
const BAR_LEFT_PAD: f32 = 10.0;
const BAR_ITEM_GAP: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopMenu {
    File,
    Edit,
    Mode,
    Playback,
    Subtitles,
    View,
    Help,
}

impl TopMenu {
    pub const ALL: &'static [TopMenu] = &[
        TopMenu::File,
        TopMenu::Edit,
        TopMenu::Mode,
        TopMenu::Playback,
        TopMenu::Subtitles,
        TopMenu::View,
        TopMenu::Help,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TopMenu::File => "File",
            TopMenu::Edit => "Edit",
            TopMenu::Mode => "Mode",
            TopMenu::Playback => "Playback",
            TopMenu::Subtitles => "Subtitles",
            TopMenu::View => "View",
            TopMenu::Help => "Help",
        }
    }

    pub fn trigger_width(self) -> f32 {
        match self {
            TopMenu::File => 40.0,
            TopMenu::Edit => 40.0,
            TopMenu::Mode => 50.0,
            TopMenu::Playback => 68.0,
            TopMenu::Subtitles => 66.0,
            TopMenu::View => 46.0,
            TopMenu::Help => 44.0,
        }
    }

    pub fn dropdown_left_x(self) -> f32 {
        let mut x = BAR_LEFT_PAD;
        for &m in Self::ALL {
            if m == self {
                return x;
            }
            x += m.trigger_width() + BAR_ITEM_GAP;
        }
        x
    }
}

#[derive(Debug, Clone)]
pub enum MenuCommand {
    OpenMedia,
    OpenRecent(PathBuf),
    ClearRecent,
    LoadProject,
    SaveProject,
    SaveSnapshot,
    ExportCutList(CutListExportFormat),
    OpenBatchJoin,
    OpenBatchQueue,
    AddExternalTrack,
    DemuxAllTracks,
    Export,
    CloseMedia,
    Undo,
    Redo,
    SetIn,
    SetOut,
    SplitAtPlayhead,
    AddClipAtPlayhead,
    InvertClips,
    AutoCutSilences,
    DetectScenes,
    TrimBlackFrames,
    SplitByDurationSecs(u64),
    SplitIntoNParts(usize),
    SplitByMaxSizeMb(u64),
    AddChapterAtPlayhead,
    ChaptersFromClips,
    ClearChapters,
    RotateLosslessCw,
    LoadChapters,
    ResetClips,
    SetCutMode(CutMode),
    CycleCutMode,
    TogglePlayPause,
    TogglePreviewCutsOnly,
    ToggleMute,
    ToggleHwAccel,
    SetPlaybackRate(f64),
    StepFrame(i64),
    StepKeyframe(i32),
    JumpToStart,
    JumpToEnd,
    ImportSubtitles,
    AddSubtitleCue,
    ExtractEmbeddedSubtitles(usize),
    FixSubtitleOverlaps,
    JumpToNextSubtitleIssue,
    CutFillerCues,
    KeepSpokenRanges,
    ExportSubtitles(SubtitleFormat),
    ClearSubtitles,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ToggleTimelineThumbnails,
    ToggleVerticalGuide,
    SelectSidebarTab(SidebarTab),
    OpenShortcutsModal,
}

#[derive(Debug, Clone, Copy)]
pub struct MenuContext<'a> {
    pub has_session: bool,
    pub has_video: bool,
    pub has_waveform: bool,
    pub chapter_count: usize,
    pub has_subtitles: bool,
    pub embedded_sub_stream: Option<usize>,
    pub subtitle_issue_count: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_label: Option<&'static str>,
    pub redo_label: Option<&'static str>,
    pub playing: bool,
    pub preview_cuts_only: bool,
    pub muted: bool,
    pub hw_accel_enabled: bool,
    pub playback_rate: f64,
    pub cut_mode: CutMode,
    pub sidebar_tab: SidebarTab,
    pub show_thumbnails: bool,
    pub show_vertical_guide: bool,
    pub detect_busy: bool,
    pub demux_busy: bool,
    pub recent_files: &'a [PathBuf],
    pub open_menu: Option<TopMenu>,
}

/// Top studio menu strip (`File`, `Edit`, `Mode`, `Playback`, `Subtitles`, `View`, `Help`).
pub fn view_bar<'a, Message: Clone + 'a>(
    open_menu: Option<TopMenu>,
    on_toggle: impl Fn(TopMenu) -> Message + Copy + 'a,
    on_hover: impl Fn(TopMenu) -> Message + Copy + 'a,
    on_shortcuts: Message,
) -> Element<'a, Message> {
    let mut items = row![].spacing(BAR_ITEM_GAP).align_y(Alignment::Center);
    for &menu in TopMenu::ALL {
        let is_open = open_menu == Some(menu);
        let btn = button(
            text(menu.label())
                .size(11.5)
                .font(if is_open {
                    theme::FONT_UI_SEMIBOLD
                } else {
                    theme::FONT_UI_MEDIUM
                })
                .align_x(Alignment::Center)
                .width(Length::Fill),
        )
        .padding([3, 4])
        .width(Length::Fixed(menu.trigger_width()))
        .style(theme::menu_trigger_button(is_open))
        .on_press(on_toggle(menu));

        items = items.push(mouse_area(btn).on_enter(on_hover(menu)));
    }

    let helper_pill = button(
        row![
            text("Hover any button for tips")
                .size(10.5)
                .color(theme::TEXT_MUTED),
            text("·").size(10.5).color(theme::TEXT_DISABLED),
            text("Shortcuts")
                .size(10.5)
                .font(theme::FONT_UI_MEDIUM)
                .color(theme::TEXT_SECONDARY),
            container(
                text("F1")
                    .size(9.5)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::ACCENT_TEAL),
            )
            .padding([0, 4])
            .style(theme::kbd_badge),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([2, 6])
    .style(theme::ghost_button)
    .on_press(on_shortcuts);

    container(
        row![items, container(text("")).width(Length::Fill), helper_pill]
            .align_y(Alignment::Center),
    )
    .padding(Padding {
        top: 2.0,
        right: 10.0,
        bottom: 2.0,
        left: BAR_LEFT_PAD,
    })
    .width(Length::Fill)
    .height(Length::Fixed(MENU_BAR_HEIGHT))
    .style(theme::menu_bar_surface)
    .into()
}

/// Anchored dropdown overlay rendered below the 28px menu strip so sibling menu headers stay
/// hover-switchable while clicking anywhere outside dismisses the dropdown.
pub fn view_dropdown_overlay<'a, Message: Clone + 'a>(
    ctx: MenuContext<'a>,
    on_command: impl Fn(MenuCommand) -> Message + Copy + 'a,
    on_close: Message,
) -> Option<Element<'a, Message>> {
    let menu = ctx.open_menu?;
    let (width, list): (f32, Vec<Element<'a, Message>>) = match menu {
        TopMenu::File => {
            let mut items = vec![
                menu_item(
                    "Open Media…",
                    Some("Ctrl+O"),
                    true,
                    false,
                    on_command(MenuCommand::OpenMedia),
                ),
                menu_item(
                    "Load Project (.snipmux.json)…",
                    Some("Ctrl+Shift+O"),
                    true,
                    false,
                    on_command(MenuCommand::LoadProject),
                ),
                menu_item(
                    "Save Project…",
                    Some("Ctrl+S"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SaveProject),
                ),
                menu_item(
                    "Save Frame Snapshot…",
                    Some("Ctrl+Shift+S"),
                    ctx.has_session && ctx.has_video,
                    false,
                    on_command(MenuCommand::SaveSnapshot),
                ),
            ];
            if !ctx.recent_files.is_empty() {
                items.push(menu_sep());
                for path in ctx.recent_files.iter().take(5) {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Recent Media");
                    let short = if name.chars().count() > 26 {
                        format!("Recent: {}…", name.chars().take(25).collect::<String>())
                    } else {
                        format!("Recent: {name}")
                    };
                    items.push(menu_item(
                        short,
                        None,
                        true,
                        false,
                        on_command(MenuCommand::OpenRecent(path.clone())),
                    ));
                }
                items.push(menu_item(
                    "Clear Recent Files",
                    None,
                    true,
                    false,
                    on_command(MenuCommand::ClearRecent),
                ));
            }
            items.extend([
                menu_sep(),
                menu_item(
                    "Export YouTube Chapters (.txt)…",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ExportCutList(
                        CutListExportFormat::YouTubeChapters,
                    )),
                ),
                menu_item(
                    "Export DaVinci / Premiere EDL (.edl)…",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ExportCutList(CutListExportFormat::Edl)),
                ),
                menu_item(
                    "Export Final Cut Pro XML (.fcpxml)…",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ExportCutList(CutListExportFormat::Fcpxml)),
                ),
                menu_item(
                    "Export Cut Sheet CSV (.csv)…",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ExportCutList(CutListExportFormat::Csv)),
                ),
                menu_sep(),
                menu_item(
                    "Batch Join / Merge Multiple Files…",
                    None,
                    true,
                    false,
                    on_command(MenuCommand::OpenBatchJoin),
                ),
                menu_item(
                    "Batch Folder Queue Processor…",
                    None,
                    true,
                    false,
                    on_command(MenuCommand::OpenBatchQueue),
                ),
                menu_sep(),
                menu_item(
                    "Add External Audio / Subtitle Track…",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::AddExternalTrack),
                ),
                menu_item(
                    "Demux All Tracks Losslessly…",
                    None,
                    ctx.has_session && !ctx.demux_busy,
                    false,
                    on_command(MenuCommand::DemuxAllTracks),
                ),
                menu_sep(),
                menu_item(
                    "Export Lossless / Smart Cut…",
                    Some("Ctrl+E"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::Export),
                ),
                menu_sep(),
                menu_item(
                    "Close Current Media",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::CloseMedia),
                ),
            ]);
            (268.0, items)
        }
        TopMenu::Edit => (
            262.0,
            vec![
                menu_item(
                    ctx.undo_label
                        .map(|l| format!("Undo: {l}"))
                        .unwrap_or_else(|| "Undo".to_string()),
                    Some("Ctrl+Z"),
                    ctx.can_undo,
                    false,
                    on_command(MenuCommand::Undo),
                ),
                menu_item(
                    ctx.redo_label
                        .map(|l| format!("Redo: {l}"))
                        .unwrap_or_else(|| "Redo".to_string()),
                    Some("Ctrl+Y"),
                    ctx.can_redo,
                    false,
                    on_command(MenuCommand::Redo),
                ),
                menu_sep(),
                menu_item(
                    "Set Clip In Point at Playhead",
                    Some("I"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SetIn),
                ),
                menu_item(
                    "Set Clip Out Point at Playhead",
                    Some("O"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SetOut),
                ),
                menu_item(
                    "Split Clip at Playhead",
                    Some("S"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SplitAtPlayhead),
                ),
                menu_item(
                    "Add 5s Clip at Playhead",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::AddClipAtPlayhead),
                ),
                menu_sep(),
                menu_item(
                    "Invert Kept / Cut Clips",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::InvertClips),
                ),
                menu_item(
                    "Auto-Cut Silences (Waveform)",
                    None,
                    ctx.has_session && ctx.has_waveform,
                    false,
                    on_command(MenuCommand::AutoCutSilences),
                ),
                menu_item(
                    "Auto-Split Scene Changes",
                    None,
                    ctx.has_session && ctx.has_video && !ctx.detect_busy,
                    false,
                    on_command(MenuCommand::DetectScenes),
                ),
                menu_item(
                    "Auto-Trim Black Frames",
                    None,
                    ctx.has_session && ctx.has_video && !ctx.detect_busy,
                    false,
                    on_command(MenuCommand::TrimBlackFrames),
                ),
                menu_sep(),
                menu_item(
                    "Split Every 60 Seconds (Shorts/Reels)",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SplitByDurationSecs(60)),
                ),
                menu_item(
                    "Split Every 5 Minutes",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SplitByDurationSecs(300)),
                ),
                menu_item(
                    "Split Into 4 Equal Parts",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SplitIntoNParts(4)),
                ),
                menu_item(
                    "Split Under 10 MB Chunks (Discord)",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SplitByMaxSizeMb(10)),
                ),
                menu_item(
                    "Split Under 50 MB Chunks",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::SplitByMaxSizeMb(50)),
                ),
                menu_sep(),
                menu_item(
                    "Load Media Chapters as Clips",
                    None,
                    ctx.has_session && ctx.chapter_count > 0,
                    false,
                    on_command(MenuCommand::LoadChapters),
                ),
                menu_item(
                    "Add Chapter Marker at Playhead",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::AddChapterAtPlayhead),
                ),
                menu_item(
                    "Generate Chapters from Kept Clips",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ChaptersFromClips),
                ),
                menu_item(
                    "Clear Chapter Markers",
                    None,
                    ctx.has_session && ctx.chapter_count > 0,
                    false,
                    on_command(MenuCommand::ClearChapters),
                ),
                menu_item(
                    "Rotate Video +90° (Lossless Header)",
                    None,
                    ctx.has_session && ctx.has_video,
                    false,
                    on_command(MenuCommand::RotateLosslessCw),
                ),
                menu_item(
                    "Reset All Clips",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ResetClips),
                ),
            ],
        ),
        TopMenu::Mode => (
            296.0,
            vec![
                menu_mode_item(
                    "Previous Keyframe (Lossless)",
                    "Snaps clip starts back to nearest prior IDR keyframe",
                    ctx.cut_mode == CutMode::KeyframeSnap(SnapMode::PreviousKeyframe),
                    on_command(MenuCommand::SetCutMode(CutMode::KeyframeSnap(
                        SnapMode::PreviousKeyframe,
                    ))),
                ),
                menu_mode_item(
                    "Nearest Keyframe (Lossless)",
                    "Snaps clip starts to the closest IDR keyframe",
                    ctx.cut_mode == CutMode::KeyframeSnap(SnapMode::NearestKeyframe),
                    on_command(MenuCommand::SetCutMode(CutMode::KeyframeSnap(
                        SnapMode::NearestKeyframe,
                    ))),
                ),
                menu_mode_item(
                    "Exact Cut (Stream Copy)",
                    "Cuts at exact timestamp (may pause until next IDR)",
                    ctx.cut_mode == CutMode::KeyframeSnap(SnapMode::Exact),
                    on_command(MenuCommand::SetCutMode(CutMode::KeyframeSnap(
                        SnapMode::Exact,
                    ))),
                ),
                menu_mode_item(
                    "Smart Cut (Frame-Accurate)",
                    "Re-encodes only the partial leading GOP, copies rest",
                    ctx.cut_mode == CutMode::SmartCut,
                    on_command(MenuCommand::SetCutMode(CutMode::SmartCut)),
                ),
                menu_sep(),
                menu_item(
                    "Cycle Cut Mode",
                    Some("M"),
                    true,
                    false,
                    on_command(MenuCommand::CycleCutMode),
                ),
            ],
        ),
        TopMenu::Playback => (
            258.0,
            vec![
                menu_item(
                    if ctx.playing { "Pause" } else { "Play" },
                    Some("Space / K"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::TogglePlayPause),
                ),
                menu_item(
                    "Preview Kept Clips Only (Skip Cuts)",
                    Some("P"),
                    ctx.has_session,
                    ctx.preview_cuts_only,
                    on_command(MenuCommand::TogglePreviewCutsOnly),
                ),
                menu_item(
                    if ctx.muted {
                        "Unmute Audio"
                    } else {
                        "Mute Audio"
                    },
                    None,
                    ctx.has_session,
                    ctx.muted,
                    on_command(MenuCommand::ToggleMute),
                ),
                menu_item(
                    "Hardware Decode (4K GPU)",
                    None,
                    true,
                    ctx.hw_accel_enabled,
                    on_command(MenuCommand::ToggleHwAccel),
                ),
                menu_sep(),
                menu_item(
                    "Speed: 0.5× (Half)",
                    None,
                    ctx.has_session,
                    (ctx.playback_rate - 0.5).abs() < 0.05,
                    on_command(MenuCommand::SetPlaybackRate(0.5)),
                ),
                menu_item(
                    "Speed: 1.0× (Normal)",
                    None,
                    ctx.has_session,
                    (ctx.playback_rate - 1.0).abs() < 0.05,
                    on_command(MenuCommand::SetPlaybackRate(1.0)),
                ),
                menu_item(
                    "Speed: 1.5× (Fast)",
                    None,
                    ctx.has_session,
                    (ctx.playback_rate - 1.5).abs() < 0.05,
                    on_command(MenuCommand::SetPlaybackRate(1.5)),
                ),
                menu_item(
                    "Speed: 2.0× (Double)",
                    Some("L"),
                    ctx.has_session,
                    (ctx.playback_rate - 2.0).abs() < 0.05,
                    on_command(MenuCommand::SetPlaybackRate(2.0)),
                ),
                menu_sep(),
                menu_item(
                    "Previous Frame",
                    Some("←"),
                    ctx.has_session && ctx.has_video,
                    false,
                    on_command(MenuCommand::StepFrame(-1)),
                ),
                menu_item(
                    "Next Frame",
                    Some("→"),
                    ctx.has_session && ctx.has_video,
                    false,
                    on_command(MenuCommand::StepFrame(1)),
                ),
                menu_item(
                    "Previous Keyframe (IDR)",
                    Some("Shift+←"),
                    ctx.has_session && ctx.has_video,
                    false,
                    on_command(MenuCommand::StepKeyframe(-1)),
                ),
                menu_item(
                    "Next Keyframe (IDR)",
                    Some("Shift+→"),
                    ctx.has_session && ctx.has_video,
                    false,
                    on_command(MenuCommand::StepKeyframe(1)),
                ),
                menu_sep(),
                menu_item(
                    "Jump to Start",
                    Some("Home"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::JumpToStart),
                ),
                menu_item(
                    "Jump to End",
                    Some("End"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::JumpToEnd),
                ),
            ],
        ),
        TopMenu::Subtitles => {
            let mut items = vec![
                menu_item(
                    "Import Subtitle (.srt / .vtt / .ass)…",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ImportSubtitles),
                ),
                menu_item(
                    "Add Subtitle Cue at Playhead",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::AddSubtitleCue),
                ),
            ];
            if let Some(sub_idx) = ctx.embedded_sub_stream {
                items.push(menu_item(
                    "Extract Embedded Subtitle Track",
                    None,
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ExtractEmbeddedSubtitles(sub_idx)),
                ));
            }
            items.extend([
                menu_sep(),
                menu_item(
                    "Fix Overlapping Cues",
                    None,
                    ctx.has_session && ctx.has_subtitles,
                    false,
                    on_command(MenuCommand::FixSubtitleOverlaps),
                ),
                menu_item(
                    "Jump to Next Lint Issue",
                    None,
                    ctx.has_session && ctx.subtitle_issue_count > 0,
                    false,
                    on_command(MenuCommand::JumpToNextSubtitleIssue),
                ),
                menu_sep(),
                menu_item(
                    "Cut Filler Words From Video",
                    None,
                    ctx.has_session && ctx.has_subtitles,
                    false,
                    on_command(MenuCommand::CutFillerCues),
                ),
                menu_item(
                    "Keep Spoken Dialogue Only",
                    None,
                    ctx.has_session && ctx.has_subtitles,
                    false,
                    on_command(MenuCommand::KeepSpokenRanges),
                ),
                menu_sep(),
                menu_item(
                    "Export .srt Sidecar…",
                    None,
                    ctx.has_session && ctx.has_subtitles,
                    false,
                    on_command(MenuCommand::ExportSubtitles(SubtitleFormat::Srt)),
                ),
                menu_item(
                    "Export .vtt Sidecar…",
                    None,
                    ctx.has_session && ctx.has_subtitles,
                    false,
                    on_command(MenuCommand::ExportSubtitles(SubtitleFormat::Vtt)),
                ),
                menu_item(
                    "Clear Subtitle Track",
                    None,
                    ctx.has_session && ctx.has_subtitles,
                    false,
                    on_command(MenuCommand::ClearSubtitles),
                ),
            ]);
            (266.0, items)
        }
        TopMenu::View => (
            234.0,
            vec![
                menu_item(
                    "Zoom In Timeline",
                    Some("+"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ZoomIn),
                ),
                menu_item(
                    "Zoom Out Timeline",
                    Some("-"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ZoomOut),
                ),
                menu_item(
                    "Zoom to Fit Entire Media",
                    Some("0"),
                    ctx.has_session,
                    false,
                    on_command(MenuCommand::ZoomFit),
                ),
                menu_sep(),
                menu_item(
                    "Timeline Filmstrip & Hover Preview",
                    None,
                    true,
                    ctx.show_thumbnails,
                    on_command(MenuCommand::ToggleTimelineThumbnails),
                ),
                menu_item(
                    "9:16 Shorts Safe-Zone Guide",
                    Some("G"),
                    ctx.has_session && ctx.has_video,
                    ctx.show_vertical_guide,
                    on_command(MenuCommand::ToggleVerticalGuide),
                ),
                menu_sep(),
                menu_item(
                    "Segments Inspector",
                    Some("1"),
                    true,
                    ctx.sidebar_tab == SidebarTab::Segments,
                    on_command(MenuCommand::SelectSidebarTab(SidebarTab::Segments)),
                ),
                menu_item(
                    "Subtitles Workbench",
                    Some("2"),
                    true,
                    ctx.sidebar_tab == SidebarTab::Subtitles,
                    on_command(MenuCommand::SelectSidebarTab(SidebarTab::Subtitles)),
                ),
                menu_item(
                    "Streams Selector",
                    Some("3"),
                    true,
                    ctx.sidebar_tab == SidebarTab::Streams,
                    on_command(MenuCommand::SelectSidebarTab(SidebarTab::Streams)),
                ),
            ],
        ),
        TopMenu::Help => (
            240.0,
            vec![menu_item(
                "Keyboard Shortcuts & Guide",
                Some("F1"),
                true,
                false,
                on_command(MenuCommand::OpenShortcutsModal),
            )],
        ),
    };

    let dropdown_card = opaque(
        container(
            scrollable(container(column(list).spacing(2)).padding(Padding {
                top: 0.0,
                right: 10.0,
                bottom: 0.0,
                left: 0.0,
            }))
            .height(Length::Shrink)
            .style(theme::studio_scrollable),
        )
        .padding(5)
        .width(Length::Fixed(width))
        .max_height(460.0)
        .style(theme::menu_dropdown),
    );

    let positioned = container(dropdown_card)
        .padding(Padding {
            top: 2.0,
            right: 0.0,
            bottom: 0.0,
            left: menu.dropdown_left_x(),
        })
        .width(Length::Fill)
        .height(Length::Fill);

    let dismiss_backdrop =
        mouse_area(container(text("")).width(Length::Fill).height(Length::Fill)).on_press(on_close);

    // Leave the top 28px menu bar uncovered so hovering sibling menus switches dropdowns live!
    Some(
        container(stack![dismiss_backdrop, positioned])
            .padding(Padding {
                top: MENU_BAR_HEIGHT + 1.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
    )
}

/// Centered darkroom modal summarizing keyboard shortcuts, mouse gestures, and cut modes.
pub fn view_shortcuts_modal<'a, Message: Clone + 'a>(on_close: Message) -> Element<'a, Message> {
    let header = row![
        row![
            icons::icon(icons::BRAND_MARK, 18.0, theme::ACCENT_TEAL),
            text("SnipMux — Shortcuts & Quick Guide")
                .size(16)
                .font(theme::FONT_UI_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        container(text("")).width(Length::Fill),
        button(icons::icon(icons::CLOSE, 14.0, theme::TEXT_MUTED))
            .padding([5, 6])
            .style(theme::ghost_button)
            .on_press(on_close.clone()),
    ]
    .align_y(Alignment::Center);

    let shortcut_row = |keys: &'static str, desc: &'static str| -> Element<'a, Message> {
        row![
            container(
                text(keys)
                    .size(10.5)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::ACCENT_TEAL),
            )
            .padding([2, 6])
            .style(theme::kbd_badge),
            container(text("")).width(Length::Fill),
            text(desc).size(11.5).color(theme::TEXT_SECONDARY),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
    };

    let left_col = column![
        text("KEYBOARD SHORTCUTS")
            .size(10)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        shortcut_row("Space", "Play / Pause"),
        shortcut_row("P", "Preview Kept Clips Only (skip disabled cuts)"),
        shortcut_row("J / K / L", "Shuttle slower/back · Pause · Faster (2×)"),
        shortcut_row("← / →", "Step 1 frame backward / forward"),
        shortcut_row("Shift+← / →", "Jump to previous / next keyframe"),
        shortcut_row("Tab / Shift+Tab", "Select next / previous clip"),
        shortcut_row("Del / Shift+Del", "Toggle keep/cut · Delete active clip"),
        shortcut_row("I / O / S", "Set In · Set Out · Split clip at playhead"),
        shortcut_row("M / G", "Cycle cut mode · Toggle 9:16 guide"),
        shortcut_row("1 / 2 / 3", "Switch Segments / Subtitles / Streams tab"),
        shortcut_row("+ / - / 0", "Zoom timeline in / out / fit"),
        shortcut_row("Ctrl+Z / Ctrl+Y", "Context-aware Undo / Redo"),
        shortcut_row("Ctrl+O / Ctrl+S", "Open media / Save project"),
        shortcut_row("Ctrl+Shift+S", "Save full-resolution frame snapshot"),
        shortcut_row("Ctrl+E", "Open export dialog"),
        shortcut_row("F1 / Esc", "Toggle guide / Close dialog"),
    ]
    .spacing(5)
    .width(Length::FillPortion(1));

    let guide_item = |title: &'static str, detail: &'static str| -> Element<'a, Message> {
        column![
            text(title)
                .size(11.5)
                .font(theme::FONT_UI_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            text(detail).size(11).color(theme::TEXT_MUTED),
        ]
        .spacing(2)
        .into()
    };

    let right_col = column![
        text("MOUSE & TIMELINE GESTURES")
            .size(10)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        guide_item(
            "Single-click a clip",
            "Selects the clip and jumps the playhead to its start timestamp.",
        ),
        guide_item(
            "Double-click a clip",
            "Jumps to clip start and zooms the timeline to frame that clip's duration.",
        ),
        guide_item(
            "Drag clip edges / scroll wheel",
            "Trim clip In/Out handles directly; scroll to zoom, middle-drag to pan.",
        ),
        rule::horizontal(1).style(theme::hairline_rule),
        text("CUT MODES EXPLAINED")
            .size(10)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        guide_item(
            "Prev KF / Nearest (Lossless)",
            "Instant zero-reencode stream copy snapped to IDR keyframes.",
        ),
        guide_item(
            "Smart Cut (Frame-Accurate)",
            "Re-encodes only the tiny leading partial GOP; copies the rest losslessly.",
        ),
        guide_item(
            "Auto-Cut, Scenes & Text Editing",
            "Auto-cut silences, scenes, or black frames in Segments; cut spoken cues or fillers in Subtitles.",
        ),
        guide_item(
            "Multi-Track Audio, Shorts & Batch Join",
            "Switch monitored audio + LUFS in Streams, toggle 9:16 guide, or join/export GIF, Discord 10MB & EDL.",
        ),
    ]
    .spacing(8)
    .width(Length::FillPortion(1));

    let body = row![
        left_col,
        container(rule::vertical(1).style(theme::hairline_rule)).height(Length::Fixed(415.0)),
        right_col,
    ]
    .spacing(18);

    let footer = row![
        text("SnipMux — Pure-Rust Lossless Video Trimmer & Subtitle Workbench")
            .size(10.5)
            .color(theme::TEXT_MUTED),
        container(text("")).width(Length::Fill),
        button(text("Close").size(12).font(theme::FONT_UI_SEMIBOLD))
            .padding([6, 16])
            .style(theme::primary_button)
            .on_press(on_close),
    ]
    .align_y(Alignment::Center);

    let card = container(
        column![
            header,
            rule::horizontal(1).style(theme::hairline_rule),
            container(
                scrollable(container(body).padding(Padding {
                    top: 0.0,
                    right: 14.0,
                    bottom: 4.0,
                    left: 0.0,
                }))
                .height(Length::Shrink)
                .style(theme::studio_scrollable),
            )
            .max_height(435),
            rule::horizontal(1).style(theme::hairline_rule),
            footer,
        ]
        .spacing(14),
    )
    .padding(20)
    .width(710)
    .style(theme::modal_card);

    opaque(
        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(theme::modal_backdrop),
    )
}

fn menu_item<'a, Message: Clone + 'a>(
    label: impl Into<String>,
    shortcut: Option<&'static str>,
    enabled: bool,
    checked: bool,
    msg: Message,
) -> Element<'a, Message> {
    let check_col = text(if checked { "✓" } else { "" })
        .size(11)
        .font(theme::FONT_UI_SEMIBOLD)
        .color(theme::ACCENT_TEAL)
        .width(Length::Fixed(14.0));

    let mut content = row![
        check_col,
        text(label.into())
            .size(11.5)
            .font(if checked {
                theme::FONT_UI_SEMIBOLD
            } else {
                theme::FONT_UI_MEDIUM
            })
            .color(if enabled {
                theme::TEXT_PRIMARY
            } else {
                theme::TEXT_DISABLED
            }),
        container(text("")).width(Length::Fill),
    ]
    .spacing(4)
    .align_y(Alignment::Center);

    if let Some(sc) = shortcut {
        content = content.push(text(sc).size(10).font(Font::MONOSPACE).color(if enabled {
            theme::TEXT_MUTED
        } else {
            theme::TEXT_DISABLED
        }));
    }

    button(content)
        .padding([5, 8])
        .width(Length::Fill)
        .style(theme::menu_item_button)
        .on_press_maybe(enabled.then_some(msg))
        .into()
}

fn menu_mode_item<'a, Message: Clone + 'a>(
    title: &'static str,
    subtitle: &'static str,
    checked: bool,
    msg: Message,
) -> Element<'a, Message> {
    let check_col = text(if checked { "✓" } else { "" })
        .size(11)
        .font(theme::FONT_UI_SEMIBOLD)
        .color(theme::ACCENT_TEAL)
        .width(Length::Fixed(14.0));

    let content = row![
        check_col,
        column![
            text(title)
                .size(11.5)
                .font(if checked {
                    theme::FONT_UI_SEMIBOLD
                } else {
                    theme::FONT_UI_MEDIUM
                })
                .color(if checked {
                    theme::ACCENT_TEAL
                } else {
                    theme::TEXT_PRIMARY
                }),
            text(subtitle).size(10).color(theme::TEXT_MUTED),
        ]
        .spacing(1),
    ]
    .spacing(4)
    .align_y(Alignment::Start);

    button(content)
        .padding([5, 8])
        .width(Length::Fill)
        .style(theme::menu_item_button)
        .on_press(msg)
        .into()
}

fn menu_sep<'a, Message: 'a>() -> Element<'a, Message> {
    container(rule::horizontal(1).style(theme::hairline_rule))
        .padding([3, 6])
        .into()
}
