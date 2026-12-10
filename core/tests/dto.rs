mod common;
use common::*;
use ugli_core::{
    api::dto::{CutRecord, PieceRecord, ProjectRecord, SentenceRecord, SourceRecord, WordRecord},
    model::{
        cut::{CutReason, CutStatus},
        piece::{Piece, PieceAddress, PieceStatus},
        project::Project,
        word::{Sentence, Word},
    },
    time::Time,
};

#[test]
fn flat_projections_preserve_identity_order_flicks_and_decisions() {
    let mut project = Project::new("Demo".into(), "balanced".into());
    let source = source(0, 100);
    project.add_source(source.clone()).unwrap();
    let p = ProjectRecord::from(&project);
    let s = SourceRecord::try_from(&source).unwrap();
    assert_eq!(p.source_ids, vec![s.id.clone()]);
    assert_eq!(p.id, project.id.as_uuid().to_string());
    assert_eq!(
        (s.duration_flicks, s.frame_rate_num, s.frame_rate_den),
        (100, 30, 1)
    );
    assert_eq!(s.fingerprint_duration_flicks, s.duration_flicks);
    assert_eq!(s.order, source.order);
    let address = PieceAddress {
        source_order: 0,
        index: 2,
    };
    let mut piece =
        Piece::new(address, source.id, range(10, 90), range(0, 100), Time(100)).unwrap();
    piece
        .transition(
            PieceStatus::Failed {
                reason: "Fixture error".into(),
            },
            false,
        )
        .unwrap();
    let p = PieceRecord::from(&piece);
    assert_eq!(p.source_id, s.id);
    assert_eq!(
        p.status,
        PieceStatus::Failed {
            reason: "Fixture error".into()
        }
    );
    assert_eq!(
        (p.owned_start_flicks, p.padded_start_flicks, p.piece_index),
        (10, 0, 2)
    );
    let words = [Word::new(
        "Hello!".into(),
        range(10, 20),
        source.id,
        address,
    )];
    let word = WordRecord::from(&words[0]);
    let sentence = SentenceRecord::from(&Sentence::from_words(1, &words, 0, 1).unwrap());
    assert_eq!(
        (word.norm.as_str(), word.start_flicks, word.piece_index),
        ("hello", 10, 2)
    );
    assert_eq!(sentence.source_id, word.source_id);
    assert_eq!(
        (sentence.word_start, sentence.word_end, sentence.end_flicks),
        (0, 1, 20)
    );
    let mut cut = cut(&source, 10, 20, CutReason::PossibleFiller);
    cut.status = CutStatus::Undone;
    cut.locked = true;
    cut.user_edited = true;
    cut.note = Some("Keep this".into());
    cut.prompt_version = Some("v1".into());
    let record = CutRecord::from(&cut);
    assert_eq!(record.id, cut.id.as_uuid().to_string());
    assert_eq!(record.status, CutStatus::Undone);
    assert!(record.locked && record.user_edited);
    assert_eq!(record.note, cut.note);
    assert_eq!(record.prompt_version, cut.prompt_version);
    // Values beyond f64's exact-integer range stay exact across DTO projection.
    let tick = 9_007_199_254_740_993;
    let word = Word::new("Exact".into(), range(tick, tick + 2), source.id, address);
    assert_eq!(WordRecord::from(&word).start_flicks, tick);
}

#[cfg(unix)]
#[test]
fn non_utf8_paths_are_rejected_instead_of_silently_changing_the_source() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let mut source = source(0, 100);
    source.path = OsString::from_vec(b"/tmp/clip-\xff.mov".to_vec()).into();
    assert!(SourceRecord::try_from(&source).is_err());
}
