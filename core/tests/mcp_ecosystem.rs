mod common;

use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    thread,
};
use ugli_core::{
    agent_server::{handle_http_connection, serve_http},
    settings::{McpClientTarget, generate_mcp_config_snippet, register_mcp_client_at},
};
use uuid::Uuid;

#[test]
fn multi_client_mcp_registration_and_loopback_http_transport_work_securely() {
    // 1. Register all 6 supported MCP clients in a temp home directory
    let home = std::env::temp_dir().join(format!("ugli-agt11-{}", Uuid::now_v7()));
    fs::create_dir_all(&home).unwrap();
    let bin = PathBuf::from("/opt/other-host/bin/ugli-mcp");

    for client in McpClientTarget::ALL {
        let snippet = generate_mcp_config_snippet(client, &bin);
        assert!(snippet.is_object());
        let cfg_path = register_mcp_client_at(client, &home, &bin).unwrap();
        assert!(cfg_path.is_file(), "config missing for {:?}", client);
        let content = fs::read_to_string(&cfg_path).unwrap();
        assert!(content.contains("ugli-mcp"));
        if let Some(skills_dir) = client.skills_root(&home) {
            for skill_name in [
                "ugli",
                "ugli-clean",
                "ugli-polish",
                "ugli-shorts",
                "ugli-templates",
            ] {
                assert!(
                    skills_dir.join(skill_name).join("SKILL.md").is_file(),
                    "skill {skill_name} missing for {:?}",
                    client
                );
            }
        }
    }
    let _ = fs::remove_dir_all(&home);

    // 2. Non-loopback HTTP bind is strictly rejected
    let non_loopback = serve_http("0.0.0.0:47299", "secret-token");
    assert!(non_loopback.is_err());

    // 3. Loopback HTTP transport enforces Bearer token auth & serves tools/list
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "ugli-test-bearer-123";
    let handle = thread::spawn(move || {
        for _ in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            handle_http_connection(stream, token).unwrap();
        }
    });

    // Request 1: Missing bearer token -> 401 Unauthorized
    {
        let mut s = TcpStream::connect(addr).unwrap();
        let body = json!({"jsonrpc":"2.0","id":1,"method":"ping"}).to_string();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 401 Unauthorized"), "resp={resp}");
    }

    // Request 2: Valid bearer token -> 200 OK with full Wave 1..5 tools & zero fc_* prefixes
    {
        let mut s = TcpStream::connect(addr).unwrap();
        let body = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{}",
            token,
            body.len(),
            body
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");
        let json_body = resp.split("\r\n\r\n").nth(1).unwrap();
        let parsed: Value = serde_json::from_str(json_body).unwrap();
        let tools = parsed["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.len() >= 55, "expected 55+ tools, got {}", names.len());
        for expected in [
            "get_cut_transcript",
            "generate_auto_zooms",
            "generate_auto_layouts",
            "verify_cut_seams",
            "verify_export_file",
            "create_version",
            "add_media_overlay",
            "set_clip_filters",
            "list_text_templates",
            "apply_text_template",
            "list_audio_library",
            "list_audio_clips",
            "add_audio_clip",
            "update_audio_clip",
            "delete_audio_clip",
            "list_filter_presets",
            "apply_filter_preset",
            "clear_clip_filter",
            "list_transition_presets",
            "list_transitions",
            "set_transition",
            "delete_transition",
            "apply_transition_to_all",
            "list_video_templates",
            "get_video_template",
            "apply_video_template",
        ] {
            assert!(names.contains(&expected), "missing MCP tool {expected}");
        }
        assert!(
            ugli_core::tools::registry_specs()
                .iter()
                .all(|t| !t.name.starts_with("fc_")),
            "no new canonical tool may use legacy fc_ prefix"
        );
    }

    handle.join().unwrap();
}

