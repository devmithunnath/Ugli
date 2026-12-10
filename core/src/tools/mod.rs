//! Canonical Rust Editor Tool Registry shared by Ugli's in-app Agent and `ugli-mcp`.
//!
//! All mutating tools execute against a cloned `Document`, validate the full resulting
//! state, enforce `expectedRevision` and `idempotencyKey` invariants, and commit atomically
//! as one native Undo/Redo transaction (in memory) or one atomic package generation (on disk).
pub mod audio;
pub mod batch;
pub mod brief;
pub mod context;
pub mod delivery;
pub mod editor;
pub mod graphics;
pub mod layouts;
pub mod memory;
pub mod movie;
pub mod perception;
pub mod pro;
pub mod security;
pub mod skills;
pub mod telemetry;
pub mod templates;
pub mod transcript;
pub mod verify;
pub mod versions;
pub mod vfx;
pub mod visual;
pub mod zoom;

use crate::{
    audio::{peaks::Peaks, silence::SilenceMap},
    model::SourceId,
    project::Document,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const MAX_BATCH_OPERATIONS: usize = 200;
pub const MAX_IDEMPOTENCY_ENTRIES: usize = 64;

/// Runtime context supplied by `Engine` or `ugli-mcp` for perception & media tools.
#[derive(Default)]
pub struct ToolContext<'a> {
    pub waveforms: Option<&'a BTreeMap<String, Arc<Peaks>>>,
    pub silences: Option<&'a BTreeMap<SourceId, Arc<SilenceMap>>>,
    pub cache_root: Option<&'a Path>,
    pub resources: Option<&'a Path>,
    pub project_path: Option<&'a Path>,
    pub speech_models_dir: Option<&'a Path>,
    pub rules: Option<crate::rules::Rules>,
}

/// Default system caches root (`$UGLI_CACHE_DIR` override, macOS `~/Library/Caches`, or cross-OS `OsPaths::cache_dir`).
pub fn default_cache_root() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("UGLI_CACHE_DIR") {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            return Some(p);
        }
    }
    if cfg!(target_os = "macos")
        && let Some(home) = std::env::var_os("HOME")
    {
        return Some(PathBuf::from(home).join("Library").join("Caches"));
    }
    crate::settings::paths::OsPaths::resolve().map(|p| p.cache_dir)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub read_only: bool,
    pub destructive: bool,
    pub input_schema: Value,
}

impl ToolSpec {
    pub fn to_mcp_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "annotations": {
                "readOnlyHint": self.read_only,
                "openWorldHint": false,
                "destructiveHint": self.destructive
            },
            "inputSchema": self.input_schema
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl ToolError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_arguments".into(),
            message: message.into(),
            retryable: false,
        }
    }
    pub fn stale(message: impl Into<String>) -> Self {
        Self {
            code: "stale_revision".into(),
            message: message.into(),
            retryable: true,
        }
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: "not_found".into(),
            message: message.into(),
            retryable: false,
        }
    }
    pub fn retired_template(message: impl Into<String>) -> Self {
        Self {
            code: "retired_template".into(),
            message: message.into(),
            retryable: false,
        }
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: "conflict".into(),
            message: message.into(),
            retryable: false,
        }
    }
    pub fn read_only(message: impl Into<String>) -> Self {
        Self {
            code: "read_only".into(),
            message: message.into(),
            retryable: false,
        }
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            code: "forbidden".into(),
            message: message.into(),
            retryable: false,
        }
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: "internal".into(),
            message: message.into(),
            retryable: false,
        }
    }
    pub fn with_code(code: impl Into<String>, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable,
        }
    }
}

pub type ToolResult<T> = Result<T, ToolError>;

#[derive(Clone, Debug)]
pub struct ToolOutcome {
    pub payload: Value,
    pub mutated: bool,
    pub undo_label: String,
}

