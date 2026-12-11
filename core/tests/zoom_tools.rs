use chrono::Utc;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};
use ugli_core::{
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::Project,
        source::{Fingerprint, Source},
        zoom::{ZoomEasing, ZoomOrigin, ZoomSection},
    },
    project::{Document, save},
    recording::telemetry::{
        MouseEvent, MouseEventKind, MouseTelemetryTrack, TELEMETRY_SCHEMA_VERSION,
        cached_telemetry_path,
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
        let p = std::env::temp_dir().join(format!("ugli-zoom03-{}", Uuid::now_v7()));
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
fn generate_auto_zooms_respects_cuts_and_preserves_manual_zooms() {
    let dir = TempDir::new();
    let caches = dir.path().join("caches");
    fs::create_dir_all(&caches).unwrap();

    let mut project = Project::new("Auto Zoom Test".into(), "default".into());
    let sid = SourceId::new();
    let sid_str = sid.as_uuid().to_string();
    let duration = ms(15_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: std::env::temp_dir().join("ugli-autozoom.mp4"),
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

    // Creator already placed a manual zoom at [1000..3000ms].
    project.zoom_sections.push(ZoomSection {
        id: "manual-keep".into(),
        source_id: sid_str.clone(),
        start_flicks: ms(1000).0,
        end_flicks: ms(3000).0,
        focus_x: 0.3,
        focus_y: 0.3,
        scale: 2.0,
        ease_in_ms: 300,
        ease_out_ms: 300,
        easing: ZoomEasing::EaseInOutCubic,
        follow_cursor: false,
        origin: ZoomOrigin::Manual,
        label: None,
        start_scale: None,
        end_scale: None,
        start_focus_x: None,
        start_focus_y: None,
        end_focus_x: None,
        end_focus_y: None,
    });

    let mut doc = Document::empty(project);
    // Cut [5000..7000ms] removes click #2!
    let cut = Cut::new(
        sid,
        TimeRange::new(ms(5000), ms(7000)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();

    let track = MouseTelemetryTrack {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        source_id: sid_str.clone(),
        cursor_hidden_in_video: true,
        capture_width: 1920,
        capture_height: 1080,
        duration_flicks: duration.0,
        events: vec![
            // Click 1 at 2000ms collides with manual zoom -> skipped!
            MouseEvent {
                time_flicks: ms(2000).0,
                kind: MouseEventKind::LeftDown,
                x: 0.25,
                y: 0.25,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
            // Click 2 at 6000ms is inside cut [5000..7000ms] -> skipped!
            MouseEvent {
                time_flicks: ms(6000).0,
                kind: MouseEventKind::LeftDown,
                x: 0.5,
                y: 0.5,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
            // Click 3 & 4 at 10000ms & 10600ms -> surviving cluster -> creates 1 auto zoom!
            MouseEvent {
                time_flicks: ms(10_000).0,
                kind: MouseEventKind::LeftDown,
                x: 0.78,
                y: 0.35,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
            MouseEvent {
                time_flicks: ms(10_600).0,
                kind: MouseEventKind::LeftDown,
                x: 0.80,
                y: 0.37,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
        ],
    };
    let path = cached_telemetry_path(doc.project.id, &doc.project.sources()[0], &caches).unwrap();
    track.write_cached(&path).unwrap();

    let ctx = ToolContext {
        cache_root: Some(&caches),
        ..ToolContext::default()
    };
    let res =
        tools::execute_with_context(&mut doc, 1, "generate_auto_zooms", &json!({}), &ctx).unwrap();
    assert!(res.mutated);
    assert_eq!(res.payload["createdCount"], 1);
    assert_eq!(doc.project.zoom_sections.len(), 2);
    assert!(
        doc.project
            .zoom_sections
            .iter()
            .any(|z| z.id == "manual-keep")
    );
    let auto_z = doc
        .project
        .zoom_sections
        .iter()
        .find(|z| z.origin == ZoomOrigin::Auto)
        .unwrap();
    assert!(auto_z.follow_cursor);
    assert!(auto_z.focus_x > 0.75);

    // Engine add_zoom / update_zoom / delete_zoom / set_cursor_style + single Undo!
    let pkg = dir.path().join("ZoomTools.ugli");
    save(&pkg, &doc).unwrap();
    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();
    let added: Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "add_zoom".into(),
                json!({
                    "sourceId": sid_str,
                    "startMs": 7200,
                    "endMs": 8800,
                    "focusX": 0.4,
                    "focusY": 0.6,
                    "scale": 1.9
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    let new_id = added["id"].as_str().unwrap().to_owned();
    engine
        .execute_tool_json(
            "update_zoom".into(),
            json!({ "id": new_id, "scale": 2.2 }).to_string(),
        )
        .unwrap();
    engine
        .execute_tool_json(
            "set_cursor_style".into(),
            json!({ "enabled": true, "scale": 1.4, "clickRipple": true }).to_string(),
        )
        .unwrap();
    engine.undo_review(false).unwrap(); // Undoes set_cursor_style cleanly!
    let listed: Value = serde_json::from_str(
        &engine
            .execute_tool_json("list_zooms".into(), "{}".into())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(listed["count"], 3);
    assert_eq!(listed["cursorStyle"]["enabled"], false);
}
