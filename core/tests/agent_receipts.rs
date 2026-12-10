use serde_json::json;
use std::sync::atomic::AtomicBool;
use ugli_core::{
    model::project::Project,
    project::Document,
    settings::agent_loop::{
        AgentRunConfig, ReasoningEffort, append_conversation_turn, build_system_instruction,
        run_agent_loop_with_completer,
    },
    tools::ToolContext,
};

#[test]
fn reasoning_effort_and_turn_receipts_track_tokens_latency_and_persist_in_conversation() {
    let mut doc = Document::empty(Project::new("Receipts Test".into(), "default".into()));
    let cfg = AgentRunConfig {
        reasoning_effort: ReasoningEffort::Deep,
        model_override: Some("claude-sonnet-4".into()),
        max_turns: ReasoningEffort::Deep.recommended_max_turns(),
        ..AgentRunConfig::default()
    };
    let sys = build_system_instruction(&cfg);
    assert!(sys.contains("REASONING MODE (High)"));
    assert!(sys.contains("verify"));

    let cancel = AtomicBool::new(false);
    let mut turn_num = 0usize;
    let outcome = run_agent_loop_with_completer(
        &mut doc,
        1,
        "Check my project summary",
        &cfg,
        &ToolContext::default(),
        &cancel,
        |_instruction, _payload, _schema, _frame| {
            turn_num += 1;
            if turn_num == 1 {
                Ok(json!({
                    "action": "call_tools",
                    "calls": [{ "name": "get_project_summary", "arguments": {} }]
                }))
            } else {
                Ok(json!({
                    "action": "final",
                    "reply": "Everything looks good!",
                    "undoLabel": "Check project",
                    "summaryPills": ["Checked project"]
                }))
            }
        },
    )
    .unwrap();

    assert_eq!(outcome.turns, 2);
    assert_eq!(outcome.receipt.reasoning_effort, ReasoningEffort::Deep);
    assert_eq!(outcome.receipt.model_id.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(outcome.receipt.tool_calls, 1);
    assert!(outcome.receipt.estimated_input_tokens > 0);
    assert!(outcome.receipt.estimated_output_tokens > 0);
    assert!(
        outcome
            .receipt
            .summary_line
            .contains("claude-sonnet-4 · High")
    );
    assert!(outcome.receipt.summary_line.contains("1 step"));

    append_conversation_turn(&mut doc, "Check my project summary", &outcome);
    let msgs = doc.conversation["messages"].as_array().unwrap();
    let last = msgs.last().unwrap();
    assert_eq!(last["receipt"]["toolCalls"], 1);
    assert_eq!(last["receipt"]["reasoningEffort"], "deep");
}
