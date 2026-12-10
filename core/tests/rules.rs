mod common;
fn source(order: u32, seconds: i64) -> ugli_core::model::source::Source {
    common::source(order, seconds * FPS)
}
fn range(start: i64, end: i64) -> TimeRange {
    common::range(start * FPS, end * FPS)
}
use ugli_core::{
    audio::silence::SilenceMap,
    model::{piece::PieceAddress, word::Word},
    rules::{self, Rules},
    time::{FLICKS_PER_SECOND as FPS, FrameRate, Time, TimeRange},
};
fn seconds(value: f64) -> Time {
    Time::from_seconds_f64(value).unwrap()
}
#[test]
fn acoustic_pauses_never_remove_timed_soft_speech_or_its_safety_margin() {
    let source = source(0, 10);
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: vec![],
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -38.0,
        ranges: vec![range(0, 10)],
    };
    let words = vec![Word::new(
        "softly".into(),
        range(3, 5),
        source.id,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    )];
    let rules = Rules::default();
    let cuts = rules::pauses_with_words(&source, &map, &rules, &words);
    assert_eq!(cuts.len(), 2);
    for cut in &cuts {
        assert!(!cut.range.overlaps(words[0].range));
    }
    assert!(cuts[0].range.end() < seconds(2.9));
    assert!(cuts[1].range.start() > seconds(5.1));
}
#[test]
fn only_silence_touching_the_recording_ends_uses_the_short_edge_threshold() {
    let source = source(0, 10);
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: vec![],
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -10.0,
        ranges: vec![range(0, 1), range(2, 3), range(7, 8), range(9, 10)],
    };
    let word = Word::new(
        "Speaking".into(),
        range(4, 6),
        source.id,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    );
    let rules = Rules {
        pause_threshold: seconds(10.0),
        ..Rules::default()
    };
    let cuts = rules::pauses_with_words(&source, &map, &rules, &[word]);
    assert_eq!(cuts.len(), 2);
    assert!(map.ranges[0].contains_range(cuts[0].range));
    assert!(map.ranges[3].contains_range(cuts[1].range));
    assert!(
        cuts.iter()
            .all(|cut| cut.note.as_deref().unwrap().contains("exceeds 0.30s"))
    );
}

#[test]
fn three_long_pauses_preserve_breathing_room_and_short_pause_stays() {
    let source = source(0, 20);
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: vec![],
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -10.0,
        ranges: vec![
            range(1, 3),
            range(5, 7),
            range(10, 14),
            TimeRange::new(seconds(16.0), seconds(16.5)).unwrap(),
        ],
    };
    let cuts = rules::pauses(&source, &map, &Rules::default());
    assert_eq!(cuts.len(), 3);
    for (cut, silence) in cuts.iter().zip(&map.ranges) {
        assert!(silence.duration().0 - cut.range.duration().0 >= FPS / 4);
        assert!(silence.contains_range(cut.range));
    }
}
#[test]
fn case_punctuation_custom_words_and_conditional_keep_are_respected() {
    let source = source(0, 30);
    let address = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let words: Vec<_> = ["So,", "UM!", "so", "actually", "uh"]
        .iter()
        .enumerate()
        .map(|(i, t)| {
            Word::new(
                t.to_string(),
                range(i as i64 * 2, i as i64 * 2 + 1),
                source.id,
                address,
            )
        })
        .collect();
    let mut rules = Rules::default();
    rules.fillers.extend(["so".into(), "actually".into()]);
    rules.keep = vec![("so".into(), true)];
    let cuts = rules::fillers(&source, &words, &rules);
    assert_eq!(cuts.len(), 3); // both 'so' words start a sentence
    assert!(
        cuts.iter()
            .any(|c| c.note.as_ref().unwrap().contains("UM!"))
    );
    rules.keep.push(("actually".into(), false));
    assert_eq!(rules::fillers(&source, &words, &rules).len(), 2);
}
#[test]
fn tiny_fillers_drop_and_edges_round_inward_at_each_source_rate() {
    for rate in [
        FrameRate::new(24, 1).unwrap(),
        FrameRate::new(30000, 1001).unwrap(),
    ] {
        let mut source = source(0, 10);
        source.frame_rate = rate;
        let words = vec![
            Word::new(
                "um".into(),
                TimeRange::new(seconds(1.013), seconds(1.9)).unwrap(),
                source.id,
                PieceAddress {
                    source_order: 0,
                    index: 0,
                },
            ),
            Word::new(
                "uh".into(),
                TimeRange::new(seconds(3.0), seconds(3.2)).unwrap(),
                source.id,
                PieceAddress {
                    source_order: 0,
                    index: 0,
                },
            ),
        ];
        let cuts = rules::fillers(&source, &words, &Rules::default());
        assert_eq!(cuts.len(), 1);
        assert_eq!(cuts[0].range.start().0 % rate.frame_duration().0, 0);
        assert_eq!(cuts[0].range.end().0 % rate.frame_duration().0, 0);
        assert!(cuts[0].range.start() >= seconds(1.113));
        assert!(cuts[0].range.end() <= seconds(1.8));
    }
}

