//! Shared automatic cut cleanup. Manual resizing uses its separate explicit controls.
use super::Rules;
use crate::{
    audio::silence::{SilenceMap, WINDOW_FLICKS},
    model::{source::Source, word::Word},
    time::{FLICKS_PER_SECOND as S, Time, TimeRange},
};

pub const SNAP_WINDOW: Time = Time(S * 80 / 1000);

/// Keep the safety/natural-pause margins as hard bounds. A quiet candidate may
/// shrink the removal further, but may never reclaim protected breathing room.
/// No eligible candidate leaves the existing inward-rounded edge unchanged.
pub fn clean(
    source: &Source,
    range: TimeRange,
    pause: bool,
    rules: &Rules,
    audio: Option<&SilenceMap>,
    words: &[Word],
) -> Option<TimeRange> {
    if range.end() > source.duration
        || rules.safety_gap < Time::ZERO
        || rules.minimum_cut <= Time::ZERO
    {
        return None;
    }
    let gap = if pause { Time::ZERO } else { rules.safety_gap };
    let safe = TimeRange::new(
        range.start().checked_add(gap).ok()?,
        range.end().checked_sub(gap).ok()?,
    )
    .ok()?;
    let original_start = safe.start().ceil_to_frame(source.frame_rate).ok()?;
    let original_end = safe.end().floor_to_frame(source.frame_rate).ok()?;
    let baseline = TimeRange::new(original_start, original_end).ok()?;
    if baseline.duration() < rules.minimum_cut {
        return None;
    }
    let valid_audio = audio.filter(|map| {
        map.duration > Time::ZERO
            && map.duration.0.abs_diff(source.duration.0)
                <= source.frame_rate.frame_duration().0 as u64
            && usize::try_from((map.duration.0 - 1) / WINDOW_FLICKS + 1).ok()
                == Some(map.loudness_dbfs.len())
    });
    let Some(map) = valid_audio else {
        return Some(baseline);
    };
    let nearby_words: Vec<_> = words
        .iter()
        .filter(|w| {
            w.source_id == source.id
                && (w.range.start().0 <= safe.start().0.saturating_add(SNAP_WINDOW.0)
                    && w.range.end() >= safe.start()
                    || w.range.end().0 >= safe.end().0.saturating_sub(SNAP_WINDOW.0)
                        && w.range.start() <= safe.end())
        })
        .collect();
    let edge = |wanted: Time, start: bool, fallback: Time| {
        let low = wanted.0.saturating_sub(SNAP_WINDOW.0).max(safe.start().0);
        let high = wanted.0.saturating_add(SNAP_WINDOW.0).min(safe.end().0);
        let first = (low / WINDOW_FLICKS).max(0) as usize;
        let last = (high / WINDOW_FLICKS).max(0) as usize;
        let mut best: Option<(Time, f32)> = None;
        for index in first..=last.min(map.loudness_dbfs.len().saturating_sub(1)) {
            let raw = Time(index as i64 * WINDOW_FLICKS);
            let point = if start {
                raw.ceil_to_frame(source.frame_rate)
            } else {
                raw.floor_to_frame(source.frame_rate)
            };
            let Ok(point) = point else { continue };
            if point.0 < low
                || point.0 > high
                || point < baseline.start()
                || point > baseline.end()
                || nearby_words.iter().any(|w| {
                    w.source_id == source.id && w.range.start() < point && point < w.range.end()
                })
            {
                continue;
            }
            // Judge the point actually used after frame rounding, not a quiet window
            // whose rounded frame boundary lands in an adjacent loud window.
            let Some(&db) = map.loudness_dbfs.get((point.0 / WINDOW_FLICKS) as usize) else {
                continue;
            };
            if !db.is_finite() {
                continue;
            }
            let better = best.is_none_or(|(old, old_db)| {
                db.total_cmp(&old_db).is_lt()
                    || db == old_db
                        && (point.0.abs_diff(wanted.0), point) < (old.0.abs_diff(wanted.0), old)
            });
            if better {
                best = Some((point, db));
            }
        }
        best.map_or(fallback, |(point, _)| point)
    };
    let start_edge = if safe.start() == Time::ZERO {
        Time::ZERO
    } else {
        edge(safe.start(), true, original_start)
    };
    let end_edge = if safe.end() == source.duration {
        original_end
    } else {
        edge(safe.end(), false, original_end)
    };
    let result = TimeRange::new(start_edge, end_edge).ok()?;
    (result.duration() >= rules.minimum_cut).then_some(result)
}

