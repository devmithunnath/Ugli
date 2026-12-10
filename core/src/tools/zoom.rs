//! Zoom & cursor editing tools + deterministic click-cluster Auto Zoom (`ZOOM-03`).
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    cutlist::mapping::TimelineMap,
    model::{
        SourceId,
        zoom::{CursorStyle, MAX_ZOOM_SECTIONS, ZoomEasing, ZoomOrigin, ZoomSection},
    },
    project::Document,
    recording::telemetry::load_source_telemetry,
    time::{FLICKS_PER_SECOND, Time},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

fn flicks_to_ms(flicks: i64) -> f64 {
    (flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64 * 100.0).round() / 100.0
}

fn ms_to_flicks(ms: f64) -> ToolResult<i64> {
    if !ms.is_finite() || ms < 0.0 {
        return Err(ToolError::invalid(
            "Milliseconds must be non-negative and finite.",
        ));
    }
    Ok((ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64)
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_zooms".into(),
            description: "List all screen-layer zoom sections (on both source and edited clocks) plus current smooth cursor style.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": { "sourceId": {"type": "string"} },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "add_zoom".into(),
            description: "Add a non-destructive screen-layer zoom section on a source clip (omit scale/startScale/endScale to inherit Editing DNA zoom defaults).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["startMs", "endMs", "focusX", "focusY"],
                "properties": {
                    "sourceId": {"type": "string"},
                    "clock": {"type": "string", "enum": ["edited", "source"], "description": "Timeline clock for `startMs`/`endMs` (`edited` maps rendered timeline ms onto the underlying kept source span; `source` addresses raw source clip ms)."},
                    "startMs": {"type": "number", "minimum": 0},
                    "endMs": {"type": "number", "minimum": 0},
                    "focusX": {"type": "number", "minimum": 0, "maximum": 1},
                    "focusY": {"type": "number", "minimum": 0, "maximum": 1},
                    "scale": {"type": "number", "minimum": 1.0, "maximum": 4.0},
                    "startScale": {"type": "number", "minimum": 1.0, "maximum": 4.0, "description": "Optional continuous Ken Burns drift start scale (1.0..=4.0)."},
                    "endScale": {"type": "number", "minimum": 1.0, "maximum": 4.0, "description": "Optional continuous Ken Burns drift end scale (1.0..=4.0)."},
                    "startFocusX": {"type": "number", "minimum": 0, "maximum": 1},
                    "startFocusY": {"type": "number", "minimum": 0, "maximum": 1},
                    "endFocusX": {"type": "number", "minimum": 0, "maximum": 1},
                    "endFocusY": {"type": "number", "minimum": 0, "maximum": 1},
                    "easeInMs": {"type": "integer", "minimum": 0, "maximum": 3000},
                    "easeOutMs": {"type": "integer", "minimum": 0, "maximum": 3000},
                    "easing": {"type": "string", "enum": ["ease_in_out_cubic", "smooth_spring", "linear"]},
                    "followCursor": {"type": "boolean"},
                    "label": {"type": "string", "maxLength": 120},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "update_zoom".into(),
            description: "Update timing, focus point, scale, or easing of an existing zoom section by ID.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": {"type": "string"},
                    "clock": {"type": "string", "enum": ["edited", "source"], "description": "Timeline clock for `startMs`/`endMs` (`edited` or `source`)."},
                    "startMs": {"type": "number", "minimum": 0},
                    "endMs": {"type": "number", "minimum": 0},
                    "focusX": {"type": "number", "minimum": 0, "maximum": 1},
                    "focusY": {"type": "number", "minimum": 0, "maximum": 1},
                    "scale": {"type": "number", "minimum": 1.0, "maximum": 4.0},
                    "startScale": {"type": "number", "minimum": 1.0, "maximum": 4.0, "description": "Optional continuous Ken Burns drift start scale (1.0..=4.0)."},
                    "endScale": {"type": "number", "minimum": 1.0, "maximum": 4.0, "description": "Optional continuous Ken Burns drift end scale (1.0..=4.0)."},
                    "startFocusX": {"type": "number", "minimum": 0, "maximum": 1},
                    "startFocusY": {"type": "number", "minimum": 0, "maximum": 1},
                    "endFocusX": {"type": "number", "minimum": 0, "maximum": 1},
                    "endFocusY": {"type": "number", "minimum": 0, "maximum": 1},
                    "easeInMs": {"type": "integer", "minimum": 0, "maximum": 3000},
                    "easeOutMs": {"type": "integer", "minimum": 0, "maximum": 3000},
                    "easing": {"type": "string", "enum": ["ease_in_out_cubic", "smooth_spring", "linear"]},
                    "followCursor": {"type": "boolean"},
                    "label": {"type": "string", "maxLength": 120},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_zoom".into(),
            description: "Delete a zoom section by ID.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_cursor_style".into(),
            description: "Configure smooth cursor rendering (enabled, scale, smoothingMs, clickRipple, hideWhenIdleMs).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "enabled": {"type": "boolean"},
                    "scale": {"type": "number", "minimum": 0.5, "maximum": 3.0},
                    "smoothMotion": {"type": "boolean"},
                    "smoothingMs": {"type": "integer", "minimum": 0, "maximum": 1000},
                    "clickRipple": {"type": "boolean"},
                    "hideWhenIdleMs": {"type": "integer", "minimum": 0, "maximum": 60000},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "generate_auto_zooms".into(),
            description: "Deterministically generate smooth zoom sections from recorded click clusters on surviving footage while preserving manual zooms.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": {"type": "string"},
                    "scale": {"type": "number", "minimum": 1.1, "maximum": 3.0, "description": "Zoom magnification (default: 1.65)."},
                    "leadInMs": {"type": "number", "minimum": 100, "maximum": 2000, "description": "Lead-in before first click (default: 400)."},
                    "holdAfterMs": {"type": "number", "minimum": 200, "maximum": 4000, "description": "Hold time after last click (default: 1200)."},
                    "clusterGapMs": {"type": "number", "minimum": 500, "maximum": 8000, "description": "Max gap between clicks in one zoom (default: 2600)."},
                    "replaceExistingAuto": {"type": "boolean", "description": "Replace previous auto-generated zooms while keeping manual zooms (default: true)."},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
    ]
}

fn check_rev(args: &Value, current_revision: u64) -> ToolResult<()> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project revision changed (expected {expected}, current {current_revision})."
        )));
    }
    Ok(())
}

