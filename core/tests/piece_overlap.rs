mod common;
use common::*;
use proptest::prelude::*;
use ugli_core::{
    pipeline::planner::*,
    time::{FLICKS_PER_SECOND, Time},
};

#[test]
fn default_overlap_adds_three_seconds_and_clamps_source_edges() {
    let s = FLICKS_PER_SECOND;
    let pieces = plan_source(&source(0, 300 * s), &[], PlannerOptions::default()).unwrap();
    assert_eq!(
        pieces.iter().map(|p| p.owned).collect::<Vec<_>>(),
        vec![
            range(0, 120 * s),
            range(120 * s, 240 * s),
            range(240 * s, 300 * s)
        ]
    );
    assert_eq!(
        pieces.iter().map(|p| p.padded).collect::<Vec<_>>(),
        vec![
            range(0, 123 * s),
            range(117 * s, 243 * s),
            range(237 * s, 300 * s)
        ]
    );
    assert_eq!(
        pad_owned_range(range(0, 1), Time(1), Time(i64::MAX)).unwrap(),
        range(0, 1)
    );
    assert_eq!(
        pad_owned_range(range(i64::MAX - 5, i64::MAX), Time(i64::MAX), Time(10)).unwrap(),
        range(i64::MAX - 15, i64::MAX)
    );
    assert_eq!(
        pad_owned_range(range(0, 10), Time(10), Time(-1)),
        Err(PlanError::InvalidSettings)
    );
    assert_eq!(
        pad_owned_range(range(0, 11), Time(10), Time(3)),
        Err(PlanError::InvalidSource)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]
    #[test]
    fn arbitrary_overlap_and_silences_preserve_exact_owned_coverage(duration in 1i64..50_000, target in 20i64..2_000, overlap in 0i64..60_000) {
        let input = source(0, duration);
        let quiet: Vec<_> = (1..duration/317).map(|index| range(index*317, (index*317+23).min(duration))).collect();
        let options = PlannerOptions { target: Time(target), minimum_tail: Time(20), search_window: Time(target/4), overlap: Time(overlap), ..Default::default() };
        let pieces = plan_source(&input, &quiet, options).unwrap();
        let bare = plan_source(&input, &quiet, PlannerOptions { overlap: Time::ZERO, ..options }).unwrap();
        prop_assert_eq!(pieces[0].owned.start(), Time::ZERO);
        prop_assert_eq!(pieces.last().unwrap().owned.end(), Time(duration));
        prop_assert!(pieces.windows(2).all(|pair| pair[0].owned.end() == pair[1].owned.start()));
        prop_assert_eq!(pieces.iter().map(|p| p.owned.duration().0).sum::<i64>(), duration);
        for (piece, bare) in pieces.iter().zip(bare) {
            prop_assert_eq!(piece.owned, bare.owned);
            prop_assert_eq!(piece.address, bare.address);
            prop_assert_eq!(piece.source_id, bare.source_id);
            prop_assert!(piece.padded.contains_range(piece.owned));
            prop_assert!(piece.padded.start() >= Time::ZERO && piece.padded.end() <= Time(duration));
            prop_assert_eq!(piece.padded.start().0, (piece.owned.start().0-overlap).max(0));
            prop_assert_eq!(piece.padded.end().0, (piece.owned.end().0+overlap).min(duration));
        }
    }
}
