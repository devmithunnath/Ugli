//! Atomic multi-domain batch mutations (`apply_project_edits`).
use std::path::{Path, PathBuf};

use super::{
    MAX_BATCH_OPERATIONS, ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec,
    lookup_idempotency, record_idempotency,
};
use crate::{
    audio::{cache::ProjectCache, silence::SilenceMap},
    captions::{
        Style as CaptionStyle, Term,
        edit::{self, Correction, Operation as CaptionOp},
    },
    history::CutDelta,
    model::{
        CutId, SourceId,
        animation::{ClipAnimation, ClipScope},
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::ProjectCanvas,
        recording_layout::{PictureLayout, PictureRange},
        source::{FramingMode, Source, SourceFraming},
        timed_text::{TextChange, TextStackOrder, TimedText},
    },
    project::Document,
    rules::{coalesce, speech_edges},
    time::{FLICKS_PER_SECOND, Time, TimeRange},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};
use uuid::Uuid;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "apply_project_edits".into(),
        description: "Apply 1 to 200 mixed full-domain project operations (cuts, restores, split_clip, transitions, zooms, color filters, video effects, voice polish/enhance, A2 music/SFX audio clips, animations, motion graphics, style packs, freeze frames, slates, canvas, framing, layouts, timed text, Billboard layers, captions, transcript, glossary) as one atomic, single-undo revision with optional expectedRevision, idempotencyKey, and dryRun preview.".into(),
        read_only: false,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "required": ["operations"],
            "properties": {
                "expectedRevision": {"type": "integer", "minimum": 0},
                "idempotencyKey": {"type": "string", "minLength": 1, "maxLength": 128},
                "label": {"type": "string", "minLength": 1, "maxLength": 120},
                "dryRun": {
                    "type": "boolean",
                    "description": "Validate all operations, resolve seams & audio anchors, and return preview receipts, changeSummary, and warnings without mutating the project or advancing revision."
                },
                "operations": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_BATCH_OPERATIONS,
                    "items": {
                        "type": "object",
                        "required": ["op"],
                        "properties": {
                            "op": { "type": "string" }
                        }
                    }
                }
            },
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchArgs {
    expected_revision: Option<u64>,
    idempotency_key: Option<String>,
    label: Option<String>,
    #[serde(default)]
    dry_run: bool,
    operations: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MsRange {
    start_ms: f64,
    end_ms: f64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum BatchOp {
    #[serde(rename_all = "camelCase")]
    CutByWords {
        source_id: String,
        from_word_id: String,
        to_word_id: String,
        #[serde(default)]
        reason: Option<CutReason>,
        #[serde(default = "default_true")]
        approve: bool,
        #[serde(default)]
        note: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    CutByTime {
        source_id: String,
        start_ms: f64,
        end_ms: f64,
        #[serde(default)]
        reason: Option<CutReason>,
        #[serde(default = "default_true")]
        approve: bool,
        #[serde(default)]
        note: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SetCutStatus { cut_id: String, status: CutStatus },
    #[serde(rename_all = "camelCase")]
    RestoreRange {
        source_id: String,
        start_ms: f64,
        end_ms: f64,
    },
    #[serde(rename_all = "camelCase")]
    TrimCut {
        cut_id: String,
        #[serde(default)]
        start_ms: Option<f64>,
        #[serde(default)]
        end_ms: Option<f64>,
    },
    #[serde(rename_all = "camelCase")]
    TrimClipEdge {
        source_id: String,
        clip_start_flicks: i64,
        clip_end_flicks: i64,
        trim_start: bool,
        target_flicks: i64,
    },
    #[serde(rename_all = "camelCase")]
    SplitClip { source_id: String, at_ms: f64 },
    #[serde(rename_all = "camelCase")]
    ReorderClips { source_ids: Vec<String> },
    #[serde(rename_all = "camelCase")]
    ReorderTimedText { id: String, order: String },
    #[serde(rename_all = "camelCase")]
    SetCaptionStyle { style: Value },
    #[serde(rename_all = "camelCase")]
    ImportSubtitles {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        content: Option<String>,
        #[serde(default)]
        format: Option<String>,
        #[serde(default)]
        language: Option<String>,
        #[serde(default = "default_edited_clock")]
        clock: String,
        #[serde(default)]
        source_id: Option<String>,
        #[serde(default = "default_true")]
        replace_transcript: bool,
    },
    #[serde(rename_all = "camelCase")]
    SetCanvas { canvas: ProjectCanvas },
    #[serde(rename_all = "camelCase")]
    SetSourceFraming {
        source_id: String,
        mode: FramingMode,
        #[serde(default)]
        offset_x: f64,
        #[serde(default)]
        offset_y: f64,
        #[serde(default)]
        rotation_override: u16,
    },
    #[serde(rename_all = "camelCase")]
    SetRecordingLayout {
        source_id: String,
        #[serde(default)]
        ranges: Option<Vec<MsRange>>,
        #[serde(default)]
        layout: Option<Box<PictureLayout>>,
    },
    #[serde(rename_all = "camelCase")]
    UpsertTimedText {
        text: Box<TimedText>,
        #[serde(default)]
        order: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    DeleteTimedText { id: String },
    #[serde(rename_all = "camelCase")]
    SetClipAnimation {
        scope: ClipScope,
        #[serde(default)]
        animation: Option<ClipAnimation>,
    },
    #[serde(rename_all = "camelCase")]
    SetCaptionsEnabled { enabled: bool },
    EditBillboardLayer {
        layer: crate::model::billboard::LayerEdit,
    },
    #[serde(rename_all = "camelCase")]
    CaptionOp { operation: CaptionOp },
    #[serde(rename_all = "camelCase")]
    CorrectTranscript { corrections: Vec<Correction> },
    #[serde(rename_all = "camelCase")]
    AddGlossaryTerm { term: Term },
}

fn default_true() -> bool {
    true
}

fn default_edited_clock() -> String {
    "edited".into()
}

fn parse_source_id(doc: &Document, raw: &str) -> ToolResult<Source> {
    let uuid = Uuid::parse_str(raw.trim())
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    let id = SourceId::try_from(uuid)
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    doc.project
        .sources()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{raw}`.")))
}

fn ms_to_flicks(ms: f64) -> ToolResult<i64> {
    if !ms.is_finite() || ms < 0.0 {
        return Err(ToolError::invalid(
            "Time in milliseconds must be non-negative and finite.",
        ));
    }
    let flicks = (ms * (FLICKS_PER_SECOND as f64) / 1000.0).round();
    if !flicks.is_finite() || flicks > (i64::MAX / 2) as f64 {
        return Err(ToolError::invalid("Time value exceeds supported range."));
    }
    Ok(flicks as i64)
}

fn insert_cut_range(
    doc: &mut Document,
    source: &Source,
    target_range: TimeRange,
    reason: CutReason,
    approve: bool,
    note: Option<String>,
) -> ToolResult<CutId> {
    let frame_flicks = source.frame_rate.frame_duration().0;
    if target_range.end() > source.duration {
        return Err(ToolError::invalid("Cut range exceeds source duration."));
    }
    if target_range.duration().0 < frame_flicks {
        return Err(ToolError::invalid(
            "Cut range is shorter than one video frame.",
        ));
    }
    let overlapping: Vec<Cut> = doc
        .cuts
        .for_source(source.id)
        .iter()
        .filter(|c| c.range.overlaps(target_range))
        .cloned()
        .collect();
    if overlapping.iter().any(|c| c.locked) {
        return Err(ToolError::conflict(
            "Cut range overlaps a locked cut. Unlock it first.",
        ));
    }
    let mut final_range = target_range;
    let mut deltas = Vec::new();
    for old in overlapping {
        let mut remaining = Vec::new();
        for piece in old.range.subtract(final_range) {
            if piece.duration().0 >= frame_flicks {
                remaining.push(piece);
            } else if piece.duration().0 > 0
                && old.removes_footage()
                && let Ok(expanded) = TimeRange::new(
                    final_range.start().min(piece.start()),
                    final_range.end().max(piece.end()),
                )
            {
                final_range = expanded;
            }
        }
        let mut iter = remaining.into_iter();
        deltas.push(CutDelta {
            before: Some(old.clone()),
            after: iter.next().map(|r| old.fragment(r, old.id)),
        });
        for extra in iter {
            deltas.push(CutDelta {
                before: None,
                after: Some(old.fragment(extra, CutId::new())),
            });
        }
    }
    let mut cut = Cut::new(
        source.id,
        final_range,
        reason,
        CutOrigin::Ai,
        Confidence::Sure,
    );
    cut.status = if approve {
        CutStatus::Approved
    } else {
        CutStatus::Proposed
    };
    cut.user_edited = true;
    cut.prompt_version = Some("Agent".into());
    cut.note = note.map(|s| s.chars().take(240).collect());
    let new_id = cut.id;
    deltas.push(CutDelta {
        before: None,
        after: Some(cut),
    });
    doc.cuts
        .restore_batch(&deltas)
        .map_err(|e| ToolError::conflict(format!("Could not insert cut: {e}")))?;
    Ok(new_id)
}

fn restore_cut_range(doc: &mut Document, source: &Source, range: TimeRange) -> ToolResult<usize> {
    let frame_flicks = source.frame_rate.frame_duration().0;
    let overlapping: Vec<Cut> = doc
        .cuts
        .for_source(source.id)
        .iter()
        .filter(|c| c.status != CutStatus::Undone && c.range.overlaps(range))
        .cloned()
        .collect();
    if overlapping.iter().any(|c| c.locked) {
        return Err(ToolError::conflict(
            "Restore range overlaps a locked cut. Unlock it first.",
        ));
    }
    if overlapping.is_empty() {
        return Ok(0);
    }
    let mut deltas = Vec::new();
    for old in &overlapping {
        let mut kept_parts: Vec<TimeRange> = old
            .range
            .subtract(range)
            .into_iter()
            .filter(|r| r.duration().0 >= frame_flicks)
            .collect();
        if kept_parts.is_empty() {
            let mut undone = old.clone();
            undone.status = CutStatus::Undone;
            undone.user_edited = true;
            undone.auto_approved = false;
            deltas.push(CutDelta {
                before: Some(old.clone()),
                after: Some(undone),
            });
        } else {
            let first = kept_parts.remove(0);
            deltas.push(CutDelta {
                before: Some(old.clone()),
                after: Some(old.fragment(first, old.id)),
            });
            for extra in kept_parts {
                deltas.push(CutDelta {
                    before: None,
                    after: Some(old.fragment(extra, CutId::new())),
                });
            }
        }
    }
    doc.cuts
        .restore_batch(&deltas)
        .map_err(|e| ToolError::conflict(format!("Could not restore range: {e}")))?;
    Ok(overlapping.len())
}

fn resolve_silence(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Option<Arc<SilenceMap>> {
    ctx.silences
        .and_then(|m| m.get(&source.id).cloned())
        .or_else(|| {
            ctx.cache_root
                .and_then(|r| ProjectCache::new(r, doc.project.id).ok())
                .and_then(|c| c.source(source.id, &source.file_fingerprint).ok())
                .and_then(|p| SilenceMap::read_cached(&p.silence).ok())
                .map(|s| Arc::new(s.clamped_to(source.duration)))
        })
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    raw_args: &Value,
) -> ToolResult<ToolOutcome> {
    execute_with_context(doc, current_revision, raw_args, &ToolContext::default())
}

pub fn execute_with_context(
    doc: &mut Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: BatchArgs = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid batch edit payload: {e}")))?;

    if let Some(ref key) = args.idempotency_key {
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

    if let Some(expected) = args.expected_revision
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project revision is {current_revision}, expected {expected}. Read current state and retry."
        )));
    }

    if args.operations.is_empty() || args.operations.len() > MAX_BATCH_OPERATIONS {
        return Err(ToolError::invalid(format!(
            "Provide between 1 and {MAX_BATCH_OPERATIONS} operations."
        )));
    }

    let label = args
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 120 && !s.chars().any(char::is_control))
        .unwrap_or("Agent edits")
        .to_owned();

    let mut working = doc.clone();
    let initial_agent_revision = working.captions.agent_revision;
    let mut receipts = Vec::with_capacity(args.operations.len());
    let mut sub_op_warnings: Vec<String> = Vec::new();
    let mut reframe_had_no_face = false;
    let mut added_word_cuts: BTreeMap<SourceId, HashSet<CutId>> = BTreeMap::new();
    let mut domain_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut cut_structural_op_ran = false;
    let mut deferred_style_packs: Vec<crate::catalog::style_packs::CreativeStylePack> = Vec::new();
    let mut deferred_graphic_ops: Vec<super::graphics::DeferredGraphicDiskOp> = Vec::new();

    let expanded_operations = expand_batch_macros(&working, args.operations)?;
    if expanded_operations.is_empty() || expanded_operations.len() > MAX_BATCH_OPERATIONS {
        return Err(ToolError::invalid(format!(
            "Expanded batch must contain between 1 and {MAX_BATCH_OPERATIONS} operations."
        )));
    }

    for (index, raw_op) in expanded_operations.into_iter().enumerate() {
        let op_name = raw_op
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::invalid(format!("Operation #{index}: missing string `op`.")))?
            .to_string();
        if matches!(op_name.as_str(), "split_clip" | "reorder_clips") {
            cut_structural_op_ran = true;
        }
        let domain = domain_for_op(&op_name);
        let (mut receipt, coalesce_target) = apply_raw_op(
            &mut working,
            current_revision,
            &op_name,
            raw_op,
            ctx,
            &mut deferred_style_packs,
            &mut deferred_graphic_ops,
            &mut sub_op_warnings,
            &mut reframe_had_no_face,
        )
        .map_err(|mut err| {
            err.message = format!("Operation #{index} ({op_name}): {}", err.message);
            err
        })?;
        if let Some(obj) = receipt.as_object_mut() {
            obj.entry("op".to_string())
                .or_insert_with(|| json!(op_name));
            obj.insert("domain".into(), json!(domain));
        }
        *domain_counts.entry(domain).or_insert(0) += 1;
        if let Some((sid, cid)) = coalesce_target {
            added_word_cuts.entry(sid).or_default().insert(cid);
        }
        receipts.push(receipt);
    }

    // Gate `cap.depth_hero` behind real face/subject detection (`LITE-32`): if this batch ran
    // `auto_reframe_clips` and fell back to heuristic (`faceDetected: false`), or ONNX Runtime
    // is unavailable, downgrade `cap.depth_hero` to `cap.pop_bounce` via `captions::edit::apply`
    // (preserving valid `Appearance.preset` + custom font) with an explicit warning.
    let batch_is_depth_hero = working
        .captions
        .style
        .viral_preset
        .as_deref()
        .and_then(crate::captions::viral::canonical_viral_caption_preset)
        == Some("cap.depth_hero");
    if batch_is_depth_hero {
        let mut ort_dirs: Vec<PathBuf> = Vec::new();
        if let Some(res) = ctx.resources {
            ort_dirs.push(res.join("lib"));
            ort_dirs.push(res.join("onnxruntime"));
            ort_dirs.push(res.to_path_buf());
        }
        let ort_refs: Vec<&Path> = ort_dirs.iter().map(PathBuf::as_path).collect();
        let ort_missing = crate::onnx_runtime::locate_onnxruntime_dylib(&ort_refs).is_none();
        let probed_no_face = !reframe_had_no_face
            && !ort_missing
            && working
                .project
                .sources()
                .iter()
                .find(|s| !working.cuts.excluded_sources().contains(&s.id))
                .or_else(|| working.project.sources().first())
                .and_then(|src| {
                    super::perception::ensure_subject_framing_for_source(&working, src, ctx)
                })
                .is_some_and(|rep| !rep.face_detected);
        if ort_missing || reframe_had_no_face || probed_no_face {
            let prev_font = working.captions.style.font_id.clone();
            let mut next_style = working.captions.style.clone();
            next_style.viral_preset = Some("cap.pop_bounce".into());
            if let Ok((mut next_caps, _)) = crate::captions::edit::apply(
                &working,
                crate::captions::edit::Operation::Style { value: next_style },
            ) {
                next_caps.style.font_id = prev_font;
                working.captions = next_caps;
            } else {
                working.captions.style.viral_preset = Some("cap.pop_bounce".into());
            }
            let reason = if ort_missing {
                "ONNX Runtime is unavailable on this machine"
            } else {
                "face/subject detection fell back to heuristic (0 faces detected)"
            };
            let msg = format!(
                "Downgraded Depth Hero behind-subject captions (`cap.depth_hero`) to `cap.pop_bounce` because {reason}; prevents hero text from rendering unmasked over the speaker."
            );
            if !sub_op_warnings.iter().any(|existing| existing == &msg) {
                sub_op_warnings.push(msg);
            }
        }
    }

    // Coalesce newly added Approved word/filler cuts with adjacent silence and unlocked
    // Pause cuts so filler removal never leaves dead-air silence islands or flash frames.
    if !added_word_cuts.is_empty() {
        let rules = ctx.rules.clone().unwrap_or_default();
        let sources = working.project.sources().to_vec();
        for (sid, target_ids) in added_word_cuts {
            if let Some(source) = sources.iter().find(|s| s.id == sid) {
                let silence = resolve_silence(&working, source, ctx);
                coalesce::coalesce_agent_cuts(
                    source,
                    &mut working.cuts,
                    &working.words,
                    silence.as_deref(),
                    &rules,
                    &target_ids,
                );
            }
        }
    }

    // Preserve baseline agent_revision so delegated zoom ops don't pre-increment inside a batch.
    working.captions.agent_revision = initial_agent_revision;

    working
        .validate()
        .map_err(|e| ToolError::conflict(format!("Batch produced invalid project state: {e}")))?;

    // Collect post-batch seam/anchor resolution diagnostics & warnings.
    let mut warnings = sub_op_warnings;
    let resolved_audio = crate::model::audio_mix::resolve_audio_clips_with_words(
        &working.project,
        &working.cuts,
        &working.words,
    );
    for r in &resolved_audio {
        if r.clip.anchor.is_some() && !r.anchor_resolved {
            if r.suppressed_orphan {
                warnings.push(format!(
                    "Audio clip `{}` anchor target is absent; auto-hidden until restored.",
                    r.clip.id
                ));
            } else {
                warnings.push(format!(
                    "Audio clip `{}` anchor could not resolve cleanly; using fallback timing ({:.0}ms).",
                    r.clip.id, r.resolved_start_ms
                ));
            }
        }
    }
    // Check if any music bed referenced by a `MusicBeat`-anchored SFX changed tempo by > 15% (`CRE-06` Rule 6).
    let clip_bpm = |c: &crate::model::audio_mix::AudioTrackClip| -> Option<f64> {
        let lid = c.library_id.as_deref()?;
        if let Some(bm) = crate::audio::library::find_bundled_music(lid) {
            return Some(bm.bpm * c.rate.clamp(0.5, 2.0));
        }
        crate::audio::library::builtin_audio_library()
            .into_iter()
            .find(|t| t.id == lid)
            .and_then(|t| t.bpm.map(|b| f64::from(b) * c.rate.clamp(0.5, 2.0)))
    };
    let prev_primary_music_bpm = doc
        .project
        .audio_clips
        .iter()
        .find(|c| !c.muted && c.kind == crate::audio::library::AudioClipKind::Music)
        .and_then(clip_bpm);
    for r in &resolved_audio {
        if let Some(crate::model::audio_mix::AudioClipAnchor::MusicBeat {
            ref music_clip_id, ..
        }) = r.clip.anchor
        {
            let old_bpm = music_clip_id
                .as_deref()
                .and_then(|id| doc.project.audio_clips.iter().find(|c| c.id == id))
                .and_then(clip_bpm)
                .or(prev_primary_music_bpm);
            let new_bpm =
                music_clip_id
                    .as_deref()
                    .and_then(|id| working.project.audio_clips.iter().find(|c| c.id == id))
                    .or_else(|| {
                        working.project.audio_clips.iter().find(|c| {
                            !c.muted && c.kind == crate::audio::library::AudioClipKind::Music
                        })
                    })
                    .and_then(clip_bpm);
            if let (Some(ob), Some(nb)) = (old_bpm, new_bpm)
                && ob > 10.0
                && ((nb - ob).abs() / ob) > 0.15
            {
                warnings.push(format!(
                    "Music tempo changed by {:.0}% ({ob:.1} -> {nb:.1} BPM); re-resolved beat anchor on `{}`.",
                    ((nb - ob).abs() / ob) * 100.0,
                    r.clip.id
                ));
            }
        }
    }
    if let Ok(clock) =
        crate::cutlist::kept::RenderedTimelineClock::build(&working.project, &working.cuts)
    {
        for seam in &clock.seams {
            if seam.requested_duration_ms > 0
                && seam.effective_duration_ms < seam.requested_duration_ms
            {
                warnings.push(format!(
                    "Seam {} transition clamped from {}ms to {}ms to fit adjacent clip.",
                    seam.seam_index, seam.requested_duration_ms, seam.effective_duration_ms
                ));
            }
        }
    }

    // Report actual number of cuts added/updated/removed in `changeSummary.cuts` instead of raw
    // cut-domain op count (so `run_auto_cleanup` creating 7 cuts reports 7, not 2; `LITE-33`).
    let before_cuts: std::collections::HashMap<CutId, &Cut> =
        doc.cuts.all().map(|c| (c.id, c)).collect();
    let after_cuts: std::collections::HashMap<CutId, &Cut> =
        working.cuts.all().map(|c| (c.id, c)).collect();
    let mut cut_change_count = 0usize;
    for (id, after_cut) in &after_cuts {
        if before_cuts.get(id).is_none_or(|b| *b != *after_cut) {
            cut_change_count += 1;
        }
    }
    for id in before_cuts.keys() {
        if !after_cuts.contains_key(id) {
            cut_change_count += 1;
        }
    }
    if cut_change_count > 0 {
        domain_counts.insert("cuts", cut_change_count);
    } else if domain_counts.contains_key("cuts") && !cut_structural_op_ran {
        domain_counts.insert("cuts", 0);
    }

    let mutated = working.project != doc.project
        || working.cuts != doc.cuts
        || working.captions != doc.captions
        || working.words != doc.words
        || working.sentences != doc.sentences
        || working.conversation != doc.conversation;

    let created: Vec<Value> = receipts
        .iter()
        .filter_map(|r| {
            let id = r.get("id")?.as_str()?;
            let mut item = serde_json::Map::new();
            item.insert("id".into(), json!(id));
            if let Some(lbl) = r.get("label").and_then(Value::as_str) {
                item.insert("label".into(), json!(lbl));
            }
            if let Some(dom) = r.get("domain").and_then(Value::as_str) {
                item.insert("kind".into(), json!(dom));
            }
            Some(Value::Object(item))
        })
        .collect();

    if args.dry_run {
        return Ok(ToolOutcome {
            payload: json!({
                "dryRun": true,
                "applied": receipts.len(),
                "mutated": false,
                "wouldMutate": mutated,
                "deduplicated": false,
                "revision": current_revision,
                "label": label,
                "changeSummary": domain_counts,
                "created": created,
                "receipts": receipts,
                "warnings": warnings,
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    let next_revision = if mutated {
        current_revision + 1
    } else {
        current_revision
    };

    let payload = json!({
        "dryRun": false,
        "applied": receipts.len(),
        "mutated": mutated,
        "deduplicated": false,
        "revision": next_revision,
        "label": label,
        "changeSummary": domain_counts,
        "created": created,
        "receipts": receipts,
        "warnings": warnings,
    });

    if let Some(ref key) = args.idempotency_key {
        record_idempotency(&mut working, key, next_revision, &payload);
    }

    for pack in &deferred_style_packs {
        crate::catalog::style_packs::save_user_style_pack(pack, None)
            .map_err(|e| ToolError::internal(e.to_string()))?;
    }

    super::graphics::commit_deferred_graphic_disk_ops(&deferred_graphic_ops, ctx.project_path)?;

    if domain_counts.contains_key("stylePack")
        && let Some(pkg) = ctx.project_path
    {
        for asset in &working.project.graphic_assets {
            if asset.render_status == crate::model::graphic::GraphicRenderState::Unrendered {
                let _ = crate::graphics::sync_graphic_template_sources_on_disk(asset, pkg);
            }
        }
    }

    if mutated {
        working.project.ai_baseline = Some(crate::memory::AiBaselineSnapshot::capture(
            &working,
            next_revision,
        ));
    }

    *doc = working;

    Ok(ToolOutcome {
        payload,
        mutated,
        undo_label: label,
    })
}

fn resolve_auto_face_focus(doc: &Document, ctx: &ToolContext<'_>) -> (f64, f64) {
    let primary_src = doc
        .project
        .sources()
        .iter()
        .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
        .or_else(|| doc.project.sources().first());
    if let Some(first_src) = primary_src
        && let Some(report) =
            super::perception::cached_subject_framing_for_source(doc, first_src, ctx)
    {
        let fx = if report.face_detected {
            report.recommended_focus_x
        } else {
            report
                .face_box
                .as_ref()
                .map(|fb| fb.x + fb.width * 0.5)
                .unwrap_or(report.recommended_focus_x)
        }
        .clamp(0.0, 1.0);
        let fy = report
            .eye_line_y
            .unwrap_or(report.recommended_focus_y)
            .clamp(0.0, 1.0);
        return (fx, fy);
    }
    if doc.project.is_portrait_9x16() {
        (0.5, 0.38)
    } else {
        (0.5, 0.42)
    }
}

fn domain_for_op(op: &str) -> &'static str {
    match op {
        "cut_by_words"
        | "cut_by_time"
        | "set_cut_status"
        | "approve_cuts"
        | "reject_cuts"
        | "restore_range"
        | "trim_cut"
        | "trim_clip_edge"
        | "split_clip"
        | "reorder_clips"
        | "run_auto_cleanup"
        | "cleanup_residual_gaps"
        | "run_post_stop_recipe" => "cuts",
        "set_transition" | "delete_transition" | "apply_transition_to_all" => "transitions",
        "add_zoom" | "update_zoom" | "delete_zoom" | "set_cursor_style" | "generate_auto_zooms" => {
            "zooms"
        }
        "apply_filter_preset" | "set_clip_filters" | "clear_clip_filter" => "colorGrades",
        "manage_clip_vfx"
        | "set_clip_vfx"
        | "remove_clip_vfx"
        | "apply_video_effect"
        | "auto_grade_clips"
        | "render_lottie_overlay" => "videoEffects",
        "set_voice_polish" | "set_voice_enhance" => "voicePolish",
        "add_audio_clip"
        | "update_audio_clip"
        | "delete_audio_clip"
        | "synthesize_procedural_sfx"
        | "set_music_track"
        | "clear_music_track"
        | "set_audio_mix" => "audioClips",
        "set_clip_animation"
        | "patch_clip_animation"
        | "apply_animation_template"
        | "add_animation_preset" => "animations",
        "upsert_timed_text"
        | "delete_timed_text"
        | "reorder_timed_text"
        | "apply_text_template" => "timedTexts",
        "set_captions_enabled"
        | "set_caption_style"
        | "import_subtitles"
        | "caption_op"
        | "correct_transcript"
        | "add_glossary_term" => "captions",
        "set_recording_layout"
        | "set_source_framing"
        | "set_layout_transition"
        | "generate_auto_layouts" => "layouts",
        "set_canvas" | "set_project_canvas" => "canvas",
        "add_media_overlay" | "place_sticker" | "update_media_overlay" | "delete_media_overlay" => {
            "overlays"
        }
        "add_mask" | "update_mask" | "delete_mask" => "masks",
        "add_freeze_frame" | "update_freeze_frame" | "delete_freeze_frame" => "freezeFrames",
        "add_slate_clip" | "update_slate_clip" | "delete_slate_clip" => "slateClips",
        "import_media" | "add_broll_cutaway" => "broll",
        "set_clip_speed" | "delete_clip_speed" => "speed",
        "set_clip_transform" | "reset_clip_transform" => "clipTransforms",
        "auto_reframe_clips" => "reframeTracks",
        "apply_style_pack" | "set_project_style_override" => "stylePack",
        "manage_motion_graphics" | "create_graphic_from_template" => "motionGraphics",
        "run_reel_foundation" => "foundation",
        "add_review_note" | "resolve_review_note" => "reviewNotes",
        "edit_billboard_layer" => "billboard",
        _ => "other",
    }
}

fn expand_batch_macros(doc: &Document, ops: Vec<Value>) -> ToolResult<Vec<Value>> {
    let mut out = Vec::with_capacity(ops.len() + 6);
    for raw_op in ops {
        let op_name = raw_op.get("op").and_then(Value::as_str).unwrap_or("");
        if op_name != "run_reel_foundation" {
            out.push(raw_op);
            continue;
        }
        let obj = raw_op
            .as_object()
            .ok_or_else(|| ToolError::invalid("`run_reel_foundation` must be an object."))?;
        for k in obj.keys() {
            if !matches!(
                k.as_str(),
                "op" | "stylePackId"
                    | "pace"
                    | "paceMode"
                    | "targetPlatform"
                    | "cleanSpeech"
                    | "autoReframe"
                    | "framingStrategy"
                    | "autoGrade"
                    | "captionsEnabled"
                    | "voiceEnhance"
                    | "wetDryMix"
                    | "musicAssetId"
                    | "musicGainDb"
                    | "duckingDb"
            ) {
                return Err(ToolError::invalid(format!(
                    "Unknown `run_reel_foundation` parameter `{k}` (allowed: `stylePackId`, `pace`, `paceMode`, `targetPlatform`, `cleanSpeech`, `autoReframe`, `framingStrategy`, `autoGrade`, `captionsEnabled`, `voiceEnhance`, `wetDryMix`, `musicAssetId`, `musicGainDb`, `duckingDb`)."
                )));
            }
        }
        let target_platform_sz = if let Some(tp_val) = obj.get("targetPlatform") {
            let tp = tp_val.as_str().ok_or_else(|| {
                ToolError::invalid("`targetPlatform` must be a string (`universal`, `ig_reels`, `tiktok`, `yt_shorts`, or `fb_reels`).")
            })?;
            Some(super::verify::resolve_platform_safe_zone_9x16(tp).ok_or_else(|| {
                ToolError::invalid(format!(
                    "Unknown `targetPlatform` `{tp}` (expected one of `universal`, `ig_reels`, `tiktok`, `yt_shorts`, `fb_reels`)."
                ))
            })?)
        } else {
            None
        };
        // 1. Force 9:16 vertical canvas
        out.push(json!({
            "op": "set_canvas",
            "canvas": "Vertical9x16"
        }));
        // 2. Clean filler words, pauses & residual dead-air gaps when speech transcript exists
        let clean_speech = obj
            .get("cleanSpeech")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if clean_speech && !doc.words.is_empty() {
            let pace = obj
                .get("paceMode")
                .or_else(|| obj.get("pace"))
                .and_then(Value::as_str)
                .unwrap_or("fast");
            out.push(json!({
                "op": "run_auto_cleanup",
                "paceMode": pace,
                "approve": true
            }));
            out.push(json!({
                "op": "cleanup_residual_gaps"
            }));
        }
        // 3. YuNet 9:16 face-centered dynamic speaker reframing
        let auto_reframe = obj
            .get("autoReframe")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if auto_reframe && !doc.project.sources().is_empty() {
            let mut rf = json!({
                "op": "auto_reframe_clips"
            });
            if let Some(strategy) = obj.get("framingStrategy") {
                rf["framingStrategy"] = strategy.clone();
            }
            out.push(rf);
        }
        // 4. Optional LGPL signalstats 10-frame auto-grade
        if obj
            .get("autoGrade")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && !doc.project.sources().is_empty()
        {
            out.push(json!({
                "op": "auto_grade_clips",
                "scope": "all"
            }));
        }
        // 5. Creative Style Pack (`EditingDna` v2)
        let style_pack = obj
            .get("stylePackId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("style.tech_creator");
        if !style_pack.is_empty() && !style_pack.eq_ignore_ascii_case("none") {
            out.push(json!({
                "op": "apply_style_pack",
                "stylePackId": style_pack
            }));
        }
        // 6. Enable captions (and clamp `yNorm` into `targetPlatform` safe zone if explicitly supplied)
        let caps_enabled = obj
            .get("captionsEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        out.push(json!({
            "op": "set_captions_enabled",
            "enabled": caps_enabled
        }));
        if caps_enabled && let Some(sz) = target_platform_sz {
            let max_safe_y = ((100.0 - sz.bottom_pct - 4.0) / 100.0).clamp(0.45, 0.85);
            let pack_y = crate::catalog::style_packs::resolve_style_pack(style_pack, None)
                .map(|p| p.caption_y_norm)
                .unwrap_or(0.70);
            if pack_y > max_safe_y {
                out.push(json!({
                    "op": "set_caption_style",
                    "style": { "yNorm": (max_safe_y * 100.0).floor() / 100.0 }
                }));
            }
        }
        // 7. Broadcast -14 LUFS voice enhancement
        if let Some(voice_mode) = obj
            .get("voiceEnhance")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut voice_op = serde_json::Map::new();
            voice_op.insert("op".into(), json!("set_voice_enhance"));
            voice_op.insert("mode".into(), json!(voice_mode));
            voice_op.insert("preset".into(), json!("broadcast"));
            if let Some(wd) = obj.get("wetDryMix").and_then(Value::as_f64) {
                voice_op.insert("wetDryMix".into(), json!(wd));
            }
            out.push(Value::Object(voice_op));
        } else if style_pack.is_empty() || style_pack.eq_ignore_ascii_case("none") {
            out.push(json!({
                "op": "set_voice_enhance",
                "mode": "clean_fast",
                "preset": "broadcast"
            }));
        }
        // 8. Optional speech-ducked CC0 music bed (omit `endMs` so `add_audio_clip` computes
        // post-cleanup `kept_total_flicks` duration dynamically after `run_auto_cleanup`!)
        if let Some(music_id) = obj
            .get("musicAssetId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let gain = obj
                .get("musicGainDb")
                .and_then(Value::as_f64)
                .unwrap_or(-16.0);
            let duck = obj
                .get("duckingDb")
                .and_then(Value::as_f64)
                .unwrap_or(-15.0);
            out.push(json!({
                "op": "add_audio_clip",
                "libraryId": music_id,
                "kind": "music",
                "startMs": 0,
                "gainDb": gain,
                "duckingDb": duck,
                "loopToFit": true
            }));
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn apply_raw_op(
    doc: &mut Document,
    current_revision: u64,
    op_name: &str,
    raw_op: Value,
    ctx: &ToolContext<'_>,
    deferred_style_packs: &mut Vec<crate::catalog::style_packs::CreativeStylePack>,
    deferred_graphic_ops: &mut Vec<super::graphics::DeferredGraphicDiskOp>,
    sub_op_warnings: &mut Vec<String>,
    reframe_had_no_face: &mut bool,
) -> ToolResult<(Value, Option<(SourceId, CutId)>)> {
    let is_pro = matches!(
        op_name,
        "set_transition"
            | "delete_transition"
            | "apply_transition_to_all"
            | "apply_filter_preset"
            | "set_clip_filters"
            | "clear_clip_filter"
            | "set_voice_polish"
            | "set_voice_enhance"
            | "set_music_track"
            | "clear_music_track"
            | "add_audio_clip"
            | "update_audio_clip"
            | "delete_audio_clip"
            | "synthesize_procedural_sfx"
            | "add_media_overlay"
            | "place_sticker"
            | "update_media_overlay"
            | "delete_media_overlay"
            | "add_mask"
            | "update_mask"
            | "delete_mask"
            | "patch_clip_animation"
            | "apply_animation_template"
            | "add_animation_preset"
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
            | "set_clip_transform"
            | "reset_clip_transform"
    );
    let is_zoom = matches!(
        op_name,
        "add_zoom" | "update_zoom" | "delete_zoom" | "set_cursor_style" | "generate_auto_zooms"
    );
    let is_layout = matches!(op_name, "set_layout_transition" | "generate_auto_layouts");
    let is_editor_delegated = matches!(
        op_name,
        "apply_text_template"
            | "approve_cuts"
            | "reject_cuts"
            | "run_auto_cleanup"
            | "set_project_canvas"
    );
    let is_audio_mix = op_name == "set_audio_mix";
    let is_verify_mut = op_name == "cleanup_residual_gaps";
    let is_post_stop = op_name == "run_post_stop_recipe";
    let is_delivery = matches!(op_name, "add_review_note" | "resolve_review_note");
    let is_perception_mut = op_name == "auto_reframe_clips";
    let is_vfx = matches!(
        op_name,
        "manage_clip_vfx"
            | "set_clip_vfx"
            | "remove_clip_vfx"
            | "apply_video_effect"
            | "auto_grade_clips"
            | "render_lottie_overlay"
    );
    let is_memory = matches!(op_name, "apply_style_pack" | "set_project_style_override");
    let is_graphics = matches!(
        op_name,
        "manage_motion_graphics" | "create_graphic_from_template"
    );

    if is_pro
        || is_zoom
        || is_layout
        || is_editor_delegated
        || is_audio_mix
        || is_verify_mut
        || is_post_stop
        || is_delivery
        || is_perception_mut
        || is_vfx
        || is_memory
        || is_graphics
    {
        let mut sub_args = raw_op
            .as_object()
            .cloned()
            .ok_or_else(|| ToolError::invalid("Batch operation must be an object."))?;
        sub_args.remove("op");

        // Zero-token macro expansions (Batch T3): compile ergonomic macro inputs cleanly
        // into canonical tool arguments before validating & delegating 1:1.
        let target_op = if op_name == "add_animation_preset" {
            if !sub_args.contains_key("sourceId")
                && let Some(src) = doc
                    .project
                    .sources()
                    .iter()
                    .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
                    .or_else(|| doc.project.sources().first())
            {
                sub_args.insert("sourceId".into(), json!(src.id.as_uuid().to_string()));
            }
            "apply_animation_template"
        } else if op_name == "set_clip_vfx" {
            sub_args.insert("action".into(), json!("set"));
            "manage_clip_vfx"
        } else if op_name == "remove_clip_vfx" {
            sub_args.insert("action".into(), json!("remove"));
            "manage_clip_vfx"
        } else if op_name == "apply_video_effect" {
            sub_args.insert("action".into(), json!("set"));
            if !sub_args.contains_key("effects") {
                let raw_kind = sub_args
                    .remove("effectId")
                    .or_else(|| sub_args.remove("kind"))
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .ok_or_else(|| {
                        ToolError::invalid(
                            "`apply_video_effect` requires `effects` or `effectId` / `kind`.",
                        )
                    })?;
                let kind_norm = raw_kind.strip_prefix("vfx.").unwrap_or(&raw_kind);
                let mut fx_obj = serde_json::Map::new();
                fx_obj.insert("kind".into(), json!(kind_norm));
                for key in [
                    "intensity",
                    "keyframes",
                    "keyColorHex",
                    "similarity",
                    "blend",
                ] {
                    if let Some(val) = sub_args.remove(key) {
                        fx_obj.insert(key.into(), val);
                    }
                }
                sub_args.insert("effects".into(), json!([Value::Object(fx_obj)]));
            }
            "manage_clip_vfx"
        } else if op_name == "set_voice_enhance" {
            if let Some(mode_val) = sub_args.remove("mode") {
                sub_args
                    .entry("enhanceMode".to_string())
                    .or_insert(mode_val);
            }
            if let Some(wd_val) = sub_args.remove("wetDry") {
                sub_args.entry("wetDryMix".to_string()).or_insert(wd_val);
            }
            if let Some(preset_val) = sub_args.remove("preset") {
                match preset_val.as_str().unwrap_or("").trim() {
                    "broadcast" | "" => {
                        sub_args
                            .entry("voiceIsolation".to_string())
                            .or_insert_with(|| json!(true));
                        sub_args
                            .entry("targetLufs".to_string())
                            .or_insert_with(|| json!(-14.0));
                        sub_args
                            .entry("truePeakDbtp".to_string())
                            .or_insert_with(|| json!(-1.0));
                        sub_args
                            .entry("deesserIntensity".to_string())
                            .or_insert_with(|| json!(0.4));
                    }
                    "podcast_warm" => {
                        sub_args
                            .entry("voiceIsolation".to_string())
                            .or_insert_with(|| json!(true));
                        sub_args
                            .entry("targetLufs".to_string())
                            .or_insert_with(|| json!(-16.0));
                        sub_args
                            .entry("truePeakDbtp".to_string())
                            .or_insert_with(|| json!(-1.5));
                        sub_args
                            .entry("deesserIntensity".to_string())
                            .or_insert_with(|| json!(0.35));
                    }
                    "crisp_voice" => {
                        sub_args
                            .entry("voiceIsolation".to_string())
                            .or_insert_with(|| json!(true));
                        sub_args
                            .entry("targetLufs".to_string())
                            .or_insert_with(|| json!(-14.0));
                        sub_args
                            .entry("truePeakDbtp".to_string())
                            .or_insert_with(|| json!(-1.0));
                        sub_args
                            .entry("deesserIntensity".to_string())
                            .or_insert_with(|| json!(0.55));
                    }
                    other => {
                        return Err(ToolError::invalid(format!(
                            "Unknown voice preset `{other}` (use `broadcast`, `podcast_warm`, or `crisp_voice`)."
                        )));
                    }
                }
            }
            "set_voice_polish"
        } else if op_name == "create_graphic_from_template" {
            sub_args
                .entry("action".to_string())
                .or_insert_with(|| json!("create_from_template"));
            "manage_motion_graphics"
        } else if op_name == "place_sticker" {
            "add_media_overlay"
        } else {
            op_name
        };

        if target_op == "add_zoom" {
            if !sub_args.contains_key("sourceId")
                && sub_args.get("clock").and_then(Value::as_str) != Some("edited")
                && let Some(src) = doc
                    .project
                    .sources()
                    .iter()
                    .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
                    .or_else(|| doc.project.sources().first())
            {
                sub_args.insert("sourceId".into(), json!(src.id.as_uuid().to_string()));
            }
            if !sub_args.contains_key("scale") {
                let inferred = sub_args
                    .get("endScale")
                    .and_then(Value::as_f64)
                    .or_else(|| sub_args.get("startScale").and_then(Value::as_f64))
                    .unwrap_or(1.15);
                sub_args.insert("scale".into(), json!(inferred));
            }
            if let Some(focus_val) = sub_args.remove("focus") {
                let (fx, fy) = if focus_val.as_str() == Some("auto_face") {
                    resolve_auto_face_focus(doc, ctx)
                } else if let Some(arr) = focus_val.as_array()
                    && arr.len() == 2
                    && let (Some(x), Some(y)) = (arr[0].as_f64(), arr[1].as_f64())
                {
                    (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
                } else {
                    return Err(ToolError::invalid(
                        "`focus` must be `\"auto_face\"` or `[x, y]`.",
                    ));
                };
                sub_args
                    .entry("focusX".to_string())
                    .or_insert_with(|| json!(fx));
                sub_args
                    .entry("focusY".to_string())
                    .or_insert_with(|| json!(fy));
            } else if !sub_args.contains_key("focusX") && !sub_args.contains_key("focusY") {
                let (fx, fy) = resolve_auto_face_focus(doc, ctx);
                sub_args.insert("focusX".into(), json!(fx));
                sub_args.insert("focusY".into(), json!(fy));
            }
        }

        let sub_val = Value::Object(sub_args);
        if let Some(spec) = super::registry_specs()
            .into_iter()
            .find(|s| s.name == target_op)
        {
            super::validate_tool_args(&spec, &sub_val)?;
        }
        let outcome = if is_pro {
            super::pro::execute_with_context(doc, current_revision, target_op, &sub_val, ctx)?
        } else if is_zoom {
            super::zoom::execute(doc, current_revision, target_op, &sub_val, ctx)?
        } else if is_layout {
            super::layouts::execute(doc, current_revision, target_op, &sub_val, ctx)?
        } else if is_editor_delegated {
            super::editor::execute(doc, current_revision, target_op, &sub_val, ctx)?
        } else if is_audio_mix {
            super::audio::execute_set_audio_mix(doc, current_revision, &sub_val)?
        } else if is_verify_mut {
            super::verify::execute(doc, current_revision, target_op, &sub_val, ctx)?
        } else if is_post_stop {
            crate::recording::post_stop::execute_tool(doc, current_revision, &sub_val, ctx)?
        } else if is_perception_mut {
            super::perception::execute(doc, current_revision, target_op, &sub_val, ctx)?
        } else if is_vfx {
            super::vfx::execute(doc, current_revision, target_op, &sub_val, ctx)?
        } else if is_memory {
            let (out, deferred) =
                super::memory::execute_in_batch(doc, current_revision, target_op, &sub_val, ctx)?;
            if let Some(pack) = deferred {
                deferred_style_packs.push(pack);
            }
            out
        } else if is_graphics {
            let (out, deferred) =
                super::graphics::execute_in_batch(doc, current_revision, &sub_val, ctx)?;
            deferred_graphic_ops.extend(deferred);
            out
        } else {
            super::delivery::execute(doc, current_revision, target_op, &sub_val, ctx)?
        };
        let raw_receipt = outcome.payload;
        if let Some(w_arr) = raw_receipt.get("warnings").and_then(Value::as_array) {
            for w in w_arr.iter().filter_map(Value::as_str) {
                if !sub_op_warnings.iter().any(|existing| existing == w) {
                    sub_op_warnings.push(w.to_owned());
                }
            }
        }
        if op_name == "auto_reframe_clips"
            && raw_receipt
                .get("reframedSources")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    !arr.is_empty()
                        && arr
                            .iter()
                            .all(|item| item["faceDetected"].as_bool() == Some(false))
                })
        {
            *reframe_had_no_face = true;
        }
        let id_val = raw_receipt
            .get("id")
            .or_else(|| raw_receipt.get("graphic").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("graphicId"))
            .or_else(|| raw_receipt.get("placementId"))
            .or_else(|| raw_receipt.get("animationId"))
            .or_else(|| raw_receipt.get("stack").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("transition").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("audioClip").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("zoom").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("freezeFrame").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("slateClip").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("overlay").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("mask").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("text").and_then(|v| v.get("id")))
            .or_else(|| raw_receipt.get("note").and_then(|v| v.get("id")))
            .cloned();
        let label_val = raw_receipt
            .get("label")
            .or_else(|| raw_receipt.get("graphic").and_then(|v| v.get("name")))
            .or_else(|| raw_receipt.get("transition").and_then(|v| v.get("label")))
            .or_else(|| raw_receipt.get("audioClip").and_then(|v| v.get("label")))
            .or_else(|| raw_receipt.get("zoom").and_then(|v| v.get("label")))
            .cloned();
        let mut compact = serde_json::Map::new();
        compact.insert("op".into(), json!(op_name));
        if let Some(id) = id_val {
            compact.insert("id".into(), id);
        }
        if let Some(lbl) = label_val
            && !lbl.is_null()
        {
            compact.insert("label".into(), lbl);
        }
        if let Some(resolved_ms) = raw_receipt.get("resolvedStartMs") {
            compact.insert("resolvedStartMs".into(), resolved_ms.clone());
        }
        return Ok((Value::Object(compact), None));
    }

    if !matches!(
        op_name,
        "cut_by_words"
            | "cut_by_time"
            | "set_cut_status"
            | "restore_range"
            | "trim_cut"
            | "trim_clip_edge"
            | "split_clip"
            | "reorder_clips"
            | "reorder_timed_text"
            | "set_caption_style"
            | "import_subtitles"
            | "set_canvas"
            | "set_source_framing"
            | "set_recording_layout"
            | "upsert_timed_text"
            | "delete_timed_text"
            | "set_clip_animation"
            | "set_captions_enabled"
            | "edit_billboard_layer"
            | "caption_op"
            | "correct_transcript"
            | "add_glossary_term"
    ) {
        return Err(ToolError::invalid(format!(
            "Unknown batch operation `{op_name}`. Supported ops: `run_reel_foundation`, `apply_style_pack`, `run_auto_cleanup`, `cleanup_residual_gaps`, `cut_by_words`, `cut_by_time`, `trim_cut`, `trim_clip_edge`, `restore_range`, `set_cut_status`, `approve_cuts`, `reject_cuts`, `split_clip`, `reorder_clips`, `auto_reframe_clips`, `auto_grade_clips`, `add_zoom`, `update_zoom`, `delete_zoom`, `set_transition`, `apply_transition_to_all`, `apply_filter_preset`, `set_clip_filters`, `apply_video_effect`, `set_voice_enhance`, `set_voice_polish`, `add_audio_clip`, `update_audio_clip`, `delete_audio_clip`, `set_music_track`, `upsert_timed_text`, `delete_timed_text`, `reorder_timed_text`, `set_clip_animation`, `edit_billboard_layer`, `set_captions_enabled`, `set_caption_style`, `caption_op`, `import_subtitles`, `correct_transcript`, `add_glossary_term`, `set_canvas`, `set_source_framing`, `set_recording_layout`, `set_clip_speed`, `set_clip_transform`, `add_media_overlay`, `place_sticker`, `manage_motion_graphics`, `create_graphic_from_template`. Read resource `ugli://guides/batch-operations` for exact per-op parameter schemas."
        )));
    }

    let parsed: BatchOp = serde_json::from_value(raw_op)
        .map_err(|e| ToolError::invalid(format!("Invalid batch operation `{op_name}`: {e}")))?;
    apply_single(doc, parsed, ctx)
}

