use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        recording_layout::{
            PictureLayout, PictureRange, PictureSection, PipCorner, RecordingPictureEdits,
        },
        source::{Fingerprint, Source},
        timed_text::{TextAlignment, TextFamily, TimedText, TimedTextStyle},
        zoom::{ZoomEasing, ZoomOrigin, ZoomSection},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools,
};
use uuid::Uuid;

fn ms(v: i64) -> Time {
    Time(v * (FLICKS_PER_SECOND / 1000))
}

#[test]
fn verify_visual_composition_flags_occlusion_margins_contrast_and_auto_repairs() {
    let mut project = Project::with_canvas(
        "Visual Gate".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let sid = SourceId::new();
    let sid_str = sid.as_uuid().to_string();
    let duration = ms(10_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-ver03.mp4"),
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

    // 1. Put camera PIP in BottomRight (landscape x=0.74..0.96, y=0.68..0.94; portrait y=0.62..1.0)
    // and place a zoom focus squarely inside the portrait camera region (x=0.80, y=0.80)!
    let mut edits = RecordingPictureEdits::empty(sid_str.clone());
    edits.sections.push(PictureSection {
        range: PictureRange {
            start: 0,
            end: duration.0,
        },
        layout: PictureLayout::preset_pip_corner(PipCorner::BottomRight),
        transition_ms: 300,
    });
    project.replace_picture_edits(edits);
    project.zoom_sections.push(ZoomSection {
        id: Uuid::now_v7().to_string(),
        source_id: sid_str.clone(),
        start_flicks: ms(1000).0,
        end_flicks: ms(5000).0,
        scale: 1.8,
        focus_x: 0.80,
        focus_y: 0.80,
        easing: ZoomEasing::default(),
        ease_in_ms: 350,
        ease_out_ms: 350,
        follow_cursor: false,
        origin: ZoomOrigin::Auto,
        label: None,
        start_scale: None,
        end_scale: None,
        start_focus_x: None,
        start_focus_y: None,
        end_focus_x: None,
        end_focus_y: None,
    });

    // 2. Add a TimedText outside 9:16 social safe margins (y=0.92 hits bottom TikTok/Reels HUD)
    // AND with mid-gray low contrast and zero backdrop!
    project.timed_texts.push(TimedText {
        id: Uuid::now_v7().to_string(),
        source_id: sid_str.clone(),
        instance_id: None,
        start_flicks: ms(500).0,
        end_flicks: ms(4000).0,
        text: "Watch this button".into(),
        x: 0.02,
        y: 0.92,
        width: 0.92,
        style: TimedTextStyle {
            family: TextFamily::Sans,
            weight: 600,
            size: 48.0,
            foreground_rgb: 0x7a7a7a,
            alignment: TextAlignment::Center,
            background_opacity: 0.0,
            ..TimedTextStyle::default()
        },
        label: None,
        behind_subject: false,
        ..TimedText::default()
    });

    let mut doc = Document::empty(project);

    // Read-only audit detects all 3 issues!
    let audit = tools::execute_on_document(
        &mut doc,
        1,
        "verify_visual_composition",
        &json!({ "autoRepair": false }),
    )
    .unwrap();
    assert!(!audit.mutated);
    assert_eq!(audit.payload["status"], "needs_review");
    let findings = audit.payload["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f["kind"] == "pip_occludes_zoom_focus")
    );
    assert!(findings.iter().any(|f| f["kind"] == "unsafe_text_margin"));
    assert!(findings.iter().any(|f| f["kind"] == "low_contrast_text"));

    // Auto-repair fixes text margin & contrast cleanly!
    let repaired = tools::execute_on_document(
        &mut doc,
        1,
        "verify_visual_composition",
        &json!({ "autoRepair": true }),
    )
    .unwrap();
    assert!(repaired.mutated);
    assert!(repaired.payload["repairedCount"].as_u64().unwrap() >= 2);
    let fixed_text = &doc.project.timed_texts[0];
    assert!(fixed_text.x >= 0.06);
    assert!(fixed_text.x + fixed_text.width <= 0.86 + 1e-9);
    assert!(fixed_text.y <= 0.78);
    assert!(fixed_text.style.background_opacity >= 0.55);
}
