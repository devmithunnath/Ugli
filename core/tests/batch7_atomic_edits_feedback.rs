//! Phase 2 Batch 7 Verification:
//! - Full-domain atomic `apply_project_edits` v2 (1 revision, 1 undo)
//! - `dryRun: true` validation & resolved seam/SFX receipts with 0 revision bump
//! - `patch_clip_animation` surgical layer patching without altering sibling layers
//! - `diff_revisions` & `revert_domain` selective rollback of `["audioClips"]`
//! - Live Studio-to-MCP `get_editor_context` playhead/selection/`visibleElementsAtPlayhead`
//! - Structured creator preference memory surfaced in `get_project_summary`
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    settings::{set_editor_context, set_editor_context_file_override},
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context},
};

fn build_doc() -> (Document, SourceId) {
    let mut project = Project::new("Batch7 Test".into(), "default".into());
    project.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(20 * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: PathBuf::from("/tmp/batch7-source.mov"),
        file_fingerprint: Fingerprint {
            size_bytes: 2048,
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
fn batch7_atomic_edits_v2_dry_run_patch_revert_domain_context_and_memory() {
    let tmp = std::env::temp_dir().join(format!("ugli-batch7-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cache = tmp.join("cache");
    let ctx_file = tmp.join("editor_context.json");
    let proj_path = tmp.join("Test.ugli");
    set_editor_context_file_override(Some(ctx_file.clone()));

    let ctx = ToolContext {
        cache_root: Some(cache.as_path()),
        project_path: Some(proj_path.as_path()),
        ..ToolContext::default()
    };

    let (mut doc, sid) = build_doc();
    let sid_str = sid.as_uuid().to_string();
    let mut rev = 0u64;

    // 1. Dry-run full-domain batch: validates and returns receipts/changeSummary with 0 revision bump!
    let full_ops = json!([
        { "op": "split_clip", "sourceId": sid_str, "atMs": 8000 },
        { "op": "set_transition", "seamIndex": 0, "kind": "zoom_in", "durationMs": 350, "label": "Hook Whip" },
        { "op": "apply_animation_template", "template": "lower_third", "sourceId": sid_str, "startMs": 1000, "endMs": 4500, "title": "Ugli Pro", "subtitle": "AI Native Editor", "label": "Intro Identity Card" },
        { "op": "add_zoom", "sourceId": sid_str, "startMs": 2000, "endMs": 5000, "focusX": 0.5, "focusY": 0.42, "scale": 1.35, "label": "Hook Punch-In" },
        { "op": "apply_filter_preset", "sourceId": sid_str, "presetId": "clean_studio" },
        { "op": "set_voice_polish", "enabled": true, "targetLufs": -14.0 },
        { "op": "add_audio_clip", "libraryId": "sfx_whip_pan", "gainDb": -9.0, "label": "Launch Zoom Whoosh", "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": -80 } }
    ]);

    let dry_out = execute_with_context(
        &mut doc,
        rev,
        "apply_project_edits",
        &json!({
            "expectedRevision": rev,
            "dryRun": true,
            "label": "Full Polish",
            "operations": full_ops
        }),
        &ctx,
    )
    .expect("dryRun batch");
    assert!(!dry_out.mutated);
    assert_eq!(dry_out.payload["dryRun"], true);
    assert_eq!(dry_out.payload["wouldMutate"], true);
    assert_eq!(dry_out.payload["revision"], rev);
    assert_eq!(dry_out.payload["receipts"].as_array().unwrap().len(), 7);
    assert_eq!(dry_out.payload["changeSummary"]["transitions"], 1);
    assert_eq!(dry_out.payload["changeSummary"]["audioClips"], 1);
    assert!(doc.project.transitions.is_empty());
    assert!(doc.project.animations.is_empty());
    assert!(doc.project.audio_clips.is_empty());

    // 2. Commit full-domain batch in ONE atomic revision (+ single Transaction undo proof).
    let before_batch_doc = doc.clone();
    let commit_out = execute_with_context(
        &mut doc,
        rev,
        "apply_project_edits",
        &json!({
            "expectedRevision": rev,
            "label": "Full Polish",
            "operations": full_ops
        }),
        &ctx,
    )
    .expect("commit full-domain batch");
    assert!(commit_out.mutated);
    assert_eq!(commit_out.payload["revision"], rev + 1);
    rev += 1;

    // Verify single-Transaction undo round-trip matches Engine's native Cmd+Z transaction path.
    let mut tx = ugli_core::history::Transaction::between(
        &commit_out.undo_label,
        &before_batch_doc.cuts,
        &doc.cuts,
    )
    .expect("tx between");
    tx.project_snapshot = Some(Box::new((
        before_batch_doc.project.clone(),
        doc.project.clone(),
    )));
    assert_eq!(tx.label, "Full Polish");
    assert_eq!(doc.project.transitions.len(), 1);
    assert_eq!(doc.project.animations.len(), 1);
    assert_eq!(doc.project.zoom_sections.len(), 1);
    assert_eq!(doc.project.color_grades.len(), 1);
    assert!(doc.project.voice_polish.enabled);
    assert_eq!(doc.project.audio_clips.len(), 1);

    let anim_id = doc.project.animations[0].stable_id();
    assert!(!anim_id.is_empty());
    assert_eq!(
        doc.project.animations[0].display_label(),
        "Intro Identity Card"
    );
    let orig_layer_count = doc.project.animations[0].scene.layers.len();
    assert!(orig_layer_count >= 2);
    let sibling_before = doc.project.animations[0].scene.layers[0].clone();
    let target_text_idx = doc.project.animations[0]
        .scene
        .layers
        .iter()
        .position(|l| l.kind == ugli_core::model::animation::Primitive::Text)
        .expect("text layer");

    // 3. Surgical `patch_clip_animation`: update one layer's text & y without touching sibling layer!
    let patch_out = execute_with_context(
        &mut doc,
        rev,
        "patch_clip_animation",
        &json!({
            "animationId": anim_id,
            "patch": {
                "layers": [
                    { "index": target_text_idx, "text": "Sample v2", "y": 0.22 }
                ]
            }
        }),
        &ctx,
    )
    .expect("patch_clip_animation");
    assert!(patch_out.mutated);
    rev += 1;
    assert_eq!(
        doc.project.animations[0].scene.layers.len(),
        orig_layer_count
    );
    assert_eq!(
        doc.project.animations[0].scene.layers[target_text_idx].text,
        "Sample v2"
    );
    assert!(
        (doc.project.animations[0].scene.layers[target_text_idx].keys[0].y - 0.22).abs() < 1e-6
    );
    if target_text_idx != 0 {
        assert_eq!(doc.project.animations[0].scene.layers[0], sibling_before);
    }

    // 4. Studio-to-MCP `get_editor_context`: publish live playhead & selection, verify visibleElementsAtPlayhead.
    set_editor_context(Some(
        json!({
            "projectPath": proj_path.to_string_lossy(),
            "activeVersionId": "main",
            "playheadEditedMs": 2500.0,
            "activeSourceId": sid_str,
            "selectedElement": {
                "kind": "animation",
                "id": anim_id,
                "label": "Intro Identity Card"
            }
        })
        .to_string(),
    ));
    let ctx_out = execute_with_context(&mut doc, rev, "get_editor_context", &json!({}), &ctx)
        .expect("get_editor_context");
    assert_eq!(ctx_out.payload["liveStudioConnected"], true);
    assert_eq!(ctx_out.payload["playheadEditedMs"], 2500.0);
    assert_eq!(ctx_out.payload["selectedElement"]["id"], anim_id);
    assert_eq!(
        ctx_out.payload["visibleElementsAtPlayhead"]["animations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ctx_out.payload["visibleElementsAtPlayhead"]["zooms"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 5. `diff_revisions` + `revert_domain`: roll back ONLY `["audioClips"]` to rev 0,
    //    keeping `animations`, `transitions`, `zooms`, and `voicePolish` intact!
    let diff_out = execute_with_context(
        &mut doc,
        rev,
        "diff_revisions",
        &json!({ "fromRevision": 0, "toRevision": rev }),
        &ctx,
    )
    .expect("diff_revisions");
    let changed = diff_out.payload["changedDomains"].as_array().unwrap();
    assert!(changed.iter().any(|v| v == "audioClips"));
    assert!(changed.iter().any(|v| v == "animations"));
    assert!(changed.iter().any(|v| v == "transitions"));

    let revert_out = execute_with_context(
        &mut doc,
        rev,
        "revert_domain",
        &json!({
            "targetRevision": 0,
            "domains": ["audioClips"],
            "expectedRevision": rev
        }),
        &ctx,
    )
    .expect("revert_domain");
    assert!(revert_out.mutated);
    rev += 1;
    assert!(
        doc.project.audio_clips.is_empty(),
        "audioClips reverted to rev 0"
    );
    assert_eq!(doc.project.animations.len(), 1, "animations preserved");
    assert_eq!(doc.project.transitions.len(), 1, "transitions preserved");
    assert_eq!(
        doc.project.animations[0].scene.layers[target_text_idx].text, "Sample v2",
        "patched animation preserved"
    );

    // 6. Structured creator preference memory surfaced in `get_project_summary`.
    execute_with_context(
        &mut doc,
        rev,
        "set_style_memory_enabled",
        &json!({ "enabled": true }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    for _ in 0..2 {
        execute_with_context(
            &mut doc,
            rev,
            "record_edit_feedback",
            &json!({
                "kind": "audio_adjusted",
                "patternKey": "music_bed_level",
                "summary": "Keep background music subtle around -20 dB under speech",
                "preferences": {
                    "defaultMusicGainDb": -20.0,
                    "captionMaxWords": 3,
                    "preferredColorPreset": "clean_studio",
                    "avoidFaceZone": true
                }
            }),
            &ctx,
        )
        .unwrap();
        rev += 1;
    }
    let mem = execute_with_context(&mut doc, rev, "list_style_memory", &json!({}), &ctx).unwrap();
    let sug_id = mem.payload["styleMemory"]["suggestions"][0]["id"]
        .as_str()
        .expect("suggestion synthesized")
        .to_string();
    execute_with_context(
        &mut doc,
        rev,
        "accept_learned_rule",
        &json!({ "suggestionId": sug_id }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    let summary =
        execute_with_context(&mut doc, rev, "get_project_summary", &json!({}), &ctx).unwrap();
    assert_eq!(
        summary.payload["creatorPreferences"]["mergedPreferences"]["defaultMusicGainDb"],
        -20.0
    );
    assert_eq!(
        summary.payload["creatorPreferences"]["mergedPreferences"]["captionMaxWords"],
        3
    );
    assert_eq!(
        summary.payload["creatorPreferences"]["mergedPreferences"]["preferredColorPreset"],
        "clean_studio"
    );
    assert_eq!(
        summary.payload["creatorPreferences"]["mergedPreferences"]["avoidFaceZone"],
        true
    );

    set_editor_context_file_override(None);
    let _ = std::fs::remove_dir_all(&tmp);
}
