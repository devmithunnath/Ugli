//! Non-destructive clip speed ramp model (Phase 2 Batch 10).
use super::{ModelError, source::Source};
use serde::{Deserialize, Serialize};

pub const MAX_SPEED_SEGMENTS: usize = 64;
pub const MIN_SPEED_RATE: f64 = 0.5;
pub const MAX_SPEED_RATE: f64 = 8.0;
pub const MAX_SPEED_RAMP_MS: u32 = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeedAudioMode {
    #[default]
    Mute,
    PitchPreserved,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipSpeedSegment {
    pub id: String,
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    /// Playback speed multiplier (`0.5..=8.0`; `2.0` halves rendered duration).
    pub rate: f64,
    #[serde(default)]
    pub audio_mode: SpeedAudioMode,
    /// Smooth ease ramp duration at boundaries (`0..=2000` ms).
    #[serde(default)]
    pub ramp_ms: u32,
}

impl ClipSpeedSegment {
    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("speed segment id is invalid"));
        }
        let source = sources
            .iter()
            .find(|s| s.id.as_uuid().to_string() == self.source_id)
            .ok_or(ModelError::Invalid("unknown speed segment source"))?;
        if self.start_flicks < 0
            || self.end_flicks <= self.start_flicks
            || self.end_flicks > source.duration.0
        {
            return Err(ModelError::Invalid("speed segment exceeds source duration"));
        }
        if !self.rate.is_finite() || !(MIN_SPEED_RATE..=MAX_SPEED_RATE).contains(&self.rate) {
            return Err(ModelError::Invalid("speed rate must be in [0.5, 8.0]"));
        }
        if self.ramp_ms > MAX_SPEED_RAMP_MS {
            return Err(ModelError::Invalid("speed rampMs must be <= 2000"));
        }
        Ok(())
    }
}

/// Contiguous sub-interval of a kept source slice resolved against overlapping `ClipSpeedSegment`s.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedSpeedSpan {
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub rate: f64,
    pub audio_mode: SpeedAudioMode,
}

impl ResolvedSpeedSpan {
    pub fn rendered_duration_sec(&self) -> f64 {
        let fps = crate::time::FLICKS_PER_SECOND as f64;
        if self.end_flicks <= self.start_flicks {
            return 0.0;
        }
        ((self.end_flicks - self.start_flicks) as f64 / fps)
            / self.rate.clamp(MIN_SPEED_RATE, MAX_SPEED_RATE)
    }
}

/// Partition `[start_flicks, end_flicks)` on `source_id` into non-overlapping contiguous sub-spans
/// with effective playback `rate` (`1.0` for uncovered gaps) and `SpeedAudioMode`.
pub fn partition_speed_spans(
    source_id: &str,
    start_flicks: i64,
    end_flicks: i64,
    segments: &[ClipSpeedSegment],
) -> Vec<ResolvedSpeedSpan> {
    if end_flicks <= start_flicks {
        return Vec::new();
    }
    let mut matching: Vec<(i64, i64, f64, SpeedAudioMode)> = segments
        .iter()
        .filter(|s| {
            s.source_id == source_id && s.start_flicks < end_flicks && s.end_flicks > start_flicks
        })
        .map(|s| {
            (
                s.start_flicks.max(start_flicks),
                s.end_flicks.min(end_flicks),
                s.rate.clamp(MIN_SPEED_RATE, MAX_SPEED_RATE),
                s.audio_mode,
            )
        })
        .collect();
    if matching.is_empty() {
        return vec![ResolvedSpeedSpan {
            start_flicks,
            end_flicks,
            rate: 1.0,
            audio_mode: SpeedAudioMode::PitchPreserved,
        }];
    }
    matching.sort_by_key(|(a, _, _, _)| *a);
    let mut out = Vec::with_capacity(matching.len() * 2 + 1);
    let mut cursor = start_flicks;
    for (a, b, rate, audio_mode) in matching {
        let a = a.max(cursor);
        if a > cursor {
            out.push(ResolvedSpeedSpan {
                start_flicks: cursor,
                end_flicks: a,
                rate: 1.0,
                audio_mode: SpeedAudioMode::PitchPreserved,
            });
        }
        if b > a {
            out.push(ResolvedSpeedSpan {
                start_flicks: a,
                end_flicks: b,
                rate,
                audio_mode,
            });
            cursor = b;
        }
    }
    if cursor < end_flicks {
        out.push(ResolvedSpeedSpan {
            start_flicks: cursor,
            end_flicks,
            rate: 1.0,
            audio_mode: SpeedAudioMode::PitchPreserved,
        });
    }
    out
}

