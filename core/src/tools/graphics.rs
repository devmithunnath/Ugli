//! Canonical MCP & Agent tools for Motion Graphics Authoring, Revision-Fenced Render Jobs,
//! Unified SQLite `FTS5` Creative Catalog Discovery, and 3-Panel Checkerboard / Safe-Zone Visual QA
//! (`GFX-08`, `CRE-11`, `docs/ugli-lite/17-graphics-mcp-and-skill-spec.md` §3, & `docs/ugli-lite/23-typography-captions-and-creative-catalog.md` §6).

use super::{
    ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec, lookup_idempotency,
    record_idempotency,
};
use crate::{
    audio::library::{AudioClipKind, find_bundled_sfx, find_library_track},
    catalog::{CreativeCatalog, schema::CreativeAssetType, search::CatalogQuery},
    graphics::{
        EngineStatus, GraphicValidationInput, GraphicsError, GraphicsJobLifecycle,
        GraphicsJobManager, GraphicsJobSnapshot, GraphicsRendererAdapter, HyperFramesCliAdapter,
        RenderQualityTier, UgliNativeGraphicsAdapter, builtin_hyperframes_template_html,
        cached_sandbox_capability, ensure_custom_code_sandbox_ready, find_builtin_motion_template,
        instantiate_motion_template, is_content_verified_builtin_hyperframes_files,
        scan_untrusted_composition_sources, sync_graphic_template_sources_on_disk,
    },
    model::{
        SourceId,
        animation::{ClipAnimation, ClipScope, Scene},
        audio_mix::{
            AudioClipAnchor, AudioEffectPreset, AudioEndMode, AudioTrackClip, OrphanPolicy,
            VisualAnchorKind,
        },
        graphic::{
            AlphaChannelMode, GraphicAsset, GraphicKind, GraphicParameterManifest,
            GraphicParameterSpec, GraphicParameterType, GraphicRenderState, GraphicSourceFormat,
            GraphicsEngineId, MAX_GRAPHIC_DURATION_MS, MAX_GRAPHIC_SOURCE_FILES,
            MAX_GRAPHIC_SOURCE_TOTAL_BYTES, MIN_GRAPHIC_DURATION_MS,
            validate_graphic_source_rel_path,
        },
        overlay::{CutawayMode, GraphicAnchor, MediaOverlay, OverlayFrameStyle, OverlayKind},
    },
    project::Document,
    render::{lottie_svg::render_svg_rgba, motion::render_motion_frame_rgba},
    settings::paths::OsPaths,
    time::FLICKS_PER_SECOND,
    typography::{build_isolated_font_system, find_bundled_font},
};
use base64::Engine as _;
use cosmic_text::SwashCache;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage, imageops};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use uuid::Uuid;

/// Deferred on-disk package write committed only after a multi-op `apply_project_edits` batch
/// passes `working.validate()` and `!args.dry_run`.
#[derive(Clone, Debug)]
pub(crate) enum DeferredGraphicDiskOp {
    WriteFiles {
        asset: GraphicAsset,
        files: BTreeMap<String, String>,
    },
    SyncTemplate {
        asset: GraphicAsset,
    },
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "manage_motion_graphics".into(),
            description: "Author, parameterize, validate, duplicate, replace, and place/anchor Tier 0 Native or Tier 1 sandboxed HyperFrames motion graphics on the `.ugli` timeline with zero shell execution (`list`, `get_state`, `create_from_template`, `create_custom`, `update_parameters`, `update_source`, `duplicate`, `validate`, `insert`, `replace`, `update_placement`, `delete`).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "idempotencyKey": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "action": {
                        "type": "string",
                        "enum": [
                            "list",
                            "get_state",
                            "create_from_template",
                            "create_custom",
                            "update_parameters",
                            "update_source",
                            "duplicate",
                            "validate",
                            "insert",
                            "replace",
                            "update_placement",
                            "delete"
                        ]
                    },
                    "graphicId": { "type": "string" },
                    "placementId": { "type": "string" },
                    "name": { "type": "string", "maxLength": 80 },
                    "engine": { "type": "string", "enum": ["ugli_native", "hyperframes", "remotion_byo", "manim_byo"] },
                    "kind": { "type": "string", "enum": ["overlay_transparent", "full_frame_scene", "stinger_transition"] },
                    "templateId": { "type": "string" },
                    "durationMs": { "type": "integer", "minimum": 100, "maximum": 60000 },
                    "width": { "type": "integer", "minimum": 64, "maximum": 3840 },
                    "height": { "type": "integer", "minimum": 64, "maximum": 3840 },
                    "parameters": { "type": "object" },
                    "manifest": { "type": "object" },
                    "files": {
                        "type": "object",
                        "additionalProperties": { "type": "string" }
                    },
                    "approvedAssetIds": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "placement": {
                        "type": "object",
                        "properties": {
                            "anchor": {
                                "type": "object",
                                "properties": {
                                    "mode": { "type": "string", "enum": ["edited_time", "source_time", "transcript_word"] },
                                    "startMs": { "type": "integer", "minimum": 0 },
                                    "sourceId": { "type": "string" },
                                    "sourceMs": { "type": "integer", "minimum": 0 },
                                    "wordId": { "type": "string" },
                                    "wordIndex": { "type": "integer", "minimum": 0 },
                                    "offsetMs": { "type": "integer" }
                                },
                                "additionalProperties": false
                            },
                            "xNorm": { "type": "number" },
                            "yNorm": { "type": "number" },
                            "clock": { "type": "string", "enum": ["edited", "source"] },
                            "startMs": { "type": "number", "minimum": 0 },
                            "endMs": { "type": "number", "minimum": 1 },
                            "scale": { "type": "number" },
                            "rotationDeg": { "type": "number" },
                            "opacity": { "type": "number" },
                            "zIndex": { "type": "integer" },
                            "behindSubject": { "type": "boolean" },
                            "sourceInMs": { "type": "integer", "minimum": 0 },
                            "sourceOutMs": { "type": ["integer", "null"], "minimum": 1 },
                            "durationMs": { "type": "integer", "minimum": 100, "maximum": 60000 },
                            "sfxPresetId": { "type": "string" }
                        },
                        "additionalProperties": false
                    },
                    "autoRenderDraft": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "render_graphics_job".into(),
            description: "Start, poll (`waitUpToMs` up to 10s), inspect structured failure diagnostics, cancel, or batch-render stale motion graphics jobs (`start`, `status`, `cancel`, `diagnostics`, `render_all_stale`) with `blake3` caching and stale-revision fencing.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["start", "status", "cancel", "diagnostics", "render_all_stale"]
                    },
                    "graphicId": { "type": "string" },
                    "jobId": { "type": "string" },
                    "quality": { "type": "string", "enum": ["draft", "final"] },
                    "waitUpToMs": { "type": "integer", "minimum": 0, "maximum": 10000 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "search_creative_catalog".into(),
            description: "Query Ugli's offline SQLite `FTS5` Unified Creative Asset Catalog (`bm25()` `< 3 ms`) across all 11 domains (`sfx`, `music`, `fonts`, `text_styles`, `text_animations`, `caption_styles`, `motion_templates`, `vector_animations`, `icons`, `video_effects`, `style_packs`) plus live `graphics_engines` capability status.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "domain": {
                        "type": "string",
                        "enum": [
                            "all",
                            "sfx",
                            "music",
                            "fonts",
                            "text_styles",
                            "text_animations",
                            "caption_styles",
                            "motion_templates",
                            "vector_animations",
                            "icons",
                            "video_effects",
                            "style_packs",
                            "graphics_engines"
                        ]
                    },
                    "query": { "type": "string", "maxLength": 200 },
                    "category": { "type": "string", "maxLength": 64 },
                    "assetId": { "type": "string", "maxLength": 128 },
                    "templateId": { "type": "string", "maxLength": 128 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "inspect_graphic_visuals".into(),
            description: "Render a stitched 3-panel `10% / 50% / 85%` alpha-checkerboard contact sheet for a `GraphicAsset` (`graphic_frames`), or run automated 5-platform `1080×1920` Safe-Zone, YuNet `faceBox`, caption-band, and WCAG contrast spatial diagnostics (`inspect_composition`, `caption_layout`).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["mode"],
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["graphic_frames", "inspect_composition", "caption_layout"]
                    },
                    "graphicId": { "type": "string" },
                    "placementId": { "type": "string" },
                    "timeMs": { "type": "number", "minimum": 0 },
                    "targetPlatform": {
                        "type": "string",
                        "enum": ["universal", "ig_reels", "tiktok", "yt_shorts", "fb_reels"]
                    },
                    "timestampsPct": {
                        "type": "array",
                        "items": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                        "minItems": 1,
                        "maxItems": 6
                    },
                    "format": { "type": "string", "enum": ["png", "jpeg"] },
                    "includeBase64": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
    ]
}

static JOB_MANAGERS: OnceLock<Mutex<HashMap<PathBuf, Arc<GraphicsJobManager>>>> = OnceLock::new();

pub(crate) fn shared_job_manager(ctx: &ToolContext<'_>) -> ToolResult<Arc<GraphicsJobManager>> {
    let base_cache = ctx
        .cache_root
        .map(Path::to_path_buf)
        .or_else(super::default_cache_root)
        .unwrap_or_else(|| std::env::temp_dir().join("ugli-graphics-cache"));
    let graphics_cache_dir = base_cache.join("graphics_render_cache");
    let map_mutex = JOB_MANAGERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map_mutex
        .lock()
        .map_err(|_| ToolError::internal("Graphics job manager lock poisoned."))?;
    if let Some(existing) = guard.get(&graphics_cache_dir) {
        return Ok(Arc::clone(existing));
    }
    let media_tools = super::delivery::locate_media_tools(ctx)?;
    let mut mgr = GraphicsJobManager::new(&graphics_cache_dir, media_tools.ffmpeg.clone(), None);
    mgr.register_adapter(Arc::new(UgliNativeGraphicsAdapter::new(
        media_tools.clone(),
    )));
    mgr.register_adapter(Arc::new(HyperFramesCliAdapter::new(media_tools, None)));
    let arc = Arc::new(mgr);
    guard.insert(graphics_cache_dir, Arc::clone(&arc));
    Ok(arc)
}

fn map_graphics_err(err: GraphicsError) -> ToolError {
    match err {
        GraphicsError::EngineNotInstalled(msg) => {
            ToolError::with_code("engine_not_installed", msg, false)
        }
        GraphicsError::LintFailed {
            message,
            diagnostics,
        } => {
            let detail = if diagnostics.is_empty() {
                message
            } else {
                let first = &diagnostics[0];
                format!("{message} ([{}] {})", first.code, first.message)
            };
            ToolError::with_code("lint_failed", detail, false)
        }
        GraphicsError::SandboxViolation(msg) => {
            ToolError::with_code("sandbox_violation", msg, false)
        }
        GraphicsError::RenderTimeout(msg) => ToolError::with_code("render_timeout", msg, true),
        GraphicsError::Cancelled => {
            ToolError::with_code("cancelled", "Graphics render cancelled.", false)
        }
        GraphicsError::AlphaDropped(msg) => ToolError::with_code("alpha_dropped", msg, false),
        GraphicsError::StaleRevisionDiscarded {
            job_revision,
            current_revision,
        } => ToolError::with_code(
            "stale_revision_discarded",
            format!(
                "Discarded stale render job from sourceRevision {job_revision} (current is {current_revision})."
            ),
            true,
        ),
        GraphicsError::Io(msg) | GraphicsError::Internal(msg) => ToolError::internal(msg),
    }
}

pub fn is_read_only_graphics_invocation(name: &str, args: &Value) -> bool {
    match name {
        "search_creative_catalog" | "inspect_graphic_visuals" => true,
        "manage_motion_graphics" => matches!(
            args["action"].as_str(),
            Some("list" | "get_state" | "validate")
        ),
        "render_graphics_job" => matches!(args["action"].as_str(), Some("diagnostics" | "cancel")),
        _ => false,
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
        "manage_motion_graphics" => {
            let (out, deferred) =
                execute_manage_motion_graphics_inner(doc, current_revision, args, ctx, true)?;
            debug_assert!(deferred.is_empty());
            Ok(out)
        }
        "render_graphics_job" => execute_render_graphics_job(doc, current_revision, args, ctx),
        "search_creative_catalog" => execute_search_creative_catalog(args, ctx),
        "inspect_graphic_visuals" => execute_inspect_graphic_visuals(doc, args, ctx),
        _ => Err(ToolError::not_found(format!(
            "Unknown graphics tool `{name}`."
        ))),
    }
}

