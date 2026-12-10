//! Verification, acoustic edge cleanup, and self-repair tools (Wave 3: VER-01..VER-04).
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    audio::silence::SilenceMap, model::SourceId, project::Document,
    rules::edges::cleanup_residual_gaps,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "cleanup_residual_gaps".into(),
            description: "Run a 2nd-pass residual silence cleanup after cuts to trim leftover dead air while leaving natural ~120ms breathing room.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "maxResidualMs": { "type": "integer", "description": "Maximum leftover silence allowed in ms (default 450)" },
                    "keepMarginMs": { "type": "integer", "description": "Natural breathing room left around speech in ms (default 120)" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "verify_cut_seams".into(),
            description: "Audit every approved cut join for clipped surviving words and loud 10ms acoustic splice spikes, with optional bounded 1-pass auto-repair.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "autoRepair": { "type": "boolean", "description": "Perform at most one bounded acoustic/word-boundary repair pass (default false)" },
                    "snapWindowMs": { "type": "integer", "description": "Acoustic search radius in ms during repair (default 80)" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "verify_visual_composition".into(),
            description: "Audit camera PIP occlusion over clicks/zooms, 16:9 and 9:16 social/platform safe margins (generic, reels, tiktok, shorts, youtube_16x9), face/eye occlusion against subject framing, and text readability contrast, with optional bounded auto-repair.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "platform": {
                        "type": "string",
                        "enum": [
                            "generic",
                            "universal",
                            "ig_reels",
                            "reels",
                            "tiktok",
                            "yt_shorts",
                            "shorts",
                            "fb_reels",
                            "youtube_16x9"
                        ],
                        "description": "Target social platform HUD safe-zone profile (default `generic` / `universal` `835×1152`)."
                    },
                    "targetPlatform": {
                        "type": "string",
                        "enum": ["universal", "ig_reels", "tiktok", "yt_shorts", "fb_reels"]
                    },
                    "autoRepair": { "type": "boolean", "description": "Auto-move occluding PIP corners, clamp unsafe text/caption margins, and boost low-contrast text backdrops (default false)" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "verify_export_file".into(),
            description: "Run pre-delivery Export QC on a staged MP4 checking A/V stream sync, duration match, black-frame detection, integrated loudness (LUFS), and true peak clipping.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "filePath": { "type": "string", "description": "Absolute path to the rendered MP4 file to verify" },
                    "expectedDurationMs": { "type": "integer" },
                    "maxAvDeltaMs": { "type": "integer", "description": "Max allowed audio/video stream duration delta in ms (default 50)" },
                    "maxBlackDurationMs": { "type": "integer", "description": "Threshold for unexpected black-frame intervals in ms (default 500)" }
                },
                "required": ["filePath"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "run_qa_and_physics".into(),
            description: "Unified 1-call local QA running optional DSP physics + cut-seam audit + visual composition/platform safe-zone audit + audio mix audit (with optional autoRepair) in ~250 tokens.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "platform": {
                        "type": "string",
                        "enum": [
                            "generic",
                            "universal",
                            "ig_reels",
                            "reels",
                            "tiktok",
                            "yt_shorts",
                            "shorts",
                            "fb_reels",
                            "youtube_16x9"
                        ]
                    },
                    "targetPlatform": {
                        "type": "string",
                        "enum": ["universal", "ig_reels", "tiktok", "yt_shorts", "fb_reels"]
                    },
                    "checkGraphics": { "type": "boolean" },
                    "autoRepair": { "type": "boolean" },
                    "runPhysics": { "type": "boolean" },
                    "physicsArgs": { "type": "object" }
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
        "cleanup_residual_gaps" => execute_cleanup_residual_gaps(doc, current_revision, args, ctx),
        "verify_cut_seams" => execute_verify_cut_seams(doc, current_revision, args, ctx),
        "verify_visual_composition" => {
            execute_verify_visual_composition(doc, current_revision, args, ctx)
        }
        "verify_export_file" => execute_verify_export_file(doc, current_revision, args, ctx),
        "run_qa_and_physics" => execute_run_qa_and_physics(doc, current_revision, args, ctx),
        _ => Err(ToolError::not_found(format!(
            "Unknown verification tool `{name}`"
        ))),
    }
}

fn execute_run_qa_and_physics(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let platform = args["targetPlatform"]
        .as_str()
        .or_else(|| args["platform"].as_str())
        .unwrap_or("generic");
    let check_graphics = args["checkGraphics"].as_bool().unwrap_or(true);
    let auto_repair = args["autoRepair"].as_bool().unwrap_or(false);
    let run_physics = args["runPhysics"].as_bool().unwrap_or(false);

    let mut mutated = false;
    let mut physics_summary = None;
    let mut physics_dry_run_issues: Vec<Value> = Vec::new();

    if run_physics {
        let p_args = args
            .get("physicsArgs")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if auto_repair {
            let phys = crate::physics::execute_tool(doc, current_revision, &p_args, ctx)?;
            if phys.mutated {
                mutated = true;
            }
            physics_summary = Some(json!({
                "mutated": phys.mutated,
                "wouldMutate": phys.mutated,
                "dryRun": false,
                "summary": phys
                    .payload
                    .get("summary")
                    .or_else(|| phys.payload.get("report"))
                    .cloned()
                    .unwrap_or(Value::Null),
            }));
        } else {
            let mut scratch = doc.clone();
            let phys = crate::physics::execute_tool(&mut scratch, current_revision, &p_args, ctx)?;
            let report_val = phys
                .payload
                .get("summary")
                .or_else(|| phys.payload.get("report"))
                .cloned()
                .unwrap_or(Value::Null);
            if phys.mutated {
                physics_dry_run_issues.push(json!({
                    "kind": "physics_repairs_available",
                    "wouldMutate": true,
                    "summaryPills": phys.payload["report"]["summaryPills"].clone(),
                    "cutsCoalesced": phys.payload["report"]["cutsCoalesced"].clone(),
                    "gapsCleaned": phys.payload["report"]["gapsCleaned"].clone(),
                    "seamsRepaired": phys.payload["report"]["seamsRepaired"].clone(),
                    "overlapsRepaired": phys.payload["report"]["overlapsRepaired"].clone(),
                    "note": "Dry-run only because autoRepair is false; re-run with autoRepair: true to apply deterministic physics repairs.",
                }));
            }
            physics_summary = Some(json!({
                "mutated": false,
                "wouldMutate": phys.mutated,
                "dryRun": true,
                "summary": report_val,
            }));
        }
    }

    let seams = execute_verify_cut_seams(
        doc,
        current_revision,
        &json!({ "autoRepair": auto_repair }),
        ctx,
    )?;
    if seams.mutated {
        mutated = true;
    }
    let visuals = execute_verify_visual_composition(
        doc,
        current_revision,
        &json!({ "platform": platform, "autoRepair": auto_repair }),
        ctx,
    )?;
    if visuals.mutated {
        mutated = true;
    }
    let audio = super::perception::execute(
        doc,
        current_revision,
        "verify_audio_mix",
        &json!({ "autoRepair": auto_repair }),
        ctx,
    )?;
    if audio.mutated {
        mutated = true;
    }
    // Keep reported revision aligned with the single atomic +1 transaction revision bump.
    let final_rev = if mutated {
        current_revision + 1
    } else {
        current_revision
    };

    let seam_issues = seams.payload["findings"]
        .as_array()
        .or_else(|| seams.payload["issues"].as_array())
        .cloned()
        .unwrap_or_default();
    let visual_issues = visuals.payload["findings"]
        .as_array()
        .or_else(|| visuals.payload["issues"].as_array())
        .cloned()
        .unwrap_or_default();
    let audio_issues = audio.payload["findings"]
        .as_array()
        .or_else(|| audio.payload["issues"].as_array())
        .cloned()
        .unwrap_or_default();
    let seams_ok = seam_issues.is_empty();
    let visuals_ok = visual_issues.is_empty();
    let audio_ok = audio.payload["passed"]
        .as_bool()
        .unwrap_or(audio_issues.is_empty());

    let mut remaining = Vec::new();
    for i in &seam_issues {
        remaining.push(json!({ "domain": "seams", "issue": i }));
    }
    for i in &visual_issues {
        remaining.push(json!({ "domain": "visuals", "issue": i }));
    }
    for i in &audio_issues {
        remaining.push(json!({ "domain": "audioMix", "issue": i }));
    }
    for i in &physics_dry_run_issues {
        remaining.push(json!({ "domain": "physics", "issue": i }));
    }

    let mut graphics_issues = Vec::new();
    if check_graphics {
        for g in &doc.project.graphic_assets {
            let is_placed = doc
                .project
                .media_overlays
                .iter()
                .any(|o| o.graphic_asset_id.as_deref() == Some(g.id.as_str()));
            if !is_placed {
                continue;
            }
            match &g.render_status {
                crate::model::graphic::GraphicRenderState::Failed { .. } => {
                    let item = json!({
                        "kind": "graphic_render_failed",
                        "graphicId": g.id,
                        "sourceRevision": g.source_revision,
                    });
                    graphics_issues.push(item.clone());
                    remaining.push(json!({ "domain": "graphics", "issue": item }));
                }
                crate::model::graphic::GraphicRenderState::Unrendered => {
                    let item = json!({
                        "kind": "graphic_unrendered",
                        "graphicId": g.id,
                        "sourceRevision": g.source_revision,
                    });
                    graphics_issues.push(item.clone());
                    remaining.push(json!({ "domain": "graphics", "issue": item }));
                }
                _ => {}
            }
        }
    }
    let graphics_ok = graphics_issues.is_empty();
    let physics_ok = physics_dry_run_issues.is_empty();

    let mut audio_compact = serde_json::Map::new();
    audio_compact.insert("passed".into(), json!(audio_ok));
    if let Some(v) = audio.payload.get("voiceIntegratedLufs") {
        audio_compact.insert("voiceLufs".into(), v.clone());
    }
    if let Some(v) = audio.payload.get("voiceToMusicSeparationDb") {
        audio_compact.insert("separationDb".into(), v.clone());
    }
    if let Some(v) = audio.payload.get("overallTruePeakDbtp") {
        audio_compact.insert("peakDbtp".into(), v.clone());
    }

    let mut report = json!({
        "status": if seams_ok && visuals_ok && audio_ok && graphics_ok && physics_ok { "passed" } else { "needs_review" },
        "platform": platform,
        "revision": final_rev,
        "seams": { "passed": seams_ok, "issues": seam_issues.len() },
        "visuals": { "passed": visuals_ok, "issues": visual_issues.len() },
        "graphics": { "passed": graphics_ok, "issues": graphics_issues.len() },
        "audioMix": Value::Object(audio_compact),
        "autoRepaired": mutated,
        "remainingIssues": remaining,
    });
    if let Some(p) = physics_summary {
        report["physics"] = p;
    }

    Ok(ToolOutcome {
        payload: report,
        mutated,
        undo_label: if mutated {
            "QA & physics auto-repair".into()
        } else {
            String::new()
        },
    })
}

