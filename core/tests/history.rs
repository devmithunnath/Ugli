mod common;
use proptest::prelude::*;
use ugli_core::{
    cutlist::CutList,
    history::{CutDelta, HistoryStack, Transaction},
    model::cut::{Cut, CutReason, CutStatus},
    time::FLICKS_PER_SECOND as FPS,
};

fn update(before: &Cut, after: Cut) -> Transaction {
    Transaction::new(
        "Review cut",
        vec![CutDelta {
            before: Some(before.clone()),
            after: Some(after),
        }],
    )
    .unwrap()
}

proptest! {
    #[test]
    fn mixed_group_roundtrip_restores_exact_records_and_keeps_later_unrelated_cuts(kinds in prop::collection::vec(0u8..4, 1..40)) {
        let source = common::source(0, FPS * 200);
        let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
        for index in 0..kinds.len() {
            cuts.add(common::cut(&source, index as i64 * FPS * 3, (index as i64 * 3 + 1) * FPS, CutReason::Pause)).unwrap();
        }
        let original: Vec<_> = cuts.all().cloned().collect();
        let mut deltas = vec![];
        for (index, (&kind, before)) in kinds.iter().zip(&original).enumerate() {
            if kind == 0 {
                deltas.push(CutDelta { before: Some(before.clone()), after: None });
                let new = common::cut(&source, (index as i64 * 3 + 1) * FPS, (index as i64 * 3 + 2) * FPS, CutReason::Filler);
                deltas.push(CutDelta { before: None, after: Some(new) });
            } else {
                let mut after = before.clone();
                after.status = if kind == 1 { CutStatus::Approved } else { CutStatus::Undone };
                after.locked = kind == 3; after.note = Some("complete record restored".into());
                deltas.push(CutDelta { before: Some(before.clone()), after: Some(after) });
            }
        }
        let transaction = Transaction::new("Rulebook change", deltas).unwrap();
        transaction.apply(&mut cuts, false).unwrap();
        let committed: Vec<_> = cuts.all().cloned().collect();
        let mut history = HistoryStack::default(); history.record(transaction.clone());
        let later = common::cut(&source, FPS * 180, FPS * 181, CutReason::Filler); cuts.add(later.clone()).unwrap();
        history.travel(&mut cuts, false).unwrap();
        let records: Vec<_> = cuts.all().filter(|c| c.id != later.id).cloned().collect();
        prop_assert_eq!(records, original);
        prop_assert_eq!(cuts.get(later.id), Some(&later));
        history.travel(&mut cuts, true).unwrap();
        let records: Vec<_> = cuts.all().filter(|c| c.id != later.id).cloned().collect();
        prop_assert_eq!(records, committed);
        prop_assert_eq!(history.undo_target().unwrap().id.as_str(), transaction.id.as_str());
    }
}

#[test]
fn keeps_exactly_last_200_actions_and_new_action_discards_redo_but_noop_does_not() {
    let source = common::source(0, FPS * 10);
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    let cut = common::cut(&source, FPS, FPS * 2, CutReason::Pause);
    cuts.add(cut.clone()).unwrap();
    let mut history = HistoryStack::default();
    for index in 0..205 {
        let before = cuts.get(cut.id).unwrap().clone();
        let mut after = before.clone();
        after.locked = !before.locked;
        let transaction = Transaction::new(
            format!("Lock change {index}"),
            vec![CutDelta {
                before: Some(before),
                after: Some(after),
            }],
        )
        .unwrap();
        transaction.apply(&mut cuts, false).unwrap();
        history.record(transaction);
    }
    assert_eq!(history.undo_len(), 200);
    for _ in 0..200 {
        history.travel(&mut cuts, false).unwrap();
    }
    assert!(history.travel(&mut cuts, false).is_err());
    assert!(
        cuts.get(cut.id).unwrap().locked,
        "First five actions remain applied outside retained history"
    );
    assert_eq!(history.redo_target().unwrap().label, "Lock change 5");
    let unchanged = cuts.get(cut.id).unwrap().clone();
    history.record(update(&unchanged, unchanged.clone()));
    assert!(history.redo_target().is_some());
    let mut new = unchanged.clone();
    new.note = Some("New branch".into());
    let transaction = update(&unchanged, new);
    transaction.apply(&mut cuts, false).unwrap();
    history.record(transaction);
    assert!(history.redo_target().is_none());
    assert_eq!(history.undo_len(), 1);
}