pub(crate) fn execute_in_batch(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<(ToolOutcome, Vec<DeferredGraphicDiskOp>)> {
    execute_manage_motion_graphics_inner(doc, current_revision, args, ctx, false)
}

pub(crate) fn commit_deferred_graphic_disk_ops(
    ops: &[DeferredGraphicDiskOp],
    package_root: Option<&Path>,
) -> ToolResult<()> {
    let Some(pkg) = package_root else {
        return Ok(());
    };
    for op in ops {
        match op {
            DeferredGraphicDiskOp::WriteFiles { asset, files } => {
                asset
                    .write_source_files(pkg, files)
                    .map_err(ToolError::internal)?;
            }
            DeferredGraphicDiskOp::SyncTemplate { asset } => {
                sync_graphic_template_sources_on_disk(asset, pkg).map_err(map_graphics_err)?;
            }
        }
    }
    Ok(())
}

fn fence_graphic_asset_json(asset: &GraphicAsset) -> Value {
    let mut val = json!(asset);
    let is_trusted_builtin_name = asset
        .template_id
        .as_deref()
        .and_then(find_builtin_motion_template)
        .is_some_and(|tpl| tpl.name == asset.name);
    if let Some(obj) = val.as_object_mut() {
        if !is_trusted_builtin_name {
            obj.insert(
                "name".into(),
                Value::String(super::security::fence_untrusted_text(&asset.name)),
            );
        }
        if let Some(manifest_obj) = obj.get_mut("manifest").and_then(Value::as_object_mut)
            && let Some(params_arr) = manifest_obj
                .get_mut("parameters")
                .and_then(Value::as_array_mut)
        {
            for p in params_arr {
                if let Some(p_obj) = p.as_object_mut() {
                    if p_obj.get("type").and_then(Value::as_str) == Some("string")
                        && let Some(raw_v) = p_obj
                            .get("value")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    {
                        p_obj.insert(
                            "value".into(),
                            Value::String(super::security::fence_untrusted_text(&raw_v)),
                        );
                    }
                    if asset.template_id.is_none()
                        && let Some(raw_lbl) = p_obj
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    {
                        p_obj.insert(
                            "label".into(),
                            Value::String(super::security::fence_untrusted_text(&raw_lbl)),
                        );
                    }
                }
            }
        }
        if let Some(diags_arr) = obj.get_mut("diagnostics").and_then(Value::as_array_mut) {
            for d in diags_arr {
                if let Some(d_obj) = d.as_object_mut()
                    && let Some(msg) = d_obj
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                {
                    d_obj.insert(
                        "message".into(),
                        Value::String(super::security::fence_untrusted_text(&msg)),
                    );
                }
            }
        }
    }
    val
}

fn parse_engine_id(raw: Option<&str>) -> ToolResult<GraphicsEngineId> {
    match raw.unwrap_or("hyperframes").trim() {
        "ugli_native" => Ok(GraphicsEngineId::UgliNative),
        "hyperframes" => Ok(GraphicsEngineId::Hyperframes),
        "remotion_byo" => Ok(GraphicsEngineId::RemotionByo),
        "manim_byo" => Ok(GraphicsEngineId::ManimByo),
        other => Err(ToolError::invalid(format!(
            "Unsupported graphics engine `{other}`."
        ))),
    }
}

fn parse_graphic_kind(raw: Option<&str>) -> ToolResult<GraphicKind> {
    match raw.unwrap_or("overlay_transparent").trim() {
        "overlay_transparent" => Ok(GraphicKind::OverlayTransparent),
        "full_frame_scene" => Ok(GraphicKind::FullFrameScene),
        "stinger_transition" => Ok(GraphicKind::StingerTransition),
        other => Err(ToolError::invalid(format!(
            "Unsupported graphic kind `{other}`."
        ))),
    }
}

fn parse_source_files_map(args: &Value) -> ToolResult<BTreeMap<String, String>> {
    let Some(obj) = args.get("files").and_then(Value::as_object) else {
        return Err(ToolError::invalid(
            "Missing required `files` map (e.g. `{\"index.html\": \"...\"}`).",
        ));
    };
    if obj.is_empty() || obj.len() > MAX_GRAPHIC_SOURCE_FILES {
        return Err(ToolError::invalid(format!(
            "`files` must contain 1..={MAX_GRAPHIC_SOURCE_FILES} UTF-8 source files."
        )));
    }
    let mut out = BTreeMap::new();
    let mut total_bytes = 0usize;
    for (rel, val) in obj {
        validate_graphic_source_rel_path(rel).map_err(ToolError::invalid)?;
        let content = val
            .as_str()
            .ok_or_else(|| ToolError::invalid(format!("File `{rel}` content must be a string.")))?;
        total_bytes = total_bytes.saturating_add(content.len());
        if total_bytes > MAX_GRAPHIC_SOURCE_TOTAL_BYTES {
            return Err(ToolError::invalid(format!(
                "`files` total size exceeds 512 KB cap ({total_bytes} bytes)."
            )));
        }
        out.insert(rel.clone(), content.to_owned());
    }
    Ok(out)
}

fn resolve_approved_assets_map(
    doc: &Document,
    asset: &GraphicAsset,
    package_root: Option<&Path>,
) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    for r in &asset.approved_asset_refs {
        if let Some(src) = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == *r)
        {
            if src.local_path().is_some_and(std::path::Path::is_file) {
                out.insert(r.clone(), src.path.clone());
            }
        } else if r.starts_with("assets/")
            && let Some(pkg) = package_root
        {
            let cand = pkg.join(&asset.source_dir_rel).join(r);
            if cand.is_file() {
                out.insert(r.clone(), cand);
            }
        }
    }
    out
}

fn parse_graphic_anchor(doc: &Document, anchor_val: Option<&Value>) -> ToolResult<GraphicAnchor> {
    let Some(a) = anchor_val.filter(|v| !v.is_null()) else {
        return Ok(GraphicAnchor::EditedTime { start_ms: Some(0) });
    };
    let mode = a["mode"].as_str().unwrap_or("edited_time").trim();
    match mode {
        "edited_time" => {
            let start_ms = a["startMs"].as_u64().unwrap_or(0);
            Ok(GraphicAnchor::EditedTime {
                start_ms: Some(start_ms),
            })
        }
        "source_time" => {
            let source_id = a["sourceId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    doc.project
                        .sources()
                        .first()
                        .map(|s| s.id.as_uuid().to_string())
                })
                .ok_or_else(|| {
                    ToolError::invalid("`source_time` anchor requires a project video source.")
                })?;
            let source_ms = a["sourceMs"]
                .as_u64()
                .or_else(|| a["startMs"].as_u64())
                .unwrap_or(0);
            let offset_ms = a["offsetMs"].as_i64().unwrap_or(0);
            Ok(GraphicAnchor::SourceTime {
                source_id,
                source_ms,
                offset_ms,
            })
        }
        "transcript_word" => {
            let source_id = a["sourceId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let word_id = a["wordId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let word_index = a["wordIndex"].as_u64().map(|n| n as usize);
            if word_id.is_none() && word_index.is_none() {
                return Err(ToolError::invalid(
                    "`transcript_word` anchor requires `wordId` or `wordIndex`.",
                ));
            }
            let offset_ms = a["offsetMs"].as_i64().unwrap_or(0);
            Ok(GraphicAnchor::TranscriptWord {
                source_id,
                word_id,
                word_index,
                offset_ms,
            })
        }
        other => Err(ToolError::invalid(format!(
            "Unsupported placement anchor mode `{other}`."
        ))),
    }
}

fn resolve_overlay_artifact_path(asset: &GraphicAsset, package_root: Option<&Path>) -> String {
    let art_opt = asset
        .final_artifact
        .as_ref()
        .filter(|a| a.source_revision == asset.source_revision)
        .or_else(|| {
            asset
                .draft_artifact
                .as_ref()
                .filter(|a| a.source_revision == asset.source_revision)
        });
    let Some(art) = art_opt else {
        return String::new();
    };
    let candidate = Path::new(&art.rel_path);
    if candidate.is_absolute() && candidate.is_file() {
        return art.rel_path.clone();
    }
    if let Some(pkg) = package_root {
        let full = pkg.join(&art.rel_path);
        if full.is_file() {
            return full.to_string_lossy().into_owned();
        }
    }
    String::new()
}

fn render_state_wire_str(state: &GraphicRenderState) -> &'static str {
    match state {
        GraphicRenderState::Unrendered => "unrendered",
        GraphicRenderState::Queued { .. } | GraphicRenderState::Rendering { .. } => "rendering",
        GraphicRenderState::DraftReady => "draft_ready",
        GraphicRenderState::FinalReady => "final_ready",
        GraphicRenderState::Failed { .. } => "failed",
    }
}

fn infer_placement_duration_ms(placement_val: Option<&Value>) -> ToolResult<Option<u64>> {
    let Some(pl) = placement_val.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    if let Some(dur) = pl.get("durationMs").and_then(Value::as_f64) {
        return Ok(Some(dur.max(0.0).round() as u64));
    }
    if let Some(end_ms) = pl.get("endMs").and_then(Value::as_f64) {
        let start_ms = pl
            .get("startMs")
            .and_then(Value::as_f64)
            .or_else(|| pl.get("anchor").and_then(|a| a["startMs"].as_f64()))
            .unwrap_or(0.0)
            .max(0.0);
        if end_ms <= start_ms {
            return Err(ToolError::invalid(
                "`placement.endMs` must be strictly greater than `placement.startMs`.",
            ));
        }
        return Ok(Some((end_ms - start_ms).round().max(100.0) as u64));
    }
    Ok(None)
}

