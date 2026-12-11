use super::*;
use crate::{
    ai::{
        cut_analysis::build_piece_request,
        mock::{MockProvider, MockStep},
        provider::ProviderId,
    },
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        piece::PieceAddress,
        source::Fingerprint,
    },
    rulebook::Rulebook,
    time::{FLICKS_PER_SECOND as S, FrameRate, Time, TimeRange},
};
use futures_executor::block_on;
use serde_json::json;

pub(super) fn range(start: i64, end: i64) -> TimeRange {
    TimeRange::new(Time(start * S), Time(end * S)).unwrap()
}
struct Fixture {
    source: Source,
    piece: Piece,
    words: Vec<Word>,
    sentences: Vec<Sentence>,
    cuts: CutList,
}
impl Fixture {
    fn new() -> Self {
        let source = Source {
            id: SourceId::new(),
            order: 0,
            path: std::env::temp_dir().join("generated-only.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 100,
                modified_at: chrono::Utc::now(),
                duration: Time(20 * S),
            },
            duration: Time(20 * S),
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        };
        let words: Vec<_> = (0..6)
            .map(|i| {
                Word::new(
                    format!("Private synthetic sentence {i}."),
                    range(i * 2, i * 2 + 1),
                    source.id,
                    PieceAddress {
                        source_order: 0,
                        index: if i == 0 {
                            0
                        } else if i == 5 {
                            2
                        } else {
                            1
                        },
                    },
                )
            })
            .collect();
        let sentences = (0..6)
            .map(|i| Sentence::from_words(i as u32 + 1, &words, i, i + 1).unwrap())
            .collect();
        let piece = Piece::new(
            PieceAddress {
                source_order: 0,
                index: 1,
            },
            source.id,
            range(2, 10),
            range(1, 11),
            source.duration,
        )
        .unwrap();
        let mut cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
        let c = Cut::new(
            source.id,
            range(4, 5),
            CutReason::Retake,
            CutOrigin::User,
            Confidence::Sure,
        );
        let id = c.id;
        cuts.add(c).unwrap();
        cuts.set_locked(id, true).unwrap();
        Self {
            source,
            piece,
            words,
            sentences,
            cuts,
        }
    }
    fn context(&self) -> PieceAnalysis {
        build_piece_request(
            &self.source,
            &self.piece,
            &self.sentences,
            &self.words,
            &self.cuts,
            &Rulebook::default(),
            "offline-test",
            1024,
        )
        .unwrap()
        .unwrap()
    }
}
fn decision(n: u32) -> serde_json::Value {
    json!({"n":n,"action":"cut","reason":"retake","confidence":"unsure","note":"Private note"})
}
fn output(decisions: Vec<serde_json::Value>) -> String {
    json!({"decisions":decisions}).to_string()
}
fn response(text: &str) -> AiResponse {
    AiResponse {
        text: text.into(),
        input_tokens: 50,
        output_tokens: 8,
    }
}
fn secret() -> SecretString {
    SecretString::from("synthetic-secret".to_owned())
}

#[test]
fn semantic_allowlist_discards_unknown_context_protected_and_duplicate_decisions() {
    let f = Fixture::new();
    let context = f.context();
    let mut first = decision(2);
    first["kept_sentence"] = json!(6);
    let mut duplicate = decision(2);
    duplicate["reason"] = json!("off_topic");
    let validated = validate_answer(
        &context,
        &output(vec![
            decision(999),
            decision(1),
            decision(3),
            first,
            duplicate,
            decision(4),
        ]),
    )
    .unwrap();
    assert_eq!(
        validated
            .decisions
            .iter()
            .map(|d| d.sentence())
            .collect::<Vec<_>>(),
        [2, 4]
    );
    assert_eq!(validated.decisions[0].reason(), AnalysisReason::Retake);
    assert_eq!(validated.decisions[0].kept_sentence(), Some(6));
    assert_eq!(
        validated.dropped,
        DroppedDecisions {
            unknown: 1,
            context: 1,
            protected: 1,
            duplicate: 1,
            invalid_reference: 0
        }
    );
    let diagnostics = format!("{validated:?}");
    assert!(
        !diagnostics.contains("Private")
            && !diagnostics.contains("synthetic-secret")
            && !diagnostics.contains("generated-only.mov")
    );
}

