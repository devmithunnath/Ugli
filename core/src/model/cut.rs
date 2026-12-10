use super::{CutId, SourceId};
use crate::time::TimeRange;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum CutReason {
    Pause,
    PossibleFiller,
    Filler,
    OffTopic,
    Repeated,
    Retake,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum CutOrigin {
    Rule,
    Ai,
    User,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Sure,
    Unsure,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum CutStatus {
    #[default]
    Proposed,
    Approved,
    Undone,
}
/// Historical retained-take context at analysis time; later edits may change its status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedContext {
    pub source_id: SourceId,
    pub range: TimeRange,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub id: CutId,
    pub source_id: SourceId,
    pub range: TimeRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector_range: Option<TimeRange>,
    pub reason: CutReason,
    pub origin: CutOrigin,
    pub confidence: Confidence,
    pub status: CutStatus,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_approved: bool,
    pub locked: bool,
    pub user_edited: bool,
    pub note: Option<String>,
    pub prompt_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_context: Option<RetainedContext>,
}
impl Cut {
    pub fn new(
        source_id: SourceId,
        range: TimeRange,
        reason: CutReason,
        origin: CutOrigin,
        confidence: Confidence,
    ) -> Self {
        Self {
            id: CutId::new(),
            source_id,
            range,
            detector_range: None,
            reason,
            origin,
            confidence,
            status: CutStatus::Proposed,
            auto_approved: false,
            locked: false,
            user_edited: false,
            note: None,
            prompt_version: None,
            retained_context: None,
        }
    }
    /// A structural edit partitions the detector baseline at the same new edges.
    pub(crate) fn fragment(&self, range: TimeRange, id: CutId) -> Self {
        let mut piece = self.clone();
        piece.id = id;
        piece.range = range;
        piece.user_edited = true;
        piece.auto_approved = false;
        piece.detector_range = self.detector_range.and_then(|original| {
            let start = if range.start() == self.range.start() {
                original.start()
            } else {
                original.start().max(range.start())
            };
            let end = if range.end() == self.range.end() {
                original.end()
            } else {
                original.end().min(range.end())
            };
            TimeRange::new(start, end).ok()
        });
        piece
    }
    /// Machine interval split (e.g. carving a protected demonstration or keeper span out of an
    /// automatic rule/AI cut) preserves original provenance, approval, and protection flags
    /// without falsely promoting automatic cuts to `user_edited`.
    pub fn split_auto(&self, range: TimeRange, id: CutId) -> Self {
        let mut piece = self.clone();
        piece.id = id;
        piece.range = range;
        piece.detector_range = self.detector_range.and_then(|original| {
            let start = original.start().max(range.start());
            let end = original.end().min(range.end());
            TimeRange::new(start, end).ok()
        });
        piece
    }
    pub(crate) fn needs_individual_approval(&self) -> bool {
        self.confidence == Confidence::Unsure
            && (self.origin == CutOrigin::Ai
                || self
                    .prompt_version
                    .as_deref()
                    .is_some_and(|v| v.starts_with("Rule + AI")))
    }
    /// Activate a newly detected cut by default so category toggles start ON and
    /// Edited Preview / Export immediately reflect cuts, while still allowing later
    /// AI review, silence coalescing, and rulebook changes to refine it until the user acts.
    pub fn activate_default(&mut self) {
        if !self.locked && !self.user_edited && !self.needs_individual_approval() {
            self.status = CutStatus::Approved;
            self.auto_approved = true;
        }
    }
    /// Protects explicit user decisions (locked, edited, restored, or user-accepted)
    /// while leaving automatic proposals and auto-approved detections refineable.
    pub fn is_protected(&self) -> bool {
        self.locked
            || self.user_edited
            || self.status == CutStatus::Undone
            || (self.status == CutStatus::Approved && !self.auto_approved)
    }
    pub fn removes_footage(&self) -> bool {
        self.status == CutStatus::Approved
    }
    /// Detection/planning still considers pending proposals without applying them.
    pub fn proposes_removal(&self) -> bool {
        self.status != CutStatus::Undone
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;
    use crate::{model::SourceId, time::Time};

    #[test]
    fn split_auto_preserves_automatic_provenance_and_intersects_detector_range() {
        let sid = SourceId::new();
        let full = TimeRange::new(Time(100), Time(500)).unwrap();
        let det = TimeRange::new(Time(80), Time(520)).unwrap();
        let mut auto_cut = Cut::new(
            sid,
            full,
            CutReason::Pause,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        auto_cut.detector_range = Some(det);
        auto_cut.activate_default();
        assert!(auto_cut.auto_approved);
        assert!(!auto_cut.is_protected());

        let left_range = TimeRange::new(Time(100), Time(250)).unwrap();
        let left = auto_cut.split_auto(left_range, CutId::new());
        assert_eq!(left.origin, CutOrigin::Rule);
        assert_eq!(left.reason, CutReason::Pause);
        assert_eq!(left.status, CutStatus::Approved);
        assert!(left.auto_approved);
        assert!(!left.user_edited);
        assert!(!left.is_protected());
        assert_eq!(
            left.detector_range,
            Some(TimeRange::new(Time(100), Time(250)).unwrap()),
            "machine split fragment [100, 250) must intersect detector_range to [100, 250), never retaining outside [80, 100)"
        );

        let manual_piece = auto_cut.fragment(left_range, CutId::new());
        assert!(manual_piece.user_edited);
        assert!(!manual_piece.auto_approved);
        assert!(manual_piece.is_protected());
    }
}