pub(crate) fn load_silence_for_source(
    doc: &Document,
    source_id: SourceId,
    ctx: &ToolContext<'_>,
) -> Option<Arc<SilenceMap>> {
    if let Some(map) = ctx.silences.and_then(|m| m.get(&source_id)) {
        return Some(Arc::clone(map));
    }
    let cache_root = ctx.cache_root?;
    let source = doc.project.sources().iter().find(|s| s.id == source_id)?;
    let cache = crate::audio::cache::ProjectCache::new(cache_root, doc.project.id).ok()?;
    let paths = cache.source(source.id, &source.file_fingerprint).ok()?;
    SilenceMap::read_cached(&paths.silence)
        .ok()
        .map(|s| Arc::new(s.clamped_to(source.duration)))
}

fn execute_cleanup_residual_gaps(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let filter_source = args["sourceId"].as_str();
    let max_residual_ms = args["maxResidualMs"].as_i64().unwrap_or(450);
    let keep_margin_ms = args["keepMarginMs"].as_i64().unwrap_or(120);

    let mut working = doc.clone();
    let mut added_count = 0usize;
    let mut total_removed_ms = 0i64;

    for source in doc.project.sources() {
        if let Some(req) = filter_source
            && source.id.as_uuid().to_string() != req
        {
            continue;
        }
        if doc.cuts.excluded_sources().contains(&source.id) {
            continue;
        }
        let Some(silence) = load_silence_for_source(doc, source.id, ctx) else {
            continue;
        };
        let existing = working.cuts.for_source(source.id).to_vec();
        let report = cleanup_residual_gaps(
            source,
            &existing,
            &silence,
            &working.words,
            max_residual_ms,
            keep_margin_ms,
        );
        for cut in report.added_cuts {
            let cut_id = cut.id;
            if working.cuts.add(cut).is_ok() {
                let _ = working
                    .cuts
                    .set_status(cut_id, crate::model::cut::CutStatus::Approved);
                added_count += 1;
            }
        }
        total_removed_ms += report.total_removed_ms;
    }

    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let mutated = added_count > 0;
    if mutated {
        *doc = working;
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "addedCuts": added_count,
            "removedMs": total_removed_ms,
            "maxResidualMs": max_residual_ms,
            "keepMarginMs": keep_margin_ms
        }),
        mutated,
        undo_label: if added_count == 1 {
            "Clean up leftover pause".into()
        } else {
            format!("Clean up {added_count} leftover pauses")
        },
    })
}

#[derive(Clone, Debug)]
struct SeamIssue {
    cut_id: crate::model::CutId,
    source_id: SourceId,
    start_ms: i64,
    end_ms: i64,
    clipped_start_word: Option<String>,
    clipped_end_word: Option<String>,
    loud_start_splice: bool,
    loud_end_splice: bool,
    start_dbfs: Option<f32>,
    end_dbfs: Option<f32>,
}

fn inspect_cut_seams(
    doc: &Document,
    filter_source: Option<&str>,
    ctx: &ToolContext<'_>,
) -> Vec<SeamIssue> {
    use crate::audio::silence::WINDOW_FLICKS;
    use crate::time::FLICKS_PER_SECOND as FPS;

    let mut issues = Vec::new();
    for source in doc.project.sources() {
        if let Some(req) = filter_source
            && source.id.as_uuid().to_string() != req
        {
            continue;
        }
        if doc.cuts.excluded_sources().contains(&source.id) {
            continue;
        }
        let silence = load_silence_for_source(doc, source.id, ctx);
        let words: Vec<&crate::model::word::Word> = doc
            .words
            .iter()
            .filter(|w| w.source_id == source.id)
            .collect();

        for cut in doc.cuts.for_source(source.id) {
            if !cut.removes_footage() {
                continue;
            }
            let clipped_start = words
                .iter()
                .find(|w| w.range.start() < cut.range.start() && cut.range.start() < w.range.end())
                .map(|w| w.text.clone());
            let clipped_end = words
                .iter()
                .find(|w| w.range.start() < cut.range.end() && cut.range.end() < w.range.end())
                .map(|w| w.text.clone());

            let (mut start_dbfs, mut end_dbfs) = (None, None);
            let (mut loud_start, mut loud_end) = (false, false);
            if let Some(map) = silence.as_deref()
                && !map.loudness_dbfs.is_empty()
            {
                let hot_threshold = map.speech_level_dbfs - 10.0;
                if cut.range.start().0 > 0 {
                    let idx = ((cut.range.start().0 / WINDOW_FLICKS).max(0) as usize)
                        .min(map.loudness_dbfs.len().saturating_sub(1));
                    let db = map.loudness_dbfs[idx];
                    start_dbfs = Some(db);
                    if db > hot_threshold {
                        loud_start = true;
                    }
                }
                if cut.range.end() < source.duration {
                    let idx = ((cut.range.end().0 / WINDOW_FLICKS).max(0) as usize)
                        .min(map.loudness_dbfs.len().saturating_sub(1));
                    let db = map.loudness_dbfs[idx];
                    end_dbfs = Some(db);
                    if db > hot_threshold {
                        loud_end = true;
                    }
                }
            }

            if clipped_start.is_some() || clipped_end.is_some() || loud_start || loud_end {
                issues.push(SeamIssue {
                    cut_id: cut.id,
                    source_id: source.id,
                    start_ms: cut.range.start().0 * 1000 / FPS,
                    end_ms: cut.range.end().0 * 1000 / FPS,
                    clipped_start_word: clipped_start,
                    clipped_end_word: clipped_end,
                    loud_start_splice: loud_start,
                    loud_end_splice: loud_end,
                    start_dbfs,
                    end_dbfs,
                });
            }
        }
    }
    issues
}

fn execute_verify_cut_seams(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    use crate::rules::edges::resolve_cut_edges;
    use crate::time::TimeRange;

    let filter_source = args["sourceId"].as_str();
    let auto_repair = args["autoRepair"].as_bool().unwrap_or(false);
    let snap_window_ms = args["snapWindowMs"].as_i64().unwrap_or(80);

    let initial_issues = inspect_cut_seams(doc, filter_source, ctx);
    let mut repaired_count = 0usize;

    if auto_repair && !initial_issues.is_empty() {
        let mut working = doc.clone();
        for issue in &initial_issues {
            let Some(source) = working
                .project
                .sources()
                .iter()
                .find(|s| s.id == issue.source_id)
                .cloned()
            else {
                continue;
            };
            let Some(cut) = working.cuts.get(issue.cut_id).cloned() else {
                continue;
            };
            if cut.locked {
                continue;
            }
            // Pull cut edges inward out of any clipped surviving word first.
            let mut start = cut.range.start();
            let mut end = cut.range.end();
            for w in working.words.iter().filter(|w| w.source_id == source.id) {
                if w.range.start() < start && start < w.range.end() {
                    start = w.range.end();
                }
                if w.range.start() < end && end < w.range.end() {
                    end = w.range.start();
                }
            }
            let Ok(unclipped) = TimeRange::new(start, end) else {
                continue;
            };
            let silence = load_silence_for_source(&working, source.id, ctx);
            let candidate = resolve_cut_edges(
                &source,
                unclipped,
                silence.as_deref(),
                &working.words,
                snap_window_ms,
            )
            .map(|r| r.range)
            .unwrap_or(unclipped);
            if candidate != cut.range && working.cuts.set_range(cut.id, candidate).is_ok() {
                repaired_count += 1;
            }
        }
        if repaired_count > 0 {
            working
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            *doc = working;
        }
    }

    // Re-verify once after bounded repair (never more than 1 repair pass).
    let remaining = if repaired_count > 0 {
        inspect_cut_seams(doc, filter_source, ctx)
    } else {
        initial_issues
    };

    let findings: Vec<Value> = remaining
        .iter()
        .map(|i| {
            json!({
                "cutId": i.cut_id.as_uuid().to_string(),
                "sourceId": i.source_id.as_uuid().to_string(),
                "startMs": i.start_ms,
                "endMs": i.end_ms,
                "clippedStartWord": i.clipped_start_word,
                "clippedEndWord": i.clipped_end_word,
                "loudStartSplice": i.loud_start_splice,
                "loudEndSplice": i.loud_end_splice,
                "startDbfs": i.start_dbfs,
                "endDbfs": i.end_dbfs,
                "needsHumanAudition": true
            })
        })
        .collect();

    let mutated = repaired_count > 0;
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "status": if findings.is_empty() { "passed" } else { "needs_review" },
            "repairedCount": repaired_count,
            "remainingIssues": findings.len(),
            "findings": findings
        }),
        mutated,
        undo_label: if repaired_count == 1 {
            "Repair 1 cut join".into()
        } else {
            format!("Repair {repaired_count} cut joins")
        },
    })
}

