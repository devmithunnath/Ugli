mod common;
use common::*;
use ugli_core::{
    model::{piece::PieceAddress, project::Project, word::Word},
    time::FLICKS_PER_SECOND,
    transcribe::sentences::*,
};

fn word(source: &ugli_core::model::source::Source, text: &str, start: i64, end: i64) -> Word {
    Word::new(
        text.into(),
        range(start, end),
        source.id,
        PieceAddress {
            source_order: source.order,
            index: 0,
        },
    )
}

#[test]
fn punctuation_and_closing_quotes_split_sentences_without_crossing_sources() {
    let s = [source(0, 100), source(1, 100)];
    let words = vec![
        word(&s[1], "next", 0, 5),
        word(&s[0], "Hello,", 0, 5),
        word(&s[0], "world.", 5, 10),
        word(&s[0], "Really?”", 10, 15),
        word(&s[0], "Yes!", 15, 20),
        word(&s[0], "3.14", 20, 25),
        word(&s[0], "units", 25, 30),
    ];
    let result = build(&s, &words, &[]).unwrap();
    assert_eq!(
        result
            .sentences
            .iter()
            .map(|s| (s.number, s.word_start, s.word_end))
            .collect::<Vec<_>>(),
        vec![(1, 0, 2), (2, 2, 3), (3, 3, 4), (4, 4, 6), (5, 6, 7)]
    );
    assert_eq!(result.sentences[4].source_id, s[1].id);
    assert_eq!(result.words[0].text, "Hello,");
    assert!(result.sentences.iter().all(|sentence| {
        result.words[sentence.word_start..sentence.word_end]
            .iter()
            .all(|w| w.source_id == sentence.source_id)
    }));
}

#[test]
fn pause_fallback_requires_more_than_25_unpunctuated_words_and_strictly_over_700ms() {
    let second = FLICKS_PER_SECOND;
    let source = source(0, 100 * second);
    for count in [25, 26] {
        for gap in [second * 7 / 10, second * 7 / 10 + 1] {
            let mut words: Vec<_> = (0..count)
                .map(|index| word(&source, "word", index * second, index * second + second / 2))
                .collect();
            let start = words.last().unwrap().range.end().0 + gap;
            words.push(word(&source, "tail", start, start + second / 2));
            let result = build(std::slice::from_ref(&source), &words, &[]).unwrap();
            assert_eq!(
                result.sentences.len(),
                if count > 25 && gap > second * 7 / 10 {
                    2
                } else {
                    1
                }
            );
        }
    }
}

#[test]
fn reordered_project_renumbers_globally_and_updates_word_indices_and_addresses() {
    let mut project = Project::new("test".into(), "natural".into());
    let s = [source(0, 100), source(1, 100), source(2, 100)];
    for source in &s {
        project.add_source(source.clone()).unwrap();
    }
    let words = vec![
        word(&s[0], "first.", 0, 10),
        word(&s[1], "second?", 0, 10),
        word(&s[2], "third!", 0, 10),
    ];
    let before = build(project.sources(), &words, &[]).unwrap();
    project
        .reorder_sources(&[s[2].id, s[0].id, s[1].id])
        .unwrap();
    let after = build(project.sources(), &before.words, &[]).unwrap();
    assert_eq!(
        after
            .words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>(),
        vec!["third!", "first.", "second?"]
    );
    assert_eq!(
        after
            .words
            .iter()
            .map(|w| w.piece.source_order)
            .collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(
        after.sentences.iter().map(|s| s.number).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_ne!(before.sentences, after.sentences);
    assert_eq!(after.sentences[0].source_id, s[2].id);
}

#[test]
fn unready_sections_break_sentences_but_ready_piece_joins_do_not() {
    let s = source(0, 100);
    let mut words = vec![word(&s, "before", 0, 10), word(&s, "after", 80, 90)];
    words[1].piece.index = 2;
    assert_eq!(
        build(std::slice::from_ref(&s), &words, &[])
            .unwrap()
            .sentences
            .len(),
        1
    );
    let pending = build(std::slice::from_ref(&s), &words, &[(s.id, range(30, 60))]).unwrap();
    assert_eq!(pending.sentences.len(), 2);
    assert_eq!(pending.sentences[0].range, range(0, 10));
    assert_eq!(pending.sentences[1].range, range(80, 90));
}

#[test]
fn empty_sources_and_invalid_transcript_inputs_are_explicit() {
    assert!(build(&[], &[], &[]).unwrap().sentences.is_empty());
    let s = source(0, 100);
    assert_eq!(
        build(&[], &[word(&s, "word", 0, 10)], &[]),
        Err(SentenceError::InvalidSources)
    );
    assert_eq!(
        build(&[s.clone(), s.clone()], &[], &[]),
        Err(SentenceError::InvalidSources)
    );
    for words in [
        vec![word(&s, "word", 0, 101)],
        vec![word(&s, " ", 0, 10)],
        vec![word(&s, "one", 0, 10), word(&s, "two", 5, 15)],
    ] {
        assert_eq!(
            build(std::slice::from_ref(&s), &words, &[]),
            Err(SentenceError::InvalidWords)
        );
    }
}
