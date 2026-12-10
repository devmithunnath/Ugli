//! Ordered committed projections at the host boundary. The single state writer
//! publishes one batch after committing; callbacks must enqueue and return.
use std::sync::Arc;

use crate::{api::dto::*, model::piece::PieceStatus};

/// A complete history projection for the same revision as a batch's cut diffs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct HistoryInfo {
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    pub undo_disabled_reason: Option<String>,
    pub initial_processing_active: bool,
    pub latest_transaction_id: Option<String>,
}

/// Initial-base amendments never imply a new user undo step or cleared redo.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum RevisionKind {
    Notification,
    InitialBaseAmendment,
    UserTransaction,
    Undo,
    Redo,
}

/// Authoritative changes; the host does not infer cut status from confidence.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum CutChange {
    Added { cut: CutRecord },
    Removed { id: String },
    Updated { cut: CutRecord },
}

/// Current local stage; absent progress fractions mean indeterminate work.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum ProcessingStage {
    Preparing,
    Transcribing,
    FindingCuts,
    Analyzing,
}

/// Non-terminal request status. Cancelling is not a terminal outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum RequestPhase {
    Submitted,
    Running,
    Cancelling,
    Committing,
}

/// Terminal outcomes are assigned by the state writer, never by a network task.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum RequestOutcome {
    Applied,
    Answered,
    Clarification,
    NoChange,
    Unsupported,
    Failed,
    Cancelled,
    Interrupted,
}

/// Committed counts and exact duration change for a request result card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ChangeSummary {
    pub added: u32,
    pub removed: u32,
    pub updated: u32,
    pub duration_delta_flicks: i64,
    pub changed_cut_ids: Vec<String>,
}

/// Stable identity joins submitted attempts, persisted messages and commit state.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct RequestResult {
    pub request_id: String,
    pub attempt_id: String,
    pub idempotency_key: String,
    pub base_revision: u64,
    pub committed_revision: u64,
    pub outcome: RequestOutcome,
    pub transaction_id: Option<String>,
    pub summary: ChangeSummary,
    pub response_text: String,
    pub applied_before_cancellation: bool,
}

/// Typed host notifications. Error messages are display-safe, never raw tool output.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum EngineEvent {
    KeptChanged {
        splits: Vec<crate::api::dto::KeptSplitRecord>,
        excluded_sources: Vec<String>,
        ranges: Vec<KeptRecord>,
    },
    WaveformReady {
        source_id: String,
    },
    ImportStarted {
        batch: crate::engine::PendingImport,
    },
    ImportFinished {
        report: crate::engine::ImportReport,
    },
    SourcesChanged {
        sources: Vec<SourceRecord>,
    },
    ProjectChanged {
        project: crate::api::dto::ProjectRecord,
    },
    ProcessingChanged {
        state: crate::pipeline::processing::SourceProcessingRecord,
    },
    TranscriptChanged {
        words: Vec<WordRecord>,
        sentences: Vec<SentenceRecord>,
    },
    PieceStatusChanged {
        source_id: String,
        source_order: u32,
        piece_index: u32,
        status: PieceStatus,
    },
    Progress {
        run_id: String,
        fraction: Option<f32>,
        stage: ProcessingStage,
    },
    WordsAdded {
        source_id: String,
        words: Vec<WordRecord>,
        sentences: Vec<SentenceRecord>,
    },
    SentencesRenumbered,
    CutsChanged {
        changes: Vec<CutChange>,
    },
    RequestStatusChanged {
        request_id: String,
        attempt_id: String,
        phase: RequestPhase,
    },
    RequestFinished {
        result: RequestResult,
    },
    ProcessingFinished {
        run_id: String,
        cancelled: bool,
    },
    ExportProgress {
        export_id: String,
        fraction: f32,
    },
    ExportFinished {
        export_id: String,
        path: String,
    },
    Error {
        code: String,
        message: String,
        source_id: Option<String>,
        request_id: Option<String>,
    },
}

/// Apply all events and history together on MainActor. Sequence is session-local;
/// a gap requires a snapshot. Project/session identities reject late callbacks.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct EngineEventBatch {
    pub project_id: String,
    pub session_id: String,
    pub sequence: u64,
    pub revision: u64,
    pub kind: RevisionKind,
    pub events: Vec<EngineEvent>,
    pub history: HistoryInfo,
}

/// Foreign callback. Called serially from the Rust state writer, off the UI thread.
#[cfg_attr(feature = "ffi", uniffi::export(with_foreign))]
pub trait EngineListener: Send + Sync {
    fn on_event(&self, batch: EngineEventBatch);
}

/// Owned exclusively by a project's state writer. No model state is owned here.
pub struct EventEmitter {
    project_id: String,
    session_id: String,
    sequence: u64,
    revision: u64,
    listener: Arc<dyn EngineListener>,
}

/// Invalid publication is rejected before changing sequence or delivering data.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EventError {
    #[error("event revision moved backwards")]
    StaleRevision,
    #[error("event sequence exhausted")]
    SequenceExhausted,
}

impl EventEmitter {
    pub fn position(&self) -> (u64, u64) {
        (self.sequence, self.revision)
    }
    /// The initial revision must match the snapshot handed to the listener.
    pub fn new(
        project_id: String,
        session_id: String,
        revision: u64,
        listener: Arc<dyn EngineListener>,
    ) -> Self {
        Self {
            project_id,
            session_id,
            sequence: 0,
            revision,
            listener,
        }
    }

    /// Publish only after the corresponding state transaction is committed.
    /// The listener must return quickly. Each call delivers an indivisible batch.
    pub fn publish(
        &mut self,
        revision: u64,
        kind: RevisionKind,
        events: Vec<EngineEvent>,
        history: HistoryInfo,
    ) -> Result<(), EventError> {
        if revision < self.revision
            || (kind != RevisionKind::Notification && revision == self.revision)
        {
            return Err(EventError::StaleRevision);
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or(EventError::SequenceExhausted)?;
        self.sequence = sequence;
        self.revision = revision;
        self.listener.on_event(EngineEventBatch {
            project_id: self.project_id.clone(),
            session_id: self.session_id.clone(),
            sequence,
            revision,
            kind,
            events,
            history,
        });
        Ok(())
    }
}

/// Bridge-test fixture only. Normal application builds do not export this API.
#[cfg(feature = "test-support")]
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn exercise_event_callback(listener: Arc<dyn EngineListener>, count: u32) {
    std::thread::spawn(move || {
        let mut emitter =
            EventEmitter::new("test-project".into(), "test-session".into(), 0, listener);
        for index in 0..count {
            emitter
                .publish(
                    u64::from(index + 1),
                    RevisionKind::InitialBaseAmendment,
                    vec![EngineEvent::Progress {
                        run_id: "test-run".into(),
                        fraction: Some((index + 1) as f32 / count as f32),
                        stage: ProcessingStage::Transcribing,
                    }],
                    HistoryInfo {
                        can_redo: true,
                        redo_label: Some("Restore footage".into()),
                        initial_processing_active: true,
                        ..Default::default()
                    },
                )
                .expect("test event");
        }
    })
    .join()
    .expect("test callback thread");
}
