use chrono::Utc;
use serde_json::json;
use std::{fs, path::PathBuf, sync::Arc};
use ugli_core::{
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::Project,
        source::{Fingerprint, Source},
    },
    project::{Document, save},
    recording::telemetry::{
        MouseEvent, MouseEventKind, MouseTelemetryTrack, TELEMETRY_SCHEMA_VERSION,
    },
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
        let p = std::env::temp_dir().join(format!("ugli-zoom01-{}", Uuid::now_v7()));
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

#[test]
fn mouse_telemetry_persists_clusters_clicks_and_maps_dual_clocks_across_cuts() {
    let dir = TempDir::new();
    let pkg = dir.path().join("Telemetry.ugli");
    let caches = dir.path().join("caches");
    fs::create_dir_all(&caches).unwrap();

    let mut project = Project::new("Telemetry Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = ms(12_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: dir.path().join("capture.mp4"),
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
    let mut doc = Document::empty(project);
    save(&pkg, &doc).unwrap();

    let track = MouseTelemetryTrack {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        source_id: sid.as_uuid().to_string(),
        cursor_hidden_in_video: true,
        capture_width: 1920,
        capture_height: 1080,
        duration_flicks: duration.0,
        events: vec![
            // Cluster 1 inside cut [1000..3000ms]
            MouseEvent {
                time_flicks: ms(1500).0,
                kind: MouseEventKind::LeftDown,
                x: 0.20,
                y: 0.25,
                cursor_style: Some("pointer".into()),
                app_name: Some("Safari".into()),
                window_title: None,
            },
            // Cluster 2 after cut: two nearby clicks at 5000ms and 5800ms -> edited 3000ms..3800ms
            MouseEvent {
                time_flicks: ms(5000).0,
                kind: MouseEventKind::LeftDown,
                x: 0.72,
                y: 0.40,
                cursor_style: Some("pointer".into()),
                app_name: Some("Ugli".into()),
                window_title: None,
            },
            MouseEvent {
                time_flicks: ms(5800).0,
                kind: MouseEventKind::DoubleClick,
                x: 0.76,
                y: 0.42,
                cursor_style: Some("pointer".into()),
                app_name: Some("Ugli".into()),
                window_title: None,
            },
            MouseEvent {
                time_flicks: ms(6200).0,
                kind: MouseEventKind::Move,
                x: 0.77,
                y: 0.43,
                cursor_style: Some("arrow".into()),
                app_name: None,
                window_title: None,
            },
        ],
    };

    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();
    engine
        .save_mouse_telemetry_json(
            sid.as_uuid().to_string(),
            caches.to_string_lossy().into_owned(),
            serde_json::to_string(&track).unwrap(),
        )
        .unwrap();

    // Adjacent media must never inherit another recording's cursor positions.
    let mut foreign = track.clone();
    foreign.source_id = SourceId::new().as_uuid().to_string();
    foreign
        .write_cached(&dir.path().join("events.json"))
        .unwrap();
    let mut unordered = track.clone();
    unordered.events.reverse();
    assert!(unordered.validate().is_err());

    // Approve cut [1000..3000ms].
    let cut = Cut::new(
        sid,
        TimeRange::new(ms(1000), ms(3000)).unwrap(),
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

    // Edited clock clicksOnly=true sees the 2 surviving clicks shifted back by 2000ms, plus 1 merged cluster!
    let edited = tools::execute_with_context(
        &mut doc,
        2,
        "get_mouse_events",
        &json!({ "clock": "edited", "clicksOnly": true }),
        &ctx,
    )
    .unwrap();
    assert_eq!(edited.payload["telemetrySources"], 1);
    assert_eq!(edited.payload["total"], 2);
    assert_eq!(edited.payload["events"][0]["sourceTimeMs"], 5000.0);
    assert_eq!(edited.payload["events"][0]["editedTimeMs"], 3000.0);
    assert_eq!(edited.payload["clusters"].as_array().unwrap().len(), 1);
    assert_eq!(edited.payload["clusters"][0]["clickCount"], 2);
    assert_eq!(edited.payload["clusters"][0]["editedStartMs"], 3000.0);
}
