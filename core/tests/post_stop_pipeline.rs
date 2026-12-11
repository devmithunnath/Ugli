use chrono::Utc;
use serde_json::json;
use std::{fs, path::PathBuf};
use ugli_core::{
    model::{
        SourceId,
        project::Project,
        source::{Fingerprint, Source},
    },
    project::Document,
    recording::telemetry::{
        MouseEvent, MouseEventKind, MouseTelemetryTrack, TELEMETRY_SCHEMA_VERSION,
        cached_telemetry_path,
    },
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-agt09-{}", Uuid::now_v7()));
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

fn ms(v: i64) -> Time {
    Time(v * (FLICKS_PER_SECOND / 1000))
}

#[test]
fn auto_polish_demo_post_stop_recipe_chains_zooms_layouts_and_verification_atomically() {
    let dir = TempDir::new();
    let caches = dir.path().join("caches");
    fs::create_dir_all(&caches).unwrap();

    let mut project = Project::new("Post Stop Demo".into(), "default".into());
    let sid = SourceId::new();
    let sid_str = sid.as_uuid().to_string();
    let duration = ms(14_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: std::env::temp_dir().join("ugli-poststop.mp4"),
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

    // Seed click telemetry for AutoPolishDemo
    let track = MouseTelemetryTrack {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        source_id: sid_str.clone(),
        cursor_hidden_in_video: true,
        capture_width: 1920,
        capture_height: 1080,
        duration_flicks: duration.0,
        events: vec![
            MouseEvent {
                time_flicks: ms(3500).0,
                x: 0.78,
                y: 0.75,
                kind: MouseEventKind::LeftDown,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
            MouseEvent {
                time_flicks: ms(4300).0,
                x: 0.76,
                y: 0.72,
                kind: MouseEventKind::LeftDown,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
        ],
    };
    let path = cached_telemetry_path(doc.project.id, &doc.project.sources()[0], &caches).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_string(&track).unwrap()).unwrap();

    let ctx = ToolContext {
        cache_root: Some(&caches),
        ..ToolContext::default()
    };

    // 1. None recipe does nothing
    let none = tools::execute_with_context(
        &mut doc,
        1,
        "run_post_stop_recipe",
        &json!({ "recipe": "none" }),
        &ctx,
    )
    .unwrap();
    assert!(!none.mutated);

    // 2. AutoPolishDemo chains cleanup + auto zooms + auto layouts + seam & visual verification
    let polished = tools::execute_with_context(
        &mut doc,
        1,
        "run_post_stop_recipe",
        &json!({ "recipe": "auto_polish_demo", "sourceId": sid_str }),
        &ctx,
    )
    .unwrap();
    assert!(polished.mutated);
    let stages = polished.payload["report"]["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 6);
    assert!(!doc.project.zoom_sections.is_empty());
    assert!(!doc.project.picture_edits(sid).sections.is_empty());
}
