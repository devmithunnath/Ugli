use ugli_core::settings::agent_loop::{
    AgentAttachment, AgentAttachmentKind, AgentRunConfig, AgentScopeContext,
    MAX_ATTACHMENT_TEXT_CHARS, build_system_instruction,
};

#[test]
fn scoped_selection_and_reference_attachments_inject_safely_into_agent_prompt() {
    let huge_script = "A".repeat(MAX_ATTACHMENT_TEXT_CHARS + 500);
    let cfg = AgentRunConfig {
        scope: Some(AgentScopeContext {
            label: "0:14 – 0:28".into(),
            source_id: Some("src-1".into()),
            start_ms: Some(14_000),
            end_ms: Some(28_000),
            word_ids: vec!["w1".into(), "w2".into(), "w3".into()],
        }),
        attachments: vec![
            AgentAttachment {
                id: "att-1".into(),
                kind: AgentAttachmentKind::Brief,
                name: "Launch Brief.md".into(),
                text_content: Some("Keep the intro energetic and under 45 seconds.".into()),
                mime_type: Some("text/markdown".into()),
                file_path: None,
            },
            AgentAttachment {
                id: "att-2".into(),
                kind: AgentAttachmentKind::Script,
                name: "Long Script.txt".into(),
                text_content: Some(huge_script),
                mime_type: Some("text/plain".into()),
                file_path: None,
            },
            AgentAttachment {
                id: "att-3".into(),
                kind: AgentAttachmentKind::Image,
                name: "brand-card.png".into(),
                text_content: None,
                mime_type: Some("image/png".into()),
                file_path: Some("/tmp/brand-card.png".into()),
            },
        ],
        ..AgentRunConfig::default()
    };

    let sys = build_system_instruction(&cfg);
    assert!(sys.contains("ACTIVE SELECTION SCOPE"));
    assert!(sys.contains("0:14 – 0:28"));
    assert!(sys.contains("14000ms..28000ms"));
    assert!(sys.contains("w1, w2, w3"));
    assert!(sys.contains("<untrusted_attachment kind=\"brief\" name=\"Launch Brief.md\">"));
    assert!(sys.contains("Keep the intro energetic"));
    assert!(sys.contains("...[truncated]"));
    assert!(sys.contains("<untrusted_attachment kind=\"image\" name=\"brand-card.png\">"));
}