fn apply_single(
    doc: &mut Document,
    op: BatchOp,
    ctx: &ToolContext<'_>,
) -> ToolResult<(Value, Option<(SourceId, CutId)>)> {
    match op {
        BatchOp::CutByWords {
            source_id,
            from_word_id,
            to_word_id,
            reason,
            approve,
            note,
        } => {
            let source = parse_source_id(doc, &source_id)?;
            let from_idx = doc
                .words
                .iter()
                .position(|w| w.source_id == source.id && w.word_id() == from_word_id)
                .ok_or_else(|| {
                    ToolError::not_found(format!("Unknown fromWordId `{from_word_id}`."))
                })?;
            let to_idx = doc
                .words
                .iter()
                .position(|w| w.source_id == source.id && w.word_id() == to_word_id)
                .ok_or_else(|| ToolError::not_found(format!("Unknown toWordId `{to_word_id}`.")))?;
            if from_idx > to_idx {
                return Err(ToolError::invalid(
                    "fromWordId must not appear after toWordId.",
                ));
            }
            let silence = resolve_silence(doc, &source, ctx);
            let raw_range = TimeRange::new(
                doc.words[from_idx].range.start(),
                doc.words[to_idx].range.end(),
            )
            .map_err(|_| ToolError::invalid("Invalid word time range."))?;
            let range = speech_edges::acoustic_word_cut_range(
                &source,
                &doc.words,
                from_idx,
                to_idx,
                silence.as_deref(),
            )
            .unwrap_or(raw_range);
            let cut_id = insert_cut_range(
                doc,
                &source,
                range,
                reason.unwrap_or(CutReason::Retake),
                approve,
                note,
            )?;
            let target = approve.then_some((source.id, cut_id));
            Ok((
                json!({
                    "op": "cut_by_words",
                    "cutId": cut_id.as_uuid().to_string(),
                    "wordCount": to_idx - from_idx + 1,
                    "startMs": (range.start().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round() as i64,
                    "endMs": (range.end().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round() as i64
                }),
                target,
            ))
        }
        BatchOp::CutByTime {
            source_id,
            start_ms,
            end_ms,
            reason,
            approve,
            note,
        } => {
            let source = parse_source_id(doc, &source_id)?;
            let start = Time(ms_to_flicks(start_ms)?);
            let end = Time(ms_to_flicks(end_ms)?);
            let range = TimeRange::new(start, end)
                .map_err(|_| ToolError::invalid("endMs must be strictly greater than startMs."))?;
            let cut_id = insert_cut_range(
                doc,
                &source,
                range,
                reason.unwrap_or(CutReason::Pause),
                approve,
                note,
            )?;
            Ok((
                json!({
                    "op": "cut_by_time",
                    "cutId": cut_id.as_uuid().to_string()
                }),
                None,
            ))
        }
        BatchOp::SetCutStatus { cut_id, status } => {
            let uuid = Uuid::parse_str(cut_id.trim())
                .map_err(|_| ToolError::invalid(format!("Invalid cutId `{cut_id}`.")))?;
            let id = CutId::try_from(uuid)
                .map_err(|_| ToolError::invalid(format!("Invalid cutId `{cut_id}`.")))?;
            let existing = doc
                .cuts
                .get(id)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown cutId `{cut_id}`.")))?;
            if existing.locked {
                return Err(ToolError::conflict("Cut is locked. Unlock it first."));
            }
            let mut updated = existing.clone();
            updated.status = status;
            updated.user_edited = true;
            updated.auto_approved = false;
            let target = (status == CutStatus::Approved && updated.reason != CutReason::Pause)
                .then_some((updated.source_id, id));
            doc.cuts
                .restore_batch(&[CutDelta {
                    before: Some(existing),
                    after: Some(updated),
                }])
                .map_err(|e| ToolError::conflict(format!("Could not update cut status: {e}")))?;
            Ok((
                json!({"op": "set_cut_status", "cutId": cut_id, "status": status}),
                target,
            ))
        }
        BatchOp::RestoreRange {
            source_id,
            start_ms,
            end_ms,
        } => {
            let source = parse_source_id(doc, &source_id)?;
            let start = Time(ms_to_flicks(start_ms)?);
            let end = Time(ms_to_flicks(end_ms)?);
            let range = TimeRange::new(start, end)
                .map_err(|_| ToolError::invalid("endMs must be strictly greater than startMs."))?;
            let affected = restore_cut_range(doc, &source, range)?;
            Ok((
                json!({"op": "restore_range", "affectedCuts": affected}),
                None,
            ))
        }
        BatchOp::SetCanvas { canvas } => {
            doc.project.set_canvas(canvas);
            Ok((json!({"op": "set_canvas", "canvas": canvas}), None))
        }
        BatchOp::SetSourceFraming {
            source_id,
            mode,
            offset_x,
            offset_y,
            rotation_override,
        } => {
            let source = parse_source_id(doc, &source_id)?;
            let framing = SourceFraming {
                mode,
                offset_x,
                offset_y,
                rotation_override,
            };
            doc.project
                .set_source_framing(source.id, framing)
                .map_err(|e| ToolError::invalid(format!("Invalid source framing: {e}")))?;
            Ok((
                json!({"op": "set_source_framing", "sourceId": source_id}),
                None,
            ))
        }
        BatchOp::SetRecordingLayout {
            source_id,
            ranges,
            layout,
        } => {
            let source = parse_source_id(doc, &source_id)?;
            let flick_ranges = match ranges {
                Some(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let start = ms_to_flicks(item.start_ms)?;
                        let end = ms_to_flicks(item.end_ms)?;
                        out.push(PictureRange { start, end });
                    }
                    Some(out)
                }
                None => None,
            };
            let current = doc.project.picture_edits(source.id);
            let updated = current
                .edited(flick_ranges, layout.map(|b| *b), source.duration.0)
                .map_err(|e| ToolError::invalid(format!("Invalid recording layout: {e}")))?;
            doc.project.replace_picture_edits(updated);
            Ok((
                json!({"op": "set_recording_layout", "sourceId": source_id}),
                None,
            ))
        }
        BatchOp::UpsertTimedText { text, order } => {
            let mut normalized = *text;
            normalized.normalize_canonical_ids();
            let stack_order = match order.as_deref().unwrap_or("preserve") {
                "preserve" => TextStackOrder::Preserve,
                "front" => TextStackOrder::Front,
                "back" => TextStackOrder::Back,
                other => {
                    return Err(ToolError::invalid(format!(
                        "Unsupported text stack order `{other}`."
                    )));
                }
            };
            let existing = doc
                .project
                .timed_texts
                .iter()
                .find(|t| t.id == normalized.id)
                .cloned();
            let id = normalized.id.clone();
            let change = TextChange::prepare(&doc.project, existing, Some(normalized), stack_order)
                .map_err(|e| ToolError::invalid(format!("Invalid timed text: {e}")))?;
            change.apply(&mut doc.project.timed_texts, false);
            Ok((json!({"op": "upsert_timed_text", "id": id}), None))
        }
        BatchOp::DeleteTimedText { id } => {
            let existing = doc
                .project
                .timed_texts
                .iter()
                .find(|t| t.id == id)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown timed text `{id}`.")))?;
            let change =
                TextChange::prepare(&doc.project, Some(existing), None, TextStackOrder::Preserve)
                    .map_err(|e| ToolError::invalid(format!("Could not delete timed text: {e}")))?;
            change.apply(&mut doc.project.timed_texts, false);
            Ok((json!({"op": "delete_timed_text", "id": id}), None))
        }
        BatchOp::SetClipAnimation { scope, animation } => {
            let source = doc
                .project
                .sources()
                .iter()
                .find(|s| s.id == scope.source)
                .ok_or_else(|| ToolError::not_found("Unknown animation source."))?;
            if scope.start < 0 || scope.end <= scope.start || scope.end > source.duration.0 {
                return Err(ToolError::invalid(
                    "Animation scope is outside source duration.",
                ));
            }
            if let Some(ref anim) = animation {
                if anim.scope != scope {
                    return Err(ToolError::invalid("Animation scope mismatch."));
                }
                let duration_sec = (scope.end - scope.start) as f64 / FLICKS_PER_SECOND as f64;
                anim.scene
                    .validate(duration_sec, anim.image.is_some())
                    .map_err(|e| ToolError::invalid(format!("Invalid clip animation: {e}")))?;
                let sandbox = super::security::SandboxPolicy::from_env_or_os(false);
                for layer in &anim.scene.layers {
                    if layer.kind == crate::model::animation::Primitive::Asset
                        && let Some(ref asset_path) = layer.asset_path
                    {
                        sandbox
                            .validate_read_path(asset_path)
                            .map_err(ToolError::from)?;
                    }
                }
            }
            let mut next = Vec::new();
            for existing in &doc.project.animations {
                if existing.scope.source == scope.source
                    && existing.scope.start < scope.end
                    && scope.start < existing.scope.end
                {
                    for (start, end) in [
                        (existing.scope.start, scope.start),
                        (scope.end, existing.scope.end),
                    ] {
                        if start < end
                            && let Some(part) = existing.fragment(ClipScope {
                                source: scope.source,
                                start,
                                end,
                            })
                        {
                            next.push(part);
                        }
                    }
                } else {
                    next.push(existing.clone());
                }
            }
            let mut anim_id = None;
            let mut anim_label = None;
            if let Some(mut anim) = animation {
                anim_id = Some(anim.ensure_id());
                anim_label = Some(anim.display_label());
                next.push(anim);
            }
            next.sort_by_key(|a| a.scope);
            doc.project.animations = next;
            Ok((
                json!({
                    "op": "set_clip_animation",
                    "id": anim_id,
                    "label": anim_label,
                    "sourceId": scope.source.as_uuid().to_string(),
                    "startFlicks": scope.start,
                    "endFlicks": scope.end
                }),
                None,
            ))
        }
        BatchOp::EditBillboardLayer { layer } => {
            let id = layer.instance_id.clone();
            let request = crate::model::templates::TemplateRevisionRequest {
                billboard_layer: Some(layer),
                ..Default::default()
            };
            crate::model::templates::revise_applied_template_on_document(doc, &request, ctx)
                .map_err(ToolError::invalid)?;
            Ok((json!({"op":"edit_billboard_layer","instanceId":id}), None))
        }
        BatchOp::SetCaptionsEnabled { enabled } => {
            let (next, _) = edit::apply(doc, CaptionOp::Enabled { value: enabled })
                .map_err(ToolError::invalid)?;
            doc.captions = next;
            Ok((
                json!({"op": "set_captions_enabled", "enabled": enabled}),
                None,
            ))
        }
        BatchOp::CaptionOp { operation } => {
            if matches!(operation, CaptionOp::ReviewTranslation { .. }) {
                return Err(ToolError::conflict(
                    "Human translation review cannot be set by automated tools.",
                ));
            }
            let (next, _) = edit::apply(doc, operation).map_err(ToolError::invalid)?;
            doc.captions = next;
            Ok((json!({"op": "caption_op"}), None))
        }
        BatchOp::CorrectTranscript { corrections } => {
            let (next, _) =
                edit::apply(doc, CaptionOp::Correct { corrections }).map_err(ToolError::invalid)?;
            doc.captions = next;
            Ok((json!({"op": "correct_transcript"}), None))
        }
        BatchOp::AddGlossaryTerm { term } => {
            let (next, _) =
                edit::apply(doc, CaptionOp::Glossary { term }).map_err(ToolError::invalid)?;
            doc.captions = next;
            Ok((json!({"op": "add_glossary_term"}), None))
        }
        BatchOp::TrimCut {
            cut_id,
            start_ms,
            end_ms,
        } => {
            if start_ms.is_none() && end_ms.is_none() {
                return Err(ToolError::invalid(
                    "Provide at least one of `startMs` or `endMs` for `trim_cut`.",
                ));
            }
            let uuid = Uuid::parse_str(cut_id.trim())
                .map_err(|_| ToolError::invalid(format!("Invalid cutId `{cut_id}`.")))?;
            let id = CutId::try_from(uuid)
                .map_err(|_| ToolError::invalid(format!("Invalid cutId `{cut_id}`.")))?;
            let existing = doc
                .cuts
                .get(id)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown cutId `{cut_id}`.")))?;
            if existing.locked {
                return Err(ToolError::conflict(
                    "Cut is locked. Unlock it before trimming.",
                ));
            }
            let mut start = match start_ms {
                Some(ms) => Time(ms_to_flicks(ms)?),
                None => existing.range.start(),
            };
            let mut end = match end_ms {
                Some(ms) => Time(ms_to_flicks(ms)?),
                None => existing.range.end(),
            };
            // Tolerate <= 2 ms flick-to-ms rounding drift against directly adjacent cuts on the
            // same source by snapping cleanly to the neighbor's exact flick boundary (`LITE-33`).
            const ROUNDING_TOL_FLICKS: i64 = FLICKS_PER_SECOND / 500;
            for other in doc.cuts.for_source(existing.source_id) {
                if other.id == id {
                    continue;
                }
                if start < other.range.end()
                    && start > other.range.start()
                    && other.range.end().0 - start.0 <= ROUNDING_TOL_FLICKS
                {
                    start = other.range.end();
                }
                if end > other.range.start()
                    && end < other.range.end()
                    && end.0 - other.range.start().0 <= ROUNDING_TOL_FLICKS
                {
                    end = other.range.start();
                }
            }
            let range = TimeRange::new(start, end)
                .map_err(|_| ToolError::invalid("Cut endMs must be greater than startMs."))?;
            if let Some(source) = doc
                .project
                .sources()
                .iter()
                .find(|s| s.id == existing.source_id)
            {
                let frame_flicks = source.frame_rate.frame_duration().0;
                if range.end() > source.duration {
                    return Err(ToolError::invalid("Cut range exceeds source duration."));
                }
                if range.duration().0 < frame_flicks {
                    return Err(ToolError::invalid(
                        "Cut range is shorter than one video frame.",
                    ));
                }
            }
            doc.cuts
                .set_range(id, range)
                .map_err(|e| ToolError::conflict(format!("Could not trim cut: {e}")))?;
            let out_start_ms = (range.start().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64 * 100.0)
                .round()
                / 100.0;
            let out_end_ms =
                (range.end().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64 * 100.0).round() / 100.0;
            Ok((
                json!({
                    "op": "trim_cut",
                    "cutId": cut_id,
                    "startMs": out_start_ms,
                    "endMs": out_end_ms
                }),
                None,
            ))
        }
        BatchOp::TrimClipEdge {
            source_id,
            clip_start_flicks,
            clip_end_flicks,
            trim_start,
            target_flicks,
        } => {
            let source = parse_source_id(doc, &source_id)?;
            let (cuts, record) = crate::cutlist::trim::trim(
                &doc.project,
                &doc.cuts,
                source.id,
                (clip_start_flicks, clip_end_flicks),
                trim_start,
                target_flicks,
                CutOrigin::Ai,
            )
            .map_err(|e| ToolError::conflict(e.to_string()))?;
            if let Some(cuts) = cuts {
                doc.cuts = cuts;
            }
            Ok((
                json!({"op":"trim_clip_edge","sourceId":source_id,"startFlicks":record.start_flicks,"endFlicks":record.end_flicks}),
                None,
            ))
        }
        BatchOp::SplitClip { source_id, at_ms } => {
            let source = parse_source_id(doc, &source_id)?;
            let at = Time(ms_to_flicks(at_ms)?);
            doc.cuts
                .set_kept_split(source.id, at, true)
                .map_err(|e| ToolError::conflict(format!("Could not split clip: {e}")))?;
            Ok((
                json!({"op": "split_clip", "sourceId": source_id, "atMs": at_ms}),
                None,
            ))
        }
        BatchOp::ReorderClips { source_ids } => {
            let mut parsed = Vec::with_capacity(source_ids.len());
            for raw in &source_ids {
                let s = parse_source_id(doc, raw)?;
                parsed.push(s.id);
            }
            doc.project
                .reorder_sources(&parsed)
                .map_err(|e| ToolError::invalid(format!("Could not reorder clips: {e}")))?;
            if !doc.words.is_empty() {
                let order_map: std::collections::HashMap<SourceId, u32> = doc
                    .project
                    .sources()
                    .iter()
                    .map(|s| (s.id, s.order))
                    .collect();
                for word in &mut doc.words {
                    if let Some(&new_order) = order_map.get(&word.source_id) {
                        word.piece.source_order = new_order;
                    }
                }
                if let Ok(rebuilt) =
                    crate::transcribe::sentences::build(doc.project.sources(), &doc.words, &[])
                {
                    doc.words = rebuilt.words;
                    doc.sentences = rebuilt.sentences;
                }
            }
            Ok((json!({"op": "reorder_clips", "count": parsed.len()}), None))
        }
        BatchOp::ReorderTimedText { id, order } => {
            let stack_order = match order.as_str() {
                "front" => TextStackOrder::Front,
                "back" => TextStackOrder::Back,
                "preserve" => TextStackOrder::Preserve,
                other => {
                    return Err(ToolError::invalid(format!(
                        "Unsupported text stack order `{other}` (use front, back, or preserve)."
                    )));
                }
            };
            let existing = doc
                .project
                .timed_texts
                .iter()
                .find(|t| t.id == id)
                .cloned()
                .ok_or_else(|| ToolError::not_found(format!("Unknown timed text `{id}`.")))?;
            let change = TextChange::prepare(
                &doc.project,
                Some(existing.clone()),
                Some(existing),
                stack_order,
            )
            .map_err(|e| ToolError::invalid(format!("Could not reorder timed text: {e}")))?;
            change.apply(&mut doc.project.timed_texts, false);
            Ok((
                json!({"op": "reorder_timed_text", "id": id, "order": order}),
                None,
            ))
        }
        BatchOp::SetCaptionStyle { style } => {
            let merged_style: CaptionStyle =
                super::editor::resolve_merged_caption_style(doc, &style)?;
            let (next, _) = edit::apply(
                doc,
                CaptionOp::Style {
                    value: merged_style,
                },
            )
            .map_err(ToolError::invalid)?;
            doc.captions = next;
            Ok((json!({"op": "set_caption_style"}), None))
        }
        BatchOp::ImportSubtitles {
            path,
            content,
            format,
            language,
            clock,
            source_id,
            replace_transcript,
        } => {
            let summary = super::editor::apply_import_subtitles_op(
                doc,
                path.as_deref(),
                content.as_deref(),
                format.as_deref(),
                language,
                clock,
                source_id,
                replace_transcript,
            )?;
            Ok((
                json!({
                    "op": "import_subtitles",
                    "format": summary.format.as_str(),
                    "target": summary.target,
                    "language": summary.language,
                    "importedCues": summary.imported_cues,
                    "importedWords": summary.imported_words,
                    "previewCues": summary.preview_cues,
                }),
                None,
            ))
        }
    }
}
