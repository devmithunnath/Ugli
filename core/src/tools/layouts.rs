//! Animated auto-layout generator, layout transitions, and saved layout presets (ZOOM-04).
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    model::recording_layout::{
        LayoutTransition, MAX_LAYOUT_PRESETS, MAX_LAYOUT_TRANSITION_MS, PictureLayout,
        PictureRange, PictureSection, PipCorner, SavedLayoutPreset,
    },
    project::Document,
    recording::telemetry::MouseTelemetryTrack,
    time::FLICKS_PER_SECOND,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "resolve_recording_look".into(),
            description: "Preview a Layout inspector look as editable geometry. Pass its layout to set_recording_layout to apply.".into(),
            read_only: true, destructive: false,
            input_schema: json!({"type":"object","properties":{
                "look":{"enum":["stacked_demo","screen_inset","presenter","presenter_example","screen_only"]},
                "screenAspect":{"type":"number","exclusiveMinimum":0},
                "cameraAspect":{"type":"number","exclusiveMinimum":0},
                "screenShare":{"type":"integer","minimum":30,"maximum":75,"default":60},
                "swapped":{"type":"boolean","default":false},
                "framed":{"type":"boolean","default":false}
            },"required":["look","screenAspect","cameraAspect"],"additionalProperties":false}),
        },
        ToolSpec {
            name: "list_layout_presets".into(),
            description: "List built-in and saved custom screen/camera layout presets.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "save_layout_preset".into(),
            description: "Save a reusable named screen/camera layout preset on the project.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "preset": { "type": "string", "description": "Optional built-in base preset: full_screen, full_camera, pip_bottom_right, pip_bottom_left, pip_top_right, pip_top_left, side_by_side" },
                    "layout": { "type": "object", "description": "Optional explicit PictureLayout JSON" }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_layout_preset".into(),
            description: "Delete a saved custom layout preset by ID.".into(),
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
        ToolSpec {
            name: "set_layout_transition".into(),
            description: "Set hard cut or smooth ease transition duration on recording layout sections.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "transition": { "type": "string", "description": "cut or smooth_ease" },
                    "durationMs": { "type": "integer", "description": "Ease duration in ms (0..1500, default 350 for smooth_ease)" },
                    "sectionIndex": { "type": "integer", "description": "Optional 0-based section index; omits to update all sections for the source" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "generate_auto_layouts".into(),
            description: "Automatically switch between full camera intros/outros and non-occluding screen+PIP demo layouts based on click telemetry and speech.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "transitionMs": { "type": "integer", "description": "Smooth ease duration between layout changes in ms (default 350)" },
                    "introCameraMs": { "type": "integer", "description": "Minimum talking-head intro/outro gap without clicks before switching to full camera (default 2000)" },
                    "preserveManual": { "type": "boolean", "description": "Keep existing manual layout sections untouched if already present (default true)" }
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
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    match name {
        "resolve_recording_look" => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Options {
                look: crate::model::recording_look::RecordingLook,
                screen_aspect: f64,
                camera_aspect: f64,
                screen_share: Option<u8>,
                #[serde(default)]
                swapped: bool,
                #[serde(default)]
                framed: bool,
            }
            let o: Options = serde_json::from_value(args.clone())
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            let layout = crate::model::recording_look::resolve_recording_look(
                o.look,
                o.screen_aspect,
                o.camera_aspect,
                o.screen_share.unwrap_or(60),
                o.swapped,
                o.framed,
            )
            .ok_or_else(|| ToolError::invalid("Invalid source aspect or screen share"))?;
            Ok(ToolOutcome {
                payload: json!({"revision":current_revision,"layout":layout}),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "list_layout_presets" => list_layout_presets(doc, current_revision),
        "save_layout_preset" => save_layout_preset(doc, current_revision, args),
        "delete_layout_preset" => delete_layout_preset(doc, current_revision, args),
        "set_layout_transition" => set_layout_transition(doc, current_revision, args),
        "generate_auto_layouts" => generate_auto_layouts(doc, current_revision, args, ctx),
        _ => Err(ToolError::not_found(format!(
            "Unknown layout tool `{name}`"
        ))),
    }
}

fn resolve_builtin_preset(name: &str) -> Option<PictureLayout> {
    match name {
        "full_screen" => Some(PictureLayout::preset_full_screen()),
        "full_camera" => Some(PictureLayout::preset_full_camera()),
        "pip_bottom_right" => Some(PictureLayout::preset_pip_corner(PipCorner::BottomRight)),
        "pip_bottom_left" => Some(PictureLayout::preset_pip_corner(PipCorner::BottomLeft)),
        "pip_top_right" => Some(PictureLayout::preset_pip_corner(PipCorner::TopRight)),
        "pip_top_left" => Some(PictureLayout::preset_pip_corner(PipCorner::TopLeft)),
        "side_by_side" => Some(PictureLayout::preset_side_by_side()),
        _ => None,
    }
}

fn list_layout_presets(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    let builtins = json!([
        { "id": "full_screen", "name": "Full Screen", "builtIn": true },
        { "id": "full_camera", "name": "Full Camera", "builtIn": true },
        { "id": "pip_bottom_right", "name": "Screen + Camera (Bottom Right)", "builtIn": true },
        { "id": "pip_bottom_left", "name": "Screen + Camera (Bottom Left)", "builtIn": true },
        { "id": "pip_top_right", "name": "Screen + Camera (Top Right)", "builtIn": true },
        { "id": "pip_top_left", "name": "Screen + Camera (Top Left)", "builtIn": true },
        { "id": "side_by_side", "name": "Side by Side", "builtIn": true }
    ]);
    let saved: Vec<Value> = doc
        .project
        .layout_presets
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "builtIn": false,
                "layout": p.layout
            })
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "builtInPresets": builtins,
            "savedPresets": saved
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn save_layout_preset(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let name = args["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("`name` must be a non-empty string"))?;
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("preset-{}", Uuid::now_v7()));

    let layout = if let Some(raw) = args.get("layout") {
        serde_json::from_value::<PictureLayout>(raw.clone())
            .map_err(|e| ToolError::invalid(format!("Invalid `layout` object: {e}")))?
    } else if let Some(preset_name) = args["preset"].as_str() {
        resolve_builtin_preset(preset_name)
            .ok_or_else(|| ToolError::invalid(format!("Unknown preset `{preset_name}`")))?
    } else {
        PictureLayout::preset_pip_corner(PipCorner::BottomRight)
    };

    let preset = SavedLayoutPreset {
        id: id.clone(),
        name: name.to_string(),
        layout,
    };
    preset
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;

    let mut working = doc.clone();
    if let Some(existing) = working
        .project
        .layout_presets
        .iter_mut()
        .find(|p| p.id == id)
    {
        *existing = preset.clone();
    } else {
        if working.project.layout_presets.len() >= MAX_LAYOUT_PRESETS {
            return Err(ToolError::conflict("Maximum saved layout presets reached"));
        }
        working.project.layout_presets.push(preset.clone());
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "preset": {
                "id": preset.id,
                "name": preset.name
            },
            "totalSavedPresets": doc.project.layout_presets.len()
        }),
        mutated: true,
        undo_label: format!("Save layout preset \"{}\"", preset.name),
    })
}

