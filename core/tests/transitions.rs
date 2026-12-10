mod common;
use std::{fs, sync::Arc};
use ugli_core::{
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        project::Project,
        transition::{
            ClipTransition, TransitionKind, builtin_transition_presets,
            resolve_effective_transitions,
        },
    },
    project::{self, Document},
    time::FLICKS_PER_SECOND,
};

struct Silent;
impl EngineListener for Silent {
    fn on_event(&self, _: EngineEventBatch) {}
}

#[test]
fn transition_clamping_and_xfade_offset_math_stay_safe_on_short_and_multi_clip_timelines() {
    let presets = builtin_transition_presets();
    assert_eq!(presets.len(), 8);

    // 3 clips: 4000ms, 600ms (short!), 5000ms
    let durations = vec![4000, 600, 5000];
    let transitions = vec![
        ClipTransition {
            id: "t0".into(),
            seam_index: 0,
            kind: TransitionKind::CrossDissolve,
            duration_ms: 800, // exceeds 45% of 600ms (= 270ms) -> must clamp to 270ms!
            left_instance_id: None,
            right_instance_id: None,
            label: None,
            audio_lead_in_ms: 0,
            audio_trail_ms: 0,
            stinger_overlay_path: None,
            paired_sfx_id: None,
        },
        ClipTransition {
            id: "t1".into(),
            seam_index: 1,
            kind: TransitionKind::SlideLeft,
            duration_ms: 500, // exceeds 45% of 600ms (= 270ms) -> must clamp to 270ms!
            left_instance_id: None,
            right_instance_id: None,
            label: None,
            audio_lead_in_ms: 0,
            audio_trail_ms: 0,
            stinger_overlay_path: None,
            paired_sfx_id: None,
        },
    ];
    let resolved = resolve_effective_transitions(&durations, &transitions);
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].effective_duration_ms, 270);
    assert_eq!(resolved[0].xfade_offset_ms, 4000 - 270);
    assert_eq!(resolved[1].effective_duration_ms, 270);
    // Cumulative timeline before seam 1 = 4000 - 270 + 600 = 4330, offset = 4330 - 270 = 4060
    assert_eq!(resolved[1].xfade_offset_ms, 4060);

    // Ultra-short clip (< 250ms) safely omits transition instead of crashing xfade
    let ultra_short = resolve_effective_transitions(&[4000, 120], &transitions[..1]);
    assert!(ultra_short.is_empty());
}

#[test]
fn transitions_tools_set_apply_all_delete_persist_and_undo() {
    let path = std::env::temp_dir().join(format!("{}.ugli", uuid::Uuid::now_v7()));
    let mut p = Project::new("Transitions Test".into(), "natural".into());
    p.add_source(common::source(0, 5 * FLICKS_PER_SECOND))
        .unwrap();
    p.add_source(common::source(1, 5 * FLICKS_PER_SECOND))
        .unwrap();
    p.add_source(common::source(2, 5 * FLICKS_PER_SECOND))
        .unwrap();
    project::save(&path, &Document::empty(p)).unwrap();

    let engine = Engine::open_project(
        "/tmp".into(),
        path.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();

    // Set transition on seam 0
    engine
        .execute_tool_json(
            "set_transition".into(),
            serde_json::json!({
                "seamIndex": 0,
                "kind": "zoom_in",
                "durationMs": 350
            })
            .to_string(),
        )
        .unwrap();
    let trs: Vec<ClipTransition> =
        serde_json::from_str(&engine.snapshot().unwrap().project.transitions_json).unwrap();
    assert_eq!(trs.len(), 1);
    assert_eq!(trs[0].seam_index, 0);
    assert_eq!(trs[0].kind, TransitionKind::ZoomIn);
    assert_eq!(trs[0].duration_ms, 350);

    // Apply Slide Left to all seams (2 seams for 3 clips)
    engine
        .execute_tool_json(
            "apply_transition_to_all".into(),
            serde_json::json!({
                "kind": "slide_left",
                "durationMs": 400
            })
            .to_string(),
        )
        .unwrap();
    let trs: Vec<ClipTransition> =
        serde_json::from_str(&engine.snapshot().unwrap().project.transitions_json).unwrap();
    assert_eq!(trs.len(), 2);
    assert!(trs.iter().all(|t| t.kind == TransitionKind::SlideLeft));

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
    let reloaded: Vec<ClipTransition> =
        serde_json::from_str(&reopened.snapshot().unwrap().project.transitions_json).unwrap();
    assert_eq!(reloaded.len(), 2);

    // Undo restores single zoom_in on seam 0
    engine.undo_review(false).unwrap();
    let undone: Vec<ClipTransition> =
        serde_json::from_str(&engine.snapshot().unwrap().project.transitions_json).unwrap();
    assert_eq!(undone.len(), 1);
    assert_eq!(undone[0].kind, TransitionKind::ZoomIn);

    // Delete seam 0
    engine
        .execute_tool_json(
            "delete_transition".into(),
            serde_json::json!({ "seamIndex": 0 }).to_string(),
        )
        .unwrap();
    let empty: Vec<ClipTransition> =
        serde_json::from_str(&engine.snapshot().unwrap().project.transitions_json).unwrap();
    assert!(empty.is_empty());

    fs::remove_dir_all(path).unwrap();
}