/// Compute effective rendered duration (flicks) for `[start_flicks, end_flicks)` after speed segments.
pub fn speed_adjusted_duration_flicks(
    source_id: &str,
    start_flicks: i64,
    end_flicks: i64,
    segments: &[ClipSpeedSegment],
) -> i64 {
    if segments.iter().all(|s| s.source_id != source_id) {
        return (end_flicks - start_flicks).max(0);
    }
    let ms = speed_adjusted_duration_ms(source_id, start_flicks, end_flicks, segments);
    ((ms / 1000.0) * crate::time::FLICKS_PER_SECOND as f64)
        .round()
        .max(0.0) as i64
}

/// Build an FFmpeg `atempo` filter chain where every stage stays within `[0.5, 2.0]` (`LITE-10`).
pub fn build_chained_atempo_filter(rate: f64) -> String {
    let mut rem = rate.clamp(MIN_SPEED_RATE, MAX_SPEED_RATE);
    if (rem - 1.0).abs() <= 1e-5 {
        return String::new();
    }
    let mut stages: Vec<String> = Vec::new();
    while rem > 2.0 + 1e-6 {
        stages.push("atempo=2.000000".into());
        rem /= 2.0;
    }
    while rem < 0.5 - 1e-6 {
        stages.push("atempo=0.500000".into());
        rem /= 0.5;
    }
    if (rem - 1.0).abs() > 1e-5 || stages.is_empty() {
        stages.push(format!("atempo={rem:.6}"));
    }
    stages.join(",")
}

/// Project a source timestamp `target_sec` onto speed-adjusted kept seconds relative to `0.0s` of `source_id`,
/// skipping any cut intervals in `removed` (sorted non-overlapping `(start_sec, end_sec)` pairs).
pub fn source_sec_to_speed_adjusted_kept_sec(
    source_id: &str,
    target_sec: f64,
    removed: &[(f64, f64)],
    segments: &[ClipSpeedSegment],
) -> f64 {
    let target = target_sec.max(0.0);
    if target <= 0.0 {
        return 0.0;
    }
    let fps = crate::time::FLICKS_PER_SECOND as f64;
    let has_speed = segments.iter().any(|s| s.source_id == source_id);
    let mut cursor = 0.0f64;
    let mut acc_sec = 0.0f64;
    for &(r_start, r_end) in removed {
        if r_start >= target {
            break;
        }
        let seg_end = r_start.min(target);
        if seg_end > cursor {
            if has_speed {
                let f0 = (cursor * fps).round() as i64;
                let f1 = (seg_end * fps).round() as i64;
                acc_sec += speed_adjusted_duration_ms(source_id, f0, f1, segments) / 1000.0;
            } else {
                acc_sec += seg_end - cursor;
            }
        }
        cursor = cursor.max(r_end.min(target));
    }
    if target > cursor {
        if has_speed {
            let f0 = (cursor * fps).round() as i64;
            let f1 = (target * fps).round() as i64;
            acc_sec += speed_adjusted_duration_ms(source_id, f0, f1, segments) / 1000.0;
        } else {
            acc_sec += target - cursor;
        }
    }
    acc_sec
}

/// Compute effective rendered duration (ms) for a source interval `[start_flicks, end_flicks)`
/// after applying any overlapping `ClipSpeedSegment`s.
pub fn speed_adjusted_duration_ms(
    source_id: &str,
    start_flicks: i64,
    end_flicks: i64,
    segments: &[ClipSpeedSegment],
) -> f64 {
    let fps = crate::time::FLICKS_PER_SECOND as f64;
    if end_flicks <= start_flicks {
        return 0.0;
    }
    let mut matching: Vec<(i64, i64, f64)> = segments
        .iter()
        .filter(|s| {
            s.source_id == source_id && s.start_flicks < end_flicks && s.end_flicks > start_flicks
        })
        .map(|s| {
            (
                s.start_flicks.max(start_flicks),
                s.end_flicks.min(end_flicks),
                s.rate.clamp(MIN_SPEED_RATE, MAX_SPEED_RATE),
            )
        })
        .collect();
    if matching.is_empty() {
        return (end_flicks - start_flicks) as f64 * 1000.0 / fps;
    }
    matching.sort_by_key(|(a, _, _)| *a);
    let mut cursor = start_flicks;
    let mut total_ms = 0.0f64;
    for (a, b, rate) in matching {
        let a = a.max(cursor);
        if a > cursor {
            total_ms += (a - cursor) as f64 * 1000.0 / fps;
        }
        if b > a {
            total_ms += ((b - a) as f64 * 1000.0 / fps) / rate;
            cursor = b;
        }
    }
    if cursor < end_flicks {
        total_ms += (end_flicks - cursor) as f64 * 1000.0 / fps;
    }
    total_ms
}
