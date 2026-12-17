use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Add, Sub};
use thiserror::Error;

pub const US_PER_MS: i64 = 1_000;
pub const US_PER_SEC: i64 = 1_000_000;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TimeParseError {
    #[error("empty timestamp")]
    Empty,
    #[error("invalid timestamp format: {0}")]
    InvalidFormat(String),
    #[error("numeric overflow or out-of-range component in timestamp: {0}")]
    OutOfRange(String),
}

/// Exact integer timestamp in microseconds (zero floating-point drift).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct TimestampUs(pub i64);

impl TimestampUs {
    pub const ZERO: Self = Self(0);

    pub const fn from_micros(us: i64) -> Self {
        Self(us)
    }

    pub const fn from_millis(ms: i64) -> Self {
        Self(ms.saturating_mul(US_PER_MS))
    }

    pub fn from_secs_f64(secs: f64) -> Self {
        if !secs.is_finite() {
            return Self::ZERO;
        }
        let scaled = (secs * US_PER_SEC as f64).round();
        if scaled <= i64::MIN as f64 {
            Self(i64::MIN)
        } else if scaled >= i64::MAX as f64 {
            Self(i64::MAX)
        } else {
            Self(scaled as i64)
        }
    }

    pub const fn as_micros(self) -> i64 {
        self.0
    }

    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / US_PER_SEC as f64
    }

    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }

    pub fn clamp(self, min: Self, max: Self) -> Self {
        let lo = min.0.min(max.0);
        let hi = min.0.max(max.0);
        Self(self.0.clamp(lo, hi))
    }

    /// Converts an unsigned container tick count and timescale to microseconds without signed wraparound.
    pub fn from_u64_ticks(ticks: u64, timescale: u32) -> Self {
        if timescale == 0 {
            return Self::ZERO;
        }
        let us = (ticks as u128).saturating_mul(US_PER_SEC as u128) / (timescale as u128);
        Self(us.min(i64::MAX as u128) as i64)
    }

    /// Normalize a raw container/stream PTS against the media's `start_time`
    /// so timeline position 0 corresponds to the start of the stream.
    pub fn normalize_against(self, start_offset: Self) -> Self {
        Self(self.0.saturating_sub(start_offset.0).max(0))
    }

    /// Convert a 0-based timeline position back to a raw container PTS.
    pub fn to_stream_pts(self, start_offset: Self) -> Self {
        self.saturating_add(start_offset)
    }

    /// Formats as `HH:MM:SS.mmm` (or `-HH:MM:SS.mmm` if negative).
    pub fn format_hms_ms(self) -> String {
        let mut s = String::with_capacity(13);
        let _ = self.write_hms_ms(&mut s, '.');
        s
    }

    /// Writes `HH:MM:SS<decimal>mmm` (or `-HH:MM:SS<decimal>mmm`) directly without intermediate allocation.
    pub fn write_hms_ms(self, f: &mut impl fmt::Write, decimal: char) -> fmt::Result {
        let negative = self.0 < 0;
        let abs_us = self.0.unsigned_abs();
        let total_ms = abs_us / 1_000;
        let ms = total_ms % 1_000;
        let total_secs = total_ms / 1_000;
        let secs = total_secs % 60;
        let total_mins = total_secs / 60;
        let mins = total_mins % 60;
        let hours = total_mins / 60;
        if negative {
            write!(f, "-{hours:02}:{mins:02}:{secs:02}{decimal}{ms:03}")
        } else {
            write!(f, "{hours:02}:{mins:02}:{secs:02}{decimal}{ms:03}")
        }
    }

    /// Formats exact microsecond seconds for FFmpeg `-ss` / `-to` (e.g. `12.345000`).
    pub fn format_ffmpeg_secs(self) -> String {
        let negative = self.0 < 0;
        let abs_us = self.0.unsigned_abs();
        let secs = abs_us / 1_000_000;
        let frac = abs_us % 1_000_000;
        if negative {
            format!("-{secs}.{frac:06}")
        } else {
            format!("{secs}.{frac:06}")
        }
    }

    /// Parses `HH:MM:SS.mmm`, `MM:SS.mmm`, `SS.mmm`, or `HH:MM:SS` (supports `.` or `,`).
    pub fn parse_hms_ms(input: &str) -> Result<Self, TimeParseError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(TimeParseError::Empty);
        }
        let (negative, body) = match trimmed.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, trimmed),
        };

        let mut split = body.split(':');
        let p0 = split
            .next()
            .ok_or_else(|| TimeParseError::InvalidFormat(trimmed.to_string()))?;
        let p1 = split.next();
        let p2 = split.next();
        if split.next().is_some() {
            return Err(TimeParseError::InvalidFormat(trimmed.to_string()));
        }

        let (hours, mins, sec_part) = match (p1, p2) {
            (None, None) => (0i64, 0i64, p0),
            (Some(s), None) => (0i64, parse_i64_component(p0, trimmed)?, s),
            (Some(m), Some(s)) => (
                parse_i64_component(p0, trimmed)?,
                parse_i64_component(m, trimmed)?,
                s,
            ),
            (None, Some(_)) => return Err(TimeParseError::InvalidFormat(trimmed.to_string())),
        };

        let (whole_sec_str, frac_str) = match sec_part.split_once(['.', ',']) {
            Some((w, f)) => (w, Some(f)),
            None => (sec_part, None),
        };
        let whole_secs = parse_i64_component(whole_sec_str, trimmed)?;
        let frac_us = match frac_str {
            None | Some("") => 0i64,
            Some(f) => {
                if !f.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(TimeParseError::InvalidFormat(trimmed.to_string()));
                }
                let mut padded = [b'0'; 6];
                for (i, b) in f.bytes().take(6).enumerate() {
                    padded[i] = b;
                }
                let s = std::str::from_utf8(&padded).unwrap_or("000000");
                s.parse::<i64>()
                    .map_err(|_| TimeParseError::OutOfRange(trimmed.to_string()))?
            }
        };

        let total_secs = hours
            .checked_mul(3600)
            .and_then(|h| mins.checked_mul(60).and_then(|m| h.checked_add(m)))
            .and_then(|hm| hm.checked_add(whole_secs))
            .ok_or_else(|| TimeParseError::OutOfRange(trimmed.to_string()))?;
        let total_us = total_secs
            .checked_mul(US_PER_SEC)
            .and_then(|s| s.checked_add(frac_us))
            .ok_or_else(|| TimeParseError::OutOfRange(trimmed.to_string()))?;

        Ok(Self(if negative { -total_us } else { total_us }))
    }
}

