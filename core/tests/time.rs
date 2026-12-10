use proptest::prelude::*;
use ugli_core::time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange};

#[test]
fn common_frame_rates_have_exact_durations() {
    for (num, den, ticks) in [
        (24000, 1001, 29_429_400),
        (25, 1, 28_224_000),
        (30000, 1001, 23_543_520),
        (30, 1, 23_520_000),
        (60, 1, 11_760_000),
        (60000, 1001, 11_771_760),
    ] {
        let rate = FrameRate::new(num, den).unwrap();
        assert_eq!(rate.frame_duration(), Time(ticks));
        assert_eq!(
            Time(ticks / 2 - 1).round_to_frame(rate).unwrap(),
            Time::ZERO
        );
        assert_eq!(Time(ticks / 2).round_to_frame(rate).unwrap(), Time(ticks));
        assert_eq!(Time(-1).floor_to_frame(rate).unwrap(), Time(-ticks));
        assert_eq!(Time(-1).ceil_to_frame(rate).unwrap(), Time::ZERO);
        assert_eq!(Time(ticks).round_to_frame(rate).unwrap(), Time(ticks));
    }
}
#[test]
fn invalid_rates_and_numeric_boundaries_return_errors() {
    for (num, den) in [(0, 1), (1, 0), (29, 1)] {
        assert!(FrameRate::new(num, den).is_err());
    }
    for seconds in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX] {
        assert!(Time::from_seconds_f64(seconds).is_err());
    }
    assert!(Time(i64::MAX).checked_add(Time(1)).is_err());
    assert!(Time(i64::MIN).checked_sub(Time(1)).is_err());
    assert!(
        Time(i64::MAX)
            .ceil_to_frame(FrameRate::new(30, 1).unwrap())
            .is_err()
    );
    assert!(
        Time(i64::MIN)
            .floor_to_frame(FrameRate::new(30, 1).unwrap())
            .is_err()
    );
    assert!(serde_json::from_str::<FrameRate>(r#"{"num":0,"den":1}"#).is_err());
}
#[test]
fn ranges_are_nonempty_half_open_and_validate_json() {
    assert!(TimeRange::new(Time(-1), Time(1)).is_err());
    assert!(TimeRange::new(Time(1), Time(1)).is_err());
    let range = TimeRange::new(Time(1), Time(4)).unwrap();
    assert!(range.contains(Time(1)));
    assert!(!range.contains(Time(4)));
    assert!(!range.overlaps(TimeRange::new(Time(4), Time(5)).unwrap()));
    assert!(serde_json::from_str::<TimeRange>(r#"{"start":5,"end":2}"#).is_err());
    assert_eq!(
        range.subtract(TimeRange::new(Time(2), Time(3)).unwrap()),
        vec![
            TimeRange::new(Time(1), Time(2)).unwrap(),
            TimeRange::new(Time(3), Time(4)).unwrap()
        ]
    );
}
proptest! {
    #[test]
    fn seconds_round_trip_within_one_flick(seconds in -1_000_000_f64..1_000_000_f64) {
        let converted=Time::from_seconds_f64(seconds).unwrap();
        prop_assert!((converted.as_seconds_f64()-seconds).abs() <= 1.0 / FLICKS_PER_SECOND as f64);
    }
    #[test]
    fn frame_rounding_lands_on_exact_boundaries(ticks in -10_000_000_000_000_i64..10_000_000_000_000_i64, index in 0usize..5) {
        let (num,den)=[(24000,1001),(25,1),(30000,1001),(30,1),(60,1)][index];
        let rate=FrameRate::new(num,den).unwrap(); let step=rate.frame_duration().0;
        let rounded=Time(ticks).round_to_frame(rate).unwrap();
        prop_assert_eq!(rounded.0 % step,0);
        prop_assert!((rounded.0-ticks).abs() <= step/2);
        prop_assert!(Time(ticks).floor_to_frame(rate).unwrap() <= Time(ticks));
        prop_assert!(Time(ticks).ceil_to_frame(rate).unwrap() >= Time(ticks));
    }
}