fn delete_layout_preset(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing preset `id`"))?;
    let mut working = doc.clone();
    let before = working.project.layout_presets.len();
    working.project.layout_presets.retain(|p| p.id != id);
    if working.project.layout_presets.len() == before {
        return Err(ToolError::not_found(format!(
            "Saved layout preset `{id}` not found"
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
            "totalSavedPresets": doc.project.layout_presets.len()
        }),
        mutated: true,
        undo_label: "Delete layout preset".into(),
    })
}

fn resolve_source(
    doc: &Document,
    requested: Option<&str>,
) -> ToolResult<(crate::model::SourceId, String, i64)> {
    let source = if let Some(id) = requested {
        doc.project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == id)
            .ok_or_else(|| ToolError::not_found(format!("Unknown source `{id}`")))?
    } else {
        doc.project
            .sources()
            .first()
            .ok_or_else(|| ToolError::not_found("Project has no sources"))?
    };
    Ok((
        source.id,
        source.id.as_uuid().to_string(),
        source.duration.0,
    ))
}

fn set_layout_transition(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let (_, source_id, _) = resolve_source(doc, args["sourceId"].as_str())?;
    let transition = match args["transition"].as_str().unwrap_or("smooth_ease") {
        "cut" => LayoutTransition::Cut,
        "smooth_ease" => {
            let ms = args["durationMs"].as_u64().unwrap_or(350) as u32;
            if ms > MAX_LAYOUT_TRANSITION_MS {
                return Err(ToolError::invalid(format!(
                    "`durationMs` must be <= {MAX_LAYOUT_TRANSITION_MS}"
                )));
            }
            LayoutTransition::SmoothEase { duration_ms: ms }
        }
        other => {
            return Err(ToolError::invalid(format!(
                "Unsupported transition `{other}` (expected `cut` or `smooth_ease`)"
            )));
        }
    };
    let section_index = args["sectionIndex"].as_u64().map(|v| v as usize);

    let mut working = doc.clone();
    let Some(edits) = working
        .project
        .recording_layouts
        .iter_mut()
        .find(|e| e.source_id == source_id)
    else {
        return Err(ToolError::not_found(format!(
            "No layout sections exist for source `{source_id}`"
        )));
    };
    if edits.sections.is_empty() {
        return Err(ToolError::not_found("Source has no layout sections"));
    }
    let mut updated = 0usize;
    if let Some(idx) = section_index {
        let Some(sec) = edits.sections.get_mut(idx) else {
            return Err(ToolError::not_found(format!(
                "Layout section index {idx} out of bounds"
            )));
        };
        sec.set_transition(transition);
        updated = 1;
    } else {
        for sec in &mut edits.sections {
            sec.set_transition(transition);
            updated += 1;
        }
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "sourceId": source_id,
            "updatedSections": updated,
            "transitionMs": transition.duration_ms()
        }),
        mutated: true,
        undo_label: "Update layout transition".into(),
    })
}

