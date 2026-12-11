mod common;
use common::*;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use ugli_core::{
    model::{
        cut::{CutReason, CutStatus},
        piece::PieceAddress,
        project::Project,
        word::{Sentence, Word},
    },
    project::{self, Document, ProjectError},
    time::FLICKS_PER_SECOND,
};
fn package() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-project-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    dir.join("Test.roughcut")
}
fn doc() -> Document {
    let s = source(0, 10 * FLICKS_PER_SECOND);
    let mut p = Project::new("Test".into(), "natural".into());
    p.add_source(s.clone()).unwrap();
    let mut d = Document::empty(p);
    let w = Word::new(
        "Hello.".into(),
        range(0, FLICKS_PER_SECOND),
        s.id,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    );
    d.words.push(w);
    d.sentences
        .push(Sentence::from_words(1, &d.words, 0, 1).unwrap());
    let c = cut(
        &s,
        2 * FLICKS_PER_SECOND,
        3 * FLICKS_PER_SECOND,
        CutReason::Pause,
    );
    let id = c.id;
    d.cuts.add(c).unwrap();
    d.cuts.set_status(id, CutStatus::Undone).unwrap();
    d.cuts.set_locked(id, true).unwrap();
    d
}
fn current(p: &std::path::Path) -> PathBuf {
    let v: Value = serde_json::from_slice(&fs::read(p.join("CURRENT")).unwrap()).unwrap();
    p.join("snapshots").join(v["generation"].as_str().unwrap())
}
#[test]
fn atomic_package_roundtrip_and_corrupt_generation_recovery() {
    let p = package();
    let mut d = doc();
    project::save(&p, &d).unwrap();
    let old = current(&p);
    let opened = project::load(&p).unwrap();
    assert!(!opened.read_only);
    assert_eq!(opened.document.cuts, d.cuts);
    assert_eq!(opened.document.words, d.words);
    assert_eq!(opened.document.project, d.project);
    d.project.name = "second".into();
    project::save(&p, &d).unwrap();
    assert_ne!(current(&p), old);
    assert!(old.exists());
    // A partial uncommitted generation cannot become the loaded project.
    let stray = p.join("snapshots").join(uuid::Uuid::now_v7().to_string());
    fs::create_dir(&stray).unwrap();
    fs::write(stray.join("project.json"), b"half").unwrap();
    assert_eq!(project::load(&p).unwrap().document.project.name, "second");
    fs::write(current(&p).join("transcript.json"), b"damaged").unwrap();
    let recovered = project::load(&p).unwrap();
    assert!(recovered.read_only);
    assert_eq!(recovered.document.project.name, "Test");
    assert!(recovered.warning.unwrap().contains("transcript.json"));
    assert!(
        recovered
            .preserved
            .unwrap()
            .join("transcript.json")
            .exists()
    );
    assert!(matches!(project::save(&p, &d), Err(ProjectError::ReadOnly)));
    fs::remove_dir_all(p.parent().unwrap()).unwrap();
}
#[test]
fn future_version_read_only_and_v0_migration_never_write_on_open() {
    let p = package();
    let d = doc();
    project::save(&p, &d).unwrap();
    let file = current(&p).join("project.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    value["format_version"] = json!(99);
    value["data"]["project"]["format_version"] = json!(99);
    fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
    let before = fs::read(&file).unwrap();
    assert!(project::load(&p).unwrap().read_only);
    assert_eq!(fs::read(&file).unwrap(), before);
    assert!(matches!(project::save(&p, &d), Err(ProjectError::ReadOnly)));
    value["format_version"] = json!(0);
    value["data"]["project"]["format_version"] = json!(0);
    fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
    let before = fs::read(&file).unwrap();
    assert_eq!(
        project::load(&p).unwrap().document.project.format_version,
        1
    );
    assert_eq!(fs::read(&file).unwrap(), before);
    fs::remove_dir_all(p.parent().unwrap()).unwrap();
}
#[test]
fn rejects_cross_source_corruption_links_and_unrelated_targets() {
    let p = package();
    let mut d = doc();
    d.words[0].source_id = source(0, 10 * FLICKS_PER_SECOND).id;
    assert!(project::save(&p, &d).is_err());
    assert!(!p.exists());
    let d = doc();
    fs::create_dir(&p).unwrap();
    fs::write(p.join("important.txt"), b"keep").unwrap();
    assert!(project::save(&p, &d).is_err());
    assert_eq!(fs::read(p.join("important.txt")).unwrap(), b"keep");
    fs::remove_dir_all(&p).unwrap();
    project::save(&p, &d).unwrap();
    #[cfg(unix)]
    {
        let target = current(&p).join("cuts.json");
        let original = fs::read(&target).unwrap();
        fs::remove_file(&target).unwrap();
        let outside = p.parent().unwrap().join("outside.json");
        fs::write(&outside, &original).unwrap();
        std::os::unix::fs::symlink(&outside, &target).unwrap();
        assert!(project::load(&p).is_err());
        assert_eq!(fs::read(outside).unwrap(), original);
    }
    fs::remove_dir_all(p.parent().unwrap()).unwrap();
}

#[test]
fn conversation_envelope_roundtrips_and_open_project_repairs_truncated_tail_unless_read_only() {
    use ugli_core::{
        model::{
            SourceId,
            piece::{Piece, PieceStatus},
            source::{Fingerprint, Source},
        },
        project::Checkpoint,
        time::{FrameRate, Time, TimeRange},
    };

    let p = package();
    let root = p.parent().unwrap().to_path_buf();
    let media_file = root.join("clip.mov");
    fs::write(&media_file, b"synthetic-mov-bytes").unwrap();
    let meta = fs::metadata(&media_file).unwrap();
    let modified = chrono::DateTime::<chrono::Utc>::from(meta.modified().unwrap());

    let truncated_dur = Time(10 * FLICKS_PER_SECOND);
    let src = Source {
        id: SourceId::new(),
        order: 0,
        path: media_file.clone(),
        file_fingerprint: Fingerprint {
            size_bytes: meta.len(),
            modified_at: modified,
            duration: truncated_dur,
        },
        duration: truncated_dur,
        frame_rate: FrameRate::new(24, 1).unwrap(),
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
    };

    let mut proj = Project::new("TailRepair".into(), "natural".into());
    proj.add_source(src.clone()).unwrap();
    let mut d = Document::empty(proj);
    let sid_str = src.id.as_uuid().to_string();
    d.checkpoints.push(Checkpoint {
        source_id: src.id,
        complete: true,
        ready_through_flicks: truncated_dur.0,
        pieces: vec![{
            let mut pc = Piece::new(
                PieceAddress {
                    source_order: 0,
                    index: 0,
                },
                src.id,
                TimeRange::new(Time::ZERO, truncated_dur).unwrap(),
                TimeRange::new(Time::ZERO, truncated_dur).unwrap(),
                truncated_dur,
            )
            .unwrap();
            pc.transition(PieceStatus::Transcribing, true).unwrap();
            pc.transition(PieceStatus::Analyzing, false).unwrap();
            pc.transition(PieceStatus::Done, false).unwrap();
            pc
        }],
        results: vec![project::PieceWords {
            address: PieceAddress {
                source_order: 0,
                index: 0,
            },
            words: vec![],
        }],
    });
    d.conversation = json!({
        "messages": [],
        "passages": {"p1": {"sourceId": sid_str, "choice": "pending"}},
        "reviews": {(&sid_str): {"completed": 1, "total": 1}},
        "protections": [
            {"id": "auto-demo", "sourceId": sid_str, "kind": "performance", "userExplicit": false},
            {"id": "user-demo", "sourceId": sid_str, "kind": "performance", "userExplicit": true}
        ]
    });
    project::save(&p, &d).unwrap();

    // Released 1dbd470 load + resave preserves valid conversation.json object envelope.
    let reloaded = project::load(&p).unwrap();
    assert_eq!(
        reloaded.document.conversation["passages"]["p1"]["choice"],
        "pending"
    );
    project::save(&p, &reloaded.document).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use ugli_core::{
            engine::Engine,
            events::{EngineEventBatch, EngineListener},
        };
        struct NoopListener;
        impl EngineListener for NoopListener {
            fn on_event(&self, _: EngineEventBatch) {}
        }
        let res_dir = root.join("Resources");
        let bin_dir = res_dir.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let ffmpeg = bin_dir.join("ffmpeg");
        let ffprobe = bin_dir.join("ffprobe");
        fs::write(&ffmpeg, "#!/bin/sh\nexit 0\n").unwrap();
        fs::write(
            &ffprobe,
            "#!/bin/sh\ncat <<'JSON'\n{\"streams\":[{\"codec_type\":\"video\",\"codec_name\":\"h264\",\"width\":1920,\"height\":1080,\"r_frame_rate\":\"24/1\",\"avg_frame_rate\":\"24/1\",\"time_base\":\"1/24\",\"duration_ts\":240,\"duration\":\"10.000000\",\"disposition\":{\"attached_pic\":0}},{\"codec_type\":\"audio\",\"codec_name\":\"aac\",\"duration\":\"15.000000\",\"channels\":2,\"sample_rate\":\"48000\"}],\"format\":{\"duration\":\"15.000000\"}}\nJSON\n",
        )
        .unwrap();
        fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&ffprobe, fs::Permissions::from_mode(0o755)).unwrap();

        // 1. Read-only future-version package must NOT be mutated or extended on open.
        let ro_copy = root.join("ReadOnly.roughcut");
        project::save(&ro_copy, &d).unwrap();
        let ro_proj_file = current(&ro_copy).join("project.json");
        let mut ro_val: Value = serde_json::from_slice(&fs::read(&ro_proj_file).unwrap()).unwrap();
        ro_val["format_version"] = json!(99);
        fs::write(&ro_proj_file, serde_json::to_vec(&ro_val).unwrap()).unwrap();
        let ro_engine = Engine::open_project(
            res_dir.display().to_string(),
            ro_copy.display().to_string(),
            Arc::new(NoopListener),
        )
        .unwrap();
        assert!(ro_engine.project_access().read_only);
        assert_eq!(
            ro_engine.snapshot().unwrap().sources[0].duration_flicks,
            10 * FLICKS_PER_SECOND
        );

        // 2. Writable package recovers 15.0s tail, invalidates stale auto analysis, keeps userExplicit protection.
        let engine = Engine::open_project(
            res_dir.display().to_string(),
            p.display().to_string(),
            Arc::new(NoopListener),
        )
        .unwrap();
        let access = engine.project_access();
        assert!(!access.read_only);
        assert!(
            access
                .warning
                .unwrap_or_default()
                .contains("Additional audio was found")
        );
        let snap = engine.snapshot().unwrap();
        assert_eq!(snap.sources[0].duration_flicks, 15 * FLICKS_PER_SECOND);
        engine.save_project(p.display().to_string()).unwrap();
        let after = project::read_committed(&p).unwrap();
        assert_eq!(after.checkpoints.len(), 1);
        assert!(!after.checkpoints[0].complete);
        assert!(after.checkpoints[0].pieces.is_empty());
        assert!(after.conversation["reviews"].get(&sid_str).is_none());
        let prots = after.conversation["protections"].as_array().unwrap();
        assert_eq!(prots.len(), 1);
        assert_eq!(prots[0]["id"], "user-demo");
    }

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn p1_9_legacy_139_140_captions_passages_and_reviews_survive_open_save_reopen_with_uncertain_ownership()
 {
    let root = std::env::temp_dir().join(format!("p1-9-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&root).unwrap();
    let pkg = root.join("Legacy139.ugli");

    let s = source(0, 15 * FLICKS_PER_SECOND);
    let mut proj_init = Project::new("Legacy139".into(), "natural".into());
    proj_init.add_source(s.clone()).unwrap();
    let mut d = Document::empty(proj_init);
    let src_id = s.id;
    let sid_str = src_id.as_uuid().to_string();
    // Seed 4 cuts + 5 words matching #139/#140 pending, resolved, and demo spans
    for (st_s, en_s) in [(0, 1), (2, 3), (4, 5), (7, 8)] {
        let mut c = cut(
            &s,
            st_s * FLICKS_PER_SECOND,
            en_s * FLICKS_PER_SECOND,
            CutReason::Retake,
        );
        c.activate_default();
        d.cuts.add(c).unwrap();
    }
    for (i, txt) in [
        "PendingV1",
        "PendingV2",
        "ResolvedV1",
        "ResolvedV2",
        "DemoWord",
    ]
    .into_iter()
    .enumerate()
    {
        let st = (i as i64 * 2 + 1) * FLICKS_PER_SECOND;
        d.words.push(Word::new(
            txt.into(),
            range(st, st + FLICKS_PER_SECOND / 2),
            src_id,
            PieceAddress {
                source_order: 0,
                index: 0,
            },
        ));
    }
    d.sentences
        .push(ugli_core::model::word::Sentence::from_words(1, &d.words, 0, d.words.len()).unwrap());
    d.conversation = json!({"messages": []});
    project::save(&pkg, &d).unwrap();

    // Inject authentic #139/#140 `passages` (one pending, one resolved) and `cutReviews` into `captions.json`!
    let snap_dir = current(&pkg);
    let cap_path = snap_dir.join("captions.json");
    let mut cap_json: Value = serde_json::from_slice(&fs::read(&cap_path).unwrap()).unwrap();
    cap_json["data"]["passages"] = json!({
        "legacy-pending": {
            "source": sid_str,
            "attempts": [
                {"start": FLICKS_PER_SECOND, "end": FLICKS_PER_SECOND + FLICKS_PER_SECOND / 2},
                {"start": 3 * FLICKS_PER_SECOND, "end": 3 * FLICKS_PER_SECOND + FLICKS_PER_SECOND / 2}
            ],
            "keeper": 1,
            "reason": "Two alternative openings",
            "confident": false,
            "userDecided": false,
            "restored": false
        },
        "legacy-resolved": {
            "source": sid_str,
            "attempts": [
                {"start": 5 * FLICKS_PER_SECOND, "end": 5 * FLICKS_PER_SECOND + FLICKS_PER_SECOND / 2},
                {"start": 7 * FLICKS_PER_SECOND, "end": 7 * FLICKS_PER_SECOND + FLICKS_PER_SECOND / 2}
            ],
            "keeper": 0,
            "reason": "Creator kept first take in #140",
            "confident": true,
            "userDecided": true,
            "restored": false
        }
    });
    cap_json["data"]["cutReviews"] = json!({
        (&sid_str): {
            "transcript": "retakes-v4-legacy",
            "completed": 1,
            "total": 1,
            "demonstrations": [[4, 4]],
            "editorial_outline": "Legacy walkthrough outline"
        }
    });
    fs::write(&cap_path, serde_json::to_vec(&cap_json).unwrap()).unwrap();

    // Open -> Save -> Reopen!
    let loaded1 = project::load(&pkg).unwrap();
    project::save(&pkg, &loaded1.document).unwrap();
    let reopened = project::load(&pkg).unwrap().document;
    assert_eq!(reopened.cuts.all().count(), 4);

    let passages = reopened.conversation["passages"]
        .as_object()
        .expect("canonical conversation.passages must exist after resave");
    assert_eq!(
        passages.len(),
        2,
        "both pending and resolved #139/#140 passages must survive resave"
    );
    assert_eq!(passages["legacy-pending"]["choice"], "pending");
    assert_eq!(passages["legacy-pending"]["ownershipUncertain"], false);
    assert_eq!(passages["legacy-resolved"]["choice"], "keep_v1");
    assert_eq!(passages["legacy-resolved"]["userDecided"], true);
    assert_eq!(
        passages["legacy-resolved"]["ownershipUncertain"], true,
        "resolved #139/#140 passage without delta history must record explicit uncertain ownership"
    );
    assert!(
        reopened.conversation["reviews"].get(&sid_str).is_some(),
        "legacy cutReviews record must survive resave in canonical conversation.reviews"
    );

    // Switching the resolved legacy passage with uncertain ownership must fail safely with a conflict rather than guessing cut ownership,
    // whereas resolving the pending legacy passage must succeed cleanly!
    let mut working = reopened.clone();
    let rules = ugli_core::rules::Rules::default();
    let silences = std::collections::BTreeMap::new();
    let switch_uncertain = ugli_core::captions::planner::resolve_passage_choice(
        &mut working,
        "legacy-resolved",
        "keep_v2",
        &silences,
        Some(&rules),
    );
    assert!(
        switch_uncertain.is_err(),
        "switching a legacy resolved passage with uncertain ownership must fail safely"
    );
    ugli_core::captions::planner::resolve_passage_choice(
        &mut working,
        "legacy-pending",
        "keep_v2",
        &silences,
        Some(&rules),
    )
    .unwrap();
    assert_eq!(
        working.conversation["passages"]["legacy-pending"]["choice"],
        "keep_v2"
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn d44_canvas_resolution_framing_persistence_relink_reorder_and_legacy_reopen() {
    use ugli_core::model::{
        project::ProjectCanvas,
        source::{FramingMode, SourceFraming},
    };

    let mut proj = Project::with_canvas(
        "VerticalDemo".into(),
        "natural".into(),
        ProjectCanvas::MatchFirstVideo,
    );
    let mut s1 = source(0, 10 * FLICKS_PER_SECOND);
    s1.width = 1920;
    s1.height = 886;
    s1.display_width = 886;
    s1.display_height = 1920;
    s1.rotation_degrees = 90;
    proj.add_source(s1.clone()).unwrap();
    assert_eq!(proj.canvas, ProjectCanvas::Vertical9x16);

    let mut s2 = source(1, 10 * FLICKS_PER_SECOND);
    s2.path = std::env::temp_dir().join("landscape-2.mov");
    proj.add_source(s2.clone()).unwrap();
    proj.reorder_sources(&[s2.id, s1.id]).unwrap();
    assert_eq!(proj.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(proj.sources()[0].id, s2.id);

    let custom_framing = SourceFraming {
        mode: FramingMode::Fill,
        offset_x: -0.35,
        offset_y: 0.2,
        rotation_override: 90,
    };
    proj.set_source_framing(s1.id, custom_framing.clone())
        .unwrap();
    let pkg = package();
    let doc = Document::empty(proj.clone());
    project::save(&pkg, &doc).unwrap();
    let reopened = project::load(&pkg).unwrap().document;
    assert_eq!(reopened.project.canvas, ProjectCanvas::Vertical9x16);
    let reopened_s1 = reopened
        .project
        .sources()
        .iter()
        .find(|s| s.id == s1.id)
        .unwrap();
    assert_eq!(reopened_s1.framing, custom_framing);
    assert_eq!(reopened_s1.effective_display_size(), (1920, 886));

    let mut relinked_proj = reopened.project.clone();
    let expected = relinked_proj
        .sources()
        .iter()
        .find(|s| s.id == s1.id)
        .unwrap()
        .clone();
    let mut replacement = expected.clone();
    replacement.path = std::env::temp_dir().join("relinked-phone.mov");
    replacement.framing = SourceFraming::default();
    relinked_proj.relink_source(&expected, replacement).unwrap();
    let after_relink = relinked_proj
        .sources()
        .iter()
        .find(|s| s.id == s1.id)
        .unwrap();
    assert_eq!(after_relink.framing, custom_framing);

    let legacy_pkg = package();
    let mut legacy_proj = Project::new("Legacy".into(), "natural".into());
    legacy_proj
        .add_source(source(0, 5 * FLICKS_PER_SECOND))
        .unwrap();
    project::save(&legacy_pkg, &Document::empty(legacy_proj)).unwrap();
    let cur: serde_json::Value =
        serde_json::from_slice(&fs::read(legacy_pkg.join("CURRENT")).unwrap()).unwrap();
    let gen_id = cur["generation"].as_str().unwrap();
    let proj_path = legacy_pkg
        .join("snapshots")
        .join(gen_id)
        .join("project.json");
    let mut pj: serde_json::Value = serde_json::from_slice(&fs::read(&proj_path).unwrap()).unwrap();
    pj["data"]["project"]
        .as_object_mut()
        .unwrap()
        .remove("canvas");
    let src_obj = pj["data"]["project"]["sources"][0].as_object_mut().unwrap();
    for key in [
        "display_width",
        "display_height",
        "rotation_degrees",
        "mirrored",
        "pixel_aspect_num",
        "pixel_aspect_den",
        "is_hdr",
        "orientation_warning",
        "framing",
    ] {
        src_obj.remove(key);
    }
    fs::write(&proj_path, serde_json::to_vec(&pj).unwrap()).unwrap();
    let legacy_loaded = project::load(&legacy_pkg).unwrap().document;
    assert_eq!(legacy_loaded.project.canvas, ProjectCanvas::Legacy);
    assert_eq!(legacy_loaded.project.sources()[0].display_width, 1920);
    assert_eq!(legacy_loaded.project.sources()[0].display_height, 1080);
    assert_eq!(
        legacy_loaded.project.sources()[0].framing,
        SourceFraming::default()
    );
}

#[test]
fn d44_engine_canvas_and_framing_undo_redo_preserve_cuts_and_excluded_first_source() {
    use std::sync::Arc;
    use ugli_core::{
        engine::Engine,
        events::{EngineEventBatch, EngineListener},
        model::{
            project::ProjectCanvas,
            source::{FramingMode, SourceFraming},
        },
    };
    struct Noop;
    impl EngineListener for Noop {
        fn on_event(&self, _: EngineEventBatch) {}
    }

    let pkg = package();
    let mut proj = Project::with_canvas(
        "UndoCanvas".into(),
        "natural".into(),
        ProjectCanvas::Landscape16x9,
    );
    let s1 = source(0, 8 * FLICKS_PER_SECOND);
    let mut s2 = source(1, 8 * FLICKS_PER_SECOND);
    s2.path = std::env::temp_dir().join("second-clip.mov");
    proj.add_source(s1.clone()).unwrap();
    proj.add_source(s2.clone()).unwrap();
    let doc = Document::empty(proj);
    project::save(&pkg, &doc).unwrap();

    let engine = Engine::open_project(
        "/tmp".into(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(Noop),
    )
    .unwrap();

    engine
        .set_take_included(s1.id.as_uuid().to_string(), false)
        .unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Landscape16x9
    );

    engine
        .set_project_canvas(ProjectCanvas::Vertical9x16)
        .unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Vertical9x16
    );
    engine.undo_review(false).unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Landscape16x9
    );
    engine.undo_review(true).unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.canvas,
        ProjectCanvas::Vertical9x16
    );

    let fill = SourceFraming {
        mode: FramingMode::Fill,
        offset_x: 0.4,
        offset_y: -0.25,
        rotation_override: 270,
    };
    engine
        .set_source_framing(s2.id.as_uuid().to_string(), fill.clone())
        .unwrap();
    assert_eq!(engine.snapshot().unwrap().sources[1].framing, fill);
    engine.undo_review(false).unwrap();
    assert_eq!(
        engine.snapshot().unwrap().sources[1].framing,
        SourceFraming::default()
    );
    engine.undo_review(true).unwrap();
    assert_eq!(engine.snapshot().unwrap().sources[1].framing, fill);
}

#[test]
fn authored_text_round_trips_with_a_forward_read_only_envelope() {
    use ugli_core::model::timed_text::{TextAlignment, TextFamily, TimedText, TimedTextStyle};
    let path = package();
    let mut d = doc();
    let envelope = || -> Value {
        serde_json::from_slice(&fs::read(current(&path).join("project.json")).unwrap()).unwrap()
    };
    project::save(&path, &d).unwrap();
    assert_eq!(envelope()["format_version"], 1);
    assert!(envelope()["data"]["project"].get("timed_texts").is_none());
    let label = TimedText {
        id: uuid::Uuid::now_v7().to_string(),
        source_id: d.project.sources()[0].id.as_uuid().to_string(),
        instance_id: None,
        start_flicks: FLICKS_PER_SECOND,
        end_flicks: 4 * FLICKS_PER_SECOND,
        text: "⌘, മലയാളം\nمرحبا {x} \\n".into(),
        x: 0.05,
        y: 0.08,
        width: 0.45,
        style: TimedTextStyle {
            family: TextFamily::Mono,
            weight: 700,
            size: 65.0,
            foreground_rgb: 0xffd581,
            alignment: TextAlignment::Left,
            background_opacity: 0.8,
            ..TimedTextStyle::default()
        },
        label: None,
        behind_subject: false,
        ..TimedText::default()
    };
    d.project.timed_texts.push(label.clone());
    project::save(&path, &d).unwrap();
    assert_eq!(envelope()["format_version"], 3);
    let opened = project::load(&path).unwrap();
    assert!(!opened.read_only);
    assert_eq!(
        opened.document.project.timed_texts,
        std::slice::from_ref(&label)
    );
    d.project.timed_texts.push(label);
    assert!(project::save(&path, &d).is_err());
    d.project.timed_texts.remove(1);
    d.project.timed_texts[0].end_flicks = i64::MAX;
    assert!(d.validate().is_err());
    d.project.timed_texts.clear();
    project::save(&path, &d).unwrap();
    assert_eq!(envelope()["format_version"], 1);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
