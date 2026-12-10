//! Integer edit math. Floating point enters only at external API boundaries.
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const FLICKS_PER_SECOND: i64 = 705_600_000;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TimeError {
    #[error("time is non-finite or outside the representable range")]
    Overflow,
    #[error("frame rate must be positive and have an exact flick duration")]
    UnsupportedFrameRate,
    #[error("range must have 0 <= start < end")]
    InvalidRange,
}

#[derive(
    Clone, Copy, Default, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Time(pub i64);

impl Time {
    pub const ZERO: Self = Self(0);

    /// Rounds to the nearest flick. Rejects NaN, infinities and overflow.
    pub fn from_seconds_f64(seconds: f64) -> Result<Self, TimeError> {
        let ticks = (seconds * FLICKS_PER_SECOND as f64).round();
        // i64::MAX rounds up to 2^63 in f64; that endpoint must be excluded.
        if !ticks.is_finite() || ticks < i64::MIN as f64 || ticks >= -(i64::MIN as f64) {
            return Err(TimeError::Overflow);
        }
        Ok(Self(ticks as i64))
    }

    pub fn as_seconds_f64(self) -> f64 {
        self.0 as f64 / FLICKS_PER_SECOND as f64
    }
    pub fn checked_add(self, rhs: Self) -> Result<Self, TimeError> {
        self.0
            .checked_add(rhs.0)
            .map(Self)
            .ok_or(TimeError::Overflow)
    }
    pub fn checked_sub(self, rhs: Self) -> Result<Self, TimeError> {
        self.0
            .checked_sub(rhs.0)
            .map(Self)
            .ok_or(TimeError::Overflow)
    }
    pub fn floor_to_frame(self, rate: FrameRate) -> Result<Self, TimeError> {
        self.snap(rate, 0)
    }
    pub fn ceil_to_frame(self, rate: FrameRate) -> Result<Self, TimeError> {
        self.snap(rate, 1)
    }
    /// Nearest frame; exact ties go toward positive infinity, also for negative offsets.
    pub fn round_to_frame(self, rate: FrameRate) -> Result<Self, TimeError> {
        self.snap(rate, 2)
    }
    fn snap(self, rate: FrameRate, mode: u8) -> Result<Self, TimeError> {
        let step = i128::from(rate.frame_duration().0);
        let ticks = i128::from(self.0);
        let floor = ticks.div_euclid(step);
        let rem = ticks.rem_euclid(step);
        let up = match mode {
            0 => false,
            1 => rem != 0,
            _ => rem * 2 >= step,
        };
        i64::try_from((floor + i128::from(up)) * step)
            .map(Self)
            .map_err(|_| TimeError::Overflow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawFrameRate")]
pub struct FrameRate {
    num: u32,
    den: u32,
}
#[derive(Deserialize)]
struct RawFrameRate {
    num: u32,
    den: u32,
}
impl TryFrom<RawFrameRate> for FrameRate {
    type Error = TimeError;
    fn try_from(raw: RawFrameRate) -> Result<Self, Self::Error> {
        Self::new(raw.num, raw.den)
    }
}
impl FrameRate {
    pub fn new(num: u32, den: u32) -> Result<Self, TimeError> {
        let ticks = i64::from(den) * FLICKS_PER_SECOND;
        if num == 0 || den == 0 || ticks % i64::from(num) != 0 || ticks / i64::from(num) == 0 {
            return Err(TimeError::UnsupportedFrameRate);
        }
        Ok(Self { num, den })
    }
    pub fn numerator(self) -> u32 {
        self.num
    }
    pub fn denominator(self) -> u32 {
        self.den
    }
    pub fn frame_duration(self) -> Time {
        Time(i64::from(self.den) * FLICKS_PER_SECOND / i64::from(self.num))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawTimeRange")]
pub struct TimeRange {
    start: Time,
    end: Time,
}
#[derive(Deserialize)]
struct RawTimeRange {
    start: Time,
    end: Time,
}
impl TryFrom<RawTimeRange> for TimeRange {
    type Error = TimeError;
    fn try_from(raw: RawTimeRange) -> Result<Self, Self::Error> {
        Self::new(raw.start, raw.end)
    }
}
impl TimeRange {
    pub fn new(start: Time, end: Time) -> Result<Self, TimeError> {
        if start < Time::ZERO || end <= start {
            return Err(TimeError::InvalidRange);
        }
        Ok(Self { start, end })
    }
    pub fn start(self) -> Time {
        self.start
    }
    pub fn end(self) -> Time {
        self.end
    }
    pub fn duration(self) -> Time {
        Time(self.end.0 - self.start.0)
    }
    pub fn contains(self, time: Time) -> bool {
        self.start <= time && time < self.end
    }
    pub fn contains_range(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }
    pub fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
    pub fn union(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
    pub fn subtract(self, other: Self) -> Vec<Self> {
        if !self.overlaps(other) {
            return vec![self];
        }
        let mut remaining = Vec::new();
        if self.start < other.start {
            remaining.push(Self {
                start: self.start,
                end: other.start,
            });
        }
        if other.end < self.end {
            remaining.push(Self {
                start: other.end,
                end: self.end,
            });
        }
        remaining
    }
}
