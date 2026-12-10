use chrono::Utc;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        project::Project,
        source::{Fingerprint, Source},
        zoom::{
            CursorStyle, ZoomEasing, ZoomOrigin, ZoomSection, evaluate_cursor_at, evaluate_zoom_at,
        },
    },
    recording::telemetry::{MouseEvent, MouseEventKind},
    time::{FLICKS_PER_SECOND, FrameRate, Time},
};

fn ms(ms: i64) -> i64 {
    ms * (FLICKS_PER_SECOND / 1000)
}

#[test]
fn zoom_evaluator_clamps_corner_focus_and_eases_smoothly() {
    let sec = ZoomSection {
        id: "z1".into(),
        source_id: "src-1".into(),
        start_flicks: ms(1000),
        end_flicks: ms(5000),
        focus_x: 0.95, // near right edge!
        focus_y: 0.05, // near top edge!
        scale: 2.0,
        ease_in_ms: 400,
        ease_out_ms: 400,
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
    };

    // Before zoom: identity.
    let before = evaluate_zoom_at(std::slice::from_ref(&sec), "src-1", ms(500));
    assert!((before.scale - 1.0).abs() < 1e-6);

    // Mid ease-in (1200ms = 50% of 400ms ease): scale ~ 1.5.
    let mid_in = evaluate_zoom_at(std::slice::from_ref(&sec), "src-1", ms(1200));
    assert!((mid_in.scale - 1.5).abs() < 0.05);

    // Hold (3000ms): full 2.0x zoom, crop clamped cleanly inside [0, 1]!
    let hold = evaluate_zoom_at(&[sec], "src-1", ms(3000));
    assert!((hold.scale - 2.0).abs() < 1e-6);
    assert!(hold.crop_x >= 0.0 && hold.crop_x + hold.crop_width <= 1.0 + 1e-6);
    assert!(hold.crop_y >= 0.0 && hold.crop_y + hold.crop_height <= 1.0 + 1e-6);
    assert!((hold.crop_x - 0.5).abs() < 1e-6);
    assert!(hold.crop_y.abs() < 1e-6);
}

#[test]
fn smooth_cursor_evaluates_smoothing_click_ripple_and_idle_hide() {
    let events = vec![
        MouseEvent {
            time_flicks: ms(1000),
            kind: MouseEventKind::Move,
            x: 0.2,
            y: 0.2,
            cursor_style: None,
            app_name: None,
            window_title: None,
        },
        MouseEvent {
            time_flicks: ms(1050),
            kind: MouseEventKind::LeftDown,
            x: 0.4,
            y: 0.4,
            cursor_style: None,
            app_name: None,
            window_title: None,
        },
    ];
    let style = CursorStyle {
        enabled: true,
        scale: 1.5,
        smooth_motion: true,
        smoothing_ms: 100,
        click_ripple: true,
        hide_when_idle_ms: Some(2000),
    };

    // 30ms after click -> inside 100ms smoothing window (blends 0.2 and 0.4) with active click ripple.
    let pose = evaluate_cursor_at(&events, ms(1080), &style).unwrap();
    assert!(pose.x > 0.25 && pose.x < 0.401);
    assert!(
        pose.click_ripple_progress.unwrap() > 0.05 && pose.click_ripple_progress.unwrap() < 0.2
    );

    // 3000ms later (> 2000ms idle threshold) -> cursor hides cleanly.
    assert!(evaluate_cursor_at(&events, ms(4000), &style).is_none());
}

#[test]
fn project_validates_and_roundtrips_zoom_sections_and_cursor_style() {
    let mut project = Project::new("Zoom Model Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = Time(ms(10_000));
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-zoom-model.mp4"),
            file_fingerprint: Fingerprint {
                size_bytes: 1024,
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
    project.zoom_sections.push(ZoomSection {
        id: "z-intro".into(),
        source_id: sid.as_uuid().to_string(),
        start_flicks: ms(1000),
        end_flicks: ms(4000),
        focus_x: 0.6,
        focus_y: 0.4,
        scale: 1.8,
        ease_in_ms: 350,
        ease_out_ms: 350,
        easing: ZoomEasing::SmoothSpring,
        follow_cursor: true,
        origin: ZoomOrigin::Auto,
        label: None,
        start_scale: None,
        end_scale: None,
        start_focus_x: None,
        start_focus_y: None,
        end_focus_x: None,
        end_focus_y: None,
    });
    project.cursor_style.enabled = true;
    project.validate().unwrap();

    let json = serde_json::to_string(&project).unwrap();
    let decoded: Project = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.zoom_sections, project.zoom_sections);
    assert_eq!(decoded.cursor_style, project.cursor_style);
}