fn build_placement_overlay(
    doc: &Document,
    asset: &GraphicAsset,
    placement_val: &Value,
    package_root: Option<&Path>,
) -> ToolResult<(MediaOverlay, Option<AudioTrackClip>)> {
    let anchor = if placement_val.get("anchor").is_some_and(|v| !v.is_null()) {
        parse_graphic_anchor(doc, placement_val.get("anchor"))?
    } else if let Some(s_ms) = placement_val.get("startMs").and_then(Value::as_f64) {
        if placement_val.get("clock").and_then(Value::as_str) == Some("source") {
            let sid = doc
                .project
                .sources()
                .first()
                .map(|s| s.id.as_uuid().to_string())
                .ok_or_else(|| {
                    ToolError::invalid("`clock: \"source\"` placement requires a project source.")
                })?;
            GraphicAnchor::SourceTime {
                source_id: sid,
                source_ms: s_ms.max(0.0).round() as u64,
                offset_ms: 0,
            }
        } else {
            GraphicAnchor::EditedTime {
                start_ms: Some(s_ms.max(0.0).round() as u64),
            }
        }
    } else {
        parse_graphic_anchor(doc, None)?
    };
    let fallback_source_id = match &anchor {
        GraphicAnchor::SourceTime { source_id, .. } => source_id.clone(),
        GraphicAnchor::TranscriptWord {
            source_id: Some(sid),
            ..
        } => sid.clone(),
        GraphicAnchor::TranscriptWord {
            word_id,
            word_index,
            ..
        } => word_id
            .as_deref()
            .and_then(|wid| {
                doc.words
                    .iter()
                    .find(|w| w.word_id() == wid)
                    .map(|w| w.source_id.as_uuid().to_string())
            })
            .or_else(|| {
                word_index
                    .and_then(|idx| doc.words.get(idx))
                    .map(|w| w.source_id.as_uuid().to_string())
            })
            .or_else(|| {
                doc.project
                    .sources()
                    .first()
                    .map(|s| s.id.as_uuid().to_string())
            })
            .ok_or_else(|| {
                ToolError::invalid(
                    "Cannot place motion graphic on an empty project without sources.",
                )
            })?,
        GraphicAnchor::EditedTime { .. } => doc
            .project
            .sources()
            .iter()
            .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
            .or_else(|| doc.project.sources().first())
            .map(|s| s.id.as_uuid().to_string())
            .ok_or_else(|| {
                ToolError::invalid(
                    "Cannot place motion graphic on an empty project without sources.",
                )
            })?,
    };

    let x_norm = placement_val["xNorm"].as_f64().unwrap_or(0.5);
    let y_norm = placement_val["yNorm"].as_f64().unwrap_or(0.5);
    if !x_norm.is_finite()
        || !y_norm.is_finite()
        || !(0.0..=1.5).contains(&x_norm)
        || !(0.0..=1.5).contains(&y_norm)
    {
        return Err(ToolError::invalid(
            "`placement.xNorm` and `placement.yNorm` must be within 0.0..=1.5.",
        ));
    }
    let scale = placement_val["scale"].as_f64().unwrap_or(1.0);
    let rotation_deg = placement_val["rotationDeg"].as_f64().unwrap_or(0.0);
    let opacity = placement_val["opacity"].as_f64().unwrap_or(1.0);
    let z_index = placement_val["zIndex"].as_i64().unwrap_or(10) as i32;
    let behind_subject = placement_val["behindSubject"].as_bool().unwrap_or(false);
    let source_in_ms = placement_val["sourceInMs"].as_u64().unwrap_or(0);
    let inferred_dur_ms = infer_placement_duration_ms(Some(placement_val))?;
    let effective_dur_ms = inferred_dur_ms.unwrap_or(asset.duration_ms);
    let mut source_out_ms = placement_val
        .get("sourceOutMs")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0);
    if source_out_ms.is_none()
        && let Some(req_d) = inferred_dur_ms
        && req_d < asset.duration_ms
    {
        source_out_ms = Some(source_in_ms.saturating_add(req_d));
    }

    let dur_flicks =
        (((effective_dur_ms as f64) / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64;
    let placement_id = format!("ovl_{}", &Uuid::now_v7().simple().to_string()[..16]);
    let artifact_rel = resolve_overlay_artifact_path(asset, package_root);

    let overlay = MediaOverlay {
        id: placement_id.clone(),
        source_id: fallback_source_id,
        asset_path: artifact_rel,
        instance_id: None,
        kind: OverlayKind::FloatingCard,
        start_flicks: 0,
        end_flicks: dur_flicks.max(FLICKS_PER_SECOND / 10),
        track_index: 1,
        source_offset_flicks: 0,
        x: (x_norm - 0.5).clamp(-0.5, 1.0),
        y: (y_norm - 0.5).clamp(-0.5, 1.0),
        width: 1.0,
        height: 1.0,
        corner_radius: 0.0,
        shadow_opacity: 0.0,
        opacity,
        fade_ms: 0,
        mute_overlay_audio: true,
        cutaway_mode: CutawayMode::Overlay,
        frame_style: OverlayFrameStyle::None,
        ken_burns: None,
        behind_subject,
        graphic_asset_id: Some(asset.id.clone()),
        anchor,
        scale,
        rotation_deg,
        source_in_ms,
        source_out_ms,
        z_index,
    };

    let paired_sfx = if let Some(raw_sfx_id) = placement_val["sfxPresetId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(build_synced_entrance_sfx_clip(raw_sfx_id, &placement_id)?)
    } else {
        None
    };

    Ok((overlay, paired_sfx))
}

fn build_synced_entrance_sfx_clip(
    raw_sfx_id: &str,
    placement_id: &str,
) -> ToolResult<AudioTrackClip> {
    let normalized_sfx_id: String = match raw_sfx_id {
        "sfx_soft_whoosh" | "soft_whoosh" => "sfx.whoosh_fast_soft".into(),
        "sfx_pop_click" | "pop_click" => "sfx.pop_medium_bubble".into(),
        other => {
            if let Some(rest) = other.strip_prefix("sfx.")
                && rest.contains('.')
            {
                format!("sfx.{}", rest.replace('.', "_"))
            } else {
                other.to_owned()
            }
        }
    };
    let sfx_id = normalized_sfx_id.as_str();
    if let Some(entry) = find_bundled_sfx(raw_sfx_id)
        .or_else(|| find_bundled_sfx(sfx_id))
        .or_else(|| {
            if sfx_id != raw_sfx_id {
                find_bundled_sfx("sfx.whoosh_fast_hard")
            } else {
                None
            }
        })
    {
        let dur_flicks =
            ((f64::from(entry.duration_ms) / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64;
        let sync_flicks = ((entry.sync_at_ms / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64;
        return Ok(AudioTrackClip {
            id: format!("sfx_{}", &Uuid::now_v7().simple().to_string()[..12]),
            library_id: Some(entry.id.clone()),
            asset_path: entry.file_path.to_string_lossy().into_owned(),
            title: entry.name.clone(),
            kind: AudioClipKind::Sfx,
            start_flicks: 0,
            end_flicks: dur_flicks.max(FLICKS_PER_SECOND / 10),
            source_offset_flicks: 0,
            gain_db: -12.0,
            ducking_db: 0.0,
            fade_in_ms: 0,
            fade_out_ms: 40,
            loop_to_fit: false,
            muted: false,
            anchor: Some(AudioClipAnchor::VisualElement {
                element_kind: VisualAnchorKind::MediaOverlay,
                element_id: placement_id.to_owned(),
                event_key: None,
                progress_01: 0.0,
                offset_ms: 0,
            }),
            label: Some(format!("{} Entrance", entry.name)),
            end_mode: AudioEndMode::Fade,
            sync_point_flicks: sync_flicks.max(0),
            user_nudge_flicks: 0,
            under_voiceover_db: Some(entry.under_voiceover_db),
            rate: 1.0,
            crossfade_prev_ms: 0,
            effect_preset: AudioEffectPreset::None,
            orphan_policy: OrphanPolicy::AutoHide,
            procedural_recipe: None,
        });
    }
    if let Some(legacy) = find_library_track(raw_sfx_id) {
        let dur_flicks =
            ((f64::from(legacy.duration_ms) / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64;
        return Ok(AudioTrackClip {
            id: format!("sfx_{}", &Uuid::now_v7().simple().to_string()[..12]),
            library_id: Some(legacy.id.clone()),
            asset_path: format!("builtin://{}", legacy.id),
            title: legacy.title.clone(),
            kind: AudioClipKind::Sfx,
            start_flicks: 0,
            end_flicks: dur_flicks.max(FLICKS_PER_SECOND / 10),
            source_offset_flicks: 0,
            gain_db: -12.0,
            ducking_db: 0.0,
            fade_in_ms: 0,
            fade_out_ms: 40,
            loop_to_fit: false,
            muted: false,
            anchor: Some(AudioClipAnchor::VisualElement {
                element_kind: VisualAnchorKind::MediaOverlay,
                element_id: placement_id.to_owned(),
                event_key: None,
                progress_01: 0.0,
                offset_ms: 0,
            }),
            label: Some(legacy.title),
            end_mode: AudioEndMode::Fade,
            sync_point_flicks: 0,
            user_nudge_flicks: 0,
            under_voiceover_db: Some(-4.0),
            rate: 1.0,
            crossfade_prev_ms: 0,
            effect_preset: AudioEffectPreset::None,
            orphan_policy: OrphanPolicy::AutoHide,
            procedural_recipe: None,
        });
    }
    Err(ToolError::not_found(format!(
        "Unknown SFX preset `{raw_sfx_id}` (use `search_creative_catalog` with `domain: \"sfx\"`)."
    )))
}

#[allow(clippy::too_many_arguments)]
fn validate_composition_files(
    engine: GraphicsEngineId,
    source_format: GraphicSourceFormat,
    files: &BTreeMap<String, String>,
    entry_file: &str,
    manifest: &GraphicParameterManifest,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    duration_ms: u64,
    ctx: &ToolContext<'_>,
) -> ToolResult<crate::graphics::ValidationReport> {
    if !files.contains_key(entry_file) {
        return Err(ToolError::invalid(format!(
            "`files` must include entry file `{entry_file}`."
        )));
    }
    let input = GraphicValidationInput {
        engine,
        source_format,
        source_files: files.clone(),
        entry_file: entry_file.to_owned(),
        manifest: manifest.clone(),
        width,
        height,
        fps_num,
        fps_den,
        duration_ms,
    };

    // Always run 6-layer static AST/regex scanner on untrusted composition files (`GFX-07`).
    let scan_report = scan_untrusted_composition_sources(&input);
    if !scan_report.valid {
        let detail = scan_report
            .errors
            .first()
            .map(|e| format!("[{}] {}", e.code, e.message))
            .unwrap_or_else(|| "Untrusted composition rejected by security scanner.".into());
        return Err(ToolError::with_code(
            "sandbox_violation",
            format!("Composition blocked by security scanner: {detail}"),
            false,
        ));
    }

    if engine == GraphicsEngineId::Hyperframes
        && !is_content_verified_builtin_hyperframes_files(files)
    {
        ensure_custom_code_sandbox_ready().map_err(map_graphics_err)?;
    }

    if let Ok(media_tools) = super::delivery::locate_media_tools(ctx) {
        match engine {
            GraphicsEngineId::UgliNative => {
                let adapter = UgliNativeGraphicsAdapter::new(media_tools);
                return adapter.validate(&input).map_err(map_graphics_err);
            }
            GraphicsEngineId::Hyperframes => {
                let adapter = HyperFramesCliAdapter::new(media_tools, None);
                if matches!(
                    adapter.detect_availability(),
                    EngineStatus::Installed { .. }
                ) {
                    return adapter.validate(&input).map_err(map_graphics_err);
                }
                // Static validation still runs offline when HyperFrames runtime pack is not installed yet!
                return Ok(crate::graphics::static_validate_hyperframes_composition(
                    &input,
                ));
            }
            _ => {}
        }
    }

    Ok(crate::graphics::ValidationReport {
        valid: true,
        errors: Vec::new(),
        warnings: Vec::new(),
    })
}

/// Stages an ephemeral source directory if `ctx.project_path` is `None` (e.g. in-memory unit tests),
/// otherwise uses `<package_root>/<asset.source_dir_rel>`.
fn stage_or_locate_asset_src_dir(
    asset: &GraphicAsset,
    in_memory_files: Option<&BTreeMap<String, String>>,
    package_root: Option<&Path>,
) -> ToolResult<(PathBuf, Option<PathBuf>)> {
    if let Some(pkg) = package_root {
        let on_disk = pkg.join(&asset.source_dir_rel);
        if on_disk.is_dir() {
            return Ok((on_disk, None));
        }
    }
    let temp_root = std::env::temp_dir().join(format!("ugli-gfx-stage-{}", Uuid::now_v7()));
    let src_dir = temp_root.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| ToolError::internal(e.to_string()))?;

    if let Some(files) = in_memory_files {
        for (rel, content) in files {
            let p = src_dir.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).map_err(|e| ToolError::internal(e.to_string()))?;
            }
            fs::write(&p, content.as_bytes()).map_err(|e| ToolError::internal(e.to_string()))?;
        }
        return Ok((src_dir, Some(temp_root)));
    }

    if let Some(ref tpl_id) = asset.template_id
        && let Some(tpl) = find_builtin_motion_template(tpl_id)
    {
        match tpl.engine {
            GraphicsEngineId::UgliNative => {
                let scene_json = crate::graphics::build_native_template_scene_json(
                    &tpl.id,
                    &asset.manifest,
                    asset.duration_ms,
                )
                .map_err(map_graphics_err)?;
                fs::write(src_dir.join(&asset.entry_file), scene_json)
                    .map_err(|e| ToolError::internal(e.to_string()))?;
                return Ok((src_dir, Some(temp_root)));
            }
            GraphicsEngineId::Hyperframes => {
                if let Some((_slug, base_html)) = builtin_hyperframes_template_html(&tpl.id) {
                    let injected = asset
                        .manifest
                        .inject_into_hyperframes_html(base_html)
                        .map_err(|e| ToolError::internal(e.to_string()))?;
                    fs::write(src_dir.join(&asset.entry_file), injected)
                        .map_err(|e| ToolError::internal(e.to_string()))?;
                    return Ok((src_dir, Some(temp_root)));
                }
            }
            _ => {}
        }
    }

    let _ = fs::remove_dir_all(&temp_root);
    Err(ToolError::not_found(format!(
        "Source directory for graphic `{}` is not staged on disk.",
        asset.id
    )))
}

struct InlineDraftOutcome {
    job_id: Option<String>,
    cache_hit: bool,
    ready: bool,
    error_code: Option<String>,
    error_message: Option<String>,
    diagnostics: Vec<Value>,
}

fn try_auto_render_draft_inline(
    doc: &mut Document,
    graphic_id: &str,
    in_memory_files: Option<&BTreeMap<String, String>>,
    wait_ms: u64,
    ctx: &ToolContext<'_>,
) -> InlineDraftOutcome {
    let empty = InlineDraftOutcome {
        job_id: None,
        cache_hit: false,
        ready: false,
        error_code: None,
        error_message: None,
        diagnostics: Vec::new(),
    };
    let Ok(mgr) = shared_job_manager(ctx) else {
        return empty;
    };
    let Some(asset) = doc
        .project
        .graphic_assets
        .iter()
        .find(|g| g.id == graphic_id)
        .cloned()
    else {
        return empty;
    };
    // Only auto-render inline if the target engine is ready (skip cleanly if HyperFrames runtime pack isn't installed yet).
    if asset.engine == GraphicsEngineId::Hyperframes
        && let Ok(media_tools) = super::delivery::locate_media_tools(ctx)
    {
        let hf = HyperFramesCliAdapter::new(media_tools, None);
        match hf.detect_availability() {
            EngineStatus::Installed { .. } => {}
            EngineStatus::MissingRuntimePack { setup_hint } => {
                return InlineDraftOutcome {
                    error_code: Some("engine_not_installed".into()),
                    error_message: Some(setup_hint),
                    ..empty
                };
            }
            EngineStatus::Misconfigured { detail } => {
                return InlineDraftOutcome {
                    error_code: Some("engine_misconfigured".into()),
                    error_message: Some(detail),
                    ..empty
                };
            }
        }
    }
    let Ok((src_dir, cleanup_dir)) =
        stage_or_locate_asset_src_dir(&asset, in_memory_files, ctx.project_path)
    else {
        return empty;
    };
    let approved = resolve_approved_assets_map(doc, &asset, ctx.project_path);
    let enqueue_res = mgr.enqueue_render(
        &asset,
        src_dir,
        approved,
        ctx.project_path.map(Path::to_path_buf),
        RenderQualityTier::Draft,
    );
    let Ok(job_id) = enqueue_res else {
        if let Some(tmp) = cleanup_dir {
            let _ = fs::remove_dir_all(tmp);
        }
        return empty;
    };
    let snap_opt = mgr.wait_for_job(&job_id, Duration::from_millis(wait_ms.min(10_000)));
    if let Some(ref snap) = snap_opt
        && snap.state.is_terminal()
    {
        let _ = mgr.commit_job_to_document(doc, &job_id, ctx.project_path);
        if let Some(tmp) = cleanup_dir {
            let _ = fs::remove_dir_all(tmp);
        }
        let ready = snap.state == GraphicsJobLifecycle::Completed;
        let diags: Vec<Value> = snap
            .diagnostics
            .iter()
            .map(|d| {
                json!({
                    "severity": d.severity,
                    "code": d.code,
                    "message": super::security::fence_untrusted_text(&d.message),
                    "line": d.line,
                    "timestampS": d.timestamp_s,
                })
            })
            .collect();
        return InlineDraftOutcome {
            job_id: None,
            cache_hit: snap.cache_hit,
            ready,
            error_code: snap.error_code.clone(),
            error_message: snap
                .error_message
                .as_deref()
                .map(super::security::fence_untrusted_text),
            diagnostics: diags,
        };
    }
    InlineDraftOutcome {
        job_id: Some(job_id),
        ..empty
    }
}

fn execute_manage_motion_graphics_inner(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
    persist_immediately: bool,
) -> ToolResult<(ToolOutcome, Vec<DeferredGraphicDiskOp>)> {
    let action = args["action"]
        .as_str()
        .map(str::trim)
        .ok_or_else(|| ToolError::invalid("Missing required `action`."))?;

    // Read-only actions never check expectedRevision or mutate Document.
    match action {
        "list" => {
            let graphics: Vec<Value> = doc
                .project
                .graphic_assets
                .iter()
                .map(fence_graphic_asset_json)
                .collect();
            let placements: Vec<Value> = doc
                .project
                .media_overlays
                .iter()
                .filter(|o| o.graphic_asset_id.is_some())
                .map(|o| {
                    let win = o.resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
                    json!({
                        "placementId": o.id,
                        "graphicId": o.graphic_asset_id,
                        "anchor": o.anchor,
                        "resolvedTimelineRangeMs": [win.start_ms, win.end_ms],
                        "status": win.status,
                        "xNorm": o.x + 0.5,
                        "yNorm": o.y + 0.5,
                        "scale": o.scale,
                        "rotationDeg": o.rotation_deg,
                        "opacity": o.opacity,
                        "zIndex": o.z_index,
                        "behindSubject": o.behind_subject,
                    })
                })
                .collect();
            return Ok((
                ToolOutcome {
                    payload: json!({
                        "revision": current_revision,
                        "graphicCount": graphics.len(),
                        "placementCount": placements.len(),
                        "graphics": graphics,
                        "placements": placements,
                    }),
                    mutated: false,
                    undo_label: String::new(),
                },
                Vec::new(),
            ));
        }
        "get_state" => {
            let target_gid = if let Some(gid) = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                gid.to_owned()
            } else if let Some(pid) = args["placementId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                doc.project
                    .media_overlays
                    .iter()
                    .find(|o| o.id == pid)
                    .and_then(|o| o.graphic_asset_id.clone())
                    .ok_or_else(|| {
                        ToolError::not_found(format!("Unknown motion graphic placement `{pid}`."))
                    })?
            } else {
                return Err(ToolError::invalid(
                    "Provide `graphicId` or `placementId` for `get_state`.",
                ));
            };
            let asset = doc
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == target_gid)
                .ok_or_else(|| {
                    ToolError::not_found(format!("Unknown graphicId `{target_gid}`."))
                })?;
            let placements: Vec<Value> = doc
                .project
                .media_overlays
                .iter()
                .filter(|o| o.graphic_asset_id.as_deref() == Some(target_gid.as_str()))
                .map(|o| {
                    let win = o.resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
                    json!({
                        "placementId": o.id,
                        "anchor": o.anchor,
                        "resolvedTimelineRangeMs": [win.start_ms, win.end_ms],
                        "status": win.status,
                        "xNorm": o.x + 0.5,
                        "yNorm": o.y + 0.5,
                        "scale": o.scale,
                        "rotationDeg": o.rotation_deg,
                        "opacity": o.opacity,
                        "zIndex": o.z_index,
                        "behindSubject": o.behind_subject,
                    })
                })
                .collect();
            return Ok((
                ToolOutcome {
                    payload: json!({
                        "revision": current_revision,
                        "graphic": fence_graphic_asset_json(asset),
                        "placements": placements,
                    }),
                    mutated: false,
                    undo_label: String::new(),
                },
                Vec::new(),
            ));
        }
        "validate" => {
            let report = if args.get("files").is_some() {
                let engine = parse_engine_id(args["engine"].as_str())?;
                let files = parse_source_files_map(args)?;
                let (fmt, entry) = infer_format_and_entry(engine, &files)?;
                let manifest = parse_or_extract_manifest(args, fmt, &files, &entry, doc)?;
                let w = args["width"].as_u64().unwrap_or(1080) as u32;
                let h = args["height"].as_u64().unwrap_or(1920) as u32;
                let dur = args["durationMs"].as_u64().unwrap_or(3000);
                validate_composition_files(
                    engine, fmt, &files, &entry, &manifest, w, h, 30, 1, dur, ctx,
                )?
            } else {
                let gid = args["graphicId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ToolError::invalid("Provide `files` or `graphicId` for `validate`.")
                    })?;
                let asset = doc
                    .project
                    .graphic_assets
                    .iter()
                    .find(|g| g.id == gid)
                    .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
                asset
                    .validate(doc.project.sources())
                    .map_err(|e| ToolError::invalid(e.to_string()))?;
                if let Some(pkg) = ctx.project_path {
                    let src_dir = pkg.join(&asset.source_dir_rel);
                    if src_dir.is_dir() {
                        let tree = crate::graphics::collect_normalized_source_tree(&src_dir)
                            .map_err(ToolError::invalid)?;
                        let mut utf8_files = BTreeMap::new();
                        for (k, bytes) in tree {
                            if let Ok(s) = String::from_utf8(bytes) {
                                utf8_files.insert(k, s);
                            }
                        }
                        validate_composition_files(
                            asset.engine,
                            asset.source_format,
                            &utf8_files,
                            &asset.entry_file,
                            &asset.manifest,
                            asset.width,
                            asset.height,
                            asset.fps_num,
                            asset.fps_den,
                            asset.duration_ms,
                            ctx,
                        )?
                    } else {
                        crate::graphics::ValidationReport {
                            valid: true,
                            errors: Vec::new(),
                            warnings: Vec::new(),
                        }
                    }
                } else {
                    crate::graphics::ValidationReport {
                        valid: true,
                        errors: Vec::new(),
                        warnings: Vec::new(),
                    }
                }
            };
            return Ok((
                ToolOutcome {
                    payload: json!({
                        "revision": current_revision,
                        "validation": report,
                    }),
                    mutated: false,
                    undo_label: String::new(),
                },
                Vec::new(),
            ));
        }
        _ => {}
    }

    // Mutating actions enforce idempotencyKey and expectedRevision when invoked standalone.
    let idem_key = args
        .get("idempotencyKey")
        .and_then(Value::as_str)
        .map(str::to_string);
    if persist_immediately && let Some(ref key) = idem_key {
        if key.trim().is_empty() || key.len() > 128 || key.chars().any(char::is_control) {
            return Err(ToolError::invalid(
                "idempotencyKey must be 1–128 printable characters.",
            ));
        }
        if let Some(mut cached) = lookup_idempotency(doc, key) {
            if let Some(obj) = cached.as_object_mut() {
                obj.insert("deduplicated".into(), Value::Bool(true));
            }
            return Ok((
                ToolOutcome {
                    payload: cached,
                    mutated: false,
                    undo_label: String::new(),
                },
                Vec::new(),
            ));
        }
    }
    if persist_immediately
        && let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project revision is {current_revision}, expected {expected}. Read current state and retry."
        )));
    }

    let mut working = doc.clone();
    let mut deferred_ops: Vec<DeferredGraphicDiskOp> = Vec::new();
    let auto_render_draft = args["autoRenderDraft"].as_bool().unwrap_or(true);

    let (mut payload, undo_label, render_target_gid, staged_files_opt) = match action {
        "create_from_template" => {
            let tpl_id = args["templateId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Missing required `templateId` for `create_from_template`.")
                })?;
            let custom_name = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let inferred_pl_dur = infer_placement_duration_ms(args.get("placement"))?;
            let duration_opt = args["durationMs"].as_u64().or(inferred_pl_dur);
            let param_overrides = args.get("parameters").and_then(Value::as_object);
            let sources = working.project.sources().to_vec();

            let (asset, files) = instantiate_motion_template(
                tpl_id,
                custom_name,
                duration_opt,
                param_overrides,
                &sources,
                None,
            )
            .map_err(map_graphics_err)?;
            let gid = asset.id.clone();
            let src_rev = asset.source_revision;

            let mut placement_id_out = None;
            let mut resolved_range_out = None;
            if let Some(pl_val) = args.get("placement").filter(|v| !v.is_null()) {
                let (ovl, sfx_opt) =
                    build_placement_overlay(&working, &asset, pl_val, ctx.project_path)?;
                let win =
                    ovl.resolve_edited_window_ms(&working.project, &working.cuts, &working.words);
                placement_id_out = Some(ovl.id.clone());
                resolved_range_out = Some(json!([win.start_ms, win.end_ms]));
                working.project.media_overlays.push(ovl);
                if let Some(sfx) = sfx_opt {
                    working.project.audio_clips.push(sfx);
                }
            }
            working.project.graphic_assets.push(asset.clone());
            deferred_ops.push(DeferredGraphicDiskOp::WriteFiles {
                asset,
                files: files.clone(),
            });

            (
                json!({
                    "id": placement_id_out.clone().unwrap_or_else(|| gid.clone()),
                    "graphicId": gid,
                    "sourceRevision": src_rev,
                    "placementId": placement_id_out,
                    "resolvedTimelineRangeMs": resolved_range_out,
                    "validation": { "valid": true, "errors": [], "warnings": [] },
                    "renderStatus": "unrendered",
                    "cacheHit": false,
                    "jobId": Value::Null,
                    "previewFramesReady": false,
                }),
                "Add motion graphic".into(),
                auto_render_draft.then_some(gid),
                Some(files),
            )
        }
        "create_custom" => {
            let engine = parse_engine_id(args["engine"].as_str())?;
            let kind = parse_graphic_kind(args["kind"].as_str())?;
            let files = parse_source_files_map(args)?;
            let (source_format, entry_file) = infer_format_and_entry(engine, &files)?;
            let manifest =
                parse_or_extract_manifest(args, source_format, &files, &entry_file, &working)?;
            let width = args["width"].as_u64().unwrap_or(1080) as u32;
            let height = args["height"].as_u64().unwrap_or(1920) as u32;
            let inferred_pl_dur = infer_placement_duration_ms(args.get("placement"))?;
            let duration_ms = args["durationMs"]
                .as_u64()
                .or(inferred_pl_dur)
                .unwrap_or(3000);
            if !(MIN_GRAPHIC_DURATION_MS..=MAX_GRAPHIC_DURATION_MS).contains(&duration_ms) {
                return Err(ToolError::invalid(
                    "`durationMs` must be within 100..=60000 ms.",
                ));
            }
            let report = validate_composition_files(
                engine,
                source_format,
                &files,
                &entry_file,
                &manifest,
                width,
                height,
                30,
                1,
                duration_ms,
                ctx,
            )?;
            if !report.valid {
                let first_msg = report
                    .errors
                    .first()
                    .map(|e| format!("[{}] {}", e.code, e.message))
                    .unwrap_or_else(|| "Custom motion graphic failed validation.".into());
                return Err(ToolError::with_code("lint_failed", first_msg, false));
            }

            let approved_asset_refs: Vec<String> = args
                .get("approvedAssetIds")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();

            let mut font_families = Vec::new();
            for p in &manifest.parameters {
                if p.param_type == GraphicParameterType::Font
                    && let Some(raw_f) = p.value.as_str()
                    && let Some(bf) = find_bundled_font(raw_f)
                    && !font_families
                        .iter()
                        .any(|e: &String| e.eq_ignore_ascii_case(&bf.family))
                {
                    font_families.push(bf.family.clone());
                }
            }
            if font_families.is_empty() {
                font_families.push("Space Grotesk".into());
            }

            let gid = format!("gfx_{}", &Uuid::now_v7().simple().to_string()[..16]);
            let name = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Custom Motion Graphic")
                .to_owned();
            let alpha_mode = if kind == GraphicKind::FullFrameScene {
                AlphaChannelMode::Opaque
            } else {
                AlphaChannelMode::StraightAlpha
            };
            let frame_count = (((duration_ms as f64 / 1000.0) * 30.0).round() as u32).max(1);
            let asset = GraphicAsset {
                id: gid.clone(),
                name: name.clone(),
                kind,
                engine,
                engine_version: match engine {
                    GraphicsEngineId::UgliNative => env!("CARGO_PKG_VERSION").into(),
                    GraphicsEngineId::Hyperframes => {
                        crate::graphics::HYPERFRAMES_PINNED_VERSION.into()
                    }
                    _ => "1.0.0".into(),
                },
                source_format,
                source_dir_rel: format!("graphics/{gid}/src"),
                entry_file,
                template_id: None,
                manifest,
                approved_asset_refs,
                font_families,
                width,
                height,
                fps_num: 30,
                fps_den: 1,
                duration_ms,
                frame_count,
                alpha_mode,
                source_revision: 1,
                render_status: GraphicRenderState::Unrendered,
                draft_artifact: None,
                final_artifact: None,
                preview_frames_rel: Vec::new(),
                diagnostics: report.warnings.clone(),
            };

            let mut placement_id_out = None;
            let mut resolved_range_out = None;
            if let Some(pl_val) = args.get("placement").filter(|v| !v.is_null()) {
                let (ovl, sfx_opt) =
                    build_placement_overlay(&working, &asset, pl_val, ctx.project_path)?;
                let win =
                    ovl.resolve_edited_window_ms(&working.project, &working.cuts, &working.words);
                placement_id_out = Some(ovl.id.clone());
                resolved_range_out = Some(json!([win.start_ms, win.end_ms]));
                working.project.media_overlays.push(ovl);
                if let Some(sfx) = sfx_opt {
                    working.project.audio_clips.push(sfx);
                }
            }
            working.project.graphic_assets.push(asset.clone());
            deferred_ops.push(DeferredGraphicDiskOp::WriteFiles {
                asset,
                files: files.clone(),
            });

            (
                json!({
                    "id": placement_id_out.clone().unwrap_or_else(|| gid.clone()),
                    "graphicId": gid,
                    "sourceRevision": 1,
                    "placementId": placement_id_out,
                    "resolvedTimelineRangeMs": resolved_range_out,
                    "validation": report,
                    "renderStatus": "unrendered",
                    "cacheHit": false,
                    "jobId": Value::Null,
                    "previewFramesReady": false,
                }),
                "Create custom motion graphic".into(),
                auto_render_draft.then_some(gid),
                Some(files),
            )
        }
        "update_parameters" => {
            let gid = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Missing required `graphicId` for `update_parameters`.")
                })?;
            let patch = args
                .get("parameters")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ToolError::invalid(
                        "Missing required `parameters` object for `update_parameters`.",
                    )
                })?;
            let sources = working.project.sources().to_vec();
            let asset = working
                .project
                .graphic_assets
                .iter_mut()
                .find(|g| g.id == gid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
            let changed = asset
                .manifest
                .apply_parameter_patch(patch, &sources)
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            if let Some(dur) = args["durationMs"].as_u64() {
                if !(MIN_GRAPHIC_DURATION_MS..=MAX_GRAPHIC_DURATION_MS).contains(&dur) {
                    return Err(ToolError::invalid(
                        "`durationMs` must be within 100..=60000 ms.",
                    ));
                }
                asset.duration_ms = dur;
                asset.frame_count = asset.computed_frame_count();
            }
            for p in &asset.manifest.parameters {
                if p.param_type == GraphicParameterType::Font
                    && let Some(raw_f) = p.value.as_str()
                    && let Some(bf) = find_bundled_font(raw_f)
                    && !asset
                        .font_families
                        .iter()
                        .any(|f| f.eq_ignore_ascii_case(&bf.family))
                {
                    asset.font_families.push(bf.family.clone());
                }
            }
            let invalidated = changed || args.get("durationMs").is_some();
            if invalidated {
                asset.source_revision = asset.source_revision.saturating_add(1).max(1);
                asset.render_status = GraphicRenderState::Unrendered;
                asset.draft_artifact = None;
                asset.final_artifact = None;
            }
            let next_src_rev = asset.source_revision;
            let status_str = render_state_wire_str(&asset.render_status);
            let asset_snapshot = asset.clone();
            if invalidated {
                for ovl in &mut working.project.media_overlays {
                    if ovl.graphic_asset_id.as_deref() == Some(gid) {
                        ovl.asset_path.clear();
                    }
                }
            }
            deferred_ops.push(DeferredGraphicDiskOp::SyncTemplate {
                asset: asset_snapshot,
            });
            (
                json!({
                    "id": gid,
                    "graphicId": gid,
                    "sourceRevision": next_src_rev,
                    "changed": changed,
                    "renderStatus": status_str,
                }),
                "Update motion graphic style".into(),
                (auto_render_draft && changed).then(|| gid.to_owned()),
                None,
            )
        }
        "update_source" => {
            let gid = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Missing required `graphicId` for `update_source`.")
                })?;
            let files = parse_source_files_map(args)?;
            let existing = working
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == gid)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
            let (fmt, entry) = infer_format_and_entry(existing.engine, &files)?;
            let manifest = if args.get("manifest").is_some() {
                parse_or_extract_manifest(args, fmt, &files, &entry, &working)?
            } else if fmt == GraphicSourceFormat::HyperframesHtml
                && let Some(html) = files.get(&entry)
                && let Ok(parsed) = GraphicParameterManifest::from_hyperframes_html(html)
                && !parsed.parameters.is_empty()
            {
                parsed.validate(working.project.sources()).map_err(|e| {
                    ToolError::invalid(format!("Invalid composition variables: {e}"))
                })?;
                parsed
            } else {
                existing.manifest.clone()
            };
            let dur = args["durationMs"].as_u64().unwrap_or(existing.duration_ms);
            let report = validate_composition_files(
                existing.engine,
                fmt,
                &files,
                &entry,
                &manifest,
                existing.width,
                existing.height,
                existing.fps_num,
                existing.fps_den,
                dur,
                ctx,
            )?;
            if !report.valid {
                let first_msg = report
                    .errors
                    .first()
                    .map(|e| format!("[{}] {}", e.code, e.message))
                    .unwrap_or_else(|| "Updated graphic source failed validation.".into());
                return Err(ToolError::with_code("lint_failed", first_msg, false));
            }
            let asset = working
                .project
                .graphic_assets
                .iter_mut()
                .find(|g| g.id == gid)
                .unwrap();
            asset.source_format = fmt;
            asset.entry_file = entry;
            asset.manifest = manifest;
            asset.duration_ms = dur;
            asset.frame_count = asset.computed_frame_count();
            asset.template_id = None; // Custom source overrides built-in template provenance
            asset.source_revision = asset.source_revision.saturating_add(1).max(1);
            asset.render_status = GraphicRenderState::Unrendered;
            asset.draft_artifact = None;
            asset.final_artifact = None;
            asset.diagnostics = report.warnings.clone();
            let next_rev = asset.source_revision;
            let asset_snapshot = asset.clone();
            for ovl in &mut working.project.media_overlays {
                if ovl.graphic_asset_id.as_deref() == Some(gid) {
                    ovl.asset_path.clear();
                }
            }
            deferred_ops.push(DeferredGraphicDiskOp::WriteFiles {
                asset: asset_snapshot,
                files: files.clone(),
            });
            (
                json!({
                    "id": gid,
                    "graphicId": gid,
                    "sourceRevision": next_rev,
                    "validation": report,
                    "renderStatus": "unrendered",
                }),
                "Update motion graphic code".into(),
                auto_render_draft.then(|| gid.to_owned()),
                Some(files),
            )
        }
        "duplicate" => {
            let gid = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Missing required `graphicId` for `duplicate`.")
                })?;
            let orig = working
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == gid)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
            let new_gid = format!("gfx_{}", &Uuid::now_v7().simple().to_string()[..16]);
            let mut copy = orig.clone();
            copy.id = new_gid.clone();
            copy.name = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{} Copy", orig.name));
            copy.source_dir_rel = format!("graphics/{new_gid}/src");
            copy.source_revision = 1;

            if let Some(pkg) = ctx.project_path {
                let orig_src = pkg.join(&orig.source_dir_rel);
                if orig_src.is_dir()
                    && let Ok(tree) = crate::graphics::collect_normalized_source_tree(&orig_src)
                {
                    let mut utf8_files = BTreeMap::new();
                    for (k, bytes) in tree {
                        if let Ok(s) = String::from_utf8(bytes) {
                            utf8_files.insert(k, s);
                        }
                    }
                    if !utf8_files.is_empty() {
                        deferred_ops.push(DeferredGraphicDiskOp::WriteFiles {
                            asset: copy.clone(),
                            files: utf8_files,
                        });
                    }
                }
            } else if copy.template_id.is_some() {
                deferred_ops.push(DeferredGraphicDiskOp::SyncTemplate {
                    asset: copy.clone(),
                });
            }

            let mut placement_id_out = None;
            if let Some(pl_val) = args.get("placement").filter(|v| !v.is_null()) {
                let (ovl, sfx_opt) =
                    build_placement_overlay(&working, &copy, pl_val, ctx.project_path)?;
                placement_id_out = Some(ovl.id.clone());
                working.project.media_overlays.push(ovl);
                if let Some(sfx) = sfx_opt {
                    working.project.audio_clips.push(sfx);
                }
            }
            working.project.graphic_assets.push(copy);
            (
                json!({
                    "id": new_gid,
                    "graphicId": new_gid,
                    "duplicatedFrom": gid,
                    "placementId": placement_id_out,
                }),
                "Duplicate motion graphic".into(),
                None,
                None,
            )
        }
        "insert" => {
            let gid = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `graphicId` for `insert`."))?;
            let asset = working
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == gid)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
            let pl_val = args.get("placement").cloned().unwrap_or_else(|| json!({}));
            let (ovl, sfx_opt) =
                build_placement_overlay(&working, &asset, &pl_val, ctx.project_path)?;
            let win = ovl.resolve_edited_window_ms(&working.project, &working.cuts, &working.words);
            let pid = ovl.id.clone();
            working.project.media_overlays.push(ovl);
            if let Some(sfx) = sfx_opt {
                working.project.audio_clips.push(sfx);
            }
            (
                json!({
                    "id": pid,
                    "placementId": pid,
                    "graphicId": gid,
                    "resolvedTimelineRangeMs": [win.start_ms, win.end_ms],
                    "cacheHit": matches!(asset.render_status, GraphicRenderState::DraftReady | GraphicRenderState::FinalReady),
                }),
                "Place motion graphic on timeline".into(),
                None,
                None,
            )
        }
        "replace" => {
            let pid = args["placementId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Missing required `placementId` for `replace`.")
                })?;
            let (target_gid, created_files) = if let Some(existing_gid) = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !working
                    .project
                    .graphic_assets
                    .iter()
                    .any(|g| g.id == existing_gid)
                {
                    return Err(ToolError::not_found(format!(
                        "Unknown graphicId `{existing_gid}`."
                    )));
                }
                (existing_gid.to_owned(), None)
            } else if let Some(tpl_id) = args["templateId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let sources = working.project.sources().to_vec();
                let (asset, files) = instantiate_motion_template(
                    tpl_id,
                    args["name"].as_str(),
                    args["durationMs"].as_u64(),
                    args.get("parameters").and_then(Value::as_object),
                    &sources,
                    None,
                )
                .map_err(map_graphics_err)?;
                let gid = asset.id.clone();
                working.project.graphic_assets.push(asset.clone());
                deferred_ops.push(DeferredGraphicDiskOp::WriteFiles {
                    asset,
                    files: files.clone(),
                });
                (gid, Some(files))
            } else {
                return Err(ToolError::invalid(
                    "Provide either `graphicId` or `templateId` for `replace`.",
                ));
            };
            let asset = working
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == target_gid)
                .cloned()
                .unwrap();
            let ovl = working
                .project
                .media_overlays
                .iter_mut()
                .find(|o| o.id == pid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown placementId `{pid}`.")))?;
            ovl.graphic_asset_id = Some(target_gid.clone());
            ovl.asset_path = resolve_overlay_artifact_path(&asset, ctx.project_path);
            ovl.end_flicks = ovl.start_flicks
                + (((asset.duration_ms as f64 / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64)
                    .max(FLICKS_PER_SECOND / 10);
            let render_gid =
                (auto_render_draft && created_files.is_some()).then(|| target_gid.clone());
            (
                json!({
                    "id": pid,
                    "placementId": pid,
                    "graphicId": target_gid,
                }),
                "Replace motion graphic".into(),
                render_gid,
                created_files,
            )
        }
        "update_placement" => {
            let pid = args["placementId"]
                .as_str()
                .or_else(|| args["graphicId"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Missing required `placementId` for `update_placement`.")
                })?;
            let pl_val = args
                .get("placement")
                .ok_or_else(|| ToolError::invalid("Missing `placement` patch object."))?;
            let parsed_anchor = if pl_val.get("anchor").is_some_and(|v| !v.is_null()) {
                Some(parse_graphic_anchor(&working, pl_val.get("anchor"))?)
            } else if let Some(s_ms) = pl_val.get("startMs").and_then(Value::as_f64) {
                if pl_val.get("clock").and_then(Value::as_str) == Some("source") {
                    let sid = working
                        .project
                        .sources()
                        .first()
                        .map(|s| s.id.as_uuid().to_string())
                        .ok_or_else(|| {
                            ToolError::invalid(
                                "`clock: \"source\"` placement requires a project source.",
                            )
                        })?;
                    Some(GraphicAnchor::SourceTime {
                        source_id: sid,
                        source_ms: s_ms.max(0.0).round() as u64,
                        offset_ms: 0,
                    })
                } else {
                    Some(GraphicAnchor::EditedTime {
                        start_ms: Some(s_ms.max(0.0).round() as u64),
                    })
                }
            } else {
                None
            };
            let inferred_dur_patch = infer_placement_duration_ms(Some(pl_val))?;
            let mut extend_asset_dur: Option<(String, u64)> = None;
            let updated_pid = {
                let ovl = working
                    .project
                    .media_overlays
                    .iter_mut()
                    .find(|o| o.id == pid || o.graphic_asset_id.as_deref() == Some(pid))
                    .ok_or_else(|| {
                        ToolError::not_found(format!("Unknown motion graphic placement `{pid}`."))
                    })?;
                if let Some(a) = parsed_anchor {
                    ovl.anchor = a;
                }
                if let Some(x) = pl_val["xNorm"].as_f64() {
                    ovl.x = (x - 0.5).clamp(-0.5, 1.0);
                }
                if let Some(y) = pl_val["yNorm"].as_f64() {
                    ovl.y = (y - 0.5).clamp(-0.5, 1.0);
                }
                if let Some(sc) = pl_val["scale"].as_f64() {
                    ovl.scale = sc;
                }
                if let Some(rot) = pl_val["rotationDeg"].as_f64() {
                    ovl.rotation_deg = rot;
                }
                if let Some(op) = pl_val["opacity"].as_f64() {
                    ovl.opacity = op;
                }
                if let Some(zi) = pl_val["zIndex"].as_i64() {
                    ovl.z_index = zi as i32;
                }
                if let Some(bs) = pl_val["behindSubject"].as_bool() {
                    ovl.behind_subject = bs;
                }
                if let Some(in_ms) = pl_val["sourceInMs"].as_u64() {
                    ovl.source_in_ms = in_ms;
                }
                if let Some(out_field) = pl_val.get("sourceOutMs") {
                    ovl.source_out_ms = out_field.as_u64();
                }
                if let Some(dur_ms) = inferred_dur_patch {
                    if !(MIN_GRAPHIC_DURATION_MS..=MAX_GRAPHIC_DURATION_MS).contains(&dur_ms) {
                        return Err(ToolError::invalid(
                            "`placement.durationMs` must be within 100..=60000 ms.",
                        ));
                    }
                    if pl_val.get("sourceOutMs").is_none() {
                        ovl.source_out_ms = Some(ovl.source_in_ms.saturating_add(dur_ms));
                    }
                    let dur_flicks = (((dur_ms as f64 / 1000.0) * FLICKS_PER_SECOND as f64).round()
                        as i64)
                        .max(FLICKS_PER_SECOND / 10);
                    ovl.end_flicks = ovl.start_flicks + dur_flicks;
                    if let Some(ref gid) = ovl.graphic_asset_id {
                        extend_asset_dur =
                            Some((gid.clone(), ovl.source_in_ms.saturating_add(dur_ms)));
                    }
                }
                ovl.id.clone()
            };
            if let Some((gid, needed_dur_ms)) = extend_asset_dur
                && let Some(asset) = working
                    .project
                    .graphic_assets
                    .iter_mut()
                    .find(|g| g.id == gid)
                && needed_dur_ms > asset.duration_ms
            {
                asset.duration_ms = needed_dur_ms.min(MAX_GRAPHIC_DURATION_MS);
                asset.frame_count = asset.computed_frame_count();
            }
            let ovl_snapshot = working
                .project
                .media_overlays
                .iter()
                .find(|o| o.id == updated_pid)
                .cloned()
                .ok_or_else(|| ToolError::not_found("Placement missing after update."))?;
            let win = ovl_snapshot.resolve_edited_window_ms(
                &working.project,
                &working.cuts,
                &working.words,
            );
            (
                json!({
                    "id": updated_pid,
                    "placementId": updated_pid,
                    "resolvedTimelineRangeMs": [win.start_ms, win.end_ms],
                }),
                "Adjust motion graphic placement".into(),
                None,
                None,
            )
        }
        "delete" => {
            let pid_opt = args["placementId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let gid_opt = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(pid) = pid_opt {
                let before_len = working.project.media_overlays.len();
                working.project.media_overlays.retain(|o| o.id != pid);
                if working.project.media_overlays.len() == before_len {
                    return Err(ToolError::not_found(format!(
                        "Unknown motion graphic placement `{pid}`."
                    )));
                }
                (
                    json!({ "deletedPlacementId": pid }),
                    "Remove motion graphic from timeline".into(),
                    None,
                    None,
                )
            } else if let Some(gid) = gid_opt {
                let before_ovl = working.project.media_overlays.len();
                working
                    .project
                    .media_overlays
                    .retain(|o| o.graphic_asset_id.as_deref() != Some(gid) && o.id != gid);
                let before_gfx = working.project.graphic_assets.len();
                working.project.graphic_assets.retain(|g| g.id != gid);
                if working.project.media_overlays.len() == before_ovl
                    && working.project.graphic_assets.len() == before_gfx
                {
                    return Err(ToolError::not_found(format!(
                        "Unknown motion graphic `{gid}`."
                    )));
                }
                (
                    json!({ "deletedGraphicId": gid }),
                    "Delete motion graphic".into(),
                    None,
                    None,
                )
            } else {
                return Err(ToolError::invalid(
                    "Provide `placementId` or `graphicId` for `delete`.",
                ));
            }
        }
        other => {
            return Err(ToolError::invalid(format!(
                "Unsupported `manage_motion_graphics` action `{other}`."
            )));
        }
    };

    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Invalid motion graphic state: {e}")))?;

    let mutated = working.project != doc.project;
    if persist_immediately {
        commit_deferred_graphic_disk_ops(&deferred_ops, ctx.project_path)?;
        deferred_ops.clear();
        if let Some(ref rgid) = render_target_gid {
            let draft_out = try_auto_render_draft_inline(
                &mut working,
                rgid,
                staged_files_opt.as_ref(),
                6_000,
                ctx,
            );
            let mut actual_status = working
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == *rgid)
                .map(|g| render_state_wire_str(&g.render_status))
                .unwrap_or("unrendered");
            if actual_status == "unrendered" && draft_out.error_code.is_some() {
                actual_status = "failed";
            }
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("renderStatus".into(), json!(actual_status));
                obj.insert("cacheHit".into(), json!(draft_out.cache_hit));
                obj.insert("jobId".into(), json!(draft_out.job_id));
                obj.insert("previewFramesReady".into(), json!(draft_out.ready));
                if let Some(code) = draft_out.error_code {
                    obj.insert("errorCode".into(), json!(code));
                }
                if let Some(msg) = draft_out.error_message {
                    obj.insert("errorMessage".into(), json!(msg));
                }
                if !draft_out.diagnostics.is_empty() {
                    obj.insert("renderDiagnostics".into(), json!(draft_out.diagnostics));
                }
            }
        }
    }

    let next_rev = if mutated {
        current_revision + 1
    } else {
        current_revision
    };
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("revision".into(), json!(next_rev));
        obj.insert("undoLabel".into(), json!(undo_label));
    }
    if persist_immediately && let Some(ref key) = idem_key {
        record_idempotency(&mut working, key, next_rev, &payload);
    }
    *doc = working;

    Ok((
        ToolOutcome {
            payload,
            mutated,
            undo_label,
        },
        deferred_ops,
    ))
}

