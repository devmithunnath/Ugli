mod common;
use common::*;
use ugli_core::{
    model::piece::{Piece, PieceAddress, PieceStatus},
    time::Time,
};

#[test]
fn piece_addresses_sort_and_transitions_are_checked() {
    let mut addresses = [
        PieceAddress {
            source_order: 1,
            index: 0,
        },
        PieceAddress {
            source_order: 0,
            index: 1,
        },
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    ];
    addresses.sort();
    assert_eq!(
        addresses[0],
        PieceAddress {
            source_order: 0,
            index: 0
        }
    );
    assert_eq!(addresses[2].source_order, 1);
    let source = source(0, 100);
    let mut piece = Piece::new(
        addresses[0],
        source.id,
        range(10, 80),
        range(0, 90),
        Time(100),
    )
    .unwrap();
    assert!(piece.transition(PieceStatus::Done, true).is_err());
    piece.transition(PieceStatus::Transcribing, true).unwrap();
    assert!(piece.transition(PieceStatus::Done, true).is_err());
    piece.transition(PieceStatus::Analyzing, true).unwrap();
    piece.transition(PieceStatus::Done, true).unwrap();
    assert!(
        piece
            .transition(
                PieceStatus::Failed {
                    reason: "failed".into()
                },
                true
            )
            .is_err()
    );
    assert_eq!(piece.attempts, 1);
    assert_eq!(
        serde_json::from_str::<Piece>(&serde_json::to_string(&piece).unwrap()).unwrap(),
        piece
    );
    assert!(
        Piece::new(
            addresses[0],
            source.id,
            range(10, 80),
            range(20, 90),
            Time(100)
        )
        .is_err()
    );
}

#[test]
fn local_only_processing_and_failed_retry_have_explicit_transitions() {
    let source = source(0, 100);
    let mut piece = Piece::new(
        PieceAddress {
            source_order: 0,
            index: 0,
        },
        source.id,
        range(0, 100),
        range(0, 100),
        Time(100),
    )
    .unwrap();
    piece.transition(PieceStatus::Transcribing, false).unwrap();
    piece
        .transition(
            PieceStatus::Failed {
                reason: "interrupted".into(),
            },
            false,
        )
        .unwrap();
    assert!(piece.transition(PieceStatus::Analyzing, false).is_err());
    piece.transition(PieceStatus::Pending, false).unwrap();
    piece.transition(PieceStatus::Transcribing, false).unwrap();
    piece.transition(PieceStatus::Done, false).unwrap();
    assert_eq!(piece.attempts, 2);
}

#[test]
fn persisted_piece_padding_is_validated_on_load() {
    let source = source(0, 100);
    let piece = Piece::new(
        PieceAddress {
            source_order: 0,
            index: 0,
        },
        source.id,
        range(10, 80),
        range(0, 100),
        Time(100),
    )
    .unwrap();
    let mut value = serde_json::to_value(piece).unwrap();
    value["padded"]["start"] = 20.into();
    assert!(serde_json::from_value::<Piece>(value).is_err());
}