fn rect_contains(x: f64, y: f64, rx: f64, ry: f64, rw: f64, rh: f64) -> bool {
    x >= rx && x <= rx + rw && y >= ry && y <= ry + rh
}

fn relative_luminance(rgb: u32) -> f64 {
    let r = f64::from((rgb >> 16) & 0xff) / 255.0;
    let g = f64::from((rgb >> 8) & 0xff) / 255.0;
    let b = f64::from(rgb & 0xff) / 255.0;
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn safe_text_bounds(canvas: crate::model::project::ProjectCanvas) -> (f64, f64, f64, f64) {
    match canvas {
        // 9:16 vertical social UI safe zone (avoids top header, right action column, bottom caption bar)
        crate::model::project::ProjectCanvas::Vertical9x16 => (0.06, 0.86, 0.12, 0.78),
        _ => (0.05, 0.96, 0.05, 0.92),
    }
}

fn overlapping_source_ids_for_timed_text(
    doc: &Document,
    text: &crate::model::timed_text::TimedText,
) -> Vec<String> {
    if !text.is_sequence_clock() && text.anchored_word_id.is_none() {
        return vec![text.source_id.clone()];
    }
    let windows = text.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words);
    if windows.is_empty() {
        return if text.source_id.is_empty() {
            Vec::new()
        } else {
            vec![text.source_id.clone()]
        };
    }
    let mut out = Vec::new();
    if let Ok(tl_map) = crate::cutlist::mapping::TimelineMap::for_project(&doc.project, &doc.cuts) {
        for iv in tl_map.selectable() {
            let span = iv.end.saturating_sub(iv.start);
            if span <= 0 {
                continue;
            }
            let iv_start = iv.edited_offset;
            let iv_end = iv_start.saturating_add(span);
            if windows.iter().any(|&(ws, we)| ws < iv_end && iv_start < we)
                && !out.contains(&iv.source_id)
            {
                out.push(iv.source_id);
            }
        }
    }
    if out.is_empty() && !text.source_id.is_empty() {
        out.push(text.source_id.clone());
    }
    out
}

fn audit_visual_composition(
    doc: &Document,
    filter_source: Option<&str>,
    ctx: &ToolContext<'_>,
) -> Vec<Value> {
    audit_visual_composition_for_platform(doc, filter_source, "generic", ctx)
}

fn audit_visual_composition_for_platform(
    doc: &Document,
    filter_source: Option<&str>,
    platform: &str,
    ctx: &ToolContext<'_>,
) -> Vec<Value> {
    use crate::model::project::ProjectCanvas;
    use crate::recording::telemetry::{MouseTelemetryTrack, load_source_telemetry};
    use crate::time::FLICKS_PER_SECOND as FPS;

    let mut findings = Vec::new();
    let is_portrait = doc.project.canvas == ProjectCanvas::Vertical9x16;

    // 1. Check camera PIP occlusion against active zoom focus points and click clusters.
    for edits in &doc.project.recording_layouts {
        if let Some(req) = filter_source
            && edits.source_id != req
        {
            continue;
        }
        let Some(source) = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == edits.source_id)
        else {
            continue;
        };
        let telemetry: Option<MouseTelemetryTrack> =
            load_source_telemetry(doc.project.id, source, ctx.cache_root);
        let clusters = telemetry
            .as_ref()
            .map(|t| t.click_clusters(2500 * (FPS / 1000), 0.25))
            .unwrap_or_default();

        for (idx, sec) in edits.sections.iter().enumerate() {
            let scene = if is_portrait {
                &sec.layout.portrait
            } else {
                &sec.layout.landscape
            };
            if !(scene.screen.visible && scene.camera.visible) {
                continue;
            }
            let cam = &scene.camera;
            for zoom in doc
                .project
                .zoom_sections
                .iter()
                .filter(|z| z.source_id == edits.source_id)
            {
                if zoom.start_flicks < sec.range.end
                    && zoom.end_flicks > sec.range.start
                    && rect_contains(
                        zoom.focus_x,
                        zoom.focus_y,
                        cam.x,
                        cam.y,
                        cam.width,
                        cam.height,
                    )
                {
                    let suggested =
                        crate::tools::layouts::non_occluding_pip_corner(zoom.focus_x, zoom.focus_y);
                    findings.push(json!({
                        "kind": "pip_occludes_zoom_focus",
                        "sourceId": edits.source_id,
                        "sectionIndex": idx,
                        "zoomId": zoom.id,
                        "focusX": zoom.focus_x,
                        "focusY": zoom.focus_y,
                        "suggestedCorner": suggested
                    }));
                }
            }
            for cluster in &clusters {
                if cluster.start_flicks < sec.range.end
                    && cluster.end_flicks > sec.range.start
                    && rect_contains(
                        f64::from(cluster.center_x),
                        f64::from(cluster.center_y),
                        cam.x,
                        cam.y,
                        cam.width,
                        cam.height,
                    )
                {
                    let suggested = crate::tools::layouts::non_occluding_pip_corner(
                        f64::from(cluster.center_x),
                        f64::from(cluster.center_y),
                    );
                    findings.push(json!({
                        "kind": "pip_occludes_click_target",
                        "sourceId": edits.source_id,
                        "sectionIndex": idx,
                        "clickX": cluster.center_x,
                        "clickY": cluster.center_y,
                        "suggestedCorner": suggested
                    }));
                }
            }
        }
    }

    // 2. Check TimedText safe margins & readability contrast.
    let (min_x, max_right, min_y, max_y) = safe_text_bounds(doc.project.canvas);
    for text in &doc.project.timed_texts {
        let overlapping_sources = overlapping_source_ids_for_timed_text(doc, text);
        if let Some(req) = filter_source
            && !overlapping_sources.iter().any(|s| s == req)
        {
            continue;
        }
        if text.x < min_x - 1e-6
            || text.x + text.width > max_right + 1e-6
            || text.y < min_y - 1e-6
            || text.y > max_y + 1e-6
        {
            findings.push(json!({
                "kind": "unsafe_text_margin",
                "textId": text.id,
                "sourceId": text.source_id,
                "x": text.x,
                "y": text.y,
                "width": text.width,
                "safeBounds": {
                    "minX": min_x,
                    "maxRight": max_right,
                    "minY": min_y,
                    "maxY": max_y
                }
            }));
        }
        let luma = relative_luminance(text.style.foreground_rgb);
        if text.style.background_opacity < 0.25 && (0.20..=0.75).contains(&luma) {
            findings.push(json!({
                "kind": "low_contrast_text",
                "textId": text.id,
                "sourceId": text.source_id,
                "luminance": luma,
                "backgroundOpacity": text.style.background_opacity
            }));
        }
    }

    // 3. Check simultaneous TimedText overlap geometry on the same source.
    let texts = &doc.project.timed_texts;
    for i in 0..texts.len() {
        let a = &texts[i];
        if let Some(req) = filter_source
            && !overlapping_source_ids_for_timed_text(doc, a)
                .iter()
                .any(|s| s == req)
        {
            continue;
        }
        for b in texts.iter().skip(i + 1) {
            let time_overlaps = if a.is_sequence_clock()
                || b.is_sequence_clock()
                || a.anchored_word_id.is_some()
                || b.anchored_word_id.is_some()
            {
                let win_a = a.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words);
                let win_b = b.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words);
                win_a
                    .iter()
                    .any(|&(sa, ea)| win_b.iter().any(|&(sb, eb)| sa < eb && sb < ea))
            } else {
                a.source_id == b.source_id
                    && a.start_flicks < b.end_flicks
                    && b.start_flicks < a.end_flicks
            };
            let x_overlaps = a.x < b.x + b.width && b.x < a.x + a.width;
            let y_collides = (a.y - b.y).abs() < 0.08;
            if time_overlaps && x_overlaps && y_collides {
                findings.push(json!({
                    "kind": "overlapping_timed_text",
                    "sourceId": a.source_id,
                    "firstTextId": a.id,
                    "textId": b.id,
                    "firstY": a.y,
                    "secondY": b.y
                }));
            }
        }
    }

    // 4. Check ClipAnimation foreground layers for safe horizontal margins and bottom-caption overlap.
    let (anim_min_x, anim_max_right) = if doc.project.is_portrait_9x16() {
        (0.08_f64, 0.92_f64)
    } else {
        (0.05_f64, 0.95_f64)
    };
    let captions_at_bottom = doc.captions.enabled
        && (doc
            .captions
            .style
            .position
            .trim()
            .eq_ignore_ascii_case("bottom")
            || doc
                .captions
                .visuals
                .style
                .as_ref()
                .is_some_and(|a| a.position.y >= 0.62));
    for anim in &doc.project.animations {
        let sid_str = anim.scope.source.as_uuid().to_string();
        if let Some(req) = filter_source
            && sid_str != req
        {
            continue;
        }
        for layer in &anim.scene.layers {
            // Skip intentional full-bleed backdrops
            if layer.width >= 0.99 && layer.height >= 0.99 {
                continue;
            }
            // Inspect visible resting keyframes (opacity >= 0.5)
            for key in layer.keys.iter().filter(|k| k.opacity >= 0.5) {
                let half_w = (layer.width * key.scale) * 0.5;
                let left = key.x - half_w;
                let right = key.x + half_w;
                if left < anim_min_x - 1e-4 || right > anim_max_right + 1e-4 {
                    findings.push(json!({
                        "kind": "unsafe_animation_margin",
                        "sourceId": sid_str,
                        "title": anim.scene.title,
                        "layerName": layer.name,
                        "left": left,
                        "right": right,
                        "safeBounds": { "minX": anim_min_x, "maxRight": anim_max_right }
                    }));
                    break;
                }
                if doc.project.is_portrait_9x16() && captions_at_bottom && key.y > 0.72 {
                    findings.push(json!({
                        "kind": "animation_overlaps_bottom_captions",
                        "sourceId": sid_str,
                        "title": anim.scene.title,
                        "layerName": layer.name,
                        "y": key.y
                    }));
                    break;
                }
            }
        }
    }
    // 5. Platform HUD keep-out zones & Vision faceBox occlusion checks (Batch 8).
    check_platform_and_face_zones(doc, filter_source, platform, ctx, &mut findings);
    findings
}