/// Result of resolving a cut's start/end boundaries against 10ms acoustic energy.
#[derive(Clone, Debug, PartialEq)]
pub struct AcousticEdgeResolution {
    pub range: TimeRange,
    pub start_delta_ms: i64,
    pub end_delta_ms: i64,
    pub start_dbfs: Option<f32>,
    pub end_dbfs: Option<f32>,
}

/// Unified 10ms acoustic edge resolver for AI, Agent, and MCP cuts (VER-01).
///
/// Snaps both cut boundaries to the quietest frame-aligned 10ms window within
/// `±snap_window_ms` while never intruding into any surviving word's span.
pub fn resolve_cut_edges(
    source: &Source,
    range: TimeRange,
    audio: Option<&SilenceMap>,
    words: &[Word],
    snap_window_ms: i64,
) -> Option<AcousticEdgeResolution> {
    if range.end() > source.duration || range.start() < Time::ZERO {
        return None;
    }
    let baseline_start = range
        .start()
        .ceil_to_frame(source.frame_rate)
        .unwrap_or(range.start());
    let baseline_end = range
        .end()
        .floor_to_frame(source.frame_rate)
        .unwrap_or(range.end());
    let baseline = TimeRange::new(baseline_start, baseline_end).ok()?;

    let Some(map) = audio.filter(|m| !m.loudness_dbfs.is_empty() && m.duration > Time::ZERO) else {
        return Some(AcousticEdgeResolution {
            range: baseline,
            start_delta_ms: (baseline.start().0 - range.start().0) * 1000 / S,
            end_delta_ms: (baseline.end().0 - range.end().0) * 1000 / S,
            start_dbfs: None,
            end_dbfs: None,
        });
    };

    let window_flicks = snap_window_ms.clamp(10, 250).saturating_mul(S / 1000);
    // Words strictly outside the requested cut must remain intact (never clipped by snapping).
    let surviving_words: Vec<&Word> = words
        .iter()
        .filter(|w| {
            w.source_id == source.id
                && (w.range.end() <= range.start() || w.range.start() >= range.end())
        })
        .collect();

    let pick_edge =
        |wanted: Time, is_start: bool, min_bound: Time, max_bound: Time| -> (Time, Option<f32>) {
            let low = wanted.0.saturating_sub(window_flicks).max(min_bound.0);
            let high = wanted.0.saturating_add(window_flicks).min(max_bound.0);
            if low > high {
                let idx = ((wanted.0 / WINDOW_FLICKS).max(0) as usize)
                    .min(map.loudness_dbfs.len().saturating_sub(1));
                return (wanted, map.loudness_dbfs.get(idx).copied());
            }
            let first = (low / WINDOW_FLICKS).max(0) as usize;
            let last = ((high / WINDOW_FLICKS).max(0) as usize)
                .min(map.loudness_dbfs.len().saturating_sub(1));
            let mut best: Option<(Time, f32)> = None;
            for index in first..=last {
                let raw = Time(index as i64 * WINDOW_FLICKS);
                let point = if is_start {
                    raw.ceil_to_frame(source.frame_rate)
                } else {
                    raw.floor_to_frame(source.frame_rate)
                };
                let Ok(point) = point else { continue };
                if point.0 < low || point.0 > high {
                    continue;
                }
                // Never clip a surviving word on either side of the cut.
                let clips_word = surviving_words.iter().any(|w| {
                    if is_start {
                        w.range.end() <= range.start() && point < w.range.end()
                    } else {
                        w.range.start() >= range.end() && point > w.range.start()
                    }
                });
                if clips_word {
                    continue;
                }
                let db_idx = ((point.0 / WINDOW_FLICKS).max(0) as usize)
                    .min(map.loudness_dbfs.len().saturating_sub(1));
                let db = map.loudness_dbfs[db_idx];
                if !db.is_finite() {
                    continue;
                }
                let better = best.is_none_or(|(old_t, old_db)| {
                    db.total_cmp(&old_db).is_lt()
                        || (db == old_db && point.0.abs_diff(wanted.0) < old_t.0.abs_diff(wanted.0))
                });
                if better {
                    best = Some((point, db));
                }
            }
            match best {
                Some((t, db)) => (t, Some(db)),
                None => {
                    let idx = ((wanted.0 / WINDOW_FLICKS).max(0) as usize)
                        .min(map.loudness_dbfs.len().saturating_sub(1));
                    (wanted, map.loudness_dbfs.get(idx).copied())
                }
            }
        };

    let (start_edge, start_dbfs) = if range.start() == Time::ZERO {
        (Time::ZERO, map.loudness_dbfs.first().copied())
    } else {
        pick_edge(
            baseline.start(),
            true,
            Time::ZERO,
            Time((baseline.end().0 - source.frame_rate.frame_duration().0).max(0)),
        )
    };
    let (end_edge, end_dbfs) = if range.end() == source.duration {
        (baseline.end(), map.loudness_dbfs.last().copied())
    } else {
        pick_edge(
            baseline.end(),
            false,
            Time((start_edge.0 + source.frame_rate.frame_duration().0).min(source.duration.0)),
            source.duration,
        )
    };

    let final_range = TimeRange::new(start_edge, end_edge).ok()?;
    Some(AcousticEdgeResolution {
        range: final_range,
        start_delta_ms: (final_range.start().0 - range.start().0) * 1000 / S,
        end_delta_ms: (final_range.end().0 - range.end().0) * 1000 / S,
        start_dbfs,
        end_dbfs,
    })
}

