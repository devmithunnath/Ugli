mod common;
use ugli_core::{
    model::{
        cut::{Confidence, CutOrigin, CutReason},
        piece::PieceAddress,
        word::{Sentence, Word},
    },
    rules::{Rules, retakes},
    time::{FLICKS_PER_SECOND as S, Time, TimeRange},
};
fn fixture(lines: &[&str]) -> (ugli_core::model::source::Source, Vec<Word>, Vec<Sentence>) {
    let source = common::source(0, S * 120);
    let mut words = vec![];
    let mut sentences = vec![];
    let mut tick = S;
    for (number, line) in lines.iter().enumerate() {
        let start = words.len();
        for token in line.split_whitespace() {
            words.push(Word::new(
                token.into(),
                TimeRange::new(Time(tick), Time(tick + S / 3)).unwrap(),
                source.id,
                PieceAddress {
                    source_order: 0,
                    index: 0,
                },
            ));
            tick += S / 2;
        }
        sentences
            .push(Sentence::from_words(number as u32 + 1, &words, start, words.len()).unwrap());
        tick += S;
    }
    (source, words, sentences)
}
#[test]
fn exact_adjacent_duplicates_keep_the_later_take() {
    for lines in [
        vec!["Set the camera here.", "Set the camera here."],
        vec!["SET the camera here!", "Set the camera here."],
    ] {
        let (source, words, sentences) = fixture(&lines);
        let cuts = retakes::suggest(&source, &words, &sentences, &Rules::default(), None);
        assert_eq!(cuts.len(), 1);
        let cut = &cuts[0];
        assert_eq!(cut.reason, CutReason::Retake);
        assert_eq!(cut.origin, CutOrigin::Rule);
        assert_eq!(cut.confidence, Confidence::Unsure);
        assert!(cut.range.contains_range(sentences[0].range));
        assert!(cut.range.end() < sentences[1].range.start());
        assert_eq!(
            cut.retained_context.as_ref().unwrap().range,
            sentences[1].range
        );
    }
}
#[test]
fn no_deleted_unique_words_short_emphasis_nonadjacent_or_distant_repeats() {
    for lines in [
        vec!["Yes.", "Yes."],
        vec!["This camera needs batteries.", "This camera records sound."],
        vec!["We never change speed.", "We change speed."],
        vec![
            "Set the camera here.",
            "Check the light first.",
            "Set the camera here.",
        ],
    ] {
        let (source, words, sentences) = fixture(&lines);
        assert!(retakes::suggest(&source, &words, &sentences, &Rules::default(), None).is_empty());
    }
    let (source, mut words, mut sentences) =
        fixture(&["Set the camera here.", "Set the camera here."]);
    for word in &mut words[sentences[1].word_start..] {
        word.range = TimeRange::new(
            Time(word.range.start().0 + S * 9),
            Time(word.range.end().0 + S * 9),
        )
        .unwrap();
    }
    sentences[1] = Sentence::from_words(2, &words, sentences[1].word_start, words.len()).unwrap();
    assert!(retakes::suggest(&source, &words, &sentences, &Rules::default(), None).is_empty());
}
#[test]
fn repeated_attempt_chain_points_to_surviving_final_attempt_and_is_frame_aligned() {
    let (source, words, sentences) = fixture(&[
        "Set the camera here.",
        "Set the camera here.",
        "Set the camera here.",
    ]);
    let cuts = retakes::suggest(&source, &words, &sentences, &Rules::default(), None);
    assert_eq!(cuts.len(), 2);
    for cut in cuts {
        assert_eq!(cut.retained_context.unwrap().range, sentences[2].range);
        assert_eq!(
            cut.range.start().0 % source.frame_rate.frame_duration().0,
            0
        );
        assert_eq!(cut.range.end().0 % source.frame_rate.frame_duration().0, 0);
    }
}

