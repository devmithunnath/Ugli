use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        overlay::OverlayKind,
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
fn v2_media_overlays_crud_fade_and_validation() {
    let mut project = Project::new("B-Roll Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = ms(15_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-pro01.mp4"),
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
        "add_media_overlay",
        &json!({
            "id": "card-1",
            "assetPath": "/tmp/architecture-diagram.png",
            "kind": "floating_card",
            "startMs": 2000,
            "endMs": 6000,
            "fadeMs": 400
        }),
    )
    .unwrap();
    assert!(added.mutated);
    assert_eq!(doc.project.media_overlays.len(), 1);
    let ovl = &doc.project.media_overlays[0];
    assert_eq!(ovl.kind, OverlayKind::FloatingCard);
    assert!((ovl.opacity_at(ms(2200).0) - 0.5).abs() < 0.02);
    assert!((ovl.opacity_at(ms(4000).0) - 1.0).abs() < 1e-6);
    assert_eq!(ovl.opacity_at(ms(1000).0), 0.0);

    let updated = tools::execute_on_document(
        &mut doc,
        2,
        "update_media_overlay",
        &json!({ "id": "card-1", "x": 0.2, "width": 0.6 }),
    )
    .unwrap();
    assert!(updated.mutated);
    assert!((doc.project.media_overlays[0].x - 0.2).abs() < 1e-9);

    let listed =
        tools::execute_on_document(&mut doc, 3, "list_media_overlays", &json!({})).unwrap();
    assert_eq!(listed.payload["overlays"].as_array().unwrap().len(), 1);

    let del = tools::execute_on_document(
        &mut doc,
        3,
        "delete_media_overlay",
        &json!({ "id": "card-1" }),
    )
    .unwrap();
    assert!(del.mutated);
    assert!(doc.project.media_overlays.is_empty());
}

#[test]
fn v2_and_v3_multi_track_video_layers_order_and_offset() {
    let mut project = Project::new("Multi-Track Video Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = ms(15_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-v1.mp4"),
            file_fingerprint: Fingerprint {
                size_bytes: 4096,
                modified_at: Utc::now(),
                duration,
            },
            duration,
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1080,
            height: 1920,
            display_width: 1080,
            display_height: 1920,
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

    // Add a V3 clip FIRST, then a V2 clip SECOND — V3 must still track_index == 1 and filter cleanly.
    tools::execute_on_document(
        &mut doc,
        1,
        "add_media_overlay",
        &json!({
            "id": "v3-top",
            "assetPath": "/tmp/v3-pip.mp4",
            "kind": "floating_card",
            "track": "V3",
            "startMs": 1000,
            "endMs": 5000,
            "sourceOffsetMs": 1250
        }),
    )
    .unwrap();

    tools::execute_on_document(
        &mut doc,
        2,
        "add_media_overlay",
        &json!({
            "id": "v2-broll",
            "assetPath": "/tmp/v2-broll.mp4",
            "kind": "cutaway",
            "track": "V2",
            "startMs": 500,
            "endMs": 6000
        }),
    )
    .unwrap();

    assert_eq!(doc.project.media_overlays.len(), 2);
    assert_eq!(doc.project.media_overlays[0].track_index, 1);
    assert_eq!(
        doc.project.media_overlays[0].source_offset_flicks,
        ms(1250).0
    );
    assert_eq!(doc.project.media_overlays[1].track_index, 0);

    // Filter by track
    let only_v3 = tools::execute_on_document(
        &mut doc,
        3,
        "list_media_overlays",
        &json!({ "track": "V3" }),
    )
    .unwrap();
    let v3_arr = only_v3.payload["overlays"].as_array().unwrap();
    assert_eq!(v3_arr.len(), 1);
    assert_eq!(v3_arr[0]["id"], "v3-top");

    // Move v2-broll to V3 and update sourceOffsetMs
    tools::execute_on_document(
        &mut doc,
        3,
        "update_media_overlay",
        &json!({
            "id": "v2-broll",
            "track": "V3",
            "sourceOffsetMs": 500
        }),
    )
    .unwrap();
    assert_eq!(doc.project.media_overlays[1].track_index, 1);
    assert_eq!(
        doc.project.media_overlays[1].source_offset_flicks,
        ms(500).0
    );

    // Invalid track rejected
    assert!(
        tools::execute_on_document(
            &mut doc,
            4,
            "add_media_overlay",
            &json!({
                "assetPath": "/tmp/invalid.mp4",
                "track": "V9",
                "startMs": 0,
                "endMs": 1000
            }),
        )
        .is_err()
    );
}
