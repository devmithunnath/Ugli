use serde_json::json;
use std::{fs, path::PathBuf};
use ugli_core::{
    model::project::Project,
    project::Document,
    settings::skills::{CustomSkillsFile, EditingSkill, builtin_skills, resolve_slash_command},
    tools,
};
use uuid::Uuid;

#[test]
fn builtin_and_custom_skills_resolve_slash_commands_and_roundtrip_via_tools() {
    let builtins = builtin_skills();
    assert!(builtins.len() >= 14);
    for cmd in [
        "clean",
        "teaser",
        "polish",
        "captions",
        "hooks",
        "sfx",
        "qa",
        "style-clone",
        "motion",
        "retention",
        "color",
        "broll",
        "repurpose",
        "launch-demo",
    ] {
        assert!(
            resolve_slash_command(&format!("/{cmd}"), &builtins).is_some(),
            "missing built-in skill slash command `/{cmd}`"
        );
    }
    let (matched, expanded) =
        resolve_slash_command("/polish keep the intro snappy", &builtins).unwrap();
    assert_eq!(matched.slash_command, "polish");
    assert!(expanded.contains("Auto Polish Demo"));
    assert!(expanded.contains("keep the intro snappy"));

    // Persist custom skill file on disk
    let tmp = std::env::temp_dir().join(format!("ugli-skills-{}.json", Uuid::now_v7()));
    let mut store = CustomSkillsFile::default();
    store.skills.push(EditingSkill {
        id: "sk-1".into(),
        slash_command: "changelog".into(),
        name: "Weekly Changelog".into(),
        description: "Crisp 90s product update.".into(),
        instructions: "Cut pauses, add chapter titles, verify seams.".into(),
        built_in: false,
        suggested_tools: vec!["run_auto_cleanup".into()],
    });
    store.save(&tmp).unwrap();
    let reloaded = CustomSkillsFile::load(&tmp).unwrap();
    let _ = fs::remove_file(&tmp);
    assert_eq!(reloaded.skills.len(), 1);
    assert!(resolve_slash_command("/changelog", &reloaded.all_skills()).is_some());

    // Canonical tools CRUD + built-in overwrite protection
    let mut doc = Document::empty(Project::new("Skills".into(), "default".into()));
    let conflict = tools::execute_on_document(
        &mut doc,
        1,
        "save_skill",
        &json!({
            "slashCommand": "clean",
            "name": "Override",
            "instructions": "Nope"
        }),
    )
    .unwrap_err();
    assert_eq!(conflict.code, "conflict");

    let saved = tools::execute_on_document(
        &mut doc,
        1,
        "save_skill",
        &json!({
            "slashCommand": "/podcast",
            "name": "Podcast Polish",
            "description": "Tighten dialogue",
            "instructions": "Trim long pauses and verify audio seams."
        }),
    )
    .unwrap();
    assert!(saved.mutated);

    let listed = tools::execute_on_document(
        &mut doc,
        2,
        "list_skills",
        &json!({ "prompt": "/podcast focus on speaker 1" }),
    )
    .unwrap();
    assert_eq!(listed.payload["resolvedPrompt"]["slashCommand"], "podcast");
    assert!(
        listed.payload["resolvedPrompt"]["expandedPrompt"]
            .as_str()
            .unwrap()
            .contains("focus on speaker 1")
    );

    let deleted = tools::execute_on_document(
        &mut doc,
        2,
        "delete_skill",
        &json!({ "slashCommand": "podcast" }),
    )
    .unwrap();
    assert!(deleted.mutated);
    assert_eq!(deleted.payload["totalCustomSkills"], 0);
    let _ = PathBuf::from("");
}
