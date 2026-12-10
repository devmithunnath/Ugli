//! Stateless `undo` / `redo` cursor over 32-deep `revisionHistory` and Windows NTFS-safe
//! concurrent `CURRENT` snapshot read/rename stress verification (`LITE-11`).

use serde_json::json;
use std::{
    fs,
    io::{Error, ErrorKind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use ugli_core::{
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::{self, Document},
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{
        ToolContext,
        context::{MAX_REVISION_SNAPSHOTS, undo_redo_state},
        execute_with_context,
    },
};
use uuid::Uuid;

fn build_fixture_doc() -> (Document, SourceId) {
    let mut project = Project::with_canvas(
        "LITE-11 Stateless Undo".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let sid = SourceId::new();
    let duration = Time(20 * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: std::env::temp_dir().join("lite11-source.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 4096,
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 1080,
        height: 1920,
        display_width: 1080,
        display_height: 1920,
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
    project.add_source(src).unwrap();
    (Document::empty(project), sid)
}

#[test]
fn stateless_multi_step_undo_redo_persists_across_saved_ugli_packages_and_truncates_on_fork() {
    let dir = std::env::temp_dir().join(format!("ugli-lite11-undo-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let pkg = dir.join("StatelessUndo.ugli");

    let (mut doc, sid) = build_fixture_doc();
    let sid_str = sid.as_uuid().to_string();
    project::save(&pkg, &doc).unwrap();

    let ctx = ToolContext {
        project_path: Some(pkg.as_path()),
        ..ToolContext::default()
    };

    // Initial baseline has nothing to undo or redo
    assert!(!undo_redo_state(&doc).can_undo);
    assert!(!undo_redo_state(&doc).can_redo);
    assert!(
        execute_with_context(&mut doc, 0, "undo", &json!({}), &ctx).is_err(),
        "undo on baseline must return conflict without mutating"
    );

    // Edit 1 (rev 0 -> 1): cut [1000ms..3000ms]
    execute_with_context(
        &mut doc,
        0,
        "cut_by_time",
        &json!({ "sourceId": sid_str, "startMs": 1000, "endMs": 3000, "approve": true }),
        &ctx,
    )
    .unwrap();
    doc.captions.agent_revision = 1;
    project::save(&pkg, &doc).unwrap();

    // Reload fresh Document (simulating a brand-new stateless MCP invocation)
    let mut doc = project::read_committed(&pkg).unwrap();
    assert_eq!(doc.cuts.all().count(), 1);

    // Edit 2 (rev 1 -> 2): insert timed text via apply_text_template
    execute_with_context(
        &mut doc,
        1,
        "apply_text_template",
        &json!({
            "templateId": "pulp_highlight_pill",
            "sourceId": sid_str,
            "startMs": 4000,
            "endMs": 7000,
            "text": "Ship 10x Faster"
        }),
        &ctx,
    )
    .unwrap();
    doc.captions.agent_revision = 2;
    project::save(&pkg, &doc).unwrap();

    // Reload and apply Edit 3 (rev 2 -> 3): speed segment 1.5x
    let mut doc = project::read_committed(&pkg).unwrap();
    assert_eq!(doc.project.timed_texts.len(), 1);
    execute_with_context(
        &mut doc,
        2,
        "set_clip_speed",
        &json!({
            "sourceId": sid_str,
            "startMs": 8000,
            "endMs": 12000,
            "rate": 1.5
        }),
        &ctx,
    )
    .unwrap();
    doc.captions.agent_revision = 3;
    project::save(&pkg, &doc).unwrap();

    // Reload and verify Undo/Redo state at tip (3 edits in history -> 4 snapshots [0,1,2,3])
    let mut doc = project::read_committed(&pkg).unwrap();
    let st = undo_redo_state(&doc);
    assert!(st.can_undo);
    assert!(!st.can_redo);
    assert_eq!(st.history_len, 4);
    assert_eq!(doc.project.speed_segments.len(), 1);

    // Stale expectedRevision must reject cleanly with zero state mutation
    let snapshot_before_stale = doc.clone();
    assert!(
        execute_with_context(
            &mut doc,
            3,
            "undo",
            &json!({ "expectedRevision": 99 }),
            &ctx
        )
        .is_err()
    );
    assert_eq!(doc.project, snapshot_before_stale.project);

    // Undo #1 (rev 3 -> 4): removes speed segment, keeps timed text & cut
    let u1 = execute_with_context(&mut doc, 3, "undo", &json!({ "expectedRevision": 3 }), &ctx)
        .expect("undo #1");
    assert_eq!(u1.payload["canUndo"], true);
    assert_eq!(u1.payload["canRedo"], true);
    assert!(doc.project.speed_segments.is_empty());
    assert_eq!(doc.project.timed_texts.len(), 1);
    assert_eq!(doc.cuts.all().count(), 1);
    doc.captions.agent_revision = 4;
    project::save(&pkg, &doc).unwrap();

    // Undo #2 across fresh reload (rev 4 -> 5): removes timed text, keeps cut
    let mut doc = project::read_committed(&pkg).unwrap();
    let u2 = execute_with_context(&mut doc, 4, "undo", &json!({}), &ctx).expect("undo #2");
    assert_eq!(u2.payload["canUndo"], true);
    assert_eq!(u2.payload["canRedo"], true);
    assert!(doc.project.timed_texts.is_empty());
    assert_eq!(doc.cuts.all().count(), 1);
    doc.captions.agent_revision = 5;
    project::save(&pkg, &doc).unwrap();

    // Undo #3 across fresh reload (rev 5 -> 6): removes cut -> back to baseline!
    let mut doc = project::read_committed(&pkg).unwrap();
    let u3 = execute_with_context(&mut doc, 5, "undo", &json!({}), &ctx).expect("undo #3");
    assert_eq!(u3.payload["canUndo"], false);
    assert_eq!(u3.payload["canRedo"], true);
    assert_eq!(doc.cuts.all().count(), 0);
    doc.captions.agent_revision = 6;
    project::save(&pkg, &doc).unwrap();

    // Undo #4 at baseline fails cleanly without mutating
    let mut doc = project::read_committed(&pkg).unwrap();
    assert!(execute_with_context(&mut doc, 6, "undo", &json!({}), &ctx).is_err());

    // Redo #1 (rev 6 -> 7): restores cut
    let r1 = execute_with_context(&mut doc, 6, "redo", &json!({ "expectedRevision": 6 }), &ctx)
        .expect("redo #1");
    assert_eq!(r1.payload["canUndo"], true);
    assert_eq!(r1.payload["canRedo"], true);
    assert_eq!(doc.cuts.all().count(), 1);
    assert!(doc.project.timed_texts.is_empty());
    doc.captions.agent_revision = 7;
    project::save(&pkg, &doc).unwrap();

    // Redo #2 (rev 7 -> 8): restores timed text
    let mut doc = project::read_committed(&pkg).unwrap();
    execute_with_context(&mut doc, 7, "redo", &json!({}), &ctx).expect("redo #2");
    assert_eq!(doc.project.timed_texts.len(), 1);
    assert!(doc.project.speed_segments.is_empty());

    // Divergent forward edit at cursor=2 (while speed_segment is on redo tail): add_zoom
    // Must truncate the undone speed_segment redo branch so canRedo becomes false!
    execute_with_context(
        &mut doc,
        8,
        "add_zoom",
        &json!({
            "sourceId": sid_str,
            "startMs": 5000,
            "endMs": 8000,
            "scale": 1.25,
            "focusX": 0.5,
            "focusY": 0.45
        }),
        &ctx,
    )
    .expect("divergent add_zoom");
    let st_after_fork = undo_redo_state(&doc);
    assert!(st_after_fork.can_undo);
    assert!(!st_after_fork.can_redo);
    assert!(execute_with_context(&mut doc, 9, "redo", &json!({}), &ctx).is_err());

    // Undo after fork steps back to timed_text (zoom removed), and Redo brings zoom back!
    execute_with_context(&mut doc, 9, "undo", &json!({}), &ctx).unwrap();
    assert!(doc.project.zoom_sections.is_empty());
    assert_eq!(doc.project.timed_texts.len(), 1);
    execute_with_context(&mut doc, 10, "redo", &json!({}), &ctx).unwrap();
    assert_eq!(doc.project.zoom_sections.len(), 1);

    // Out-of-band manual Studio edit without bumping revision (`tip.revision == before_revision`):
    // Next tool edit must capture the manual edit before mutating so `undo` preserves it!
    let tip_rev = 9u64;
    doc.project.voice_polish.enabled = true;
    execute_with_context(
        &mut doc,
        tip_rev,
        "set_clip_speed",
        &json!({
            "sourceId": sid_str,
            "startMs": 12000,
            "endMs": 15000,
            "rate": 1.25
        }),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.project.speed_segments.len(), 1);
    execute_with_context(&mut doc, tip_rev + 1, "undo", &json!({}), &ctx).unwrap();
    assert!(doc.project.speed_segments.is_empty());
    assert!(
        doc.project.voice_polish.enabled,
        "out-of-band manual edit must be preserved on undo"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn revision_history_caps_at_32_snapshots_and_exposes_clean_mcp_schemas() {
    let (mut doc, sid) = build_fixture_doc();
    let sid_str = sid.as_uuid().to_string();
    let ctx = ToolContext::default();

    for i in 0..38u64 {
        let start = (i * 200) % 15_000;
        execute_with_context(
            &mut doc,
            i,
            "apply_text_template",
            &json!({
                "templateId": "pulp_highlight_pill",
                "sourceId": sid_str,
                "startMs": start,
                "endMs": start + 500,
                "text": format!("Line {i}")
            }),
            &ctx,
        )
        .unwrap();
    }
    let st = undo_redo_state(&doc);
    assert_eq!(st.history_len, MAX_REVISION_SNAPSHOTS);
    assert_eq!(st.cursor_index, MAX_REVISION_SNAPSHOTS - 1);
    assert!(st.can_undo);
    assert!(!st.can_redo);

    let mcp_tools = ugli_core::agent_server::mcp_tools();
    for tool_name in ["undo", "redo"] {
        let spec = mcp_tools
            .iter()
            .find(|t| t["name"] == tool_name)
            .expect("tool must exist in mcp_tools()");
        assert!(
            spec["inputSchema"]["properties"]
                .get("expectedRevision")
                .is_some()
        );
    }
    let compact_tools = ugli_core::agent_server::mcp_tools_for_profile(
        ugli_core::agent_server::McpProfile::Compact,
    );
    let compact_undo = compact_tools
        .iter()
        .find(|t| t["name"] == "undo_redo")
        .expect("undo_redo must exist in compact profile");
    assert!(
        compact_undo["inputSchema"]["properties"]
            .get("expectedRevision")
            .is_some()
    );
    assert_eq!(
        ugli_core::settings::agent_loop::plain_english_step_label("undo", &json!({}), None),
        "Undid last edit"
    );
    assert_eq!(
        ugli_core::settings::agent_loop::plain_english_step_label("redo", &json!({}), None),
        "Redid edit"
    );
}

#[test]
fn ntfs_transient_conflict_classifier_and_concurrent_reader_writer_stress() {
    // 1. Verify Windows NTFS error-code classification
    assert!(project::is_transient_ntfs_conflict(&Error::new(
        ErrorKind::PermissionDenied,
        "access denied"
    )));
    assert!(project::is_transient_ntfs_conflict(&Error::new(
        ErrorKind::WouldBlock,
        "would block"
    )));
    assert!(project::is_transient_ntfs_conflict(
        &Error::from_raw_os_error(5)
    )); // ERROR_ACCESS_DENIED
    assert!(project::is_transient_ntfs_conflict(
        &Error::from_raw_os_error(32)
    )); // ERROR_SHARING_VIOLATION
    assert!(project::is_transient_ntfs_conflict(
        &Error::from_raw_os_error(33)
    )); // ERROR_LOCK_VIOLATION
    assert!(!project::is_transient_ntfs_conflict(&Error::new(
        ErrorKind::InvalidData,
        "corrupt json"
    )));

    // 2. Concurrent writer + 6 lock-free readers hammering CURRENT swaps simultaneously
    let dir = std::env::temp_dir().join(format!("ugli-lite11-ntfs-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let pkg = Arc::new(dir.join("ConcurrentStress.ugli"));

    let (mut doc, _sid) = build_fixture_doc();
    project::save(&pkg, &doc).unwrap();

    let done = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..6 {
        let pkg_cl = Arc::clone(&pkg);
        let done_cl = Arc::clone(&done);
        readers.push(thread::spawn(move || {
            let mut last_seen_rev = 0u64;
            let mut reads = 0usize;
            while !done_cl.load(Ordering::Acquire) {
                let snap = project::read_committed(&pkg_cl)
                    .expect("lock-free read_committed must never tear or fail during CURRENT swap");
                assert!(
                    snap.captions.agent_revision >= last_seen_rev,
                    "observed non-monotonic revision {} < {}",
                    snap.captions.agent_revision,
                    last_seen_rev
                );
                last_seen_rev = snap.captions.agent_revision;
                reads += 1;
            }
            reads
        }));
    }

    for rev in 1..=25u64 {
        doc.captions.agent_revision = rev;
        doc.project.voice_polish.enabled = rev % 2 == 1;
        project::save(&pkg, &doc).expect("concurrent save must succeed");
    }
    done.store(true, Ordering::Release);

    let mut total_reads = 0usize;
    for handle in readers {
        total_reads += handle.join().expect("reader thread must not panic");
    }
    assert!(total_reads > 0);
    let final_doc = project::read_committed(&pkg).unwrap();
    assert_eq!(final_doc.captions.agent_revision, 25);

    let _ = fs::remove_dir_all(&dir);
}