fn parse_easing(raw: Option<&str>) -> ToolResult<ZoomEasing> {
    match raw.unwrap_or("ease_in_out_cubic") {
        "ease_in_out_cubic" => Ok(ZoomEasing::EaseInOutCubic),
        "smooth_spring" => Ok(ZoomEasing::SmoothSpring),
        "linear" => Ok(ZoomEasing::Linear),
        other => Err(ToolError::invalid(format!(
            "Unknown zoom easing `{other}` (expected one of `ease_in_out_cubic`, `smooth_spring`, `linear`)."
        ))),
    }
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    match name {
        "list_zooms" => execute_list(doc, current_revision, args),
        "add_zoom" => execute_add(doc, current_revision, args),
        "update_zoom" => execute_update(doc, current_revision, args),
        "delete_zoom" => execute_delete(doc, current_revision, args),
        "set_cursor_style" => execute_cursor_style(doc, current_revision, args),
        "generate_auto_zooms" => execute_auto_zooms(doc, current_revision, args, ctx),
        _ => Err(ToolError::not_found(format!("Unknown zoom tool `{name}`."))),
    }
}

fn execute_list(doc: &Document, current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let filter = args.get("sourceId").and_then(Value::as_str);
    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline: {e}")))?;
    let items: Vec<Value> = doc
        .project
        .zoom_sections
        .iter()
        .filter(|z| filter.is_none_or(|f| z.source_id == f))
        .map(|z| {
            let sid = Uuid::parse_str(&z.source_id)
                .ok()
                .and_then(|u| SourceId::try_from(u).ok());
            let edited_start = sid
                .and_then(|s| timeline.to_edited(s, Time(z.start_flicks)).ok())
                .map(|t| flicks_to_ms(t.0));
            let edited_end = sid
                .and_then(|s| timeline.to_edited(s, Time(z.end_flicks)).ok())
                .map(|t| flicks_to_ms(t.0));
            json!({
                "id": z.id,
                "sourceId": z.source_id,
                "sourceStartMs": flicks_to_ms(z.start_flicks),
                "sourceEndMs": flicks_to_ms(z.end_flicks),
                "editedStartMs": edited_start,
                "editedEndMs": edited_end,
                "focusX": z.focus_x,
                "focusY": z.focus_y,
                "scale": z.scale,
                "easeInMs": z.ease_in_ms,
                "easeOutMs": z.ease_out_ms,
                "easing": z.easing,
                "followCursor": z.follow_cursor,
                "origin": z.origin,
            })
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "count": items.len(),
            "zooms": items,
            "cursorStyle": doc.project.cursor_style,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddZoomArgs {
    source_id: Option<String>,
    clock: Option<String>,
    start_ms: f64,
    end_ms: f64,
    focus_x: f64,
    focus_y: f64,
    scale: Option<f64>,
    ease_in_ms: Option<u32>,
    ease_out_ms: Option<u32>,
    easing: Option<String>,
    follow_cursor: Option<bool>,
    label: Option<String>,
    start_scale: Option<f64>,
    end_scale: Option<f64>,
    start_focus_x: Option<f64>,
    start_focus_y: Option<f64>,
    end_focus_x: Option<f64>,
    end_focus_y: Option<f64>,
}

fn resolve_zoom_range_flicks(
    doc: &Document,
    clock_mode: Option<&str>,
    raw_source_id: Option<&str>,
    start_ms: f64,
    end_ms: f64,
) -> ToolResult<(String, i64, i64)> {
    let clock_norm = match clock_mode.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("source") => "source",
        Some("edited") => "edited",
        Some(other) => {
            return Err(ToolError::invalid(format!(
                "Invalid `clock` `{other}` (expected `edited` or `source`)."
            )));
        }
    };
    let explicit_src = match raw_source_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sid) => Some(
            doc.project
                .sources()
                .iter()
                .find(|s| s.id.as_uuid().to_string() == sid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{sid}`.")))?,
        ),
        None => None,
    };

    if clock_norm == "edited" {
        let clock = crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
            .map_err(|e| {
                ToolError::invalid(format!("Could not build edited timeline clock: {e}"))
            })?;
        let (sid, s0, s1) = clock
            .rendered_range_to_source_flicks(start_ms, end_ms, explicit_src.map(|s| s.id))
            .map_err(ToolError::invalid)?;
        return Ok((sid.as_uuid().to_string(), s0, s1));
    }

    let source = match explicit_src {
        Some(s) => s,
        None => doc
            .project
            .sources()
            .iter()
            .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
            .or_else(|| doc.project.sources().first())
            .ok_or_else(|| ToolError::not_found("Project has no sources."))?,
    };
    Ok((
        source.id.as_uuid().to_string(),
        ms_to_flicks(start_ms)?,
        ms_to_flicks(end_ms)?,
    ))
}

fn execute_add(doc: &mut Document, current_revision: u64, raw: &Value) -> ToolResult<ToolOutcome> {
    check_rev(raw, current_revision)?;
    let args: AddZoomArgs = serde_json::from_value(raw.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid add_zoom arguments: {e}")))?;
    let (resolved_source_id, start_flicks, end_flicks) = resolve_zoom_range_flicks(
        doc,
        args.clock.as_deref(),
        args.source_id.as_deref(),
        args.start_ms,
        args.end_ms,
    )?;
    let source = doc
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == resolved_source_id)
        .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{resolved_source_id}`.")))?;
    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let dna_zoom = crate::memory::resolved_zoom_defaults(&effective);
    let resolved_scale = args.scale.or(dna_zoom.scale).ok_or_else(|| {
        ToolError::invalid("Missing required `scale` (and no Editing DNA zoomScaleRange set).")
    })?;
    let (resolved_start_scale, resolved_end_scale) =
        if args.start_scale.is_some() || args.end_scale.is_some() {
            (args.start_scale, args.end_scale)
        } else if args.scale.is_none() {
            (dna_zoom.start_scale, dna_zoom.end_scale)
        } else {
            (None, None)
        };
    let sec = ZoomSection {
        id: Uuid::now_v7().to_string(),
        source_id: resolved_source_id,
        start_flicks,
        end_flicks,
        focus_x: args.focus_x,
        focus_y: args.focus_y,
        scale: resolved_scale,
        ease_in_ms: args.ease_in_ms.unwrap_or(360),
        ease_out_ms: args.ease_out_ms.unwrap_or(360),
        easing: parse_easing(args.easing.as_deref())?,
        follow_cursor: args.follow_cursor.unwrap_or(false),
        origin: ZoomOrigin::Agent,
        label: args.label,
        start_scale: resolved_start_scale,
        end_scale: resolved_end_scale,
        start_focus_x: args.start_focus_x,
        start_focus_y: args.start_focus_y,
        end_focus_x: args.end_focus_x,
        end_focus_y: args.end_focus_y,
    };
    sec.validate(source.duration.0)
        .map_err(|e| ToolError::invalid(e.to_string()))?;

    let mut working = doc.clone();
    if working.project.zoom_sections.len() >= MAX_ZOOM_SECTIONS {
        return Err(ToolError::conflict("Maximum zoom section limit reached."));
    }
    let src_start_ms = flicks_to_ms(sec.start_flicks);
    let src_end_ms = flicks_to_ms(sec.end_flicks);
    let id = sec.id.clone();
    let sec_sid = sec.source_id.clone();
    working.project.zoom_sections.push(sec);
    working
        .project
        .zoom_sections
        .sort_by_key(|z| (z.source_id.clone(), z.start_flicks));
    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Invalid zoom state: {e}")))?;
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "id": id,
            "sourceId": sec_sid,
            "sourceRangeMs": [src_start_ms, src_end_ms],
        }),
        mutated: true,
        undo_label: "Add zoom".into(),
    })
}

