use crate::icons;
use crate::theme;
use crate::widgets::hint;
use iced::widget::{
    button, column, container, progress_bar, row, rule, scrollable, text, text_input,
};
use iced::{Alignment, Element, Font, Length};
use media_core::{
    CaptionPosition, CaptionStylePreset, CustomCaptionStyle, SubtitleFormat, SubtitleIssue,
    SubtitleIssueKind, SubtitleTrack, TimestampUs,
};
use media_engine::{ModelDownloadProgress, TranscribeProgress, WhisperModelPreset};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone)]
pub enum SubtitleAction {
    ImportFileDialog,
    ExtractEmbedded(usize),
    ExportSidecarDialog(SubtitleFormat),
    AddCueAtPlayhead,
    ClearTrack,
    JumpToCue(u64, TimestampUs),
    StartEditCue(u64),
    EditCueDraftChanged(String),
    CommitCueEdit,
    CancelCueEdit,
    NudgeCueStart { id: u64, delta_us: i64 },
    NudgeCueEnd { id: u64, delta_us: i64 },
    SetCueStartToPlayhead(u64),
    SetCueEndToPlayhead(u64),
    SplitCueAtPlayhead(u64),
    MergeCueWithNext(u64),
    DeleteCue(u64),
    CutCueFromVideo(u64),
    CutFillerCues,
    KeepSpokenRanges,
    SetCaptionStyle(CaptionStylePreset),
    CycleCustomCaptionFont,
    AdjustCustomCaptionSize(i16),
    SetCustomCaptionColor([u8; 3]),
    SetCustomCaptionPosition(CaptionPosition),
    ToggleCustomCaptionBold,
    ToggleCustomCaptionBox,
    AdjustCustomCaptionOutline(i8),
    ToggleSearchBar,
    SearchQueryChanged(String),
    ReplaceQueryChanged(String),
    ReplaceAllMatches,
    ToggleBilingualMode,
    ImportTranslationDialog,
    StartEditTranslation(u64),
    EditTranslationDraftChanged(String),
    CommitTranslationEdit,
    CancelTranslationEdit,
    AutoBalanceLines,
    StripHearingImpaired,
    ToggleSyncPanel,
    ConvertFpsDrift(f64, f64),
    MarkSyncPointA,
    MarkSyncPointB,
    ApplyPointSync,
    ClearSyncPoints,
    ShiftAll(i64),
    FixOverlaps,
    JumpToNextIssue,
    ToggleWhisperPanel,
    SetWhisperPreset(WhisperModelPreset),
    CycleWhisperLanguage,
    ToggleWhisperGpu,
    PickWhisperModelFile,
    DownloadWhisperModel,
    InstallWhisperCli,
    CancelWhisperDownload,
    StartTranscribe,
    CancelTranscribe,
    ScrollCueList { offset_y: f32, viewport_height: f32 },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SubtitlePanelCache<'a> {
    pub filler_count: usize,
    pub has_word_timings: bool,
    pub has_translations: bool,
    pub matching_ids: Option<&'a HashSet<u64>>,
    pub scroll_offset_y: f32,
    pub viewport_height: f32,
}

const CUE_ROW_HEIGHT: f32 = 52.0;
const CUE_ROW_HEIGHT_BILINGUAL: f32 = 68.0;
const CUE_ROW_GAP: f32 = 4.0;
const CUE_VIRTUAL_THRESHOLD: usize = 50;

#[derive(Debug, Clone, Default)]
pub enum ModelDownloadPhase {
    #[default]
    Idle,
    Downloading(ModelDownloadProgress),
    Error(String),
}

#[derive(Debug, Clone, Default)]
pub enum TranscribePhase {
    #[default]
    Idle,
    Running(TranscribeProgress),
    Error(String),
}

