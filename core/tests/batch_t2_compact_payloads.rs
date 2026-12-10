//! Batch T2 Verification:
//! - Lossless millisecond-exact equivalence between compact `words` mode and legacy `get_cut_transcript`
//! - `detail: "sentences"` reduces payload bytes by >= 85%
//! - `compact: true` (`detail: "words"`) reduces payload bytes by >= 75%
//! - 1-call `get_editing_brief` on a 30s project is <= 5 KB and preserves all project state.
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        word::Word,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{ToolContext, execute_with_context},
    transcribe::sentences,
};

fn build_fixture(duration_secs: i64, word_count: usize) -> (Document, String) {
    let mut p = Project::new(format!("T2 Fixture {duration_secs}s"), "default".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(duration_secs * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: PathBuf::from("/tmp/fake-t2.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 500_000,
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 1080,
        height: 1920,
        display_width: 1080,
        display_height: 1920,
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
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);
    let vocab = [
        "Today",
        "we",
        "are",
        "building",
        "fast",
        "creator",
        "tools",
        "for",
        "Ugli.",
        "Um",
        "every",
        "edit",
        "stays",
        "native",
        "and",
        "undoable.",
    ];
    let step_ms = ((duration_secs * 1000) / (word_count.max(1) as i64)).max(250);
    let mut raw_words = Vec::with_capacity(word_count);
    for i in 0..word_count {
        let start_ms = (i as i64) * step_ms + 100;
        let end_ms = start_ms + (step_ms * 7 / 10).max(120);
        let text = vocab[i % vocab.len()];
        raw_words.push(Word::new(
            text.into(),
            TimeRange::new(
                Time(start_ms * (FLICKS_PER_SECOND / 1000)),
                Time(end_ms * (FLICKS_PER_SECOND / 1000)),
            )
            .unwrap(),
            sid,
            PieceAddress {
                source_order: 0,
                index: i as u32,
            },
        ));
    }
    let built = sentences::build(doc.project.sources(), &raw_words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    (doc, sid.as_uuid().to_string())
}

#[test]
fn compact_transcript_lossless_parity_and_size_savings() {
    let ctx = ToolContext::default();
    for (label, secs, word_count) in [("30s", 30, 75), ("3min", 180, 450), ("15min", 900, 2250)] {
        let (mut doc, _src_id) = build_fixture(secs, word_count);
        let limit = word_count.min(500);

        let legacy = execute_with_context(
            &mut doc,
            1,
            "get_cut_transcript",
            &json!({ "limit": limit, "compact": false }),
            &ctx,
        )
        .expect("legacy transcript");
        let compact_words = execute_with_context(
            &mut doc,
            1,
            "get_cut_transcript",
            &json!({ "limit": limit, "compact": true, "detail": "words" }),
            &ctx,
        )
        .expect("compact words transcript");
        let sentences_out = execute_with_context(
            &mut doc,
            1,
            "get_cut_transcript",
            &json!({ "limit": 500, "detail": "sentences" }),
            &ctx,
        )
        .expect("sentences transcript");

        // 1. Verify 100% lossless millisecond-exact parity on every single word in the page!
        let legacy_rows = legacy.payload["words"].as_array().unwrap();
        let blocks = compact_words.payload["blocks"].as_array().unwrap();
        let mut unpacked = Vec::new();
        for blk in blocks {
            let sid = blk["sourceId"].as_str().unwrap();
            for tup in blk["words"].as_array().unwrap() {
                unpacked.push((sid.to_string(), tup.clone()));
            }
        }
        assert_eq!(
            legacy_rows.len(),
            unpacked.len(),
            "{label}: word count mismatch"
        );
        for (leg, (sid, tup)) in legacy_rows.iter().zip(unpacked.iter()) {
            let arr = tup.as_array().unwrap();
            assert_eq!(leg["sourceId"].as_str().unwrap(), sid.as_str());
            assert_eq!(leg["index"].as_u64(), arr[0].as_u64());
            assert_eq!(leg["text"].as_str(), arr[1].as_str());
            assert_eq!(leg["sourceStartMs"].as_i64(), arr[2].as_i64());
            assert_eq!(leg["sourceEndMs"].as_i64(), arr[3].as_i64());
            assert_eq!(leg["editedStartMs"].as_i64(), arr[4].as_i64());
            assert_eq!(leg["editedEndMs"].as_i64(), arr[5].as_i64());
            let flags = arr.get(6).and_then(|v| v.as_str()).unwrap_or("");
            assert_eq!(leg["isFiller"].as_bool().unwrap(), flags.contains('F'));
            assert_eq!(leg["cut"].as_bool().unwrap(), flags.contains('C'));
        }

        // 2. Measure byte/token reductions.
        let legacy_bytes = serde_json::to_string(&legacy.payload).unwrap().len();
        let compact_bytes = serde_json::to_string(&compact_words.payload).unwrap().len();
        let sent_bytes = serde_json::to_string(&sentences_out.payload).unwrap().len();
        let words_pct = (1.0 - (compact_bytes as f64 / legacy_bytes as f64)) * 100.0;
        // Compare sentence payload against total full-transcript bytes for fair comparison on 15min (where legacy paged at 500 words).
        let legacy_total_est = legacy_bytes * (word_count / limit).max(1);
        let sent_pct = (1.0 - (sent_bytes as f64 / legacy_total_est as f64)) * 100.0;

        eprintln!(
            "[Batch T2 {label} ({word_count} words)] legacy={} B (full~{} B) | compact_words={} B (-{:.1}%) | sentences={} B (-{:.1}%)",
            legacy_bytes, legacy_total_est, compact_bytes, words_pct, sent_bytes, sent_pct
        );

        assert!(
            words_pct >= 75.0,
            "{label}: expected >= 75% reduction for compact words, got {:.1}%",
            words_pct
        );
        assert!(
            sent_pct >= 85.0,
            "{label}: expected >= 85% reduction for sentences, got {:.1}%",
            sent_pct
        );
    }
}

#[test]
fn editing_brief_under_5kb_and_complete_on_30s_project() {
    let ctx = ToolContext::default();
    let (mut doc, src_id) = build_fixture(30, 75);

    // Add real edits across domains to ensure brief captures all active layers cleanly.
    execute_with_context(
        &mut doc,
        1,
        "apply_project_edits",
        &json!({
            "operations": [
                { "op": "split_clip", "sourceId": src_id, "atMs": 12000.0 },
                { "op": "set_transition", "seamIndex": 0, "kind": "slide_left", "durationMs": 300, "label": "mid_cut" },
                { "op": "apply_animation_template", "template": "hook_title_card", "sourceId": src_id, "startMs": 200, "endMs": 2200, "title": "UGLI 0.20", "label": "hook" },
                { "op": "add_zoom", "sourceId": src_id, "startMs": 12500.0, "endMs": 18000.0, "scale": 1.12, "focusX": 0.5, "focusY": 0.4, "label": "punch" },
                { "op": "add_audio_clip", "libraryId": "upbeat_creator", "startMs": 0, "endMs": 29000, "gainDb": -16.0, "label": "bed" },
                { "op": "set_voice_polish", "enabled": true, "targetLufs": -14.0 }
            ]
        }),
        &ctx,
    )
    .unwrap();

    let brief = execute_with_context(&mut doc, 2, "get_editing_brief", &json!({}), &ctx)
        .expect("get_editing_brief");
    let brief_json = serde_json::to_string(&brief.payload).unwrap();
    eprintln!(
        "[Batch T2 30s brief] {} bytes (~{} tok)",
        brief_json.len(),
        brief_json.len() / 4
    );

    assert!(
        brief_json.len() <= 5 * 1024,
        "30s get_editing_brief must be <= 5 KB, got {} bytes",
        brief_json.len()
    );
    assert_eq!(brief.payload["project"]["revision"].as_u64(), Some(2));
    assert_eq!(brief.payload["sources"].as_array().unwrap().len(), 1);
    assert!(
        !brief.payload["transcript"]["sentences"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        brief.payload["timeline"]["seams"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        brief.payload["layers"]["animations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        brief.payload["layers"]["zooms"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        brief.payload["layers"]["audioClips"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        brief.payload["layers"]["voicePolish"]["enabled"].as_bool(),
        Some(true)
    );
}
