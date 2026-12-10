use chrono::Utc;
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use ugli_core::{
    audio::silence::{SilenceMap, WINDOWS_PER_SECOND},
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        piece::PieceAddress,
        project::Project,
        source::{Fingerprint, Source},
        word::Word,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};

fn ms(v: i64) -> Time {
    Time(v * (FLICKS_PER_SECOND / 1000))
}

fn make_source(duration_ms: i64) -> Source {
    let duration = ms(duration_ms);
    Source {
        id: SourceId::new(),
        order: 0,
        path: PathBuf::from("/tmp/ugli-ver02.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 4096,
            modified_at: Utc::now(),
            duration,
        },
        duration,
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
    }
}

fn make_word(source_id: SourceId, index: u32, text: &str, start_ms: i64, end_ms: i64) -> Word {
    Word {
        id: None,
        speaker: None,
        filler: false,
        confidence_permille: Some(990),
        text: text.into(),
        norm: text.to_lowercase(),
        range: TimeRange::new(ms(start_ms), ms(end_ms)).unwrap(),
        source_id,
        piece: PieceAddress {
            source_order: 0,
            index,
        },
    }
}

#[test]
fn verify_cut_seams_detects_clipped_word_and_loud_splice_then_auto_repairs_in_one_pass() {
    let source = make_source(6000);
    // Speech is -14 dBFS; quiet valleys sit right after word 0 (1980..2080ms) and right before word 2 (3920..4020ms).
    let mut loudness = vec![-14.0_f32; 6 * WINDOWS_PER_SECOND as usize];
    for w in &mut loudness[198..209] {
        *w = -56.0;
    }
    for w in &mut loudness[392..403] {
        *w = -56.0;
    }
    let silence = SilenceMap {
        duration: source.duration,
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -14.0,
        ranges: vec![],
    };

    let words = vec![
        make_word(source.id, 0, "welcome", 1200, 1980),
        make_word(source.id, 1, "uhhh", 2100, 3900),
        make_word(source.id, 2, "everyone", 4020, 4800),
    ];

    let mut project = Project::new("Seam Verification".into(), "default".into());
    project.add_source(source.clone()).unwrap();
    let mut doc = Document::empty(project);
    let transcript =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &words, &[]).unwrap();
    doc.sentences = transcript.sentences;
    doc.words = transcript.words;

    // Bad cut: clips the tail of "welcome" (1900ms < 1980ms) AND lands in loud speech at 4080ms (> 4020ms)!
    let cut = Cut::new(
        source.id,
        TimeRange::new(ms(1900), ms(4080)).unwrap(),
        CutReason::Filler,
        CutOrigin::Ai,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();

    let mut silence_map = BTreeMap::new();
    silence_map.insert(source.id, Arc::new(silence));
    let ctx = ToolContext {
        silences: Some(&silence_map),
        ..ToolContext::default()
    };

    // 1. Read-only audit detects both clipped words and loud splices.
    let audit = tools::execute_with_context(
        &mut doc,
        1,
        "verify_cut_seams",
        &json!({ "autoRepair": false }),
        &ctx,
    )
    .unwrap();
    assert!(!audit.mutated);
    assert_eq!(audit.payload["status"], "needs_review");
    assert_eq!(audit.payload["remainingIssues"], 1);
    assert_eq!(audit.payload["findings"][0]["clippedStartWord"], "welcome");
    assert_eq!(audit.payload["findings"][0]["clippedEndWord"], "everyone");

    // 2. Bounded 1-pass autoRepair pulls edges out of surviving words into the quiet valleys!
    let repaired = tools::execute_with_context(
        &mut doc,
        1,
        "verify_cut_seams",
        &json!({ "autoRepair": true, "snapWindowMs": 80 }),
        &ctx,
    )
    .unwrap();
    assert!(repaired.mutated);
    assert_eq!(repaired.payload["repairedCount"], 1);
    assert_eq!(repaired.payload["status"], "passed");
    assert_eq!(repaired.payload["remainingIssues"], 0);

    let updated = doc.cuts.get(cut_id).unwrap();
    assert!(updated.range.start() >= ms(1980));
    assert!(updated.range.end() <= ms(4020));
}
