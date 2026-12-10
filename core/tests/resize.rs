mod common;
use common::*;
use proptest::prelude::*;
use ugli_core::{
    cutlist::{CutError, CutList, resize::resolve},
    model::cut::CutReason,
    time::{FLICKS_PER_SECOND as FPS, FrameRate, Time},
};

#[test]
fn review_grid_bounds_and_locks_are_authoritative() {
    let source = source(0, 10 * FPS);
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let previous = cut(&source, 0, FPS, CutReason::Pause);
    let selected = cut(&source, 2 * FPS, 4 * FPS, CutReason::Pause);
    let next = cut(&source, 6 * FPS, 8 * FPS, CutReason::Pause);
    for cut in [previous, selected.clone(), next] {
        list.add(cut).unwrap();
    }
    let result = resolve(
        &list,
        selected.id,
        &source,
        (Time(i64::MIN), Time(i64::MAX)),
        Time(0),
        [],
    )
    .unwrap();
    assert_eq!(result, range(FPS, 6 * FPS));
    let step = source.frame_rate.frame_duration().0;
    let result = resolve(
        &list,
        selected.id,
        &source,
        (Time(2 * FPS + step / 2), Time(4 * FPS + step / 3)),
        Time(0),
        [],
    )
    .unwrap();
    assert_eq!(result, range(2 * FPS, 4 * FPS));
    for request in [
        (Time(3 * FPS), Time(2 * FPS)),
        (Time(FPS), Time(FPS)),
        (Time(8 * FPS), Time(9 * FPS)),
    ] {
        assert!(resolve(&list, selected.id, &source, request, Time(0), []).is_err());
    }
    assert!(
        resolve(
            &list,
            selected.id,
            &source,
            (Time(FPS), Time(3 * FPS)),
            Time(-1),
            []
        )
        .is_err()
    );
    list.set_locked(selected.id, true).unwrap();
    assert_eq!(
        resolve(
            &list,
            selected.id,
            &source,
            (Time(FPS), Time(3 * FPS)),
            Time(0),
            []
        ),
        Err(CutError::Locked)
    );
}

#[test]
fn nearest_word_or_silence_edge_wins_only_within_tolerance() {
    let source = source(0, 10 * FPS);
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let selected = cut(&source, 2 * FPS, 6 * FPS, CutReason::Pause);
    list.add(selected.clone()).unwrap();
    let anchors = [Time(3 * FPS), Time(5 * FPS), Time(5 * FPS + FPS / 10)];
    let result = resolve(
        &list,
        selected.id,
        &source,
        (Time(3 * FPS + FPS / 100), Time(5 * FPS + FPS / 100)),
        Time(FPS / 50),
        anchors,
    )
    .unwrap();
    assert_eq!(result, range(3 * FPS, 5 * FPS));
    let outside = resolve(
        &list,
        selected.id,
        &source,
        (Time(3 * FPS + FPS / 5), Time(5 * FPS + FPS / 5)),
        Time(FPS / 50),
        anchors,
    )
    .unwrap();
    assert_eq!(outside, range(3 * FPS + FPS / 5, 5 * FPS + FPS / 5));
    // The unchanged opposite edge is never pulled toward a nearby word.
    let unchanged = resolve(
        &list,
        selected.id,
        &source,
        (Time(2 * FPS), Time(5 * FPS)),
        Time(FPS / 2),
        [Time(2 * FPS + FPS / 5)],
    )
    .unwrap();
    assert_eq!(unchanged.start(), Time(2 * FPS));
}

#[test]
fn fractional_frame_rate_and_partial_source_tail_stay_exact() {
    let mut source = source(0, 10 * FPS);
    source.frame_rate = FrameRate::new(30_000, 1001).unwrap();
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let selected = cut(&source, FPS, 5 * FPS, CutReason::Pause);
    list.add(selected.clone()).unwrap();
    let result = resolve(
        &list,
        selected.id,
        &source,
        (Time(-100), Time(i64::MAX)),
        Time(FPS),
        [Time(10 * FPS)],
    )
    .unwrap();
    let step = source.frame_rate.frame_duration().0;
    assert_eq!(result.start(), Time(0));
    assert_eq!(result.end().0 % step, 0);
    assert!(result.end() <= source.duration);
    assert!(source.duration.0 - result.end().0 < step);
}

proptest! {
    #[test]
    fn arbitrary_drags_cannot_cross_neighbors_or_escape_frames(start in any::<i64>(), end in any::<i64>(), tolerance in 0i64..(FPS * 2)) {
        let source = source(0, 20 * FPS);
        let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
        let selected = cut(&source, 5 * FPS, 10 * FPS, CutReason::Pause);
        list.add(cut(&source, FPS, 3 * FPS, CutReason::Pause)).unwrap();
        list.add(selected.clone()).unwrap();
        list.add(cut(&source, 15 * FPS, 18 * FPS, CutReason::Pause)).unwrap();
        let original = list.clone();
        if let Ok(result) = resolve(&list, selected.id, &source, (Time(start), Time(end)), Time(tolerance), [Time(4 * FPS), Time(11 * FPS)]) {
            prop_assert!(result.start() >= Time(3 * FPS));
            prop_assert!(result.end() <= Time(15 * FPS));
            prop_assert!(result.start() < result.end());
            prop_assert_eq!(result.start().0 % source.frame_rate.frame_duration().0, 0);
            prop_assert_eq!(result.end().0 % source.frame_rate.frame_duration().0, 0);
        }
        prop_assert_eq!(list, original);
    }
}

#[test]
fn review_grid_is_fifty_milliseconds_and_minimum_is_two_hundred() {
    let source = source(0, 10 * FPS);
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let cut = cut(&source, FPS, 3 * FPS, CutReason::Pause);
    list.add(cut.clone()).unwrap();
    let actual = resolve(
        &list,
        cut.id,
        &source,
        (Time(FPS * 107 / 100), Time(3 * FPS)),
        Time::ZERO,
        [],
    )
    .unwrap();
    assert_eq!(actual.start(), Time(FPS * 105 / 100));
    assert!(
        resolve(
            &list,
            cut.id,
            &source,
            (Time(FPS), Time(FPS * 115 / 100)),
            Time::ZERO,
            []
        )
        .is_err()
    );
}
