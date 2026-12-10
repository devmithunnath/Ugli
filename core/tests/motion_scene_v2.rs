use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        animation::{MotionFontFamily, MotionRevealMode, Primitive, Scene},
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{self, ToolContext},
};

fn make_source(order: u32, width: u32, height: u32, secs: i64) -> Source {
    let duration = Time(secs * FLICKS_PER_SECOND);
    Source {
        id: SourceId::new(),
        order,
        path: PathBuf::from("/tmp/batch5-motion-fixture.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 1024,
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width,
        height,
        display_width: width,
        display_height: height,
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
    }
}

#[test]
fn batch5_aspect_and_caption_aware_templates_pass_visual_composition_with_zero_findings() {
    let ctx = ToolContext::default();

    // 1. Vertical 9:16 with bottom captions ENABLED -> lower_third & step_badge auto-place in top safe zone [0.10..0.15]
    let mut p9 = Project::new("Vertical 9x16 Captions On".into(), "natural".into());
    p9.canvas = ProjectCanvas::Vertical9x16;
    let s9 = make_source(0, 1080, 1920, 15);
    let s9_id = s9.id.as_uuid().to_string();
    p9.add_source(s9).unwrap();
    let mut doc9 = Document::empty(p9);
    doc9.captions.enabled = true;
    doc9.captions.style.position = "bottom".into();

    let mut rev = 0u64;
    for (tpl, start_ms, end_ms) in [
        ("lower_third", 500, 3500),
        ("step_badge", 4000, 7000),
        ("chapter_card", 8000, 11000),
    ] {
        let out = tools::execute_with_context(
            &mut doc9,
            rev,
            "apply_animation_template",
            &json!({
                "template": tpl,
                "sourceId": s9_id,
                "startMs": start_ms,
                "endMs": end_ms,
                "title": format!("Demo {tpl}"),
                "subtitle": "Built natively in Ugli",
                "placement": "auto"
            }),
            &ctx,
        )
        .unwrap();
        assert!(out.mutated);
        rev += 1;
    }

    // Verify centered 9:16 geometry + top safe zone when bottom captions enabled
    let lt = &doc9.project.animations[0];
    let lt_pill = lt
        .scene
        .layers
        .iter()
        .find(|l| l.kind == Primitive::Pill)
        .expect("lower_third must include v2 glass Pill backdrop");
    assert!((lt_pill.width - 0.78).abs() < 0.05);
    assert_eq!(lt_pill.color, "#141416");
    assert!(lt_pill.corner_radius > 0.0);
    let lt_rest = lt_pill.keys.iter().find(|k| k.opacity > 0.5).unwrap();
    assert!((lt_rest.x - 0.50).abs() < 0.01);
    assert!(
        (0.10..=0.15).contains(&lt_rest.y),
        "9:16 lower_third with bottom captions enabled must auto-place in top safe zone [0.10..0.15], got y={}",
        lt_rest.y
    );

    // Every foreground layer on 9:16 must stay inside [0.08, 0.92]
    for anim in &doc9.project.animations {
        for layer in &anim.scene.layers {
            if layer.width >= 0.99 && layer.height >= 0.99 {
                continue;
            }
            for k in layer.keys.iter().filter(|k| k.opacity >= 0.5) {
                let left = k.x - (layer.width * k.scale) * 0.5;
                let right = k.x + (layer.width * k.scale) * 0.5;
                assert!(
                    left >= 0.079 && right <= 0.921,
                    "9:16 layer `{}` out of safe bounds [0.08, 0.92]: [{left:.3}, {right:.3}]",
                    layer.name
                );
            }
        }
    }

    // verify_visual_composition must pass with 0 findings!
    let qa9 = tools::execute_with_context(
        &mut doc9,
        rev,
        "verify_visual_composition",
        &json!({}),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        qa9.payload["remainingIssues"], 0,
        "Unexpected visual findings on 9:16 captions-on: {}",
        qa9.payload["findings"]
    );

    // 2. Vertical 9:16 with captions DISABLED -> lower_third places in lower safe zone (~0.78) and passes QA
    doc9.captions.enabled = false;
    doc9.project.animations.clear();
    tools::execute_with_context(
        &mut doc9,
        rev,
        "apply_animation_template",
        &json!({
            "template": "lower_third",
            "sourceId": s9_id,
            "startMs": 1000,
            "endMs": 4000,
            "title": "Creator Name"
        }),
        &ctx,
    )
    .unwrap();
    let lt_nocap = doc9.project.animations[0]
        .scene
        .layers
        .iter()
        .find(|l| l.kind == Primitive::Pill)
        .unwrap();
    assert!((lt_nocap.keys[1].y - 0.78).abs() < 0.03);
    let qa9_off = tools::execute_with_context(
        &mut doc9,
        rev + 1,
        "verify_visual_composition",
        &json!({}),
        &ctx,
    )
    .unwrap();
    assert_eq!(qa9_off.payload["remainingIssues"], 0);

    // 3. Landscape 16:9 -> safe bounds [0.05, 0.95] & 0 findings in verify_visual_composition
    let mut p16 = Project::new("Landscape 16x9".into(), "natural".into());
    p16.canvas = ProjectCanvas::Landscape16x9;
    let s16 = make_source(0, 1920, 1080, 12);
    let s16_id = s16.id.as_uuid().to_string();
    p16.add_source(s16).unwrap();
    let mut doc16 = Document::empty(p16);

    let mut r16 = 0u64;
    for (tpl, s, e) in [
        ("lower_third", 0, 3000),
        ("step_badge", 3500, 6500),
        ("chapter_card", 7000, 10000),
    ] {
        tools::execute_with_context(
            &mut doc16,
            r16,
            "apply_animation_template",
            &json!({ "template": tpl, "sourceId": s16_id, "startMs": s, "endMs": e, "title": "16:9 Test" }),
            &ctx,
        )
        .unwrap();
        r16 += 1;
    }
    let qa16 = tools::execute_with_context(
        &mut doc16,
        r16,
        "verify_visual_composition",
        &json!({}),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        qa16.payload["remainingIssues"], 0,
        "Unexpected visual findings on 16:9: {}",
        qa16.payload["findings"]
    );
}

#[test]
fn batch5_motion_scene_v1_compat_v2_primitives_and_self_documenting_schema() {
    // 1. Self-documenting MCP schema for `set_clip_animation`
    let schema = ugli_core::agent_server::mcp_tools()
        .into_iter()
        .find(|t| t["name"] == "set_clip_animation")
        .expect("set_clip_animation tool must exist");
    let defs = &schema["inputSchema"]["$defs"];
    assert!(defs["scene"]["properties"]["layers"].is_object());
    assert!(defs["layer"]["properties"]["corner_radius"].is_object());
    assert!(defs["layer"]["properties"]["reveal"].is_object());
    assert!(defs["layer"]["properties"]["icon_name"].is_object());
    assert!(defs["keyframe"]["properties"]["easing"].is_object());

    // 2. Legacy v1 MotionScene JSON loads 100% identically and omits default v2 fields on round-trip
    let v1_json = json!({
        "title": "Legacy Badge",
        "layers": [{
            "name": "Box",
            "kind": "rectangle",
            "text": "",
            "color": "#FF5500",
            "width": 0.4,
            "height": 0.1,
            "start": 0.0,
            "end": 2.0,
            "points": [],
            "keys": [{"at": 0.0, "x": 0.5, "y": 0.5, "scale": 1.0, "rotation": 0.0, "opacity": 1.0}]
        }]
    });
    let v1_scene: Scene = serde_json::from_value(v1_json.clone()).unwrap();
    assert!(v1_scene.validate(2.0, false).is_ok());
    assert_eq!(v1_scene.layers[0].corner_radius, 0.0);
    assert_eq!(v1_scene.layers[0].font_weight, 700);
    assert_eq!(v1_scene.layers[0].font_family, MotionFontFamily::Sans);
    assert_eq!(v1_scene.layers[0].reveal, MotionRevealMode::None);
    let roundtrip = serde_json::to_value(&v1_scene).unwrap();
    assert_eq!(roundtrip, v1_json);

    // 3. Full v2 MotionScene via `set_clip_animation` accepting BOTH `{ scope, scene }` AND bare `{ scope, title, layers }`
    let mut p = Project::new("Motion v2 Test".into(), "natural".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let src = make_source(0, 1080, 1920, 10);
    let sid_str = src.id.as_uuid().to_string();
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);
    let ctx = ToolContext::default();

    let scope1 = json!({ "source": sid_str, "start": 0, "end": 3 * FLICKS_PER_SECOND });
    let v2_layers = json!([
        {
            "name": "Glass Pill",
            "kind": "pill",
            "color": "#141416",
            "gradient_end_color": "#1F1D26",
            "border_color": "#FF5500",
            "border_width": 2.0,
            "corner_radius": 24.0,
            "shadow_opacity": 0.4,
            "shadow_blur": 16.0,
            "backdrop_blur": 12.0,
            "width": 0.78,
            "height": 0.11,
            "start": 0.0,
            "end": 3.0,
            "keys": [{"at": 0.0, "x": 0.5, "y": 0.14, "scale": 1.0, "rotation": 0.0, "opacity": 0.94}]
        },
        {
            "name": "CTA Headline",
            "kind": "text",
            "text": "Try Ugli Native",
            "color": "#FBE8C2",
            "font_family": "Sans",
            "font_weight": 800,
            "letter_spacing": 1.2,
            "alignment": "Center",
            "uppercase": true,
            "stroke_color": "#141416",
            "stroke_width": 1.5,
            "shadow_opacity": 0.3,
            "reveal": "wipe_right",
            "width": 0.60,
            "height": 0.05,
            "start": 0.0,
            "end": 3.0,
            "keys": [{"at": 0.0, "x": 0.46, "y": 0.14, "scale": 1.0, "rotation": 0.0, "opacity": 1.0}]
        },
        {
            "name": "Arrow Icon",
            "kind": "icon",
            "icon_name": "arrow_right",
            "color": "#FF5500",
            "reveal": "fade",
            "width": 0.06,
            "height": 0.04,
            "start": 0.0,
            "end": 3.0,
            "keys": [{"at": 0.0, "x": 0.81, "y": 0.14, "scale": 1.0, "rotation": 0.0, "opacity": 1.0}]
        }
    ]);

    // Form A: `{ scope, scene }`
    let res_a = tools::execute_with_context(
        &mut doc,
        0,
        "set_clip_animation",
        &json!({
            "scope": scope1,
            "scene": { "title": "v2 Hero CTA", "layers": v2_layers }
        }),
        &ctx,
    )
    .expect("set_clip_animation with { scope, scene } must succeed");
    assert!(res_a.mutated);
    assert_eq!(doc.project.animations.len(), 1);
    assert_eq!(
        doc.project.animations[0].scene.layers[2].kind,
        Primitive::Icon
    );

    // Form B: bare `{ scope, title, layers }`
    let scope2 =
        json!({ "source": sid_str, "start": 4 * FLICKS_PER_SECOND, "end": 7 * FLICKS_PER_SECOND });
    let res_b = tools::execute_with_context(
        &mut doc,
        1,
        "set_clip_animation",
        &json!({
            "scope": scope2,
            "title": "Bare v2 Scene",
            "layers": [{
                "name": "Sparkle",
                "kind": "icon",
                "icon_name": "sparkle",
                "color": "#FF5500",
                "width": 0.08,
                "height": 0.05,
                "start": 0.0,
                "end": 3.0,
                "keys": [{"at": 0.0, "x": 0.5, "y": 0.2, "scale": 1.0, "rotation": 0.0, "opacity": 1.0}]
            }]
        }),
        &ctx,
    )
    .expect("set_clip_animation with bare { scope, title, layers } must succeed");
    assert!(res_b.mutated);
    assert_eq!(doc.project.animations.len(), 2);
}
