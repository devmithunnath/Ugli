//! Non-destructive multi-version sequence tools (AGT-07).
use super::{ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    cutlist::CutList,
    model::{
        project::ProjectCanvas,
        version::{MAX_SEQUENCE_VERSIONS, SequenceCaptions, SequencePresentation, SequenceVersion},
    },
    project::Document,
};
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_versions".into(),
            description: "List non-destructive sequence versions in this project and which version is currently active.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "create_version".into(),
            description: "Create a named alternate sequence version (e.g. '60s Teaser' or 'Vertical Reel') sharing the project's source media.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "canvas": { "type": "string", "description": "Optional target canvas: Landscape16x9 or Vertical9x16" },
                    "switchTo": { "type": "boolean", "description": "Switch to the new version immediately (default true)" }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "switch_version".into(),
            description: "Save the current version's state and switch the live timeline to another named sequence version.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_version".into(),
            description: "Delete a non-active sequence version by ID.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                },
                "required": ["id"],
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
        "list_versions" => list_versions(doc, current_revision),
        "create_version" => create_version(doc, current_revision, args),
        "switch_version" => switch_version(doc, current_revision, args),
        "delete_version" => delete_version(doc, current_revision, args),
        _ => Err(ToolError::not_found(format!(
            "Unknown version tool `{name}`"
        ))),
    }
}

fn presentation(doc: &Document) -> SequencePresentation {
    SequencePresentation {
        media_overlays: doc.project.media_overlays.clone(),
        redaction_masks: doc.project.redaction_masks.clone(),
        color_grades: doc.project.color_grades.clone(),
        cursor_style: doc.project.cursor_style.clone(),
        voice_polish: doc.project.voice_polish.clone(),
        music_track: doc.project.music_track.clone(),
        framing: doc
            .project
            .sources()
            .iter()
            .map(|s| (s.id, s.framing.clone()))
            .collect(),
        captions: SequenceCaptions {
            enabled: doc.captions.enabled,
            language: doc.captions.language.clone(),
            hide_fillers: doc.captions.hide_fillers,
            fix_names: doc.captions.fix_names,
            rules: doc.captions.rules.clone(),
            style: doc.captions.style.clone(),
            visuals: doc.captions.visuals.clone(),
            edits: doc.captions.edits.clone(),
            translations: doc.captions.translations.clone(),
        },
        audio_clips: doc.project.audio_clips.clone(),
        transitions: doc.project.transitions.clone(),
        applied_template: doc.project.applied_template.clone(),
        applied_templates: doc.project.applied_templates.clone(),
        sequence_instances: doc.project.sequence_instances.clone(),
        freeze_frames: doc.project.freeze_frames.clone(),
        slate_clips: doc.project.slate_clips.clone(),
        speed_segments: doc.project.speed_segments.clone(),
        clip_transforms: doc.project.clip_transforms.clone(),
        reframe_tracks: doc.project.reframe_tracks.clone(),
        clip_vfx_stacks: doc.project.clip_vfx_stacks.clone(),
        graphic_assets: doc.project.graphic_assets.clone(),
    }
}

fn snapshot_live_state(doc: &Document, id: String, name: String) -> SequenceVersion {
    SequenceVersion {
        id,
        name,
        created_at: Utc::now(),
        canvas: doc.project.canvas,
        cuts: doc.cuts.all().cloned().collect(),
        excluded_sources: doc.cuts.excluded_sources().iter().copied().collect(),
        kept_splits: doc.cuts.kept_splits().iter().copied().collect(),
        recording_layouts: doc.project.recording_layouts.clone(),
        zoom_sections: doc.project.zoom_sections.clone(),
        timed_texts: doc.project.timed_texts.clone(),
        animations: doc.project.animations.clone(),
        audio_mix: doc.project.audio_mix.clone(),
        presentation: Some(presentation(doc)),
    }
}

fn save_live_into_active_slot(doc: &mut Document) {
    // Freeze all legacy slots together before switching away from their shared presentation.
    if doc
        .project
        .versions
        .iter()
        .any(|v| v.presentation.is_none())
    {
        let inherited = presentation(doc);
        for slot in &mut doc.project.versions {
            if slot.presentation.is_none() {
                slot.presentation = Some(inherited.clone());
            }
        }
    }
    if let Some(active_id) = doc.project.active_version_id.clone()
        && let Some(pos) = doc.project.versions.iter().position(|v| v.id == active_id)
    {
        let existing_name = doc.project.versions[pos].name.clone();
        let existing_created = doc.project.versions[pos].created_at;
        let mut snap = snapshot_live_state(doc, active_id, existing_name);
        snap.created_at = existing_created;
        doc.project.versions[pos] = snap;
    }
}

