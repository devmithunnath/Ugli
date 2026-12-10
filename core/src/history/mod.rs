//! Session-only, bounded, atomic cut transactions. Stored deltas touch only
//! their own IDs, so later unrelated analysis survives manual Undo/Redo.
use crate::model::recording_layout::RecordingPictureEdits;
use crate::{
    cutlist::{CutError, CutList},
    model::{CutId, cut::Cut},
};
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_HISTORY_LIMIT: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutDelta {
    pub before: Option<Cut>,
    pub after: Option<Cut>,
}
impl CutDelta {
    fn id(&self) -> Result<CutId, CutError> {
        match (&self.before, &self.after) {
            (Some(before), Some(after))
                if before.id == after.id && before.source_id == after.source_id =>
            {
                Ok(before.id)
            }
            (Some(before), None) => Ok(before.id),
            (None, Some(after)) => Ok(after.id),
            _ => Err(CutError::Invalid("transaction identity mismatch")),
        }
    }
    pub fn reversed(&self) -> Self {
        Self {
            before: self.after.clone(),
            after: self.before.clone(),
        }
    }
    pub fn records(&self) -> impl Iterator<Item = &Cut> {
        self.before.iter().chain(self.after.iter())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transaction {
    pub id: String,
    pub label: String,
    changes: Vec<CutDelta>,
    kept_split: Option<(crate::model::SourceId, crate::time::Time)>,
    inclusion: Option<(crate::model::SourceId, bool)>,
    pub canvas: Option<(
        crate::model::project::ProjectCanvas,
        crate::model::project::ProjectCanvas,
    )>,
    pub animation: Option<Box<crate::model::animation::AnimationEdit>>,
    pub source_framing: Option<(
        crate::model::SourceId,
        crate::model::source::SourceFraming,
        crate::model::source::SourceFraming,
    )>,
    pub clip_version: Option<(crate::model::SourceId, String, String)>,
    pub picture: Option<Box<(RecordingPictureEdits, RecordingPictureEdits)>>,
    pub captions: Option<Box<(crate::captions::Captions, crate::captions::Captions)>>,
    pub timed_text: Option<Box<crate::model::timed_text::TextChange>>,
    pub conversation: Option<Box<(serde_json::Value, serde_json::Value)>>,
    pub project_snapshot: Option<
        Box<(
            crate::model::project::Project,
            crate::model::project::Project,
        )>,
    >,
}
impl Transaction {
    pub fn new(label: impl Into<String>, mut changes: Vec<CutDelta>) -> Result<Self, CutError> {
        let label = label.into();
        if label.trim().is_empty() {
            return Err(CutError::Invalid("empty history label"));
        }
        let mut ids = BTreeSet::new();
        for change in &changes {
            if !ids.insert(change.id()?) {
                return Err(CutError::Invalid("duplicate transaction target"));
            }
        }
        changes.retain(|c| c.before != c.after);
        Ok(Self {
            id: uuid::Uuid::now_v7().to_string(),
            label,
            changes,
            kept_split: None,
            inclusion: None,
            canvas: None,
            picture: None,
            source_framing: None,
            clip_version: None,
            animation: None,
            captions: None,
            timed_text: None,
            conversation: None,
            project_snapshot: None,
        })
    }
    pub fn kept_split(source: crate::model::SourceId, at: crate::time::Time) -> Self {
        let mut tx = Self::new("Split clip", vec![]).expect("nonempty internal label");
        tx.kept_split = Some((source, at));
        tx
    }
    pub fn take_inclusion(id: crate::model::SourceId, included: bool) -> Self {
        let label = if included {
            "Include take"
        } else {
            "Exclude take"
        };
        let mut tx = Self::new(label, vec![]).expect("nonempty internal label");
        tx.inclusion = Some((id, included));
        tx
    }
    pub fn project_canvas(
        before: crate::model::project::ProjectCanvas,
        after: crate::model::project::ProjectCanvas,
    ) -> Self {
        let mut tx = Self::new("Change project format", vec![]).expect("nonempty internal label");
        if before != after {
            tx.canvas = Some((before, after));
        }
        tx
    }
    pub fn source_framing(
        id: crate::model::SourceId,
        before: crate::model::source::SourceFraming,
        after: crate::model::source::SourceFraming,
    ) -> Self {
        let mut tx = Self::new("Adjust framing", vec![]).expect("nonempty internal label");
        if before != after {
            tx.source_framing = Some((id, before, after));
        }
        tx
    }
    pub fn caption(
        label: &str,
        before: crate::captions::Captions,
        after: crate::captions::Captions,
    ) -> Self {
        let mut tx = Self::new(label, vec![]).expect("nonempty internal label");
        tx.captions = Some(Box::new((before, after)));
        tx
    }
    pub fn between(
        label: impl Into<String>,
        before: &CutList,
        after: &CutList,
    ) -> Result<Self, CutError> {
        let old: BTreeMap<_, _> = before.all().map(|c| (c.id, c)).collect();
        let new: BTreeMap<_, _> = after.all().map(|c| (c.id, c)).collect();
        let ids: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
        Self::new(
            label,
            ids.into_iter()
                .map(|id| CutDelta {
                    before: old.get(&id).map(|c| (*c).clone()),
                    after: new.get(&id).map(|c| (*c).clone()),
                })
                .collect(),
        )
    }
    pub fn changes(&self) -> &[CutDelta] {
        &self.changes
    }
    pub fn apply(&self, cuts: &mut CutList, reverse: bool) -> Result<(), CutError> {
        if let Some((source, at)) = self.kept_split {
            return cuts.set_kept_split(source, at, !reverse);
        }
        if let Some((id, included)) = self.inclusion {
            cuts.set_source_included(id, included != reverse)?;
            return Ok(());
        }
        let changes: Vec<_> = self
            .changes
            .iter()
            .map(|c| if reverse { c.reversed() } else { c.clone() })
            .collect();
        cuts.restore_batch(&changes)
    }
}

pub struct HistoryStack {
    undo: Vec<Transaction>,
    redo: Vec<Transaction>,
    limit: usize,
}
impl Default for HistoryStack {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY_LIMIT)
    }
}
impl HistoryStack {
    pub fn new(limit: usize) -> Self {
        Self {
            undo: vec![],
            redo: vec![],
            limit: limit.max(1),
        }
    }
    pub fn undo_target(&self) -> Option<&Transaction> {
        self.undo.last()
    }
    pub fn redo_target(&self) -> Option<&Transaction> {
        self.redo.last()
    }
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }
    pub fn reservations(&self) -> impl Iterator<Item = &Cut> {
        self.undo
            .iter()
            .chain(&self.redo)
            .flat_map(|t| t.changes.iter())
            .flat_map(CutDelta::records)
    }
    /// Record only a successfully committed user action. No-ops preserve redo.
    pub fn record(&mut self, transaction: Transaction) {
        if transaction.changes.is_empty()
            && transaction.clip_version.is_none()
            && transaction.captions.is_none()
            && transaction.timed_text.is_none()
            && transaction.conversation.is_none()
            && transaction.inclusion.is_none()
            && transaction.kept_split.is_none()
            && transaction.animation.is_none()
            && transaction.picture.is_none()
            && transaction.canvas.is_none()
            && transaction.source_framing.is_none()
            && transaction.project_snapshot.is_none()
        {
            return;
        }
        self.undo.push(transaction);
        self.redo.clear();
        if self.undo.len() > self.limit {
            self.undo.drain(..self.undo.len() - self.limit);
        }
    }
    pub fn travel(&mut self, cuts: &mut CutList, redo: bool) -> Result<Transaction, CutError> {
        let transaction = (if redo {
            self.redo.last()
        } else {
            self.undo.last()
        })
        .cloned()
        .ok_or(CutError::NotFound)?;
        // Validate and commit every delta before changing the history position.
        transaction.apply(cuts, !redo)?;
        if redo {
            self.redo.pop();
            self.undo.push(transaction.clone());
        } else {
            self.undo.pop();
            self.redo.push(transaction.clone());
        }
        Ok(transaction)
    }
}
