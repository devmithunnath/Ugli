//! Agent tools for listing, saving, and deleting reusable editing skills (AGT-06).
use super::{ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    project::Document,
    settings::skills::{EditingSkill, MAX_CUSTOM_SKILLS, builtin_skills, resolve_slash_command},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_skills".into(),
            description:
                "List built-in and custom reusable editing skills and their slash commands.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Optional prompt starting with /command to preview expansion" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "save_skill".into(),
            description: "Create or update a reusable custom editing skill with a slash command."
                .into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "slashCommand": { "type": "string" },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "instructions": { "type": "string" },
                    "suggestedTools": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["slashCommand", "name", "instructions"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_skill".into(),
            description: "Delete a custom editing skill by ID or slashCommand.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "slashCommand": { "type": "string" }
                },
                "additionalProperties": false
            }),
        },
    ]
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    match name {
        "list_skills" => list_skills(doc, current_revision, args),
        "save_skill" => save_skill(doc, current_revision, args),
        "delete_skill" => delete_skill(doc, current_revision, args),
        _ => Err(ToolError::not_found(format!("Unknown skill tool `{name}`"))),
    }
}

fn load_custom_skills(doc: &Document) -> Vec<EditingSkill> {
    doc.conversation
        .get("customSkills")
        .and_then(|v| serde_json::from_value::<Vec<EditingSkill>>(v.clone()).ok())
        .unwrap_or_default()
}

fn store_custom_skills(doc: &mut Document, skills: &[EditingSkill]) {
    if !doc.conversation.is_object() {
        doc.conversation = json!({});
    }
    if let Some(obj) = doc.conversation.as_object_mut() {
        obj.insert("customSkills".into(), json!(skills));
    }
}

fn list_skills(doc: &Document, current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let mut all = builtin_skills();
    all.extend(load_custom_skills(doc));
    let resolved = args["prompt"]
        .as_str()
        .and_then(|p| resolve_slash_command(p, &all))
        .map(|(s, expanded)| {
            json!({
                "skillId": s.id,
                "slashCommand": s.slash_command,
                "expandedPrompt": expanded
            })
        });
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "skills": all,
            "resolvedPrompt": resolved
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn save_skill(doc: &mut Document, current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let slash_command = args["slashCommand"]
        .as_str()
        .map(|s| s.trim().trim_start_matches('/').to_ascii_lowercase())
        .unwrap_or_default();
    if builtin_skills()
        .iter()
        .any(|b| b.slash_command == slash_command)
    {
        return Err(ToolError::conflict(format!(
            "Built-in slash command `/{slash_command}` cannot be overwritten"
        )));
    }
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("skill-{}", Uuid::now_v7()));
    let suggested_tools = args["suggestedTools"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let skill = EditingSkill {
        id: id.clone(),
        slash_command: slash_command.clone(),
        name: args["name"].as_str().unwrap_or("").trim().to_string(),
        description: args["description"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string(),
        instructions: args["instructions"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string(),
        built_in: false,
        suggested_tools,
    };
    skill
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;

    let mut working = doc.clone();
    let mut custom = load_custom_skills(&working);
    if let Some(existing) = custom
        .iter_mut()
        .find(|s| s.id == id || s.slash_command == slash_command)
    {
        *existing = skill.clone();
    } else {
        if custom.len() >= MAX_CUSTOM_SKILLS {
            return Err(ToolError::conflict("Maximum custom skills reached"));
        }
        custom.push(skill.clone());
    }
    store_custom_skills(&mut working, &custom);
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "skill": skill,
            "totalCustomSkills": custom.len()
        }),
        mutated: true,
        undo_label: format!("Save editing skill \"{}\"", skill.name),
    })
}

fn delete_skill(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let target_id = args["id"].as_str();
    let target_cmd = args["slashCommand"]
        .as_str()
        .map(|s| s.trim().trim_start_matches('/').to_ascii_lowercase());
    if target_id.is_none() && target_cmd.is_none() {
        return Err(ToolError::invalid("Provide `id` or `slashCommand`"));
    }
    let mut working = doc.clone();
    let mut custom = load_custom_skills(&working);
    let before = custom.len();
    custom.retain(|s| {
        let match_id = target_id.is_some_and(|id| s.id == id);
        let match_cmd = target_cmd.as_deref().is_some_and(|c| s.slash_command == c);
        !(match_id || match_cmd)
    });
    if custom.len() == before {
        return Err(ToolError::not_found("Custom editing skill not found"));
    }
    store_custom_skills(&mut working, &custom);
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "totalCustomSkills": custom.len()
        }),
        mutated: true,
        undo_label: "Delete editing skill".into(),
    })
}
