//! Phase 2 Batch 11: Ready-to-Post Delivery
//! - `render_quick_preview`: fast hardware-accelerated (~1.5–3s) low-res draft MP4 with revision/window caching
//! - `find_best_cover_frame`: local cross-platform YuNet ONNX + Laplacian focus/exposure/blink cover candidate ranking
//! - `export_cover_frame`: policy-gated crisp full-res PNG/JPEG cover image export
//! - `list_review_notes`, `add_review_note`, `resolve_review_note`: timestamped timeline review annotations
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    cutlist::kept::RenderedTimelineClock, media::locate::MediaTools, project::Document,
    time::FLICKS_PER_SECOND,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineReviewNote {
    pub id: String,
    pub edited_time_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_time_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
    pub author: String,
    pub text: String,
    pub status: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_in_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperCoverScore {
    time_ms: f64,
    sharpness: f64,
    exposure: f64,
    face_confidence: f64,
    eyes_open_score: f64,
    score: f64,
    reasons: Vec<String>,
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "render_quick_preview".into(),
            description: "Render a fast hardware-accelerated (VideoToolbox H.264) low-res draft preview MP4 into the project preview cache (default maxDimension 540, full edit for <=45s reels or targeted window), deduplicated by (projectId, revision, window).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "startMs": { "type": "number", "minimum": 0, "description": "Optional edited-timeline start in ms (default 0)." },
                    "durationMs": { "type": "number", "minimum": 250, "maximum": 60000, "description": "Optional window duration in ms (defaults to full edit up to 45s)." },
                    "maxDimension": { "type": "integer", "minimum": 240, "maximum": 1080, "description": "Max width or height in px (default 540 for portrait 540x960 fast proxy)." },
                    "includeAudio": { "type": "boolean", "description": "Include audio track in draft preview (default true)." },
                    "format": { "type": "string", "enum": ["mp4", "webm"], "description": "Output container format (`mp4` default, or `webm` `libvpx-vp9` proxy for stripped Linux WebViews)." },
                    "fullComposition": { "type": "boolean", "description": "Render full composition including overlays, captions, titles, transforms, speed segments, slates, and mixed audio (default true)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "find_best_cover_frame".into(),
            description: "Score candidate frames across the edited timeline using local Vision (face presence, eyes-open confidence, expression) + Laplacian sharpness & exposure quality, returning the top-K crisp cover frame timestamps.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "topK": { "type": "integer", "minimum": 1, "maximum": 12, "description": "Number of top candidate cover frames to return (default 5)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "export_cover_frame".into(),
            description: "Export a crisp full-resolution PNG or JPEG cover image at `timeMs` (with optional Ugli-styled title banner overlay). Requires `confirmExport: true` before writing the file.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["timeMs", "confirmExport"],
                "properties": {
                    "timeMs": { "type": "number", "minimum": 0, "description": "Edited-timeline timestamp in ms." },
                    "outputPath": { "type": "string", "description": "Optional absolute output path (.png or .jpg); defaults into the project cache/output folder." },
                    "format": { "type": "string", "enum": ["png", "jpeg"], "description": "Image format (default inferred from outputPath or `png`)." },
                    "titleOverlay": {
                        "type": "object",
                        "properties": {
                            "headline": { "type": "string" },
                            "subtitle": { "type": "string" },
                            "accentHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" }
                        }
                    },
                    "confirmExport": { "type": "boolean", "description": "Must be true to confirm writing the cover image." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_review_notes".into(),
            description: "List timestamped timeline review notes on the project (`status: open | resolved | all`).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["open", "resolved", "all"], "description": "Filter by status (default `open`)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "add_review_note".into(),
            description: "Add a timestamped timeline review note (`editedTimeMs`, `text`, optional `x`/`y`/`elementId`) persisted non-destructively on the project.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["editedTimeMs", "text"],
                "properties": {
                    "editedTimeMs": { "type": "number", "minimum": 0 },
                    "sourceTimeMs": { "type": "number", "minimum": 0 },
                    "sourceId": { "type": "string" },
                    "x": { "type": "number", "minimum": 0, "maximum": 1 },
                    "y": { "type": "number", "minimum": 0, "maximum": 1 },
                    "elementId": { "type": "string" },
                    "author": { "type": "string", "enum": ["creator", "agent"] },
                    "text": { "type": "string", "minLength": 1, "maxLength": 500 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "resolve_review_note".into(),
            description: "Mark an open timestamped review note as `resolved` and record the revision that addressed it.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "resolutionNote": { "type": "string", "maxLength": 300 }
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
        "render_quick_preview" => execute_render_quick_preview(doc, current_revision, args, ctx),
        "find_best_cover_frame" => execute_find_best_cover_frame(doc, current_revision, args, ctx),
        "export_cover_frame" => execute_export_cover_frame(doc, current_revision, args, ctx),
        "list_review_notes" => execute_list_review_notes(doc, current_revision, args),
        "add_review_note" => execute_add_review_note(doc, current_revision, args),
        "resolve_review_note" => execute_resolve_review_note(doc, current_revision, args),
        _ => Err(ToolError::not_found(format!(
            "Unknown delivery tool `{name}`."
        ))),
    }
}

pub(crate) fn locate_media_tools(ctx: &ToolContext<'_>) -> ToolResult<MediaTools> {
    MediaTools::locate(ctx.resources.unwrap_or(Path::new("")), None)
        .map_err(|e| ToolError::internal(e.to_string()))
}

pub(crate) fn locate_bundled_ffmpeg(ctx: &ToolContext<'_>) -> ToolResult<PathBuf> {
    if let Ok(raw) = std::env::var("UGLI_FFMPEG_PATH") {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Ok(p);
        }
    }
    locate_media_tools(ctx).map(|t| t.ffmpeg)
}

pub(crate) fn find_helper_binary(ctx: &ToolContext<'_>, name: &str) -> Option<PathBuf> {
    let exe_name = crate::media::locate::platform_exe_name(name);
    let name = exe_name.as_str();
    if let Some(res) = super::movie::bundled_resources(ctx) {
        let p = res.join("bin").join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(dir) = std::env::var("UGLI_MEDIA_BIN_DIR") {
        let p = PathBuf::from(dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(res) = std::env::var("UGLI_RESOURCES_DIR") {
        let p = PathBuf::from(res).join("bin").join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(ffmpeg) = locate_bundled_ffmpeg(ctx) {
        let sibling = ffmpeg.with_file_name(name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(name);
            if sibling.is_file() && sibling != exe {
                return Some(sibling);
            }
        }
        for ancestor in exe.ancestors().take(6) {
            {
                let rel = "Resources/bin";
                let candidate = ancestor.join(rel).join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn preview_dimensions(doc: &Document, max_dim: u32) -> (u32, u32) {
    let max_d = max_dim.clamp(240, 1080);
    let (w, h) = if doc.project.is_portrait_9x16() {
        let h = max_d;
        let w = ((f64::from(h) * 9.0 / 16.0).round() as u32).max(136);
        (w, h)
    } else {
        let w = max_d;
        let h = ((f64::from(w) * 9.0 / 16.0).round() as u32).max(136);
        (w, h)
    };
    ((w / 2) * 2, (h / 2) * 2)
}

fn execute_render_quick_preview(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let started = Instant::now();
    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not build timeline clock: {e}")))?;
    if clock.segments.is_empty() {
        return Err(ToolError::conflict(
            "Project has no playable segments to preview.",
        ));
    }
    let total_ms = clock.rendered_duration_ms.max(250.0);
    let start_ms = args
        .get("startMs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, (total_ms - 250.0).max(0.0));
    let default_dur = (total_ms - start_ms).min(45_000.0);
    let duration_ms = args
        .get("durationMs")
        .and_then(Value::as_f64)
        .unwrap_or(default_dur)
        .clamp(250.0, (total_ms - start_ms).max(250.0));
    let max_dim = args
        .get("maxDimension")
        .and_then(Value::as_u64)
        .unwrap_or(540) as u32;
    let include_audio = args
        .get("includeAudio")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let container_fmt = match args.get("format").and_then(Value::as_str) {
        Some("webm") => "webm",
        Some("mp4") | None => "mp4",
        Some(other) => {
            return Err(ToolError::invalid(format!(
                "Unsupported quick preview format `{other}` (`mp4` or `webm`)."
            )));
        }
    };
    let full_composition = args
        .get("fullComposition")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let is_portrait = doc.project.is_portrait_9x16();
    let (res_preset, out_w, out_h) = if full_composition {
        if is_portrait {
            if max_dim <= 640 {
                ("vertical540", 540, 960)
            } else if max_dim <= 860 {
                ("vertical720", 720, 1280)
            } else {
                ("vertical1080", 1080, 1920)
            }
        } else if max_dim <= 640 {
            ("horizontal540", 960, 540)
        } else if max_dim <= 860 {
            ("horizontal720", 1280, 720)
        } else {
            let sources = doc.project.sources();
            let first_size = sources
                .first()
                .map(|s| crate::export::movie::geometry::MovieSize {
                    width: f64::from(if s.display_width > 0 {
                        s.display_width
                    } else {
                        s.width
                    }),
                    height: f64::from(if s.display_height > 0 {
                        s.display_height
                    } else {
                        s.height
                    }),
                });
            let included_first = sources
                .iter()
                .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
                .map(|s| crate::export::movie::geometry::MovieSize {
                    width: f64::from(if s.display_width > 0 {
                        s.display_width
                    } else {
                        s.width
                    }),
                    height: f64::from(if s.display_height > 0 {
                        s.display_height
                    } else {
                        s.height
                    }),
                });
            let sz = crate::export::movie::geometry::movie_canvas_size(
                doc.project.canvas,
                first_size,
                included_first,
                false,
            );
            (
                "standard",
                (sz.width.round() as u32).max(2),
                (sz.height.round() as u32).max(2),
            )
        }
    } else {
        let (pw, ph) = preview_dimensions(doc, max_dim);
        ("standard", pw, ph)
    };
    let effects_key = doc.project.playback_effects_key().unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(doc.project.id.as_uuid().as_bytes());
    hasher.update(current_revision.to_le_bytes());
    hasher.update(effects_key.as_bytes());
    if let Ok(state_visual) = serde_json::to_vec(&(
        &doc.cuts,
        &doc.project.transitions,
        &doc.project.timed_texts,
        &doc.project.animations,
        &doc.project.clip_transforms,
        &doc.project.reframe_tracks,
        &doc.project.clip_vfx_stacks,
        &doc.project.graphic_assets,
        &doc.project.speed_segments,
        &doc.project.freeze_frames,
        &doc.project.slate_clips,
        &doc.project.media_overlays,
        &doc.project.zoom_sections,
        &doc.project.redaction_masks,
        &doc.project.color_grades,
    )) {
        hasher.update(&state_visual);
    }
    if let Ok(state_audio_cap) = serde_json::to_vec(&(
        &doc.project.audio_mix,
        &doc.project.voice_polish,
        &doc.project.music_track,
        &doc.project.audio_clips,
        doc.captions.enabled,
        &doc.captions.language,
        &doc.captions.style,
        &doc.captions.edits,
        &doc.captions.rules,
        &doc.captions.translations,
        &doc.words,
    )) {
        hasher.update(&state_audio_cap);
    }
    hasher.update(
        format!(
            "{start_ms:.0}:{duration_ms:.0}:{out_w}x{out_h}:{include_audio}:{container_fmt}:{full_composition}"
        )
        .as_bytes(),
    );
    let key = format!("{:x}", hasher.finalize());
    let short_key = &key[..16];

    let cache_root = ctx
        .cache_root
        .map(Path::to_path_buf)
        .or_else(super::default_cache_root)
        .unwrap_or_else(std::env::temp_dir);
    let out_dir = cache_root
        .join("ugli/quick-previews")
        .join(doc.project.id.as_uuid().to_string());
    fs::create_dir_all(&out_dir)
        .map_err(|e| ToolError::internal(format!("Could not create preview cache dir: {e}")))?;
    let out_path = out_dir.join(format!(
        "preview-rev{current_revision}-{short_key}.{container_fmt}"
    ));

    if out_path.is_file() && out_path.metadata().map(|m| m.len() > 256).unwrap_or(false) {
        return Ok(ToolOutcome {
            payload: json!({
                "path": out_path.to_string_lossy(),
                "format": container_fmt,
                "durationMs": duration_ms.round() as i64,
                "width": out_w,
                "height": out_h,
                "revision": current_revision,
                "cached": true,
                "renderMs": started.elapsed().as_millis() as u64,
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    if full_composition {
        let media_tools = locate_media_tools(ctx)?;
        let mut working_doc = doc.clone();
        if !include_audio {
            working_doc.project.audio_mix.mic_muted = true;
            working_doc.project.audio_mix.system_muted = true;
            if let Some(ref mut m) = working_doc.project.music_track {
                m.muted = true;
            }
            for c in &mut working_doc.project.audio_clips {
                c.muted = true;
            }
            for o in &mut working_doc.project.media_overlays {
                o.mute_overlay_audio = true;
            }
        }
        let tmp_path = out_dir.join(format!(
            ".tmp-{short_key}-{}.{container_fmt}",
            Uuid::now_v7()
        ));
        let outcome = crate::export::runner::run_movie_export(
            &working_doc,
            current_revision,
            &media_tools,
            &crate::export::runner::MovieExportRequest {
                path: tmp_path.clone(),
                resolution: Some(res_preset.into()),
                format: Some(container_fmt.into()),
                captions: None,
                sample_start_ms: Some(start_ms),
                sample_end_ms: Some(start_ms + duration_ms),
                replace_existing: true,
            },
            &std::sync::atomic::AtomicBool::new(false),
            None,
            None,
        )
        .map_err(|(_, msg)| ToolError::internal(format!("Quick preview render failed: {msg}")))?;
        let (encoder, depth_hero_spans, warnings) = match outcome {
            crate::export::runner::ExportRunOutcome::Completed {
                encoder,
                depth_hero_spans,
                warnings,
                ..
            } => (encoder, depth_hero_spans, warnings),
            crate::export::runner::ExportRunOutcome::Cancelled => {
                let _ = fs::remove_file(&tmp_path);
                return Err(ToolError::conflict("Quick preview render cancelled."));
            }
        };
        fs::rename(&tmp_path, &out_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            ToolError::internal(format!("Failed saving quick preview file: {e}"))
        })?;
        let mut payload = json!({
            "path": out_path.to_string_lossy(),
            "format": container_fmt,
            "encoder": encoder,
            "durationMs": duration_ms.round() as i64,
            "width": out_w,
            "height": out_h,
            "revision": current_revision,
            "cached": false,
            "renderMs": started.elapsed().as_millis() as u64,
        });
        if depth_hero_spans > 0 || !warnings.is_empty() {
            payload["depthHeroSpans"] = json!(depth_hero_spans);
        }
        if !warnings.is_empty() {
            payload["warnings"] = json!(warnings);
        }
        return Ok(ToolOutcome {
            payload,
            mutated: false,
            undo_label: String::new(),
        });
    }

    // Collect source segments intersecting [start_ms, start_ms + duration_ms].
    let win_end = start_ms + duration_ms;
    let mut active_segs = Vec::new();
    for seg in &clock.segments {
        let seg_s = seg.rendered_start_ms;
        let seg_e = seg.rendered_end_ms;
        if seg_e <= start_ms || seg_s >= win_end {
            continue;
        }
        let Some(src) = doc.project.sources().iter().find(|s| s.id == seg.source_id) else {
            continue;
        };
        if !src.local_path().is_some_and(Path::is_file) {
            continue;
        }
        let clip_a = seg_s.max(start_ms) - seg_s;
        let clip_b = seg_e.min(win_end) - seg_s;
        let src_start_sec =
            (seg.source_start_flicks as f64 / FLICKS_PER_SECOND as f64) + clip_a / 1000.0;
        let seg_dur_sec = ((clip_b - clip_a) / 1000.0).max(0.05);
        active_segs.push((src.path.clone(), src_start_sec, seg_dur_sec, src.has_audio));
    }
    if active_segs.is_empty() {
        return Err(ToolError::not_found(
            "No on-disk media sources found for quick preview render.",
        ));
    }

    let ffmpeg = locate_bundled_ffmpeg(ctx)?;
    let tmp_path = out_dir.join(format!(".tmp-{short_key}-{}.mp4", Uuid::now_v7()));
    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-y", "-v", "error"]);
    for (p, ss, dur, _) in &active_segs {
        cmd.args(["-ss", &format!("{ss:.3}"), "-t", &format!("{dur:.3}"), "-i"])
            .arg(p);
    }

    let mut fc = Vec::new();
    let mut v_labels = Vec::new();
    let mut a_labels = Vec::new();
    for (idx, (_, _, dur, has_audio)) in active_segs.iter().enumerate() {
        let vl = format!("v{idx}");
        fc.push(format!(
            "[{idx}:v]scale={out_w}:{out_h}:force_original_aspect_ratio=decrease,pad={out_w}:{out_h}:(ow-iw)/2:(oh-ih)/2:color=0x141416,fps=30,format=yuv420p,setpts=PTS-STARTPTS[{vl}]"
        ));
        v_labels.push(format!("[{vl}]"));
        if include_audio {
            let al = format!("a{idx}");
            if *has_audio {
                fc.push(format!(
                    "[{idx}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,atrim=duration={dur:.3},asetpts=PTS-STARTPTS[{al}]"
                ));
            } else {
                fc.push(format!(
                    "anullsrc=r=48000:cl=stereo,atrim=duration={dur:.3},asetpts=PTS-STARTPTS[{al}]"
                ));
            }
            a_labels.push(format!("[{al}]"));
        }
    }
    let n = active_segs.len();
    if n == 1 {
        fc.push(format!("{}null[vout]", v_labels[0]));
        if include_audio {
            fc.push(format!("{}anull[aout]", a_labels[0]));
        }
    } else {
        fc.push(format!("{}concat=n={n}:v=1:a=0[vout]", v_labels.join("")));
        if include_audio {
            fc.push(format!("{}concat=n={n}:v=0:a=1[aout]", a_labels.join("")));
        }
    }

    cmd.args(["-filter_complex", &fc.join(";")])
        .args(["-map", "[vout]"]);
    if include_audio {
        cmd.args(["-map", "[aout]"]);
    }
    let selected_enc = crate::export::runner::probe_best_h264_encoder(&ffmpeg);
    cmd.args(["-c:v", &selected_enc.codec]);
    cmd.args(&selected_enc.extra_args);
    cmd.args(["-b:v", "1800k", "-pix_fmt", "yuv420p"]);
    if include_audio {
        cmd.args(["-c:a", "aac", "-b:a", "128k"]);
    } else {
        cmd.arg("-an");
    }
    cmd.args(["-movflags", "+faststart"]).arg(&tmp_path);

    let output = cmd.output().map_err(|e| {
        ToolError::internal(format!("Failed to launch ffmpeg for quick preview: {e}"))
    })?;
    if !output.status.success() {
        let _ = fs::remove_file(&tmp_path);
        return Err(ToolError::internal(format!(
            "Quick preview ffmpeg failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    fs::rename(&tmp_path, &out_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        ToolError::internal(format!("Failed to finalize quick preview: {e}"))
    })?;

    Ok(ToolOutcome {
        payload: json!({
            "path": out_path.to_string_lossy(),
            "durationMs": duration_ms.round() as i64,
            "width": out_w,
            "height": out_h,
            "revision": current_revision,
            "cached": false,
            "renderMs": started.elapsed().as_millis() as u64,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn score_ppm_bytes(ppm: &[u8]) -> (f64, f64) {
    // Parse binary P6 PPM header: P6 <w> <h> <maxval>\n<rgb...>
    if !ppm.starts_with(b"P6") {
        return (0.5, 0.5);
    }
    let mut i = 2usize;
    let mut nums = Vec::with_capacity(3);
    while nums.len() < 3 && i < ppm.len() {
        while i < ppm.len() && ppm[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < ppm.len() && ppm[i] == b'#' {
            while i < ppm.len() && ppm[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        while i < ppm.len() && ppm[i].is_ascii_digit() {
            i += 1;
        }
        if let Ok(v) = std::str::from_utf8(&ppm[start..i])
            .unwrap_or("")
            .parse::<usize>()
        {
            nums.push(v);
        } else {
            break;
        }
    }
    if nums.len() < 3 || i >= ppm.len() {
        return (0.5, 0.5);
    }
    i += 1; // single whitespace byte after maxval
    let (w, h) = (nums[0], nums[1]);
    let data = &ppm[i..];
    if w < 4 || h < 4 || data.len() < w * h * 3 {
        return (0.5, 0.5);
    }
    let mut gray = Vec::with_capacity(w * h);
    let mut luma_sum = 0.0;
    for px in data[..w * h * 3].as_chunks::<3>().0 {
        let y = 0.299 * f64::from(px[0]) + 0.587 * f64::from(px[1]) + 0.114 * f64::from(px[2]);
        luma_sum += y / 255.0;
        gray.push(y);
    }
    let mut lap_sum = 0.0;
    let mut lap_sq = 0.0;
    let count = ((w - 2) * (h - 2)) as f64;
    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let lap = 4.0 * gray[y * w + x]
                - gray[(y - 1) * w + x]
                - gray[(y + 1) * w + x]
                - gray[y * w + (x - 1)]
                - gray[y * w + (x + 1)];
            lap_sum += lap;
            lap_sq += lap * lap;
        }
    }
    let mean_luma = luma_sum / (w * h) as f64;
    let mean_lap = lap_sum / count;
    let var = (lap_sq / count - mean_lap * mean_lap).max(0.0);
    let sharpness = (var / 650.0).clamp(0.0, 1.0);
    let exposure = (1.0 - (mean_luma - 0.52).abs() * 2.1).clamp(0.0, 1.0);
    (sharpness, exposure)
}

// FFmpeg seeks to the first frame at or after a timestamp. For CFR footage,
// sample the frame displayed at the requested instant, including between frames.
fn cover_seek_ms(
    time: crate::time::Time,
    source: &crate::model::source::Source,
) -> ToolResult<f64> {
    let frame = if source.variable_frame_rate {
        time
    } else {
        time.floor_to_frame(source.frame_rate)
            .map_err(|err| ToolError::internal(err.to_string()))?
    };
    Ok((frame.0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64).floor())
}

fn execute_find_best_cover_frame(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let top_k = args
        .get("topK")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 12) as usize;
    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not build timeline clock: {e}")))?;
    let total_ms = clock.rendered_duration_ms;
    if total_ms <= 0.0 || clock.segments.is_empty() {
        return Err(ToolError::conflict("Project has no playable frames."));
    }

    let sample_count = (top_k * 2).clamp(6, 16);
    let mut probes: Vec<(f64, String, PathBuf, f64, u16)> = Vec::new();
    for i in 0..sample_count {
        let frac = (i as f64 + 0.5) / sample_count as f64;
        let edited_ms = (total_ms * frac).clamp(0.0, (total_ms - 50.0).max(0.0));
        if let Some((sid, src_time)) = clock.rendered_to_source(edited_ms)
            && let Some(src) = doc.project.sources().iter().find(|s| s.id == sid)
            && let Some(path) = src.local_path()
        {
            let src_ms = cover_seek_ms(src_time, src)?;
            probes.push((
                edited_ms,
                src.id.as_uuid().to_string(),
                path.to_owned(),
                src_ms,
                src.framing.rotation_override % 360,
            ));
        }
    }

    // 1. Primary: Cross-platform YuNet ONNX (`core/src/media/face_onnx.rs`) + bundled FFmpeg.
    let helper = find_helper_binary(ctx, "ugli-reel-direct");
    let ffmpeg = locate_bundled_ffmpeg(ctx)
        .ok()
        .or_else(|| find_helper_binary(ctx, "ffmpeg"));
    let mut candidates = Vec::new();

    if let Some(ref ffmpeg_bin) = ffmpeg {
        let mut extra_ort_dirs = Vec::new();
        if let Some(res) = ctx.resources {
            extra_ort_dirs.push(res.to_path_buf());
            extra_ort_dirs.push(res.join("lib"));
            extra_ort_dirs.push(res.join("bin"));
        }
        let ort_refs: Vec<&Path> = extra_ort_dirs.iter().map(PathBuf::as_path).collect();
        if crate::onnx_runtime::shared_ort_environment(&ort_refs).is_ok() {
            for (ed_ms, sid, path, src_ms, rot) in &probes {
                if !path.is_absolute() || !path.is_file() {
                    continue;
                }
                let scored = crate::media::face_onnx::score_video_cover_frames(
                    ffmpeg_bin,
                    path,
                    &[*src_ms],
                    *rot,
                    &ort_refs,
                );
                if let Some(sc) = scored.into_iter().next() {
                    candidates.push(json!({
                        "editedTimeMs": ed_ms.round(),
                        "sourceTimeMs": sc.time_ms.round(),
                        "sourceId": sid,
                        "sharpness": (sc.sharpness * 1000.0).round() / 1000.0,
                        "exposure": (sc.exposure * 1000.0).round() / 1000.0,
                        "faceConfidence": (sc.face_confidence * 1000.0).round() / 1000.0,
                        "eyesOpenScore": (sc.eyes_open_score * 1000.0).round() / 1000.0,
                        "score": (sc.score * 1000.0).round() / 1000.0,
                        "reasons": sc.reasons,
                    }));
                }
            }
        }
    }

    // 2. Legacy macOS Vision helper fallback when ONNX Runtime dylib is unavailable.
    if candidates.is_empty()
        && let Some(ref helper) = helper
    {
        let mut by_path: std::collections::BTreeMap<PathBuf, Vec<(f64, String, f64)>> =
            std::collections::BTreeMap::new();
        for (ed, sid, p, src_ms, rot) in &probes {
            if *rot == 0 && p.exists() {
                by_path
                    .entry(p.clone())
                    .or_default()
                    .push((*ed, sid.clone(), *src_ms));
            }
        }
        for (path, items) in by_path {
            let csv = items
                .iter()
                .map(|(_, _, src_ms)| format!("{src_ms:.1}"))
                .collect::<Vec<_>>()
                .join(",");
            if let Ok(out) = Command::new(helper)
                .arg("--score-cover-frames")
                .arg(&path)
                .arg(&csv)
                .output()
                && out.status.success()
                && let Ok(scores) = serde_json::from_slice::<Vec<HelperCoverScore>>(&out.stdout)
            {
                for sc in scores {
                    let Some(item) = items.iter().min_by(|a, b| {
                        (a.2 - sc.time_ms)
                            .abs()
                            .total_cmp(&(b.2 - sc.time_ms).abs())
                    }) else {
                        continue;
                    };
                    candidates.push(json!({
                        "editedTimeMs": item.0.round(),
                        "sourceTimeMs": sc.time_ms.round(),
                        "sourceId": item.1,
                        "sharpness": (sc.sharpness * 1000.0).round() / 1000.0,
                        "exposure": (sc.exposure * 1000.0).round() / 1000.0,
                        "faceConfidence": (sc.face_confidence * 1000.0).round() / 1000.0,
                        "eyesOpenScore": (sc.eyes_open_score * 1000.0).round() / 1000.0,
                        "score": (sc.score * 1000.0).round() / 1000.0,
                        "reasons": sc.reasons,
                    }));
                }
            }
        }
    }

    // Fallback: local bundled FFmpeg PPM Laplacian sharpness + exposure scoring.
    if candidates.is_empty() {
        for (ed_ms, sid, path, src_ms, rot) in &probes {
            let rot_prefix = match rot % 360 {
                90 => "transpose=1,",
                180 => "hflip,vflip,",
                270 => "transpose=2,",
                _ => "",
            };
            let ppm_vf = format!("{rot_prefix}scale=256:-2");
            let (sharpness, exposure) = if path.exists()
                && let Some(ref ffmpeg_bin) = ffmpeg
                && let Ok(out) = Command::new(ffmpeg_bin)
                    .args([
                        "-v",
                        "error",
                        "-ss",
                        &format!("{:.3}", src_ms / 1000.0),
                        "-i",
                    ])
                    .arg(path)
                    .args([
                        "-frames:v",
                        "1",
                        "-vf",
                        &ppm_vf,
                        "-f",
                        "image2pipe",
                        "-vcodec",
                        "ppm",
                        "-",
                    ])
                    .output()
                && out.status.success()
            {
                score_ppm_bytes(&out.stdout)
            } else {
                (0.65, 0.75)
            };
            let score = sharpness * 0.65 + exposure * 0.35;
            let mut reasons = Vec::new();
            if sharpness >= 0.45 {
                reasons.push("sharp_focus");
            }
            if exposure >= 0.65 {
                reasons.push("balanced_exposure");
            }
            candidates.push(json!({
                "editedTimeMs": ed_ms.round(),
                "sourceTimeMs": src_ms.round(),
                "sourceId": sid,
                "sharpness": (sharpness * 1000.0).round() / 1000.0,
                "exposure": (exposure * 1000.0).round() / 1000.0,
                "faceConfidence": 0.0,
                "eyesOpenScore": 0.5,
                "score": (score * 1000.0).round() / 1000.0,
                "reasons": reasons,
            }));
        }
    }

    candidates.sort_by(|a, b| {
        b["score"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["score"].as_f64().unwrap_or(0.0))
    });
    candidates.truncate(top_k);

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "best": candidates.first().cloned(),
            "candidates": candidates,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_export_cover_frame(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    if args["confirmExport"].as_bool() != Some(true) {
        return Err(ToolError::conflict(
            "Cover image export requires `confirmExport: true` after creator confirmation.",
        ));
    }
    let time_ms = args["timeMs"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| ToolError::invalid("Missing non-negative `timeMs`."))?;

    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not build timeline clock: {e}")))?;
    let clamped_ms = time_ms.clamp(0.0, (clock.rendered_duration_ms - 33.0).max(0.0));
    let (resolved_sid, source_time) =
        if let Some((sid, src_time)) = clock.rendered_to_source(clamped_ms) {
            (sid, src_time)
        } else {
            let seg = clock
                .segments
                .iter()
                .find(|s| {
                    clamped_ms >= s.rendered_start_ms - 1.0 && clamped_ms <= s.rendered_end_ms + 1.0
                })
                .or_else(|| clock.segments.first())
                .ok_or_else(|| ToolError::conflict("Project has no playable video segment."))?;
            let fallback_ms = (seg.source_start_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64)
                + (clamped_ms - seg.rendered_start_ms).max(0.0);
            (
                seg.source_id,
                crate::time::Time((fallback_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64),
            )
        };
    let src = doc
        .project
        .sources()
        .iter()
        .find(|s| s.id == resolved_sid)
        .ok_or_else(|| ToolError::not_found("Cover source not found."))?;
    let src_ms = cover_seek_ms(source_time, src)?;
    if !src.local_path().is_some_and(Path::is_file) {
        return Err(ToolError::not_found(format!(
            "Source video not found on disk: {}",
            src.path.display()
        )));
    }

    let format = args["format"]
        .as_str()
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            args["outputPath"]
                .as_str()
                .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
                .map(|e| {
                    if e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg") {
                        "jpeg".into()
                    } else {
                        "png".into()
                    }
                })
        })
        .unwrap_or_else(|| "png".into());
    let ext = if format == "jpeg" { "jpg" } else { "png" };

    let out_path = if let Some(raw) = args["outputPath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let src_paths: Vec<PathBuf> = doc
            .project
            .sources()
            .iter()
            .map(|s| s.path.clone())
            .collect();
        super::security::SandboxPolicy::from_env_or_os(false)
            .validate_deliverable_export_path(raw, true, &src_paths)
            .map_err(ToolError::from)?
    } else {
        let base_dir = ctx
            .cache_root
            .map(Path::to_path_buf)
            .or_else(super::default_cache_root)
            .unwrap_or_else(std::env::temp_dir)
            .join("ugli/covers");
        fs::create_dir_all(&base_dir)
            .map_err(|e| ToolError::internal(format!("Could not create cover dir: {e}")))?;
        base_dir.join(format!(
            "cover-{}-{}ms.{ext}",
            doc.project.id.as_uuid(),
            clamped_ms.round() as i64
        ))
    };
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ToolError::internal(format!("Could not create output directory: {e}")))?;
    }

    let (target_w, target_h) = if doc.project.is_portrait_9x16() {
        (1080u32, 1920u32)
    } else {
        (1920u32, 1080u32)
    };
    let disp_w = if src.display_width > 0 {
        src.display_width
    } else {
        src.width
    }
    .max(1);
    let disp_h = if src.display_height > 0 {
        src.display_height
    } else {
        src.height
    }
    .max(1);
    let src_size = crate::export::movie::geometry::MovieSize {
        width: f64::from(disp_w),
        height: f64::from(disp_h),
    };
    let canvas_size = crate::export::movie::geometry::MovieSize {
        width: f64::from(target_w),
        height: f64::from(target_h),
    };
    let mut cover_framing = src.framing.clone();
    let base_p = crate::export::movie::geometry::place_movie_source(
        src_size,
        canvas_size,
        cover_framing.clone(),
    );
    let sid_str = src.id.as_uuid().to_string();
    let active_reframe = doc
        .project
        .reframe_tracks
        .iter()
        .find(|rt| rt.source_id == sid_str && rt.enabled && !rt.keyframes.is_empty());
    let mut vf = if cover_framing.mode == crate::model::source::FramingMode::Fill
        && let Some(track) = active_reframe
        && track.backdrop_mode == crate::media::face_onnx::ReframeBackdropMode::AmbientBlur
    {
        let (fx, _) = track.focus_at_ms(src_ms);
        let (eff_w, eff_h) = src.effective_display_size();
        crate::export::movie::geometry::build_ambient_blur_single_frame_vf(
            base_p.rotation_override,
            eff_w,
            eff_h,
            target_w,
            target_h,
            track.framing_height_ratio.unwrap_or(0.62),
            fx,
            false,
        )
    } else {
        if cover_framing.mode == crate::model::source::FramingMode::Fill
            && let Some(track) = active_reframe
        {
            let (fx, fy) = track.focus_at_ms(src_ms);
            cover_framing.offset_x =
                crate::media::face_onnx::focus_to_fill_offset(fx, base_p.scaled_width, target_w);
            cover_framing.offset_y =
                crate::media::face_onnx::focus_to_fill_offset(fy, base_p.scaled_height, target_h);
        }
        let p = crate::export::movie::geometry::place_movie_source(
            src_size,
            canvas_size,
            cover_framing,
        );
        let mut vf_ops: Vec<String> = Vec::new();
        match p.rotation_override {
            90 => vf_ops.push("transpose=1".into()),
            180 => vf_ops.push("hflip,vflip".into()),
            270 => vf_ops.push("transpose=2".into()),
            _ => {}
        }
        vf_ops.push(format!(
            "scale={}:{}:flags=lanczos,setsar=1",
            p.scaled_width, p.scaled_height
        ));
        match src.framing.mode {
            crate::model::source::FramingMode::Fill => vf_ops.push(format!(
                "crop={}:{}:{}:{}",
                p.canvas_width, p.canvas_height, p.crop_x, p.crop_y
            )),
            crate::model::source::FramingMode::Fit => vf_ops.push(format!(
                "pad={}:{}:{}:{}:color=0x141416",
                p.canvas_width, p.canvas_height, p.pad_x, p.pad_y
            )),
        }
        vf_ops.join(",")
    };
    if let Some(overlay) = args.get("titleOverlay").and_then(Value::as_object)
        && overlay
            .get("headline")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    {
        let accent = overlay
            .get("accentHex")
            .and_then(Value::as_str)
            .unwrap_or("#FF5500")
            .trim_start_matches('#');
        let bar_y = (f64::from(target_h) * 0.72).round() as u32;
        let bar_h = (f64::from(target_h) * 0.14).round() as u32;
        // Obsidian lower banner + Pulp top rule (uses LGPL drawbox without requiring GPL drawtext/libfreetype).
        vf.push_str(&format!(
            ",drawbox=x=0:y={bar_y}:w={target_w}:h={bar_h}:color=0x141416@0.86:t=fill,drawbox=x=0:y={bar_y}:w={target_w}:h=8:color=0x{accent}:t=fill"
        ));
    }

    let ffmpeg = locate_bundled_ffmpeg(ctx)?;
    if format == "jpeg" {
        vf.push_str(",scale=in_range=tv:out_range=pc,format=yuvj420p");
        let tmp = out_path.with_extension("tmp.jpg");
        let out = Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-ss",
                &format!("{:.3}", src_ms / 1000.0),
                "-i",
            ])
            .arg(&src.path)
            .args(["-frames:v", "1", "-vf", &vf, "-q:v", "2"])
            .arg(&tmp)
            .output()
            .map_err(|e| ToolError::internal(format!("Failed to launch ffmpeg for cover: {e}")))?;
        if !out.status.success() {
            let _ = fs::remove_file(&tmp);
            return Err(ToolError::internal(format!(
                "Cover JPEG export failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        fs::rename(&tmp, &out_path)
            .map_err(|e| ToolError::internal(format!("Failed to write cover JPEG: {e}")))?;
    } else {
        // Extract raw PPM from bundled LGPL FFmpeg and encode pure-Rust PNG (matches Batch 1)!
        let out = Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-ss",
                &format!("{:.3}", src_ms / 1000.0),
                "-i",
            ])
            .arg(&src.path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                &vf,
                "-f",
                "image2pipe",
                "-vcodec",
                "ppm",
                "-",
            ])
            .output()
            .map_err(|e| {
                ToolError::internal(format!("Failed to launch ffmpeg for cover PNG: {e}"))
            })?;
        if !out.status.success() || !out.stdout.starts_with(b"P6") {
            return Err(ToolError::internal(format!(
                "Cover frame extraction failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let png_bytes = crate::tools::visual::encode_ppm_to_png(&out.stdout)?;
        let tmp = out_path.with_extension("tmp.png");
        fs::write(&tmp, png_bytes)
            .map_err(|e| ToolError::internal(format!("Failed to stage cover PNG: {e}")))?;
        fs::rename(&tmp, &out_path)
            .map_err(|e| ToolError::internal(format!("Failed to install cover PNG: {e}")))?;
    }

    Ok(ToolOutcome {
        payload: json!({
            "path": out_path.to_string_lossy(),
            "format": format,
            "width": target_w,
            "height": target_h,
            "editedTimeMs": clamped_ms.round() as i64,
            "sourceTimeMs": src_ms.round() as i64,
            "revision": current_revision,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn load_notes(doc: &Document) -> Vec<TimelineReviewNote> {
    doc.conversation
        .get("reviewNotes")
        .and_then(|v| serde_json::from_value::<Vec<TimelineReviewNote>>(v.clone()).ok())
        .unwrap_or_default()
}

fn save_notes(doc: &mut Document, notes: &[TimelineReviewNote]) {
    if !doc.conversation.is_object() {
        doc.conversation = json!({});
    }
    if let Some(obj) = doc.conversation.as_object_mut() {
        obj.insert("reviewNotes".into(), json!(notes));
    }
}

fn execute_list_review_notes(
    doc: &Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let filter = args["status"].as_str().unwrap_or("open");
    let notes: Vec<TimelineReviewNote> = load_notes(doc)
        .into_iter()
        .filter(|n| filter == "all" || n.status == filter)
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "statusFilter": filter,
            "count": notes.len(),
            "notes": notes,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_add_review_note(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let edited_time_ms = args["editedTimeMs"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| ToolError::invalid("Missing non-negative `editedTimeMs`."))?;
    let text = args["text"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("`text` must be non-empty."))?
        .to_string();
    let author = args["author"].as_str().unwrap_or("creator").to_string();
    let note = TimelineReviewNote {
        id: format!("note-{}", Uuid::now_v7()),
        edited_time_ms,
        source_time_ms: args.get("sourceTimeMs").and_then(Value::as_f64),
        source_id: args
            .get("sourceId")
            .and_then(Value::as_str)
            .map(str::to_string),
        x: args.get("x").and_then(Value::as_f64),
        y: args.get("y").and_then(Value::as_f64),
        element_id: args
            .get("elementId")
            .and_then(Value::as_str)
            .map(str::to_string),
        author,
        text,
        status: "open".into(),
        created_at: chrono::Utc::now().to_rfc3339(),
        resolved_at: None,
        resolved_in_revision: None,
        resolution_note: None,
    };

    let mut working = doc.clone();
    let mut notes = load_notes(&working);
    notes.push(note.clone());
    notes.sort_by(|a, b| a.edited_time_ms.total_cmp(&b.edited_time_ms));
    save_notes(&mut working, &notes);
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "note": note,
        }),
        mutated: true,
        undo_label: "Add review note".into(),
    })
}

fn execute_resolve_review_note(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("Missing review note `id`."))?;
    let mut working = doc.clone();
    let mut notes = load_notes(&working);
    let Some(note) = notes.iter_mut().find(|n| n.id == id) else {
        return Err(ToolError::not_found(format!(
            "Review note `{id}` not found."
        )));
    };
    note.status = "resolved".into();
    note.resolved_at = Some(chrono::Utc::now().to_rfc3339());
    note.resolved_in_revision = Some(current_revision + 1);
    note.resolution_note = args
        .get("resolutionNote")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let resolved = note.clone();
    save_notes(&mut working, &notes);
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "note": resolved,
        }),
        mutated: true,
        undo_label: "Resolve review note".into(),
    })
}
