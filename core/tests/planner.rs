mod common;
use common::*;
use proptest::prelude::*;
use ugli_core::{
    pipeline::planner::*,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
};

fn sec(seconds: i64) -> i64 {
    seconds * FLICKS_PER_SECOND
}
fn silence(start: i64, end: i64) -> TimeRange {
    range(sec(start), sec(end))
}

#[test]
fn targets_nearest_silence_midpoints_and_merges_short_tail() {
    let input = source(0, sec(370));
    let quiet = [
        silence(112, 114),
        silence(122, 124),
        silence(241, 245),
        silence(360, 362),
    ];
    let pieces = plan_source(&input, &quiet, PlannerOptions::default()).unwrap();
    assert_eq!(
        pieces.iter().map(|p| p.owned.end().0).collect::<Vec<_>>(),
        vec![sec(123), sec(243), sec(370)]
    );
    assert!(
        pieces
            .iter()
            .take(pieces.len() - 1)
            .all(|p| quiet.iter().any(|s| s.contains(p.owned.end())))
    );
    assert_eq!(pieces.last().unwrap().owned.duration(), Time(sec(127)));
    assert_eq!(
        plan_source(&source(0, sec(139)), &[], PlannerOptions::default())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        plan_source(&source(0, sec(140)), &[], PlannerOptions::default())
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn absent_silences_use_target_and_equal_distance_chooses_earlier_midpoint() {
    // Silence ranges exclude their end: touching the search window's lower
    // bound does not make an otherwise out-of-window silence eligible.
    let outside = plan_source(
        &source(0, sec(240)),
        &[silence(103, 105)],
        PlannerOptions::default(),
    )
    .unwrap();
    assert_eq!(outside[0].owned.end(), Time(sec(120)));
    let pieces = plan_source(&source(0, sec(3600)), &[], PlannerOptions::default()).unwrap();
    assert_eq!(pieces.len(), 30);
    assert!(
        pieces
            .iter()
            .all(|piece| piece.owned.duration() == Time(sec(120)))
    );
    let quiet = [silence(117, 119), silence(121, 123)];
    let pieces = plan_source(&source(0, sec(240)), &quiet, PlannerOptions::default()).unwrap();
    assert_eq!(pieces[0].owned.end(), Time(sec(118)));
    // A long silence can overlap the search window while its midpoint is outside
    // it. Architecture 10.2 explicitly selects the full silence's midpoint.
    let pieces = plan_source(
        &source(0, sec(600)),
        &[silence(0, 500)],
        PlannerOptions::default(),
    )
    .unwrap();
    assert_eq!(pieces[0].owned.end(), Time(sec(250)));
}

#[test]
fn sources_are_planned_in_order_with_stable_zero_based_addresses() {
    let sources = [source(2, sec(300)), source(0, sec(250)), source(1, sec(10))];
    let inputs: Vec<_> = sources.iter().map(|s| (s, &[][..])).collect();
    let pieces = plan_sources(&inputs, PlannerOptions::default()).unwrap();
    assert_eq!(
        pieces
            .iter()
            .map(|p| (p.address.source_order, p.address.index))
            .collect::<Vec<_>>(),
        vec![(0, 0), (0, 1), (1, 0), (2, 0), (2, 1), (2, 2)]
    );
    assert_eq!(pieces[0].source_id, sources[1].id);
    assert_eq!(pieces[2].source_id, sources[2].id);
    assert!(
        plan_sources(&[], PlannerOptions::default())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        plan_sources(
            &[(&sources[0], &[]), (&sources[0], &[])],
            PlannerOptions::default()
        ),
        Err(PlanError::InvalidSource)
    );
}

#[test]
fn malformed_sources_silences_and_settings_fail_without_partial_plans() {
    let input = source(0, sec(300));
    for quiet in [
        vec![silence(299, 301)],
        vec![silence(100, 110), silence(105, 120)],
        vec![silence(100, 110), silence(10, 20)],
    ] {
        assert_eq!(
            plan_source(&input, &quiet, PlannerOptions::default()),
            Err(PlanError::InvalidSilences)
        );
    }
    assert_eq!(
        plan_source(
            &input,
            &[],
            PlannerOptions {
                target: Time::ZERO,
                ..Default::default()
            }
        ),
        Err(PlanError::InvalidSettings)
    );
    assert_eq!(
        plan_source(
            &input,
            &[],
            PlannerOptions {
                max_pieces: 1,
                ..Default::default()
            }
        ),
        Err(PlanError::LimitExceeded)
    );
    let mut invalid = input.clone();
    invalid.duration = Time::ZERO;
    assert_eq!(
        plan_source(&invalid, &[], PlannerOptions::default()),
        Err(PlanError::InvalidSource)
    );
    let huge = source(0, i64::MAX);
    let pieces = plan_source(
        &huge,
        &[],
        PlannerOptions {
            target: Time(i64::MAX / 2),
            search_window: Time(i64::MAX / 2 - 1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pieces.last().unwrap().owned.end().0, i64::MAX);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]
    #[test]
    fn owned_ranges_tile_exact_duration(duration in 1i64..100_000, target in 2i64..1_000, min_tail in 1i64..100) {
        let input = source(0, duration);
        let pieces = plan_source(&input, &[], PlannerOptions { target: Time(target), search_window: Time(target/4), minimum_tail: Time(min_tail.min(target)), ..Default::default() }).unwrap();
        prop_assert_eq!(pieces[0].owned.start(), Time::ZERO);
        prop_assert_eq!(pieces.last().unwrap().owned.end(), Time(duration));
        prop_assert!(pieces.windows(2).all(|pair| pair[0].owned.end() == pair[1].owned.start()));
        prop_assert!(pieces.iter().enumerate().all(|(index,p)| p.address.index as usize == index && p.padded.contains_range(p.owned)));
        prop_assert_eq!(pieces.iter().map(|p| p.owned.duration().0).sum::<i64>(), duration);
    }
}
