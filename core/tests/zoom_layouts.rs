use chrono::Utc;
use serde_json::json;
use std::{fs, path::PathBuf};
use ugli_core::{
    model::{
        SourceId,
        project::Project,
        recording_layout::{LayoutTransition, PictureLayout, PipCorner, interpolate_picture_scene},
        source::{Fingerprint, Source},
    },
    project::Document,
    recording::telemetry::{
        MouseEvent, MouseEventKind, MouseTelemetryTrack, TELEMETRY_SCHEMA_VERSION,
        cached_telemetry_path,
    },
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{self, ToolContext, layouts::non_occluding_pip_corner},
};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-zoom04-{}", Uuid::now_v7()));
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

fn make_doc(duration_ms: i64) -> (Document, SourceId) {
    let mut project = Project::new("Auto Layout Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = ms(duration_ms);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: std::env::temp_dir().join("ugli-autolayout.mp4"),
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
    (Document::empty(project), sid)
}

#[test]
fn interpolate_picture_scene_smoothly_eases_between_full_camera_and_pip() {
    let full_cam = PictureLayout::preset_full_camera().landscape;
    let pip = PictureLayout::preset_pip_corner(PipCorner::BottomRight).landscape;

    let start = interpolate_picture_scene(&full_cam, &pip, 0.0);
    assert_eq!(start.camera.x, full_cam.camera.x);
    assert_eq!(start.camera.width, full_cam.camera.width);

    let mid = interpolate_picture_scene(&full_cam, &pip, 0.5);
    assert!(mid.camera.x > full_cam.camera.x && mid.camera.x < pip.camera.x);
    assert!(mid.camera.width < full_cam.camera.width && mid.camera.width > pip.camera.width);

    let end = interpolate_picture_scene(&full_cam, &pip, 1.0);
    assert!((end.camera.x - pip.camera.x).abs() < 1e-9);
    assert!((end.camera.width - pip.camera.width).abs() < 1e-9);
}

#[test]
fn layout_presets_crud_and_auto_layouts_avoid_click_occlusion() {
    let dir = TempDir::new();
    let caches = dir.path().join("caches");
    fs::create_dir_all(&caches).unwrap();

    let (mut doc, sid) = make_doc(14_000);
    let sid_str = sid.as_uuid().to_string();

    // Write telemetry: talking-head intro (0..3.5s), click near bottom-right (3.5s..5s),
    // click near top-left (7s..8.5s), talking-head outro (10s..14s).
    let track = MouseTelemetryTrack {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        source_id: sid_str.clone(),
        cursor_hidden_in_video: true,
        capture_width: 1920,
        capture_height: 1080,
        duration_flicks: ms(14_000).0,
        events: vec![
            MouseEvent {
                time_flicks: ms(3500).0,
                x: 0.82,
                y: 0.78,
                kind: MouseEventKind::LeftDown,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
            MouseEvent {
                time_flicks: ms(4200).0,
                x: 0.80,
                y: 0.75,
                kind: MouseEventKind::LeftDown,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
            MouseEvent {
                time_flicks: ms(7200).0,
                x: 0.18,
                y: 0.22,
                kind: MouseEventKind::LeftDown,
                cursor_style: None,
                app_name: None,
                window_title: None,
            },
        ],
    };
    let telemetry_path =
        cached_telemetry_path(doc.project.id, &doc.project.sources()[0], &caches).unwrap();
    fs::create_dir_all(telemetry_path.parent().unwrap()).unwrap();
    fs::write(&telemetry_path, serde_json::to_string(&track).unwrap()).unwrap();

    let ctx = ToolContext {
        cache_root: Some(&caches),
        ..ToolContext::default()
    };

    // 1. Save, list, and delete custom layout preset
    let saved = tools::execute_with_context(
        &mut doc,
        1,
        "save_layout_preset",
        &json!({ "id": "my-demo", "name": "My Demo PIP", "preset": "pip_top_left" }),
        &ctx,
    )
    .unwrap();
    assert!(saved.mutated);
    assert_eq!(doc.project.layout_presets.len(), 1);

    let listed =
        tools::execute_with_context(&mut doc, 2, "list_layout_presets", &json!({}), &ctx).unwrap();
    assert_eq!(listed.payload["savedPresets"].as_array().unwrap().len(), 1);

    // 2. Generate automatic layouts
    let auto = tools::execute_with_context(
        &mut doc,
        2,
        "generate_auto_layouts",
        &json!({ "sourceId": sid_str, "transitionMs": 400, "introCameraMs": 2000 }),
        &ctx,
    )
    .unwrap();
    assert!(auto.mutated);
    let edits = doc.project.picture_edits(sid);
    // Should have: full camera intro -> TopLeft PIP (away from bottom-right clicks) ->
    // BottomRight PIP (away from top-left click) -> full camera outro
    assert_eq!(edits.sections.len(), 4);
    assert_eq!(
        edits.sections[0].layout,
        PictureLayout::preset_full_camera()
    );
    assert_eq!(
        edits.sections[0].transition(),
        LayoutTransition::SmoothEase { duration_ms: 400 }
    );
    assert_eq!(
        edits.sections[1].layout,
        PictureLayout::preset_pip_corner(non_occluding_pip_corner(0.81, 0.765))
    );
    assert_eq!(
        edits.sections[2].layout,
        PictureLayout::preset_pip_corner(non_occluding_pip_corner(0.18, 0.22))
    );
    assert_eq!(
        edits.sections[3].layout,
        PictureLayout::preset_full_camera()
    );

    // 3. Update transition on section 1 to hard cut
    let trans = tools::execute_with_context(
        &mut doc,
        3,
        "set_layout_transition",
        &json!({ "sourceId": sid_str, "transition": "cut", "sectionIndex": 1 }),
        &ctx,
    )
    .unwrap();
    assert!(trans.mutated);
    assert_eq!(
        doc.project.picture_edits(sid).sections[1].transition(),
        LayoutTransition::Cut
    );

    // 4. Delete saved preset
    let del = tools::execute_with_context(
        &mut doc,
        4,
        "delete_layout_preset",
        &json!({ "id": "my-demo" }),
        &ctx,
    )
    .unwrap();
    assert!(del.mutated);
    assert!(doc.project.layout_presets.is_empty());
}

#[test]
fn inspector_looks_resolve_without_mutation_and_apply_through_the_editor_tool() {
    let (mut doc, sid) = make_doc(12000);
    for name in [
        "stacked_demo",
        "presenter",
        "presenter_example",
        "screen_inset",
        "screen_only",
    ] {
        let args = json!({"look":name,"screenAspect":2.0,"cameraAspect":0.75,
                          "swapped":true,"framed":true,"screenShare":75});
        let resolved =
            tools::execute_on_document(&mut doc, 0, "resolve_recording_look", &args).unwrap();
        assert!(!resolved.mutated);
        let layout: PictureLayout =
            serde_json::from_value(resolved.payload["layout"].clone()).unwrap();
        assert!(layout.valid());
        if name == "stacked_demo" {
            assert_eq!(layout.portrait.camera.height, 0.25);
            assert_eq!(layout.landscape.camera.width, 0.25);
            assert_eq!(layout.portrait.camera.y, 0.0);
        }
        if name == "presenter_example" {
            assert_eq!(
                layout.portrait.front,
                ugli_core::model::recording_layout::PictureSource::Screen
            );
        }
        let applied = tools::execute_on_document(
            &mut doc,
            0,
            "set_recording_layout",
            &json!({"sourceId": sid.as_uuid().to_string(), "layout":layout}),
        )
        .unwrap();
        assert!(applied.mutated);
        assert_eq!(
            doc.project.recording_layouts[0].default_layout.as_ref(),
            Some(&layout)
        );
    }
    let old = doc.project.recording_layouts.clone();
    for arg in [
        json!({"screenShare":76}),
        json!({"cameraAspect":0}),
        json!({"look":"unknown"}),
    ] {
        let mut args = json!({"look":"stacked_demo","screenAspect":1.7,"cameraAspect":1.3});
        args.as_object_mut()
            .unwrap()
            .extend(arg.as_object().unwrap().clone());
        assert!(tools::execute_on_document(&mut doc, 0, "resolve_recording_look", &args).is_err());
        assert_eq!(doc.project.recording_layouts, old);
    }
}
