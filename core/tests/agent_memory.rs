use serde_json::json;
use ugli_core::{
    model::project::Project,
    project::Document,
    settings::{
        agent_loop::{AgentRunConfig, build_system_instruction},
        memory::StyleMemoryStore,
    },
    tools,
};

#[test]
fn opt_in_style_memory_learns_from_repeated_signals_promotes_rules_and_clears() {
    let mut doc = Document::empty(Project::new("Style Memory".into(), "default".into()));

    // Default opt-out: signals are NOT recorded until creator enables learning
    let ignored = tools::execute_on_document(
        &mut doc,
        1,
        "record_edit_feedback",
        &json!({
            "kind": "cut_undone",
            "patternKey": "keep_demo_pauses",
            "summary": "Keep brief pauses during screen demos",
            "timeMs": 4200
        }),
    )
    .unwrap();
    assert!(!ignored.mutated);
    assert_eq!(ignored.payload["recorded"], false);

    // Enable opt-in style learning
    tools::execute_on_document(
        &mut doc,
        1,
        "set_style_memory_enabled",
        &json!({ "enabled": true }),
    )
    .unwrap();

    // Two repeated undo signals trigger a reviewable preference suggestion with playable timestamp!
    for t in [4200_i64, 9800_i64] {
        tools::execute_on_document(
            &mut doc,
            2,
            "record_edit_feedback",
            &json!({
                "kind": "cut_undone",
                "patternKey": "keep_demo_pauses",
                "summary": "Keep brief pauses during screen demos",
                "timeMs": t
            }),
        )
        .unwrap();
    }

    let listed = tools::execute_on_document(&mut doc, 3, "list_style_memory", &json!({})).unwrap();
    let store: StyleMemoryStore =
        serde_json::from_value(listed.payload["styleMemory"].clone()).unwrap();
    assert!(store.enabled);
    assert_eq!(store.suggestions.len(), 1);
    assert_eq!(store.suggestions[0].example_time_ms, Some(9800));

    // Accept the suggestion -> moves to accepted_rules and injects into Agent system prompt!
    let sug_id = store.suggestions[0].id.clone();
    let acc = tools::execute_on_document(
        &mut doc,
        3,
        "accept_learned_rule",
        &json!({ "suggestionId": sug_id }),
    )
    .unwrap();
    assert!(acc.mutated);
    assert_eq!(acc.payload["totalAcceptedRules"], 1);

    let cfg = AgentRunConfig {
        style_memory_rules: vec!["Keep brief pauses during screen demos".into()],
        ..AgentRunConfig::default()
    };
    let sys = build_system_instruction(&cfg);
    assert!(sys.contains("LEARNED CREATOR STYLE PREFERENCES"));
    assert!(sys.contains("Keep brief pauses during screen demos"));

    // Clear wipes everything cleanly
    let cleared =
        tools::execute_on_document(&mut doc, 4, "clear_style_memory", &json!({})).unwrap();
    assert!(cleared.mutated);
    let after = tools::execute_on_document(&mut doc, 5, "list_style_memory", &json!({})).unwrap();
    let after_store: StyleMemoryStore =
        serde_json::from_value(after.payload["styleMemory"].clone()).unwrap();
    assert!(after_store.signals.is_empty());
    assert!(after_store.suggestions.is_empty());
    assert!(after_store.accepted_rules.is_empty());
}