#[test]
fn mcp_initialize_instructions_prompts_and_active_project_hint_work_together() {
    use ugli_core::{
        agent_server::handle_jsonrpc,
        settings::{set_active_project_hint, set_active_project_hint_file_override},
    };

    let tmp = std::env::temp_dir().join(format!("ugli-mcp-prompts-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let hint_file = tmp.join("active_project.json");
    let project_pkg = tmp.join("Demo.ugli");
    fs::create_dir_all(&project_pkg).unwrap();

    // Point the hint file to our isolated temp path for this test.
    set_active_project_hint_file_override(Some(hint_file));

    // 1. initialize returns capabilities.prompts and instructions guardrails
    let init = handle_jsonrpc(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2025-11-25"}
    }))
    .unwrap();
    assert!(init["result"]["capabilities"]["prompts"].is_object());
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("get_active_project"));
    assert!(instructions.contains("ffmpeg"));

    // 2. prompts/list exposes all 5 built-in editing prompts (including Orion video templates)
    let list = handle_jsonrpc(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "prompts/list"
    }))
    .unwrap();
    let names: Vec<&str> = list["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    let mut expected = vec!["edit", "clean", "polish", "shorts", "template"];
    expected.extend(ugli_core::model::templates::LAUNCH_VIDEO_TEMPLATE_IDS);
    assert_eq!(names, expected);

    // 3. prompts/get injects the currently open project hint automatically
    set_active_project_hint(
        Some(project_pkg.to_string_lossy().into_owned()),
        Some("Product Demo".into()),
    );
    let got = handle_jsonrpc(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "prompts/get",
        "params": {
            "name": "edit",
            "arguments": {"goal": "Trim fillers and add intro title"}
        }
    }))
    .unwrap();
    let msg = got["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(msg.contains("Product Demo"));
    assert!(msg.contains(&project_pkg.to_string_lossy().into_owned()));
    assert!(msg.contains("Trim fillers and add intro title"));

    // 4. get_active_project schema does not require `project`, and returns clean hint when cleared
    let tools = handle_jsonrpc(json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/list"
    }))
    .unwrap();
    let active_spec = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "get_active_project")
        .unwrap();
    assert!(active_spec["inputSchema"].get("required").is_none());

    set_active_project_hint(None, None);
    let empty_active = handle_jsonrpc(json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {"name": "get_active_project", "arguments": {}}
    }))
    .unwrap();
    let active_text = empty_active["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(active_text.contains("list_projects"));

    set_active_project_hint_file_override(None);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_executes_all_d53_features_without_ui_end_to_end() {
    use ugli_core::{
        agent_server::handle_jsonrpc,
        model::project::Project,
        project::{self, Document},
        settings::{agent_loop::AgentRunConfig, dsp_router::try_execute_local_dsp},
        time::FLICKS_PER_SECOND,
        tools::ToolContext,
    };

    let call = |name: &str, arguments: Value| -> Value {
        let resp = handle_jsonrpc(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .expect("jsonrpc response");
        assert!(
            resp["result"]["isError"].as_bool() != Some(true),
            "MCP tool `{name}` failed: {}",
            resp["result"]["content"][0]["text"]
        );
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).expect("valid JSON payload")
    };

    // 1. All built-in catalog tools work over MCP WITHOUT requiring a project path
    let listed = call("list_video_templates", json!({}));
    assert!(
        listed["count"].as_u64().unwrap_or(0) >= 8,
        "expected >= 8 built-in video templates, got {}",
        listed["count"]
    );
    let listed_ids: Vec<&str> = listed["templates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    for expected_id in ugli_core::model::templates::LAUNCH_VIDEO_TEMPLATE_IDS {
        assert!(
            listed_ids.contains(&expected_id),
            "missing launch video template `{expected_id}` in {listed_ids:?}"
        );
    }
    assert_eq!(
        call("list_video_templates", json!({"category": "landscape16x9"}))["count"],
        0
    );
    assert_eq!(
        call(
            "get_video_template",
            json!({"templateId": "show_result_first"})
        )["template"]["id"],
        "show_result_first"
    );
    // Retired legacy ID returns stable retired_template error over MCP
    let retired_resp = handle_jsonrpc(json!({
        "jsonrpc": "2.0",
        "id": 201,
        "method": "tools/call",
        "params": {
            "name": "get_video_template",
            "arguments": {"templateId": "  ORION_VIRAL_HOOK  "}
        }
    }))
    .unwrap();
    assert_eq!(retired_resp["result"]["isError"], true);
    assert!(
        retired_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("retired_template")
    );
    assert_eq!(call("list_text_templates", json!({}))["count"], 10);
    assert_eq!(call("list_audio_library", json!({}))["count"], 46);
    assert_eq!(call("list_filter_presets", json!({}))["count"], 8);
    assert_eq!(call("list_transition_presets", json!({}))["count"], 11);

    // 2. MCP `template` prompt resolves cleanly with active recipes
    let tpl_prompt = handle_jsonrpc(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "prompts/get",
        "params": {
            "name": "template",
            "arguments": {"templateId": "show_result_first", "hookTitle": "WORKING PROOF"}
        }
    }))
    .unwrap();
    let prompt_text = tpl_prompt["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(prompt_text.contains("plan_video_template"));
    assert!(prompt_text.contains("apply_video_template"));
    assert!(prompt_text.contains("show_result_first"));

    // 3. Create a real 2-clip .ugli project on disk & exercise Reel recipes + creative tools via MCP
    let pkg = std::env::temp_dir().join(format!("ugli-mcp-d53-{}.ugli", Uuid::now_v7()));
    let mut p = Project::new("Headless MCP Project".into(), "natural".into());
    p.canvas = ugli_core::model::project::ProjectCanvas::Vertical9x16;
    let s1 = common::source(0, 8 * FLICKS_PER_SECOND);
    let s2 = common::source(1, 6 * FLICKS_PER_SECOND);
    let s1_id = s1.id.as_uuid().to_string();
    p.add_source(s1).unwrap();
    p.add_source(s2).unwrap();
    project::save(&pkg, &Document::empty(p)).unwrap();
    let project_arg = pkg.to_string_lossy().into_owned();

    // 3a. Read-only plan_video_template + apply_video_template (editable child version) + revise via MCP
    let planned = call(
        "plan_video_template",
        json!({
            "project": project_arg,
            "templateId": "one_line_one_moment",
            "premiseLine": "WATCH THIS",
            "selectedRange": {
                "sourceId": s1_id,
                "startFlicks": 0,
                "endFlicks": 6 * FLICKS_PER_SECOND
            }
        }),
    );
    let plan_id = planned["plan"]["planId"].as_str().unwrap().to_string();
    let applied = call(
        "apply_video_template",
        json!({
            "project": project_arg,
            "templateId": "one_line_one_moment",
            "planId": plan_id,
            "idempotencyKey": "mcp-apply-1"
        }),
    );
    assert_eq!(applied["receipt"]["templateId"], "one_line_one_moment");
    assert!(applied["receipt"]["childVersionId"].is_string());
    assert_eq!(applied["receipt"]["musicClipAdded"], true);

    let revised = call(
        "revise_video_template",
        json!({
            "project": project_arg,
            "muteMusic": true,
            "premiseLine": "UPDATED LINE"
        }),
    );
    assert_eq!(revised["receipt"]["musicMuted"], true);
    assert_eq!(revised["receipt"]["hookText"], "UPDATED LINE");

    // 3b. Verify get_project_summary & get_project_state reflect the applied child version
    let summary = call("get_project_summary", json!({"project": project_arg}));
    assert_eq!(
        summary["appliedTemplate"]["templateId"],
        "one_line_one_moment"
    );

    let state = call("get_project_state", json!({"project": project_arg}));
    assert_eq!(
        state["appliedTemplate"]["templateId"],
        "one_line_one_moment"
    );
    assert!(!state["audioClips"].as_array().unwrap().is_empty());

    // Switch back to the untouched 2-clip parent version before exercising multi-clip transitions
    let parent_id = applied["receipt"]["parentVersionId"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        "switch_version",
        json!({"project": project_arg, "id": parent_id}),
    );

    // 3c. Apply a CapCut-style text template via MCP
    let text_res = call(
        "apply_text_template",
        json!({
            "project": project_arg,
            "templateId": "pulp_highlight_pill",
            "text": "KEY TAKEAWAY",
            "startMs": 1000,
            "endMs": 3000
        }),
    );
    assert_eq!(text_res["timedText"]["text"], "KEY TAKEAWAY");

    // 3d. Add, update & delete an A2 audio SFX clip using ONLY libraryId (no local file path!)
    let sfx_res = call(
        "add_audio_clip",
        json!({
            "project": project_arg,
            "libraryId": "sfx_chime",
            "startMs": 5000,
            "gainDb": -8.0
        }),
    );
    let sfx_id = sfx_res["audioClip"]["id"].as_str().unwrap().to_string();
    let upd_res = call(
        "update_audio_clip",
        json!({
            "project": project_arg,
            "id": sfx_id,
            "gainDb": -6.0
        }),
    );
    assert_eq!(upd_res["audioClip"]["gainDb"], -6.0);
    let _ = call(
        "delete_audio_clip",
        json!({"project": project_arg, "id": sfx_id}),
    );

    // 3e. Apply & clear visual filter presets via MCP
    let filter_res = call(
        "apply_filter_preset",
        json!({
            "project": project_arg,
            "presetId": "cinema_teal",
            "scope": "all",
            "intensity": 0.85
        }),
    );
    assert_eq!(filter_res["appliedCount"], 2);
    let _ = call(
        "clear_clip_filter",
        json!({"project": project_arg, "sourceId": s1_id}),
    );

    // 3f. Set, apply-to-all, and delete clip transitions via MCP
    let tr_res = call(
        "set_transition",
        json!({
            "project": project_arg,
            "seamIndex": 0,
            "kind": "slide_left",
            "durationMs": 350
        }),
    );
    assert_eq!(tr_res["transition"]["kind"], "slide_left");
    let tr_all = call(
        "apply_transition_to_all",
        json!({
            "project": project_arg,
            "kind": "cross_dissolve",
            "durationMs": 420
        }),
    );
    assert_eq!(tr_all["appliedCount"], 1);
    let _ = call(
        "delete_transition",
        json!({"project": project_arg, "seamIndex": 0}),
    );
    let tr_list = call("list_transitions", json!({"project": project_arg}));
    assert!(tr_list["transitions"].as_array().unwrap().is_empty());

    // 4. Verify in-app Local DSP fast-path router never intercepts creative D53 requests
    let mut doc = project::read_committed(&pkg).unwrap();
    let cfg = AgentRunConfig::default();
    let ctx = ToolContext::default();
    for prompt in [
        "Apply the Orion Viral Hook template",
        "Add a cross dissolve transition between clips",
        "Apply the warm film filter to all clips",
        "Add a whoosh sound effect on the A2 audio track",
    ] {
        assert!(
            try_execute_local_dsp(&mut doc, 0, prompt, &cfg, &ctx).is_none(),
            "creative D53 prompt `{prompt}` must route to Creative Director, not mechanical DSP"
        );
    }

    let _ = fs::remove_dir_all(&pkg);
}
