mod common;
use common::*;
use serde_json::json;
use ugli_core::{
    ai::{
        cut_analysis::{PieceAnalysis, build_piece_request},
        mapping::*,
        schemas::CUT_ANALYSIS_VERSION,
        validation::validate_answer,
    },
    api::dto::CutRecord,
    cutlist::CutList,
    history::HistoryStack,
    model::{
        cut::{Confidence, CutOrigin, CutReason, CutStatus, RetainedContext},
        piece::{Piece, PieceAddress},
        project::Project,
        source::Source,
        word::{Sentence, Word},
    },
    project::{self, Document},
    rulebook::Rulebook,
    rules::Rules,
    time::{FLICKS_PER_SECOND as S, FrameRate, Time},
};
struct Fixture {
    source: Source,
    piece: Piece,
    words: Vec<Word>,
    sentences: Vec<Sentence>,
    cuts: CutList,
}
impl Fixture {
    fn new() -> Self {
        let source = source(0, 20 * S);
        let address = PieceAddress {
            source_order: 0,
            index: 0,
        };
        let words = vec![
            Word::new(
                "Set the camera—sorry.".into(),
                range(S, 3 * S),
                source.id,
                address,
            ),
            Word::new(
                "Set the microphone near you.".into(),
                range(4 * S, 7 * S),
                source.id,
                address,
            ),
            Word::new(
                "That completes the setup.".into(),
                range(8 * S, 10 * S),
                source.id,
                address,
            ),
        ];
        let sentences = (0..3)
            .map(|i| Sentence::from_words(i as u32 + 1, &words, i, i + 1).unwrap())
            .collect();
        let piece = Piece::new(
            address,
            source.id,
            range(0, 20 * S),
            range(0, 20 * S),
            source.duration,
        )
        .unwrap();
        let cuts = CutList::new(std::slice::from_ref(&source)).unwrap();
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
    fn answer(&self) -> ugli_core::ai::validation::ValidatedAnalysis {
        validate_answer(&self.context(),&json!({"decisions":[
        {"n":1,"action":"cut","reason":"retake","confidence":"unsure","note":"The following take completes the thought.","kept_sentence":2},
        {"n":3,"action":"cut","reason":"off_topic","confidence":"sure"}]}).to_string()).unwrap()
    }
    fn plan(
        &self,
        answer: &ugli_core::ai::validation::ValidatedAnalysis,
    ) -> Result<AnalysisPlan, MappingError> {
        plan_cuts(
            answer,
            &self.source,
            &self.piece,
            &self.sentences,
            &self.words,
            &self.cuts,
            &Rules::default(),
            None,
            [],
        )
    }
}

#[test]
fn generated_failed_take_maps_to_frames_and_one_reversible_transaction() {
    for rate in [
        FrameRate::new(24, 1).unwrap(),
        FrameRate::new(30000, 1001).unwrap(),
    ] {
        let mut f = Fixture::new();
        f.source.frame_rate = rate;
        let plan = f.plan(&f.answer()).unwrap();
        let cuts = plan.cuts.for_source(f.source.id);
        assert_eq!(cuts.len(), 2);
        let first = &cuts[0];
        assert_eq!(first.reason, CutReason::Retake);
        assert_eq!(first.origin, CutOrigin::Ai);
        assert_eq!(first.confidence, Confidence::Unsure);
        assert_eq!(first.status, CutStatus::Proposed);
        assert!(!first.locked && !first.user_edited);
        assert_eq!(first.prompt_version.as_deref(), Some(CUT_ANALYSIS_VERSION));
        assert!(
            first.range.start() >= Time(S + S / 10) && first.range.end() <= Time(3 * S - S / 10)
        );
        assert_eq!(
            first.retained_context,
            Some(RetainedContext {
                source_id: f.source.id,
                range: range(4 * S, 7 * S)
            })
        );
        for c in cuts {
            assert_eq!(c.range.start().0 % rate.frame_duration().0, 0);
            assert_eq!(c.range.end().0 % rate.frame_duration().0, 0);
        }
        let mut live = f.cuts.clone();
        plan.transaction.apply(&mut live, false).unwrap();
        assert_eq!(live.all().cloned().collect::<Vec<_>>(), cuts);
        let mut history = HistoryStack::default();
        history.record(plan.transaction);
        assert_eq!(history.undo_len(), 1);
        history.travel(&mut live, false).unwrap();
        assert_eq!(live.all().count(), 0);
        history.travel(&mut live, true).unwrap();
        assert_eq!(live.all().cloned().collect::<Vec<_>>(), cuts);
    }
}

#[test]
fn prompt_and_retained_context_survive_project_save_open_and_bridge_projection() {
    let f = Fixture::new();
    let plan = f.plan(&f.answer()).unwrap();
    let first = plan.cuts.for_source(f.source.id)[0].clone();
    let record = CutRecord::from(&first);
    let reference = record.retained_context.unwrap();
    assert_eq!(reference.source_id, f.source.id.as_uuid().to_string());
    assert_eq!(
        (reference.start_flicks, reference.end_flicks),
        (4 * S, 7 * S)
    );
    assert_eq!(record.prompt_version.as_deref(), Some(CUT_ANALYSIS_VERSION));
    let mut p = Project::new("Generated retakes".into(), "default".into());
    p.add_source(f.source.clone()).unwrap();
    let doc = Document {
        versions: Default::default(),
        captions: Default::default(),
        project: p,
        words: f.words,
        sentences: f.sentences,
        cuts: plan.cuts,
        checkpoints: vec![],
        conversation: json!({"messages":[]}),
    };
    let parent = std::env::temp_dir().join(format!("ugli-ai-map-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir(&parent).unwrap();
    let path = parent.join("Generated.roughcut");
    project::save(&path, &doc).unwrap();
    let reopened = project::load(&path).unwrap();
    assert_eq!(reopened.document.cuts, doc.cuts);
    assert!(!reopened.read_only);
    std::fs::remove_dir_all(parent).unwrap();
}

#[test]
fn late_review_and_redo_reservations_survive_and_stale_responses_cannot_map() {
    let mut f = Fixture::new();
    let answer = f.answer();
    let c = cut(&f.source, S, 3 * S, CutReason::Retake);
    let id = c.id;
    f.cuts.add(c.clone()).unwrap();
    f.cuts.set_status(id, CutStatus::Undone).unwrap();
    let plan = f.plan(&answer).unwrap();
    assert_eq!(plan.dropped.protected, 1);
    assert_eq!(plan.cuts.get(id), f.cuts.get(id));
    f.cuts.set_status(id, CutStatus::Proposed).unwrap();
    let plan = plan_cuts(
        &answer,
        &f.source,
        &f.piece,
        &f.sentences,
        &f.words,
        &f.cuts,
        &Rules::default(),
        None,
        [&c],
    )
    .unwrap();
    assert_eq!(plan.history_protected, 1);
    assert_eq!(plan.cuts.get(id), Some(&c));
    f.words[0].text = "Changed transcript".into();
    assert!(f.plan(&answer).is_err());
    assert_eq!(f.cuts.get(id), Some(&c));
}

#[test]
fn merge_cannot_reach_history_reservations_and_invalid_retained_metadata_is_rejected() {
    let mut f = Fixture::new();
    let answer = f.answer();
    let c = cut(&f.source, 0, 2 * S, CutReason::Pause);
    f.cuts.add(c.clone()).unwrap();
    let reserved = cut(&f.source, 0, S / 2, CutReason::Pause); // Outside sentence, inside a cut it would absorb.
    let plan = plan_cuts(
        &answer,
        &f.source,
        &f.piece,
        &f.sentences,
        &f.words,
        &f.cuts,
        &Rules::default(),
        None,
        [&reserved],
    )
    .unwrap();
    assert_eq!(plan.history_protected, 1);
    assert_eq!(plan.cuts.get(c.id), Some(&c));
    let mut invalid = cut(&f.source, 12 * S, 13 * S, CutReason::Retake);
    invalid.retained_context = Some(RetainedContext {
        source_id: f.source.id,
        range: range(19 * S, 21 * S),
    });
    let before = f.cuts.clone();
    assert!(f.cuts.add(invalid).is_err());
    assert_eq!(f.cuts, before);
}

#[test]
fn legacy_cuts_decode_without_context_and_merged_reason_keeps_matching_context() {
    let f = Fixture::new();
    let plan = f.plan(&f.answer()).unwrap();
    let first = plan.cuts.for_source(f.source.id)[0].clone();
    let mut value = serde_json::to_value(&first).unwrap();
    value.as_object_mut().unwrap().remove("retained_context");
    assert!(
        serde_json::from_value::<ugli_core::model::cut::Cut>(value)
            .unwrap()
            .retained_context
            .is_none()
    );
    let mut cuts = plan.cuts.clone();
    let filler = cut(&f.source, S + S / 5, 2 * S, CutReason::Filler);
    cuts.add(filler).unwrap();
    let merged = cuts.get(first.id).unwrap();
    assert_eq!(merged.reason, CutReason::Retake);
    assert_eq!(merged.retained_context, first.retained_context);
    assert_eq!(merged.prompt_version, first.prompt_version);
}

#[test]
fn tiny_decisions_are_dropped_and_noop_plans_do_not_create_undo_steps() {
    let mut f = Fixture::new();
    f.words[0].range = range(S, S + S / 5);
    f.sentences[0] = Sentence::from_words(1, &f.words, 0, 1).unwrap();
    let response =
        json!({"decisions":[{"n":1,"action":"cut","reason":"retake","confidence":"sure"}]})
            .to_string();
    let answer = validate_answer(&f.context(), &response).unwrap();
    let plan = f.plan(&answer).unwrap();
    assert_eq!(plan.too_short, 1);
    assert_eq!(plan.cuts.all().count(), 0);
    assert!(plan.transaction.changes().is_empty());
    let mut history = HistoryStack::default();
    history.record(plan.transaction);
    assert_eq!(history.undo_len(), 0);
}
