mod common;
use common::*;
use ugli_core::model::{ProjectId, project::Project, source::Source};

#[test]
fn projects_sources_and_identifiers_round_trip() {
    let mut project = Project::new("First edit".into(), "balanced".into());
    let clip = source(42, 1000);
    assert_eq!(
        serde_json::from_str::<Source>(&serde_json::to_string(&clip).unwrap()).unwrap(),
        clip
    );
    project.add_source(clip.clone()).unwrap();
    project.add_source(source(7, 2000)).unwrap();
    assert_eq!(project.sources()[0].order, 0);
    assert_eq!(project.sources()[1].order, 1);
    let json = serde_json::to_string(&project).unwrap();
    assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), project);
    assert_eq!(project.id.as_uuid().get_version_num(), 7);
    assert!(
        serde_json::from_str::<ProjectId>(r#""00000000-0000-0000-0000-000000000000""#).is_err()
    );
}

#[test]
fn duplicate_source_ids_orders_and_bad_paths_are_rejected() {
    let mut project = Project::new("Test".into(), "balanced".into());
    let clip = source(0, 100);
    project.add_source(clip.clone()).unwrap();
    assert!(project.add_source(clip).is_err());
    project.add_source(source(1, 100)).unwrap();
    let mut json = serde_json::to_value(&project).unwrap();
    json["sources"][1]["order"] = 0.into();
    assert!(serde_json::from_value::<Project>(json).is_err());
    let mut clip = source(2, 100);
    clip.path = "relative.mov".into();
    assert!(project.add_source(clip).is_err());
    let ids: Vec<_> = project.sources().iter().map(|s| s.id).collect();
    assert!(project.reorder_sources(&[ids[0], ids[0]]).is_err());
    project.reorder_sources(&[ids[1], ids[0]]).unwrap();
    assert_eq!(project.sources()[0].id, ids[1]);
    assert_eq!(project.sources()[1].order, 1);
}

#[test]
fn persisted_source_rejects_relative_path() {
    let source = source(0, 100);
    let mut value = serde_json::to_value(&source).unwrap();
    value["path"] = "relative.mov".into();
    assert!(serde_json::from_value::<Source>(value).is_err());
}

#[test]
fn a_project_keeps_foreign_source_references_offline_until_relinked() {
    let mut clip = source(0, 100);
    let foreign = if cfg!(windows) {
        "/Volumes/Media/recording.mov"
    } else {
        r"C:\Media\recording.mov"
    };
    clip.path = foreign.into();
    let mut project = Project::new("Portable edit".into(), "balanced".into());
    project.add_source(clip).unwrap();
    let encoded = serde_json::to_vec(&project).unwrap();
    let decoded: Project = serde_json::from_slice(&encoded).unwrap();
    let saved = &decoded.sources()[0];
    assert_eq!(saved.path, std::path::Path::new(foreign));
    assert!(saved.local_path().is_none());
    assert!(!ugli_core::project::relink::available(saved));
}
