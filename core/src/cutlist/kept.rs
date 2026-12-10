use super::{CutError, CutList};
use crate::model::{SourceId, project::Project, source::Source};
use crate::time::{Time, TimeRange};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptRange {
    pub source_id: SourceId,
    pub range: TimeRange,
    /// Present when projected from an occurrence-aware `SequenceInstance` (T4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
}

/// Preview and export consume this same complement, in current source order.
pub fn kept_ranges(sources: &[Source], cuts: &CutList) -> Result<Vec<KeptRange>, CutError> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, source) in sources.iter().enumerate() {
        if source.order as usize != index
            || !seen.insert(source.id)
            || cuts.source_duration(source.id) != Some(source.duration)
        {
            return Err(CutError::Invalid(
                "sources must match cut list and be ordered from zero",
            ));
        }
        if cuts.excluded_sources().contains(&source.id) {
            continue;
        }
        let mut start = Time::ZERO;
        for cut in cuts
            .for_source(source.id)
            .iter()
            .filter(|cut| cut.removes_footage())
        {
            if start < cut.range.start() {
                result.push(KeptRange {
                    source_id: source.id,
                    range: TimeRange::new(start, cut.range.start())
                        .map_err(|_| CutError::OutOfBounds)?,
                    instance_id: None,
                });
            }
            start = cut.range.end();
        }
        if start < source.duration {
            result.push(KeptRange {
                source_id: source.id,
                range: TimeRange::new(start, source.duration).map_err(|_| CutError::OutOfBounds)?,
                instance_id: None,
            });
        }
    }
    Ok(result)
}

/// Occurrence-aware kept-range projection for a `Project` (T4).
///
/// - Legacy / chronological projects (`project.sequence_instances.is_empty()`):
///   delegates verbatim to `kept_ranges(project.sources(), cuts)`.
/// - Occurrence-aware projects: walks `project.sequence_instances` in sequence order,
///   subtracting any active removing cuts inside each instance's `[start_flicks, end_flicks)`
///   without duplicating media or mutating global source order.
pub fn kept_ranges_for_project(
    project: &Project,
    cuts: &CutList,
) -> Result<Vec<KeptRange>, CutError> {
    let sources = project.sources();
    if project.sequence_instances.is_empty() {
        return kept_ranges(sources, cuts);
    }
    let mut by_id = BTreeMap::new();
    for (index, source) in sources.iter().enumerate() {
        if source.order as usize != index
            || by_id.insert(source.id, source).is_some()
            || cuts.source_duration(source.id) != Some(source.duration)
        {
            return Err(CutError::Invalid(
                "sources must match cut list and be ordered from zero",
            ));
        }
    }

    let mut result = Vec::new();
    for inst in &project.sequence_instances {
        let Some(source) = by_id.get(&inst.source_id) else {
            return Err(CutError::NotFound);
        };
        if cuts.excluded_sources().contains(&inst.source_id) {
            continue;
        }
        if inst.start_flicks < 0
            || inst.end_flicks <= inst.start_flicks
            || inst.end_flicks > source.duration.0
        {
            return Err(CutError::OutOfBounds);
        }
        let mut cursor = Time(inst.start_flicks);
        let limit = Time(inst.end_flicks);
        for cut in cuts
            .for_source(inst.source_id)
            .iter()
            .filter(|cut| cut.removes_footage())
        {
            if cut.range.end() <= cursor {
                continue;
            }
            if cut.range.start() >= limit {
                break;
            }
            let cut_start = cut.range.start().max(cursor);
            if cursor < cut_start {
                result.push(KeptRange {
                    source_id: inst.source_id,
                    range: TimeRange::new(cursor, cut_start).map_err(|_| CutError::OutOfBounds)?,
                    instance_id: Some(inst.id.clone()),
                });
            }
            cursor = cursor.max(cut.range.end().min(limit));
        }
        if cursor < limit {
            result.push(KeptRange {
                source_id: inst.source_id,
                range: TimeRange::new(cursor, limit).map_err(|_| CutError::OutOfBounds)?,
                instance_id: Some(inst.id.clone()),
            });
        }
    }
    Ok(result)
}

/// How two adjacent playable clip segments meet on the edited timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeamKind {
    /// Separated by an approved cut, source boundary, or sequence instance boundary.
    Cut,
    /// Subdivided cleanly in place by a blade split (`split_clip`) with no cut gap.
    Split,
}