/// Canonical list of registered Ugli editor tools.
pub fn registry_specs() -> Vec<ToolSpec> {
    let mut specs = vec![
        ToolSpec {
            name: "get_project_summary".into(),
            description: "Read high-level project identity, revision, canvas format, sources, and counts of cuts, layouts, timed text, animations, and captions.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        transcript::spec(),
        audio::levels_spec(),
        audio::silences_spec(),
        audio::get_audio_mix_spec(),
        audio::set_audio_mix_spec(),
        visual::storyboard_spec(),
        visual::clip_frame_spec(),
        visual::clip_preview_spec(),
        visual::screen_events_spec(),
        visual::list_visual_changes_spec(),
        visual::search_project_moments_spec(),
        telemetry::spec(),
        crate::physics::spec(),
        crate::recording::post_stop::spec(),
        batch::spec(),
        brief::spec(),
        crate::transcribe::headless::spec(),
    ];
    specs.extend(movie::specs());
    specs.extend(editor::specs());
    specs.extend(zoom::specs());
    specs.extend(layouts::specs());
    specs.extend(skills::specs());
    specs.extend(versions::specs());
    specs.extend(memory::specs());
    specs.extend(pro::specs());
    specs.extend(templates::specs());
    specs.extend(verify::specs());
    specs.extend(context::specs());
    specs.extend(perception::specs());
    specs.extend(delivery::specs());
    specs.extend(vfx::specs());
    specs.extend(graphics::specs());
    specs
}

/// Validate a tool call against its registered JSON Schema top-level contract.
pub fn validate_tool_args(spec: &ToolSpec, args: &Value) -> ToolResult<()> {
    let map = args
        .as_object()
        .ok_or_else(|| ToolError::invalid("Tool arguments must be a JSON object."))?;
    let props = spec.input_schema["properties"]
        .as_object()
        .ok_or_else(|| ToolError::internal("Tool schema is missing properties."))?;
    if let Some(required) = spec.input_schema["required"].as_array() {
        let missing: Vec<&str> = required
            .iter()
            .filter_map(Value::as_str)
            .filter(|key| !map.contains_key(*key))
            .collect();
        if !missing.is_empty() {
            if missing.len() == 1 {
                return Err(ToolError::invalid(format!(
                    "Missing required argument `{}`.",
                    missing[0]
                )));
            }
            let list = missing
                .iter()
                .map(|k| format!("`{k}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ToolError::invalid(format!(
                "Missing required arguments: {list}."
            )));
        }
    }
    let disallow_extra = spec.input_schema["additionalProperties"].as_bool() == Some(false);
    for (k, v) in map {
        let Some(field) = props.get(k) else {
            if disallow_extra {
                let mut allowed: Vec<&str> = props.keys().map(String::as_str).collect();
                allowed.sort_unstable();
                let allowed_list = allowed
                    .iter()
                    .map(|a| format!("`{a}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(ToolError::invalid(format!(
                    "Unknown tool argument `{k}` (allowed: {allowed_list})."
                )));
            }
            continue;
        };
        if let Some(expected) = field["type"].as_str() {
            let ok = match expected {
                "string" => v.is_string(),
                "integer" => v.as_i64().is_some() || v.as_u64().is_some(),
                "number" => v.as_f64().is_some_and(f64::is_finite),
                "boolean" => v.is_boolean(),
                "array" => v.is_array(),
                "object" => v.is_object(),
                _ => true,
            };
            if !ok {
                return Err(ToolError::invalid(format!(
                    "Invalid type for argument `{k}` (expected {expected})."
                )));
            }
        }
    }
    Ok(())
}

/// Execute a canonical registry tool against `doc` at `current_revision`.
///
/// Mutating calls validate the complete modified document before returning; on error,
/// `doc` is guaranteed to remain completely unchanged.
pub fn execute_on_document(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let default_cache = default_cache_root();
    let ctx = ToolContext {
        cache_root: default_cache.as_deref(),
        ..ToolContext::default()
    };
    execute_with_context(doc, current_revision, name, args, &ctx)
}

