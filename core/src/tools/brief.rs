//! Batch T2: 1-call token-budgeted `get_editing_brief` project bootstrap.
//!
//! Assembles project summary, sources, sentence transcript, timeline/seams, active layers,
//! cached perception, editor context, open review notes, and style rules locally in Rust
//! (0 LLM tokens for assembly, typically <= 5 KB on a 30–60s video) while omitting empty
//! arrays and default/unchanged noise.
use super::{
    ToolContext, ToolOutcome, ToolResult, ToolSpec, memory,
    transcript::{build_sentence_blocks, collect_word_rows, flicks_to_ms},
};
use crate::{
    cutlist::kept::RenderedTimelineClock, model::SourceId, project::Document,
    time::FLICKS_PER_SECOND,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "get_editing_brief".into(),
        description: "1-call token-budgeted project bootstrap returning project summary, sources, sentence transcript, timeline/seams, active layers, cached framing/perception, live editor context, open review notes, and accepted style rules.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "verbose": { "type": "boolean", "description": "Include empty arrays and default metadata (default false)." },
                "transcriptOffset": { "type": "integer", "minimum": 0 },
                "transcriptLimit": { "type": "integer", "minimum": 1, "maximum": 500 }
            },
            "additionalProperties": false
        }),
    }
}

pub fn execute(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let verbose = args["verbose"].as_bool().unwrap_or(false);
    let tx_offset = args["transcriptOffset"].as_u64().unwrap_or(0) as usize;
    let tx_limit = args["transcriptLimit"]
        .as_u64()
        .unwrap_or(120)
        .clamp(1, 500) as usize;

    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| super::ToolError::internal(format!("Could not build timeline clock: {e}")))?;

    let source_ms: i64 = doc
        .project
        .sources()
        .iter()
        .map(|s| flicks_to_ms(s.duration.0))
        .sum();
    let edited_ms = clock.edited_duration_ms.round() as i64;
    let rendered_ms = clock.rendered_duration_ms.round() as i64;

    // 1. Project header (compact).
    let mut proj = Map::new();
    proj.insert("name".into(), json!(doc.project.name));
    proj.insert("canvas".into(), json!(doc.project.canvas));
    proj.insert("revision".into(), json!(current_revision));
    proj.insert("sourceDurationMs".into(), json!(source_ms));
    proj.insert("editedDurationMs".into(), json!(edited_ms));
    if rendered_ms != edited_ms || verbose {
        proj.insert("renderedDurationMs".into(), json!(rendered_ms));
    }
    if let Some(ref tpl) = doc.project.applied_template {
        proj.insert("appliedTemplate".into(), json!(tpl.template_id));
    }
    let active_vid = doc.project.active_version_id.as_deref().map(str::to_string);
    if doc.project.versions.len() > 1 || verbose {
        let versions: Vec<Value> = doc
            .project
            .versions
            .iter()
            .map(|v| {
                let mut m = Map::new();
                m.insert("id".into(), json!(v.id));
                m.insert("name".into(), json!(v.name));
                if active_vid.as_deref() == Some(v.id.as_str()) {
                    m.insert("active".into(), json!(true));
                }
                Value::Object(m)
            })
            .collect();
        proj.insert("versions".into(), json!(versions));
    }

    // 2. Sources (compact).
    let src_index_map: HashMap<SourceId, usize> = doc
        .project
        .sources()
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let sources: Vec<Value> = doc
        .project
        .sources()
        .iter()
        .map(|s| {
            let mut m = Map::new();
            m.insert("id".into(), json!(s.id.as_uuid().to_string()));
            m.insert("durMs".into(), json!(flicks_to_ms(s.duration.0)));
            m.insert("w".into(), json!(s.display_width));
            m.insert("h".into(), json!(s.display_height));
            if !s.has_audio || verbose {
                m.insert("hasAudio".into(), json!(s.has_audio));
            }
            if doc.cuts.excluded_sources().contains(&s.id) {
                m.insert("included".into(), json!(false));
            }
            Value::Object(m)
        })
        .collect();

    // 3. Sentence-level transcript (shared lossless builder, excluding approved cuts on edited clock).
    let (word_rows, _, _) = collect_word_rows(doc, None)?;
    let row_refs: Vec<_> = word_rows.iter().filter(|r| !r.cut).collect();
    let all_sentences = build_sentence_blocks(&row_refs, &src_index_map, sources.len() > 1);
    let total_sentences = all_sentences.len();
    let tx_page: Vec<Value> = all_sentences
        .into_iter()
        .skip(tx_offset)
        .take(tx_limit)
        .collect();
    let tx_next = tx_offset.saturating_add(tx_page.len());
    let tx_has_more = tx_next < total_sentences;

    // 4. Timeline (kept clips, seams, cut summary).
    let mut timeline_obj = Map::new();
    let kept_compact: Vec<Value> = clock
        .segments
        .iter()
        .map(|seg| {
            let si = src_index_map.get(&seg.source_id).copied().unwrap_or(0);
            let ss =
                (seg.source_start_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round() as i64;
            let se =
                (seg.source_end_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round() as i64;
            json!([
                si,
                ss,
                se,
                seg.rendered_start_ms.round() as i64,
                seg.rendered_end_ms.round() as i64
            ])
        })
        .collect();
    timeline_obj.insert("keptClips".into(), json!(kept_compact));

    if !clock.seams.is_empty() || verbose {
        let seams: Vec<Value> = clock
            .seams
            .iter()
            .map(|s| {
                let mut m = Map::new();
                m.insert("i".into(), json!(s.seam_index));
                m.insert("kind".into(), json!(s.kind));
                m.insert("offsetMs".into(), json!(s.xfade_offset_ms.round() as i64));
                if let Some(tr) = doc
                    .project
                    .transitions
                    .iter()
                    .find(|t| t.seam_index == s.seam_index)
                {
                    m.insert("transition".into(), json!(tr.kind));
                    m.insert("durMs".into(), json!(tr.duration_ms));
                    if let Some(ref lbl) = tr.label {
                        m.insert("label".into(), json!(lbl));
                    }
                }
                Value::Object(m)
            })
            .collect();
        timeline_obj.insert("seams".into(), json!(seams));
    }

    let approved_cuts = doc.cuts.all().filter(|c| c.removes_footage()).count();
    let proposed_cuts = doc
        .cuts
        .all()
        .filter(|c| c.status == crate::model::cut::CutStatus::Proposed)
        .count();
    if approved_cuts > 0 || proposed_cuts > 0 || verbose {
        timeline_obj.insert(
            "cuts".into(),
            json!({ "approved": approved_cuts, "proposed": proposed_cuts }),
        );
    }

    // 5. Active layers (omit empty arrays unless verbose).
    let mut layers = Map::new();
    if !doc.project.animations.is_empty() || verbose {
        let anims: Vec<Value> = doc
            .project
            .animations
            .iter()
            .map(|a| {
                let mut m = Map::new();
                m.insert("id".into(), json!(a.id));
                if let Some(ref lbl) = a.label {
                    m.insert("label".into(), json!(lbl));
                }
                if !a.scene.title.is_empty() {
                    m.insert("title".into(), json!(a.scene.title));
                }
                m.insert("scope".into(), json!(a.scope));
                if a.behind_subject {
                    m.insert("behind".into(), json!(true));
                }
                Value::Object(m)
            })
            .collect();
        layers.insert("animations".into(), json!(anims));
    }
    if !doc.project.timed_texts.is_empty() || verbose {
        let texts: Vec<Value> = doc
            .project
            .timed_texts
            .iter()
            .map(|t| {
                let mut m = Map::new();
                m.insert("id".into(), json!(t.id));
                if let Some(ref lbl) = t.label {
                    m.insert("label".into(), json!(lbl));
                }
                m.insert("text".into(), json!(t.text));
                if t.is_sequence_clock() || t.anchored_word_id.is_some() {
                    let resolved =
                        t.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words);
                    let (s_f, e_f) = resolved.first().copied().unwrap_or_else(|| {
                        (
                            t.edited_start_flicks.unwrap_or(t.start_flicks),
                            t.edited_end_flicks.unwrap_or(t.end_flicks),
                        )
                    });
                    m.insert(
                        "rangeMs".into(),
                        json!([flicks_to_ms(s_f), flicks_to_ms(e_f)]),
                    );
                    m.insert("clock".into(), json!("edited"));
                    if let Some(ref wid) = t.anchored_word_id {
                        m.insert("anchoredWordId".into(), json!(wid));
                    }
                    if resolved.is_empty() && t.anchored_word_id.is_some() {
                        m.insert("anchorHidden".into(), json!(true));
                    }
                } else {
                    m.insert(
                        "rangeMs".into(),
                        json!([flicks_to_ms(t.start_flicks), flicks_to_ms(t.end_flicks)]),
                    );
                }
                let est_h = (t.style.size / 1080.0 * 1.45).clamp(0.04, 0.35);
                let x_norm = ((t.x + 0.5 * t.width).clamp(0.0, 1.0) * 1000.0).round() / 1000.0;
                let y_norm = ((t.y + 0.5 * est_h).clamp(0.0, 1.0) * 1000.0).round() / 1000.0;
                m.insert("xNorm".into(), json!(x_norm));
                m.insert("yNorm".into(), json!(y_norm));
                m.insert("width".into(), json!((t.width * 1000.0).round() / 1000.0));
                m.insert("fontSize".into(), json!(t.style.size));
                let align_str = match t.style.alignment {
                    crate::model::timed_text::TextAlignment::Left => "left",
                    crate::model::timed_text::TextAlignment::Center => "center",
                    crate::model::timed_text::TextAlignment::Right => "right",
                };
                m.insert("alignment".into(), json!(align_str));
                Value::Object(m)
            })
            .collect();
        layers.insert("timedTexts".into(), json!(texts));
    }
    let map_source_span_to_edited_ms =
        |raw_sid: &str, start_f: i64, end_f: i64| -> Option<[i64; 2]> {
            let sid = uuid::Uuid::parse_str(raw_sid)
                .ok()
                .and_then(|u| crate::model::SourceId::try_from(u).ok())?;
            let ov_segs: Vec<_> = clock
                .segments
                .iter()
                .filter(|seg| {
                    seg.source_id == sid
                        && seg.source_end_flicks > seg.source_start_flicks
                        && seg.source_end_flicks > start_f
                        && seg.source_start_flicks < end_f
                })
                .collect();
            let first = *ov_segs.first()?;
            let last = *ov_segs.last()?;
            let c0 = start_f.max(first.source_start_flicks);
            let c1 = end_f.min(last.source_end_flicks);
            if c1 <= c0 {
                return None;
            }
            let s0_sec = c0 as f64 / FLICKS_PER_SECOND as f64;
            let s1_sec = c1 as f64 / FLICKS_PER_SECOND as f64;
            let mid_sec = 0.5 * (s0_sec + s1_sec);
            let e0 = clock.source_to_rendered_for_span(sid, s0_sec, mid_sec);
            let e1 = clock
                .source_to_rendered_for_span(sid, s1_sec, mid_sec)
                .max(e0 + 1.0);
            Some([e0.round() as i64, e1.round() as i64])
        };
    if !doc.project.zoom_sections.is_empty() || verbose {
        let zooms: Vec<Value> = doc
            .project
            .zoom_sections
            .iter()
            .map(|z| {
                let mut m = Map::new();
                m.insert("id".into(), json!(z.id));
                if let Some(ref lbl) = z.label {
                    m.insert("label".into(), json!(lbl));
                }
                let src_range = [flicks_to_ms(z.start_flicks), flicks_to_ms(z.end_flicks)];
                if let Some(edit_range) =
                    map_source_span_to_edited_ms(&z.source_id, z.start_flicks, z.end_flicks)
                {
                    m.insert("rangeMs".into(), json!(edit_range));
                    m.insert("editedRangeMs".into(), json!(edit_range));
                    m.insert("clock".into(), json!("edited"));
                } else {
                    m.insert("rangeMs".into(), json!(src_range));
                    m.insert("editedRangeMs".into(), Value::Null);
                    m.insert("inCut".into(), json!(true));
                }
                m.insert("sourceRangeMs".into(), json!(src_range));
                m.insert("scale".into(), json!(z.scale));
                Value::Object(m)
            })
            .collect();
        layers.insert("zooms".into(), json!(zooms));
    }
    if !doc.project.color_grades.is_empty() || verbose {
        let grades: Vec<Value> = doc
            .project
            .color_grades
            .iter()
            .map(|g| {
                json!({
                    "sourceId": g.source_id,
                    "preset": g.preset_id,
                    "intensity": g.intensity,
                })
            })
            .collect();
        layers.insert("filters".into(), json!(grades));
    }
    if !doc.project.audio_clips.is_empty() || verbose {
        let resolved = crate::model::audio_mix::resolve_audio_clips_with_words(
            &doc.project,
            &doc.cuts,
            &doc.words,
        );
        let clips: Vec<Value> = resolved
            .into_iter()
            .filter(|r| !r.suppressed_orphan || verbose)
            .map(|r| {
                let mut m = Map::new();
                m.insert("id".into(), json!(r.clip.id));
                if let Some(ref lbl) = r.clip.label {
                    m.insert("label".into(), json!(lbl));
                }
                m.insert("kind".into(), json!(r.clip.kind));
                m.insert(
                    "rangeMs".into(),
                    json!([
                        r.resolved_start_ms.round() as i64,
                        r.resolved_end_ms.round() as i64
                    ]),
                );
                m.insert("gainDb".into(), json!(r.clip.gain_db));
                if let Some(ref anchor) = r.clip.anchor {
                    m.insert("anchor".into(), json!(anchor));
                }
                Value::Object(m)
            })
            .collect();
        layers.insert("audioClips".into(), json!(clips));
    }
    if !doc.project.speed_segments.is_empty() || verbose {
        let speeds: Vec<Value> = doc
            .project
            .speed_segments
            .iter()
            .map(|s| {
                let mut m = serde_json::Map::new();
                m.insert("id".into(), json!(s.id));
                m.insert("sourceId".into(), json!(s.source_id));
                m.insert(
                    "rangeMs".into(),
                    json!([flicks_to_ms(s.start_flicks), flicks_to_ms(s.end_flicks)]),
                );
                m.insert("rate".into(), json!(s.rate));
                Value::Object(m)
            })
            .collect();
        layers.insert("speedSegments".into(), json!(speeds));
    }
    if !doc.project.clip_transforms.is_empty() || verbose {
        let transforms: Vec<Value> = doc
            .project
            .clip_transforms
            .iter()
            .map(|t| {
                let mut m = serde_json::Map::new();
                m.insert("sourceId".into(), json!(t.source_id));
                if let Some(ref iid) = t.instance_id {
                    m.insert("instanceId".into(), json!(iid));
                }
                m.insert("scale".into(), json!(t.scale));
                m.insert("x".into(), json!(t.x));
                m.insert("y".into(), json!(t.y));
                m.insert("rotationDegrees".into(), json!(t.rotation_degrees));
                m.insert("opacity".into(), json!(t.opacity));
                Value::Object(m)
            })
            .collect();
        layers.insert("clipTransforms".into(), json!(transforms));
    }
    if !doc.project.reframe_tracks.is_empty() || verbose {
        let tracks: Vec<Value> = doc
            .project
            .reframe_tracks
            .iter()
            .map(|rt| {
                json!({
                    "sourceId": rt.source_id,
                    "enabled": rt.enabled,
                    "dynamicPan": rt.is_dynamic(),
                    "keyframeCount": rt.keyframes.len(),
                })
            })
            .collect();
        layers.insert("reframeTracks".into(), json!(tracks));
    }
    if !doc.project.clip_vfx_stacks.is_empty() || verbose {
        let stacks: Vec<Value> = doc
            .project
            .clip_vfx_stacks
            .iter()
            .map(|s| {
                let mut v = serde_json::to_value(s).unwrap_or_else(|_| json!({}));
                if let Some(obj) = v.as_object_mut()
                    && let (Some(sf), Some(ef)) = (s.start_flicks, s.end_flicks)
                {
                    let src_range = [flicks_to_ms(sf), flicks_to_ms(ef)];
                    obj.insert("sourceRangeMs".into(), json!(src_range));
                    if let Some(edit_range) = map_source_span_to_edited_ms(&s.source_id, sf, ef) {
                        obj.insert("editedRangeMs".into(), json!(edit_range));
                        obj.insert("rangeMs".into(), json!(edit_range));
                    } else {
                        obj.insert("editedRangeMs".into(), Value::Null);
                        obj.insert("inCut".into(), json!(true));
                    }
                }
                v
            })
            .collect();
        layers.insert("clipVfxStacks".into(), json!(stacks));
    }
    if !doc.project.graphic_assets.is_empty() || verbose {
        layers.insert(
            "graphicAssets".into(),
            json!(doc.project.graphic_assets.len()),
        );
    }
    if !doc.project.freeze_frames.is_empty() || verbose {
        layers.insert(
            "freezeFrames".into(),
            json!(doc.project.freeze_frames.len()),
        );
    }
    if !doc.project.slate_clips.is_empty() || verbose {
        layers.insert("slateClips".into(), json!(doc.project.slate_clips.len()));
    }
    if !doc.project.media_overlays.is_empty() || verbose {
        layers.insert("overlays".into(), json!(doc.project.media_overlays.len()));
    }
    if doc.project.voice_polish.enabled || verbose {
        layers.insert(
            "voicePolish".into(),
            json!({
                "enabled": doc.project.voice_polish.enabled,
                "targetLufs": doc.project.voice_polish.target_lufs,
            }),
        );
    }
    if doc.captions.enabled || verbose {
        layers.insert(
            "captions".into(),
            json!({
                "enabled": doc.captions.enabled,
                "maxWordsPerCue": doc.captions.style.max_words_per_cue,
            }),
        );
    }

    // 6. Cached perception (zero subprocess latency: reads unified YuNet/Vision framing cache if present on disk).
    let mut perception = Map::new();
    let primary_src = doc
        .project
        .sources()
        .iter()
        .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
        .or_else(|| doc.project.sources().first());
    if let Some(first_src) = primary_src
        && let Some(report) =
            super::perception::cached_subject_framing_for_source(doc, first_src, ctx)
        && let Ok(val) = serde_json::to_value(&report)
    {
        perception.insert("subjectFraming".into(), val);
    }

    // 7. Live context (strictly scoped to this project), open review notes, and active style rules.
    let mut ctx_obj = Map::new();
    if let Some(live_ctx) = crate::settings::read_editor_context_for_project(ctx.project_path) {
        ctx_obj.insert("editorContext".into(), json!(live_ctx));
    }
    if let Some(notes) = doc
        .conversation
        .get("reviewNotes")
        .and_then(Value::as_array)
    {
        let open: Vec<Value> = notes
            .iter()
            .filter(|n| n["status"].as_str() == Some("open"))
            .map(|n| {
                let mut m = Map::new();
                m.insert("id".into(), n["id"].clone());
                m.insert("tMs".into(), n["editedTimeMs"].clone());
                if !n["elementId"].is_null() {
                    m.insert("el".into(), n["elementId"].clone());
                }
                m.insert("text".into(), n["text"].clone());
                Value::Object(m)
            })
            .collect();
        if !open.is_empty() {
            ctx_obj.insert("openReviewNotes".into(), json!(open));
        }
    }
    let style_mem = memory::load_store(doc);
    if style_mem.enabled && !style_mem.accepted_rules.is_empty() {
        ctx_obj.insert("styleRules".into(), json!(style_mem.accepted_rules));
    }

    // Assemble final compact brief (omitting empty top-level sections).
    let mut brief = Map::new();
    brief.insert("serverVersion".into(), json!(crate::release_version()));
    brief.insert("project".into(), Value::Object(proj));
    brief.insert("sources".into(), json!(sources));
    if !tx_page.is_empty() || verbose {
        let mut tx_obj = Map::new();
        tx_obj.insert("total".into(), json!(total_sentences));
        if tx_has_more {
            tx_obj.insert("hasMore".into(), json!(true));
            tx_obj.insert("nextOffset".into(), json!(tx_next));
        }
        tx_obj.insert("sentences".into(), json!(tx_page));
        brief.insert("transcript".into(), Value::Object(tx_obj));
    }
    brief.insert("timeline".into(), Value::Object(timeline_obj));
    if !layers.is_empty() || verbose {
        brief.insert("layers".into(), Value::Object(layers));
    }
    if !perception.is_empty() {
        brief.insert("perception".into(), Value::Object(perception));
    }
    if !ctx_obj.is_empty() {
        brief.insert("context".into(), Value::Object(ctx_obj));
    }
    if let Some(usage) = doc.project.ai_usage.compact_summary() {
        brief.insert("aiUsage".into(), usage);
    }
    // Auto-inject compact Editing DNA (~120–200 tokens) whenever configured or verbose.
    let eff = crate::memory::resolve_document_effective_style(doc, None);
    let has_dna = !eff.brand_kit.is_unconfigured()
        || !eff.preferences.is_empty()
        || !eff.pinned_notes.is_empty()
        || !eff.active_rule_summaries.is_empty()
        || eff.pending_suggestion_count > 0
        || eff.exclude_from_learning;
    if has_dna || verbose {
        let mut dna_obj = Map::new();
        if !eff.brand_kit.is_unconfigured() || verbose {
            let bk = &eff.brand_kit;
            let mut bk_obj = Map::new();
            if let Some(ref n) = bk.display_name {
                bk_obj.insert("name".into(), json!(n));
            }
            if let Some(ref r) = bk.role_or_tagline {
                bk_obj.insert("role".into(), json!(r));
            }
            if let Some(ref b) = bk.brand_name {
                bk_obj.insert("brand".into(), json!(b));
            }
            if let Some(ref h) = bk.handle_or_url {
                bk_obj.insert("handle".into(), json!(h));
            }
            if let Some(ref c) = bk.default_cta_text {
                bk_obj.insert("cta".into(), json!(c));
            }
            bk_obj.insert("accent".into(), json!(bk.primary_accent_hex));
            bk_obj.insert("surface".into(), json!(bk.surface_hex));
            bk_obj.insert("font".into(), json!(bk.preferred_font_family));
            if bk.logo_asset_path.is_some() || verbose {
                bk_obj.insert("hasLogo".into(), json!(bk.logo_asset_path.is_some()));
            }
            if let Some(ref hook) = bk.preferred_hook_style {
                bk_obj.insert("hookStyle".into(), json!(hook));
            }
            if let Some(ref outro) = bk.preferred_outro_style {
                bk_obj.insert("outroStyle".into(), json!(outro));
            }
            dna_obj.insert("brandKit".into(), Value::Object(bk_obj));
        }
        dna_obj.insert("activePlaybook".into(), json!(eff.matched_playbook_id));
        if eff.exclude_from_learning {
            dna_obj.insert("excludeFromLearning".into(), json!(true));
        }
        if !eff.preferences.is_empty() {
            dna_obj.insert("resolvedDefaults".into(), json!(eff.preferences));
        }
        let mut rules: Vec<String> = eff.pinned_notes.clone();
        for s in &eff.active_rule_summaries {
            if !rules.contains(s) {
                rules.push(s.clone());
            }
        }
        if !rules.is_empty() {
            dna_obj.insert("pinnedRules".into(), json!(rules));
        }
        if eff.pending_suggestion_count > 0 || verbose {
            dna_obj.insert(
                "pendingSuggestionCount".into(),
                json!(eff.pending_suggestion_count),
            );
        }
        brief.insert("editingDna".into(), Value::Object(dna_obj));
    }

    Ok(ToolOutcome {
        payload: Value::Object(brief),
        mutated: false,
        undo_label: String::new(),
    })
}