fn execute_update(
    doc: &mut Document,
    current_revision: u64,
    raw: &Value,
) -> ToolResult<ToolOutcome> {
    check_rev(raw, current_revision)?;
    let id = raw
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid("id is required."))?;
    let mut working = doc.clone();
    let idx = working
        .project
        .zoom_sections
        .iter()
        .position(|z| z.id == id)
        .ok_or_else(|| ToolError::not_found(format!("Unknown zoom id `{id}`.")))?;
    let clock_norm = match raw.get("clock").and_then(Value::as_str).map(str::trim) {
        None | Some("") | Some("source") => "source",
        Some("edited") => "edited",
        Some(other) => {
            return Err(ToolError::invalid(format!(
                "Invalid `clock` `{other}` (expected `edited` or `source`)."
            )));
        }
    };
    let mapped_timing =
        if clock_norm == "edited" && (raw.get("startMs").is_some() || raw.get("endMs").is_some()) {
            let existing_z = &working.project.zoom_sections[idx];
            let clock =
                crate::cutlist::kept::RenderedTimelineClock::build(&working.project, &working.cuts)
                    .map_err(|e| {
                        ToolError::invalid(format!("Could not build edited timeline clock: {e}"))
                    })?;
            let existing_sid = Uuid::parse_str(&existing_z.source_id)
                .ok()
                .and_then(|u| SourceId::try_from(u).ok());
            let (cur_edit_s, cur_edit_e) = existing_sid
                .map(|sid| {
                    let s0_sec = existing_z.start_flicks as f64 / FLICKS_PER_SECOND as f64;
                    let s1_sec = existing_z.end_flicks as f64 / FLICKS_PER_SECOND as f64;
                    let mid_sec = 0.5 * (s0_sec + s1_sec);
                    (
                        clock.source_to_rendered_for_span(sid, s0_sec, mid_sec),
                        clock.source_to_rendered_for_span(sid, s1_sec, mid_sec),
                    )
                })
                .unwrap_or_else(|| {
                    (
                        flicks_to_ms(existing_z.start_flicks),
                        flicks_to_ms(existing_z.end_flicks),
                    )
                });
            let req_s = raw
                .get("startMs")
                .and_then(Value::as_f64)
                .unwrap_or(cur_edit_s);
            let req_e = raw
                .get("endMs")
                .and_then(Value::as_f64)
                .unwrap_or(cur_edit_e);
            let (new_sid, s0, s1) = clock
                .rendered_range_to_source_flicks(req_s, req_e, None)
                .map_err(ToolError::invalid)?;
            Some((new_sid.as_uuid().to_string(), s0, s1))
        } else {
            None
        };
    {
        let z = &mut working.project.zoom_sections[idx];
        if let Some((new_sid, s0, s1)) = mapped_timing {
            z.source_id = new_sid;
            z.start_flicks = s0;
            z.end_flicks = s1;
        } else {
            if let Some(v) = raw.get("startMs").and_then(Value::as_f64) {
                z.start_flicks = ms_to_flicks(v)?;
            }
            if let Some(v) = raw.get("endMs").and_then(Value::as_f64) {
                z.end_flicks = ms_to_flicks(v)?;
            }
        }
        if let Some(v) = raw.get("focusX").and_then(Value::as_f64) {
            z.focus_x = v;
        }
        if let Some(v) = raw.get("focusY").and_then(Value::as_f64) {
            z.focus_y = v;
        }
        if let Some(v) = raw.get("scale").and_then(Value::as_f64) {
            z.scale = v;
        }
        if let Some(v) = raw.get("easeInMs").and_then(Value::as_u64) {
            z.ease_in_ms = v as u32;
        }
        if let Some(v) = raw.get("easeOutMs").and_then(Value::as_u64) {
            z.ease_out_ms = v as u32;
        }
        if let Some(v) = raw.get("easing").and_then(Value::as_str) {
            z.easing = parse_easing(Some(v))?;
        }
        if let Some(v) = raw.get("followCursor").and_then(Value::as_bool) {
            z.follow_cursor = v;
        }
        if let Some(v) = raw.get("label").and_then(Value::as_str) {
            let trimmed = v.trim();
            z.label = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(v) = raw.get("startScale").and_then(Value::as_f64) {
            z.start_scale = Some(v);
        }
        if let Some(v) = raw.get("endScale").and_then(Value::as_f64) {
            z.end_scale = Some(v);
        }
        if let Some(v) = raw.get("startFocusX").and_then(Value::as_f64) {
            z.start_focus_x = Some(v);
        }
        if let Some(v) = raw.get("startFocusY").and_then(Value::as_f64) {
            z.start_focus_y = Some(v);
        }
        if let Some(v) = raw.get("endFocusX").and_then(Value::as_f64) {
            z.end_focus_x = Some(v);
        }
        if let Some(v) = raw.get("endFocusY").and_then(Value::as_f64) {
            z.end_focus_y = Some(v);
        }
        z.origin = ZoomOrigin::Manual;
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Invalid zoom update: {e}")))?;
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({"revision": current_revision + 1, "id": id}),
        mutated: true,
        undo_label: "Update zoom".into(),
    })
}

