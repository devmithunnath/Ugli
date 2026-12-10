use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        animation::{AnimationTemplateId, EasingCurve, Keyframe, build_animation_template},
        project::Project,
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools,
};

fn ms(v: i64) -> Time {
    Time(v * (FLICKS_PER_SECOND / 1000))
}

#[test]
fn cubic_bezier_and_spring_easing_and_motion_templates_validate_and_apply() {
    // 1. CubicBezier & Spring easing evaluation
    let bez = EasingCurve::CubicBezier {
        x1: 0.22,
        y1: 1.0,
        x2: 0.36,
        y2: 1.0,
    };
    assert!(bez.validate().is_ok());
    assert!(bez.evaluate(0.5) > 0.75); // fast ease-out

    let spring = EasingCurve::Spring {
        stiffness: 240.0,
        damping: 14.0,
    };
    assert!(spring.validate().is_ok());
    // Underdamped spring overshoots slightly past 1.0 before settling
    let peak = (1..20)
        .map(|i| spring.evaluate(i as f64 / 20.0))
        .fold(0.0_f64, f64::max);
    assert!(peak > 1.0);

    let k0 = Keyframe {
        at: 0.0,
        x: 0.0,
        y: 0.5,
        scale: 0.5,
        rotation: 0.0,
        opacity: 0.0,
        easing: bez,
    };
    let k1 = Keyframe {
        at: 1.0,
        x: 1.0,
        y: 0.5,
        scale: 1.0,
        rotation: 0.0,
        opacity: 1.0,
        easing: EasingCurve::Linear,
    };
    let mid = k0.interpolate(&k1, 0.5);
    assert!(mid.x > 0.75);

    // 2. All built-in templates validate cleanly
    for tpl in AnimationTemplateId::ALL {
        let scene = build_animation_template(tpl, "Step 1: Connect", Some("Takes 10s"), 3.0, None);
        assert!(scene.validate(3.0, false).is_ok());
    }

    // 3. Apply template via canonical tool onto a project
    let mut project = Project::new("Motion Templates".into(), "default".into());
    let sid = SourceId::new();
    let duration = ms(12_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-pro07.mp4"),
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

    let listed =
        tools::execute_on_document(&mut doc, 1, "list_animation_templates", &json!({})).unwrap();
    assert_eq!(listed.payload["templates"].as_array().unwrap().len(), 8);

    let applied = tools::execute_on_document(
        &mut doc,
        1,
        "apply_animation_template",
        &json!({
            "template": "lower_third",
            "startMs": 1000,
            "endMs": 4500,
            "title": "Mithun Nath",
            "subtitle": "Creator of Ugli"
        }),
    )
    .unwrap();
    assert!(applied.mutated);
    assert_eq!(doc.project.animations.len(), 1);
    assert_eq!(doc.project.animations[0].scene.layers.len(), 4);
}