#[test]
fn stale_or_overlapping_batch_fails_without_partial_commit_or_popping_history() {
    let source = common::source(0, FPS * 10);
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    let a = common::cut(&source, FPS, FPS * 2, CutReason::Pause);
    let b = common::cut(&source, FPS * 3, FPS * 4, CutReason::Pause);
    cuts.add(a.clone()).unwrap();
    cuts.add(b.clone()).unwrap();
    let mut after_a = a.clone();
    after_a.status = CutStatus::Approved;
    let mut after_b = b.clone();
    after_b.range = a.range;
    let bad = Transaction::new(
        "Invalid batch",
        vec![
            CutDelta {
                before: Some(a.clone()),
                after: Some(after_a.clone()),
            },
            CutDelta {
                before: Some(b.clone()),
                after: Some(after_b),
            },
        ],
    )
    .unwrap();
    let before = cuts.clone();
    assert!(bad.apply(&mut cuts, false).is_err());
    assert_eq!(cuts, before);
    let valid = update(&a, after_a.clone());
    valid.apply(&mut cuts, false).unwrap();
    let mut history = HistoryStack::default();
    history.record(valid);
    // A conflicting external mutation must not silently be overwritten by undo.
    cuts.set_locked(a.id, true).unwrap();
    let before = cuts.clone();
    assert!(history.travel(&mut cuts, false).is_err());
    assert_eq!(cuts, before);
    assert_eq!(history.undo_len(), 1);
    assert!(history.redo_target().is_none());
}

#[test]
fn adjacent_batch_changes_are_order_independent_and_reserve_both_ranges() {
    let source = common::source(0, FPS * 10);
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    let a = common::cut(&source, FPS, FPS * 2, CutReason::Pause);
    let b = common::cut(&source, FPS * 2, FPS * 3, CutReason::Filler);
    cuts.add(a.clone()).unwrap();
    cuts.add(b.clone()).unwrap();
    let mut after_a = a.clone();
    after_a.range = common::range(FPS, FPS * 5 / 2);
    let mut after_b = b.clone();
    after_b.range = common::range(FPS * 5 / 2, FPS * 3);
    let transaction = Transaction::new(
        "Resize two cuts",
        vec![
            CutDelta {
                before: Some(a.clone()),
                after: Some(after_a.clone()),
            },
            CutDelta {
                before: Some(b),
                after: Some(after_b),
            },
        ],
    )
    .unwrap();
    transaction.apply(&mut cuts, false).unwrap();
    let mut history = HistoryStack::new(4);
    history.record(transaction);
    assert!(history.reservations().any(|c| c.range == a.range));
    assert!(history.reservations().any(|c| c.range == after_a.range));
    history.travel(&mut cuts, false).unwrap();
    assert!(
        history.reservations().any(|c| c.range == after_a.range),
        "Redo expansion is still reserved"
    );
}

#[test]
fn computed_difference_keeps_every_before_after_record_and_rejects_duplicate_ids() {
    let source = common::source(0, FPS * 10);
    let mut before = CutList::new(std::slice::from_ref(&source)).unwrap();
    let cut = common::cut(&source, FPS, FPS * 2, CutReason::Pause);
    before.add(cut.clone()).unwrap();
    let mut after = before.clone();
    after.set_status(cut.id, CutStatus::Undone).unwrap();
    let difference = Transaction::between("Restore footage", &before, &after).unwrap();
    difference.apply(&mut before, false).unwrap();
    assert_eq!(before, after);
    let delta = difference.changes()[0].clone();
    assert!(Transaction::new("Duplicated", vec![delta.clone(), delta]).is_err());
    assert!(
        Transaction::new(
            "Empty identity",
            vec![CutDelta {
                before: None,
                after: None
            }]
        )
        .is_err()
    );
}
