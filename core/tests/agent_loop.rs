use chrono::Utc;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use ugli_core::{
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
    settings::agent_loop::{
        AgentRunConfig, append_conversation_turn, build_system_instruction,
        run_agent_loop_with_completer, turn_response_schema,
    },
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::ToolContext,
};
use uuid::Uuid;

struct NoopListener;
impl EngineListener for NoopListener {
    fn on_event(&self, _batch: EngineEventBatch) {}
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-agent-loop-{}", Uuid::now_v7()));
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

fn fixture_doc() -> (Document, SourceId) {
    let mut project = Project::new("Agent Loop Test".into(), "default".into());
    let source_id = SourceId::new();
    let duration = ms(10_000);
    project
        .add_source(Source {
            id: source_id,
            order: 0,
            path: std::env::temp_dir().join("ugli-agent-loop.mp4"),
            file_fingerprint: Fingerprint {
                size_bytes: 2048,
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
    let mut doc = Document::empty(project);
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    for (text, s, e) in [
        ("Hey", 0, 600),
        ("um", 700, 1300),
        ("check", 1500, 2100),
        ("this", 2200, 2700),
        ("out", 2800, 3400),
    ] {
        doc.words.push(Word::new(
            text.into(),
            TimeRange::new(ms(s), ms(e)).unwrap(),
            source_id,
            piece,
        ));
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    (doc, source_id)
}

#[test]
fn multiturn_agent_loop_inspects_edits_and_commits_as_single_undo_transaction() {
    let dir = TempDir::new();
    let pkg = dir.path().join("AgentRun.ugli");
    let (mut working_doc, source_id) = fixture_doc();
    let sid = source_id.as_uuid().to_string();
    let um_id = working_doc.words[1].word_id();
    save(&pkg, &working_doc).unwrap();

    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();
    let start_rev = engine.snapshot().unwrap().revision;
    let cancel = AtomicBool::new(false);
    let cfg = AgentRunConfig::default();
    let ctx = ToolContext::default();

    let mut turn_counter = 0usize;
    let outcome = run_agent_loop_with_completer(
        &mut working_doc,
        start_rev,
        "Remove the filler and switch to vertical with captions",
        &cfg,
        &ctx,
        &cancel,
        |instruction, data, _schema, _frame| {
            // Prompt-injection fencing must always be present in system instructions.
            assert!(instruction.contains("<untrusted_project_data>"));
            turn_counter += 1;
            match turn_counter {
                1 => Ok(json!({
                    "action": "call_tools",
                    "calls": [
                        {"name": "get_cut_transcript", "arguments": {}}
                    ]
                })),
                2 => {
                    // Verify Turn 1 transcript results were passed back under untrusted_project_data.
                    let hist = data["history"].as_array().unwrap();
                    assert_eq!(hist.len(), 1);
                    assert_eq!(
                        hist[0]["toolResults"][0]["untrusted_project_data"]["words"][1]["text"],
                        "um"
                    );
                    Ok(json!({
                        "action": "call_tools",
                        "calls": [
                            {
                                "name": "apply_project_edits",
                                "arguments": {
                                    "label": "Remove filler & format vertical",
                                    "operations": [
                                        {
                                            "op": "cut_by_words",
                                            "sourceId": sid,
                                            "fromWordId": um_id,
                                            "toWordId": um_id,
                                            "reason": "filler",
                                            "approve": true
                                        },
                                        {"op": "set_canvas", "canvas": "Vertical9x16"},
                                        {"op": "set_captions_enabled", "enabled": true}
                                    ]
                                }
                            }
                        ]
                    }))
                }
                _ => Ok(json!({
                    "action": "final",
                    "reply": "Done! I removed the filler word, switched to 9:16 portrait, and turned captions on.",
                    "undoLabel": "Agent: Format for Shorts",
                    "summaryPills": ["Removed 1 filler", "9:16 portrait", "Captions on"]
                })),
            }
        },
    )
    .unwrap();

    assert_eq!(outcome.turns, 3);
    assert!(outcome.mutated);
    assert_eq!(outcome.applied_operations, 3);
    assert_eq!(outcome.steps.len(), 2);
    assert_eq!(outcome.steps[0].label, "Checked transcript");
    assert_eq!(outcome.steps[1].label, "Applied 3 timeline edits");

    append_conversation_turn(
        &mut working_doc,
        "Remove the filler and switch to vertical with captions",
        &outcome,
    );
    engine
        .commit_agent_turn(
            working_doc,
            start_rev,
            outcome.undo_label.clone(),
            outcome.mutated,
        )
        .unwrap();

    let snap = engine.snapshot().unwrap();
    assert_eq!(snap.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(snap.cuts.len(), 1);
    assert_eq!(
        snap.history.undo_label.as_deref(),
        Some("Agent: Format for Shorts")
    );

    // Conversation persisted the structured steps & summary pills!
    let conv: Value = serde_json::from_str(&engine.conversation_json().unwrap()).unwrap();
    let msgs = conv["conversation"]["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["steps"].as_array().unwrap().len(), 2);
    assert_eq!(msgs[1]["summaryPills"][0], "Removed 1 filler");

    // ONE single Undo reverts ALL 3 turns atomically (cut + canvas + captions + conversation)!
    engine.undo_review(false).unwrap();
    let undone = engine.snapshot().unwrap();
    assert_eq!(undone.project.canvas, ProjectCanvas::Legacy);
    assert_eq!(undone.cuts.len(), 0);
}

#[test]
fn cancellation_and_rulebook_prompt_injection_behave_safely() {
    let (mut doc, _) = fixture_doc();
    let cancel = AtomicBool::new(false);
    let cfg = AgentRunConfig {
        ai_rules: Some("Never cut my code demo; keep intro punchy.".into()),
        target_length_sec: Some(90.0),
        ..AgentRunConfig::default()
    };
    let sys = build_system_instruction(&cfg);
    assert!(sys.contains("Never cut my code demo; keep intro punchy."));
    assert!(sys.contains("90 seconds"));

    let ctx = ToolContext::default();
    let err = run_agent_loop_with_completer(
        &mut doc,
        1,
        "Make it tight",
        &cfg,
        &ctx,
        &cancel,
        |_inst, _data, _schema, _frame| {
            cancel.store(true, Ordering::Release);
            Ok(json!({"action": "final", "reply": "Should not commit"}))
        },
    )
    .unwrap_err();
    assert_eq!(err, "Cancelled.");
}

fn assert_strict_json_schema(schema: &Value, path: &str) {
    let obj = schema
        .as_object()
        .unwrap_or_else(|| panic!("{path}: schema node must be a JSON object"));
    assert!(
        !obj.contains_key("maxItems"),
        "{path}: maxItems is rejected by OpenAI/Codex strict structured output schemas"
    );
    if obj.get("type").and_then(Value::as_str) == Some("object") {
        assert_eq!(
            obj.get("additionalProperties").and_then(Value::as_bool),
            Some(false),
            "{path}: object schema must declare additionalProperties: false for Codex/OpenAI strict mode"
        );
        let props = obj
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| {
                panic!("{path}: object schema must declare explicit properties (no open object)")
            });
        assert!(
            !props.is_empty(),
            "{path}: object schema properties must not be empty"
        );
        let required: Vec<&str> = obj
            .get("required")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{path}: object schema must declare required array"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for key in props.keys() {
            assert!(
                required.contains(&key.as_str()),
                "{path}: property `{key}` must be listed in required for Codex/OpenAI strict mode"
            );
            assert_strict_json_schema(&props[key], &format!("{path}.properties.{key}"));
        }
    }
    if let Some(items) = obj.get("items") {
        assert_strict_json_schema(items, &format!("{path}.items"));
    }
}

#[test]
fn turn_response_schema_conforms_to_openai_and_codex_strict_mode_and_parses_arguments_json() {
    let schema = turn_response_schema();
    assert_strict_json_schema(&schema, "turn_response_schema");

    let sys = build_system_instruction(&AgentRunConfig::default());
    assert!(sys.contains("argumentsJson"));
    assert!(sys.contains("Args:"));

    let (mut doc, _) = fixture_doc();
    let cancel = AtomicBool::new(false);
    let cfg = AgentRunConfig::default();
    let ctx = ToolContext::default();
    let mut turn = 0usize;

    let outcome = run_agent_loop_with_completer(
        &mut doc,
        1,
        "Turn captions on and match my brand style",
        &cfg,
        &ctx,
        &cancel,
        |_inst, data, _schema, _frame| {
            turn += 1;
            match turn {
                // Turn 1: malformed argumentsJson recovers cleanly as a tool error instead of aborting.
                1 => Ok(json!({
                    "action": "call_tools",
                    "calls": [
                        {"name": "set_captions_enabled", "argumentsJson": "{not valid json"}
                    ],
                    "reply": "",
                    "undoLabel": "",
                    "summaryPills": []
                })),
                // Turn 2: valid JSON-encoded argumentsJson + empty string for no-arg tool.
                2 => {
                    let hist = data["history"].as_array().unwrap();
                    assert_eq!(hist.len(), 1);
                    assert_eq!(hist[0]["toolResults"][0]["ok"], false);
                    Ok(json!({
                        "action": "call_tools",
                        "calls": [
                            {"name": "get_project_summary", "argumentsJson": ""},
                            {"name": "set_captions_enabled", "argumentsJson": "{\"enabled\":true}"}
                        ],
                        "reply": "",
                        "undoLabel": "",
                        "summaryPills": []
                    }))
                }
                _ => Ok(json!({
                    "action": "final",
                    "calls": [],
                    "reply": "Captions are turned on.",
                    "undoLabel": "Agent: Turn captions on",
                    "summaryPills": ["Captions on"]
                })),
            }
        },
    )
    .unwrap();

    assert_eq!(outcome.turns, 3);
    assert!(outcome.mutated);
    assert!(doc.captions.enabled);
    assert_eq!(outcome.reply, "Captions are turned on.");
}

#[test]
fn local_dsp_fast_path_bypasses_llm_completer_for_mechanical_prompts() {
    let (mut doc, _) = fixture_doc();
    let cancel = AtomicBool::new(false);
    let cfg = AgentRunConfig::default();
    let ctx = ToolContext::default();

    let outcome = run_agent_loop_with_completer(
        &mut doc,
        1,
        "Turn captions on and polish voice for podcast loudness",
        &cfg,
        &ctx,
        &cancel,
        |_inst, _data, _schema, _frame| {
            panic!("LLM completer must NOT be called for local DSP fast-path prompts")
        },
    )
    .unwrap();

    assert_eq!(outcome.turns, 0);
    assert!(outcome.mutated);
    assert!(doc.captions.enabled);
    assert!(doc.project.voice_polish.enabled);
    assert_eq!(doc.project.voice_polish.target_lufs, -16.0);
    assert_eq!(outcome.receipt.execution_mode, "local_dsp");
    assert_eq!(outcome.receipt.estimated_input_tokens, 0);
    assert_eq!(outcome.receipt.estimated_output_tokens, 0);
    assert!(outcome.receipt.summary_line.starts_with("Local DSP"));
}

#[test]
fn cutting_short_filler_snaps_full_spoken_tail_and_coalesces_adjacent_silences_and_pause_cuts() {
    use std::collections::BTreeMap;
    use ugli_core::{
        audio::silence::SilenceMap,
        model::cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        tools,
    };

    let (mut doc, source_id) = fixture_doc();
    let sid = source_id.as_uuid().to_string();
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    // Build a realistic transcript where:
    // - "Hello" is audible 1.00..1.60s
    // - 0.55s silence 1.60..2.15s (below standalone pause threshold!)
    // - "so" has ASR timestamp 2.15..2.27s (120ms), while actual spoken "sooo" audio continues to 2.50s!
    // - 0.55s silence 2.50..3.05s (also below standalone pause threshold!)
    // - "today" is audible 3.05..3.70s
    doc.words = vec![
        Word::new(
            "Hello".into(),
            TimeRange::new(ms(1000), ms(1600)).unwrap(),
            source_id,
            piece,
        ),
        Word::new(
            "so".into(),
            TimeRange::new(ms(2150), ms(2270)).unwrap(),
            source_id,
            piece,
        ),
        Word::new(
            "today".into(),
            TimeRange::new(ms(3050), ms(3700)).unwrap(),
            source_id,
            piece,
        ),
    ];
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    let so_id = doc.words[1].word_id();

    let mut loudness = vec![-65.0_f32; 1000]; // 10.0s @ 10ms windows
    loudness[100..160].fill(-20.0); // "Hello" 1.00..1.60s
    loudness[215..250].fill(-22.0); // full spoken "sooo" 2.15..2.50s (extends 230ms past ASR end!)
    loudness[305..370].fill(-20.0); // "today" 3.05..3.70s
    let silence_map = Arc::new(SilenceMap {
        duration: ms(10_000),
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![
            TimeRange::new(ms(0), ms(1000)).unwrap(),
            TimeRange::new(ms(1600), ms(2150)).unwrap(),
            TimeRange::new(ms(2500), ms(3050)).unwrap(),
            TimeRange::new(ms(3700), ms(10_000)).unwrap(),
        ],
    });
    let mut silences = BTreeMap::new();
    silences.insert(source_id, silence_map);
    let ctx = ToolContext {
        silences: Some(&silences),
        ..ToolContext::default()
    };

    // 1. Verify get_cut_transcript onlyFillers + matchWords locates "so" cleanly.
    let lookup = tools::execute_with_context(
        &mut doc,
        1,
        "get_cut_transcript",
        &json!({"includeCut": false, "onlyFillers": true}),
        &ctx,
    )
    .unwrap();
    let found = lookup.payload["words"].as_array().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["text"], "so");
    assert_eq!(found[0]["isFiller"], true);

    // 2. Scenario A: Cut "so" when surrounded by two sub-threshold 0.55s silences (1.1s combined!).
    let mut doc_a = doc.clone();
    let res_a = tools::execute_with_context(
        &mut doc_a,
        1,
        "cut_by_words",
        &json!({
            "sourceId": sid,
            "fromWordId": so_id,
            "toWordId": so_id,
            "reason": "filler",
            "approve": true
        }),
        &ctx,
    )
    .unwrap();
    assert!(res_a.mutated);
    let cuts_a = doc_a.cuts.for_source(source_id);
    assert_eq!(cuts_a.len(), 1, "expected 1 coalesced cut, got {cuts_a:?}");
    let cut_a = &cuts_a[0];
    assert_eq!(cut_a.status, CutStatus::Approved);
    // Entire spoken "sooo" (up to 2.50s) AND surrounding excess silence must be removed!
    assert!(
        cut_a.range.end() >= ms(2900) && cut_a.range.end() <= ms(3050),
        "cut end {:?}s must remove full 'so' tail (2.50s) and trailing silence up to ~3.0s",
        cut_a.range.end().as_seconds_f64()
    );
    assert!(
        cut_a.range.start() >= ms(1600) && cut_a.range.start() <= ms(1800),
        "cut start {:?}s must trim leading dead silence down to crisp breath after 'Hello' (1.60s)",
        cut_a.range.start().as_seconds_f64()
    );
    let remaining_pause_ms =
        (cut_a.range.start().0 - ms(1600).0 + ms(3050).0 - cut_a.range.end().0) * 1000
            / FLICKS_PER_SECOND;
    assert!(
        remaining_pause_ms <= 350,
        "remaining pause between 'Hello' and 'today' should be crisp (<= 350ms), got {remaining_pause_ms}ms"
    );

    // 3. Scenario B: Existing Approved Pause cut right before "so" must bridge seamlessly into 1 cut!
    let mut doc_b = doc.clone();
    let pause_cut = Cut::new(
        source_id,
        TimeRange::new(ms(1750), ms(2050)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let pause_ids = doc_b.cuts.add(pause_cut).unwrap();
    doc_b
        .cuts
        .set_status(pause_ids[0], CutStatus::Approved)
        .unwrap();

    let res_b = tools::execute_with_context(
        &mut doc_b,
        1,
        "cut_by_words",
        &json!({
            "sourceId": sid,
            "fromWordId": so_id,
            "toWordId": so_id,
            "reason": "filler",
            "approve": true
        }),
        &ctx,
    )
    .unwrap();
    assert!(res_b.mutated);
    let cuts_b = doc_b.cuts.for_source(source_id);
    assert_eq!(
        cuts_b.len(),
        1,
        "existing Pause cut + newly cut filler 'so' must coalesce into 1 seamless cut: {cuts_b:?}"
    );
    assert!(cuts_b[0].range.start() <= ms(1750));
    assert!(cuts_b[0].range.end() >= ms(2900) && cuts_b[0].range.end() <= ms(3050));

    // 4. Verify system instruction forbids caption-only filler hiding and declares Split-Brain Director contract.
    let sys = build_system_instruction(&AgentRunConfig::default());
    assert!(sys.contains("VIDEO & AUDIO CUTTING vs. CAPTIONS"));
    assert!(sys.contains("NEVER rely on or change caption"));
    assert!(sys.contains("SPLIT-BRAIN PHYSICS GUARANTEE"));
    assert!(sys.contains("Creative Director"));
}

#[test]
fn director_mutating_turn_auto_enforces_post_llm_dsp_physics_and_readonly_stays_director() {
    use std::collections::BTreeMap;
    use ugli_core::{audio::silence::SilenceMap, model::project::ProjectCanvas, tools};

    let (mut doc, source_id) = fixture_doc();
    doc.project.canvas = ProjectCanvas::Vertical9x16;
    let sid = source_id.as_uuid().to_string();

    // Build a 10s loudness map matching fixture_doc's words ("Hello" 0.5..1.0s, "um" 1.1..1.4s, "world" 1.5..2.0s)
    // plus a second word later so we have clean silence at 2.0..5.0s and speech at 5.0..5.8s.
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let ms = |m: i64| Time(m * (FLICKS_PER_SECOND / 1000));
    doc.words = vec![
        Word::new(
            "Hello".into(),
            TimeRange::new(ms(1000), ms(1800)).unwrap(),
            source_id,
            piece,
        ),
        Word::new(
            "world".into(),
            TimeRange::new(ms(4200), ms(5000)).unwrap(),
            source_id,
            piece,
        ),
    ];
    doc.sentences = vec![
        ugli_core::model::word::Sentence::from_words(1, &doc.words, 0, doc.words.len()).unwrap(),
    ];

    let total_windows = 1000; // 10s * 100 windows/sec
    let mut loudness = vec![-56.0_f32; total_windows];
    for (idx, db) in loudness.iter_mut().enumerate() {
        let t_ms = idx * 10;
        if (1000..1800).contains(&t_ms) || (4200..5000).contains(&t_ms) {
            *db = -16.0;
        }
    }
    let silence = SilenceMap {
        duration: Time(10 * FLICKS_PER_SECOND),
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -16.0,
        ranges: vec![
            TimeRange::new(ms(0), ms(1000)).unwrap(),
            TimeRange::new(ms(1800), ms(4200)).unwrap(),
            TimeRange::new(ms(5000), ms(10000)).unwrap(),
        ],
    };
    let mut silences = BTreeMap::new();
    silences.insert(source_id, Arc::new(silence));
    let ctx = ToolContext {
        silences: Some(&silences),
        ..ToolContext::default()
    };
    let cancel = AtomicBool::new(false);
    let cfg = AgentRunConfig::default();

    // 1. Read-only Director turn -> execution_mode == "director", no DSP mutation
    let ro = run_agent_loop_with_completer(
        &mut doc,
        1,
        "Summarize the hook of this video",
        &cfg,
        &ctx,
        &cancel,
        |_inst, _data, _schema, _frame| {
            Ok(json!({
                "action": "final",
                "calls": [],
                "reply": "Short intro clip saying Hello world.",
                "undoLabel": "",
                "summaryPills": []
            }))
        },
    )
    .unwrap();
    assert_eq!(ro.turns, 1);
    assert!(!ro.mutated);
    assert_eq!(ro.receipt.execution_mode, "director");

    // 2. Creative Director turn intentionally creates sloppy cut clipping words + overlapping unsafe titles.
    //    Post-Director DSP MUST automatically snap the cut seam and separate/clamp the titles!
    let mut turn = 0usize;
    let outcome = run_agent_loop_with_completer(
        &mut doc,
        1,
        "Make this a vertical Short with two chapter titles and tighten the gap",
        &cfg,
        &ctx,
        &cancel,
        |_inst, _data, _schema, _frame| {
            turn += 1;
            if turn == 1 {
                Ok(json!({
                    "action": "call_tools",
                    "calls": [
                        {
                            "name": "cut_by_time",
                            "argumentsJson": json!({
                                "sourceId": sid,
                                "startMs": 1400, // clips "Hello" (1.0..1.8s)
                                "endMs": 4500,   // clips "world" (4.2..5.0s)
                                "reason": "pause",
                                "approve": true
                            }).to_string()
                        },
                        {
                            "name": "upsert_timed_text",
                            "argumentsJson": json!({
                                "text": {
                                    "id": uuid::Uuid::now_v7().to_string(),
                                    "source_id": sid,
                                    "start_flicks": FLICKS_PER_SECOND,
                                    "end_flicks": 3 * FLICKS_PER_SECOND,
                                    "text": "Step 1",
                                    "x": 0.01,
                                    "y": 0.04,
                                    "width": 0.70,
                                    "style": {
                                        "family": "Sans",
                                        "weight": 700,
                                        "size": 48.0,
                                        "foreground_rgb": 0x808080,
                                        "alignment": "Center",
                                        "background_opacity": 0.0
                                    }
                                }
                            }).to_string()
                        },
                        {
                            "name": "upsert_timed_text",
                            "argumentsJson": json!({
                                "text": {
                                    "id": uuid::Uuid::now_v7().to_string(),
                                    "source_id": sid,
                                    "start_flicks": FLICKS_PER_SECOND,
                                    "end_flicks": 3 * FLICKS_PER_SECOND,
                                    "text": "Step 2",
                                    "x": 0.10,
                                    "y": 0.14,
                                    "width": 0.70,
                                    "style": {
                                        "family": "Sans",
                                        "weight": 700,
                                        "size": 48.0,
                                        "foreground_rgb": 0x808080,
                                        "alignment": "Center",
                                        "background_opacity": 0.0
                                    }
                                }
                            }).to_string()
                        }
                    ],
                    "reply": "",
                    "undoLabel": "",
                    "summaryPills": []
                }))
            } else {
                Ok(json!({
                    "action": "final",
                    "calls": [],
                    "reply": "Added your chapter titles and tightened the gap.",
                    "undoLabel": "Add chapter titles",
                    "summaryPills": ["2 titles added"]
                }))
            }
        },
    )
    .unwrap();

    assert_eq!(outcome.turns, 2);
    assert!(outcome.mutated);
    assert_eq!(outcome.receipt.execution_mode, "director_plus_dsp");
    assert!(outcome.receipt.summary_line.contains("+ DSP"));
    assert!(
        outcome
            .steps
            .iter()
            .any(|s| s.tool_name == "run_dsp_physics_pass" && s.mutated),
        "expected automatic post-Director DSP step in {:?}",
        outcome.steps
    );
    assert!(outcome.summary_pills.iter().any(|p| p == "DSP verified"));

    // Verify zero remaining seam or visual composition issues!
    let seam_check = tools::execute_with_context(
        &mut doc,
        10,
        "verify_cut_seams",
        &json!({ "autoRepair": false }),
        &ctx,
    )
    .unwrap();
    assert_eq!(seam_check.payload["remainingIssues"], 0);

    let vis_check = tools::execute_with_context(
        &mut doc,
        10,
        "verify_visual_composition",
        &json!({ "autoRepair": false }),
        &ctx,
    )
    .unwrap();
    assert_eq!(vis_check.payload["remainingIssues"], 0);
}
