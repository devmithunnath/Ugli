//! Canonical MCP & Agent Tools for Native `ClipVfxStack` Pixel Effects, 10-Frame LGPL `signalstats`
//! Auto-Grade (`GFX-09`), and Cached Transparent `.webm`/`.mov` Lottie Sticker Overlays (`CRE-13`).

use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    captions::depth_hero::{
        LottieAlphaContainer, builtin_cc0_lottie_stickers, ensure_cached_lottie_alpha_clip,
        load_validated_lottie_json_from_path_or_id,
    },
    model::{
        color::{ColorGradeScope, analyze_source_signalstats_auto_grade},
        overlay::{CutawayMode, MAX_MEDIA_OVERLAYS, MediaOverlay, OverlayFrameStyle, OverlayKind},
        vfx::{
            ClipVfxEffect, ClipVfxStack, MAX_CLIP_VFX_STACKS, VfxEffectKind, VfxIntensityKeyframe,
            builtin_vfx_presets,
        },
    },
    project::Document,
    time::FLICKS_PER_SECOND,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "manage_clip_vfx".into(),
            description: "List built-in LGPL pixel VFX presets (`camera_shake`, `punch_zoom_blur`, `chromatic_aberration`, `film_grain`, `vignette`, `chroma_key`, `glitch_slice`), inspect active clip VFX stacks, or apply/remove keyframeable pixel VFX on a video clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: manage_clip_vfx_schema(),
        },
        ToolSpec {
            name: "auto_grade_clips".into(),
            description: "Sample 10 evenly spaced frames per video clip using bundled LGPL FFmpeg `signalstats` (zero GPL `eq`) and apply bit-depth-normalized automatic exposure, contrast, saturation, and white-balance grading.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["single", "all"], "description": "Grade one clip (`single`, default) or every timeline clip (`all`)." },
                    "sourceId": { "type": "string", "description": "Target source UUID when scope is `single` (defaults to first clip)." },
                    "strength": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "Auto-grade blend strength (`0.0..=1.0`, default `0.85`)." },
                    "colorScope": { "type": "string", "enum": ["camera_only", "all_tracks"], "description": "Grading scope (`camera_only` default or `all_tracks`)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "render_lottie_overlay".into(),
            description: "List curated CC0-1.0 animated Lottie stickers (`sticker.arrow_pulse`, `sticker.sparkle_burst`, `sticker.check_badge`) or render a sticker / validated `.json` / `.lottie` file into a `blake3`-cached straight-alpha `.webm` (VP9) or `.mov` (ProRes 4444) clip and optionally place it on V2/V3.".into(),
            read_only: false,
            destructive: false,
            input_schema: render_lottie_overlay_schema(),
        },
    ]
}

fn manage_clip_vfx_schema() -> Value {
    let kf_schema = json!({
        "type": "object",
        "required": ["offsetMs", "intensity"],
        "properties": {
            "offsetMs": { "type": "integer", "minimum": 0 },
            "intensity": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
        },
        "additionalProperties": false
    });
    let effect_schema = json!({
        "type": "object",
        "required": ["kind"],
        "properties": {
            "kind": { "type": "string", "description": "camera_shake | punch_zoom_blur | chromatic_aberration | film_grain | vignette | chroma_key | glitch_slice" },
            "enabled": { "type": "boolean" },
            "intensity": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
            "keyframes": { "type": "array", "items": kf_schema },
            "keyColorHex": { "type": "string", "description": "#RRGGBB chroma key color (default #00FF00)" },
            "similarity": { "type": "number", "minimum": 0.01, "maximum": 1.0 },
            "blend": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
        },
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": { "type": "string", "enum": ["list_presets", "list_stacks", "set", "remove", "clear"] },
            "id": { "type": "string" },
            "sourceId": { "type": "string" },
            "instanceId": { "type": "string" },
            "clock": { "type": "string", "enum": ["edited", "source"], "description": "Timeline clock for `startMs`/`endMs` (`edited` maps rendered timeline ms onto the underlying kept source span; `source` addresses raw source clip ms)." },
            "startMs": { "type": "number", "minimum": 0 },
            "endMs": { "type": "number", "minimum": 0.1 },
            "enabled": { "type": "boolean" },
            "effects": { "type": "array", "items": effect_schema }
        },
        "additionalProperties": false
    })
}

