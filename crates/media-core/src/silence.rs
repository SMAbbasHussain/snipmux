use crate::time::{TimeRange, TimestampUs};
use crate::waveform::PeakPyramid;
use serde::{Deserialize, Serialize};

/// Configuration for automatic silence detection over an audio waveform or PCM stream.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SilenceConfig {
    /// Amplitude threshold in dBFS (e.g. `-35.0` means peaks below `-35 dBFS` count as silence).
    pub threshold_db: f32,
    /// Minimum contiguous silent duration to qualify as a split-worthy silence gap.
    pub min_silence: TimestampUs,
    /// Keep padding added on both sides of non-silent speech/audio segments so cuts breathe naturally.
    pub padding: TimestampUs,
}

impl Default for SilenceConfig {
    fn default() -> Self {
        Self {
            threshold_db: -35.0,
            min_silence: TimestampUs::from_millis(600),
            padding: TimestampUs::from_millis(120),
        }
    }
}

impl SilenceConfig {
    pub fn threshold_linear(self) -> f32 {
        if !self.threshold_db.is_finite() {
            return 0.0;
        }
        10.0f32.powf(self.threshold_db.clamp(-96.0, 0.0) / 20.0)
    }
}

/// Detects contiguous silent intervals directly from a `PeakPyramid`'s Level-0 buckets (10 ms resolution)
/// in O(buckets) time — sub-millisecond even for multi-hour recordings, with zero extra FFmpeg calls.
pub fn detect_silences_from_pyramid(
    pyramid: &PeakPyramid,
    total_duration: TimestampUs,
    config: SilenceConfig,
) -> Vec<TimeRange> {
    let buckets = pyramid.level0_buckets();
    if buckets.is_empty() || total_duration.0 <= 0 {
        return Vec::new();
    }

    let threshold = config.threshold_linear();
    // Precompute exact integer peak threshold matching `bucket.peak_abs_f32() <= threshold`.
    let mut threshold_amp: u32 = ((threshold * i16::MAX as f32).clamp(0.0, i16::MAX as f32)) as u32;
    while threshold_amp <= i16::MAX as u32
        && ((threshold_amp + 1) as f32 / i16::MAX as f32) <= threshold
    {
        threshold_amp += 1;
    }
    while threshold_amp > 0 && (threshold_amp as f32 / i16::MAX as f32) > threshold {
        threshold_amp -= 1;
    }
    let bucket_us = pyramid.level0_bucket_us();
    let min_silence_us = config.min_silence.0.max(1);
    let mut silences = Vec::new();
    let mut run_start_idx: Option<usize> = None;

    for (idx, bucket) in buckets.iter().enumerate() {
        let peak_amp = (bucket.min as i32)
            .unsigned_abs()
            .max((bucket.max as i32).unsigned_abs());
        let is_silent = peak_amp <= threshold_amp;
        match (is_silent, run_start_idx) {
            (true, None) => run_start_idx = Some(idx),
            (false, Some(start_idx)) => {
                let start_us = (start_idx as f64 * bucket_us).round() as i64;
                let end_us = ((idx as f64 * bucket_us).round() as i64).min(total_duration.0);
                if end_us.saturating_sub(start_us) >= min_silence_us
                    && let Some(r) = TimeRange::new(TimestampUs(start_us), TimestampUs(end_us))
                {
                    silences.push(r);
                }
                run_start_idx = None;
            }
            _ => {}
        }
    }

    if let Some(start_idx) = run_start_idx {
        let start_us = (start_idx as f64 * bucket_us).round() as i64;
        let end_us = ((buckets.len() as f64 * bucket_us).round() as i64).min(total_duration.0);
        if end_us.saturating_sub(start_us) >= min_silence_us
            && let Some(r) = TimeRange::new(TimestampUs(start_us), TimestampUs(end_us))
        {
            silences.push(r);
        }
    }

    silences
}

