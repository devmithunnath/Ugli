//! Canonical footage-aware Reel recipe tools shared by Ugli's in-app Agent, Studio, and `ugli-mcp`.
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    model::{
        custom_templates::{
            analyze_reference_video, build_custom_video_template, delete_custom_template,
            save_custom_template,
        },
        recipe_planner::{
            PlanLookupError, PlanRequestOptions, flicks_to_sec, get_cached_plan, plan_reel_recipe,
            project_media_fingerprints, render_plan_preview_mp4, sample_preview_for_template,
        },
        templates::{
            AspectRatioScope, BETA_VIDEO_TEMPLATE_ID, CURATED_PORTRAIT_9X16_TEMPLATE_IDS,
            ComposeBlockRequest, DeclarativeTemplateRecipe, LAUNCH_VIDEO_TEMPLATE_IDS,
            PlanApplyError, TemplateCategory, TemplateLookup, TemplateRevisionRequest,
            TemplateSlotKind, apply_resolved_plan_to_document, apply_video_template_to_document,
            builtin_video_template_specs_with_beta, builtin_video_templates_with_beta,
            compose_templates_on_document, is_beta_enabled, is_retired_video_template_id,
            is_template_allowed_for_project, lookup_video_template, normalize_template_id,
            remove_template_block_on_document, retired_template_message,
            revise_applied_template_on_document, swap_template_block_on_document,
        },
    },
    project::Document,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_video_templates".into(),
            description: "List active 9:16 composable Reel templates (Hooks, Bodies, Closings, Looks, Audio), native portrait styles (Layercut, Billboard, Spiral, Eclipse, Wine, Aurora, Explainer, Retro), custom saved templates, and deprioritized legacy recipes with versions, controls, and render capabilities. Filters strictly to the active project's aspect ratio by default.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "category": {
                        "type": "string",
                        "enum": ["all", "viral_reel9x16", "landscape16x9"]
                    },
                    "slotKind": {
                        "type": "string",
                        "enum": ["all", "hook", "body", "closing", "look", "audio", "full_reel"]
                    },
                    "aspectRatio": {
                        "type": "string",
                        "enum": ["project", "9:16", "16:9", "all"],
                        "description": "Filter by aspect ratio (default `project`: only returns templates valid for the active project's canvas)."
                    },
                    "includeLegacy": {
                        "type": "boolean",
                        "description": "Include deprioritized legacy templates at the bottom of the list (default true)."
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "get_video_template".into(),
            description: "Inspect a footage-aware Reel recipe specification (required roles, duration bounds, editable controls, render capabilities, and fallbacks). Retired legacy preset IDs return `retired_template` with zero changes.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["templateId"],
                "properties": {
                    "templateId": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "plan_video_template".into(),
            description: "Plan a read-only edit. Portrait styles group kept speech and expose the word evidence for each phrase. Inspect source frames separately before choosing headlines, sounds and camera cues.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["templateId"],
                "properties": {
                    "templateId": {"type": "string"},
                    "baseVersionId": {"type": "string", "description": "Optional sequence version ID to branch from (defaults to the nearest non-template ancestor when the active version is already a template child)."},
                    "premiseLine": {"type": "string"},
                    "hookTitle": {"type": "string"},
                    "mode": {"type": "string"},
                    "muteMusic": {"type": "boolean"},
                    "selectedRange": {
                        "type": "object",
                        "required": ["sourceId", "startFlicks", "endFlicks"],
                        "properties": {
                            "sourceId": {"type": "string"},
                            "startFlicks": {"type": "integer", "minimum": 0},
                            "endFlicks": {"type": "integer", "minimum": 1}
                        },
                        "additionalProperties": false
                    },
                    "phraseCues": phrase_cues_schema(),
                    "slotOverrides": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["role", "sourceId", "startFlicks", "endFlicks"],
                            "properties": {
                                "instanceId": {"type": "string"},
                                "role": {"type": "string"},
                                "label": {"type": "string"},
                                "caption": {"type": "string", "maxLength":512,"description":"Display copy for this portrait phrase. Omit to keep the spoken words."},
                                "sourceId": {"type": "string"},
                                "startFlicks": {"type": "integer", "minimum": 0},
                                "endFlicks": {"type": "integer", "minimum": 1}
                            },
                            "additionalProperties": false
                        }
                    },
                    "momentDates": {
                        "type": "object",
                        "additionalProperties": {"type": "string"}
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "render_template_preview".into(),
            description: "Read-only preview renderer: build a local playable 9:16 preview MP4 for a resolved Reel recipe plan (by `planId` or `templateId` + overrides) inside cache without mutating the project, revision, or undo stack.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "planId": {"type": "string", "description": "Optional cached plan ID returned by plan_video_template."},
                    "templateId": {"type": "string", "description": "Recipe ID when planning and rendering preview directly."},
                    "baseVersionId": {"type": "string", "description": "Optional sequence version ID to plan against."},
                    "premiseLine": {"type": "string"},
                    "hookTitle": {"type": "string"},
                    "mode": {"type": "string"},
                    "muteMusic": {"type": "boolean"},
                    "selectedRange": {
                        "type": "object",
                        "required": ["sourceId", "startFlicks", "endFlicks"],
                        "properties": {
                            "sourceId": {"type": "string"},
                            "startFlicks": {"type": "integer", "minimum": 0},
                            "endFlicks": {"type": "integer", "minimum": 1}
                        },
                        "additionalProperties": false
                    },
                    "phraseCues": phrase_cues_schema(),
                    "slotOverrides": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["role", "sourceId", "startFlicks", "endFlicks"],
                            "properties": {
                                "instanceId": {"type": "string"},
                                "role": {"type": "string"},
                                "label": {"type": "string"},
                                "caption": {"type": "string", "maxLength":512,"description":"Display copy for this portrait phrase. Omit to keep the spoken words."},
                                "sourceId": {"type": "string"},
                                "startFlicks": {"type": "integer", "minimum": 0},
                                "endFlicks": {"type": "integer", "minimum": 1}
                            },
                            "additionalProperties": false
                        }
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "apply_video_template".into(),
            description: "Compile and apply a footage-aware Reel recipe (or pinned `planId`) into a new editable child sequence version in one atomic, undoable transaction. Preserves parent version and unrelated user edits.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["templateId"],
                "properties": {
                    "templateId": {"type": "string"},
                    "planId": {"type": "string", "description": "Optional cached plan ID returned by plan_video_template."},
                    "baseVersionId": {"type": "string", "description": "Optional sequence version ID to branch from (defaults to the nearest non-template ancestor when the active version is already a template child)."},
                    "premiseLine": {"type": "string"},
                    "hookTitle": {"type": "string"},
                    "mode": {"type": "string"},
                    "muteMusic": {"type": "boolean"},
                    "runPacingCleanup": {"type": "boolean"},
                    "createChildVersion": {"type": "boolean", "description": "Create an isolated child sequence version (default true)."},
                    "selectedRange": {
                        "type": "object",
                        "required": ["sourceId", "startFlicks", "endFlicks"],
                        "properties": {
                            "sourceId": {"type": "string"},
                            "startFlicks": {"type": "integer", "minimum": 0},
                            "endFlicks": {"type": "integer", "minimum": 1}
                        },
                        "additionalProperties": false
                    },
                    "phraseCues": phrase_cues_schema(),
                    "slotOverrides": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["role", "sourceId", "startFlicks", "endFlicks"],
                            "properties": {
                                "instanceId": {"type": "string"},
                                "role": {"type": "string"},
                                "label": {"type": "string"},
                                "caption": {"type": "string", "maxLength":512,"description":"Display copy for this portrait phrase. Omit to keep the spoken words."},
                                "sourceId": {"type": "string"},
                                "startFlicks": {"type": "integer", "minimum": 0},
                                "endFlicks": {"type": "integer", "minimum": 1}
                            },
                            "additionalProperties": false
                        }
                    },
                    "momentDates": {
                        "type": "object",
                        "additionalProperties": {"type": "string"}
                    },
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "revise_video_template".into(),
            description: "Revise the active Reel recipe child in place: replace the opening shot, trim one shot occurrence, edit the premise line, mute/unmute music, edit a portrait headline or caption by occurrence, adjust Billboard motion or depth, or remove/reorder moments while preserving manual edits.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "billboardLayer": {
                        "description": "Edit the headline or caption for any portrait template phrase. The remaining artwork properties are available for Billboard.",
                        "type": "object", "required": ["instanceId"], "minProperties": 2,
                        "properties": {
                            "instanceId":{"type":"string"}, "headline":{"type":"string","maxLength":96},
                            "caption":{"type":"string","maxLength":512}, "fill":{"type":"string","pattern":"^#[0-9a-fA-F]{6}$"},
                            "x":{"type":"integer","minimum":10,"maximum":90}, "y":{"type":"integer","minimum":10,"maximum":85},
                            "punchInSourceFlicks":{"type":"integer","minimum":-1,"description":"Source start of a spoken word in this occurrence, or -1 to disable the camera push-in."},
                            "captionY":{"type":"integer","minimum":18,"maximum":91}, "behind":{"type":"boolean"},
                            "entrance":{"enum":["left","right","still"]}, "delayMs":{"type":"integer","minimum":0,"maximum":800}
                        }, "additionalProperties":false
                    },
                    "replaceSlot": {
                        "type": "object",
                        "required": ["target", "startFlicks", "endFlicks"],
                        "properties": {
                            "target": {"type": "string"},
                            "sourceId": {"type": "string"},
                            "startFlicks": {"type": "integer", "minimum": 0},
                            "endFlicks": {"type": "integer", "minimum": 1},
                            "label": {"type": "string"}
                        },
                        "additionalProperties": false
                    },
                    "trimInstance": {
                        "type": "object",
                        "required": ["instanceId"],
                        "properties": {
                            "instanceId": {"type": "string"},
                            "startDeltaFlicks": {"type": "integer"},
                            "endDeltaFlicks": {"type": "integer"}
                        },
                        "additionalProperties": false
                    },
                    "muteMusic": {"type": "boolean"},
                    "premiseLine": {"type": "string"},
                    "removeInstanceId": {"type": "string"},
                    "reorderInstanceIds": {
                        "type": "array",
                        "items": {"type": "string"}
                    },
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "compose_video_templates".into(),
            description: "Compose multiple templates onto the same 9:16 timeline atomically (e.g. Hook + Body + Closing + Look + Audio) in one undoable child version. Each block tracks its owned layers so individual sections can later be swapped or removed.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["blocks"],
                "properties": {
                    "blocks": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "required": ["templateId"],
                            "properties": {
                                "templateId": {"type": "string"},
                                "placement": {
                                    "type": "string",
                                    "enum": ["auto", "start", "append", "range", "replace_timeline"]
                                },
                                "hookTitle": {"type": "string"},
                                "premiseLine": {"type": "string"},
                                "muteMusic": {"type": "boolean"},
                                "selectedRange": {
                                    "type": "object",
                                    "required": ["sourceId", "startFlicks", "endFlicks"],
                                    "properties": {
                                        "sourceId": {"type": "string"},
                                        "startFlicks": {"type": "integer", "minimum": 0},
                                        "endFlicks": {"type": "integer", "minimum": 1}
                                    },
                                    "additionalProperties": false
                                }
                            },
                            "additionalProperties": false
                        }
                    },
                    "createChildVersion": {"type": "boolean", "description": "Create an isolated child version (default true)."},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "swap_template_block".into(),
            description: "Swap one applied template block (e.g. swap just the Hook or Look by `blockId`) with another compatible template without modifying sibling blocks or manual user edits.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["blockId", "newTemplateId"],
                "properties": {
                    "blockId": {"type": "string"},
                    "newTemplateId": {"type": "string"},
                    "hookTitle": {"type": "string"},
                    "premiseLine": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "remove_template_block".into(),
            description: "Remove one applied template block and its owned layers by `blockId` without altering sibling template blocks or unrelated user edits.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "required": ["blockId"],
                "properties": {
                    "blockId": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "analyze_reference_video".into(),
            description: "Read-only hybrid dissection of a user-shared local reference video (.mp4/.mov): detects shot cuts, shot cadence, blackout strobes, B&W segments, brightness/luma, extracts keyframes for visual inspection, and outputs a starter DeclarativeTemplateRecipe to replicate the edit or save as a custom Ugli template.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["videoPath"],
                "properties": {
                    "videoPath": {"type": "string", "description": "Absolute local path to the reference .mp4 or .mov clip."},
                    "maxKeyframes": {"type": "integer", "minimum": 1, "maximum": 12, "description": "Number of keyframes to extract for visual inspection (default 6)."}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "save_custom_template".into(),
            description: "Save a learned or custom declarative video template permanently inside Ugli's CustomTemplates library so it appears in Studio's Templates sidebar and works with list/plan/apply/compose_video_templates.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["templateId", "name", "declarative"],
                "properties": {
                    "templateId": {"type": "string", "description": "Unique lowercase slug (3..=48 chars, e.g. `my_gym_strobe_hook`)."},
                    "name": {"type": "string"},
                    "tagline": {"type": "string"},
                    "description": {"type": "string"},
                    "slotKind": {"type": "string", "enum": ["hook", "body", "closing", "look", "audio", "full_reel"]},
                    "aspectScope": {"type": "string", "enum": ["portrait9x16_only", "landscape16x9_only", "any"]},
                    "accentHex": {"type": "string"},
                    "agentCreativeDirectives": {"type": "string"},
                    "declarative": {"type": "object", "description": "DeclarativeTemplateRecipe JSON matching analyze_reference_video's suggestedDeclarativeRecipe."}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_custom_template".into(),
            description: "Delete a previously saved custom user/agent template from Ugli's CustomTemplates library by `templateId`.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "required": ["templateId"],
                "properties": {
                    "templateId": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
    ]
}

fn check_rev(current_revision: u64, args: &Value) -> ToolResult<()> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project revision is {current_revision}, expected {expected}. Call plan_video_template to replan against revision {current_revision}."
        )));
    }
    Ok(())
}

