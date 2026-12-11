//! M3 Verification Suite:
//! - MCP `--profile compact` & `--profile full` tool schemas, zero `fc_*` prefixes, compact budget <= 18 KB
//! - `project`-optional global Editing DNA access across both profiles (A/B parity)
//! - Compact `get_editing_brief` auto-injection (~120–200 tokens when configured, 0 bytes when empty)
//! - Validation rollback & error safety
use chrono::Utc;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use ugli_core::{
    agent_server::{McpProfile, handle_jsonrpc_with_profile, mcp_tools_for_profile},
    audio::library::AudioClipKind,
    memory::{PLAYBOOK_REELS_9X16_ID, set_editing_dna_dir_override},
    model::{
        SourceId,
        audio_mix::{AudioEndMode, AudioTrackClip},
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::{Document, save},
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context},
};
use uuid::Uuid;

struct DnaDirGuard;
impl Drop for DnaDirGuard {
    fn drop(&mut self) {
        set_editing_dna_dir_override(None);
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-dna-m3-{label}-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn call_mcp(profile: McpProfile, name: &str, arguments: Value) -> (bool, Value) {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments
        }
    });
    let resp = handle_jsonrpc_with_profile(req, profile).expect("jsonrpc response");
    let is_err = resp["result"]["isError"].as_bool().unwrap_or(false);
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("{}");
    let parsed: Value = serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw": text }));
    (is_err, parsed)
}

fn create_saved_reel(dir: &Path, name: &str) -> PathBuf {
    let mut project =
        Project::with_canvas(name.into(), "default".into(), ProjectCanvas::Vertical9x16);
    let sid = SourceId::new();
    let dur = Time(15 * FLICKS_PER_SECOND);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: std::env::temp_dir().join("m3-reel.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 2048,
                modified_at: Utc::now(),
                duration: dur,
            },
            duration: dur,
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
        })
        .unwrap();
    project.voice_polish.enabled = true;
    project.voice_polish.target_lufs = -15.5;
    project.audio_clips.push(AudioTrackClip {
        id: "mus-1".into(),
        library_id: None,
        asset_path: "/tmp/bed.wav".into(),
        title: "Bed".into(),
        kind: AudioClipKind::Music,
        start_flicks: 0,
        end_flicks: 15 * FLICKS_PER_SECOND,
        source_offset_flicks: 0,
        gain_db: -21.0,
        ducking_db: -12.0,
        fade_in_ms: 500,
        fade_out_ms: 800,
        loop_to_fit: true,
        muted: false,
        anchor: None,
        label: None,
        end_mode: AudioEndMode::MusicalSting,
        ..Default::default()
    });
    let mut doc = Document::empty(project);
    doc.captions.enabled = true;
    doc.captions.style.preset = "bold".into();
    doc.captions.style.max_words_per_cue = Some(3);
    let pkg = dir.join(format!("{name}.ugli"));
    save(&pkg, &doc).unwrap();
    pkg
}

#[test]
fn mcp_schemas_project_optional_and_compact_budget_under_18kb() {
    let full_tools = mcp_tools_for_profile(McpProfile::Full);
    let compact_tools = mcp_tools_for_profile(McpProfile::Compact);

    // Compact profile must stay strictly <= 18 KB!
    let compact_bytes = serde_json::to_vec(&compact_tools).unwrap().len();
    assert!(
        compact_bytes <= 18_000,
        "compact tools/list schema exceeded 18 KB budget: {compact_bytes} B"
    );

    // Every new Editing DNA tool appears in Full with no fc_* prefix and project NOT required.
    let global_dna_tools = [
        "get_editing_dna",
        "update_brand_kit",
        "upsert_style_playbook",
        "delete_style_playbook",
        "dismiss_learned_rule",
        "extract_style_profile",
        "export_style_profile",
        "import_style_profile",
    ];
    for tool_name in global_dna_tools {
        let spec = full_tools
            .iter()
            .find(|t| t["name"].as_str() == Some(tool_name))
            .unwrap_or_else(|| panic!("missing `{tool_name}` in full MCP tools"));
        assert!(!tool_name.starts_with("fc_"));
        let req = spec["inputSchema"]["required"].as_array();
        let project_required = req
            .map(|arr| arr.iter().any(|v| v.as_str() == Some("project")))
            .unwrap_or(false);
        assert!(
            !project_required,
            "`{tool_name}` must keep `project` OPTIONAL in full MCP profile"
        );
    }

    // `manage_memory_and_notes` in compact profile must NOT require `project`!
    let mem_tool = compact_tools
        .iter()
        .find(|t| t["name"].as_str() == Some("manage_memory_and_notes"))
        .expect("manage_memory_and_notes in compact");
    let req = mem_tool["inputSchema"]["required"].as_array().unwrap();
    assert!(
        !req.iter().any(|v| v.as_str() == Some("project")),
        "manage_memory_and_notes must make `project` optional in compact profile"
    );
}

