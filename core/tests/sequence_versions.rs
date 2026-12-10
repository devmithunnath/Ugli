use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools,
};

fn ms(v: i64) -> Time {
    Time(v * (FLICKS_PER_SECOND / 1000))
}

#[test]
fn multi_version_sequences_isolate_cuts_and_canvas_across_switches() {
    let mut project = Project::with_canvas(
        "Product Launch".into(),
        "default".into(),
        ProjectCanvas::Landscape16x9,
    );
    let sid = SourceId::new();
    let duration = ms(20_000);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-ver.mp4"),
            file_fingerprint: Fingerprint {
                size_bytes: 8192,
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
    // Main (16:9) has 1 approved cut at 1s..2s
    let cut1 = Cut::new(
        sid,
        TimeRange::new(ms(1000), ms(2000)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let cut1_id = cut1.id;
    doc.cuts.add(cut1).unwrap();
    doc.cuts.set_status(cut1_id, CutStatus::Approved).unwrap();

    // Create a 9:16 Vertical Teaser version (auto-saves Main first & switches to Teaser)
    let created = tools::execute_on_document(
        &mut doc,
        1,
        "create_version",
        &json!({
            "id": "ver-teaser",
            "name": "Vertical Teaser",
            "canvas": "Vertical9x16",
            "switchTo": true
        }),
    )
    .unwrap();
    assert!(created.mutated);
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(doc.project.versions.len(), 2);

    // Add a second cut ONLY inside Vertical Teaser (5s..15s)
    let cut2 = Cut::new(
        sid,
        TimeRange::new(ms(5000), ms(15_000)).unwrap(),
        CutReason::Pause,
        CutOrigin::User,
        Confidence::Sure,
    );
    let cut2_id = cut2.id;
    doc.cuts.add(cut2).unwrap();
    doc.cuts.set_status(cut2_id, CutStatus::Approved).unwrap();
    assert_eq!(doc.cuts.all().count(), 2);

    tools::execute_on_document(
        &mut doc,
        2,
        "split_clip",
        &json!({
            "sourceId": sid, "atMs": 4000
        }),
    )
    .unwrap();
    assert_eq!(doc.cuts.kept_splits().len(), 1);
    doc.project.voice_polish.enabled = true;
    doc.captions.language = "fr".into();
    doc.captions.consent.insert("local-approval".into());
    doc.cuts
        .set_range(cut2_id, TimeRange::new(ms(5000), ms(14900)).unwrap())
        .unwrap();
    doc.cuts.set_locked(cut2_id, true).unwrap();
    let protected_cut = doc.cuts.get(cut2_id).unwrap().clone();

    // Switch back to Main -> 16:9 canvas and 1 cut restored cleanly!
    let back =
        tools::execute_on_document(&mut doc, 2, "switch_version", &json!({ "name": "Main" }))
            .unwrap();
    assert!(back.mutated);
    assert_eq!(doc.project.canvas, ProjectCanvas::Landscape16x9);
    assert_eq!(doc.cuts.all().count(), 1);

    assert!(doc.cuts.kept_splits().is_empty());
    assert!(!doc.project.voice_polish.enabled);
    assert_ne!(doc.captions.language, "fr");
    assert!(doc.captions.consent.contains("local-approval"));
    // Switch forward to Vertical Teaser -> 9:16 canvas and 2 cuts preserved!
    let forward = tools::execute_on_document(
        &mut doc,
        3,
        "switch_version",
        &json!({ "id": "ver-teaser" }),
    )
    .unwrap();
    assert!(forward.mutated);
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(doc.cuts.all().count(), 2);

    assert!(doc.cuts.kept_splits().contains(&(sid, ms(4000))));
    assert!(doc.project.voice_polish.enabled);
    assert_eq!(doc.captions.language, "fr");
    assert_eq!(doc.cuts.get(cut2_id), Some(&protected_cut));
    // Cannot delete active version
    let err = tools::execute_on_document(
        &mut doc,
        4,
        "delete_version",
        &json!({ "id": "ver-teaser" }),
    )
    .unwrap_err();
    assert_eq!(err.code, "conflict");

    // Switch to Main then delete Vertical Teaser cleanly
    tools::execute_on_document(&mut doc, 4, "switch_version", &json!({ "name": "Main" })).unwrap();
    let del = tools::execute_on_document(
        &mut doc,
        5,
        "delete_version",
        &json!({ "id": "ver-teaser" }),
    )
    .unwrap();
    assert!(del.mutated);
    assert_eq!(doc.project.versions.len(), 1);
}
