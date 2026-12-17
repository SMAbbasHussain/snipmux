use crate::icons;
use crate::theme;
use crate::widgets::hint;
use iced::widget::{
    button, checkbox, column, container, opaque, progress_bar, row, rule, scrollable, text,
    text_input,
};
use iced::{Alignment, Element, Font, Length, Padding};
use media_core::{
    AudioExportFormat, AudioProcessingOptions, CaptionStylePreset, ContainerMetadata, CutMode,
    EffectiveSegment, ExportPreset, ResolutionScale, Rotation, SubtitleFormat, TimestampUs,
    TranscodeOptions, VideoCodecChoice, WatermarkConfig, WatermarkCorner, format_bytes_human,
    format_segment_filename,
};
use media_engine::{ExportMode, ExportProgress, SubtitleExportMode};
use std::path::PathBuf;

pub const CONTAINERS: &[&str] = &["mp4", "mkv", "mov", "webm"];

#[derive(Debug, Clone)]
pub enum ExportModalAction {
    SetMode(ExportMode),
    SetPreset(ExportPreset),
    SetContainer(String),
    SetFilenameTemplate(String),
    SetSubtitleExport(SubtitleExportMode),
    SetCaptionStyle(CaptionStylePreset),
    SetRotation(Rotation),
    SetMetadataTitle(String),
    ToggleWriteChapters(bool),
    ToggleMixAudioTracks(bool),
    ToggleVoiceDenoise(bool),
    ToggleNormalizeLufs(bool),
    ToggleHwEncode(bool),
    SetTranscodeCodec(VideoCodecChoice),
    AdjustTranscodeCrf(i32),
    AdjustTranscodeBitrateMbps(i32),
    SetResolutionScale(ResolutionScale),
    ToggleHdrToSdr(bool),
    SetFadeDurationMs(u32),
    SetSpeedFactor(f64),
    ToggleReverse(bool),
    ToggleEmbedCoverFrame(bool),
    PickWatermarkImage,
    ClearWatermark,
    SetWatermarkCorner(WatermarkCorner),
    AdjustWatermarkScale(i16),
    AdjustWatermarkOpacity(f32),
    ToggleFfmpegCommandDrawer,
    CopyFfmpegCommand(String),
    StartExport,
    CancelExport,
    Close,
    OpenOutputFolder(PathBuf),
}

