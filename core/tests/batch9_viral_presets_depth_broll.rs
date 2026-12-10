//! Phase 2 Batch 9 Verification:
//! - All 5 new viral motion presets render cleanly on 9:16 and 16:9 with 0 visual composition issues
//! - `behindSubject: true` depth layering + `portraitBackgroundBlur` / `dimBehindOverlay`
//! - `import_media` + `add_broll_cutaway(mode: "floating_card", frameStyle: "macos_window", kenBurns: ...)`
//!   preserving V1 voiceover and generating valid FFmpeg `overlay_graph`
use serde_json::json;
use std::{fs, path::PathBuf};
use ugli_core::{
    api::dto::KeptRecord,
    export::movie::{MoviePixels, MovieRenderPlan},
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context},
};

fn build_doc(canvas: ProjectCanvas) -> (Document, SourceId) {
    let mut p = Project::new("Batch9 Viral".into(), "default".into());
    p.canvas = canvas;
    let sid = SourceId::new();
    let duration = Time(24 * FLICKS_PER_SECOND);
    let (w, h) = if canvas == ProjectCanvas::Vertical9x16 {
        (1080, 1920)
    } else {
        (1920, 1080)
    };
    let src = Source {
        id: sid,
        order: 0,
        path: PathBuf::from("/tmp/batch9-source.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 4096,
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: w,
        height: h,
        display_width: w,
        display_height: h,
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
    (Document::empty(p), sid)
}

#[test]
fn batch9_five_viral_presets_pass_visual_qa_on_both_9x16_and_16x9() {
    let tmp = std::env::temp_dir().join(format!("ugli-batch9-presets-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let ctx = ToolContext {
        cache_root: Some(tmp.as_path()),
        ..ToolContext::default()
    };

    for canvas in [ProjectCanvas::Vertical9x16, ProjectCanvas::Landscape16x9] {
        let (mut doc, sid) = build_doc(canvas);
        let sid_str = sid.as_uuid().to_string();
        let mut rev = 0u64;

        // Verify catalog exposes all 8 templates (3 base + 5 new viral presets).
        let list =
            execute_with_context(&mut doc, rev, "list_animation_templates", &json!({}), &ctx)
                .expect("list_animation_templates");
        assert_eq!(list.payload["templates"].as_array().unwrap().len(), 8);

        let presets = [
            json!({
                "template": "hook_title_card", "sourceId": sid_str, "startMs": 0, "endMs": 3000,
                "title": "Edit Reels 10x Faster", "eyebrow": "AI NATIVE"
            }),
            json!({
                "template": "big_stat_counter", "sourceId": sid_str, "startMs": 3500, "endMs": 7000,
                "title": "Faster Turnaround", "from": 0, "to": 10, "suffix": "× FASTER", "caption": "FROM RAW TO POST"
            }),
            json!({
                "template": "vs_comparison_card", "sourceId": sid_str, "startMs": 7500, "endMs": 11000,
                "title": "One-Shot MCP Polish", "leftLabel": "OLD WAY", "leftText": "2 hrs scrubbing", "rightLabel": "UGLI", "rightText": "1 atomic prompt"
            }),
            json!({
                "template": "prompt_command_bar", "sourceId": sid_str, "startMs": 11500, "endMs": 15000,
                "title": "Polish this launch reel for Instagram"
            }),
            json!({
                "template": "social_cta_endcard", "sourceId": sid_str, "startMs": 15500, "endMs": 19000,
                "title": "Try Ugli Free", "handle": "@ugli.app"
            }),
        ];

        for preset_args in presets {
            let out = execute_with_context(
                &mut doc,
                rev,
                "apply_animation_template",
                &preset_args,
                &ctx,
            )
            .unwrap_or_else(|e| panic!("preset failed on {canvas:?}: {e:?}"));
            assert!(out.mutated);
            rev += 1;
        }
        assert_eq!(doc.project.animations.len(), 5);

        let qa = execute_with_context(
            &mut doc,
            rev,
            "verify_visual_composition",
            &json!({ "autoRepair": false }),
            &ctx,
        )
        .expect("verify_visual_composition");
        assert_eq!(
            qa.payload["remainingIssues"], 0,
            "expected 0 QA issues for {canvas:?}, got: {}",
            qa.payload["findings"]
        );
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn batch9_behind_subject_portrait_blur_and_broll_macos_window_cutaway() {
    let tmp = std::env::temp_dir().join(format!("ugli-batch9-broll-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let broll_file = tmp.join("product-demo.png");
    image::RgbaImage::new(32, 32).save(&broll_file).unwrap();

    let ctx = ToolContext {
        cache_root: Some(tmp.as_path()),
        ..ToolContext::default()
    };
    let (mut doc, sid) = build_doc(ProjectCanvas::Vertical9x16);
    let sid_str = sid.as_uuid().to_string();
    let mut rev = 0u64;

    // Seed cached faceBox right at center (0.32..0.68, 0.24..0.52).
    let framing_dir = tmp
        .join("ugli/projects")
        .join(doc.project.id.as_uuid().to_string());
    fs::create_dir_all(&framing_dir).unwrap();
    fs::write(
        framing_dir.join(format!("subject_framing_{}_4096.json", sid.as_uuid())),
        serde_json::to_vec_pretty(&json!({
            "sampledFrames": 4,
            "faceDetected": true,
            "faceBox": { "x": 0.32, "y": 0.24, "width": 0.36, "height": 0.28 },
            "eyeLineY": 0.34,
            "recommendedFocusX": 0.50,
            "recommendedFocusY": 0.34,
            "freeZones": [{ "region": "top", "xMin": 0.08, "xMax": 0.92, "yMin": 0.06, "yMax": 0.20 }]
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. Place a center `behindSubject: true` headline right across faceBox + enable portraitBackgroundBlur.
    let anim_out = execute_with_context(
        &mut doc,
        rev,
        "apply_animation_template",
        &json!({
            "template": "hook_title_card",
            "sourceId": sid_str,
            "startMs": 500,
            "endMs": 4000,
            "title": "BEHIND SPEAKER",
            "placement": "center",
            "behindSubject": true
        }),
        &ctx,
    )
    .expect("behindSubject animation");
    assert_eq!(anim_out.payload["behindSubject"], true);
    rev += 1;

    execute_with_context(
        &mut doc,
        rev,
        "set_clip_filters",
        &json!({
            "sourceId": sid_str,
            "portraitBackgroundBlur": 0.45,
            "dimBehindOverlay": 0.25
        }),
        &ctx,
    )
    .expect("portraitBackgroundBlur filter");
    rev += 1;
    assert!((doc.project.color_grades[0].portrait_background_blur - 0.45).abs() < 1e-6);
    assert!((doc.project.color_grades[0].dim_behind_overlay - 0.25).abs() < 1e-6);

    // Confirm `behindSubject: true` never raises a false `face_occlusion` QA error!
    let qa = execute_with_context(
        &mut doc,
        rev,
        "verify_visual_composition",
        &json!({ "platform": "reels", "autoRepair": false }),
        &ctx,
    )
    .expect("verify_visual_composition");
    assert!(
        !qa.payload["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["kind"] == "face_occlusion"),
        "behindSubject graphic should not raise face_occlusion: {}",
        qa.payload["findings"]
    );

    // 2. `import_media` + `add_broll_cutaway(mode: "floating_card", frameStyle: "macos_window", kenBurns: ...)`
    let imp = execute_with_context(
        &mut doc,
        rev,
        "import_media",
        &json!({
            "path": broll_file.to_string_lossy(),
            "role": "broll",
            "label": "Product Screenshot"
        }),
        &ctx,
    )
    .expect("import_media");
    let media_id = imp.payload["mediaId"].as_str().unwrap().to_string();
    rev += 1;

    let broll = execute_with_context(
        &mut doc,
        rev,
        "add_broll_cutaway",
        &json!({
            "mediaId": media_id,
            "sourceId": sid_str,
            "startMs": 5000,
            "endMs": 10000,
            "mode": "floating_card",
            "frameStyle": "macos_window",
            "kenBurns": { "startScale": 1.0, "endScale": 1.12, "panX": 0.12, "panY": 0.0 },
            "audioBehavior": "mute_broll"
        }),
        &ctx,
    )
    .expect("add_broll_cutaway");
    assert!(broll.mutated);
    assert_eq!(doc.project.media_overlays.len(), 1);
    assert!(doc.project.media_overlays[0].mute_overlay_audio);

    // Verify FFmpeg `overlay_graph` emits both Ken Burns animated crop and macOS window titlebar chrome!
    let plan = MovieRenderPlan::for_test_overlays(doc.project.media_overlays.clone());
    let graph = plan
        .overlay_graph(
            KeptRecord {
                source_id: sid_str,
                start_flicks: 0,
                end_flicks: 12 * FLICKS_PER_SECOND,
                instance_id: None,
            },
            0,
            MoviePixels {
                width: 1080,
                height: 1920,
            },
            "30/1",
            1,
            "v0",
        )
        .expect("overlay_graph");
    assert!(
        graph.contains("crop=w="),
        "expected Ken Burns crop in graph: {graph}"
    );
    assert!(
        graph.contains("0xFF5F56"),
        "expected macOS traffic-light chrome in graph: {graph}"
    );

    let _ = fs::remove_dir_all(&tmp);
}