#[test]
fn project_optional_global_dna_compact_full_parity_and_brief_auto_injection() {
    let dir = temp_dir("parity-brief");
    set_editing_dna_dir_override(Some(dir.clone()));
    let _guard = DnaDirGuard;

    let pkg = create_saved_reel(&dir, "LaunchReel");
    let pkg_str = pkg.to_string_lossy().to_string();

    // 1. Before any DNA configuration, get_editing_brief omits `editingDna` (0 extra bytes!).
    let (is_err, brief_empty) = call_mcp(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg_str }),
    );
    assert!(!is_err);
    assert!(
        brief_empty.get("editingDna").is_none(),
        "unconfigured DNA must add 0 bytes to get_editing_brief"
    );

    // 2. Update global Brand Kit via COMPACT without passing `project`!
    let (is_err, bk_out) = call_mcp(
        McpProfile::Compact,
        "manage_memory_and_notes",
        json!({
            "action": "update_brand_kit",
            "params": {
                "displayName": "Mithun",
                "roleOrTagline": "Founder · Ugli",
                "handleOrUrl": "ugli.video",
                "defaultCtaText": "Try Ugli",
                "primaryAccentHex": "#FF5500"
            }
        }),
    );
    assert!(!is_err, "compact update_brand_kit failed: {bk_out}");
    assert_eq!(bk_out["brandKit"]["displayName"], "Mithun");

    // 3. Upsert `reels_9x16` playbook via FULL without passing `project`!
    let (is_err, pb_out) = call_mcp(
        McpProfile::Full,
        "upsert_style_playbook",
        json!({
            "id": PLAYBOOK_REELS_9X16_ID,
            "name": "Reels 9:16",
            "preferences": {
                "defaultMusicGainDb": -21.0,
                "captionMaxWords": 3,
                "activeWordHighlight": true
            },
            "pinnedNotes": ["Always keep hook under 3s"]
        }),
    );
    assert!(!is_err, "full upsert_style_playbook failed: {pb_out}");

    // 4. Verify A/B parity: `get_editing_dna` (NO `project`!) returns identical state on compact & full.
    let (err_c, dna_c) = call_mcp(
        McpProfile::Compact,
        "manage_memory_and_notes",
        json!({ "action": "get_editing_dna" }),
    );
    let (err_f, dna_f) = call_mcp(McpProfile::Full, "get_editing_dna", json!({}));
    assert!(!err_c && !err_f);
    assert_eq!(dna_c["brandKit"], dna_f["brandKit"]);
    assert_eq!(dna_c["playbooks"], dna_f["playbooks"]);

    // 5. Extract style profile from saved `.ugli` project with 0 LLM tokens (NO `project` param!).
    let (err_ext, ext_out) = call_mcp(
        McpProfile::Compact,
        "manage_memory_and_notes",
        json!({
            "action": "extract_style_from_projects",
            "params": {
                "projects": [pkg_str],
                "saveAsPlaybookName": "Extracted Launch"
            }
        }),
    );
    assert!(!err_ext, "extract_style_from_projects failed: {ext_out}");
    assert_eq!(ext_out["llmTokensUsed"], 0);
    assert_eq!(ext_out["savedPlaybookId"], "extracted_launch");

    // 6. Export `.uglistyle` via compact and import via full with nameOverride.
    let (err_exp, exp_out) = call_mcp(
        McpProfile::Compact,
        "manage_memory_and_notes",
        json!({
            "action": "export_style_file",
            "params": { "playbookId": PLAYBOOK_REELS_9X16_ID, "includeBrandKit": false }
        }),
    );
    assert!(!err_exp);
    let raw_uglistyle = exp_out["uglistyleJson"].as_str().unwrap();
    assert!(!raw_uglistyle.contains("Mithun"));

    let (err_imp, imp_out) = call_mcp(
        McpProfile::Full,
        "import_style_profile",
        json!({ "rawJson": raw_uglistyle, "nameOverride": "Shared Team Reels" }),
    );
    assert!(!err_imp, "import_style_profile failed: {imp_out}");
    assert_eq!(imp_out["playbook"]["id"], "shared_team_reels");

    // 7. `get_editing_brief` now auto-injects compact `editingDna` (~120–200 tokens)!
    let (err_brief, brief) = call_mcp(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg_str }),
    );
    assert!(!err_brief);
    let dna_block = &brief["editingDna"];
    assert_eq!(dna_block["brandKit"]["name"], "Mithun");
    assert_eq!(dna_block["brandKit"]["handle"], "ugli.video");
    assert_eq!(dna_block["activePlaybook"], PLAYBOOK_REELS_9X16_ID);
    assert_eq!(dna_block["resolvedDefaults"]["defaultMusicGainDb"], -21.0);
    assert_eq!(dna_block["resolvedDefaults"]["captionMaxWords"], 3);
    assert_eq!(dna_block["pinnedRules"][0], "Always keep hook under 3s");
    let dna_bytes = serde_json::to_vec(dna_block).unwrap().len();
    assert!(
        dna_bytes <= 1024,
        "compact editingDna brief block should stay <= 1 KB, got {dna_bytes} B"
    );

    // 8. Validation rollback on invalid project override leaves Document untouched!
    let mut doc = Document::empty(Project::new("Rollback Check".into(), "default".into()));
    let before = doc.clone();
    let bad = execute_with_context(
        &mut doc,
        0,
        "set_project_style_override",
        &json!({ "preferences": { "defaultMusicGainDb": 999.0 } }),
        &ToolContext::default(),
    );
    assert!(bad.is_err());
    assert_eq!(
        doc.project.project_style_override,
        before.project.project_style_override
    );

    // Refuses deleting built-in playbook.
    let (err_del, _) = call_mcp(
        McpProfile::Full,
        "delete_style_playbook",
        json!({ "playbookId": PLAYBOOK_REELS_9X16_ID }),
    );
    assert!(err_del);

    let _ = std::fs::remove_dir_all(&dir);
}