#[derive(Debug, Clone)]
pub enum ExportPhase {
    Ready,
    Running(ExportProgress),
    Cancelling,
    Done(Vec<PathBuf>),
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a, Message: Clone + 'a>(
    segments: &[EffectiveSegment],
    cut_mode: CutMode,
    smart_reencode_edges: usize,
    stream_count: usize,
    selected_audio_count: usize,
    has_video_stream: bool,
    mode: ExportMode,
    export_preset: ExportPreset,
    container_ext: &str,
    source_stem: &str,
    filename_template: &'a str,
    estimated_bytes: Option<u64>,
    has_subtitles: bool,
    subtitle_mode: SubtitleExportMode,
    caption_style: CaptionStylePreset,
    metadata: &'a ContainerMetadata,
    chapter_count: usize,
    write_chapters: bool,
    has_video_fx: bool,
    audio_options: &'a AudioProcessingOptions,
    transcode: &'a TranscodeOptions,
    use_hw_encode: bool,
    detected_hw_badge: Option<&'a str>,
    speed_factor: f64,
    reverse: bool,
    embed_cover_frame: bool,
    watermark: Option<&'a WatermarkConfig>,
    ffmpeg_cmd_open: bool,
    ffmpeg_cmd_preview: Option<&'a str>,
    phase: &'a ExportPhase,
    on_action: impl Fn(ExportModalAction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let total_us: i64 = segments.iter().map(|s| s.effective_duration().0).sum();
    let is_running = matches!(phase, ExportPhase::Running(_) | ExportPhase::Cancelling);
    let is_audio_only = export_preset.is_audio_only();
    let is_image_anim = export_preset.is_image_animation();
    let is_burn_in = has_subtitles
        && has_video_stream
        && !is_audio_only
        && subtitle_mode == SubtitleExportMode::BurnIn;
    let has_speed_or_rev = (speed_factor - 1.0).abs() > 0.01 || reverse;
    let has_color_or_fade =
        transcode.hdr_to_sdr || transcode.fade_in_ms > 0 || transcode.fade_out_ms > 0;
    let has_video_processing = has_video_stream
        && !is_audio_only
        && (has_video_fx || watermark.is_some() || has_speed_or_rev || has_color_or_fade);
    let has_audio_fx = selected_audio_count > 0
        && !is_image_anim
        && (audio_options.normalize_lufs
            || audio_options.voice_denoise
            || (audio_options.mix_audio_tracks && selected_audio_count >= 2)
            || audio_options
                .track_gains_db
                .values()
                .any(|g| g.abs() >= 0.05));
    let forces_video_reencode =
        export_preset != ExportPreset::LosslessCopy || has_video_processing || is_burn_in;
    let has_keyframe_warning = !forces_video_reencode
        && !is_audio_only
        && has_video_stream
        && cut_mode != CutMode::SmartCut
        && segments.iter().any(|s| s.requires_keyframe_warning);

    let (title_label, badge_text, badge_color) = if export_preset != ExportPreset::LosslessCopy {
        let badge = if is_audio_only {
            "AUDIO EXPORT"
        } else if export_preset == ExportPreset::CustomTranscode {
            "CUSTOM TRANSCODE"
        } else {
            "QUICK-SHARE PRESET"
        };
        (
            format!("Export — {}", export_preset.short_label()),
            badge.to_string(),
            theme::ACCENT_ICE,
        )
    } else if has_video_processing {
        let badge = if has_audio_fx || has_speed_or_rev || has_color_or_fade {
            "VIDEO + AUDIO RE-ENCODE"
        } else {
            "VIDEO FX · AUDIO COPY"
        };
        (
            "Export with Visual FX / Processing".to_string(),
            badge.to_string(),
            theme::ACCENT_AMBER,
        )
    } else if is_burn_in {
        let badge = if has_audio_fx {
            "VIDEO + AUDIO RE-ENCODE"
        } else {
            "VIDEO RE-ENCODE · AUDIO COPY"
        };
        (
            "Export with Burned-In Subtitles".to_string(),
            badge.to_string(),
            theme::ACCENT_ICE,
        )
    } else if has_audio_fx {
        (
            "Export with Audio Processing".to_string(),
            "VIDEO COPY · AUDIO RE-ENCODE".to_string(),
            theme::ACCENT_ICE,
        )
    } else {
        match cut_mode {
            CutMode::SmartCut if smart_reencode_edges > 0 => (
                "Smart Cut Export".to_string(),
                format!("{smart_reencode_edges} PARTIAL GOP"),
                theme::ACCENT_ICE,
            ),
            CutMode::SmartCut => (
                "Smart Cut Export".to_string(),
                "100% STREAM COPY".to_string(),
                theme::ACCENT_TEAL,
            ),
            CutMode::KeyframeSnap(_) => (
                "Lossless Stream Copy Export".to_string(),
                "ZERO RE-ENCODE".to_string(),
                theme::ACCENT_TEAL,
            ),
        }
    };

    let close_x = button(icons::icon(
        icons::CLOSE,
        14.0,
        if is_running {
            theme::TEXT_DISABLED
        } else {
            theme::TEXT_MUTED
        },
    ))
    .padding([5, 6])
    .style(theme::ghost_button)
    .on_press_maybe((!is_running).then(|| on_action(ExportModalAction::Close)));

    let title_row = row![
        text(title_label)
            .size(16.5)
            .font(theme::FONT_UI_SEMIBOLD)
            .color(theme::TEXT_PRIMARY),
        container(text(badge_text).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
            .padding([3, 7])
            .style(theme::micro_badge(badge_color)),
        container(text("")).width(Length::Fill),
        close_x,
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let size_suffix = estimated_bytes
        .map(|b| format!(" · ~{} est.", format_bytes_human(b)))
        .unwrap_or_default();
    let summary = text(format!(
        "{} segment(s) · {} total · {} stream(s) mapped{size_suffix}",
        segments.len(),
        TimestampUs(total_us).format_hms_ms(),
        stream_count
    ))
    .size(11.5)
    .font(Font::MONOSPACE)
    .color(theme::TEXT_MUTED);

    let mut body = column![
        column![title_row, summary].spacing(4),
        rule::horizontal(1).style(theme::hairline_rule),
    ]
    .spacing(14);

    if has_keyframe_warning {
        body = body.push(
            container(
                text("One or more segments start between keyframes (Exact mode). Stream copy may freeze briefly until the next IDR frame — use Prev KF or Smart Cut for clean playback.")
                    .size(11.5)
                    .color(theme::ACCENT_AMBER),
            )
            .padding([8, 10])
            .width(Length::Fill)
            .style(theme::callout_banner(theme::ACCENT_AMBER)),
        );
    }

    // Aligned 2-column settings grid
    let setting_row = |label: &'static str, control: Element<'a, Message>| {
        row![
            text(label)
                .size(12)
                .font(theme::FONT_UI_MEDIUM)
                .color(theme::TEXT_SECONDARY)
                .width(Length::Fixed(108.0)),
            control,
        ]
        .spacing(12)
        .align_y(Alignment::Center)
    };

    let mode_control =
        container(
            row![
                hint::tip_top(
                    button(text("Merge into 1 file").size(11.5).font(
                        if mode == ExportMode::Merge {
                            theme::FONT_UI_SEMIBOLD
                        } else {
                            theme::FONT_UI_MEDIUM
                        }
                    ),)
                    .padding([5, 12])
                    .style(theme::segmented_item(mode == ExportMode::Merge))
                    .on_press_maybe(
                        (!is_running)
                            .then(|| on_action(ExportModalAction::SetMode(ExportMode::Merge))),
                    ),
                    "Merge Kept Clips",
                    "Concatenate all kept clips sequentially into a single output media file.",
                    None,
                ),
                hint::tip_top(
                    button(text("Separate clips").size(11.5).font(
                        if mode == ExportMode::Separate {
                            theme::FONT_UI_SEMIBOLD
                        } else {
                            theme::FONT_UI_MEDIUM
                        }
                    ),)
                    .padding([5, 12])
                    .style(theme::segmented_item(mode == ExportMode::Separate))
                    .on_press_maybe(
                        (!is_running)
                            .then(|| on_action(ExportModalAction::SetMode(ExportMode::Separate))),
                    ),
                    "Export Separate Files",
                    "Save each kept clip as its own numbered file in the chosen folder.",
                    None,
                ),
            ]
            .spacing(2),
        )
        .padding(2)
        .style(theme::segmented_track);

    let mut container_btns = row![].spacing(2);
    for &ext in CONTAINERS {
        let active = container_ext == ext;
        let compatible = if export_preset == ExportPreset::CustomTranscode {
            match transcode.codec {
                VideoCodecChoice::ProRes422 => matches!(ext, "mov" | "mkv"),
                VideoCodecChoice::H264 | VideoCodecChoice::Hevc => {
                    matches!(ext, "mp4" | "mkv" | "mov")
                }
                VideoCodecChoice::Av1 => matches!(ext, "mp4" | "mkv" | "webm"),
            }
        } else {
            true
        };
        let ext_owned = ext.to_string();
        let desc = match ext {
            "mp4" => {
                "Universal container for H.264/H.265 + AAC (widest player & web compatibility)."
            }
            "mkv" => "Flexible Matroska container supporting almost any codec and subtitle track.",
            "mov" => "Apple QuickTime container suited for macOS/ProRes/editing workflows.",
            _ => "Open web container for VP8/VP9/AV1 video and Opus/Vorbis audio.",
        };
        container_btns = container_btns.push(hint::tip_top(
            button(text(format!(".{ext}")).size(11.5).font(if active {
                theme::FONT_MONO_SEMIBOLD
            } else {
                Font::MONOSPACE
            }))
            .padding([5, 12])
            .style(theme::segmented_item(active))
            .on_press_maybe(
                (!is_running && compatible)
                    .then(|| on_action(ExportModalAction::SetContainer(ext_owned))),
            ),
            "Output Container",
            desc,
            None,
        ));
    }
    let container_control = container(container_btns)
        .padding(2)
        .style(theme::segmented_track);

    body = body.push(setting_row("Output mode", mode_control.into()));

    if mode == ExportMode::Separate {
        let preview_ext = export_preset.fixed_extension().unwrap_or(container_ext);
        let (first_label, first_start, first_end) = segments
            .first()
            .map(|s| (s.label.as_str(), s.effective_start, s.effective_end))
            .unwrap_or(("Intro", TimestampUs::ZERO, TimestampUs::from_millis(5_000)));
        let preview_name = format_segment_filename(
            filename_template,
            source_stem,
            1,
            first_label,
            first_start,
            first_end,
            preview_ext,
        );
        let tpl_col =
            column![
            text_input("{name}_seg{num}_{label}", filename_template)
                .size(11.5)
                .padding([5, 8])
                .width(Length::Fill)
                .style(theme::studio_text_input)
                .on_input_maybe((!is_running).then_some(move |s| {
                    on_action(ExportModalAction::SetFilenameTemplate(s))
                })),
            text(format!(
                "Tokens: {{name}} {{num}} {{label}} {{start}} {{end}}  ·  Preview: {preview_name}"
            ))
            .size(10)
            .font(Font::MONOSPACE)
            .color(theme::TEXT_MUTED),
        ]
            .spacing(4)
            .width(Length::Fill);
        body = body.push(setting_row("Filename", tpl_col.into()));
    }

    if has_video_stream {
        let mut preset_btns = row![].spacing(2);
        for &p in ExportPreset::ALL {
            let active = export_preset == p;
            preset_btns = preset_btns.push(hint::tip_top(
                button(text(p.short_label()).size(10.5).font(if active {
                    theme::FONT_UI_SEMIBOLD
                } else {
                    theme::FONT_UI_MEDIUM
                }))
                .padding([4, 7])
                .style(theme::segmented_item(active))
                .on_press_maybe((!is_running).then(|| on_action(ExportModalAction::SetPreset(p)))),
                p.short_label(),
                p.description(),
                None,
            ));
        }
        let preset_control = container(preset_btns)
            .padding(2)
            .style(theme::segmented_track);
        body = body.push(setting_row("Preset", preset_control.into()));
    }

    if selected_audio_count > 0 {
        let mut audio_fmt_btns = row![].spacing(2);
        for &fmt in AudioExportFormat::ALL {
            let preset = ExportPreset::AudioOnly(fmt);
            let active = export_preset == preset;
            audio_fmt_btns = audio_fmt_btns.push(hint::tip_top(
                button(
                    text(format!(".{}", fmt.extension()))
                        .size(10.5)
                        .font(if active {
                            theme::FONT_MONO_SEMIBOLD
                        } else {
                            Font::MONOSPACE
                        }),
                )
                .padding([4, 9])
                .style(theme::segmented_item(active))
                .on_press_maybe((!is_running).then(|| {
                    on_action(ExportModalAction::SetPreset(if active {
                        ExportPreset::LosslessCopy
                    } else {
                        preset
                    }))
                })),
                fmt.label(),
                fmt.description(),
                None,
            ));
        }
        let audio_only_ctrl = container(audio_fmt_btns)
            .padding(2)
            .style(theme::segmented_track);
        body = body.push(setting_row("Audio only", audio_only_ctrl.into()));
    }

    if selected_audio_count > 0 && !export_preset.is_image_animation() {
        let mut audio_fx_col =
            column![
                checkbox(audio_options.normalize_lufs)
                    .label("Normalize loudness (−14 LUFS broadcast / YouTube)")
                    .on_toggle_maybe((!is_running).then_some(move |v| {
                        on_action(ExportModalAction::ToggleNormalizeLufs(v))
                    }),)
                    .size(14)
                    .text_size(11.5)
                    .style(theme::studio_checkbox),
                checkbox(audio_options.voice_denoise)
                    .label("Voice denoise (80 Hz high-pass + FFT noise reduction)")
                    .on_toggle_maybe((!is_running).then_some(move |v| {
                        on_action(ExportModalAction::ToggleVoiceDenoise(v))
                    }),)
                    .size(14)
                    .text_size(11.5)
                    .style(theme::studio_checkbox),
            ]
            .spacing(5);
        if selected_audio_count >= 2 {
            audio_fx_col =
                audio_fx_col.push(
                    checkbox(audio_options.mix_audio_tracks)
                        .label(format!(
                            "Mix {selected_audio_count} audio tracks into 1 stereo track (amix)"
                        ))
                        .on_toggle_maybe((!is_running).then_some(move |v| {
                            on_action(ExportModalAction::ToggleMixAudioTracks(v))
                        }))
                        .size(14)
                        .text_size(11.5)
                        .style(theme::studio_checkbox),
                );
        }
        body = body.push(setting_row("Audio FX", audio_fx_col.into()));
    }

    if has_video_stream && !export_preset.is_image_animation() && !export_preset.is_audio_only() {
        let gpu_badge = detected_hw_badge.unwrap_or("Probing…");
        let hw_row = row![
            checkbox(use_hw_encode)
                .label("GPU hardware encoder (with automatic CPU fallback)")
                .on_toggle_maybe(
                    (!is_running)
                        .then_some(move |v| on_action(ExportModalAction::ToggleHwEncode(v))),
                )
                .size(14)
                .text_size(11.5)
                .style(theme::studio_checkbox),
            container(text(gpu_badge).size(9.5).font(theme::FONT_MONO_SEMIBOLD))
                .padding([2, 6])
                .style(theme::micro_badge(if gpu_badge == "CPU" {
                    theme::TEXT_MUTED
                } else {
                    theme::ACCENT_TEAL
                })),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        body = body.push(setting_row("GPU encode", hw_row.into()));
    }

    if export_preset == ExportPreset::CustomTranscode && has_video_stream {
        let mut codec_btns = row![].spacing(2);
        for &codec in VideoCodecChoice::ALL {
            let active = transcode.codec == codec;
            codec_btns = codec_btns.push(
                button(text(codec.label()).size(10.5).font(if active {
                    theme::FONT_MONO_SEMIBOLD
                } else {
                    Font::MONOSPACE
                }))
                .padding([4, 8])
                .style(theme::segmented_item(active))
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::SetTranscodeCodec(codec))),
                ),
            );
        }
        let mut scale_btns = row![].spacing(2);
        for &res in ResolutionScale::ALL {
            let active = transcode.resolution == res;
            scale_btns = scale_btns.push(
                button(text(res.label()).size(10.5).font(if active {
                    theme::FONT_MONO_SEMIBOLD
                } else {
                    Font::MONOSPACE
                }))
                .padding([4, 7])
                .style(theme::segmented_item(active))
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::SetResolutionScale(res))),
                ),
            );
        }
        let crf_row =
            if transcode.codec == VideoCodecChoice::ProRes422 {
                row![
                    text("ProRes 422 (yuv422p10le intermediate)")
                        .size(11)
                        .font(Font::MONOSPACE)
                        .color(theme::TEXT_MUTED),
                ]
            } else {
                let mbps_label = if transcode.target_bitrate_mbps == 0 {
                    "Auto".to_string()
                } else {
                    format!("{} Mbps", transcode.target_bitrate_mbps)
                };
                row![
                    text("CRF").size(10.5).color(theme::TEXT_MUTED),
                    button(text("−").size(11).font(Font::MONOSPACE))
                        .padding([2, 7])
                        .style(theme::secondary_button)
                        .on_press_maybe(
                            (!is_running)
                                .then(|| on_action(ExportModalAction::AdjustTranscodeCrf(-2))),
                        ),
                    text(format!("{}", transcode.crf))
                        .size(11)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(theme::ACCENT_TEAL),
                    button(text("+").size(11).font(Font::MONOSPACE))
                        .padding([2, 7])
                        .style(theme::secondary_button)
                        .on_press_maybe(
                            (!is_running)
                                .then(|| on_action(ExportModalAction::AdjustTranscodeCrf(2))),
                        ),
                    container(text("")).width(Length::Fixed(10.0)),
                    text("Bitrate").size(10.5).color(theme::TEXT_MUTED),
                    button(text("−").size(11).font(Font::MONOSPACE))
                        .padding([2, 7])
                        .style(theme::secondary_button)
                        .on_press_maybe((!is_running).then(|| {
                            on_action(ExportModalAction::AdjustTranscodeBitrateMbps(-2))
                        })),
                    text(mbps_label)
                        .size(10.5)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(if transcode.target_bitrate_mbps > 0 {
                            theme::ACCENT_TEAL
                        } else {
                            theme::TEXT_SECONDARY
                        }),
                    button(text("+").size(11).font(Font::MONOSPACE))
                        .padding([2, 7])
                        .style(theme::secondary_button)
                        .on_press_maybe((!is_running).then(|| {
                            on_action(ExportModalAction::AdjustTranscodeBitrateMbps(2))
                        })),
                ]
                .spacing(5)
                .align_y(Alignment::Center)
            };

        let quality_col = column![
            row![
                container(codec_btns)
                    .padding(2)
                    .style(theme::segmented_track),
            ],
            crf_row,
            container(scale_btns)
                .padding(2)
                .style(theme::segmented_track),
        ]
        .spacing(6);
        body = body.push(setting_row("Custom enc", quality_col.into()));
    }

    if has_video_stream && !export_preset.is_audio_only() {
        let mut fade_btns = row![].spacing(2);
        for &(ms, lbl) in &[
            (0u32, "Off"),
            (300u32, "0.3s"),
            (500u32, "0.5s"),
            (1000u32, "1.0s"),
        ] {
            let active = transcode.fade_in_ms == ms && transcode.fade_out_ms == ms;
            fade_btns = fade_btns.push(hint::tip_top(
                button(text(lbl).size(10.5).font(if active {
                    theme::FONT_MONO_SEMIBOLD
                } else {
                    Font::MONOSPACE
                }))
                .padding([3, 7])
                .style(theme::segmented_item(active))
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::SetFadeDurationMs(ms))),
                ),
                "Video & Audio Fade In/Out",
                "Apply smooth fade-in at clip start and fade-out at clip end (Off keeps zero-reencode stream copy).",
                None,
            ));
        }
        let color_fade_row = row![
            checkbox(transcode.hdr_to_sdr)
                .label("HDR → SDR")
                .on_toggle_maybe(
                    (!is_running)
                        .then_some(move |v| on_action(ExportModalAction::ToggleHdrToSdr(v))),
                )
                .size(14)
                .text_size(11.5)
                .style(theme::studio_checkbox),
            container(text("")).width(Length::Fixed(8.0)),
            text("Fades").size(10.5).color(theme::TEXT_MUTED),
            container(fade_btns)
                .padding(2)
                .style(theme::segmented_track),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        body = body.push(setting_row("Color / Fade", color_fade_row.into()));
    }

    if !export_preset.is_audio_only() {
        let mut speed_btns = row![].spacing(2);
        for &(rate, lbl) in &[
            (0.5_f64, "0.5×"),
            (1.0_f64, "1×"),
            (2.0_f64, "2×"),
            (4.0_f64, "4×"),
            (8.0_f64, "8×"),
        ] {
            let active = (speed_factor - rate).abs() < 0.05;
            speed_btns = speed_btns.push(hint::tip_top(
                button(text(lbl).size(10.5).font(if active {
                    theme::FONT_MONO_SEMIBOLD
                } else {
                    Font::MONOSPACE
                }))
                .padding([4, 8])
                .style(theme::segmented_item(active))
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::SetSpeedFactor(rate))),
                ),
                "Export Speed / Timelapse",
                "Keep 1× for zero-reencode stream copy, or choose 0.5× slow-mo / 2×–8× timelapse.",
                None,
            ));
        }
        let speed_ctrl = row![
            container(speed_btns)
                .padding(2)
                .style(theme::segmented_track),
            checkbox(reverse)
                .label("Reverse")
                .on_toggle_maybe(
                    (!is_running)
                        .then_some(move |v| on_action(ExportModalAction::ToggleReverse(v))),
                )
                .size(14)
                .text_size(11.5)
                .style(theme::studio_checkbox),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        body = body.push(setting_row("Speed / Rev", speed_ctrl.into()));
    }

    if has_video_stream
        && !export_preset.is_image_animation()
        && !export_preset.is_audio_only()
        && matches!(
            export_preset.fixed_extension().unwrap_or(container_ext),
            "mp4" | "mov" | "m4v" | "mkv"
        )
    {
        let cover_toggle = checkbox(embed_cover_frame)
            .label("Embed current playhead frame as cover thumbnail (lossless)")
            .on_toggle_maybe(
                (!is_running)
                    .then_some(move |v| on_action(ExportModalAction::ToggleEmbedCoverFrame(v))),
            )
            .size(14)
            .text_size(11.5)
            .style(theme::studio_checkbox);
        body = body.push(setting_row("Cover art", cover_toggle.into()));
    }

    if has_video_stream && !export_preset.is_audio_only() {
        let wm_ctrl: Element<'a, Message> = if let Some(wm) = watermark {
            let mut corner_btns = row![].spacing(2);
            for &c in WatermarkCorner::ALL {
                let active = wm.corner == c;
                corner_btns = corner_btns.push(
                    button(
                        text(c.short_label())
                            .size(9.5)
                            .font(theme::FONT_MONO_SEMIBOLD),
                    )
                    .padding([2, 5])
                    .style(theme::segmented_item(active))
                    .on_press_maybe(
                        (!is_running).then(|| on_action(ExportModalAction::SetWatermarkCorner(c))),
                    ),
                );
            }
            column![
                row![
                    text(wm.display_name())
                        .size(11)
                        .font(Font::MONOSPACE)
                        .color(theme::ACCENT_TEAL)
                        .width(Length::Fill),
                    button(text("Change").size(10).font(theme::FONT_UI_MEDIUM))
                        .padding([2, 7])
                        .style(theme::secondary_button)
                        .on_press_maybe(
                            (!is_running).then(|| on_action(ExportModalAction::PickWatermarkImage)),
                        ),
                    button(text("Clear").size(10).font(theme::FONT_UI_MEDIUM))
                        .padding([2, 7])
                        .style(theme::ghost_danger_button)
                        .on_press_maybe(
                            (!is_running).then(|| on_action(ExportModalAction::ClearWatermark)),
                        ),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
                row![
                    container(corner_btns)
                        .padding(1)
                        .style(theme::segmented_track),
                    button(text("−").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press_maybe(
                            (!is_running)
                                .then(|| on_action(ExportModalAction::AdjustWatermarkScale(-2))),
                        ),
                    text(format!("{}%", wm.scale_pct))
                        .size(10)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(theme::TEXT_SECONDARY),
                    button(text("+").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press_maybe(
                            (!is_running)
                                .then(|| on_action(ExportModalAction::AdjustWatermarkScale(2))),
                        ),
                    button(text("−").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press_maybe((!is_running).then(|| {
                            on_action(ExportModalAction::AdjustWatermarkOpacity(-0.1))
                        }),),
                    text(format!("{:.0}% α", wm.opacity * 100.0))
                        .size(10)
                        .font(theme::FONT_MONO_SEMIBOLD)
                        .color(theme::TEXT_SECONDARY),
                    button(text("+").size(10).font(Font::MONOSPACE))
                        .padding([2, 5])
                        .style(theme::secondary_button)
                        .on_press_maybe((!is_running).then(|| {
                            on_action(ExportModalAction::AdjustWatermarkOpacity(0.1))
                        }),),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            ]
            .spacing(5)
            .into()
        } else {
            row![
                button(
                    text("Add PNG / Logo Watermark…")
                        .size(11)
                        .font(theme::FONT_UI_MEDIUM),
                )
                .padding([4, 10])
                .style(theme::secondary_button)
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::PickWatermarkImage)),
                ),
            ]
            .into()
        };
        body = body.push(setting_row("Watermark", wm_ctrl));
    }

    if export_preset == ExportPreset::LosslessCopy || export_preset == ExportPreset::CustomTranscode
    {
        body = body.push(setting_row("Container", container_control.into()));
    } else if let Some(ext) = export_preset.fixed_extension() {
        body = body.push(setting_row(
            "Container",
            text(format!(
                ".{ext} (managed by {} preset)",
                export_preset.short_label()
            ))
            .size(11.5)
            .font(Font::MONOSPACE)
            .color(theme::TEXT_MUTED)
            .into(),
        ));
    }

    if has_video_stream && !export_preset.is_image_animation() && !export_preset.is_audio_only() {
        let mut rot_btns = row![].spacing(2);
        for &rot in Rotation::ALL {
            let active = metadata.rotation == rot;
            rot_btns = rot_btns.push(hint::tip_top(
                button(text(rot.label()).size(11).font(if active {
                    theme::FONT_MONO_SEMIBOLD
                } else {
                    Font::MONOSPACE
                }))
                .padding([4, 10])
                .style(theme::segmented_item(active))
                .on_press_maybe(
                    (!is_running).then(|| on_action(ExportModalAction::SetRotation(rot))),
                ),
                "Lossless Display Rotation",
                "Rotate video orientation in container header metadata with zero video re-encoding.",
                None,
            ));
        }
        let rot_control = container(rot_btns).padding(2).style(theme::segmented_track);
        body = body.push(setting_row("Rotation", rot_control.into()));
    }

    if !export_preset.is_image_animation() && !export_preset.is_audio_only() {
        let title_input = text_input("Optional container title tag…", &metadata.title)
            .size(11.5)
            .padding([5, 8])
            .width(Length::Fill)
            .style(theme::studio_text_input)
            .on_input_maybe(
                (!is_running).then_some(move |s| on_action(ExportModalAction::SetMetadataTitle(s))),
            );
        body = body.push(setting_row("Title tag", title_input.into()));
    }

    if chapter_count > 0
        && mode == ExportMode::Merge
        && !export_preset.is_image_animation()
        && !export_preset.is_audio_only()
    {
        let chap_toggle = checkbox(write_chapters)
            .label(format!(
                "Embed {chapter_count} chapter marker(s) in container"
            ))
            .on_toggle_maybe(
                (!is_running)
                    .then_some(move |v| on_action(ExportModalAction::ToggleWriteChapters(v))),
            )
            .size(14)
            .text_size(11.5)
            .style(theme::studio_checkbox);
        body = body.push(setting_row("Chapters", chap_toggle.into()));
    }

    if has_subtitles {
        let sub_options: &[(&str, SubtitleExportMode, bool, &str)] = &[
            (
                "Off",
                SubtitleExportMode::None,
                true,
                "Do not export or embed edited subtitles.",
            ),
            (
                ".srt",
                SubtitleExportMode::Sidecar(SubtitleFormat::Srt),
                !is_image_anim,
                "Write a time-remapped .srt file next to the exported video.",
            ),
            (
                ".vtt",
                SubtitleExportMode::Sidecar(SubtitleFormat::Vtt),
                !is_image_anim,
                "Write a time-remapped WebVTT (.vtt) file next to the video.",
            ),
            (
                "Soft-Mux",
                SubtitleExportMode::SoftMux,
                !is_image_anim && !is_audio_only,
                "Embed toggleable subtitle track inside the video container (lossless).",
            ),
            (
                "Burn-In",
                SubtitleExportMode::BurnIn,
                has_video_stream && !is_audio_only,
                "Render captions permanently into video pixels (re-encodes video, copies audio).",
            ),
        ];
        let mut sub_btns = row![].spacing(2);
        for &(label, opt, enabled, desc) in sub_options {
            let active = subtitle_mode == opt && enabled;
            sub_btns = sub_btns.push(hint::tip_top(
                button(text(label).size(11).font(if active {
                    theme::FONT_MONO_SEMIBOLD
                } else {
                    Font::MONOSPACE
                }))
                .padding([5, 9])
                .style(theme::segmented_item(active))
                .on_press_maybe(
                    (!is_running && enabled)
                        .then(|| on_action(ExportModalAction::SetSubtitleExport(opt))),
                ),
                "Subtitle Export Mode",
                desc,
                None,
            ));
        }
        let sub_control = container(sub_btns).padding(2).style(theme::segmented_track);
        body = body.push(setting_row("Subtitles", sub_control.into()));

        if is_burn_in {
            let mut style_btns = row![].spacing(2);
            for &st in CaptionStylePreset::ALL {
                let active = caption_style == st;
                style_btns = style_btns.push(hint::tip_top(
                    button(text(st.label()).size(10.5).font(if active {
                        theme::FONT_UI_SEMIBOLD
                    } else {
                        theme::FONT_UI_MEDIUM
                    }))
                    .padding([4, 8])
                    .style(theme::segmented_item(active))
                    .on_press_maybe(
                        (!is_running).then(|| on_action(ExportModalAction::SetCaptionStyle(st))),
                    ),
                    st.label(),
                    st.description(),
                    None,
                ));
            }
            let style_control = container(style_btns)
                .padding(2)
                .style(theme::segmented_track);
            body = body.push(setting_row("Caption style", style_control.into()));

            body = body.push(
                container(
                    text(caption_style.description())
                        .size(11)
                        .color(theme::ACCENT_ICE),
                )
                .padding([8, 10])
                .width(Length::Fill)
                .style(theme::callout_banner(theme::ACCENT_ICE)),
            );
        }
    }

    match phase {
        ExportPhase::Ready => {}
        ExportPhase::Running(prog) => {
            let frac = if prog.fraction.is_finite() {
                prog.fraction.clamp(0.0, 1.0)
            } else {
                0.0
            };
            body = body.push(
                column![
                    progress_bar(0.0..=1.0, frac)
                        .girth(7)
                        .style(theme::studio_progress_bar),
                    row![
                        text(&prog.status).size(11.5).color(theme::TEXT_SECONDARY),
                        container(text("")).width(Length::Fill),
                        text(format!("{:.0}%", frac * 100.0))
                            .size(11.5)
                            .font(theme::FONT_MONO_SEMIBOLD)
                            .color(theme::ACCENT_TEAL),
                    ]
                    .align_y(Alignment::Center),
                ]
                .spacing(6),
            );
        }
        ExportPhase::Cancelling => {
            body = body.push(
                container(
                    text("Cancelling export and cleaning up temporary files…")
                        .size(11.5)
                        .color(theme::ACCENT_AMBER),
                )
                .padding([8, 10])
                .width(Length::Fill)
                .style(theme::callout_banner(theme::ACCENT_AMBER)),
            );
        }
        ExportPhase::Done(paths) => {
            let first = paths.first().cloned();
            let label = match paths.as_slice() {
                [] => "Export completed.".to_string(),
                [single] => format!("Saved: {}", single.display()),
                [head, ..] => format!(
                    "Saved {} files to {}",
                    paths.len(),
                    head.parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                ),
            };
            let mut done_col = column![
                text(label)
                    .size(11.5)
                    .font(Font::MONOSPACE)
                    .color(theme::ACCENT_TEAL),
            ]
            .spacing(8);
            if let Some(p) = first
                && let Some(dir) = p.parent()
            {
                done_col = done_col.push(
                    button(
                        text("Open Output Folder")
                            .size(11.5)
                            .font(theme::FONT_UI_MEDIUM),
                    )
                    .padding([6, 12])
                    .style(theme::secondary_button)
                    .on_press(on_action(ExportModalAction::OpenOutputFolder(
                        dir.to_path_buf(),
                    ))),
                );
            }
            body = body.push(
                container(done_col)
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::callout_banner(theme::ACCENT_TEAL)),
            );
        }
        ExportPhase::Failed(err) => {
            body = body.push(
                container(
                    text(format!("Export failed: {err}"))
                        .size(11.5)
                        .color(theme::ACCENT_RAZOR),
                )
                .padding(10)
                .width(Length::Fill)
                .style(theme::callout_banner(theme::ACCENT_RAZOR)),
            );
        }
    }

    let cmd_toggle_row = row![
        button(
            text(if ffmpeg_cmd_open {
                "▾ Hide FFmpeg Command"
            } else {
                "▸ Inspect FFmpeg Command"
            })
            .size(10.5)
            .font(theme::FONT_MONO_SEMIBOLD)
            .color(theme::TEXT_SECONDARY),
        )
        .padding([4, 8])
        .style(theme::ghost_button)
        .on_press(on_action(ExportModalAction::ToggleFfmpegCommandDrawer)),
        container(text("")).width(Length::Fill),
    ]
    .align_y(Alignment::Center);

    let cmd_section: Element<'a, Message> =
        if ffmpeg_cmd_open && let Some(cmd_text) = ffmpeg_cmd_preview {
            let copy_str = cmd_text.to_string();
            column![
                row![
                    cmd_toggle_row,
                    button(
                        text("Copy Command")
                            .size(10.5)
                            .font(theme::FONT_UI_SEMIBOLD)
                    )
                    .padding([4, 10])
                    .style(theme::tonal_toggle(true))
                    .on_press(on_action(ExportModalAction::CopyFfmpegCommand(copy_str))),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                container(
                    scrollable(
                        text(cmd_text)
                            .size(10.5)
                            .font(Font::MONOSPACE)
                            .color(theme::TEXT_PRIMARY),
                    )
                    .height(Length::Shrink)
                    .style(theme::studio_scrollable),
                )
                .max_height(110)
                .padding([8, 10])
                .width(Length::Fill)
                .style(theme::surface_card),
            ]
            .spacing(6)
            .into()
        } else {
            cmd_toggle_row.into()
        };
    body = body.push(cmd_section);

    let footer = match phase {
        ExportPhase::Running(_) => row![
            container(text("")).width(Length::Fill),
            button(text("Cancel Export").size(12).font(theme::FONT_UI_MEDIUM))
                .padding([7, 16])
                .style(theme::danger_button)
                .on_press(on_action(ExportModalAction::CancelExport)),
        ]
        .align_y(Alignment::Center),
        ExportPhase::Cancelling => row![
            container(text("")).width(Length::Fill),
            button(text("Cancelling…").size(12).font(theme::FONT_UI_MEDIUM))
                .padding([7, 16])
                .style(theme::danger_button),
        ]
        .align_y(Alignment::Center),
        _ => {
            let can_start = !segments.is_empty()
                && stream_count > 0
                && (!is_audio_only || selected_audio_count > 0);
            row![
                container(text("")).width(Length::Fill),
                button(text("Close").size(12).font(theme::FONT_UI_MEDIUM))
                    .padding([7, 16])
                    .style(theme::ghost_button)
                    .on_press(on_action(ExportModalAction::Close)),
                button(
                    row![
                        icons::icon(
                            icons::EXPORT,
                            13.5,
                            if can_start {
                                theme::TEXT_ON_ACCENT
                            } else {
                                theme::TEXT_MUTED
                            },
                        ),
                        text("Choose Output & Export")
                            .size(12)
                            .font(theme::FONT_UI_SEMIBOLD),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([7, 18])
                .style(theme::primary_button)
                .on_press_maybe(can_start.then(|| on_action(ExportModalAction::StartExport))),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
        }
    };

    let scrollable_body = container(
        scrollable(container(body).padding(Padding {
            top: 0.0,
            right: 12.0,
            bottom: 0.0,
            left: 0.0,
        }))
        .height(Length::Shrink)
        .style(theme::studio_scrollable),
    )
    .max_height(380);

    let card = container(
        column![
            scrollable_body,
            rule::horizontal(1).style(theme::hairline_rule),
            footer,
        ]
        .spacing(16),
    )
    .padding(22)
    .width(620)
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
