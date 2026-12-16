use crate::icons;
use crate::theme;
use crate::widgets::hint;
use iced::widget::{button, checkbox, column, container, row, rule, scrollable, text, text_input};
use iced::{Alignment, Element, Font, Length};
use media_core::{
    ExternalTrack, ExternalTrackKind, PeakStats, StreamMetadataOverride, TrackInfo, TrackKind,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub enum StreamAction {
    ToggleExport(usize),
    SetPreviewAudio(usize),
    AdjustAudioGain(usize, f32),
    AdjustDelayMs(usize, i64),
    ResetDelayMs(usize),
    CycleLanguage(usize),
    ToggleDefaultFlag(usize),
    ToggleForcedFlag(usize),
    BeginRenameTrack(usize),
    RenameTrackInput(String),
    CommitRenameTrack,
    CancelRenameTrack,
    AddExternalTrack,
    RemoveExternalTrack(usize),
    AdjustExternalDelayMs(usize, i64),
    ResetExternalDelayMs(usize),
    CycleExternalLanguage(usize),
    ToggleExternalDefault(usize),
    ToggleExternalForced(usize),
    DemuxAllTracks,
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    tracks: &'a [TrackInfo],
    selected: &'a BTreeSet<usize>,
    active_audio_stream: Option<usize>,
    audio_gains: &'a BTreeMap<usize, f32>,
    stream_overrides: &'a BTreeMap<usize, StreamMetadataOverride>,
    external_tracks: &'a [ExternalTrack],
    renaming_stream: Option<(usize, &'a str)>,
    demux_busy: bool,
    loudness: Option<PeakStats>,
    on_action: impl Fn(StreamAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let total_mapped = selected.len() + external_tracks.len();
    let total_tracks = tracks.len() + external_tracks.len();
    let header = row![
        text("STREAMS")
            .size(10.5)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        container(text("")).width(Length::Fill),
        text(format!("{total_mapped} / {total_tracks} mapped"))
            .size(11)
            .font(theme::FONT_MONO_MEDIUM)
            .color(theme::ACCENT_TEAL),
    ]
    .align_y(Alignment::Center);

    let add_ext_btn = hint::tip_left(
        button(
            text("+ External Track")
                .size(10.5)
                .font(theme::FONT_UI_SEMIBOLD),
        )
        .padding([4, 9])
        .style(theme::tonal_toggle(true))
        .on_press(on_action(StreamAction::AddExternalTrack)),
        "Add External Audio / Subtitle Track",
        "Attach an external .wav/.mp3/.aac/.m4a/.flac/.srt/.vtt/.ass file to mux losslessly into the exported clip.",
        None,
    );

    let mut demux_btn_inner = button(
        text(if demux_busy {
            "Demuxing…"
        } else {
            "Demux All"
        })
        .size(10.5)
        .font(theme::FONT_UI_MEDIUM),
    )
    .padding([4, 9])
    .style(theme::secondary_button);
    if !demux_busy && !tracks.is_empty() {
        demux_btn_inner = demux_btn_inner.on_press(on_action(StreamAction::DemuxAllTracks));
    }
    let demux_btn = hint::tip_left(
        demux_btn_inner,
        "Demux All Tracks Losslessly",
        "Extract every video, audio, and subtitle stream into individual files in a chosen folder with zero re-encoding.",
        None,
    );

    let actions_row = row![
        add_ext_btn,
        container(text("")).width(Length::Fill),
        demux_btn,
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let mut body = column![
        header,
        rule::horizontal(1).style(theme::hairline_rule),
        actions_row,
    ]
    .spacing(8);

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

    if selected.is_empty() && external_tracks.is_empty() {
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
        let ovr = stream_overrides.get(&t.index);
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
        let effective_lang = ovr
            .map(|o| o.language.trim())
            .filter(|l| !l.is_empty())
            .or(t.language.as_deref());
        if let Some(lang) = effective_lang {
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

        let effective_title = ovr
            .map(|o| o.title.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| t.title.as_deref().map(str::trim).filter(|s| !s.is_empty()));
        if let Some(track_title) = effective_title {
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
        .spacing(7)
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

        if is_selected {
            let edit_title_btn = hint::tip_left(
                button(icons::icon(icons::EDIT, 11.5, theme::TEXT_SECONDARY))
                    .padding([3, 5])
                    .style(theme::ghost_button)
                    .on_press(on_action(StreamAction::BeginRenameTrack(idx))),
                "Edit Stream Title",
                "Set a custom lossless container title tag for this track (e.g. \"English Commentary\").",
                None,
            );
            inner_row = inner_row.push(edit_title_btn);
        }

        let mut card_col = column![inner_row].spacing(5);

        if let Some((edit_idx, draft)) = renaming_stream
            && edit_idx == idx
        {
            let edit_row = row![
                text_input("Track title…", draft)
                    .size(11)
                    .padding([4, 7])
                    .style(theme::studio_text_input)
                    .on_input(move |val| on_action(StreamAction::RenameTrackInput(val)))
                    .on_submit(on_action(StreamAction::CommitRenameTrack)),
                button(text("OK").size(10).font(theme::FONT_UI_SEMIBOLD))
                    .padding([4, 7])
                    .style(theme::tonal_toggle(true))
                    .on_press(on_action(StreamAction::CommitRenameTrack)),
                button(text("×").size(11))
                    .padding([3, 6])
                    .style(theme::ghost_button)
                    .on_press(on_action(StreamAction::CancelRenameTrack)),
            ]
            .spacing(4)
            .align_y(Alignment::Center);
            card_col = card_col.push(edit_row);
        }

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

        if is_selected
            && matches!(
                t.kind,
                TrackKind::Video | TrackKind::Audio | TrackKind::Subtitle
            )
        {
            let delay_ms = ovr.map(|o| o.delay_ms).unwrap_or(0);
            let delay_label = if delay_ms == 0 {
                "0ms".to_string()
            } else {
                format!("{delay_ms:+}ms")
            };
            let lang_label = ovr
                .map(|o| o.language.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_uppercase())
                .unwrap_or_else(|| "Lang".to_string());
            let has_lang_ovr = ovr.is_some_and(|o| !o.language.trim().is_empty());
            let is_def = ovr.and_then(|o| o.is_default) == Some(true);
            let is_frc = ovr.and_then(|o| o.is_forced) == Some(true);

            let flags_row = row![
                hint::tip_left(
                    button(text("−50").size(9.0).font(Font::MONOSPACE))
                        .padding([2, 4])
                        .style(theme::ghost_button)
                        .on_press(on_action(StreamAction::AdjustDelayMs(idx, -50))),
                    "Advance Stream (-50 ms)",
                    "Shift this track 50 ms earlier during lossless remux (-itsoffset) to fix A/V or subtitle sync drift.",
                    None,
                ),
                hint::tip_left(
                    button(
                        text(delay_label)
                            .size(9.5)
                            .font(theme::FONT_MONO_SEMIBOLD)
                            .color(if delay_ms != 0 {
                                theme::ACCENT_TEAL
                            } else {
                                theme::TEXT_MUTED
                            }),
                    )
                    .padding([2, 4])
                    .style(theme::ghost_button)
                    .on_press(on_action(StreamAction::ResetDelayMs(idx))),
                    "Stream Sync Delay (Click to Reset)",
                    "Per-stream -itsoffset applied losslessly during export. Click to reset back to 0 ms.",
                    None,
                ),
                hint::tip_left(
                    button(text("+50").size(9.0).font(Font::MONOSPACE))
                        .padding([2, 4])
                        .style(theme::ghost_button)
                        .on_press(on_action(StreamAction::AdjustDelayMs(idx, 50))),
                    "Delay Stream (+50 ms)",
                    "Shift this track 50 ms later during lossless remux (-itsoffset) to fix A/V or subtitle sync drift.",
                    None,
                ),
                container(text("")).width(Length::Fill),
                hint::tip_left(
                    button(text(lang_label).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
                        .padding([2, 5])
                        .style(theme::tonal_toggle(has_lang_ovr))
                        .on_press(on_action(StreamAction::CycleLanguage(idx))),
                    "Cycle Track Language Tag",
                    "Set the ISO 639-2 container language code (ENG, JPN, SPA, FRA, DEU, …) losslessly.",
                    None,
                ),
                hint::tip_left(
                    button(text("DEF").size(9.0).font(theme::FONT_MONO_SEMIBOLD))
                        .padding([2, 4])
                        .style(theme::tonal_toggle(is_def))
                        .on_press(on_action(StreamAction::ToggleDefaultFlag(idx))),
                    "Toggle Default Disposition",
                    "Mark this stream as the player's default track (+default) during lossless remux.",
                    None,
                ),
                hint::tip_left(
                    button(text("FRC").size(9.0).font(theme::FONT_MONO_SEMIBOLD))
                        .padding([2, 4])
                        .style(theme::tonal_toggle(is_frc))
                        .on_press(on_action(StreamAction::ToggleForcedFlag(idx))),
                    "Toggle Forced Disposition",
                    "Mark this stream as forced (+forced, e.g. foreign-dialogue subtitles) during lossless remux.",
                    None,
                ),
            ]
            .spacing(3)
            .align_y(Alignment::Center);
            card_col = card_col.push(flags_row);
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

    if !external_tracks.is_empty() {
        list = list.push(
            container(
                text(format!("EXTERNAL TRACKS ({})", external_tracks.len()))
                    .size(10)
                    .font(theme::FONT_MONO_SEMIBOLD)
                    .color(theme::ACCENT_TEAL),
            )
            .padding([6, 2]),
        );

        for (ext_idx, ext) in external_tracks.iter().enumerate() {
            let badge_color = match ext.kind {
                ExternalTrackKind::Audio => theme::ACCENT_ICE,
                ExternalTrackKind::Subtitle => theme::ACCENT_AMBER,
                ExternalTrackKind::Video => theme::ACCENT_TEAL,
            };
            let badge = container(
                text(ext.kind.badge())
                    .size(9.0)
                    .font(theme::FONT_MONO_SEMIBOLD),
            )
            .padding([2, 5])
            .style(theme::micro_badge(badge_color));

            let top_row = row![
                badge,
                text(ext.display_name())
                    .size(11)
                    .color(theme::TEXT_PRIMARY)
                    .width(Length::Fill),
                button(icons::icon(icons::CLOSE, 11.0, theme::TEXT_MUTED))
                    .padding([2, 5])
                    .style(theme::ghost_danger_button)
                    .on_press(on_action(StreamAction::RemoveExternalTrack(ext_idx))),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            let delay_label = if ext.delay_ms == 0 {
                "0ms".to_string()
            } else {
                format!("{:+}ms", ext.delay_ms)
            };
            let lang_label = if ext.language.trim().is_empty() {
                "Lang".to_string()
            } else {
                ext.language.trim().to_ascii_uppercase()
            };

            let controls_row = row![
                button(text("−50").size(9.0).font(Font::MONOSPACE))
                    .padding([2, 4])
                    .style(theme::ghost_button)
                    .on_press(on_action(StreamAction::AdjustExternalDelayMs(ext_idx, -50))),
                button(
                    text(delay_label)
                        .size(9.5)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(if ext.delay_ms != 0 {
                            theme::ACCENT_TEAL
                        } else {
                            theme::TEXT_MUTED
                        }),
                )
                .padding([2, 4])
                .style(theme::ghost_button)
                .on_press(on_action(StreamAction::ResetExternalDelayMs(ext_idx))),
                button(text("+50").size(9.0).font(Font::MONOSPACE))
                    .padding([2, 4])
                    .style(theme::ghost_button)
                    .on_press(on_action(StreamAction::AdjustExternalDelayMs(ext_idx, 50))),
                container(text("")).width(Length::Fill),
                button(text(lang_label).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
                    .padding([2, 5])
                    .style(theme::tonal_toggle(!ext.language.trim().is_empty()))
                    .on_press(on_action(StreamAction::CycleExternalLanguage(ext_idx))),
                button(text("DEF").size(9.0).font(theme::FONT_MONO_SEMIBOLD))
                    .padding([2, 4])
                    .style(theme::tonal_toggle(ext.is_default))
                    .on_press(on_action(StreamAction::ToggleExternalDefault(ext_idx))),
                button(text("FRC").size(9.0).font(theme::FONT_MONO_SEMIBOLD))
                    .padding([2, 4])
                    .style(theme::tonal_toggle(ext.is_forced))
                    .on_press(on_action(StreamAction::ToggleExternalForced(ext_idx))),
            ]
            .spacing(3)
            .align_y(Alignment::Center);

            list = list.push(
                container(column![top_row, controls_row].spacing(5))
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(theme::flat_row_card(false, true)),
            );
        }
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
