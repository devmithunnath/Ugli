use std::sync::{Arc, Mutex};
use ugli_core::events::*;

#[derive(Default)]
struct Listener(Mutex<Vec<EngineEventBatch>>);
impl EngineListener for Listener {
    fn on_event(&self, batch: EngineEventBatch) {
        self.0.lock().unwrap().push(batch);
    }
}

#[test]
fn commits_diffs_and_history_in_one_ordered_revision_without_losing_redo() {
    let listener = Arc::new(Listener::default());
    let mut emitter = EventEmitter::new("project".into(), "session".into(), 8, listener.clone());
    let history = HistoryInfo {
        can_redo: true,
        redo_label: Some("Resize cut".into()),
        initial_processing_active: true,
        ..Default::default()
    };
    emitter
        .publish(
            9,
            RevisionKind::InitialBaseAmendment,
            vec![EngineEvent::CutsChanged {
                changes: vec![CutChange::Removed { id: "cut".into() }],
            }],
            history.clone(),
        )
        .unwrap();
    emitter
        .publish(
            10,
            RevisionKind::UserTransaction,
            vec![],
            HistoryInfo::default(),
        )
        .unwrap();
    let batches = listener.0.lock().unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!((batches[0].sequence, batches[0].revision), (1, 9));
    assert_eq!(batches[0].history, history);
    assert_eq!(batches[0].events.len(), 1);
    assert_eq!(batches[0].project_id, "project");
    assert_eq!(batches[0].session_id, "session");
    assert_eq!((batches[1].sequence, batches[1].revision), (2, 10));
}

#[test]
fn stale_revision_is_rejected_without_a_sequence_gap() {
    let listener = Arc::new(Listener::default());
    let mut emitter = EventEmitter::new("p".into(), "s".into(), 4, listener.clone());
    assert_eq!(
        emitter.publish(
            4,
            RevisionKind::UserTransaction,
            vec![],
            HistoryInfo::default()
        ),
        Err(EventError::StaleRevision)
    );
    assert_eq!(
        emitter.publish(
            3,
            RevisionKind::Notification,
            vec![],
            HistoryInfo::default()
        ),
        Err(EventError::StaleRevision)
    );
    emitter
        .publish(
            4,
            RevisionKind::Notification,
            vec![],
            HistoryInfo::default(),
        )
        .unwrap();
    assert_eq!(listener.0.lock().unwrap()[0].sequence, 1);
}

#[test]
fn request_terminal_result_and_changes_share_the_commit() {
    let listener = Arc::new(Listener::default());
    let mut emitter = EventEmitter::new("p".into(), "s".into(), 4, listener.clone());
    let result = RequestResult {
        request_id: "request".into(),
        attempt_id: "attempt".into(),
        idempotency_key: "key".into(),
        base_revision: 4,
        committed_revision: 5,
        outcome: RequestOutcome::Applied,
        transaction_id: Some("transaction".into()),
        summary: ChangeSummary {
            removed: 1,
            changed_cut_ids: vec!["cut".into()],
            ..Default::default()
        },
        response_text: "Restored this passage.".into(),
        applied_before_cancellation: true,
    };
    emitter
        .publish(
            5,
            RevisionKind::UserTransaction,
            vec![
                EngineEvent::CutsChanged {
                    changes: vec![CutChange::Removed { id: "cut".into() }],
                },
                EngineEvent::RequestFinished {
                    result: result.clone(),
                },
            ],
            HistoryInfo {
                can_undo: true,
                latest_transaction_id: Some("transaction".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let batches = listener.0.lock().unwrap();
    assert_eq!(batches[0].revision, result.committed_revision);
    assert_eq!(
        batches[0].events[1],
        EngineEvent::RequestFinished { result }
    );
    assert_eq!(
        batches[0].history.latest_transaction_id.as_deref(),
        Some("transaction")
    );
}
