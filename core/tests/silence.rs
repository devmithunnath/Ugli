mod common;
use std::{fs, path::PathBuf};
use ugli_core::{
    audio::{extract::Cancellation, silence::*, wav::PcmReader},
    pipeline::planner::{PlanError, PlannerOptions, plan_source},
    rules::{Rules, edges},
    time::{FLICKS_PER_SECOND, Time, TimeRange},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new(rate: u32, samples: &[i16]) -> Self {
        let path = std::env::temp_dir().join(format!("ugli-silence-{}.wav", uuid::Uuid::now_v7()));
        let size = (samples.len() * 2) as u32;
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
        for value in samples {
            bytes.extend(value.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        Self(path)
    }
    fn detect(&self) -> SilenceMap {
        detect(&self.0, SilenceOptions::default(), &Cancellation::default()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn time(seconds: f64) -> Time {
    Time::from_seconds_f64(seconds).unwrap()
}
fn three_pauses(gain: i16) -> Vec<i16> {
    (0..83200)
        .map(|index| {
            let quiet = (16000..22400).contains(&index)
                || (38400..44800).contains(&index)
                || (60800..67200).contains(&index);
            let amplitude = if quiet { 8 } else { 2000 } * gain;
            if index % 2 == 0 {
                amplitude
            } else {
                -amplitude
            }
        })
        .collect()
}

#[test]
fn room_tone_and_short_clicks_do_not_hide_long_pauses() {
    // About 20dB speech/noise separation: the previous fixed -25dB threshold
    // found no silence. Isolated 30ms transients must not fragment room tone.
    let samples: Vec<_> = (0..16000 * 8)
        .map(|i| {
            let pause = (16000..48000).contains(&i) || (80000..112000).contains(&i);
            let click = pause && i % 8000 < 480;
            let level = if !pause || click { 1000 } else { 100 };
            if i % 2 == 0 { level } else { -level }
        })
        .collect();
    let map = Fixture::new(16000, &samples).detect();
    assert_eq!(map.ranges.len(), 2);
    assert!(map.ranges.iter().all(|r| r.duration() >= time(1.9)));
    let louder: Vec<_> = samples.iter().map(|x| x * 4).collect();
    assert_eq!(map.ranges, Fixture::new(16000, &louder).detect().ranges);
    // A sustained louder sound splits the candidates; never bridge arbitrary
    // missing transcript/audio between two quiet regions.
    let mut interrupted = samples;
    interrupted[32000..35200].fill(1000);
    let split = Fixture::new(16000, &interrupted).detect();
    assert_eq!(split.ranges.len(), 3);
    assert!(
        split
            .ranges
            .iter()
            .all(|r| !r.overlaps(ugli_core::time::TimeRange::new(time(2.0), time(2.2)).unwrap()))
    );
}

#[test]
fn finds_three_known_pauses_without_speech_false_positives_and_is_gain_relative() {
    let normal = Fixture::new(16000, &three_pauses(1)).detect();
    let louder = Fixture::new(16000, &three_pauses(4)).detect();
    assert_eq!(normal.ranges, louder.ranges);
    assert_eq!(normal.ranges.len(), 3);
    for (actual, (start, end)) in normal
        .ranges
        .iter()
        .zip([(1.0, 1.4), (2.4, 2.8), (3.8, 4.2)])
    {
        assert!((actual.start().0 - time(start).0).abs() <= WINDOW_FLICKS);
        assert!((actual.end().0 - time(end).0).abs() <= WINDOW_FLICKS);
    }
    assert_eq!(normal.loudness_dbfs.len(), 520);
    assert_eq!(normal.duration, time(5.2));
    assert!((louder.speech_level_dbfs - normal.speech_level_dbfs - 12.0412).abs() < 0.001);
    assert!(
        Fixture::new(16000, &vec![1000; 32000])
            .detect()
            .ranges
            .is_empty()
    );
}

#[test]
fn preserves_leading_and_trailing_silence_but_filters_short_gaps() {
    let mut samples = vec![1000; 3 * 16000 + 80];
    samples[..4800].fill(0); // exactly 300 ms
    samples[16000..20640].fill(0); // 290 ms: too short
    samples[40000..].fill(0); // 505 ms including partial final window
    let map = Fixture::new(16000, &samples).detect();
    assert_eq!(map.ranges.len(), 2);
    assert_eq!(map.ranges[0].start(), Time::ZERO);
    assert_eq!(map.ranges[0].end(), time(0.3));
    assert_eq!(map.ranges[1].start(), time(2.5));
    assert_eq!(map.ranges[1].end(), time(3.005));
    assert_eq!(map.loudness_dbfs.len(), 301);
}

#[test]
fn digital_silence_and_mostly_silent_clips_do_not_produce_nan_or_miss_zero_audio() {
    let map = Fixture::new(16000, &vec![0; 16000]).detect();
    assert_eq!(map.speech_level_dbfs, DBFS_FLOOR);
    assert_eq!(map.ranges.len(), 1);
    assert_eq!(map.ranges[0].duration(), time(1.0));
    assert!(map.loudness_dbfs.iter().all(|value| value.is_finite()));
    let mut samples = vec![0; 16000];
    samples[7200..8800].fill(32000);
    let map = Fixture::new(16000, &samples).detect();
    assert_eq!(map.ranges.len(), 2);
    assert_eq!(map.ranges[0].end(), time(0.45));
    assert_eq!(map.ranges[1].start(), time(0.55));
    // 80% real microphone room tone + 20% speech must still detect silence ranges
    // (a 75th-percentile speech estimator would collapse onto room tone and miss all silence).
    let mut sparse = vec![40i16; 16000 * 10];
    for (i, s) in sparse.iter_mut().enumerate() {
        let speech = (80000..112000).contains(&i); // only 2s speech out of 10s (20%)
        let amp = if speech { 4000 } else { 40 };
        *s = if i % 2 == 0 { amp } else { -amp };
    }
    let sparse_map = Fixture::new(16000, &sparse).detect();
    assert_eq!(
        sparse_map.ranges.len(),
        2,
        "expected leading and trailing silence in 80%-silent room-tone clip: {:?}",
        sparse_map.ranges
    );
    assert!(sparse_map.ranges[0].duration() >= time(4.8));
    assert!(sparse_map.ranges[1].duration() >= time(2.8));
}

#[test]
fn non_integral_window_rates_and_partial_frames_cover_all_samples_without_drift() {
    for rate in [8000, 16000, 22050, 44100, 48000, 192000] {
        let fixture = Fixture::new(rate, &vec![i16::MIN; rate as usize + 1]);
        let map = fixture.detect();
        assert_eq!(map.loudness_dbfs.len(), 101);
        assert!(map.loudness_dbfs.iter().all(|value| *value == 0.0));
        assert_eq!(
            map.duration.0,
            (i64::from(rate) + 1) * FLICKS_PER_SECOND / i64::from(rate)
        );
        let mut reader = PcmReader::open(&fixture.0).unwrap();
        let mut output = [0i16; 9001];
        let mut total = 0;
        loop {
            let count = reader.read_samples(&mut output).unwrap();
            if count == 0 {
                break;
            }
            assert!(output[..count].iter().all(|sample| *sample == i16::MIN));
            total += count;
        }
        assert_eq!(total, rate as usize + 1);
    }
}

#[test]
fn rejects_corruption_invalid_parameters_and_memory_overruns_and_honors_cancellation() {
    let fixture = Fixture::new(16000, &vec![0; 16000]);
    for offset in [f32::NAN, f32::INFINITY, -1.0, 0.0, 121.0] {
        assert_eq!(
            detect(
                &fixture.0,
                SilenceOptions {
                    db_below_speech: offset,
                    ..Default::default()
                },
                &Cancellation::default()
            ),
            Err(SilenceError::InvalidSettings)
        );
    }
    assert_eq!(
        detect(
            &fixture.0,
            SilenceOptions {
                minimum_duration: Time::ZERO,
                ..Default::default()
            },
            &Cancellation::default()
        ),
        Err(SilenceError::InvalidSettings)
    );
    assert_eq!(
        detect(
            &fixture.0,
            SilenceOptions {
                max_windows: 99,
                ..Default::default()
            },
            &Cancellation::default()
        ),
        Err(SilenceError::LimitExceeded)
    );
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert_eq!(
        detect(&fixture.0, SilenceOptions::default(), &cancelled),
        Err(SilenceError::Cancelled)
    );
    fs::write(&fixture.0, b"not PCM audio").unwrap();
    assert_eq!(
        detect(
            &fixture.0,
            SilenceOptions::default(),
            &Cancellation::default()
        ),
        Err(SilenceError::AudioUnreadable)
    );
}

#[test]
fn clamped_to_source_duration_keeps_one_frame_aac_tail_valid_for_planner_and_edges() {
    // Reproduces an unequal-track MP4 whose AAC-decoded PCM extends ~10.6 ms
    // past probed `source.duration` (within extract.rs's 1-frame tolerance)
    // and ends in silence.
    let mut samples = vec![2400i16; 533_162]; // 33.322625 s at 16 kHz
    for (i, s) in samples.iter_mut().enumerate() {
        if i % 2 == 1 {
            *s = -*s;
        }
    }
    samples[496_000..].fill(0); // quiet from 31.0 s through 33.322625 s
    let raw = Fixture::new(16000, &samples).detect();
    let src = common::source(0, Time::from_seconds_f64(33.312_042).unwrap().0);
    assert_eq!(
        plan_source(&src, &raw.ranges, PlannerOptions::default()),
        Err(PlanError::InvalidSilences),
        "unclamped trailing silence exceeds source.duration"
    );

    let clamped = raw.clamped_to(src.duration);
    assert_eq!(clamped.duration, src.duration);
    assert_eq!(clamped.ranges.last().unwrap().end(), src.duration);
    assert_eq!(
        usize::try_from((clamped.duration.0 - 1) / WINDOW_FLICKS + 1).ok(),
        Some(clamped.loudness_dbfs.len()),
        "window grid length must remain aligned with clamped duration for edges::clean"
    );
    let pieces = plan_source(&src, &clamped.ranges, PlannerOptions::default())
        .expect("clamped silence map must plan cleanly");
    assert_eq!(pieces.len(), 1);
    assert_eq!(pieces[0].owned.end(), src.duration);

    let cleaned = edges::clean(
        &src,
        TimeRange::new(time(31.2), src.duration).unwrap(),
        true,
        &Rules::default(),
        Some(&clamped),
        &[],
    );
    assert!(
        cleaned.is_some(),
        "edges::clean must accept clamped silence map"
    );
}
