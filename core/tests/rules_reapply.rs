mod common;
use ugli_core::{
    cutlist::CutList,
    history::HistoryStack,
    model::cut::{CutOrigin, CutReason, CutStatus},
    rules::reapply,
    time::{FLICKS_PER_SECOND as FPS, Time},
};

#[test]
fn preserves_decisions_matching_identity_and_every_nonrule_record() {
    let source = common::source(0, FPS * 30);
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    let records: Vec<_> = (0..7)
        .map(|i| {
            common::cut(
                &source,
                (i * 3 + 1) * FPS,
                (i * 3 + 2) * FPS,
                CutReason::Pause,
            )
        })
        .collect();
    for record in &records {
        cuts.add(record.clone()).unwrap();
    }
    cuts.set_status(records[1].id, CutStatus::Approved).unwrap();
    cuts.set_status(records[2].id, CutStatus::Approved).unwrap(); // unmatched: removable
    cuts.set_status(records[3].id, CutStatus::Undone).unwrap();
    cuts.set_locked(records[4].id, true).unwrap();
    cuts.set_range(records[5].id, common::range(FPS * 16, FPS * 17))
        .unwrap();
    let ai = common::cut(&source, FPS * 23, FPS * 24, CutReason::Repeated);
    let mut ai = ai;
    ai.origin = CutOrigin::Ai;
    cuts.add(ai.clone()).unwrap();
    let user = common::cut(&source, FPS * 26, FPS * 27, CutReason::OffTopic);
    let mut user = user;
    user.origin = CutOrigin::User;
    cuts.add(user.clone()).unwrap();
    let before = cuts.clone();
    let proposals = vec![
        common::cut(&source, FPS, FPS * 5 / 2, CutReason::Pause), // proposed: update range, preserve ID
        common::cut(&source, FPS * 4, FPS * 6, CutReason::Pause), // approved: preserve geometry
        common::cut(&source, FPS * 10, FPS * 12, CutReason::Pause), // restored: preserve all
        common::cut(&source, FPS * 23 + FPS / 2, FPS * 25, CutReason::Pause), // clip around AI
        common::cut(&source, FPS * 26 + FPS / 2, FPS * 28, CutReason::Pause), // clip around user
    ];
    let (mut candidate, transaction) = reapply::plan(
        &cuts,
        std::slice::from_ref(&source),
        proposals,
        Time(FPS * 15 / 100),
    )
    .unwrap();
    assert_eq!(
        candidate.get(records[0].id).unwrap().range.end(),
        Time(FPS * 5 / 2)
    );
    for index in [1, 3, 4, 5] {
        assert_eq!(
            candidate.get(records[index].id),
            before.get(records[index].id)
        );
    }
    assert!(candidate.get(records[2].id).is_none());
    assert!(candidate.get(records[6].id).is_none());
    assert_eq!(candidate.get(ai.id), Some(&ai));
    assert_eq!(candidate.get(user.id), Some(&user));
    assert!(
        candidate
            .all()
            .any(|c| c.range == common::range(FPS * 24, FPS * 25))
    );
    assert!(
        candidate
            .all()
            .any(|c| c.range == common::range(FPS * 27, FPS * 28))
    );
    let after: Vec<_> = candidate.all().cloned().collect();
    let mut history = HistoryStack::default();
    history.record(transaction);
    assert_eq!(history.undo_len(), 1);
    assert_eq!(history.undo_target().unwrap().label, "Rulebook change");
    history.travel(&mut candidate, false).unwrap();
    assert_eq!(
        candidate.all().cloned().collect::<Vec<_>>(),
        before.all().cloned().collect::<Vec<_>>()
    );
    history.travel(&mut candidate, true).unwrap();
    assert_eq!(candidate.all().cloned().collect::<Vec<_>>(), after);
}

