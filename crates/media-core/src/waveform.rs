use crate::time::{TimeRange, TimestampUs};

pub const WAVEFORM_SAMPLE_RATE: u32 = 8_000;
pub const LEVEL0_SAMPLES_PER_BUCKET: usize = 80; // 10ms at 8kHz
pub const LEVEL0_BUCKET_US: i64 = 10_000;
const LOD_FACTOR: usize = 4;
const NUM_LEVELS: usize = 6; // 10ms, 40ms, 160ms, 640ms, 2.56s, 10.24s
const MAX_PRERESERVE_L0_BUCKETS: usize = 2_160_000; // cap pre-alloc at ~6 hours (8.6 MB)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PeakBucket {
    pub min: i16,
    pub max: i16,
}

impl PeakBucket {
    pub const SILENT: Self = Self { min: 0, max: 0 };

    pub fn from_f32_bounds(min: f32, max: f32) -> Self {
        let to_i16 = |v: f32| -> i16 {
            if !v.is_finite() {
                return 0;
            }
            (v.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16
        };
        Self {
            min: to_i16(min),
            max: to_i16(max),
        }
    }

    pub fn min_f32(self) -> f32 {
        self.min as f32 / i16::MAX as f32
    }

    pub fn max_f32(self) -> f32 {
        self.max as f32 / i16::MAX as f32
    }

    pub fn peak_abs_f32(self) -> f32 {
        self.min_f32().abs().max(self.max_f32().abs())
    }

    pub fn merge(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

/// Streaming loudness and peak telemetry computed during waveform PCM ingestion
/// with zero extra FFmpeg passes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeakStats {
    /// Sample peak level in dBFS (`-96.0` for digital silence, `0.0` for full scale).
    pub peak_dbfs: f32,
    /// Estimated integrated loudness in LUFS (ITU-R BS.1770 mono RMS offset `-0.691`).
    pub integrated_lufs: f32,
    /// Number of samples hitting digital full scale (`|x| >= 0.999`).
    pub clipped_samples: u64,
    /// Total PCM samples analyzed so far.
    pub sample_count: u64,
}

impl PeakStats {
    pub const SILENT: Self = Self {
        peak_dbfs: -96.0,
        integrated_lufs: -96.0,
        clipped_samples: 0,
        sample_count: 0,
    };

    pub fn is_clipping(self) -> bool {
        self.clipped_samples > 0 || self.peak_dbfs >= -0.3
    }

    pub fn is_silent(self) -> bool {
        self.sample_count == 0 || self.peak_dbfs <= -95.5
    }
}

/// 6-level min/max mipmap audio peak pyramid supporting progressive background ingestion
/// and O(columns) viewport queries across arbitrary zoom levels (milliseconds to multi-hour).
#[derive(Debug, Clone)]
pub struct PeakPyramid {
    sample_rate: u32,
    expected_duration: TimestampUs,
    levels: [Vec<PeakBucket>; NUM_LEVELS],
    total_samples_ingested: u64,
    sum_sq: f64,
    max_abs: f32,
    clipped_samples: u64,
    partial_count: usize,
    partial_min: f32,
    partial_max: f32,
    finished: bool,
}

impl PeakPyramid {
    pub fn new(expected_duration: TimestampUs) -> Self {
        Self::with_sample_rate(WAVEFORM_SAMPLE_RATE, expected_duration)
    }

    pub fn with_sample_rate(sample_rate: u32, expected_duration: TimestampUs) -> Self {
        let sr = sample_rate.max(1);
        let dur_us = expected_duration.0.max(0);
        let bucket_samples =
            (((sr as u64).saturating_mul(LEVEL0_BUCKET_US as u64)) / 1_000_000).max(1) as u128;
        let est_l0 = if dur_us > 0 {
            let total_samples = (dur_us as u128).saturating_mul(sr as u128) / 1_000_000;
            (total_samples / bucket_samples + 1).min(MAX_PRERESERVE_L0_BUCKETS as u128) as usize
        } else {
            0
        };
        let mut levels: [Vec<PeakBucket>; NUM_LEVELS] = Default::default();
        if est_l0 > 0 {
            let mut cap = est_l0;
            for level in &mut levels {
                *level = Vec::with_capacity(cap);
                cap = cap.div_ceil(LOD_FACTOR);
            }
        }
        Self {
            sample_rate: sr,
            expected_duration: TimestampUs(dur_us),
            levels,
            total_samples_ingested: 0,
            sum_sq: 0.0,
            max_abs: 0.0,
            clipped_samples: 0,
            partial_count: 0,
            partial_min: 0.0,
            partial_max: 0.0,
            finished: false,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn level_len(&self, level: usize) -> usize {
        self.levels.get(level).map_or(0, Vec::len)
    }

    pub fn level0_buckets(&self) -> &[PeakBucket] {
        &self.levels[0]
    }

    pub fn decoded_duration(&self) -> TimestampUs {
        let us = (self.total_samples_ingested as u128 * 1_000_000) / self.sample_rate as u128;
        TimestampUs(us.min(i64::MAX as u128) as i64)
    }

    pub fn loudness_stats(&self) -> PeakStats {
        if self.total_samples_ingested == 0 {
            return PeakStats::SILENT;
        }
        let peak_dbfs = if self.max_abs <= 1e-5 {
            -96.0
        } else {
            (20.0 * self.max_abs.log10()).clamp(-96.0, 0.0)
        };
        let mean_sq = self.sum_sq / self.total_samples_ingested as f64;
        let integrated_lufs = if mean_sq <= 1e-10 {
            -96.0
        } else {
            (-0.691 + 10.0 * mean_sq.log10()).clamp(-96.0, 0.0) as f32
        };
        PeakStats {
            peak_dbfs,
            integrated_lufs,
            clipped_samples: self.clipped_samples,
            sample_count: self.total_samples_ingested,
        }
    }

    pub fn progress_fraction(&self) -> f32 {
        if self.finished {
            return 1.0;
        }
        if self.expected_duration.0 <= 0 {
            return 0.0;
        }
        (self.decoded_duration().0 as f32 / self.expected_duration.0 as f32).clamp(0.0, 1.0)
    }

    fn samples_per_l0_bucket(&self) -> usize {
        (((self.sample_rate as u64).saturating_mul(LEVEL0_BUCKET_US as u64)) / 1_000_000).max(1)
            as usize
    }

    /// Exact duration of a Level-0 bucket in microseconds (avoids drift on non-multiple-of-100 Hz rates).
    pub fn level0_bucket_us(&self) -> f64 {
        (self.samples_per_l0_bucket() as f64 * 1_000_000.0) / self.sample_rate as f64
    }

    pub fn push_pcm_chunk(&mut self, samples: &[f32]) {
        if self.finished || samples.is_empty() {
            return;
        }
        let bucket_samples = self.samples_per_l0_bucket();
        let incoming_buckets = (self.partial_count + samples.len()) / bucket_samples;
        if incoming_buckets > 0 {
            self.levels[0].reserve(incoming_buckets);
        }

        // Hoist accumulators into locals so LLVM keeps them in registers across the hot inner loop.
        let mut sum_sq = self.sum_sq;
        let mut max_abs = self.max_abs;
        let mut clipped_samples = self.clipped_samples;
        let mut total_samples = self.total_samples_ingested;
        let mut partial_count = self.partial_count;
        let mut partial_min = self.partial_min;
        let mut partial_max = self.partial_max;

        let mut slice = samples;

        // 1. Finish any in-progress partial bucket from the previous chunk.
        if partial_count > 0 {
            let need = bucket_samples.saturating_sub(partial_count);
            let take = need.min(slice.len());
            let (head, tail) = slice.split_at(take);
            for &raw in head {
                let s = if raw.is_finite() {
                    raw.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let abs = s.abs();
                sum_sq += (s as f64) * (s as f64);
                if abs > max_abs {
                    max_abs = abs;
                }
                if abs >= 0.999 {
                    clipped_samples = clipped_samples.saturating_add(1);
                }
                if s < partial_min {
                    partial_min = s;
                }
                if s > partial_max {
                    partial_max = s;
                }
            }
            partial_count += take;
            total_samples = total_samples.saturating_add(take as u64);
            slice = tail;

            if partial_count >= bucket_samples {
                let b = PeakBucket::from_f32_bounds(partial_min, partial_max);
                self.push_l0_bucket(b);
                partial_count = 0;
                partial_min = 0.0;
                partial_max = 0.0;
            }
        }

        // 2. Process all full aligned buckets in tight branch-light inner loops.
        let mut chunks = slice.chunks_exact(bucket_samples);
        for chunk in &mut chunks {
            let mut b_min = f32::INFINITY;
            let mut b_max = f32::NEG_INFINITY;
            for &raw in chunk {
                let s = if raw.is_finite() {
                    raw.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let abs = s.abs();
                sum_sq += (s as f64) * (s as f64);
                if abs > max_abs {
                    max_abs = abs;
                }
                if abs >= 0.999 {
                    clipped_samples = clipped_samples.saturating_add(1);
                }
                if s < b_min {
                    b_min = s;
                }
                if s > b_max {
                    b_max = s;
                }
            }
            self.push_l0_bucket(PeakBucket::from_f32_bounds(b_min, b_max));
            total_samples = total_samples.saturating_add(bucket_samples as u64);
        }

        // 3. Stash any trailing partial samples.
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut b_min = f32::INFINITY;
            let mut b_max = f32::NEG_INFINITY;
            for &raw in rem {
                let s = if raw.is_finite() {
                    raw.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let abs = s.abs();
                sum_sq += (s as f64) * (s as f64);
                if abs > max_abs {
                    max_abs = abs;
                }
                if abs >= 0.999 {
                    clipped_samples = clipped_samples.saturating_add(1);
                }
                if s < b_min {
                    b_min = s;
                }
                if s > b_max {
                    b_max = s;
                }
            }
            partial_count = rem.len();
            partial_min = b_min;
            partial_max = b_max;
            total_samples = total_samples.saturating_add(rem.len() as u64);
        }

        self.sum_sq = sum_sq;
        self.max_abs = max_abs;
        self.clipped_samples = clipped_samples;
        self.total_samples_ingested = total_samples;
        self.partial_count = partial_count;
        self.partial_min = partial_min;
        self.partial_max = partial_max;
    }

    pub fn finish(&mut self) {
        if self.partial_count > 0 {
            let b = PeakBucket::from_f32_bounds(self.partial_min, self.partial_max);
            self.push_l0_bucket(b);
            self.partial_count = 0;
            self.partial_min = 0.0;
            self.partial_max = 0.0;
        }
        // Flush trailing partial rollups into upper mipmap levels.
        for lvl in 1..NUM_LEVELS {
            let child_len = self.levels[lvl - 1].len();
            let expected_parent_len = child_len.div_ceil(LOD_FACTOR);
            if self.levels[lvl].len() < expected_parent_len {
                let start = self.levels[lvl].len() * LOD_FACTOR;
                let mut merged = self.levels[lvl - 1][start];
                for &b in &self.levels[lvl - 1][start + 1..] {
                    merged = merged.merge(b);
                }
                self.levels[lvl].push(merged);
            }
        }
        self.finished = true;
    }

    fn push_l0_bucket(&mut self, bucket: PeakBucket) {
        self.levels[0].push(bucket);
        for lvl in 1..NUM_LEVELS {
            let child_len = self.levels[lvl - 1].len();
            if child_len.is_multiple_of(LOD_FACTOR) {
                let start = child_len - LOD_FACTOR;
                let mut merged = self.levels[lvl - 1][start];
                for &b in &self.levels[lvl - 1][start + 1..child_len] {
                    merged = merged.merge(b);
                }
                self.levels[lvl].push(merged);
            } else {
                break;
            }
        }
    }

    /// Queries exactly `target_columns` min/max peak buckets covering `range`.
    /// Picks the optimal mipmap LOD automatically so zooming from hours to milliseconds is O(columns).
    pub fn query_peaks(&self, range: TimeRange, target_columns: usize) -> Vec<PeakBucket> {
        if target_columns == 0 || self.levels[0].is_empty() || range.end <= range.start {
            return vec![PeakBucket::SILENT; target_columns];
        }
        let span_us = range.duration().0;
        let us_per_col = span_us as f64 / target_columns as f64;

        // Pick coarsest LOD whose bucket duration fits inside one output column.
        let mut chosen_level = 0usize;
        let mut bucket_us = self.level0_bucket_us();
        for (lvl, buckets) in self.levels.iter().enumerate().skip(1) {
            let next_us = bucket_us * LOD_FACTOR as f64;
            if next_us <= us_per_col && !buckets.is_empty() {
                chosen_level = lvl;
                bucket_us = next_us;
            } else {
                break;
            }
        }

        let data = &self.levels[chosen_level];
        let mut out = Vec::with_capacity(target_columns);
        for col in 0..target_columns {
            let t0 = range.start.0 as f64 + col as f64 * us_per_col;
            let t1 = range.start.0 as f64 + (col + 1) as f64 * us_per_col;

            let raw_idx1 = (t1 / bucket_us).ceil();
            if raw_idx1 <= 0.0 {
                out.push(PeakBucket::SILENT);
                continue;
            }
            let idx0 = ((t0 / bucket_us).floor() as isize).max(0) as usize;
            let idx1 = (raw_idx1 as isize).max(0) as usize;

            if idx0 >= data.len() {
                out.push(PeakBucket::SILENT);
                continue;
            }
            let end = idx1.max(idx0 + 1).min(data.len());
            let mut acc = data[idx0];
            for &b in &data[idx0 + 1..end] {
                acc = acc.merge(b);
            }
            out.push(acc);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transient_spike_preserved_across_lods() {
        // 10 seconds at 8kHz = 80,000 samples -> 1,000 L0 buckets, 250 L1, 62 L2, 15 L3.
        let mut pyr = PeakPyramid::new(TimestampUs::from_micros(10_000_000));
        let mut pcm = vec![0.0f32; 80_000];
        // Inject a single 1-sample transient spike at t = 5.0s (sample 40_000).
        pcm[40_000] = 0.95;
        pcm[40_001] = -0.85;

        // Stream in irregular chunks to test progressive boundary handling.
        for chunk in pcm.chunks(1_023) {
            pyr.push_pcm_chunk(chunk);
        }
        pyr.finish();

        assert!(pyr.is_finished());
        assert_eq!(pyr.progress_fraction(), 1.0);
        assert_eq!(pyr.level_len(0), 1_000);
        assert_eq!(pyr.level_len(1), 250);
        assert!(pyr.level_len(3) >= 15);

        // Zoomed-out query (entire 10s in 10 columns -> uses Level 3!) must still preserve the spike!
        let zoomed_out = pyr.query_peaks(
            TimeRange::new(TimestampUs::ZERO, TimestampUs::from_micros(10_000_000)).unwrap(),
            10,
        );
        assert_eq!(zoomed_out.len(), 10);
        assert!(zoomed_out[0].peak_abs_f32() < 0.01);
        assert!(zoomed_out[5].max_f32() > 0.90);
        assert!(zoomed_out[5].min_f32() < -0.80);

        // Zoomed-in query (4.9s..5.1s in 20 columns -> uses Level 0!) preserves exact spike timing.
        let zoomed_in = pyr.query_peaks(
            TimeRange::new(
                TimestampUs::from_micros(4_900_000),
                TimestampUs::from_micros(5_100_000),
            )
            .unwrap(),
            20,
        );
        assert!(zoomed_in[10].max_f32() > 0.90);
        assert!(zoomed_in[0].peak_abs_f32() < 0.01);
    }

    #[test]
    fn test_silent_and_progressive_progress() {
        let mut pyr = PeakPyramid::new(TimestampUs::from_micros(4_000_000));
        assert_eq!(pyr.progress_fraction(), 0.0);
        let empty = pyr.query_peaks(
            TimeRange::new(TimestampUs::ZERO, TimestampUs::from_micros(4_000_000)).unwrap(),
            8,
        );
        assert_eq!(empty, vec![PeakBucket::SILENT; 8]);

        // Feed 2 seconds (halfway).
        pyr.push_pcm_chunk(&vec![0.0f32; 16_000]);
        assert!((pyr.progress_fraction() - 0.5).abs() < 0.02);
        let stats = pyr.loudness_stats();
        assert!(stats.is_silent());
        assert!(!stats.is_clipping());
    }

    #[test]
    fn test_loudness_stats_sine_wave_and_clipping() {
        let mut pyr = PeakPyramid::new(TimestampUs::from_micros(2_000_000));
        // 1 second of -6 dBFS (amplitude ~0.5012) 440 Hz sine at 8 kHz.
        let amp = 0.5012_f32;
        let samples: Vec<f32> = (0..8_000)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 8_000.0).sin())
            .collect();
        pyr.push_pcm_chunk(&samples);
        pyr.finish();

        let stats = pyr.loudness_stats();
        assert!(!stats.is_silent());
        assert!(!stats.is_clipping());
        assert!(
            (stats.peak_dbfs - (-6.0)).abs() < 0.15,
            "expected ~-6 dBFS peak, got {}",
            stats.peak_dbfs
        );
        // Sine RMS is -3.01 dB below peak, minus 0.691 ITU-R offset => ~-9.7 LUFS.
        assert!(
            (stats.integrated_lufs - (-9.7)).abs() < 0.3,
            "expected ~-9.7 LUFS, got {}",
            stats.integrated_lufs
        );

        // Now verify full-scale clipping detection.
        let mut clip_pyr = PeakPyramid::new(TimestampUs::from_micros(1_000_000));
        clip_pyr.push_pcm_chunk(&[0.2, 1.0, -1.0, 0.5]);
        clip_pyr.finish();
        let clip_stats = clip_pyr.loudness_stats();
        assert!(clip_stats.is_clipping());
        assert_eq!(clip_stats.clipped_samples, 2);
        assert!(clip_stats.peak_dbfs > -0.1);
    }
}
