use super::{
    CutError, CutList,
    clock::{ClockSource, EditedOccurrence, ReviewClock},
    kept::{kept_ranges, kept_ranges_for_project},
};
use crate::{
    api::dto::KeptRecord,
    model::{SourceId, project::Project, source::Source},
    time::Time,
};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Debug)]
pub struct TimelineMap {
    sources: HashMap<SourceId, (i64, Time)>,
    clock: Arc<ReviewClock>,
}
impl TimelineMap {
    pub fn new(sources: &[Source], cuts: &CutList) -> Result<Self, CutError> {
        let kept = kept_ranges(sources, cuts)?
            .into_iter()
            .map(|span| KeptRecord {
                source_id: span.source_id.as_uuid().to_string(),
                start_flicks: span.range.start().0,
                end_flicks: span.range.end().0,
                instance_id: span.instance_id,
            })
            .collect();
        Self::from_parts(sources, cuts, kept)
    }

    /// Occurrence-aware timeline projection honoring `project.sequence_instances` (T4).
    pub fn for_project(project: &Project, cuts: &CutList) -> Result<Self, CutError> {
        let kept = kept_ranges_for_project(project, cuts)?
            .into_iter()
            .map(|span| KeptRecord {
                source_id: span.source_id.as_uuid().to_string(),
                start_flicks: span.range.start().0,
                end_flicks: span.range.end().0,
                instance_id: span.instance_id,
            })
            .collect();
        Self::from_parts(project.sources(), cuts, kept)
    }

    fn from_parts(
        sources: &[Source],
        cuts: &CutList,
        kept: Vec<KeptRecord>,
    ) -> Result<Self, CutError> {
        let mut records = Vec::with_capacity(sources.len());
        let mut locations = HashMap::new();
        let mut offset = 0_i64;
        for source in sources {
            locations.insert(source.id, (offset, source.duration));
            records.push(ClockSource {
                id: source.id.as_uuid().to_string(),
                duration: source.duration.0,
            });
            offset = offset
                .checked_add(source.duration.0)
                .ok_or(CutError::Invalid("sequence duration overflow"))?;
        }
        Ok(Self {
            sources: locations,
            clock: ReviewClock::new(
                records,
                kept,
                cuts.kept_splits()
                    .iter()
                    .map(|(id, at)| crate::api::dto::KeptSplitRecord {
                        source_id: id.as_uuid().to_string(),
                        at_flicks: at.0,
                    })
                    .collect(),
            ),
        })
    }

    pub fn to_all_edited(
        &self,
        source: SourceId,
        time: Time,
    ) -> Result<Vec<EditedOccurrence>, CutError> {
        let &(_, duration) = self.sources.get(&source).ok_or(CutError::NotFound)?;
        if time < Time::ZERO || time > duration {
            return Err(CutError::OutOfBounds);
        }
        Ok(self
            .clock
            .source_occurrences(&source.as_uuid().to_string(), time.0))
    }

    pub fn lookup_edited(&self, edited: Time) -> Result<Option<EditedOccurrence>, CutError> {
        if edited < Time::ZERO || edited > self.duration() {
            return Err(CutError::OutOfBounds);
        }
        Ok(self.clock.lookup_edited(edited.0))
    }
    pub fn selectable(&self) -> Vec<super::clock::SequenceInterval> {
        self.clock.intervals()
    }
    pub fn review_clock(&self) -> &ReviewClock {
        &self.clock
    }
    pub fn duration(&self) -> Time {
        Time(self.clock.edited_duration())
    }
    pub fn to_edited(&self, source: SourceId, time: Time) -> Result<Time, CutError> {
        let &(offset, duration) = self.sources.get(&source).ok_or(CutError::NotFound)?;
        if time < Time::ZERO || time > duration {
            return Err(CutError::OutOfBounds);
        }
        Ok(Time(self.clock.edited_time(offset + time.0)))
    }
    pub fn to_original(&self, edited: Time) -> Result<Option<(SourceId, Time)>, CutError> {
        if edited < Time::ZERO || edited > self.duration() {
            return Err(CutError::OutOfBounds);
        }
        let Some(span) = self
            .clock
            .interval_at(edited.0)
            .or_else(|| self.clock.last_interval())
        else {
            return Ok(None);
        };
        let id = uuid::Uuid::parse_str(&span.source_id)
            .ok()
            .and_then(|id| SourceId::try_from(id).ok())
            .ok_or(CutError::NotFound)?;
        Ok(Some((
            id,
            Time(self.clock.original_time(edited.0, false) - span.source_offset),
        )))
    }
}