fn parse_i64_component(part: &str, full: &str) -> Result<i64, TimeParseError> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(TimeParseError::InvalidFormat(full.to_string()));
    }
    part.parse::<i64>()
        .map_err(|_| TimeParseError::OutOfRange(full.to_string()))
}

impl fmt::Display for TimestampUs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_hms_ms(f, '.')
    }
}

impl Add for TimestampUs {
    type Output = Self;
    fn add(self, rhs: Self) -> Self::Output {
        self.saturating_add(rhs)
    }
}

impl Sub for TimestampUs {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self::Output {
        self.saturating_sub(rhs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    pub start: TimestampUs,
    pub end: TimestampUs,
}

impl TimeRange {
    pub fn new(start: TimestampUs, end: TimestampUs) -> Option<Self> {
        if end > start {
            Some(Self { start, end })
        } else {
            None
        }
    }

    pub const fn duration(self) -> TimestampUs {
        TimestampUs(self.end.0.saturating_sub(self.start.0))
    }

    pub const fn contains(self, t: TimestampUs) -> bool {
        t.0 >= self.start.0 && t.0 <= self.end.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_timestamp_roundtrip_and_zero_drift() {
        let t = TimestampUs::from_micros(3_723_456_000); // 01:02:03.456
        assert_eq!(t.format_hms_ms(), "01:02:03.456");
        assert_eq!(TimestampUs::parse_hms_ms("01:02:03.456").unwrap(), t);
        assert_eq!(TimestampUs::parse_hms_ms("01:02:03,456").unwrap(), t);
        assert_eq!(
            TimestampUs::parse_hms_ms("02:03.5").unwrap(),
            TimestampUs::from_millis(123_500)
        );
        assert_eq!(t.format_ffmpeg_secs(), "3723.456000");

        let from_f64 = TimestampUs::from_secs_f64(12.345678);
        assert_eq!(from_f64.as_micros(), 12_345_678);
        assert_eq!(from_f64.format_ffmpeg_secs(), "12.345678");

        assert!(TimestampUs::parse_hms_ms("").is_err());
        assert!(TimestampUs::parse_hms_ms("bad:time").is_err());
        assert!(TimestampUs::parse_hms_ms("18446744073709551615").is_err());
        assert!(TimestampUs::parse_hms_ms("18446744073709551615:60:00").is_err());
        assert_eq!(
            TimestampUs::from_u64_ticks(u64::MAX, 1_000),
            TimestampUs(i64::MAX)
        );
    }

    #[test]
    fn test_start_time_normalization() {
        let start_offset = TimestampUs::from_micros(10_500_000);
        let raw_pts = TimestampUs::from_micros(14_250_000);
        let timeline_pos = raw_pts.normalize_against(start_offset);
        assert_eq!(timeline_pos, TimestampUs::from_micros(3_750_000));
        assert_eq!(timeline_pos.to_stream_pts(start_offset), raw_pts);

        // PTS slightly earlier than start_offset clamps to zero on the timeline.
        let earlier_pts = TimestampUs::from_micros(10_400_000);
        assert_eq!(
            earlier_pts.normalize_against(start_offset),
            TimestampUs::ZERO
        );
    }
}