/// One playable clip segment on the edited timeline, incorporating both cuts and blade splits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayableSegment {
    pub range: KeptRange,
    /// Seam kind joining the previous playable segment to this segment (`None` for segment 0).
    pub preceding_seam_kind: Option<SeamKind>,
}

/// Derive all playable clip segments by subdividing `kept_ranges_for_project` at every blade split
/// (`cuts.kept_splits()`). Matches Studio's `ImportStore.subdivideKept` / `editedSegments` 1-to-1.
pub fn playable_segments_for_project(
    project: &Project,
    cuts: &CutList,
) -> Result<Vec<PlayableSegment>, CutError> {
    let kept = kept_ranges_for_project(project, cuts)?;
    let splits = cuts.kept_splits();
    if splits.is_empty() {
        return Ok(kept
            .into_iter()
            .enumerate()
            .map(|(idx, range)| PlayableSegment {
                range,
                preceding_seam_kind: if idx == 0 { None } else { Some(SeamKind::Cut) },
            })
            .collect());
    }

    let mut splits_by_source: BTreeMap<SourceId, Vec<Time>> = BTreeMap::new();
    for &(sid, at) in splits {
        splits_by_source.entry(sid).or_default().push(at);
    }
    for pts in splits_by_source.values_mut() {
        pts.sort();
        pts.dedup();
    }

    let mut out = Vec::with_capacity(kept.len() + splits.len());
    for span in kept {
        let Some(pts) = splits_by_source.get(&span.source_id) else {
            let seam = if out.is_empty() {
                None
            } else {
                Some(SeamKind::Cut)
            };
            out.push(PlayableSegment {
                range: span,
                preceding_seam_kind: seam,
            });
            continue;
        };

        let mut cursor = span.range.start();
        let mut first_sub = true;
        for &pt in pts {
            if pt <= cursor || pt >= span.range.end() {
                continue;
            }
            let seam = if out.is_empty() {
                None
            } else if first_sub {
                Some(SeamKind::Cut)
            } else {
                Some(SeamKind::Split)
            };
            out.push(PlayableSegment {
                range: KeptRange {
                    source_id: span.source_id,
                    range: TimeRange::new(cursor, pt).map_err(|_| CutError::OutOfBounds)?,
                    instance_id: span.instance_id.clone(),
                },
                preceding_seam_kind: seam,
            });
            cursor = pt;
            first_sub = false;
        }
        if cursor < span.range.end() {
            let seam = if out.is_empty() {
                None
            } else if first_sub {
                Some(SeamKind::Cut)
            } else {
                Some(SeamKind::Split)
            };
            out.push(PlayableSegment {
                range: KeptRange {
                    source_id: span.source_id,
                    range: TimeRange::new(cursor, span.range.end())
                        .map_err(|_| CutError::OutOfBounds)?,
                    instance_id: span.instance_id.clone(),
                },
                preceding_seam_kind: seam,
            });
        }
    }
    Ok(out)
}

/// One playable clip positioned on both the pre-`xfade` edited clock and the true post-`xfade` rendered clock.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedSegment {
    pub index: usize,
    pub source_id: SourceId,
    pub instance_id: Option<String>,
    pub source_start_flicks: i64,
    pub source_end_flicks: i64,
    pub raw_start_ms: f64,
    pub raw_end_ms: f64,
    pub rendered_start_ms: f64,
    pub rendered_end_ms: f64,
    pub preceding_seam_kind: Option<SeamKind>,
    pub incoming_overlap_ms: f64,
}

/// One playable clip seam (either `cut` or `split`) resolved on the unified post-`xfade` clock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedSeam {
    pub seam_index: u32,
    pub seam_kind: SeamKind,
    pub left_source_id: String,
    pub right_source_id: String,
    pub left_source_end_ms: f64,
    pub right_source_start_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transition_id: Option<String>,
    /// Transition kind ID (e.g. `"zoom_in"`) or `"none"` when no transition is placed on this seam.
    pub kind: String,
    pub requested_duration_ms: u32,
    pub effective_duration_ms: u32,
    /// Exact start timestamp (ms) of the transition overlap (or cut point when `effective_duration_ms == 0`)
    /// on the post-`xfade` rendered timeline.
    pub xfade_offset_ms: f64,
}