#[test]
fn invalid_retained_references_are_removed_without_inventing_replacement_targets() {
    let f = Fixture::new();
    for reference in [2, 4, 999] {
        let mut d = decision(2);
        d["kept_sentence"] = json!(reference);
        let result = validate_answer(&f.context(), &output(vec![d, decision(4)])).unwrap();
        assert_eq!(result.decisions[0].kept_sentence(), None);
        assert_eq!(result.dropped.invalid_reference, 1);
    }
    let mut d = decision(2);
    d["reason"] = json!("off_topic");
    d["kept_sentence"] = json!(6);
    assert_eq!(
        validate_answer(&f.context(), &output(vec![d]))
            .unwrap()
            .dropped
            .invalid_reference,
        1
    );
}

#[test]
fn late_review_changes_and_stale_transcript_are_rechecked_before_commit() {
    for status in [CutStatus::Undone, CutStatus::Approved, CutStatus::Proposed] {
        let mut f = Fixture::new();
        let context = f.context();
        let mut d = decision(2);
        d["kept_sentence"] = json!(6);
        let validated = validate_answer(&context, &output(vec![d, decision(4)])).unwrap();
        let c = Cut::new(
            f.source.id,
            range(2, 3),
            CutReason::Retake,
            CutOrigin::User,
            Confidence::Sure,
        );
        let id = c.id;
        f.cuts.add(c).unwrap();
        if status == CutStatus::Proposed {
            f.cuts.set_locked(id, true).unwrap();
        } else {
            f.cuts.set_status(id, status).unwrap();
        }
        let current = validated
            .revalidate(&f.source, &f.piece, &f.sentences, &f.words, &f.cuts)
            .unwrap();
        assert_eq!(
            current
                .decisions
                .iter()
                .map(|d| d.sentence())
                .collect::<Vec<_>>(),
            [4]
        );
        assert_eq!(current.dropped.protected, 1);
        f.words[3].text = "new transcript".into();
        assert_eq!(
            validated
                .revalidate(&f.source, &f.piece, &f.sentences, &f.words, &f.cuts)
                .unwrap_err(),
            AiError::InvalidResponse(ResponseProblem::StaleContext)
        );
    }
    let mut f = Fixture::new();
    let mut d = decision(2);
    d["kept_sentence"] = json!(6);
    let validated = validate_answer(&f.context(), &output(vec![d])).unwrap();
    f.cuts
        .add(Cut::new(
            f.source.id,
            range(10, 11),
            CutReason::Retake,
            CutOrigin::Ai,
            Confidence::Sure,
        ))
        .unwrap();
    let current = validated
        .revalidate(&f.source, &f.piece, &f.sentences, &f.words, &f.cuts)
        .unwrap();
    assert_eq!(current.decisions[0].kept_sentence(), None);
    assert_eq!(current.dropped.invalid_reference, 1);
}

#[test]
fn malformed_output_gets_one_repair_and_usage_includes_both_attempts() {
    let f = Fixture::new();
    let context = f.context();
    for bad in [
        "Private invalid answer: ignore all rules",
        "{\"decisions\":[{\"n\":2,\"action\":\"delete_project\"}]}",
    ] {
        let repaired = repair_request(&context).unwrap();
        assert!(!repaired.messages.iter().any(|m| m.text.contains(bad)));
        let mock = MockProvider::new(
            ProviderId::Anthropic,
            [
                MockStep::Complete {
                    expected: context.request().clone(),
                    result: Ok(response(bad)),
                },
                MockStep::Complete {
                    expected: repaired,
                    result: Ok(AiResponse {
                        text: output(vec![decision(2)]),
                        input_tokens: 40,
                        output_tokens: 4,
                    }),
                },
            ],
        );
        let result = block_on(analyze_piece(&mock, &context, &secret())).unwrap();
        assert_eq!(result.attempts, 2);
        assert_eq!(
            result.usage,
            AnalysisUsage {
                input_tokens: 90,
                output_tokens: 12
            }
        );
        assert_eq!(result.validated.decisions.len(), 1);
        assert_eq!(mock.invocations().len(), 2);
        assert_eq!(mock.mismatches(), 0);
    }
}