fn execute_delete(
    doc: &mut Document,
    current_revision: u64,
    raw: &Value,
) -> ToolResult<ToolOutcome> {
    check_rev(raw, current_revision)?;
    let id = raw
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid("id is required."))?;
    let mut working = doc.clone();
    let before = working.project.zoom_sections.len();
    working.project.zoom_sections.retain(|z| z.id != id);
    if working.project.zoom_sections.len() == before {
        return Err(ToolError::not_found(format!("Unknown zoom id `{id}`.")));
    }
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({"revision": current_revision + 1, "deletedId": id}),
        mutated: true,
        undo_label: "Delete zoom".into(),
    })
}

fn execute_cursor_style(
    doc: &mut Document,
    current_revision: u64,
    raw: &Value,
) -> ToolResult<ToolOutcome> {
    check_rev(raw, current_revision)?;
    let mut working = doc.clone();
    let cs: &mut CursorStyle = &mut working.project.cursor_style;
    if let Some(v) = raw.get("enabled").and_then(Value::as_bool) {
        cs.enabled = v;
    }
    if let Some(v) = raw.get("scale").and_then(Value::as_f64) {
        cs.scale = v;
    }
    if let Some(v) = raw.get("smoothMotion").and_then(Value::as_bool) {
        cs.smooth_motion = v;
    }
    if let Some(v) = raw.get("smoothingMs").and_then(Value::as_u64) {
        cs.smoothing_ms = v as u32;
    }
    if let Some(v) = raw.get("clickRipple").and_then(Value::as_bool) {
        cs.click_ripple = v;
    }
    if let Some(v) = raw.get("hideWhenIdleMs") {
        cs.hide_when_idle_ms = v.as_u64().map(|n| n as u32);
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Invalid cursor style: {e}")))?;
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "cursorStyle": doc.project.cursor_style,
        }),
        mutated: true,
        undo_label: "Update cursor style".into(),
    })
}

