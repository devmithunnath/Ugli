//! Authoritative cut invariants. These operations will be invoked by the state actor.
//! Explicit mutations are user operations. Automatic additions protect Accepted,
//! restored, locked and manually trimmed ranges (D08). History reservations are
//! a later command-layer concern; callers must also reserve redo targets (D17).

pub mod clock;
pub mod kept;
pub mod mapping;
pub mod resize;
pub mod trim;
use crate::model::{
    CutId, SourceId,
    cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
    source::Source,
};
use crate::time::{Time, TimeRange};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum CutError {
    #[error("unknown source or cut")]
    NotFound,
    #[error("cut is locked; unlock it first")]
    Locked,
    #[error("cut range extends beyond its source")]
    OutOfBounds,
    #[error("cut ID has already been used")]
    ReusedId,
    #[error("range overlaps another cut")]
    Overlap,
    #[error("invalid cut list: {0}")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "CutListData")]
pub struct CutList {
    source_durations: BTreeMap<SourceId, Time>,
    cuts: BTreeMap<SourceId, Vec<Cut>>,
    // Retired and discarded IDs remain reserved, including across serialization.
    seen_ids: BTreeSet<CutId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    excluded_sources: BTreeSet<SourceId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    kept_splits: BTreeSet<(SourceId, Time)>,
}
#[derive(Deserialize)]
struct CutListData {
    source_durations: BTreeMap<SourceId, Time>,
    cuts: BTreeMap<SourceId, Vec<Cut>>,
    seen_ids: BTreeSet<CutId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    excluded_sources: BTreeSet<SourceId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    kept_splits: BTreeSet<(SourceId, Time)>,
}
impl TryFrom<CutListData> for CutList {
    type Error = CutError;
    fn try_from(mut data: CutListData) -> Result<Self, Self::Error> {
        // Older agent range edits carried this exact receipt but used the manual origin.
        for cut in data.cuts.values_mut().flatten() {
            if cut.origin == CutOrigin::User
                && cut.user_edited
                && cut.prompt_version.as_deref() == Some("Agent")
            {
                cut.origin = CutOrigin::Ai;
            }
        }
        let result = Self {
            source_durations: data.source_durations,
            cuts: data.cuts,
            seen_ids: data.seen_ids,
            excluded_sources: data.excluded_sources,
            kept_splits: data.kept_splits,
        };
        result.validate()?;
        Ok(result)
    }
}
impl CutList {
    pub fn new(sources: &[Source]) -> Result<Self, CutError> {
        let mut source_durations = BTreeMap::new();
        for source in sources {
            source
                .validate()
                .map_err(|_| CutError::Invalid("invalid source"))?;
            if source_durations
                .insert(source.id, source.duration)
                .is_some()
            {
                return Err(CutError::Invalid("duplicate source"));
            }
        }
        Ok(Self {
            source_durations,
            cuts: BTreeMap::new(),
            seen_ids: BTreeSet::new(),
            excluded_sources: BTreeSet::new(),
            kept_splits: BTreeSet::new(),
        })
    }
    pub fn add_source(&mut self, source: &Source) -> Result<(), CutError> {
        source
            .validate()
            .map_err(|_| CutError::Invalid("invalid source"))?;
        if self.source_durations.contains_key(&source.id) {
            return Err(CutError::Invalid("duplicate source"));
        }
        self.source_durations.insert(source.id, source.duration);
        Ok(())
    }
    pub(crate) fn extend_source(&mut self, id: SourceId, duration: Time) {
        let end = self.source_durations.get_mut(&id).expect("known source");
        debug_assert!(duration > *end);
        *end = duration;
    }
    pub fn validate_sources(&self, sources: &[Source]) -> Result<(), CutError> {
        self.validate()?;
        if self.source_durations.len() != sources.len()
            || sources
                .iter()
                .any(|s| self.source_duration(s.id) != Some(s.duration))
        {
            return Err(CutError::Invalid("cut sources do not match project"));
        }
        Ok(())
    }
    pub fn kept_splits(&self) -> &BTreeSet<(SourceId, Time)> {
        &self.kept_splits
    }
    pub(crate) fn set_kept_split(
        &mut self,
        source: SourceId,
        at: Time,
        present: bool,
    ) -> Result<(), CutError> {
        let duration = self.source_duration(source).ok_or(CutError::NotFound)?;
        if at <= Time::ZERO || at >= duration {
            return Err(CutError::OutOfBounds);
        }
        let changed = if present {
            self.kept_splits.insert((source, at))
        } else {
            self.kept_splits.remove(&(source, at))
        };
        if !changed {
            return Err(CutError::Invalid("stale clip split"));
        }
        Ok(())
    }
    pub fn excluded_sources(&self) -> &BTreeSet<SourceId> {
        &self.excluded_sources
    }
    pub fn set_source_included(&mut self, id: SourceId, included: bool) -> Result<bool, CutError> {
        if !self.source_durations.contains_key(&id) {
            return Err(CutError::NotFound);
        }
        Ok(if included {
            self.excluded_sources.remove(&id)
        } else {
            self.excluded_sources.insert(id)
        })
    }
    pub fn source_duration(&self, source: SourceId) -> Option<Time> {
        self.source_durations.get(&source).copied()
    }
    pub fn for_source(&self, source: SourceId) -> &[Cut] {
        self.cuts.get(&source).map(Vec::as_slice).unwrap_or(&[])
    }
    pub fn get(&self, id: CutId) -> Option<&Cut> {
        self.cuts.values().flatten().find(|c| c.id == id)
    }
    pub fn all(&self) -> impl Iterator<Item = &Cut> {
        self.cuts.values().flatten()
    }
    pub fn find_by_range(&self, source: SourceId, range: TimeRange) -> Vec<&Cut> {
        self.for_source(source)
            .iter()
            .filter(|c| c.range.overlaps(range))
            .collect()
    }
    pub fn list_by_reason(&self, reason: CutReason) -> Vec<&Cut> {
        self.cuts
            .values()
            .flatten()
            .filter(|c| c.reason == reason)
            .collect()
    }
    fn check_range(&self, source: SourceId, range: TimeRange) -> Result<(), CutError> {
        let duration = self.source_duration(source).ok_or(CutError::NotFound)?;
        if range.end() > duration {
            return Err(CutError::OutOfBounds);
        }
        Ok(())
    }
    /// Inserts a fresh proposal. Overlaps merge deterministically; protected
    /// regions split/clip the proposal. All validation precedes any mutation.
    pub fn add(&mut self, proposal: Cut) -> Result<Vec<CutId>, CutError> {
        self.check_range(proposal.source_id, proposal.range)?;
        if let Some(context) = &proposal.retained_context {
            self.check_range(context.source_id, context.range)?;
        }
        if self.seen_ids.contains(&proposal.id) {
            return Err(CutError::ReusedId);
        }
        let valid_new = proposal.status == CutStatus::Proposed
            || (proposal.status == CutStatus::Approved && proposal.auto_approved);
        if !valid_new || proposal.locked || proposal.user_edited {
            return Err(CutError::Invalid(
                "new cuts must be unlocked, unedited proposals",
            ));
        }
        let mut segments = vec![proposal.range];
        for existing in self
            .for_source(proposal.source_id)
            .iter()
            .filter(|cut| cut.is_protected())
        {
            segments = segments
                .into_iter()
                .flat_map(|range| range.subtract(existing.range))
                .collect();
        }
        self.seen_ids.insert(proposal.id);
        let cuts = self.cuts.entry(proposal.source_id).or_default();
        let mut changed = Vec::new();
        for (index, range) in segments.into_iter().enumerate() {
            let overlaps: Vec<_> = cuts
                .iter()
                .filter(|c| c.range.overlaps(range))
                .cloned()
                .collect();
            let mut merged = proposal.clone();
            merged.range = range;
            // The existing earliest cut identity wins; all other IDs stay retired.
            if let Some(first) = overlaps.first() {
                merged.id = first.id;
                if first.status == CutStatus::Approved && first.auto_approved {
                    merged.status = CutStatus::Approved;
                    merged.auto_approved = true;
                }
            } else if index > 0 {
                loop {
                    merged.id = CutId::new();
                    if self.seen_ids.insert(merged.id) {
                        break;
                    }
                }
            }
            let mut any_auto_approved =
                merged.status == CutStatus::Approved && merged.auto_approved;
            for existing in &overlaps {
                debug_assert!(!existing.is_protected());
                merged.range = merged.range.union(existing.range);
                if existing.status == CutStatus::Approved && existing.auto_approved {
                    any_auto_approved = true;
                }
                if existing.reason >= merged.reason {
                    merged.reason = existing.reason;
                    merged.origin = existing.origin;
                    merged.note = existing.note.clone();
                    merged.prompt_version = existing.prompt_version.clone();
                    merged.retained_context = existing.retained_context.clone();
                }
                if existing.confidence == Confidence::Sure {
                    merged.confidence = Confidence::Sure;
                }
            }
            // D19: an acoustic pause's certainty cannot establish that a local
            // transcript restart was an unwanted take. Keep that judgment open.
            if merged.reason == crate::model::cut::CutReason::Retake
                && merged.origin == crate::model::cut::CutOrigin::Rule
            {
                merged.confidence = Confidence::Unsure;
            }
            if merged.needs_individual_approval() {
                merged.status = CutStatus::Proposed;
                merged.auto_approved = false;
            } else if any_auto_approved {
                merged.status = CutStatus::Approved;
                merged.auto_approved = true;
            }
            cuts.retain(|cut| !overlaps.iter().any(|old| old.id == cut.id));
            changed.push(merged.id);
            cuts.push(merged);
            cuts.sort_by_key(|c| (c.range.start(), c.id));
        }
        Ok(changed)
    }
    fn mutable(&mut self, id: CutId) -> Result<&mut Cut, CutError> {
        self.cuts
            .values_mut()
            .flatten()
            .find(|c| c.id == id)
            .ok_or(CutError::NotFound)
    }
    pub fn remove(&mut self, id: CutId) -> Result<Cut, CutError> {
        let old = self.get(id).ok_or(CutError::NotFound)?;
        if old.locked {
            return Err(CutError::Locked);
        }
        let source = old.source_id;
        let cuts = self.cuts.get_mut(&source).ok_or(CutError::NotFound)?;
        let index = cuts
            .iter()
            .position(|c| c.id == id)
            .ok_or(CutError::NotFound)?;
        Ok(cuts.remove(index))
    }
    pub fn set_range(&mut self, id: CutId, range: TimeRange) -> Result<(), CutError> {
        self.update_range(id, range, true)
    }
    /// Update an unprotected cut's range during automatic cleanup/coalescing without
    /// marking it `user_edited` (which would falsely protect it from AI review or further coalescing).
    pub(crate) fn set_auto_range(&mut self, id: CutId, range: TimeRange) -> Result<(), CutError> {
        let cut = self.get(id).ok_or(CutError::NotFound)?;
        if cut.is_protected() {
            return Err(CutError::Locked);
        }
        self.update_range(id, range, false)
    }
    /// Refresh an unprotected cut's explanatory note after automatic coalescing expands its span.
    pub(crate) fn set_auto_note(&mut self, id: CutId, note: String) -> Result<(), CutError> {
        let cut = self.mutable(id)?;
        if cut.is_protected() {
            return Err(CutError::Locked);
        }
        cut.note = Some(note);
        Ok(())
    }
    fn update_range(
        &mut self,
        id: CutId,
        range: TimeRange,
        mark_user_edited: bool,
    ) -> Result<(), CutError> {
        let cut = self.get(id).ok_or(CutError::NotFound)?;
        if cut.locked {
            return Err(CutError::Locked);
        }
        self.check_range(cut.source_id, range)?;
        if self
            .for_source(cut.source_id)
            .iter()
            .any(|other| other.id != id && other.range.overlaps(range))
        {
            return Err(CutError::Overlap);
        }
        let source = cut.source_id;
        let cut = self.mutable(id)?;
        let old_dur = cut.range.duration().0;
        let new_dur = range.duration().0;
        if mark_user_edited && cut.detector_range.is_none() {
            cut.detector_range = Some(cut.range);
        }
        cut.range = range;
        if old_dur != new_dur
            && let Some(ref existing_note) = cut.note
            && let Some(refreshed) = Self::refresh_note_duration_label(existing_note, new_dur)
        {
            cut.note = Some(refreshed);
        }
        if mark_user_edited {
            cut.user_edited = true;
            cut.auto_approved = false;
        }
        self.cuts
            .get_mut(&source)
            .ok_or(CutError::NotFound)?
            .sort_by_key(|c| (c.range.start(), c.id));
        Ok(())
    }
    fn refresh_note_duration_label(note: &str, new_dur_flicks: i64) -> Option<String> {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            return None;
        }
        let new_sec = (new_dur_flicks.max(0) as f64) / (crate::time::FLICKS_PER_SECOND as f64);
        let mut updated = trimmed.to_owned();
        let mut changed = false;

        // 1. Refresh leading `"0.58s "` duration token (e.g. `"0.58s pause"` -> `"1.83s pause"`).
        if let Some((first_tok, rest)) = updated.split_once(' ')
            && let Some(num_part) = first_tok.strip_suffix('s')
            && !num_part.is_empty()
            && num_part.parse::<f64>().is_ok()
        {
            let next = format!("{new_sec:.2}s {rest}");
            if next != updated {
                updated = next;
                changed = true;
            }
        }

        // 2. Refresh embedded `"(expanded to 1.54s"` suffix if present.
        if let Some(idx) = updated.find("(expanded to ") {
            let after = &updated[idx + "(expanded to ".len()..];
            if let Some(s_pos) = after.find('s')
                && after[..s_pos].parse::<f64>().is_ok()
            {
                let rebuilt = format!(
                    "{}(expanded to {new_sec:.2}s{}",
                    &updated[..idx],
                    &after[s_pos + 1..]
                );
                if rebuilt != updated {
                    updated = rebuilt;
                    changed = true;
                }
            }
        }

        changed.then_some(updated)
    }

    /// Restore an already-recorded history state, including its range/protection.
    /// No new identity or source may enter through history; validate before mutation.
    pub(crate) fn restore_batch(
        &mut self,
        changes: &[crate::history::CutDelta],
    ) -> Result<(), CutError> {
        let mut candidate = self.clone();
        let mut ids = BTreeSet::new();
        for change in changes {
            let record = change
                .before
                .as_ref()
                .or(change.after.as_ref())
                .ok_or(CutError::NotFound)?;
            if !ids.insert(record.id)
                || self.get(record.id) != change.before.as_ref()
                || change.after.as_ref().is_some_and(|after| {
                    after.id != record.id || after.source_id != record.source_id
                })
            {
                return Err(CutError::Invalid("stale or conflicting transaction"));
            }
        }
        // Remove all old records before inserting targets, so valid adjacent
        // multi-cut adjustments do not fail because of their operation order.
        for cuts in candidate.cuts.values_mut() {
            cuts.retain(|cut| !ids.contains(&cut.id));
        }
        for after in changes.iter().filter_map(|c| c.after.as_ref()) {
            candidate.seen_ids.insert(after.id);
            candidate
                .cuts
                .entry(after.source_id)
                .or_default()
                .push(after.clone());
        }
        for cuts in candidate.cuts.values_mut() {
            cuts.sort_by_key(|c| (c.range.start(), c.id));
        }
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
    pub fn set_status(&mut self, id: CutId, status: CutStatus) -> Result<(), CutError> {
        let cut = self.mutable(id)?;
        if cut.locked {
            return Err(CutError::Locked);
        }
        cut.status = status;
        cut.auto_approved = false;
        Ok(())
    }
    pub fn set_locked(&mut self, id: CutId, locked: bool) -> Result<(), CutError> {
        let cut = self.mutable(id)?;
        if cut.locked && locked {
            return Err(CutError::Locked);
        }
        cut.locked = locked;
        Ok(())
    }
    pub fn validate(&self) -> Result<(), CutError> {
        if self.kept_splits.iter().any(|(id, at)| {
            self.source_duration(*id)
                .is_none_or(|duration| *at <= Time::ZERO || *at >= duration)
        }) {
            return Err(CutError::Invalid("split outside its source"));
        }
        if self
            .excluded_sources
            .iter()
            .any(|id| !self.source_durations.contains_key(id))
        {
            return Err(CutError::Invalid(
                "excluded take does not belong to project",
            ));
        }
        if self
            .source_durations
            .values()
            .any(|duration| *duration <= Time::ZERO)
        {
            return Err(CutError::Invalid("non-positive source duration"));
        }
        let mut ids = BTreeSet::new();
        for (source, cuts) in &self.cuts {
            if !self.source_durations.contains_key(source) {
                return Err(CutError::NotFound);
            }
            for cut in cuts {
                self.check_range(*source, cut.range)?;
                if let Some(context) = &cut.retained_context {
                    self.check_range(context.source_id, context.range)?;
                }
                if cut.source_id != *source {
                    return Err(CutError::Invalid("cut stored under wrong source"));
                }
                if !ids.insert(cut.id) || !self.seen_ids.contains(&cut.id) {
                    return Err(CutError::ReusedId);
                }
            }
            if cuts
                .windows(2)
                .any(|pair| pair[0].range.end() > pair[1].range.start())
            {
                return Err(CutError::Overlap);
            }
        }
        Ok(())
    }
}