fn apply_version_to_live(doc: &mut Document, version: &SequenceVersion) -> ToolResult<()> {
    let mut new_cuts =
        CutList::new(doc.project.sources()).map_err(|e| ToolError::invalid(e.to_string()))?;
    let invalid = |err: crate::cutlist::CutError| ToolError::invalid(err.to_string());
    for sid in &version.excluded_sources {
        new_cuts.set_source_included(*sid, false).map_err(invalid)?;
    }
    for &(sid, at) in &version.kept_splits {
        new_cuts.set_kept_split(sid, at, true).map_err(invalid)?;
    }
    let changes = version
        .cuts
        .iter()
        .map(|cut| crate::history::CutDelta {
            before: None,
            after: Some(cut.clone()),
        })
        .collect::<Vec<_>>();
    new_cuts.restore_batch(&changes).map_err(invalid)?;
    if let Some(p) = &version.presentation {
        doc.project.media_overlays.clone_from(&p.media_overlays);
        doc.project.redaction_masks.clone_from(&p.redaction_masks);
        doc.project.color_grades.clone_from(&p.color_grades);
        doc.project.cursor_style.clone_from(&p.cursor_style);
        doc.project.voice_polish.clone_from(&p.voice_polish);
        doc.project.music_track.clone_from(&p.music_track);
        for (id, framing) in &p.framing {
            doc.project
                .set_source_framing(*id, framing.clone())
                .map_err(|e| ToolError::invalid(e.to_string()))?;
        }
        doc.captions.enabled = p.captions.enabled;
        doc.captions.language.clone_from(&p.captions.language);
        doc.captions.hide_fillers = p.captions.hide_fillers;
        doc.captions.fix_names = p.captions.fix_names;
        doc.captions.rules.clone_from(&p.captions.rules);
        doc.captions.style.clone_from(&p.captions.style);
        doc.captions.visuals.clone_from(&p.captions.visuals);
        doc.captions.edits.clone_from(&p.captions.edits);
        doc.captions
            .translations
            .clone_from(&p.captions.translations);
        doc.project.audio_clips.clone_from(&p.audio_clips);
        doc.project.transitions.clone_from(&p.transitions);
        doc.project.applied_template.clone_from(&p.applied_template);
        doc.project
            .applied_templates
            .clone_from(&p.applied_templates);
        doc.project
            .sequence_instances
            .clone_from(&p.sequence_instances);
        doc.project.freeze_frames.clone_from(&p.freeze_frames);
        doc.project.slate_clips.clone_from(&p.slate_clips);
        doc.project.speed_segments.clone_from(&p.speed_segments);
        doc.project.clip_transforms.clone_from(&p.clip_transforms);
        doc.project.reframe_tracks.clone_from(&p.reframe_tracks);
        doc.project.clip_vfx_stacks.clone_from(&p.clip_vfx_stacks);
        doc.project.graphic_assets.clone_from(&p.graphic_assets);
    }
    doc.cuts = new_cuts;
    doc.project.canvas = version.canvas;
    doc.project.recording_layouts = version.recording_layouts.clone();
    doc.project.zoom_sections = version.zoom_sections.clone();
    doc.project.timed_texts = version.timed_texts.clone();
    doc.project.animations = version.animations.clone();
    doc.project.audio_mix = version.audio_mix.clone();
    doc.project.active_version_id = Some(version.id.clone());
    Ok(())
}

/// Returns `true` when a saved `SequenceVersion` was generated by applying a video template.
pub(crate) fn is_template_generated_version(version: &SequenceVersion) -> bool {
    version
        .presentation
        .as_ref()
        .is_some_and(|p| p.applied_template.is_some() || !p.applied_templates.is_empty())
}

/// Returns `true` when the live document is currently a template-generated sequence.
pub(crate) fn is_live_template_generated(doc: &Document) -> bool {
    doc.project.applied_template.is_some() || !doc.project.applied_templates.is_empty()
}

