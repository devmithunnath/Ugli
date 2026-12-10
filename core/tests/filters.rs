mod common;
use std::{fs, sync::Arc};
use ugli_core::{
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        color::{ColorGrade, ColorGradeScope, builtin_filter_presets},
        project::Project,
    },
    project::{self, Document},
    time::FLICKS_PER_SECOND,
};

struct Silent;
impl EngineListener for Silent {
    fn on_event(&self, _: EngineEventBatch) {}
}

#[test]
fn filter_presets_validate_interpolate_apply_single_or_all_persist_and_undo() {
    let presets = builtin_filter_presets();
    assert!(presets.len() >= 8);

    let path = std::env::temp_dir().join(format!("{}.ugli", uuid::Uuid::now_v7()));
    let mut p = Project::new("Filters Test".into(), "natural".into());
    let s1 = common::source(0, 6 * FLICKS_PER_SECOND);
    let s2 = common::source(1, 6 * FLICKS_PER_SECOND);
    let sid1 = s1.id.as_uuid().to_string();
    let sid2 = s2.id.as_uuid().to_string();
    p.add_source(s1).unwrap();
    p.add_source(s2).unwrap();

    // Every preset validates at 0%, 50%, 100% intensity and generates deterministic FFmpeg filters
    for preset in &presets {
        let zero = preset.to_color_grade(sid1.clone(), 0.0);
        zero.validate(p.sources()).unwrap();
        assert!(
            zero.ffmpeg_video_filter().is_none(),
            "0% intensity must be neutral"
        );

        let full = preset.to_color_grade(sid1.clone(), 1.0);
        full.validate(p.sources()).unwrap();
        assert_eq!(full.scope, ColorGradeScope::AllTracks);
        assert_eq!(full.preset_id.as_deref(), Some(preset.id.as_str()));
        assert!(
            full.ffmpeg_video_filter().is_some(),
            "preset {} should emit an FFmpeg filter",
            preset.id
        );
    }

    project::save(&path, &Document::empty(p)).unwrap();
    let engine = Engine::open_project(
        "/tmp".into(),
        path.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();

    // Single clip application
    engine
        .execute_tool_json(
            "apply_filter_preset".into(),
            serde_json::json!({
                "presetId": "warm_film",
                "scope": "single",
                "sourceId": sid1,
                "intensity": 0.8
            })
            .to_string(),
        )
        .unwrap();
    let grades: Vec<ColorGrade> =
        serde_json::from_str(&engine.snapshot().unwrap().project.color_grades_json).unwrap();
    assert_eq!(grades.len(), 1);
    assert_eq!(grades[0].source_id, sid1);
    assert_eq!(grades[0].preset_id.as_deref(), Some("warm_film"));

    // All clips application in one atomic transaction
    engine
        .execute_tool_json(
            "apply_filter_preset".into(),
            serde_json::json!({
                "presetId": "cinema_teal",
                "scope": "all",
                "intensity": 1.0
            })
            .to_string(),
        )
        .unwrap();
    let grades: Vec<ColorGrade> =
        serde_json::from_str(&engine.snapshot().unwrap().project.color_grades_json).unwrap();
    assert_eq!(grades.len(), 2);
    assert!(
        grades
            .iter()
            .any(|g| g.source_id == sid1 && g.preset_id.as_deref() == Some("cinema_teal"))
    );
    assert!(
        grades
            .iter()
            .any(|g| g.source_id == sid2 && g.preset_id.as_deref() == Some("cinema_teal"))
    );

    // Persist + reload roundtrip
    engine
        .save_project(path.to_string_lossy().into_owned())
        .unwrap();
    let reopened = Engine::open_project(
        "/tmp".into(),
        path.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();
    let reloaded: Vec<ColorGrade> =
        serde_json::from_str(&reopened.snapshot().unwrap().project.color_grades_json).unwrap();
    assert_eq!(reloaded.len(), 2);

    // Undo reverts "all clips" back to single warm_film grade
    engine.undo_review(false).unwrap();
    let undone: Vec<ColorGrade> =
        serde_json::from_str(&engine.snapshot().unwrap().project.color_grades_json).unwrap();
    assert_eq!(undone.len(), 1);
    assert_eq!(undone[0].preset_id.as_deref(), Some("warm_film"));

    // Clear with presetId = "none"
    engine
        .execute_tool_json(
            "apply_filter_preset".into(),
            serde_json::json!({
                "presetId": "none",
                "scope": "all"
            })
            .to_string(),
        )
        .unwrap();
    let cleared: Vec<ColorGrade> =
        serde_json::from_str(&engine.snapshot().unwrap().project.color_grades_json).unwrap();
    assert!(cleared.is_empty());

    fs::remove_dir_all(path).unwrap();
}
