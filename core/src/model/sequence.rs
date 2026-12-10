//! Occurrence-aware sequence instances for non-chronological & replayed edits (T4).
//!
//! When `Project::sequence_instances` is empty (all legacy / chronological projects),
//! playback, captions, clock mapping, and export retain the exact chronological
//! `kept_ranges(sources, cuts)` projection.
//!
//! When non-empty, each `SequenceInstance` addresses a half-open `[start_flicks, end_flicks)`
//! slice of an existing `Source` in explicit edited order—allowing the same source interval
//! to appear multiple times (e.g., opening proof `A` and final proof `E` in `show_result_first`)
//! without copying source media, baking intermediate files, or mutating source order.
use super::{ModelError, SourceId, source::Source, transition::ClipTransition};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_SEQUENCE_INSTANCES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceInstance {
    pub id: String,
    pub source_id: SourceId,
    /// Half-open source interval `[start_flicks, end_flicks)` in integer flicks.
    pub start_flicks: i64,
    pub end_flicks: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl SequenceInstance {
    pub fn duration_flicks(&self) -> i64 {
        (self.end_flicks - self.start_flicks).max(0)
    }

    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("sequence instance id is invalid"));
        }
        let source = sources
            .iter()
            .find(|s| s.id == self.source_id)
            .ok_or(ModelError::Invalid("unknown sequence instance source"))?;
        if self.start_flicks < 0
            || self.end_flicks <= self.start_flicks
            || self.end_flicks > source.duration.0
        {
            return Err(ModelError::Invalid(
                "sequence instance range outside its source",
            ));
        }
        Ok(())
    }

    /// Adjust this instance's half-open `[start_flicks, end_flicks)` bounds without
    /// altering any other occurrence that references the same source.
    pub fn trim(
        &mut self,
        start_delta_flicks: i64,
        end_delta_flicks: i64,
        source_duration_flicks: i64,
    ) -> Result<(), ModelError> {
        let new_start = self
            .start_flicks
            .checked_add(start_delta_flicks)
            .ok_or(ModelError::Invalid("trim overflow"))?;
        let new_end = self
            .end_flicks
            .checked_add(end_delta_flicks)
            .ok_or(ModelError::Invalid("trim overflow"))?;
        if new_start < 0 || new_end <= new_start || new_end > source_duration_flicks {
            return Err(ModelError::Invalid("trimmed instance out of source bounds"));
        }
        self.start_flicks = new_start;
        self.end_flicks = new_end;
        Ok(())
    }
}

pub fn validate_sequence_instances(
    instances: &[SequenceInstance],
    sources: &[Source],
) -> Result<(), ModelError> {
    if instances.len() > MAX_SEQUENCE_INSTANCES {
        return Err(ModelError::Invalid("too many sequence instances"));
    }
    let mut ids = BTreeSet::new();
    for inst in instances {
        inst.validate(sources)?;
        if !ids.insert(inst.id.as_str()) {
            return Err(ModelError::Invalid("duplicate sequence instance id"));
        }
    }
    Ok(())
}

/// Recompute derived `seam_index` for instance-anchored transitions after instance reordering
/// or deletion, dropping transitions whose anchored instances are no longer adjacent.
pub fn recompute_instance_transition_seams(
    transitions: &mut Vec<ClipTransition>,
    instances: &[SequenceInstance],
) {
    if instances.is_empty() {
        return;
    }
    let mut kept = Vec::with_capacity(transitions.len());
    for mut tr in transitions.drain(..) {
        match (
            tr.left_instance_id.as_deref(),
            tr.right_instance_id.as_deref(),
        ) {
            (Some(left), Some(right)) => {
                if let Some(seam) = instances
                    .windows(2)
                    .position(|pair| pair[0].id == left && pair[1].id == right)
                {
                    tr.seam_index = seam as u32;
                    kept.push(tr);
                }
            }
            _ => {
                if (tr.seam_index as usize) + 1 < instances.len() {
                    kept.push(tr);
                }
            }
        }
    }
    kept.sort_by_key(|t| t.seam_index);
    kept.dedup_by_key(|t| t.seam_index);
    *transitions = kept;
}
