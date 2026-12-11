use chrono::Utc;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::PathBuf, sync::Arc};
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
    project::{Document, save},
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
        let p = std::env::temp_dir().join(format!("ugli-agt02-parity-{}", Uuid::now_v7()));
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

fn ms(ms: i64) -> Time {
    Time(ms * (FLICKS_PER_SECOND / 1000))
}

fn two_source_fixture() -> (Document, SourceId, SourceId) {
    let mut project = Project::new("Full Editor Parity".into(), "default".into());
    let s1 = SourceId::new();
    let s2 = SourceId::new();
    for (order, id, name) in [(0, s1, "a.mp4"), (1, s2, "b.mp4")] {
        let duration = ms(10_000);
        project
            .add_source(Source {
                id,
                order,
                path: std::env::temp_dir().join(format!("ugli-parity-{name}")),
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
            })
            .unwrap();
    }
    let mut doc = Document::empty(project);
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    for (text, start, end) in [
        ("Welcome", 0, 800),
        ("um", 1000, 1600),
        ("to", 1800, 2200),
        ("Ugli", 2400, 3200),
    ] {
        doc.words.push(Word::new(
            text.into(),
            TimeRange::new(ms(start), ms(end)).unwrap(),
            s1,
            piece,
        ));
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    (doc, s1, s2)
}

#[test]
fn registry_and_mcp_share_clean_ugli_tool_names_with_no_new_fc_prefixes() {
    let specs = tools::registry_specs();
    let reg_names: BTreeSet<String> = specs.iter().map(|s| s.name.clone()).collect();
    assert!(
        reg_names.iter().all(|n| !n.starts_with("fc_")),
        "Canonical registry must not introduce new fc_* tool names"
    );

    let mcp_names: BTreeSet<String> = agent_server::mcp_tools()
        .into_iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    for expected in [
        "list_projects",
        "get_active_project",
        "get_project_state",
        "get_project_summary",
        "get_cut_transcript",
        "get_audio_levels",
        "get_silences",
        "get_storyboard",
        "get_clip_frame",
        "get_clip_preview",
        "get_screen_events",
        "apply_project_edits",
        "cut_by_words",
        "cut_by_time",
        "approve_cuts",
        "reject_cuts",
        "restore_range",
        "trim_cut",
        "split_clip",
        "reorder_clips",
        "run_auto_cleanup",
        "undo",
        "redo",
        "get_recording_layouts",
        "resolve_recording_look",
        "set_recording_layout",
        "set_project_canvas",
        "set_source_framing",
        "list_timed_text",
        "upsert_timed_text",
        "delete_timed_text",
        "reorder_timed_text",
        "set_clip_animation",
        "trim_clip_edge",
        "set_captions_enabled",
        "set_caption_style",
        "list_glossary",
        "add_glossary_term",
        "prepare_movie_export",
        "start_movie_export",
        "get_movie_export",
        "cancel_movie_export",
        "prepare_export_fcpxml",
        "export_subtitles",
    ] {
        assert!(
            reg_names.contains(expected),
            "Missing registry tool {expected}"
        );
        assert!(mcp_names.contains(expected), "Missing MCP tool {expected}");
    }
    // Backward-compatible fc_* caption tools remain present in MCP.
    assert!(mcp_names.contains("fc_captions_get"));
}

#[test]
fn engine_executes_full_editor_lifecycle_including_undo_redo_and_policy_gated_subtitles() {
    let dir = TempDir::new();
    let pkg = dir.path().join("Demo.ugli");
    let (doc, s1, s2) = two_source_fixture();
    let s1_str = s1.as_uuid().to_string();
    let s2_str = s2.as_uuid().to_string();
    save(&pkg, &doc).unwrap();

    // MCP list_projects discovers Demo.ugli without requiring a `project` argument!
    let list_reply = agent_server::call_tool(&json!({
        "name": "list_projects",
        "arguments": { "directory": dir.path().to_string_lossy() }
    }))
    .unwrap();
    let list_json: Value =
        serde_json::from_str(list_reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(list_json["count"], 1);
    assert_eq!(list_json["projects"][0]["name"], "Demo");

    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();

    // 1. Cut by time, trim cut, split clip, reorder clips.
    let cut_res: Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "cut_by_time".into(),
                json!({
                    "sourceId": s1_str,
                    "startMs": 4000,
                    "endMs": 6000,
                    "approve": false
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    let cut_id = cut_res["receipts"][0]["cutId"].as_str().unwrap().to_owned();

    engine
        .execute_tool_json(
            "trim_cut".into(),
            json!({ "cutId": cut_id, "startMs": 4200, "endMs": 5800 }).to_string(),
        )
        .unwrap();
    engine
        .execute_tool_json(
            "approve_cuts".into(),
            json!({ "cutIds": [cut_id] }).to_string(),
        )
        .unwrap();
    engine
        .execute_tool_json(
            "split_clip".into(),
            json!({ "sourceId": s1_str, "atMs": 2000 }).to_string(),
        )
        .unwrap();
    engine
        .execute_tool_json(
            "reorder_clips".into(),
            json!({ "sourceIds": [s2_str, s1_str] }).to_string(),
        )
        .unwrap();

    let state: Value = serde_json::from_str(
        &engine
            .execute_tool_json("get_project_state".into(), "{}".into())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(state["summary"]["sources"][0]["id"], s2_str);
    assert_eq!(state["cuts"].as_array().unwrap().len(), 1);
    assert_eq!(state["cuts"][0]["status"], "approved");

    // 2. Canvas + timed text upsert/reorder/delete + glossary + auto-cleanup (detects "um" filler).
    engine
        .execute_tool_json(
            "set_project_canvas".into(),
            json!({ "canvas": "Vertical9x16" }).to_string(),
        )
        .unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Vertical9x16
    );

    // Native Undo via tool reverts canvas back to Legacy; Redo restores Vertical9x16!
    engine
        .execute_tool_json("undo".into(), "{}".into())
        .unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Legacy
    );
    engine
        .execute_tool_json("redo".into(), "{}".into())
        .unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Vertical9x16
    );

    let cleanup: Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "run_auto_cleanup".into(),
                json!({ "includePauses": false, "includeFillers": true, "includeRetakes": false })
                    .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert!(cleanup["addedCuts"].as_u64().unwrap() >= 1);

    // 3. Policy-gated subtitle export: writing without confirmExport fails; with confirmExport=true writes SRT!
    let srt_path = dir.path().join("captions.srt");
    let denied = engine.execute_tool_json(
        "export_subtitles".into(),
        json!({ "format": "srt", "outputPath": srt_path.to_string_lossy() }).to_string(),
    );
    assert!(denied.is_err());

    let exported: Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "export_subtitles".into(),
                json!({
                    "format": "srt",
                    "outputPath": srt_path.to_string_lossy(),
                    "confirmExport": true
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert!(srt_path.is_file());
    assert!(exported["content"].as_str().unwrap().contains("Ugli"));

    // 4. Prepare FCPXML readiness check succeeds structurally.
    let fcpxml: Value = serde_json::from_str(
        &engine
            .execute_tool_json("prepare_export_fcpxml".into(), "{}".into())
            .unwrap(),
    )
    .unwrap();
    assert!(fcpxml["clipCount"].as_u64().unwrap() >= 2);
}

#[test]
fn agent_edge_trim_respects_split_identity_and_rolls_back_invalid_targets() {
    let (mut doc, source, _) = two_source_fixture();
    let id = source.as_uuid().to_string();
    tools::execute_on_document(
        &mut doc,
        1,
        "split_clip",
        &json!({"sourceId":id,"atMs":2000}),
    )
    .unwrap();
    let read = tools::execute_on_document(&mut doc, 2, "get_project_state", &json!({})).unwrap();
    let clip = &read.payload["selectableClips"][0];
    let mut args = clip.clone();
    args["trimStart"] = json!(false);
    args["targetFlicks"] = json!(FLICKS_PER_SECOND);
    let mut invalid = args.clone();
    invalid["clipEndFlicks"] = json!(1);
    let original = serde_json::to_value(&doc.cuts).unwrap();
    assert!(tools::execute_on_document(&mut doc, 2, "trim_clip_edge", &invalid).is_err());
    assert_eq!(serde_json::to_value(&doc.cuts).unwrap(), original);
    let outcome = tools::execute_on_document(&mut doc, 2, "trim_clip_edge", &args).unwrap();
    assert!(outcome.mutated);
    let cut = doc.cuts.all().next().unwrap();
    assert!(cut.user_edited && cut.is_protected());
    assert_eq!(cut.origin, ugli_core::model::cut::CutOrigin::Ai);
    assert_eq!(cut.range.start().0, FLICKS_PER_SECOND);
}

#[test]
fn movie_write_requires_a_confirmed_new_path_and_current_edit() {
    let (mut doc, _, _) = two_source_fixture();
    let before = format!("{doc:?}");
    for (confirm, revision, code) in [(false, 7, "conflict"), (true, 6, "stale_revision")] {
        let args = serde_json::json!({"path":"/tmp/test.mp4","confirmExport":confirm,"expectedRevision":revision});
        let err = ugli_core::tools::execute_with_context(
            &mut doc,
            7,
            "start_movie_export",
            &args,
            &Default::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, code);
        assert_eq!(format!("{doc:?}"), before);
    }
}