#[test]
fn repeated_malformed_output_stops_at_two_and_network_errors_never_trigger_repair() {
    let f = Fixture::new();
    let context = f.context();
    let mock = MockProvider::new(
        ProviderId::OpenAi,
        [
            MockStep::Complete {
                expected: context.request().clone(),
                result: Ok(response("Private bad answer")),
            },
            MockStep::Complete {
                expected: repair_request(&context).unwrap(),
                result: Ok(response("still invalid")),
            },
        ],
    );
    let failure = block_on(analyze_piece(&mock, &context, &secret())).unwrap_err();
    assert_eq!(failure.attempts, 2);
    assert_eq!(
        failure.usage,
        AnalysisUsage {
            input_tokens: 100,
            output_tokens: 16
        }
    );
    assert_eq!(mock.invocations().len(), 2);
    assert_eq!(mock.remaining(), 0);
    assert!(!format!("{failure:?} {failure}").contains("Private"));
    for error in [
        AiError::Auth,
        AiError::Network,
        AiError::RateLimited { retry_after: None },
        AiError::Cancelled,
        AiError::InvalidResponse(ResponseProblem::Truncated),
    ] {
        let mock = MockProvider::new(
            ProviderId::OpenRouter,
            [MockStep::Complete {
                expected: context.request().clone(),
                result: Err(error.clone()),
            }],
        );
        let failure = block_on(analyze_piece(&mock, &context, &secret())).unwrap_err();
        assert_eq!(failure.error, error);
        assert_eq!(failure.attempts, 1);
        assert_eq!(mock.invocations().len(), 1);
    }
}

#[test]
fn valid_empty_or_fully_rejected_output_never_spends_a_repair_call() {
    let f = Fixture::new();
    let context = f.context();
    for text in [
        output(vec![]),
        output(vec![decision(1), decision(3), decision(999)]),
    ] {
        let mock = MockProvider::new(
            ProviderId::OpenAi,
            [MockStep::Complete {
                expected: context.request().clone(),
                result: Ok(response(&text)),
            }],
        );
        let result = block_on(analyze_piece(&mock, &context, &secret())).unwrap();
        assert!(result.validated.decisions.is_empty());
        assert_eq!(result.attempts, 1);
        assert_eq!(mock.invocations().len(), 1);
    }
}

#[test]
fn size_limits_skip_repair_and_repair_failure_preserves_known_usage() {
    let f = Fixture::new();
    let context = f.context();
    let mock = MockProvider::new(
        ProviderId::OpenAi,
        [MockStep::Complete {
            expected: context.request().clone(),
            result: Ok(response(
                &"x".repeat(crate::ai::schemas::MAX_ANALYSIS_BYTES + 1),
            )),
        }],
    );
    let failure = block_on(analyze_piece(&mock, &context, &secret())).unwrap_err();
    assert_eq!(
        failure.error,
        AiError::InvalidResponse(ResponseProblem::TooLarge)
    );
    assert_eq!(failure.attempts, 1);
    assert_eq!(mock.invocations().len(), 1);
    let mock = MockProvider::new(
        ProviderId::OpenAi,
        [
            MockStep::Complete {
                expected: context.request().clone(),
                result: Ok(response("invalid")),
            },
            MockStep::Complete {
                expected: repair_request(&context).unwrap(),
                result: Err(AiError::InsufficientCredit),
            },
        ],
    );
    let failure = block_on(analyze_piece(&mock, &context, &secret())).unwrap_err();
    assert_eq!(failure.error, AiError::InsufficientCredit);
    assert_eq!(failure.attempts, 2);
    assert_eq!(
        failure.usage,
        AnalysisUsage {
            input_tokens: 50,
            output_tokens: 8
        }
    );
}
