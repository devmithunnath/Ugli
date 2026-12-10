//! Pure, bounded cut-edge resolution. The state writer commits the result once.
use super::{CutError, CutList};
use crate::{
    model::{CutId, source::Source},
    time::{Time, TimeRange},
};

/// `anchors` contains only this source's known word and silence boundaries.
/// Zero tolerance selects the review UI’s 50 ms grid and 200 ms minimum.
/// Nonzero tolerance retains semantic/frame snapping; both paths bound neighbors.
pub fn resolve(
    list: &CutList,
    id: CutId,
    source: &Source,
    requested: (Time, Time),
    tolerance: Time,
    anchors: impl IntoIterator<Item = Time>,
) -> Result<TimeRange, CutError> {
    let cut = list.get(id).ok_or(CutError::NotFound)?;
    if cut.locked {
        return Err(CutError::Locked);
    }
    if source.id != cut.source_id || list.source_duration(source.id) != Some(source.duration) {
        return Err(CutError::NotFound);
    }
    if requested.0 >= requested.1 || tolerance < Time::ZERO {
        return Err(CutError::Invalid("invalid resize range or tolerance"));
    }
    let neighbors = list.for_source(source.id);
    let lower = neighbors
        .iter()
        .filter(|c| c.id != id && c.range.end() <= cut.range.start())
        .map(|c| c.range.end())
        .max()
        .unwrap_or(Time::ZERO);
    let upper = neighbors
        .iter()
        .filter(|c| c.id != id && c.range.start() >= cut.range.end())
        .map(|c| c.range.start())
        .min()
        .unwrap_or(source.duration);
    if tolerance == Time::ZERO {
        let quantum = crate::time::FLICKS_PER_SECOND / 20;
        let minimum = crate::time::FLICKS_PER_SECOND / 5;
        let snap = |wanted: Time, original: Time| {
            if wanted == original {
                return original.clamp(lower, upper);
            }
            let bounded = wanted.clamp(lower, upper).0;
            Time(
                (((bounded as i128 + quantum as i128 / 2) / quantum as i128) * quantum as i128)
                    .min(i64::MAX as i128) as i64,
            )
            .clamp(lower, upper)
        };
        let start = snap(requested.0, cut.range.start());
        let end = snap(requested.1, cut.range.end());
        if end.0 - start.0 < minimum {
            return Err(CutError::Invalid("cut must be at least 0.2 seconds"));
        }
        return TimeRange::new(start, end).map_err(|_| CutError::OutOfBounds);
    }
    let rate = source.frame_rate;
    let invalid = |_| CutError::Invalid("no valid frame-aligned range");
    let lower = lower.ceil_to_frame(rate).map_err(invalid)?;
    let upper = upper.floor_to_frame(rate).map_err(invalid)?;
    if lower >= upper {
        return Err(CutError::Invalid(
            "no complete frame between neighboring cuts",
        ));
    }
    let anchors: Vec<_> = anchors
        .into_iter()
        .filter(|t| *t >= lower && *t <= upper)
        .collect();
    let snap = |wanted: Time, original: Time| -> Result<Time, CutError> {
        let bounded = wanted.clamp(lower, upper);
        // Moving one handle must not nudge the stationary edge toward another word.
        let chosen = if wanted != original {
            anchors
                .iter()
                .copied()
                .filter(|t| t.0.abs_diff(bounded.0) <= tolerance.0 as u64)
                .min_by_key(|t| (t.0.abs_diff(bounded.0), *t))
                .unwrap_or(bounded)
        } else {
            bounded
        };
        Ok(chosen
            .round_to_frame(rate)
            .map_err(invalid)?
            .clamp(lower, upper))
    };
    TimeRange::new(
        snap(requested.0, cut.range.start())?,
        snap(requested.1, cut.range.end())?,
    )
    .map_err(|_| CutError::Invalid("cut edges must leave at least one frame"))
}