fn infer_format_and_entry(
    engine: GraphicsEngineId,
    files: &BTreeMap<String, String>,
) -> ToolResult<(GraphicSourceFormat, String)> {
    match engine {
        GraphicsEngineId::Hyperframes => {
            if files.contains_key("index.html") {
                Ok((GraphicSourceFormat::HyperframesHtml, "index.html".into()))
            } else if let Some(first_html) = files.keys().find(|k| k.ends_with(".html")) {
                Ok((GraphicSourceFormat::HyperframesHtml, first_html.clone()))
            } else {
                Err(ToolError::invalid(
                    "HyperFrames compositions require an `index.html` entry file.",
                ))
            }
        }
        GraphicsEngineId::UgliNative => {
            if let Some(svg) = files.keys().find(|k| k.ends_with(".svg")) {
                Ok((GraphicSourceFormat::Svg, svg.clone()))
            } else if files.contains_key("scene.json") {
                Ok((GraphicSourceFormat::MotionSceneJson, "scene.json".into()))
            } else if let Some(js) = files.keys().find(|k| k.ends_with(".json")) {
                Ok((GraphicSourceFormat::MotionSceneJson, js.clone()))
            } else {
                Err(ToolError::invalid(
                    "Native graphics require a `scene.json` (MotionScene) or `.svg` entry file.",
                ))
            }
        }
        GraphicsEngineId::RemotionByo => {
            let entry = files
                .keys()
                .find(|k| k.ends_with(".tsx") || k.ends_with(".ts"))
                .cloned()
                .ok_or_else(|| ToolError::invalid("Remotion BYO requires a `.tsx` entry file."))?;
            Ok((GraphicSourceFormat::RemotionTsx, entry))
        }
        GraphicsEngineId::ManimByo => {
            let entry = files
                .keys()
                .find(|k| k.ends_with(".py"))
                .cloned()
                .ok_or_else(|| ToolError::invalid("Manim BYO requires a `.py` entry file."))?;
            Ok((GraphicSourceFormat::ManimPy, entry))
        }
    }
}