/// Execute a canonical registry tool against `doc` with optional audio/cache/media context.
pub fn execute_with_context(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let spec = registry_specs()
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| ToolError::not_found(format!("Unknown Ugli tool `{name}`.")))?;
    validate_tool_args(&spec, args)?;
    let before_snapshot = (!spec.read_only).then(|| doc.clone());

    let outcome = match name {
        "get_project_summary" => Ok(ToolOutcome {
            payload: project_summary(doc, current_revision),
            mutated: false,
            undo_label: String::new(),
        }),
        "prepare_movie_export"
        | "start_movie_export"
        | "get_movie_export"
        | "cancel_movie_export" => movie::execute(doc, current_revision, name, args, ctx),
        "get_cut_transcript" => transcript::execute(doc, current_revision, args),
        "get_audio_levels" => audio::execute_levels(doc, current_revision, args, ctx),
        "get_silences" => audio::execute_silences(doc, current_revision, args, ctx),
        "get_audio_mix" => audio::execute_get_audio_mix(doc, current_revision),
        "set_audio_mix" => audio::execute_set_audio_mix(doc, current_revision, args),
        "get_storyboard" => visual::execute_storyboard(doc, current_revision, args, ctx),
        "get_clip_frame" => visual::execute_clip_frame(doc, current_revision, args, ctx),
        "get_clip_preview" => visual::execute_clip_preview(doc, current_revision, args, ctx),
        "get_screen_events" => visual::execute_screen_events(doc, current_revision, args, ctx),
        "list_visual_changes" => {
            visual::execute_list_visual_changes(doc, current_revision, args, ctx)
        }
        "search_project_moments" => {
            visual::execute_search_project_moments(doc, current_revision, args, ctx)
        }
        "get_mouse_events" => telemetry::execute(doc, current_revision, args, ctx),
        "run_dsp_physics_pass" => crate::physics::execute_tool(doc, current_revision, args, ctx),
        "run_post_stop_recipe" => {
            crate::recording::post_stop::execute_tool(doc, current_revision, args, ctx)
        }
        "apply_project_edits" => batch::execute_with_context(doc, current_revision, args, ctx),
        "get_editing_brief" => brief::execute(doc, current_revision, args, ctx),
        "transcribe_media" => {
            crate::transcribe::headless::execute(doc, current_revision, args, ctx)
        }
        "list_zooms"
        | "add_zoom"
        | "update_zoom"
        | "delete_zoom"
        | "set_cursor_style"
        | "generate_auto_zooms" => zoom::execute(doc, current_revision, name, args, ctx),
        "resolve_recording_look"
        | "list_layout_presets"
        | "save_layout_preset"
        | "delete_layout_preset"
        | "set_layout_transition"
        | "generate_auto_layouts" => layouts::execute(doc, current_revision, name, args, ctx),
        "list_skills" | "save_skill" | "delete_skill" => {
            skills::execute(doc, current_revision, name, args)
        }
        "list_versions" | "create_version" | "switch_version" | "delete_version" => {
            versions::execute(doc, current_revision, name, args)
        }
        "get_editing_dna"
        | "update_brand_kit"
        | "upsert_style_playbook"
        | "delete_style_playbook"
        | "dismiss_learned_rule"
        | "set_project_style_override"
        | "extract_style_profile"
        | "export_style_profile"
        | "import_style_profile"
        | "list_style_memory"
        | "set_style_memory_enabled"
        | "record_edit_feedback"
        | "accept_learned_rule"
        | "clear_style_memory"
        | "record_ai_usage"
        | "list_style_packs"
        | "apply_style_pack"
        | "save_style_pack" => memory::execute_with_context(doc, current_revision, name, args, ctx),
        "list_media_overlays"
        | "add_media_overlay"
        | "update_media_overlay"
        | "delete_media_overlay"
        | "list_masks"
        | "add_mask"
        | "update_mask"
        | "delete_mask"
        | "get_voice_polish"
        | "set_voice_polish"
        | "set_music_track"
        | "clear_music_track"
        | "list_audio_library"
        | "list_audio_clips"
        | "add_audio_clip"
        | "update_audio_clip"
        | "delete_audio_clip"
        | "synthesize_procedural_sfx"
        | "manage_creative_packs"
        | "list_transition_presets"
        | "list_transitions"
        | "set_transition"
        | "delete_transition"
        | "apply_transition_to_all"
        | "list_filter_presets"
        | "apply_filter_preset"
        | "clear_clip_filter"
        | "set_clip_filters"
        | "list_export_presets"
        | "list_animation_templates"
        | "apply_animation_template"
        | "patch_clip_animation"
        | "add_freeze_frame"
        | "update_freeze_frame"
        | "delete_freeze_frame"
        | "add_slate_clip"
        | "update_slate_clip"
        | "delete_slate_clip"
        | "import_media"
        | "add_broll_cutaway"
        | "set_clip_speed"
        | "delete_clip_speed"
        | "list_clip_transforms"
        | "set_clip_transform"
        | "reset_clip_transform" => {
            pro::execute_with_context(doc, current_revision, name, args, ctx)
        }
        "list_video_templates"
        | "get_video_template"
        | "plan_video_template"
        | "render_template_preview"
        | "apply_video_template"
        | "revise_video_template"
        | "compose_video_templates"
        | "swap_template_block"
        | "remove_template_block"
        | "analyze_reference_video"
        | "save_custom_template"
        | "delete_custom_template" => templates::execute(doc, current_revision, name, args, ctx),
        "cleanup_residual_gaps"
        | "verify_cut_seams"
        | "verify_visual_composition"
        | "verify_export_file"
        | "run_qa_and_physics" => verify::execute(doc, current_revision, name, args, ctx),
        "get_editor_context" | "diff_revisions" | "revert_domain" => {
            context::execute(doc, current_revision, name, args, ctx)
        }
        "get_subject_framing"
        | "auto_reframe_clips"
        | "get_speech_energy"
        | "get_audio_beats"
        | "verify_audio_mix" => perception::execute(doc, current_revision, name, args, ctx),
        "render_quick_preview"
        | "find_best_cover_frame"
        | "export_cover_frame"
        | "list_review_notes"
        | "add_review_note"
        | "resolve_review_note" => delivery::execute(doc, current_revision, name, args, ctx),
        "manage_clip_vfx" | "auto_grade_clips" | "render_lottie_overlay" => {
            vfx::execute(doc, current_revision, name, args, ctx)
        }
        "manage_motion_graphics"
        | "render_graphics_job"
        | "search_creative_catalog"
        | "inspect_graphic_visuals" => graphics::execute(doc, current_revision, name, args, ctx),
        _ => editor::execute(doc, current_revision, name, args, ctx),
    }?;
    if outcome.mutated
        && !matches!(name, "undo" | "redo")
        && let Some(ref before) = before_snapshot
    {
        context::record_revision_transition(
            before,
            doc,
            current_revision,
            current_revision + 1,
            &outcome.undo_label,
        );
    }
    Ok(outcome)
}