#[test]
fn matching_threshold_noop_and_repeated_reapply_do_not_churn_ids() {
    let source = common::source(0, FPS * 10);
    let mut current = CutList::new(std::slice::from_ref(&source)).unwrap();
    let cut = common::cut(&source, FPS, FPS * 3, CutReason::Filler);
    current.add(cut.clone()).unwrap();
    for _ in 0..3 {
        let fresh = common::cut(&source, FPS, FPS * 3, CutReason::Filler);
        let (result, step) = reapply::plan(
            &current,
            std::slice::from_ref(&source),
            vec![fresh],
            Time(FPS / 10),
        )
        .unwrap();
        assert_eq!(result, current);
        assert!(step.changes().is_empty());
        current = result;
    }
    let exactly_half = common::cut(&source, FPS * 2, FPS * 4, CutReason::Filler);
    let (result, _) = reapply::plan(
        &current,
        std::slice::from_ref(&source),
        vec![exactly_half],
        Time(FPS / 10),
    )
    .unwrap();
    assert_eq!(
        result.get(cut.id).unwrap().range,
        common::range(FPS * 2, FPS * 4)
    );
    let different = common::cut(&source, FPS, FPS * 3, CutReason::Pause);
    let (result, _) = reapply::plan(
        &current,
        std::slice::from_ref(&source),
        vec![different.clone()],
        Time(FPS / 10),
    )
    .unwrap();
    assert!(result.get(cut.id).is_none());
    assert!(result.get(different.id).is_some());
}

#[test]
fn split_candidates_match_earlier_range_on_equal_overlap_and_drop_tiny_fragments() {
    let source = common::source(0, FPS * 10);
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    let old = common::cut(&source, FPS, FPS * 4, CutReason::Pause);
    cuts.add(old.clone()).unwrap();
    let mut ai = common::cut(&source, FPS * 5, FPS * 6, CutReason::Repeated);
    ai.origin = CutOrigin::Ai;
    cuts.add(ai).unwrap();
    let input = || {
        vec![
            common::cut(&source, FPS, FPS * 2, CutReason::Pause),
            common::cut(&source, FPS * 3, FPS * 4, CutReason::Pause),
            common::cut(&source, FPS * 5, FPS * 6 + FPS / 20, CutReason::Pause),
        ]
    };
    for _ in 0..10 {
        let (result, _) = reapply::plan(
            &cuts,
            std::slice::from_ref(&source),
            input(),
            Time(FPS / 10),
        )
        .unwrap();
        assert_eq!(
            result.get(old.id).unwrap().range,
            common::range(FPS, FPS * 2)
        );
        assert_eq!(result.all().count(), 3); // stable first, second pause, original AI; tiny fragment dropped
    }
}

#[test]
fn reapply_large_generated_pause_project_reports_planning_time() {
    let source = common::source(0, FPS * 3600);
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    let mut proposals = vec![];
    for i in 0..1000 {
        cuts.add(common::cut(
            &source,
            i * 3 * FPS,
            (i * 3 + 1) * FPS,
            CutReason::Pause,
        ))
        .unwrap();
        proposals.push(common::cut(
            &source,
            i * 3 * FPS,
            (i * 3 + 1) * FPS + FPS / 4,
            CutReason::Pause,
        ));
    }
    let start = std::time::Instant::now();
    let (result, step) = reapply::plan(
        &cuts,
        std::slice::from_ref(&source),
        proposals,
        Time(FPS / 10),
    )
    .unwrap();
    println!("1,000-cut generated reapply: {:?}", start.elapsed());
    assert_eq!(result.all().count(), 1000);
    assert_eq!(step.changes().len(), 1000);
}

#[test]
fn a_broader_suggestion_cannot_drop_either_matching_accepted_decision() {
    let source = common::source(0, FPS * 10);
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    for (start, end) in [(1, 2), (3, 4)] {
        let cut = common::cut(&source, start * FPS, end * FPS, CutReason::Pause);
        let id = cut.id;
        cuts.add(cut).unwrap();
        cuts.set_status(id, CutStatus::Approved).unwrap();
    }
    let broad = common::cut(&source, FPS, FPS * 4, CutReason::Pause);
    let (result, transaction) = reapply::plan(
        &cuts,
        std::slice::from_ref(&source),
        vec![broad],
        Time(FPS / 10),
    )
    .unwrap();
    assert_eq!(result, cuts);
    assert!(transaction.changes().is_empty());
}