/// Unified post-`xfade` timeline clock shared across transitions, summary, storyboard, frames, transcript, and audio.
#[derive(Clone, Debug)]
pub struct RenderedTimelineClock {
    pub segments: Vec<RenderedSegment>,
    pub seams: Vec<RenderedSeam>,
    pub edited_duration_ms: f64,
    pub rendered_duration_ms: f64,
    pub speed_segments: Vec<crate::model::speed::ClipSpeedSegment>,
}

impl RenderedTimelineClock {
    pub fn build(project: &Project, cuts: &CutList) -> Result<Self, CutError> {
        use crate::model::slate::{FreezeFramePosition, SlatePosition};
        use crate::model::transition::resolve_effective_transitions;
        use crate::time::FLICKS_PER_SECOND;

        let playable = playable_segments_for_project(project, cuts)?;
        let flicks_to_ms = |f: i64| (f as f64) * 1000.0 / (FLICKS_PER_SECOND as f64);
        let ms_to_flicks =
            |ms: i64| (ms as f64 * (FLICKS_PER_SECOND as f64) / 1000.0).round() as i64;
        let fallback_sid = project.sources().first().map(|s| s.id).unwrap_or_default();

        struct RawTimelineItem {
            source_id: SourceId,
            display_id: String,
            instance_id: Option<String>,
            source_start_flicks: i64,
            source_end_flicks: i64,
            dur_ms: f64,
            seam_kind_before: SeamKind,
            is_video_clip: bool,
        }

        let mut items: Vec<RawTimelineItem> = Vec::with_capacity(
            playable.len() + project.freeze_frames.len() + project.slate_clips.len(),
        );

        // 1. Intro slates (`SlatePosition::Start`)
        for slate in project
            .slate_clips
            .iter()
            .filter(|s| s.position == SlatePosition::Start)
        {
            items.push(RawTimelineItem {
                source_id: fallback_sid,
                display_id: format!("slate:{}", slate.id),
                instance_id: None,
                source_start_flicks: 0,
                source_end_flicks: 0,
                dur_ms: f64::from(slate.duration_ms),
                seam_kind_before: SeamKind::Cut,
                is_video_clip: false,
            });
        }

        // 2. Playable video segments (subdivided by cuts, blade splits, and inline freeze holds)
        let inline_freezes: Vec<&crate::model::slate::FreezeFrameHold> = project
            .freeze_frames
            .iter()
            .filter(|f| f.position == FreezeFramePosition::Inline)
            .collect();

        for seg in &playable {
            let sid_str = seg.range.source_id.as_uuid().to_string();
            let s0 = seg.range.range.start().0;
            let s1 = seg.range.range.end().0;
            let mut matching: Vec<&crate::model::slate::FreezeFrameHold> = inline_freezes
                .iter()
                .copied()
                .filter(|f| {
                    let at_f = ms_to_flicks(f.at_ms);
                    f.source_id == sid_str && at_f >= s0 && at_f <= s1
                })
                .collect();
            matching.sort_by_key(|f| f.at_ms);

            if matching.is_empty() {
                let adj_ms = crate::model::speed::speed_adjusted_duration_ms(
                    &sid_str,
                    s0,
                    s1,
                    &project.speed_segments,
                )
                .max(0.0);
                items.push(RawTimelineItem {
                    source_id: seg.range.source_id,
                    display_id: sid_str,
                    instance_id: seg.range.instance_id.clone(),
                    source_start_flicks: s0,
                    source_end_flicks: s1,
                    dur_ms: adj_ms,
                    seam_kind_before: seg.preceding_seam_kind.unwrap_or(SeamKind::Cut),
                    is_video_clip: true,
                });
            } else {
                let mut cursor = s0;
                let mut first_part = true;
                for f in matching {
                    let at_f = ms_to_flicks(f.at_ms).clamp(cursor, s1);
                    if at_f > cursor {
                        let part_ms = crate::model::speed::speed_adjusted_duration_ms(
                            &sid_str,
                            cursor,
                            at_f,
                            &project.speed_segments,
                        )
                        .max(0.0);
                        items.push(RawTimelineItem {
                            source_id: seg.range.source_id,
                            display_id: sid_str.clone(),
                            instance_id: seg.range.instance_id.clone(),
                            source_start_flicks: cursor,
                            source_end_flicks: at_f,
                            dur_ms: part_ms,
                            seam_kind_before: if first_part {
                                seg.preceding_seam_kind.unwrap_or(SeamKind::Cut)
                            } else {
                                SeamKind::Cut
                            },
                            is_video_clip: true,
                        });
                    }
                    items.push(RawTimelineItem {
                        source_id: seg.range.source_id,
                        display_id: format!("freeze:{}", f.id),
                        instance_id: None,
                        source_start_flicks: at_f,
                        source_end_flicks: at_f,
                        dur_ms: f64::from(f.duration_ms),
                        seam_kind_before: SeamKind::Cut,
                        is_video_clip: false,
                    });
                    cursor = at_f;
                    first_part = false;
                }
                if cursor < s1 {
                    let tail_ms = crate::model::speed::speed_adjusted_duration_ms(
                        &sid_str,
                        cursor,
                        s1,
                        &project.speed_segments,
                    )
                    .max(0.0);
                    items.push(RawTimelineItem {
                        source_id: seg.range.source_id,
                        display_id: sid_str,
                        instance_id: seg.range.instance_id.clone(),
                        source_start_flicks: cursor,
                        source_end_flicks: s1,
                        dur_ms: tail_ms,
                        seam_kind_before: SeamKind::Cut,
                        is_video_clip: true,
                    });
                }
            }
        }

        // 3. Outro freeze-frame holds (`FreezeFramePosition::End`)
        for freeze in project
            .freeze_frames
            .iter()
            .filter(|f| f.position == FreezeFramePosition::End)
        {
            let sid = uuid::Uuid::parse_str(&freeze.source_id)
                .ok()
                .and_then(|u| SourceId::try_from(u).ok())
                .unwrap_or(fallback_sid);
            let at_f = ms_to_flicks(freeze.at_ms);
            items.push(RawTimelineItem {
                source_id: sid,
                display_id: format!("freeze:{}", freeze.id),
                instance_id: None,
                source_start_flicks: at_f,
                source_end_flicks: at_f,
                dur_ms: f64::from(freeze.duration_ms),
                seam_kind_before: SeamKind::Cut,
                is_video_clip: false,
            });
        }

        // 4. Outro slates (`SlatePosition::End`)
        for slate in project
            .slate_clips
            .iter()
            .filter(|s| s.position == SlatePosition::End)
        {
            items.push(RawTimelineItem {
                source_id: fallback_sid,
                display_id: format!("slate:{}", slate.id),
                instance_id: None,
                source_start_flicks: 0,
                source_end_flicks: 0,
                dur_ms: f64::from(slate.duration_ms),
                seam_kind_before: SeamKind::Cut,
                is_video_clip: false,
            });
        }

        let durations_ms_i64: Vec<i64> = items
            .iter()
            .map(|item| item.dur_ms.round() as i64)
            .collect();
        let resolved_transitions =
            resolve_effective_transitions(&durations_ms_i64, &project.transitions);

        let mut segments = Vec::with_capacity(items.len());
        let mut seams = Vec::with_capacity(items.len().saturating_sub(1));
        let mut raw_cursor_ms = 0.0_f64;
        let mut rendered_cursor_ms = 0.0_f64;

        for (idx, item) in items.iter().enumerate() {
            let dur_ms = item.dur_ms.max(0.0);
            let mut incoming_overlap_ms = 0.0_f64;

            if idx > 0 {
                let seam_idx = (idx - 1) as u32;
                let prev = &items[idx - 1];
                let seam_kind = item.seam_kind_before;
                let configured = project
                    .transitions
                    .iter()
                    .find(|t| t.seam_index == seam_idx);
                let resolved = resolved_transitions
                    .iter()
                    .find(|r| r.seam_index == seam_idx);

                let eff_ms = resolved.map(|r| r.effective_duration_ms).unwrap_or(0);
                let eff_f64 = f64::from(eff_ms);
                let xfade_offset_ms = (rendered_cursor_ms - eff_f64).max(0.0);

                seams.push(RenderedSeam {
                    seam_index: seam_idx,
                    seam_kind,
                    left_source_id: prev.display_id.clone(),
                    right_source_id: item.display_id.clone(),
                    left_source_end_ms: (flicks_to_ms(prev.source_end_flicks) * 100.0).round()
                        / 100.0,
                    right_source_start_ms: (flicks_to_ms(item.source_start_flicks) * 100.0).round()
                        / 100.0,
                    transition_id: configured.map(|t| t.id.clone()),
                    kind: configured
                        .map(|t| t.kind.id().to_string())
                        .unwrap_or_else(|| "none".into()),
                    requested_duration_ms: configured.map(|t| t.duration_ms).unwrap_or(0),
                    effective_duration_ms: eff_ms,
                    xfade_offset_ms: (xfade_offset_ms * 100.0).round() / 100.0,
                });

                rendered_cursor_ms = xfade_offset_ms;
                incoming_overlap_ms = eff_f64;
            }

            let raw_start_ms = raw_cursor_ms;
            let raw_end_ms = raw_cursor_ms + dur_ms;
            let rendered_start_ms = rendered_cursor_ms;
            let rendered_end_ms = rendered_cursor_ms + dur_ms;

            let _ = item.is_video_clip;
            segments.push(RenderedSegment {
                index: idx,
                source_id: item.source_id,
                instance_id: item.instance_id.clone(),
                source_start_flicks: item.source_start_flicks,
                source_end_flicks: item.source_end_flicks,
                raw_start_ms,
                raw_end_ms,
                rendered_start_ms,
                rendered_end_ms,
                preceding_seam_kind: if idx == 0 {
                    None
                } else {
                    Some(item.seam_kind_before)
                },
                incoming_overlap_ms,
            });

            raw_cursor_ms = raw_end_ms;
            rendered_cursor_ms = rendered_end_ms;
        }

        Ok(Self {
            segments,
            seams,
            edited_duration_ms: raw_cursor_ms,
            rendered_duration_ms: rendered_cursor_ms,
            speed_segments: project.speed_segments.clone(),
        })
    }