fn render_lottie_overlay_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": { "type": "string", "enum": ["list_stickers", "render_overlay"], "description": "Defaults to `render_overlay`." },
            "stickerId": { "type": "string", "description": "Built-in CC0 sticker ID (`sticker.arrow_pulse`, `sticker.sparkle_burst`, `sticker.check_badge`)." },
            "lottiePath": { "type": "string", "description": "Local path to a validated `.json` Lottie or `.lottie` archive inside approvedRoots." },
            "container": { "type": "string", "enum": ["webm", "mov"], "description": "Transparent alpha container (`webm` VP9 alpha default, or `mov` ProRes 4444)." },
            "width": { "type": "integer", "minimum": 16, "maximum": 2048 },
            "height": { "type": "integer", "minimum": 16, "maximum": 2048 },
            "fps": { "type": "integer", "minimum": 10, "maximum": 60 },
            "placeOnTimeline": { "type": "boolean", "description": "When true, inserts a V2/V3 MediaOverlay pointing to the cached alpha clip." },
            "sourceId": { "type": "string" },
            "startMs": { "type": "integer", "minimum": 0 },
            "endMs": { "type": "integer", "minimum": 1 },
            "x": { "type": "number" },
            "y": { "type": "number" },
            "overlayWidth": { "type": "number" },
            "overlayHeight": { "type": "number" },
            "trackIndex": { "type": "integer", "minimum": 0, "maximum": 1 },
            "behindSubject": { "type": "boolean" },
            "scale": { "type": "number", "minimum": 0.05, "maximum": 4.0 },
            "rotationDeg": { "type": "number", "minimum": -360.0, "maximum": 360.0 },
            "zIndex": { "type": "integer", "minimum": -100, "maximum": 100 }
        },
        "additionalProperties": false
    })
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    match name {
        "manage_clip_vfx" => execute_manage_clip_vfx(doc, current_revision, args),
        "auto_grade_clips" => execute_auto_grade_clips(doc, current_revision, args, ctx),
        "render_lottie_overlay" => execute_render_lottie_overlay(doc, current_revision, args, ctx),
        _ => Err(ToolError::not_found(format!("Unknown VFX tool `{name}`"))),
    }
}

fn ms_to_flicks(ms: i64) -> i64 {
    ms.saturating_mul(FLICKS_PER_SECOND / 1000)
}

fn resolve_source_id(doc: &Document, requested: Option<&str>) -> ToolResult<String> {
    if let Some(id) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if doc
            .project
            .sources()
            .iter()
            .any(|s| s.id.as_uuid().to_string() == id)
        {
            return Ok(id.to_owned());
        }
        return Err(ToolError::not_found(format!("Unknown sourceId `{id}`.")));
    }
    doc.project
        .sources()
        .first()
        .map(|s| s.id.as_uuid().to_string())
        .ok_or_else(|| ToolError::not_found("Project has no sources."))
}

