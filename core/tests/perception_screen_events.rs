use chrono::Utc;
use serde_json::json;
use std::{fs, path::PathBuf, sync::Arc};
use ugli_core::{
    audio::{
        cache::ProjectCache,
        silence::{SilenceMap, SilenceOptions},
    },
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    media::screen_index::{
        OcrTextSpan, SCREEN_INDEX_SCHEMA_VERSION, ScreenEvent, ScreenEventIndex, ScreenEventKind,
    },
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::Project,
        source::{Fingerprint, Source},
    },
    project::{Document, save},
    rules::{Rules, pauses_with_words_and_screen_events},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct NoopListener;
impl EngineListener for NoopListener {
    fn on_event(&self, _batch: EngineEventBatch) {}
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-perc-screen-{}", Uuid::now_v7()));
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
    let mut project = Project::new("Screen Activity Test".into(), "default".into());
    let source_id = SourceId::new();
    let duration = ms(10_000);
    let source = Source {
        id: source_id,
        order: 0,
        path: std::env::temp_dir().join("ugli-screen-fixture.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 16384,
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
    (Document::empty(project), source_id)
}

fn sample_index(source_id: SourceId) -> ScreenEventIndex {
    ScreenEventIndex {
        schema_version: SCREEN_INDEX_SCHEMA_VERSION,
        source_id: source_id.as_uuid().to_string(),
        duration_flicks: ms(10_000).0,
        sample_interval_ms: 1000,
        events: vec![
            ScreenEvent {
                start_flicks: ms(1000).0,
                end_flicks: ms(2000).0,
                kind: ScreenEventKind::SceneChange,
                motion_score: 0.42,
                summary: "Opened Stripe Dashboard".into(),
                ocr_texts: vec![OcrTextSpan {
                    text: "Billing & Subscriptions".into(),
                    confidence: 0.94,
                    x: 0.1,
                    y: 0.08,
                    width: 0.35,
                    height: 0.05,
                }],
            },
            ScreenEvent {
                start_flicks: ms(4000).0,
                end_flicks: ms(6000).0,
                kind: ScreenEventKind::UiAction,
                motion_score: 0.18,
                summary: "Clicked Deploy to Production".into(),
                ocr_texts: vec![OcrTextSpan {
                    text: "Deploy to Production".into(),
                    confidence: 0.96,
                    x: 0.7,
                    y: 0.12,
                    width: 0.2,
                    height: 0.04,
                }],
            },
        ],
    }
}

#[test]
fn screen_events_tool_filters_by_ocr_query_motion_and_dual_clocks() {
    let dir = TempDir::new();
    let (mut doc, source_id) = fixture_doc();
    let pkg = dir.path().join("ScreenEvents.ugli");
    save(&pkg, &doc).unwrap();

    // Persist index via Engine::save_screen_events_json.
    let caches = dir.path().join("caches");
    fs::create_dir_all(&caches).unwrap();
    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();
    let index = sample_index(source_id);
    engine
        .save_screen_events_json(
            source_id.as_uuid().to_string(),
            caches.to_string_lossy().into_owned(),
            serde_json::to_string(&index).unwrap(),
        )
        .unwrap();

    // Approve a cut over [1000..2000ms] (removes the Stripe Dashboard opening, shifts Deploy from 4000ms -> 3000ms).
    let cut = Cut::new(
        source_id,
        TimeRange::new(ms(1000), ms(2000)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();

    let ctx = ToolContext {
        cache_root: Some(&caches),
        ..ToolContext::default()
    };

    // Edited clock hides the cut event and shifts the remaining event back by 1000ms.
    let edited = tools::execute_with_context(
        &mut doc,
        2,
        "get_screen_events",
        &json!({ "clock": "edited" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(edited.payload["indexedSources"], 1);
    assert_eq!(edited.payload["count"], 1);
    assert_eq!(edited.payload["events"][0]["sourceStartMs"], 4000.0);
    assert_eq!(edited.payload["events"][0]["editedStartMs"], 3000.0);
    assert_eq!(edited.payload["events"][0]["editedEndMs"], 5000.0);

    // OCR query finds "billing" on source clock even though it was cut.
    let queried = tools::execute_with_context(
        &mut doc,
        2,
        "get_screen_events",
        &json!({ "clock": "source", "query": "billing" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(queried.payload["count"], 1);
    assert_eq!(queried.payload["events"][0]["cut"], true);
    assert_eq!(
        queried.payload["events"][0]["summary"],
        "Opened Stripe Dashboard"
    );

    // Verify cache file exists under ProjectCache.
    let cache = ProjectCache::new(&caches, doc.project.id).unwrap();
    let paths = cache
        .source(source_id, &doc.project.sources()[0].file_fingerprint)
        .unwrap();
    assert!(paths.screen_events.is_file());
}

#[test]
fn silent_demo_protection_preserves_active_ui_pauses_while_cutting_idle_silences() {
    let (doc, source_id) = fixture_doc();
    let source = &doc.project.sources()[0];
    let index = sample_index(source_id);

    // Two 2-second silences:
    // 1. [4000..6000ms]: silent UI demo ("Clicked Deploy to Production", motion=0.18 >= 0.08) -> PROTECTED!
    // 2. [7000..9000ms]: completely static idle silence (no screen events) -> STILL CUT!
    let mut loudness = vec![-10.0_f32; 1000];
    for val in &mut loudness[400..600] {
        *val = -70.0;
    }
    for val in &mut loudness[700..900] {
        *val = -70.0;
    }
    let (speech, _, ranges) = ugli_core::audio::silence::detect_from_loudness(
        &loudness,
        source.duration,
        SilenceOptions::default(),
        &Default::default(),
    )
    .unwrap();
    let smap = SilenceMap {
        duration: source.duration,
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: speech,
        ranges,
    };

    let rules = Rules::default();
    let without_protection = pauses_with_words_and_screen_events(source, &smap, &rules, &[], None);
    assert_eq!(without_protection.len(), 2);

    let with_protection =
        pauses_with_words_and_screen_events(source, &smap, &rules, &[], Some(&index));
    assert_eq!(with_protection.len(), 1);
    // Only the idle [7000..9000ms] silence remains proposed for cutting!
    assert!(with_protection[0].range.start() >= ms(7000));
    assert!(with_protection[0].range.end() <= ms(9000));
}