    /// Map a timestamp on the true post-`xfade` rendered timeline to `(SourceId, source Time)`.
    pub fn rendered_to_source(&self, rendered_ms: f64) -> Option<(SourceId, Time)> {
        use crate::time::FLICKS_PER_SECOND;
        if self.segments.is_empty() {
            return None;
        }
        let t = rendered_ms.clamp(0.0, self.rendered_duration_ms);
        let mut chosen = &self.segments[0];
        for seg in &self.segments {
            let handoff_ms = seg.rendered_start_ms + seg.incoming_overlap_ms * 0.5;
            if t >= handoff_ms || seg.index == 0 {
                chosen = seg;
            } else {
                break;
            }
        }
        let mut rem_ms = (t - chosen.rendered_start_ms).max(0.0);
        if chosen.source_end_flicks <= chosen.source_start_flicks {
            return Some((chosen.source_id, Time(chosen.source_start_flicks)));
        }
        let sid_str = chosen.source_id.as_uuid().to_string();
        let spans = crate::model::speed::partition_speed_spans(
            &sid_str,
            chosen.source_start_flicks,
            chosen.source_end_flicks,
            &self.speed_segments,
        );
        for (idx, sp) in spans.iter().enumerate() {
            let span_rendered_ms = sp.rendered_duration_sec() * 1000.0;
            let is_last = idx + 1 == spans.len();
            if rem_ms <= span_rendered_ms || is_last {
                let consumed_ms = rem_ms.clamp(0.0, span_rendered_ms);
                let src_delta_flicks =
                    (consumed_ms * sp.rate * (FLICKS_PER_SECOND as f64) / 1000.0).round() as i64;
                let src_flicks =
                    (sp.start_flicks + src_delta_flicks).clamp(sp.start_flicks, sp.end_flicks);
                return Some((chosen.source_id, Time(src_flicks)));
            }
            rem_ms -= span_rendered_ms;
        }
        Some((chosen.source_id, Time(chosen.source_end_flicks)))
    }