fn execute_manage_clip_vfx(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let action = args["action"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing required `action`."))?;
    match action {
        "list_presets" => {
            let presets = builtin_vfx_presets();
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "count": presets.len(),
                    "presets": presets,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "list_stacks" => {
            let filter_sid = args["sourceId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let stacks: Vec<&ClipVfxStack> = doc
                .project
                .clip_vfx_stacks
                .iter()
                .filter(|s| filter_sid.is_none_or(|sid| s.source_id == sid))
                .collect();
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "count": stacks.len(),
                    "stacks": stacks,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "set" => {
            let clock_mode = match args.get("clock").and_then(Value::as_str).map(str::trim) {
                None | Some("") | Some("source") => "source",
                Some("edited") => "edited",
                Some(other) => {
                    return Err(ToolError::invalid(format!(
                        "Invalid `clock` `{other}` (expected `edited` or `source`)."
                    )));
                }
            };
            let explicit_sid_str = args["sourceId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let (source_id, resolved_start_flicks, resolved_end_flicks) = if clock_mode == "edited"
                && (args.get("startMs").is_some() || args.get("endMs").is_some())
            {
                let clock =
                    crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
                        .map_err(|e| {
                            ToolError::invalid(format!(
                                "Could not build edited timeline clock: {e}"
                            ))
                        })?;
                let req_s = args["startMs"].as_f64().unwrap_or(0.0);
                let req_e = args["endMs"]
                    .as_f64()
                    .unwrap_or(clock.rendered_duration_ms.max(req_s + 100.0));
                let filter_sid = match explicit_sid_str {
                    Some(raw) => {
                        let resolved = resolve_source_id(doc, Some(raw))?;
                        Uuid::parse_str(&resolved)
                            .ok()
                            .and_then(|u| crate::model::SourceId::try_from(u).ok())
                    }
                    None => None,
                };
                let (sid, s0, s1) = clock
                    .rendered_range_to_source_flicks(req_s, req_e, filter_sid)
                    .map_err(ToolError::invalid)?;
                (sid.as_uuid().to_string(), Some(s0), Some(s1))
            } else {
                let sid = resolve_source_id(doc, explicit_sid_str)?;
                let s0 = args["startMs"]
                    .as_f64()
                    .map(|v| ms_to_flicks(v.round() as i64));
                let s1 = args["endMs"]
                    .as_f64()
                    .map(|v| ms_to_flicks(v.round() as i64));
                (sid, s0, s1)
            };
            let raw_effects = args["effects"]
                .as_array()
                .ok_or_else(|| ToolError::invalid("`set` requires non-empty `effects` array."))?;
            if raw_effects.is_empty() {
                return Err(ToolError::invalid("`effects` array must not be empty."));
            }
            let mut effects = Vec::with_capacity(raw_effects.len());
            for item in raw_effects {
                let raw_kind = item["kind"]
                    .as_str()
                    .ok_or_else(|| ToolError::invalid("Each VFX entry requires `kind`."))?;
                let kind = VfxEffectKind::parse(raw_kind).ok_or_else(|| {
                    ToolError::invalid(format!("Unknown VFX effect kind `{raw_kind}`."))
                })?;
                let mut keyframes = Vec::new();
                if let Some(kfs) = item["keyframes"].as_array() {
                    for kf in kfs {
                        let offset_ms = kf["offsetMs"]
                            .as_u64()
                            .ok_or_else(|| ToolError::invalid("Keyframe missing `offsetMs`."))?
                            as u32;
                        let intensity = kf["intensity"]
                            .as_f64()
                            .ok_or_else(|| ToolError::invalid("Keyframe missing `intensity`."))?;
                        keyframes.push(VfxIntensityKeyframe {
                            offset_ms,
                            intensity,
                        });
                    }
                }
                effects.push(ClipVfxEffect {
                    kind,
                    enabled: item["enabled"].as_bool().unwrap_or(true),
                    intensity: item["intensity"].as_f64().unwrap_or(0.5),
                    keyframes,
                    key_color_hex: item["keyColorHex"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    similarity: item["similarity"].as_f64(),
                    blend: item["blend"].as_f64(),
                });
            }

            let id = args["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("vfx-{}", Uuid::now_v7()));
            let stack = ClipVfxStack {
                id: id.clone(),
                source_id,
                instance_id: args["instanceId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                start_flicks: resolved_start_flicks,
                end_flicks: resolved_end_flicks,
                enabled: args["enabled"].as_bool().unwrap_or(true),
                effects,
            };

            let mut working = doc.clone();
            working.project.clip_vfx_stacks.retain(|s| s.id != id);
            if working.project.clip_vfx_stacks.len() >= MAX_CLIP_VFX_STACKS {
                return Err(ToolError::conflict("Maximum clip VFX stacks reached."));
            }
            working.project.clip_vfx_stacks.push(stack.clone());
            working
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            *doc = working;

            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision + 1,
                    "stack": stack,
                }),
                mutated: true,
                undo_label: "Apply video effect".into(),
            })
        }
        "remove" => {
            let id = args["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("`remove` requires stack `id`."))?;
            let mut working = doc.clone();
            let before = working.project.clip_vfx_stacks.len();
            working.project.clip_vfx_stacks.retain(|s| s.id != id);
            if working.project.clip_vfx_stacks.len() == before {
                return Err(ToolError::not_found(format!(
                    "Clip VFX stack `{id}` not found."
                )));
            }
            working
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            *doc = working;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision + 1,
                    "removedId": id,
                }),
                mutated: true,
                undo_label: "Remove video effect".into(),
            })
        }
        "clear" => {
            let sid_opt = args["sourceId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let inst_opt = args["instanceId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut working = doc.clone();
            let before = working.project.clip_vfx_stacks.len();
            if let Some(sid) = sid_opt {
                if let Some(inst) = inst_opt {
                    let req_span = crate::model::transform::parse_span_instance_id(inst);
                    working.project.clip_vfx_stacks.retain(|s| {
                        if s.source_id != sid {
                            return true;
                        }
                        if s.instance_id.as_deref() == Some(inst) || s.instance_id.is_none() {
                            return false;
                        }
                        if let (Some((req_s, req_e)), Some((ex_s, ex_e))) = (
                            req_span,
                            s.instance_id
                                .as_deref()
                                .and_then(crate::model::transform::parse_span_instance_id),
                        ) && ex_s < req_e
                            && ex_e > req_s
                        {
                            return false;
                        }
                        true
                    });
                } else {
                    working
                        .project
                        .clip_vfx_stacks
                        .retain(|s| s.source_id != sid);
                }
            } else {
                working.project.clip_vfx_stacks.clear();
            }
            let removed = before.saturating_sub(working.project.clip_vfx_stacks.len());
            if removed > 0 {
                working
                    .validate()
                    .map_err(|e| ToolError::invalid(e.to_string()))?;
                *doc = working;
            }
            Ok(ToolOutcome {
                payload: json!({
                    "revision": if removed > 0 { current_revision + 1 } else { current_revision },
                    "removedCount": removed,
                }),
                mutated: removed > 0,
                undo_label: "Clear video effects".into(),
            })
        }
        other => Err(ToolError::invalid(format!(
            "Unknown manage_clip_vfx action `{other}`."
        ))),
    }
}

fn execute_auto_grade_clips(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let scope_mode = args["scope"].as_str().unwrap_or("single");
    let strength = args["strength"].as_f64().unwrap_or(0.85);
    if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
        return Err(ToolError::invalid("`strength` must be in 0.0..=1.0."));
    }
    let color_scope = match args["colorScope"].as_str().unwrap_or("camera_only") {
        "camera_only" => ColorGradeScope::CameraOnly,
        "all_tracks" => ColorGradeScope::AllTracks,
        other => {
            return Err(ToolError::invalid(format!(
                "Invalid colorScope `{other}` (expected camera_only or all_tracks)."
            )));
        }
    };

    let target_sources: Vec<_> = if scope_mode == "all" {
        doc.project.sources().to_vec()
    } else {
        let sid = resolve_source_id(doc, args["sourceId"].as_str())?;
        doc.project
            .sources()
            .iter()
            .filter(|s| s.id.as_uuid().to_string() == sid)
            .cloned()
            .collect()
    };
    if target_sources.is_empty() {
        return Err(ToolError::not_found(
            "No matching video clips to auto-grade.",
        ));
    }

    let media_tools = super::delivery::locate_media_tools(ctx)?;
    let sandbox = super::security::SandboxPolicy::from_env_or_os(false);
    let mut working = doc.clone();
    let mut reports = Vec::with_capacity(target_sources.len());

    for src in &target_sources {
        let path = src
            .local_path()
            .ok_or_else(|| ToolError::not_found("Relink the source before grading."))?;
        let _ = sandbox
            .validate_read_path(&path.to_string_lossy())
            .map_err(ToolError::from)?;
        let sid_str = src.id.as_uuid().to_string();
        let dur_sec = (src.duration.0 as f64 / FLICKS_PER_SECOND as f64).max(0.2);
        let mut rep = analyze_source_signalstats_auto_grade(
            &src.path,
            &sid_str,
            dur_sec,
            None,
            strength,
            &media_tools.ffmpeg,
        )
        .map_err(ToolError::internal)?;
        rep.computed_grade.scope = color_scope;

        working
            .project
            .color_grades
            .retain(|g| g.source_id != sid_str);
        working
            .project
            .color_grades
            .push(rep.computed_grade.clone());
        reports.push(rep);
    }

    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "gradedCount": reports.len(),
            "reports": reports,
        }),
        mutated: true,
        undo_label: "Auto-balance clip colors".into(),
    })
}