pub fn project_summary(doc: &Document, current_revision: u64) -> Value {
    let kept =
        crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts).unwrap_or_default();
    let kept_ms: i64 = kept
        .iter()
        .map(|k| k.range.duration().0 * 1000 / crate::time::FLICKS_PER_SECOND)
        .sum();
    let rendered_clock =
        crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts).ok();
    let edited_ms: i64 = rendered_clock
        .as_ref()
        .map(|c| c.edited_duration_ms.round() as i64)
        .unwrap_or(kept_ms);
    let rendered_ms: i64 = rendered_clock
        .as_ref()
        .map(|c| c.rendered_duration_ms.round() as i64)
        .unwrap_or(edited_ms);
    let playable_clips = rendered_clock
        .as_ref()
        .map(|c| c.segments.len())
        .unwrap_or(kept.len());
    let seam_count = rendered_clock
        .as_ref()
        .map(|c| c.seams.len())
        .unwrap_or_else(|| kept.len().saturating_sub(1));
    let source_ms: i64 = doc
        .project
        .sources()
        .iter()
        .map(|s| s.duration.0 * 1000 / crate::time::FLICKS_PER_SECOND)
        .sum();
    let sources: Vec<Value> = doc
        .project
        .sources()
        .iter()
        .map(|s| {
            json!({
                "id": s.id.as_uuid().to_string(),
                "order": s.order,
                "durationMs": s.duration.0 * 1000 / crate::time::FLICKS_PER_SECOND,
                "width": s.display_width,
                "height": s.display_height,
                "hasAudio": s.has_audio,
                "included": !doc.cuts.excluded_sources().contains(&s.id),
            })
        })
        .collect();
    let style_memory = memory::load_store(doc);
    let merged_prefs = style_memory.merged_active_preferences();
    json!({
        "projectId": doc.project.id.as_uuid().to_string(),
        "name": doc.project.name,
        "revision": current_revision,
        "agentRevision": doc.captions.agent_revision,
        "canvas": doc.project.canvas,
        "sourceDurationMs": source_ms,
        "editedDurationMs": edited_ms,
        "renderedDurationMs": rendered_ms,
        "appliedTemplate": doc.project.applied_template,
        "appliedTemplates": doc.project.applied_templates,
        "effectiveAspectRatio": doc.project.effective_aspect_label(),
        "creatorPreferences": {
            "enabled": style_memory.enabled,
            "acceptedRules": style_memory.accepted_rules,
            "mergedPreferences": merged_prefs,
        },
        "aiUsage": doc.project.ai_usage.compact_summary(),
        "sources": sources,
        "counts": {
            "words": doc.words.len(),
            "cuts": doc.cuts.all().count(),
            "approvedCuts": doc.cuts.all().filter(|c| c.removes_footage()).count(),
            "keptClips": kept.len(),
            "playableClips": playable_clips,
            "seamCount": seam_count,
            "recordingLayouts": doc.project.recording_layouts.len(),
            "timedTexts": doc.project.timed_texts.len(),
            "animations": doc.project.animations.len(),
            "audioClips": doc.project.audio_clips.len(),
            "colorGrades": doc.project.color_grades.len(),
            "clipVfxStacks": doc.project.clip_vfx_stacks.len(),
            "graphicAssets": doc.project.graphic_assets.len(),
            "transitions": doc.project.transitions.len(),
            "zoomSections": doc.project.zoom_sections.len(),
            "freezeFrames": doc.project.freeze_frames.len(),
            "slateClips": doc.project.slate_clips.len(),
            "captionsEnabled": doc.captions.enabled,
            "glossaryTerms": doc.captions.glossary.len(),
        }
    })
}

