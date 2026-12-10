mod common;
use serde_json::json;
use std::path::{Path, PathBuf};
use ugli_core::{
    model::project::{Project, ProjectCanvas},
    project::Document,
    time::FLICKS_PER_SECOND,
    tools::{self, ToolContext},
};

fn fixture_media(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("core/tests/fixtures/reel_templates/media")
        .join(name)
}

fn resources_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources")
}

#[test]
fn analyze_reference_video_then_save_compose_and_delete_custom_template() {
    let custom_dir = std::env::temp_dir().join(format!("ugli-custom-tpl-{}", uuid::Uuid::now_v7()));
    let cache = std::env::temp_dir().join(format!("ugli-ref-cache-{}", uuid::Uuid::now_v7()));
    ugli_core::model::custom_templates::set_custom_templates_dir_override(Some(custom_dir.clone()));

    let res = resources_root();
    let ctx = ToolContext {
        cache_root: Some(&cache),
        resources: Some(&res),
        ..Default::default()
    };

    let mut p = Project::with_canvas(
        "Learned Reel Test".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    p.add_source(common::source(0, 14 * FLICKS_PER_SECOND))
        .unwrap();
    let mut doc = Document::empty(p);

    // 1. Analyze a local reference video -> extracts real duration, cuts, keyframes & starter recipe
    let ref_path = fixture_media("before-after-matched-12s.mp4");
    let analyzed = tools::execute_with_context(
        &mut doc,
        0,
        "analyze_reference_video",
        &json!({
            "videoPath": ref_path.to_string_lossy(),
            "maxKeyframes": 4
        }),
        &ctx,
    )
    .unwrap();
    assert!(!analyzed.mutated);
    let analysis = &analyzed.payload["analysis"];
    assert!(analysis["durationSec"].as_f64().unwrap() >= 8.0);
    let kf_paths = analysis["keyframePaths"].as_array().unwrap();
    assert_eq!(kf_paths.len(), 4);
    for kf in kf_paths {
        assert!(Path::new(kf.as_str().unwrap()).is_file());
    }
    let suggested = analysis["suggestedDeclarativeRecipe"].clone();
    assert!(suggested.is_object());

    // 2. Save the learned edit permanently as a custom 9:16 template
    let saved = tools::execute_with_context(
        &mut doc,
        0,
        "save_custom_template",
        &json!({
            "templateId": "my_learned_gym_hook",
            "name": "My Learned Gym Hook",
            "tagline": "Learned from reference clip.",
            "slotKind": "hook",
            "aspectScope": "portrait9x16_only",
            "declarative": suggested
        }),
        &ctx,
    )
    .unwrap();
    assert_eq!(saved.payload["template"]["isCustom"], true);
    assert!(Path::new(saved.payload["savedPath"].as_str().unwrap()).is_file());

    // 3. Appears immediately in list_video_templates on 9:16 projects (and hidden on 16:9!)
    let list9 =
        tools::execute_with_context(&mut doc, 0, "list_video_templates", &json!({}), &ctx).unwrap();
    assert!(
        list9.payload["templates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "my_learned_gym_hook" && t["isCustom"] == true)
    );

    // 4. Composes seamlessly alongside built-in templates!
    let composed = tools::execute_with_context(
        &mut doc,
        0,
        "compose_video_templates",
        &json!({
            "blocks": [
                { "templateId": "my_learned_gym_hook", "hookTitle": "LEARNED HOOK" },
                { "templateId": "dark_gym_cinema" }
            ]
        }),
        &ctx,
    )
    .unwrap();
    assert!(composed.mutated);
    assert_eq!(doc.project.applied_templates.len(), 2);
    assert_eq!(
        doc.project.applied_templates[0].template_id,
        "my_learned_gym_hook"
    );

    // 5. Delete custom template cleanly
    let deleted = tools::execute_with_context(
        &mut doc,
        1,
        "delete_custom_template",
        &json!({ "templateId": "my_learned_gym_hook" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(deleted.payload["deletedTemplateId"], "my_learned_gym_hook");

    let list_after =
        tools::execute_with_context(&mut doc, 1, "list_video_templates", &json!({}), &ctx).unwrap();
    assert!(
        !list_after.payload["templates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "my_learned_gym_hook")
    );

    ugli_core::model::custom_templates::set_custom_templates_dir_override(None);
    let _ = std::fs::remove_dir_all(&custom_dir);
    let _ = std::fs::remove_dir_all(&cache);
}