    /// Map a source timestamp inside a kept playable segment onto the post-`xfade` rendered clock (ms).
    pub fn source_to_rendered(&self, source_id: SourceId, source_time: Time) -> Option<f64> {
        let f = source_time.0;
        let seg = self
            .segments
            .iter()
            .find(|s| {
                s.source_id == source_id
                    && s.source_end_flicks > s.source_start_flicks
                    && f >= s.source_start_flicks
                    && f <= s.source_end_flicks
            })
            .or_else(|| {
                self.segments.iter().find(|s| {
                    s.source_id == source_id
                        && f >= s.source_start_flicks
                        && f <= s.source_end_flicks
                })
            })?;
        let sid_str = source_id.as_uuid().to_string();
        let offset_ms = if f > seg.source_start_flicks {
            crate::model::speed::speed_adjusted_duration_ms(
                &sid_str,
                seg.source_start_flicks,
                f,
                &self.speed_segments,
            )
            .max(0.0)
        } else {
            0.0
        };
        Some(seg.rendered_start_ms + offset_ms)
    }

    /// Returns the rendered start offset (in milliseconds) where primary video footage begins
    /// after any `SlatePosition::Start` intro slates (`0.0` when no intro slates exist).
    pub fn video_body_start_ms(&self, project: &Project) -> f64 {
        use crate::model::slate::SlatePosition;
        let start_slate_count = project
            .slate_clips
            .iter()
            .filter(|s| s.position == SlatePosition::Start)
            .count();
        if start_slate_count == 0 {
            0.0
        } else {
            self.segments
                .get(start_slate_count)
                .map_or(self.rendered_duration_ms, |seg| seg.rendered_start_ms)
                .max(0.0)
        }
    }