/// Check `doc.conversation["toolIdempotency"]` for a previously committed result.
pub(crate) fn lookup_idempotency(doc: &Document, key: &str) -> Option<Value> {
    doc.conversation
        .get("toolIdempotency")
        .and_then(Value::as_array)?
        .iter()
        .rev()
        .find(|entry| entry["key"].as_str() == Some(key))
        .map(|entry| entry["result"].clone())
}

/// Record a committed idempotency key in a bounded ring of `MAX_IDEMPOTENCY_ENTRIES`.
pub(crate) fn record_idempotency(doc: &mut Document, key: &str, revision: u64, result: &Value) {
    if !doc.conversation.is_object() {
        doc.conversation = json!({});
    }
    let map = doc
        .conversation
        .as_object_mut()
        .expect("conversation ensured object");
    let entries = map
        .entry("toolIdempotency")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !entries.is_array() {
        *entries = Value::Array(Vec::new());
    }
    let arr = entries.as_array_mut().expect("array ensured");
    arr.retain(|e| e["key"].as_str() != Some(key));
    arr.push(json!({
        "key": key,
        "revision": revision,
        "result": result,
    }));
    if arr.len() > MAX_IDEMPOTENCY_ENTRIES {
        let excess = arr.len() - MAX_IDEMPOTENCY_ENTRIES;
        arr.drain(..excess);
    }
}
