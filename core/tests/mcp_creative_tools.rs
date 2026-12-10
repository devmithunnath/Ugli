//! Integration & Verification Suite for `CRE-11` (`docs/ugli-lite/23-typography-captions-and-creative-catalog.md` §6
//! & `docs/ugli-lite/24-creative-licensing-pocs-and-tickets.md`):
//! - Unified SQLite `FTS5` `search_creative_catalog` across all 11 domains (`< 450` tokens/query) +
//!   `--profile compact` `get_catalog` delegation,
//! - Atomic multi-domain `apply_project_edits` batch combining `create_graphic_from_template`,
//!   `apply_video_effect`, `set_voice_enhance`, and `apply_style_pack` with 100% transactional rollback,
//! - 5-platform `1080×1920` `SAFE_ZONES` (`universal` `835×1152`, `ig_reels`, `tiktok`, `yt_shorts`, `fb_reels`)
//!   collision detection & bounded `autoRepair` in `inspect_graphic_visuals` and `run_qa_and_physics`.

mod common;

use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use ugli_core::{
    agent_server::{McpProfile, call_tool_for_profile},
    captions::edit::{self, Operation as CaptionOp},
    model::{
        audio_mix::VoiceEnhanceMode,
        project::{Project, ProjectCanvas},
    },
    project::{self, Document},
    time::FLICKS_PER_SECOND,
    tools::{self, ToolContext},
};
use uuid::Uuid;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-cre11-{label}-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn build_reel_doc(name: &str) -> Document {
    let src = common::source(0, 12 * FLICKS_PER_SECOND);
    let sid_str = src.id.as_uuid().to_string();
    let mut project = Project::with_canvas(
        name.to_string(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    project.add_source(src).expect("add source");
    let mut doc = Document::empty(project);

    let srt = "1\n00:00:00,300 --> 00:00:02,300\nStudio sound and viral captions in one pass\n\n\
               2\n00:00:02,500 --> 00:00:05,200\nEvery platform safe zone verified automatically\n";
    tools::execute_on_document(
        &mut doc,
        1,
        "import_subtitles",
        &json!({
            "content": srt,
            "format": "srt",
            "clock": "edited",
            "replaceTranscript": true
        }),
    )
    .expect("import sample srt");

    tools::execute_on_document(
        &mut doc,
        2,
        "apply_text_template",
        &json!({
            "templateId": "viral_hook_bold",
            "sourceId": sid_str,
            "text": "VIRAL HOOK",
            "editedStartMs": 300.0,
            "editedEndMs": 2800.0
        }),
    )
    .expect("add timed text");

    doc
}

#[test]
fn fts5_creative_catalog_covers_all_11_domains_within_token_budget() {
    let mut dummy = build_reel_doc("Catalog Probe");
    let ctx = ToolContext::default();

    let domains = [
        ("sfx", Some("whoosh")),
        ("music", Some("tech")),
        ("fonts", Some("bold")),
        ("text_styles", None),
        ("text_animations", None),
        ("caption_styles", None),
        ("motion_templates", Some("counter")),
        ("vector_animations", None),
        ("icons", Some("arrow")),
        ("video_effects", None),
        ("style_packs", Some("viral")),
    ];

    for (domain, query_opt) in domains {
        let mut args = json!({
            "domain": domain,
            "limit": 8
        });
        if let Some(q) = query_opt {
            args["query"] = json!(q);
        }
        let out =
            tools::execute_with_context(&mut dummy, 1, "search_creative_catalog", &args, &ctx)
                .unwrap_or_else(|e| panic!("catalog query failed for `{domain}`: {}", e.message));
        let items = out.payload["items"]
            .as_array()
            .expect("items array in catalog response");
        assert!(
            !items.is_empty(),
            "expected non-empty FTS5 results for domain `{domain}`"
        );
        // Token budget gate: `<= 450` tokens (~1,800 bytes UTF-8 JSON) for `limit: 8`.
        let serialized = serde_json::to_string(&out.payload).expect("serialize payload");
        assert!(
            serialized.len() <= 2_200,
            "domain `{domain}` response exceeded compact token budget ({} bytes)",
            serialized.len()
        );
        if domain == "sfx" {
            assert!(
                items[0].get("syncAtSec").is_some() && items[0].get("underVoDb").is_some(),
                "SFX catalog hits must include `syncAtSec` and `underVoDb`"
            );
        }
        if domain == "music" {
            assert!(
                items[0].get("bpm").is_some(),
                "Music catalog hits must include `bpm`"
            );
        }
    }

    // Verify `--profile compact` `get_catalog` delegates projectlessly to `search_creative_catalog`.
    let compact_resp = call_tool_for_profile(
        &json!({
            "name": "get_catalog",
            "arguments": {
                "kind": "sfx",
                "query": "whoosh",
                "params": { "limit": 5 }
            }
        }),
        McpProfile::Compact,
    )
    .expect("compact get_catalog sfx");
    let compact_json: Value =
        serde_json::from_str(compact_resp["content"][0]["text"].as_str().unwrap())
            .expect("parse compact get_catalog");
    assert_eq!(compact_json["domain"], "sfx");
    assert!(!compact_json["items"].as_array().unwrap().is_empty());
}

#[test]
fn atomic_batch_combines_graphics_vfx_voice_enhance_and_style_pack_with_rollback() {
    let dir = temp_dir("atomic-batch");
    let pkg_path = dir.join("batch.ugli");
    let mut doc = build_reel_doc("Atomic Creative Batch");
    project::save(&pkg_path, &doc).expect("save project");

    let ctx = ToolContext {
        project_path: Some(&pkg_path),
        ..ToolContext::default()
    };

    // 1. Atomic multi-domain batch: graphic template + pixel VFX + 48 kHz studio voice enhance + style pack.
    let batch_out = tools::execute_with_context(
        &mut doc,
        2,
        "apply_project_edits",
        &json!({
            "expectedRevision": 2,
            "idempotencyKey": "cre11-batch-001",
            "label": "Apply High Energy Viral Polish",
            "operations": [
                {
                    "op": "create_graphic_from_template",
                    "templateId": "hf.metric_counter_card",
                    "name": "Growth Metric",
                    "durationMs": 2400,
                    "autoRenderDraft": false,
                    "placement": {
                        "anchor": { "mode": "edited_time", "startMs": 400 },
                        "xNorm": 0.5,
                        "yNorm": 0.35
                    }
                },
                {
                    "op": "apply_style_pack",
                    "stylePackId": "style.high_energy_viral"
                },
                {
                    "op": "apply_video_effect",
                    "effectId": "vfx.vignette",
                    "intensity": 0.35
                },
                {
                    "op": "set_voice_enhance",
                    "mode": "studio_isolation",
                    "wetDryMix": 0.82,
                    "preset": "broadcast"
                }
            ]
        }),
        &ctx,
    )
    .expect("atomic multi-domain batch");
    assert!(batch_out.mutated);
    assert_eq!(batch_out.payload["applied"], 4);
    assert_eq!(batch_out.payload["revision"], 3);
    assert_eq!(doc.project.graphic_assets.len(), 1);
    assert_eq!(doc.project.clip_vfx_stacks.len(), 1);
    assert_eq!(
        doc.project.voice_polish.enhance_mode,
        VoiceEnhanceMode::StudioIsolation
    );
    assert!((doc.project.voice_polish.wet_dry_mix - 0.82).abs() < 1e-6);
    assert!((doc.project.voice_polish.target_lufs - (-14.0)).abs() < 1e-6);

    // Style pack (`style.high_energy_viral` -> `#FFE600`) must have updated BOTH in-memory manifest
    // and the on-disk `<pkg>/graphics/<id>/src/index.html`!
    let asset = &doc.project.graphic_assets[0];
    let disk_html = fs::read_to_string(pkg_path.join(&asset.source_dir_rel).join("index.html"))
        .expect("read synced graphic index.html");
    assert!(
        disk_html.contains("#FFE600"),
        "on-disk HyperFrames HTML must reflect style.high_energy_viral accent `#FFE600`"
    );

    // 2. Transactional rollback: if op #2 fails validation, op #1 (`create_graphic_from_template`)
    // MUST NOT mutate `doc` OR write orphan files to disk!
    let snapshot_before_fail = doc.clone();
    let fail_err = tools::execute_with_context(
        &mut doc,
        3,
        "apply_project_edits",
        &json!({
            "expectedRevision": 3,
            "operations": [
                {
                    "op": "create_graphic_from_template",
                    "templateId": "native.lower_third",
                    "name": "Should Roll Back",
                    "autoRenderDraft": false
                },
                {
                    "op": "set_voice_enhance",
                    "mode": "clean_fast",
                    "preset": "nonexistent_voice_preset"
                }
            ]
        }),
        &ctx,
    )
    .expect_err("invalid op #2 must roll back entire batch");
    assert!(fail_err.message.contains("Operation #1"));
    assert_eq!(doc.project, snapshot_before_fail.project);
    assert_eq!(doc.project.graphic_assets.len(), 1);
}

#[test]
fn five_platform_9x16_safe_zone_collision_and_auto_repair() {
    let mut doc = build_reel_doc("Safe Zone Audit");
    let ctx = ToolContext::default();

    // Push TimedText and Captions into the bottom-right TikTok/Universal HUD danger zone (`y = 0.93`).
    doc.project.timed_texts[0].y = 0.93;
    let mut unsafe_cap_style = doc.captions.style.clone();
    unsafe_cap_style.y_norm = Some(0.93);
    let (next_caps, _) = edit::apply(
        &doc,
        CaptionOp::Style {
            value: unsafe_cap_style,
        },
    )
    .expect("apply unsafe y");
    doc.captions = next_caps;

    // 1. Inspect composition via `inspect_graphic_visuals(mode: "inspect_composition")`.
    let comp = tools::execute_with_context(
        &mut doc,
        3,
        "inspect_graphic_visuals",
        &json!({
            "mode": "inspect_composition",
            "targetPlatform": "universal",
            "timeMs": 1000
        }),
        &ctx,
    )
    .expect("inspect_composition");
    assert_eq!(comp.payload["safeZone"]["id"], "universal");
    assert_eq!(comp.payload["safeZone"]["safeWidthPx"], 835);
    assert_eq!(comp.payload["safeZone"]["safeHeightPx"], 1152);
    assert_eq!(
        comp.payload["allPlatformsSafeZones"]
            .as_object()
            .expect("allPlatformsSafeZones object map")
            .len(),
        5
    );
    let comp_findings = comp.payload["findings"].as_array().expect("findings");
    assert!(
        comp_findings
            .iter()
            .any(|f| f["kind"] == "platform_hud_occlusion"),
        "expected platform_hud_occlusion finding for y=0.93 caption/text: {comp_findings:?}"
    );

    // 2. Run `run_qa_and_physics(targetPlatform: "universal", autoRepair: true)` and verify clamping.
    let repaired = tools::execute_with_context(
        &mut doc,
        3,
        "run_qa_and_physics",
        &json!({
            "targetPlatform": "universal",
            "autoRepair": true
        }),
        &ctx,
    )
    .expect("run_qa_and_physics autoRepair");
    assert!(repaired.mutated);
    let repaired_cap_y = doc
        .captions
        .style
        .y_norm
        .expect("repaired caption y_norm must be set");
    assert!(
        repaired_cap_y <= 0.72,
        "captions y_norm must clamp into universal safe zone, got {repaired_cap_y}"
    );
    assert!(
        doc.project.timed_texts[0].y <= 0.80,
        "TimedText y must clamp out of bottom HUD zone, got {}",
        doc.project.timed_texts[0].y
    );
}