/// Resolve the clean base version ID for planning or applying a video template:
/// - If `requested_base_version_id` is provided, validate it exists and return it.
/// - Otherwise, if the active document is already a template-generated child, walk the
///   `parent_version_id` chain to find the nearest non-template ancestor (typically `"Main"`),
///   falling back to the first non-template version if parent metadata is missing.
/// - Returns `Ok(None)` when branching directly from the current live state (already non-template,
///   or no non-template ancestor exists yet).
pub(crate) fn resolve_clean_template_base_version_id(
    doc: &Document,
    requested_base_version_id: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(raw) = requested_base_version_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if doc.project.versions.iter().any(|v| v.id == raw)
            || (doc.project.versions.is_empty()
                && doc.project.active_version_id.as_deref() == Some(raw))
        {
            return Ok(Some(raw.to_string()));
        }
        return Err(format!(
            "Unknown baseVersionId `{raw}`. Call list_versions to inspect available sequence versions."
        ));
    }

    if !is_live_template_generated(doc) {
        return Ok(None);
    }

    let mut visited = std::collections::BTreeSet::new();
    if let Some(active_id) = doc.project.active_version_id.as_deref() {
        visited.insert(active_id.to_string());
    }
    let mut cursor = doc
        .project
        .applied_template
        .as_ref()
        .and_then(|r| r.parent_version_id.clone());

    while let Some(candidate_id) = cursor {
        if !visited.insert(candidate_id.clone()) {
            break;
        }
        let Some(ver) = doc.project.versions.iter().find(|v| v.id == candidate_id) else {
            break;
        };
        if !is_template_generated_version(ver) {
            return Ok(Some(ver.id.clone()));
        }
        cursor = ver
            .presentation
            .as_ref()
            .and_then(|p| p.applied_template.as_ref())
            .and_then(|r| r.parent_version_id.clone());
    }

    if let Some(first_clean) = doc
        .project
        .versions
        .iter()
        .find(|v| !is_template_generated_version(v))
    {
        return Ok(Some(first_clean.id.clone()));
    }

    Ok(None)
}

/// Produce a read-only `Document` snapshot hydrated with `version_id` without mutating `doc`.
pub(crate) fn document_for_version(doc: &Document, version_id: &str) -> Result<Document, String> {
    if doc.project.active_version_id.as_deref() == Some(version_id) {
        return Ok(doc.clone());
    }
    let Some(target) = doc
        .project
        .versions
        .iter()
        .find(|v| v.id == version_id)
        .cloned()
    else {
        return Err(format!("Unknown sequence version `{version_id}`."));
    };
    let mut cloned = doc.clone();
    save_live_into_active_slot(&mut cloned);
    apply_version_to_live(&mut cloned, &target).map_err(|e| e.message)?;
    Ok(cloned)
}

/// Snapshot the live parent sequence (creating `"Main"` on first branch if needed) and reserve
/// an isolated child version in a cloned working `Document` before recipe compilation, with
/// optional explicit `base_version_id` and automatic clean branching from the nearest non-template
/// ancestor when the active version is already a template-generated child.
/// Returns `(parent_version_id, child_version_id)`. Because callers operate on a cloned `Document`,
/// any validation or compilation failure leaves the live project completely untouched (T2).
pub(crate) fn begin_recipe_child_version_from(
    working: &mut Document,
    child_name: String,
    target_canvas: ProjectCanvas,
    requested_base_version_id: Option<&str>,
) -> Result<(String, String), String> {
    let parent_id = if working.project.versions.is_empty() {
        if let Some(raw) = requested_base_version_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && working.project.active_version_id.as_deref() != Some(raw)
        {
            return Err(format!(
                "Unknown baseVersionId `{raw}`. Call list_versions to inspect available sequence versions."
            ));
        }
        let main_id = format!("ver-{}", Uuid::now_v7());
        let main_snap = snapshot_live_state(working, main_id.clone(), "Main".into());
        working.project.versions.push(main_snap);
        working.project.active_version_id = Some(main_id.clone());
        main_id
    } else {
        // Save the currently active version (e.g. Template A's child) untouched before branching!
        save_live_into_active_slot(working);
        let resolved_base =
            resolve_clean_template_base_version_id(working, requested_base_version_id)?;
        if let Some(base_id) = resolved_base {
            if working.project.active_version_id.as_deref() != Some(base_id.as_str()) {
                let target = working
                    .project
                    .versions
                    .iter()
                    .find(|v| v.id == base_id)
                    .cloned()
                    .ok_or_else(|| format!("Unknown baseVersionId `{base_id}`."))?;
                apply_version_to_live(working, &target).map_err(|e| e.message)?;
            }
            base_id
        } else {
            working
                .project
                .active_version_id
                .clone()
                .unwrap_or_else(|| working.project.versions[0].id.clone())
        }
    };

    if working.project.versions.len() >= MAX_SEQUENCE_VERSIONS {
        return Err(format!(
            "Maximum sequence versions ({MAX_SEQUENCE_VERSIONS}) reached. Delete an unused version before applying a new recipe."
        ));
    }

    let child_id = format!("ver-{}", Uuid::now_v7());
    let mut child = snapshot_live_state(working, child_id.clone(), child_name);
    child.canvas = target_canvas;
    working.project.versions.push(child);
    working.project.active_version_id = Some(child_id.clone());
    working.project.canvas = target_canvas;
    Ok((parent_id, child_id))
}

