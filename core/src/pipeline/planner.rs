use crate::{
    model::{
        piece::{Piece, PieceAddress},
        source::Source,
    },
    time::{FLICKS_PER_SECOND, Time, TimeRange},
};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug)]
pub struct PlannerOptions {
    pub target: Time,
    pub search_window: Time,
    pub minimum_tail: Time,
    pub overlap: Time,
    pub max_pieces: usize,
}
impl Default for PlannerOptions {
    fn default() -> Self {
        Self {
            target: Time(120 * FLICKS_PER_SECOND),
            search_window: Time(15 * FLICKS_PER_SECOND),
            minimum_tail: Time(20 * FLICKS_PER_SECOND),
            overlap: Time(3 * FLICKS_PER_SECOND),
            max_pieces: 100_000,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("The processing section settings aren't supported.")]
    InvalidSettings,
    #[error("The source duration or order isn't valid for processing.")]
    InvalidSource,
    #[error("The silence map doesn't match this source.")]
    InvalidSilences,
    #[error("This recording needs more processing sections than the current limit.")]
    LimitExceeded,
}

pub fn plan_sources(
    inputs: &[(&Source, &[TimeRange])],
    options: PlannerOptions,
) -> Result<Vec<Piece>, PlanError> {
    validate_options(options)?;
    let mut inputs = inputs.to_vec();
    inputs.sort_by_key(|(source, _)| source.order);
    let mut ids = HashSet::new();
    let mut orders = HashSet::new();
    let mut pieces = Vec::new();
    for (source, silences) in inputs {
        if !ids.insert(source.id) || !orders.insert(source.order) {
            return Err(PlanError::InvalidSource);
        }
        let available = options.max_pieces - pieces.len();
        if available == 0 {
            return Err(PlanError::LimitExceeded);
        }
        pieces.extend(plan_source(
            source,
            silences,
            PlannerOptions {
                max_pieces: available,
                ..options
            },
        )?);
    }
    Ok(pieces)
}

/// Creates owned ranges first, then independently clamps context padding.
/// Owned source coverage never changes when overlap changes.
pub fn plan_source(
    source: &Source,
    silences: &[TimeRange],
    options: PlannerOptions,
) -> Result<Vec<Piece>, PlanError> {
    validate_options(options)?;
    source.validate().map_err(|_| PlanError::InvalidSource)?;
    let mut previous = Time::ZERO;
    for silence in silences {
        if silence.start() < previous || silence.end() > source.duration {
            return Err(PlanError::InvalidSilences);
        }
        previous = silence.end();
    }
    let mut cursor = Time::ZERO;
    let mut pieces = Vec::new();
    while cursor < source.duration {
        if pieces.len() >= options.max_pieces {
            return Err(PlanError::LimitExceeded);
        }
        let remaining = source.duration.0 - cursor.0;
        let mut end = source.duration;
        if remaining > options.target.0 {
            let target = cursor.0 + options.target.0; // strictly below duration
            let low = target.saturating_sub(options.search_window.0).max(cursor.0);
            let high = target
                .saturating_add(options.search_window.0)
                .min(source.duration.0);
            let first = silences.partition_point(|range| range.end().0 <= low);
            let nearest = silences[first..]
                .iter()
                .take_while(|range| range.start().0 <= high)
                .map(|range| range.start().0 + range.duration().0 / 2)
                .filter(|&midpoint| midpoint > cursor.0 && midpoint < source.duration.0)
                .min_by_key(|&midpoint| (midpoint.abs_diff(target), midpoint));
            end = Time(nearest.unwrap_or(target));
            if source.duration.0 - end.0 < options.minimum_tail.0 {
                end = source.duration;
            }
        }
        let owned = TimeRange::new(cursor, end).map_err(|_| PlanError::InvalidSource)?;
        let padded = pad_owned_range(owned, source.duration, options.overlap)?;
        let index = u32::try_from(pieces.len()).map_err(|_| PlanError::LimitExceeded)?;
        pieces.push(
            Piece::new(
                PieceAddress {
                    source_order: source.order,
                    index,
                },
                source.id,
                owned,
                padded,
                source.duration,
            )
            .map_err(|_| PlanError::InvalidSource)?,
        );
        cursor = end;
    }
    Ok(pieces)
}
fn validate_options(options: PlannerOptions) -> Result<(), PlanError> {
    if options.target <= Time::ZERO
        || options.search_window < Time::ZERO
        || options.search_window >= options.target
        || options.minimum_tail <= Time::ZERO
        || options.minimum_tail > options.target
        || options.overlap < Time::ZERO
        || options.max_pieces == 0
    {
        Err(PlanError::InvalidSettings)
    } else {
        Ok(())
    }
}

/// Shared by batch planning and later streaming submission. Context may overlap
/// adjacent sections, but no caller may use it as duplicated edit coverage.
pub fn pad_owned_range(
    owned: TimeRange,
    source_duration: Time,
    overlap: Time,
) -> Result<TimeRange, PlanError> {
    if overlap < Time::ZERO {
        return Err(PlanError::InvalidSettings);
    }
    if owned.end() > source_duration {
        return Err(PlanError::InvalidSource);
    }
    TimeRange::new(
        Time(owned.start().0.saturating_sub(overlap.0).max(0)),
        Time(
            owned
                .end()
                .0
                .saturating_add(overlap.0)
                .min(source_duration.0),
        ),
    )
    .map_err(|_| PlanError::InvalidSource)
}
