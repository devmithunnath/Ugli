//! Clip-edge constraints and atomic cut deltas used by native and agent edits.
use super::CutList;
use crate::{
    engine::EngineError,
    model::{
        CutId, SourceId,
        cut::{Cut, CutStatus},
        project::Project,
    },
};

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct TrimBarrier {
    pub start: i64,
    pub end: i64,
    pub approved: bool,
}

#[derive(Clone, Copy)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum TrimStop {
    MediaBoundary,
    AdjacentClip,
    LockedCut,
    MinimumDuration,
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct TrimBounds {
    pub lower: i64,
    pub upper: i64,
    pub lower_stop: TrimStop,
    pub upper_stop: TrimStop,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn clip_trim_bounds(
    start: i64,
    end: i64,
    trim_start: bool,
    duration: i64,
    minimum: i64,
    neighbors: super::clock::ClockRange,
    barriers: Vec<TrimBarrier>,
) -> TrimBounds {
    use TrimStop::*;
    let (previous, next) = (neighbors.start, neighbors.end);
    let edge = if trim_start { start } else { end };
    let left = barriers
        .iter()
        .filter(|c| c.end <= edge && (!trim_start || c.approved))
        .map(|c| c.end)
        .max()
        .unwrap_or(0);
    let right = barriers
        .iter()
        .filter(|c| c.start >= edge && (trim_start || c.approved))
        .map(|c| c.start)
        .min()
        .unwrap_or(duration);
    if trim_start {
        let min_end = end.saturating_sub(minimum);
        TrimBounds {
            lower: previous.max(left).max(0).min(start),
            upper: min_end.min(right).max(start),
            lower_stop: if left > 0 && left >= previous {
                LockedCut
            } else if previous > 0 {
                AdjacentClip
            } else {
                MediaBoundary
            },
            upper_stop: if right < min_end {
                LockedCut
            } else {
                MinimumDuration
            },
        }
    } else {
        let min_start = start.saturating_add(minimum);
        TrimBounds {
            lower: min_start.max(left).min(end),
            upper: next.min(right).min(duration).max(end),
            lower_stop: if left > min_start {
                LockedCut
            } else {
                MinimumDuration
            },
            upper_stop: if right < duration && right <= next {
                LockedCut
            } else if next < duration {
                AdjacentClip
            } else {
                MediaBoundary
            },
        }
    }
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct TrimPosition {
    pub time: f64,
    pub anchor: Option<f64>,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn snap_trim_time(
    proposed: f64,
    lower: f64,
    upper: f64,
    frame: f64,
    threshold: f64,
    anchors: Vec<f64>,
) -> TrimPosition {
    let edge = proposed.max(lower).min(upper);
    if let Some(anchor) = anchors
        .into_iter()
        .filter(|a| *a >= lower && *a <= upper)
        .min_by(|a, b| (a - edge).abs().total_cmp(&(b - edge).abs()))
        && (anchor - edge).abs() <= threshold
    {
        return TrimPosition {
            time: anchor,
            anchor: Some(anchor),
        };
    }
    let time = if frame > 0. {
        (edge / frame).round() * frame
    } else {
        edge
    };
    TrimPosition {
        time: time.max(lower).min(upper),
        anchor: None,
    }
}

pub(crate) fn trim(
    project: &Project,
    cuts: &CutList,
    source_id: SourceId,
    clip: (i64, i64),
    trim_start: bool,
    requested_target: i64,
    origin: crate::model::cut::CutOrigin,
) -> Result<(Option<CutList>, crate::api::dto::KeptRecord), EngineError> {
    use crate::model::cut::{Confidence, CutOrigin, CutReason};
    use crate::time::{FLICKS_PER_SECOND, Time, TimeRange};

    let (clip_start, clip_end) = clip;
    let source_id_str = source_id.as_uuid().to_string();
    if cuts.excluded_sources().contains(&source_id) {
        return Err(EngineError::InvalidSource);
    }
    let source = project
        .sources()
        .iter()
        .find(|s| s.id == source_id)
        .ok_or(EngineError::InvalidSource)?
        .clone();
    let frame = source.frame_rate.frame_duration().0.max(1);
    let min_clip = (FLICKS_PER_SECOND / 10).max(frame); // >= 0.1s or 1 frame

    let segments: Vec<_> = super::mapping::TimelineMap::new(project.sources(), cuts)
        .map_err(|_| EngineError::InvalidCut)?
        .selectable()
        .into_iter()
        .filter(|k| k.source_id == source_id_str)
        .map(|k| (k.start, k.end))
        .collect();
    let seg_index = segments
        .iter()
        .position(|&(s, e)| s == clip_start && e == clip_end)
        .ok_or(EngineError::InvalidCut)?;

    let prev_clip_end = if seg_index > 0 {
        segments[seg_index - 1].1
    } else {
        0
    };
    let next_clip_start = if seg_index + 1 < segments.len() {
        segments[seg_index + 1].0
    } else {
        source.duration.0
    };

    let bounds = clip_trim_bounds(
        clip_start,
        clip_end,
        trim_start,
        source.duration.0,
        min_clip,
        super::clock::ClockRange {
            start: prev_clip_end,
            end: next_clip_start,
        },
        cuts.for_source(source_id)
            .iter()
            .filter(|c| c.locked)
            .map(|c| TrimBarrier {
                start: c.range.start().0,
                end: c.range.end().0,
                approved: c.removes_footage(),
            })
            .collect(),
    );
    let (lower, upper, original_edge) = (
        bounds.lower,
        bounds.upper,
        if trim_start { clip_start } else { clip_end },
    );
    let clamped = requested_target.clamp(lower, upper);
    let target = if clamped == lower || clamped == upper || clamped == original_edge {
        clamped
    } else {
        Time(clamped)
            .round_to_frame(source.frame_rate)
            .map(|t| t.0.clamp(lower, upper))
            .unwrap_or(clamped)
    };

    if target == original_edge {
        return Ok((
            None,
            crate::api::dto::KeptRecord {
                source_id: source_id_str.to_owned(),
                start_flicks: clip_start,
                end_flicks: clip_end,
                instance_id: None,
            },
        ));
    }

    let mut candidate = cuts.clone();
    let shortening = if trim_start {
        target > clip_start
    } else {
        target < clip_end
    };

    if shortening {
        let (rem_start, rem_end) = if trim_start {
            (clip_start, target)
        } else {
            (target, clip_end)
        };
        let rem_range =
            TimeRange::new(Time(rem_start), Time(rem_end)).map_err(|_| EngineError::InvalidCut)?;

        // Check if an unlocked approved User cut directly touches the original edge so
        // repeated inward trims extend it cleanly without stacking adjacent manual cuts.
        let adjacent_user = candidate
            .for_source(source_id)
            .iter()
            .find(|c| {
                !c.locked
                    && c.origin == origin
                    && c.status == CutStatus::Approved
                    && if trim_start {
                        c.range.end().0 == clip_start
                    } else {
                        c.range.start().0 == clip_end
                    }
            })
            .cloned();

        let overlapping: Vec<Cut> = candidate
            .for_source(source_id)
            .iter()
            .filter(|c| c.range.overlaps(rem_range))
            .cloned()
            .collect();
        if overlapping.iter().any(|c| c.locked) {
            return Err(EngineError::InvalidCut);
        }

        let mut deltas = Vec::new();
        for old in overlapping {
            let has_left = rem_start - old.range.start().0 >= frame;
            let has_right = old.range.end().0 - rem_end >= frame;
            let left = has_left.then(|| {
                TimeRange::new(old.range.start(), Time(rem_start)).expect("nonempty left")
            });
            let right = has_right
                .then(|| TimeRange::new(Time(rem_end), old.range.end()).expect("nonempty right"));
            let mut pieces = left.into_iter().chain(right);
            deltas.push(crate::history::CutDelta {
                before: Some(old.clone()),
                after: pieces.next().map(|range| old.fragment(range, old.id)),
            });
            for range in pieces {
                deltas.push(crate::history::CutDelta {
                    before: None,
                    after: Some(old.fragment(range, CutId::new())),
                });
            }
        }

        if let Some(adj) = adjacent_user {
            let extended_range = if trim_start {
                TimeRange::new(adj.range.start(), Time(rem_end))
            } else {
                TimeRange::new(Time(rem_start), adj.range.end())
            }
            .map_err(|_| EngineError::InvalidCut)?;
            let mut updated = adj.clone();
            if updated.detector_range.is_none() {
                updated.detector_range = Some(adj.range);
            }
            updated.range = extended_range;
            updated.user_edited = true;
            updated.auto_approved = false;
            deltas.push(crate::history::CutDelta {
                before: Some(adj),
                after: Some(updated),
            });
        } else {
            let mut cut = Cut::new(
                source_id,
                rem_range,
                CutReason::Pause,
                origin,
                Confidence::Sure,
            );
            cut.status = CutStatus::Approved;
            cut.user_edited = true;
            cut.note = Some("Clip trim".into());
            deltas.push(crate::history::CutDelta {
                before: None,
                after: Some(cut),
            });
        }

        candidate
            .restore_batch(&deltas)
            .map_err(|_| EngineError::InvalidCut)?;
    } else {
        // Extending clip outward: restore [rest_start, rest_end] from approved cuts.
        let (rest_start, rest_end) = if trim_start {
            (target, clip_start)
        } else {
            (clip_end, target)
        };
        let rest_range = TimeRange::new(Time(rest_start), Time(rest_end))
            .map_err(|_| EngineError::InvalidCut)?;
        let overlapping: Vec<Cut> = candidate
            .for_source(source_id)
            .iter()
            .filter(|c| c.removes_footage() && c.range.overlaps(rest_range))
            .cloned()
            .collect();
        if overlapping.iter().any(|c| c.locked) {
            return Err(EngineError::InvalidCut);
        }

        let mut deltas = Vec::new();
        for old in overlapping {
            let left = (rest_start - old.range.start().0 >= frame)
                .then(|| TimeRange::new(old.range.start(), Time(rest_start)).ok())
                .flatten();
            let right = (old.range.end().0 - rest_end >= frame)
                .then(|| TimeRange::new(Time(rest_end), old.range.end()).ok())
                .flatten();
            let mut pieces = left.into_iter().chain(right);
            if let Some(first_range) = pieces.next() {
                let mut shrunk = old.clone();
                if shrunk.detector_range.is_none() {
                    shrunk.detector_range = Some(old.range);
                }
                shrunk.range = first_range;
                shrunk.user_edited = true;
                shrunk.auto_approved = false;
                deltas.push(crate::history::CutDelta {
                    before: Some(old.clone()),
                    after: Some(shrunk),
                });
                for extra in pieces {
                    deltas.push(crate::history::CutDelta {
                        before: None,
                        after: Some(old.fragment(extra, CutId::new())),
                    });
                }
            } else if old.origin == CutOrigin::User
                || (old.origin == CutOrigin::Ai && old.note.as_deref() == Some("Clip trim"))
            {
                deltas.push(crate::history::CutDelta {
                    before: Some(old),
                    after: None,
                });
            } else {
                let mut restored = old.clone();
                restored.status = CutStatus::Undone;
                restored.auto_approved = false;
                deltas.push(crate::history::CutDelta {
                    before: Some(old),
                    after: Some(restored),
                });
            }
        }
        if !deltas.is_empty() {
            candidate
                .restore_batch(&deltas)
                .map_err(|_| EngineError::InvalidCut)?;
        }
    }

    let (new_start, new_end) = if trim_start {
        (target, clip_end)
    } else {
        (clip_start, target)
    };
    Ok((
        Some(candidate),
        crate::api::dto::KeptRecord {
            source_id: source_id_str.to_owned(),
            start_flicks: new_start,
            end_flicks: new_end,
            instance_id: None,
        },
    ))
}
