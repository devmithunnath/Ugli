use chrono::Utc;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};
use ugli_core::{
    agent_server,
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        word::Word,
    },
    project::{Document, read_committed, save},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools,
};
use uuid::Uuid;

struct NoopListener;
impl EngineListener for NoopListener {
    fn on_event(&self, _batch: EngineEventBatch) {}
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-tool-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_document() -> (Document, SourceId) {
    let mut project = Project::new("Tool Registry Test".into(), "default".into());
    let source_id = SourceId::new();
    let duration = Time(FLICKS_PER_SECOND * 12);
    let source = Source {
        id: source_id,
        order: 0,
        path: std::env::temp_dir().join("ugli-tool-registry-fixture.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 1024,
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
    };
    project.add_source(source).unwrap();
    let mut doc = Document::empty(project);
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let words = [
        ("Hello", 0, 1),
        ("um", 1, 2),
        ("welcome", 2, 3),
        ("to", 3, 4),
        ("Ugli", 4, 5),
    ];
    for (text, s, e) in words {
        doc.words.push(Word::new(
            text.into(),
            TimeRange::new(Time(s * FLICKS_PER_SECOND), Time(e * FLICKS_PER_SECOND)).unwrap(),
            source_id,
            piece,
        ));
    }
    let transcript =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = transcript.words;
    doc.sentences = transcript.sentences;
    (doc, source_id)
}

#[test]
fn atomic_batch_commits_mixed_domains_and_deduplicates_idempotency_key() {
    let (mut doc, source_id) = fixture_document();
    let sid = source_id.as_uuid().to_string();
    let um_id = doc.words[1].word_id();
    let text_id = Uuid::now_v7().to_string();

    let batch = json!({
        "expectedRevision": 1,
        "idempotencyKey": "batch-001",
        "label": "Clean & style intro",
        "operations": [
            {
                "op": "cut_by_words",
                "sourceId": sid,
                "fromWordId": um_id,
                "toWordId": um_id,
                "reason": "filler",
                "approve": true
            },
            {
                "op": "set_canvas",
                "canvas": "Vertical9x16"
            },
            {
                "op": "upsert_timed_text",
                "text": {
                    "id": text_id,
                    "source_id": sid,
                    "start_flicks": 0,
                    "end_flicks": FLICKS_PER_SECOND * 2,
                    "text": "Meet Ugli",
                    "x": 0.5,
                    "y": 0.2,
                    "width": 0.5,
                    "style": {
                        "family": "Sans",
                        "weight": 700,
                        "size": 48.0,
                        "foreground_rgb": 16777215,
                        "alignment": "Center",
                        "background_opacity": 0.6
                    }
                },
                "order": "front"
            },
            {
                "op": "set_captions_enabled",
                "enabled": true
            }
        ]
    });

    let first = tools::execute_on_document(&mut doc, 1, "apply_project_edits", &batch).unwrap();
    assert!(first.mutated);
    assert_eq!(first.payload["applied"], 4);
    assert_eq!(first.payload["deduplicated"], false);
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(doc.project.timed_texts.len(), 1);
    assert!(doc.captions.enabled);
    assert_eq!(doc.cuts.all().count(), 1);

    // Replaying the same idempotency key succeeds without mutating or failing expectedRevision.
    let replay = tools::execute_on_document(&mut doc, 2, "apply_project_edits", &batch).unwrap();
    assert!(!replay.mutated);
    assert_eq!(replay.payload["deduplicated"], true);
    assert_eq!(doc.cuts.all().count(), 1);
}

#[test]
fn batch_rolls_back_completely_on_partial_failure_and_rejects_stale_revision() {
    let (mut doc, source_id) = fixture_document();
    let sid = source_id.as_uuid().to_string();
    let before_project = doc.project.clone();
    let before_cuts = doc.cuts.clone();
    let before_captions = doc.captions.clone();

    let stale = tools::execute_on_document(
        &mut doc,
        5,
        "apply_project_edits",
        &json!({
            "expectedRevision": 4,
            "operations": [{"op": "set_captions_enabled", "enabled": true}]
        }),
    )
    .unwrap_err();
    assert_eq!(stale.code, "stale_revision");
    assert!(stale.retryable);
    assert_eq!(doc.project, before_project);
    assert_eq!(doc.cuts, before_cuts);
    assert_eq!(doc.captions, before_captions);

    // Operation #0 succeeds locally, Operation #1 fails with unknown word ID -> zero partial changes.
    let partial = tools::execute_on_document(
        &mut doc,
        5,
        "apply_project_edits",
        &json!({
            "expectedRevision": 5,
            "operations": [
                {"op": "set_canvas", "canvas": "Vertical9x16"},
                {
                    "op": "cut_by_words",
                    "sourceId": sid,
                    "fromWordId": "missing-word-id",
                    "toWordId": "missing-word-id"
                }
            ]
        }),
    )
    .unwrap_err();
    assert_eq!(partial.code, "not_found");
    assert!(partial.message.contains("Operation #1"));
    assert_eq!(doc.project, before_project);
    assert_eq!(doc.cuts, before_cuts);
    assert_eq!(doc.captions, before_captions);
}

#[test]
fn engine_tool_execution_undoes_and_redoes_mixed_domains_in_one_step_and_syncs_mcp() {
    let dir = TempDir::new();
    let pkg = dir.path().join("Wave1Test.ugli");
    let (doc, source_id) = fixture_document();
    let sid = source_id.as_uuid().to_string();
    let um_id = doc.words[1].word_id();
    save(&pkg, &doc).unwrap();

    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();
    let initial_rev = engine.snapshot().unwrap().revision;

    let reply_str = engine
        .execute_tool_json(
            "apply_project_edits".into(),
            json!({
                "expectedRevision": initial_rev,
                "label": "Agent multi-domain edit",
                "operations": [
                    {
                        "op": "cut_by_words",
                        "sourceId": sid,
                        "fromWordId": um_id,
                        "toWordId": um_id
                    },
                    {"op": "set_canvas", "canvas": "Vertical9x16"},
                    {"op": "set_captions_enabled", "enabled": true}
                ]
            })
            .to_string(),
        )
        .unwrap();
    let reply: Value = serde_json::from_str(&reply_str).unwrap();
    assert_eq!(reply["applied"], 3);

    let after = engine.snapshot().unwrap();
    assert_eq!(after.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(after.cuts.len(), 1);
    assert!(after.history.can_undo);
    assert_eq!(
        after.history.undo_label.as_deref(),
        Some("Agent multi-domain edit")
    );

    // Single Undo reverts ALL domains (cut, canvas, captions) atomically.
    engine.undo_review(false).unwrap();
    let undone = engine.snapshot().unwrap();
    assert_eq!(undone.project.canvas, ProjectCanvas::Legacy);
    assert_eq!(undone.cuts.len(), 0);
    assert!(undone.history.can_redo);

    // Single Redo reapplies ALL domains atomically.
    engine.undo_review(true).unwrap();
    let redone = engine.snapshot().unwrap();
    assert_eq!(redone.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(redone.cuts.len(), 1);

    // Save current state to disk, run MCP apply_project_edits on disk, and verify live sync_agent_changes!
    let saved_rev = engine
        .save_project(pkg.to_string_lossy().into_owned())
        .unwrap();
    let mcp_reply = agent_server::call_tool(&json!({
        "name": "apply_project_edits",
        "arguments": {
            "project": pkg.to_string_lossy(),
            "idempotencyKey": "mcp-canvas-switch",
            "operations": [
                {"op": "set_canvas", "canvas": "Landscape16x9"}
            ]
        }
    }))
    .unwrap();
    assert!(
        mcp_reply["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Landscape16x9")
    );
    assert_eq!(
        read_committed(&pkg).unwrap().project.canvas,
        ProjectCanvas::Landscape16x9
    );

    let synced_rev = engine
        .sync_agent_changes(pkg.to_string_lossy().into_owned(), saved_rev)
        .unwrap();
    assert!(synced_rev > saved_rev);
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Landscape16x9
    );
}
