mod common;
use std::{fs, sync::Arc};
use ugli_core::{
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{project::Project, timed_text::*},
    project::{self, Document},
    time::FLICKS_PER_SECOND,
};

struct Silent;
impl EngineListener for Silent {
    fn on_event(&self, _: EngineEventBatch) {}
}

#[test]
fn text_edits_are_atomic_per_object_and_undo_restores_order() {
    let path = std::env::temp_dir().join(format!("{}.ugli", uuid::Uuid::now_v7()));
    let mut p = Project::new("Walkthrough".into(), "natural".into());
    let source = common::source(0, 8 * FLICKS_PER_SECOND);
    let id = source.id.as_uuid().to_string();
    p.add_source(source).unwrap();
    project::save(&path, &Document::empty(p)).unwrap();
    let open = || {
        Engine::open_project(
            "/tmp".into(),
            path.to_string_lossy().into_owned(),
            Arc::new(Silent),
        )
        .unwrap()
    };
    let engine = open();
    let first = TimedText {
        id: uuid::Uuid::now_v7().to_string(),
        source_id: id.clone(),
        instance_id: None,
        start_flicks: FLICKS_PER_SECOND,
        end_flicks: 4 * FLICKS_PER_SECOND,
        x: 0.05,
        y: 0.06,
        width: 0.43,
        text: "Step 2 — Open Settings".into(),
        style: TimedTextStyle {
            family: TextFamily::Sans,
            weight: 600,
            size: 62.0,
            foreground_rgb: 0xfff8eb,
            alignment: TextAlignment::Left,
            background_opacity: 0.78,
            ..TimedTextStyle::default()
        },
        label: None,
        behind_subject: false,
        ..TimedText::default()
    };
    let second = TimedText {
        id: uuid::Uuid::now_v7().to_string(),
        text: "⌘,".into(),
        ..first.clone()
    };
    let texts = || engine.snapshot().unwrap().project.timed_texts;
    let edit = |old, new, order| engine.edit_timed_text(old, new, order);
    use TextStackOrder::*;
    edit(None, Some(first.clone()), Preserve).unwrap();
    edit(None, Some(second.clone()), Preserve).unwrap();
    let moved = TimedText {
        x: 0.34,
        ..second.clone()
    };
    edit(Some(second.clone()), Some(moved.clone()), Preserve).unwrap();
    let rev = engine.snapshot().unwrap().revision;
    assert!(edit(Some(second.clone()), None, Preserve).is_err());
    edit(Some(moved.clone()), Some(moved.clone()), Preserve).unwrap();
    assert_eq!(engine.snapshot().unwrap().revision, rev);
    edit(Some(moved.clone()), Some(moved.clone()), Back).unwrap();
    assert_eq!(texts(), [moved.clone(), first.clone()]);
    edit(Some(first.clone()), None, Preserve).unwrap();
    engine.undo_review(false).unwrap();
    engine.undo_review(false).unwrap();
    assert_eq!(texts(), [first.clone(), moved.clone()]);
    engine.undo_review(false).unwrap();
    assert_eq!(texts(), [first.clone(), second]);
    engine.undo_review(true).unwrap();
    let third = TimedText {
        id: uuid::Uuid::now_v7().to_string(),
        ..first.clone()
    };
    edit(None, Some(third.clone()), Preserve).unwrap();
    let reorder = |neighbor: &TimedText, in_front| {
        edit(
            Some(third.clone()),
            Some(third.clone()),
            Relative {
                neighbor_id: neighbor.id.clone(),
                in_front,
            },
        )
    };
    reorder(&first, true).unwrap();
    assert_eq!(texts(), [first.clone(), third.clone(), moved.clone()]);
    let rev = engine.snapshot().unwrap().revision;
    reorder(&moved, false).unwrap();
    assert!(reorder(&third, true).is_err());
    assert_eq!(engine.snapshot().unwrap().revision, rev);
    engine.undo_review(false).unwrap();
    assert_eq!(texts(), [first.clone(), moved.clone(), third.clone()]);
    engine.undo_review(true).unwrap();
    assert_eq!(texts(), [first.clone(), third.clone(), moved.clone()]);
    edit(Some(third.clone()), Some(third.clone()), Front).unwrap();
    assert_eq!(texts(), [first.clone(), moved.clone(), third.clone()]);
    reorder(&first, false).unwrap();
    assert_eq!(texts(), [third.clone(), first.clone(), moved.clone()]);
    engine.set_take_included(id.clone(), false).unwrap();
    assert!(engine.snapshot().unwrap().kept.is_empty());
    engine.set_take_included(id, true).unwrap();
    engine
        .save_project(path.to_string_lossy().into_owned())
        .unwrap();
    assert_eq!(
        open().snapshot().unwrap().project.timed_texts,
        [third, first, moved]
    );
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn builtin_text_templates_validate_apply_restyle_persist_and_undo() {
    let templates = builtin_text_templates();
    assert!(templates.len() >= 8);
    let mut ids = std::collections::BTreeSet::new();

    let path = std::env::temp_dir().join(format!("{}.ugli", uuid::Uuid::now_v7()));
    let mut p = Project::new("Templates Test".into(), "natural".into());
    let source = common::source(0, 10 * FLICKS_PER_SECOND);
    let sid = source.id.as_uuid().to_string();
    p.add_source(source).unwrap();

    // Every built-in template must have a unique ID and produce a strictly valid TimedText.
    for tpl in &templates {
        assert!(ids.insert(tpl.id.clone()), "duplicate template {}", tpl.id);
        assert!(!tpl.name.trim().is_empty());
        assert!(!tpl.sample_text.trim().is_empty());
        let item = TimedText {
            id: uuid::Uuid::now_v7().to_string(),
            source_id: sid.clone(),
            instance_id: None,
            start_flicks: 0,
            end_flicks: 3 * FLICKS_PER_SECOND,
            text: tpl.sample_text.clone(),
            x: tpl.default_x,
            y: tpl.default_y,
            width: tpl.default_width,
            style: tpl.style.clone(),
            label: None,
            behind_subject: false,
            ..TimedText::default()
        };
        item.validate(p.sources())
            .expect("template timed text valid");
    }

    // Legacy TimedTextStyle JSON without new fields deserializes cleanly with defaults.
    let legacy_json = r#"{"family":"Sans","weight":600,"size":62.0,"foreground_rgb":16775403,"alignment":"Left","background_opacity":0.78}"#;
    let legacy: TimedTextStyle = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(legacy.background_rgb, 0x0e1012);
    assert_eq!(legacy.stroke_rgb, None);
    assert_eq!(legacy.stroke_width, 0.0);
    assert_eq!(legacy.shadow_opacity, 0.0);
    assert!(!legacy.uppercase);

    project::save(&path, &Document::empty(p)).unwrap();
    let engine = Engine::open_project(
        "/tmp".into(),
        path.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();

    // Canonical tools: list_text_templates + apply_text_template (insert + restyle)
    let listed: serde_json::Value = serde_json::from_str(
        &engine
            .execute_tool_json("list_text_templates".into(), "{}".into())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(listed["count"].as_u64().unwrap() as usize, templates.len());

    let inserted: serde_json::Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "apply_text_template".into(),
                serde_json::json!({
                    "templateId": "viral_hook_bold",
                    "sourceId": sid,
                    "text": "WAIT FOR IT",
                    "startMs": 500,
                    "endMs": 3500
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    let text_id = inserted["timedText"]["id"].as_str().unwrap().to_string();
    let texts = engine.snapshot().unwrap().project.timed_texts;
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0].text, "WAIT FOR IT");
    assert!(texts[0].style.uppercase);
    assert_eq!(texts[0].style.stroke_rgb, Some(0x09090B));

    // Restyle existing timed text in place with Pulp Pill template
    engine
        .execute_tool_json(
            "apply_text_template".into(),
            serde_json::json!({
                "templateId": "pulp_highlight_pill",
                "textId": text_id
            })
            .to_string(),
        )
        .unwrap();
    let restyled = &engine.snapshot().unwrap().project.timed_texts[0];
    assert_eq!(restyled.style.background_rgb, 0xFF5500);
    assert_eq!(restyled.style.foreground_rgb, 0x09090B);

    // Save + reload preserves rich style fields
    engine
        .save_project(path.to_string_lossy().into_owned())
        .unwrap();
    let reopened = Engine::open_project(
        "/tmp".into(),
        path.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();
    assert_eq!(
        reopened.snapshot().unwrap().project.timed_texts[0].style,
        restyled.style
    );

    // Single-step undo reverts restyle back to Viral Hook
    engine.undo_review(false).unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.timed_texts[0]
            .style
            .stroke_rgb,
        Some(0x09090B)
    );
    fs::remove_dir_all(path).unwrap();
}
