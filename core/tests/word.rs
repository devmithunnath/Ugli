mod common;
use common::*;
use ugli_core::model::{
    piece::PieceAddress,
    word::{Sentence, Word, validate_sentence_numbers},
};

#[test]
fn words_sentences_round_trip_and_numbering_is_continuous() {
    let source = source(0, 100);
    let address = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let words = vec![
        Word::new("HELLO,".into(), range(0, 10), source.id, address),
        Word::new("World!".into(), range(10, 20), source.id, address),
    ];
    assert_eq!(words[0].norm, "hello");
    let sentence = Sentence::from_words(1, &words, 0, 2).unwrap();
    assert_eq!(sentence.range, range(0, 20));
    assert_eq!(
        serde_json::from_str::<Vec<Word>>(&serde_json::to_string(&words).unwrap()).unwrap(),
        words
    );
    assert_eq!(
        serde_json::from_str::<Sentence>(&serde_json::to_string(&sentence).unwrap()).unwrap(),
        sentence
    );
    validate_sentence_numbers(std::slice::from_ref(&sentence)).unwrap();
    assert!(validate_sentence_numbers(&[sentence.clone(), sentence]).is_err());
    let mut mixed = words.clone();
    mixed[1].source_id = ugli_core::model::SourceId::new();
    assert!(Sentence::from_words(1, &mixed, 0, 2).is_err());
    assert!(Sentence::from_words(1, &words, 1, 1).is_err());
}
