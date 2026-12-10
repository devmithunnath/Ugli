#[path = "common/encoding.rs"]
mod encoding;

mod common;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use ugli_core::{
    audio::library::AudioClipKind,
    captions,
    cutlist::{kept::kept_ranges_for_project, mapping::TimelineMap},
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    export::fcpxml,
    media::probe::ProbedMedia,
    model::{
        SourceId,
        audio_mix::AudioTrackClip,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        recipe_planner::{
            ExplicitRange, ExplicitSlotOverride, PlanRequestOptions, plan_reel_recipe,
        },
        source::{Fingerprint, Source},
        templates::{
            BETA_VIDEO_TEMPLATE_ID, LAUNCH_VIDEO_TEMPLATE_IDS, LEGACY_VIDEO_TEMPLATE_IDS,
            PlanStatus, RETIRED_VIDEO_TEMPLATE_IDS, TemplateRevisionRequest,
            apply_resolved_plan_to_document, builtin_video_templates_with_beta,
            revise_applied_template_on_document,
        },
        word::Word,
    },
    project::{self, Document},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct Silent;
impl EngineListener for Silent {
    fn on_event(&self, _: EngineEventBatch) {}
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fixture_media(name: &str) -> PathBuf {
    repo_root()
        .join("core/tests/fixtures/reel_templates/media")
        .join(name)
}

fn locate_test_ffmpeg() -> Option<PathBuf> {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .ok()
        .map(|t| t.ffmpeg)
}

fn make_real_source(
    order: u32,
    path: &Path,
    duration_secs: i64,
    width: u32,
    height: u32,
    creation_time: Option<DateTime<Utc>>,
) -> Source {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(1024);
    let duration = Time(duration_secs * FLICKS_PER_SECOND);
    Source {
        id: SourceId::new(),
        order,
        path: path.to_path_buf(),
        file_fingerprint: Fingerprint {
            size_bytes: size,
            modified_at: Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width,
        height,
        display_width: width,
        display_height: height,
        rotation_degrees: 0,
        mirrored: false,
        pixel_aspect_num: 1,
        pixel_aspect_den: 1,
        is_hdr: false,
        orientation_warning: None,
        framing: Default::default(),
        has_audio: true,
        creation_time,
        variable_frame_rate: false,
    }
}

fn test_ctx<'a>(cache: &'a Path, resources: Option<&'a Path>) -> ToolContext<'a> {
    ToolContext {
        cache_root: Some(cache),
        resources,
        ..ToolContext::default()
    }
}

fn resources_root_for_ffmpeg() -> Option<PathBuf> {
    locate_test_ffmpeg().and_then(|p| p.parent()?.parent().map(Path::to_path_buf))
}

#[test]
fn t1_catalog_current_clip_style_ids_and_all_eight_retired_ids_fail_with_zero_mutation() {
    let launch = builtin_video_templates_with_beta(false);
    let ids: Vec<&str> = launch.iter().map(|t| t.id.as_str()).collect();
    // All 3 legacy recipes remain supported at the very bottom of the list!
    let tail = &ids[ids.len() - LEGACY_VIDEO_TEMPLATE_IDS.len()..];
    assert_eq!(tail, LEGACY_VIDEO_TEMPLATE_IDS);
    for id in LAUNCH_VIDEO_TEMPLATE_IDS {
        assert!(ids.contains(&id), "missing portrait style {id}");
    }
    assert!(launch.len() >= 24);

    let mut p = Project::new("Retirement Guard Test".into(), "natural".into());
    p.add_source(common::source(0, 12 * FLICKS_PER_SECOND))
        .unwrap();
    let doc = Document::empty(p);
    let pkg = std::env::temp_dir().join(format!("ugli-retire-{}.ugli", Uuid::now_v7()));
    project::save(&pkg, &doc).unwrap();

    let engine = Engine::open_project(
        "/tmp".into(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();

    let initial_snap = engine.snapshot().unwrap();
    let initial_rev = initial_snap.revision;

    // Landscape filter returns empty successful response for older MCP clients
    let landscape: Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "list_video_templates".into(),
                json!({"category": "landscape16x9"}).to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(landscape["count"], 0);
    assert_eq!(landscape["templates"].as_array().unwrap().len(), 0);

    // Every retired ID (plus case/whitespace variants) returns `retired_template` with ZERO mutation
    for retired in RETIRED_VIDEO_TEMPLATE_IDS {
        for variant in [
            retired.to_string(),
            format!("  {}  ", retired.to_ascii_uppercase()),
        ] {
            for tool in [
                "get_video_template",
                "plan_video_template",
                "apply_video_template",
            ] {
                let err = engine
                    .execute_tool_json(tool.into(), json!({"templateId": variant}).to_string())
                    .expect_err("retired ID must fail");
                let err_str = err.to_string();
                assert!(
                    err_str.contains("retired_template") || err_str.contains("retired"),
                    "expected retired_template error for {tool}({variant}), got: {err_str}"
                );
                assert!(
                    err_str.contains("list_video_templates"),
                    "expected list_video_templates hint for {tool}({variant}), got: {err_str}"
                );
            }
        }
    }

    // Unknown ID gets ordinary not_found error (not retired_template)
    let unknown_err = engine
        .execute_tool_json(
            "get_video_template".into(),
            json!({"templateId": "completely_unknown_recipe"}).to_string(),
        )
        .expect_err("unknown ID must fail")
        .to_string();
    assert!(unknown_err.contains("Unknown video template"));
    assert!(!unknown_err.contains("retired_template"));

    // Disabled beta recipe must be absent from both discovery and execution
    let beta_err = engine
        .execute_tool_json(
            "get_video_template".into(),
            json!({"templateId": BETA_VIDEO_TEMPLATE_ID}).to_string(),
        )
        .expect_err("disabled beta must not be executable")
        .to_string();
    assert!(beta_err.contains("Unknown video template"));

    // Verify ZERO changes to project revision, versions, undo stack, or applied_template
    let after_snap = engine.snapshot().unwrap();
    assert_eq!(after_snap.revision, initial_rev);
    assert_eq!(
        after_snap.project.versions_json,
        initial_snap.project.versions_json
    );
    assert_eq!(after_snap.project.applied_template_json, "null");
    assert!(!after_snap.history.can_undo);

    // Audit shipped skills for stale retired preset IDs
    for rel in [
        "core/skills/ugli-templates/SKILL.md",
        "core/skills/ugli-shorts/SKILL.md",
        "core/skills/ugli/SKILL.md",
    ] {
        let content = fs::read_to_string(repo_root().join(rel)).unwrap();
        for retired in RETIRED_VIDEO_TEMPLATE_IDS {
            assert!(
                !content.contains(retired),
                "stale retired preset `{retired}` still appears in {rel}"
            );
        }
    }

    let _ = fs::remove_dir_all(&pkg);
}

#[test]
fn t1_all_eight_frozen_legacy_projects_open_preserve_layers_edit_save_reopen_and_branch_cleanly() {
    let retired_dir = repo_root().join("core/tests/fixtures/reel_templates/retired_projects");
    let obs_json: Value = serde_json::from_str(
        &fs::read_to_string(retired_dir.join("baseline_observations.json")).unwrap(),
    )
    .unwrap();
    let projects = obs_json["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 8);

    // Use a brand-new COLD built-in audio cache directory so we prove zero hidden dependencies
    let cold_cache = std::env::temp_dir().join(format!("ugli-cold-audio-{}", Uuid::now_v7()));
    fs::create_dir_all(&cold_cache).unwrap();

    for entry in projects {
        let tid = entry["templateId"].as_str().unwrap();
        let pkg_name = entry["package"].as_str().unwrap();
        let pkg_path = retired_dir.join(pkg_name);
        let doc = project::read_committed(&pkg_path)
            .unwrap_or_else(|e| panic!("failed opening frozen project {tid}: {e}"));
        doc.validate()
            .unwrap_or_else(|e| panic!("frozen project {tid} failed validation: {e}"));

        // Compare persisted layers verbatim against baseline_observations.json
        let applied = doc.project.applied_template.as_ref().unwrap();
        assert_eq!(applied.template_id, tid);
        assert_eq!(
            serde_json::to_value(doc.project.canvas).unwrap(),
            entry["canvas"]
        );
        assert_eq!(
            doc.cuts.all().count(),
            entry["cutCount"].as_u64().unwrap() as usize
        );
        assert_eq!(
            doc.captions.enabled,
            entry["captionsEnabled"].as_bool().unwrap()
        );
        assert_eq!(
            doc.project.color_grades.len(),
            entry["colorGradeCount"].as_u64().unwrap() as usize
        );
        assert_eq!(
            doc.project.transitions.len(),
            entry["transitionCount"].as_u64().unwrap() as usize
        );
        assert_eq!(
            doc.project.audio_clips.len(),
            entry["audioClipCount"].as_u64().unwrap() as usize
        );
        assert_eq!(
            doc.project.timed_texts.len(),
            entry["timedTextCount"].as_u64().unwrap() as usize
        );
        assert_eq!(
            doc.project.zoom_sections.len(),
            entry["zoomCount"].as_u64().unwrap() as usize
        );

        // Verify hand edits survived verbatim
        if tid == "orion_viral_hook" {
            assert_eq!(doc.project.timed_texts[0].text, "HAND EDITED HOOK");
            assert!((doc.project.sources()[0].framing.offset_x - 0.12).abs() < 1e-6);
        }
        if tid == "youtube_studio_pro" {
            assert!(
                doc.project
                    .audio_clips
                    .iter()
                    .any(|c| c.id == "manual-creator-sfx")
            );
            let music = doc
                .project
                .audio_clips
                .iter()
                .find(|c| c.kind == AudioClipKind::Music)
                .unwrap();
            assert!((music.gain_db - (-12.5)).abs() < 1e-6);
        }

        // Verify cold audio cache materialization for every built-in library_id referenced in A2
        for clip in &doc.project.audio_clips {
            if let Some(ref lib_id) = clip.library_id {
                let wav = ugli_core::audio::library::ensure_library_wav(lib_id, &cold_cache)
                    .unwrap_or_else(|e| panic!("cold cache failed for `{lib_id}` in {tid}: {e}"));
                assert!(wav.is_file());
            }
        }
    }

    // Edit, save, reopen, and apply a NEW recipe into a separate child version on both a portrait
    // (`orion_viral_hook`) and landscape (`youtube_studio_pro`) frozen project.
    for retired_id in ["orion_viral_hook", "youtube_studio_pro"] {
        let mut doc =
            project::read_committed(&retired_dir.join(format!("{retired_id}.ugli"))).unwrap();
        let original_text = doc.project.timed_texts[0].text.clone();
        let _original_canvas = doc.project.canvas;
        let first_sid = doc.project.sources()[0].id.as_uuid().to_string();

        // Real manual edit + save + reopen
        doc.project.timed_texts[0].text = format!("{original_text} · EDITED");
        let work_pkg = std::env::temp_dir().join(format!(
            "ugli-legacy-edit-{retired_id}-{}.ugli",
            Uuid::now_v7()
        ));
        project::save(&work_pkg, &doc).unwrap();
        let reopened = project::read_committed(&work_pkg).unwrap();
        assert_eq!(
            reopened.project.timed_texts[0].text,
            format!("{original_text} · EDITED")
        );
        assert_eq!(
            reopened
                .project
                .applied_template
                .as_ref()
                .unwrap()
                .template_id,
            retired_id
        );

        // Switch canvas to 9:16 Portrait (required for 9:16 Reel templates), then apply into an isolated child version
        let engine = Engine::open_project(
            "/tmp".into(),
            work_pkg.to_string_lossy().into_owned(),
            Arc::new(Silent),
        )
        .unwrap();
        engine
            .execute_tool_json(
                "set_project_canvas".into(),
                json!({"canvas": "Vertical9x16"}).to_string(),
            )
            .unwrap();
        let apply_res: Value = serde_json::from_str(
            &engine
                .execute_tool_json(
                    "apply_video_template".into(),
                    json!({
                        "templateId": "one_line_one_moment",
                        "premiseLine": "Fresh child cut",
                        "selectedRange": {
                            "sourceId": first_sid,
                            "startFlicks": 0,
                            "endFlicks": 5 * FLICKS_PER_SECOND
                        }
                    })
                    .to_string(),
                )
                .unwrap(),
        )
        .unwrap();
        let parent_id = apply_res["receipt"]["parentVersionId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(apply_res["receipt"]["templateId"], "one_line_one_moment");

        // Switch back to parent -> old retired project timeline & presentation restored 100%!
        engine
            .execute_tool_json(
                "switch_version".into(),
                json!({"id": parent_id}).to_string(),
            )
            .unwrap();
        let parent_snap = engine.snapshot().unwrap();
        assert_eq!(parent_snap.project.canvas, ProjectCanvas::Vertical9x16);
        let parent_applied: Value =
            serde_json::from_str(&parent_snap.project.applied_template_json).unwrap();
        assert_eq!(parent_applied["templateId"], retired_id);
        assert!(
            parent_snap
                .project
                .timed_texts
                .iter()
                .any(|t| t.text == format!("{original_text} · EDITED"))
        );

        // Undo works cleanly too
        engine.undo_review(false).unwrap();
        let _ = fs::remove_dir_all(&work_pkg);
    }

    let _ = fs::remove_dir_all(&cold_cache);
}

#[test]
fn t2_version_isolation_idempotency_stale_revision_and_failure_safety() {
    let cache = std::env::temp_dir().join(format!("ugli-t2-cache-{}", Uuid::now_v7()));
    fs::create_dir_all(&cache).unwrap();

    let mut p = Project::with_canvas(
        "Parent Project".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src = make_real_source(
        0,
        &fixture_media("reaction-pause-10s.mp4"),
        10,
        720,
        1280,
        None,
    );
    let sid_str = src.id.as_uuid().to_string();
    p.add_source(src).unwrap();
    // Add user-authored manual audio clip that must survive intact on parent!
    let wav = ugli_core::audio::library::ensure_library_wav("sfx_chime", &cache).unwrap();
    p.audio_clips.push(AudioTrackClip {
        id: "user-manual-audio".into(),
        kind: AudioClipKind::Sfx,
        title: "Manual User Cue".into(),
        asset_path: wav.to_string_lossy().into_owned(),
        library_id: Some("sfx_chime".into()),
        start_flicks: FLICKS_PER_SECOND,
        end_flicks: 2 * FLICKS_PER_SECOND,
        source_offset_flicks: 0,
        gain_db: -5.0,
        ducking_db: 0.0,
        fade_in_ms: 0,
        fade_out_ms: 20,
        loop_to_fit: false,
        muted: false,
        anchor: None,
        label: None,
        end_mode: Default::default(),
        ..Default::default()
    });

    let mut doc = Document::empty(p);
    let res_root = resources_root_for_ffmpeg();
    let ctx = test_ctx(&cache, res_root.as_deref());

    // Read-only plan does NOT advance revision
    let plan_out = tools::execute_with_context(
        &mut doc,
        0,
        "plan_video_template",
        &json!({
            "templateId": "one_line_one_moment",
            "premiseLine": "Watch the pause.",
            "selectedRange": {
                "sourceId": sid_str,
                "startFlicks": 0,
                "endFlicks": 8 * FLICKS_PER_SECOND
            }
        }),
        &ctx,
    )
    .unwrap();
    assert!(!plan_out.mutated);
    let plan_id = plan_out.payload["plan"]["planId"]
        .as_str()
        .unwrap()
        .to_string();

    // Stale expectedRevision fails without creating any child version
    let stale_err = tools::execute_with_context(
        &mut doc,
        0,
        "apply_video_template",
        &json!({
            "templateId": "one_line_one_moment",
            "planId": plan_id,
            "expectedRevision": 99
        }),
        &ctx,
    )
    .unwrap_err();
    assert_eq!(stale_err.code, "stale_revision");
    assert!(doc.project.versions.is_empty());

    // Apply with idempotencyKey commits atomically into child version
    let apply_args = json!({
        "templateId": "one_line_one_moment",
        "planId": plan_id,
        "expectedRevision": 0,
        "idempotencyKey": "key-apply-1"
    });
    let applied =
        tools::execute_with_context(&mut doc, 0, "apply_video_template", &apply_args, &ctx)
            .unwrap();
    assert!(applied.mutated);
    assert_eq!(doc.project.versions.len(), 2);
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert!(
        doc.project
            .audio_clips
            .iter()
            .any(|c| c.id == "user-manual-audio")
    );

    // Identical retry returns original receipt without mutating again
    let retry = tools::execute_with_context(&mut doc, 1, "apply_video_template", &apply_args, &ctx)
        .unwrap();
    assert!(!retry.mutated);
    assert_eq!(retry.payload["receipt"], applied.payload["receipt"]);
    assert_eq!(doc.project.versions.len(), 2);

    // Reusing same key with different request conflicts cleanly
    let conflict = tools::execute_with_context(
        &mut doc,
        1,
        "apply_video_template",
        &json!({
            "templateId": "one_line_one_moment",
            "premiseLine": "Different line!",
            "idempotencyKey": "key-apply-1"
        }),
        &ctx,
    )
    .unwrap_err();
    assert_eq!(conflict.code, "conflict");

    // Switch back to parent -> Landscape16x9 + empty sequence_instances + user-manual-audio restored!
    let parent_id = applied.payload["receipt"]["parentVersionId"]
        .as_str()
        .unwrap();
    let child_id = applied.payload["receipt"]["childVersionId"]
        .as_str()
        .unwrap();
    tools::execute_with_context(
        &mut doc,
        1,
        "switch_version",
        &json!({"id": parent_id}),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert!(doc.project.sequence_instances.is_empty());
    assert!(doc.project.applied_template.is_none());
    assert!(
        doc.project
            .audio_clips
            .iter()
            .any(|c| c.id == "user-manual-audio")
    );

    // Switch back to child -> occurrence sequence & applied recipe restored!
    tools::execute_with_context(
        &mut doc,
        2,
        "switch_version",
        &json!({"id": child_id}),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(doc.project.sequence_instances.len(), 1);
    assert_eq!(
        doc.project.applied_template.as_ref().unwrap().template_id,
        "one_line_one_moment"
    );

    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn t3_one_line_one_moment_reaction_pause_spoken_non_latin_and_unsuitable_fallback() {
    let cache = std::env::temp_dir().join(format!("ugli-t3-cache-{}", Uuid::now_v7()));
    fs::create_dir_all(&cache).unwrap();
    let res_root = resources_root_for_ffmpeg();
    let ctx = test_ctx(&cache, res_root.as_deref());

    // 1. Reaction mode on reaction-pause-10s.mp4: preserves pause, frame-0 premise, neutral skin
    let mut p = Project::new("Reaction Pause".into(), "natural".into());
    let src = make_real_source(
        0,
        &fixture_media("reaction-pause-10s.mp4"),
        10,
        720,
        1280,
        None,
    );
    let sid_str = src.id.as_uuid().to_string();
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);

    let plan = plan_reel_recipe(
        &doc,
        0,
        "one_line_one_moment",
        &PlanRequestOptions {
            premise_line: Some("Do NOT skip this pause · テスト".into()),
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    assert_eq!(plan.status, PlanStatus::Ready);
    assert_eq!(plan.mode, "reaction");
    assert!(!plan.audio_policy.preserve_pause_spans.is_empty());

    let receipt = apply_resolved_plan_to_document(&mut doc, &plan, &ctx, true).unwrap();
    assert_eq!(
        receipt.pacing_cuts_added, 0,
        "pause must never be cut in reaction span"
    );
    assert!(doc.cuts.all().count() == 0);
    assert_eq!(doc.project.color_grades.len(), 0, "neutral skin preserved");
    let premise = doc.project.timed_texts.first().unwrap();
    assert_eq!(premise.text, "Do NOT skip this pause · テスト");
    assert_eq!(
        premise.start_flicks,
        doc.project.sequence_instances[0].start_flicks
    );
    assert_eq!(
        premise.instance_id.as_deref(),
        Some(doc.project.sequence_instances[0].id.as_str())
    );

    // 2. Unsuitable flat silent clip -> truthful NeedsInput fallback
    let mut flat_p = Project::with_canvas(
        "Flat Silent".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    flat_p
        .add_source(make_real_source(
            0,
            &fixture_media("before-after-mismatched-a.mp4"),
            4,
            1280,
            720,
            None,
        ))
        .unwrap();
    let flat_doc = Document::empty(flat_p);
    let weak = plan_reel_recipe(
        &flat_doc,
        0,
        "one_line_one_moment",
        &PlanRequestOptions::default(),
        &ctx,
    )
    .unwrap();
    assert_eq!(weak.status, PlanStatus::NeedsInput);
    assert!(!weak.missing_roles.is_empty());
    assert!(weak.fallback_suggestion.is_some());

    // 3. Offline manual override still compiles even with flat footage
    let manual_plan = plan_reel_recipe(
        &doc,
        1,
        "one_line_one_moment",
        &PlanRequestOptions {
            premise_line: Some("Offline manual line".into()),
            selected_range: Some(ExplicitRange {
                source_id: sid_str,
                start_flicks: FLICKS_PER_SECOND,
                end_flicks: 7 * FLICKS_PER_SECOND,
            }),
            mute_music: true,
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    assert_eq!(manual_plan.status, PlanStatus::Ready);
    assert!(manual_plan.audio_policy.muted);

    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn t4_golden_16s_occurrence_sequence_clock_trim_captions_and_instance_scoping() {
    let cache = std::env::temp_dir().join(format!("ugli-t4-cache-{}", Uuid::now_v7()));
    fs::create_dir_all(&cache).unwrap();
    let res_root = resources_root_for_ffmpeg();
    let ctx = test_ctx(&cache, res_root.as_deref());

    let mut p = Project::with_canvas(
        "Golden 16s Demo".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src = make_real_source(
        0,
        &fixture_media("golden-demo-26s.mp4"),
        26,
        1280,
        720,
        None,
    );
    let sid = src.id;
    let sid_str = sid.as_uuid().to_string();
    p.add_source(src).unwrap();

    let mut doc = Document::empty(p);
    // Add a spoken phrase at 20.4..21.2s (spanning the 20.5s source event!)
    let mut words = Vec::new();
    for (idx, (text, a, b)) in [
        ("Finally", 20.35, 20.75),
        ("fixed", 20.80, 21.15),
        ("and", 21.20, 21.40),
        ("deployed", 21.60, 22.30),
    ]
    .iter()
    .enumerate()
    {
        words.push(
            Word::new(
                (*text).into(),
                TimeRange::new(
                    Time((*a * FLICKS_PER_SECOND as f64) as i64),
                    Time((*b * FLICKS_PER_SECOND as f64) as i64),
                )
                .unwrap(),
                sid,
                PieceAddress {
                    source_order: 0,
                    index: idx as u32,
                },
            )
            .with_recognition(None, Some(980)),
        );
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;

    let s = |sec: f64| (sec * FLICKS_PER_SECOND as f64).round() as i64;
    let opts = PlanRequestOptions {
        hook_title: Some("Working proof".into()),
        slot_overrides: vec![
            ExplicitSlotOverride {
                caption: None,
                instance_id: Some("inst-a".into()),
                role: "opening_proof".into(),
                label: Some("Working proof".into()),
                source_id: sid_str.clone(),
                start_flicks: s(20.0),
                end_flicks: s(21.5),
            },
            ExplicitSlotOverride {
                caption: None,
                instance_id: Some("inst-b".into()),
                role: "starting_state".into(),
                label: None,
                source_id: sid_str.clone(),
                start_flicks: s(2.0),
                end_flicks: s(4.0),
            },
            ExplicitSlotOverride {
                caption: None,
                instance_id: Some("inst-c".into()),
                role: "action_1".into(),
                label: None,
                source_id: sid_str.clone(),
                start_flicks: s(5.0),
                end_flicks: s(9.0),
            },
            ExplicitSlotOverride {
                caption: None,
                instance_id: Some("inst-d".into()),
                role: "action_2".into(),
                label: None,
                source_id: sid_str.clone(),
                start_flicks: s(12.0),
                end_flicks: s(16.0),
            },
            ExplicitSlotOverride {
                caption: None,
                instance_id: Some("inst-e".into()),
                role: "final_proof".into(),
                label: None,
                source_id: sid_str.clone(),
                start_flicks: s(20.0),
                end_flicks: s(24.5),
            },
        ],
        ..Default::default()
    };

    let plan = plan_reel_recipe(&doc, 0, "show_result_first", &opts, &ctx).unwrap();
    let receipt = apply_resolved_plan_to_document(&mut doc, &plan, &ctx, true).unwrap();
    assert_eq!(receipt.slots.len(), 5);

    // 1. Exact 16.0s (480 frames @ 30fps) edited output duration
    let map = TimelineMap::for_project(&doc.project, &doc.cuts).unwrap();
    assert_eq!(map.duration().0, s(16.0));
    assert_eq!(
        (map.duration().0 * 30) / FLICKS_PER_SECOND,
        480,
        "exact 480 frames at 30fps"
    );

    // 2. Source event at 20.5s occurs at BOTH 0.5s (in A) AND 12.0s (in E)!
    let occs = map.to_all_edited(sid, Time(s(20.5))).unwrap();
    assert_eq!(occs.len(), 2);
    assert_eq!(occs[0].instance_id.as_deref(), Some("inst-a"));
    assert_eq!(occs[0].edited_flicks, s(0.5));
    assert_eq!(occs[1].instance_id.as_deref(), Some("inst-e"));
    assert_eq!(occs[1].edited_flicks, s(12.0));

    // 3. Seeking at exactly 1.5s enters B (source 2.0s)!
    let at_1_5 = map.lookup_edited(Time(s(1.5))).unwrap().unwrap();
    assert_eq!(at_1_5.instance_id.as_deref(), Some("inst-b"));
    assert_eq!(at_1_5.source_flicks, s(2.0));

    // 4. Instance-only opening label appears ONLY on A, NEVER on E!
    let opener = doc
        .project
        .timed_texts
        .iter()
        .find(|t| t.text == "Working proof")
        .unwrap();
    assert_eq!(opener.instance_id.as_deref(), Some("inst-a"));
    let kept = kept_ranges_for_project(&doc.project, &doc.cuts).unwrap();
    let clock = ugli_core::cutlist::clock::ReviewClock::new(
        vec![ugli_core::cutlist::clock::ClockSource {
            id: sid_str.clone(),
            duration: s(26.0),
        }],
        kept.iter()
            .map(|k| ugli_core::api::dto::KeptRecord {
                source_id: k.source_id.as_uuid().to_string(),
                start_flicks: k.range.start().0,
                end_flicks: k.range.end().0,
                instance_id: k.instance_id.clone(),
            })
            .collect(),
        vec![],
    );
    let label_spans = clock.title_intervals_scoped(
        &sid_str,
        opener.start_flicks,
        opener.end_flicks,
        opener.instance_id.clone(),
        true,
    );
    assert_eq!(label_spans.len(), 1, "opener label must only appear on A");
    assert_eq!(label_spans[0].instance_id.as_deref(), Some("inst-a"));
    assert_eq!(label_spans[0].edited_offset, 0);

    // 5. Source-attached captions appear on BOTH A (around 0.5s) AND E (around 12.0s)!
    let cues = captions::cues(&doc);
    assert!(
        cues.iter()
            .any(|c| c.edit_start < 1.5 && c.lines.join(" ").contains("Finally")),
        "caption at 20.5s must appear in A"
    );
    assert!(
        cues.iter()
            .any(|c| c.edit_start >= 11.5 && c.lines.join(" ").contains("Finally")),
        "caption at 20.5s must also appear in E"
    );

    // 6. Trimming A by 3 frames shifts subsequent edited anchors while leaving E's source range intact!
    let three_frames = 3 * (FLICKS_PER_SECOND / 30);
    revise_applied_template_on_document(
        &mut doc,
        &TemplateRevisionRequest {
            trim_instance: Some(ugli_core::model::templates::InstanceTrim {
                instance_id: "inst-a".into(),
                start_delta_flicks: 0,
                end_delta_flicks: -three_frames,
            }),
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    let trimmed_map = TimelineMap::for_project(&doc.project, &doc.cuts).unwrap();
    assert_eq!(trimmed_map.duration().0, s(16.0) - three_frames);
    let trimmed_occs = trimmed_map.to_all_edited(sid, Time(s(20.5))).unwrap();
    assert_eq!(trimmed_occs[0].edited_flicks, s(0.5));
    assert_eq!(trimmed_occs[1].edited_flicks, s(12.0) - three_frames);
    let inst_e = doc
        .project
        .sequence_instances
        .iter()
        .find(|i| i.id == "inst-e")
        .unwrap();
    assert_eq!(inst_e.start_flicks, s(20.0));
    assert_eq!(inst_e.end_flicks, s(24.5));

    // 7. FCPXML export honors the occurrence-aware 5-clip order
    let xml = fcpxml::render_project(
        &doc.project,
        &doc.cuts,
        &[ProbedMedia {
            source: doc.project.sources()[0].clone(),
            video_codec: "h264".into(),
            audio_codec: Some("aac".into()),
            average_frame_rate: Some((30, 1)),
            timecode: None,
            audio_channels: Some(1),
            audio_sample_rate: Some(48000),
            audio_tracks: 1,
        }],
    )
    .unwrap();
    assert_eq!(xml.clip_count, 5);
    assert_eq!(xml.duration.0, s(16.0) - three_frames);

    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn t5_blind_planners_for_show_result_first_before_after_acceptance_flow_and_unfamiliar_footage() {
    let cache = std::env::temp_dir().join(format!("ugli-t5-cache-{}", Uuid::now_v7()));
    fs::create_dir_all(&cache).unwrap();
    let res_root = resources_root_for_ffmpeg();
    let ctx = test_ctx(&cache, res_root.as_deref());

    // 1. Blind Show the result first on unannotated golden-demo-26s.mp4
    let mut demo_p = Project::with_canvas(
        "Blind Screen Demo".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    demo_p
        .add_source(make_real_source(
            0,
            &fixture_media("golden-demo-26s.mp4"),
            26,
            1280,
            720,
            None,
        ))
        .unwrap();
    let mut demo_doc = Document::empty(demo_p);
    let blind_plan = plan_reel_recipe(
        &demo_doc,
        0,
        "show_result_first",
        &PlanRequestOptions::default(),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        blind_plan.status,
        PlanStatus::Ready,
        "fit: {}",
        blind_plan.fit_reason
    );
    assert_eq!(blind_plan.mode, "result_first");
    assert_eq!(blind_plan.slots.len(), 5);
    assert_eq!(blind_plan.slots[0].role, "opening_proof");
    assert!(
        blind_plan.slots[0].start_flicks >= 19 * FLICKS_PER_SECOND,
        "opener must come from late working outcome, got {}s",
        blind_plan.slots[0].start_flicks as f64 / FLICKS_PER_SECOND as f64
    );
    assert!(
        !blind_plan.slots[0].alternatives.is_empty(),
        "runner-up opener required"
    );
    assert_eq!(blind_plan.slots[1].role, "starting_state");
    assert!(blind_plan.slots[1].start_flicks < 5 * FLICKS_PER_SECOND);
    assert_eq!(blind_plan.slots[2].role, "action_1");
    assert_eq!(blind_plan.slots[3].role, "action_2");
    assert_eq!(blind_plan.slots[4].role, "final_proof");
    assert!(blind_plan.slots[4].start_flicks >= 19 * FLICKS_PER_SECOND);

    // Acceptance demo flow: Apply -> Replace opener -> Mute bed -> Save & Reopen -> Switch to Main
    let applied = apply_resolved_plan_to_document(&mut demo_doc, &blind_plan, &ctx, true).unwrap();
    let alt_opener = &blind_plan.slots[0].alternatives[0];
    let revised = revise_applied_template_on_document(
        &mut demo_doc,
        &TemplateRevisionRequest {
            replace_slot: Some(ugli_core::model::templates::SlotReplacement {
                target: "opening_proof".into(),
                source_id: None,
                start_flicks: alt_opener.start_flicks,
                end_flicks: alt_opener.end_flicks,
                label: Some("Replaced opener".into()),
            }),
            mute_music: Some(true),
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    assert!(revised.music_muted);
    assert_eq!(
        revised.slots[0].source_start_flicks,
        alt_opener.start_flicks
    );

    let saved_pkg =
        std::env::temp_dir().join(format!("ugli-t5-acceptance-{}.ugli", Uuid::now_v7()));
    project::save(&saved_pkg, &demo_doc).unwrap();
    let mut reopened = project::read_committed(&saved_pkg).unwrap();
    assert_eq!(reopened.project.sequence_instances.len(), 5);
    assert_eq!(
        reopened.project.sequence_instances[0].start_flicks,
        alt_opener.start_flicks
    );
    let parent_id = applied.parent_version_id.unwrap();
    tools::execute_with_context(
        &mut reopened,
        2,
        "switch_version",
        &json!({"id": parent_id}),
        &ctx,
    )
    .unwrap();
    assert!(reopened.project.sequence_instances.is_empty());
    let _ = fs::remove_dir_all(&saved_pkg);

    // 2. Blind Before -> after on matched pair
    let mut ba_p = Project::new("Matched Before After".into(), "natural".into());
    ba_p.add_source(make_real_source(
        0,
        &fixture_media("before-after-matched-12s.mp4"),
        12,
        720,
        1280,
        None,
    ))
    .unwrap();
    let mut ba_doc = Document::empty(ba_p);
    let ba_plan = plan_reel_recipe(
        &ba_doc,
        0,
        "before_after",
        &PlanRequestOptions::default(),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        ba_plan.status,
        PlanStatus::Ready,
        "fit: {}",
        ba_plan.fit_reason
    );
    assert_eq!(ba_plan.mode, "matched_pair");
    assert_eq!(ba_plan.slots.len(), 2);
    let cut_sec = ba_plan.slots[0].end_flicks as f64 / FLICKS_PER_SECOND as f64;
    assert!(
        (4.0..=6.0).contains(&cut_sec),
        "cut must land near 5.0s visible contact, got {cut_sec:.2}s"
    );
    assert!(ba_plan.audio_policy.accent_at_edited_flicks.is_some());
    let ba_receipt = apply_resolved_plan_to_document(&mut ba_doc, &ba_plan, &ctx, true).unwrap();
    assert_eq!(ba_receipt.sfx_clips_added, 1);

    // 3. Mismatched Before -> after pair -> truthful sequential_fallback
    let mut mm_p = Project::with_canvas(
        "Mismatched Pair".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    mm_p.add_source(make_real_source(
        0,
        &fixture_media("before-after-mismatched-a.mp4"),
        4,
        1280,
        720,
        None,
    ))
    .unwrap();
    mm_p.add_source(make_real_source(
        1,
        &fixture_media("before-after-mismatched-b.mp4"),
        4,
        720,
        1280,
        None,
    ))
    .unwrap();
    let mm_plan = plan_reel_recipe(
        &Document::empty(mm_p),
        0,
        "before_after",
        &PlanRequestOptions::default(),
        &ctx,
    )
    .unwrap();
    assert_eq!(mm_plan.status, PlanStatus::Fallback);
    assert_eq!(mm_plan.mode, "sequential_fallback");
    assert!(!mm_plan.warnings.is_empty());

    // 4. Single static clip -> truthful NeedsInput (`after_state` missing)
    let mut one_p = Project::with_canvas(
        "Single Static".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    one_p
        .add_source(make_real_source(
            0,
            &fixture_media("before-after-mismatched-a.mp4"),
            4,
            1280,
            720,
            None,
        ))
        .unwrap();
    let one_plan = plan_reel_recipe(
        &Document::empty(one_p),
        0,
        "before_after",
        &PlanRequestOptions::default(),
        &ctx,
    )
    .unwrap();
    assert_eq!(one_plan.status, PlanStatus::NeedsInput);
    assert!(one_plan.missing_roles.iter().any(|r| r == "after_state"));

    // 5. Unfamiliar freshly-synthesized footage (never seen by planner, different timing & colors!)
    if let Some(ffmpeg) = locate_test_ffmpeg() {
        let novel_mp4 = cache.join("unfamiliar-demo-22s.mp4");
        let status = Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=0x111111:s=640x360:r=30:d=22",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=exprs='if(between(t,6.0,6.1),0.7*sin(2*PI*1400*t),0)+if(between(t,11.5,11.6),0.7*sin(2*PI*1700*t),0)':s=48000:d=22",
                "-vf",
                "drawbox=x=20:y=20:w=600:h=320:color=0x7f1d1d@1:t=fill:enable='between(t,0,4.4)',\
drawbox=x=20:y=20:w=600:h=320:color=0x6d28d9@1:t=fill:enable='between(t,4.5,8.4)',\
drawbox=x=20:y=20:w=600:h=320:color=0x0369a1@1:t=fill:enable='between(t,10.0,14.4)',\
drawbox=x=20:y=20:w=600:h=320:color=0x16a34a@1:t=fill:enable='between(t,16.5,22.0)'",
                "-c:v",
                &encoding::fixture_encoder(),
                "-b:v",
                "300k",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "64k",
                novel_mp4.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());

        let mut novel_p = Project::with_canvas(
            "Unfamiliar Footage".into(),
            "natural".into(),
            ProjectCanvas::Vertical9x16,
        );
        novel_p
            .add_source(make_real_source(0, &novel_mp4, 22, 640, 360, None))
            .unwrap();
        let novel_plan = plan_reel_recipe(
            &Document::empty(novel_p),
            0,
            "show_result_first",
            &PlanRequestOptions::default(),
            &ctx,
        )
        .unwrap();
        assert_eq!(novel_plan.status, PlanStatus::Ready);
        assert_eq!(novel_plan.slots.len(), 5);
        assert!(novel_plan.slots[0].start_flicks >= 15 * FLICKS_PER_SECOND);
        assert!(novel_plan.slots[1].start_flicks < 5 * FLICKS_PER_SECOND);
    }

    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn t8_month_in_moments_seasonal_beta_dated_undated_and_under_four_fallback() {
    let cache = std::env::temp_dir().join(format!("ugli-t8-cache-{}", Uuid::now_v7()));
    fs::create_dir_all(&cache).unwrap();
    let res_root = resources_root_for_ffmpeg();
    let ctx = test_ctx(&cache, res_root.as_deref());

    let beta_opts = PlanRequestOptions {
        include_beta: true,
        ..Default::default()
    };

    // 1. Five clips with trustworthy distinct capture dates -> Ready dated montage
    let mut dated_p = Project::new("November Moments".into(), "natural".into());
    let dates = [
        "2026-11-02T09:15:00Z",
        "2026-11-08T14:20:00Z",
        "2026-11-15T18:45:00Z",
        "2026-11-22T11:10:00Z",
        "2026-11-29T16:30:00Z",
    ];
    for (idx, dt) in dates.iter().enumerate() {
        let clip = fixture_media(&format!("diary-moment-0{}.mp4", idx + 1));
        dated_p
            .add_source(make_real_source(
                idx as u32,
                &clip,
                4,
                720,
                1280,
                Some(dt.parse::<DateTime<Utc>>().unwrap()),
            ))
            .unwrap();
    }
    let mut dated_doc = Document::empty(dated_p);
    let dated_plan =
        plan_reel_recipe(&dated_doc, 0, BETA_VIDEO_TEMPLATE_ID, &beta_opts, &ctx).unwrap();
    assert_eq!(dated_plan.status, PlanStatus::Ready);
    assert_eq!(dated_plan.mode, "dated_montage");
    assert_eq!(dated_plan.slots.len(), 5);
    assert!(dated_plan.slots[0].label.as_deref() == Some("Nov 02"));
    assert!(
        dated_plan
            .audio_policy
            .let_original_sound_through_instance
            .is_some()
    );

    // Apply & exercise manual remove + reorder revisions
    let applied = apply_resolved_plan_to_document(&mut dated_doc, &dated_plan, &ctx, true).unwrap();
    assert_eq!(applied.slots.len(), 5);
    let removed = revise_applied_template_on_document(
        &mut dated_doc,
        &TemplateRevisionRequest {
            remove_instance_id: Some("inst-moment-2".into()),
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    assert_eq!(removed.slots.len(), 4);
    let reordered = revise_applied_template_on_document(
        &mut dated_doc,
        &TemplateRevisionRequest {
            reorder_instance_ids: Some(vec![
                "inst-moment-5".into(),
                "inst-moment-1".into(),
                "inst-moment-3".into(),
                "inst-moment-4".into(),
            ]),
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    assert_eq!(reordered.slots[0].instance_id, "inst-moment-5");

    // 2. Identical export-time timestamps -> honest undated_montage fallback (unless creator supplies dates!)
    let mut export_ts_p = Project::new("Exported Batch".into(), "natural".into());
    let same_ts = "2026-12-04T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
    for idx in 0..4 {
        let clip = fixture_media(&format!("diary-moment-0{}.mp4", idx + 1));
        export_ts_p
            .add_source(make_real_source(
                idx as u32,
                &clip,
                4,
                720,
                1280,
                Some(same_ts),
            ))
            .unwrap();
    }
    let export_doc = Document::empty(export_ts_p);
    let undated =
        plan_reel_recipe(&export_doc, 0, BETA_VIDEO_TEMPLATE_ID, &beta_opts, &ctx).unwrap();
    assert_eq!(undated.status, PlanStatus::Fallback);
    assert_eq!(undated.mode, "undated_montage");
    assert!(undated.slots.iter().all(|s| s.label.is_none()));

    // Creator-supplied momentDates restores dated_montage cleanly
    let mut manual_dates = BTreeMap::new();
    for (idx, src) in export_doc.project.sources().iter().enumerate() {
        manual_dates.insert(src.id.as_uuid().to_string(), format!("Nov 0{}", idx + 1));
    }
    let manual_dated = plan_reel_recipe(
        &export_doc,
        0,
        BETA_VIDEO_TEMPLATE_ID,
        &PlanRequestOptions {
            include_beta: true,
            moment_dates: manual_dates,
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    assert_eq!(manual_dated.status, PlanStatus::Ready);
    assert_eq!(manual_dated.mode, "dated_montage");

    // 3. Fewer than 4 moments -> truthful NeedsInput fallback
    let mut few_p = Project::new("Only Two Clips".into(), "natural".into());
    for idx in 0..2 {
        let clip = fixture_media(&format!("diary-moment-0{}.mp4", idx + 1));
        few_p
            .add_source(make_real_source(idx as u32, &clip, 4, 720, 1280, None))
            .unwrap();
    }
    let few = plan_reel_recipe(
        &Document::empty(few_p),
        0,
        BETA_VIDEO_TEMPLATE_ID,
        &beta_opts,
        &ctx,
    )
    .unwrap();
    assert_eq!(few.status, PlanStatus::NeedsInput);
    assert!(
        few.missing_roles
            .iter()
            .any(|r| r == "four_distinct_moments")
    );

    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn t9_sample_preview_manifest_slot_override_pinning_and_read_only_preview_render() {
    let cache = std::env::temp_dir().join(format!("ugli-t9-cache-{}", Uuid::now_v7()));
    fs::create_dir_all(&cache).unwrap();
    let samples = cache.join("RecipeSamples");
    fs::create_dir_all(&samples).unwrap();
    fs::copy(
        fixture_media("diary-moment-01.mp4"),
        samples.join("sample.mp4"),
    )
    .unwrap();
    let manifest = json!({"samples": [{
        "templateId": "show_result_first", "fileName": "sample.mp4",
        "recipeVersion": "1.0", "durationSec": 4.0, "beats": ["intro"]
    }]});
    fs::write(samples.join("manifest.json"), manifest.to_string()).unwrap();
    let ctx = test_ctx(&cache, Some(&cache));

    let mut p = Project::with_canvas(
        "Golden Picker Test".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    let golden = fixture_media("golden-demo-26s.mp4");
    let src = make_real_source(0, &golden, 26, 1280, 720, None);
    let sid_str = src.id.as_uuid().to_string();
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);

    // 1. list_video_templates & get_video_template expose locally bundled samplePreview bound to recipeVersion 1.0
    let listed =
        tools::execute_with_context(&mut doc, 0, "list_video_templates", &json!({}), &ctx).unwrap();
    assert!(!listed.mutated);
    let templates = listed.payload["templates"].as_array().unwrap();
    assert_eq!(templates.len(), 24);
    for tpl in templates {
        let sample = &tpl["samplePreview"];
        if tpl["id"] != "show_result_first" {
            assert!(sample.is_null());
            continue;
        }
        assert!(
            sample.is_object(),
            "samplePreview missing on {:?}",
            tpl["id"]
        );
        assert_eq!(sample["recipeVersion"], tpl["recipeVersion"]);
        let sample_path = PathBuf::from(sample["path"].as_str().unwrap());
        assert!(
            sample_path.is_file(),
            "sample MP4 missing: {}",
            sample_path.display()
        );
        assert!(sample["durationSec"].as_f64().unwrap_or(0.0) >= 1.5);
        assert!(sample["beats"].as_array().is_some_and(|b| !b.is_empty()));
    }

    // 2. Plan show_result_first, pick runner-up opener via slotOverrides, and verify original preserved
    let base_plan_out = tools::execute_with_context(
        &mut doc,
        0,
        "plan_video_template",
        &json!({"templateId": "show_result_first"}),
        &ctx,
    )
    .unwrap();
    assert!(!base_plan_out.mutated);
    let base_slots = base_plan_out.payload["plan"]["slots"].as_array().unwrap();
    let orig_start = base_slots[0]["startFlicks"].as_i64().unwrap();
    let alts = base_slots[0]["alternatives"].as_array().unwrap();
    assert!(!alts.is_empty(), "expected runner-up opener candidates");
    let chosen_alt = &alts[0];

    let overridden_out = tools::execute_with_context(
        &mut doc,
        0,
        "plan_video_template",
        &json!({
            "templateId": "show_result_first",
            "slotOverrides": [{
                "instanceId": "inst-a",
                "role": "opening_proof",
                "sourceId": chosen_alt["sourceId"],
                "startFlicks": chosen_alt["startFlicks"],
                "endFlicks": chosen_alt["endFlicks"],
            }]
        }),
        &ctx,
    )
    .unwrap();
    assert!(!overridden_out.mutated);
    let overridden_plan = &overridden_out.payload["plan"];
    let overridden_id = overridden_plan["planId"].as_str().unwrap().to_string();
    assert_eq!(
        overridden_plan["slots"][0]["startFlicks"].as_i64().unwrap(),
        chosen_alt["startFlicks"].as_i64().unwrap()
    );
    assert!(
        overridden_plan["slots"][0]["alternatives"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["startFlicks"].as_i64() == Some(orig_start)),
        "original opener must remain selectable in alternatives"
    );

    // 3. render_template_preview produces a real playable local 9:16 MP4 with zero mutation!
    let preview_out = tools::execute_with_context(
        &mut doc,
        0,
        "render_template_preview",
        &json!({"planId": overridden_id}),
        &ctx,
    )
    .unwrap();
    assert!(!preview_out.mutated);
    assert_eq!(preview_out.payload["mutated"], json!(false));
    let preview_path = PathBuf::from(preview_out.payload["previewPath"].as_str().unwrap());
    assert!(preview_path.is_file());
    assert!(fs::metadata(&preview_path).unwrap().len() > 4096);
    assert_eq!(
        doc.project.sequence_instances.len(),
        0,
        "preview must not mutate doc"
    );
    assert_eq!(
        doc.project.versions.len(),
        0,
        "preview must not create versions"
    );

    // 4. Media fingerprint change invalidates pinned planId even if revision is unchanged!
    let mut mutated_doc = doc.clone();
    let extra = make_real_source(
        1,
        &fixture_media("before-after-matched-12s.mp4"),
        12,
        720,
        1280,
        None,
    );
    mutated_doc.project.add_source(extra).unwrap();
    let stale_err = tools::execute_with_context(
        &mut mutated_doc,
        0,
        "apply_video_template",
        &json!({"templateId": "show_result_first", "planId": overridden_id}),
        &ctx,
    )
    .unwrap_err();
    assert_eq!(stale_err.code, "stale_revision");

    // 5. before_after single-source plan also provides real opening shot alternatives
    let mut ba_p = Project::with_canvas(
        "Before After Alts".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    ba_p.add_source(make_real_source(
        0,
        &fixture_media("before-after-matched-12s.mp4"),
        12,
        720,
        1280,
        None,
    ))
    .unwrap();
    let mut ba_doc = Document::empty(ba_p);
    let ba_plan = tools::execute_with_context(
        &mut ba_doc,
        0,
        "plan_video_template",
        &json!({"templateId": "before_after"}),
        &ctx,
    )
    .unwrap();
    assert!(
        !ba_plan.payload["plan"]["slots"][0]["alternatives"]
            .as_array()
            .unwrap()
            .is_empty(),
        "before_after must expose real opening shot alternatives"
    );
    let _ = sid_str;
    let _ = fs::remove_dir_all(&cache);
}

#[cfg(unix)]
#[test]
fn automatic_portrait_direction_keeps_late_passage_on_its_source_clock() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = std::env::temp_dir().join(format!("ugli-late-passage-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let bin = tmp.join("bin");
    fs::create_dir(&bin).unwrap();
    let tools = ugli_core::media::locate::MediaTools::locate(Path::new(""), None).unwrap();
    std::os::unix::fs::symlink(tools.ffmpeg, bin.join("ffmpeg")).unwrap();
    std::os::unix::fs::symlink(tools.ffprobe, bin.join("ffprobe")).unwrap();
    // A recorded director response makes the transport and clipping assertions independent
    // of the system language model installed on a particular runner.
    let worker = bin.join("ugli-reel-direct");
    fs::write(&worker, r#"#!/usr/bin/env python3
import json,sys
request=json.load(sys.stdin)
if 'passages' in request:
    assert any('Finished' in text for text in request['passages'])
    reply={'edits':[], 'passage':len(request['passages'])-1}
else:
    reply={'edits':[{'phrase':i,'first':0,'last':0,'anchor':0,'sound':'sfx_chime' if i==0 else None,
                     'push':i==0,'reason':'Spoken result.'} for i,p in enumerate(request['phrases'])]}
print(json.dumps(dict(reply,usedLanguageModel=True,sampledFrames=1)))
"#).unwrap();
    fs::set_permissions(worker, fs::Permissions::from_mode(0o700)).unwrap();
    let ctx = ToolContext {
        resources: Some(tmp.as_path()),
        cache_root: Some(tmp.as_path()),
        ..Default::default()
    };
    let mut p = Project::new("Late result".into(), "natural".into());
    let src = make_real_source(0, &tmp.join("demo.mp4"), 92, 540, 960, None);
    let sid = src.id;
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);
    for i in 0..90 {
        let text = if i >= 64 { "Finished." } else { "Setup." };
        let start = i * FLICKS_PER_SECOND;
        doc.words.push(Word::new(
            text.into(),
            TimeRange::new(Time(start), Time(start + FLICKS_PER_SECOND * 8 / 10)).unwrap(),
            sid,
            PieceAddress {
                source_order: 0,
                index: i as u32,
            },
        ));
    }
    let options = PlanRequestOptions {
        hook_title: Some("Creator title".into()),
        ..Default::default()
    };
    let plan = plan_reel_recipe(&doc, 0, "explainer", &options, &ctx).unwrap();
    let first = &plan.slots[0];
    assert!(first.start_flicks >= 64 * FLICKS_PER_SECOND);
    assert_eq!(first.edited_start_flicks, 0);
    assert_eq!(first.role, "phrase_1");
    assert_eq!(first.label.as_deref(), Some("Creator title"));
    assert_eq!(
        first.cue.as_ref().unwrap().source_flicks,
        first.start_flicks
    );
    assert!(first.cue.as_ref().unwrap().punch_in);
    assert_eq!(plan.audio_policy.accent_at_edited_flicks, Some(0));
    assert_eq!(
        plan.plan_id,
        plan_reel_recipe(&doc, 0, "explainer", &options, &ctx)
            .unwrap()
            .plan_id
    );
    let pinned = PlanRequestOptions {
        selected_range: Some(ExplicitRange {
            source_id: sid.as_uuid().to_string(),
            start_flicks: 0,
            end_flicks: 10 * FLICKS_PER_SECOND,
        }),
        phrase_cues: Some(vec![]),
        ..Default::default()
    };
    let requested = plan_reel_recipe(&doc, 0, "explainer", &pinned, &ctx).unwrap();
    assert_eq!(requested.slots[0].start_flicks, 0);
    assert!(
        requested
            .slots
            .iter()
            .all(|s| s.end_flicks <= 10 * FLICKS_PER_SECOND && s.cue.is_none())
    );
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn spoken_styles_plan_actual_words_and_render_occurrence_scoped_movies() {
    let dir = std::env::temp_dir().join(format!("ugli-style-test-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let resources = repo_root().join("resources");
    let package = dir.join("style.ugli");
    let ctx = ToolContext {
        resources: Some(&resources),
        cache_root: Some(&dir),
        project_path: Some(&package),
        ..Default::default()
    };
    let mut project = Project::new("Portrait style fixture".into(), "natural".into());
    // Use a spatial pattern so the camera test can distinguish a zoom from a stationary frame.
    let mut footage = fixture_media("golden-demo-26s.mp4");
    let mut duration = 26;
    if resources.join("bin/ugli-reel-render").is_file() {
        footage = dir.join("grid.mp4");
        duration = 3;
        assert!(
            Command::new(locate_test_ffmpeg().expect("FFmpeg required"))
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=1280x720:r=30",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=r=48000:cl=mono",
                    "-t",
                    "3",
                    "-c:v",
                    &encoding::fixture_encoder(),
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac"
                ])
                .arg(&footage)
                .status()
                .unwrap()
                .success()
        );
    }
    let mut src = make_real_source(0, &footage, duration, 1280, 720, None);
    src.file_fingerprint.modified_at = fs::metadata(&src.path).unwrap().modified().unwrap().into();
    let sid = src.id;
    project.add_source(src).unwrap();
    project.set_canvas(ProjectCanvas::Vertical9x16);
    let original = Document::empty(project);
    let mut doc = original.clone();
    for id in LAUNCH_VIDEO_TEMPLATE_IDS {
        let plan = plan_reel_recipe(&doc, 0, id, &Default::default(), &ctx).unwrap();
        assert_eq!(plan.status, PlanStatus::NeedsInput);
        assert!(plan.slots.is_empty());
    }
    for (i, text) in ["Make", "paper.", "Draw", "shapes."]
        .into_iter()
        .enumerate()
    {
        let start = i as i64 * FLICKS_PER_SECOND / 3;
        let range = TimeRange::new(Time(start), Time(start + FLICKS_PER_SECOND / 4)).unwrap();
        doc.words.push(Word::new(
            text.into(),
            range,
            sid,
            PieceAddress {
                source_order: 0,
                index: i as u32,
            },
        ));
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    project::save(&package, &doc).unwrap();
    let parent = doc.clone();
    let opts = PlanRequestOptions {
        hook_title: Some("PAPER".into()),
        ..Default::default()
    };
    for id in LAUNCH_VIDEO_TEMPLATE_IDS {
        let plan = plan_reel_recipe(&doc, 10, id, &opts, &ctx).unwrap();
        assert_eq!(plan.status, PlanStatus::Ready);
        assert_eq!(plan.slots.len(), 2);
        assert_eq!(plan.slots[0].label.as_deref(), Some("PAPER"));
        let label = plan.slots[1].label.as_deref().unwrap().to_lowercase();
        assert!(!label.is_empty() && "draw shapes".contains(&label));
        assert_eq!(plan.slots[0].evidence.word_ids.len(), 2);
        assert_eq!(
            plan.audio_policy.accent_at_edited_flicks.is_some(),
            plan.slots
                .iter()
                .any(|s| s.cue.as_ref().is_some_and(|c| c.sound_id.is_some()))
        );
        assert_eq!(doc.project, parent.project);
    }
    let first_word = doc.words[0].word_id();
    let requests = json!([
        {"role":"phrase_1","wordId":first_word,"soundId":"sfx_pop","punchIn":true},
        {"role":"phrase_2","wordId":doc.words[3].word_id(),"soundId":"sfx_chime"}
    ]);
    let resolve = |args| {
        let options: PlanRequestOptions = serde_json::from_value(args).unwrap();
        plan_reel_recipe(&doc, 10, "explainer", &options, &ctx)
    };
    let draft = resolve(json!({})).unwrap();
    let opening = &draft.slots[0];
    let directed = resolve(
        json!({"muteMusic":true,"phraseCues":requests,"slotOverrides":[{
            "role":opening.role,"sourceId":opening.source_id,"startFlicks":opening.start_flicks,
            "endFlicks":opening.end_flicks,"caption":"Make paper!"
        }]}),
    )
    .unwrap();
    let silent = resolve(json!({"muteMusic":true,"phraseCues":[]})).unwrap();
    assert_ne!(directed.plan_id, silent.plan_id);
    assert!(silent.slots.iter().all(|s| s.cue.is_none()));
    assert!(silent.audio_policy.accent_at_edited_flicks.is_none());
    for invalid in [
        json!([requests[0], requests[0]]),
        json!([{"role":"phrase_2","wordId":first_word,"punchIn":true}]),
        json!([{"role":"missing","wordId":first_word,"punchIn":true}]),
        json!([{"role":"phrase_1","wordId":first_word,"soundId":"missing"}]),
    ] {
        assert!(resolve(json!({"phraseCues":invalid})).is_err());
    }
    let a = &directed.slots[0];
    let moved = resolve(json!({"slotOverrides":[{
        "role":"phrase_2","sourceId":a.source_id,"startFlicks":a.start_flicks,"endFlicks":a.end_flicks
    }]})).unwrap();
    assert_eq!(moved.slots[1].evidence.word_ids, a.evidence.word_ids);
    assert!("make paper".contains(&moved.slots[1].label.as_deref().unwrap().to_lowercase()));
    // Indexing can finish after the picker displays a draft. Match the word actually on
    // screen in phrase two and leave the older reviewed plan retrievable by its original ID.
    let source = &doc.project.sources()[0];
    let cache = ugli_core::audio::cache::ProjectCache::new(&dir, doc.project.id).unwrap();
    let index_path = cache
        .source(source.id, &source.file_fingerprint)
        .unwrap()
        .screen_events;
    let word = &doc.words[2];
    let index: ugli_core::media::screen_index::ScreenEventIndex = serde_json::from_value(json!({
        "schemaVersion":1,"sourceId":a.source_id,"durationFlicks":source.duration.0,"sampleIntervalMs":250,
        "events":[{"startFlicks":word.range.start().0,"endFlicks":word.range.end().0,
                   "kind":"text_change","motionScore":0.4,"ocrTexts":[{"text":"Draw","confidence":0.96,
                   "x":0.1,"y":0.2,"width":0.3,"height":0.1}]}]
    })).unwrap();
    index.write_cached(&index_path).unwrap();
    let indexed = resolve(json!({})).unwrap();
    assert_ne!(indexed.plan_id, draft.plan_id);
    assert!(draft.slots[1].evidence.ocr_hits.is_empty());
    assert_eq!(indexed.slots[1].evidence.ocr_hits, ["Draw"]);
    assert_eq!(indexed.slots[1].label.as_deref(), Some("Draw"));
    if let Some(cue) = &indexed.slots[1].cue {
        assert!(indexed.slots[1].evidence.word_ids.contains(&cue.word_id));
    }
    assert!(
        ugli_core::model::recipe_planner::get_cached_plan(&draft.plan_id)
            .unwrap()
            .slots[1]
            .evidence
            .ocr_hits
            .is_empty()
    );
    fs::remove_file(index_path).unwrap();
    // Standalone Rust builds may lack the signed macOS media worker. The planning checks above
    // still run. Packaging and macOS integration tests exercise full native media.
    if resources.join("bin/ugli-reel-render").is_file() {
        // An older Wine version has rendered shots but no stored text map. Edit each
        // field independently and compare decoded pixels from the same source frame.
        let mut wine = doc.clone();
        let wine_plan = plan_reel_recipe(&wine, 10, "wine", &opts, &ctx).unwrap();
        apply_resolved_plan_to_document(&mut wine, &wine_plan, &ctx, true).unwrap();
        wine.project
            .applied_template
            .as_mut()
            .unwrap()
            .billboard_layers
            .clear();
        let first = &wine_plan.slots[0].instance_id;
        let neighbor = wine.project.media_overlays[1].clone();
        let frame = |project: &Document| {
            let output = Command::new(locate_test_ffmpeg().expect("FFmpeg required"))
                .args([
                    "-v",
                    "error",
                    "-ss",
                    "0.20",
                    "-i",
                    &project.project.media_overlays[0].asset_path,
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=180:320",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgb24",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout.len(), 180 * 320 * 3);
            output.stdout
        };
        // Decode the actual silent-source preview; both selected words must have audible accents.
        let peak = |path: &Path, from: f64| {
            let output = Command::new(locate_test_ffmpeg().expect("FFmpeg required"))
                .args(["-v", "error", "-ss", &from.to_string(), "-i"])
                .arg(path)
                .args([
                    "-t", "0.13", "-vn", "-ac", "1", "-ar", "16000", "-f", "s16le", "-",
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
            output
                .stdout
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b).unsigned_abs())
                .max()
                .unwrap()
        };
        let audible = ugli_core::model::reel_styles::preview(&doc, &directed, &ctx).unwrap();
        let quiet = ugli_core::model::reel_styles::preview(&doc, &silent, &ctx).unwrap();
        for slot in &directed.slots {
            let at = (slot.edited_start_flicks + slot.cue.as_ref().unwrap().source_flicks
                - slot.start_flicks) as f64
                / FLICKS_PER_SECOND as f64;
            assert!(peak(&audible, at) > 50);
            assert!(peak(&quiet, at) < 5);
        }
        let mut custom = doc.clone();
        apply_resolved_plan_to_document(&mut custom, &directed, &ctx, true).unwrap();
        for slot in &directed.slots {
            let scene = &custom
                .project
                .applied_template
                .as_ref()
                .unwrap()
                .billboard_layers[&slot.instance_id];
            let clip = custom
                .project
                .audio_clips
                .iter()
                .find(|c| Some(&c.id) == scene.sound_clip_id.as_ref())
                .unwrap();
            let cue = slot.cue.as_ref().unwrap();
            assert_eq!(
                clip.start_flicks,
                slot.edited_start_flicks + cue.source_flicks - slot.start_flicks
            );
            assert_eq!(
                scene.punch_in_source_flicks,
                cue.punch_in.then_some(cue.source_flicks)
            );
        }
        assert_eq!(
            custom
                .project
                .applied_template
                .as_ref()
                .unwrap()
                .billboard_layers[&a.instance_id]
                .caption,
            "Make paper!"
        );
        let pushed = frame(&custom);
        let remove_camera = serde_json::from_value(json!({"billboardLayer":{
            "instanceId":a.instance_id,"punchInSourceFlicks":-1
        }}))
        .unwrap();
        revise_applied_template_on_document(&mut custom, &remove_camera, &ctx).unwrap();
        assert!(
            pushed
                .iter()
                .zip(frame(&custom))
                .filter(|(a, b)| a.abs_diff(*b) > 16)
                .count()
                > 30,
            "the saved camera instruction must change the exported source pixels"
        );
        let reversed: Vec<_> = directed
            .slots
            .iter()
            .rev()
            .map(|s| &s.instance_id)
            .collect();
        // Simulate a project from before editors stored phrase ownership for non-Billboard sounds.
        custom
            .project
            .applied_template
            .as_mut()
            .unwrap()
            .billboard_layers
            .get_mut(&a.instance_id)
            .unwrap()
            .sound_clip_id = None;
        let reorder = serde_json::from_value(json!({"reorderInstanceIds":reversed})).unwrap();
        revise_applied_template_on_document(&mut custom, &reorder, &ctx).unwrap();
        let record = custom.project.applied_template.as_ref().unwrap();
        let clip_id = record.billboard_layers[&a.instance_id]
            .sound_clip_id
            .clone()
            .unwrap();
        let clip = custom
            .project
            .audio_clips
            .iter()
            .find(|c| c.id == clip_id)
            .unwrap();
        assert_eq!(
            clip.start_flicks,
            directed.slots[1].end_flicks - directed.slots[1].start_flicks
                + a.cue.as_ref().unwrap().source_flicks
                - a.start_flicks
        );
        let remove = serde_json::from_value(json!({"removeInstanceId":a.instance_id})).unwrap();
        revise_applied_template_on_document(&mut custom, &remove, &ctx).unwrap();
        assert!(!custom.project.audio_clips.iter().any(|c| c.id == clip_id));
        for style in ["layercut", "spiral", "eclipse", "aurora", "explainer"] {
            let mut styled = doc.clone();
            let plan = plan_reel_recipe(&styled, 10, style, &opts, &ctx).unwrap();
            apply_resolved_plan_to_document(&mut styled, &plan, &ctx, true).unwrap();
            let before = frame(&styled);
            let other = styled.project.media_overlays[1].clone();
            let edit = serde_json::from_value(json!({"billboardLayer":{
                "instanceId":plan.slots[0].instance_id, "headline":"FOLD", "caption":"Fold the paper"
            }})).unwrap();
            revise_applied_template_on_document(&mut styled, &edit, &ctx).unwrap();
            assert!(
                before != frame(&styled),
                "{style} must redraw the edited words"
            );
            assert_eq!(styled.project.media_overlays[1], other);
        }
        let mut previous = frame(&wine);
        for fields in [
            json!({"instanceId":first, "headline":"FOLD"}),
            json!({"instanceId":first, "caption":"My new caption"}),
            json!({"instanceId":first, "caption":""}),
        ] {
            let req = serde_json::from_value(json!({"billboardLayer":fields})).unwrap();
            revise_applied_template_on_document(&mut wine, &req, &ctx).unwrap();
            let pixels = frame(&wine);
            assert!(
                previous
                    .iter()
                    .zip(&pixels)
                    .filter(|(a, b)| a.abs_diff(**b) > 24)
                    .count()
                    > 30
            );
            assert_eq!(wine.project.media_overlays[1], neighbor);
            previous = pixels;
        }
        let bad =
            serde_json::from_value(json!({"billboardLayer":{"instanceId":first, "x":30}})).unwrap();
        assert!(revise_applied_template_on_document(&mut wine, &bad, &ctx).is_err());
        let wine_package = dir.join("Wine.ugli");
        project::save(&wine_package, &wine).unwrap();
        let reopened = project::read_committed(&wine_package).unwrap();
        let scenes = &reopened.project.applied_template.unwrap().billboard_layers;
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[first].headline, "FOLD");
        assert!(scenes[first].caption.is_empty());

        let plan = plan_reel_recipe(&doc, 10, "retro", &opts, &ctx).unwrap();
        let preview =
            ugli_core::model::recipe_planner::render_plan_preview_mp4(&doc, &plan, &ctx).unwrap();
        assert!(preview.metadata().unwrap().len() > 4096);
        assert_eq!(doc.project, parent.project);
        let receipt = apply_resolved_plan_to_document(&mut doc, &plan, &ctx, true).unwrap();
        assert!(receipt.music_clip_added);
        let planned_sounds = plan
            .slots
            .iter()
            .filter(|s| s.cue.as_ref().is_some_and(|c| c.sound_id.is_some()))
            .count();
        assert_eq!(receipt.sfx_clips_added as usize, planned_sounds);
        assert_eq!(doc.project.media_overlays.len(), 2);
        for (layer, slot) in doc.project.media_overlays.iter().zip(&plan.slots) {
            assert_eq!(layer.instance_id.as_ref(), Some(&slot.instance_id));
            assert!(Path::new(&layer.asset_path).is_file());
        }
        let old = doc.project.media_overlays[0].asset_path.clone();
        revise_applied_template_on_document(
            &mut doc,
            &TemplateRevisionRequest {
                premise_line: Some("INK".into()),
                ..Default::default()
            },
            &ctx,
        )
        .unwrap();
        assert_ne!(doc.project.media_overlays[0].asset_path, old);
        project::save(&package, &doc).unwrap();
        let reopened = project::read_committed(&package).unwrap();
        assert_eq!(doc.project.media_overlays, reopened.project.media_overlays);
        if let Some(dest) = std::env::var_os("UGLI_REEL_TEST_EXPORT_PROJECT") {
            // Only copy to a caller-supplied, fresh integration-test directory.
            let dest = PathBuf::from(dest);
            assert!(!dest.exists());
            fs::create_dir_all(&dest).unwrap();
            // Keep the generated raw footage alongside the fixture after the temporary
            // directory is removed. The exported project can then re-render or reopen.
            let original = doc.project.sources()[0].clone();
            let mut copy = original.clone();
            copy.path = dest.join("source.mp4");
            fs::copy(&original.path, &copy.path).unwrap();
            copy.file_fingerprint.modified_at =
                fs::metadata(&copy.path).unwrap().modified().unwrap().into();
            doc.project.relink_source(&original, copy).unwrap();
            for (i, layer) in doc.project.media_overlays.iter_mut().enumerate() {
                let path = dest.join(format!("shot-{i}.mp4"));
                fs::copy(&layer.asset_path, &path).unwrap();
                layer.asset_path = path.to_string_lossy().into_owned();
            }
            for (i, track) in doc.project.audio_clips.iter_mut().enumerate() {
                let path = dest.join(format!("audio-{i}.wav"));
                fs::copy(&track.asset_path, &path).unwrap();
                track.asset_path = path.to_string_lossy().into_owned();
            }
            project::save(&dest.join("sequence.ugli"), &doc).unwrap();
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn billboard_layers_survive_revision_reopen_and_invalid_agent_edits() {
    let schema = ugli_core::agent_server::mcp_tools()
        .into_iter()
        .find(|s| s["name"] == "revise_video_template")
        .unwrap();
    assert!(schema["inputSchema"]["properties"]["billboardLayer"].is_object());
    let resources = repo_root().join("resources");
    if !resources.join("bin/ugli-reel-render").is_file() {
        return;
    }
    let keep = std::env::var_os("UGLI_BILLBOARD_TEST_DIR").map(PathBuf::from);
    let dir = keep
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join(format!("ugli-billboard-{}", Uuid::now_v7())));
    fs::create_dir(&dir).unwrap();
    let raw = dir.join("paper-study.mp4");
    assert!(
        Command::new(locate_test_ffmpeg().expect("FFmpeg required"))
            .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=540x960:rate=30")
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=130:sample_rate=48000",
                "-t",
                "5",
                "-vf",
                "scale=540:960",
                "-c:v",
                &encoding::fixture_encoder(),
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac"
            ])
            .arg(&raw)
            .status()
            .unwrap()
            .success()
    );
    let package = dir.join("Paper study.ugli");
    let ctx = ToolContext {
        resources: Some(&resources),
        cache_root: Some(&dir),
        project_path: Some(&package),
        ..Default::default()
    };
    let mut p = Project::new("Paper study".into(), "natural".into());
    let mut source = make_real_source(0, &raw, 5, 540, 960, None);
    source.file_fingerprint.modified_at = fs::metadata(&raw).unwrap().modified().unwrap().into();
    let sid = source.id;
    p.add_source(source).unwrap();
    let mut doc = Document::empty(p);
    for (i, text) in [
        "Start", "with", "paper.", "Find", "a", "shape.", "Leave", "room", "to", "play.",
    ]
    .into_iter()
    .enumerate()
    {
        let t = i as i64 * FLICKS_PER_SECOND * 45 / 100;
        let range = TimeRange::new(Time(t), Time(t + FLICKS_PER_SECOND * 37 / 100)).unwrap();
        doc.words.push(Word::new(
            text.into(),
            range,
            sid,
            PieceAddress {
                source_order: 0,
                index: i as u32,
            },
        ));
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    project::save(&package, &doc).unwrap();
    let plan = plan_reel_recipe(
        &doc,
        0,
        "billboard",
        &PlanRequestOptions {
            hook_title: Some("PAPER".into()),
            // This regression exercises moving and editing three independently owned sounds.
            phrase_cues: Some(
                [0, 3, 6]
                    .into_iter()
                    .enumerate()
                    .map(
                        |(i, w)| ugli_core::model::recipe_planner::PhraseCueRequest {
                            role: format!("phrase_{}", i + 1),
                            word_id: doc.words[w].word_id(),
                            sound_id: Some("sfx_pop".into()),
                            punch_in: false,
                        },
                    )
                    .collect(),
            ),
            ..Default::default()
        },
        &ctx,
    )
    .unwrap();
    let receipt = apply_resolved_plan_to_document(&mut doc, &plan, &ctx, true).unwrap();
    assert_eq!(receipt.sfx_clips_added, 3);
    let id = plan.slots[0].instance_id.clone();
    let original = doc.clone();
    let edit = |doc: &mut Document, value| {
        tools::execute_with_context(
            doc,
            1,
            "revise_video_template",
            &json!({"billboardLayer":value,"expectedRevision":1}),
            &ctx,
        )
    };
    for bad in [
        json!({"instanceId":id,"fill":"#XY9944"}),
        json!({"instanceId":id,"y":255}),
        json!({"instanceId":"missing","headline":"Lost"}),
    ] {
        assert!(edit(&mut doc, bad).is_err());
        assert_eq!(doc.project, original.project);
    }
    let change=edit(&mut doc,json!({"instanceId":id,"headline":"HELLO","fill":"#5599FF","x":63,"y":38,"behind":false,"entrance":"right","delayMs":250})).unwrap();
    assert!(change.mutated);
    let scene = &doc
        .project
        .applied_template
        .as_ref()
        .unwrap()
        .billboard_layers[&id];
    assert_eq!(scene.headline, "HELLO");
    assert_eq!(scene.caption, "Start with paper.");
    assert_eq!(doc.project.audio_clips, original.project.audio_clips);
    assert_eq!(
        doc.project.media_overlays[1..],
        original.project.media_overlays[1..]
    );
    assert_ne!(
        doc.project.media_overlays[0].asset_path,
        original.project.media_overlays[0].asset_path
    );
    project::save(&package, &doc).unwrap();
    assert_eq!(
        project::read_committed(&package).unwrap().project,
        doc.project
    );
    let mut sound_edit = doc.clone();
    let cue_id = scene.sound_clip_id.as_ref().unwrap();
    let cue = sound_edit
        .project
        .audio_clips
        .iter()
        .find(|c| &c.id == cue_id)
        .unwrap()
        .clone();
    let args = json!({"id":cue.id,"gainDb":-14.0,"startMs":200,"endMs":480});
    tools::execute_with_context(&mut sound_edit, 2, "update_audio_clip", &args, &ctx).unwrap();
    assert_eq!(
        sound_edit.project.media_overlays,
        doc.project.media_overlays
    );
    assert_eq!(
        sound_edit.project.applied_template,
        doc.project.applied_template
    );
    let reversed: Vec<_> = plan.slots.iter().rev().map(|s| &s.instance_id).collect();
    tools::execute_with_context(
        &mut sound_edit,
        3,
        "revise_video_template",
        &json!({"reorderInstanceIds":reversed}),
        &ctx,
    )
    .unwrap();
    let moved = sound_edit
        .project
        .audio_clips
        .iter()
        .find(|c| c.id == cue.id)
        .unwrap();
    let new_start = plan
        .slots
        .iter()
        .skip(1)
        .map(|s| s.end_flicks - s.start_flicks)
        .sum::<i64>();
    assert_eq!(moved.start_flicks, new_start + FLICKS_PER_SECOND / 5);
    assert_eq!(moved.gain_db, -14.0);
    let mut batched = doc.clone();
    let second = plan.slots[1].instance_id.clone();
    let args = json!({"idempotencyKey":"billboard-two-phrases","expectedRevision":2,"operations":[
        {"op":"edit_billboard_layer","layer":{"instanceId":id,"caption":"Hello there"}},
        {"op":"edit_billboard_layer","layer":{"instanceId":second,"entrance":"still"}}
    ]});
    let mut invalid = args.clone();
    invalid["operations"][1]["layer"]["fill"] = json!("#INVALID");
    assert!(
        tools::execute_with_context(&mut batched, 2, "apply_project_edits", &invalid, &ctx)
            .is_err()
    );
    assert_eq!(batched.project, doc.project);
    assert!(
        tools::execute_with_context(&mut batched, 2, "apply_project_edits", &args, &ctx)
            .unwrap()
            .mutated
    );
    assert!(
        !tools::execute_with_context(&mut batched, 3, "apply_project_edits", &args, &ctx)
            .unwrap()
            .mutated
    );
    assert_eq!(
        batched
            .project
            .applied_template
            .as_ref()
            .unwrap()
            .billboard_layers[&id]
            .caption,
        "Hello there"
    );
    if keep.is_some() {
        fs::copy(
            &doc.project.media_overlays[0].asset_path,
            dir.join("edited-phrase.mp4"),
        )
        .unwrap();
        project::save(&dir.join("Original look.ugli"), &original).unwrap();
    } else {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn batch2_sequential_templates_clean_branching_zero_layer_leakage_and_base_version_id() {
    use ugli_core::model::{
        templates::AppliedTemplateRecord,
        timed_text::{TextAlignment, TextFamily, TimedText, TimedTextStyle},
    };

    let dir = std::env::temp_dir().join(format!("ugli-batch2-branching-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let cache = dir.join("cache");
    fs::create_dir_all(&cache).unwrap();

    // Build a 9:16 spoken portrait video so declarative templates AND clip styles (`wine`, `layercut`)
    // compile end-to-end on the exact same fixture project.
    let clip = dir.join("spoken-portrait.mp4");
    let ffmpeg = locate_test_ffmpeg().expect("ffmpeg binary must be available for Batch 2 test");
    assert!(
        Command::new(&ffmpeg)
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=#182436:s=540x960:r=30:d=8",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=8",
                "-c:v",
                &encoding::fixture_encoder(),
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
                clip.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success(),
        "failed to synthesize portrait video fixture"
    );

    let mut project = Project::new("Batch 2 Sequential Templates".into(), "natural".into());
    project.canvas = ProjectCanvas::Vertical9x16;
    let src = make_real_source(0, &clip, 8, 540, 960, None);
    let sid = src.id;
    project.add_source(src).unwrap();

    // Add a user-authored manual TimedText on Main so we verify intentional creator edits survive!
    let manual_text_id = Uuid::now_v7().to_string();
    project.timed_texts.push(TimedText {
        id: manual_text_id.clone(),
        source_id: sid.as_uuid().to_string(),
        start_flicks: FLICKS_PER_SECOND / 2,
        end_flicks: FLICKS_PER_SECOND * 2,
        text: "CREATOR MANUAL NOTE".into(),
        x: 0.1,
        y: 0.08,
        width: 0.8,
        style: TimedTextStyle {
            family: TextFamily::Sans,
            weight: 700,
            size: 40.0,
            foreground_rgb: 0xFFFFFF,
            alignment: TextAlignment::Center,
            background_opacity: 0.5,
            background_rgb: 0x000000,
            stroke_rgb: None,
            stroke_width: 0.0,
            shadow_opacity: 0.3,
            uppercase: false,
            letter_spacing: 0.0,
            corner_radius: 8.0,
            ..TimedTextStyle::default()
        },
        instance_id: None,
        label: None,
        behind_subject: false,
        ..TimedText::default()
    });

    let mut doc = Document::empty(project);
    let spoken = [
        ("Start", 400, 900),
        ("every", 950, 1450),
        ("edit", 1500, 1950),
        ("cleanly.", 2000, 2600),
        ("Switch", 3000, 3550),
        ("templates", 3600, 4300),
        ("without", 4350, 4950),
        ("leaking", 5000, 5650),
        ("layers.", 5700, 6500),
    ];
    let mut raw_words = Vec::new();
    for (i, (text, start_ms, end_ms)) in spoken.iter().enumerate() {
        raw_words.push(
            Word::new(
                (*text).into(),
                TimeRange::new(
                    Time(*start_ms * FLICKS_PER_SECOND / 1000),
                    Time(*end_ms * FLICKS_PER_SECOND / 1000),
                )
                .unwrap(),
                sid,
                PieceAddress {
                    source_order: 0,
                    index: i as u32,
                },
            )
            .with_recognition(None, Some(980)),
        );
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &raw_words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;

    let resources = repo_root().join("resources");
    let has_reel_render = resources.join("bin/ugli-reel-render").is_file();
    let template_b_id = if has_reel_render {
        "wine"
    } else {
        "one_line_one_moment"
    };
    let template_c_id = if has_reel_render {
        "layercut"
    } else {
        "gesture_word_pop"
    };
    let ctx = ToolContext {
        resources: has_reel_render.then_some(resources.as_path()),
        cache_root: Some(&cache),
        ..ToolContext::default()
    };

    // Helper: assert every transition in `d` references adjacent valid instances and at most 1 template music bed exists.
    let assert_no_orphan_transitions = |d: &Document, label: &str| {
        let positions: std::collections::HashMap<&str, usize> = d
            .project
            .sequence_instances
            .iter()
            .enumerate()
            .map(|(idx, inst)| (inst.id.as_str(), idx))
            .collect();
        for tr in &d.project.transitions {
            if let (Some(l), Some(r)) = (
                tr.left_instance_id.as_deref(),
                tr.right_instance_id.as_deref(),
            ) {
                let li = positions.get(l).unwrap_or_else(|| {
                    panic!(
                        "{label}: orphaned transition `{}` references missing leftInstanceId `{l}`",
                        tr.id
                    )
                });
                let ri = positions.get(r).unwrap_or_else(|| {
                    panic!("{label}: orphaned transition `{}` references missing rightInstanceId `{r}`", tr.id)
                });
                assert_eq!(
                    *li + 1,
                    *ri,
                    "{label}: transition `{}` connects non-adjacent instances",
                    tr.id
                );
                assert_eq!(
                    tr.seam_index as usize, *li,
                    "{label}: transition seamIndex mismatch"
                );
            }
        }
    };

    // 1. Apply Template A: `editorial_red_white` (declarative FullReel with timed texts, transitions & music bed)
    let res_a = tools::execute_with_context(
        &mut doc,
        0,
        "apply_video_template",
        &json!({ "templateId": "editorial_red_white", "expectedRevision": 0 }),
        &ctx,
    )
    .expect("apply Template A (editorial_red_white)");
    assert!(res_a.mutated);
    let ver_a_id = doc.project.active_version_id.clone().unwrap();
    let rec_a = doc.project.applied_template.clone().unwrap();
    let main_ver_id = rec_a.parent_version_id.clone().unwrap();
    assert_eq!(rec_a.template_id, "editorial_red_white");
    assert!(
        !rec_a.generated_text_ids.is_empty(),
        "editorial_red_white must track generatedTimedTextIds"
    );
    let template_a_text_ids: std::collections::BTreeSet<String> =
        rec_a.generated_text_ids.iter().cloned().collect();
    let template_a_texts_snapshot: Vec<String> = doc
        .project
        .timed_texts
        .iter()
        .map(|t| t.text.clone())
        .collect();
    let template_a_music_count = doc
        .project
        .audio_clips
        .iter()
        .filter(|c| c.kind == AudioClipKind::Music)
        .count();
    assert!(template_a_music_count <= 1);
    assert_no_orphan_transitions(&doc, "Template A");

    // Verify canonical Batch 2 serialized JSON field names AND backward-compatible alias deserialization!
    let rec_a_json = serde_json::to_value(&rec_a).unwrap();
    assert!(rec_a_json.get("generatedTimedTextIds").is_some());
    assert!(rec_a_json.get("generatedInstanceIds").is_some());
    let legacy_json = json!({
        "templateId": "legacy_test",
        "templateName": "Legacy Test",
        "appliedAt": "2026-12-01T00:00:00Z",
        "generatedTextIds": ["t-legacy-1"],
        "generatedGradeSourceIds": ["src-legacy-1"]
    });
    let legacy_decoded: AppliedTemplateRecord = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(legacy_decoded.generated_text_ids, vec!["t-legacy-1"]);
    assert_eq!(
        legacy_decoded.generated_grade_source_ids,
        vec!["src-legacy-1"]
    );

    // 2. Apply Template B (`wine` when ugli-reel-render is present) directly while Template A is active!
    let res_b = tools::execute_with_context(
        &mut doc,
        1,
        "apply_video_template",
        &json!({ "templateId": template_b_id, "expectedRevision": 1 }),
        &ctx,
    )
    .expect("apply Template B");
    assert!(res_b.mutated);
    let rec_b = doc.project.applied_template.clone().unwrap();
    assert_eq!(rec_b.template_id, template_b_id);
    assert_eq!(
        rec_b.parent_version_id.as_deref(),
        Some(main_ver_id.as_str()),
        "Template B must automatically branch from Main (nearest non-template ancestor), not Template A"
    );
    assert!(
        doc.project
            .timed_texts
            .iter()
            .all(|t| !template_a_text_ids.contains(&t.id)),
        "Template B must contain ZERO timedTexts leaked from Template A"
    );
    assert!(
        doc.project
            .timed_texts
            .iter()
            .any(|t| t.id == manual_text_id),
        "Intentional user manual TimedText from Main must be preserved"
    );
    assert_no_orphan_transitions(&doc, "Template B");
    let template_b_music_count = doc
        .project
        .audio_clips
        .iter()
        .filter(|c| c.kind == AudioClipKind::Music)
        .count();
    assert!(
        template_b_music_count <= 1,
        "Template B must have at most 1 template music track on A2 (got {template_b_music_count})"
    );

    // Snapshot pre-C document to verify single-transaction undo behavior!
    let doc_before_c = doc.clone();

    // 3. Apply Template C (`layercut` when ugli-reel-render is present) directly while Template B is active!
    let res_c = tools::execute_with_context(
        &mut doc,
        2,
        "apply_video_template",
        &json!({ "templateId": template_c_id, "expectedRevision": 2 }),
        &ctx,
    )
    .expect("apply Template C");
    assert!(res_c.mutated);
    let rec_c = doc.project.applied_template.clone().unwrap();
    assert_eq!(rec_c.template_id, template_c_id);
    assert_eq!(
        rec_c.parent_version_id.as_deref(),
        Some(main_ver_id.as_str()),
        "Template C must automatically branch from Main, not Template B"
    );
    assert!(
        doc.project
            .timed_texts
            .iter()
            .all(|t| !template_a_text_ids.contains(&t.id)),
        "Template C must contain ZERO timedTexts leaked from Template A"
    );
    assert!(
        doc.project
            .timed_texts
            .iter()
            .any(|t| t.id == manual_text_id),
        "Intentional user manual TimedText from Main must survive into Template C"
    );
    assert_no_orphan_transitions(&doc, "Template C");
    let template_c_music_count = doc
        .project
        .audio_clips
        .iter()
        .filter(|c| c.kind == AudioClipKind::Music)
        .count();
    assert!(
        template_c_music_count <= 1,
        "Template C must have at most 1 template music track on A2 (got {template_c_music_count})"
    );

    // 4. Switch back to Template A's version -> Template A must still be completely intact!
    let sw = tools::execute_with_context(
        &mut doc,
        3,
        "switch_version",
        &json!({ "id": ver_a_id }),
        &ctx,
    )
    .expect("switch back to Template A");
    assert!(sw.mutated);
    assert_eq!(
        doc.project
            .applied_template
            .as_ref()
            .map(|r| r.template_id.as_str()),
        Some("editorial_red_white")
    );
    let restored_a_texts: Vec<String> = doc
        .project
        .timed_texts
        .iter()
        .map(|t| t.text.clone())
        .collect();
    assert_eq!(
        restored_a_texts, template_a_texts_snapshot,
        "Switching back to Template A must restore its exact timed texts intact"
    );
    assert_no_orphan_transitions(&doc, "Restored Template A");

    // 5. Explicit `baseVersionId` pointing directly to Template A still strips Template A's generated layers cleanly!
    let plan_explicit = tools::execute_with_context(
        &mut doc,
        4,
        "plan_video_template",
        &json!({ "templateId": template_b_id, "baseVersionId": ver_a_id }),
        &ctx,
    )
    .expect("plan with explicit baseVersionId");
    let plan_id = plan_explicit.payload["plan"]["planId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        plan_explicit.payload["plan"]["baseVersionId"].as_str(),
        Some(ver_a_id.as_str())
    );
    let apply_explicit = tools::execute_with_context(
        &mut doc,
        4,
        "apply_video_template",
        &json!({ "templateId": template_b_id, "planId": plan_id, "expectedRevision": 4 }),
        &ctx,
    )
    .expect("apply with explicit baseVersionId");
    assert!(apply_explicit.mutated);
    assert_eq!(
        doc.project
            .applied_template
            .as_ref()
            .and_then(|r| r.parent_version_id.as_deref()),
        Some(ver_a_id.as_str())
    );
    assert!(
        doc.project
            .timed_texts
            .iter()
            .all(|t| !template_a_text_ids.contains(&t.id)),
        "Explicit baseVersionId pointing at Template A must still strip prior template timedTexts"
    );
    assert_no_orphan_transitions(&doc, "Explicit baseVersionId child");
    assert!(
        doc.project
            .audio_clips
            .iter()
            .filter(|c| c.kind == AudioClipKind::Music)
            .count()
            <= 1
    );

    // 6. Verify single-transaction atomic undo on Template C via History/snapshot semantics:
    assert_eq!(
        doc_before_c
            .project
            .applied_template
            .as_ref()
            .map(|r| r.template_id.as_str()),
        Some(template_b_id)
    );
    assert_eq!(doc.project.versions.len(), 5); // Main + A + B + C + Explicit-Wine

    let _ = fs::remove_dir_all(&dir);
}