#[allow(clippy::too_many_arguments)]
fn rects_overlap(ax: f64, ay: f64, aw: f64, ah: f64, bx: f64, by: f64, bw: f64, bh: f64) -> bool {
    ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
}

/// Official 5-platform `1080×1920` vertical `9:16` safe-zone geometry (`ugli-lite-ui-mockup.html` `SAFE_ZONES`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlatformSafeZoneSpec {
    pub id: &'static str,
    pub short_label: &'static str,
    pub badge: &'static str,
    pub top_pct: f64,
    pub bottom_pct: f64,
    pub ad_bottom_pct: f64,
    pub left_pct: f64,
    pub right_rail_pct: f64,
    pub rail_start_top_pct: f64,
}

pub const PLATFORM_SAFE_ZONES_9X16: &[PlatformSafeZoneSpec] = &[
    PlatformSafeZoneSpec {
        id: "universal",
        short_label: "All Platforms",
        badge: "UNIVERSAL SAFE · 835×1152",
        top_pct: 15.0,
        bottom_pct: 25.0,
        ad_bottom_pct: 35.0,
        left_pct: 6.0,
        right_rail_pct: 17.2,
        rail_start_top_pct: 43.0,
    },
    PlatformSafeZoneSpec {
        id: "ig_reels",
        short_label: "IG Reels",
        badge: "INSTAGRAM REELS",
        top_pct: 14.0,
        bottom_pct: 22.0,
        ad_bottom_pct: 35.0,
        left_pct: 6.0,
        right_rail_pct: 12.6,
        rail_start_top_pct: 48.0,
    },
    PlatformSafeZoneSpec {
        id: "tiktok",
        short_label: "TikTok",
        badge: "TIKTOK CREATIVE SPEC",
        top_pct: 12.5,
        bottom_pct: 22.5,
        ad_bottom_pct: 34.4,
        left_pct: 6.0,
        right_rail_pct: 15.6,
        rail_start_top_pct: 43.7,
    },
    PlatformSafeZoneSpec {
        id: "yt_shorts",
        short_label: "YT Shorts",
        badge: "YOUTUBE SHORTS",
        top_pct: 15.0,
        bottom_pct: 21.0,
        ad_bottom_pct: 35.0,
        left_pct: 5.0,
        right_rail_pct: 17.2,
        rail_start_top_pct: 39.0,
    },
    PlatformSafeZoneSpec {
        id: "fb_reels",
        short_label: "FB Reels",
        badge: "FACEBOOK REELS",
        top_pct: 14.0,
        bottom_pct: 25.0,
        ad_bottom_pct: 35.0,
        left_pct: 6.0,
        right_rail_pct: 13.2,
        rail_start_top_pct: 46.0,
    },
];

pub fn resolve_platform_safe_zone_9x16(platform: &str) -> Option<&'static PlatformSafeZoneSpec> {
    let id = match platform.trim().to_ascii_lowercase().as_str() {
        "universal" | "all" | "all_platforms" => "universal",
        "ig_reels" | "reels" | "instagram_reels" => "ig_reels",
        "tiktok" => "tiktok",
        "yt_shorts" | "shorts" | "youtube_shorts" => "yt_shorts",
        "fb_reels" | "facebook_reels" => "fb_reels",
        _ => return None,
    };
    PLATFORM_SAFE_ZONES_9X16.iter().find(|z| z.id == id)
}

pub fn platform_safe_zones_json() -> Value {
    let mut map = serde_json::Map::new();
    for z in PLATFORM_SAFE_ZONES_9X16 {
        map.insert(
            z.id.to_owned(),
            json!({
                "id": z.id,
                "shortLabel": z.short_label,
                "badge": z.badge,
                "topPct": z.top_pct,
                "bottomPct": z.bottom_pct,
                "adBottomPct": z.ad_bottom_pct,
                "leftPct": z.left_pct,
                "rightRailPct": z.right_rail_pct,
                "railStartTopPct": z.rail_start_top_pct,
            }),
        );
    }
    Value::Object(map)
}