fn execute_auto_zooms(
    doc: &mut Document,
    current_revision: u64,
    raw: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    check_rev(raw, current_revision)?;
    let filter_source = raw.get("sourceId").and_then(Value::as_str);
    let scale = raw
        .get("scale")
        .and_then(Value::as_f64)
        .unwrap_or(1.65)
        .clamp(1.1, 3.0);
    let lead_in = ms_to_flicks(raw.get("leadInMs").and_then(Value::as_f64).unwrap_or(400.0))?;
    let hold_after = ms_to_flicks(
        raw.get("holdAfterMs")
            .and_then(Value::as_f64)
            .unwrap_or(1200.0),
    )?;
    let cluster_gap = ms_to_flicks(
        raw.get("clusterGapMs")
            .and_then(Value::as_f64)
            .unwrap_or(2600.0),
    )?;
    let replace_auto = raw
        .get("replaceExistingAuto")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let mut working = doc.clone();
    if replace_auto {
        working.project.zoom_sections.retain(|z| {
            z.origin == ZoomOrigin::Manual || filter_source.is_some_and(|f| z.source_id != f)
        });
    }

    let mut created_ids = Vec::new();
    for source in doc.project.sources() {
        let sid_str = source.id.as_uuid().to_string();
        if filter_source.is_some_and(|f| f != sid_str) {
            continue;
        }
        if doc.cuts.excluded_sources().contains(&source.id) {
            continue;
        }
        let Some(track) = load_source_telemetry(doc.project.id, source, ctx.cache_root) else {
            continue;
        };

        for cluster in track.click_clusters(cluster_gap, 0.18) {
            // Skip clusters whose clicks are fully removed by approved cuts!
            let fully_cut = doc.cuts.for_source(source.id).iter().any(|c| {
                c.removes_footage()
                    && c.range.start().0 <= cluster.start_flicks
                    && c.range.end().0 >= cluster.end_flicks
            });
            if fully_cut {
                continue;
            }
            let z_start = (cluster.start_flicks - lead_in).max(0);
            let z_end = (cluster.end_flicks + hold_after).min(source.duration.0);
            if z_end <= z_start + FLICKS_PER_SECOND / 2 {
                continue;
            }
            // Never collide with a protected manual zoom!
            let hits_existing = working.project.zoom_sections.iter().any(|existing| {
                existing.source_id == sid_str
                    && existing.start_flicks < z_end
                    && z_start < existing.end_flicks
            });
            if hits_existing {
                continue;
            }
            let id = Uuid::now_v7().to_string();
            let section = ZoomSection {
                id: id.clone(),
                source_id: sid_str.clone(),
                start_flicks: z_start,
                end_flicks: z_end,
                focus_x: f64::from(cluster.center_x).clamp(0.0, 1.0),
                focus_y: f64::from(cluster.center_y).clamp(0.0, 1.0),
                scale,
                ease_in_ms: 360,
                ease_out_ms: 420,
                easing: ZoomEasing::EaseInOutCubic,
                follow_cursor: cluster.click_count >= 2,
                origin: ZoomOrigin::Auto,
                label: None,
                start_scale: None,
                end_scale: None,
                start_focus_x: None,
                start_focus_y: None,
                end_focus_x: None,
                end_focus_y: None,
            };
            if section.validate(source.duration.0).is_ok()
                && working.project.zoom_sections.len() < MAX_ZOOM_SECTIONS
            {
                working.project.zoom_sections.push(section);
                created_ids.push(id);
            }
        }
    }

    working
        .project
        .zoom_sections
        .sort_by_key(|z| (z.source_id.clone(), z.start_flicks));
    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Auto zoom validation failed: {e}")))?;

    let mutated = working.project.zoom_sections != doc.project.zoom_sections;
    if mutated {
        working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
        *doc = working;
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "createdCount": created_ids.len(),
            "createdIds": created_ids,
            "totalZooms": doc.project.zoom_sections.len(),
        }),
        mutated,
        undo_label: "Auto zoom clicks".into(),
    })
}