fn parse_or_extract_manifest(
    args: &Value,
    fmt: GraphicSourceFormat,
    files: &BTreeMap<String, String>,
    entry_file: &str,
    doc: &Document,
) -> ToolResult<GraphicParameterManifest> {
    if let Some(m_val) = args.get("manifest").filter(|v| !v.is_null()) {
        let parsed: GraphicParameterManifest = if m_val.get("parameters").is_some() {
            serde_json::from_value(m_val.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid `manifest`: {e}")))?
        } else if let Some(arr) = m_val.as_array() {
            let specs: Vec<GraphicParameterSpec> =
                serde_json::from_value(Value::Array(arr.clone()))
                    .map_err(|e| ToolError::invalid(format!("Invalid `manifest` array: {e}")))?;
            GraphicParameterManifest {
                schema_version: 1,
                parameters: specs,
            }
        } else {
            serde_json::from_value(m_val.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid `manifest`: {e}")))?
        };
        parsed
            .validate(doc.project.sources())
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        return Ok(parsed);
    }
    if fmt == GraphicSourceFormat::HyperframesHtml
        && let Some(html) = files.get(entry_file)
    {
        let extracted = GraphicParameterManifest::from_hyperframes_html(html)
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        if !extracted.parameters.is_empty() {
            extracted
                .validate(doc.project.sources())
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            return Ok(extracted);
        }
    }
    Ok(GraphicParameterManifest::default())
}

fn format_job_snapshot(snap: &GraphicsJobSnapshot) -> Value {
    let diags: Vec<Value> = snap
        .diagnostics
        .iter()
        .map(|d| {
            json!({
                "severity": d.severity,
                "code": d.code,
                "message": super::security::fence_untrusted_text(&d.message),
                "line": d.line,
                "timestampS": d.timestamp_s,
            })
        })
        .collect();
    let artifact_val = snap.artifact.as_ref().map(|a| {
        let fps = a.fps_num.checked_div(a.fps_den).map_or(30, |v| v.max(1));
        json!({
            "format": a.format.as_str(),
            "width": a.width,
            "height": a.height,
            "fps": fps,
            "frameCount": a.frame_count,
            "alphaVerified": a.has_straight_alpha,
        })
    });
    json!({
        "jobId": snap.job_id,
        "graphicId": snap.graphic_id,
        "targetSourceRevision": snap.target_source_revision,
        "quality": snap.quality,
        "state": snap.state,
        "progressPct": snap.progress_pct,
        "cacheHit": snap.cache_hit,
        "renderDurationMs": snap.render_duration_ms,
        "artifact": artifact_val,
        "errorCode": snap.error_code,
        "errorMessage": snap.error_message.as_deref().map(super::security::fence_untrusted_text),
        "diagnostics": diags,
    })
}

fn execute_render_graphics_job(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let action = args["action"]
        .as_str()
        .map(str::trim)
        .ok_or_else(|| ToolError::invalid("Missing required `action`."))?;
    let quality = match args["quality"].as_str().unwrap_or("draft") {
        "final" => RenderQualityTier::Final,
        _ => RenderQualityTier::Draft,
    };
    let wait_ms = args["waitUpToMs"].as_u64().unwrap_or(5_000).min(10_000);
    let mgr = shared_job_manager(ctx)?;

    match action {
        "start" => {
            let gid = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `graphicId` for `start`."))?;
            let asset = doc
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == gid)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
            if asset.engine == GraphicsEngineId::Hyperframes
                && let Ok(media_tools) = super::delivery::locate_media_tools(ctx)
            {
                let hf = HyperFramesCliAdapter::new(media_tools, None);
                if let EngineStatus::MissingRuntimePack { setup_hint } = hf.detect_availability() {
                    if crate::graphics::installer::remote_pack_auto_download_enabled() {
                        crate::graphics::installer::install_graphics_runtime_from_remote(
                            None, None, None,
                        )
                        .map_err(|err| {
                            ToolError::with_code(
                                "engine_not_installed",
                                format!(
                                    "Automatic Ugli Core Graphics Runtime download failed: {err}. {setup_hint}"
                                ),
                                true,
                            )
                        })?;
                    } else {
                        return Err(ToolError::with_code(
                            "engine_not_installed",
                            setup_hint,
                            false,
                        ));
                    }
                }
            }

            let (src_dir, cleanup_dir) =
                stage_or_locate_asset_src_dir(&asset, None, ctx.project_path)?;
            let approved = resolve_approved_assets_map(doc, &asset, ctx.project_path);
            let job_id = match mgr.enqueue_render(
                &asset,
                src_dir,
                approved,
                ctx.project_path.map(Path::to_path_buf),
                quality,
            ) {
                Ok(id) => id,
                Err(e) => {
                    if let Some(tmp) = cleanup_dir {
                        let _ = fs::remove_dir_all(tmp);
                    }
                    return Err(map_graphics_err(e));
                }
            };

            let before = doc.clone();
            let snap = if wait_ms > 0 {
                mgr.wait_for_job(&job_id, Duration::from_millis(wait_ms))
            } else {
                mgr.job_status(&job_id)
            }
            .ok_or_else(|| ToolError::internal("Render job disappeared unexpectedly."))?;

            if snap.state.is_terminal() {
                let _ = mgr.commit_job_to_document(doc, &job_id, ctx.project_path);
                if let Some(tmp) = cleanup_dir {
                    let _ = fs::remove_dir_all(tmp);
                }
            }
            let mutated = doc.project != before.project;
            let mut payload = format_job_snapshot(&snap);
            if let Some(obj) = payload.as_object_mut() {
                obj.insert(
                    "revision".into(),
                    json!(if mutated {
                        current_revision + 1
                    } else {
                        current_revision
                    }),
                );
            }
            Ok(ToolOutcome {
                payload,
                mutated,
                undo_label: "Render motion graphic".into(),
            })
        }
        "status" => {
            let job_id = args["jobId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `jobId` for `status`."))?;
            let wait_poll = args["waitUpToMs"].as_u64().unwrap_or(0).min(10_000);
            let snap = if wait_poll > 0 {
                mgr.wait_for_job(job_id, Duration::from_millis(wait_poll))
            } else {
                mgr.job_status(job_id)
            }
            .ok_or_else(|| ToolError::not_found(format!("Unknown graphics jobId `{job_id}`.")))?;
            let before = doc.clone();
            if snap.state.is_terminal() {
                let _ = mgr.commit_job_to_document(doc, job_id, ctx.project_path);
            }
            let mutated = doc.project != before.project;
            let mut payload = format_job_snapshot(&snap);
            if let Some(obj) = payload.as_object_mut() {
                obj.insert(
                    "revision".into(),
                    json!(if mutated {
                        current_revision + 1
                    } else {
                        current_revision
                    }),
                );
            }
            Ok(ToolOutcome {
                payload,
                mutated,
                undo_label: "Commit rendered motion graphic".into(),
            })
        }
        "cancel" => {
            let job_id = args["jobId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `jobId` for `cancel`."))?;
            let cancelled = mgr.cancel_job(job_id);
            Ok(ToolOutcome {
                payload: json!({
                    "jobId": job_id,
                    "cancelled": cancelled,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "diagnostics" => {
            if let Some(job_id) = args["jobId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let snap = mgr.job_status(job_id).ok_or_else(|| {
                    ToolError::not_found(format!("Unknown graphics jobId `{job_id}`."))
                })?;
                return Ok(ToolOutcome {
                    payload: format_job_snapshot(&snap),
                    mutated: false,
                    undo_label: String::new(),
                });
            }
            let gid = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Provide `jobId` or `graphicId` for `diagnostics`.")
                })?;
            let asset = doc
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == gid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
            let diags: Vec<Value> = asset
                .diagnostics
                .iter()
                .map(|d| {
                    json!({
                        "severity": d.severity,
                        "code": d.code,
                        "message": super::security::fence_untrusted_text(&d.message),
                        "line": d.line,
                        "timestampS": d.timestamp_s,
                    })
                })
                .collect();
            Ok(ToolOutcome {
                payload: json!({
                    "graphicId": gid,
                    "renderStatus": asset.render_status,
                    "diagnostics": diags,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "render_all_stale" => {
            let before = doc.clone();
            let stale_ids: Vec<String> = doc
                .project
                .graphic_assets
                .iter()
                .filter(|g| match quality {
                    RenderQualityTier::Draft => g
                        .draft_artifact
                        .as_ref()
                        .is_none_or(|a| a.source_revision != g.source_revision),
                    RenderQualityTier::Final => g
                        .final_artifact
                        .as_ref()
                        .is_none_or(|a| a.source_revision != g.source_revision),
                })
                .map(|g| g.id.clone())
                .collect();
            let mut results = Vec::new();
            for gid in stale_ids {
                let sub = execute_render_graphics_job(
                    doc,
                    current_revision,
                    &json!({
                        "action": "start",
                        "graphicId": gid,
                        "quality": quality.as_str(),
                        "waitUpToMs": wait_ms,
                    }),
                    ctx,
                );
                match sub {
                    Ok(out) => results.push(out.payload),
                    Err(e) => results.push(json!({
                        "graphicId": gid,
                        "errorCode": e.code,
                        "errorMessage": e.message,
                    })),
                }
            }
            let mutated = doc.project != before.project;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": if mutated { current_revision + 1 } else { current_revision },
                    "renderedCount": results.len(),
                    "jobs": results,
                }),
                mutated,
                undo_label: "Render stale motion graphics".into(),
            })
        }
        other => Err(ToolError::invalid(format!(
            "Unsupported `render_graphics_job` action `{other}`."
        ))),
    }
}

fn map_catalog_domain(raw: Option<&str>) -> ToolResult<Option<CreativeAssetType>> {
    match raw.unwrap_or("all").trim() {
        "all" | "" => Ok(None),
        "sfx" => Ok(Some(CreativeAssetType::Sfx)),
        "music" => Ok(Some(CreativeAssetType::Music)),
        "font" | "fonts" => Ok(Some(CreativeAssetType::Font)),
        "text_style" | "text_styles" => Ok(Some(CreativeAssetType::TextStyle)),
        "text_anim" | "text_animations" => Ok(Some(CreativeAssetType::TextAnim)),
        "caption_style" | "caption_styles" => Ok(Some(CreativeAssetType::CaptionStyle)),
        "motion_template" | "motion_templates" => Ok(Some(CreativeAssetType::MotionTemplate)),
        "vector_anim" | "vector_animations" => Ok(Some(CreativeAssetType::VectorAnim)),
        "icon" | "icons" => Ok(Some(CreativeAssetType::Icon)),
        "video_effect" | "video_effects" => Ok(Some(CreativeAssetType::VideoEffect)),
        "style_pack" | "style_packs" => Ok(Some(CreativeAssetType::StylePack)),
        other => Err(ToolError::invalid(format!(
            "Unknown creative catalog domain `{other}`."
        ))),
    }
}

fn execute_search_creative_catalog(args: &Value, ctx: &ToolContext<'_>) -> ToolResult<ToolOutcome> {
    let raw_domain = args["domain"].as_str().unwrap_or("all").trim();
    if raw_domain == "graphics_engines" {
        let hf_status = match super::delivery::locate_media_tools(ctx) {
            Ok(media_tools) => HyperFramesCliAdapter::new(media_tools, None).detect_availability(),
            Err(_) => EngineStatus::Misconfigured {
                detail: "Bundled FFmpeg media tools not found.".into(),
            },
        };
        let sandbox = cached_sandbox_capability();
        let hf_state_str = match &hf_status {
            EngineStatus::Installed { .. } => "ready",
            EngineStatus::MissingRuntimePack { .. } => "not_installed",
            EngineStatus::Misconfigured { .. } => "misconfigured",
        };
        return Ok(ToolOutcome {
            payload: json!({
                "domain": "graphics_engines",
                "engines": [
                    {
                        "id": "ugli_native",
                        "tier": 0,
                        "status": "ready",
                        "version": env!("CARGO_PKG_VERSION"),
                        "formats": ["motion_scene_json", "svg", "lottie_vector"],
                        "requiresExternalRuntime": false,
                    },
                    {
                        "id": "hyperframes",
                        "tier": 1,
                        "status": hf_state_str,
                        "detail": hf_status,
                        "pinnedVersion": crate::graphics::HYPERFRAMES_PINNED_VERSION,
                        "formats": ["hyperframes_html"],
                        "requiresExternalRuntime": true,
                    }
                ],
                "sandbox": sandbox,
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    let catalog =
        CreativeCatalog::open_default().map_err(|e| ToolError::internal(e.to_string()))?;

    // Exact single-asset lookup (`assetId` or `templateId`) returns full `typeMeta` + `paramsSchema`.
    if let Some(lookup_id) = args["assetId"]
        .as_str()
        .or_else(|| args["templateId"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(tpl) = find_builtin_motion_template(lookup_id) {
            return Ok(ToolOutcome {
                payload: json!({
                    "asset": {
                        "id": tpl.id,
                        "type": "motion_template",
                        "name": tpl.name,
                        "engine": tpl.engine,
                        "category": tpl.category,
                        "description": tpl.description,
                        "defaultDurationMs": tpl.default_duration_ms,
                        "width": tpl.width,
                        "height": tpl.height,
                        "license": tpl.license,
                        "manifest": tpl.manifest,
                    }
                }),
                mutated: false,
                undo_label: String::new(),
            });
        }
        let rec = catalog
            .get_asset(lookup_id)
            .map_err(|e| ToolError::internal(e.to_string()))?
            .ok_or_else(|| {
                ToolError::not_found(format!("Unknown creative catalog asset `{lookup_id}`."))
            })?;
        let is_user_custom =
            rec.install_status == crate::catalog::schema::InstallStatus::UserCustom;
        let name = if is_user_custom {
            super::security::fence_untrusted_text(&rec.name)
        } else {
            rec.name.clone()
        };
        let desc = if is_user_custom {
            super::security::fence_untrusted_text(&rec.description)
        } else {
            rec.description.clone()
        };
        let cat = if is_user_custom {
            super::security::fence_untrusted_text(&rec.category)
        } else {
            rec.category.clone()
        };
        return Ok(ToolOutcome {
            payload: json!({
                "asset": {
                    "id": rec.id,
                    "type": rec.asset_type.as_str(),
                    "name": name,
                    "category": cat,
                    "description": desc,
                    "rendererTier": rec.renderer_tier.as_str(),
                    "durationMs": rec.duration_ms,
                    "license": rec.license,
                    "installStatus": rec.install_status.as_str(),
                    "paramsSchema": rec.params_schema,
                    "typeMeta": rec.type_meta,
                }
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    let domain = map_catalog_domain(Some(raw_domain))?;
    let limit = args["limit"].as_u64().unwrap_or(8).clamp(1, 25) as usize;
    let query_opt = args["query"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let cat_opt = args["category"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let hits = catalog
        .search(&CatalogQuery {
            domain,
            query: query_opt,
            category: cat_opt,
            limit: Some(limit),
        })
        .map_err(|e| ToolError::internal(e.to_string()))?;

    let items: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            let is_user_custom = h.asset_type == CreativeAssetType::StylePack
                && !crate::catalog::style_packs::is_builtin_style_pack_slug(&h.id);
            let mut item = Map::new();
            item.insert("id".into(), json!(h.id));
            item.insert("type".into(), json!(h.asset_type.as_str()));
            item.insert(
                "name".into(),
                json!(if is_user_custom {
                    super::security::fence_untrusted_text(&h.name)
                } else {
                    h.name
                }),
            );
            item.insert(
                "category".into(),
                json!(if is_user_custom {
                    super::security::fence_untrusted_text(&h.category)
                } else {
                    h.category
                }),
            );
            item.insert(
                "summary".into(),
                json!(if is_user_custom {
                    super::security::fence_untrusted_text(&h.summary)
                } else {
                    h.summary
                }),
            );
            item.insert("license".into(), json!(h.license));
            if let Some(dur) = h.duration_ms {
                item.insert("durationMs".into(), json!(dur));
            }
            if let Some(sync_at_sec) = h.sync_at_sec {
                item.insert("syncAtSec".into(), json!(sync_at_sec));
            }
            if let Some(meets) = h.meets {
                item.insert("meets".into(), json!(meets));
            }
            if let Some(under_vo_db) = h.under_vo_db {
                item.insert("underVoDb".into(), json!(under_vo_db));
            }
            if let Some(bpm) = h.bpm {
                item.insert("bpm".into(), json!(bpm));
            }
            Value::Object(item)
        })
        .collect();

    Ok(ToolOutcome {
        payload: json!({
            "domain": raw_domain,
            "count": items.len(),
            "items": items,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn render_checkerboard_tile(fg_rgba: &[u8], w: u32, h: u32, tile_w: u32) -> RgbaImage {
    let raw_img = RgbaImage::from_raw(w, h, fg_rgba.to_vec())
        .unwrap_or_else(|| RgbaImage::new(w.max(1), h.max(1)));
    let tile_h = ((f64::from(h) / f64::from(w.max(1))) * f64::from(tile_w))
        .round()
        .max(1.0) as u32;
    let resized = imageops::resize(&raw_img, tile_w, tile_h, imageops::FilterType::Triangle);
    let mut out = RgbaImage::new(tile_w, tile_h);
    let cell = 12u32;
    for (x, y, px) in out.enumerate_pixels_mut() {
        let dark = ((x / cell) + (y / cell)).is_multiple_of(2);
        let bg: u8 = if dark { 24 } else { 42 };
        let fg = resized.get_pixel(x, y);
        let a = u32::from(fg[3]);
        let inv_a = 255 - a;
        let r = ((u32::from(fg[0]) * a + u32::from(bg) * inv_a + 127) / 255) as u8;
        let g = ((u32::from(fg[1]) * a + u32::from(bg) * inv_a + 127) / 255) as u8;
        let b = ((u32::from(fg[2]) * a + u32::from(bg) * inv_a + 127) / 255) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    out
}

fn execute_inspect_graphic_visuals(
    doc: &Document,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let mode = args["mode"]
        .as_str()
        .map(str::trim)
        .ok_or_else(|| ToolError::invalid("Missing required `mode`."))?;

    match mode {
        "graphic_frames" => {
            let gid = args["graphicId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::invalid("Missing required `graphicId` for `graphic_frames`.")
                })?;
            let asset = doc
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == gid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown graphicId `{gid}`.")))?;
            let pcts: Vec<f64> = args
                .get("timestampsPct")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_f64)
                        .map(|v| v.clamp(0.0, 1.0))
                        .collect()
                })
                .filter(|v: &Vec<f64>| !v.is_empty())
                .unwrap_or_else(|| vec![0.10, 0.50, 0.85]);

            let tile_w = 240u32;
            let mut tiles: Vec<RgbaImage> = Vec::new();

            // Prefer pre-extracted 10%/50%/85% QA stills on disk when available.
            if let Some(pkg) = ctx.project_path
                && !asset.preview_frames_rel.is_empty()
            {
                for rel in &asset.preview_frames_rel {
                    let p = pkg.join(rel);
                    if let Ok(img) = image::open(&p) {
                        let rgba = img.to_rgba8();
                        tiles.push(render_checkerboard_tile(
                            rgba.as_raw(),
                            rgba.width(),
                            rgba.height(),
                            tile_w,
                        ));
                    }
                }
            }

            // Fallback for Tier 0 Native graphics (`MotionSceneJson` / `Svg`): rasterize exact pct timestamps in pure Rust!
            if tiles.is_empty() && asset.engine == GraphicsEngineId::UgliNative {
                let (src_dir, cleanup_dir) =
                    stage_or_locate_asset_src_dir(asset, None, ctx.project_path)?;
                let entry_text = fs::read_to_string(src_dir.join(&asset.entry_file))
                    .map_err(|e| ToolError::internal(e.to_string()))?;
                if let Some(tmp) = cleanup_dir {
                    let _ = fs::remove_dir_all(tmp);
                }
                let rw = 270u32;
                let rh = ((f64::from(asset.height) / f64::from(asset.width.max(1))) * f64::from(rw))
                    .round()
                    .max(64.0) as u32;
                match asset.source_format {
                    GraphicSourceFormat::Svg => {
                        let frame = render_svg_rgba(&entry_text, Some(rw), Some(rh))
                            .map_err(ToolError::internal)?;
                        for _ in &pcts {
                            tiles.push(render_checkerboard_tile(
                                &frame.straight_rgba,
                                frame.width,
                                frame.height,
                                tile_w,
                            ));
                        }
                    }
                    GraphicSourceFormat::MotionSceneJson => {
                        let scene_src = if let Some(ref tid) = asset.template_id
                            && tid.starts_with("native.")
                            && let Ok(rebuilt) = crate::graphics::build_native_template_scene_json(
                                tid,
                                &asset.manifest,
                                asset.duration_ms,
                            ) {
                            rebuilt
                        } else {
                            entry_text
                        };
                        let scene: Scene = serde_json::from_str(&scene_src)
                            .or_else(|_| {
                                serde_json::from_str::<ClipAnimation>(&scene_src).map(|a| a.scene)
                            })
                            .map_err(|e| {
                                ToolError::invalid(format!("Invalid MotionScene JSON: {e}"))
                            })?;
                        let sid = SourceId::new();
                        let dur_flicks = (((asset.duration_ms as f64) / 1000.0)
                            * FLICKS_PER_SECOND as f64)
                            .round() as i64;
                        let anim = ClipAnimation {
                            id: Some(asset.id.clone()),
                            label: None,
                            scope: ClipScope {
                                source: sid,
                                start: 0,
                                end: dur_flicks.max(FLICKS_PER_SECOND / 10),
                            },
                            scene,
                            reference: None,
                            image: None,
                            behind_subject: false,
                            events_ms: BTreeMap::new(),
                        };
                        let mut font_sys =
                            build_isolated_font_system(None, &[]).map_err(ToolError::internal)?;
                        let mut swash = SwashCache::new();
                        for pct in &pcts {
                            let t_flicks =
                                ((dur_flicks as f64) * pct.clamp(0.0, 0.99)).round() as i64;
                            let frame = render_motion_frame_rgba(
                                &mut font_sys,
                                &mut swash,
                                rw,
                                rh,
                                std::slice::from_ref(&anim),
                                sid,
                                t_flicks,
                                false,
                            )
                            .map_err(ToolError::internal)?;
                            tiles.push(render_checkerboard_tile(
                                &frame.straight_rgba,
                                frame.width,
                                frame.height,
                                tile_w,
                            ));
                        }
                    }
                    _ => {}
                }
            }

            if tiles.is_empty() {
                return Err(ToolError::conflict(format!(
                    "Graphic `{gid}` has no rendered preview frames yet — run `render_graphics_job(action: \"start\", graphicId: \"{gid}\")` first."
                )));
            }

            // Stitch horizontal 3-panel contact sheet with 8px Obsidian (`#141416`) dividers.
            let gap = 8u32;
            let sheet_w =
                (tiles.len() as u32) * tile_w + (tiles.len().saturating_sub(1) as u32) * gap;
            let sheet_h = tiles.iter().map(RgbaImage::height).max().unwrap_or(426);
            let mut sheet = RgbaImage::from_pixel(sheet_w, sheet_h, Rgba([20, 20, 22, 255]));
            for (idx, tile) in tiles.iter().enumerate() {
                let x_off = (idx as u32) * (tile_w + gap);
                imageops::overlay(&mut sheet, tile, i64::from(x_off), 0);
            }

            let fmt_str = args["format"].as_str().unwrap_or("png");
            let img_fmt = if fmt_str == "jpeg" {
                ImageFormat::Jpeg
            } else {
                ImageFormat::Png
            };
            let mut encoded = Vec::new();
            DynamicImage::ImageRgba8(sheet)
                .write_to(&mut Cursor::new(&mut encoded), img_fmt)
                .map_err(|e| ToolError::internal(e.to_string()))?;

            let out_dir = ctx
                .cache_root
                .map(Path::to_path_buf)
                .or_else(|| OsPaths::resolve().map(|p| p.cache_dir))
                .unwrap_or_else(std::env::temp_dir)
                .join("graphic_contact_sheets");
            fs::create_dir_all(&out_dir).map_err(|e| ToolError::internal(e.to_string()))?;
            let ext = if fmt_str == "jpeg" { "jpg" } else { "png" };
            let out_path = out_dir.join(format!("{gid}_rev{}_sheet.{ext}", asset.source_revision));
            fs::write(&out_path, &encoded).map_err(|e| ToolError::internal(e.to_string()))?;

            let include_b64 = args["includeBase64"].as_bool().unwrap_or(true);
            let mime_type = if fmt_str == "jpeg" {
                "image/jpeg"
            } else {
                "image/png"
            };
            let mut payload_map = Map::new();
            payload_map.insert("mode".into(), json!("graphic_frames"));
            payload_map.insert("graphicId".into(), json!(gid));
            payload_map.insert("sourceRevision".into(), json!(asset.source_revision));
            payload_map.insert("panelCount".into(), json!(tiles.len()));
            payload_map.insert("timestampsPct".into(), json!(pcts));
            payload_map.insert("width".into(), json!(sheet_w));
            payload_map.insert("height".into(), json!(sheet_h));
            payload_map.insert("format".into(), json!(fmt_str));
            payload_map.insert("mimeType".into(), json!(mime_type));
            payload_map.insert("contactSheetPath".into(), json!(out_path.to_string_lossy()));
            if include_b64 {
                payload_map.insert(
                    "base64".into(),
                    json!(base64::engine::general_purpose::STANDARD.encode(&encoded)),
                );
            }

            Ok(ToolOutcome {
                payload: Value::Object(payload_map),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "inspect_composition" | "caption_layout" => {
            let platform = args["targetPlatform"].as_str().unwrap_or("universal");
            let time_ms = args.get("timeMs").and_then(Value::as_f64);
            let placement_filter = args["placementId"].as_str();
            let report = super::verify::inspect_spatial_composition_report(
                doc,
                platform,
                time_ms,
                placement_filter,
                ctx,
            );
            Ok(ToolOutcome {
                payload: report,
                mutated: false,
                undo_label: String::new(),
            })
        }
        other => Err(ToolError::invalid(format!(
            "Unsupported `inspect_graphic_visuals` mode `{other}`."
        ))),
    }
}