fn build_hud_zones_for_platform(platform: &str) -> Vec<(&'static str, f64, f64, f64, f64)> {
    let mut hud_zones: Vec<(&'static str, f64, f64, f64, f64)> = Vec::new();
    if matches!(platform, "reels" | "shorts") {
        hud_zones.push(("right_action_column", 0.85, 0.45, 0.15, 0.43));
        hud_zones.push(("bottom_chrome", 0.0, 0.82, 1.0, 0.18));
        hud_zones.push(("top_chrome", 0.0, 0.0, 1.0, 0.11));
    } else if let Some(spec) = resolve_platform_safe_zone_9x16(platform) {
        let right_w = spec.right_rail_pct / 100.0;
        let rail_y = spec.rail_start_top_pct / 100.0;
        let bot_h = spec.bottom_pct / 100.0;
        let top_h = spec.top_pct / 100.0;
        hud_zones.push((
            "right_action_column",
            (1.0 - right_w).clamp(0.0, 1.0),
            rail_y,
            right_w,
            (1.0 - rail_y - bot_h).max(0.25),
        ));
        hud_zones.push((
            "bottom_chrome",
            0.0,
            (1.0 - bot_h).clamp(0.0, 1.0),
            1.0,
            bot_h,
        ));
        hud_zones.push(("top_chrome", 0.0, 0.0, 1.0, top_h));
    } else if platform == "youtube_16x9" {
        hud_zones.push(("bottom_scrub_bar", 0.0, 0.88, 1.0, 0.12));
        hud_zones.push(("top_right_cards", 0.84, 0.0, 0.16, 0.14));
    }
    hud_zones
}

/// Project a source-frame normalized `[0..1]` face box into the target canvas `[0..1]` space
/// according to the source's active `AmbientBlur`, `Fill`, or `Fit` reframing so safe-zone and
/// caption-occlusion QA checks match the actual rendered pixels.
fn project_source_face_to_canvas(
    doc: &Document,
    src: &crate::model::source::Source,
    face: super::perception::NormalizedRect,
) -> super::perception::NormalizedRect {
    use crate::export::movie::geometry::{
        MovieSize, compute_ambient_blur_geometry, movie_canvas_size, place_movie_source,
    };
    use crate::media::face_onnx::{ReframeBackdropMode, focus_to_fill_offset};
    use crate::model::source::FramingMode;

    let first_sz = doc.project.sources().first().map(|s| {
        let (w, h) = s.effective_display_size();
        MovieSize {
            width: f64::from(w.max(1)),
            height: f64::from(h.max(1)),
        }
    });
    let inc_sz = doc
        .project
        .sources()
        .iter()
        .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
        .map(|s| {
            let (w, h) = s.effective_display_size();
            MovieSize {
                width: f64::from(w.max(1)),
                height: f64::from(h.max(1)),
            }
        });
    let canvas = movie_canvas_size(doc.project.canvas, first_sz, inc_sz, false);
    let cw = (canvas.width.round() as u32).max(2);
    let ch = (canvas.height.round() as u32).max(2);
    let sid_str = src.id.as_uuid().to_string();
    let reframe = doc
        .project
        .reframe_tracks
        .iter()
        .find(|rt| rt.source_id == sid_str && rt.enabled && !rt.keyframes.is_empty());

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
    let src_size = MovieSize {
        width: f64::from(disp_w),
        height: f64::from(disp_h),
    };

    let (x0_px, y0_px, x1_px, y1_px) = if src.framing.mode == FramingMode::Fill
        && let Some(track) = reframe
        && track.backdrop_mode == ReframeBackdropMode::AmbientBlur
    {
        let (eff_w, eff_h) = src.effective_display_size();
        let geom = compute_ambient_blur_geometry(
            eff_w,
            eff_h,
            cw,
            ch,
            track.framing_height_ratio.unwrap_or(0.62),
        );
        let (fx, _) = track.focus_at_ms(track.keyframes[0].time_ms as f64);
        let extra_x = geom.fg_scaled_width.saturating_sub(geom.fg_crop_width);
        let crop_x = (fx.clamp(0.0, 1.0) * f64::from(geom.fg_scaled_width)
            - 0.5 * f64::from(geom.fg_crop_width))
        .clamp(0.0, f64::from(extra_x));
        let sw = f64::from(geom.fg_scaled_width);
        let sh = f64::from(geom.fg_scaled_height);
        let ox = f64::from(geom.fg_overlay_x);
        let oy = f64::from(geom.fg_overlay_y);
        (
            ox + face.x * sw - crop_x,
            oy + face.y * sh,
            ox + (face.x + face.width) * sw - crop_x,
            oy + (face.y + face.height) * sh,
        )
    } else {
        let mut framing = src.framing.clone();
        let base_p = place_movie_source(src_size, canvas, framing.clone());
        if framing.mode == FramingMode::Fill
            && let Some(track) = reframe
        {
            let (fx, fy) = track.focus_at_ms(track.keyframes[0].time_ms as f64);
            framing.offset_x = focus_to_fill_offset(fx, base_p.scaled_width, cw);
            framing.offset_y = focus_to_fill_offset(fy, base_p.scaled_height, ch);
        }
        let p = place_movie_source(src_size, canvas, framing);
        let sw = f64::from(p.scaled_width);
        let sh = f64::from(p.scaled_height);
        match src.framing.mode {
            FramingMode::Fill => {
                let cx = f64::from(p.crop_x);
                let cy = f64::from(p.crop_y);
                (
                    face.x * sw - cx,
                    face.y * sh - cy,
                    (face.x + face.width) * sw - cx,
                    (face.y + face.height) * sh - cy,
                )
            }
            FramingMode::Fit => {
                let px = f64::from(p.pad_x);
                let py = f64::from(p.pad_y);
                (
                    px + face.x * sw,
                    py + face.y * sh,
                    px + (face.x + face.width) * sw,
                    py + (face.y + face.height) * sh,
                )
            }
        }
    };

    let cwf = f64::from(cw);
    let chf = f64::from(ch);
    let nx0 = (x0_px / cwf).clamp(0.0, 1.0);
    let ny0 = (y0_px / chf).clamp(0.0, 1.0);
    let nx1 = (x1_px / cwf).clamp(nx0, 1.0);
    let ny1 = (y1_px / chf).clamp(ny0, 1.0);
    super::perception::NormalizedRect {
        x: (nx0 * 10_000.0).round() / 10_000.0,
        y: (ny0 * 10_000.0).round() / 10_000.0,
        width: ((nx1 - nx0) * 10_000.0).round() / 10_000.0,
        height: ((ny1 - ny0) * 10_000.0).round() / 10_000.0,
    }
}

fn check_platform_and_face_zones(
    doc: &Document,
    filter_source: Option<&str>,
    platform: &str,
    ctx: &ToolContext<'_>,
    findings: &mut Vec<Value>,
) {
    let hud_zones = build_hud_zones_for_platform(platform);

    let mut face_cache: std::collections::BTreeMap<
        String,
        Option<super::perception::NormalizedRect>,
    > = std::collections::BTreeMap::new();
    for src in doc.project.sources() {
        let sid = src.id.as_uuid().to_string();
        if let Some(req) = filter_source
            && sid != req
        {
            continue;
        }
        let face = super::perception::ensure_subject_framing_for_source(doc, src, ctx)
            .filter(|f| f.face_detected)
            .and_then(|f| f.face_box)
            .map(|fb| project_source_face_to_canvas(doc, src, fb));
        face_cache.insert(sid, face);
    }

    // Check TimedText overlays against platform HUD zones and faceBox.
    for text in &doc.project.timed_texts {
        let overlapping_sources = overlapping_source_ids_for_timed_text(doc, text);
        if let Some(req) = filter_source
            && !overlapping_sources.iter().any(|s| s == req)
        {
            continue;
        }
        let est_h = (text.style.size / 1080.0 * 1.4).clamp(0.05, 0.18);
        for &(zone_name, zx, zy, zw, zh) in &hud_zones {
            if rects_overlap(text.x, text.y, text.width, est_h, zx, zy, zw, zh) {
                findings.push(json!({
                    "kind": "platform_hud_occlusion",
                    "platform": platform,
                    "zone": zone_name,
                    "elementKind": "timed_text",
                    "textId": text.id,
                    "sourceId": text.source_id,
                    "x": text.x,
                    "y": text.y,
                    "width": text.width
                }));
            }
        }
        if !text.behind_subject {
            for sid in &overlapping_sources {
                if let Some(req) = filter_source
                    && sid != req
                {
                    continue;
                }
                if let Some(Some(face)) = face_cache.get(sid)
                    && rects_overlap(
                        text.x,
                        text.y,
                        text.width,
                        est_h,
                        face.x,
                        face.y,
                        face.width,
                        face.height,
                    )
                {
                    findings.push(json!({
                        "kind": "face_occlusion",
                        "elementKind": "timed_text",
                        "textId": text.id,
                        "sourceId": sid,
                        "faceBox": face
                    }));
                    break;
                }
            }
        }
    }

    // Check foreground ClipAnimation layers against platform HUD zones and faceBox.
    for anim in &doc.project.animations {
        let sid = anim.scope.source.as_uuid().to_string();
        if let Some(req) = filter_source
            && sid != req
        {
            continue;
        }
        for layer in &anim.scene.layers {
            if layer.width >= 0.99 && layer.height >= 0.99 {
                continue;
            }
            for key in layer.keys.iter().filter(|k| k.opacity >= 0.5) {
                let lw = (layer.width * key.scale).clamp(0.02, 1.0);
                let lh = (layer.height * key.scale).clamp(0.02, 1.0);
                let lx = key.x - lw * 0.5;
                let ly = key.y - lh * 0.5;
                let mut hud_hit = false;
                for &(zone_name, zx, zy, zw, zh) in &hud_zones {
                    if rects_overlap(lx, ly, lw, lh, zx, zy, zw, zh) {
                        findings.push(json!({
                            "kind": "platform_hud_occlusion",
                            "platform": platform,
                            "zone": zone_name,
                            "elementKind": "animation",
                            "animationId": anim.stable_id(),
                            "layerName": layer.name,
                            "sourceId": sid,
                        }));
                        hud_hit = true;
                        break;
                    }
                }
                if !anim.behind_subject
                    && let Some(Some(face)) = face_cache.get(&sid)
                    && rects_overlap(lx, ly, lw, lh, face.x, face.y, face.width, face.height)
                {
                    findings.push(json!({
                        "kind": "face_occlusion",
                        "elementKind": "animation",
                        "animationId": anim.stable_id(),
                        "layerName": layer.name,
                        "sourceId": sid,
                        "faceBox": face
                    }));
                    break;
                }
                if hud_hit {
                    break;
                }
            }
        }
    }

    // Check MediaOverlay motion-graphic placements (`graphic_asset_id`) against platform HUD zones and faceBox.
    for ovl in doc
        .project
        .media_overlays
        .iter()
        .filter(|o| o.graphic_asset_id.is_some())
    {
        if let Some(req) = filter_source
            && ovl.source_id != req
        {
            continue;
        }
        let is_full_frame_graphic = ovl
            .graphic_asset_id
            .as_deref()
            .and_then(|gid| doc.project.graphic_assets.iter().find(|g| g.id == gid))
            .is_some_and(|g| {
                matches!(
                    g.kind,
                    crate::model::graphic::GraphicKind::FullFrameScene
                        | crate::model::graphic::GraphicKind::StingerTransition
                )
            });
        let center_x = ovl.x + 0.5;
        let center_y = ovl.y + 0.5;
        let est_w = (0.68 * ovl.scale).clamp(0.10, 1.0);
        let est_h = (0.24 * ovl.scale).clamp(0.08, 1.0);
        let bx = center_x - est_w * 0.5;
        let by = center_y - est_h * 0.5;
        let is_non_default_pos = (ovl.x.abs() > 0.02) || (ovl.y.abs() > 0.02);
        if is_non_default_pos && !is_full_frame_graphic {
            for &(zone_name, zx, zy, zw, zh) in &hud_zones {
                if rects_overlap(bx, by, est_w, est_h, zx, zy, zw, zh) {
                    findings.push(json!({
                        "kind": "platform_hud_occlusion",
                        "platform": platform,
                        "zone": zone_name,
                        "elementKind": "motion_graphic",
                        "placementId": ovl.id,
                        "graphicId": ovl.graphic_asset_id,
                        "xNorm": center_x,
                        "yNorm": center_y,
                    }));
                }
            }
        }
        if !ovl.behind_subject
            && !is_full_frame_graphic
            && let Some(Some(face)) = face_cache.get(&ovl.source_id)
            && rects_overlap(
                bx,
                by,
                est_w,
                est_h,
                face.x,
                face.y,
                face.width,
                face.height,
            )
        {
            findings.push(json!({
                "kind": "face_occlusion",
                "elementKind": "motion_graphic",
                "placementId": ovl.id,
                "graphicId": ovl.graphic_asset_id,
                "sourceId": ovl.source_id,
                "faceBox": face,
            }));
        }
    }

    // `bang-motion` max-2-text-tier anti-PPT clutter check: flag > 2 simultaneous TimedText overlays.
    if doc.project.timed_texts.len() > 2 {
        for anchor_tt in &doc.project.timed_texts {
            let win_a =
                anchor_tt.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words);
            let Some(&(probe_start, probe_end)) = win_a.first() else {
                continue;
            };
            let mid = probe_start + (probe_end.saturating_sub(probe_start)) / 2;
            let concurrent = doc
                .project
                .timed_texts
                .iter()
                .filter(|other| {
                    other
                        .resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words)
                        .iter()
                        .any(|&(s, e)| s <= mid && mid < e)
                })
                .count();
            if concurrent > 2 {
                findings.push(json!({
                    "kind": "typography_tier_clutter",
                    "concurrentTextCount": concurrent,
                    "maxAllowedTiers": 2,
                    "sampleEditedMs": (mid as f64 / crate::time::FLICKS_PER_SECOND as f64 * 1000.0).round() as i64,
                }));
                break;
            }
        }
    }

    // Check active caption position against 5-platform `SAFE_ZONES` bottom HUD chrome,
    // plus face-overlap and Depth Hero subject-matte checks across ALL platforms (including `generic`).
    if doc.captions.enabled {
        let cap_y = doc
            .captions
            .style
            .y_norm
            .or_else(|| doc.captions.visuals.style.as_ref().map(|s| s.position.y))
            .unwrap_or_else(|| {
                if doc.captions.style.position.eq_ignore_ascii_case("top") {
                    0.14
                } else if doc.captions.style.position.eq_ignore_ascii_case("center") {
                    0.50
                } else {
                    0.71
                }
            });
        if let Some(spec) = resolve_platform_safe_zone_9x16(platform) {
            // Match `ugli-lite-ui-mockup.html` `checkSafeZoneCollisions`: `yPos + 4% > 100 - bottomPct` -> `maxSafeY = (100 - bottomPct - 4) / 100`.
            let max_safe_y = ((100.0 - spec.bottom_pct - 4.0) / 100.0).clamp(0.45, 0.85);
            if cap_y > max_safe_y + 1e-6 {
                findings.push(json!({
                    "kind": "platform_hud_occlusion",
                    "platform": platform,
                    "zone": "bottom_chrome",
                    "elementKind": "captions",
                    "captionY": cap_y,
                    "maxSafeY": max_safe_y
                }));
            }
        }

        let any_face_detected = face_cache.values().any(|f| f.is_some());
        let mut ort_dirs: Vec<std::path::PathBuf> = Vec::new();
        if let Some(res) = ctx.resources {
            ort_dirs.push(res.join("lib"));
            ort_dirs.push(res.join("onnxruntime"));
            ort_dirs.push(res.to_path_buf());
        }
        let ort_refs: Vec<&std::path::Path> = ort_dirs.iter().map(|p| p.as_path()).collect();
        let is_depth_hero = doc
            .captions
            .style
            .viral_preset
            .as_deref()
            .and_then(crate::captions::viral::canonical_viral_caption_preset)
            == Some("cap.depth_hero");
        if is_depth_hero
            && (!any_face_detected
                || crate::onnx_runtime::locate_onnxruntime_dylib(&ort_refs).is_none())
        {
            findings.push(json!({
                "kind": "depth_hero_without_subject_matte",
                "elementKind": "captions",
                "preset": "cap.depth_hero",
                "faceDataAvailable": any_face_detected,
                "message": "Depth Hero behind-subject captions require a detected speaker matte, but face/subject matting is unavailable; text would render over the speaker."
            }));
        }
        for (sid, face_opt) in &face_cache {
            if let Some(face) = face_opt
                && rects_overlap(
                    0.12,
                    (cap_y - 0.04).clamp(0.0, 1.0),
                    0.76,
                    0.08,
                    face.x,
                    face.y,
                    face.width,
                    face.height,
                )
            {
                findings.push(json!({
                    "kind": "caption_face_occlusion",
                    "elementKind": "captions",
                    "sourceId": sid,
                    "captionY": cap_y,
                    "faceBox": face
                }));
                break;
            }
        }

        // Verify post-`xfade` caption-to-voice clock alignment (`<= 80 ms` drift threshold).
        if doc.project.sequence_instances.is_empty()
            && let Ok(clk) =
                crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
        {
            let body_start_ms = clk.video_body_start_ms(&doc.project);
            let mut worst_drift: Option<(f64, String, String)> = None;
            for cue in crate::captions::cues(doc)
                .into_iter()
                .filter(|c| !c.removed)
            {
                let Some(sid) = uuid::Uuid::parse_str(&cue.source)
                    .ok()
                    .and_then(|u| crate::model::SourceId::try_from(u).ok())
                else {
                    continue;
                };
                if cue.edit_end <= cue.edit_start + 1e-4 {
                    continue;
                }
                for w in &cue.words {
                    let Some(ws_sec) = w.edit_start else {
                        continue;
                    };
                    // Skip words whose start/end was clamped to `cue.edit_end` by the subtitle
                    // non-overlap pass across `xfade` transition handoff windows.
                    if ws_sec >= cue.edit_end - 1e-4
                        || w.edit_end.is_some_and(|we| we <= ws_sec + 1e-4)
                    {
                        continue;
                    }
                    let expected_ms =
                        (clk.source_to_rendered_for_span(sid, w.start, 0.5 * (w.start + w.end))
                            - body_start_ms)
                            .max(0.0);
                    let drift_ms = (ws_sec * 1000.0 - expected_ms).abs();
                    if drift_ms > 80.0
                        && worst_drift
                            .as_ref()
                            .is_none_or(|(prev, _, _)| drift_ms > *prev)
                    {
                        worst_drift = Some((drift_ms, cue.id.clone(), w.id.clone()));
                    }
                }
            }
            if let Some((max_drift_ms, cue_id, word_id)) = worst_drift {
                findings.push(json!({
                    "kind": "caption_audio_sync_drift",
                    "elementKind": "captions",
                    "cueId": cue_id,
                    "wordId": word_id,
                    "maxDriftMs": (max_drift_ms * 10.0).round() / 10.0,
                    "thresholdMs": 80.0,
                }));
            }
        }
    }
}