pub fn format_issue_summary(kind: &SubtitleIssueKind) -> String {
    match kind {
        SubtitleIssueKind::InvalidTiming => "Invalid timing (end <= start)".into(),
        SubtitleIssueKind::EmptyText => "Empty subtitle text".into(),
        SubtitleIssueKind::Overlap { overlap_us, .. } => {
            format!("Overlaps next cue by {} ms", overlap_us / 1_000)
        }
        SubtitleIssueKind::HighCps { cps } => format!("Reading speed high ({cps:.1} CPS)"),
        SubtitleIssueKind::TooShort { duration } => {
            format!("Cue too short ({} ms)", duration.0 / 1_000)
        }
        SubtitleIssueKind::TooLong { duration } => {
            format!("Cue too long ({:.1}s)", duration.as_secs_f64())
        }
        SubtitleIssueKind::TooManyLines { lines } => format!("Too many lines ({lines})"),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    track: Option<&'a SubtitleTrack>,
    issues: &'a [SubtitleIssue],
    issue_ids: &'a HashSet<u64>,
    cache: SubtitlePanelCache<'a>,
    embedded_sub_stream: Option<usize>,
    has_audio_stream: bool,
    editing_cue: Option<(u64, &'a str)>,
    editing_translation: Option<(u64, &'a str)>,
    bilingual_mode: bool,
    sync_panel_open: bool,
    sync_point_a: Option<(TimestampUs, TimestampUs)>,
    sync_point_b: Option<(TimestampUs, TimestampUs)>,
    caption_style: CaptionStylePreset,
    custom_caption: &'a CustomCaptionStyle,
    search_open: bool,
    search_query: &'a str,
    replace_query: &'a str,
    whisper_expanded: bool,
    whisper_cli_available: bool,
    whisper_preset: WhisperModelPreset,
    whisper_language: &'a str,
    whisper_use_gpu: bool,
    whisper_model_path: Option<&'a Path>,
    model_download_phase: &'a ModelDownloadPhase,
    transcribe_phase: &'a TranscribePhase,
    on_action: impl Fn(SubtitleAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let cue_count = track.map_or(0, SubtitleTrack::len);
    let issue_count = issues.len();
    let is_transcribing = matches!(transcribe_phase, TranscribePhase::Running(_));
    let is_downloading = matches!(model_download_phase, ModelDownloadPhase::Downloading(_));
    let whisper_busy = is_transcribing || is_downloading;
    let show_whisper_body = whisper_expanded || whisper_busy;

    let issue_badge = if issue_count == 0 {
        container(text("Clean").size(9.5).font(theme::FONT_MONO_MEDIUM))
            .padding([2, 6])
            .style(theme::micro_badge(theme::ACCENT_TEAL))
    } else {
        container(
            text(format!("{issue_count} issues"))
                .size(9.5)
                .font(theme::FONT_MONO_SEMIBOLD),
        )
        .padding([2, 6])
        .style(theme::micro_badge(theme::ACCENT_AMBER))
    };

    let header = row![
        text("SUBTITLES")
            .size(10.5)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        text(format!("{cue_count}"))
            .size(11)
            .font(theme::FONT_MONO_MEDIUM)
            .color(theme::TEXT_SECONDARY),
        container(text("")).width(Length::Fill),
        issue_badge,
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let mut io_row = row![
        hint::tip_bottom(
            button(text("Import").size(11).font(theme::FONT_UI_MEDIUM))
                .padding([4, 7])
                .style(theme::ghost_button)
                .on_press(on_action(SubtitleAction::ImportFileDialog)),
            "Import Subtitle File",
            "Load an external .srt, .vtt, or .ass caption file into the editor.",
            None,
        ),
        hint::tip_bottom(
            button(
                row![
                    icons::icon(icons::PLUS, 11.5, theme::TEXT_SECONDARY),
                    text("Cue").size(11).font(theme::FONT_UI_MEDIUM),
                ]
                .spacing(3)
                .align_y(Alignment::Center),
            )
            .padding([4, 7])
            .style(theme::ghost_button)
            .on_press(on_action(SubtitleAction::AddCueAtPlayhead)),
            "Add Subtitle Cue",
            "Insert a new 2.5-second subtitle cue starting at the playhead.",
            None,
        ),
    ]
    .spacing(2)
    .align_y(Alignment::Center);

    if let Some(sub_idx) = embedded_sub_stream {
        io_row = io_row.push(hint::tip_bottom(
            button(text("Extract").size(11).font(theme::FONT_UI_MEDIUM))
                .padding([4, 7])
                .style(theme::tonal_toggle(true))
                .on_press(on_action(SubtitleAction::ExtractEmbedded(sub_idx))),
            "Extract Embedded Subtitles",
            "Load the media file's built-in text subtitle stream into the workbench.",
            None,
        ));
    }

    if cue_count > 0 {
        io_row = io_row
            .push(container(text("")).width(Length::Fill))
            .push(hint::tip_left(
                button(text(".srt").size(10.5).font(Font::MONOSPACE))
                    .padding([4, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(SubtitleAction::ExportSidecarDialog(
                        SubtitleFormat::Srt,
                    ))),
                "Export .srt Sidecar",
                "Save subtitles as a standalone SubRip (.srt) file.",
                None,
            ))
            .push(hint::tip_left(
                button(text(".vtt").size(10.5).font(Font::MONOSPACE))
                    .padding([4, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(SubtitleAction::ExportSidecarDialog(
                        SubtitleFormat::Vtt,
                    ))),
                "Export .vtt Sidecar",
                "Save subtitles as a standalone WebVTT (.vtt) file.",
                None,
            ))
            .push(hint::tip_left(
                button(text("Clear").size(10.5).font(theme::FONT_UI_MEDIUM))
                    .padding([4, 6])
                    .style(theme::ghost_danger_button)
                    .on_press(on_action(SubtitleAction::ClearTrack)),
                "Clear Subtitle Track",
                "Remove all cues from the track (press Ctrl+Z to undo).",
                None,
            ));
    }

    // Collapsible Offline Whisper AI section (clean flat surface)
    let whisper_toggle_row = row![
        icons::icon(icons::MIC, 13.0, theme::ACCENT_ICE),
        text("Offline Whisper")
            .size(11.5)
            .font(theme::FONT_UI_SEMIBOLD)
            .color(theme::TEXT_PRIMARY),
        container(text("")).width(Length::Fill),
        hint::tip_left(
            button(
                text(if show_whisper_body { "Hide" } else { "Expand" })
                    .size(10.5)
                    .font(theme::FONT_UI_MEDIUM),
            )
            .padding([2, 7])
            .style(theme::ghost_button)
            .on_press_maybe((!whisper_busy).then(|| on_action(SubtitleAction::ToggleWhisperPanel))),
            "Offline Whisper AI",
            "Show or hide local on-device speech-to-text transcription controls (no cloud upload).",
            None,
        ),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let mut whisper_col = column![whisper_toggle_row].spacing(7);

    if show_whisper_body {
        let mut preset_row = row![].spacing(2);
        for preset in WhisperModelPreset::ALL {
            let short_name = match preset {
                WhisperModelPreset::TinyEn => "tiny",
                WhisperModelPreset::BaseEn => "base",
                WhisperModelPreset::Small => "small",
                WhisperModelPreset::Medium => "med",
            };
            let active = *preset == whisper_preset;
            preset_row = preset_row.push(
                button(
                    text(short_name)
                        .size(10.5)
                        .font(if active {
                            theme::FONT_MONO_SEMIBOLD
                        } else {
                            Font::MONOSPACE
                        })
                        .align_x(Alignment::Center)
                        .width(Length::Fill),
                )
                .padding([3, 6])
                .width(Length::Fill)
                .style(theme::segmented_item(active))
                .on_press_maybe(
                    (!whisper_busy).then(|| on_action(SubtitleAction::SetWhisperPreset(*preset))),
                ),
            );
        }
        let preset_track = container(preset_row)
            .padding(2)
            .width(Length::Fill)
            .style(theme::segmented_track);

        let whisper_controls = row![
            hint::tip_bottom(
                button(
                    text(format!("Lang: {whisper_language}"))
                        .size(10.5)
                        .font(Font::MONOSPACE),
                )
                .padding([4, 7])
                .style(theme::secondary_button)
                .on_press_maybe(
                    (!is_transcribing).then(|| on_action(SubtitleAction::CycleWhisperLanguage))
                ),
                "Speech Language",
                "Click to cycle target transcription language (or 'auto' for language detection).",
                None,
            ),
            hint::tip_bottom(
                button(
                    text(if whisper_use_gpu { "GPU" } else { "CPU" })
                        .size(10.5)
                        .font(theme::FONT_MONO_MEDIUM),
                )
                .padding([4, 8])
                .style(theme::tonal_toggle(whisper_use_gpu))
                .on_press_maybe(
                    (!is_transcribing).then(|| on_action(SubtitleAction::ToggleWhisperGpu))
                ),
                "Whisper Compute Mode",
                "Toggle GPU acceleration vs CPU-only local transcription.",
                None,
            ),
            container(text("")).width(Length::Fill),
            hint::tip_left(
                button(text("Browse…").size(10.5).font(theme::FONT_UI_MEDIUM))
                    .padding([4, 8])
                    .style(theme::secondary_button)
                    .on_press_maybe(
                        (!whisper_busy).then(|| on_action(SubtitleAction::PickWhisperModelFile)),
                    ),
                "Select Local Whisper Model",
                "Choose a downloaded GGML Whisper model (.bin) file from your computer.",
                None,
            ),
        ]
        .spacing(5)
        .align_y(Alignment::Center);

        whisper_col = whisper_col.push(preset_track).push(whisper_controls);

        match model_download_phase {
            ModelDownloadPhase::Downloading(dl) => {
                let frac = if dl.fraction.is_finite() {
                    dl.fraction.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                whisper_col = whisper_col
                    .push(
                        progress_bar(0.0..=1.0, frac)
                            .girth(6)
                            .style(theme::studio_progress_bar),
                    )
                    .push(
                        row![
                            text(&dl.status).size(10.0).color(theme::TEXT_SECONDARY),
                            container(text("")).width(Length::Fill),
                            button(text("Cancel").size(10.0))
                                .padding([2, 7])
                                .style(theme::danger_button)
                                .on_press(on_action(SubtitleAction::CancelWhisperDownload)),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    );
            }
            ModelDownloadPhase::Error(err) => {
                whisper_col = whisper_col
                    .push(
                        container(
                            text(err)
                                .size(10)
                                .font(Font::MONOSPACE)
                                .color(theme::ACCENT_RAZOR),
                        )
                        .padding([5, 7])
                        .width(Length::Fill)
                        .style(theme::callout_banner(theme::ACCENT_RAZOR)),
                    )
                    .push(hint::tip_left(
                        button(
                            text(format!("Retry Download ({})", whisper_preset.label()))
                                .size(10.5)
                                .font(theme::FONT_UI_MEDIUM)
                                .align_x(Alignment::Center)
                                .width(Length::Fill),
                        )
                        .padding([5, 8])
                        .width(Length::Fill)
                        .style(theme::secondary_button)
                        .on_press_maybe(
                            (!whisper_busy)
                                .then(|| on_action(SubtitleAction::DownloadWhisperModel)),
                        ),
                        "Download Verified Whisper Model",
                        "Downloads the official GGML model from Hugging Face with SHA-256 checksum verification.",
                        None,
                    ));
            }
            ModelDownloadPhase::Idle => {
                if let Some(p) = whisper_model_path {
                    let model_label = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("model.bin");
                    whisper_col = whisper_col.push(
                        text(model_label)
                            .size(10)
                            .font(Font::MONOSPACE)
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    whisper_col = whisper_col.push(hint::tip_left(
                        button(
                            text(format!("Download {}", whisper_preset.label()))
                                .size(10.5)
                                .font(theme::FONT_UI_SEMIBOLD)
                                .align_x(Alignment::Center)
                                .width(Length::Fill),
                        )
                        .padding([5, 8])
                        .width(Length::Fill)
                        .style(theme::tonal_toggle(true))
                        .on_press_maybe(
                            (!is_transcribing)
                                .then(|| on_action(SubtitleAction::DownloadWhisperModel)),
                        ),
                        "One-Click Whisper Model Download",
                        "Downloads the official GGML model locally with live progress and SHA-256 verification.",
                        None,
                    ));
                }
            }
        }

        if !whisper_cli_available && !is_downloading {
            whisper_col = whisper_col.push(
                container(
                    row![
                        column![
                            text("whisper-cli not found")
                                .size(10.5)
                                .font(theme::FONT_UI_SEMIBOLD)
                                .color(theme::ACCENT_AMBER),
                            text("Install the local Whisper engine in 1 click.")
                                .size(9.5)
                                .color(theme::TEXT_MUTED),
                        ]
                        .spacing(1)
                        .width(Length::Fill),
                        hint::tip_left(
                            button(text("Install").size(10.5).font(theme::FONT_UI_SEMIBOLD))
                                .padding([4, 9])
                                .style(theme::secondary_button)
                                .on_press_maybe(
                                    (!whisper_busy)
                                        .then(|| on_action(SubtitleAction::InstallWhisperCli)),
                                ),
                            "Install whisper-cli Engine",
                            "Downloads official prebuilt whisper.cpp binaries into SnipMux's local bin folder.",
                            None,
                        ),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([5, 7])
                .width(Length::Fill)
                .style(theme::callout_banner(theme::ACCENT_AMBER)),
            );
        }

        match transcribe_phase {
            TranscribePhase::Running(prog) => {
                let frac = if prog.fraction.is_finite() {
                    prog.fraction.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                whisper_col = whisper_col
                    .push(
                        progress_bar(0.0..=1.0, frac)
                            .girth(6)
                            .style(theme::studio_progress_bar),
                    )
                    .push(
                        row![
                            text(&prog.status).size(10.5).color(theme::TEXT_SECONDARY),
                            container(text("")).width(Length::Fill),
                            button(text("Cancel").size(10.5))
                                .padding([3, 8])
                                .style(theme::danger_button)
                                .on_press(on_action(SubtitleAction::CancelTranscribe)),
                        ]
                        .align_y(Alignment::Center),
                    );
            }
            TranscribePhase::Error(err) => {
                whisper_col = whisper_col
                    .push(
                        container(
                            text(err)
                                .size(10)
                                .font(Font::MONOSPACE)
                                .color(theme::ACCENT_RAZOR),
                        )
                        .padding([5, 7])
                        .width(Length::Fill)
                        .style(theme::callout_banner(theme::ACCENT_RAZOR)),
                    )
                    .push(hint::tip_left(
                        button(
                            text("Transcribe Offline")
                                .size(11.5)
                                .font(theme::FONT_UI_SEMIBOLD)
                                .align_x(Alignment::Center)
                                .width(Length::Fill),
                        )
                        .padding([6, 10])
                        .width(Length::Fill)
                        .style(theme::primary_button)
                        .on_press_maybe(
                            (has_audio_stream && whisper_model_path.is_some() && !is_downloading)
                                .then(|| on_action(SubtitleAction::StartTranscribe)),
                        ),
                        "Run Local Whisper AI",
                        "Generates time-synced captions 100% locally from the active monitored audio track (no cloud upload).",
                        None,
                    ));
            }
            TranscribePhase::Idle => {
                whisper_col = whisper_col.push(hint::tip_left(
                    button(
                        text("Transcribe Offline")
                            .size(11.5)
                            .font(theme::FONT_UI_SEMIBOLD)
                            .align_x(Alignment::Center)
                            .width(Length::Fill),
                    )
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(theme::primary_button)
                    .on_press_maybe(
                        (has_audio_stream && whisper_model_path.is_some() && !is_downloading)
                            .then(|| on_action(SubtitleAction::StartTranscribe)),
                    ),
                    "Run Local Whisper AI",
                    "Generates time-synced captions 100% locally from the active monitored audio track (no cloud upload).",
                    None,
                ));
            }
        }
    }

    let whisper_card = container(whisper_col)
        .padding([8, 10])
        .width(Length::Fill)
        .style(theme::surface_card);

    let mut content = column![header, io_row, whisper_card].spacing(8);

    if let Some(sub_track) = track
        && !sub_track.is_empty()
    {
        // Global timing shift + lint tools
        let lint_bar = row![
            hint::tip_bottom(
                button(text("−0.1s").size(10.5).font(Font::MONOSPACE))
                    .padding([3, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(SubtitleAction::ShiftAll(-100_000))),
                "Shift All Earlier (−100 ms)",
                "Move every subtitle cue 0.1 seconds earlier to fix global sync drift.",
                None,
            ),
            hint::tip_bottom(
                button(text("+0.1s").size(10.5).font(Font::MONOSPACE))
                    .padding([3, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(SubtitleAction::ShiftAll(100_000))),
                "Shift All Later (+100 ms)",
                "Move every subtitle cue 0.1 seconds later to fix global sync drift.",
                None,
            ),
            container(text("")).width(Length::Fill),
            hint::tip_left(
                button(text("Fix Overlaps").size(10.5).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 7])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::FixOverlaps)),
                "Fix Overlapping Cues",
                "Trim cue end times so consecutive captions never overlap on screen.",
                None,
            ),
            hint::tip_left(
                button(text("Next Issue").size(10.5).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 7])
                    .style(theme::tonal_toggle(issue_count > 0))
                    .on_press_maybe(
                        (issue_count > 0).then(|| on_action(SubtitleAction::JumpToNextIssue)),
                    ),
                "Jump to Next Lint Issue",
                "Select and seek to the next cue with a timing, overlap, or high reading-speed (CPS) warning.",
                None,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        content = content.push(lint_bar);

        // Live WYSIWYG caption style preview selector (also used for Burn-In ASS export)
        let mut style_btns = row![].spacing(2);
        for &style in CaptionStylePreset::ALL {
            let active = caption_style == style;
            let short = match style {
                CaptionStylePreset::BroadcastClean => "Clean",
                CaptionStylePreset::ShortsBoldYellow => "Shorts",
                CaptionStylePreset::KaraokeHighlight => "Karaoke",
                CaptionStylePreset::MinimalMono => "Mono",
                CaptionStylePreset::Custom => "Custom",
            };
            style_btns = style_btns.push(hint::tip_bottom(
                button(text(short).size(9.5).font(if active {
                    theme::FONT_UI_SEMIBOLD
                } else {
                    theme::FONT_UI_MEDIUM
                }))
                .padding([3, 5])
                .style(theme::segmented_item(active))
                .on_press(on_action(SubtitleAction::SetCaptionStyle(style))),
                style.label(),
                "Updates the live video caption preview immediately and sets the Burn-In export style.",
                None,
            ));
        }
        let style_bar = row![
            text("STYLE")
                .size(9.5)
                .font(theme::FONT_MONO_SEMIBOLD)
                .color(theme::TEXT_MUTED),
            container(style_btns)
                .padding(2)
                .style(theme::segmented_track),
        ]
        .spacing(5)
        .align_y(Alignment::Center);
        content = content.push(style_bar);

        if caption_style == CaptionStylePreset::Custom {
            let mut pos_btns = row![].spacing(2);
            for &pos in CaptionPosition::ALL {
                let active = custom_caption.position == pos;
                pos_btns = pos_btns.push(
                    button(text(pos.label()).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
                        .padding([2, 5])
                        .style(theme::segmented_item(active))
                        .on_press(on_action(SubtitleAction::SetCustomCaptionPosition(pos))),
                );
            }
            let mut color_btns = row![].spacing(3);
            for &(cname, rgb) in CustomCaptionStyle::COLOR_SWATCHES {
                let active = custom_caption.primary_rgb == rgb;
                color_btns = color_btns.push(
                    button(text(cname).size(9.0).font(theme::FONT_UI_MEDIUM))
                        .padding([2, 5])
                        .style(theme::tonal_toggle(active))
                        .on_press(on_action(SubtitleAction::SetCustomCaptionColor(rgb))),
                );
            }
            let custom_card = container(
                column![
                    row![
                        button(
                            text(&custom_caption.font_name)
                                .size(10)
                                .font(theme::FONT_UI_MEDIUM),
                        )
                        .padding([2, 7])
                        .style(theme::secondary_button)
                        .on_press(on_action(SubtitleAction::CycleCustomCaptionFont)),
                        button(text("−").size(10).font(Font::MONOSPACE))
                            .padding([2, 5])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::AdjustCustomCaptionSize(-4))),
                        text(format!("{}px", custom_caption.font_size))
                            .size(10)
                            .font(theme::FONT_MONO_SEMIBOLD)
                            .color(theme::ACCENT_TEAL),
                        button(text("+").size(10).font(Font::MONOSPACE))
                            .padding([2, 5])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::AdjustCustomCaptionSize(4))),
                        container(text("")).width(Length::Fill),
                        container(pos_btns).padding(1).style(theme::segmented_track),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                    row![color_btns, container(text("")).width(Length::Fill),]
                        .align_y(Alignment::Center),
                    row![
                        button(text("Bold").size(9.5).font(theme::FONT_UI_SEMIBOLD))
                            .padding([2, 6])
                            .style(theme::tonal_toggle(custom_caption.bold))
                            .on_press(on_action(SubtitleAction::ToggleCustomCaptionBold)),
                        button(text("Box").size(9.5).font(theme::FONT_UI_MEDIUM))
                            .padding([2, 6])
                            .style(theme::tonal_toggle(custom_caption.background_box))
                            .on_press(on_action(SubtitleAction::ToggleCustomCaptionBox)),
                        container(text("")).width(Length::Fill),
                        text("Outline").size(9.5).color(theme::TEXT_MUTED),
                        button(text("−").size(9.5).font(Font::MONOSPACE))
                            .padding([2, 5])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::AdjustCustomCaptionOutline(-1))),
                        text(format!("{}", custom_caption.outline_width))
                            .size(10)
                            .font(theme::FONT_MONO_SEMIBOLD)
                            .color(theme::TEXT_SECONDARY),
                        button(text("+").size(9.5).font(Font::MONOSPACE))
                            .padding([2, 5])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::AdjustCustomCaptionOutline(1))),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                ]
                .spacing(5),
            )
            .padding([7, 9])
            .width(Length::Fill)
            .style(theme::surface_card);
            content = content.push(custom_card);
        }

        // Descript-style transcript video editing toolbar (O(1) cached filler count)
        let filler_count = cache.filler_count;
        let text_edit_bar = row![
            hint::tip_bottom(
                button(
                    text(if filler_count > 0 {
                        format!("Cut Fillers ({filler_count})")
                    } else {
                        "Cut Fillers".to_string()
                    })
                    .size(10.5)
                    .font(theme::FONT_UI_MEDIUM),
                )
                .padding([3, 7])
                .style(theme::tonal_toggle(filler_count > 0))
                .on_press_maybe(
                    (filler_count > 0).then(|| on_action(SubtitleAction::CutFillerCues)),
                ),
                "Remove Verbal Fillers From Video",
                "Deletes filler cues ('um', 'uh', 'erm', 'you know') AND carves their time spans out of the lossless video cut list.",
                None,
            ),
            hint::tip_left(
                button(text("Keep Spoken").size(10.5).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 7])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::KeepSpokenRanges)),
                "Keep Spoken Dialogue Only",
                "Creates lossless video clips around all spoken subtitle cues (±150 ms padding), automatically jump-cutting dead air.",
                None,
            ),
            container(text("")).width(Length::Fill),
            hint::tip_left(
                button(text("Find").size(10.5).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 7])
                    .style(theme::tonal_toggle(search_open))
                    .on_press(on_action(SubtitleAction::ToggleSearchBar)),
                "Find & Replace Transcript",
                "Search captions live and bulk find/replace across the entire subtitle track.",
                Some("Ctrl+F"),
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        content = content.push(text_edit_bar);

        // Pro subtitle cleanup, bilingual translation, and FPS/2-point sync toolbar (O(1) cached flags)
        let has_word_timings = cache.has_word_timings;
        let has_translations = cache.has_translations;
        let pro_tools_bar = row![
            hint::tip_bottom(
                button(text("Bilingual").size(10).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 6])
                    .style(theme::tonal_toggle(bilingual_mode || has_translations))
                    .on_press(on_action(SubtitleAction::ToggleBilingualMode)),
                "Bilingual Translation Mode",
                "Show & edit secondary language lines per cue, preview dual captions live, and export bilingual SRT/VTT/ASS.",
                None,
            ),
            hint::tip_bottom(
                button(text("+Trans").size(10).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 6])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::ImportTranslationDialog)),
                "Import Translation Track",
                "Align a second .srt/.vtt/.ass file onto existing cues as bilingual secondary subtitles.",
                None,
            ),
            hint::tip_bottom(
                button(text("Balance").size(10).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 6])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::AutoBalanceLines)),
                "Auto-Balance Line Widths (<=42ch)",
                "Re-wrap long or 3+ line captions cleanly into 2 balanced broadcast lines at punctuation/word boundaries.",
                None,
            ),
            hint::tip_left(
                button(text("HI").size(10).font(theme::FONT_MONO_SEMIBOLD))
                    .padding([3, 6])
                    .style(theme::secondary_button)
                    .on_press(on_action(SubtitleAction::StripHearingImpaired)),
                "Strip Hearing-Impaired (SDH) Tags",
                "Remove [MUSIC], (sighs), and ♪ annotations and prune cues that become empty (undoable).",
                None,
            ),
            container(text("")).width(Length::Fill),
            hint::tip_left(
                button(text("Sync").size(10).font(theme::FONT_UI_MEDIUM))
                    .padding([3, 6])
                    .style(theme::tonal_toggle(sync_panel_open))
                    .on_press(on_action(SubtitleAction::ToggleSyncPanel)),
                "FPS Drift & 2-Point Sync",
                "Convert NTSC/PAL subtitle frame-rate drift (23.976↔25/24) or apply exact 2-point linear stretch sync.",
                None,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        content = content.push(pro_tools_bar);

        if has_word_timings {
            content = content.push(
                container(
                    text("Word-level Whisper timings active — Karaoke syncs to exact speech")
                        .size(9.5)
                        .color(theme::ACCENT_TEAL),
                )
                .padding([3, 7])
                .width(Length::Fill)
                .style(theme::flat_row_card(false, false)),
            );
        }

        if sync_panel_open {
            let pt_a_label = sync_point_a
                .map(|(orig, tgt)| format!("A: {}→{}", compact_ts(orig), compact_ts(tgt)))
                .unwrap_or_else(|| "Pt A: unset".to_string());
            let pt_b_label = sync_point_b
                .map(|(orig, tgt)| format!("B: {}→{}", compact_ts(orig), compact_ts(tgt)))
                .unwrap_or_else(|| "Pt B: unset".to_string());
            let can_apply_pts =
                matches!((sync_point_a, sync_point_b), (Some((oa, _)), Some((ob, _))) if ob > oa);

            let sync_card = container(
                column![
                    row![
                        text("FPS DRIFT")
                            .size(9.5)
                            .font(theme::FONT_MONO_SEMIBOLD)
                            .color(theme::TEXT_MUTED),
                        container(text("")).width(Length::Fill),
                        button(text("23.98→25").size(9.0).font(Font::MONOSPACE))
                            .padding([2, 5])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::ConvertFpsDrift(23.976, 25.0))),
                        button(text("25→23.98").size(9.0).font(Font::MONOSPACE))
                            .padding([2, 5])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::ConvertFpsDrift(25.0, 23.976))),
                        button(text("24→23.98").size(9.0).font(Font::MONOSPACE))
                            .padding([2, 5])
                            .style(theme::secondary_button)
                            .on_press(on_action(SubtitleAction::ConvertFpsDrift(24.0, 23.976))),
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center),
                    rule::horizontal(1).style(theme::hairline_rule),
                    row![
                        text("2-PT SYNC")
                            .size(9.5)
                            .font(theme::FONT_MONO_SEMIBOLD)
                            .color(theme::TEXT_MUTED),
                        container(text("")).width(Length::Fill),
                        hint::tip_left(
                            button(text("Mark A").size(9.5).font(theme::FONT_UI_MEDIUM))
                                .padding([2, 6])
                                .style(theme::tonal_toggle(sync_point_a.is_some()))
                                .on_press(on_action(SubtitleAction::MarkSyncPointA)),
                            "Mark Sync Point A",
                            "Map the active cue's start timestamp to the current video playhead as anchor A.",
                            None,
                        ),
                        hint::tip_left(
                            button(text("Mark B").size(9.5).font(theme::FONT_UI_MEDIUM))
                                .padding([2, 6])
                                .style(theme::tonal_toggle(sync_point_b.is_some()))
                                .on_press(on_action(SubtitleAction::MarkSyncPointB)),
                            "Mark Sync Point B",
                            "Map a later cue's start timestamp to the current video playhead as anchor B.",
                            None,
                        ),
                        button(text("Apply").size(9.5).font(theme::FONT_UI_SEMIBOLD))
                            .padding([2, 6])
                            .style(theme::tonal_toggle(can_apply_pts))
                            .on_press_maybe(
                                can_apply_pts.then(|| on_action(SubtitleAction::ApplyPointSync))
                            ),
                        button(text("×").size(10))
                            .padding([2, 4])
                            .style(theme::ghost_button)
                            .on_press(on_action(SubtitleAction::ClearSyncPoints)),
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center),
                    text(format!("{pt_a_label}  ·  {pt_b_label}"))
                        .size(9.5)
                        .font(Font::MONOSPACE)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(5),
            )
            .padding([7, 9])
            .width(Length::Fill)
            .style(theme::surface_card);
            content = content.push(sync_card);
        }

        let matching_ids = if search_open && !search_query.trim().is_empty() {
            cache.matching_ids
        } else {
            None
        };

        if search_open {
            let match_count = matching_ids
                .map(HashSet::len)
                .unwrap_or_else(|| sub_track.len());
            let can_replace = !search_query.trim().is_empty() && match_count > 0;
            let search_card = container(
                column![
                    row![
                        text_input("Search transcript…", search_query)
                            .size(11)
                            .padding([4, 7])
                            .width(Length::Fill)
                            .style(theme::studio_text_input)
                            .on_input(move |s| on_action(SubtitleAction::SearchQueryChanged(s))),
                        text(format!("{match_count}/{}", sub_track.len()))
                            .size(10)
                            .font(Font::MONOSPACE)
                            .color(theme::TEXT_MUTED),
                        button(icons::icon(icons::CLOSE, 11.5, theme::TEXT_MUTED))
                            .padding([4, 5])
                            .style(theme::ghost_button)
                            .on_press(on_action(SubtitleAction::ToggleSearchBar)),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                    row![
                        text_input("Replace with…", replace_query)
                            .size(11)
                            .padding([4, 7])
                            .width(Length::Fill)
                            .style(theme::studio_text_input)
                            .on_input(move |s| on_action(SubtitleAction::ReplaceQueryChanged(s)))
                            .on_submit_maybe(
                                can_replace.then(|| on_action(SubtitleAction::ReplaceAllMatches)),
                            ),
                        button(text("Replace All").size(10.5).font(theme::FONT_UI_SEMIBOLD))
                            .padding([4, 8])
                            .style(theme::secondary_button)
                            .on_press_maybe(
                                can_replace.then(|| on_action(SubtitleAction::ReplaceAllMatches)),
                            ),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                ]
                .spacing(5),
            )
            .padding([6, 8])
            .width(Length::Fill)
            .style(theme::surface_card);
            content = content.push(search_card);
        }

        // Active cue inspector
        if let Some(active_cue) = sub_track.active_cue() {
            let cid = active_cue.id;
            let is_last_cue = sub_track.cues().last().is_some_and(|last| last.id == cid);
            let cps = active_cue.cps();
            let cps_label = if cps.is_finite() {
                format!("{cps:.1} CPS")
            } else {
                ">99 CPS".to_string()
            };
            let cps_color = if !cps.is_finite() || cps > 20.0 {
                theme::ACCENT_AMBER
            } else {
                theme::ACCENT_TEAL
            };
            let is_editing = editing_cue.is_some_and(|(eid, _)| eid == cid);

            let cue_header = row![
                text(format!(
                    "{} – {}",
                    compact_ts(active_cue.start),
                    compact_ts(active_cue.end)
                ))
                .size(11)
                .font(theme::FONT_MONO_MEDIUM)
                .color(theme::TEXT_PRIMARY),
                container(text("")).width(Length::Fill),
                container(text(cps_label).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
                    .padding([2, 5])
                    .style(theme::micro_badge(cps_color)),
            ]
            .align_y(Alignment::Center);

            let editor_widget: Element<'a, Message> = if let Some((_, draft)) = editing_cue
                && is_editing
            {
                column![
                    text_input("Subtitle text (use \\n for newline)…", draft)
                        .size(12)
                        .padding([5, 8])
                        .style(theme::studio_text_input)
                        .on_input(move |s| on_action(SubtitleAction::EditCueDraftChanged(s)))
                        .on_submit(on_action(SubtitleAction::CommitCueEdit)),
                    row![
                        button(text("Save").size(11).font(theme::FONT_UI_SEMIBOLD))
                            .padding([4, 10])
                            .style(theme::primary_button)
                            .on_press(on_action(SubtitleAction::CommitCueEdit)),
                        button(text("Cancel").size(11).font(theme::FONT_UI_MEDIUM))
                            .padding([4, 10])
                            .style(theme::ghost_button)
                            .on_press(on_action(SubtitleAction::CancelCueEdit)),
                    ]
                    .spacing(6),
                ]
                .spacing(6)
                .into()
            } else {
                row![
                    text(&active_cue.text)
                        .size(12)
                        .color(theme::TEXT_PRIMARY)
                        .width(Length::Fill),
                    hint::tip_left(
                        button(icons::icon(icons::EDIT, 13.0, theme::TEXT_SECONDARY))
                            .padding([4, 6])
                            .style(theme::ghost_button)
                            .on_press(on_action(SubtitleAction::StartEditCue(cid))),
                        "Edit Cue Text",
                        "Edit this subtitle caption inline (Enter to save, Esc to cancel).",
                        None,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into()
            };

            let cue_ops = row![
                hint::tip_top(
                    button(text("Set In").size(10.5).font(theme::FONT_UI_MEDIUM))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press(on_action(SubtitleAction::SetCueStartToPlayhead(cid))),
                    "Set Cue Start to Playhead",
                    "Move this subtitle's start time to the current playhead.",
                    None,
                ),
                hint::tip_top(
                    button(text("Set Out").size(10.5).font(theme::FONT_UI_MEDIUM))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press(on_action(SubtitleAction::SetCueEndToPlayhead(cid))),
                    "Set Cue End to Playhead",
                    "Move this subtitle's end time to the current playhead.",
                    None,
                ),
                hint::tip_top(
                    button(text("Split").size(10.5).font(theme::FONT_UI_MEDIUM))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press(on_action(SubtitleAction::SplitCueAtPlayhead(cid))),
                    "Split Cue",
                    "Split this cue into two cues at the playhead (or midpoint).",
                    None,
                ),
                hint::tip_top(
                    button(text("Merge").size(10.5).font(theme::FONT_UI_MEDIUM))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press_maybe(
                            (!is_last_cue)
                                .then(|| on_action(SubtitleAction::MergeCueWithNext(cid))),
                        ),
                    "Merge with Next Cue",
                    "Combine this subtitle cue with the one immediately following it.",
                    None,
                ),
                container(text("")).width(Length::Fill),
                hint::tip_left(
                    button(
                        row![
                            icons::icon(icons::SCISSORS, 11.5, theme::ACCENT_RAZOR),
                            text("Cut Video")
                                .size(10)
                                .font(theme::FONT_UI_SEMIBOLD)
                                .color(theme::ACCENT_RAZOR),
                        ]
                        .spacing(3)
                        .align_y(Alignment::Center),
                    )
                    .padding([3, 6])
                    .style(theme::ghost_danger_button)
                    .on_press(on_action(SubtitleAction::CutCueFromVideo(cid))),
                    "Cut Cue From Video (Text Edit)",
                    "Carves this spoken line out of the lossless video cut list AND removes the subtitle cue (Ctrl+Z to undo).",
                    None,
                ),
                hint::tip_left(
                    button(icons::icon(icons::CLOSE, 12.5, theme::TEXT_MUTED))
                        .padding([4, 5])
                        .style(theme::ghost_danger_button)
                        .on_press(on_action(SubtitleAction::DeleteCue(cid))),
                    "Delete Cue",
                    "Remove this subtitle cue from the track without cutting the video.",
                    None,
                ),
            ]
            .spacing(2)
            .align_y(Alignment::Center);

            let nudge_row = row![
                text("Nudge 100ms").size(10).color(theme::TEXT_MUTED),
                container(text("")).width(Length::Fill),
                hint::tip_top(
                    button(text("In−").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press(on_action(SubtitleAction::NudgeCueStart {
                            id: cid,
                            delta_us: -100_000,
                        })),
                    "Cue Start −100 ms",
                    "Move this cue's start 0.1 seconds earlier.",
                    None,
                ),
                hint::tip_top(
                    button(text("In+").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press(on_action(SubtitleAction::NudgeCueStart {
                            id: cid,
                            delta_us: 100_000,
                        })),
                    "Cue Start +100 ms",
                    "Move this cue's start 0.1 seconds later.",
                    None,
                ),
                hint::tip_top(
                    button(text("Out−").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press(on_action(SubtitleAction::NudgeCueEnd {
                            id: cid,
                            delta_us: -100_000,
                        })),
                    "Cue End −100 ms",
                    "Move this cue's end 0.1 seconds earlier.",
                    None,
                ),
                hint::tip_top(
                    button(text("Out+").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press(on_action(SubtitleAction::NudgeCueEnd {
                            id: cid,
                            delta_us: 100_000,
                        })),
                    "Cue End +100 ms",
                    "Move this cue's end 0.1 seconds later.",
                    None,
                ),
            ]
            .spacing(4)
            .align_y(Alignment::Center);

            let mut inspector_col = column![cue_header, editor_widget,].spacing(6);

            if bilingual_mode || active_cue.translation.is_some() {
                let trans_widget: Element<'a, Message> = match editing_translation {
                    Some((eid, draft)) if eid == cid => row![
                        text_input("Secondary translation…", draft)
                            .size(11)
                            .padding([4, 7])
                            .width(Length::Fill)
                            .style(theme::studio_text_input)
                            .on_input(move |s| {
                                on_action(SubtitleAction::EditTranslationDraftChanged(s))
                            })
                            .on_submit(on_action(SubtitleAction::CommitTranslationEdit)),
                        button(text("OK").size(10).font(theme::FONT_UI_SEMIBOLD))
                            .padding([4, 7])
                            .style(theme::tonal_toggle(true))
                            .on_press(on_action(SubtitleAction::CommitTranslationEdit)),
                        button(text("×").size(10.5))
                            .padding([3, 5])
                            .style(theme::ghost_button)
                            .on_press(on_action(SubtitleAction::CancelTranslationEdit)),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .into(),
                    _ => {
                        let shown = active_cue
                            .translation
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("Add bilingual translation…");
                        let has_tr = active_cue
                            .translation
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty());
                        row![
                            text("TR")
                                .size(9.0)
                                .font(theme::FONT_MONO_SEMIBOLD)
                                .color(theme::ACCENT_ICE),
                            text(shown)
                                .size(11)
                                .color(if has_tr {
                                    theme::ACCENT_ICE
                                } else {
                                    theme::TEXT_MUTED
                                })
                                .width(Length::Fill),
                            button(icons::icon(icons::EDIT, 11.0, theme::TEXT_SECONDARY))
                                .padding([2, 5])
                                .style(theme::ghost_button)
                                .on_press(on_action(SubtitleAction::StartEditTranslation(cid))),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center)
                        .into()
                    }
                };
                inspector_col = inspector_col.push(trans_widget);
            }

            inspector_col = inspector_col
                .push(rule::horizontal(1).style(theme::hairline_rule))
                .push(cue_ops)
                .push(nudge_row);

            let active_issue_texts: Vec<String> = issues
                .iter()
                .filter(|i| i.cue_id == cid)
                .map(|i| format_issue_summary(&i.kind))
                .collect();
            if !active_issue_texts.is_empty() {
                inspector_col = inspector_col.push(
                    container(
                        text(active_issue_texts.join(" · "))
                            .size(10)
                            .color(theme::ACCENT_AMBER),
                    )
                    .padding([4, 7])
                    .width(Length::Fill)
                    .style(theme::callout_banner(theme::ACCENT_AMBER)),
                );
            }

            let inspector = container(inspector_col)
                .padding([8, 10])
                .width(Length::Fill)
                .style(theme::surface_card);

            content = content.push(inspector);
        }

        // Virtualized scrollable cue list (O(1) issue lookup, only visible window built for >50 cues)
        let active_id = sub_track.active_cue_id();
        let all_cues = sub_track.cues();
        let filtered_indices: Option<Vec<usize>> = matching_ids.map(|allowed| {
            all_cues
                .iter()
                .enumerate()
                .filter(|(_, c)| allowed.contains(&c.id))
                .map(|(i, _)| i)
                .collect()
        });
        let total_shown = filtered_indices.as_ref().map_or(all_cues.len(), Vec::len);
        let virtualize = total_shown > CUE_VIRTUAL_THRESHOLD;
        let row_h = if bilingual_mode || has_translations {
            CUE_ROW_HEIGHT_BILINGUAL
        } else {
            CUE_ROW_HEIGHT
        };
        let row_stride = row_h + CUE_ROW_GAP;
        let (win_start, win_end) = if virtualize {
            let vp_h = cache.viewport_height.max(360.0);
            let start = ((cache.scroll_offset_y.max(0.0) / row_stride).floor() as usize)
                .saturating_sub(6)
                .min(total_shown.saturating_sub(1));
            let count = ((vp_h / row_stride).ceil() as usize + 14).max(24);
            (start, (start + count).min(total_shown))
        } else {
            (0, total_shown)
        };

        let mut cue_list = column![].spacing(CUE_ROW_GAP);
        if total_shown == 0 {
            cue_list = cue_list.push(
                container(
                    text("No cues match your search query.")
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                )
                .padding([12, 8])
                .width(Length::Fill)
                .center_x(Length::Fill),
            );
        } else {
            if virtualize && win_start > 0 {
                let top_h = (win_start as f32 * row_stride - CUE_ROW_GAP).max(0.0);
                if top_h > 0.0 {
                    cue_list = cue_list.push(container(text("")).height(Length::Fixed(top_h)));
                }
            }

            for vis_pos in win_start..win_end {
                let idx = filtered_indices.as_ref().map_or(vis_pos, |v| v[vis_pos]);
                let cue = &all_cues[idx];
                let cid = cue.id;
                let cstart = cue.start;
                let is_active = Some(cid) == active_id;
                let has_issue = issue_ids.contains(&cid);
                let single_line = cue.text.replace('\n', " / ");
                let preview = if single_line.trim().is_empty() {
                    "(empty cue)".to_string()
                } else if single_line.chars().count() > 38 {
                    let mut s: String = single_line.chars().take(36).collect();
                    s.push('…');
                    s
                } else {
                    single_line
                };

                let mut top = row![
                    text(format!("#{}", idx + 1))
                        .size(10)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(if is_active {
                            theme::ACCENT_TEAL
                        } else {
                            theme::TEXT_MUTED
                        }),
                    text(format!(
                        "{} – {}",
                        compact_ts(cue.start),
                        compact_ts(cue.end)
                    ))
                    .size(10)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_MUTED),
                    container(text("")).width(Length::Fill),
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                if has_issue {
                    top = top.push(
                        container(text("CPS/Lint").size(8.5).font(theme::FONT_MONO_SEMIBOLD))
                            .padding([1, 4])
                            .style(theme::micro_badge(theme::ACCENT_AMBER)),
                    );
                }

                let mut cue_col = column![
                    top,
                    text(preview)
                        .size(11.5)
                        .font(if is_active {
                            theme::FONT_UI_MEDIUM
                        } else {
                            Font::DEFAULT
                        })
                        .color(if is_active {
                            theme::TEXT_PRIMARY
                        } else {
                            theme::TEXT_SECONDARY
                        }),
                ]
                .spacing(3);
                if let Some(ref tr) = cue.translation
                    && !tr.trim().is_empty()
                {
                    let tr_one = tr.replace('\n', " / ");
                    let tr_preview = if tr_one.chars().count() > 38 {
                        let mut s: String = tr_one.chars().take(36).collect();
                        s.push('…');
                        s
                    } else {
                        tr_one
                    };
                    cue_col = cue_col.push(text(tr_preview).size(10.5).color(theme::ACCENT_ICE));
                }
                let mut cue_btn = button(cue_col)
                    .padding([6, 8])
                    .width(Length::Fill)
                    .style(theme::list_item_button(is_active))
                    .on_press(on_action(SubtitleAction::JumpToCue(cid, cstart)));
                if virtualize {
                    cue_btn = cue_btn.height(Length::Fixed(row_h));
                }

                cue_list = cue_list.push(cue_btn);
            }

            if virtualize && win_end < total_shown {
                let bot_h = ((total_shown - win_end) as f32 * row_stride - CUE_ROW_GAP).max(0.0);
                if bot_h > 0.0 {
                    cue_list = cue_list.push(container(text("")).height(Length::Fixed(bot_h)));
                }
            }
        }

        content = content.push(
            scrollable(cue_list)
                .height(Length::Fill)
                .on_scroll(move |vp| {
                    on_action(SubtitleAction::ScrollCueList {
                        offset_y: vp.absolute_offset().y,
                        viewport_height: vp.bounds().height,
                    })
                })
                .style(theme::studio_scrollable),
        );
    } else {
        content = content.push(
            container(
                column![
                    icons::icon(icons::CAPTIONS, 20.0, theme::TEXT_MUTED),
                    text("No subtitle cues loaded")
                        .size(12)
                        .font(theme::FONT_UI_MEDIUM)
                        .color(theme::TEXT_SECONDARY),
                    text("Drop an .srt, .vtt, or .ass file, add a cue at the playhead, or run Offline Whisper above.")
                        .size(11)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(6),
            )
            .padding(12)
            .width(Length::Fill)
            .style(theme::surface_card),
        );
    }

    container(content)
        .padding([10, 12])
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn compact_ts(t: TimestampUs) -> String {
    let full = t.format_hms_ms();
    full.strip_prefix("00:").unwrap_or(&full).to_string()
}