fn execute_render_lottie_overlay(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let action = args["action"].as_str().unwrap_or("render_overlay");
    if action == "list_stickers" {
        let stickers = builtin_cc0_lottie_stickers();
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "count": stickers.len(),
                "stickers": stickers,
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }
    if action != "render_overlay" {
        return Err(ToolError::invalid(format!(
            "Unknown render_lottie_overlay action `{action}`."
        )));
    }

    let sticker_id = args["stickerId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let validated_path = if let Some(raw_p) = args["lottiePath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(
            super::security::SandboxPolicy::from_env_or_os(false)
                .validate_asset_reference_path(raw_p)
                .map_err(ToolError::from)?,
        )
    } else {
        None
    };

    let lottie_json =
        load_validated_lottie_json_from_path_or_id(sticker_id, validated_path.as_deref())
            .map_err(ToolError::invalid)?;
    let container = LottieAlphaContainer::parse(args["container"].as_str().unwrap_or("webm"))
        .ok_or_else(|| ToolError::invalid("`container` must be `webm` or `mov`."))?;
    let target_w = args["width"].as_u64().map(|v| v as u32);
    let target_h = args["height"].as_u64().map(|v| v as u32);
    let target_fps = args["fps"].as_u64().map(|v| v as u32);

    let media_tools = super::delivery::locate_media_tools(ctx)?;
    let cache_root = ctx
        .cache_root
        .map(std::path::Path::to_path_buf)
        .or_else(super::default_cache_root)
        .unwrap_or_else(std::env::temp_dir);
    let cached = ensure_cached_lottie_alpha_clip(
        &lottie_json,
        container,
        target_w,
        target_h,
        target_fps,
        &cache_root,
        &media_tools.ffmpeg,
    )
    .map_err(ToolError::internal)?;

    let place = args["placeOnTimeline"].as_bool().unwrap_or(false);
    if !place {
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "cachedClip": cached,
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    let source_id = resolve_source_id(doc, args["sourceId"].as_str())?;
    let start_ms = args["startMs"].as_i64().unwrap_or(0);
    let end_ms = args["endMs"]
        .as_i64()
        .unwrap_or(start_ms + i64::from(cached.duration_ms));
    let id = format!("ovl-lottie-{}", Uuid::now_v7());
    let overlay = MediaOverlay {
        id: id.clone(),
        source_id,
        asset_path: cached.clip_path.to_string_lossy().into_owned(),
        instance_id: None,
        kind: OverlayKind::FloatingCard,
        start_flicks: ms_to_flicks(start_ms),
        end_flicks: ms_to_flicks(end_ms),
        track_index: args["trackIndex"].as_u64().unwrap_or(1) as u8,
        source_offset_flicks: 0,
        x: args["x"].as_f64().unwrap_or(0.65),
        y: args["y"].as_f64().unwrap_or(0.22),
        width: args["overlayWidth"].as_f64().unwrap_or(0.26),
        height: args["overlayHeight"].as_f64().unwrap_or(0.26),
        corner_radius: 0.0,
        shadow_opacity: 0.0,
        opacity: 1.0,
        fade_ms: 80,
        mute_overlay_audio: true,
        cutaway_mode: CutawayMode::Overlay,
        frame_style: OverlayFrameStyle::None,
        ken_burns: None,
        behind_subject: args["behindSubject"].as_bool().unwrap_or(false),
        graphic_asset_id: None,
        anchor: crate::model::overlay::GraphicAnchor::default(),
        scale: args["scale"].as_f64().unwrap_or(1.0),
        rotation_deg: args["rotationDeg"].as_f64().unwrap_or(0.0),
        source_in_ms: 0,
        source_out_ms: None,
        z_index: args["zIndex"].as_i64().unwrap_or(0) as i32,
    };

    let mut working = doc.clone();
    if working.project.media_overlays.len() >= MAX_MEDIA_OVERLAYS {
        return Err(ToolError::conflict("Maximum media overlays reached."));
    }
    working.project.media_overlays.push(overlay.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "cachedClip": cached,
            "overlay": overlay,
        }),
        mutated: true,
        undo_label: "Add animated sticker".into(),
    })
}