fn request_fingerprint(name: &str, args: &Value) -> String {
    let mut normalized = args.clone();
    if let Some(obj) = normalized.as_object_mut() {
        obj.remove("expectedRevision");
    }
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update(
        serde_json::to_string(&normalized)
            .unwrap_or_default()
            .as_bytes(),
    );
    format!("{:x}", h.finalize())
}

fn check_idempotency(doc: &Document, name: &str, args: &Value) -> ToolResult<Option<ToolOutcome>> {
    let Some(key) = args
        .get("idempotencyKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let fp = request_fingerprint(name, args);
    if let Some(prev) = super::lookup_idempotency(doc, key) {
        if let Some(prev_fp) = prev.get("_requestFingerprint").and_then(Value::as_str)
            && prev_fp != fp
        {
            return Err(ToolError::conflict(format!(
                "idempotencyKey `{key}` was already used with a different request."
            )));
        }
        let mut clean = prev;
        if let Some(obj) = clean.as_object_mut() {
            obj.remove("_requestFingerprint");
        }
        return Ok(Some(ToolOutcome {
            payload: clean,
            mutated: false,
            undo_label: String::new(),
        }));
    }
    Ok(None)
}

fn phrase_cues_schema() -> Value {
    json!({"type":"array", "maxItems":48, "description":"Override automatic accents with up to one cue per phrase. Use the role and a wordId from that phrase's evidence. An empty list requests no accents.",
        "items":{"type":"object","additionalProperties":false,"required":["role","wordId"],
          "properties":{"role":{"type":"string"},"wordId":{"type":"string"},
           "soundId":{"enum":["sfx_pop","sfx_chime","sfx_whoosh","sfx_riser"]},"punchIn":{"type":"boolean"}}}})
}

fn parse_plan_options(args: &Value) -> ToolResult<PlanRequestOptions> {
    let mut opts = PlanRequestOptions {
        premise_line: args
            .get("premiseLine")
            .and_then(Value::as_str)
            .map(str::to_string),
        hook_title: args
            .get("hookTitle")
            .and_then(Value::as_str)
            .map(str::to_string),
        mute_music: args
            .get("muteMusic")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        mode: args.get("mode").and_then(Value::as_str).map(str::to_string),
        include_beta: is_beta_enabled(),
        base_version_id: args
            .get("baseVersionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        ..Default::default()
    };
    if let Some(cues) = args.get("phraseCues") {
        opts.phrase_cues = Some(
            serde_json::from_value(cues.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid phraseCues: {e}")))?,
        );
    }
    if let Some(sr) = args.get("selectedRange") {
        opts.selected_range = Some(
            serde_json::from_value(sr.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid selectedRange: {e}")))?,
        );
    }
    if let Some(so) = args.get("slotOverrides") {
        opts.slot_overrides = serde_json::from_value(so.clone())
            .map_err(|e| ToolError::invalid(format!("Invalid slotOverrides: {e}")))?;
    }
    if let Some(md) = args.get("momentDates") {
        opts.moment_dates = serde_json::from_value(md.clone())
            .map_err(|e| ToolError::invalid(format!("Invalid momentDates: {e}")))?;
    }
    Ok(opts)
}

fn map_lookup_err(err: PlanLookupError, beta_enabled: bool) -> ToolError {
    match err {
        PlanLookupError::Invalid(reason) => ToolError::invalid(reason),
        PlanLookupError::Retired(norm) => {
            ToolError::retired_template(retired_template_message(&norm))
        }
        PlanLookupError::CanvasMismatch(msg) => ToolError::invalid(msg),
        PlanLookupError::Unknown(id) => {
            let ids: Vec<String> = builtin_video_template_specs_with_beta(beta_enabled)
                .into_iter()
                .map(|t| t.id)
                .collect();
            ToolError::not_found(format!(
                "Unknown video template `{id}`. Available: {}",
                ids.join(", ")
            ))
        }
    }
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let beta_enabled = is_beta_enabled();
    match name {
        "list_video_templates" => {
            let filter = args
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or("all");
            let slot_filter = args
                .get("slotKind")
                .and_then(Value::as_str)
                .unwrap_or("all");
            let aspect_filter = args
                .get("aspectRatio")
                .and_then(Value::as_str)
                .unwrap_or("project");
            let include_legacy = args
                .get("includeLegacy")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let specs = builtin_video_template_specs_with_beta(beta_enabled);
            let summaries = builtin_video_templates_with_beta(beta_enabled);
            let mut combined: Vec<_> = summaries.into_iter().zip(specs).collect();
            // Always place new curated templates first and deprioritized legacy templates at the bottom!
            combined.sort_by_key(|(_, spec)| (spec.is_legacy, spec.is_custom));

            let templates: Vec<Value> = combined
                .into_iter()
                .filter(|(_, spec)| include_legacy || !spec.is_legacy)
                .filter(|(t, _)| match filter {
                    "viral_reel9x16" => t.category == TemplateCategory::ViralReel9x16,
                    "landscape16x9" => t.category == TemplateCategory::Landscape16x9,
                    _ => true,
                })
                .filter(|(_, spec)| match slot_filter {
                    "all" => true,
                    other => TemplateSlotKind::parse(other).is_none_or(|k| spec.slot_kind == k),
                })
                .filter(|(_, spec)| match aspect_filter {
                    "project" => {
                        (doc.project.sources().is_empty() && doc.project.name.is_empty())
                            || is_template_allowed_for_project(spec, &doc.project)
                    }
                    "9:16" => spec.canvas == crate::model::project::ProjectCanvas::Vertical9x16,
                    "16:9" => spec.canvas == crate::model::project::ProjectCanvas::Landscape16x9,
                    _ => true,
                })
                .map(|(summary, spec)| {
                    let available = is_template_allowed_for_project(&spec, &doc.project);
                    let mut v = serde_json::to_value(summary).unwrap_or_else(|_| json!({}));
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("recipeVersion".into(), json!(spec.recipe_version));
                        obj.insert("slotKind".into(), json!(spec.slot_kind));
                        obj.insert("aspectScope".into(), json!(spec.aspect_scope));
                        obj.insert("isLegacy".into(), json!(spec.is_legacy));
                        obj.insert("isCustom".into(), json!(spec.is_custom));
                        obj.insert("availableForCurrentProject".into(), json!(available));
                        obj.insert(
                            "defaultDurationSec".into(),
                            json!(spec.default_duration_sec),
                        );
                        obj.insert("requiredRoles".into(), json!(spec.required_roles));
                        obj.insert("editableControls".into(), json!(spec.editable_controls));
                        obj.insert(
                            "supportedRenderCapabilities".into(),
                            json!(spec.supported_render_capabilities),
                        );
                        if let Some(sample) = sample_preview_for_template(&spec.id, ctx) {
                            obj.insert("samplePreview".into(), sample);
                        }
                    }
                    v
                })
                .collect();
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "projectAspectRatio": doc.project.effective_aspect_label(),
                    "isPortrait9x16": doc.project.is_portrait_9x16(),
                    "count": templates.len(),
                    "appliedTemplate": doc.project.applied_template,
                    "appliedTemplates": doc.project.applied_templates,
                    "templates": templates,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "get_video_template" => {
            let id = args
                .get("templateId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("templateId is required."))?;
            match lookup_video_template(id, beta_enabled) {
                TemplateLookup::Active(template) => {
                    let sample = sample_preview_for_template(&template.id, ctx);
                    Ok(ToolOutcome {
                        payload: json!({
                            "revision": current_revision,
                            "template": template,
                            "samplePreview": sample,
                        }),
                        mutated: false,
                        undo_label: String::new(),
                    })
                }
                TemplateLookup::Retired { normalized_id } => Err(ToolError::retired_template(
                    retired_template_message(&normalized_id),
                )),
                TemplateLookup::Unknown => Err(map_lookup_err(
                    PlanLookupError::Unknown(id.trim().to_string()),
                    beta_enabled,
                )),
            }
        }
        "plan_video_template" => {
            let id = args
                .get("templateId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("templateId is required."))?;
            // Enforce retirement guard BEFORE any analysis work
            if is_retired_video_template_id(id) {
                return Err(ToolError::retired_template(retired_template_message(
                    &normalize_template_id(id),
                )));
            }
            let opts = parse_plan_options(args)?;
            let plan = plan_reel_recipe(doc, current_revision, id, &opts, ctx)
                .map_err(|e| map_lookup_err(e, beta_enabled))?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "plan": plan,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "render_template_preview" => {
            if args.get("phraseCues").is_some()
                && args
                    .get("planId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            {
                return Err(ToolError::invalid(
                    "Replan the phrase cues before using a pinned planId.",
                ));
            }
            if let Some(id) = args.get("templateId").and_then(Value::as_str)
                && is_retired_video_template_id(id)
            {
                return Err(ToolError::retired_template(retired_template_message(
                    &normalize_template_id(id),
                )));
            }
            let plan = if let Some(plan_id) = args
                .get("planId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let cached = get_cached_plan(plan_id).ok_or_else(|| {
                    ToolError::not_found(format!(
                        "Cached plan `{plan_id}` not found or expired. Call plan_video_template first."
                    ))
                })?;
                if cached.base_revision != current_revision {
                    return Err(ToolError::stale(format!(
                        "Plan `{plan_id}` was built for revision {}, current revision is {current_revision}. Replan with plan_video_template.",
                        cached.base_revision
                    )));
                }
                let current_fps = project_media_fingerprints(doc);
                if !cached.media_fingerprints.is_empty() && cached.media_fingerprints != current_fps
                {
                    return Err(ToolError::stale(
                        "Project media changed since this plan was built. Replan with plan_video_template.",
                    ));
                }
                cached
            } else {
                let id = args
                    .get("templateId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::invalid("Either `planId` or `templateId` is required.")
                    })?;
                let opts = parse_plan_options(args)?;
                plan_reel_recipe(doc, current_revision, id, &opts, ctx)
                    .map_err(|e| map_lookup_err(e, beta_enabled))?
            };
            let preview_path =
                render_plan_preview_mp4(doc, &plan, ctx).map_err(ToolError::conflict)?;
            let duration_sec = plan
                .slots
                .last()
                .map(|s| flicks_to_sec(s.edited_end_flicks))
                .unwrap_or(0.0);
            let beats: Vec<Value> = plan
                .slots
                .iter()
                .map(|s| {
                    json!({
                        "instanceId": s.instance_id,
                        "role": s.role,
                        "label": s.label,
                        "sourceId": s.source_id,
                        "startSec": flicks_to_sec(s.edited_start_flicks),
                        "endSec": flicks_to_sec(s.edited_end_flicks),
                        "sourceStartSec": flicks_to_sec(s.start_flicks),
                        "sourceEndSec": flicks_to_sec(s.end_flicks),
                    })
                })
                .collect();
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "mutated": false,
                    "planId": plan.plan_id,
                    "templateId": plan.template_id,
                    "templateName": plan.template_name,
                    "recipeVersion": plan.recipe_version,
                    "previewPath": preview_path.to_string_lossy(),
                    "durationSec": duration_sec,
                    "width": 540,
                    "height": 960,
                    "baseRevision": plan.base_revision,
                    "mediaFingerprints": plan.media_fingerprints,
                    "beats": beats,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "apply_video_template" => {
            if args.get("phraseCues").is_some()
                && args
                    .get("planId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            {
                return Err(ToolError::invalid(
                    "Replan the phrase cues before using a pinned planId.",
                ));
            }
            let id = args
                .get("templateId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("templateId is required."))?;
            // Retirement check runs BEFORE revision/idempotency/child-version work so retired IDs
            // never mutate project state, jobs, versions, or undo stack!
            if is_retired_video_template_id(id) {
                return Err(ToolError::retired_template(retired_template_message(
                    &normalize_template_id(id),
                )));
            }
            if let Some(prev) = check_idempotency(doc, name, args)? {
                return Ok(prev);
            }
            check_rev(current_revision, args)?;
            let create_child = args
                .get("createChildVersion")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let receipt = if let Some(plan_id) = args
                .get("planId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut plan = get_cached_plan(plan_id).ok_or_else(|| {
                    ToolError::not_found(format!(
                        "Cached plan `{plan_id}` not found or expired. Call plan_video_template first."
                    ))
                })?;
                if let Some(explicit_base) = args
                    .get("baseVersionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let resolved = crate::tools::versions::resolve_clean_template_base_version_id(
                        doc,
                        Some(explicit_base),
                    )
                    .map_err(ToolError::invalid)?;
                    plan.base_version_id = resolved;
                }
                if is_retired_video_template_id(&plan.template_id) {
                    return Err(ToolError::retired_template(retired_template_message(
                        &normalize_template_id(&plan.template_id),
                    )));
                }
                if normalize_template_id(&plan.template_id) != normalize_template_id(id) {
                    return Err(ToolError::conflict(format!(
                        "planId `{plan_id}` belongs to `{}` rather than `{id}`.",
                        plan.template_id
                    )));
                }
                if plan.base_revision != current_revision {
                    return Err(ToolError::stale(format!(
                        "Plan `{plan_id}` was built for revision {}, current revision is {current_revision}. Replan with plan_video_template.",
                        plan.base_revision
                    )));
                }
                let current_fps = project_media_fingerprints(doc);
                if !plan.media_fingerprints.is_empty() && plan.media_fingerprints != current_fps {
                    return Err(ToolError::stale(
                        "Project media changed since this plan was built. Replan with plan_video_template.",
                    ));
                }
                apply_resolved_plan_to_document(doc, &plan, ctx, create_child)
                    .map_err(ToolError::conflict)?
            } else {
                let opts = parse_plan_options(args)?;
                apply_video_template_to_document(
                    doc,
                    id,
                    ctx,
                    &opts,
                    current_revision,
                    create_child,
                )
                .map_err(|e| match e {
                    PlanApplyError::Lookup(le) => map_lookup_err(le, beta_enabled),
                    PlanApplyError::Apply(msg) => ToolError::conflict(msg),
                })?
            };

            let payload = json!({
                "revision": current_revision + 1,
                "receipt": receipt,
                "appliedTemplate": doc.project.applied_template,
                "activeVersionId": doc.project.active_version_id,
            });
            if let Some(key) = args
                .get("idempotencyKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut stored = payload.clone();
                if let Some(obj) = stored.as_object_mut() {
                    obj.insert(
                        "_requestFingerprint".into(),
                        Value::String(request_fingerprint(name, args)),
                    );
                }
                super::record_idempotency(doc, key, current_revision + 1, &stored);
            }
            doc.project.ai_baseline = Some(crate::memory::AiBaselineSnapshot::capture(
                doc,
                current_revision + 1,
            ));
            Ok(ToolOutcome {
                payload,
                mutated: true,
                undo_label: format!("Apply recipe: {}", receipt.template_name),
            })
        }
        "revise_video_template" => {
            if let Some(prev) = check_idempotency(doc, name, args)? {
                return Ok(prev);
            }
            check_rev(current_revision, args)?;
            if let Some(ref active) = doc.project.applied_template
                && is_retired_video_template_id(&active.template_id)
            {
                return Err(ToolError::retired_template(retired_template_message(
                    &normalize_template_id(&active.template_id),
                )));
            }
            let req: TemplateRevisionRequest = serde_json::from_value(args.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid revision request: {e}")))?;
            let receipt =
                revise_applied_template_on_document(doc, &req, ctx).map_err(ToolError::conflict)?;
            let payload = json!({
                "revision": current_revision + 1,
                "receipt": receipt,
                "appliedTemplate": doc.project.applied_template,
                "activeVersionId": doc.project.active_version_id,
            });
            if let Some(key) = args
                .get("idempotencyKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut stored = payload.clone();
                if let Some(obj) = stored.as_object_mut() {
                    obj.insert(
                        "_requestFingerprint".into(),
                        Value::String(request_fingerprint(name, args)),
                    );
                }
                super::record_idempotency(doc, key, current_revision + 1, &stored);
            }
            Ok(ToolOutcome {
                payload,
                mutated: true,
                undo_label: format!("Revise recipe: {}", receipt.template_name),
            })
        }
        "compose_video_templates" => {
            if let Some(prev) = check_idempotency(doc, name, args)? {
                return Ok(prev);
            }
            check_rev(current_revision, args)?;
            let blocks_val = args
                .get("blocks")
                .ok_or_else(|| ToolError::invalid("`blocks` array is required."))?;
            let requests: Vec<ComposeBlockRequest> = serde_json::from_value(blocks_val.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid compose blocks: {e}")))?;
            let create_child = args
                .get("createChildVersion")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let receipt =
                compose_templates_on_document(doc, &requests, current_revision, ctx, create_child)
                    .map_err(ToolError::invalid)?;
            doc.project.ai_baseline = Some(crate::memory::AiBaselineSnapshot::capture(
                doc,
                current_revision + 1,
            ));
            let payload = json!({
                "revision": current_revision + 1,
                "receipt": receipt,
                "appliedTemplate": doc.project.applied_template,
                "appliedTemplates": doc.project.applied_templates,
                "activeVersionId": doc.project.active_version_id,
            });
            if let Some(key) = args
                .get("idempotencyKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut stored = payload.clone();
                if let Some(obj) = stored.as_object_mut() {
                    obj.insert(
                        "_requestFingerprint".into(),
                        Value::String(request_fingerprint(name, args)),
                    );
                }
                super::record_idempotency(doc, key, current_revision + 1, &stored);
            }
            Ok(ToolOutcome {
                payload,
                mutated: true,
                undo_label: format!("Compose {} templates", requests.len()),
            })
        }
        "swap_template_block" => {
            check_rev(current_revision, args)?;
            let block_id = args
                .get("blockId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("blockId is required."))?;
            let new_id = args
                .get("newTemplateId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("newTemplateId is required."))?;
            let hook_title = args.get("hookTitle").and_then(Value::as_str);
            let premise_line = args.get("premiseLine").and_then(Value::as_str);
            let swapped = swap_template_block_on_document(
                doc,
                block_id,
                new_id,
                hook_title,
                premise_line,
                current_revision,
                ctx,
            )
            .map_err(ToolError::invalid)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision + 1,
                    "swappedBlock": swapped,
                    "appliedTemplates": doc.project.applied_templates,
                }),
                mutated: true,
                undo_label: format!("Swap template block: {}", swapped.template_name),
            })
        }
        "remove_template_block" => {
            check_rev(current_revision, args)?;
            let block_id = args
                .get("blockId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("blockId is required."))?;
            let removed =
                remove_template_block_on_document(doc, block_id).map_err(ToolError::not_found)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision + 1,
                    "removedBlock": removed,
                    "appliedTemplates": doc.project.applied_templates,
                }),
                mutated: true,
                undo_label: format!("Remove template block: {}", removed.template_name),
            })
        }
        "analyze_reference_video" => {
            let raw_path = args
                .get("videoPath")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("videoPath is required."))?;
            super::security::SandboxPolicy::from_env_or_os(false)
                .validate_read_path(raw_path)
                .map_err(|e| match e {
                    super::security::SecurityError::Io(msg) => ToolError::invalid(msg),
                    other => ToolError::from(other),
                })?;
            let max_kf = args
                .get("maxKeyframes")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(6);
            let analysis = analyze_reference_video(std::path::Path::new(raw_path), max_kf, ctx)
                .map_err(ToolError::invalid)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "analysis": analysis,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "save_custom_template" => {
            let template_id = args
                .get("templateId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("templateId is required."))?
                .to_string();
            let name_str = args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("name is required."))?
                .to_string();
            let decl_val = args
                .get("declarative")
                .ok_or_else(|| ToolError::invalid("declarative recipe object is required."))?;
            let declarative: DeclarativeTemplateRecipe =
                serde_json::from_value(decl_val.clone())
                    .map_err(|e| ToolError::invalid(format!("Invalid declarative recipe: {e}")))?;
            let slot_kind = args
                .get("slotKind")
                .and_then(Value::as_str)
                .and_then(TemplateSlotKind::parse)
                .unwrap_or(TemplateSlotKind::FullReel);
            let aspect_scope = match args.get("aspectScope").and_then(Value::as_str) {
                Some("landscape16x9_only") => AspectRatioScope::Landscape16x9Only,
                Some("any") => AspectRatioScope::Any,
                _ => AspectRatioScope::Portrait9x16Only,
            };
            let tagline = args
                .get("tagline")
                .and_then(Value::as_str)
                .unwrap_or("Custom template learned from reference video.")
                .to_string();
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or(&tagline)
                .to_string();
            let accent_hex = args
                .get("accentHex")
                .and_then(Value::as_str)
                .unwrap_or("#FF5500")
                .to_string();
            let directives = args
                .get("agentCreativeDirectives")
                .and_then(Value::as_str)
                .unwrap_or("Replicate the saved reference edit rhythm, typography, color mood, and SFX accents.")
                .to_string();

            let mut reserved: Vec<&str> = CURATED_PORTRAIT_9X16_TEMPLATE_IDS.to_vec();
            reserved.extend_from_slice(&LAUNCH_VIDEO_TEMPLATE_IDS);
            reserved.push(BETA_VIDEO_TEMPLATE_ID);

            let tpl = build_custom_video_template(
                template_id,
                name_str,
                tagline,
                description,
                slot_kind,
                aspect_scope,
                accent_hex,
                directives,
                declarative,
            );
            let (saved, path) = save_custom_template(tpl, &reserved).map_err(ToolError::invalid)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "template": saved,
                    "savedPath": path.to_string_lossy(),
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "delete_custom_template" => {
            let template_id = args
                .get("templateId")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid("templateId is required."))?;
            let deleted = delete_custom_template(template_id).map_err(ToolError::not_found)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "deletedTemplateId": deleted,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        _ => Err(ToolError::not_found(format!(
            "Unknown template tool `{name}`."
        ))),
    }
}