pub(crate) fn inspect_spatial_composition_report(
    doc: &Document,
    platform: &str,
    time_ms: Option<f64>,
    placement_filter: Option<&str>,
    ctx: &ToolContext<'_>,
) -> Value {
    let mut findings = audit_visual_composition_for_platform(doc, None, platform, ctx);
    let mut face_data_available = false;
    let mut used_heuristic_fallback = false;
    let mut primary_projected_face: Option<super::perception::NormalizedRect> = None;
    for src in doc.project.sources() {
        if doc.cuts.excluded_sources().contains(&src.id) {
            continue;
        }
        match super::perception::ensure_subject_framing_for_source(doc, src, ctx) {
            Some(f) if f.face_detected && f.face_box.is_some() => {
                face_data_available = true;
                if primary_projected_face.is_none()
                    && let Some(fb) = f.face_box
                {
                    primary_projected_face = Some(project_source_face_to_canvas(doc, src, fb));
                }
            }
            Some(f)
                if f.detector.as_deref() == Some("heuristic")
                    || (f.sampled_frames == 0 && !f.face_detected) =>
            {
                used_heuristic_fallback = true;
            }
            Some(_) => {}
            None => {
                used_heuristic_fallback = true;
            }
        }
    }
    let mut warnings: Vec<String> = Vec::new();
    if !face_data_available && used_heuristic_fallback && !doc.project.sources().is_empty() {
        warnings.push(
            "Face detection data was unavailable (heuristic fallback); face-overlap checks could not inspect a real speaker face box."
                .into(),
        );
    }
    if let Some(pid) = placement_filter.map(str::trim).filter(|s| !s.is_empty()) {
        findings.retain(|f| {
            f.get("placementId").and_then(Value::as_str) == Some(pid)
                || f.get("elementKind").and_then(Value::as_str) == Some("captions")
        });
    }
    if let Some(t_ms) = time_ms.filter(|t| t.is_finite() && *t >= 0.0) {
        let t_flicks = ((t_ms / 1000.0) * crate::time::FLICKS_PER_SECOND as f64).round() as i64;
        findings.retain(|f| match f.get("elementKind").and_then(Value::as_str) {
            Some("timed_text") => f
                .get("textId")
                .and_then(Value::as_str)
                .and_then(|tid| doc.project.timed_texts.iter().find(|t| t.id == tid))
                .is_none_or(|tt| {
                    tt.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words)
                        .iter()
                        .any(|&(s, e)| s <= t_flicks && t_flicks <= e)
                }),
            Some("motion_graphic") => f
                .get("placementId")
                .and_then(Value::as_str)
                .and_then(|pid| doc.project.media_overlays.iter().find(|o| o.id == pid))
                .is_none_or(|ovl| {
                    let win = ovl.resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
                    (win.start_ms as f64) <= t_ms && t_ms <= (win.end_ms as f64)
                }),
            _ => true,
        });
    }
    let spec_json = resolve_platform_safe_zone_9x16(platform).map(|z| {
        let safe_w_px = if z.id == "universal" {
            835u32
        } else {
            ((100.0 - z.left_pct - z.right_rail_pct) * 10.8).round() as u32
        };
        let safe_h_px = ((100.0 - z.top_pct - z.bottom_pct) * 19.2).round() as u32;
        json!({
            "id": z.id,
            "shortLabel": z.short_label,
            "badge": z.badge,
            "topPct": z.top_pct,
            "bottomPct": z.bottom_pct,
            "leftPct": z.left_pct,
            "rightRailPct": z.right_rail_pct,
            "railStartTopPct": z.rail_start_top_pct,
            "safeWidthPx": safe_w_px,
            "safeHeightPx": safe_h_px,
            "maxSafeCaptionY": ((100.0 - z.bottom_pct - 4.0) / 100.0),
        })
    });
    json!({
        "platform": platform,
        "safeZone": spec_json,
        "allPlatformsSafeZones": platform_safe_zones_json(),
        "timeMs": time_ms,
        "faceDataAvailable": face_data_available,
        "faceDetected": face_data_available,
        "faceBox": primary_projected_face,
        "passed": findings.is_empty(),
        "issueCount": findings.len(),
        "findings": findings,
        "warnings": warnings,
    })
}

