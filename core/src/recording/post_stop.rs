//! Configurable post-recording automated polish pipeline (AGT-09).
use crate::{
    project::Document,
    tools::{self, ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum PostStopRecipe {
    None,
    #[default]
    FastCleanup,
    CleanWalkthrough,
    AutoPolishDemo,
}

impl PostStopRecipe {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::None => "No automatic edits",
            Self::FastCleanup => "Fast Cleanup",
            Self::CleanWalkthrough => "Clean Walkthrough",
            Self::AutoPolishDemo => "Auto Polish Demo",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostStopStageReport {
    pub tool: String,
    pub label: String,
    pub ok: bool,
    pub mutated: bool,
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostStopPipelineReport {
    pub recipe: PostStopRecipe,
    pub mutated: bool,
    pub stages: Vec<PostStopStageReport>,
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "run_post_stop_recipe".into(),
        description: "Run a configurable post-recording automated polish pipeline (none, fast_cleanup, clean_walkthrough, auto_polish_demo) atomically.".into(),
        read_only: false,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "recipe": {
                    "type": "string",
                    "description": "none | fast_cleanup | clean_walkthrough | auto_polish_demo"
                },
                "sourceId": { "type": "string" }
            },
            "required": ["recipe"],
            "additionalProperties": false
        }),
    }
}

/// Run the selected post-stop automated polish recipe atomically on a working document.
pub fn run_post_stop_recipe(
    doc: &mut Document,
    current_revision: u64,
    recipe: PostStopRecipe,
    source_id: Option<&str>,
    ctx: &ToolContext<'_>,
) -> ToolResult<PostStopPipelineReport> {
    if recipe == PostStopRecipe::None {
        return Ok(PostStopPipelineReport {
            recipe,
            mutated: false,
            stages: Vec::new(),
        });
    }

    let mut working = doc.clone();
    let mut rev = current_revision;
    let mut any_mutated = false;
    let mut stages = Vec::new();

    let mut run_stage = |tool: &str, label: &str, mut args: Value| {
        if let Some(sid) = source_id
            && let Some(obj) = args.as_object_mut()
            && matches!(
                tool,
                "cleanup_residual_gaps"
                    | "generate_auto_zooms"
                    | "generate_auto_layouts"
                    | "verify_cut_seams"
                    | "verify_visual_composition"
            )
        {
            obj.insert("sourceId".into(), json!(sid));
        }
        match tools::execute_with_context(&mut working, rev, tool, &args, ctx) {
            Ok(outcome) => {
                if outcome.mutated {
                    rev += 1;
                    any_mutated = true;
                }
                stages.push(PostStopStageReport {
                    tool: tool.into(),
                    label: label.into(),
                    ok: true,
                    mutated: outcome.mutated,
                    payload: outcome.payload,
                });
            }
            Err(err) => {
                stages.push(PostStopStageReport {
                    tool: tool.into(),
                    label: label.into(),
                    ok: false,
                    mutated: false,
                    payload: json!({ "error": err.message, "code": err.code }),
                });
            }
        }
    };

    match recipe {
        PostStopRecipe::None => {}
        PostStopRecipe::FastCleanup => {
            run_stage(
                "cleanup_residual_gaps",
                "Smoothed leftover pauses",
                json!({}),
            );
            run_stage(
                "verify_cut_seams",
                "Checked & smoothed cut joins",
                json!({ "autoRepair": true }),
            );
        }
        PostStopRecipe::CleanWalkthrough => {
            run_stage("run_auto_cleanup", "Cleaned up pauses & fillers", json!({}));
            run_stage(
                "cleanup_residual_gaps",
                "Smoothed leftover pauses",
                json!({}),
            );
            run_stage(
                "verify_cut_seams",
                "Checked & smoothed cut joins",
                json!({ "autoRepair": true }),
            );
        }
        PostStopRecipe::AutoPolishDemo => {
            run_stage("run_auto_cleanup", "Cleaned up pauses & fillers", json!({}));
            run_stage(
                "cleanup_residual_gaps",
                "Smoothed leftover pauses",
                json!({}),
            );
            run_stage(
                "generate_auto_zooms",
                "Added automatic click zooms",
                json!({}),
            );
            run_stage(
                "generate_auto_layouts",
                "Added automatic camera & screen layouts",
                json!({}),
            );
            run_stage(
                "verify_cut_seams",
                "Checked & smoothed cut joins",
                json!({ "autoRepair": true }),
            );
            run_stage(
                "verify_visual_composition",
                "Checked camera, text & safe margins",
                json!({ "autoRepair": true }),
            );
        }
    }

    if any_mutated {
        working
            .validate()
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        *doc = working;
    }

    Ok(PostStopPipelineReport {
        recipe,
        mutated: any_mutated,
        stages,
    })
}

pub fn execute_tool(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let recipe: PostStopRecipe = serde_json::from_value(args["recipe"].clone())
        .map_err(|_| ToolError::invalid("Invalid `recipe` (expected none, fast_cleanup, clean_walkthrough, or auto_polish_demo)"))?;
    let source_id = args["sourceId"].as_str();
    let report = run_post_stop_recipe(doc, current_revision, recipe, source_id, ctx)?;
    Ok(ToolOutcome {
        payload: json!({
            "revision": if report.mutated { current_revision + 1 } else { current_revision },
            "report": report
        }),
        mutated: report.mutated,
        undo_label: format!("Run {}", recipe.display_name()),
    })
}
