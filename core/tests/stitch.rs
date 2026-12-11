mod common;
use common::*;
use futures_executor::block_on;
use proptest::prelude::*;
use std::sync::Arc;
use ugli_core::{
    pipeline::planner::*,
    time::Time,
    transcribe::{stitch::*, *},
};

struct ReferenceTranscriber(Vec<WordTiming>);
#[async_trait::async_trait]
impl Transcriber for ReferenceTranscriber {
    async fn transcribe(
        &self,
        request: TranscribeRequest,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        Ok(self
            .0
            .iter()
            .filter(|w| {
                w.start_flicks >= request.start_flicks && w.end_flicks <= request.end_flicks
            })
            .cloned()
            .collect())
    }
    fn engine_id(&self) -> String {
        "reference-test".into()
    }
}
fn word(start: i64, end: i64) -> WordTiming {
    WordTiming {
        speaker: None,
        confidence_permille: None,
        text: format!("Word{start},"),
        start_flicks: start,
        end_flicks: end,
    }
}
fn returned(piece: &ugli_core::model::piece::Piece, reference: &[WordTiming]) -> Vec<WordTiming> {
    reference
        .iter()
        .filter(|w| {
            w.start_flicks >= piece.padded.start().0 && w.end_flicks <= piece.padded.end().0
        })
        .cloned()
        .collect()
}
fn options(target: i64, overlap: i64) -> PlannerOptions {
    PlannerOptions {
        target: Time(target),
        minimum_tail: Time(1),
        search_window: Time::ZERO,
        overlap: Time(overlap),
        ..Default::default()
    }
}

#[test]
fn three_overlapping_mock_pieces_equal_whole_transcription_including_exact_join_midpoints() {
    let source = source(0, 300);
    let reference = vec![
        word(0, 20),
        word(80, 90),
        word(90, 110),
        word(180, 200),
        word(200, 220),
        word(280, 300),
    ];
    let host = TranscriptionHost::default();
    host.register(Arc::new(ReferenceTranscriber(reference.clone())))
        .unwrap();
    let transcribe = |start, end| {
        block_on(
            host.transcribe(
                TranscribeRequest {
                    audio_path: std::env::temp_dir()
                        .join("generated.wav")
                        .to_string_lossy()
                        .into_owned(),
                    start_flicks: start,
                    end_flicks: end,
                    locale: "en-US".into(),
                },
                &TranscriptionCancellation::new(),
            ),
        )
        .unwrap()
    };
    let whole = transcribe(0, 300);
    let pieces = plan_source(&source, &[], options(100, 30)).unwrap();
    assert_eq!(pieces.len(), 3);
    let partial: Vec<_> = pieces
        .iter()
        .map(|p| transcribe(p.padded.start().0, p.padded.end().0))
        .collect();
    let mut inputs: Vec<_> = pieces
        .iter()
        .zip(partial.iter())
        .map(|(p, w)| (p, w.as_slice()))
        .collect();
    inputs.reverse(); // completion order must not determine transcript order
    let actual = stitch_pieces(&inputs).unwrap();
    assert_eq!(
        actual
            .iter()
            .map(|w| (w.text.clone(), w.range.start().0, w.range.end().0))
            .collect::<Vec<_>>(),
        whole
            .iter()
            .map(|w| (w.text.clone(), w.start_flicks, w.end_flicks))
            .collect::<Vec<_>>()
    );
    assert_eq!(actual[2].piece.index, 1); // midpoint 100 belongs to the right piece
    assert_eq!(actual[3].piece.index, 1); // end on join does not change ownership
    assert_eq!(actual[2].norm, "word90");
}

#[test]
fn partial_results_empty_speech_and_multiple_sources_remain_ordered() {
    let sources = [source(0, 100), source(1, 100)];
    let a = plan_source(&sources[0], &[], options(50, 20)).unwrap();
    let b = plan_source(&sources[1], &[], options(50, 20)).unwrap();
    let w = [word(50, 60)];
    let output = stitch_pieces(&[(&b[1], &w), (&a[1], &w), (&a[0], &[])]).unwrap();
    assert_eq!(output.len(), 2);
    assert_eq!(output[0].source_id, sources[0].id);
    assert_eq!(output[1].source_id, sources[1].id);
    assert!(stitch_pieces(&[]).unwrap().is_empty());
}