/// Summary of the 2nd-pass residual post-cut dead-air cleanup (VER-01).
#[derive(Clone, Debug)]
pub struct ResidualGapPassReport {
    pub added_cuts: Vec<crate::model::cut::Cut>,
    pub total_removed_ms: i64,
}

/// Detect and trim leftover silent gaps after primary cuts are applied, leaving
/// `keep_margin_ms` (typically 120ms) of natural breathing room around speech.
pub fn cleanup_residual_gaps(
    source: &Source,
    existing_cuts: &[crate::model::cut::Cut],
    silence: &SilenceMap,
    words: &[Word],
    max_residual_ms: i64,
    keep_margin_ms: i64,
) -> ResidualGapPassReport {
    use crate::model::cut::{Confidence, Cut, CutOrigin, CutReason};
    let max_res_flicks = max_residual_ms.clamp(200, 5000).saturating_mul(S / 1000);
    let margin_flicks = keep_margin_ms.clamp(40, 400).saturating_mul(S / 1000);
    let min_cut_flicks = (120 * S) / 1000;

    let active_cuts: Vec<TimeRange> = existing_cuts
        .iter()
        .filter(|c| c.source_id == source.id && c.removes_footage())
        .map(|c| c.range)
        .collect();

    // Subtract active cuts from [0, source.duration] to get kept spans.
    let mut kept = vec![TimeRange::new(Time::ZERO, source.duration).ok()];
    let mut kept_spans: Vec<TimeRange> = kept.drain(..).flatten().collect();
    for cut in &active_cuts {
        let mut next = Vec::new();
        for span in kept_spans {
            if !span.overlaps(*cut) {
                next.push(span);
                continue;
            }
            if span.start() < cut.start()
                && let Ok(left) = TimeRange::new(span.start(), cut.start())
            {
                next.push(left);
            }
            if cut.end() < span.end()
                && let Ok(right) = TimeRange::new(cut.end(), span.end())
            {
                next.push(right);
            }
        }
        kept_spans = next;
    }

    let source_words: Vec<&Word> = words.iter().filter(|w| w.source_id == source.id).collect();
    let mut added_cuts = Vec::new();
    let mut total_removed_ms = 0i64;

    for silent in &silence.ranges {
        for kept_span in &kept_spans {
            let lo = silent.start().max(kept_span.start());
            let hi = silent.end().min(kept_span.end());
            if hi.0 - lo.0 < max_res_flicks {
                continue;
            }
            // Never remove any span containing a transcribed word.
            let has_word = source_words
                .iter()
                .any(|w| w.range.start() < hi && w.range.end() > lo);
            if has_word {
                continue;
            }
            // Leave `margin_flicks` natural breathing room on sides adjacent to speech (not cut edges).
            let touches_left_cut = active_cuts.iter().any(|c| c.end() == lo);
            let touches_right_cut = active_cuts.iter().any(|c| c.start() == hi);
            let trim_start = if touches_left_cut || lo == Time::ZERO {
                lo
            } else {
                Time(lo.0 + margin_flicks)
            };
            let trim_end = if touches_right_cut || hi == source.duration {
                hi
            } else {
                Time(hi.0 - margin_flicks)
            };
            if trim_end.0 - trim_start.0 < min_cut_flicks {
                continue;
            }
            if let Ok(candidate) = TimeRange::new(trim_start, trim_end)
                && let Some(resolved) =
                    resolve_cut_edges(source, candidate, Some(silence), words, 40)
                && resolved.range.duration().0 >= min_cut_flicks
            {
                total_removed_ms += resolved.range.duration().0 * 1000 / S;
                let mut cut = Cut::new(
                    source.id,
                    resolved.range,
                    CutReason::Pause,
                    CutOrigin::Rule,
                    Confidence::Sure,
                );
                cut.note = Some("Trimmed leftover post-cut silence".into());
                added_cuts.push(cut);
            }
        }
    }

    ResidualGapPassReport {
        added_cuts,
        total_removed_ms,
    }
}