/// Persist the live document's final compiled state back into the active version slot.
pub(crate) fn sync_active_version_slot(working: &mut Document) {
    save_live_into_active_slot(working);
}

fn list_versions(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    let active = doc.project.active_version_id.as_deref();
    let items: Vec<Value> = doc
        .project
        .versions
        .iter()
        .map(|v| {
            json!({
                "id": v.id,
                "name": v.name,
                "canvas": v.canvas,
                "cutCount": v.cuts.len(),
                "timedTextCount": v.timed_texts.len(),
                "zoomCount": v.zoom_sections.len(),
                "active": active == Some(v.id.as_str())
            })
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "activeVersionId": doc.project.active_version_id,
            "versions": items
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn parse_canvas(raw: &str) -> ToolResult<ProjectCanvas> {
    match raw {
        "Landscape16x9" | "landscape" | "16:9" => Ok(ProjectCanvas::Landscape16x9),
        "Vertical9x16" | "portrait" | "vertical" | "9:16" => Ok(ProjectCanvas::Vertical9x16),
        other => Err(ToolError::invalid(format!("Unsupported canvas `{other}`"))),
    }
}

fn create_version(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let name = args["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("`name` must be a non-empty string"))?;
    let switch_to = args["switchTo"].as_bool().unwrap_or(true);
    let target_canvas = match args["canvas"].as_str() {
        Some(c) => Some(parse_canvas(c)?),
        None => None,
    };

    let mut working = doc.clone();
    // Ensure original Main version is captured before branching a second version.
    if working.project.versions.is_empty() {
        let main_id = format!("ver-{}", Uuid::now_v7());
        let main_snap = snapshot_live_state(&working, main_id.clone(), "Main".into());
        working.project.versions.push(main_snap);
        working.project.active_version_id = Some(main_id);
    } else {
        save_live_into_active_slot(&mut working);
    }

    if working.project.versions.len() >= MAX_SEQUENCE_VERSIONS {
        return Err(ToolError::conflict("Maximum sequence versions reached"));
    }

    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("ver-{}", Uuid::now_v7()));
    if working.project.versions.iter().any(|v| v.id == id) {
        return Err(ToolError::conflict(format!(
            "Sequence version ID `{id}` already exists"
        )));
    }

    let mut new_ver = snapshot_live_state(&working, id.clone(), name.to_string());
    if let Some(canvas) = target_canvas {
        new_ver.canvas = canvas;
    }
    working.project.versions.push(new_ver.clone());
    if switch_to {
        apply_version_to_live(&mut working, &new_ver)?;
    }

    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "version": {
                "id": new_ver.id,
                "name": new_ver.name,
                "canvas": new_ver.canvas
            },
            "activeVersionId": doc.project.active_version_id,
            "totalVersions": doc.project.versions.len()
        }),
        mutated: true,
        undo_label: format!("Create version \"{}\"", new_ver.name),
    })
}

fn switch_version(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let req_id = args["id"].as_str();
    let req_name = args["name"].as_str();
    if req_id.is_none() && req_name.is_none() {
        return Err(ToolError::invalid("Provide version `id` or `name`"));
    }

    let mut working = doc.clone();
    save_live_into_active_slot(&mut working);

    let target = working
        .project
        .versions
        .iter()
        .find(|v| {
            req_id.is_some_and(|id| v.id == id)
                || req_name.is_some_and(|n| v.name.eq_ignore_ascii_case(n))
        })
        .cloned()
        .ok_or_else(|| ToolError::not_found("Sequence version not found"))?;

    if working.project.active_version_id.as_deref() == Some(target.id.as_str()) {
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "activeVersionId": target.id,
                "name": target.name,
                "changed": false
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    apply_version_to_live(&mut working, &target)?;
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "activeVersionId": target.id,
            "name": target.name,
            "canvas": target.canvas,
            "changed": true
        }),
        mutated: true,
        undo_label: format!("Switch to version \"{}\"", target.name),
    })
}

fn delete_version(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing version `id`"))?;
    if doc.project.active_version_id.as_deref() == Some(id) {
        return Err(ToolError::conflict(
            "Switch to another version before deleting the active version",
        ));
    }
    let mut working = doc.clone();
    let before = working.project.versions.len();
    working.project.versions.retain(|v| v.id != id);
    if working.project.versions.len() == before {
        return Err(ToolError::not_found(format!(
            "Sequence version `{id}` not found"
        )));
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "deletedId": id,
            "totalVersions": doc.project.versions.len()
        }),
        mutated: true,
        undo_label: "Delete sequence version".into(),
    })
}