fn execute_verify_visual_composition(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    use crate::model::recording_layout::{PictureLayout, PipCorner};

    let filter_source = args["sourceId"].as_str();
    let platform = args["targetPlatform"]
        .as_str()
        .or_else(|| args["platform"].as_str())
        .unwrap_or("generic");
    let auto_repair = args["autoRepair"].as_bool().unwrap_or(false);
    let initial = audit_visual_composition_for_platform(doc, filter_source, platform, ctx);
    let mut repaired = 0usize;

    if auto_repair && !initial.is_empty() {
        let mut working = doc.clone();
        let (min_x, max_right, min_y, max_y) = safe_text_bounds(working.project.canvas);

        for finding in &initial {
            match finding["kind"].as_str() {
                Some("pip_occludes_zoom_focus" | "pip_occludes_click_target") => {
                    if let (Some(sid), Some(idx), Some(corner_val)) = (
                        finding["sourceId"].as_str(),
                        finding["sectionIndex"].as_u64().map(|v| v as usize),
                        finding.get("suggestedCorner"),
                    ) && let Ok(corner) = serde_json::from_value::<PipCorner>(corner_val.clone())
                        && let Some(edits) = working
                            .project
                            .recording_layouts
                            .iter_mut()
                            .find(|e| e.source_id == sid)
                        && let Some(sec) = edits.sections.get_mut(idx)
                    {
                        let next_layout = PictureLayout::preset_pip_corner(corner);
                        if sec.layout != next_layout {
                            sec.layout = next_layout;
                            repaired += 1;
                        }
                    }
                }
                Some("unsafe_text_margin") => {
                    if let Some(tid) = finding["textId"].as_str()
                        && let Some(t) = working
                            .project
                            .timed_texts
                            .iter_mut()
                            .find(|item| item.id == tid)
                    {
                        let max_w = (max_right - min_x).max(0.06);
                        t.width = t.width.clamp(0.06, max_w);
                        t.x = t.x.clamp(min_x, (max_right - t.width).max(min_x));
                        t.y = t.y.clamp(min_y, max_y);
                        repaired += 1;
                    }
                }
                Some("low_contrast_text") => {
                    if let Some(tid) = finding["textId"].as_str()
                        && let Some(t) = working
                            .project
                            .timed_texts
                            .iter_mut()
                            .find(|item| item.id == tid)
                        && t.style.background_opacity < 0.55
                    {
                        t.style.background_opacity = 0.55;
                        repaired += 1;
                    }
                }
                Some("overlapping_timed_text") => {
                    if let (Some(tid), Some(first_y)) =
                        (finding["textId"].as_str(), finding["firstY"].as_f64())
                        && let Some(t) = working
                            .project
                            .timed_texts
                            .iter_mut()
                            .find(|item| item.id == tid)
                    {
                        let step = 0.11;
                        let candidate = if first_y + step <= max_y {
                            (first_y + step).clamp(min_y, max_y)
                        } else {
                            (first_y - step).clamp(min_y, max_y)
                        };
                        if (t.y - candidate).abs() > 1e-6 {
                            t.y = candidate;
                            repaired += 1;
                        }
                    }
                }
                Some("platform_hud_occlusion")
                    if finding["elementKind"].as_str() == Some("captions") =>
                {
                    if let Some(max_safe_y) = finding["maxSafeY"].as_f64() {
                        let clamped_y = (max_safe_y - 0.01).clamp(0.45, 0.82);
                        let mut next_style = working.captions.style.clone();
                        next_style.y_norm = Some(clamped_y);
                        if let Ok((next_caps, _)) = crate::captions::edit::apply(
                            &working,
                            crate::captions::edit::Operation::Style {
                                value: next_style.clone(),
                            },
                        ) {
                            working.captions = next_caps;
                            repaired += 1;
                        } else {
                            working.captions.style = next_style;
                            if let Some(ref mut vis) = working.captions.visuals.style {
                                vis.position.y = clamped_y;
                            }
                            repaired += 1;
                        }
                    }
                }
                Some("depth_hero_without_subject_matte") => {
                    let prev_font = working.captions.style.font_id.clone();
                    let mut next_style = working.captions.style.clone();
                    next_style.viral_preset = Some("cap.pop_bounce".into());
                    if let Ok((mut next_caps, _)) = crate::captions::edit::apply(
                        &working,
                        crate::captions::edit::Operation::Style {
                            value: next_style.clone(),
                        },
                    ) {
                        next_caps.style.font_id = prev_font;
                        working.captions = next_caps;
                    } else {
                        working.captions.style = next_style;
                    }
                    repaired += 1;
                }
                Some("caption_face_occlusion") => {
                    let face_bottom = finding["faceBox"]["y"].as_f64().unwrap_or(0.25)
                        + finding["faceBox"]["height"].as_f64().unwrap_or(0.30);
                    let max_safe_y = resolve_platform_safe_zone_9x16(platform)
                        .map(|s| ((100.0 - s.bottom_pct - 4.0) / 100.0).clamp(0.45, 0.85))
                        .unwrap_or(0.71);
                    let target_y = if face_bottom + 0.05 <= max_safe_y {
                        (face_bottom + 0.05).clamp(0.14, max_safe_y)
                    } else {
                        max_safe_y
                    };
                    let prev_font = working.captions.style.font_id.clone();
                    let mut next_style = working.captions.style.clone();
                    next_style.y_norm = Some(target_y);
                    if let Ok((mut next_caps, _)) = crate::captions::edit::apply(
                        &working,
                        crate::captions::edit::Operation::Style {
                            value: next_style.clone(),
                        },
                    ) {
                        next_caps.style.font_id = prev_font;
                        working.captions = next_caps;
                    } else {
                        working.captions.style = next_style;
                        if let Some(ref mut vis) = working.captions.visuals.style {
                            vis.position.y = target_y;
                        }
                    }
                    repaired += 1;
                }
                _ => {}
            }
        }
        // Re-check simultaneous title overlaps once after safe-margin clamping so clamping
        // one title into the safe zone cannot leave it stacked on top of a sibling title.
        let post_clamp = audit_visual_composition(&working, filter_source, ctx);
        for finding in &post_clamp {
            if finding["kind"].as_str() == Some("overlapping_timed_text")
                && let (Some(tid), Some(first_y)) =
                    (finding["textId"].as_str(), finding["firstY"].as_f64())
                && let Some(t) = working
                    .project
                    .timed_texts
                    .iter_mut()
                    .find(|item| item.id == tid)
            {
                let step = 0.11;
                let candidate = if first_y + step <= max_y {
                    (first_y + step).clamp(min_y, max_y)
                } else {
                    (first_y - step).clamp(min_y, max_y)
                };
                if (t.y - candidate).abs() > 1e-6 {
                    t.y = candidate;
                    repaired += 1;
                }
            }
        }
        if repaired > 0 {
            working
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            *doc = working;
        }
    }

    let remaining = if repaired > 0 {
        audit_visual_composition_for_platform(doc, filter_source, platform, ctx)
    } else {
        initial
    };
    let mutated = repaired > 0;
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "platform": platform,
            "status": if remaining.is_empty() { "passed" } else { "needs_review" },
            "repairedCount": repaired,
            "remainingIssues": remaining.len(),
            "findings": remaining
        }),
        mutated,
        undo_label: if repaired == 1 {
            "Fix 1 layout or text issue".into()
        } else {
            format!("Fix {repaired} layout & text issues")
        },
    })
}

fn resolve_media_binary(name: &str, ctx: &ToolContext<'_>) -> std::path::PathBuf {
    if let Ok(tools) = super::delivery::locate_media_tools(ctx) {
        match name {
            "ffmpeg" => return tools.ffmpeg,
            "ffprobe" => return tools.ffprobe,
            _ => {}
        }
    }
    std::path::PathBuf::from(crate::media::locate::platform_exe_name(name))
}