/// Choose a PIP corner that does not cover the normalized click point `(cx, cy)`.
pub fn non_occluding_pip_corner(cx: f64, cy: f64) -> PipCorner {
    match (cx < 0.5, cy < 0.5) {
        (true, true) => PipCorner::BottomRight,
        (false, true) => PipCorner::BottomLeft,
        (true, false) => PipCorner::TopRight,
        (false, false) => PipCorner::TopLeft,
    }
}

fn ms_to_flicks(ms: i64) -> i64 {
    ms.saturating_mul(FLICKS_PER_SECOND) / 1000
}

fn load_telemetry_for_source(
    doc: &Document,
    source_id: &str,
    ctx: &ToolContext<'_>,
) -> Option<MouseTelemetryTrack> {
    if let Some(source) = doc
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == source_id)
        && let Some(track) = crate::recording::telemetry::load_source_telemetry(
            doc.project.id,
            source,
            ctx.cache_root,
        )
    {
        return Some(track);
    }
    let root = ctx.project_path?;
    let path = root.join("telemetry").join(format!("{source_id}.json"));
    let data = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<MouseTelemetryTrack>(&data).ok()
}

fn generate_auto_layouts(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let (source_typed_id, source_id, duration_flicks) =
        resolve_source(doc, args["sourceId"].as_str())?;
    let transition_ms =
        (args["transitionMs"].as_u64().unwrap_or(350) as u32).min(MAX_LAYOUT_TRANSITION_MS);
    let intro_camera_ms = args["introCameraMs"]
        .as_i64()
        .unwrap_or(2000)
        .clamp(500, 15_000);
    let preserve_manual = args["preserveManual"].as_bool().unwrap_or(true);

    let mut working = doc.clone();
    let existing = working.project.picture_edits(source_typed_id);
    if preserve_manual && !existing.sections.is_empty() {
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "sourceId": source_id,
                "preservedManual": true,
                "sectionCount": existing.sections.len()
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    let track = load_telemetry_for_source(doc, &source_id, ctx);
    let clusters = track
        .as_ref()
        .map(|t| t.click_clusters(ms_to_flicks(2500), 0.25))
        .unwrap_or_default();

    let mut sections: Vec<PictureSection> = Vec::new();
    let intro_threshold_flicks = ms_to_flicks(intro_camera_ms);

    if clusters.is_empty() {
        sections.push(PictureSection {
            range: PictureRange {
                start: 0,
                end: duration_flicks,
            },
            layout: PictureLayout::preset_pip_corner(PipCorner::BottomRight),
            transition_ms,
        });
    } else {
        let mut cursor_flicks: i64 = 0;
        let first_click_flicks = clusters[0].start_flicks.max(0).min(duration_flicks);
        // Talking-head intro before first UI click if long enough.
        if first_click_flicks >= intro_threshold_flicks {
            sections.push(PictureSection {
                range: PictureRange {
                    start: 0,
                    end: first_click_flicks,
                },
                layout: PictureLayout::preset_full_camera(),
                transition_ms,
            });
            cursor_flicks = first_click_flicks;
        }

        for (i, cluster) in clusters.iter().enumerate() {
            let corner =
                non_occluding_pip_corner(f64::from(cluster.center_x), f64::from(cluster.center_y));
            let layout = PictureLayout::preset_pip_corner(corner);
            let cluster_end = if i + 1 < clusters.len() {
                clusters[i + 1]
                    .start_flicks
                    .max(cluster.end_flicks + ms_to_flicks(800))
                    .min(duration_flicks)
            } else {
                let tail_start = (cluster.end_flicks + ms_to_flicks(1200)).min(duration_flicks);
                if duration_flicks - tail_start >= intro_threshold_flicks {
                    tail_start
                } else {
                    duration_flicks
                }
            };
            let end = cluster_end.max(cursor_flicks);
            if end > cursor_flicks {
                if let Some(last) = sections.last_mut()
                    && last.layout == layout
                    && last.range.end == cursor_flicks
                {
                    last.range.end = end;
                } else {
                    sections.push(PictureSection {
                        range: PictureRange {
                            start: cursor_flicks,
                            end,
                        },
                        layout,
                        transition_ms,
                    });
                }
                cursor_flicks = end;
            }
        }

        // Talking-head outro after last UI click if long enough.
        if cursor_flicks < duration_flicks {
            sections.push(PictureSection {
                range: PictureRange {
                    start: cursor_flicks,
                    end: duration_flicks,
                },
                layout: PictureLayout::preset_full_camera(),
                transition_ms,
            });
        }
    }

    let mut edits = existing;
    edits.default_layout = Some(PictureLayout::preset_pip_corner(PipCorner::BottomRight));
    edits.sections = sections;
    edits
        .validate(duration_flicks)
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    working.project.replace_picture_edits(edits.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "sourceId": source_id,
            "sectionCount": edits.sections.len(),
            "transitionMs": transition_ms,
            "clustersAnalyzed": clusters.len()
        }),
        mutated: true,
        undo_label: "Generate automatic layouts".into(),
    })
}
