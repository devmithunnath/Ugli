//! Batch T5 Verification:
//! - Cumulative AI token & cost ledger persists across saves, reopens, version switches, and `Cmd+Z` undo
//! - Zero double-counting when `_usage` measured metadata accompanies an MCP call
//! - Backward-compatible loading of legacy `.ugli` JSON without `ai_usage`
//! - Exact cost math across multiple models and cached vs uncached input tokens
//! - Compact `aiUsage` surfaced in `get_project_summary` & `get_editing_brief` (omitted when zero).
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ugli_core::{
    agent_server::{McpProfile, handle_jsonrpc_with_profile},
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        SourceId,
        ai_usage::{
            AiUsageAccuracy, AiUsageSource, ProjectAiUsageLedger, compute_cost_usd,
            lookup_pricing_rate,
        },
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::{self, Document, read_committed},
    time::{FLICKS_PER_SECOND, FrameRate, Time},
};

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-t5-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Silent;
impl EngineListener for Silent {
    fn on_event(&self, _: EngineEventBatch) {}
}

fn create_fixture(dir: &Path) -> (PathBuf, String) {
    let pkg = dir.join("t5_usage.ugli");
    let mut p = Project::new("T5 Ledger".into(), "default".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(6 * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: dir.join("fake.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 100_000,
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
    p.add_source(src).unwrap();
    project::save(&pkg, &Document::empty(p)).unwrap();
    (pkg, sid.as_uuid().to_string())
}

fn rpc(profile: McpProfile, name: &str, args: Value) -> Value {
    let resp = handle_jsonrpc_with_profile(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        }),
        profile,
    )
    .unwrap();
    assert_ne!(
        resp["result"]["isError"].as_bool(),
        Some(true),
        "tool {name} failed: {resp}"
    );
    let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(txt).unwrap()
}

#[test]
fn pricing_math_and_legacy_deserialization() {
    let sonnet = lookup_pricing_rate(Some("claude-sonnet-4"));
    // 100,000 input (60,000 cached + 40,000 uncached) + 10,000 output:
    // 0.04 * $3.00 ($0.12) + 0.06 * $0.30 ($0.018) + 0.01 * $15.00 ($0.15) = $0.288
    let cost = compute_cost_usd(100_000, 60_000, 10_000, &sonnet);
    assert!((cost - 0.288).abs() < 1e-6, "cost={cost}");

    let flash = lookup_pricing_rate(Some("gemini-2.5-flash"));
    let flash_cost = compute_cost_usd(1_000_000, 500_000, 100_000, &flash);
    // 0.5 * 0.30 + 0.5 * 0.075 + 0.1 * 2.50 = 0.15 + 0.0375 + 0.25 = 0.4375
    assert!(
        (flash_cost - 0.4375).abs() < 1e-6,
        "flash_cost={flash_cost}"
    );

    // Legacy project.json without `ai_usage` field deserializes cleanly with default empty ledger.
    let mut p = Project::new("Legacy".into(), "default".into());
    p.ai_cost_total_usd = 0.0;
    let mut raw: Value = serde_json::to_value(&p).unwrap();
    raw.as_object_mut().unwrap().remove("ai_usage");
    let loaded: Project = serde_json::from_value(raw).unwrap();
    assert_eq!(loaded.ai_usage, ProjectAiUsageLedger::default());
    assert!(loaded.ai_usage.compact_summary().is_none());
}

#[test]
fn mcp_accounting_no_double_count_version_switch_and_undo_persistence() {
    let tmp = TempDirGuard::new();
    let (pkg, src_id) = create_fixture(tmp.path());
    let pkg_str = pkg.to_string_lossy().to_string();

    // Untouched project has no aiUsage in brief before first call.
    let brief0 = rpc(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg_str }),
    );
    assert!(brief0.get("aiUsage").is_none());

    // After call 1 (`get_editing_brief`), ledger recorded 1 estimated call + 1 local 0-token op,
    // WITHOUT bumping agent_revision!
    let doc1 = read_committed(&pkg).unwrap();
    assert_eq!(doc1.captions.agent_revision, 0);
    assert_eq!(doc1.project.ai_usage.total_calls, 1);
    assert_eq!(doc1.project.ai_usage.total_local_zero_token_ops, 1);
    assert!(doc1.project.ai_usage.has_estimated_entries);
    assert!(!doc1.project.ai_usage.has_measured_entries);

    // Call 2: Mutating edit WITH explicit `_usage` measured metadata => MUST NOT double-count!
    let prev_calls = doc1.project.ai_usage.total_calls;
    let prev_in = doc1.project.ai_usage.total_input_tokens;
    let prev_out = doc1.project.ai_usage.total_output_tokens;
    rpc(
        McpProfile::Compact,
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "_usage": {
                "client": "claude-code",
                "model": "claude-sonnet-4",
                "inputTokens": 4200,
                "cachedInputTokens": 2000,
                "outputTokens": 350
            },
            "operations": [
                { "op": "split_clip", "sourceId": src_id, "atMs": 2500.0 },
                { "op": "set_voice_polish", "enabled": true, "targetLufs": -14.0 }
            ]
        }),
    );

    let doc2 = read_committed(&pkg).unwrap();
    assert_eq!(
        doc2.project.ai_usage.total_calls,
        prev_calls + 1,
        "zero double counting"
    );
    assert_eq!(doc2.project.ai_usage.total_input_tokens, prev_in + 4200);
    assert_eq!(doc2.project.ai_usage.total_cached_input_tokens, 2000);
    assert_eq!(doc2.project.ai_usage.total_output_tokens, prev_out + 350);
    assert_eq!(doc2.project.ai_usage.accuracy_label(), "mixed");
    assert_eq!(
        doc2.project.ai_usage.entries.last().unwrap().source,
        AiUsageSource::McpMeasured
    );
    assert_eq!(
        doc2.project.ai_usage.entries.last().unwrap().accuracy,
        AiUsageAccuracy::Measured
    );
    assert!(doc2.project.ai_usage.total_local_zero_token_ops >= 3);

    // Call 3: Create & switch versions — cumulative usage persists cleanly across version switch!
    let ver = rpc(
        McpProfile::Compact,
        "manage_versions",
        json!({ "project": pkg_str, "action": "create", "name": "Alt Hook" }),
    );
    let ver_id = ver["version"]["id"].as_str().unwrap().to_string();
    rpc(
        McpProfile::Compact,
        "manage_versions",
        json!({ "project": pkg_str, "action": "switch", "id": ver_id }),
    );
    let doc_after_switch = read_committed(&pkg).unwrap();
    assert!(doc_after_switch.project.ai_usage.total_tokens > 4550);

    // Call 4: Open in native Engine, perform an edit, then Cmd+Z undo — usage MUST NOT revert!
    let usage_before_undo = doc_after_switch.project.ai_usage.clone();
    let engine = Engine::open_project("/tmp".into(), pkg_str.clone(), Arc::new(Silent)).unwrap();
    let snap0 = engine.snapshot().unwrap();
    let parsed_usage: ProjectAiUsageLedger =
        serde_json::from_str(&snap0.project.ai_usage_json).unwrap();
    assert_eq!(parsed_usage.total_tokens, usage_before_undo.total_tokens);

    engine
        .execute_tool_json(
            "set_captions_enabled".into(),
            json!({ "enabled": true }).to_string(),
        )
        .unwrap();
    engine.undo_review(false).unwrap();
    let snap_after_undo = engine.snapshot().unwrap();
    let usage_after_undo: ProjectAiUsageLedger =
        serde_json::from_str(&snap_after_undo.project.ai_usage_json).unwrap();
    assert_eq!(
        usage_after_undo.total_tokens, usage_before_undo.total_tokens,
        "Cmd+Z undo must never erase recorded AI token usage"
    );

    // Call 5: `get_editing_brief` now includes compact `aiUsage`!
    let brief_final = rpc(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg_str }),
    );
    assert!(brief_final["aiUsage"]["inTok"].as_u64().unwrap() > 0);
    assert!(brief_final["aiUsage"]["estUsd"].as_f64().unwrap() > 0.0);
    assert_eq!(brief_final["aiUsage"]["accuracy"].as_str(), Some("mixed"));
}
