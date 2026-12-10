//! A revision-local projection of validated kept footage. Blade marks subdivide
//! selectable intervals without introducing playback splices.
use crate::api::dto::{KeptRecord, KeptSplitRecord};
use crate::time::FLICKS_PER_SECOND;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Debug)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ClockSource {
    pub id: String,
    pub duration: i64,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SequenceInterval {
    pub source_id: String,
    pub start: i64,
    pub end: i64,
    pub source_offset: i64,
    pub edited_offset: i64,
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub instance_id: Option<String>,
}

/// One edited occurrence of a source timestamp in an occurrence-aware sequence (T4).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct EditedOccurrence {
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub instance_id: Option<String>,
    pub source_id: String,
    pub source_flicks: i64,
    pub edited_flicks: i64,
}

#[derive(Clone)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ClockRange {
    pub start: i64,
    pub end: i64,
}

/// Select an original-clock audition, subtracting every skipped tick, even across a source join.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn audition_ranges(
    sources: Vec<ClockSource>,
    bounds: ClockRange,
    mut skips: Vec<ClockRange>,
) -> Vec<KeptRecord> {
    let mut result = Vec::new();
    skips.retain(|skip| skip.start < skip.end);
    skips.sort_by_key(|skip| skip.start);
    let mut offset = 0_i64;
    for source in sources {
        let end = offset.saturating_add(source.duration.max(0));
        let mut cursor = bounds.start.max(offset);
        let limit = bounds.end.min(end);
        let mut push = |start: i64, stop: i64| {
            if start < stop {
                result.push(KeptRecord {
                    source_id: source.id.clone(),
                    start_flicks: start - offset,
                    end_flicks: stop - offset,
                    instance_id: None,
                });
            }
        };
        for skip in &skips {
            if skip.start >= limit || cursor >= limit {
                break;
            }
            push(cursor, skip.start.min(limit));
            cursor = cursor.max(skip.end);
        }
        push(cursor, limit);
        offset = end;
    }
    result
}

#[cfg(test)]
#[test]
fn audition_overlapping_skips_cross_join_without_rounding() {
    let source = |id: &str| ClockSource {
        id: id.into(),
        duration: 10,
    };
    let range = |start, end| ClockRange { start, end };
    let selected = audition_ranges(
        vec![source("a"), source("b")],
        range(3, 19),
        vec![range(9, 11), range(8, 10), range(16, 17)],
    );
    let spans: Vec<_> = selected
        .iter()
        .map(|s| (s.source_id.as_str(), s.start_flicks, s.end_flicks))
        .collect();
    assert_eq!(spans, [("a", 3, 8), ("b", 1, 6), ("b", 7, 9)]);
}