#[test]
fn malformed_timing_and_conflicting_piece_identity_are_rejected() {
    let pieces = plan_source(&source(0, 200), &[], options(100, 20)).unwrap();
    for invalid in [
        vec![word(-1, 10)],
        vec![word(0, 121)],
        vec![word(10, 10)],
        vec![word(20, 30), word(10, 20)],
        vec![word(10, 30), word(20, 40)],
        vec![WordTiming {
            speaker: None,
            confidence_permille: None,
            text: " ".into(),
            start_flicks: 0,
            end_flicks: 1,
        }],
    ] {
        assert_eq!(
            stitch_piece(&pieces[0], &invalid),
            Err(TranscribeError::InvalidResult)
        );
    }
    assert_eq!(
        stitch_pieces(&[(&pieces[0], &[]), (&pieces[0], &[])]),
        Err(TranscribeError::InvalidResult)
    );
    let mut conflicting = pieces[1].clone();
    conflicting.source_id = ugli_core::model::SourceId::new();
    assert_eq!(
        stitch_pieces(&[(&pieces[0], &[]), (&conflicting, &[])]),
        Err(TranscribeError::InvalidResult)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]
    #[test]
    fn midpoint_ownership_has_no_missing_or_duplicate_reference_words(duration in 100i64..10_000, target in 20i64..600) {
        let input = source(0,duration);
        let reference: Vec<_> = (0..duration/40).map(|index| word(index*40,index*40+20)).collect();
        let pieces = plan_source(&input,&[],options(target,30)).unwrap();
        let partial: Vec<_> = pieces.iter().map(|p| returned(p,&reference)).collect();
        let inputs: Vec<_> = pieces.iter().zip(partial.iter()).map(|(p,w)| (p,w.as_slice())).rev().collect();
        let actual = stitch_pieces(&inputs).unwrap();
        prop_assert_eq!(actual.len(),reference.len());
        for (a,b) in actual.iter().zip(reference) {
            prop_assert_eq!(&a.text,&b.text);
            prop_assert_eq!(a.range.start().0,b.start_flicks);
            prop_assert_eq!(a.range.end().0,b.end_flicks);
        }
    }
}

#[test]
fn minor_boundary_jitter_and_duplicate_join_tokens_reconcile_without_dropping_speech() {
    let ms = ugli_core::time::FLICKS_PER_SECOND / 1000;
    let pieces = plan_source(&source(0, 2000 * ms), &[], options(1000 * ms, 600 * ms)).unwrap();
    let left = [word(760 * ms, 1030 * ms)];
    let right = [word(990 * ms, 1260 * ms)];
    let joined = stitch_pieces(&[(&pieces[1], &right), (&pieces[0], &left)]).unwrap();
    assert_eq!(joined.len(), 2);
    assert_eq!(joined[0].range.end(), joined[1].range.start());

    let mut dup_left = word(650 * ms, 1320 * ms);
    let mut dup_right = word(920 * ms, 1360 * ms);
    dup_left.text = "record,".into();
    dup_right.text = "Record".into();
    let deduped = stitch_pieces(&[(&pieces[0], &[dup_left]), (&pieces[1], &[dup_right])]).unwrap();
    assert_eq!(deduped.len(), 1);
    assert_eq!(deduped[0].range.end(), Time(1360 * ms));
}

#[test]
fn overlapping_distinct_words_keep_their_ids_and_meet_at_the_ownership_boundary() {
    let ms = ugli_core::time::FLICKS_PER_SECOND / 1000;
    let pieces = plan_source(&source(0, 2000 * ms), &[], options(1000 * ms, 600 * ms)).unwrap();
    let left = [word(820 * ms, 1070 * ms)];
    let right = [word(940 * ms, 1126 * ms), word(1126 * ms, 1250 * ms)];
    let original_left = stitch_piece(&pieces[0], &left).unwrap();
    let original_right = stitch_piece(&pieces[1], &right).unwrap();
    let joined = stitch_pieces(&[(&pieces[1], &right), (&pieces[0], &left)]).unwrap();
    let mut expected = [original_left, original_right].concat();
    expected[0].range = ugli_core::time::TimeRange::new(Time(820 * ms), Time(1000 * ms)).unwrap();
    expected[1].range = ugli_core::time::TimeRange::new(Time(1000 * ms), Time(1126 * ms)).unwrap();
    assert_eq!(joined, expected);
}

#[test]
fn duplicate_boundary_word_ends_before_the_next_distinct_word() {
    let pieces = plan_source(&source(0, 200), &[], options(100, 50)).unwrap();
    let left = [word(50, 140)];
    let mut duplicate = word(95, 115);
    duplicate.text = left[0].text.clone();
    let right = [duplicate, word(118, 130)];
    let joined = stitch_pieces(&[(&pieces[0], &left), (&pieces[1], &right)]).unwrap();
    assert_eq!(joined.len(), 2);
    assert_eq!(joined[0].range.end(), Time(118));
    assert_eq!(joined[1], stitch_piece(&pieces[1], &right).unwrap()[1]);
}