    /// Maps a source timestamp `t_sec` belonging to a span with midpoint `owner_mid_sec` onto
    /// the post-`xfade` rendered timeline (ms), disambiguating blade-split transition boundaries
    /// (`seg_a.source_end == seg_b.source_start`) by picking the segment containing `owner_mid_sec`.
    pub fn source_to_rendered_for_span(
        &self,
        source_id: SourceId,
        t_sec: f64,
        owner_mid_sec: f64,
    ) -> f64 {
        use crate::time::FLICKS_PER_SECOND;
        let t_flicks = (t_sec * (FLICKS_PER_SECOND as f64)).round() as i64;
        let mid_flicks = (owner_mid_sec * (FLICKS_PER_SECOND as f64)).round() as i64;
        if let Some(seg) = self
            .segments
            .iter()
            .find(|s| {
                s.source_id == source_id
                    && s.source_end_flicks > s.source_start_flicks
                    && mid_flicks >= s.source_start_flicks
                    && mid_flicks < s.source_end_flicks
                    && t_flicks >= s.source_start_flicks
                    && t_flicks <= s.source_end_flicks
            })
            .or_else(|| {
                self.segments.iter().find(|s| {
                    s.source_id == source_id
                        && s.source_end_flicks > s.source_start_flicks
                        && t_flicks >= s.source_start_flicks
                        && t_flicks <= s.source_end_flicks
                })
            })
        {
            let sid_str = source_id.as_uuid().to_string();
            let offset_ms = if t_flicks > seg.source_start_flicks {
                crate::model::speed::speed_adjusted_duration_ms(
                    &sid_str,
                    seg.source_start_flicks,
                    t_flicks,
                    &self.speed_segments,
                )
                .max(0.0)
            } else {
                0.0
            };
            return seg.rendered_start_ms + offset_ms;
        }
        self.source_to_rendered_nearest(source_id, Time(t_flicks))
    }

    /// Project any source timestamp (even inside a cut) onto the nearest post-`xfade` rendered timestamp (ms).
    pub fn source_to_rendered_nearest(&self, source_id: SourceId, source_time: Time) -> f64 {
        if let Some(exact) = self.source_to_rendered(source_id, source_time) {
            return exact;
        }
        let f = source_time.0;
        for seg in &self.segments {
            if seg.source_id == source_id && f < seg.source_start_flicks {
                return seg.rendered_start_ms;
            }
        }
        if let Some(last_for_src) = self
            .segments
            .iter()
            .rev()
            .find(|s| s.source_id == source_id)
        {
            return last_for_src.rendered_end_ms;
        }
        self.rendered_duration_ms
    }

