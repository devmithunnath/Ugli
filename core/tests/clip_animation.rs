mod common;
use serde_json::json;
use std::{fs, sync::Arc};
use ugli_core::{
    engine::{Engine, EngineError},
    events::{EngineEventBatch, EngineListener},
    model::{piece::PieceAddress, project::Project, word::Word},
    project::{self, Document},
    time::FLICKS_PER_SECOND as S,
    transcribe::versions::{ClipHistory, ClipVersion, VersionName},
};
struct Listener;
impl EngineListener for Listener {
    fn on_event(&self, _: EngineEventBatch) {}
}

#[test]
fn occurrence_edits_are_revision_checked_undoable_and_reopen_offline() {
    let dir = std::env::temp_dir().join(uuid::Uuid::now_v7().to_string());
    fs::create_dir(&dir).unwrap();
    let path = dir.join("Test.ugli");
    let mut project = Project::new("Graphics".into(), "normal".into());
    let a = common::source(0, 6 * S);
    let b = common::source(1, 6 * S);
    project.add_source(a.clone()).unwrap();
    project.add_source(b).unwrap();
    let mut doc = Document::empty(project);
    let recorded = Word::new(
        "hola".into(),
        common::range(S, 2 * S),
        a.id,
        PieceAddress {
            source_order: a.order,
            index: 0,
        },
    );
    let previous = ClipVersion::capture(
        a.id,
        VersionName {
            id: "original".into(),
            label: "Original".into(),
            language: "es".into(),
        },
        &[recorded],
        &doc.captions,
    );
    let active = previous.candidate("es".into(), Vec::new());
    doc.versions.insert(
        a.id,
        ClipHistory {
            active: active.name,
            previous: vec![previous],
        },
    );
    project::save(&path, &doc).unwrap();
    let envelope_version = || {
        let current: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("CURRENT")).unwrap()).unwrap();
        let file = path
            .join("snapshots")
            .join(current["generation"].as_str().unwrap())
            .join("project.json");
        let envelope: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        envelope["format_version"].as_u64().unwrap()
    };
    assert_eq!(envelope_version(), 1);
    let open = || {
        Engine::open_project(
            dir.display().to_string(),
            path.display().to_string(),
            Arc::new(Listener),
        )
        .unwrap()
    };
    let eng = open();
    eng.split_kept_clip(
        a.id.as_uuid().to_string(),
        3 * S,
        eng.snapshot().unwrap().revision,
    )
    .unwrap();
    let rev = eng.snapshot().unwrap().revision;
    let scope = json!({"source":a.id,"start":3*S,"end":6*S});
    let layer = json!({"name":"Ball","kind":"ellipse","text":"","color":"#FA5030","width":0.1,"height":0.1,"start":0,"end":3,"points":[],"keys":[{"at":0,"x":0,"y":0.5,"scale":1,"rotation":0,"opacity":1},{"at":1,"x":1,"y":0.5,"scale":1,"rotation":0,"opacity":1}]});
    let module = json!({"scope":scope,"scene":{"title":"Travel","layers":[layer]}});
    let invalid = json!({"source":a.id,"start":0,"end":6*S});
    assert!(
        eng.set_clip_animation(invalid.to_string(), Some(module.to_string()), rev)
            .is_err()
    );
    eng.set_clip_animation(scope.to_string(), Some(module.to_string()), rev)
        .unwrap();
    assert!(matches!(
        eng.set_clip_animation(scope.to_string(), None, rev),
        Err(EngineError::StaleReview)
    ));
    let saved = eng.snapshot().unwrap().project.animations_json;
    assert_eq!(
        serde_json::from_str::<Vec<serde_json::Value>>(&saved)
            .unwrap()
            .len(),
        1
    );
    eng.undo_review(false).unwrap();
    assert_eq!(eng.snapshot().unwrap().project.animations_json, "[]");
    eng.undo_review(true).unwrap();
    assert_eq!(eng.snapshot().unwrap().project.animations_json, saved);
    eng.save_project(path.display().to_string()).unwrap();
    assert_eq!(envelope_version(), 4);
    assert!(!project::load(&path).unwrap().read_only);
    drop(eng);
    assert_eq!(open().snapshot().unwrap().project.animations_json, saved);
    let reopened = open();
    let source_id = a.id.as_uuid().to_string();
    let speech = || reopened.clip_transcript_view(source_id.clone()).unwrap();
    let version = speech();
    reopened
        .restore_clip_transcript(
            source_id.clone(),
            version.versions[0].id.clone(),
            version.fingerprint,
        )
        .unwrap();
    assert_eq!(speech().text, "hola");
    reopened.undo_review(false).unwrap();
    assert!(speech().text.is_empty());
    reopened.undo_review(true).unwrap();
    assert_eq!(speech().text, "hola");
    assert_eq!(reopened.snapshot().unwrap().project.animations_json, saved);
    reopened
        .split_kept_clip(
            a.id.as_uuid().to_string(),
            4 * S,
            reopened.snapshot().unwrap().revision,
        )
        .unwrap();
    let original: ugli_core::model::animation::ClipAnimation =
        serde_json::from_value(module).unwrap();
    let new_scope = ugli_core::model::animation::ClipScope {
        source: a.id,
        start: 3 * S,
        end: 4 * S,
    };
    let mut fragment = original.fragment(new_scope).unwrap();
    fragment.scene.layers[0].color = "#123456".into();
    reopened
        .set_clip_animation(
            serde_json::to_string(&new_scope).unwrap(),
            Some(serde_json::to_string(&fragment).unwrap()),
            reopened.snapshot().unwrap().revision,
        )
        .unwrap();
    let state: Vec<ugli_core::model::animation::ClipAnimation> =
        serde_json::from_str(&reopened.snapshot().unwrap().project.animations_json).unwrap();
    assert_eq!(state.len(), 2);
    assert_eq!(state[0], fragment);
    assert_eq!(state[1].scene.layers[0].color, "#FA5030");
    assert_eq!(state[1].scope.start, 4 * S);
    assert!((state[1].scene.layers[0].keys[0].x - 1. / 3.).abs() < 1e-8);
    reopened.undo_review(false).unwrap();
    assert_eq!(reopened.snapshot().unwrap().project.animations_json, saved);
    assert_eq!(speech().text, "hola");
    drop(reopened);
    fs::remove_dir_all(dir).unwrap();
}
