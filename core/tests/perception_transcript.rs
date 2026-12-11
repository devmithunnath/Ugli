use chrono::Utc;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};
use ugli_core::{
    agent_server,
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        piece::PieceAddress,
        project::Project,
        source::{Fingerprint, Source},
        word::Word,
    },
    project::{Document, save},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools,
    transcribe::whisper::OfflineSpeechRequest,
};
use uuid::Uuid;

struct NoopListener;
impl EngineListener for NoopListener {
    fn on_event(&self, _batch: EngineEventBatch) {}
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-perc-transcript-{}", Uuid::now_v7()));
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

fn fixture_with_cut() -> (Document, SourceId) {
    let mut project = Project::new("Dual Clock Test".into(), "default".into());
    let source_id = SourceId::new();
    let duration = ms(10_000);
    let source = Source {
        id: source_id,
        order: 0,
        path: std::env::temp_dir().join("ugli-dual-clock.mp4"),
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
    };
    project.add_source(source).unwrap();
    let mut doc = Document::empty(project);
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    // Words with deliberate gaps and a middle filler that will be cut:
    // 0: "Hello"   [0..800]
    // 1: "um"      [1000..1800]   <-- cut [1000..3000] (2000ms removed)
    // 2: "uh"      [2000..2600]   <-- inside cut
    // 3: "welcome" [3200..4000]   <-- shifts on edited clock to [1200..2000]
    // 4: "back"    [4500..5100]   <-- shifts on edited clock to [2500..3100]
    let specs = [
        ("Hello", 0, 800, Some(0)),
        ("um", 1000, 1800, Some(0)),
        ("uh", 2000, 2600, Some(0)),
        ("welcome", 3200, 4000, Some(0)),
        ("back", 4500, 5100, Some(1)),
    ];
    for (text, s, e, speaker) in specs {
        let mut word = Word::new(
            text.into(),
            TimeRange::new(ms(s), ms(e)).unwrap(),
            source_id,
            piece,
        );
        word.speaker = speaker;
        doc.words.push(word);
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;

    let cut = Cut::new(
        source_id,
        TimeRange::new(ms(1000), ms(3000)).unwrap(),
        CutReason::Filler,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();
    (doc, source_id)
}

#[test]
fn dual_clock_transcript_reports_source_and_edited_times_and_gaps() {
    let (mut doc, _source_id) = fixture_with_cut();

    let out = tools::execute_on_document(&mut doc, 7, "get_cut_transcript", &json!({})).unwrap();
    assert!(!out.mutated);
    assert_eq!(out.payload["revision"], 7);
    assert_eq!(out.payload["editedDurationMs"], 8000);
    assert_eq!(out.payload["total"], 5);

    let words = out.payload["words"].as_array().unwrap();
    assert_eq!(words[0]["index"], 0);
    assert_eq!(words[0]["text"], "Hello");
    assert_eq!(words[0]["cut"], false);
    assert_eq!(words[0]["sourceStartMs"], 0);
    assert_eq!(words[0]["sourceEndMs"], 800);
    assert_eq!(words[0]["editedStartMs"], 0);
    assert_eq!(words[0]["editedEndMs"], 800);
    assert_eq!(words[0]["gapAfterSourceMs"], 200);
    // Edited gap jumps across the removed 2000ms cut: Hello ends at 800ms, welcome starts at 1200ms -> 400ms gap.
    assert_eq!(words[0]["gapAfterEditedMs"], 400);

    // Cut words preserve source timing and index, with null edited timing.
    assert_eq!(words[1]["index"], 1);
    assert_eq!(words[1]["text"], "um");
    assert_eq!(words[1]["cut"], true);
    assert_eq!(words[1]["sourceStartMs"], 1000);
    assert!(words[1]["editedStartMs"].is_null());
    assert!(words[1]["gapAfterEditedMs"].is_null());

    // Surviving word after cut shifts back by 2000ms on edited clock.
    assert_eq!(words[3]["index"], 3);
    assert_eq!(words[3]["text"], "welcome");
    assert_eq!(words[3]["cut"], false);
    assert_eq!(words[3]["sourceStartMs"], 3200);
    assert_eq!(words[3]["editedStartMs"], 1200);
    assert_eq!(words[3]["editedEndMs"], 2000);
    assert_eq!(words[3]["gapAfterEditedMs"], 500);

    assert_eq!(words[4]["speaker"], 1);
    assert_eq!(words[4]["editedStartMs"], 2500);
}

#[test]
fn filtering_by_include_cut_clock_window_and_pagination_works() {
    let (mut doc, source_id) = fixture_with_cut();

    // Only surviving words.
    let kept = tools::execute_on_document(
        &mut doc,
        1,
        "get_cut_transcript",
        &json!({ "includeCut": false }),
    )
    .unwrap();
    assert_eq!(kept.payload["total"], 3);
    let kept_texts: Vec<&str> = kept.payload["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["text"].as_str().unwrap())
        .collect();
    assert_eq!(kept_texts, vec!["Hello", "welcome", "back"]);

    // Window on edited clock [1000..2200] with includeCut=false selects only "welcome" [1200..2000].
    let edited_win = tools::execute_on_document(
        &mut doc,
        1,
        "get_cut_transcript",
        &json!({
            "sourceId": source_id.as_uuid().to_string(),
            "clock": "edited",
            "includeCut": false,
            "startMs": 1000,
            "endMs": 2200
        }),
    )
    .unwrap();
    assert_eq!(edited_win.payload["total"], 1);
    assert_eq!(edited_win.payload["words"][0]["text"], "welcome");

    // Window on source clock [900..2700] selects the two cut fillers.
    let source_win = tools::execute_on_document(
        &mut doc,
        1,
        "get_cut_transcript",
        &json!({
            "clock": "source",
            "startMs": 900,
            "endMs": 2700
        }),
    )
    .unwrap();
    assert_eq!(source_win.payload["total"], 2);
    assert_eq!(source_win.payload["words"][0]["text"], "um");
    assert_eq!(source_win.payload["words"][1]["text"], "uh");
}

#[test]
fn engine_and_mcp_expose_get_cut_transcript_identically() {
    let dir = TempDir::new();
    let pkg = dir.path().join("DualClock.ugli");
    let (doc, _) = fixture_with_cut();
    save(&pkg, &doc).unwrap();

    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();
    let from_engine: Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "get_cut_transcript".into(),
                r#"{"includeCut":false}"#.into(),
            )
            .unwrap(),
    )
    .unwrap();

    let mcp_reply = agent_server::call_tool(&json!({
        "name": "get_cut_transcript",
        "arguments": {
            "project": pkg.to_string_lossy(),
            "includeCut": false
        }
    }))
    .unwrap();
    let text = mcp_reply["content"][0]["text"].as_str().unwrap();
    let from_mcp: Value = serde_json::from_str(text).unwrap();

    assert_eq!(from_engine["total"], from_mcp["total"]);
    assert_eq!(
        from_engine["editedDurationMs"],
        from_mcp["editedDurationMs"]
    );
    assert_eq!(from_engine["words"], from_mcp["words"]);

    // Verify verbatim disfluency toggle is exposed on OfflineSpeechRequest.
    let req = OfflineSpeechRequest::new();
    assert!(req.preserve_disfluencies());
    req.set_preserve_disfluencies(false);
    assert!(!req.preserve_disfluencies());
}