/// Converts detected silence gaps into non-silent keep ranges with optional edge padding,
/// merging adjacent keep ranges whose padded edges overlap.
pub fn non_silent_ranges(
    silences: &[TimeRange],
    total_duration: TimestampUs,
    padding: TimestampUs,
) -> Vec<TimeRange> {
    if total_duration.0 <= 0 {
        return Vec::new();
    }
    if silences.is_empty() {
        return vec![TimeRange {
            start: TimestampUs::ZERO,
            end: total_duration,
        }];
    }

    let pad = padding.0.max(0);
    let mut sorted = silences.to_vec();
    sorted.sort_by_key(|r| r.start);

    // Invert silence gaps into padded audible spans and merge overlaps in a single pass.
    let mut merged: Vec<TimeRange> = Vec::with_capacity(sorted.len() + 1);
    let mut push_padded = |start: TimestampUs, end: TimestampUs| {
        let padded_start = TimestampUs(start.0.saturating_sub(pad).max(0));
        let padded_end = TimestampUs(end.0.saturating_add(pad).min(total_duration.0));
        if padded_end <= padded_start {
            return;
        }
        if let Some(last) = merged.last_mut()
            && padded_start <= last.end
        {
            last.end = last.end.max(padded_end);
        } else {
            merged.push(TimeRange {
                start: padded_start,
                end: padded_end,
            });
        }
    };

    let mut cursor = TimestampUs::ZERO;
    for s in sorted {
        let s_start = s.start.clamp(TimestampUs::ZERO, total_duration);
        let s_end = s.end.clamp(TimestampUs::ZERO, total_duration);
        if s_end <= s_start {
            continue;
        }
        if s_start > cursor {
            push_padded(cursor, s_start);
        }
        if s_end > cursor {
            cursor = s_end;
        }
    }
    if cursor < total_duration {
        push_padded(cursor, total_duration);
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::waveform::WAVEFORM_SAMPLE_RATE;

    #[test]
    fn test_silence_detection_and_padded_keep_ranges() {
        // 6 seconds at 8 kHz:
        // [0.0..1.5s] loud tone
        // [1.5..3.0s] silence (1.5s)
        // [3.0..4.5s] loud tone
        // [4.5..4.7s] brief 200ms pause (below 600ms threshold -> should NOT split!)
        // [4.7..6.0s] loud tone
        let sr = WAVEFORM_SAMPLE_RATE as usize;
        let mut pcm = vec![0.0f32; sr * 6];
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            let loud = t < 1.5 || (3.0..4.5).contains(&t) || t >= 4.7;
            if loud {
                *sample = 0.6 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
            }
        }
        let dur = TimestampUs::from_micros(6_000_000);
        let mut pyr = PeakPyramid::new(dur);
        pyr.push_pcm_chunk(&pcm);
        pyr.finish();

        let cfg = SilenceConfig {
            threshold_db: -35.0,
            min_silence: TimestampUs::from_millis(600),
            padding: TimestampUs::from_millis(100),
        };
        let silences = detect_silences_from_pyramid(&pyr, dur, cfg);
        assert_eq!(silences.len(), 1, "only the 1.5s silence should qualify");
        assert!((silences[0].start.as_secs_f64() - 1.5).abs() < 0.05);
        assert!((silences[0].end.as_secs_f64() - 3.0).abs() < 0.05);

        let keeps = non_silent_ranges(&silences, dur, cfg.padding);
        assert_eq!(keeps.len(), 2);
        assert_eq!(keeps[0].start, TimestampUs::ZERO);
        assert!((keeps[0].end.as_secs_f64() - 1.6).abs() < 0.05);
        assert!((keeps[1].start.as_secs_f64() - 2.9).abs() < 0.05);
        assert_eq!(keeps[1].end, dur);
    }

    #[test]
    fn test_all_silent_returns_empty_keep_ranges() {
        let dur = TimestampUs::from_micros(3_000_000);
        let mut pyr = PeakPyramid::new(dur);
        pyr.push_pcm_chunk(&vec![0.0f32; WAVEFORM_SAMPLE_RATE as usize * 3]);
        pyr.finish();

        let cfg = SilenceConfig::default();
        let silences = detect_silences_from_pyramid(&pyr, dur, cfg);
        assert_eq!(silences.len(), 1);
        let keeps = non_silent_ranges(&silences, dur, cfg.padding);
        assert!(keeps.is_empty());
    }
}
