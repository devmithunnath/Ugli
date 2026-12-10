use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        color::{ColorGradeScope, CubeLut},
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
fn cube_lut_parser_and_camera_scoped_color_grade_tool_work_cleanly() {
    // 1. Parse valid 2x2x2 identity .cube LUT
    let cube_text = r#"
# Warm test LUT
TITLE "Warm Studio"
LUT_3D_SIZE 2
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
"#;
    let lut = CubeLut::parse(cube_text).unwrap();
    assert_eq!(lut.title.as_deref(), Some("Warm Studio"));
    assert_eq!(lut.size, 2);
    assert_eq!(lut.rgba_data.len(), 2 * 2 * 2 * 4);

    // Malformed LUT with wrong entry count fails explicitly
    assert!(CubeLut::parse("LUT_3D_SIZE 2\n0.0 0.0 0.0\n").is_err());

    // 2. Apply camera-scoped color grade via canonical tool
    let mut project = Project::new("Color Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = ms(10_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-pro05.mp4"),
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

    let res = tools::execute_on_document(
        &mut doc,
        1,
        "set_clip_filters",
        &json!({
            "exposure": 0.35,
            "contrast": 1.12,
            "saturation": 1.08,
            "temperatureK": 6900.0,
            "lutPath": "/tmp/studio-warm.cube",
            "lutIntensity": 0.75
        }),
    )
    .unwrap();
    assert!(res.mutated);
    assert_eq!(doc.project.color_grades.len(), 1);
    assert_eq!(
        doc.project.color_grades[0].scope,
        ColorGradeScope::CameraOnly
    );
    assert_eq!(
        doc.project.color_grades[0].lut_path.as_deref(),
        Some("/tmp/studio-warm.cube")
    );
}