fn parse_stream_duration_ms(stream: &Value, format_duration_ms: Option<i64>) -> Option<i64> {
    stream["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|sec| (sec * 1000.0).round() as i64)
        .or(format_duration_ms)
}

fn subtract_intervals(mut segs: Vec<(i64, i64)>, excl: (i64, i64)) -> Vec<(i64, i64)> {
    let (ex_s, ex_e) = excl;
    if ex_e <= ex_s {
        return segs;
    }
    let mut out = Vec::with_capacity(segs.len() + 1);
    for (a, b) in segs.drain(..) {
        if b <= ex_s || a >= ex_e {
            out.push((a, b));
        } else {
            if a < ex_s {
                out.push((a, ex_s));
            }
            if b > ex_e {
                out.push((ex_e, b));
            }
        }
    }
    out
}

fn intentional_slate_windows_ms(doc: &Document, actual_total_ms: Option<i64>) -> Vec<(i64, i64)> {
    use crate::model::slate::SlatePosition;
    if doc.project.slate_clips.is_empty() {
        return Vec::new();
    }
    let margin = 85i64;
    let mut windows = Vec::new();
    let mut start_cursor = 0i64;
    for s in doc
        .project
        .slate_clips
        .iter()
        .filter(|s| s.position == SlatePosition::Start)
    {
        let dur = i64::from(s.duration_ms.max(300));
        windows.push(((start_cursor - margin).max(0), start_cursor + dur + margin));
        start_cursor += dur;
    }
    let end_total: i64 = doc
        .project
        .slate_clips
        .iter()
        .filter(|s| s.position == SlatePosition::End)
        .map(|s| i64::from(s.duration_ms.max(300)))
        .sum();
    if end_total > 0 {
        let timeline_end = actual_total_ms.unwrap_or_else(|| {
            crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
                .map(|c| c.rendered_duration_ms.round() as i64)
                .unwrap_or(end_total)
        });
        windows.push((
            (timeline_end - end_total - margin).max(0),
            timeline_end + margin,
        ));
    }
    windows
}

fn execute_verify_export_file(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    use std::path::Path;
    use std::process::Command;

    let file_path = args["filePath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("`filePath` must be a non-empty path"))?;
    super::security::SandboxPolicy::from_env_or_os(false)
        .validate_read_path(file_path)
        .map_err(|e| match e {
            super::security::SecurityError::Io(_) => {
                ToolError::not_found(format!("Export file not found: `{file_path}`"))
            }
            other => ToolError::from(other),
        })?;
    let path = Path::new(file_path);
    if !path.is_file() {
        return Err(ToolError::not_found(format!(
            "Export file not found: `{file_path}`"
        )));
    }

    let expected_duration_ms = args["expectedDurationMs"].as_i64();
    let max_av_delta_ms = args["maxAvDeltaMs"].as_i64().unwrap_or(50).clamp(10, 500);
    let max_black_ms = args["maxBlackDurationMs"]
        .as_i64()
        .unwrap_or(500)
        .clamp(100, 10_000);

    let ffprobe_bin = resolve_media_binary("ffprobe", ctx);
    let probe_out = Command::new(&ffprobe_bin)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .map_err(|e| ToolError::internal(format!("Failed to execute ffprobe: {e}")))?;
    if !probe_out.status.success() {
        return Err(ToolError::invalid(format!(
            "ffprobe failed on `{file_path}`: {}",
            String::from_utf8_lossy(&probe_out.stderr).trim()
        )));
    }
    let probe: Value = serde_json::from_slice(&probe_out.stdout)
        .map_err(|e| ToolError::internal(format!("Failed to parse ffprobe JSON: {e}")))?;

    let format_duration_ms = probe["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|sec| (sec * 1000.0).round() as i64);
    let streams = probe["streams"].as_array().cloned().unwrap_or_default();
    let video_stream = streams.iter().find(|s| s["codec_type"] == "video");
    let audio_stream = streams.iter().find(|s| s["codec_type"] == "audio");

    let video_dur_ms = video_stream.and_then(|s| parse_stream_duration_ms(s, format_duration_ms));
    let audio_dur_ms = audio_stream.and_then(|s| parse_stream_duration_ms(s, format_duration_ms));
    let av_delta_ms = match (video_dur_ms, audio_dur_ms) {
        (Some(v), Some(a)) => Some((v - a).abs()),
        _ => None,
    };

    // Run single-pass ffmpeg blackdetect + loudnorm analysis.
    let ffmpeg_bin = resolve_media_binary("ffmpeg", ctx);
    let black_sec = f64::from(max_black_ms as u32) / 1000.0;
    let mut ff_cmd = Command::new(&ffmpeg_bin);
    ff_cmd.args(["-hide_banner", "-nostats", "-i"]).arg(path);
    ff_cmd.args(["-vf", &format!("blackdetect=d={black_sec:.3}:pix_th=0.10")]);
    if audio_stream.is_some() {
        ff_cmd.args(["-af", "loudnorm=I=-14:TP=-1.0:LRA=11:print_format=json"]);
    }
    ff_cmd.args(["-f", "null", "-"]);
    let ff_out = ff_cmd
        .output()
        .map_err(|e| ToolError::internal(format!("Failed to execute ffmpeg QC pass: {e}")))?;
    let stderr = String::from_utf8_lossy(&ff_out.stderr);

    // Parse blackdetect intervals (excluding intentional dark Obsidian `#141416` `SlateClip` windows)
    let slate_windows = intentional_slate_windows_ms(doc, video_dur_ms.or(format_duration_ms));
    let mut black_segments: Vec<Value> = Vec::new();
    for line in stderr.lines() {
        if line.contains("black_start:") {
            let parse_key = |key: &str| -> Option<f64> {
                let start = line.find(key)? + key.len();
                let rest = &line[start..];
                let token = rest.split_whitespace().next()?;
                token.parse::<f64>().ok()
            };
            if let (Some(bs), Some(be), Some(_bd)) = (
                parse_key("black_start:"),
                parse_key("black_end:"),
                parse_key("black_duration:"),
            ) {
                let raw_s = (bs * 1000.0).round() as i64;
                let raw_e = (be * 1000.0).round() as i64;
                let mut rem = vec![(raw_s, raw_e)];
                for &win in &slate_windows {
                    rem = subtract_intervals(rem, win);
                }
                for (rs, re) in rem {
                    if re - rs >= max_black_ms {
                        black_segments.push(json!({
                            "startMs": rs,
                            "endMs": re,
                            "durationMs": re - rs
                        }));
                    }
                }
            }
        }
    }

    // Parse loudnorm JSON block from ffmpeg stderr
    let mut loudness_lufs: Option<f64> = None;
    let mut true_peak_dbtp: Option<f64> = None;
    if let (Some(start), Some(end)) = (stderr.rfind('{'), stderr.rfind('}'))
        && end > start
        && let Ok(ln) = serde_json::from_str::<Value>(&stderr[start..=end])
    {
        loudness_lufs = ln["input_i"].as_str().and_then(|s| s.parse::<f64>().ok());
        true_peak_dbtp = ln["input_tp"].as_str().and_then(|s| s.parse::<f64>().ok());
    }

    let mut checks: Vec<Value> = Vec::new();
    let mut all_passed = true;
    let mut push_check = |id: &str, label: &str, passed: bool, detail: String| {
        if !passed {
            all_passed = false;
        }
        checks.push(json!({
            "id": id,
            "label": label,
            "passed": passed,
            "detail": detail
        }));
    };

    push_check(
        "video_stream",
        "Video stream valid",
        video_stream.is_some(),
        video_stream.map_or_else(
            || "No video stream found".into(),
            |v| {
                format!(
                    "{} {}x{}",
                    v["codec_name"].as_str().unwrap_or("video"),
                    v["width"].as_i64().unwrap_or(0),
                    v["height"].as_i64().unwrap_or(0)
                )
            },
        ),
    );

    if let Some(delta) = av_delta_ms {
        push_check(
            "av_sync",
            "Audio & video in sync",
            delta <= max_av_delta_ms,
            format!("A/V stream duration delta: {delta}ms (limit {max_av_delta_ms}ms)"),
        );
    }

    if let (Some(expected), Some(actual)) = (expected_duration_ms, format_duration_ms) {
        let diff = (actual - expected).abs();
        push_check(
            "duration_match",
            "Export duration matches timeline",
            diff <= 250,
            format!("Actual {actual}ms vs expected {expected}ms (delta {diff}ms)"),
        );
    }

    push_check(
        "black_frames",
        "No unexpected black frames",
        black_segments.is_empty(),
        if black_segments.is_empty() {
            "0 black-frame intervals detected".into()
        } else {
            format!("{} black-frame interval(s) detected", black_segments.len())
        },
    );

    if let Some(tp) = true_peak_dbtp {
        let ok = tp <= -0.5;
        push_check(
            "audio_peak",
            "No audio clipping",
            ok,
            format!("True peak {tp:.2} dBTP (limit -0.50 dBTP)"),
        );
    }

    if let Some(lufs) = loudness_lufs {
        let ok = lufs >= -35.0;
        push_check(
            "audio_loudness",
            "Audible loudness level",
            ok,
            format!("Integrated loudness {lufs:.1} LUFS"),
        );
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "status": if all_passed { "passed" } else { "failed" },
            "filePath": file_path,
            "durationMs": format_duration_ms,
            "avDeltaMs": av_delta_ms,
            "blackSegments": black_segments,
            "loudnessLufs": loudness_lufs,
            "truePeakDbtp": true_peak_dbtp,
            "checks": checks
        }),
        mutated: false,
        undo_label: String::new(),
    })
}