#[derive(Debug)]
#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct ReviewClock {
    sources: Vec<ClockSource>,
    offsets: HashMap<String, i64>,
    segments: Vec<SequenceInterval>,
    project_length: i64,
    edited_length: i64,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl ReviewClock {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new(
        sources: Vec<ClockSource>,
        kept: Vec<KeptRecord>,
        splits: Vec<KeptSplitRecord>,
    ) -> Arc<Self> {
        let mut offsets = HashMap::new();
        let mut project_length = 0_i64;
        let mut lengths = HashMap::new();
        for source in &sources {
            lengths.insert(
                source.id.clone(),
                source.duration.max(0).min(i64::MAX - project_length),
            );
            offsets.insert(source.id.clone(), project_length);
            project_length = project_length.saturating_add(source.duration.max(0));
        }
        let mut markers = HashMap::<String, Vec<i64>>::new();
        for split in splits {
            markers
                .entry(split.source_id)
                .or_default()
                .push(split.at_flicks);
        }
        for times in markers.values_mut() {
            times.sort_unstable();
            times.dedup();
        }
        let mut segments = Vec::new();
        let mut edited_length = 0_i64;
        for mut span in kept {
            let Some(&source_offset) = offsets.get(&span.source_id) else {
                continue;
            };
            let duration = lengths[&span.source_id];
            span.start_flicks = span.start_flicks.clamp(0, duration);
            span.end_flicks = span.end_flicks.clamp(0, duration);
            let times = markers
                .get(&span.source_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let first = times.partition_point(|&at| at <= span.start_flicks);
            let mut start = span.start_flicks;
            for end in times[first..]
                .iter()
                .copied()
                .take_while(|&at| at < span.end_flicks)
                .chain(std::iter::once(span.end_flicks))
            {
                if start >= end {
                    continue;
                }
                segments.push(SequenceInterval {
                    source_id: span.source_id.clone(),
                    start,
                    end,
                    source_offset,
                    edited_offset: edited_length,
                    instance_id: span.instance_id.clone(),
                });
                edited_length = edited_length.saturating_add(end - start);
                start = end;
            }
        }
        Arc::new(Self {
            sources,
            offsets,
            segments,
            project_length,
            edited_length,
        })
    }
    pub fn offsets(&self) -> HashMap<String, i64> {
        self.offsets.clone()
    }
    /// Preserve each source frame's original phase while limiting work beyond an edited sample.
    pub fn kept_prefix(&self, until: i64) -> Vec<KeptRecord> {
        self.segments
            .iter()
            .take_while(|s| s.edited_offset < until)
            .map(|s| KeptRecord {
                source_id: s.source_id.clone(),
                start_flicks: s.start,
                end_flicks: s.start + (s.end - s.start).min(until - s.edited_offset),
                instance_id: s.instance_id.clone(),
            })
            .collect()
    }
    pub fn intervals(&self) -> Vec<SequenceInterval> {
        self.segments.clone()
    }
    /// Intersect a title with the visible source ranges while preserving both clocks.
    pub fn title_intervals(
        &self,
        source: &str,
        start: i64,
        end: i64,
        edited: bool,
    ) -> Vec<SequenceInterval> {
        self.title_intervals_scoped(source, start, end, None, edited)
    }

    /// Intersect a title with visible ranges, honoring optional `instance_id` scoping (T4).
    /// - `instance_id == Some(id)`: appears ONLY on segments belonging to that single instance.
    /// - `instance_id == None`: appears on ALL occurrences of the matching source range.
    pub fn title_intervals_scoped(
        &self,
        source: &str,
        start: i64,
        end: i64,
        instance_id: Option<String>,
        edited: bool,
    ) -> Vec<SequenceInterval> {
        let Some(&offset) = self.offsets.get(source) else {
            return vec![];
        };
        if start >= end {
            return vec![];
        }
        if !edited {
            return vec![SequenceInterval {
                source_id: source.into(),
                start,
                end,
                source_offset: offset,
                edited_offset: offset.saturating_add(start),
                instance_id,
            }];
        }
        self.segments
            .iter()
            .filter(|seg| {
                seg.source_id == source
                    && match instance_id.as_deref() {
                        Some(req) => seg.instance_id.as_deref() == Some(req),
                        None => true,
                    }
            })
            .filter_map(|seg| {
                let a = start.max(seg.start);
                let b = end.min(seg.end);
                (a < b).then(|| SequenceInterval {
                    source_id: source.into(),
                    start: a,
                    end: b,
                    source_offset: offset,
                    edited_offset: seg.edited_offset + (a - seg.start),
                    instance_id: seg.instance_id.clone(),
                })
            })
            .collect()
    }

    /// Return EVERY edited occurrence matching `(source_id, local_flicks)` in output order (T4).
    pub fn source_occurrences(&self, source_id: &str, local_flicks: i64) -> Vec<EditedOccurrence> {
        self.segments
            .iter()
            .filter(|seg| {
                seg.source_id == source_id && seg.start <= local_flicks && local_flicks < seg.end
            })
            .map(|seg| EditedOccurrence {
                instance_id: seg.instance_id.clone(),
                source_id: seg.source_id.clone(),
                source_flicks: local_flicks,
                edited_flicks: seg.edited_offset + (local_flicks - seg.start),
            })
            .collect()
    }

    /// Map an edited output timestamp (half-open `[edited_offset, edited_offset + len)`)
    /// to its exact `(instance_id, source_id, source_flicks)` occurrence (T4).
    pub fn lookup_edited(&self, edited_flicks: i64) -> Option<EditedOccurrence> {
        let edited = edited_flicks.max(0);
        let seg = self.interval_at(edited)?;
        let local = seg.start + (edited - seg.edited_offset).max(0);
        Some(EditedOccurrence {
            instance_id: seg.instance_id.clone(),
            source_id: seg.source_id.clone(),
            source_flicks: local,
            edited_flicks: edited,
        })
    }

    pub fn project_duration(&self) -> i64 {
        self.project_length
    }
    pub fn edited_duration(&self) -> i64 {
        self.edited_length
    }
    pub fn edited_time(&self, original: i64) -> i64 {
        let original = original.max(0);
        if let Some(s) = self
            .segments
            .iter()
            .find(|s| s.source_offset + s.start <= original && original < s.source_offset + s.end)
        {
            return s.edited_offset + (original - s.source_offset - s.start);
        }
        let i = self
            .segments
            .partition_point(|s| s.source_offset + s.end <= original);
        self.segments.get(i).map_or(self.edited_length, |s| {
            s.edited_offset + (original - s.source_offset - s.start).max(0)
        })
    }
    /// A parked playhead needs a playable tick. Export endpoints may instead
    /// address the exclusive end of the same last interval.
    pub fn original_time(&self, edited: i64, playable_end: bool) -> i64 {
        let edited = edited.max(0);
        self.interval_at(edited).map_or_else(
            || {
                self.segments
                    .last()
                    .map_or(0, |s| s.source_offset + s.end - i64::from(playable_end))
            },
            |s| s.source_offset + s.start + (edited - s.edited_offset).max(0),
        )
    }
    /// Only the two user-selected edges snap. Internal joins preserve their exact ticks.
    pub fn selected_ranges(
        &self,
        edited: bool,
        start: i64,
        end: i64,
        anchors: HashMap<String, Vec<i64>>,
    ) -> Vec<KeptRecord> {
        let mut result = Vec::<KeptRecord>::new();
        let mut intersect = |source: &str, from: i64, to: i64, offset: i64| {
            let lo = start.max(offset);
            let hi = end.min(offset + (to - from));
            if lo >= hi {
                return;
            }
            let edge = |p: i64| {
                let local = from + (p - offset);
                if (p == start || p == end) && from < local && local < to {
                    snap_local_time(
                        local,
                        to,
                        anchors.get(source).map(Vec::as_slice).unwrap_or_default(),
                        FLICKS_PER_SECOND * 14 / 100,
                    )
                    .clamp(from, to)
                } else {
                    local
                }
            };
            let lo = edge(lo);
            let hi = edge(hi);
            if let Some(last) = result.last_mut()
                && last.source_id == source
                && last.end_flicks == lo
            {
                last.end_flicks = hi;
            } else {
                result.push(KeptRecord {
                    source_id: source.into(),
                    start_flicks: lo,
                    end_flicks: hi,
                    instance_id: None,
                });
            }
        };
        if edited {
            for s in &self.segments {
                intersect(&s.source_id, s.start, s.end, s.edited_offset);
            }
        } else {
            for s in &self.sources {
                intersect(&s.id, 0, s.duration, self.offsets[&s.id]);
            }
        }
        result
    }
    pub fn removed_ranges(&self) -> Vec<ClockRange> {
        let mut covered: Vec<(i64, i64)> = self
            .segments
            .iter()
            .map(|s| (s.source_offset + s.start, s.source_offset + s.end))
            .filter(|(a, b)| a < b)
            .collect();
        covered.sort_unstable_by_key(|&(a, _)| a);
        let mut cursor = 0;
        let mut gaps = Vec::new();
        for (start, end) in covered {
            if start > cursor {
                gaps.push(ClockRange {
                    start: cursor,
                    end: start,
                });
            }
            cursor = cursor.max(end);
        }
        if cursor < self.project_length {
            gaps.push(ClockRange {
                start: cursor,
                end: self.project_length,
            });
        }
        gaps
    }
}

fn snap_local_time(time: i64, duration: i64, anchors: &[i64], threshold: i64) -> i64 {
    let t = time.clamp(0, duration.max(0));
    if let Some(&nearest) = anchors.iter().min_by_key(|&&v| v.abs_diff(t))
        && nearest.abs_diff(t) <= threshold.max(0) as u64
    {
        return nearest;
    }
    let step = FLICKS_PER_SECOND / 20;
    (t.saturating_add(step / 2) / step).saturating_mul(step)
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn snap_edit_time(time: i64, duration: i64, anchors: Vec<i64>, threshold: i64) -> i64 {
    snap_local_time(time, duration, &anchors, threshold)
}

impl ReviewClock {
    pub(super) fn interval_at(&self, edited: i64) -> Option<&SequenceInterval> {
        self.segments.get(
            self.segments
                .partition_point(|s| s.edited_offset + (s.end - s.start) <= edited),
        )
    }

    pub(super) fn last_interval(&self) -> Option<&SequenceInterval> {
        self.segments.last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn joints_exclusions_and_parked_end() {
        let clock = ReviewClock::new(
            ["a", "b", "c"]
                .map(|id| ClockSource {
                    id: id.into(),
                    duration: 10,
                })
                .to_vec(),
            ["a", "c"]
                .map(|id| KeptRecord {
                    source_id: id.into(),
                    start_flicks: 2,
                    end_flicks: 8,
                    instance_id: None,
                })
                .to_vec(),
            vec![KeptSplitRecord {
                source_id: "a".into(),
                at_flicks: 5,
            }],
        );
        assert_eq!(clock.intervals().len(), 3);
        assert_eq!(clock.original_time(6, false), 22);
        assert_eq!(clock.edited_time(16), 6);
        assert_eq!(clock.original_time(12, false), 28);
        assert_eq!(clock.original_time(12, true), 27);
        assert_eq!(
            clock
                .removed_ranges()
                .iter()
                .map(|r| (r.start, r.end))
                .collect::<Vec<_>>(),
            [(0, 2), (8, 22), (28, 30)]
        );
    }
}