#[test]
fn stretched_word_edges_release_acoustic_silence_but_keep_audible_and_quiet_words() {
    let source = source(0, 8);
    let mut levels = vec![-65.0; 800];
    levels[300..350].fill(-20.0);
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: levels,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![range(0, 3), range(4, 8)],
    };
    let words = vec![
        Word::new(
            "speaking".into(),
            range(1, 4),
            source.id,
            PieceAddress {
                source_order: 0,
                index: 0,
            },
        ),
        Word::new(
            "softly".into(),
            range(5, 7),
            source.id,
            PieceAddress {
                source_order: 0,
                index: 0,
            },
        ),
    ];
    let cuts = rules::pauses_with_words(&source, &map, &Rules::default(), &words);
    assert!(
        cuts.iter()
            .any(|c| c.range.start() < seconds(1.5) && c.range.end() > seconds(2.5))
    );
    assert!(
        cuts.iter()
            .all(|c| !c.range.overlaps(range(3, 4)) && !c.range.overlaps(range(5, 7)))
    );
}

#[test]
fn long_internal_asr_silence_is_released_only_with_strong_acoustic_contrast() {
    let source = source(0, 5);
    let mut levels = vec![-65.0; 500];
    levels[100..130].fill(-20.0);
    levels[280..300].fill(-20.0);
    let mut map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: levels,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![TimeRange::new(seconds(1.3), seconds(2.8)).unwrap()],
    };
    let words = vec![Word::new(
        "word".into(),
        range(1, 3),
        source.id,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    )];
    let cuts = rules::pauses_with_words(&source, &map, &Rules::default(), &words);
    assert_eq!(cuts.len(), 1);
    assert!(cuts[0].range.start() > seconds(1.3) && cuts[0].range.end() < seconds(2.8));
    map.loudness_dbfs[130..280].fill(-35.0);
    assert!(rules::pauses_with_words(&source, &map, &Rules::default(), &words).is_empty());
}