#[test]
fn contiguous_asr_timing_does_not_require_an_invented_gap_and_cut_later_take_is_protected() {
    let (source, mut words, mut sentences) =
        fixture(&["Set the camera here.", "Set the camera here."]);
    let boundary = sentences[1].range.start();
    let last = sentences[0].word_end - 1;
    words[last].range = TimeRange::new(words[last].range.start(), boundary).unwrap();
    sentences[0] = Sentence::from_words(1, &words, 0, last + 1).unwrap();
    let cuts = retakes::suggest(&source, &words, &sentences, &Rules::default(), None);
    assert_eq!(cuts.len(), 1);
    assert!(cuts[0].range.end() <= boundary);
    assert!(boundary.0 - cuts[0].range.end().0 <= source.frame_rate.frame_duration().0);
    let mut current = ugli_core::cutlist::CutList::new(std::slice::from_ref(&source)).unwrap();
    assert!(retakes::kept_take_available(&cuts[0], &current));
    current
        .add(common::cut(
            &source,
            boundary.0,
            sentences[1].range.end().0,
            CutReason::OffTopic,
        ))
        .unwrap();
    assert!(!retakes::kept_take_available(&cuts[0], &current));
    let (candidate, _) = ugli_core::rules::reapply::plan(
        &current,
        std::slice::from_ref(&source),
        cuts,
        Rules::default().minimum_cut,
    )
    .unwrap();
    assert!(!candidate.all().any(|c| c.reason == CutReason::Retake));
}

#[test]
fn preserve_changed_meaning_inserted_words_expansions_and_numbers() {
    for lines in [
        [
            "This camera records sound.",
            "This camera never records sound.",
        ],
        [
            "This camera records sound.",
            "This camera records sound only sometimes.",
        ],
        [
            "Camera editing means.",
            "Camera editing usually means choosing an angle.",
        ],
        ["Use three lights here.", "Use two lights here."],
        ["Keep the camera on.", "Keep the camera off."],
        ["We should change speed.", "We should not change speed."],
    ] {
        let (source, words, sentences) = fixture(&lines);
        assert!(
            retakes::suggest(&source, &words, &sentences, &Rules::default(), None).is_empty(),
            "{lines:?}"
        );
    }
}

#[test]
fn trailing_clause_duplicate_across_sentence_boundary_is_suggested() {
    let (source, words, sentences) =
        fixture(&["Hi everyone, my name is Mithun.", "My name is Mithun."]);
    let cuts = retakes::suggest(&source, &words, &sentences, &Rules::default(), None);
    assert_eq!(cuts.len(), 1);
    assert_eq!(cuts[0].reason, CutReason::Retake);
    // Only the trailing "my name is Mithun." in sentence 1 is removed; "Hi everyone," stays.
    assert!(cuts[0].range.start() >= words[1].range.end());
    assert_eq!(
        cuts[0].retained_context.as_ref().unwrap().range,
        sentences[1].range
    );
}

#[test]
fn intra_sentence_restart_and_unpunctuated_repeat_are_suggested() {
    let (source, words, sentences) = fixture(&["Hi, I just want, I just wanted to share this."]);
    let cuts = retakes::suggest(&source, &words, &sentences, &Rules::default(), None);
    assert_eq!(cuts.len(), 1);
    assert_eq!(cuts[0].reason, CutReason::Retake);
    // Removes "I just want," while keeping "Hi," and "I just wanted to share this."
    assert!(cuts[0].range.start() >= words[0].range.end());
    assert!(cuts[0].range.end() <= words[4].range.start());

    let (source2, words2, sentences2) = fixture(&["My name is Mithun, my name is Mithun."]);
    let cuts2 = retakes::suggest(&source2, &words2, &sentences2, &Rules::default(), None);
    assert_eq!(cuts2.len(), 1);
    assert_eq!(cuts2[0].reason, CutReason::Retake);
    assert!(cuts2[0].range.end() <= words2[4].range.start());

    let (source3, words3, sentences3) =
        fixture(&["The problem that I was seeing, the problems that I was seeing."]);
    let cuts3 = retakes::suggest(&source3, &words3, &sentences3, &Rules::default(), None);
    assert_eq!(cuts3.len(), 1);
    assert!(cuts3[0].range.start() <= words3[0].range.start());
    assert!(cuts3[0].range.end() <= words3[6].range.start());
}
