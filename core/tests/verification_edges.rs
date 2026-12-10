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
    rules::edges::{cleanup_residual_gaps, resolve_cut_edges},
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
        path: PathBuf::from("/tmp/ugli-ver01.mp4"),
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
fn resolve_cut_edges_snaps_to_quietest_10ms_boundary_without_clipping_words() {
    let source = make_source(6000);
    // 600 windows (10ms each). Speech loud (-14 dBFS) everywhere except a deep valley (-58 dBFS)
    // around 2040ms..2070ms and 3930ms..3960ms.
    let mut loudness = vec![-14.0_f32; 6 * WINDOWS_PER_SECOND as usize];
    for w in &mut loudness[204..208] {
        *w = -58.0;
    }
    for w in &mut loudness[393..397] {
        *w = -58.0;
    }
    let silence = SilenceMap {
        duration: source.duration,
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -14.0,
        ranges: vec![],
    };

    let words = vec![
        make_word(source.id, 0, "hello", 1500, 1980),
        make_word(source.id, 1, "um", 2000, 3980),
        make_word(source.id, 2, "world", 4020, 4500),
    ];

    let requested = TimeRange::new(ms(2000), ms(4000)).unwrap();
    let resolved = resolve_cut_edges(&source, requested, Some(&silence), &words, 80).unwrap();

    // Snapped into the quiet valleys (-58 dBFS) without crossing into "hello" (<=1980) or "world" (>=4020)
    assert!(resolved.start_dbfs.unwrap() <= -50.0);
    assert!(resolved.end_dbfs.unwrap() <= -50.0);
    assert!(resolved.range.start() >= ms(1980));
    assert!(resolved.range.end() <= ms(4020));
}

#[test]
fn cleanup_residual_gaps_trims_leftover_post_cut_dead_air_and_keeps_natural_margin() {
    let source = make_source(8000);
    // 0..1000 speech, 1000..3000 silence (cut removes 1000..2100, leaving 900ms dead air 2100..3000!),
    // 3000..5000 speech, 5000..8000 speech.
    let mut loudness = vec![-16.0_f32; 8 * WINDOWS_PER_SECOND as usize];
    for w in &mut loudness[100..300] {
        *w = -60.0;
    }
    let silence = SilenceMap {
        duration: source.duration,
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -16.0,
        ranges: vec![TimeRange::new(ms(1000), ms(3000)).unwrap()],
    };

    let words = vec![
        make_word(source.id, 0, "first", 200, 950),
        make_word(source.id, 1, "second", 3050, 3900),
    ];
    let cut = Cut::new(
        source.id,
        TimeRange::new(ms(1000), ms(2100)).unwrap(),
        CutReason::Filler,
        CutOrigin::Ai,
        Confidence::Sure,
    );
    let mut approved_cut = cut.clone();
    approved_cut.status = CutStatus::Approved;
    let existing = vec![approved_cut];

    let report = cleanup_residual_gaps(&source, &existing, &silence, &words, 450, 120);
    assert_eq!(report.added_cuts.len(), 1);
    let added = &report.added_cuts[0];
    // Left side touches existing cut at 2100ms; right side preserves ~120ms breathing room before 3000ms speech!
    assert!(added.range.start() >= ms(2050) && added.range.start() <= ms(2180));
    assert!(added.range.end() <= ms(2920) && added.range.end() >= ms(2800));
    assert!(report.total_removed_ms >= 650);

    // Also test via canonical tool registry!
    let mut project = Project::new("Residual Cleanup Tool".into(), "default".into());
    project.add_source(source.clone()).unwrap();
    let mut doc = Document::empty(project);
    let transcript =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &words, &[]).unwrap();
    doc.sentences = transcript.sentences;
    doc.words = transcript.words;
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();

    let mut silence_map = BTreeMap::new();
    silence_map.insert(source.id, Arc::new(silence));
    let ctx = ToolContext {
        silences: Some(&silence_map),
        ..ToolContext::default()
    };

    let outcome = tools::execute_with_context(
        &mut doc,
        1,
        "cleanup_residual_gaps",
        &json!({ "maxResidualMs": 450, "keepMarginMs": 120 }),
        &ctx,
    )
    .unwrap();
    assert!(outcome.mutated);
    assert_eq!(outcome.payload["addedCuts"], 1);
}