    /// Map an edited/rendered `[edit_start_ms, edit_end_ms]` span onto `(SourceId, source_start_flicks, source_end_flicks)`.
    ///
    /// - Accounts for start slates, speed segments, and post-`xfade` overlap offsets.
    /// - When `[edit_start_ms, edit_end_ms]` spans across an internal cut seam within the same `SourceId`,
    ///   maps the start inside the first overlapping kept segment and the end inside the last overlapping
    ///   kept segment so ease-in/ease-out align to the edited boundaries without jumping across the cut.
    /// - Rejects ranges that fall completely outside playable video segments.
    pub fn rendered_range_to_source_flicks(
        &self,
        edit_start_ms: f64,
        edit_end_ms: f64,
        filter_source: Option<SourceId>,
    ) -> Result<(SourceId, i64, i64), String> {
        use crate::time::FLICKS_PER_SECOND;
        if !edit_start_ms.is_finite()
            || !edit_end_ms.is_finite()
            || edit_start_ms < 0.0
            || edit_end_ms <= edit_start_ms
        {
            return Err("Edited range requires finite `endMs > startMs >= 0`.".into());
        }
        let overlapping: Vec<&RenderedSegment> = self
            .segments
            .iter()
            .filter(|seg| {
                seg.source_end_flicks > seg.source_start_flicks
                    && filter_source.is_none_or(|sid| seg.source_id == sid)
                    && seg.rendered_end_ms > edit_start_ms + 0.5
                    && seg.rendered_start_ms < edit_end_ms - 0.5
            })
            .collect();
        if overlapping.is_empty() {
            return Err(format!(
                "Edited range [{edit_start_ms:.0}ms, {edit_end_ms:.0}ms] falls outside playable edited clips (edited timeline is 0..{:.0}ms).",
                self.rendered_duration_ms
            ));
        }

        let target_sid = if overlapping
            .iter()
            .all(|s| s.source_id == overlapping[0].source_id)
        {
            overlapping[0].source_id
        } else {
            let mut by_sid: std::collections::BTreeMap<SourceId, f64> =
                std::collections::BTreeMap::new();
            for seg in &overlapping {
                let ov = (seg.rendered_end_ms.min(edit_end_ms)
                    - seg.rendered_start_ms.max(edit_start_ms))
                .max(0.0);
                *by_sid.entry(seg.source_id).or_default() += ov;
            }
            by_sid
                .into_iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(sid, _)| sid)
                .unwrap_or(overlapping[0].source_id)
        };

        let first_seg = overlapping
            .iter()
            .copied()
            .find(|s| s.source_id == target_sid)
            .unwrap();
        let last_seg = overlapping
            .iter()
            .rev()
            .copied()
            .find(|s| s.source_id == target_sid)
            .unwrap();

        let map_in_seg = |seg: &RenderedSegment, rendered_t_ms: f64| -> i64 {
            let clamped_t = rendered_t_ms.clamp(seg.rendered_start_ms, seg.rendered_end_ms);
            let mut rem_ms = (clamped_t - seg.rendered_start_ms).max(0.0);
            let sid_str = seg.source_id.as_uuid().to_string();
            let spans = crate::model::speed::partition_speed_spans(
                &sid_str,
                seg.source_start_flicks,
                seg.source_end_flicks,
                &self.speed_segments,
            );
            for (idx, sp) in spans.iter().enumerate() {
                let span_rendered_ms = sp.rendered_duration_sec() * 1000.0;
                let is_last = idx + 1 == spans.len();
                if rem_ms <= span_rendered_ms || is_last {
                    let consumed_ms = rem_ms.clamp(0.0, span_rendered_ms);
                    let src_delta = (consumed_ms * sp.rate * (FLICKS_PER_SECOND as f64) / 1000.0)
                        .round() as i64;
                    return (sp.start_flicks + src_delta).clamp(sp.start_flicks, sp.end_flicks);
                }
                rem_ms -= span_rendered_ms;
            }
            seg.source_end_flicks
        };

        let s0 = map_in_seg(first_seg, edit_start_ms);
        let mut s1 = map_in_seg(last_seg, edit_end_ms);
        if s1 <= s0 {
            s1 = (s0 + (FLICKS_PER_SECOND / 30).max(1)).min(last_seg.source_end_flicks);
        }
        if s1 <= s0 {
            return Err(format!(
                "Edited range [{edit_start_ms:.0}ms, {edit_end_ms:.0}ms] collapsed to an empty source span."
            ));
        }
        Ok((target_sid, s0, s1))
    }
}
