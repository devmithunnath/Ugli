use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        overlay::MaskEffect,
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
fn timed_blur_pixelate_and_spotlight_masks_crud_and_active_bounds() {
    let mut project = Project::new("Masks Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = ms(12_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-pro02.mp4"),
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

    let added = tools::execute_on_document(
        &mut doc,
        1,
        "add_mask",
        &json!({
            "id": "api-key-blur",
            "effect": "blur",
            "startMs": 1500,
            "endMs": 5500,
            "x": 0.25,
            "y": 0.30,
            "width": 0.35,
            "height": 0.08,
            "strength": 28.0
        }),
    )
    .unwrap();
    assert!(added.mutated);
    assert_eq!(doc.project.redaction_masks.len(), 1);
    assert!(doc.project.redaction_masks[0].is_active_at(ms(3000).0));
    assert!(!doc.project.redaction_masks[0].is_active_at(ms(6000).0));

    tools::execute_on_document(
        &mut doc,
        2,
        "update_mask",
        &json!({ "id": "api-key-blur", "effect": "spotlight", "dimOpacity": 0.72 }),
    )
    .unwrap();
    assert_eq!(doc.project.redaction_masks[0].effect, MaskEffect::Spotlight);

    let listed = tools::execute_on_document(&mut doc, 3, "list_masks", &json!({})).unwrap();
    assert_eq!(listed.payload["masks"].as_array().unwrap().len(), 1);

    tools::execute_on_document(&mut doc, 3, "delete_mask", &json!({ "id": "api-key-blur" }))
        .unwrap();
    assert!(doc.project.redaction_masks.is_empty());
}