#[test]
fn retake_absorbs_trailing_silence_and_orphaned_pause_up_to_audible_onset_of_stretched_word() {
    use ugli_core::{
        cutlist::CutList,
        model::cut::{Confidence, Cut, CutOrigin, CutReason},
    };
    let source = source(0, 14);
    let mut levels = vec![-65.0; 1400];
    // Retake speech 0.4s..7.8s, dead silence 7.8s..10.3s, kept speech "Hey everyone" 10.3s..13.0s.
    levels[40..780].fill(-20.0);
    levels[1030..1300].fill(-20.0);
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: levels,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![
            TimeRange::new(seconds(0.0), seconds(0.4)).unwrap(),
            TimeRange::new(seconds(7.8), seconds(10.3)).unwrap(),
        ],
    };
    let addr = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let words = vec![
        Word::new(
            "Okay".into(),
            TimeRange::new(seconds(0.4), seconds(2.0)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "just".into(),
            TimeRange::new(seconds(6.0), seconds(7.8)).unwrap(),
            source.id,
            addr,
        ),
        // ASR stretched "Hey" to start at 9.1s even though audio only starts at 10.3s!
        Word::new(
            "Hey".into(),
            TimeRange::new(seconds(9.1), seconds(10.7)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "everyone".into(),
            TimeRange::new(seconds(10.7), seconds(13.0)).unwrap(),
            source.id,
            addr,
        ),
    ];
    let rules = Rules::default();
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    for pause in rules::pauses_with_words(&source, &map, &rules, &words) {
        cuts.add(pause).unwrap();
    }
    // AI retake covering the failed take words 0.4..7.8.
    cuts.add(Cut::new(
        source.id,
        TimeRange::new(seconds(0.4), seconds(7.8)).unwrap(),
        CutReason::Retake,
        CutOrigin::Ai,
        Confidence::Sure,
    ))
    .unwrap();
    rules::coalesce::absorb_adjacent_silence(&source, &mut cuts, &words, Some(&map), &rules);
    let final_cuts: Vec<_> = cuts.for_source(source.id).to_vec();
    // Should be a single clean Retake cut from 0.0 right up to just before 10.3s ("Hey" onset),
    // with zero silent gap between retake and pause and zero 1.2s dead air before "Hey".
    assert_eq!(final_cuts.len(), 1, "got cuts: {final_cuts:?}");
    assert_eq!(final_cuts[0].reason, CutReason::Retake);
    assert_eq!(final_cuts[0].range.start(), Time::ZERO);
    assert!(
        final_cuts[0].range.end() >= seconds(10.1) && final_cuts[0].range.end() <= seconds(10.28),
        "expected cut end right before 10.3s audible onset, got {:?}",
        final_cuts[0].range.end().as_seconds_f64()
    );
}

#[test]
fn leading_pause_and_retake_coalesce_without_touching_protected_cuts_or_untranscribed_speech() {
    use ugli_core::{
        cutlist::CutList,
        model::cut::{Confidence, Cut, CutOrigin, CutReason},
    };
    let source = source(0, 10);
    let mut levels = vec![-65.0; 1000];
    levels[100..200].fill(-20.0); // kept speech 1..2s
    levels[400..550].fill(-20.0); // retake speech 4..5.5s
    levels[620..750].fill(-20.0); // kept speech 6.2..7.5s
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: levels,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![
            TimeRange::new(seconds(2.0), seconds(4.0)).unwrap(),
            TimeRange::new(seconds(5.5), seconds(6.2)).unwrap(),
        ],
    };
    let addr = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let words = vec![
        Word::new("Great".into(), range(1, 2), source.id, addr),
        Word::new(
            "bad".into(),
            TimeRange::new(seconds(4.0), seconds(5.5)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "good".into(),
            TimeRange::new(seconds(6.2), seconds(7.5)).unwrap(),
            source.id,
            addr,
        ),
    ];
    let rules = Rules::default();
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    for pause in rules::pauses_with_words(&source, &map, &rules, &words) {
        cuts.add(pause).unwrap();
    }
    cuts.add(Cut::new(
        source.id,
        TimeRange::new(seconds(4.0), seconds(5.5)).unwrap(),
        CutReason::Retake,
        CutOrigin::Ai,
        Confidence::Sure,
    ))
    .unwrap();
    rules::coalesce::absorb_adjacent_silence(&source, &mut cuts, &words, Some(&map), &rules);
    let result = cuts.for_source(source.id);
    // Leading pause (2..4s) + retake (4..5.5s) + trailing silence (5.5..6.2s) -> ONE clean cut!
    assert_eq!(result.len(), 1, "got: {result:?}");
    assert_eq!(result[0].reason, CutReason::Retake);
    assert!(result[0].range.start() > seconds(2.05) && result[0].range.start() <= seconds(2.25));
    assert!(result[0].range.end() >= seconds(6.05) && result[0].range.end() <= seconds(6.2));

    // Untranscribed loud audio in a gap must NOT be absorbed.
    let mut loud_gap = map.clone();
    loud_gap.loudness_dbfs[565..610].fill(-18.0);
    let mut cuts2 = CutList::new(std::slice::from_ref(&source)).unwrap();
    cuts2
        .add(Cut::new(
            source.id,
            TimeRange::new(seconds(4.0), seconds(5.5)).unwrap(),
            CutReason::Retake,
            CutOrigin::Ai,
            Confidence::Sure,
        ))
        .unwrap();
    rules::coalesce::absorb_adjacent_silence(&source, &mut cuts2, &words, Some(&loud_gap), &rules);
    assert_eq!(
        cuts2.for_source(source.id)[0].range.end(),
        seconds(5.5),
        "must not swallow untranscribed loud speech"
    );
}

#[test]
fn retake_and_pause_bridge_across_deleted_word_tail_exhale_and_tight_pause_margin() {
    use ugli_core::{
        cutlist::CutList,
        model::cut::{Confidence, Cut, CutOrigin, CutReason},
    };
    let source = source(0, 14);
    let mut levels = vec![-65.0; 1400];
    levels[40..780].fill(-20.0); // retake speech 0.4..7.8s
    // 120ms exhale/breath right after retake at 7.85..7.97s (-28 dB, louder than silence threshold!)
    levels[785..797].fill(-28.0);
    levels[1000..1300].fill(-20.0); // kept speech "Hey everyone" 10.0..13.0s
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: levels,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![
            TimeRange::new(seconds(0.0), seconds(0.4)).unwrap(),
            TimeRange::new(seconds(8.0), seconds(10.0)).unwrap(),
        ],
    };
    let addr = PieceAddress {
        source_order: 0,
        index: 0,
    };
    // Deleted last word extends slightly past retake end (7.86 vs retake end 7.80),
    // simulating frame rounding or safety trim on the retake edge.
    let words = vec![
        Word::new(
            "Okay".into(),
            TimeRange::new(seconds(0.4), seconds(2.0)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "just".into(),
            TimeRange::new(seconds(6.0), seconds(7.86)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "Hey".into(),
            TimeRange::new(seconds(10.0), seconds(10.5)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "everyone".into(),
            TimeRange::new(seconds(10.5), seconds(13.0)).unwrap(),
            source.id,
            addr,
        ),
    ];
    // Pause cut ends at 9.95s (Tight 50ms pad), while coalesce runs with 100ms safety_gap (80ms lead_margin).
    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    cuts.add(Cut::new(
        source.id,
        TimeRange::new(seconds(0.0), seconds(7.80)).unwrap(),
        CutReason::Retake,
        CutOrigin::Ai,
        Confidence::Sure,
    ))
    .unwrap();
    cuts.add(Cut::new(
        source.id,
        TimeRange::new(seconds(8.40), seconds(9.95)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    ))
    .unwrap();
    rules::coalesce::absorb_adjacent_silence(
        &source,
        &mut cuts,
        &words,
        Some(&map),
        &Rules::default(),
    );
    let final_cuts = cuts.for_source(source.id);
    assert_eq!(
        final_cuts.len(),
        1,
        "must merge Retake + exhale gap + Pause into one cut: {final_cuts:?}"
    );
    assert_eq!(final_cuts[0].reason, CutReason::Retake);
    assert_eq!(final_cuts[0].range.start(), Time::ZERO);
    assert_eq!(final_cuts[0].range.end(), seconds(9.95));
    assert!(
        !final_cuts[0].user_edited && !final_cuts[0].is_protected(),
        "automatic coalescing must never mark cuts user_edited or protected"
    );
}

#[test]
fn detected_silences_fillers_and_retakes_start_active_but_stay_refineable() {
    use ugli_core::{
        cutlist::CutList,
        model::cut::{CutReason, CutStatus},
    };
    let source = source(0, 10);
    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: vec![],
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![range(0, 2)],
    };
    let addr = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let words = vec![
        Word::new(
            "hmm".into(),
            TimeRange::new(seconds(2.2), seconds(2.6)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "hello".into(),
            TimeRange::new(seconds(3.0), seconds(3.5)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "world".into(),
            TimeRange::new(seconds(3.5), seconds(4.0)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "again".into(),
            TimeRange::new(seconds(4.0), seconds(4.5)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "hello".into(),
            TimeRange::new(seconds(5.0), seconds(5.5)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "world".into(),
            TimeRange::new(seconds(5.5), seconds(6.0)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "again".into(),
            TimeRange::new(seconds(6.0), seconds(6.5)).unwrap(),
            source.id,
            addr,
        ),
    ];
    let rules = Rules::default();
    let pauses = rules::pauses_with_words(&source, &map, &rules, &words);
    assert!(!pauses.is_empty());
    assert!(
        pauses
            .iter()
            .all(|c| c.status == CutStatus::Approved && c.auto_approved && !c.is_protected())
    );

    let fillers = rules::fillers(&source, &words, &rules);
    assert_eq!(fillers.len(), 1);
    assert_eq!(fillers[0].reason, CutReason::Filler);
    assert_eq!(fillers[0].status, CutStatus::Approved);
    assert!(fillers[0].auto_approved && !fillers[0].is_protected());

    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    for c in pauses.into_iter().chain(fillers) {
        cuts.add(c).unwrap();
    }
    // User explicitly toggling a cut to Undone protects it from future automatic passes.
    let first_id = cuts.for_source(source.id)[0].id;
    cuts.set_status(first_id, CutStatus::Undone).unwrap();
    let updated = cuts.get(first_id).unwrap();
    assert_eq!(updated.status, CutStatus::Undone);
    assert!(!updated.auto_approved);
    assert!(updated.is_protected());
}

#[test]
fn recording_studio_configured_fillers_cut_short_um_umm_and_hesitational_so_cleanly_while_keeping_mid_sentence_so()
 {
    use ugli_core::{
        cutlist::CutList,
        model::cut::{CutReason, CutStatus},
    };

    let source = source(0, 12);
    let mut levels = vec![-65.0_f32; 1200];
    // "Hello." 0.50..1.10s
    levels[50..110].fill(-20.0);
    // Short "um" (ASR 1.35..1.53s, 180ms!) audible 1.35..1.58s
    levels[135..158].fill(-22.0);
    // "this" 1.80..2.10s, "is" 2.12..2.25s, "so" 2.27..2.42s, "good." 2.44..2.85s (mid-sentence "so good" -> KEEP!)
    levels[180..285].fill(-20.0);
    // 0.55s silence 2.85..3.40s
    // Hesitational "So," (ASR 3.40..3.52s, 120ms; actual spoken "sooo" 3.40..3.72s)
    levels[340..372].fill(-21.0);
    // 0.55s silence 3.72..4.27s
    // "next" 4.27..4.70s
    levels[427..470].fill(-20.0);
    // "umm" (ASR 5.00..5.20s, 200ms) audible 5.00..5.22s
    levels[500..522].fill(-22.0);
    // "done." 5.60..6.10s
    levels[560..610].fill(-20.0);

    let map = SilenceMap {
        duration: source.duration,
        loudness_dbfs: levels,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![
            TimeRange::new(seconds(0.0), seconds(0.50)).unwrap(),
            TimeRange::new(seconds(1.10), seconds(1.35)).unwrap(),
            TimeRange::new(seconds(1.58), seconds(1.80)).unwrap(),
            TimeRange::new(seconds(2.85), seconds(3.40)).unwrap(),
            TimeRange::new(seconds(3.72), seconds(4.27)).unwrap(),
            TimeRange::new(seconds(4.70), seconds(5.00)).unwrap(),
            TimeRange::new(seconds(5.22), seconds(5.60)).unwrap(),
            TimeRange::new(seconds(6.10), seconds(12.0)).unwrap(),
        ],
    };
    let addr = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let words = vec![
        Word::new(
            "Hello.".into(),
            TimeRange::new(seconds(0.50), seconds(1.10)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "um".into(),
            TimeRange::new(seconds(1.35), seconds(1.53)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "this".into(),
            TimeRange::new(seconds(1.80), seconds(2.10)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "is".into(),
            TimeRange::new(seconds(2.12), seconds(2.25)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "so".into(),
            TimeRange::new(seconds(2.27), seconds(2.42)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "good.".into(),
            TimeRange::new(seconds(2.44), seconds(2.85)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "So,".into(),
            TimeRange::new(seconds(3.40), seconds(3.52)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "next".into(),
            TimeRange::new(seconds(4.27), seconds(4.70)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "umm".into(),
            TimeRange::new(seconds(5.00), seconds(5.20)).unwrap(),
            source.id,
            addr,
        ),
        Word::new(
            "done.".into(),
            TimeRange::new(seconds(5.60), seconds(6.10)).unwrap(),
            source.id,
            addr,
        ),
    ];

    let rules = Rules {
        fillers: ["um", "uh", "like", "you know", "so", "basically"]
            .map(str::to_owned)
            .into(),
        ..Rules::default()
    };
    let ambiguous: Vec<String> = ["like", "you know", "so", "basically"]
        .map(str::to_owned)
        .into();

    let filler_cuts = rules::configured_fillers(&source, &words, &rules, &map, &ambiguous);
    // Must detect short "um", hesitational "So,", and variant "umm" — NOT mid-sentence "so" in "so good"!
    assert_eq!(filler_cuts.len(), 3, "got filler cuts: {filler_cuts:?}");
    assert!(
        filler_cuts
            .iter()
            .all(|c| c.reason == CutReason::Filler && c.status == CutStatus::Approved)
    );
    assert!(
        filler_cuts
            .iter()
            .all(|c| !c.range.overlaps(words[4].range)),
        "mid-sentence 'so' in 'so good' must stay intact"
    );

    let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
    for p in rules::pauses_with_words(&source, &map, &rules, &words) {
        cuts.add(p).unwrap();
    }
    for f in filler_cuts {
        cuts.add(f).unwrap();
    }
    rules::coalesce::absorb_adjacent_silence(&source, &mut cuts, &words, Some(&map), &rules);

    // The "So," filler cut must cover the full spoken "sooo" (through 3.72s) AND coalesce the 1.1s surrounding silence!
    let so_cut = cuts
        .for_source(source.id)
        .iter()
        .find(|c| c.range.overlaps(words[6].range))
        .expect("cut covering hesitational 'So,'");
    assert!(
        so_cut.range.end() >= seconds(4.10) && so_cut.range.end() <= seconds(4.27),
        "expected coalesced 'So,' cut to absorb full tail and trailing silence, got end={:.3}s",
        so_cut.range.end().as_seconds_f64()
    );
    assert!(
        so_cut.range.start() >= seconds(2.85) && so_cut.range.start() <= seconds(3.05),
        "expected coalesced 'So,' cut to trim leading silence after 'good.', got start={:.3}s",
        so_cut.range.start().as_seconds_f64()
    );
}
