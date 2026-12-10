//! Agent & MCP tools for creator Editing DNA v2, Brand Kit, Context Playbooks,
//! .uglistyle import/export, 0-token style extraction, and backward-compatible v1 style memory.
use super::{
    ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec, lookup_idempotency,
    record_idempotency,
};
use crate::{
    catalog::style_packs::{
        CreativeStylePack, apply_style_pack_to_document, delete_user_style_pack,
        export_style_pack_json, extract_style_pack_from_document, import_user_style_pack_json,
        list_all_style_packs, resolve_style_pack, save_user_style_pack,
    },
    memory::{
        BrandKitPatch, EditingDnaStore, PinnedRule, ProjectStyleContext, StructuredPreferences,
        StylePlaybook, accept_rule, apply_imported_style_bundle, delete_playbook, dismiss_rule,
        export_style_profile, extract_style_profile, extract_style_profile_from_documents,
        import_style_profile, is_builtin_playbook_id, resolve_effective_style, upsert_playbook,
    },
    project::Document,
    settings::memory::{FeedbackSignalKind, StyleMemoryStore},
};
use chrono::Utc;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn specs() -> Vec<ToolSpec> {
    vec![
        // --- Editing DNA v2 Canonical Tools ---
        ToolSpec {
            name: "get_editing_dna".into(),
            description: "Inspect global Creator Brand Kit, context playbooks, active rules, pending suggestions, and (when a project is provided) the resolved EffectiveEditingStyle.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "includeSignals": { "type": "boolean", "description": "Include raw observation signals (default false)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "update_brand_kit".into(),
            description: "Partially update global Creator Brand Kit (name, role/tagline, brand name, handle/URL, default CTA, accent/text/surface hex colors, font family, hook/outro styles, or local PNG/SVG logo copied into managed storage).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "displayName": { "type": ["string", "null"] },
                    "roleOrTagline": { "type": ["string", "null"] },
                    "brandName": { "type": ["string", "null"] },
                    "handleOrUrl": { "type": ["string", "null"] },
                    "defaultCtaText": { "type": ["string", "null"] },
                    "primaryAccentHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
                    "secondaryTextHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
                    "surfaceHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
                    "preferredFontFamily": { "type": "string", "enum": ["sans", "serif", "mono"] },
                    "logoAssetPath": { "type": "string", "description": "Optional absolute path to a local PNG or SVG logo (validated and copied into Ugli's managed brand-assets folder)." },
                    "clearLogo": { "type": "boolean" },
                    "preferredHookStyle": { "type": ["string", "null"], "enum": ["hook_title_card", "minimal", "none", null] },
                    "preferredOutroStyle": { "type": ["string", "null"], "enum": ["social_cta_endcard", "freeze_hold", "slate", "none", null] }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "upsert_style_playbook".into(),
            description: "Create or update a built-in (`global_default`, `reels_9x16`, `demo_16x9`, `talking_head_16x9`, `screen_tutorial`) or custom Editing DNA playbook with typed preferences and optional pinned notes.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id", "name"],
                "properties": {
                    "id": { "type": "string", "minLength": 2, "maxLength": 64 },
                    "name": { "type": "string", "minLength": 1, "maxLength": 80 },
                    "description": { "type": "string", "maxLength": 280 },
                    "parentPlaybookId": { "type": ["string", "null"] },
                    "preferences": { "type": "object" },
                    "pinnedNotes": { "type": "array", "items": { "type": "string" } }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_style_playbook".into(),
            description: "Delete a custom user Editing DNA playbook by ID (built-in playbooks are protected).".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "required": ["playbookId"],
                "properties": {
                    "playbookId": { "type": "string" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "dismiss_learned_rule".into(),
            description: "Dismiss a pending learned suggestion (`neverAsk: false` snoozes 14 days; `neverAsk: true` suppresses permanently).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["ruleId"],
                "properties": {
                    "ruleId": { "type": "string" },
                    "neverAsk": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_project_style_override".into(),
            description: "Set or clear per-project Editing DNA overrides (`Just for this video`: explicit playbookId, excludeFromLearning, preference overrides, or project-only notes) without polluting global memory.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "clear": { "type": "boolean", "description": "Clear all per-project overrides when true." },
                    "playbookId": { "type": ["string", "null"] },
                    "excludeFromLearning": { "type": "boolean" },
                    "preferences": { "type": "object" },
                    "notes": { "type": "array", "items": { "type": "string" } }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "extract_style_profile".into(),
            description: "Analyze 1 to 5 finished `.ugli` projects locally (0 LLM tokens) to measure real pacing, transitions, zooms, captions, color, voice LUFS, music & SFX DNA, optionally saving the extracted StylePlaybook.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "projects": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 5,
                        "description": "Absolute paths to 1..=5 finished .ugli projects (optional when a project is already open)."
                    },
                    "saveAsPlaybookName": { "type": "string", "description": "When provided, saves the extracted StylePlaybook into global Editing DNA under this name." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "export_style_profile".into(),
            description: "Export a playbook as a portable privacy-sanitized `.uglistyle` JSON document (strips private local paths, project UUIDs, and observation logs).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["playbookId"],
                "properties": {
                    "playbookId": { "type": "string" },
                    "includeBrandKit": { "type": "boolean" },
                    "outputPath": { "type": "string", "description": "Optional absolute local .uglistyle path to write atomically (requires confirmExport=true and never overwrites)." },
                    "confirmExport": { "type": "boolean", "description": "Must be true when writing `outputPath` to disk." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "import_style_profile".into(),
            description: "Import a portable `.uglistyle` file or JSON payload into global Editing DNA with strict schema validation and privacy sanitization.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute local path to a .uglistyle file." },
                    "rawJson": { "type": "string", "description": "Raw .uglistyle JSON string (if path is omitted)." },
                    "nameOverride": { "type": "string" },
                    "applyBrandKit": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        // --- Backward-Compatible v1 Style Memory & Usage Tools ---
        ToolSpec {
            name: "list_style_memory".into(),
            description: "Inspect opt-in local creator style memory, pending preference suggestions, accepted rules, and consolidated structured preferences.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_style_memory_enabled".into(),
            description: "Enable or disable local opt-in edit learning.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" }
                },
                "required": ["enabled"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "record_edit_feedback".into(),
            description: "Record an accepted or undone edit signal with optional structured machine-readable creator preferences when style learning is enabled.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "description": "cut_undone | cut_accepted | zoom_adjusted | layout_changed | caption_styled | audio_adjusted | color_graded | graphic_adjusted | general" },
                    "patternKey": { "type": "string" },
                    "summary": { "type": "string" },
                    "sourceId": { "type": "string" },
                    "timeMs": { "type": "integer" },
                    "preferences": {
                        "type": "object",
                        "description": "Optional typed machine-readable creator rules.",
                        "properties": {
                            "defaultMusicGainDb": { "type": "number" },
                            "captionMaxWords": { "type": "integer", "minimum": 2, "maximum": 5 },
                            "preferredColorPreset": { "type": "string" },
                            "preferredCaptionPosition": { "type": "string" },
                            "avoidFaceZone": { "type": "boolean" },
                            "extra": { "type": "object" }
                        }
                    }
                },
                "required": ["kind", "patternKey", "summary"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "accept_learned_rule".into(),
            description: "Approve a suggested preference into active creator style memory (including its structured preferences).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "suggestionId": { "type": "string" },
                    "ruleId": { "type": "string", "description": "Alias for suggestionId when accepting a global Editing DNA v2 suggestion." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "clear_style_memory".into(),
            description: "Erase all recorded style signals, suggestions, and accepted rules.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "record_ai_usage".into(),
            description: "Record exact measured AI token usage (inputTokens, cachedInputTokens, outputTokens, model, client, operation) onto the project's cumulative AI ledger.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["inputTokens", "outputTokens"],
                "properties": {
                    "operation": { "type": "string", "maxLength": 120 },
                    "client": { "type": "string", "maxLength": 64 },
                    "model": { "type": "string", "maxLength": 80 },
                    "inputTokens": { "type": "integer", "minimum": 0 },
                    "cachedInputTokens": { "type": "integer", "minimum": 0 },
                    "outputTokens": { "type": "integer", "minimum": 0 },
                    "localZeroTokenOps": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        },
        // --- Creative Style Packs (`CRE-10`) ---
        ToolSpec {
            name: "list_style_packs".into(),
            description: "List all 8 built-in `EditingDna`-backed Creative Style Packs (`style.tech_creator` .. `style.product_demo`) and user `.ugli-style.json` Brand Packs, or inspect a single `stylePackId`.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "stylePackId": { "type": "string", "description": "Optional Style Pack ID or slug (e.g. `style.tech_creator`, `cinematic_story`, `style.custom.my_brand`)." },
                    "category": { "type": "string", "description": "Optional category filter (`tech`, `minimal`, `viral`, `cinematic`, `educational`, `podcast`, `editorial`, `product`, `brand`)." },
                    "includeBuiltins": { "type": "boolean" },
                    "includeUserPacks": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "apply_style_pack".into(),
            description: "Atomically apply a built-in or user Creative Style Pack (`style.tech_creator`, `style.cinematic_story`, etc.) to the project's `EditingDna` override, captions (zero retranscription), voice isolation/-14 LUFS target, music ducking, timed text fonts, graphic accents, and color look in 1 Undo step.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["stylePackId"],
                "properties": {
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "idempotencyKey": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "stylePackId": { "type": "string", "minLength": 2, "maxLength": 96 },
                    "applyToExistingLayers": { "type": "boolean", "description": "Restyle existing captions, timed texts, parameterized graphics, music ducking, and color look (default true)." },
                    "saveAsUserPack": {
                        "type": "object",
                        "required": ["name"],
                        "properties": {
                            "name": { "type": "string", "minLength": 1, "maxLength": 80 },
                            "slug": { "type": "string", "minLength": 2, "maxLength": 64 },
                            "description": { "type": "string", "maxLength": 280 }
                        },
                        "additionalProperties": false
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "save_style_pack".into(),
            description: "Save the current project's fonts, brand hex colors, caption style, and audio/look DNA as a portable `.ugli-style.json` Brand Style Pack (`save_from_project`), or `import_json`, `export_json`, or `delete` a custom pack.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["save_from_project", "import_json", "export_json", "delete"] },
                    "name": { "type": "string", "minLength": 1, "maxLength": 80 },
                    "slug": { "type": "string", "minLength": 2, "maxLength": 64 },
                    "description": { "type": "string", "maxLength": 280 },
                    "stylePackId": { "type": "string" },
                    "path": { "type": "string", "description": "Absolute local `.ugli-style.json` path to import." },
                    "rawJson": { "type": "string", "description": "Raw `.ugli-style.json` payload to import." },
                    "outputPath": { "type": "string", "description": "Optional absolute `.ugli-style.json` path to write (requires confirmExport=true and never overwrites)." },
                    "confirmExport": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
    ]
}

fn map_dna_err(err: crate::memory::EditingDnaError) -> ToolError {
    match err {
        crate::memory::EditingDnaError::NotFound { message } => ToolError::not_found(message),
        crate::memory::EditingDnaError::Invalid { field, message } => {
            ToolError::invalid(format!("Invalid `{field}`: {message}"))
        }
        crate::memory::EditingDnaError::NewerSchema { version } => {
            ToolError::conflict(format!("Unsupported newer Editing DNA schema v{version}."))
        }
        crate::memory::EditingDnaError::Storage { message } => ToolError::internal(message),
    }
}

fn has_real_project(doc: &Document) -> bool {
    !doc.project.name.is_empty() || !doc.project.sources().is_empty()
}

fn serialize_fenced_style_pack(pack: &CreativeStylePack) -> Value {
    let mut val = json!(pack);
    if !pack.is_builtin
        && let Some(obj) = val.as_object_mut()
    {
        for field in ["name", "description", "category", "tagsCsv"] {
            if let Some(raw) = obj.get(field).and_then(Value::as_str) {
                let fenced = super::security::fence_untrusted_text(raw);
                obj.insert(field.to_string(), Value::String(fenced));
            }
        }
    }
    val
}

pub(crate) fn prepare_deferred_user_style_pack_save(
    doc: &Document,
    save_spec: &Value,
) -> ToolResult<CreativeStylePack> {
    let pack_name = save_spec["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("Missing required `saveAsUserPack.name`."))?;
    let slug = save_spec["slug"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desc = save_spec["description"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    extract_style_pack_from_document(doc, pack_name, slug, desc).map_err(map_dna_err)
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    execute_with_context(doc, current_revision, name, args, &ToolContext::default())
}

pub fn execute_with_context(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    execute_with_persistence(doc, current_revision, name, args, ctx, true)
}

pub(crate) fn execute_in_batch(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<(ToolOutcome, Option<CreativeStylePack>)> {
    let outcome = execute_with_persistence(doc, current_revision, name, args, ctx, false)?;
    let deferred = if name == "apply_style_pack" {
        if let Some(save_spec) = args.get("saveAsUserPack").filter(|v| !v.is_null()) {
            Some(prepare_deferred_user_style_pack_save(doc, save_spec)?)
        } else {
            None
        }
    } else {
        None
    };
    Ok((outcome, deferred))
}

fn execute_with_persistence(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
    persist_side_effects_immediately: bool,
) -> ToolResult<ToolOutcome> {
    match name {
        "get_editing_dna" => {
            let include_signals = args["includeSignals"].as_bool().unwrap_or(false);
            let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            let dna = store.load().map_err(map_dna_err)?;
            let resolved = if has_real_project(doc) {
                let ctx = ProjectStyleContext::from_project(&doc.project, false);
                Some(resolve_effective_style(
                    &dna,
                    &ctx,
                    doc.project.project_style_override.as_ref(),
                ))
            } else {
                None
            };
            let mut payload = json!({
                "schemaVersion": dna.schema_version,
                "learningEnabled": dna.learning_enabled,
                "autoPromoteHighConfidence": dna.auto_promote_high_confidence,
                "brandKit": dna.brand_kit,
                "playbooks": dna.playbooks,
                "activeRules": dna.active_rules(),
                "pendingSuggestions": dna.pending_suggestions(),
            });
            if include_signals {
                payload["signals"] = json!(dna.signals);
            }
            if let Some(eff) = resolved {
                payload["resolvedEffectiveStyle"] = json!(eff);
            }
            Ok(ToolOutcome {
                payload,
                mutated: false,
                undo_label: String::new(),
            })
        }
        "update_brand_kit" => {
            let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            let logo_path = args
                .get("logoAssetPath")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let mut patch_val = args.clone();
            if let Some(obj) = patch_val.as_object_mut() {
                obj.remove("logoAssetPath");
            }
            let patch: BrandKitPatch = serde_json::from_value(patch_val)
                .map_err(|e| ToolError::invalid(format!("Invalid Brand Kit patch: {e}")))?;

            if let Some(ref lp) = logo_path {
                if !lp.is_absolute() {
                    return Err(ToolError::invalid(
                        "`logoAssetPath` must be an absolute local path.",
                    ));
                }
                super::security::SandboxPolicy::from_env_or_os(false)
                    .validate_read_path(&lp.to_string_lossy())
                    .map_err(|e| match e {
                        super::security::SecurityError::Io(msg) => ToolError::invalid(msg),
                        other => ToolError::from(other),
                    })?;
            }
            let dna = store
                .update_brand_kit_atomic(&patch, logo_path.as_deref())
                .map_err(map_dna_err)?;
            Ok(ToolOutcome {
                payload: json!({
                    "brandKit": dna.brand_kit,
                    "updated": true
                }),
                mutated: false,
                undo_label: "Update Creator Brand Kit".into(),
            })
        }
        "upsert_style_playbook" => {
            let id = args["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `id`."))?;
            let pb_name = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `name`."))?;
            let prefs: StructuredPreferences = match args.get("preferences") {
                Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                    .map_err(|e| ToolError::invalid(format!("Invalid `preferences`: {e}")))?,
                _ => StructuredPreferences::default(),
            };
            let mut pinned_notes = Vec::new();
            if let Some(arr) = args.get("pinnedNotes").and_then(Value::as_array) {
                for item in arr {
                    if let Some(t) = item.as_str() {
                        pinned_notes.push(PinnedRule::new(t).map_err(map_dna_err)?);
                    }
                }
            }
            let now = Utc::now();
            let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            let (_, saved) = store
                .transact(|dna| {
                    let existing = dna.playbook(id).cloned();
                    let pb = StylePlaybook {
                        id: id.to_string(),
                        name: pb_name.to_string(),
                        description: args["description"]
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| existing.as_ref().map(|e| e.description.clone()))
                            .unwrap_or_default(),
                        is_builtin: is_builtin_playbook_id(id),
                        parent_playbook_id: match args.get("parentPlaybookId") {
                            Some(Value::Null) => None,
                            Some(Value::String(s)) if !s.trim().is_empty() => {
                                Some(s.trim().to_string())
                            }
                            _ => existing.as_ref().and_then(|e| e.parent_playbook_id.clone()),
                        },
                        preferences: prefs,
                        pinned_notes: if args.get("pinnedNotes").is_some() {
                            pinned_notes
                        } else {
                            existing
                                .as_ref()
                                .map(|e| e.pinned_notes.clone())
                                .unwrap_or_default()
                        },
                        created_at: existing.as_ref().map(|e| e.created_at).unwrap_or(now),
                        updated_at: now,
                    };
                    upsert_playbook(dna, pb)
                })
                .map_err(map_dna_err)?;
            Ok(ToolOutcome {
                payload: json!({
                    "playbook": saved,
                    "saved": true
                }),
                mutated: false,
                undo_label: "Save Editing DNA playbook".into(),
            })
        }
        "delete_style_playbook" => {
            let pid = args["playbookId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `playbookId`."))?;
            let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            store
                .transact(|dna| delete_playbook(dna, pid))
                .map_err(map_dna_err)?;
            Ok(ToolOutcome {
                payload: json!({
                    "deleted": true,
                    "playbookId": pid
                }),
                mutated: false,
                undo_label: "Delete Editing DNA playbook".into(),
            })
        }
        "dismiss_learned_rule" => {
            let rid = args["ruleId"]
                .as_str()
                .or_else(|| args["suggestionId"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `ruleId`."))?;
            let never_ask = args["neverAsk"].as_bool().unwrap_or(false);
            let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            let (_, rule) = store
                .transact(|dna| dismiss_rule(dna, rid, never_ask, Utc::now()))
                .map_err(map_dna_err)?;
            Ok(ToolOutcome {
                payload: json!({
                    "dismissed": true,
                    "rule": rule
                }),
                mutated: false,
                undo_label: "Dismiss style suggestion".into(),
            })
        }
        "set_project_style_override" => {
            let mut working = doc.clone();
            if args["clear"].as_bool() == Some(true) {
                working.project.project_style_override = None;
            } else {
                let mut ov = working
                    .project
                    .project_style_override
                    .clone()
                    .unwrap_or_default();
                if let Some(val) = args.get("playbookId") {
                    ov.playbook_id = val
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                if let Some(ex) = args["excludeFromLearning"].as_bool() {
                    ov.exclude_from_learning = ex;
                }
                if let Some(pref_val) = args.get("preferences").filter(|v| !v.is_null()) {
                    let patch: StructuredPreferences = serde_json::from_value(pref_val.clone())
                        .map_err(|e| ToolError::invalid(format!("Invalid `preferences`: {e}")))?;
                    patch.validate().map_err(map_dna_err)?;
                    ov.preferences.merge_from(&patch);
                }
                if let Some(notes_arr) = args.get("notes").and_then(Value::as_array) {
                    ov.notes = notes_arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                }
                ov.validate().map_err(map_dna_err)?;
                working.project.project_style_override =
                    if ov.is_empty() { None } else { Some(ov) };
            }
            working
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            let mutated =
                working.project.project_style_override != doc.project.project_style_override;
            *doc = working;
            let effective = crate::memory::resolve_document_effective_style(doc, None);
            Ok(ToolOutcome {
                payload: json!({
                    "revision": if mutated { current_revision + 1 } else { current_revision },
                    "projectStyleOverride": doc.project.project_style_override,
                    "resolvedEffectiveStyle": effective
                }),
                mutated,
                undo_label: "Update project style override".into(),
            })
        }
        "extract_style_profile" => {
            let save_name = args["saveAsPlaybookName"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut report = if let Some(arr) = args.get("projects").and_then(Value::as_array)
                && !arr.is_empty()
            {
                let path_bufs: Vec<PathBuf> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(PathBuf::from)
                    .collect();
                if path_bufs.iter().any(|p| !p.is_absolute()) {
                    return Err(ToolError::invalid(
                        "All `projects` entries must be absolute `.ugli` paths.",
                    ));
                }
                let sandbox = super::security::SandboxPolicy::from_env_or_os(false);
                for pb in &path_bufs {
                    sandbox
                        .validate_project_package_path(&pb.to_string_lossy())
                        .map_err(ToolError::from)?;
                }
                let refs: Vec<&Path> = path_bufs.iter().map(PathBuf::as_path).collect();
                extract_style_profile(&refs, save_name).map_err(map_dna_err)?
            } else if has_real_project(doc) {
                extract_style_profile_from_documents(&[doc], save_name).map_err(map_dna_err)?
            } else {
                return Err(ToolError::invalid(
                    "Provide `projects` (1..=5 absolute .ugli paths) or pass a `project`.",
                ));
            };

            let mut saved_playbook_id = None;
            if save_name.is_some() {
                let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
                let (_, saved) = store
                    .transact(|dna| {
                        let base_id = report.playbook.id.clone();
                        let mut unique_id = base_id.clone();
                        let mut suffix = 2u32;
                        while dna.playbook(&unique_id).is_some()
                            || is_builtin_playbook_id(&unique_id)
                        {
                            unique_id = format!("{base_id}_{suffix}");
                            suffix += 1;
                        }
                        report.playbook.id = unique_id;
                        upsert_playbook(dna, report.playbook.clone())
                    })
                    .map_err(map_dna_err)?;
                saved_playbook_id = Some(saved.id.clone());
                report.playbook = saved;
            }
            Ok(ToolOutcome {
                payload: json!({
                    "report": report,
                    "savedPlaybookId": saved_playbook_id,
                    "llmTokensUsed": 0
                }),
                mutated: false,
                undo_label: "Extract style profile".into(),
            })
        }
        "export_style_profile" => {
            let pid = args["playbookId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `playbookId`."))?;
            let include_brand_kit = args["includeBrandKit"].as_bool().unwrap_or(false);
            let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            let dna = store.load().map_err(map_dna_err)?;
            let uglistyle =
                export_style_profile(&dna, pid, include_brand_kit).map_err(map_dna_err)?;

            let mut written_path = None;
            if let Some(out) = args["outputPath"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let path = Path::new(out);
                if !path.is_absolute()
                    || !path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("uglistyle"))
                {
                    return Err(ToolError::invalid(
                        "`outputPath` must be an absolute `.uglistyle` file path.",
                    ));
                }
                let confirm = args["confirmExport"].as_bool().unwrap_or(false);
                let src_paths: Vec<PathBuf> = doc
                    .project
                    .sources()
                    .iter()
                    .map(|s| s.path.clone())
                    .collect();
                super::security::SandboxPolicy::from_env_or_os(false)
                    .validate_deliverable_export_path(out, confirm, &src_paths)
                    .map_err(ToolError::from)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| ToolError::internal(e.to_string()))?;
                }
                let tmp = path.with_extension(format!("uglistyle.{}.tmp", uuid::Uuid::now_v7()));
                {
                    use std::io::Write as _;
                    let mut f = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&tmp)
                        .map_err(|e| ToolError::internal(e.to_string()))?;
                    f.write_all(uglistyle.as_bytes())
                        .and_then(|_| f.sync_all())
                        .map_err(|e| ToolError::internal(e.to_string()))?;
                }
                std::fs::rename(&tmp, path).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    ToolError::internal(e.to_string())
                })?;
                written_path = Some(out.to_string());
            }

            Ok(ToolOutcome {
                payload: json!({
                    "playbookId": pid,
                    "includeBrandKit": include_brand_kit,
                    "uglistyleJson": uglistyle,
                    "writtenPath": written_path
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "import_style_profile" => {
            let raw_json = if let Some(path_str) = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let p = Path::new(path_str);
                if !p.is_absolute() {
                    return Err(ToolError::invalid("`path` must be an absolute local path."));
                }
                let valid_ext = p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("uglistyle") || e.eq_ignore_ascii_case("json")
                });
                if !valid_ext {
                    return Err(ToolError::invalid(
                        "`path` must end in `.uglistyle` or `.ugli-style.json`.",
                    ));
                }
                let resolved = super::security::SandboxPolicy::from_env_or_os(false)
                    .validate_read_path(path_str)
                    .map_err(|e| match e {
                        super::security::SecurityError::Io(msg) => ToolError::invalid(msg),
                        other => ToolError::from(other),
                    })?;
                let meta = std::fs::metadata(&resolved)
                    .map_err(|e| ToolError::invalid(format!("Could not read `{path_str}`: {e}")))?;
                if meta.len() > 1_048_576 {
                    return Err(ToolError::invalid(
                        "Style profile exceeds 1 MB maximum size.",
                    ));
                }
                std::fs::read_to_string(&resolved)
                    .map_err(|e| ToolError::invalid(format!("Could not read `{path_str}`: {e}")))?
            } else if let Some(raw) = args["rawJson"].as_str() {
                raw.to_string()
            } else {
                return Err(ToolError::invalid(
                    "Provide either `path` or `rawJson` to import a `.uglistyle`.",
                ));
            };
            let name_override = args["nameOverride"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let apply_bk = args["applyBrandKit"].as_bool().unwrap_or(false);
            let bundle = import_style_profile(&raw_json, name_override).map_err(map_dna_err)?;
            let rules_count = bundle.rules.len();
            let bk_present = bundle.brand_kit.is_some();
            let store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            let (_, saved) = store
                .transact(|dna| apply_imported_style_bundle(dna, bundle, apply_bk))
                .map_err(map_dna_err)?;
            Ok(ToolOutcome {
                payload: json!({
                    "imported": true,
                    "playbook": saved,
                    "rulesImported": rules_count,
                    "brandKitApplied": apply_bk && bk_present
                }),
                mutated: false,
                undo_label: "Import .uglistyle profile".into(),
            })
        }
        // --- Backward-compatible v1 style memory tools ---
        "list_style_memory" => {
            let store = load_store(doc);
            let merged = store.merged_active_preferences();
            let global_dna = EditingDnaStore::open(None).and_then(|s| s.load()).ok();
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "styleMemory": store,
                    "mergedPreferences": merged,
                    "globalEditingDnaSummary": global_dna.map(|d| json!({
                        "learningEnabled": d.learning_enabled,
                        "playbookCount": d.playbooks.len(),
                        "activeRuleCount": d.active_rules().len(),
                        "pendingSuggestionCount": d.pending_suggestions().len(),
                    }))
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "set_style_memory_enabled" => {
            let enabled = args["enabled"]
                .as_bool()
                .ok_or_else(|| ToolError::invalid("Missing boolean `enabled`"))?;
            if let Ok(global_store) = EditingDnaStore::open(None) {
                let _ = global_store.transact(|dna| {
                    dna.learning_enabled = enabled;
                    Ok(())
                });
            }
            if !has_real_project(doc) {
                return Ok(ToolOutcome {
                    payload: json!({
                        "revision": current_revision,
                        "enabled": enabled
                    }),
                    mutated: false,
                    undo_label: if enabled {
                        "Enable style learning".into()
                    } else {
                        "Pause style learning".into()
                    },
                });
            }
            let mut working = doc.clone();
            let mut store = load_store(&working);
            store.enabled = enabled;
            save_store(&mut working, &store);
            *doc = working;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision + 1,
                    "enabled": enabled
                }),
                mutated: true,
                undo_label: if enabled {
                    "Enable style learning".into()
                } else {
                    "Pause style learning".into()
                },
            })
        }
        "record_edit_feedback" => {
            let kind: FeedbackSignalKind = serde_json::from_value(args["kind"].clone())
                .map_err(|_| ToolError::invalid("Invalid feedback `kind`"))?;
            let key = args["patternKey"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("`patternKey` must be non-empty"))?;
            let summary = args["summary"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("`summary` must be non-empty"))?;
            let source_id = args["sourceId"].as_str().map(str::to_string);
            let time_ms = args["timeMs"].as_i64();
            let preferences: Option<StructuredPreferences> = args
                .get("preferences")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|e| ToolError::invalid(format!("Invalid `preferences`: {e}")))?;

            let mut working = doc.clone();
            let mut store = load_store(&working);
            let recorded = store.record_signal_with_preferences(
                kind,
                key,
                summary,
                source_id,
                time_ms,
                preferences,
            );
            if recorded {
                save_store(&mut working, &store);
                *doc = working;
            }
            Ok(ToolOutcome {
                payload: json!({
                    "revision": if recorded { current_revision + 1 } else { current_revision },
                    "recorded": recorded,
                    "suggestionCount": store.suggestions.len(),
                    "suggestions": store.suggestions
                }),
                mutated: recorded,
                undo_label: "Record edit preference signal".into(),
            })
        }
        "accept_learned_rule" => {
            let sid = args["suggestionId"]
                .as_str()
                .or_else(|| args["ruleId"].as_str())
                .ok_or_else(|| ToolError::invalid("Missing `suggestionId` or `ruleId`"))?;
            let mut working = doc.clone();
            let mut store = load_store(&working);
            if let Some(rule) = store.accept_suggestion(sid) {
                save_store(&mut working, &store);
                *doc = working;
                return Ok(ToolOutcome {
                    payload: json!({
                        "revision": current_revision + 1,
                        "acceptedRule": rule,
                        "mergedPreferences": store.merged_active_preferences(),
                        "totalAcceptedRules": store.accepted_rules.len()
                    }),
                    mutated: true,
                    undo_label: "Save learned style rule".into(),
                });
            }
            // Fallback to global Editing DNA v2 pending suggestion!
            let global_store = EditingDnaStore::open(None).map_err(map_dna_err)?;
            let (dna, accepted) = global_store
                .transact(|dna| accept_rule(dna, sid))
                .map_err(map_dna_err)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "acceptedRule": accepted,
                    "totalAcceptedRules": dna.active_rules().len()
                }),
                mutated: false,
                undo_label: "Save learned style rule".into(),
            })
        }
        "record_ai_usage" => {
            let input_tokens = args["inputTokens"]
                .as_u64()
                .ok_or_else(|| ToolError::invalid("Missing integer `inputTokens`."))?;
            let output_tokens = args["outputTokens"]
                .as_u64()
                .ok_or_else(|| ToolError::invalid("Missing integer `outputTokens`."))?;
            let cached = args["cachedInputTokens"].as_u64().unwrap_or(0);
            let local_ops = args["localZeroTokenOps"].as_u64().unwrap_or(0) as u32;
            let op = args["operation"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("mcp_session");
            let client = args["client"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let model = args["model"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let entry = doc.project.ai_usage.record(
                crate::model::ai_usage::AiUsageSource::McpMeasured,
                client,
                model,
                op,
                input_tokens,
                cached,
                output_tokens,
                crate::model::ai_usage::AiUsageAccuracy::Measured,
                local_ops,
            );
            doc.project.ai_cost_total_usd = doc
                .project
                .ai_cost_total_usd
                .max(doc.project.ai_usage.estimated_cost_usd);
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision + 1,
                    "entry": entry,
                    "aiUsage": doc.project.ai_usage.compact_summary(),
                }),
                mutated: true,
                undo_label: "Record AI token usage".into(),
            })
        }
        "clear_style_memory" => {
            if !has_real_project(doc) {
                let global_store = EditingDnaStore::open(None).map_err(map_dna_err)?;
                global_store
                    .transact(|dna| {
                        dna.rules.clear();
                        dna.signals.clear();
                        Ok(())
                    })
                    .map_err(map_dna_err)?;
                return Ok(ToolOutcome {
                    payload: json!({
                        "revision": current_revision,
                        "cleared": true
                    }),
                    mutated: false,
                    undo_label: "Clear style memory".into(),
                });
            }
            let mut working = doc.clone();
            let mut store = load_store(&working);
            store.clear_all();
            save_store(&mut working, &store);
            *doc = working;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision + 1,
                    "cleared": true
                }),
                mutated: true,
                undo_label: "Clear style memory".into(),
            })
        }
        "list_style_packs" => {
            let active_pack_id = doc.project.project_style_override.as_ref().and_then(|ov| {
                ov.preferences
                    .extra
                    .get("stylePackId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        ov.playbook_id
                            .as_deref()
                            .and_then(|pid| resolve_style_pack(pid, None))
                            .map(|p| p.id)
                    })
            });

            if let Some(raw_id) = args["stylePackId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let pack = resolve_style_pack(raw_id, None).ok_or_else(|| {
                    ToolError::not_found(format!("Unknown Creative Style Pack `{raw_id}`."))
                })?;
                let prefs = pack.to_structured_preferences();
                return Ok(ToolOutcome {
                    payload: json!({
                        "stylePack": serialize_fenced_style_pack(&pack),
                        "compiledPreferences": prefs,
                        "activeStylePackId": active_pack_id,
                    }),
                    mutated: false,
                    undo_label: String::new(),
                });
            }

            let include_builtins = args["includeBuiltins"].as_bool().unwrap_or(true);
            let include_user = args["includeUserPacks"].as_bool().unwrap_or(true);
            let cat_filter = args["category"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);

            let all = list_all_style_packs(None).map_err(map_dna_err)?;
            let filtered: Vec<Value> = all
                .into_iter()
                .filter(|p| (p.is_builtin && include_builtins) || (!p.is_builtin && include_user))
                .filter(|p| {
                    cat_filter
                        .as_deref()
                        .is_none_or(|c| p.category.eq_ignore_ascii_case(c))
                })
                .map(|p| serialize_fenced_style_pack(&p))
                .collect();

            Ok(ToolOutcome {
                payload: json!({
                    "count": filtered.len(),
                    "activeStylePackId": active_pack_id,
                    "stylePacks": filtered,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "apply_style_pack" => {
            let idem_key = args
                .get("idempotencyKey")
                .and_then(Value::as_str)
                .map(str::to_string);
            if persist_side_effects_immediately && let Some(ref key) = idem_key {
                if key.trim().is_empty() || key.len() > 128 || key.chars().any(char::is_control) {
                    return Err(ToolError::invalid(
                        "idempotencyKey must be 1–128 printable characters.",
                    ));
                }
                if let Some(mut cached) = lookup_idempotency(doc, key) {
                    if let Some(obj) = cached.as_object_mut() {
                        obj.insert("deduplicated".into(), Value::Bool(true));
                    }
                    return Ok(ToolOutcome {
                        payload: cached,
                        mutated: false,
                        undo_label: String::new(),
                    });
                }
            }
            if persist_side_effects_immediately
                && let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
                && expected != current_revision
            {
                return Err(ToolError::stale(format!(
                    "Project revision is {current_revision}, expected {expected}. Read current state and retry."
                )));
            }

            let raw_id = args["stylePackId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `stylePackId`."))?;
            let pack = resolve_style_pack(raw_id, None).ok_or_else(|| {
                ToolError::not_found(format!(
                    "Unknown Creative Style Pack `{raw_id}` (call `list_style_packs` to inspect available built-in and user packs)."
                ))
            })?;
            let apply_existing = args["applyToExistingLayers"].as_bool().unwrap_or(true);

            let before = doc.clone();
            let mut summary =
                apply_style_pack_to_document(doc, &pack, apply_existing).map_err(map_dna_err)?;
            let mut warnings: Vec<String> = Vec::new();

            // Gate `cap.depth_hero` behind real ONNX subject matting + face detection (`LITE-32`):
            // if ONNX Runtime is missing, or cached subject framing already ran and found 0 faces,
            // downgrade cleanly to the pack's secondary preset (`cap.pop_bounce`) via `captions::edit::apply`
            // so `Appearance.preset` stays valid (`clean|bold|boxed|custom`) and hero text never overlaps the face.
            let is_depth_hero = doc
                .captions
                .style
                .viral_preset
                .as_deref()
                .and_then(crate::captions::viral::canonical_viral_caption_preset)
                == Some("cap.depth_hero");
            if is_depth_hero {
                let mut ort_dirs: Vec<PathBuf> = Vec::new();
                if let Some(res) = ctx.resources {
                    ort_dirs.push(res.join("lib"));
                    ort_dirs.push(res.join("onnxruntime"));
                    ort_dirs.push(res.to_path_buf());
                }
                let ort_refs: Vec<&Path> = ort_dirs.iter().map(PathBuf::as_path).collect();
                let ort_missing =
                    crate::onnx_runtime::locate_onnxruntime_dylib(&ort_refs).is_none();
                let cached_framings: Vec<_> = doc
                    .project
                    .sources()
                    .iter()
                    .filter_map(|s| {
                        super::perception::cached_subject_framing(
                            doc,
                            &s.id.as_uuid().to_string(),
                            ctx,
                        )
                    })
                    .collect();
                let cached_all_no_face =
                    !cached_framings.is_empty() && cached_framings.iter().all(|f| !f.face_detected);
                if ort_missing || cached_all_no_face {
                    let fallback = pack
                        .secondary_caption_preset_id
                        .clone()
                        .filter(|s| !s.trim().is_empty() && s != "cap.depth_hero")
                        .unwrap_or_else(|| "cap.pop_bounce".into());
                    let prev_font = doc.captions.style.font_id.clone();
                    let mut next_style = doc.captions.style.clone();
                    next_style.viral_preset = Some(fallback.clone());
                    if let Ok((mut next_caps, _)) = crate::captions::edit::apply(
                        doc,
                        crate::captions::edit::Operation::Style { value: next_style },
                    ) {
                        next_caps.style.font_id = prev_font;
                        doc.captions = next_caps;
                    } else {
                        doc.captions.style.viral_preset = Some(fallback.clone());
                    }
                    summary.caption_preset_id = fallback.clone();
                    let reason = if ort_missing {
                        "ONNX Runtime is unavailable on this machine"
                    } else {
                        "cached face/subject detection found 0 faces"
                    };
                    warnings.push(format!(
                        "Style pack `{}` requested behind-subject Depth Hero captions (`cap.depth_hero`), but {reason}; fell back to `{fallback}` so captions never overlap the speaker's face.",
                        pack.id
                    ));
                }
            }
            if let Err(err) = doc.validate() {
                *doc = before;
                return Err(ToolError::conflict(format!(
                    "Style pack application produced invalid project state: {err}"
                )));
            }

            // Validate `saveAsUserPack` before committing; only write to disk immediately when not inside a batch.
            let mut saved_user_pack: Option<Value> = None;
            if let Some(save_spec) = args.get("saveAsUserPack").filter(|v| !v.is_null()) {
                let extracted = match prepare_deferred_user_style_pack_save(doc, save_spec) {
                    Ok(p) => p,
                    Err(e) => {
                        *doc = before;
                        return Err(e);
                    }
                };
                if persist_side_effects_immediately {
                    match save_user_style_pack(&extracted, None) {
                        Ok((saved, path)) => {
                            saved_user_pack = Some(json!({
                                "stylePack": serialize_fenced_style_pack(&saved),
                                "writtenPath": path.to_string_lossy(),
                            }));
                        }
                        Err(e) => {
                            *doc = before;
                            return Err(map_dna_err(e));
                        }
                    }
                } else {
                    saved_user_pack = Some(json!({
                        "stylePack": serialize_fenced_style_pack(&extracted),
                        "deferredCommit": true,
                    }));
                }
            }

            if persist_side_effects_immediately
                && let Some(pkg) = ctx.project_path
                && !summary.updated_graphic_ids.is_empty()
            {
                for asset in &doc.project.graphic_assets {
                    if summary.updated_graphic_ids.contains(&asset.id) {
                        let _ = crate::graphics::sync_graphic_template_sources_on_disk(asset, pkg);
                    }
                }
            }

            let display_pack_name = if pack.is_builtin {
                pack.name.clone()
            } else {
                super::security::fence_untrusted_text(&pack.name)
            };
            if !pack.is_builtin {
                summary.name = display_pack_name.clone();
            }

            let mutated = doc.project != before.project || doc.captions != before.captions;
            let next_rev = if mutated {
                current_revision + 1
            } else {
                current_revision
            };
            let effective = crate::memory::resolve_document_effective_style(doc, None);
            let payload = json!({
                "id": summary.style_pack_id,
                "label": format!("Applied {display_pack_name} Style Pack"),
                "revision": next_rev,
                "applied": summary,
                "savedUserPack": saved_user_pack,
                "resolvedEffectiveStyle": effective,
                "warnings": warnings,
            });
            if persist_side_effects_immediately && let Some(ref key) = idem_key {
                record_idempotency(doc, key, next_rev, &payload);
            }
            let undo_name = if pack.is_builtin {
                pack.name.as_str()
            } else {
                "Custom Brand"
            };
            Ok(ToolOutcome {
                payload,
                mutated,
                undo_label: format!("Apply {undo_name} Style Pack"),
            })
        }
        "save_style_pack" => {
            let action = args["action"]
                .as_str()
                .map(str::trim)
                .ok_or_else(|| ToolError::invalid("Missing required `action`."))?;
            match action {
                "save_from_project" => {
                    if !has_real_project(doc) {
                        return Err(ToolError::invalid(
                            "Open or pass a `.ugli` project before calling `save_style_pack(action: \"save_from_project\")`.",
                        ));
                    }
                    let pack_name = args["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ToolError::invalid("Missing required `name` for `save_from_project`.")
                        })?;
                    let slug = args["slug"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let desc = args["description"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let extracted = extract_style_pack_from_document(doc, pack_name, slug, desc)
                        .map_err(map_dna_err)?;
                    let (saved, path) =
                        save_user_style_pack(&extracted, None).map_err(map_dna_err)?;
                    Ok(ToolOutcome {
                        payload: json!({
                            "saved": true,
                            "stylePack": serialize_fenced_style_pack(&saved),
                            "writtenPath": path.to_string_lossy(),
                        }),
                        mutated: false,
                        undo_label: "Save Brand Style Pack".into(),
                    })
                }
                "import_json" => {
                    let raw_json = if let Some(path_str) = args["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let p = Path::new(path_str);
                        if !p.is_absolute() {
                            return Err(ToolError::invalid(
                                "`path` must be an absolute local `.ugli-style.json` path.",
                            ));
                        }
                        if !path_str.to_ascii_lowercase().ends_with(".ugli-style.json")
                            && !p
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                        {
                            return Err(ToolError::invalid(
                                "`path` must end in `.ugli-style.json`.",
                            ));
                        }
                        let resolved = super::security::SandboxPolicy::from_env_or_os(false)
                            .validate_read_path(path_str)
                            .map_err(|e| match e {
                                super::security::SecurityError::Io(msg) => ToolError::invalid(msg),
                                other => ToolError::from(other),
                            })?;
                        let meta = std::fs::metadata(&resolved).map_err(|e| {
                            ToolError::invalid(format!("Could not read `{path_str}`: {e}"))
                        })?;
                        if meta.len() > 262_144 {
                            return Err(ToolError::invalid(
                                "Style Pack exceeds 256 KB maximum size.",
                            ));
                        }
                        std::fs::read_to_string(&resolved).map_err(|e| {
                            ToolError::invalid(format!("Could not read `{path_str}`: {e}"))
                        })?
                    } else if let Some(raw) = args["rawJson"].as_str() {
                        raw.to_string()
                    } else {
                        return Err(ToolError::invalid(
                            "Provide either `path` or `rawJson` for `import_json`.",
                        ));
                    };
                    let slug_override = args["slug"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let name_override = args["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let (saved, path) =
                        import_user_style_pack_json(&raw_json, slug_override, name_override, None)
                            .map_err(map_dna_err)?;
                    Ok(ToolOutcome {
                        payload: json!({
                            "imported": true,
                            "stylePack": serialize_fenced_style_pack(&saved),
                            "writtenPath": path.to_string_lossy(),
                        }),
                        mutated: false,
                        undo_label: "Import Brand Style Pack".into(),
                    })
                }
                "export_json" => {
                    let raw_id = args["stylePackId"]
                        .as_str()
                        .or_else(|| args["slug"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ToolError::invalid("Missing required `stylePackId` for `export_json`.")
                        })?;
                    let pack = resolve_style_pack(raw_id, None).ok_or_else(|| {
                        ToolError::not_found(format!("Unknown Creative Style Pack `{raw_id}`."))
                    })?;
                    let json_str = export_style_pack_json(&pack).map_err(map_dna_err)?;
                    let mut written_path = None;
                    if let Some(out) = args["outputPath"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let path = Path::new(out);
                        if !path.is_absolute()
                            || !out.to_ascii_lowercase().ends_with(".ugli-style.json")
                        {
                            return Err(ToolError::invalid(
                                "`outputPath` must be an absolute `.ugli-style.json` file path.",
                            ));
                        }
                        let confirm = args["confirmExport"].as_bool().unwrap_or(false);
                        let src_paths: Vec<PathBuf> = doc
                            .project
                            .sources()
                            .iter()
                            .map(|s| s.path.clone())
                            .collect();
                        super::security::SandboxPolicy::from_env_or_os(false)
                            .validate_deliverable_export_path(out, confirm, &src_paths)
                            .map_err(ToolError::from)?;
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent)
                                .map_err(|e| ToolError::internal(e.to_string()))?;
                        }
                        let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::now_v7()));
                        {
                            use std::io::Write as _;
                            let mut f = std::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&tmp)
                                .map_err(|e| ToolError::internal(e.to_string()))?;
                            f.write_all(json_str.as_bytes())
                                .and_then(|_| f.sync_all())
                                .map_err(|e| ToolError::internal(e.to_string()))?;
                        }
                        std::fs::rename(&tmp, path).map_err(|e| {
                            let _ = std::fs::remove_file(&tmp);
                            ToolError::internal(e.to_string())
                        })?;
                        written_path = Some(out.to_string());
                    }
                    Ok(ToolOutcome {
                        payload: json!({
                            "stylePackId": pack.id,
                            "ugliStyleJson": json_str,
                            "writtenPath": written_path,
                        }),
                        mutated: false,
                        undo_label: String::new(),
                    })
                }
                "delete" => {
                    let raw_id = args["stylePackId"]
                        .as_str()
                        .or_else(|| args["slug"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ToolError::invalid("Missing required `stylePackId` for `delete`.")
                        })?;
                    let deleted = delete_user_style_pack(raw_id, None).map_err(map_dna_err)?;
                    Ok(ToolOutcome {
                        payload: json!({
                            "deleted": deleted,
                            "stylePackId": raw_id,
                        }),
                        mutated: false,
                        undo_label: "Delete Brand Style Pack".into(),
                    })
                }
                other => Err(ToolError::invalid(format!(
                    "Unsupported `save_style_pack` action `{other}`."
                ))),
            }
        }
        _ => Err(ToolError::not_found(format!(
            "Unknown memory tool `{name}`"
        ))),
    }
}

pub(crate) fn load_store(doc: &Document) -> StyleMemoryStore {
    doc.conversation
        .get("styleMemory")
        .and_then(|v| serde_json::from_value::<StyleMemoryStore>(v.clone()).ok())
        .unwrap_or_default()
}

fn save_store(doc: &mut Document, store: &StyleMemoryStore) {
    if !doc.conversation.is_object() {
        doc.conversation = json!({});
    }
    if let Some(obj) = doc.conversation.as_object_mut() {
        obj.insert("styleMemory".into(), json!(store));
    }
}
