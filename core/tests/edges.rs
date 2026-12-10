mod common;
use common::*;
use ugli_core::{
    audio::{
        extract::Cancellation,
        silence::{self, SilenceMap, SilenceOptions},
    },
    model::{piece::PieceAddress, word::Word},
    rules::{
        Rules,
        edges::{SNAP_WINDOW, clean},
    },
    time::{FLICKS_PER_SECOND as S, FrameRate, Time, TimeRange},
};
fn t(s: f64) -> Time {
    Time::from_seconds_f64(s).unwrap()
}
fn r(s: f64, e: f64) -> TimeRange {
    TimeRange::new(t(s), t(e)).unwrap()
}
fn audio() -> SilenceMap {
    let rate = 8000u32;
    let samples: Vec<i16> = (0..3 * rate)
        .map(|i| {
            let window = i / (rate / 100);
            let amp = match window {
                55 | 245 => 0,
                58 | 242 => 20,
                _ => 4000,
            };
            if i % 2 == 0 { amp } else { -amp }
        })
        .collect();
    let size = samples.len() as u32 * 2;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + size).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend([1, 0, 1, 0]);
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * 2).to_le_bytes());
    bytes.extend([2, 0, 16, 0]);
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    for sample in samples {
        bytes.extend(sample.to_le_bytes());
    }
    let path = std::env::temp_dir().join(format!("ugli-edges-{}.wav", uuid::Uuid::now_v7()));
    std::fs::write(&path, bytes).unwrap();
    let result =
        silence::detect(&path, SilenceOptions::default(), &Cancellation::default()).unwrap();
    std::fs::remove_file(path).unwrap();
    result
}
fn word(s: &ugli_core::model::source::Source, range: TimeRange) -> Word {
    Word::new(
        "generated".into(),
        range,
        s.id,
        PieceAddress {
            source_order: s.order,
            index: 0,
        },
    )
}

#[test]
fn generated_audio_selects_quiet_points_but_never_inside_known_words() {
    let mut s = source(0, 3 * S);
    s.frame_rate = FrameRate::new(100, 1).unwrap();
    let map = audio();
    let rules = Rules::default();
    let snapped = clean(&s, r(0.5, 2.5), true, &rules, Some(&map), &[]).unwrap();
    assert_eq!(snapped, r(0.55, 2.45));
    let words = [word(&s, r(0.53, 0.57)), word(&s, r(2.43, 2.47))];
    let protected = clean(&s, r(0.5, 2.5), true, &rules, Some(&map), &words).unwrap();
    assert_eq!(protected, r(0.58, 2.42));
    for edge in [protected.start(), protected.end()] {
        assert!(
            words
                .iter()
                .all(|w| !(w.range.start() < edge && edge < w.range.end()))
        );
    }
    assert!(protected.start().0 - t(0.5).0 <= SNAP_WINDOW.0);
    assert!(t(2.5).0 - protected.end().0 <= SNAP_WINDOW.0);
    let other = source(1, 3 * S);
    let foreign = [word(&other, r(0.53, 0.57))];
    assert_eq!(
        clean(&s, r(0.5, 2.5), true, &rules, Some(&map), &foreign),
        Some(snapped)
    );
}

#[test]
fn safety_gaps_remain_bounds_pauses_do_not_double_shrink_and_tiny_cuts_drop() {
    let mut s = source(0, 3 * S);
    s.frame_rate = FrameRate::new(100, 1).unwrap();
    let rules = Rules::default();
    assert_eq!(
        clean(&s, r(0.4, 2.6), false, &rules, None, &[]),
        Some(r(0.5, 2.5))
    );
    assert_eq!(
        clean(&s, r(0.4, 2.6), true, &rules, None, &[]),
        Some(r(0.4, 2.6))
    );
    assert!(clean(&s, r(0.4, 0.7), false, &rules, None, &[]).is_none());
    let map = audio();
    assert_eq!(
        clean(&s, r(0.4, 2.6), false, &rules, Some(&map), &[]),
        Some(r(0.55, 2.45))
    );
    let blocked = [word(&s, r(0.49, 0.59)), word(&s, r(2.41, 2.51))];
    // No legal quiet candidate: preserve baseline safety cleanup, don't snap into a word.
    assert_eq!(
        clean(&s, r(0.4, 2.6), false, &rules, Some(&map), &blocked),
        Some(r(0.5, 2.5))
    );
}

#[test]
fn frame_rounding_uses_actual_source_rate_and_checks_words_after_rounding() {
    let map = audio();
    for rate in [
        FrameRate::new(24, 1).unwrap(),
        FrameRate::new(30000, 1001).unwrap(),
    ] {
        let mut s = source(0, 3 * S);
        s.frame_rate = rate;
        let rules = Rules::default();
        let baseline = clean(&s, r(0.401, 2.599), false, &rules, None, &[]).unwrap();
        let words = [word(&s, r(0.53, 0.57)), word(&s, r(2.43, 2.47))];
        let actual = clean(&s, r(0.401, 2.599), false, &rules, Some(&map), &words).unwrap();
        assert!(baseline.contains_range(actual));
        for (edge, old) in [
            (actual.start(), baseline.start()),
            (actual.end(), baseline.end()),
        ] {
            assert_eq!(edge.0 % rate.frame_duration().0, 0);
            if edge != old {
                assert!(
                    words
                        .iter()
                        .all(|w| !(w.range.start() < edge && edge < w.range.end()))
                );
            }
        }
    }
}

#[test]
fn unusable_audio_and_invalid_settings_never_create_expanded_or_invalid_cuts() {
    let s = source(0, 3 * S);
    let rules = Rules::default();
    let original = r(0.4, 2.6);
    let baseline = clean(&s, original, false, &rules, None, &[]).unwrap();
    let mut map = audio();
    map.duration = Time(S);
    assert_eq!(
        clean(&s, original, false, &rules, Some(&map), &[]),
        Some(baseline)
    );
    map = audio();
    map.loudness_dbfs.clear();
    assert_eq!(
        clean(&s, original, false, &rules, Some(&map), &[]),
        Some(baseline)
    );
    map = audio();
    map.loudness_dbfs.fill(f32::NAN);
    assert_eq!(
        clean(&s, original, false, &rules, Some(&map), &[]),
        Some(baseline)
    );
    assert!(clean(&s, r(0.4, 3.1), false, &rules, None, &[]).is_none());
    let bad = Rules {
        safety_gap: Time(i64::MAX),
        ..rules.clone()
    };
    assert!(clean(&s, original, false, &bad, None, &[]).is_none());
    let bad = Rules {
        safety_gap: Time(-1),
        ..rules.clone()
    };
    assert!(clean(&s, original, false, &bad, None, &[]).is_none());
}
